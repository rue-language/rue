"""Check a private, one-word loan accessor against guard pages on x86-64 Linux.

Run python3 evals/loan_guard.py --frontend /path/to/stage3 with cc and GNU binutils.
"""
import argparse
from pathlib import Path
import subprocess
import tempfile


PROGRAM = """struct Inner { a:u16, b:u32, c:u8 }
struct Outer { tag:u64, rest:Inner }
fn accessor(borrow x:Outer)->u64 { u64(x.rest.c) }
fn entry(n:u64)->u64 {
    let value = Outer { tag:n, rest:Inner { a:u16(42), b:u32(255), c:u8(n) } };
    accessor(borrow value)
}
"""


def run(frontend, mode, work):
    def command(*args):
        p = subprocess.run(args, cwd=work, capture_output=True, timeout=30)
        if p.returncode:
            raise RuntimeError((mode, args, p.returncode, p.stdout[:300], p.stderr[:300]))
        return p.stdout

    (work / "probe.ruex").write_text(PROGRAM)
    code = command(frontend, mode, "probe.ruex", "entry")
    if mode == "export":
        (work / "probe.s").write_bytes(code)
        command("cc", "-c", "probe.s", "-o", "probe.o")
    else:
        (work / "probe.o").write_bytes(code)

    # Both emitters put private functions in declaration order immediately
    # after rue_apply. Give the first a test-only name in a copy of the object.
    symbols = command("nm", "-S", "--defined-only", "probe.o").decode().splitlines()
    [wrapper] = [line for line in symbols if line.endswith(" T rue_apply")]
    start, size = wrapper.split()[:2]
    offset = int(start, 16) + int(size, 16)
    command("objcopy", "--add-symbol", f"accessor=.text:{offset:#x},global,function",
            "probe.o", "named.o")
    harness = Path(__file__).resolve().with_suffix(".c")
    command("cc", "-std=c11", "-O2", "-Wall", "-Wextra", "-Werror", harness, "named.o", "-o", "probe")
    command("./probe")
    print(f"PASS  {mode} read the projected field for all 256 bytes in both loan layouts")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", required=True, type=Path)
    compiler = parser.parse_args().frontend.resolve()
    for backend in ("export", "export-obj"):
        with tempfile.TemporaryDirectory() as directory:
            run(compiler, backend, Path(directory))
