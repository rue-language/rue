"""Regression tests for checked ADTs in self-hosted Rue. No Lean install required."""
import json
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from formal.data import check_data as model
from oracle import Program, SourceError, ContractViolation, Variant
import rebuild
from ruex import Compiler, HERE, review
from testing import compiler_for_tests

PAIR = """struct Cell { value:u8 }
struct Pair { left:Cell, right:Cell }
enum Item { Both(Pair), Small(u16 < 20), None }
"""


class DataSemantics(unittest.TestCase):
    def test_widths_and_nominal_values(self):
        p = Program(PAIR + "fn id(v:Item)->Item{v}")
        self.assertEqual(model.layouts(p), [[1], [1, 1], [1, 2, 1]])
        with self.assertRaises(ContractViolation):
            p.run("id", Variant("Item", "Small", 20))
        with self.assertRaises(SourceError):
            p.run("id", Variant("Item", "Both", 0))

    def test_set_index_has_an_expression(self):
        p = Program("""struct V { n:u8 }
        fn main()->u64 {
            let mut b:Buffer<V> = [];
            b.push!(V{n:u8(7)});
            b.set!(b.len()-1,V{n:u8(42)});
            u64(b[0].n)
        }""")
        self.assertEqual(p.run(), 42)
        term = model.definitions(p, lower=True)["functions"][0]["body"][1][2]
        self.assertEqual(term[2][0], ["-", ["len","b"], ["number",1]])


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class NativeData(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.work = Path(tmp.name)
        report = rebuild.build(compiler_for_tests(cls.work), cls.work/"native", objects=True)
        cls.compiler = Compiler(cls.work, report["compiler"])
        cls.path = cls.work/"input.ruex"

    def command(self, source, mode="check", *args):
        self.path.write_text(source)
        run = subprocess.run([self.compiler.frontend, mode, self.path, *args],
                             timeout=10, capture_output=True)
        self.assertFalse(run.stderr, run.stderr)
        return run

    def rejected(self, source, code=None):
        r = self.command(source)
        self.assertEqual(r.returncode, 1, (source, r.stdout))
        if code:
            self.assertRegex(r.stdout, rb"^error %d at byte " % code)

    def both(self, source, expected):
        self.assertEqual(Program(source).run(), expected)
        r = self.command(source)
        self.assertEqual(r.returncode, 0, r.stdout)
        for mode in ("x64", "obj"):
            exe = self.work/mode
            self.compiler.build(self.path, exe, mode)
            run = subprocess.run([exe], capture_output=True, timeout=5)
            self.assertEqual((run.returncode, run.stdout, run.stderr), (0, f"{expected}\n".encode(), b""))

    def test_projection_identity_survives_nesting(self):
        head = PAIR + """fn read(x:Pair)->u8 no_panic {
            if x.left.value == u8(0) { return u8(0); }
            u8(1) / x."""
        self.assertEqual(self.command(head + "left.value }").returncode, 0)
        self.rejected(head + "right.value }", 402)
        self.rejected(PAIR + "fn read(x:Pair)->u8 no_panic { x.left.value - x.right.value }", 401)

    def test_bounds_and_nominal_equality(self):
        for body in ("fn f()->Cell {Cell{value:1}}",
                     "struct Other { value:u8 } fn f(v:Other)->Pair {Pair{left:v,right:v}}",
                     "fn f()->Item {Item.Small(u32(10))}",
                     "fn f()->Item {Item.Small(u16(20))}",
                     "fn f()->Item {Item.Both(Item.None)}",
                     "fn f(x:Item)->bool {match x {Item.None=>{true},Item.Small(n)=>{false}}}",
                     "fn f(x:Item)->bool {match x {Item.None=>{true},Item.Both(y)=>{true},"
                     "Item.Both(z)=>{true},Item.Small(a)=>{false}}}"):
            with self.subTest(body=body):
                self.rejected(PAIR + body)
        self.rejected("struct V{n:u16 <= 1} fn f()->V{V{n:u16(2)}}", 407)
        self.rejected(PAIR + "fn f()->Item {Item.Small(u16(20))}", 408)

    def test_recursive_forward_and_non_numeric_bounds(self):
        for decl in ("enum E{Again(E)}", "struct X{next:X}",
                     "enum A{Left(B)} enum B{Right(A)}", "struct A{b:B} struct B{n:u8}",
                     "struct X{flag:bool < 1}", "struct X{z:u8} enum E{Bad(X < 1)}",
                     "struct X{v:Buffer<u8>}", "struct X{v:[u8]}"):
            with self.subTest(decl=decl):
                self.rejected(decl + "fn main()->u64{0}")

    def test_widest_value_and_displacement(self):
        fields = ",".join(f"x{i}:u64" for i in range(16))
        init = ",".join(f"x{i}:{i+1}" for i in range(16))
        wide = f"struct Wide{{{fields}}} struct Max{{tag:u64, payload:Wide}}"
        src = wide + """
        fn main()->u64 {
            let m = Max{tag:18446744073709551615,payload:Wide{""" + init + """}};
            let a:[Max]=[m,m];
            let mut xs:Buffer<Max> = [];
            xs.push!(a[1]);
            if xs[0].tag == m.tag {xs[0].payload.x15} else {0}
        }"""
        self.both(src, 16)
        self.rejected(wide + "enum Over{A(Max)} fn f()->u64{0}", 144)

    def test_depth_and_shared_contracts(self):
        chain = "struct R0{v:bool}" + "".join(f"struct R{i+1}{{v:R{i}}}" for i in range(31))
        self.assertEqual(self.command(chain + "fn id(x:R31)->R31{x}").returncode, 0)
        self.rejected(chain + "enum TooDeep{A(R31)} fn f()->u64{0}")
        shared = "enum T0{X(u8 < 10)}" + "".join(
            f"enum T{i+1}{{A(T{i}),B(T{i}),C(T{i}),D(T{i})}}" for i in range(15))
        src = shared + "fn id(x:T15)->T15{x}"
        before = self.command(src, "contracts").stdout
        self.assertLess(len(before), 10000)
        self.assertIn(b'"ref"', before)
        after = self.command(src.replace("u8 < 10", "u8 < 11"), "contracts").stdout
        self.assertTrue(list(review({"id":json.loads(before)}, {"id":json.loads(after)})))

    def test_effects_and_whole_value_copy(self):
        self.both(PAIR + """
        enum Outer { Wrap(Item), Empty }
        fn keep<T>(x:T)->T no_panic {x}
        fn log!(inout v:Buffer<u8>, x:u8)->u64 {
            v.push!(x);
            0
        }
        fn change!(inout xs:Buffer<Outer>)->Outer {
            let snapshot = keep(xs[0]);
            xs.set!(0,Outer.Empty);
            for i in 0..40 { xs.push!(snapshot); }
            xs[40]
        }
        fn main()->u64 {
            let p=Pair{left:Cell{value:u8(17)},right:Cell{value:u8(1)}};
            let a:[Pair]=[p];
            let mut logbook:Buffer<u8> = [];
            let field = a[log!(inout logbook,u8(12))].left;
            let mut v:Buffer<Outer> = [];
            v.push!(Outer.Wrap(Item.Both(keep(p))));
            let prev=change!(inout v);
            let n=match prev {
                Outer.Empty=>{0},
                Outer.Wrap(inner)=>{match inner {
                    Item.None=>{0},Item.Small(x)=>{u64(x)},Item.Both(t)=>{u64(t.right.value)}
                }}
            };
            logbook.len()*100+u64(field.value)+n
        }""", 118)

    def test_models_are_separate(self):
        src = PAIR + "fn f(x:Pair)->Cell{x.right}"
        for mode in ("flow", "core", "call-plan"):
            r = self.command(src, mode, *([] if mode == "flow" else ["f"]))
            self.assertEqual(r.returncode, 1)
        tree = json.loads(self.command(src, "data").stdout)
        self.assertEqual(tree["layouts"][-1], [1, 2, 1])
        generic = src + "fn id<T>(x:T)->T{x}"
        self.assertEqual(self.command(generic, "data").returncode, 1)
        self.assertEqual(json.loads(self.command(generic, "layout").stdout)["layouts"], tree["layouts"])

    def test_first_index_fact_is_scoped_to_the_loop(self):
        head = "fn f(borrow xs:[Cell], borrow ys:[Cell])->u8 no_panic {let n=xs.len();"
        body = "for i in 2..n {let x=xs[2].value;} u8(0)}"
        ok = PAIR + head + body
        self.assertEqual(self.command(ok).returncode, 0)
        for changed in (body.replace("xs[2]", "ys[2]"), body.replace("xs[2]", "xs[3]"),
                        body.replace("u8(0)", "xs[0].value")):
            self.rejected(PAIR + head + changed, 403)

    def test_scan_plan_matches_only_checked_shape(self):
        text = (HERE/"formal/flow/examples/contains_zero.ruex").read_text()
        self.assertEqual(self.command(text, "scan-plan", "contains_zero").stdout,
                         bytes.fromhex("400a410742430044450046"))
        for old, new in [("false", "true"), ("||", "&&"), ("==", "!="), ("0..", "1.."),
                         ("no_panic", ""), ("found = found", "found = !found"),
                         ("xs[i]", "xs[0]"), ("xs.len()", "0")]:
            changed = text.replace(old, new)
            self.assertEqual(self.command(changed).returncode, 0, changed)
            self.assertEqual(self.command(changed, "scan-plan", "contains_zero").returncode, 1)


if __name__ == "__main__":
    unittest.main()
