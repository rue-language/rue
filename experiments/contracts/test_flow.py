"""Regression tests for the self-hosted language extensions. Lean audits live in formal/flow."""
import json
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest

from oracle import ContractViolation, EvaluationLimit, Program, SourceError, Trap
import rebuild
from ruex import Compiler
from testing import compiler_for_tests


class IndependentExecution(unittest.TestCase):
    def test_local_invariant_is_checked_dynamically(self):
        with self.assertRaisesRegex(ContractViolation, "invariant"):
            Program("fn main()->u64 {let mut n:u16<10=u16(0); n=u16(10); u64(n)}").run()

    def test_empty_body_still_consumes_budget(self):
        with self.assertRaises(EvaluationLimit):
            Program("fn main()->u64 {for i in 0..18446744073709551615 {} 1}").run(fuel=100)

    def test_boolean_is_distinct_from_a_word(self):
        with self.assertRaises(SourceError):
            Program("fn main()->u64 {if 1 {2} else {3}}").run()

    def test_narrow_slices(self):
        p = Program("fn at(borrow xs:[u8], i:u64)->u8 {xs[i]}")
        self.assertEqual(p.run("at", [255], 0), 255)
        with self.assertRaises(SourceError):
            p.run("at", [256], 0)
        with self.assertRaises(Trap):
            p.run("at", [], 0)


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class NativeFlow(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        tmp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(tmp.cleanup)
        cls.work = Path(tmp.name)
        frontend = rebuild.build(compiler_for_tests(cls.work), cls.work/"native", objects=True)
        cls.compiler = Compiler(cls.work, frontend["compiler"])
        cls.source = cls.work/"test.ruex"

    def command(self, source, mode="check", *args):
        self.source.write_text(source)
        run = subprocess.run([self.compiler.frontend, mode, self.source, *args],
                             capture_output=True, timeout=8)
        self.assertEqual(run.stderr, b"")
        return run

    def reject(self, source, code=None):
        run = self.command(source)
        self.assertEqual(run.returncode, 1, (source, run.stdout))
        if code is not None:
            self.assertRegex(run.stdout, rb"^error %d at byte " % code)

    def both(self, source, out, status=0, err=b""):
        result = self.command(source)
        self.assertEqual(result.returncode, 0, (source, result.stdout))
        for backend in ("obj", "x64"):
            dest = self.work/backend
            self.compiler.build(self.source, dest, backend)
            run = subprocess.run([dest], capture_output=True, timeout=5)
            self.assertEqual((run.stdout, run.returncode, run.stderr), (out, status, err), backend)

    def test_types_and_domain_intersection(self):
        result = self.command("""fn inc(x:u8, enabled:bool)->u16 no_panic
            requires x != 255 ensures result <= 255 {
              if enabled { u16(x+u8(1)) } else { u16(x) }
            }""", "contracts")
        row = json.loads(result.stdout)
        self.assertEqual(row["types"], {"params":["u8","bool"], "result":"u16"})
        self.assertEqual(row["requires"], [[0,254], [0,1]])
        self.assertEqual(row["ensures"], [0,255])
        for bad in ("fn f(x:u8)->u8 requires x>=256{x}", "fn f()->bool ensures result<=1{true}",
                    "fn f()->u8 {3}", "fn f()->bool {u8(1)<u16(2)}", "fn f()->u8 {u8(true)}",
                    "fn f()->bool {false < true}", "fn f()->bool {true || 1}",
                    "fn f()->u64 {if 0 {0} else {0}}", "fn f()->bool {1<2<3}"):
            with self.subTest(bad=bad):
                self.reject(bad)

    def test_each_operation_checks_its_own_width(self):
        for width in (8, 16, 32):
            t = f"u{width}"
            top = (1 << width)-1
            for rhs in (f"{t}({top+1})", f"{t}({top})+{t}(1)", f"{t}(0)-{t}(1)",
                        f"{t}({top})*{t}(2)"):
                with self.subTest(rhs=rhs):
                    body = f'fn main!(borrow out:Console)->u64 {{out.write!("!"); u64({rhs})}}'
                    self.reject(body.replace("->u64", "->u64 no_panic"))
                    self.both(body, b"!", 101, b"error: integer overflow\n")

    def test_invariant_and_snapshots(self):
        self.both("""fn main()->u64 no_panic {
           let mut n:u8 <= 42 = u8(1);
           let old = n;
           for i in 0..250 { n = if n < u8(42) { n+u8(1) } else { n }; }
           u64(n)+u64(old)
        }""", b"43\n")
        self.reject("fn f()->u64 {let mut n:u64 < 2 = 2; n}", 412)
        self.reject("fn f()->u64 {let mut n:u64 < 2 = 1; n=2; n}", 412)
        self.reject("fn f()->u64 {let mut n:u64=1; n=u8(2); n}", 334)
        # A loop must be checked under its inductive invariant on every
        # trip, even if the first iteration could be proved safe.
        self.reject("fn f()->u8 no_panic { let mut n:u8=u8(0); for i in 0..256 { n=n+u8(1); } n }", 400)

    def test_invalidation_does_not_hide_traps(self):
        for body in (
            "let mut m:u64=2; let old=m; m=0; if old==0 {return 0;} 1/m",
            "let mut m:u64=0; let old=m+0; m=1; if m==0 {return 0;} 1/old",
            "let mut m:u64=n; if m==0 {return 0;} for i in 0..n { m=0; } 1/m",
            "let mut b:bool=true; for i in 0..3 { b=false; } if b {0} else {1/0}",
            "let mut m:u64=n; if m>10 {return 0;} m=18446744073709551615; m+1",
            "let mut m:u64=n; if m==0 {return 0;} m=0; 1/m",
            "let mut m:u64=0; let left=xs.len()-m; if left<1 {return 0;} m=xs.len(); xs[m]",
        ):
            with self.subTest(body=body):
                self.reject("fn f(borrow xs:[u64], n:u64)->u64 no_panic {"+body+"}")

    def test_range_identity_and_lifetime(self):
        head = "fn f(borrow a:[u8],borrow b:[u8])->u64 no_panic {"
        self.reject(head + "for i in 0..a.len(){let v=b[i];} 1}", 403)
        self.reject(head + "for i in 0..a.len(){let v=a[i+1];} 1}", 403)
        for body in ("for i in 0..3{} i", "for i in 0..3{i=9;} 0", "for i in u8(0)..2{} 0",
                     "for i in 0..3 {let i=1;} 0", "for i in 0..1 {i} 1",
                     "let mut v:u64=0; if true {v=9;v} else {0}", "let n=2; n=3; n"):
            with self.subTest(body=body):
                self.reject(head + body + "}")

    def test_bounds_order_and_stack_balance(self):
        self.both("""fn seen!(borrow out:Console,n:u64)->u64 {out.print!(n);n}
        fn main!(borrow out:Console)->u64 {
          let mut n:u64=4;
          for i in seen!(borrow out,1)..seen!(borrow out,n) {
            n=0;
            for j in 0..i { out.print!(i*10+j); }
          }
          for i in 18446744073709551614..18446744073709551615 {out.print!(i);}
          for i in 2..1 {out.print!(1/0);}
          n
        }""", b"1\n4\n10\n20\n21\n30\n31\n32\n18446744073709551614\n0\n")

    def test_boolean_short_circuit_and_generics(self):
        self.both("""fn id<T>(x:T)->T no_panic {x}
        fn main()->u64 no_panic {
          let v = false && 1/0 > 1 || true;
          let y = true || u8(999)==u8(0);
          let a = id(u16(3));
          if id(!false) && v == y {u64(a)} else {0}
        }""", b"3\n")

    def test_typed_buffer_from_literal(self):
        self.both(r'''fn main!(borrow out:Console)->u64 no_panic {
          let xs:[u8] = "OK\n";
          let mut flags:Buffer<bool> = [];
          for i in 0..xs.len() {
            flags.push!(xs[i] != u8(10));
            out.write!(xs[i]);
          }
          flags.count_where(|b| b)
        }''', b"OK\n2\n")

    def test_cli_default_understands_new_language(self):
        root = Path(__file__).resolve().parent
        run = subprocess.run([sys.executable, root/"ruex.py", "--frontend", self.compiler.frontend,
                              "run", root/"formal/flow/examples/lines8.ruex"],
                             capture_output=True, timeout=10)
        self.assertEqual((run.returncode, run.stdout, run.stderr), (0, b"2\n", b""))

    def test_export_separation(self):
        for src in ("fn f()->u64 no_panic {let mut n:u64=0;n}",
                    "fn f()->u64 no_panic {for i in 0..0{} 1}",
                    "fn f()->u64 no_panic {if true {1} else {0}}"):
            for mode in ("core", "plan", "call-core", "call-plan"):
                r = self.command(src, mode, "f")
                self.assertEqual(r.returncode, 1)
                self.assertRegex(r.stdout, rb"^error 108 ")
            self.assertEqual(json.loads(self.command(src, "flow").stdout)["functions"][0]["name"], "f")
        for unsupported in ("fn id<T>(x:T)->T{x}", "struct R {v:u64} fn f()->u64 {1}",
                            "fn f()->u64 no_panic {1} spec f {fn f()->u64 no_panic {2}}"):
            r = self.command(unsupported, "flow")
            self.assertEqual(r.returncode, 1)
            self.assertRegex(r.stdout, rb"^error 109 ")


if __name__ == "__main__":
    unittest.main()
