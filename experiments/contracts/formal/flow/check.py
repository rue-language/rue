"""Execute a .ruex program in Lean and cross-check independent language implementations."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
LUMA = ROOT / "applications/ppm/Luma.lean"
sys.path.insert(0, str(ROOT))
from oracle import MAX, SCALARS, ContractViolation, Parser, Program, Trap
from ruex import Compiler


class Different(Exception):
    """A concrete disagreement between implementations."""


def encode(data):
    # Keep JSON 0 distinct from false, including in comparisons of ASTs.
    return json.dumps(data, sort_keys=True, separators=(",", ":"), allow_nan=False).encode()


def digest(data):
    return sha256(data).hexdigest()


def spec_digest():
    files = [HERE/name for name in ("lean-toolchain", "lakefile.toml", "lake-manifest.json",
                                     "Main.lean", "RueFlow.lean")]
    files += list((HERE / "RueFlow").glob("*.lean"))
    files.append(LUMA)
    return digest(encode({str(p.relative_to(ROOT)): digest(p.read_bytes()) for p in files}))


def build(law=None):
    proc = subprocess.run(["lake", "build"], cwd=HERE, capture_output=True, timeout=240)
    if proc.returncode:
        raise RuntimeError((proc.stdout + proc.stderr)[-1600:].decode(errors="replace"))

    if law == "luma":
        subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", LUMA], cwd=HERE,
                       check=True, timeout=90, stdout=sys.stderr)


def term(node, lower):
    """Translate the independent source parse. Keep short-circuit syntax in
    one run and compare its branch expansion with the checked Rue tree in another.
    """
    if isinstance(node, bytes):
        return list(node)
    if isinstance(node, list):
        return [term(item, lower) for item in node]
    if not isinstance(node, tuple):
        return node
    tag, *parts = node
    # A mutation stores its index and value as an operand pair, not an AST node.
    if tag in ("push", "set"):
        parts[1] = list(parts[1])
    if tag in ("len", "index", "count"):
        if parts[0][0] != "name":
            raise ValueError("expected named collection")
        parts[0] = parts[0][1]
    if lower:
        if tag == "literal":
            tag, parts = "array", ["u8", [("cast", "u8", ("number", b)) for b in parts[0]]]
        elif tag == "!":
            tag, parts = "if", [parts[0], ("bool", False), ("bool", True)]
        elif tag == "&&":
            tag, parts = "if", [*parts, ("bool", False)]
        elif tag == "||":
            tag, parts = "if", [parts[0], ("bool", True), parts[1]]
        if tag == "if":
            for i in (1, 2):
                if parts[i][0] != "block":
                    parts[i] = ("block", [], parts[i])
    return [tag, *(term(item, lower) for item in parts)]


def definitions(program, *, lower=False):
    if program.specs or program.enums or program.records:
        raise ValueError("the flow model excludes embedded specs, enums and records")
    result = []
    for name, f in program.functions.items():
        if f.type_parameter or f.result_type not in SCALARS:
            raise ValueError("expected monomorphic functions with scalar results")
        if any(type(n) is not int for _, n in f.ensures):
            raise ValueError("the flow model excludes relative length postconditions")
        bounds = []
        for arg, ty in f.params.items():
            if ty in SCALARS:
                bounds.append(Parser.interval(ty, [(op,n) for p,op,n in f.requires if p == arg]))
            elif ty.startswith("[") and ty.endswith("]") and ty[1:-1] in SCALARS:
                bounds.append((0, MAX))
            else:
                raise ValueError(f"unsupported parameter type {ty}")
        result.append(dict(name=name, params=list(f.params.items()), result=f.result_type,
                           requires=bounds, ensures=Parser.interval(f.result_type, f.ensures),
                           bang=f.bang, console=f.console, body=term(f.body, lower)))
    return result


def run_lean(functions, entry, rows, law=None):
    if not rows:
        raise ValueError("choose at least one input")
    request = dict(functions=functions, entry=entry, inputs=rows)
    if law:
        request["law"] = law
    run = subprocess.run([HERE/".lake/build/bin/rue-flow"], input=encode(request),
                         capture_output=True, timeout=60)
    if run.returncode or run.stderr:
        raise ValueError(f"Lean declined the request: {run.stderr[:400].decode(errors='replace')}")
    reply = json.loads(run.stdout)
    if reply.get("law") != law:
        raise Different("missing requested law check")
    results = reply["results"]
    if len(results) != len(rows):
        raise Different("wrong number of Lean results")
    for result in results:
        if result.get("error") in ("type", "budget"):
            raise ValueError(f"Lean evaluation stopped: {result['error']}")
    return results


def run_python(program, entry, row):
    out = bytearray()
    options = dict(emit=lambda n: out.extend(f"{n}\n".encode()), write=out.extend, fuel=200000)
    if entry == "main" and program.is_stream:
        if len(row) != 1 or any(type(b) is not int or b < 0 or b > 255 for b in row[0]):
            raise ValueError("main needs a single slice containing stdin bytes")
        options["input_bytes"] = bytes(row[0])
        row = ()
    try:
        value = program.run(entry, *row, **options)
        return dict(value=int(value), output=list(out))
    except Trap as exc:
        message = str(exc)
        if "zero divisor" in message:
            fault = "remainder by zero" if " % " in message else "division by zero"
        elif "out of bounds" in message:
            fault = "out of bounds"
        elif "writing byte" in message:
            fault = "byte out of range"
        elif "overflow" in message:
            fault = "overflow"
        else:
            raise
    except ContractViolation as exc:
        message = str(exc)
        if "invariant" in message:
            fault = "invariant"
        elif "requires" in message:
            fault = "precondition"
        elif "ensures" in message:
            fault = "postcondition"
        else:
            raise
    return dict(error=fault, output=list(out))


def compiler_export(compiler, source, lowered):
    offered = json.loads(compiler.request("flow", source))
    if encode(offered) != encode({"functions": lowered}):
        for f, expected in zip(offered.get("functions", []), lowered):
            for key, value in expected.items():
                if encode(f.get(key)) != encode(value):
                    raise Different(f"compiler and independent parser disagree on {expected['name']}.{key}")
        raise Different("unexpected functions or fields in compiler export")
    return offered["functions"]


def runtime_result(result, stream):
    out = bytes(result["output"])
    if "error" in result:
        message = {"overflow": "integer overflow", "byte out of range": "integer overflow",
                   "remainder by zero": "division by zero", "division by zero": "division by zero",
                   "out of bounds": "index out of bounds"}.get(result["error"])
        if not message:
            raise Different(f"unexpected contract failure in checked code: {result}")
        return 101, out, f"error: {message}\n".encode()
    n = result["value"]
    if stream:
        return n if n <= 255 else 1, out, b""
    return 0, out + f"{n}\n".encode(), b""


def compare(program, entry, rows, *, compiler=None, source=None, law=None):
    direct, lowered = definitions(program), definitions(program, lower=True)
    if compiler:
        lowered = compiler_export(compiler, source, lowered)
    selected = next((fn for fn in direct if fn["name"] == entry), None)
    if not selected:
        raise ValueError(f"unknown function {entry}")
    for row in rows:
        if len(row) != len(selected["params"]):
            raise ValueError("wrong input arity")
        for value, (_, ty), (lo, hi) in zip(row, selected["params"], selected["requires"]):
            if ty in SCALARS:
                if type(value) is not int or not lo <= value <= hi:
                    raise ValueError(f"input outside {ty} domain [{lo}, {hi}]")
            elif not isinstance(value, list) or any(type(v) is not int or not 0 <= v <= SCALARS[ty[1:-1]]
                                                    for v in value):
                raise ValueError(f"expected a slice of {ty[1:-1]}")
    results = run_lean(direct, entry, rows, law)
    branches = run_lean(lowered, entry, rows)
    for i, (row, expected, compiled) in enumerate(zip(rows, results, branches)):
        actual = run_python(program, entry, row)
        if actual != expected or compiled != expected:
            raise Different(f"case {i} {str(row)[:120]}: Lean {str(expected)[:160]}, "
                            f"branches {str(compiled)[:160]}, Python {str(actual)[:160]}")
        if expected.get("error") in ("invariant", "precondition", "postcondition"):
            raise Different(f"case {i} violates a contract: {expected['error']}")
        if "error" in expected and program.functions[entry].no_panic:
            raise Different(f"case {i} panics despite no_panic: {expected['error']}")
    return results


def native_main(compiler, source, program, rows, results):
    for backend in ("obj", "x64"):
        binary = compiler.work / f"flow-{backend}"
        compiler.build(source, binary, backend)
        for i, (row, result) in enumerate(zip(rows, results)):
            want = runtime_result(result, program.is_stream)
            stdin = bytes(row[0]) if program.is_stream else b""
            run = subprocess.run([binary], input=stdin, capture_output=True, timeout=5)
            if (run.returncode, run.stdout, run.stderr) != want:
                raise Different(f"{backend} differs at case {i}: expected {str(want)[:160]}, "
                                f"got {run.returncode}, {run.stdout[:100]!r}, {run.stderr[:100]!r}")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path)
    cli.add_argument("--entry", default="main")
    cli.add_argument("--law", choices=("contains_zero", "luma"), help="also check the exact formal definition")
    cli.add_argument("--frontend", type=Path, help="also compare the native AST and run main on ELF and assembly")
    inputs = cli.add_mutually_exclusive_group()
    inputs.add_argument("--hex", type=bytes.fromhex, help="standard input as hexadecimal bytes")
    inputs.add_argument("--args", type=json.loads, help="JSON argument array. Use 0/1 for bool")
    args = cli.parse_args()
    try:
        raw = args.source.read_bytes()
        program = Program(raw.decode("utf-8"))
        if args.hex is not None and (not program.is_stream or args.entry != "main"):
            raise ValueError("--hex requires a stream main")
        row = args.args if args.args is not None else []
        if args.args is None and args.entry == "main" and program.is_stream:
            row = [list(args.hex or b"")]
        if not isinstance(row, list):
            raise ValueError("--args must be a JSON array")
        build(args.law)
        with tempfile.TemporaryDirectory(prefix="flow-") as temp:
            src = Path(temp)/"snapshot.ruex"
            src.write_bytes(raw)
            native = Compiler(temp, args.frontend) if args.frontend else None
            answers = compare(program, args.entry, [row], compiler=native, source=src, law=args.law)
            executed = native is not None and args.entry == "main"
            if executed:
                native_main(native, src, program, [row], answers)
            print(json.dumps(dict(status="equal", entry=args.entry, law=args.law, source_sha256=digest(raw),
                                  spec_sha256=spec_digest(), compiler_export=native is not None,
                                  native_main=executed, result=answers[0]), indent=2))
        return 0
    except Different as error:
        print(json.dumps(dict(status="different", reason=str(error))))
        return 3
    except (ValueError, RuntimeError, ArithmeticError, OSError, SystemExit,
            subprocess.SubprocessError) as error:
        print(json.dumps(dict(status="inconclusive", reason=str(error))))
        return 2


if __name__ == "__main__":
    sys.exit(main())
