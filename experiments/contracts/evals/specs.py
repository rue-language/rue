"""Replay a blind implementation and reference, then perturb each in isolation."""
import argparse
from pathlib import Path
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from evidence import run
from ruex import Compiler


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path)
    args = cli.parse_args()
    source = ROOT / "samples/lines.ruex"
    code, spec = source.read_text().split("\nspec main ")
    mutations = [
        ("impl", "ignore NUL", "byte == 0 { return 2;", "byte == 0 { return 0;", "00"),
        ("impl", "duplicate LF", "i + 2", "i + 1", "0d0a"),
        ("impl", "reject high bytes", "byte > 255", "byte > 127", "80"),
        ("impl", "drop after CR", "== 10 { i + 2 }", "!= 10 { i + 2 }", "0d00"),
        ("spec", "keep stale state", "out.write!(byte);\n                State.Copy",
         "out.write!(byte);\n                state", "0d410a"),
        ("spec", "omit bare LF", "State.Copy => { out.write!(10);", "State.Copy => {", "0a"),
    ]
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp, args.frontend)
        original = run(compiler, source)
        if original["status"] != "equal" or original["cases"] != 9331:
            raise RuntimeError(original)
        pin = original["spec_set_sha256"]
        print("Baseline", original["cases"], pin)
        mutant = Path(temp) / "changed.ruex"
        for side, label, old, new, shortest in mutations:
            parts = [code, spec]
            i = int(side == "spec")
            if parts[i].count(old) != 1:
                raise RuntimeError(f"mutation site changed for {label}")
            parts[i] = parts[i].replace(old, new)
            mutant.write_text("\nspec main ".join(parts))
            if side == "spec" and run(compiler, mutant, pin)["status"] != "inconclusive":
                raise RuntimeError("a modified specification passed the digest check")
            report = run(compiler, mutant, pin if side == "impl" else None)
            if report["status"] != "different":
                raise RuntimeError(report)
            result = report["checks"][0]
            if result["first"]["input_hex"] != shortest:
                raise RuntimeError(result)
            print(side, label, result["mismatches"], result["first"])

        # A deliberately weak alphabet hides the LF duplication bug.
        weak = source.read_text().replace("i + 2", "i + 1").replace("10, 13, ", "13, ")
        mutant.write_text(weak)
        refused = run(compiler, mutant, pin)
        if refused["status"] != "inconclusive":
            raise RuntimeError("a reduced domain passed the digest check")
        report = run(compiler, mutant)
        if report["status"] != "equal" or report["cases"] != 3906:
            raise RuntimeError(report)
        print("Without LF the mutant agrees on all 3,906 cases. A pinned run refuses the smaller domain.")


if __name__ == "__main__":
    main()
