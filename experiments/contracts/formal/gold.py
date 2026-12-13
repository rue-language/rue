"""Replay a scalar contract or exact law in Lean and compare compiled behavior."""
import argparse
from itertools import product
import json
import math
from pathlib import Path
import random
import struct
import subprocess
import tempfile

from bridge import (HERE, LAWS, REFERENCE, Mismatch, canonical, certificate, digest,
                    extract, replay, run_lean, wire)
from oracle import ContractViolation, MAX, Trap
from ruex import Compiler

MAX_CASES = 100_000
MAX_TRAPS = 128


def inputs(ranges, exhaustive):
    if len(ranges) > 64:
        raise ValueError("at most 64 input words per case")
    size = math.prod(hi - lo + 1 for lo, hi in ranges)
    if exhaustive and size > MAX_CASES:
        raise ValueError(f"domain of {size} inputs exceeds {MAX_CASES} test cases")
    if exhaustive or size <= 256:
        return list(product(*(range(lo, hi + 1) for lo, hi in ranges)))
    edges = (0, 1, 2, 59, 60, 127, 128, 255, 256, 2**32-1, 2**32, 2**32+1,
             2**63-1, 2**63, MAX-1, MAX)
    lower, upper = [tuple(pair[i] for pair in ranges) for i in (0, 1)]
    rows = {lower, upper}
    if len(ranges) <= 2:
        points = [sorted({lo, hi, min(hi, lo+1), max(lo, hi-1),
                          *(x for x in edges if lo <= x <= hi)}) for lo, hi in ranges]
        rows.update(product(*points))
    rng = random.Random(20261213)
    for _ in range(256):
        rows.add(tuple(rng.randint(lo, hi) for lo, hi in ranges))
    return sorted(rows)


def interpret(program, name, args):
    try:
        return program.run(name, *args)
    except ContractViolation as error:
        raise Mismatch(f"interpreter contract violation at {args}: {error}") from error
    except Trap as error:
        if "zero divisor" in str(error):
            return "remainder by zero" if " % " in str(error) else "division by zero"
        if "overflow" in str(error):
            return "overflow"
        raise


def compare_backend(engine, label, source, name, rows, results):
    """Each predicted trap ends a process. All earlier output must survive."""
    binary = engine.work / label
    arity = len(rows[0])
    engine.link_harness(source, binary, ["-O2", "-std=c11", f"-DARITY={arity}", HERE / "points.c"], name)
    frame = struct.Struct("<B" + "Q" * arity)
    start = 0
    expected = bytearray()
    data = bytearray()
    for i, (args, want) in enumerate(zip(rows, results)):
        data.extend(frame.pack(1, *args))
        fault = type(want) is not int
        if not fault:
            expected.extend(struct.pack("<Q", want))
        if not fault and i + 1 < len(rows):
            continue
        status, error = 0, b""
        if fault:
            status = 101
            error = (b"error: integer overflow\n" if want == "overflow"
                     else b"error: division by zero\n")
        run = subprocess.run([binary], input=data, capture_output=True, timeout=10)
        if run.stdout != expected or (run.returncode, run.stderr) != (status, error):
            row = start
            for offset in range(0, min(len(run.stdout), len(expected)), 8):
                if run.stdout[offset:offset+8] != expected[offset:offset+8]:
                    break
                row += 1
            row = min(row, i)
            raise Mismatch(f"{label} disagrees at or after {rows[row]}, expected {results[row]}, "
                           f"exit {run.returncode}, stderr {run.stderr[:200]!r}")
        start = i + 1
        expected.clear()
        data.clear()


def build_lean():
    run = subprocess.run(["lake", "build"], cwd=HERE, capture_output=True, timeout=180)
    if run.returncode:
        raise RuntimeError((run.stdout + run.stderr)[-1600:].decode(errors="replace"))


def spec_digest():
    files = [HERE / "Main.lean", HERE / "RueGold.lean", *sorted((HERE / "RueGold").glob("*.lean")),
             HERE / "lean-toolchain", HERE / "lakefile.toml", HERE / "lake-manifest.json"]
    return digest(canonical({str(p.relative_to(HERE)): digest(p.read_bytes()) for p in files}))


def bridge_digest():
    files = [HERE / name for name in ("gold.py", "bridge.py", "points.c",
                                       "../oracle.py", "../ruex.py")]
    return digest(canonical({p.name: digest(p.read_bytes()) for p in files}))


def compare(snapshot, core, parsed, rows, native, bootstrap, law=None, plan=None):
    """Execute both Lean semantics and all selected compilers on the same vectors."""
    name = core["function"]
    result = run_lean(core, rows, law, plan)
    answers = result["results"]
    traps = sum(type(v) is not int for v in answers)
    if result["word_checks"] != len(rows) - traps:
        raise Mismatch("missing word arithmetic comparisons")
    if traps > MAX_TRAPS:
        raise ValueError(f"more than {MAX_TRAPS} separate panic processes per backend")
    for args, want in zip(rows, answers):
        got = interpret(parsed, name, args)
        if got != want or type(got) is not type(want):
            raise Mismatch(f"interpreter disagrees at {args}, Lean gave {want}, Python gave {got}")
        if core["no_panic"] and type(want) is not int:
            raise Mismatch(f"declared no_panic but input {args} triggered {want}")
    engines = ["lean", "lean-stack", "python"]
    for label, engine, backend in [("native-obj", native, "obj"), ("native-asm", native, "x64"),
                                   ("seed-asm", bootstrap, "x64")]:
        if engine is not None:
            engine.verification_backend = backend
            compare_backend(engine, label, snapshot, name, rows, answers)
            engines.append(label)
    return result, engines, traps


