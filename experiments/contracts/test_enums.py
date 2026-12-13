"""Tagged data, checked patterns and typed failures on the two compilers."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from oracle import Program
from ruex import HERE, review
from testing import compiler_for_tests


HEADER = """struct Span { start:u64 <= 80, length:u64 < 20 }
enum Item { Empty, Byte(u64 <= 255), Found(Span) }
"""
FOLD = """fn fold(item:Item) -> u64 no_panic ensures result <= 255 {
    match item {
        Item.Found(x) => { x.start + x.length },
        Item.Empty => { 0 },
        Item.Byte(x) => { x },
    }
}
"""


class Enums(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "test.ruex"
        cls.binary = cls.source.with_suffix(".bin")

    def reject(self, program, message):
        self.source.write_text(program)
        result = subprocess.run([self.compiler.frontend, "check", self.source],
                                capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 1, (program, result.stdout, result.stderr))
        self.assertRegex(result.stdout, r"^\d+:\d+: .*" + message)

    def compare(self, program, expected, backends=("x64", "host")):
        self.source.write_text(program)
        for backend in backends:
            with self.subTest(backend=backend):
                self.compiler.build(self.source, self.binary, backend)
                run = subprocess.run([self.binary], capture_output=True, timeout=5)
                self.assertEqual((run.returncode, run.stdout, run.stderr), (0, expected, b""))

    def test_metadata_and_diff(self):
        self.source.write_text(HEADER + FOLD)
        old = self.compiler.interface(self.source)
        self.assertEqual(old["fold"]["types"]["params"][0], {
            "name": "Item", "variants": [
                {"name": "Empty"}, {"name": "Byte", "payload": "u64", "bounds": [0, 255]},
                {"name": "Found", "payload": {"name": "Span",
                    "fields": [["start", 0, 80], ["length", 0, 19]]}}]})
        for change in (HEADER.replace("255", "200"), HEADER.replace("80", "79"),
                       HEADER.replace("Empty, Byte(u64 <= 255)", "Byte(u64 <= 255), Empty")):
            self.source.write_text(change + FOLD)
            self.assertTrue(list(review(old, self.compiler.interface(self.source))))

    def test_invalid_declarations_and_construction(self):
        for decl, why in (
            ("enum Bad {}", "at least one"),
            ("enum Bad { A, A(u64) }", "duplicate variant"),
            ("enum Bad { A(Bad) }", "unknown"),
            ("enum Bad { A(Item < 2) }", "earlier record"),
            ("enum Bad { A(u64 < 0) }", "empty contract"),
            ("enum Bad { A(u64, u64) }", "payload type"),
            ("enum Span { Conflict }", "duplicate"),
            ("enum Buffer { Conflict }", "reserved"),
            ("enum Bad {" + ",".join(f"V{i}" for i in range(17)) + "}", "16 variants"),
        ):
            self.reject(HEADER + decl + FOLD, why)
        for expr, why in (
            ("Item.Unknown", "unknown variant"),
            ("Item.Byte", "requires a payload"),
            ("Item.Empty(1)", "no payload"),
            ("Item.Byte(256)", "payload bound"),
            ("Item.Found(0)", "expected Span"),
            ("Item.Byte(Item.Empty)", "expected u64"),
            ("Item { start:0 }", "Type.Variant"),
            ("Item.Byte(10).value", "use match"),
            ("Item.Found(Span {start: 81, length:1})", "field bound"),
        ):
            self.reject(HEADER + "fn f()->Item {" + expr + "}", why)

    def test_match_diagnostics(self):
        for original, changed, why in (
            ("Item.Empty => { 0 },", "", "missing Item.Empty"),
            ("Item.Empty => { 0 },", "Item.Empty => { 0 }, Item.Empty => { 1 },", "duplicate match arm"),
            ("Item.Empty", "Other.Empty", "different enums"),
            ("Item.Empty", "Item.A", "unknown variant"),
            ("Item.Empty", "Item.Empty(x)", "no payload"),
            ("Item.Byte(x)", "Item.Byte", "binding"),
            ("Item.Byte(x)", "Item.Byte(item)", "duplicate payload"),
            ("{ 0 }", "{ x }", "unknown parameter"),
            ("{ 0 }", "{ Item.Empty }", "type mismatch"),
            ("match item", "match 7", "expected Item"),
            ("Item.Empty", "_", "enum name"),
            ("{ 0 }", "{ 1 / 0 }", "divisor"),
            ("{ x },", "{ x + 1 },", "ensures"),
        ):
            self.reject(HEADER + "enum Other { Empty } " + FOLD.replace(original, changed), why)
        self.reject(HEADER + "fn f(x:Item)->u64 { match x {} }", "empty match")
        self.reject(HEADER + FOLD.replace("Item.Empty => { 0 }", "Item.Empty => { 9 / 0 }")
                    .replace("match item", "match Item.Byte(1)"), "divisor")

    def test_effects_and_borrowing_in_arms(self):
        self.reject("""enum E { A, B }
