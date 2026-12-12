"""Exercise scoped slice borrowing and checked indexing on both backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from ruex import HERE
from testing import compiler_for_tests


LENGTH = "fn length(borrow xs: [u64]) -> u64 no_panic { xs.len() }\n"


class Slices(unittest.TestCase):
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

    def test_outdegree_sample(self):
        self.assert_output(HERE / "samples" / "outdegree.ruex", "2\n")

    def test_forward_reuse_and_index(self):
        self.source.write_text("""
struct Edge { before: u64, after: u64 }

fn inspect!(borrow out: Console, index: u64, borrow xs: [Edge], task: u64) -> u64 no_panic {
    out.print!(xs.len());
    out.print!(outdegree(task, borrow xs));
    before_at(borrow xs, index)
}

fn outdegree(task: u64, borrow xs: [Edge]) -> u64 no_panic {
    xs.count_where(|edge| edge.before == task)
}

fn before_at(borrow xs: [Edge], i: u64) -> u64 no_panic {
    if xs.len() > i { xs[i].before } else { 99 }
}

fn main!(borrow out: Console) -> u64 no_panic {
    let edges: [Edge] = [Edge { before: 1, after: 0 }, Edge { before: 0, after: 2 },
                         Edge { before: 1, after: 1 }];
    let empty: [Edge] = [];
    let numbers: [u64] = [0, 7, 7, 4];
    let no_numbers: [u64] = [];
    out.print!(inspect!(borrow out, 1, borrow edges, 1));
    out.print!(inspect!(borrow out, 0, borrow empty, 1));
    out.print!(numbers.count_where(|n| n >= 7));
    out.print!(no_numbers.len());
    out.print!(numbers[3]);
    out.print!(edges[0].after);
    edges[2].before
}
""", encoding="utf-8")
        self.assert_output(self.source, "3\n2\n0\n0\n0\n99\n2\n0\n4\n0\n1\n")

    def test_index_must_be_strictly_below_this_slice_length(self):
        cases = {
            "missing guard": "fn f(borrow xs: [u64], i: u64) -> u64 no_panic { xs[i] }",
            "off-by-one guard": ("fn f(borrow xs: [u64], i: u64) -> u64 no_panic "
                                 "{ if i <= xs.len() { xs[i] } else { 0 } }"),
            "guard of different slice": ("fn f(borrow xs: [u64], borrow ys: [u64], i: u64) -> u64 no_panic "
                                         "{ if i < xs.len() { ys[i] } else { 0 } }"),
            "guard of different index": ("fn f(borrow xs: [u64], i: u64, j: u64) -> u64 no_panic "
                                         "{ if i < xs.len() { xs[j] } else { 0 } }"),
            "fixed owner is too short": "fn f() -> u64 no_panic { let a: [u64] = [1, 2]; a[2] }",
            "empty owner has no first element": "fn f() -> u64 no_panic { let a: [u64] = []; a[0] }",
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.assertIn("index may be out of bounds", self.reject(program))

    def test_slice_only_flows_through_explicit_named_borrows(self):
        cases = {
            "array requires an explicit element type": "fn f() -> u64 { let a = [1]; 0 }",
            "by-value parameter": "fn f(xs: [u64]) -> u64 { 0 }",
            "array as result": "fn f(borrow xs: [u64]) -> [u64] { xs }",
            "non-owner let binding": "fn f(borrow xs: [u64]) -> u64 { let saved = xs; 0 }",
            "non-owner typed let binding": "fn f(borrow xs: [u64]) -> u64 { let saved: [u64] = xs; 0 }",
            "mutation of a borrowed element": "fn f(borrow xs: [u64]) -> u64 { xs[0] = 1; 0 }",
            "mutation of an owned element": "fn f() -> u64 { let a: [u64] = [1]; a[0] = 2; 0 }",
            "missing borrow marker": LENGTH + "fn f(borrow xs: [u64]) -> u64 { length(xs) }",
            "borrow a scalar": LENGTH + "fn f(n: u64) -> u64 { length(borrow n) }",
            "borrow a literal": LENGTH + "fn f() -> u64 { length(borrow [1]) }",
            "borrow as a type argument": ("fn ignore<T>(x: T) -> u64 { 0 } "
                                          "fn f(borrow xs: [u64]) -> u64 { ignore(borrow xs) }"),
            "borrow outside the owner scope": (LENGTH + "fn f() -> u64 "
                                               "{ let n = if 0 == 0 { let a: [u64] = [1]; 0 } else { 0 }; "
                                               "length(borrow a) }"),
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.reject(program)

    def test_slice_element_types_and_predicate_types(self):
        types = "struct Edge { before: u64, after: u64 } struct Arc { before: u64, after: u64 }\n"
        cases = {
            "nominal slice mismatch": ("fn f(borrow xs: [Edge]) -> u64 { xs.len() } "
                                       "fn g(borrow xs: [Arc]) -> u64 { f(borrow xs) }"),
            "initializer has wrong element type": "fn f() -> u64 { let a: [Edge] = [1]; 0 }",
            "abstract element type": "fn f<T>(borrow xs: [T], x: T) -> u64 { xs.len() }",
            "predicate compares an entire record":
                "fn f(borrow xs: [Edge], task: u64) -> u64 { xs.count_where(|edge| edge == task) }",
            "predicate requires a comparison": "fn f(borrow xs: [u64]) -> u64 { xs.count_where(|x| x) }",
            "predicate binding does not escape":
                "fn f(borrow xs: [u64]) -> u64 { let n = xs.count_where(|x| x == 0); x }",
        }
        for description, program in cases.items():
            with self.subTest(description=description):
                self.reject(types + program)

    def test_count_predicate_must_also_be_panic_free(self):
        self.assertIn("divisor", self.reject(
            "fn f(borrow xs: [u64], d: u64) -> u64 no_panic { xs.count_where(|x| x / d == 0) }"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
