"""Exercise checked Console effects and their observable order on both backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from testing import compiler_for_tests
from ruex import HERE, review


class ConsoleEffects(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "test.ruex"

    def check(self, program, status=0):
        self.source.write_text(program, encoding="utf-8")
        run = subprocess.run([self.compiler.frontend, "check", self.source],
                             capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, status, (program, run.stdout, run.stderr))
        if status:
            self.assertRegex(run.stdout, r"^\d+:\d+: \S")
        return run.stdout

    def assert_output(self, source, expected):
        for backend in ("host", "x64"):
            with self.subTest(backend=backend):
                if backend == "x64" and not (
                        platform.system() == "Linux" and platform.machine() == "x86_64"
                        and shutil.which("cc")):
                    self.skipTest("requires x86-64 Linux and cc")
                binary = self.source.with_suffix(".out")
                self.compiler.build(source, binary, backend=backend)
                run = subprocess.run([binary], capture_output=True, text=True, timeout=5)
                self.assertEqual((run.returncode, run.stdout, run.stderr), (0, expected, ""))

    def test_raw_writes_are_checked_even_with_a_console(self):
        signature = "fn send!(borrow out:Console, n:u64) -> u64 no_panic "
        body = "{ out.write!(n); 0 }"
        self.check(signature + "requires n <= 255 " + body)
        self.check(signature + "{ if n > 255 { return 1; } out.write!(n); 0 }")
        self.assertIn("expects a byte", self.check(signature + body, 1))
        self.assertIn("expects a byte", self.check(signature + "requires n <= 256 " + body, 1))
        for statement in ('out.write!(65);', 'out.write!("ok");'):
            source = "fn f(borrow out:Console) -> u64 { " + statement + " 0 }"
            self.assertIn("requires '!'", self.check(source, 1))
        for literal in (r'"\0"', r'"\x00"', '"π"', '"a\nb"'):
            self.check(signature + "{ out.write!(" + literal + "); 0 }", 1)

    def test_report(self):
        self.assert_output(HERE / "samples" / "report.ruex", "18\n60\n42\n")

    def test_nested_calls_and_print_order(self):
        self.source.write_text("""
fn main!(borrow log: Console) -> u64 no_panic {
    let x = if 2 > 1 {
        log.print!(1);
        quiet(borrow log, 7)
    } else {
        log.print!(90);
        0
    };
    log.print!(pair(write!(borrow log, x), write!(borrow log, 8)));
    let sum = write!(borrow log, 9) + write!(borrow log, 10);
    log.print!(18446744073709551615);
    sum
}

fn quiet(borrow out: Console, x: u64) -> u64 no_panic
    requires x <= 20 ensures result <= 20 { x }

fn write!(borrow out: Console, x: u64) -> u64 no_panic
    requires x <= 20 ensures result <= 20 { out.print!(x); x }

fn pair(a: u64, b: u64) -> u64 no_panic
    requires a <= 20 requires b <= 20 { a * 10 + b }
""", encoding="utf-8")
        self.assert_output(self.source, "1\n7\n8\n78\n9\n10\n18446744073709551615\n19\n")

    def test_requires_explicit_effect_at_call_and_definition(self):
        writer = "fn write!(borrow out: Console) -> u64 { out.print!(1); 0 }\n"
        reader = "fn quiet(borrow out: Console) -> u64 { 0 }\n"
        cases = {
            "print in plain function": "fn f(borrow out: Console) -> u64 { out.print!(1); 0 }",
            "plain caller of writer": writer + "fn f(borrow out: Console) -> u64 { write!(borrow out) }",
            "missing call bang": writer + "fn f!(borrow out: Console) -> u64 { write(borrow out) }",
            "extra call bang": reader + "fn f!(borrow out: Console) -> u64 { quiet!(borrow out) }",
            "missing print bang": "fn f!(borrow out: Console) -> u64 { out.print(1); 0 }",
            "print used as a value": "fn f!(borrow out: Console) -> u64 { let n = out.print!(1); n }",
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.check(program, status=1)

    def test_print_and_borrow_diagnostics(self):
        bad = "fn f!(borrow out: Console) -> u64 { let n = out.print!(1); n }"
        self.assertIn("print! is a statement", self.check(bad, status=1))
        missing = ("fn report!(borrow out: Console) -> u64 { out.print!(1); 1 } "
                   "fn main!(borrow log: Console) -> u64 { report!() }")
        self.assertIn("report expects 'borrow <console>'", self.check(missing, status=1))

    def test_only_the_declared_console_can_be_borrowed(self):
        writer = "fn write!(borrow out: Console, n: u64) -> u64 { out.print!(n); n }\n"
        cases = {
            "numeric receiver": "fn f!(borrow out: Console, n: u64) -> u64 { n.print!(1); 0 }",
            "fabricated receiver": "fn f!(borrow out: Console) -> u64 { fake.print!(1); 0 }",
            "console after numeric parameter": "fn f!(n: u64, borrow out: Console) -> u64 { n }",
            "second console": "fn f!(borrow out: Console, borrow other: Console) -> u64 { 0 }",
            "owned console": "fn f!(out: Console) -> u64 { 0 }",
            "numeric result from console": "fn f(borrow out: Console) -> u64 { out }",
            "console as result type": "fn f(borrow out: Console) -> Console { out }",
            "bind console as local": "fn f(borrow out: Console) -> u64 { let saved = out; 0 }",
            "missing borrow": writer + "fn f!(borrow out: Console) -> u64 { write!(1) }",
            "wrong borrowed name": writer + "fn f!(borrow out: Console) -> u64 { write!(borrow fake, 1) }",
            "late borrow": writer + "fn f!(borrow out: Console) -> u64 { write!(1, borrow out) }",
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.check(program, status=1)

    def test_no_panic_is_checked_separately(self):
        writer = "fn write!(borrow out: Console, d: u64) -> u64 { out.print!(1 / d); 0 }\n"
        self.check(writer + "fn f!(borrow out: Console) -> u64 { write!(borrow out, 1) }")
        self.assertIn("no_panic", self.check(writer.replace("u64 {", "u64 no_panic {"), status=1))
        self.assertIn("no_panic", self.check(
            writer + "fn f!(borrow out: Console) -> u64 no_panic { write!(borrow out, 1) }", status=1))

    def test_numeric_precondition_still_applies_after_console_argument(self):
        source = (HERE / "samples" / "report.ruex").read_text(encoding="utf-8")
        problem = source.replace("18, 60", "18, 101")
        self.assertIn("requires for report.target", self.check(problem, status=1))

    def test_interface_distinguishes_capability_parameters_and_effects(self):
        declared = "requires value <= 99 ensures result <= 99"
        self.check(f"fn report(value: u64) -> u64 no_panic {declared} {{ value }}")
        numeric = self.compiler.interface(self.source)
        self.check(f"fn report(borrow out: Console, value: u64) -> u64 no_panic {declared} {{ value }}")
        borrowed = self.compiler.interface(self.source)
        self.check(f"fn report!(borrow out: Console, value: u64) -> u64 no_panic {declared} "
                   "{ out.print!(value); value }")
        writing = self.compiler.interface(self.source)

        self.assertEqual(writing["report"]["requires"], [[0, 99]])
        self.assertEqual(borrowed["report"]["capabilities"], ["Console"])
        self.assertEqual(writing["report"]["effects"], ["Console.write"])
        self.assertEqual(list(review(numeric, borrowed)), ["report: changed capability parameters"])
        self.assertEqual(list(review(borrowed, writing)), ["report: added effect Console.write"])
        self.assertEqual(list(review(writing, borrowed)), ["report: call no longer accepts '!'"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
