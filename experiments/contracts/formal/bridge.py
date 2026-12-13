"""Compare independent views of one immutable source file, then replay a proof."""
from hashlib import sha256
import json
import os
import signal
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from oracle import MAX, ARITHMETIC, RELATION, Program, SourceError

LAWS = ("advance", "distance", "saturate")
REFERENCE = {"advance": "clockSpec"}
OPS = {"+": "add", "-": "sub", "*": "mul", "/": "div", "%": "rem"}
CMPS = {"==": "eq", "!=": "ne", "<": "lt", "<=": "le", ">": "gt", ">=": "ge"}


class Mismatch(Exception):
    """Two views of the same program disagree."""


def canonical(data):
    return json.dumps(data, sort_keys=True, separators=(",", ":")).encode()


def digest(data):
    return sha256(data).hexdigest()


def bounds(predicates):
    lo, hi = 0, MAX
    for op, n in predicates:
        if type(n) is not int or not 0 <= n <= MAX:
            raise SourceError("expected a word bound")
        if op == "!=":
            if n == 0:
                lo = max(lo, 1)
            elif n == MAX:
                hi = min(hi, MAX - 1)
            else:
                raise SourceError("!= requires zero or the largest word")
        if op in ("==", ">", ">="):
            lo = max(lo, n + (op == ">"))
        if op in ("==", "<", "<="):
            hi = min(hi, n - (op == "<"))
    if lo > hi:
        raise SourceError("empty input or output interval")
    return [lo, hi]


def encode(term, scope, symbols=None):
    tag, *args = term
    if tag == "number":
        return ["lit", args[0]]
    if tag == "name":
        return ["var", scope.index(args[0])]
    if tag == "call" and symbols is not None:
        name, actuals, bang, console = args
        if bang or console or name not in symbols:
            raise SourceError("unknown or effectful call")
        return ["call", symbols[name], [encode(t, scope, symbols) for t in actuals]]
    if tag in ARITHMETIC:
        return ["bin", tag, *(encode(t, scope, symbols) for t in args)]
    if tag == "block":
        bindings = []
        statements, result = args
        for kind, name, value in statements:
            if kind != "let":
                raise SourceError("effect outside the scalar core")
            bindings.append(encode(value, scope, symbols))
            scope = [name, *scope]
        result = encode(result, scope, symbols)
        for value in reversed(bindings):
            result = ["let", value, result]
        return result
    if tag == "if":
        (cmp, a, b), yes, no = args
        if cmp in RELATION:
            return ["if", cmp, *(encode(t, scope, symbols) for t in (a, b, yes, no))]
    raise SourceError(f"outside the scalar core: {tag}")


def independent(program, name, symbols=None):
    fn = program.functions[name]
    if fn.bang or fn.console or fn.type_parameter or fn.result_type != "u64" or any(
            t != "u64" for t in fn.params.values()):
        raise SourceError("expected a pure scalar function")
    return {"function": name, "no_panic": fn.no_panic,
            "requires": [bounds((op, n) for arg, op, n in fn.requires if arg == p)
                         for p in fn.params],
            "ensures": bounds(fn.ensures), "body": encode(fn.body, list(fn.params), symbols)}


def wire(core):
    if re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", core["function"]) is None:
        raise SourceError("expected an ASCII identifier")
    return json.dumps(core, separators=(",", ":")) + "\n"


def extract(compiler, path, name, seed=None):
    raw = subprocess.run([compiler.frontend, "core", path, name], capture_output=True, timeout=15)
    if raw.returncode or raw.stderr:
        detail = (raw.stderr or raw.stdout)[:400].decode(errors="replace").strip()
        raise SourceError(f"core export failed: {detail}")
    core = json.loads(raw.stdout)
    program = Program(path.read_bytes().decode("utf-8"))
    expected = independent(program, name)
    if canonical(core) != canonical(expected):
        raise Mismatch(f"compiler and parser disagree: {core!r} vs {expected!r}")
    if raw.stdout != wire(expected).encode("ascii"):
        raise Mismatch("ambiguous or noncanonical wire encoding")
    signature = {k: v for k, v in expected.items() if k != "body"}
    if any(block["function"] == name for block in program.specs):
        signature["has_spec"] = True
    for engine in (compiler, seed):
        if engine is None:
            continue
        actual = engine.interface(path).get(name, {})
        if program.specs:
            manifest = json.loads(engine.request("specs", path))
            expected_manifest = {"production_end": program.production_end, "specs": program.specs}
            if canonical(manifest) != canonical(expected_manifest):
                raise Mismatch("compiler and parser disagree about spec byte ranges")
        if canonical(actual) != canonical(signature):
            raise Mismatch(f"contract disagreement: {actual!r} vs {signature!r}")
    return core, program


