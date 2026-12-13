"""Compare typed aggregate programs, logical values and packed layouts with Lean."""
import argparse
from itertools import zip_longest
import json
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT))
from formal.flow.check import Different, digest, encode, native_main, term
from oracle import MAX, SCALARS, ContractViolation, Parser, Program, Record, Trap, Variant
from ruex import Compiler


def spec_digest():
    files = [HERE / 'examples/sample.json', HERE / 'examples/observe.json']
    for folder, library in [(HERE, "RueData"), (HERE.parent / "flow", "RueFlow")]:
        files.extend(folder / name for name in ("lean-toolchain", "lakefile.toml", "lake-manifest.json",
                                                "Main.lean", library + ".lean"))
        files.extend((folder / library).glob("*.lean"))
    return digest(encode({str(p.relative_to(ROOT)): digest(p.read_bytes()) for p in files}))


def build():
    proc = subprocess.run(["lake", "build"], cwd=HERE, capture_output=True, timeout=240)
    if proc.returncode:
        raise RuntimeError((proc.stdout + proc.stderr)[-1600:].decode(errors="replace"))


def normalize(node):
    """Preserve source arm order while turning the oracle's pattern table into JSON."""
    if isinstance(node, dict):
        return [[tag, binder, normalize(body)] for tag, (binder, body) in node.items()]
    if isinstance(node, list):
        return [normalize(x) for x in node]
    if isinstance(node, tuple):
        return tuple(normalize(x) for x in node)
    return node


def bounds(ty, predicates):
    if ty is not None:
        ty = ty.removeprefix("&")
    if ty in SCALARS:
        return Parser.interval(ty, predicates)
    if predicates:
        raise ValueError("non-scalar bound")
    return 0, MAX


def definitions(program, *, lower=False):
    if program.specs:
        raise ValueError("the data model excludes embedded specs")
    types = []
    for name in program.widths:
        record = name in program.records
        table = program.records[name] if record else program.enums[name]
        members = [[field, ty, *bounds(ty, [bound] if bound else [])]
                   for field, (ty, bound) in table.items()]
        types.append(["struct" if record else "enum", name, members])
    functions = []
    for name, f in program.functions.items():
        if f.type_parameter or any(t.startswith("Buffer<") for t in f.params.values()):
            raise ValueError("the data model excludes generics and inout")
        if any(type(n) is not int for _, n in f.ensures):
            raise ValueError("the data model excludes relative length postconditions")
        requires = [bounds(ty, [(op, n) for p, op, n in f.requires if p == arg])
                    for arg, ty in f.params.items()]
        functions.append(dict(name=name, params=list(f.params.items()), result=f.result_type,
                              requires=requires, ensures=bounds(f.result_type, f.ensures),
                              bang=f.bang, console=f.console, body=term(normalize(f.body), lower)))
    return dict(types=types, functions=functions)


def layout_table(program):
    """Compute the byte width of each logical word, independently of the backend."""
    table = {None: [], "bool": [1], "u8": [1], "u16": [2], "u32": [4], "u64": [8]}
    for name, words in program.widths.items():
        if name in program.records:
            table[name] = [width for ty, _ in program.records[name].values() for width in table[ty]]
        else:
            payloads = [table[ty] for ty, _ in program.enums[name].values()]
            table[name] = [1] + [max(slot) for slot in zip_longest(*payloads, fillvalue=0)]
        if len(table[name]) != words:
            raise Different(f"layout of {name} disagrees with its declared word count")
    return table


def layouts(program):
    table = layout_table(program)
    return [table[name] for name in program.widths]


def words(program, value):
    if isinstance(value, Record):
        return [n for field in value.values for n in words(program, field)]
    if isinstance(value, Variant):
        tag = list(program.enums[value.name]).index(value.tag)
        active = [tag] + ([] if value.payload is None else words(program, value.payload))
        return active + [0] * (program.widths[value.name] - len(active))
    return [int(value)]


def pack(program, layout, value):
    # Widths come from the enclosing layout. A smaller payload occupying a
    # wider variant slot is zero-extended before the next slot begins.
    slots = words(program, value)
    if len(slots) != len(layout):
        raise Different("wrong number of logical result words")
    return [byte for n, width in zip(slots, layout) for byte in n.to_bytes(width, "little")]


def encode_value(value):
    if isinstance(value, Record):
        return ["record", value.name, [encode_value(v) for v in value.values]]
    if isinstance(value, Variant):
        payload = None if value.payload is None else encode_value(value.payload)
        return ["variant", value.name, value.tag, payload]
    return int(value)


def decode_value(program, ty, value):
    if ty is None and value is None:
        return None
    if ty is not None:
        ty = ty.removeprefix("&")
    if ty in SCALARS:
        if type(value) is not int or not 0 <= value <= SCALARS[ty]:
            raise ValueError(f"expected a number in the domain of {ty}")
        return value
    if isinstance(value, list) and ty is not None:
        if ty.startswith("["):
            return [decode_value(program, ty[1:-1], item) for item in value]
        if ty in program.records and len(value) == 3 and value[:2] == ["record", ty]:
            fields = program.records[ty]
            xs = value[2]
            if isinstance(xs, list) and len(xs) == len(fields):
                return Record(ty, tuple(decode_value(program, t, x)
                                        for (t, _), x in zip(fields.values(), xs)))
        if ty in program.enums and len(value) == 4 and value[:2] == ["variant", ty]:
            tag = value[2]
            if isinstance(tag, str) and tag in program.enums[ty]:
                return Variant(ty, tag, decode_value(program, program.enums[ty][tag][0], value[3]))
    raise ValueError(f"invalid argument for {ty or 'a payload-free variant'}")


