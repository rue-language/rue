"""Review experimental Rue. The default requires only Python 3.9+."""
import argparse
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from oracle import Program

ROOT = Path(__file__).resolve().parent
CLOCK = ROOT / "samples/seconds.ruex"
PACKAGE = ROOT / "formal/examples/clock-plan"


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def examples():
    guide = (ROOT / "LANGUAGE.md").read_text(encoding="utf-8")
    blocks = re.findall(r"<!-- run: (\d+) -->\n```rue\n(.*?)\n```", guide, re.S)
    require(len(blocks) == guide.count("```rue") >= 5, "untested or missing example in LANGUAGE.md")
    return [(text, int(result)) for result, text in blocks]


def quick():
    page = (ROOT / "clock.html").read_text(encoding="utf-8")
    code = (PACKAGE / "code.hex").read_text().strip()
    require(f'const original = "{code}";' in page, "offline clock differs from the certified plan")
    answers = []
    for i, (text, expected) in enumerate(examples(), 1):
        actual = Program(text).run()
        require(expected == actual, f"example {i} expected {expected}, got {actual}")
        answers.append(actual)
    print("PASS  Guide examples gave", *answers, flush=True)

    raw = CLOCK.read_bytes()
    implementation = Program(raw.decode())
    block = next(b for b in implementation.specs if b["function"] == "advance")
    reference = Program(raw[block["start"]:block["end"]].decode())
    for t in range(86400):
        minute, second = divmod(t, 60)
        expected = ((minute + 1) % 1440) * 60 + second
        got = implementation.run("advance", t)
        model = reference.run("advance", t)
        require(got == model == expected, f"at {t}, got {got}, spec {model}, expected {expected}")
    print("PASS  Both Rue functions matched an independent clock calculation for all 86,400 seconds")
    mutant = Program(raw.decode().replace("seconds + 60", "seconds + 59"))
    bad = mutant.run("advance", 0)
    require(bad == 59 and reference.run("advance", 0) == 60, "mutation did not expose a wrong result")
    print("PASS  Intentional error caught at midnight. Expected 60, got 59, still within range.", flush=True)


def proof(work):
    sys.path.insert(0, str(ROOT / "formal"))
    import carry
    carry.build_lean()
    good = carry.verify(CLOCK, "advance", PACKAGE, law="advance")
    print(f"PASS  Lean verified {good['plan_bytes']} bytes for every valid input.",
          "The compiler was not invoked.")
    changed = work / "tampered"
    shutil.copytree(PACKAGE, changed)
    code = bytearray(carry.checked_bytes(changed))
    require(code[49] == 60, "review the layout of the clock plan before updating this test")
    code[49] = 59
    (changed / "code.hex").write_text(code.hex() + "\n")
    try:
        carry.verify(CLOCK, "advance", changed, law="advance")
    except carry.Mismatch as error:
        require("kernel rejected replay" in str(error), f"unexpected rejection: {error}")
    else:
        raise RuntimeError("accepted corrupted word code")
    print("PASS  Lean rejected the one-byte change from 60 to 59 in a temporary copy.", flush=True)


def full(work, seed):
    import carry
    import rebuild
    from ruex import Compiler
    bootstrap = Compiler(work, seed)
    report = rebuild.build(bootstrap, work / "compiler", objects=True)
    frontend = Path(report["compiler"])
    native = Compiler(work, frontend)
    print("PASS  Rebuilt compiler reached a byte-identical fixed point", report["binary_sha256"])
    for text, expected in examples():
        source = work / "example.ruex"
        source.write_text(text)
        for compiler, backend in [(native, "obj"), (native, "x64"), (bootstrap, "x64")]:
            program = work / "example"
            compiler.build(source, program, backend)
            run = subprocess.run([program], capture_output=True, timeout=5, check=True)
            require(run.stdout == f"{expected}\n".encode() and not run.stderr,
                    f"{backend} example output mismatch")
    print("PASS  All guide examples matched seed assembly, native assembly and ELF", flush=True)
    fresh = work / "clock-plan"
    built = carry.build(CLOCK, "advance", fresh, frontend, law="advance",
                        exhaustive=True, seed=bootstrap.frontend)
    carry.match_package(fresh, {p.name: p.read_bytes() for p in PACKAGE.iterdir()})
    print(f"PASS  Reproduced every file in the clock package. Compared {built['tested']:,} inputs",
          f"across {len(built['engines'])} execution paths.")
    print("The proof covers the word code. The x86-64 translation has execution tests.")


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    modes = cli.add_mutually_exclusive_group()
    modes.add_argument("--lean", action="store_true", help="also replay and tamper-test the proof")
    modes.add_argument("--full", action="store_true", help="also rebuild and run the native compiler")
    cli.add_argument("--seed", type=Path, help="reuse an existing seed compiler for --full")
    args = cli.parse_args()
    if args.seed and not args.full:
        cli.error("--seed requires --full")
    quick()
    if not (args.lean or args.full):
        print("This was an interpreter check. Run with --lean for a kernel proof or --full to rebuild.")
        return
    if not shutil.which("lake"):
        raise RuntimeError("install Lean 4.33.1 with Lake or elan for proof replay")
    with tempfile.TemporaryDirectory(prefix="rue-review-") as temp:
        work = Path(temp)
        proof(work)
        if args.full:
            full(work, args.seed)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, RuntimeError, OSError, ArithmeticError, subprocess.SubprocessError) as error:
        raise SystemExit(f"INCOMPLETE  {error}")