def run_lean(core, rows, law=None, plan=None):
    payload = dict(core, inputs=rows)
    if plan is not None:
        payload["plan"] = list(plan)
    if law is not None:
        payload["law"] = law
    result = subprocess.run([HERE / ".lake/build/bin/rue-gold"], input=canonical(payload),
                            capture_output=True, timeout=30)
    if result.returncode or result.stderr:
        raise ValueError(f"Lean refused the request: {result.stderr[:400].decode(errors='replace')}")
    data = json.loads(result.stdout)
    if (data["function"] != core["function"] or data["declared_no_panic"] != core["no_panic"]
            or len(data["results"]) != len(rows)):
        raise Mismatch("invalid Lean result envelope")
    if plan is not None and data.get("byte_checks") != len(rows):
        raise Mismatch("missing bytecode execution checks")
    return data


def numeral(n):
    # Construct Lean numerals from validated integers only.
    if type(n) is not int or not 0 <= n <= MAX:
        raise ValueError("invalid numeral")
    return str(n)


def render(term):
    tag, *args = term
    if tag in ("lit", "var"):
        return f"(.{tag} {numeral(args[0])})"
    if tag == "call":
        tail = ".nil"
        for arg in reversed(args[1]):
            tail = f"(.cons {render(arg)} {tail})"
        return f"(.call {numeral(args[0])} {tail})"
    if tag == "let":
        return f"(.letE {render(args[0])} {render(args[1])})"
    if tag == "bin":
        head = ".bin ." + OPS[args[0]]
    elif tag == "if":
        head = ".branch ." + CMPS[args[0]]
    else:
        raise ValueError("unsupported constructor")
    return "(" + head + " " + " ".join(map(render, args[1:])) + ")"


def binding(core, law, label):
    """Render only validated constructors, identifiers, bytes and numerals."""
    def interval(pair):
        return "⟨" + ", ".join(map(numeral, pair)) + "⟩"

    raw = wire(core)
    # Keep each string literal small. Reducing a long literal to UTF-8
    # inside the kernel can consume gigabytes even for a 1 KiB export.
    chunks = [json.dumps(raw[i:i+16]) for i in range(0, len(raw), 16)]
    encoded = ",\n      ".join(chunks)
    params = ", ".join(map(interval, core["requires"]))
    marked = "true" if core["no_panic"] else "false"
    symbol = json.dumps(core["function"])
    lines = ["-- Checked export SHA-256 " + digest(raw.encode()),
             f"def {label} : Program :=",
             f"  ⟨[{params}], {interval(core['ensures'])},",
             f"    {render(core['body'])}⟩", "",
             "set_option maxRecDepth 8192 in",
             f"theorem {label}_matches_export : Wire.encode {symbol} {marked} {label} =",
             f"    ([{encoded}].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel", ""]
    if law is not None:
        if law not in (*LAWS, *REFERENCE.values()) or core["no_panic"] is not True:
            raise ValueError("unsupported law binding")
        lines.extend([f"theorem {label}_binding : {label} = Law.{law}.program := rfl",
                      f"theorem {label}_behavior : Realizes {label} Law.{law}.model :=",
                      f"  Law.{law}.linked {label}_binding", ""])
    return lines


