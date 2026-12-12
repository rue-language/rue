"""Small frontend scaling probe, independent of the ADR-0071 build metric."""
import statistics
import subprocess
import tempfile
import time
from pathlib import Path

from ruex import Compiler


def workload(n):
    return "".join(
        f"fn ratio{i}(x:u64,d:u64)->u64 no_panic requires x <= 100 "
        "ensures result <= 100 { if d == 0 { return 0; } x / d }\n"
        for i in range(n)
    )


def main():
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp)
        source = Path(temp) / "scale.ruex"
        print("functions   bytes   median ms   MAD ms   (fresh frontend check, 11 samples)")
        for n in [1, 100, 1000]:
            source.write_text(workload(n), encoding="utf-8")
            cmd = [compiler.frontend, "check", source]
            subprocess.run(cmd, check=True)
            samples = []
            for _ in range(11):
                start = time.perf_counter_ns()
                subprocess.run(cmd, check=True)
                samples.append((time.perf_counter_ns() - start) / 1e6)
            median = statistics.median(samples)
            mad = statistics.median(abs(t - median) for t in samples)
            print(f"{n:9d} {source.stat().st_size:7d} {median:11.2f} {mad:8.2f}")


if __name__ == "__main__":
    main()
