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
    "model", "arena_types", "body_types", "verify_types", "assembly_types", "obj_types",
    "scan", "delimiters", "declarations", "arena", "layout", "module", "signature",
    "body", "resolve", "interval", "guard", "verify", "specs", "contracts", "core", "plan", "flow", "data", "scan_plan",
    "asm_frame", "asm_plan", "asm_inventory", "asm_output", "asm_runtime",
    "asm_sequences", "asm_values", "asm_expr", "assembly",
    "obj_code", "obj_frame", "obj_sequences", "obj_values", "obj_expr", "obj_output",
    "obj_functions", "obj_runtime", "elf", "object", "diagnostic", "driver",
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
                    NATIVE / "frontend.c", "-o", path], stdout=subprocess.PIPE, timeout=30, check=True)


def link(assembly, obj, binary):
    # File adapter compiled once. The only input that changes between
    # generations is the GNU assembly produced by that generation.
    subprocess.run(["cc", obj, "-x", "assembler", "-", "-o", binary],
                   input=assembly, stdout=subprocess.PIPE, check=True, timeout=60)


def link_object(program, adapter, binary):
    # The object already contains all code and runtime helpers. The
    # system driver only needs to link it with the adapter and libc.
    subprocess.run(["cc", adapter, program, "-o", binary], check=True,
                   stdout=subprocess.PIPE, timeout=60)


def build(compiler, out, *, objects=False, object_seed=False):
    compiler.require_x64()
    out = out.resolve()
    out.mkdir(parents=True, exist_ok=True)
    source = source_bytes()
    if object_seed:
        objects = True
    suffix = ".o" if objects else ".s"
    products = [".o" if object_seed else ".s", suffix, suffix]
    files = ["compiler.ruex", "adapter.o", "report.json",
             *(name for n, ext in enumerate(products, 1) for name in (f"stage{n}", f"stage{n}{ext}"))]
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
    if object_seed:
        product = timed("seed_translate", compiler.object_bytes, path)
    else:
        product = timed("seed_translate", compiler.request, "asm", path).encode("ascii")
    seed_size = len(product)
    kind = "object" if objects else "assembly"
    # Only stage 1 depends on a previous compiler. Reuse the exact same
    # source and adapter for the two subsequent self-compilations.
    for n, ext in enumerate(products, 1):
        stage = out / f"stage{n}"
        program = stage.with_suffix(ext)
        program.write_bytes(product)
        if ext == ".o":
            timed(f"stage{n}_link", link_object, program, obj, stage)
        else:
            timed(f"stage{n}_link", link, product, obj, stage)
        if objects:
            generated = timed(f"stage{n}_translate", Compiler(out, stage).object_bytes, path)
        else:
            generated = timed(f"stage{n}_translate", translate, stage, source)
        if n > 1 and generated != product:
            raise RuntimeError(f"stage {n} did not reproduce its own {kind}")
        product = generated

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
              "seed_object_bytes" if object_seed else "seed_assembly_bytes": seed_size,
              f"{kind}_bytes": len(product), f"{kind}_sha256": hash_bytes(product), "binary_sha256": hash_bytes(final.read_bytes()),
              "fixed_point": True, "compiler": str(final), "ms": times}
    (out / "report.json").write_text(json.dumps(report, indent=2) + "\n")
    return report


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, help="existing seed or previous native compiler")
    cli.add_argument("--out", type=Path, required=True, help="build directory for the three generations")
    cli.add_argument("--object", action="store_true", help="self-build through direct ELF objects")
    cli.add_argument("--object-seed", action="store_true",
                     help="use a previous ELF-capable frontend for the first object too")
    args = cli.parse_args()
    if args.object_seed and not args.frontend:
        cli.error("--object-seed requires an ELF-capable --frontend")
    with tempfile.TemporaryDirectory(prefix="rue-rebuild-") as temp:
        report = build(Compiler(temp, args.frontend), args.out,
                       objects=args.object, object_seed=args.object_seed)
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, subprocess.SubprocessError) as error:
        print(error, file=sys.stderr)
        sys.exit(1)
