"""Check nominal record values and field refinements on both backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from testing import compiler_for_tests
from ruex import HERE, review


POINT = "struct Point { column: u64 < 800, row: u64 < 600 }\n"
WINDOW_POINT = "struct WindowPoint { column: u64 < 800, row: u64 < 600 }\n"


class Records(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "test.ruex"

    def reject(self, program, mode="check"):
        self.source.write_text(program, encoding="utf-8")
        run = subprocess.run([self.compiler.frontend, mode, self.source],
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
                self.assertEqual((run.returncode, run.stdout, run.stderr), (0, f"{expected}\n", ""))

    def test_interface_and_assignment(self):
        self.source.write_text(POINT + "fn row(p: Point) -> u64 { p.row }", encoding="utf-8")
        before = self.compiler.interface(self.source)
        self.assertEqual(before["row"]["types"]["params"], [
            {"name": "Point", "fields": [["column", 0, 799], ["row", 0, 599]]}])
        self.source.write_text(self.source.read_text().replace("600", "500"), encoding="utf-8")
        after = self.compiler.interface(self.source)
        self.assertEqual(list(review(before, after)), ["row: changed record signature or field bounds"])
        self.assertIn("immutable", self.reject(POINT + "fn f(p:Point)->u64 { p.row = 1; p.row }"))
        run = subprocess.run([self.compiler.frontend, "export", HERE / "samples/records.ruex",
                              "pixel_index"], capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, 1)
        self.assertIn("scalar", run.stdout)

    def test_field_refinements_are_specific_to_the_binding(self):
        header = POINT + "fn f(p:Point, q:Point)->u64 no_panic "
        safe = header + "{ if p.row == 0 { 0 } else { 10 / p.row } }"
        self.source.write_text(safe, encoding="utf-8")
        self.compiler.interface(self.source)
        for wrong in ["p.column", "q.row", "q.column"]:
            self.assertIn("divisor", self.reject(safe.replace("/ p.row", "/ " + wrong)))
        self.source.write_text(header + "ensures result <= 799 { if p.column < q.column "
                               "{ q.column - p.column } else { p.column - q.column } }",
                               encoding="utf-8")
        self.compiler.interface(self.source)

    def test_recursive_record_results(self):
        self.source.write_text("""
struct Pair { a:u64 <= 9, b:u64 <= 9 }
fn turn(p:Pair, n:u64)->Pair no_panic {
    if n == 0 { return p; }
    turn(Pair { a:p.b, b:p.a }, n - 1)
}
fn main()->u64 no_panic {
    let swapped = turn(Pair { a:2, b:4 }, 3);
    swapped.a * 10 + swapped.b
}
""", encoding="utf-8")
        self.assert_output(self.source, 42)

    def test_canvas_sample(self):
        self.assert_output(HERE / "samples" / "records.ruex", 479323)

    def test_project_calls_and_conditional_values(self):
        self.source.write_text("""
struct Chunk { size: u64 <= 128, width: u64 != 0 }

fn build(size: u64, width: u64) -> Chunk no_panic
    requires size <= 128 requires width != 0
{
    Chunk { size: size, width: width }
}

fn blocks(chunk: Chunk) -> u64 no_panic ensures result <= 128 {
    chunk.size / chunk.width
}

fn score(flag: u64) -> u64 no_panic ensures result <= 13184 {
    let first = build(12, 5);
    let selected = if flag == 0 { first } else { build(24, 4) };
    let probe_size = (if flag == 0 { build(7, 3) } else { build(9, 3) }).size;
    blocks(selected) * 100 + probe_size + build(5, 3).size + blocks(first)
}

