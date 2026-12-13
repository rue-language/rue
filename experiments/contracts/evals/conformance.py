"""Collect actual suite inputs and compare independent compiler implementations."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import rebuild
import testing
from ruex import Compiler


def collect(seed):
    # Observe file snapshots at the frontend boundary before temporary
    # test directories disappear. Programs can contain arbitrary raw bytes.
    programs = set()
    run = subprocess.run

    def trace(cmd, *args, **kwargs):
        if (isinstance(cmd, (list, tuple)) and len(cmd) >= 3
                and str(cmd[0]) == str(seed) and Path(cmd[2]).is_file()):
            programs.add(Path(cmd[2]).read_bytes())
        return run(cmd, *args, **kwargs)

    suite = unittest.TestLoader().discover(str(ROOT))
    with patch.object(testing, "frontend", lambda: seed), patch.object(subprocess, "run", trace):
        result = unittest.TextTestRunner().run(suite)
    if not result.wasSuccessful() or result.skipped:
        raise RuntimeError("the complete seed/bootstrap suite must pass before comparison")
    if not programs:
        raise RuntimeError("no programs were captured")
    return result.testsRun, programs


def check(compiler, mode, path):
    run = subprocess.run([compiler, mode, path], capture_output=True, timeout=20)
    if run.returncode not in (0, 1) or run.stderr or (run.returncode and not run.stdout.strip()):
        raise RuntimeError((compiler, mode, run.returncode, run.stdout[:256], run.stderr[:256]))
    if run.returncode:
        return None
    if mode == "specs":
        return json.loads(run.stdout)
    rows = [json.loads(line) for line in run.stdout.splitlines()]
    if mode == "instances":
        # Each compiler numbers native symbols locally. Preserve which
        # instances share a symbol across both numbering schemes.
        ids = {}
        for row in rows:
            row["native_body"] = ids.setdefault(row["native_body"], len(ids))
    return rows


def compare(seed, native, programs, path):
    accepted = rejected = 0
    corpus = sha256()
    for source in sorted(programs):
        corpus.update(sha256(source).digest())
        path.write_bytes(source)
        for mode in ("contracts", "specs", "instances"):
            old = check(seed, mode, path)
            new = check(native, mode, path)
            if old != new:
                raise RuntimeError(f"disagreement in {mode} for {sha256(source).hexdigest()}\n"
                                   f"{source[:500]!r}\nseed {str(old)[:200]}\nnative {str(new)[:200]}")
            if mode == "contracts":
                if old is None:
                    rejected += 1
                    break
                accepted += 1
            elif mode == "specs" and old is None:
                raise RuntimeError("missing spec metadata")
    if not accepted or not rejected:
        raise RuntimeError("expected both valid and invalid programs")
    return {"corpus_sha256": corpus.hexdigest(), "accepted": accepted, "rejected": rejected}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, help="built seed compiler")
    cli.add_argument("--object", action="store_true", help="use the ELF self-build")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp, args.frontend)
        work = Path(temp)
        build = rebuild.build(compiler, work / "native", objects=args.object)
        count, programs = collect(compiler.frontend)
        result = compare(compiler.frontend, build["compiler"], programs, work / "probe.ruex")
        print(json.dumps(dict(result, tests=count, native_sha256=build["binary_sha256"])))


if __name__ == "__main__":
    main()
