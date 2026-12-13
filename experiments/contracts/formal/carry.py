"""Produce or independently replay a proof-carrying scalar Rue program."""
import argparse
import json
from pathlib import Path
import struct
import subprocess
import tempfile

from bridge import (HERE, LAWS, REFERENCE, Mismatch, certificate, digest, extract,
                    independent, replay, run_lean, wire)
from gold import build_lean, compare, inputs, spec_digest
from oracle import MAX, MAX_INPUT, Program
from ruex import Compiler
from word_x64 import MAX_PLAN_BYTES, arithmetic_sites, assembly

SCHEMA = "rue.word.v1"
GUARDS = {"+": "overflow", "-": "underflow", "*": "overflow", "/": "zero divisor", "%": "zero divisor"}


def read_source(path):
    with path.open("rb") as f:
        raw = f.read(MAX_INPUT + 1)
    if len(raw) > MAX_INPUT:
        raise ValueError("source exceeds 16 MiB")
    return raw


def source_view(raw, name, law):
    """Only the independent parser is needed on the consumer side."""
    parsed = Program(raw.decode("utf-8"))
    if name not in parsed.functions:
        raise ValueError("function missing from the reviewed source")
    core = independent(parsed, name)
    spec = next((b for b in parsed.specs if b["function"] == name), None)
    if spec and "alphabet" in spec:
        raise ValueError("cannot use a stream specification for a scalar target")
    reference = None
    if law and spec:
        if law not in REFERENCE:
            raise ValueError("no reviewed embedded reference for this law")
        model = raw[spec["start"]:spec["end"]]
        reference = independent(Program(model.decode("utf-8")), name)
    return core, reference, spec


def candidate(native, snapshot, name):
    result = subprocess.run([native.frontend, "plan", snapshot, name], capture_output=True, timeout=15)
    if result.returncode or result.stderr:
        raise ValueError(f"compiler could not emit plan: {(result.stderr or result.stdout)[:300]!r}")
    if not 1 <= len(result.stdout) <= MAX_PLAN_BYTES:
        raise ValueError("plan size outside the supported range")
    return result.stdout


def package(raw, core, reference, law, plan, spec, work):
    """Reconstruct a complete package. Only locally generated text reaches Lean."""
    proof = certificate(core, law, reference, plan)
    replay(work, proof)
    ranges = core["requires"]
    sites = [dict(site, omitted_guard=GUARDS[site["op"]]) for site in arithmetic_sites(plan, ranges)]
    files = {"code.hex": (plan.hex() + "\n").encode(),
             "core.json": wire(core).encode(),
             "Proof.lean": proof.encode(),
             "native.s": assembly(plan, ranges).encode()}
    if reference is not None:
        files["reference.json"] = wire(reference).encode()
    manifest = {
        "schema": SCHEMA, "function": core["function"],
        "claim": law or "interval", "embedded_equivalence": reference is not None,
        "source_sha256": digest(raw), "spec_sha256": spec,
        "plan_bytes": len(plan), "plan_sha256": digest(plan),
        "arithmetic_sites": sites, "proof": "Replay.bytecode",
        "files": {k: digest(v) for k, v in files.items()},
    }
    files["claim.json"] = (json.dumps(manifest, indent=2, sort_keys=True) + "\n").encode()
    return files, manifest


def check_pins(source, spec, expect_source, expect_spec):
    if expect_source is not None and digest(source) != expect_source:
        raise Mismatch("source differs from the requested SHA-256")
    if expect_spec is not None and spec != expect_spec:
        raise Mismatch("Lean project differs from the requested SHA-256")


def checked_bytes(folder, name="code.hex"):
    path = folder / name
    if not path.is_file() or path.is_symlink():
        raise Mismatch(f"missing or linked {name}")
    with path.open("rb") as f:
        raw = f.read(2 * MAX_PLAN_BYTES + 2)
    if not 3 <= len(raw) <= 2 * MAX_PLAN_BYTES + 1:
        raise Mismatch("invalid plan size")
    try:
        data = bytes.fromhex(raw.decode("ascii"))
    except ValueError as exc:
        raise Mismatch("invalid plan hex") from exc
    if not data or (data.hex() + "\n").encode() != raw:
        raise Mismatch("noncanonical plan hex")
    return data


def match_package(folder, expected):
    if {p.name for p in folder.iterdir()} != set(expected):
        raise Mismatch("unexpected package contents for the requested claim")
    for name, data in expected.items():
        path = folder / name
        if path.is_symlink() or not path.is_file():
            raise Mismatch(f"expected a regular {name} file")
        with path.open("rb") as f:
            if f.read(len(data) + 1) != data:
                raise Mismatch(f"{name} differs from independent reconstruction")


def assemble(work, text):
    obj = work / "verified-input.o"
    subprocess.run(["cc", "-x", "assembler", "-c", "-", "-o", obj], input=text,
                   timeout=30, check=True)
    return obj


def verify(source, name, folder, *, law=None, output=None, expect_source=None, expect_spec=None):
    """No producing compiler, native execution or bundled scripts are needed."""
    raw, spec = read_source(source), spec_digest()
    check_pins(raw, spec, expect_source, expect_spec)
    if output is not None and output.parent.resolve() == folder.resolve():
        raise ValueError("write the native object outside the proof package")
    core, reference, _ = source_view(raw, name, law)
    plan = checked_bytes(folder)
    with tempfile.TemporaryDirectory(prefix="rue-verify-") as tmp:
        work = Path(tmp)
        files, manifest = package(raw, core, reference, law, plan, spec, work)
        match_package(folder, files)
        if spec_digest() != spec:
            raise RuntimeError("Lean project changed during replay")
        report = {"status": "verified", "scope": "decoded word plan", **manifest}
        if output is not None:
            Compiler.require_x64()
            # Never pass a file from the input package to the assembler.
            data = assemble(work, files["native.s"]).read_bytes()
            with output.open("xb") as f:
                f.write(data)
            report["unproved_native_object_sha256"] = digest(data)
        return report