def plan_binding(plan, law):
    # The payload is the exact sequence produced by the Rue compiler.
    # This theorem quantifies over inputs, independently of any test rows.
    chunks = [", ".join(map(str, plan[i:i+16])) for i in range(0, len(plan), 16)]
    lines = ["def code : List UInt8 :=", "  [" + ",\n   ".join(chunks) + "]", "",
             "theorem encodable : Plan.valid input = true := by decide +kernel",
             "set_option maxRecDepth 8192 in",
             "theorem emitted : Plan.encode input = code := by decide +kernel", "",
             "theorem bytecode (env) (h : Fits input.inputs env) :",
             "    ∃ n, Plan.runBytes env code = some n ∧",
             "      eval env input.body = .ok n ∧ Holds input.post n :=",
             "  Plan.bytes_safe safe encodable emitted env h", ""]
    if law:
        lines.extend(["theorem exact_answer (env) (h : Fits input.inputs env) :",
                      f"    Plan.runBytes env code = some (Law.{law}.model env) := by",
                      "  obtain ⟨n, ran, returned, _⟩ := bytecode env h",
                      "  rw [(input_behavior env h).1, Except.ok.injEq] at returned",
                      "  rw [returned, ran]", ""])
    return lines


def certificate(core, law=None, reference=None, plan=None):
    """A closed term for the kernel. Do not trust the executable's Boolean result."""
    lines = ["import RueGold", "open RueGold", "", "namespace Replay", "",
             *binding(core, law, "input")]
    if law is not None:
        lines.extend(["theorem safe : Safe input.inputs input.post input.body := input_behavior.safe",
                      "theorem inhabited : Fits input.inputs (input.inputs.map Interval.lo) :=",
                      f"  Law.{law}.inhabited"])
    else:
        lines.extend(["theorem certificate : certify input.inputs input.post input.body = true := by decide",
                      "theorem safe : Safe input.inputs input.post input.body := certify_sound certificate",
                      "theorem inhabited : Fits input.inputs (input.inputs.map Interval.lo) :=",
                      "  certify_inhabited certificate"])
    lines.extend(["", "theorem machine_safe (env) (h : Fits input.inputs env) :",
                  "    ∃ n, execute env input.body = .ok n ∧ Holds input.post n := by",
                  "  rw [execute_correct]", "  exact safe env h", "",
                  "theorem can_erase_checks (env) (h : Fits input.inputs env) :",
                  "    eval env input.body = .ok (Fast.run (env.map UInt64.ofNat) input.body).toNat :=",
                  "  Fast.erase_checks safe h", ""])
    if reference is not None:
        lines.extend([*binding(reference, REFERENCE[law], "reference"),
                      "theorem agrees (env) (h : Fits input.inputs env) :",
                      "    eval env input.body = eval env reference.body ∧",
                      "    execute env input.body = execute env reference.body := by",
                      "  rw [execute_correct, execute_correct, (input_behavior env h).1,",
                      "      (reference_behavior env h).1]",
                      "  exact ⟨rfl, rfl⟩", ""])
    if plan is not None:
        lines.extend(plan_binding(plan, law))
    return "\n".join([*lines, "end Replay", ""])


def replay(work, proof, *, project=HERE):
    path = work / "Replay.lean"
    path.write_text(proof, encoding="utf-8")
    # Give Lake and its Lean child a single deadline. No GNU timeout
    # dependency for reviewers on macOS.
    command = ["lake", "env", "lean", "-M", "1536", "-s", "65536",
               "-DwarningAsError=true", path.resolve()]
    with subprocess.Popen(command, cwd=project, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                          start_new_session=True) as run:
        try:
            log, _ = run.communicate(timeout=45)
        except subprocess.TimeoutExpired as error:
            try:
                os.killpg(run.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            run.communicate()
            raise RuntimeError("Lean replay exceeded its resource budget") from error
    if run.returncode:
        output = log[:900].decode(errors="replace")
        if run.returncode < 0 or run.returncode in (124, 137) or any(message in output for message in (
                "excessive memory", "stack overflow", "maximum recursion", "timeout", "out of memory")):
            raise RuntimeError("Lean replay exceeded its resource budget")
        raise Mismatch(f"kernel rejected replay: {output}")
