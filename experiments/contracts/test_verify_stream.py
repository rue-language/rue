"""End-to-end checks for bounded comparisons of effectful programs."""
import json
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from ruex import HERE
from testing import compiler_for_tests
from verify import Inconclusive
from verify_stream import FRAME, compare_streams, domain, native


HEADER = "fn main!(borrow out:Console, borrow xs:[u64])->u64 no_panic "
SPEC = HERE / "evals/unescape_spec.ruex"
SAMPLE = HERE / "samples/unescape.ruex"


class StreamDomain(unittest.TestCase):
    def test_lengths_then_lexicographic_order(self):
        self.assertEqual(domain(b"ba", 2), [b"", b"a", b"b", b"aa", b"ab", b"ba", b"bb"])
        self.assertEqual(domain(b"\0", 0), [b""])
        for alphabet, length in ((b"", 1), (b"aa", 1), (b"ab", -1), (b"a", 33), (bytes(range(256)), 3)):
            with self.subTest(alphabet=alphabet, length=length), self.assertRaises(Inconclusive):
                domain(alphabet, length)


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class StreamVerification(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.spec = Path(work.name) / "spec.ruex"
        cls.impl = Path(work.name) / "impl.ruex"

    def trial(self, spec, candidate, length=2):
        self.spec.write_text(HEADER + "{ " + spec + " }")
        self.impl.write_text(HEADER + "{ " + candidate + " }")
        return compare_streams(self.compiler, self.impl, self.spec, b"\xff\0", length)

    def cli(self, source, length, status):
        run = subprocess.run([sys.executable, HERE / "ruex.py", "--frontend", self.compiler.frontend,
                              "verify-stream", source, "--against", SPEC,
                              "--alphabet-hex", "00252b30414766ff", "--max-length", str(length)],
                             text=True, capture_output=True, timeout=45)
        self.assertEqual(run.returncode, status, (run.stderr, run.stdout))
        return json.loads(run.stdout)

    def test_decoder_matches_independent_state_machine(self):
        result = self.cli(SAMPLE, 4, 0)
        self.assertEqual((result["status"], result["cases"], result["first"]), ("equal", 4681, None))
        self.assertTrue(result["oracle"])

    def test_shortest_error_prefix(self):
        text = SAMPLE.read_text().replace("remaining < 3 { 2 }", "remaining < 3 { 0 }")
        self.impl.write_text(text)
        result = self.cli(self.impl, 2, 3)
        self.assertEqual(result["first"], {"input_hex": "25", "expected": {"exit": 2, "stdout_hex": ""},
                                           "actual": {"exit": 0, "stdout_hex": ""}})
        self.assertEqual(result["mismatches"], 16)
        self.assertEqual(self.cli(self.impl, 7, 2)["status"], "inconclusive")

    def test_binary_and_decimal_output_and_exit_mapping(self):
        original = 'out.write!(0); out.print!(xs.len()); out.write!(255); 256'
        equivalent = original.replace("256", "1")
        self.assertEqual(self.trial(original, equivalent)["mismatches"], 0)
        mismatch = self.trial(original, original.replace("255", "0"))
        self.assertEqual(mismatch["mismatches"], 7)
        self.assertEqual(mismatch["first"]["expected"], {"exit": 1, "stdout_hex": "00300aff"})
        self.assertEqual(mismatch["first"]["actual"], {"exit": 1, "stdout_hex": "00300a00"})
        # A stream can explicitly return the same number as the process trap code.
        self.assertEqual(self.trial("101", "101")["status"], "equal")

    def test_no_concatenation_across_cases(self):
        # Both complete transcripts are "A". Only the per-call boundaries differ.
        want = 'if xs.len() == 0 { out.write!("A"); 0 } else { 0 }'
        got = 'if xs.len() == 0 { 0 } else { if xs[0] == 0 { out.write!("A"); 0 } else { 0 } }'
        result = self.trial(want, got, length=1)
        self.assertEqual(result["mismatches"], 2)
        self.assertEqual(result["first"]["input_hex"], "")

    def test_fail_closed_on_unsupported_signatures_and_budgets(self):
        self.spec.write_text(HEADER + "ensures result <= 2 { 0 }")
        for program in ("fn main()->u64 no_panic { 0 }", HEADER.replace("no_panic", "") + "{ 0 }",
                        HEADER + "{ 0 }", "fn unrelated()->u64 no_panic { 0 }"):
            self.impl.write_text(program)
            with self.subTest(program=program), self.assertRaises(Inconclusive):
                compare_streams(self.compiler, self.impl, self.spec, b"a", 0)
        with patch("verify_stream.MAX_OUTPUT", 1), self.assertRaisesRegex(Inconclusive, "output limits"):
            self.trial('out.write!("ab"); 0', "0")
        with patch("verify_stream.MAX_TRANSCRIPT", 2), self.assertRaises(Inconclusive):
            self.trial('out.write!("a"); 0', "0")
        with patch("verify_stream.NATIVE_SECONDS", 0.25), self.assertRaisesRegex(Inconclusive, "native"):
            self.trial("main!(borrow out, borrow xs)", "0")
        with patch("verify_stream.ORACLE_SECONDS", 0), self.assertRaisesRegex(Inconclusive, "oracle"):
            self.trial("0", "0")

    def test_disagreement_or_truncated_output_cannot_pass(self):
        for transcript, reason in ((b"B", "oracle disagree"), (b"", "boundary"), (b"AA", "extra")):
            with patch("verify_stream.native", return_value=(FRAME.pack(0, 1), transcript)):
                with self.subTest(transcript=transcript), self.assertRaisesRegex(Inconclusive, reason):
                    self.trial('out.write!("A"); 0', 'out.write!("A"); 0', length=0)

    def test_snapshot_is_taken_before_running_spec(self):
        def edit_after_snapshot(*args):
            self.impl.write_text(HEADER + "{ 1 }")
            return native(*args)

        with patch("verify_stream.native", side_effect=edit_after_snapshot):
            self.assertEqual(self.trial("0", "0")["status"], "equal")


if __name__ == "__main__":
    unittest.main()
