"""Compare observations at the model and native boundaries."""

import json
import subprocess
import sys
from itertools import islice, product
from pathlib import Path

from .compiler import Workspace, digest
from .emit import emit
from .syntax import Error, Parser

HERE = Path(__file__).resolve().parent
FORMAL = HERE / "formal"
BIN = FORMAL / ".lake/build/bin"


def build_lean():
    subprocess.run(["lake", "build"], cwd=FORMAL, check=True, timeout=300, stdout=sys.stderr)


def request(tool, rows):
    exe = BIN / ("rue-" + tool)
    if not exe.is_file():
        raise Error("Build the executable rules first with (cd design/formal && lake build)")
    rows = iter(rows)
    while True:
        chunk = list(islice(rows, 128))
        if not chunk:
            return
        text = "".join(json.dumps(row, separators=(",", ":")) + "\n" for row in chunk)
        data = subprocess.check_output([exe], input=text, text=True, timeout=120)
        answers = data.splitlines()
        if len(answers) != len(chunk):
            raise Error(f"missing replies from {tool}")
        for line in answers:
            yield json.loads(line)


def checked(plan):
    """Certify the same typed instructions that the model executes."""
    (report,) = request("check", [plan])
    if report.get("ok") is not True:
        raise Error(f"Lean rejected plan: {report.get('error')}")
    # Fail closed if the user still has an old ownership-only rue-check binary.
    if not all(isinstance(report.get(k), list) for k in ("functions", "obligations")):
        raise Error("missing derivation, rebuild design/formal")
    return report


def derive(plan):
    return checked(plan)["obligations"]


def validate(pair):
    plan, policy = pair
    report = checked(plan)
    # Keep the independent frontend rule tests. These numbers are never
    # inputs to certification. Declaration and effect summaries must agree.
    (answer,) = request("policy", [policy])
    if answer.get("ok") is not True:
        raise Error(f"Lean rejected policy: {answer}")
    # Compare JSON with distinct representations for booleans and numbers.
    if json.dumps(report["functions"], sort_keys=True) != json.dumps(
        policy["functions"], sort_keys=True
    ):
        raise Error("frontend policy differs from the verified declarations, calls or effects")
    return report


def model(plan, rows):
    for reply in request("run", ({"program": plan, "input": list(b)} for b in rows)):
        if "error" in reply:
            raise Error(f"model did not finish: {reply['error']}")
        balanced(reply)
        yield reply


def native_build(plan, output, flags=()):
    subprocess.run(
        [
            "cc",
            "-std=c11",
            "-O1",
            "-Wall",
            "-Wextra",
            "-Werror",
            *flags,
            "-x",
            "c",
            "-",
            "-o",
            output,
        ],
        input=emit(plan),
        text=True,
        check=True,
        timeout=60,
    )


def balanced(trace):
    drops = trace["drops"]
    count = trace["created"]
    # A trap can strand live owners but cannot excuse an invalid past release.
    if count < 0 or any(i < 0 or i >= count for i in drops) or len(set(drops)) != len(drops):
        raise Error(f"invalid release history: {trace}")
    if not trace["trap"] and len(drops) != count:
        raise Error(f"missing or duplicate releases: {trace}")


def native_run(exe, data):
    proc = subprocess.run([exe], input=data, capture_output=True, timeout=15, check=False)
    trace = {
        "output": [int(n) for n in proc.stdout.splitlines()],
        "drops": [],
        "trap": False,
        "result": None,
    }
    for line in proc.stderr.decode().splitlines():
        if line == "trap":
            trace["trap"] = True
        elif line.startswith("drop "):
            trace["drops"].append(int(line[5:]))
        elif line.startswith(("result ", "created ")):
            key, n = line.split()
            trace[key] = int(n)
        else:
            raise Error(f"unexpected native diagnostic: {line}")
    if (
        proc.returncode != (101 if trace["trap"] else 0)
        or trace["trap"] != (trace["result"] is None)
        or "created" not in trace
    ):
        raise Error(f"incomplete execution with exit {proc.returncode}: {trace}")
    balanced(trace)
    return trace


def observation(trace):
    return {k: trace[k] for k in ("output", "result")}


def spec_file(path):
    """The reference has its own module and input domain, independent of the candidate."""
    source = Path(path).read_text()
    p = Parser(path, source)
    for word in ("spec", "main", "over", "["):
        p.need(word)
    alphabet = p.listing("]", p.number)
    p.need("through")
    depth = p.number()
    p.need(";")
    if not alphabet or len(set(alphabet)) != len(alphabet) or max(alphabet) > 255:
        raise Error("expected a nonempty alphabet of distinct bytes")
    if depth > 64 or sum(len(alphabet) ** n for n in range(depth + 1)) > 100000:
        raise Error("spec domain exceeds 64 bytes or 100000 inputs")
    # Replace the header with whitespace to preserve locations.
    pos = p.tokens[p.i][1]
    body = "".join("\n" if c == "\n" else " " for c in source[:pos]) + source[pos:]
    return Workspace().build([(path, body)]), alphabet, depth


def verify(candidate, path):
    reference, alphabet, depth = spec_file(path)
    for pair in (reference, candidate):
        validate(pair)
        entry = next(f for f in pair[0]["functions"] if f["name"] == "main")
        if not entry["params"]:
            raise Error("a stream specification needs an input slice on both sides")
    rows = [bytes(seq) for n in range(depth + 1) for seq in product(alphabet, repeat=n)]
    verdict = {
        "domain": {"alphabet": alphabet, "through": depth},
        "candidate": digest(candidate),
        "reference": digest(reference),
    }
    answers = zip(rows, model(reference[0], rows), model(candidate[0], rows))
    i = 0
    for i, (data, want, got) in enumerate(answers, 1):
        if want["trap"] or got["trap"] or observation(want) != observation(got):
            return dict(
                verdict, status="different", checked=i, input=list(data), expected=want, actual=got
            )
    if i != len(rows):
        raise Error("incomplete specification comparison")
    return dict(verdict, status="equal", checked=i)


def require(ok, message):
    if not ok:
        raise Error(str(message))


def executable(pair, work, rows, wrap=True, flags=()):
    validate(pair)
    traces = list(model(pair[0], rows))
    require(len(traces) == len(rows), "missing model result")
    if work:
        path = work / "test"
        if wrap:
            # GCC may otherwise rewrite realloc(NULL,n) as an unobserved malloc.
            flags += (
                "-fno-builtin-realloc",
                "-Wl,--wrap=realloc",
                "-Wl,--wrap=free",
                HERE / "balance.c",
            )
        native_build(pair[0], path, flags)
        for data, trace in zip(rows, traces):
            actual = native_run(path, data)
            require(actual == trace, (data[:30], trace, actual))
    return traces