def check_native(work, text, ranges, rows, answers):
    """Test the x86-64 translation and rejected inputs separately from bytecode proof."""
    obj = assemble(work, text)
    program = work / "word-points"
    subprocess.run(["cc", "-O2", "-std=c11", f"-DARITY={len(ranges)}", HERE / "word_points.c",
                    obj, "-o", program], check=True, timeout=30)
    frame = struct.Struct("<B" + "Q"*len(ranges))
    lower = [lo for lo, _ in ranges]
    cases = bytearray(frame.pack(2, *lower))
    invalid = 2 + bool(ranges)  # wrong arity, missing output, missing required inputs
    for i, (lo, hi) in enumerate(ranges):
        for bad in (lo-1, hi+1):
            if 0 <= bad <= MAX:
                args = lower.copy()
                args[i] = bad
                cases.extend(frame.pack(0, *args))
                invalid += 1
    for row in rows:
        cases.extend(frame.pack(1, *row))
    result = subprocess.run([program], input=cases, capture_output=True, timeout=15)
    if result.returncode or result.stderr or len(result.stdout) != 8*len(answers):
        raise Mismatch(f"native entry or output failed, exit {result.returncode}, {result.stderr[:120]!r}")
    for args, expected, (actual,) in zip(rows, answers, struct.iter_unpack("<Q", result.stdout)):
        if actual != expected:
            raise Mismatch(f"native result {actual} at {args}, expected {expected}")
    return invalid


def require_claim(core, law):
    answer = run_lean(core, [], law)
    if law and not answer["linked"]:
        raise ValueError("the reviewed law does not cover this expression")
    if not law and not answer["certified"]:
        raise ValueError("could not prove safety for the full input domain")


def build(source, name, folder, frontend, *, law=None, exhaustive=False, seed=None,
          expect_source=None, expect_spec=None):
    Compiler.require_x64()
    raw, spec = read_source(source), spec_digest()
    check_pins(raw, spec, expect_source, expect_spec)
    if folder.exists() or folder.is_symlink():
        raise ValueError("choose a new output directory")
    with tempfile.TemporaryDirectory(prefix="rue-produce-") as tmp:
        work = Path(tmp)
        snapshot = work / "source.ruex"
        snapshot.write_bytes(raw)
        native = Compiler(work, frontend)
        bootstrap = Compiler(work, seed) if seed else None
        compiler_hash = digest(native.frontend.read_bytes())
        core, parsed = extract(native, snapshot, name, bootstrap)
        _, reference, block = source_view(raw, name, law)
        require_claim(core, law)
        if reference is not None:
            model = work / "reference.ruex"
            model.write_bytes(raw[block["start"]:block["end"]])
            reviewed, _ = extract(native, model, name, bootstrap)
            if reviewed != reference:
                raise Mismatch("embedded reference export disagreement")
            require_claim(reference, REFERENCE[law])
        plan = candidate(native, snapshot, name)
        rows = inputs(core["requires"], exhaustive)
        files, manifest = package(raw, core, reference, law, plan, spec, work)
        result, engines, traps = compare(snapshot, core, parsed, rows, native, bootstrap, law, plan)
        if traps or result["counterexample"] is not None:
            raise Mismatch("executable semantics contradict the certificate")
        rejected = check_native(work, files["native.s"], core["requires"], rows, result["results"])
        if (spec_digest() != spec or digest(native.frontend.read_bytes()) != compiler_hash
                or snapshot.read_bytes() != raw):
            raise RuntimeError("verification inputs changed during build")
        folder.mkdir()
        for path, data in files.items():
            with (folder / path).open("xb") as f:
                f.write(data)
        return {"status": "built", "scope": "decoded word plan", **manifest,
                "compiler_sha256": compiler_hash, "tested": len(rows),
                "native_rejections": rejected, "engines": engines + ["lean-bytes", "word-x64"]}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    producer = modes.add_parser("build", help="compile, prove, compare and package a scalar function")
    consumer = modes.add_parser("verify", help="replay a package without using its compiler")
    for cli in (producer, consumer):
        cli.add_argument("source", type=Path)
        cli.add_argument("name", help="function in the source under review")
        cli.add_argument("folder", type=Path, help="proof package directory")
        cli.add_argument("--law", choices=LAWS, help="require this exact law instead of interval safety")
        cli.add_argument("--expect-source", help="require this reviewed source SHA-256")
        cli.add_argument("--expect-spec", help="require this reviewed Lean project SHA-256")
    producer.add_argument("--frontend", type=Path, required=True, help="self-hosted compiler with plan mode")
    producer.add_argument("--seed", type=Path, help="also compare seed assembly")
    producer.add_argument("--all", action="store_true", dest="exhaustive", help="test the entire small domain")
    consumer.add_argument("--object", type=Path, dest="output", help="also assemble to a new Linux x86-64 object")
    args = vars(parser.parse_args())
    mode = args.pop("mode")
    try:
        check_pins(read_source(args["source"]), spec_digest(), args["expect_source"], args["expect_spec"])
        build_lean()
        report = (build if mode == "build" else verify)(**args)
    except Mismatch as error:
        report = {"status": "different", "reason": str(error)}
    except (ValueError, OSError, RuntimeError, SystemExit, subprocess.SubprocessError) as error:
        report = {"status": "inconclusive", "reason": str(error)}
    print(json.dumps(report, indent=2))
    return {"built": 0, "verified": 0, "inconclusive": 2, "different": 3}[report["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
