"""Static access rules and effect summaries for scoped buffer owners."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from ruex import review
from testing import compiler_for_tests


PREFIX = """fn grow!(inout a:Buffer<u64>)->u64 no_panic { a.push!(7); 0 }
fn insert!(inout a:Buffer<u64>, n:u64)->u64 no_panic { a.push!(n); 0 }
fn copy!(borrow src:[u64], inout dst:Buffer<u64>)->u64 no_panic {
    if src.len() == 0 { return 1; }
    dst.push!(src[0]);
    0
}
fn both!(inout xs:Buffer<u64>, inout ys:Buffer<u64>)->u64 { 0 }
fn read(borrow xs:[u64], n:u64)->u64 { xs.len() + n }
fn take(n:u64, borrow xs:[u64])->u64 { n }
fn main()->u64 {
    let mut a:Buffer<u64> = [];
    let mut b:Buffer<u64> = [];
    a.push!(3);
"""
MAX = 2**64 - 1


class Buffers(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "buffer.ruex"

    def check(self, text, reason=None):
        self.source.write_text(text, encoding="utf-8")
        result = subprocess.run([self.compiler.frontend, "check", self.source],
                                capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, int(reason is not None),
                         (text, result.stdout, result.stderr))
        if reason:
            self.assertRegex(result.stdout, r"^\d+:\d+: ")
            self.assertIn(reason, result.stdout)

    def test_exclusive_for_the_entire_call(self):
        for expression in (
            "both!(inout a, inout a)",
            "copy!(borrow a, inout a)",
            "insert!(inout a, a.len())",
            "insert!(inout a, a[0])",
            "insert!(inout a, grow!(inout a))",
            "read(borrow a, grow!(inout a))",
            "take(grow!(inout a), borrow a)",
            "a[grow!(inout a)]",
            "a.push!(grow!(inout a)); 0",
            "a.set!(grow!(inout a), 7); 0",
            "a.set!(0, grow!(inout a)); 0",
            "a.count_where(|x| grow!(inout a) == 0)",
            "a.count_where(|x| if x == 1 { a.push!(2); 0 } else { 1 } == 0)",
            "if 0 == 1 { copy!(borrow a, inout a) } else { 0 }",
        ):
            with self.subTest(expression=expression):
                self.check(PREFIX + expression + " }", "a is ")

    def test_reuse_between_calls_and_disjoint_borrows(self):
        self.check(PREFIX + """
            let x = a.count_where(|item| insert!(inout b, item) == 0);
            let y = read(borrow a, a.len());
            let z = grow!(inout a);
            a.set!(0, a[0]);
            a.push!(a[0]);
            let t = both!(inout a, inout b);
            copy!(borrow a, inout b)
        }""")

    def test_cannot_fabricate_or_escape_a_writer(self):
        for expression, reason in [
                ("a", "cannot escape"), ("let alias = a; 0", "cannot escape"),
                ("let fixed:[u64]=[]; grow!(inout fixed)", "mutable Buffer"),
                ("let fixed:[u64]=[]; fixed.push!(0); 1", "owned or inout"),
                ("grow!(borrow a)", "expected inout Buffer"),
                ("read(inout a, 1)", "expected borrow"),
                ("grow(inout a)", "effect marker"),
                ("a.push(1); 0", "requires '!'"),
                ("let mut c:Buffer<u64> = [1]; 0", "initialize"),
                ("let mut d:Buffer<Unknown> = []; 0", "unknown record"),
                ("let mut c:Buffer<u64> = []; c.set!(0); 1", "index and value")]:
            with self.subTest(expression=expression):
                self.check(PREFIX + expression + " }", reason)
        self.check("fn f(inout a:Buffer<u64>)->u64 { 0 }", "require '!'")
        self.check("fn f(borrow a:[u64])->u64 { a.set!(1,2); 0 }", "owned or inout")
        self.check("fn f!(borrow a:[u64])->u64 { 0 }", "writing function")
        self.check("fn f<T>(x:T)->u64 { let mut a:Buffer<T> = []; 0 }",
                   "concrete type")
        self.check(PREFIX + "id(inout a) } fn id<T>(x:T)->T {x}", "cannot instantiate")

    def test_refinements_and_bounds(self):
        record = "struct B { byte:u64 <= 255 } "
        create = "fn main()->u64 { let mut xs: Buffer<B> = []; "
        for operation in ("xs.push!(B { byte:256 });", "xs.set!(0, B { byte:256 });"):
            self.check(record + create + operation + "0 }", "field bound")
        self.check(record + create + "xs.push!(5); 0 }", "type mismatch")
        self.check(record + create + "xs.set!(B {byte:0}, B {byte:1}); 0 }", "type mismatch")
        update = "fn f!(inout a:Buffer<u64>, i:u64)->u64 no_panic { "
        self.check(update + "a.set!(i, 1); 0 }", "out of bounds")
        self.check(update + "if i >= a.len() { return 1; } a.set!(i, a[i]); 0 }")
        self.check(update + "if i < a.len() { a.push!(i); a[i] } else { 0 } }")
        # A length can grow. A prior upper bound is not stable evidence.
        self.check(update + "if a.len() <= i { a.push!(0); i - a.len() } else { 0 } }", "underflow")
        self.check("fn main()->u64 no_panic { let mut a:Buffer<u64> = []; a[0] }", "out of bounds")
        self.check(f"fn main()->u64 no_panic {{ let mut a:Buffer<u64> = []; a.push!({MAX}+1); 0 }}",
                   "overflow")

    def test_push_proves_a_minimum_only_on_its_own_path(self):
        start = "fn f(flag:u64)->u64 no_panic { let mut a:Buffer<u64>=[]; "
        self.check(start + "a.push!(1); a.push!(a[0]); a.set!(1, 3); a[1] }")
        self.check(start + "a.push!(1); a[1] }", "out of bounds")
        self.check(start + "if flag == 0 { a.push!(0); a[0] } else { a[0] } }", "out of bounds")
        self.check(start + "let x = if flag == 0 { a.push!(0); 0 } else { 1 }; a[0] }",
                   "out of bounds")
        self.check(start + "if a.len() == 0 { a.push!(1); a[0] } else { 0 } }")
        self.check(start + "a.push!(1); a.len() - 1 }")
        self.check(start + "a.push!(1); a.set!(0, 1); a[1] }", "out of bounds")

    def test_mutation_is_an_outward_effect_only_for_external_storage(self):
        local = """fn main()->u64 no_panic {
            let mut a:Buffer<u64> = [];
            let n = push!(inout a);
            a.len()
        }
        fn push!(inout a:Buffer<u64>)->u64 no_panic { a.push!(7); 0 }
        """
        self.check(local)
        interface = self.compiler.interface(self.source)
        self.assertNotIn("effects", interface["main"])
        self.assertEqual(interface["push"]["effects"], ["Buffer.mutate"])
        self.assertEqual(interface["push"]["types"]["params"], [{"inout_buffer": "u64"}])
        self.check("fn push(borrow a:[u64])->u64 no_panic { 0 }")
        shared = self.compiler.interface(self.source)
        self.assertIn("push: added effect Buffer.mutate", list(review(shared, interface)))
        combined = "fn push!(borrow log:Console, inout a:Buffer<u64>)->u64 { log.print!(0); a.push!(1); 0 }"
        self.check(combined)
        self.assertEqual(self.compiler.interface(self.source)["push"]["effects"],
                         ["Console.write", "Buffer.mutate"])


if __name__ == "__main__":
    unittest.main()
