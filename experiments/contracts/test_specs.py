"""Executable specs are isolated, reviewable and explicit about evidence limits."""
from array import array
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import evidence
import oracle
from ruex import HERE
from testing import compiler_for_tests


IMPL = "fn f(a:u64)->u64 no_panic requires a<=8 { a % 2 }\n"
SPEC = "spec f { fn f(x:u64)->u64 no_panic requires x<=7 { x % 2 } }\n"
STREAM = "fn main!(borrow out:Console,borrow s:[u64])->u64 no_panic { out.print!(s.len()); 0 }\n"


class Specs(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "input.ruex"

    def cli(self, status, *args):
        result = subprocess.run([sys.executable, HERE / "ruex.py", "--frontend",
                                 self.compiler.frontend, *args], capture_output=True, text=True, timeout=30)
        self.assertEqual(result.returncode, status, (result.stdout, result.stderr))
        return result.stdout

    def verify(self, source, status=0, *args):
        self.source.write_text(source)
        return json.loads(self.cli(status, "verify", self.source, *args))

    def reject(self, source, why):
        self.source.write_text(source)
        run = subprocess.run([self.compiler.frontend, "check", self.source],
                             text=True, capture_output=True, timeout=3)
        self.assertEqual(run.returncode, 1, (run.stdout, run.stderr))
        self.assertIn(why, run.stdout)

    def test_evidence_and_counterexample(self):
        report = self.verify(IMPL + SPEC)
        self.assertEqual(report, self.verify(IMPL + SPEC))
        self.assertEqual(report["status"], "equal")
        self.assertEqual(report["cases"], 8)
        self.assertEqual(report["source_sha256"], sha256((IMPL + SPEC).encode()).hexdigest())
        self.assertEqual(report["production_sha256"], sha256(IMPL.encode()).hexdigest())
        check = report["checks"][0]
        self.assertEqual(check["expected_sha256"], sha256(array("Q", [0, 1] * 4)).hexdigest())
        self.assertEqual(check["actual_sha256"], check["expected_sha256"])
        self.assertTrue(check["oracle"])
        bad = self.verify(IMPL.replace("2 }", "3 }") + SPEC, 3, "--expect-spec", report["spec_set_sha256"])
        self.assertEqual(bad["checks"][0]["first"], {"args": [2], "actual": 2, "expected": 0})
        self.assertEqual(bad["checks"][0]["mismatches"], 4)
        self.assertNotEqual(bad["checks"][0]["actual_sha256"], check["expected_sha256"])

    def test_scopes_and_compatibility(self):
        for program, why in [
            (IMPL + SPEC.replace("x % 2", "h(x)"), "unknown function"),
            (IMPL.replace("a % 2", "h(a)") + SPEC.replace("fn f", "fn h(n:u64)->u64 no_panic { n } fn f"),
             "unknown function"),
            (IMPL + SPEC.replace("x % 2", "x / 0"), "divisor"),
            (IMPL + SPEC.replace("<=7", "<=9"), "precondition"),
            (IMPL + SPEC.replace("fn f", "fn other"), "independently"),
            (IMPL + SPEC.replace("spec f", "spec other"), "unknown spec"),
            (IMPL + SPEC.replace("no_panic", ""), "no_panic"),
            (IMPL + SPEC.replace("x:u64", "x:u64,y:u64"), "arity"),
            (IMPL + SPEC.replace("{ x", "ensures result <= 1 { x"), "weakens"),
            (IMPL + SPEC + SPEC, "duplicate spec"),
            (IMPL + SPEC + STREAM, "after all functions"),
            (IMPL + "spec f {" + IMPL + SPEC + "}", "nested"),
            (IMPL + SPEC.replace("spec f", "spec f over [0] through 1"), "stream main"),
            (STREAM + "spec main {" + STREAM + "}", "alphabet"),
            (STREAM + "spec main over [] through 3 {}", "empty byte"),
            (STREAM + "spec main over [0,0] through 3 {}", "duplicate alphabet"),
            (STREAM + "spec main over [256] through 3 {}", "must be bytes"),
            (IMPL + SPEC[:-2], "unterminated"),
        ]:
            with self.subTest(source=program):
                self.reject(program, why)

    def test_mixed_checks_and_binary_domain(self):
        program = IMPL + STREAM + SPEC + "spec main over [255,0,] through 2 {" + STREAM + "}"
        report = self.verify(program)
        self.assertEqual([c["cases"] for c in report["checks"]], [8, 7])
        self.assertEqual(report["cases"], 15)
        self.assertEqual(report["checks"][1]["domain"], {"alphabet_hex": "00ff", "max_length": 2})
        bad = self.verify(program.replace("s.len()", "0", 1), 3)
        self.assertEqual(bad["checks"][1]["first"]["input_hex"], "00")
        self.assertEqual(bad["checks"][0]["status"], "equal")
        self.assertEqual(bad["status"], "different")
        # A later budget failure must never leave an overall green report.
        refused = self.verify(program.replace("through 2", "through 17"), 2)
        self.assertEqual(refused["status"], "inconclusive")
        self.assertEqual(refused["checks"][0]["status"], "equal")
        self.assertEqual(refused["checks"][1]["status"], "inconclusive")

    def test_budget_and_incomplete_reports(self):
        for source in (IMPL, IMPL + SPEC.replace("x % 2", "x/0"),
                       (IMPL + SPEC).replace("requires a<=8", "").replace("requires x<=7", "")):
            self.assertEqual(self.verify(source, 2)["status"], "inconclusive")
        self.source.write_text(IMPL + SPEC)
        with patch("verify.sweep", return_value=array("Q", [0])):
            report = evidence.run(self.compiler, self.source)
            self.assertEqual(report["status"], "inconclusive")
            self.assertIn("incomplete", report["reason"])
        with patch("oracle.split_specs", return_value=(1, [])):
            self.assertIn("disagree", evidence.run(self.compiler, self.source)["reason"])

    def test_spec_is_erased_and_split_on_bytes(self):
        original = IMPL + STREAM + "// é } spec f { \r\n"
        annotated = original + SPEC + 'spec main over [0] through 0 {' + STREAM.replace(
            "out.print!(s.len());", 'out.write!("}"); // {\r\n') + "}"
        self.source.write_bytes(original.encode())
        before = [self.compiler.request(mode, self.source) for mode in ("emit", "asm", "instances")]
        self.source.write_bytes(annotated.encode())
        self.assertEqual(before, [self.compiler.request(mode, self.source)
                                  for mode in ("emit", "asm", "instances")])
        end, blocks = oracle.split_specs(annotated)
        self.assertEqual(end, len(original.encode()))
        self.assertEqual(json.loads(self.cli(0, "specs", self.source)), {"production_end": end, "specs": blocks})
        self.assertTrue(self.compiler.interface(self.source)["f"]["has_spec"])

    def test_reference_pin_and_review(self):
        original = IMPL + SPEC
        pin = self.verify(original)["spec_set_sha256"]
        before = self.source.with_name("before.ruex")
        before.write_text(original)
        self.verify("// shifted\n" + original, 0, "--expect-spec", pin)
        self.cli(0, "diff", before, self.source)
        for change in (SPEC.replace("7", "6"), SPEC.replace("% 2", "% 3"), ""):
            self.verify(IMPL + change, 2, "--expect-spec", pin)
            self.assertIn("executable specification", self.cli(3, "diff", before, self.source))

    def test_snapshot_stays_stable_if_source_is_replaced(self):
        self.source.write_text(IMPL + SPEC)
        split = evidence.split

        def replace_source(*args):
            self.source.write_text("invalid program")
            return split(*args)

        with patch("evidence.split", side_effect=replace_source):
            report = evidence.run(self.compiler, self.source)
        self.assertEqual(report["status"], "equal")
        self.assertEqual(report["source_sha256"], sha256((IMPL + SPEC).encode()).hexdigest())
