"""Replay all embedded specifications from a single immutable input snapshot."""
from hashlib import sha256
import json
from pathlib import Path
import platform
import subprocess
import tempfile

import oracle
import verify
import verify_stream as streams
from verify import Inconclusive

ROOT = Path(__file__).resolve().parent
VERIFIER = ("evidence.py", "oracle.py", "ruex.py", "verify.py", "verify_stream.py",
            "sweep.c", "stream_sweep.c")


def digest(data):
    return sha256(data).hexdigest()


def fingerprint(obj):
    return digest(json.dumps(obj, sort_keys=True, separators=(",", ":")).encode("ascii"))


def commitment(snapshot, block):
    # Exclude absolute offsets so that editing the implementation never
    # changes the reviewed reference. Include the target and stream domain.
    desc = {k: v for k, v in block.items() if k not in ("start", "end")}
    desc["reference_sha256"] = digest(snapshot[block["start"]:block["end"]])
    return fingerprint(desc)


def split(compiler, path, snapshot):
    raw = json.loads(compiler.request("specs", path))
    end, blocks = oracle.split_specs(snapshot.decode("utf-8"))
    if raw != {"production_end": end, "specs": blocks}:
        raise Inconclusive("compiler and independent parser disagree on specification boundaries")
    return end, blocks


def inspect(compiler, source):
    """Include spec commitments in diff without running either program."""
    with tempfile.TemporaryDirectory(dir=compiler.work) as work:
        snapshot = source.read_bytes()
        path = Path(work) / "input.ruex"
        path.write_bytes(snapshot)
        interface = compiler.interface(path)
        if any(f.get("has_spec") for f in interface.values()):
            _, blocks = split(compiler, path, snapshot)
            for block in blocks:
                interface[block["function"]]["spec_sha256"] = commitment(snapshot, block)
        return interface


def limits():
    return {"specs_per_file": 8, "scalar_cases": verify.MAX_CASES,
            "stream_cases": streams.MAX_CASES, "stream_length": streams.MAX_LENGTH,
            "output_bytes_per_case": streams.MAX_OUTPUT,
            "output_bytes_per_stream_sweep": streams.MAX_TRANSCRIPT,
            "steps_per_oracle_call": oracle.Execution.fuel,
            "oracle_seconds_per_sweep": verify.ORACLE_SECONDS,
            "native_seconds_per_sweep": verify.NATIVE_SECONDS}


def run(compiler, source, expected=None):
    """A green report means every declared case completed on both engines."""
    report = {"schema": "rue.spec.v1", "status": "inconclusive", "checks": [],
              "platform": [platform.system(), platform.machine()],
              "scope": "declared finite inputs only", "limits": limits()}
    try:
        snapshot = source.read_bytes()
        report["source_sha256"] = digest(snapshot)
        report["frontend_sha256"] = digest(compiler.frontend.read_bytes())
        report["verifier_sha256"] = fingerprint({f: digest((ROOT / f).read_bytes()) for f in VERIFIER})
        with tempfile.TemporaryDirectory(dir=compiler.work) as temp:
            work = Path(temp)
            full = work / "file.ruex"
            full.write_bytes(snapshot)
            end, blocks = split(compiler, full, snapshot)
            if not blocks:
                raise Inconclusive("no executable specifications declared")
            production = snapshot[:end]
            report["production_sha256"] = digest(production)
            specs = {b["function"]: commitment(snapshot, b) for b in blocks}
            report["spec_set_sha256"] = fingerprint(specs)
            if expected is not None and expected != report["spec_set_sha256"]:
                raise Inconclusive("specification set differs from the expected digest")
            candidate = work / "program.ruex"
            candidate.write_bytes(production)
            for block in blocks:
                name = block["function"]
                check = {"function": name, "status": "inconclusive",
                         "spec_sha256": specs[name], "byte_range": [block["start"], block["end"]]}
                report["checks"].append(check)
                reference = work / "reference.ruex"
                reference.write_bytes(snapshot[block["start"]:block["end"]])
                if "alphabet" in block:
                    check.update(streams.compare_streams(compiler, candidate, reference,
                                                         bytes(block["alphabet"]), block["max_length"]))
                else:
                    check.update(verify.compare(compiler, candidate, reference, name, oracle=True))
            if digest(compiler.frontend.read_bytes()) != report["frontend_sha256"]:
                raise Inconclusive("compiler changed during verification")
            report["cases"] = sum(r["cases"] for r in report["checks"])
            report["status"] = "equal" if all(r["status"] == "equal" for r in report["checks"]) else "different"
    except (Inconclusive, oracle.SourceError, OSError, ValueError, subprocess.SubprocessError) as error:
        report["reason"] = str(error)
    except SystemExit as error:
        # Compiler.request reports the actual diagnostic on stderr.
        report["reason"] = f"frontend rejected the input or backend unavailable ({error})"
    return report
