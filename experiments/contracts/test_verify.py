"""End-to-end acceptance and refusal cases for finite executable specs."""
import json
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from testing import compiler_for_tests
from ruex import HERE
from verify import compare, Inconclusive

MAX = 2**64 - 1


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class Verify(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.compiler = compiler_for_tests(temp.name)
        cls.spec = Path(temp.name) / "spec.ruex"
        cls.impl = Path(temp.name) / "impl.ruex"

    def trial(self, spec, impl):
        self.spec.write_text(spec, encoding="utf-8")
        self.impl.write_text(impl, encoding="utf-8")
        return compare(self.compiler, self.impl, self.spec, "f")

    def test_entry_points(self):
        spec = f"fn f()->u64 no_panic {{ {MAX} }}"
        report = self.trial(spec, "fn main()->u64 { 1 } " + spec)
        self.assertEqual((report["cases"], report["status"]), (1, "equal"))
        spec = (f"fn f(x:u64, y:u64)->u64 no_panic requires x >= {MAX-1} "
                "requires y >= 2 requires y < 5 { if y == 4 { x } else { 0 } }")
        report = self.trial(spec, "fn f(a:u64, b:u64)->u64 no_panic { 0 }")
        self.assertEqual((report["cases"], report["mismatches"]), (6, 2))
        self.assertEqual(report["first"], {"args": [MAX-1, 4], "expected": MAX-1, "actual": 0})

    def test_no_false_green(self):
        spec = "fn f(x:u64)->u64 no_panic requires x <= 2 { x }"
        for candidate, reason in [
            (spec.replace("<= 2", "< 2"), "rejects previously"),
            (spec.replace("no_panic", ""), "no_panic"),
            (spec.replace("f(", "f!(borrow log: Console, "), "effects or capabilities"),
            (spec.replace("f(", "f(borrow log: Console, "), "effects or capabilities"),
            (spec.replace("fn f", "fn g"), "no function"),
            ("fn f()->u64 no_panic { 2 }", "changed arity"),
        ]:
            with self.subTest(candidate=candidate), self.assertRaisesRegex(Inconclusive, reason):
                self.trial(spec, candidate)
        with self.assertRaisesRegex(Inconclusive, "domain exceeds"):
            self.trial(spec.replace("requires x <= 2", ""), spec)

    def test_infinite_tail_recursion_times_out(self):
        spec = "fn f(x:u64)->u64 no_panic requires x <= 2 { x }"
        with patch("verify.NATIVE_SECONDS", 0.25):
            with self.assertRaisesRegex(Inconclusive, "execution budget"):
                self.trial(spec, "fn f(x:u64)->u64 no_panic { f(x) }")

    def test_independent_hex_decoder_trial(self):
        spec = HERE / "evals/hex_spec.ruex"
        first = compare(self.compiler, HERE / "evals/hex_first.ruex", spec, "decode")
        self.assertEqual(first["mismatches"], 192)
        self.assertEqual(first["first"], {"args": [48, 65], "actual": 256, "expected": 10})
        revised = compare(self.compiler, HERE / "samples/unescape.ruex", spec, "decode")
        self.assertEqual((revised["cases"], revised["mismatches"]), (65536, 0))

    def test_pixel_round_trip(self):
        source = HERE / "samples/records.ruex"
        spec = HERE / "evals/identity.ruex"
        report = compare(self.compiler, source, spec, "round_trip")
        self.assertEqual((report["status"], report["cases"]), ("equal", 480000))
        self.impl.write_text(source.read_text().replace("row * 800", "row * 799"), encoding="utf-8")
        report = compare(self.compiler, self.impl, spec, "round_trip")
        self.assertEqual(report["mismatches"], 479200)
        self.assertEqual(report["first"], {"args": [800], "expected": 800, "actual": 799})
        for fn in ["pixel_index", "clamp_to_canvas"]:
            with self.assertRaisesRegex(Inconclusive, "scalar signature"):
                compare(self.compiler, source, source, fn)

    def test_billing_cli(self):
        for name, count in [("line_total", 0), ("late_discount", 2500),
                            ("wrong_rate", 224998), ("round_tie_down", 20875)]:
            run = subprocess.run([sys.executable, HERE / "ruex.py", "--frontend",
                                  self.compiler.frontend, "verify", HERE / "evals" / (name + ".ruex"),
                                  "--against", HERE / "evals/expected.ruex", "--function", "line_total"],
                                 capture_output=True, text=True, timeout=30)
            self.assertEqual(run.returncode, 3 if count else 0, run.stderr)
            report = json.loads(run.stdout)
            self.assertEqual(report["cases"], 250100)
            self.assertEqual(report["mismatches"], count)
            self.assertEqual(report["status"], "different" if count else "equal")


if __name__ == "__main__":
    unittest.main(verbosity=2)