fn f(borrow out:Console) -> u64 {
    match E.A { E.A => { 0 }, E.B => { out.print!(2); 1 } }
}""", "Console output")
        self.reject("""enum E { A, B }
fn read(borrow x:[u64], other:u64)->u64 { other }
fn f()->u64 {
    let mut x:Buffer<u64> = [];
    read(borrow x, match E.A { E.A => { 0 }, E.B => { x.push!(3); 1 } })
}""", "borrowed")
        self.reject("""enum E { A, B }
fn f()->u64 no_panic {
    let mut x:Buffer<u64> = [];
    let n = match E.B { E.A => { x.push!(42); 0 }, E.B => { x[0] } };
    n
}""", "out of bounds")

    def test_match_length_and_payload_proofs(self):
        valid = """enum Sign { Yes(u64 > 0), No }
fn f(borrow x:[u64], s:Sign)->u64 no_panic ensures result <= x.len() {
    match s { Sign.Yes(n) => { let a = 42 / n; x.len() }, Sign.No => { 0 } }
}"""
        self.source.write_text(valid)
        self.compiler.request("check", self.source)
        self.reject(valid.replace("{ 0 }", "{ 1 }"), "result <= x.len")
        self.reject(valid.replace("u64 > 0", "u64"), "divisor")

    def test_host_fixed_array_and_generic_copy(self):
        program = HEADER + FOLD + """
fn copy<T>(x:T)->T no_panic { x }
fn read(borrow xs:[Item])->u64 no_panic {
    if xs.len() < 2 { return 0; }
    fold(copy(xs[0])) + fold(copy(xs[1]))
}
fn main()->u64 no_panic {
    let xs:[Item] = [Item.Empty, Item.Found(Span { start:38, length:4 })];
    read(borrow xs)
}"""
        self.compare(program, b"42\n")
        self.assertEqual(Program(program).run(), 42)

    def test_once_only_dispatch_and_buffer(self):
        program = HEADER + FOLD + """
fn next!(borrow out:Console)->Item no_panic {
    out.print!(1);
    Item.Byte(42)
}
fn main!(borrow out:Console)->u64 no_panic {
    let mut xs:Buffer<Item> = [];
    xs.push!(Item.Empty);
    xs.set!(0, match next!(borrow out) {
        Item.Empty => { out.print!(2); Item.Empty },
        Item.Byte(b) => { out.print!(3); Item.Byte(b) },
        Item.Found(p) => { out.print!(4); Item.Found(p) }
    });
    fold(xs[0])
}"""
        self.compare(program, b"1\n3\n42\n")
        output = []
        self.assertEqual(Program(program).run(emit=output.append), 42)
        self.assertEqual(output, [1, 3])

    def test_widest_payload_and_tail_recursion(self):
        fields = ",".join(f"x{i}:u64" for i in range(16))
        values = ",".join(f"x{i}:{i}" for i in range(16))
        program = """struct Wide { FIELDS }
enum Test { Value(Wide), Absent, Count(u64) }
fn loopback(x:Test,n:u64)->Test no_panic {
    if n == 0 { return x; }
    match x {
        Test.Value(w) => { loopback(Test.Value(w), n - 1) },
        Test.Count(i) => { Test.Count(i) },
        Test.Absent => { Test.Absent }
    }
}
fn main()->u64 {
    let mut xs:Buffer<Test> = [];
    xs.push!(loopback(Test.Value(Wide { VALUES }), 300001));
    match xs[0] {
        Test.Count(n) => { n },
        Test.Value(w) => { w.x15 + w.x14 + w.x13 },
        Test.Absent => { 0 }
    }
}""".replace("FIELDS", fields).replace("VALUES", values)
        self.compare(program, b"42\n", ("x64",))

    def test_division_errors(self):
        source = HERE / "samples" / "divide.ruex"
        self.assertTrue(all(f["no_panic"] for f in self.compiler.interface(source).values()))
        for backend in ("x64", "host"):
            self.compiler.build(source, self.binary, backend)
            for data, code, text in (
                (b"84/2", 0, b"42\n"), (b"/0", 2, b"syntax at byte 0\n"),
                (b"1/0", 4, b"division by zero\n"), (b"1/0x", 2, b"syntax at byte 3\n"),
                (b"18446744073709551616/1", 3, b"overflow at byte 19\n"),
                (b"18446744073709551615/1", 0, b"18446744073709551615\n"),
            ):
                run = subprocess.run([self.binary], input=data, capture_output=True, timeout=5)
                self.assertEqual((run.returncode, run.stdout, run.stderr), (code, text, b""))
