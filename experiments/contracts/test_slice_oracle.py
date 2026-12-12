"""Concrete slice semantics and differential checks against both native backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from oracle import ContractViolation, MAX, Program, SourceError, Trap
from testing import compiler_for_tests
from verify import compare


DEGREE = """
struct Edge { before: u64, after: u64 }

fn main() -> u64 no_panic { degree(TASK) }
fn degree(task: u64) -> u64 no_panic requires task <= 4 ensures result <= 4 {
    let flags: [u64] = [];
    let edges: [Edge] = [Edge { before: 1, after: 4 }, Edge { before: 3, after: 1 },
                         Edge { before: 1, after: 2 }, Edge { before: 1, after: 0 },];
    forward(task, borrow flags, borrow edges)
}
fn forward(task: u64, borrow flags: [u64], borrow xs: [Edge]) -> u64 no_panic
    ensures result <= xs.len()
{
    if flags.len() == 0 { return outdegree(borrow xs, task); }
    0
}
fn outdegree(borrow xs: [Edge], task: u64) -> u64 no_panic ensures result <= xs.len() {
    xs.count_where(|e| e.before == task)
}
"""

NESTED_EFFECTS = """
struct Edge { before: u64, after: u64 }

fn main!(borrow out: Console) -> u64 no_panic {
    let keys: [u64] = [show!(borrow out, 20, 0), show!(borrow out, 21, 1), 2];
    let edges: [Edge] = [Edge { before: 1, after: 11 }, Edge { before: 2, after: 12 },
                         Edge { before: 1, after: 13 }];
    tally!(borrow out, borrow keys, 1, borrow edges)
}
fn tally!(borrow out: Console, borrow keys: [u64], chosen: u64, borrow xs: [Edge]) -> u64 no_panic {
    let table: [u64] = [0, 1];
    keys.count_where(|key| show!(borrow out, key, key) ==
        xs.count_where(|e| show!(borrow out, e.after, e.before) == if table[1] == chosen { key } else { 0 }))
}
fn show!(borrow out: Console, tag: u64, value: u64) -> u64 no_panic {
    out.print!(tag);
    value
}
"""

EMPTY = """
fn main() -> u64 {
    let empty: [u64] = [];
    if empty.len() == 0 { empty.count_where(|x| divide(0) == x) } else { 1 }
}
fn divide(x: u64) -> u64 { 1 / x }
"""

INDEX = """
struct Pair { left: u64, right: u64 }
fn main!(borrow out: Console) -> u64 {
    let rows: [Pair] = [Pair { left: 7, right: 11 }, Pair { left: 13, right: 17 }];
    out.print!(rows.len());
    read!(borrow out, INDEX, borrow rows)
}
fn read!(borrow out: Console, i: u64, borrow xs: [Pair]) -> u64 {
    out.print!(i);
    xs[i].right
}
"""

PREDICATE_TRAP = """
fn main!(borrow out: Console) -> u64 {
    let values: [u64] = [7, 8];
    let indices: [u64] = [0, 2, 1];
    indices.count_where(|i| values[note!(borrow out, i)] > 0)
}
fn note!(borrow out: Console, index: u64) -> u64 no_panic { out.print!(index); index }
"""

DEPENDENT = """
fn main() -> u64 {
    let unrelated: [u64] = [];
    let data: [u64] = [2, 3];
    count(borrow unrelated, borrow data)
}
fn count(borrow other: [u64], borrow xs: [u64]) -> u64
    ensures result <= xs.len() ensures result <= 4 { BODY }
"""


class SliceInterpreter(unittest.TestCase):
    def test_degree_and_empty_owner(self):
        program = Program(DEGREE.replace("TASK", "1"))
        self.assertEqual(program.run(), 3)
        self.assertEqual([program.run("degree", i) for i in range(5)], [0, 3, 0, 1, 0])
        self.assertEqual(Program(EMPTY).run(), 0)

    def test_nested_count_effect_order(self):
        output = []
        self.assertEqual(Program(NESTED_EFFECTS).run(emit=output.append), 1)
        self.assertEqual(output, [20, 21, 0, 11, 12, 13, 1, 11, 12, 13, 2, 11, 12, 13])

    def test_index_effects_and_bounds(self):
        output = []
        self.assertEqual(Program(INDEX.replace("INDEX", "1")).run(emit=output.append), 17)
        self.assertEqual(output, [2, 1])
        for index in (2, MAX):
            with self.subTest(index=index):
                output.clear()
                with self.assertRaisesRegex(Trap, f"index {index} out of bounds for length 2"):
                    Program(INDEX.replace("INDEX", str(index))).run(emit=output.append)
                self.assertEqual(output, [2, index])
        output.clear()
        with self.assertRaisesRegex(Trap, "index 2 out of bounds for length 2"):
            Program(PREDICATE_TRAP).run(emit=output.append)
        self.assertEqual(output, [0, 2])

    def test_slice_cannot_escape(self):
        helper = "fn len_of(borrow xs:[u64]) -> u64 { xs.len() }"
        for expr in ("xs", "len_of(xs)", "let copy = xs; copy.len()"):
            with self.subTest(expr=expr), self.assertRaisesRegex(SourceError, "slice must be borrowed"):
                Program(f"fn main()->u64 {{ let xs:[u64] = [1]; {expr} }} " + helper).run()

    def test_length_postcondition(self):
        valid = DEPENDENT.replace("BODY", "xs.count_where(|x| x > 0)")
        self.assertEqual(Program(valid).run(), 2)
        self.assertEqual(Program(valid.replace("[2, 3]", "[]")).run(), 0)
        false_length = DEPENDENT.replace("BODY", "xs.len() + 1")
        with self.assertRaisesRegex(ContractViolation, r"result <= xs\.len\(\) \(2\), got 3"):
            Program(false_length).run()
        with self.assertRaisesRegex(ContractViolation, "result <= 1, got 2"):
            Program(valid.replace("result <= 4", "result <= 1")).run()


class SliceNative(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory(prefix="ruex-slice-oracle-")
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "slice.ruex"
        cls.binary = Path(work.name) / "slice"
        cls.backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            cls.backends.append("x64")

    def compare_native(self, source):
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
                self.assertEqual((run.returncode, run.stdout), (status, expected), run.stderr)

    def test_native_views_and_empty_owner(self):
        self.compare_native(DEGREE.replace("TASK", "1"))
        self.compare_native(EMPTY)

    def test_native_nested_effects_and_index(self):
        self.compare_native(NESTED_EFFECTS)
        for index in (1, 2, MAX):
            with self.subTest(index=index):
                self.compare_native(INDEX.replace("INDEX", str(index)))
        self.compare_native(PREDICATE_TRAP)

    def test_verify_scalar_wrapper(self):
        if "x64" not in self.backends:
            self.skipTest("requires x86-64 Linux and cc")
        self.source.write_text(DEGREE.replace("TASK", "0"), encoding="utf-8")
        reference = self.source.with_name("spec.ruex")
        reference.write_text("fn degree(task:u64) -> u64 no_panic requires task <= 4 { "
                             "if task == 1 { 3 } else { if task == 3 { 1 } else { 0 } } }",
                             encoding="utf-8")
        report = compare(self.compiler, self.source, reference, "degree", oracle=True)
        self.assertEqual((report["status"], report["cases"], report["oracle"]), ("equal", 5, True))


if __name__ == "__main__":
    unittest.main(verbosity=2)
