"""Concrete record semantics and differential tests for both native backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from oracle import ContractViolation, MAX, Program, SourceError, Trap
from testing import compiler_for_tests


RECORDS = """
struct Unit { value: u64 <= 99 }
struct Line { price: u64 <= 2500, qty: u64 <= 99, }

fn main() -> u64 no_panic {
    let line = make(unit(3), 100);
    let subtotal = total(line);
    let Unit = 1;
    total(if subtotal > 0 { line } else { make(unit(4), 2) })
        + make(unit(5), 2).qty + (if 0 == Unit { unit(7) } else { unit(9) }).value
}

fn unit(n: u64) -> Unit no_panic requires n <= 99 { Unit { value: n } }
fn make(quantity: Unit, price: u64) -> Line no_panic requires price <= 2500 {
    Line { price: price, qty: quantity.value, }
}
fn total(line: Line) -> u64 no_panic ensures result <= 247500 { line.price * line.qty }
"""

EFFECTS = """
struct Items { first: u64, middle: u64, last: u64 }

fn main!(borrow log: Console) -> u64 {
    let rec = Items { first: note!(borrow log, 5), middle: MIDDLE, last: note!(borrow log, 8) };
    log.print!(rec.middle);
    rec.last
}

fn note!(borrow out: Console, n: u64) -> u64 no_panic { out.print!(n); n }
fn divide(n: u64) -> u64 { 1 / n }
"""

PRINT_FIELD = """
struct Line { print: u64 }
fn main!(borrow log: Console) -> u64 no_panic {
    let line = Line { print: 29 };
    log.print!(line.print);
    line.print
}
"""


def wide_record():
    fields = ", ".join(f"f{i}: u64 <= 40" for i in range(16))
    values = ", ".join(f"f{i}: {i}" for i in range(15)) + ", f15: n"
    return f"""
        struct Wide {{ {fields} }}
        struct Unit {{ value: u64 <= 99 }}
        fn main() -> u64 no_panic {{ combine(100, wide(39), 9, Unit {{ value: 7 }}) }}
        fn wide(n: u64) -> Wide no_panic requires n <= 40 {{ Wide {{ {values} }} }}
        fn combine(a: u64, w: Wide, b: u64, last: Unit) -> u64 no_panic
            requires a <= 100 requires b <= 100 {{ a + w.f0 + w.f7 + w.f15 + b + last.value }}
    """


class RecordInterpreter(unittest.TestCase):
    def test_construction_and_selection(self):
        program = Program(RECORDS)
        self.assertEqual(program.run(), 314)
        unit = program.run("unit", 99)
        self.assertEqual((unit.name, unit.values), ("Unit", (99,)))
        line = program.run("make", unit, 2500)
        self.assertEqual((line.name, line.values), ("Line", (2500, 99)))
        self.assertEqual(program.run("total", line), 247500)
        with self.assertRaisesRegex(SourceError, "argument of type Line"):
            program.run("total", unit)
        self.assertEqual(Program(wide_record()).run(), 162)

    def test_field_contract_and_shape(self):
        for source, problem in [
            ("struct A { x:u64 <= 1 } fn main()->u64 { A { x:2 }.x }", "A.x requires <= 1, got 2"),
            (f"struct A {{ x:u64 != {MAX} }} fn main()->u64 {{ A {{ x:{MAX} }}.x }}",
             f"A.x requires != {MAX}, got {MAX}"),
        ]:
            with self.subTest(source=source), self.assertRaisesRegex(ContractViolation, problem):
                Program(source).run()
        for struct, literal in [
            ("struct A {}", "A {}"),
            ("struct A { x:u64, y:u64 }", "A { y:0, x:0 }"),
            ("struct A { x:u64, y:u64 }", "A { x:0 }"),
        ]:
            with self.subTest(literal=literal), self.assertRaises(SourceError):
                Program(f"{struct} fn main()->u64 {{ {literal}.x }}")

    def test_initializer_effects_and_traps(self):
        output = []
        source = EFFECTS.replace("MIDDLE", f"note!(borrow log, {MAX})")
        self.assertEqual(Program(source).run(emit=output.append), 8)
        self.assertEqual(output, [5, MAX, 8, MAX])
        output.clear()
        with self.assertRaisesRegex(Trap, "zero divisor"):
            Program(EFFECTS.replace("MIDDLE", "divide(0)")).run(emit=output.append)
        self.assertEqual(output, [5])

    def test_print_field_is_a_value(self):
        output = []
        self.assertEqual(Program(PRINT_FIELD).run(emit=output.append), 29)
        self.assertEqual(output, [29])


class RecordNative(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory(prefix="ruex-record-oracle-")
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "records.ruex"
        cls.binary = Path(work.name) / "records"
        cls.backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            cls.backends.append("x64")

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
                self.assertEqual(run.returncode, status, (run.stdout, run.stderr))
                self.assertEqual(run.stdout, expected)

    def test_records_at_native_call_boundaries(self):
        self.compare(RECORDS)
        self.compare(wide_record())

    def test_native_initializer_order_and_traps(self):
        self.compare(EFFECTS.replace("MIDDLE", f"note!(borrow log, {MAX})"))
        self.compare(EFFECTS.replace("MIDDLE", "divide(0)"))

    def test_native_print_field(self):
        self.compare(PRINT_FIELD)


if __name__ == "__main__":
    unittest.main(verbosity=2)
