"""Rebuild the Rue bootstrap compiler twice and require a byte-for-byte fixed point."""
import argparse
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from time import perf_counter

from ruex import Compiler, HERE


CORE = HERE / "bootstrap"
SOURCES = ("scan.ruex", "expr.ruex", "block.ruex", "compiler.ruex")


def emit(stage, source):
    """A failed translation can leave partial output. Never feed it to cc."""
    return subprocess.run([stage.resolve()], input=source, check=True, timeout=30,
                          stdout=subprocess.PIPE).stdout


def link(generated, output):
    # Use stdin for both stages so their input filenames are identical.
    subprocess.run(["cc", "-std=c11", "-pedantic-errors", "-O1", "-foptimize-sibling-calls", "-I..",
                    "-x", "c", "-", "-o", output.resolve()],
                   input=generated, cwd=CORE, check=True, timeout=60, stderr=subprocess.PIPE)


def compile_source(stage, source, output):
    generated = emit(stage, source)
    link(generated, output)
    return generated


def bootstrap(compiler, out, cross_check_host=False):
    """Start from the Rue frontend. Stage 1 uses direct x64, successors use C11."""
    out.mkdir(parents=True, exist_ok=True)
    source = b"\n".join((CORE / name).read_bytes() for name in SOURCES)
    path = out / "compiler.ruex"
    stages = [out / f"stage{i}" for i in (1, 2, 3)]
    # The concatenated file has the same name as one source module. A
    # mistaken --out bootstrap must never overwrite that module.
    artifacts = [path, *stages, *(stage.with_suffix(".c") for stage in stages[1:])]
    if cross_check_host:
        artifacts.append(out / "host")
    for target in artifacts:
        if target.is_symlink() or (target.exists() and any(
                target.samefile(CORE / name) for name in SOURCES)):
            raise RuntimeError(f"refusing to overwrite a source file or symlink: {target}")
    path.write_bytes(source)
    times = {}

    def timed(name, fn, *args):
        start = perf_counter()
        result = fn(*args)
        times[name] = round(1000 * (perf_counter() - start), 2)
        return result

    timed("stage1_build", compiler.build, path, stages[0], "x64")
    previous = None
    for i, stage in enumerate(stages, 1):
        generated = timed(f"stage{i}_emit", emit, stage, source)
        if not generated or (previous is not None and generated != previous):
            raise RuntimeError(f"stage {i} disagrees on generated C")
        if i < len(stages):
            stages[i].with_suffix(".c").write_bytes(generated)
            timed(f"stage{i + 1}_cc", link, generated, stages[i])
        previous = generated

    if stages[1].read_bytes() != stages[2].read_bytes():
        raise RuntimeError("stage 2 and 3 binaries differ")
    if cross_check_host:
        host = out / "host"
        timed("host_build", compiler.build, path, host, "host")
        if timed("host_emit", emit, host, source) != previous:
            raise RuntimeError("host compiler disagrees on generated C")

    return {
        "source_bytes": len(source),
        "source_sha256": hashlib.sha256(source).hexdigest(),
        "c_bytes": len(previous),
        "c_sha256": hashlib.sha256(previous).hexdigest(),
        "binary_sha256": hashlib.sha256(stages[2].read_bytes()).hexdigest(),
        "ms": times,
        "compiler": str(stages[2]),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path, help="reuse a built experimental Rue frontend")
    parser.add_argument("--out", "-o", type=Path, required=True,
                        help="directory for rebuild artifacts, or output binary with --stage")
    parser.add_argument("--stage", type=Path, help="compile using this standalone compiler")
    parser.add_argument("source", nargs="?", type=Path, help="bootstrap subset program for --stage")
    parser.add_argument("--cross-check-host", action="store_true",
                        help="also compare a compiler built through the host Rue lowering")
    args = parser.parse_args()
    if args.stage or args.source:
        if not args.stage or not args.source or args.frontend or args.cross_check_host:
            parser.error("standalone compilation requires --stage COMPILER SOURCE -o BINARY")
        if args.out.resolve() in (args.stage.resolve(), args.source.resolve()):
            parser.error("output must differ from the compiler and source")
        compile_source(args.stage, args.source.read_bytes(), args.out)
        return
    with tempfile.TemporaryDirectory(prefix="ruex-selfhost-") as work:
        compiler = Compiler(work, args.frontend)
        print(json.dumps(bootstrap(compiler, args.out, args.cross_check_host), indent=2))


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        if error.stderr:
            sys.stderr.buffer.write(error.stderr)
        sys.exit(f"{error.cmd[0]} failed with status {error.returncode}")
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        sys.exit(str(error))
