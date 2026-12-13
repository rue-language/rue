"""Probe the verifier's own checked product through both native export paths."""
import argparse
from ctypes import CDLL, POINTER, c_uint64
from itertools import product
from pathlib import Path
import random
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from native import sources
from ruex import Compiler

MAX = 2**64 - 1


def pairs():
    edges = sorted({0, MAX} | {2**i + j for i in range(64) for j in (-1, 0, 1)})
    yield from product(edges, repeat=2)
    rng = random.Random(732467)
    for _ in range(16384):
        x = rng.randrange(2, MAX + 1)
        y = rng.randrange(1, MAX + 1)
        q = MAX // x
        yield from ((x, y), (x, q), (q, x), (x, q - 1), (x, q + 1), (q + 1, x))


def probe(work, compiler, backend):
    source = work / "probe.ruex"
    source.write_bytes(sources(("arena_types", "verify_types", "interval")) + b"""
fn probe(x:u64, y:u64, part:u64)->u64 no_panic {
    let p = proof_product(x, y, 7);
    if part == 0 { return p.error; }
    if part == 1 { return p.lo; }
    p.hi
}
""")
    lib = work / f"{backend}.so"
    compiler.verification_backend = backend
    compiler.link_harness(source, lib, ["-shared", "-fPIC"], "probe")
    apply = CDLL(str(lib)).rue_apply
    apply.restype = c_uint64
    apply.argtypes = [POINTER(c_uint64)]
    args = (c_uint64 * 3)()
    count = 0
    for x, y in pairs():
        args[0], args[1] = x, y
        actual = []
        for part in range(3):
            args[2] = part
            actual.append(apply(args))
        n = x * y
        expected = [0, n, n] if n <= MAX else [400, 0, MAX]
        if actual != expected:
            raise RuntimeError((backend, x, y, actual, expected))
        count += 1
    print(f"{backend} matched Python integers on {count} products")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", required=True, type=Path, help="ELF-capable native compiler")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp, args.frontend)
        compiler.require_x64()
        for backend in ("obj", "x64"):
            probe(Path(temp), compiler, backend)
