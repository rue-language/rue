"""Bootstrap and run the entire checked language with the self-built compiler."""
from hashlib import sha256
import json
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

import evidence
from oracle import Program
import rebuild
from ruex import HERE, Compiler
from testing import compiler_for_tests


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class NativeRebuild(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.work = Path(temp.name)
        cls.seed = compiler_for_tests(cls.work)
        cls.out = cls.work / "native"
        cls.report = rebuild.build(cls.seed, cls.out)
        cls.stage = cls.out / "stage3"
        cls.compiler = Compiler(cls.work, cls.stage)
        cls.input = cls.work / "input.ruex"

    def test_binary_fixed_point_without_the_seed(self):
        self.assertGreater(self.report["functions"], 300)
        self.assertTrue(self.report["fixed_point"])
        src = self.out / "compiler.ruex"
        self.assertEqual(src.read_bytes(), rebuild.source_bytes())
        self.assertEqual(self.report["binary_sha256"], sha256(self.stage.read_bytes()).hexdigest())
        self.assertEqual((self.out / "stage2").read_bytes(), self.stage.read_bytes())
        self.assertEqual((self.out / "stage2.s").read_bytes(), (self.out / "stage3.s").read_bytes())
        # Empty environment and no PATH. No external compiler or generator
        # is available through PATH to perform the source translation.
        run = subprocess.run([self.stage], input=src.read_bytes(), env={"PATH": ""},
                             cwd=self.work, capture_output=True, timeout=10, check=True)
        self.assertEqual(run.stdout, (self.out / "stage3.s").read_bytes())
        self.assertEqual(run.stderr, b"")
        again = rebuild.build(self.compiler, self.work / "again")
        self.assertEqual(again["binary_sha256"], self.report["binary_sha256"])
        self.assertEqual(again["assembly_sha256"], self.report["assembly_sha256"])

    def test_source_mutation_changes_the_next_generation(self):
        # Recompile a deliberately changed diagnostic, then require it from
        # the resulting compiler on a bad program it has never seen.
        original = rebuild.source_bytes()
        changed = original.replace(b"divisor may be zero", b"check your denominator")
        self.assertNotEqual(changed, original)
        asm = rebuild.translate(self.stage, changed)
        binary = self.work / "changed"
        rebuild.link(asm, self.out / "adapter.o", binary)
        source = b"fn f(d:u64)->u64 no_panic { 47 / d }"
        for compiler, why in ((binary, b"check your denominator"), (self.stage, b"divisor may be zero")):
            run = subprocess.run([compiler], input=source, capture_output=True, timeout=5)
            self.assertEqual(run.returncode, 1)
            self.assertIn(why, run.stdout)
            self.assertNotIn(b".text", run.stdout)

    def test_declared_contracts_and_observable_behavior(self):
        for path in sorted((HERE / "samples").glob("*.ruex")):
            if path.name == "rejected.ruex":
                continue
            with self.subTest(source=path.name):
                self.assertEqual(self.seed.interface(path), self.compiler.interface(path))
                self.assertEqual(self.seed.request("specs", path), self.compiler.request("specs", path))
                program = Program(path.read_text())
                actual = self.work / "program"
                self.compiler.build(path, actual, "x64")
                cases = (b"", b"84/2", b"%41\r\n\x80\0", bytes(range(16))) if program.is_stream else (None,)
                for data in cases:
                    expected = bytearray()
                    result = program.run(input_bytes=data, write=expected.extend,
                                         emit=lambda n: expected.extend(f"{n}\n".encode()))
                    if not program.is_stream:
                        expected.extend(f"{result}\n".encode())
                        result = 0
                    run = subprocess.run([actual], input=data, capture_output=True, timeout=5)
                    self.assertEqual((run.returncode, run.stdout, run.stderr), (result, expected, b""))

    def test_generic_enum_buffer_and_tail_calls(self):
        self.input.write_text("""
struct Pair { a:u64 < 10, b:u64 < 10 }
enum Value { Empty, Number(u64 <= 255), Digits(Pair) }
fn id<T>(v:T)->T no_panic { v }
fn push!(inout xs:Buffer<Value>, v:Value, n:u64)->Value no_panic {
    if n == 0 { return v; }
    xs.push!(v);
    push!(inout xs, v, n - 1)
}
fn main()->u64 no_panic {
    let mut xs:Buffer<Value> = [];
    let v = push!(inout xs, Value.Digits(Pair {a:4,b:2}), 300001);
    xs.push!(v);
    xs.set!(0, id(Value.Number(9)));
    if xs.len() < 300002 { return 0; }
    match id(xs[300001]) {
        Value.Digits(d) => { id(d).a * 10 + d.b },
        Value.Number(n) => { id(n) },
        Value.Empty => { 0 }
    }
}
""")
        binary = self.work / "test"
        self.compiler.build(self.input, binary, "x64")
        self.assertEqual(subprocess.check_output([binary], timeout=5), b"42\n")
        for compiler in (self.seed, self.compiler):
            instances = [json.loads(s) for s in compiler.request("instances", self.input).splitlines()]
            self.assertEqual({i["type_argument"] for i in instances if i["function"] == "id"},
                             {"Value", "Pair", "u64"})

    def test_panic_and_rejection_boundaries(self):
        self.input.write_text("fn main()->u64 { 1 / 0 }")
        binary = self.work / "trap"
        self.compiler.build(self.input, binary, "x64")
        trap = subprocess.run([binary], capture_output=True, timeout=5)
        self.assertEqual((trap.returncode, trap.stderr), (101, b"error: division by zero\n"))
        for code, source in [
            (1, b"@"), (2, b'"\\z"'), (3, b'"missing'), (4, b"fn f(){"), (5, b"struct 3{}"),
            (102, b"fn x()->u64{0} fn x()->u64{1}"),
            (123, b"fn f(n:u64)->u64 requires n<0 { 0 }"),
            (205, b"fn f()->u64 { 18446744073709551616 }"),
            (319, b"enum E { A, B } fn f(x:E)->u64 { match x { E.A => { 2 } } }"),
            (330, b"fn f!(inout a:Buffer<u64>,x:u64)->u64 {x} "
                  b"fn g()->u64{let mut b:Buffer<u64>=[]; f!(inout b,b.len())}"),
            (400, b"fn f(n:u64)->u64 no_panic { n+1 }"),
            (401, b"fn f(n:u64)->u64 no_panic { n-1 }"),
            (402, b"fn f(n:u64)->u64 no_panic { 2/n }"),
            (403, b"fn f(borrow s:[u64])->u64 no_panic { s[0] }"),
            (404, b"fn g()->u64{1} fn f()->u64 no_panic {g()}"),
            (405, b"fn f(x:u64)->u64 requires x>0{x} fn g()->u64{f(0)}"),
            (406, b"fn f()->u64 ensures result<=1 {2}"),
            (407, b"struct P { x:u64<7 } fn f()->P { P{x:7} }"),
            (408, b"enum X { A(u64<7) } fn f()->X { X.A(7) }"),
            (409, b"fn f(borrow s:[u64])->u64 ensures result<=s.len(){1}"),
            (410, b"fn f!(borrow o:Console)->u64 no_panic {o.write!(256);0}"),
            (607, b"fn f()->u64 no_panic{0} spec f {fn f()->u64{0}}"),
        ]:
            with self.subTest(code=code):
                self.input.write_bytes(source)
                for command in ("check", "contracts", "asm"):
                    run = subprocess.run([self.stage, command, self.input], capture_output=True, timeout=5)
                    self.assertEqual(run.returncode, 1, (source, run.stdout, run.stderr))
                    self.assertRegex(run.stdout, rb"^error %d at byte [0-9]+, .+\n$" % code)
        self.input.write_text("fn twice(x:u64)->u64 no_panic { "
                              "if x<=18446744073709551615-x {x+x} else {0} }")
        self.compiler.request("check", self.input)

    def test_verification_on_both_interfaces(self):
        program = "fn f(x:u64)->u64 no_panic requires x<10 { x }"
        self.input.write_text(program + " spec f { " + program + " }")
        result = evidence.run(self.compiler, self.input)
        self.assertEqual((result["status"], result["cases"]), ("equal", 10))
        self.input.write_text(program.replace("{ x }", "{ x % 8 }") + " spec f { " + program + " }")
        bad = evidence.run(self.compiler, self.input, result["spec_set_sha256"])
        self.assertEqual(bad["checks"][0]["first"], {"args": [8], "expected": 8, "actual": 0})
        text = (HERE / "samples/lines.ruex").read_text().replace("through 5", "through 3")
        self.input.write_text(text)
        report = evidence.run(self.compiler, self.input)
        self.assertEqual((report["status"], report["cases"]), ("equal", 259))
        self.input.write_text(text.replace("i + 2", "i + 1"))
        bad = evidence.run(self.compiler, self.input, report["spec_set_sha256"])
        self.assertEqual(bad["checks"][0]["first"]["input_hex"], "0d0a")

    def test_checked_scalar_term_and_scope(self):
        self.input.write_text("""
fn f(a:u64,b:u64)->u64 no_panic requires a < 10 ensures result < 10 {
    let x = a;
    if b == 0 { return x; }
    let y = x / b;
    if y > 5 { let z = y; z } else { let z = x; z }
}""")
        v = lambda i: ["var", i]
        core = json.loads(self.compiler.request("core", self.input, "f"))
        self.assertEqual(core, {
            "function": "f", "no_panic": True, "requires": [[0, 9], [0, 2**64-1]],
            "ensures": [0, 9],
            "body": ["let", v(0), ["if", "==", v(2), ["lit", 0], v(0),
                     ["let", ["bin", "/", v(0), v(2)],
                      ["if", ">", v(0), ["lit", 5], ["let", v(0), v(0)], ["let", v(1), v(0)]]]]]
        })
        for op in ("+", "-", "*", "/", "%"):
            for cmp in ("<", "<=", ">", ">=", "==", "!="):
                self.input.write_text(f"fn f(x:u64,y:u64)->u64 {{ if x {cmp} y {{ x {op} y }} else {{ 0 }} }}")
                core = json.loads(self.compiler.request("core", self.input, "f"))
                self.assertFalse(core["no_panic"])
                self.assertEqual(core["body"], ["if", cmp, v(0), v(1), ["bin", op, v(0), v(1)], ["lit", 0]])

    def test_plan_operators_and_arms(self):
        left = b"\x02" + (0).to_bytes(8, "little")
        right = b"\x02" + (1).to_bytes(8, "little")
        high = b"\x01" + b"\xff"*8
        for op, a in enumerate(("+", "-", "*", "/", "%"), 16):
            for branch, cmp in enumerate(("==", "!=", "<", "<=", ">", ">="), 32):
                # Unmarked functions can export candidates, including ones
                # with a possible trap. They still require a separate proof.
                self.input.write_text(f"fn f(x:u64,y:u64)->u64 {{ if x {cmp} y {{ y {a} x }}"
                                      " else { 18446744073709551615 } }")
                plan = subprocess.check_output([self.stage, "plan", self.input, "f"], timeout=5)
                self.assertEqual(plan, left + right + bytes([branch]) + right + left + bytes([op, 0])
                                 + high + b"\0\0", (cmp, a))

    def test_plan_local_scope_and_guard(self):
        self.input.write_text("""
fn f(a:u64, b:u64)->u64 no_panic {
    let x = a;
    if b == 0 { return x; }
    let y = x / b;
    if y > 81985529216486895 { y } else { b }
}""")
        def load(i):
            return b"\x02" + i.to_bytes(8, "little")

        # Enter x, test b, return x or bind y. The inner branch must
        # finish before leaving y, and only then can execution leave x.
        expected = (load(0) + bytes([3]) + load(2) + b"\x01" + bytes(8) + bytes([32])
                    + load(0) + bytes([0]) + load(0) + load(2) + bytes([19, 3])
                    + load(0) + bytes.fromhex("01 ef cd ab 89 67 45 23 01") + bytes([36])
                    + load(0) + bytes([0]) + load(3) + bytes([0, 4, 0, 4, 0]))
        for n in (1, 2, 3):
            plan = subprocess.check_output([self.out / f"stage{n}", "plan", self.input, "f"],
                                           timeout=5, env={"PATH": ""})
            self.assertEqual(plan, expected)

    def test_core_and_plan_reject_unsupported_features_before_output(self):
        for code, src in [
            (222, "fn other()->u64 {0}"),
            (107, "fn f<T>(x:T)->T {x}"),
            (107, "fn f!(borrow o:Console)->u64 {o.print!(0); 0}"),
            (108, "fn f()->u64 {let xs:[u64] = [7]; xs[0]}"),
            (108, "fn f()->u64 {if 0 == 1 {f()} else {0}}"),
            (402, "fn f()->u64 no_panic {1/0}"),
        ]:
            self.input.write_text(src)
            run = subprocess.run([self.stage, "core", self.input, "f"], capture_output=True, timeout=5)
            self.assertEqual(run.returncode, 1)
            self.assertRegex(run.stdout, rb"^error %d at byte [0-9]+, .+\n$" % code)
            self.assertNotIn(b"{", run.stdout)
            plan = subprocess.run([self.stage, "plan", self.input, "f"], capture_output=True, timeout=5)
            self.assertEqual((plan.returncode, plan.stdout, plan.stderr), (1, run.stdout, b""))

    def test_call_exports_preserve_ordinals_slots_and_evaluation_order(self):
        self.input.write_text("""
struct Info { x:u64 }
enum E { Empty }
fn origin()->u64 no_panic {37}
fn selected(a:u64,b:u64)->u64 no_panic {
    let x = b;
    let y = forward(origin(), x, a);
    forward(y, forward(x,b,origin()), a)
}
fn generic<T>(v:T)->T no_panic {v}
fn skip()->u64 {0}
fn forward(i:u64,j:u64,k:u64)->u64 no_panic {j}
spec selected { fn selected(x:u64,y:u64)->u64 no_panic {y} }
""")
        # Structs and enums do not count. Generic and unmarked functions
        # still occupy ordinals even though they cannot be called here.
        v = lambda i: ["var", i]
        origin = ["call", 0, []]
        forward = lambda *args: ["call", 4, list(args)]
        core = json.loads(self.compiler.request("call-core", self.input, "selected"))
        self.assertEqual(core["body"], ["let", v(1), ["let", forward(origin, v(0), v(1)),
                         forward(v(0), forward(v(1), v(3), origin), v(2))]])

        load = lambda i: b"\x02" + i.to_bytes(8, "little")
        nullary = b"\x05" + bytes(16)
        ternary = b"\x05" + (4).to_bytes(8, "little") + (3).to_bytes(8, "little")
        expected = (load(1) + b"\x03" + nullary + load(0) + load(1) + ternary + b"\x03"
                    + load(0) + load(1) + load(3) + nullary + ternary + load(2) + ternary
                    + bytes([4, 4, 0]))
        plan = subprocess.check_output([self.stage, "call-plan", self.input, "selected"], timeout=5)
        self.assertEqual(plan, expected)
        for mode in ("core", "plan"):
            old = subprocess.run([self.stage, mode, self.input, "selected"], capture_output=True, timeout=5)
            self.assertEqual(old.returncode, 1)
            self.assertRegex(old.stdout, rb"^error 108 ")
            for name in ("origin", "forward"):
                normal, linked = (subprocess.check_output([self.stage, command, self.input, name], timeout=5)
                                  for command in (mode, "call-" + mode))
                self.assertEqual(normal, linked)

    def test_call_exports_stop_at_the_callee_interface(self):
        self.input.write_text("""
fn f()->u64 no_panic { g() }
fn g()->u64 no_panic { let a:[u64] = [42]; a[0] }
""")
        core = json.loads(self.compiler.request("call-core", self.input, "f"))
        self.assertEqual(core["body"], ["call", 1, []])
        for mode in ("call-core", "call-plan"):
            run = subprocess.run([self.stage, mode, self.input, "g"], capture_output=True, timeout=5)
            self.assertEqual(run.returncode, 1)
            self.assertRegex(run.stdout, rb"^error 108 ")

    def test_call_exports_reject_unsupported_signatures_and_dead_arguments(self):
        for code, src in [
            (107, "fn f()->u64 {0}"),
            (107, "fn f<T>(x:T)->T no_panic {x}"),
            (107, "fn f!(borrow o:Console)->u64 no_panic {o.print!(0);0}"),
            (108, "fn f()->u64 no_panic {if 0==1 {g()} else {0}} fn g()->u64 {0}"),
            (108, "fn f()->u64 no_panic {if 0==1 {g(id(0))} else {0}} "
                  "fn g(x:u64)->u64 no_panic {x} fn id<T>(x:T)->T no_panic {x}"),
            (108, "struct R {x:u64} fn f()->u64 no_panic {if 0==1 {g(R{x:1})} else {0}} "
                  "fn g(r:R)->u64 no_panic {r.x}"),
            (108, "struct R {x:u64} fn f()->u64 no_panic {if 0==1 {g(R{x:1}.x)} else {0}} "
                  "fn g(x:u64)->u64 no_panic {x}"),
        ]:
            self.input.write_text(src)
            for mode in ("call-core", "call-plan"):
                run = subprocess.run([self.stage, mode, self.input, "f"], capture_output=True, timeout=5)
                self.assertEqual(run.returncode, 1)
                self.assertRegex(run.stdout, rb"^error %d at byte [0-9]+, .+\n$" % code)
                self.assertEqual(run.stderr, b"")

    def test_build_refuses_symlinks_and_input_collisions(self):
        out = self.work / "unsafe"
        out.mkdir()
        (out / "stage2").symlink_to(self.seed.frontend)
        with self.assertRaises(RuntimeError):
            rebuild.build(self.seed, out)
        with self.assertRaises(RuntimeError):
            rebuild.build(self.compiler, self.out)