fn main() -> u64 no_panic {
    score(0) * 1000 + score(1)
}
""", encoding="utf-8")
        self.assert_output(self.source, 214616)

    def test_wide_record_and_neighboring_scalar_arguments(self):
        fields = [f"digit{i}" for i in range(1, 17)]
        declarations = ", ".join(f"{field}: u64 <= 9" for field in fields)
        values = ["seed", *(str(i % 10) for i in range(2, 17))]
        constructor = ", ".join(f"{field}: {value}" for field, value in zip(fields, values))
        packed = "prefix"
        for digit in [*(f"packet.{field}" for field in fields), "suffix"]:
            packed = f"({packed} * 10 + {digit})"
        self.source.write_text(f"""
struct Packet {{ {declarations} }}

fn make(seed: u64) -> Packet no_panic requires seed <= 9 {{
    Packet {{ {constructor} }}
}}

fn pack(prefix: u64, packet: Packet, suffix: u64) -> u64 no_panic
    requires prefix <= 9 requires suffix <= 9 {{ {packed} }}

fn main() -> u64 no_panic {{ pack(8, make(1), 7) }}
""", encoding="utf-8")
        self.assert_output(self.source, 812345678901234567)

    def test_reject_invalid_field_initializers(self):
        self.assertIn("field bound for Point.column", self.reject(
            POINT + "fn f() -> Point no_panic { Point { column: 800, row: 0 } }"))
        self.assertIn("field bound for Point.column", self.reject(
            POINT + "fn f(x: u64) -> Point { Point { column: x, row: 0 } }"))
        cases = {
            "field missing": "fn f() -> Point { Point { column: 0 } }",
            "field out of declaration order": "fn f() -> Point { Point { row: 0, column: 0 } }",
            "field repeated": "fn f() -> Point { Point { column: 0, column: 0 } }",
            "field initializer is record": "fn f(p: Point) -> Point { Point { column: p, row: 0 } }",
        }
        for description, function in cases.items():
            with self.subTest(description=description):
                self.reject(POINT + function)

    def test_reject_same_shape_with_different_nominal_type(self):
        cases = {
            "argument": "fn f(p: Point) -> u64 { p.column } fn g(q: WindowPoint) -> u64 { f(q) }",
            "return": "fn f(p: Point) -> WindowPoint { p }",
            "branches": "fn f(x: u64, p: Point, q: WindowPoint) -> Point { if x == 0 { p } else { q } }",
        }
        for description, functions in cases.items():
            with self.subTest(description=description):
                self.reject(POINT + WINDOW_POINT + functions)

    def test_reject_access_and_contract_mismatches(self):
        cases = {
            "unknown field": "fn f(p: Point) -> u64 { p.width }",
            "projection on scalar": "fn f(n: u64) -> u64 { n.row }",
            "arithmetic on record": "fn f(p: Point) -> u64 { p + 1 }",
            "scalar clause on record parameter": "fn f(p: Point) -> u64 requires p < 800 { p.column }",
            "scalar clause on record result": "fn f(p: Point) -> Point ensures result < 800 { p }",
            "field refinement does not imply tighter result":
                "fn f(p: Point) -> u64 ensures result < 599 { p.row }",
            "field cannot satisfy scalar call requirement":
                "fn f(n: u64) -> u64 requires n != 0 { n } fn g(p: Point) -> u64 { f(p.row) }",
        }
        for description, functions in cases.items():
            with self.subTest(description=description):
                self.reject(POINT + functions)

    def test_reject_invalid_declarations_and_entry(self):
        cases = {
            "empty": "struct Point {}",
            "too many fields": "struct Point { " + ", ".join(f"f{i}: u64" for i in range(17)) + " }",
            "duplicate field": "struct Point { row: u64, row: u64 }",
            "empty field bound": "struct Point { row: u64 < 0 }",
            "nested record field": POINT + "struct View { origin: Point }",
        }
        for description, declarations in cases.items():
            with self.subTest(description=description):
                self.reject(declarations + "\nfn f() -> u64 { 0 }")
        self.reject(POINT + "fn main() -> Point { Point { column: 0, row: 0 } }", mode="emit")


if __name__ == "__main__":
    unittest.main(verbosity=2)