def run_lean(defs, entry, rows):
    if not rows:
        raise ValueError("choose at least one input")
    request = dict(defs, entry=entry, inputs=rows)
    proc = subprocess.run([HERE / ".lake/build/bin/rue-data"], input=encode(request),
                          capture_output=True, timeout=60)
    if proc.returncode or proc.stderr:
        raise ValueError(f"Lean declined the request: {proc.stderr[:400].decode(errors='replace')}")
    reply = json.loads(proc.stdout)
    if (not isinstance(reply, dict) or not isinstance(reply.get("results"), list)
            or len(reply["results"]) != len(rows) or any(not isinstance(r, dict) for r in reply["results"])):
        raise Different("malformed Lean result batch")
    for result in reply["results"]:
        if result.get("error") in ("type", "budget"):
            raise ValueError(f"Lean evaluation stopped: {result['error']}")
    return reply


def run_python(program, entry, row, layout):
    out = bytearray()
    options = dict(emit=lambda n: out.extend(f"{n}\n".encode()), write=out.extend, fuel=200000)
    if entry == "main" and program.is_stream:
        if any(b > 255 for b in row[0]):
            raise ValueError("stream main requires byte input")
        options["input_bytes"] = bytes(row[0])
        row = ()
    try:
        value = program.run(entry, *row, **options)
        return dict(value=encode_value(value), output=list(out), packed=pack(program, layout, value))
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
        if "invariant" in message or "." in message.partition(" requires ")[0]:
            fault = "invariant"
        elif "requires" in message:
            fault = "precondition"
        elif "ensures" in message:
            fault = "postcondition"
        else:
            raise
    return dict(error=fault, output=list(out))


def compiler_export(compiler, source, lowered, expected_layouts):
    offered = json.loads(compiler.request("data", source))
    expected = dict(lowered, layouts=expected_layouts)
    if not isinstance(offered, dict):
        raise Different("expected a compiler export object")
    if encode(offered) != encode(expected):
        for key, items in expected.items():
            if encode(items) != encode(offered.get(key)):
                raise Different(f"compiler and independent parser disagree on {key}")
        raise Different("unexpected fields in compiler export")
    return dict(types=offered["types"], functions=offered["functions"])


def compare(program, entry, rows, *, compiler=None, source=None):
    direct, lowered = definitions(program), definitions(program, lower=True)
    table = layout_table(program)
    expected_layouts = [table[name] for name in program.widths]
    if compiler:
        lowered = compiler_export(compiler, source, lowered, expected_layouts)
    selected = next((fn for fn in direct["functions"] if fn["name"] == entry), None)
    if not selected:
        raise ValueError(f"unknown function {entry}")
    decoded = []
    for row in rows:
        if not isinstance(row, (list, tuple)) or len(row) != len(selected["params"]):
            raise ValueError("wrong input arity")
        args = []
        for value, (_, ty), (lo, hi) in zip(row, selected["params"], selected["requires"]):
            args.append(decode_value(program, ty, value))
            if ty.removeprefix("&") in SCALARS and not lo <= value <= hi:
                raise ValueError(f"input outside {ty} domain [{lo}, {hi}]")
        decoded.append(args)
    original = run_lean(direct, entry, rows)
    branches = run_lean(lowered, entry, rows)
    for reply in (original, branches):
        if encode(reply.get("layouts")) != encode(expected_layouts):
            raise Different("Lean and independent parser disagree on packed layouts")
    layout = table[selected["result"]]
    for i, (row, expected, compiled) in enumerate(zip(decoded, original["results"], branches["results"])):
        actual = run_python(program, entry, row, layout)
        if encode(actual) != encode(expected) or encode(compiled) != encode(expected):
            raise Different(f"case {i} {str(row)[:120]}: Lean {str(expected)[:240]}, "
                            f"branches {str(compiled)[:240]}, Python {str(actual)[:240]}")
        if expected.get("error") in ("invariant", "precondition", "postcondition"):
            raise Different(f"case {i} violates a contract: {expected['error']}")
        if "error" in expected and program.functions[entry].no_panic:
            raise Different(f"case {i} panics despite no_panic: {expected['error']}")
    return original["results"]


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path)
    cli.add_argument("--entry", default="main")
    cli.add_argument("--frontend", type=Path, help="compare the compiler's data export and run main")
    inputs = cli.add_mutually_exclusive_group()
    inputs.add_argument("--hex", type=bytes.fromhex, help="standard input as hexadecimal bytes")
    inputs.add_argument("--args", type=json.loads, help="JSON argument array, 0/1 for bool")
    args = cli.parse_args()
    try:
        raw = args.source.read_bytes()
        program = Program(raw.decode("utf-8"))
        stream = program.is_stream and args.entry == "main"
        if args.hex is not None and not stream:
            raise ValueError("--hex requires a stream main")
        row = args.args if args.args is not None else ([list(args.hex or b"")] if stream else [])
        if not isinstance(row, list):
            raise ValueError("--args must be a JSON array")
        build()
        with tempfile.TemporaryDirectory(prefix="data-") as temp:
            src = Path(temp) / "snapshot.ruex"
            src.write_bytes(raw)
            native = Compiler(temp, args.frontend) if args.frontend else None
            results = compare(program, args.entry, [row], compiler=native, source=src)
            executed = native is not None and args.entry == "main"
            if executed:
                native_main(native, src, program, [row], results)
            print(json.dumps(dict(status="equal", entry=args.entry, source_sha256=digest(raw),
                                  spec_sha256=spec_digest(), compiler_export=native is not None,
                                  native_main=executed, layouts=layouts(program), result=results[0]), indent=2))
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
