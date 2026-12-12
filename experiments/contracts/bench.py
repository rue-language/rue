"""Small compiler scaling probes, independent of the ADR-0071 build metric."""
import argparse
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import tempfile
import time

from ruex import Compiler


def workload(n):
    return "".join(
        f"fn ratio{i}(x:u64,d:u64)->u64 no_panic requires x <= 100 "
        "ensures result <= 100 { if d == 0 { return 0; } x / d }\n"
        for i in range(n)
    )


def measure(operation):
    operation()
    samples = []
    for _ in range(11):
        start = time.perf_counter_ns()
        operation()
        samples.append((time.perf_counter_ns() - start) / 1e6)
    median = statistics.median(samples)
    mad = statistics.median(abs(t - median) for t in samples)
    return f"{median:8.2f} ± {mad:5.2f}"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp, args.frontend)
        source = Path(temp) / "scale.ruex"
        binary = Path(temp) / "scale"
        x64 = platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc")
        print("Fresh process, median ± MAD in ms, 11 samples after one warmup")
        print("functions  library B   check library    x64 build with main")
        for n in [1, 100, 1000]:
            library = workload(n)
            source.write_text(library, encoding="utf-8")
            check = measure(lambda: compiler.request("check", source))
            build = "unavailable"
            if x64:
                source.write_text(library + "fn main()->u64 no_panic { ratio0(84,2) }\n",
                                  encoding="utf-8")
                build = measure(lambda: compiler.build(source, binary, backend="x64"))
                if subprocess.check_output([binary], text=True) != "42\n":
                    raise RuntimeError("benchmark program returned the wrong answer")
            print(f"{n:9d} {len(library):10d} {check} {build}")


if __name__ == "__main__":
    main()