def check(source, name, frontend, seed=None, *, law=None, exhaustive=False, save=None,
          expect_spec=None):
    with tempfile.TemporaryDirectory(prefix="rue-gold-") as tmp:
        work = Path(tmp)
        snapshot = work / "input.ruex"
        snapshot.write_bytes(source.read_bytes())
        native = Compiler(work, frontend)
        native.require_x64()
        bootstrap = Compiler(work, seed) if seed else None
        binaries = [native.frontend] + ([bootstrap.frontend] if bootstrap else [])
        hashes = [digest(p.read_bytes()) for p in binaries]
        spec, bridge = spec_digest(), bridge_digest()
        if expect_spec is not None and spec != expect_spec:
            raise ValueError("Lean specification differs from the pinned SHA-256")
        core, parsed = extract(native, snapshot, name, bootstrap)
        rows = inputs(core["requires"], exhaustive)
        result, engines, traps = compare(snapshot, core, parsed, rows, native, bootstrap, law)
        answers = result["results"]
        selected = next((s for s in parsed.specs if s["function"] == name), None)
        domain = math.prod(hi - lo + 1 for lo, hi in core["requires"])
        report = {"function": name, "status": "inconclusive", "source_sha256": digest(snapshot.read_bytes()),
                  "core_sha256": digest(wire(core).encode()), "spec_sha256": spec,
                  "bridge_sha256": bridge, "compiler_sha256": hashes,
                  "embedded_spec": "outside interval claim" if selected else None,
                  "interval_certified": result["certified"],
                  "declared_no_panic": core["no_panic"], "law": law, "domain_size": domain,
                  "tested": len(rows), "traps": traps, "exhaustive": len(rows) == domain,
                  "word_checks": result["word_checks"],
                  "engines": engines, "transcript_sha256": digest(canonical([rows, answers]))}
        reference = None
        if law and selected:
            report["embedded_spec"] = "unproved"
            if law not in REFERENCE:
                report["reason"] = "no reviewed embedded reference for this law"
            else:
                model = work / "model.ruex"
                model.write_bytes(snapshot.read_bytes()[selected["start"]:selected["end"]])
                reference, other = extract(native, model, name, bootstrap)
                comparison, _, _ = compare(model, reference, other, rows, native, bootstrap, REFERENCE[law])
                report.update(reference_sha256=digest(model.read_bytes()),
                              reference_core_sha256=digest(wire(reference).encode()))
                if comparison["counterexample"] is not None:
                    report.update(status="different", first=comparison["counterexample"],
                                  reason="embedded specification disagrees with the law")
                elif not comparison["linked"]:
                    report["reason"] = "embedded specification changed, proof does not apply"
        if result["counterexample"] is not None:
            report.update(status="different", first=result["counterexample"],
                          reason="implementation disagrees with the law")
        elif law and not result["linked"]:
            report["reason"] = "core changed, so the existing law proof does not apply"
        elif not law and not result["certified"]:
            report["reason"] = "the verified interval checker could not establish this contract"
        elif "reason" not in report:
            proof = certificate(core, law, reference)
            replay(work, proof)
            if reference is not None:
                report["embedded_spec"] = "proved equivalent"
            report.update(status="proved", proof_sha256=digest(proof.encode()),
                          scope="extracted scalar expression and reference machine")
        if (spec_digest() != spec or bridge_digest() != bridge
                or [digest(p.read_bytes()) for p in binaries] != hashes):
            raise RuntimeError("specification, verification tools or compiler changed during the run")
        if save is not None and report["status"] == "proved":
            with save.open("x", encoding="utf-8") as stream:
                stream.write(proof)
        return report


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("source", type=Path)
    cli.add_argument("function")
    cli.add_argument("--frontend", required=True, type=Path, help="native compiler with core export")
    cli.add_argument("--seed", type=Path, help="also compare the bootstrap compiler")
    cli.add_argument("--law", choices=LAWS, help="require a specific reviewed behavioral law")
    cli.add_argument("--all", action="store_true", help="test the full domain, up to 100,000 cases")
    cli.add_argument("--proof", type=Path, help="save the replayed Lean theorem to a new file")
    cli.add_argument("--expect-spec", help="pin a previously reviewed Lean specification SHA-256")
    args = cli.parse_args()
    try:
        if args.expect_spec is not None and args.expect_spec != spec_digest():
            raise ValueError("Lean specification differs from the pinned SHA-256")
        build_lean()
        report = check(args.source, args.function, args.frontend, args.seed,
                       law=args.law, exhaustive=args.all, save=args.proof, expect_spec=args.expect_spec)
    except Mismatch as error:
        report = {"status": "different", "reason": str(error)}
    except (OSError, ValueError, RuntimeError, SystemExit, subprocess.SubprocessError) as error:
        report = {"status": "inconclusive", "reason": str(error)}
    print(json.dumps(report, indent=2))
    return {"proved": 0, "inconclusive": 2, "different": 3}[report["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
