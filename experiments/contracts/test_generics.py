"""Exercise generic function checking and instantiated behavior on both backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from ruex import HERE
from testing import compiler_for_tests


CHOOSE = ("fn choose<T>(flag: u64, a: T, b: T) -> T no_panic requires flag <= 1 "
          "{ if flag == 0 { a } else { b } }\n")
PASS = "fn pass<Payload>(x: Payload) -> Payload no_panic { x }\n"


class Generics(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "test.ruex"

    def reject(self, program):
        self.source.write_text(program, encoding="utf-8")
        run = subprocess.run([self.compiler.frontend, "check", self.source],
                             capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, 1, (program, run.stdout, run.stderr))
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

    def test_departure_sample(self):
        self.assert_output(HERE / "samples" / "generic.ruex", "20\n42\n")

    def test_forwarding_with_effects_and_different_value_widths(self):
        self.source.write_text("""
struct Ticket { zone: u64 <= 9, gate: u64 <= 9 }
struct Permit { office: u64 <= 9 }

fn main!(borrow out: Console) -> u64 no_panic {
    let ticket = route!(borrow out, 1, Ticket { zone: 1, gate: 3 }, Ticket { zone: 2, gate: 4 });
    let permit = route!(borrow out, 0, Permit { office: 5 }, Permit { office: 6 });
    let divisor = note!(borrow out, 9, 2);
    let share = if divisor == 0 { 0 } else { 84 / divisor };
    out.print!(share);
    ticket.gate * 10 + permit.office
}

fn route!<Choice>(borrow log: Console, flag: u64, x: Choice, y: Choice) -> Choice no_panic
    requires flag <= 1
{
    note!(borrow log, 7 + flag, choose(flag, x, y))
}

fn note!<Value>(borrow out: Console, marker: u64, x: Value) -> Value no_panic
    requires marker != 0
{
    out.print!(marker);
    pass(x)
}
""" + CHOOSE + PASS, encoding="utf-8")
        self.assert_output(self.source, "8\n7\n9\n42\n45\n")

    def test_reject_mixed_inferred_types(self):
        declarations = "struct Gate { number: u64 } struct Zone { number: u64 }\n"
        cases = {
            "two same-shaped nominal records":
                "fn f(g: Gate, z: Zone) -> Gate { choose(0, g, z) }",
            "scalar and record": "fn f(g: Gate) -> Gate { choose(0, 1, g) }",
            "parameter and concrete scalar": "fn f<X>(x: X) -> X { choose(0, x, 1) }",
            "inferred scalar result does not match nominal return":
                "fn f() -> Gate { choose(0, 1, 2) }",
            "inferred record result does not match nominal return":
                "fn f(g: Gate) -> Zone { choose(0, g, g) }",
        }
        for description, function in cases.items():
            with self.subTest(description=description):
                self.reject(declarations + CHOOSE + function)

    def test_reject_operations_on_abstract_values_even_in_dormant_code(self):
        cases = {
            "arithmetic": "fn f<T>(x: T) -> u64 { x + 1 }",
            "ordered comparison": "fn f<T>(x: T, y: T) -> T { if x < y { x } else { y } }",
            "field projection": "fn f<T>(x: T) -> u64 { x.number }",
            "abstract value as concrete field":
                "struct Gate { number: u64 } fn f<T>(x: T) -> Gate { Gate { number: x } }",
            "dead arithmetic branch":
                "fn f<T>(x: T) -> T { if 0 == 1 { x + 1 } else { x } }",
            "dead conflicting call":
                CHOOSE + "fn f<X>(x: X) -> X { if 0 == 1 { choose(0, x, 1) } else { x } }",
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.reject(program)

    def test_reject_uninferable_type_and_abstract_numeric_contracts(self):
        cases = {
            "non-inferable return type": "fn f<T>(x: u64) -> T { x }",
            "unused type parameter": "fn f<T>(x: u64) -> u64 { x }",
            "multiple type parameters": "fn f<T, U>(x: T, y: U) -> T { x }",
            "requirement on abstract parameter": "fn f<T>(x: T) -> T requires x <= 9 { x }",
            "result guarantee on abstract value": "fn f<T>(x: T) -> T ensures result <= 9 { x }",
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.reject(program)

    def test_scalar_contracts_and_panic_checks_still_apply(self):
        self.assertIn("requires for choose.flag", self.reject(
            CHOOSE + "fn f() -> u64 { choose(2, 17, 18) }"))
        self.assertIn("cannot establish ensures", self.reject(
            "fn f<T>(x: T, n: u64) -> u64 no_panic ensures result <= 9 { n }"))
        self.assertIn("divisor", self.reject(
            "fn f<T>(x: T, n: u64) -> u64 no_panic { 10 / n }"))
        self.assertIn("no_panic", self.reject(
            PASS.replace(" no_panic", "") + "fn f() -> u64 no_panic { pass(1) }"))

    def test_opaque_result_comes_from_an_opaque_argument(self):
        # A non-T zero must not pollute the result. Both T positions matter.
        safe = PASS + CHOOSE + """
fn relay<U>(x:U, y:U, n:u64)->U no_panic requires n <= 1 {
    pass(choose(n, y, x))
}
fn main()->u64 no_panic ensures result == 42 {
    84 / relay(2, 2, 0)
}
"""
        self.source.write_text(safe, encoding="utf-8")
        self.assert_output(self.source, "42\n")
        for args in ("0, 2", "2, 0"):
            self.assertIn("divisor", self.reject(safe.replace("2, 2, 0", args + ", 0")))
        self.assertIn("cannot establish ensures", self.reject(
            PASS + "fn f() -> u64 no_panic ensures result < 2 { pass(2) }"))
        # A concrete return type may be unrelated to the argument.
        self.assertIn("divisor", self.reject(
            "fn zero<T>(x:T)->u64 no_panic { 0 } fn f()->u64 no_panic { 5 / zero(1) }"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
