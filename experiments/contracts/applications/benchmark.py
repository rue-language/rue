"""Compare the cost of building and running the same CSV application."""
import argparse
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from bench import measure
import rebuild
from ruex import Compiler, HERE


def compare(compiler, work):
    compiler.require_x64()
    source = Path(__file__).with_name("csvjson.ruex")
    stream = work / "stream.o"
    subprocess.run(["cc", "-O2", "-c", HERE / "stream.c", "-o", stream], check=True)
    obj = work / "filter.o"
    asm_bin = work / "assembly"
    obj_bin = work / "direct"

    def assembly():
        data = subprocess.check_output([compiler.frontend, "asm", source], timeout=30)
        rebuild.link(data, stream, asm_bin)

    def direct():
        obj.write_bytes(compiler.object_bytes(source))
        rebuild.link_object(obj, stream, obj_bin)

    count = 10000
    data = b'id,note\r\n' + b'007,"Rue, ""hello"""\r\n' * count
    expected = b'{"id":"007","note":"Rue, \\"hello\\""}\n' * count

    def run(binary):
        result = subprocess.run([binary], input=data, capture_output=True, check=True, timeout=20)
        if result.stdout != expected or result.stderr:
            raise RuntimeError(f"{binary.name} gave the wrong output")

    print(f"{source.stat().st_size} source bytes, cached stream adapter, median ± MAD in ms")
    print("11 runs per path after warmup, including process startup")
    print("Build with assembly  ", measure(assembly))
    print("Build with ELF       ", measure(direct))
    print(f"{count} rows, {len(data)} input bytes, {len(expected)} output bytes")
    print("Run assembly build   ", measure(lambda: run(asm_bin)))
    print("Run ELF build        ", measure(lambda: run(obj_bin)))


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, required=True, help="ELF-capable native compiler")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as work:
        compare(Compiler(work, args.frontend), Path(work))
