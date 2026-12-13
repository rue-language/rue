"""Compiler and interpreter regressions for scoped value loans."""
import json
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

import rebuild
from oracle import Program, SourceError
from ruex import Compiler, HERE, review
from testing import compiler_for_tests

OBSERVE = HERE / "formal/data/examples/observe.ruex"
OWNERS = """
fn write!(inout b: Buffer<u64>) -> u64 { b.push!(5); 0 }
fn one(borrow n: u64, m: u64) -> u64 { n + m }
fn last(m: u64, borrow n: u64) -> u64 { n + m }
fn two(borrow n: u64, borrow m: u64) -> u64 { n + m }
fn add!(inout b: Buffer<u64>, borrow n: u64) -> u64 { b.push!(n); n }
fn main() -> u64 {
    let mut xs: Buffer<u64> = [];
    let mut ys: Buffer<u64> = [];
    xs.push!(7);
    ys.push!(0);
"""
EFFECTS = (HERE / "formal/data/examples/order.ruex").read_text()


class OracleLoans(unittest.TestCase):
    def test_concrete_conflicts(self):
        for expr in ["one(borrow xs[0], write!(inout xs))", "last(write!(inout xs), borrow xs[0])",
                     "two(borrow xs[0], borrow ys[write!(inout xs)])", "add!(inout xs, borrow xs[0])"]:
            with self.subTest(expr=expr), self.assertRaises(SourceError):
                Program(OWNERS + expr + "}").run()

    def test_wrong_mode_is_not_a_copy(self):
        for expr in ("one(xs[0], 1)", "one(borrow xs, 1)", "one(borrow xs[0], borrow ys[0])"):
            with self.subTest(expr=expr), self.assertRaises(SourceError):
                Program(OWNERS + expr + "}").run()


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class NativeLoans(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.work = Path(tmp.name)
        build = rebuild.build(compiler_for_tests(cls.work), cls.work / "native", objects=True)
        cls.compiler = Compiler(cls.work, build["compiler"])
        cls.path = cls.work / "input.ruex"

    def command(self, source, mode="check", *args):
        self.path.write_text(source)
        r = subprocess.run([self.compiler.frontend, mode, self.path, *args],
                           timeout=10, capture_output=True)
        self.assertFalse(r.stderr, r.stderr)
        return r

    def reject(self, source, code=None):
        r = self.command(source)
        self.assertEqual(r.returncode, 1, (source, r.stdout))
        if code:
            self.assertRegex(r.stdout, rb"^error %d at byte " % code)

    def both(self, source, expected, *, oracle=True):
        if oracle:
            output = []
            output.append(Program(source).run(emit=output.append))
            self.assertEqual(output, expected)
        run = self.command(source)
        self.assertEqual(run.returncode, 0, run.stdout)
        for mode in ("x64", "obj"):
            exe = self.work / mode
            self.compiler.build(self.path, exe, mode)
            r = subprocess.run([exe], capture_output=True, timeout=5)
            self.assertEqual((r.returncode, r.stdout, r.stderr),
                             (0, b"".join(f"{x}\n".encode() for x in expected), b""), mode)

    def test_copy_is_independent(self):
        self.both(OBSERVE.read_text() + """
        fn main() -> u64 no_panic {
            let pair = observe(u16(65535), u16(1));
            u64(pair.before) * 100 + u64(pair.after)
        }""", [6553501])

    def test_reserve_in_both_orders_and_inside_indexes(self):
        for mutation in ("write!(inout xs)", "if false { xs.push!(8); 0 } else { 0 }",
                         "if true { xs.set!(0, 1); 0 } else { 0 }"):
            for expr in ("one(borrow xs[0], $)", "last($, borrow xs[0])",
                         "two(borrow xs[0], borrow ys[$])", "two(borrow ys[$], borrow xs[0])",
                         "one(borrow xs[$], 0)", "one(borrow xs[0], one(borrow ys[0], $))"):
                with self.subTest(expr=expr, mutation=mutation):
                    self.reject(OWNERS + expr.replace("$", mutation) + "}", 331)
        self.reject(OWNERS + "add!(inout xs, borrow xs[0])}", 330)
        self.reject(OWNERS + "add!(inout xs, borrow ys[xs.len()])}", 330)

    def test_reads_coexist_and_writes_resume(self):
        self.both(OWNERS + """
        let saved = two(borrow xs[0], borrow xs[0]);
        let more = one(borrow xs[0], write!(inout ys));
        let copied = add!(inout ys, borrow xs[0]);
        xs.set!(0, 99);
        for i in 0..40 { xs.push!(i); }
        saved + more + copied + xs[0] + ys[2]
        }""", [134])

    def test_reborrow_through_enum_and_guard(self):
        self.both("""
        struct Pixel { tag: bool, divisor: u8 > 0 }
        enum Row { Gap, Full(Pixel) }
        fn scale(borrow n: u8) -> u8 no_panic requires n > 0 { u8(96) / n }
        fn score(borrow p: Pixel) -> u8 no_panic {
            if p.tag { scale(borrow p.divisor) } else { u8(0) }
        }
        fn run(borrow r: Row) -> u8 no_panic {
            match r { Row.Gap => { u8(0) }, Row.Full(p) => { score(borrow p) } }
        }
        fn main() -> u64 no_panic {
            let v = Pixel { tag: true, divisor: u8(3) };
            let rows: [Row] = [Row.Gap, Row.Full(v)];
            u64(run(borrow rows[1])) + u64(score(borrow v))
        }""", [64])

    def test_index_side_effects_once_in_order(self):
        self.both(EFFECTS, [1, 2, 3, 131070])

    def test_borrow_does_not_skip_bounds_or_contracts(self):
        read = "fn get(borrow n:u8)->u8 no_panic requires n>0 {n}"
        self.reject(read + "fn trial(x:u8)->u8 {get(borrow x)}", 405)
        read = read.replace(" requires n>0", "")
        self.reject(read + "fn trial(borrow a:[u8])->u8 no_panic {get(borrow a[0])}", 403)
        self.reject(read + "fn trial(borrow a:[u8])->u8 no_panic {get(borrow a[1/0])}", 402)
        self.reject(read + "fn pos()->u64{0} fn trial(borrow a:[u8])->u8 no_panic {get(borrow a[pos()])}", 404)

    def test_non_places_escapes_and_wrong_modes(self):
        for expr in ("one(7, 0)", "one(borrow xs, 0)", "one(borrow 7, 0)",
                     "one(borrow (xs[0]), 0)", "one(borrow xs.len(), 0)",
                     "one(borrow xs[0]+1, 0)", "one(borrow xs[true], 0)",
                     "one(borrow xs[0], borrow ys[0])", "let tmp=borrow xs[0]; 0",
                     "xs.push!(borrow ys[0]); 0", "borrow xs[0]"):
            with self.subTest(expr=expr):
                self.reject(OWNERS + expr + "}")
        self.reject("fn id<T>(borrow x:T)->T{x}")
        self.reject("fn id<T>(x:T)->T{x} fn f<T>(x:T)->T{id(borrow x)}", 338)
        self.reject("fn main(borrow x:u64)->u64{x}", 134)

    def test_interface_and_foreign_boundary(self):
        text = "fn get(borrow n:u64)->u64 no_panic {n}"
        for mode in ("export", "export-obj", "core", "plan", "call-core", "call-plan"):
            with self.subTest(mode=mode):
                self.assertEqual(self.command(text, mode, "get").returncode, 1)
        self.assertEqual(self.command(text, "flow").returncode, 1)
        self.assertEqual(json.loads(self.command(text, "data").stdout)["functions"][0]["params"],
                         [["n", "&u64"]])
        old = json.loads(self.command(text.replace("borrow ", ""), "contracts").stdout)
        new = json.loads(self.command(text, "contracts").stdout)
        self.assertEqual(new["types"]["params"], [{"borrowed_value": "u64"}])
        self.assertTrue(list(review({"get": old}, {"get": new})))

    def test_tail_calls_preserve_an_earlier_frame(self):
        self.both("""
        struct Item { stamp: u8, x: u64 }
        fn step(n:u64, p:Item, borrow previous:u64)->u64 {
            if n==0 { return previous; }
            step(n-1, Item{stamp:u8(1), x:n}, borrow p.x)
        }
        fn local(n:u64, borrow previous:u64)->u64 {
            let xs:[Item]=[Item{stamp:u8(0), x:n}];
            if n==0 { return previous; }
            local(n-1, borrow xs[0].x)
        }
        fn main()->u64 {
            let first=Item{stamp:u8(1),x:40};
            step(10,first,borrow first.x)*100+local(10,borrow first.x)
        }""", [201])

    def test_long_forwarded_loan_and_generic_copy(self):
        self.both("""
        struct Item { tag: u8, x: u64 }
        fn relay<T>(n:u64, borrow v:Item, extra:T)->Item {
            if n==0 { return v; }
            relay(n-1,borrow v,extra)
        }
        fn main()->u64 {
            let a:[Item]=[Item{tag:u8(1),x:42}];
            relay(200000,borrow a[0],a[0]).x
        }""", [42], oracle=False)


if __name__ == "__main__":
    unittest.main()
