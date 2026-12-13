"""Compare Rue's ordinal against datetime.date over the full calendar rectangle.

Runs native code locally. Supply only trusted compilers and a previously
validated --object. The sweep tests behavior and does not validate a proof.
Each input is a 1 byte followed by little-endian year, month and day words.
Each result is a little-endian 64-bit ordinal or zero for an invalid date.
"""
import argparse
from array import array
from datetime import date
from hashlib import sha256
from itertools import islice, product
import json
from pathlib import Path
import struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
CONTRACTS = HERE.parents[1]
sys.path.insert(0, str(CONTRACTS))
from ruex import Compiler

MAX = 2**64 - 1
RECTANGLE = 9999 * 12 * 31
BATCH = 65536
FRAME = struct.Struct("<BQQQ")  # formal/points.c, with one tag per row


def cases():
    yield from product(range(1, 10000), range(1, 13), range(1, 32))
    # Try zero, just past the upper limits, mixed invalid components and
    # words that would turn into a valid date if narrowed to 16 or 32 bits.
    outside = (2**16 + 1, 2**32 + 1, 2**63, 2**63 + 1, MAX)
    years = (0, 1, 1900, 2000, 9999, 10000, *outside)
    months = (0, 1, 2, 12, 13, *outside)
    days = (0, 1, 28, 29, 31, 32, *outside)
    for y, m, d in product(years, months, days):
        if not (1 <= y <= 9999 and 1 <= m <= 12 and 1 <= d <= 31):
            yield y, m, d


def compile_runners(work, source, args):
    options = ["-std=c11", "-O2", "-DARITY=3", CONTRACTS / "formal/points.c"]
    runners = {}
    for name, frontend, backend in (("native-obj", args.frontend, "obj"),
                                    ("native-asm", args.frontend, "x64"),
                                    ("seed-asm", args.seed, "x64")):
        if frontend is None:
            continue
        compiler = Compiler(work, frontend, verification_backend=backend)
        sig = compiler.interface(source).get("ordinal", {})
        if (not sig.get("no_panic") or sig.get("requires") != [[0, MAX]] * 3
                or sig.get("types") or sig.get("effects") or sig.get("capabilities")):
            raise ValueError("ordinal must accept all u64 triples without effects or panic")
        runners[name] = work / name
        compiler.link_harness(source, runners[name], options, "ordinal")

    if args.object is not None:
        obj = work / "supplied.o"
        obj.write_bytes(args.object.read_bytes())
        runners["supplied-object"] = work / "supplied"
        subprocess.run(["cc", *options, HERE / "sweep.c", obj, "-o", runners["supplied-object"]],
                       check=True, timeout=30)
    return runners


def sweep(work, args):
    Compiler.require_x64()
    source = work / "ordinal.ruex"
    source.write_bytes((HERE / "ordinal.ruex").read_bytes())
    runners = compile_runners(work, source, args)
    report = {"source_sha256": sha256(source.read_bytes()).hexdigest(),
              "object_sha256": sha256((work / "supplied.o").read_bytes()).hexdigest()
              if args.object else None,
              "skipped": [name for name in ("seed-asm", "supplied-object") if name not in runners]}
    hashes = {name: sha256() for name in ("datetime", *runners)}
    inputs = sha256()
    total = valid = 0
    triples = cases()
    while True:
        data = bytearray()
        expected = array("Q")
        for y, m, d in islice(triples, BATCH):
            data.extend(FRAME.pack(1, y, m, d))
            try:
                day = date(y, m, d).toordinal()
            except (ValueError, OverflowError):
                day = 0  # C-backed datetime also rejects oversized integers.
            expected.append(day)
        if not expected:
            break
        inputs.update(data)
        hashes["datetime"].update(expected)
        valid += len(expected) - expected.count(0)
        target = expected.tobytes()
        errors = []
        for name, binary in runners.items():
            run = subprocess.run([binary], input=data, capture_output=True, timeout=15)
            failed_call = (name == "supplied-object" and run.returncode == 3
                           and run.stderr.startswith(b"rue_checked returned ")
                           and len(run.stdout) % 8 == 0 and len(run.stdout) < len(target))
            if failed_call:
                errors.append((len(run.stdout) // 8, name, run.stderr.decode().strip()))
            elif run.returncode or run.stderr or len(run.stdout) != len(target):
                raise RuntimeError(f"{name} after {total} cases, exit {run.returncode}, "
                                   f"{len(run.stdout)} of {len(target)} bytes, stderr {run.stderr[:300]!r}")
            if run.stdout != target:
                for i, actual in enumerate(array("Q", run.stdout)):
                    if actual != expected[i]:
                        errors.append((i, name, actual))
                        break
            hashes[name].update(run.stdout)
        if errors:
            i, name, actual = min(errors, key=lambda failure: failure[0])
            triple = FRAME.unpack_from(data, i * FRAME.size)[1:]
            return dict(report, status="different", engine=name, first={
                "index": total + i, "args": triple, "expected": expected[i], "actual": actual})
        total += len(expected)
    if total <= RECTANGLE or valid != date.max.toordinal():
        raise RuntimeError("calendar coverage check failed")
    return dict(report, status="equal", cases=total, rectangle=RECTANGLE, valid_dates=valid,
                invalid_in_rectangle=RECTANGLE - valid, outside=total - RECTANGLE,
                inputs_sha256=inputs.hexdigest(),
                results_sha256={name: h.hexdigest() for name, h in hashes.items()})


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", required=True, type=Path)
    cli.add_argument("--seed", type=Path)
    cli.add_argument("--object", type=Path, help="trusted, validated x86-64 object exporting rue_checked")
    args = cli.parse_args()
    try:
        with tempfile.TemporaryDirectory(prefix="ordinal-") as tmp:
            result = sweep(Path(tmp), args)
    except (OSError, RuntimeError, ValueError, subprocess.SubprocessError, SystemExit) as error:
        result = {"status": "inconclusive", "reason": str(error)}
    print(json.dumps(result, indent=2))
    return {"equal": 0, "inconclusive": 2, "different": 3}[result["status"]]


if __name__ == "__main__":
    raise SystemExit(main())
