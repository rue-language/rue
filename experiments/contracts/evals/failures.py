"""Check every result of the typed decimal division command against Python."""
import argparse
from collections import Counter
from pathlib import Path
import re
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
from ruex import Compiler
from verify_stream import domain, evaluate


def reference(data):
    pos = 0
    values = []
    for step in range(2):
        digits = re.compile(rb"[0-9]+").match(data, pos)
        if not digits:
            return 2, f"syntax at byte {pos}\n".encode()
        for end in range(pos + 1, digits.end() + 1):
            if int(data[pos:end]) >= 2**64:
                return 3, f"overflow at byte {end - 1}\n".encode()
        values.append(int(digits[0]))
        pos = digits.end()
        if step == 0:
            if data[pos:pos + 1] != b"/":
                return 2, f"syntax at byte {pos}\n".encode()
            pos += 1
    if pos != len(data):
        return 2, f"syntax at byte {pos}\n".encode()
    if values[1] == 0:
        return 4, b"division by zero\n"
    return 0, f"{values[0] // values[1]}\n".encode()


def cases():
    inputs = domain(b"019/x", 6)
    for value in range(2**64 - 10, 2**64 + 11):
        digits = str(value).encode()
        for prefix in (b"", b"00"):
            for other in (b"0", b"1", b"9", b"x"):
                inputs.extend([prefix + digits + b"/" + other, other + b"/" + prefix + digits])
    inputs.extend((b"1/" + bytes([x]) for x in range(256)))
    return list(dict.fromkeys(inputs))


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path)
    args = cli.parse_args()
    sample = ROOT / "samples/divide.ruex"
    inputs = cases()
    counts = Counter()
    with tempfile.TemporaryDirectory() as work:
        compiler = Compiler(work, args.frontend)
        compiler.require_x64()
        if not all(f["no_panic"] for f in compiler.interface(sample).values()):
            raise RuntimeError("the entire division command must be no_panic")
        _, observations = evaluate(compiler, Path(work) / "divide.ruex",
                                   sample.read_bytes(), inputs)
    if len(observations) != len(inputs):
        raise RuntimeError("incomplete comparison")
    for data, actual in zip(inputs, observations):
        expected = reference(data)
        if actual != expected:
            raise RuntimeError(f"{data!r}: expected {expected!r}, observed {actual!r}")
        counts[actual[0]] += 1
    print(f"Matched {len(inputs):,} inputs by exit and output. Counts by exit: {dict(sorted(counts.items()))}")


if __name__ == "__main__":
    main()
