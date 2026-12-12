"""End-to-end tests for the opt-in independent verification check."""
from array import array
from pathlib import Path
import platform
import shutil
import tempfile
import unittest
from unittest.mock import patch

from testing import compiler_for_tests
from verify import compare, evaluate, Inconclusive, sweep


SIGNATURE = ("fn f(x:u64, y:u64)->u64 no_panic requires x >= 2 requires x <= 3 "
             "requires y >= 3 requires y <= 4")


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class OracleVerify(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.compiler = compiler_for_tests(temp.name)
        cls.spec = Path(temp.name) / "spec.ruex"
        cls.impl = Path(temp.name) / "impl.ruex"

    def setUp(self):
        self.spec.write_text(SIGNATURE + " { x + y }", encoding="utf-8")
        self.impl.write_text(SIGNATURE + " { let sum = x + y; sum }", encoding="utf-8")

    def test_equal_and_different(self):
        report = compare(self.compiler, self.impl, self.spec, "f", oracle=True)
        self.assertEqual((report["status"], report["cases"], report["oracle"]), ("equal", 4, True))
        self.impl.write_text(SIGNATURE + " { if y == 4 { x } else { x + y } }", encoding="utf-8")
        report = compare(self.compiler, self.impl, self.spec, "f", oracle=True)
        self.assertEqual((report["status"], report["mismatches"]), ("different", 2))
        self.assertEqual(report["first"], {"args": [2, 4], "expected": 6, "actual": 2})

    def test_corrupted_native_results_on_each_side(self):
        original_request = self.compiler.request
        for corrupt_both, inaccurate in [(True, "spec"), (False, "impl")]:
            def request(mode, source, *args):
                result = original_request(mode, source, *args)
                if mode == "export" and (corrupt_both or "let sum" in source.read_text(encoding="utf-8")):
                    # Corrupt only the last tuple in the native sweep.
                    result = result.replace("rue_apply:\n", "rue_apply:\n"
                                            "    cmpq $3, (%rdi)\n"
                                            "    jne .Ltest_original\n"
                                            "    cmpq $4, 8(%rdi)\n"
                                            "    jne .Ltest_original\n"
                                            "    movl $123, %eax\n"
                                            "    ret\n"
                                            ".Ltest_original:\n", 1)
                return result

            with self.subTest(inaccurate=inaccurate), patch.object(self.compiler, "request", request):
                report = compare(self.compiler, self.impl, self.spec, "f")
                self.assertEqual(report["mismatches"], 0 if corrupt_both else 1)
                self.assertNotIn("oracle", report)
                with self.assertRaisesRegex(Inconclusive, rf"{inaccurate}\.ruex:.*arguments \[3, 4\]"
                                            r": x64 returned 123, oracle returned 7"):
                    compare(self.compiler, self.impl, self.spec, "f", oracle=True)

    def test_oracle_reads_the_snapshot(self):
        def sweep_then_edit(*args):
            results = sweep(*args)
            self.spec.write_text(SIGNATURE + " { 0 }", encoding="utf-8")
            return results

        with patch("verify.sweep", side_effect=sweep_then_edit):
            _, results = evaluate(self.compiler, self.spec, "f", oracle=True)
        self.assertEqual(list(results), [5, 6, 6, 7])

    def test_oracle_budgets(self):
        with patch("verify.monotonic", side_effect=[0, 31]):
            with self.assertRaisesRegex(Inconclusive, r"30 second budget.*arguments \[2, 3\]"):
                evaluate(self.compiler, self.spec, "f", oracle=True)
        self.spec.write_text(SIGNATURE + " { f(x, y) }", encoding="utf-8")
        with patch("verify.sweep", return_value=array("Q", [0] * 4)):
            with self.assertRaisesRegex(Inconclusive, r"oracle failed.*arguments \[2, 3\].*stack limit"):
                evaluate(self.compiler, self.spec, "f", oracle=True)


if __name__ == "__main__":
    unittest.main(verbosity=2)
