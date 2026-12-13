"""Run with python3 experiments/contracts/test_oracle.py from the repo."""

from pathlib import Path
import platform
import random
import shutil
import subprocess
import sys
import tempfile
import unittest

from oracle import ContractViolation, EvaluationLimit, MAX, Program, SourceError, Trap
from testing import compiler_for_tests
from ruex import HERE
from verify import evaluate


SAMPLES = HERE / "samples"
CONSOLE = f"""
fn main!(borrow log: Console) -> u64 no_panic {{
    log.print!(pick(note!(borrow log, 4), note!(borrow log, 5)));
    if 1 == 1 {{ return proxy(borrow log); }}
    log.print!(0);
    0
}}

fn note!(borrow out: Console, x: u64) -> u64 no_panic
    requires x >= 4 requires x <= 5 ensures result >= 4 ensures result <= 5 {{
    out.print!(x);
    x
}}

fn quiet(borrow unused: Console) -> u64 no_panic {{ {MAX} }}
fn proxy(borrow quiet: Console) -> u64 no_panic {{ quiet(borrow quiet) }}

fn pick(x: u64, y: u64) -> u64 no_panic
    requires x >= 4 requires x <= 5 requires y >= 4 requires y <= 5 {{ y }}
"""


class Interpreter(unittest.TestCase):
    def test_reserved_names_and_non_ascii_spaces(self):
        for source in ("fn f(mut:u64)->u64 { mut }", "fn f()->u64 { let interface = 1; 1 }",
                       "fn f()->u64 { let u64 = 1; u64 }", "fn\u00a0f()->u64 { 0 }"):
            with self.subTest(source=source), self.assertRaises(SourceError):
                Program(source)

    def test_expression_semantics(self):
        for expression, expected in [
            ("100 - 20 / 2 * 3 - 4 % 3", 69),
            ("16 / 4 / 2", 2),
            ("16 / (4 / 2)", 8),
            ("16 % 7 * 3", 6),
            (f"{MAX} / 2", MAX // 2),
            (f"{MAX} % 2", 1),
            (f"{MAX} * 1", MAX),
            ("00042", 42),
        ]:
            with self.subTest(expression=expression):
                self.assertEqual(Program(f"fn main() -> u64 {{ {expression} }}").run(), expected)

    def test_traps_and_execution_budget(self):
        for expression in ("1 / 0", "1 % 0", "0 - 1", f"{MAX} + 1", f"{MAX} * 2"):
            with self.subTest(expression=expression), self.assertRaises(Trap):
                Program(f"fn main() -> u64 {{ {expression} }}").run()
        with self.assertRaises(EvaluationLimit):
            Program("fn main() -> u64 { main() }").run()
        with self.assertRaises(EvaluationLimit):
            Program("fn f(x:u64)->u64 { if x == 0 { 1 } else { f(x - 1) + f(x - 1) } }").run("f", 20)

    def test_contracts_and_syntax(self):
        fn = Program("fn f(x:u64)->u64 requires x != 0 ensures result >= 2 { x }")
        self.assertEqual(fn.run("f", MAX), MAX)
        with self.assertRaisesRegex(ContractViolation, "requires"):
            fn.run("f", 0)
        with self.assertRaisesRegex(ContractViolation, "ensures"):
            fn.run("f", 1)
        for expression in ("", "0xff", str(MAX + 1), "3 ^ 1", "1 2"):
            with self.subTest(expression=expression), self.assertRaises(SourceError):
                Program(f"fn main() -> u64 {{ {expression} }}")

    def test_console_capture(self):
        program = Program(CONSOLE)
        output = []
        self.assertEqual(program.run(emit=output.append), MAX)
        self.assertEqual(output, [4, 5, 5])
        output.clear()
        self.assertEqual(program.run("pick", 4, 5, emit=output.append), 5)
        self.assertEqual(output, [])


class Differential(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory(prefix="ruex-oracle-")
        cls.addClassCleanup(temp.cleanup)
        cls.work = Path(temp.name)
        cls.compiler = compiler_for_tests(cls.work)
        cls.source = cls.work / "case.ruex"
        cls.binary = cls.work / "case"
        cls.backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            cls.backends.append("x64")

    def check(self, source, diagnostic=None):
        self.source.write_text(source, encoding="utf-8")
        run = subprocess.run([self.compiler.frontend, "check", self.source],
                             capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, int(diagnostic is not None),
                         (source, run.stdout, run.stderr))
        if diagnostic is not None:
            self.assertIn(diagnostic, run.stdout)

    def compare(self, source):
        output = []
        try:
            output.append(Program(source).run(emit=output.append))
            status = 0
        except Trap:
            status = 101
        expected = "".join(f"{value}\n" for value in output)
        self.source.write_text(source, encoding="utf-8")
        for backend in self.backends:
            with self.subTest(backend=backend):
                self.compiler.build(self.source, self.binary, backend=backend)
                run = subprocess.run([self.binary], capture_output=True, text=True, timeout=5)
                self.assertEqual(run.returncode, status, (source, run.stdout, run.stderr))
                self.assertEqual(run.stdout, expected, source)

    def test_console_native_and_cli(self):
        sample = SAMPLES / "report.ruex"
        self.compare(sample.read_text(encoding="utf-8"))
        self.compare(CONSOLE)
        self.compare("fn main!(borrow log: Console)->u64 { log.print!(4); fail(0) } "
                     "fn fail(d:u64)->u64 { 1 / d }")
        run = subprocess.run([sys.executable, HERE / "oracle.py", sample],
                             capture_output=True, text=True, timeout=5)
        self.assertEqual((run.returncode, run.stdout, run.stderr), (0, "18\n60\n42\n", ""))

    def test_verified_pure_function_with_console_neighbor(self):
        if "x64" not in self.backends:
            self.skipTest("requires x86-64 Linux and cc")
        self.source.write_text(CONSOLE, encoding="utf-8")
        _, results = evaluate(self.compiler, self.source, "pick", oracle=True)
        self.assertEqual(list(results), [4, 5, 4, 5])

    def test_samples_and_rejections(self):
        for sample in ("ratio.ruex", "weakened.ruex"):
            self.compare((SAMPLES / sample).read_text(encoding="utf-8"))
        bad = (SAMPLES / "rejected.ruex").read_text(encoding="utf-8")
        self.check(bad, "divisor may be zero")
        oracle = Program(bad)
        self.assertEqual(oracle.run("quotient", MAX, 1), MAX)
        with self.assertRaises(Trap):
            oracle.run("quotient", 1, 0)

        # Concrete executions preserve the correlation between the two uses of x.
        conservative = "fn f(x:u64)->u64 no_panic { x - (x / 2) }"
        self.check(conservative, "underflow")
        self.assertEqual([Program(conservative).run("f", x) for x in (0, 3, MAX)],
                         [0, 2, 1 << 63])

        for program, diagnostic in [
            ("fn main()->u64 { f(0) } fn f(x:u64)->u64 requires x > 0 { x }", "requires for f.x"),
            ("fn main()->u64 ensures result <= 4 { 5 }", "cannot establish ensures"),
        ]:
            with self.subTest(program=program):
                self.check(program, diagnostic)
                with self.assertRaises(ContractViolation):
                    Program(program).run()

    def test_limits(self):
        for valid, invalid, diagnostic in [
            ("(" * 63 + "1" + ")" * 63, "(" * 64 + "1" + ")" * 64, "nesting limit"),
            ("0 + " * 64 + "1", "0 + " * 65 + "1", "chain limit"),
            ("(" + "0 + " * 63 + "0) + (" + "0 + " * 63 + "1)",
             "(" + "0 + " * 64 + "0) + (" + "0 + " * 63 + "1)", "256 syntax nodes"),
        ]:
            with self.subTest(limit=diagnostic):
                self.compare(f"fn main()->u64 {{ {valid} }}")
                rejected = f"fn main()->u64 {{ {invalid} }}"
                self.check(rejected, diagnostic)
                self.assertEqual(Program(rejected).run(), 1)
        self.check(f"fn main()->u64 {{ {MAX + 1} }}", "exceeds u64")

        def wide_call(arity):
            params = ", ".join(f"p{i}:u64" for i in range(arity))
            values = ", ".join(str(i) for i in range(arity))
            return (f"fn main()->u64 no_panic {{ last({values}) }} "
                    f"fn last({params})->u64 no_panic requires p0 == 0 {{ p{arity - 1} - p0 }}")

        # The first and last arguments travel through different ABI locations.
        self.compare(wide_call(62))
        rejected = wide_call(63)
        self.check(rejected, "nesting limit")
        self.assertEqual(Program(rejected).run(), 62)

    def test_unsigned_control_flow(self):
        functions = f"""
            fn edge(x:u64)->u64 no_panic {{
                if x == 0 {{ return 91; }}
                if x >= {1 << 63} {{ return if x == {MAX} {{ x % 7 }} else {{ x / 3 }}; }}
                if x != 1 {{ x - 1 }} else {{ 7 }}
            }}
        """
        for value in (0, 1, 2, (1 << 63) - 1, 1 << 63, MAX - 1, MAX):
            with self.subTest(value=value):
                self.compare(f"fn main()->u64 no_panic {{ edge({value}) }}" + functions)

    def test_native_traps(self):
        for expr, arg in [("1 / x", 0), ("1 % x", 0), ("x - 1", 0),
                          ("x + 1", MAX), ("x * 2", MAX)]:
            with self.subTest(expression=expr):
                self.compare(f"fn main()->u64 {{ f({arg}) }} fn f(x:u64)->u64 {{ {expr} }}")

    def test_evaluation_paths(self):
        branch = "fn main()->u64 no_panic { if 3 > 2 { 42 } else { bad(0) } }"
        division = " fn bad(x:u64)->u64 { 1 / x }"
        self.compare(branch + division)
        for body in ("let unused = bad(0); 42", "if bad(0) == 0 { 42 } else { 42 }"):
            with self.subTest(body=body):
                self.compare(f"fn main()->u64 {{ {body} }}" + division)

    def test_generated_control_flow(self):
        rng = random.Random(173)
        for case in range(6):
            pivot = rng.randint(2, 10)
            bump = rng.randint(1, 7)
            modulus = rng.randint(2, 9)
            multiplier = rng.randint(1, 9)
            routed = "route(x, y)"
            local = "if y < 2 { 200 } else { 200 - (x * y) }"
            condition, yes, no = [
                (f"x < {pivot}", routed, local),
                (f"x >= {pivot}", local, routed),
                (f"{pivot - 1} < x", local, routed),
            ][case % 3]
            library = f"""
                fn choose(x:u64,y:u64)->u64 no_panic
                    requires x <= 12 requires y <= 12 ensures result <= 200 {{
                    if y == 0 {{ return if x <= {pivot} {{ x + {bump} }} else {{ x % {modulus} }}; }}
                    if {condition} {{ {yes} }} else {{ {no} }}
                }}
                fn route(x:u64,y:u64)->u64 no_panic
                    requires x <= 12 requires y != 0 ensures result <= 200 {{
                    (x * {multiplier} + {bump}) / y
                }}
            """
            self.check(library)
            oracle = Program(library)
            for x in range(13):
                for y in range(13):
                    with self.subTest(pivot=pivot, x=x, y=y):
                        self.assertLessEqual(oracle.run("choose", x, y), 200)
            for x, y in [(0, 0), (pivot + 1, 0), (pivot - 1, 12), (pivot, 1), (12, 12)]:
                with self.subTest(pivot=pivot, x=x, y=y):
                    self.compare(f"fn main()->u64 no_panic {{ choose({x}, {y}) }}" + library)
            weakened_guard = library.replace("if y == 0", "if y == 1")
            self.check(weakened_guard, "requires for route.y")
            with self.assertRaisesRegex(ContractViolation, "route requires y != 0"):
                Program(weakened_guard).run("choose", 0, 0)

    def test_let_scope_and_expression_comparison(self):
        source = f"""
            fn main()->u64 no_panic {{ f({MAX}, 7) }}
            fn f(x:u64, y:u64)->u64 no_panic requires y <= 9 {{
                let rem = x % 9;
                if rem == y {{ return x; }}
                let low = if rem + 1 < y + 0 {{ let offset = 2; rem + offset }}
                    else {{ let offset = 3; rem + offset }};
                low + rem
            }}
        """
        self.compare(source)
        self.compare(source.replace(f"f({MAX}, 7)", f"f({MAX}, 6)"))
        self.compare(source.replace(f"f({MAX}, 7)", f"f({MAX}, 9)"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
