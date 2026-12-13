"""Build and independently replay an acyclic, proof-carrying Rue call graph."""
import argparse
from datetime import date
from itertools import product
import json
from pathlib import Path
import subprocess
import tempfile

from proof import HERE, LAWS, proof, require_symbols
import linked_x64
from bridge import Mismatch, canonical, digest, independent, replay, wire
from carry import (assemble, check_native, check_pins, checked_bytes, match_package, read_source)
from gold import compare_backend, inputs, interpret, spec_digest as scalar_digest
from oracle import MAX, Program
from ruex import Compiler

SCHEMA = "rue.link.v1"
CORE = ("function", "no_panic", "requires", "ensures", "body")


def spec_digest():
    paths = [HERE / name for name in ("RueLink.lean", "Main.lean", "lean-toolchain",
                                      "lakefile.toml", "lake-manifest.json")]
    project = {str(p.relative_to(HERE)): digest(p.read_bytes())
               for p in [*paths, *(HERE / "RueLink").glob("*.lean")]}
    return digest(canonical({"link": project, "scalar": scalar_digest()}))


def build_lean():
    r = subprocess.run(["lake", "build"], cwd=HERE, capture_output=True, timeout=240)
    if r.returncode:
        raise RuntimeError((r.stdout+r.stderr)[-1600:].decode(errors="replace"))


def calls(term):
    tag, *args = term
    if tag == "call":
        target, values = args
        yield target, len(values)
        children = values
    elif tag == "let":
        children = args
    elif tag in ("bin", "if"):
        children = args[1:]
    else:
        children = ()
    for child in children:
        yield from calls(child)


def closure(parsed, name):
    """Recover exactly the selected production definitions, including dead edges."""
    functions = list(parsed.functions)
    symbols = {symbol: i for i, symbol in enumerate(functions)}
    if name not in symbols:
        raise ValueError(f"unknown function {name}")
    units, active = {}, []

    def visit(i):
        if i in units:
            return
        if i in active:
            path = " -> ".join(functions[j] for j in active+[i])
            raise ValueError(f"recursive call cycle: {path}")
        if len(active)+len(units) >= linked_x64.MAX_UNITS:
            raise ValueError("too many reachable functions")
        symbol = functions[i]
        active.append(i)
        core = independent(parsed, symbol, symbols)
        if not core["no_panic"]:
            raise ValueError(f"{symbol} must be no_panic")
        if len(core["requires"]) > 64:
            raise ValueError("too many parameters")
        for target, arity in calls(core["body"]):
            if arity != len(parsed.functions[functions[target]].params):
                raise ValueError(f"wrong arity calling {functions[target]} from {symbol}")
            visit(target)
        active.pop()
        units[i] = dict(core, id=i)

    visit(symbols[name])
    return list(units.values())


def core_bytes(unit):
    return wire({key: unit[key] for key in CORE}).encode("ascii")


def compile_graph(native, seed, snapshot, units):
    interfaces = [c.interface(snapshot) for c in (native, seed) if c is not None]
    for u in units:
        name = u["function"]
        contract = {k: u[k] for k in CORE if k != "body"}
        for public in interfaces:
            declared = public.get(name, {}).copy()
            if canonical(declared) != canonical(contract):
                raise Mismatch(f"contract disagreement for {name}")
        for mode in ("call-core", "call-plan"):
            r = subprocess.run([native.frontend, mode, snapshot, name], capture_output=True, timeout=20)
            if r.returncode or r.stderr:
                raise ValueError(f"{mode} rejected {name}: {(r.stderr or r.stdout)[:200]!r}")
            if mode == "call-core":
                if r.stdout != core_bytes(u):
                    raise Mismatch(f"independent extraction disagrees for {name}")
            else:
                u["plan"] = r.stdout


