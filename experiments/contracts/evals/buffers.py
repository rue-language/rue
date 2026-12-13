"""Check native buffer lifetimes and growth on x86-64 Linux with GNU ld --wrap."""
import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from ruex import Compiler


# Forwarding inout in a tail call must not grow the stack per element.
SCALAR = """
fn fill!(inout b:Buffer<u64>, i:u64)->u64 {
    if i == 300001 { return b.len(); }
    b.push!(i);
    fill!(inout b, i + 1)
}
fn main()->u64 {
    let mut b: Buffer<u64> = [];
    let n = fill!(inout b, 0);
    b.set!(0, 100);
    b.set!(n - 1, 15);
    b.count_where(|x| x < 10) + b[0] + b[n - 1] + b[1] + n
}
"""

# Each call to recurse must drop its owner. The generic function exercises
# two return conventions and an early return before a nested allocation.
NESTED = """
struct Pair { a:u64, b:u64 }
fn saved<T>(value:T, flag:u64)->T {
    let mut outer: Buffer<u64> = [];
    outer.push!(123);
    if flag == 0 { return value; }
    let mut inner: Buffer<Pair> = [];
    inner.push!(Pair { a:11, b:13 });
    value
}
fn recurse(n:u64)->u64 {
    let mut temp: Buffer<Pair> = [];
    temp.push!(Pair { a:n, b:n+1 });
    if n == 0 { return temp[0].b; }
    recurse(n-1)
}
fn main()->u64 {
    let a = saved(42, 0);
    let b = saved(Pair { a:30, b:55 }, 1);
    a + b.a + b.b + recurse(12)
}
"""


def records(width):
    fields = ", ".join(f"w{i}:u64" for i in range(width))
    entry = ", ".join(f"w{i}:n + {i}" for i in range(width))
    updated = ", ".join(f"w{i}:{2 * i}" for i in range(width))
    # Check each field against its expected value, including after growth.
    checks = "\n".join(f"    if value.w{i} != i + {i} {{ return 0; }}" for i in range(width))
    source = f"""
struct Row {{ {fields} }}
fn fill!(inout b:Buffer<Row>, n:u64)->u64 {{
    if n == 50001 {{ return b.len(); }}
    b.push!(Row {{ {entry} }});
    fill!(inout b, n + 1)
}}
fn check(borrow b:[Row], i:u64)->u64 {{
    if i == b.len() {{ return i; }}
    let value = b[i];
{checks}
    check(borrow b, i + 1)
}}
fn main()->u64 {{
    let mut b: Buffer<Row> = [];
    let n = fill!(inout b, 0);
    let ok = check(borrow b, 0);
    b.set!(n - 1, Row {{ {updated} }});
    ok + b[n - 1].w{width - 1}
}}
"""
    return source, 50001 + 2 * (width - 1)


def trial(compiler, directory, name, source, expected, count=None):
    path = directory / f"{name}.ruex"
    binary = directory / name
    path.write_text(source, encoding="utf-8")
    asm = compiler.request("asm", path)
    subprocess.run(["cc", "-std=c11", "-O2", "-Wl,--wrap=malloc,--wrap=free",
                    HERE / "buffers.c", "-x", "assembler", "-", "-o", binary],
                   input=asm, text=True, check=True)
    env = os.environ.copy()
    env.pop("RUE_BUFFER_FAIL_AT", None)
    run = subprocess.run([binary], env=env, capture_output=True, timeout=10, check=True)
    if run.stdout != f"{expected}\n".encode():
        raise RuntimeError(f"{name} returned {run.stdout!r}, expected {expected}")
    stats = json.loads(run.stderr)
    if count is None:
        # 13 recursive owners, plus one early and two ordinary owners in saved.
        if stats["allocations"] != (16 if name == "nested" else 0):
            raise RuntimeError(f"unexpected owner allocation count in {name}: {stats}")
    else:
        # Even starting at capacity one, doubling takes at most this many allocations.
        if not 2 <= stats["allocations"] <= 1 + (count - 1).bit_length():
            raise RuntimeError(f"unexpected growth in {name}: {stats}")
        for n in (1, 2):
            env["RUE_BUFFER_FAIL_AT"] = str(n)
            bad = subprocess.run([binary], env=env, capture_output=True, timeout=5)
            if bad.returncode != 1 or bad.stdout or bad.stderr != b"error: buffer allocation failed\n":
                raise RuntimeError(f"{name} mishandled allocation failure {n}: {bad}")
    print(json.dumps({"program": name, **stats}))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path)
    args = parser.parse_args()
    Compiler.require_x64()
    with tempfile.TemporaryDirectory() as work:
        compiler = Compiler(work, args.frontend)
        output = Path(work)
        trial(compiler, output, "empty", "fn main()->u64 { let mut b: Buffer<u64> = []; b.len() }", 0)
        trial(compiler, output, "scalar", SCALAR, 300001 + 9 + 100 + 15 + 1, count=300001)
        trial(compiler, output, "nested", NESTED, 128)
        for width in (1, 2, 3, 7, 16):
            trial(compiler, output, f"record_{width}", *records(width), count=50001)
