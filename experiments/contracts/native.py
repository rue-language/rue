"""Build the experimental compiler's declaration indexer."""
import argparse
from pathlib import Path
import tempfile

from ruex import Compiler, HERE

NATIVE = HERE / "native"
MODULES = ("model", "scan", "delimiters", "declarations", "index")


def sources(modules=MODULES):
    return b"\n".join((NATIVE / f"{name}.ruex").read_bytes() for name in modules)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path)
    parser.add_argument("--backend", choices=["x64", "host"], default="x64")
    parser.add_argument("-o", type=Path, required=True, help="path of the executable")
    args = parser.parse_args()
    if args.o.resolve() in (p.resolve() for p in NATIVE.glob("*.ruex")):
        parser.error("choose a path outside the compiler sources")
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp, args.frontend)
        source = Path(temp) / "index.ruex"
        source.write_bytes(sources())
        compiler.build(source, args.o, args.backend)


if __name__ == "__main__":
    main()
