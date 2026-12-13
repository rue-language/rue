"""Measure which percent-decoder defects survive the scalar specification."""
import json
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from ruex import Compiler, review
from verify import compare
from verify_stream import compare_streams


ALPHABET = bytes.fromhex("00252b30414766ff")
LIMIT = 4
MUTATIONS = {
    "accept_truncated": ("remaining < 3 { 2 }", "remaining < 3 { 0 }"),
    "write_before_error": ("value == 256 { 2 }", "value == 256 { out.write!(37); 2 }"),
    "repeat_low_digit": ("input, i + 3)", "input, i + 2)"),
    "reverse_ordinary": (
        "out.write!(b);\n        process!(borrow out, borrow input, i + 1)",
        "let status = process!(borrow out, borrow input, i + 1);\n        out.write!(b);\n        status",
    ),
}


def trial(compiler, work):
    good = HERE.parent / "samples/unescape.ruex"
    text = good.read_text(encoding="utf-8")
    interface = compiler.interface(good)
    programs = {"original": good}
    for label, (before, after) in MUTATIONS.items():
        if text.count(before) != 1:
            raise RuntimeError(f"mutation {label} needs exactly one match")
        path = work / f"{label}.ruex"
        path.write_text(text.replace(before, after), encoding="utf-8")
        programs[label] = path
    for label, source in programs.items():
        if list(review(interface, compiler.interface(source))):
            raise RuntimeError(f"{label} breaks the static interface")
        scalar = compare(compiler, source, HERE / "hex_spec.ruex", "decode")
        if scalar["mismatches"]:
            raise RuntimeError(f"{label} changes the two-digit decoder")
        stream = compare_streams(compiler, source, HERE / "unescape_spec.ruex", ALPHABET, LIMIT)
        print(json.dumps({"program": label, "scalar_cases": scalar["cases"], **stream}), flush=True)
        if (label == "original") != (stream["status"] == "equal"):
            raise RuntimeError(f"unexpected verification result for {label}")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        trial(Compiler(temp), Path(temp))
