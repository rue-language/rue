"""Exhaustively compare one named function with an executable specification."""
from array import array
from hashlib import sha256
import math
from pathlib import Path
import subprocess
import tempfile
from time import monotonic

from oracle import ContractViolation, EvaluationLimit, Program, SourceError, Trap
from ruex import review

MAX_CASES = 1_000_000
ORACLE_SECONDS = 30
NATIVE_SECONDS = 10


class Inconclusive(Exception):
    """The requested comparison did not finish. Never report partial success."""


def arguments(domain, ordinal):
    values = []
    for lo, hi in reversed(domain):
        ordinal, offset = divmod(ordinal, hi - lo + 1)
        values.append(lo + offset)
    return values[::-1]


def sweep(compiler, source, name, domain, count):
    """Private runner. The caller has checked arity and domain inclusion."""
    driver = Path(__file__).with_name("sweep.c")
    binary = source.parent / "sweep.bin"
    asm = compiler.request("export", source, name)
    subprocess.run(["cc", "-std=c11", "-O2", f"-DARITY={len(domain)}", driver,
                    "-x", "assembler", "-", "-o", binary], input=asm, text=True, check=True)
    bounds = array("Q", (v for pair in domain for v in pair))
    try:
        run = subprocess.run([binary.resolve()], cwd=source.parent, input=bounds.tobytes(),
                             capture_output=True, timeout=NATIVE_SECONDS)
    except subprocess.TimeoutExpired:
        raise Inconclusive(f"{source.name} exceeded the {NATIVE_SECONDS} second execution budget") from None
    if run.returncode != 0 or len(run.stdout) != 8 * count:
        raise Inconclusive(f"{source.name} failed to return all results (exit {run.returncode})")
    return array("Q", run.stdout)


def cross_check(source, snapshot, name, domain, results):
    deadline = monotonic() + ORACLE_SECONDS
    try:
        program = Program(snapshot.decode("utf-8"))
    except (SourceError, UnicodeError) as error:
        raise Inconclusive(f"{source}: oracle could not parse {name}: {error}") from None
    for i, native in enumerate(results):
        args = arguments(domain, i)
        try:
            interpreted = program.run(name, *args)
        except (SourceError, ContractViolation, EvaluationLimit, Trap) as error:
            raise Inconclusive(f"{source}: oracle failed for {name} with arguments {args}: {error}") from None
        if monotonic() >= deadline:
            raise Inconclusive(f"{source}: oracle exceeded its {ORACLE_SECONDS} second budget "
                               f"at {name} with arguments {args}")
        if native != interpreted:
            raise Inconclusive(f"{source}: x64 and oracle disagree for {name} with arguments {args}: "
                               f"x64 returned {native}, oracle returned {interpreted}")


def evaluate(compiler, source, name, baseline=None, *, oracle=False):
    # Always use a private snapshot for checking and exporting. Never trust
    # an interface from a previous checkout or execute an unchecked argument.
    compiler.require_x64()
    with tempfile.TemporaryDirectory(dir=compiler.work) as tmp:
        copy = Path(tmp) / "input.ruex"
        snapshot = source.read_bytes()
        copy.write_bytes(snapshot)
        interface = compiler.interface(copy).get(name)
        if interface is None:
            raise Inconclusive(f"{source} has no function {name}")
        if "types" in interface:
            raise Inconclusive(f"{source} must expose a scalar signature for {name}")
        if interface.get("capabilities") or interface.get("effects"):
            raise Inconclusive(f"{source} must declare {name} without effects or capabilities")
        if not interface["no_panic"]:
            raise Inconclusive(f"{source} must declare {name} no_panic")
        if baseline is not None:
            changes = list(review({name: baseline}, {name: interface}))
            if changes:
                raise Inconclusive(", ".join(changes))
        domain = (baseline or interface)["requires"]
        count = math.prod(hi - lo + 1 for lo, hi in domain)
        if count > MAX_CASES:
            raise Inconclusive(f"input domain exceeds {MAX_CASES} cases")
        results = sweep(compiler, copy, name, domain, count)
        if len(results) != count:
            raise Inconclusive(f"{source} returned an incomplete scalar transcript")
        if oracle:
            cross_check(source, snapshot, name, domain, results)
        lo, hi = interface["ensures"]
        if min(results) < lo or max(results) > hi:
            raise Inconclusive(f"{source} violated its checked result interval")
        return interface, results


def compare(compiler, source, spec, name, *, oracle=False):
    baseline, expected = evaluate(compiler, spec, name, oracle=oracle)
    _, actual = evaluate(compiler, source, name, baseline, oracle=oracle)
    domain = baseline["requires"]
    report = {"function": name, "domain": domain, "backend": "x64", "cases": len(expected),
              "mismatches": 0, "first": None,
              "expected_sha256": sha256(expected).hexdigest(),
              "actual_sha256": sha256(actual).hexdigest()}
    if oracle:
        report["oracle"] = True
    for i, (want, got) in enumerate(zip(expected, actual)):
        if want != got:
            report["mismatches"] += 1
            if report["first"] is None:
                report["first"] = {"args": arguments(domain, i), "expected": want, "actual": got}
    report["status"] = "different" if report["mismatches"] else "equal"
    return report
