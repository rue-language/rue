"""Rebuild the full experimental compiler via its independent native backend."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
from time import perf_counter

from native import NATIVE, sources
from ruex import Compiler

MODULES = (
    "model", "arena_types", "body_types", "verify_types", "assembly_types",
    "scan", "delimiters", "declarations", "arena", "module", "signature",
    "body", "resolve", "interval", "guard", "verify", "specs", "contracts",
    "asm_frame", "asm_plan", "asm_inventory", "asm_output", "asm_runtime",
    "asm_sequences", "asm_values", "asm_expr", "assembly", "diagnostic", "driver",
)


def source_bytes():
    return sources(MODULES)


def hash_bytes(data):
    return sha256(data).hexdigest()


def translate(compiler, source):
    process = subprocess.run([compiler.resolve()], input=source, capture_output=True, timeout=30)
    if process.returncode or not process.stdout or process.stderr:
        diagnostic = (process.stderr or process.stdout)[:600].decode(errors="replace")
        raise RuntimeError(f"{compiler.name} translation failed ({process.returncode}): {diagnostic}")
    return process.stdout


def adapter(path):
    subprocess.run(["cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", "-c",
                    NATIVE / "frontend.c", "-o", path], timeout=30, check=True)


def link(assembly, obj, binary):
    # File adapter compiled once. The only input that changes between
    # generations is the GNU assembly produced by that generation.
    subprocess.run(["cc", obj, "-x", "assembler", "-", "-o", binary],
                   input=assembly, check=True, timeout=60)


def build(compiler, out):
    compiler.require_x64()
    out = out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    source = source_bytes()
    files = ["compiler.ruex", "adapter.o", "report.json",
             *(name for n in (1, 2, 3) for name in (f"stage{n}", f"stage{n}.s"))]
    if out in (NATIVE, NATIVE.parent):
        raise RuntimeError("choose a distinct build directory")
    for name in files:
        path = out / name
        if path.is_symlink() or (path.exists() and (not path.is_file()
                              or path.stat().st_nlink > 1 or path.samefile(compiler.frontend))):
            raise RuntimeError(f"refusing to overwrite linked input or compiler: {path}")
    path = out / "compiler.ruex"
    path.write_bytes(source)
    times = {}

    def timed(label, fn, *args):
        start = perf_counter()
        value = fn(*args)
        times[label] = round((perf_counter() - start) * 1000, 2)
        return value

    obj = out / "adapter.o"
    timed("adapter", adapter, obj)
    assembly = timed("seed_translate", compiler.request, "asm", path).encode("ascii")
    seed_assembly = assembly
    # The initial translation is the only operation that needs a previous
    # compiler. All later compilers receive exactly the same bytes on stdin.
    for n in (1, 2, 3):
        stage = out / f"stage{n}"
        stage.with_suffix(".s").write_bytes(assembly)
        timed(f"stage{n}_link", link, assembly, obj, stage)
        generated = timed(f"stage{n}_translate", translate, stage, source)
        if n > 1 and generated != assembly:
            raise RuntimeError(f"stage {n} did not reproduce its own assembly")
        assembly = generated

    if (out / "stage2").read_bytes() != (out / "stage3").read_bytes():
        raise RuntimeError("stage 2 and 3 executables differ")
    final = out / "stage3"
    # Ensure each compiler also checked the same public contract for itself.
    checked = compiler.interface(path)
    for n in (1, 2, 3):
        current = Compiler(out, out / f"stage{n}")
        current.request("check", path)
        if current.interface(path) != checked:
            raise RuntimeError(f"stage {n} disagrees with its seed on its own declarations")
    report = {"source_bytes": len(source), "source_sha256": hash_bytes(source),
              "functions": len(checked), "no_panic_functions": sum(f["no_panic"] for f in checked.values()),
              "seed_assembly_bytes": len(seed_assembly), "assembly_bytes": len(assembly),
              "assembly_sha256": hash_bytes(assembly), "binary_sha256": hash_bytes(final.read_bytes()),
              "fixed_point": True, "compiler": str(final), "ms": times}
    (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    return report


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, help="existing seed or previous native compiler")
    cli.add_argument("--out", type=Path, required=True, help="build directory for the three generations")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(prefix="rue-rebuild-") as temp:
        report = build(Compiler(temp, args.frontend), args.out)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(1)