def run_lean(units, rows):
    root = units[-1]["id"]
    request = {"root": root, "units": [dict(u, plan=list(u["plan"])) for u in units],
               "inputs": rows}
    run = subprocess.run([HERE/".lake/build/bin/rue-link"], input=canonical(request),
                         capture_output=True, timeout=60)
    if run.returncode or run.stderr:
        raise ValueError(f"Lean declined the graph: {run.stderr[:300].decode(errors='replace')}")
    reply = json.loads(run.stdout)
    results = reply.get("results")
    if (reply.get("root") != root or not isinstance(results, list) or len(results) != len(rows)
            or any(type(n) is not int or not 0 <= n <= MAX for n in results)):
        raise Mismatch("invalid executable specification output")
    return results


def test_rows(root, law, exhaustive):
    rows = inputs(root["requires"], exhaustive)
    if law == "calendar":
        # Plain random words overwhelmingly miss valid dates.
        years = [0, 1, 4, 100, 400, 1582, 1700, 1800, 1900, 1999, 2000, 2004, 2100,
                 2400, 9999, 10000, 2**32+1, MAX]
        rows = sorted(set(rows).union(product(years, range(14), (0, 1, 28, 29, 30, 31, 32))))
    return rows


def expected(law, args):
    if law == "calendar":
        try:
            return date(*args).toordinal()
        except (ValueError, OverflowError):
            return 0
    if law == "percentage":
        part, total = args
        return min(100, part * 100 // total) if total else 0
    raise ValueError("unknown behavioral law")


def compare_source(parsed, name, units, rows, law):
    answers = run_lean(units, rows)
    for args, n in zip(rows, answers):
        value = interpret(parsed, name, args)
        if type(value) is not int or value != n:
            raise Mismatch(f"source disagreement at {args}: interpreter {value}, Lean {n}")
        if law:
            want = expected(law, args)
            if want != n:
                raise Mismatch(f"{law} counterexample at {args}: expected {want}, actual {n}")
    return answers


def package(raw, units, law, project, work, received=None):
    root = units[-1]
    # Bound expansion and reject invalid call frames before kernel reduction.
    try:
        sites = linked_x64.sites(units, root["id"])
    except ValueError as error:
        if received is not None:
            raise Mismatch(f"invalid linked code: {error}") from error
        raise
    text = proof(units, law)
    if received is not None:
        offered = received / "Proof.lean"
        data = text.encode()
        if not offered.is_file() or offered.is_symlink():
            raise Mismatch("missing or linked certificate")
        with offered.open("rb") as f:
            if f.read(len(data)+1) != data:
                raise Mismatch("certificate differs from local reconstruction")
    try:
        replay(work, text, project=HERE)
    except Mismatch as error:
        # A proof tactic can fail even for an equivalent implementation.
        # Reserve 'different' for concrete disagreements and artifact changes.
        raise ValueError(f"could not establish the linked theorem: {error}") from error
    files = {"Proof.lean": text.encode(), "native.s": linked_x64.assembly(units, root["id"]).encode()}
    graph = []
    for u in units:
        i = u["id"]
        files[f"{i}.json"] = core_bytes(u)
        files[f"{i}.hex"] = (u["plan"].hex()+"\n").encode()
        graph.append({"id": i, "function": u["function"], "plan_bytes": len(u["plan"]),
                      "sites": sites[i]})
    claim = {"schema": SCHEMA, "entry": root["function"], "root": root["id"],
             "law": law or "interval", "source_sha256": digest(raw), "spec_sha256": project,
             "requires": root["requires"], "ensures": root["ensures"], "units": graph,
             "files": {k: digest(v) for k,v in files.items()}}
    files["claim.json"] = (json.dumps(claim, indent=2, sort_keys=True)+"\n").encode()
    summary = {k: v for k, v in claim.items() if k not in ("units", "files")}
    summary.update(scope="linked word programs", functions=len(units),
                   call_sites=sum(site["op"] == "call" for body in sites.values() for site in body),
                   code_bytes=sum(len(u["plan"]) for u in units),
                   package_sha256=digest(files["claim.json"]))
    return files, summary


def compose(source, name, folder, *, frontend=None, seed=None, law=None, output=None,
            exhaustive=False, expect_source=None, expect_spec=None):
    raw, spec = read_source(source), spec_digest()
    check_pins(raw, spec, expect_source, expect_spec)
    parsed = Program(raw.decode("utf-8"))
    units = closure(parsed, name)
    require_symbols(units, law)
    reachable = {u["function"] for u in units}
    if any(block["function"] in reachable for block in parsed.specs):
        raise ValueError("linked proofs do not yet support embedded Rue spec blocks on reachable functions")
    if output is not None and output.parent.resolve() == folder.resolve():
        raise ValueError("write the object outside the package")
    with tempfile.TemporaryDirectory(prefix="rue-link-") as tmp:
        work = Path(tmp)
        if frontend is None:
            for u in units:
                u["plan"] = checked_bytes(folder, f"{u['id']}.hex")
            files, report = package(raw, units, law, spec, work, received=folder)
            match_package(folder, files)
            if spec_digest() != spec:
                raise RuntimeError("Lean specification changed during replay")
            report.update(status="verified")
            if output is not None:
                Compiler.require_x64()
                obj = assemble(work, files["native.s"]).read_bytes()
                with output.open("xb") as f:
                    f.write(obj)
                report.update(unproved_native_object_sha256=digest(obj))
            return report

        Compiler.require_x64()
        if folder.exists() or folder.is_symlink():
            raise ValueError("choose a new package directory")
        snapshot = work/"source.ruex"
        snapshot.write_bytes(raw)
        native = Compiler(work, frontend)
        bootstrap = Compiler(work, seed) if seed else None
        compilers = [c for c in (native, bootstrap) if c is not None]
        hashes = [digest(c.frontend.read_bytes()) for c in compilers]
        compile_graph(native, bootstrap, snapshot, units)
        root = units[-1]
        rows = test_rows(root, law, exhaustive)
        answers = compare_source(parsed, name, units, rows, law)
        files, report = package(raw, units, law, spec, work)
        for label, c, backend in [("native-obj",native,"obj"), ("native-asm",native,"x64"),
                                  ("seed-asm",bootstrap,"x64")]:
            if c:
                c.verification_backend = backend
                compare_backend(c, label, snapshot, name, rows, answers)
        rejected = check_native(work, files["native.s"], root["requires"], rows, answers)
        if (spec_digest() != spec or hashes != [digest(c.frontend.read_bytes()) for c in compilers]
                or snapshot.read_bytes() != raw):
            raise RuntimeError("inputs changed during verification")
        folder.mkdir()
        for filename, data in files.items():
            with (folder/filename).open("xb") as f:
                f.write(data)
        report.update(status="built", compiler_sha256=hashes, tested=len(rows),
                      native_rejections=rejected, transcript_sha256=digest(canonical([rows,answers])))
        return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="mode", required=True)
    build = commands.add_parser("build", help="compile and certify the reachable functions")
    verify = commands.add_parser("verify", help="check a package without the producing compiler")
    for cli in (build, verify):
        cli.add_argument("source", type=Path)
        cli.add_argument("name")
        cli.add_argument("folder", type=Path)
        cli.add_argument("--law", choices=LAWS, help="require this behavioral law in addition to safety")
        cli.add_argument("--expect-source")
        cli.add_argument("--expect-spec")
    build.add_argument("--frontend", type=Path, required=True)
    build.add_argument("--seed", type=Path)
    build.add_argument("--all", dest="exhaustive", action="store_true")
    verify.add_argument("--object", dest="output", type=Path)
    args = vars(parser.parse_args())
    args.pop("mode")
    try:
        check_pins(read_source(args["source"]), spec_digest(), args["expect_source"], args["expect_spec"])
        build_lean()
        report = compose(**args)
    except Mismatch as error:
        report = {"status": "different", "reason": str(error)}
    except (OSError, ValueError, RuntimeError, SystemExit, subprocess.SubprocessError) as error:
        report = {"status": "inconclusive", "reason": str(error)}
    print(json.dumps(report, indent=2))
    return {"verified": 0, "built": 0, "inconclusive": 2, "different": 3}[report["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
