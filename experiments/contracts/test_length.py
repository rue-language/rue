"""A result cap must follow the identity of the borrowed slice."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from ruex import review
from testing import compiler_for_tests


COUNT = """
fn count(borrow xs:[u64])->u64 no_panic ensures result <= xs.len() {
    xs.count_where(|x| x != 0)
}
"""
FORWARD = """
fn select(flag:u64, borrow xs:[u64], borrow ys:[u64])->u64 no_panic
    ensures result <= ys.len() {
    let n = count(borrow ys);
    if flag == 0 { 0 } else { n }
}
"""
APP = """
fn main()->u64 no_panic ensures result <= 2 {
    let a:[u64] = [1, 2, 3, 4];
    let b:[u64] = [3, 9];
    select(1, borrow a, borrow b)
}
"""


class LengthContracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "len.ruex"

    def check(self, text, reason=None):
        self.source.write_text(text, encoding="utf-8")
        run = subprocess.run([self.compiler.frontend, "check", self.source], capture_output=True,
                             text=True, timeout=5)
        self.assertEqual(run.returncode, int(reason is not None), (text, run.stdout, run.stderr))
        if reason:
            self.assertIn(reason, run.stdout)

    def test_bindings_forwarding_and_empty_owner(self):
        self.check(COUNT + FORWARD + APP)
        self.check(COUNT + FORWARD + APP.replace("<= 2", "<= 1"), "cannot establish ensures")
        self.check(COUNT + FORWARD + APP.replace("[3, 9]", "[]").replace("<= 2", "== 0"))
        self.check(COUNT + FORWARD.replace("count(borrow ys)", "ys.len()") + APP)
        self.check(COUNT + FORWARD.replace("count(borrow ys)", "count(borrow xs)"),
                   "cannot establish ensures result <= ys.len()")
        self.check(COUNT + FORWARD.replace("else { n }", "else { xs.len() }"), "cannot establish")
        self.check(COUNT + FORWARD + APP.replace("borrow a, borrow b", "borrow b, borrow a"),
                   "cannot establish")
        self.check(COUNT.replace("xs.count_where(|x| x != 0)", "1"), "cannot establish")
        self.check(COUNT.replace("xs.count_where(|x| x != 0)", "0"))

    def test_contract_syntax_and_identity(self):
        self.check(COUNT.replace("xs.len()", "xs.len() ensures result <= xs.len()"),
                   "only one length bound")
        self.check(FORWARD.replace("ys.len()", "flag.len()"), "borrowed slice")
        self.check(COUNT.replace("xs.len()", "other.len()"), "unknown parameter")
        self.check(COUNT + FORWARD)
        base = self.compiler.interface(self.source)
        self.assertEqual(base["count"]["result_le_length_of"], 0)
        self.assertEqual(base["select"]["result_le_length_of"], 2)
        self.assertEqual(base["select"]["types"]["params"][1], {"borrowed_slice": "u64"})
        self.check(COUNT + FORWARD.replace("ys", "renamed"))
        self.assertEqual(list(review(base, self.compiler.interface(self.source))), [])
        for target in ("", "ensures result <= xs.len()"):
            self.check(COUNT + FORWARD.replace("ensures result <= ys.len()", target)
                       .replace("count(borrow ys)", "count(borrow xs)"))
            self.assertEqual(list(review(base, self.compiler.interface(self.source))),
                             ["select: dropped result bound by length of argument 3"])

    def test_exact_index_guards(self):
        header = "fn get(borrow xs:[u64], i:u64)->u64 no_panic "
        for condition, value in [
            ("xs.len() != 0", "0"), ("0 < xs.len()", "0"), ("xs.len() == 2", "1"),
            ("xs.len() >= 4", "3"), ("xs.len() > i", "i"), ("i < xs.len()", "i")
        ]:
            self.check(header + f"{{ if {condition} {{ xs[{value}] }} else {{ 0 }} }}")
        self.check(header + "{ if i >= xs.len() { return 0; } xs[i] }")
        for condition in ("xs.len() >= i", "i != xs.len()", "xs.len() == i"):
            self.check(header + f"{{ if {condition} {{ xs[i] }} else {{ 0 }} }}", "out of bounds")
        self.check(header + "{ if xs.len() > 0 { xs[1] } else { 0 } }", "out of bounds")
        self.check(header + "{ let y = if i < xs.len() { xs[i] } else { 0 }; xs[i] }",
                   "out of bounds")

    def test_iteration_enforces_predicate_obligations(self):
        header = "fn bad(borrow xs:[u64])->u64 no_panic "
        self.check(header + "{ xs.count_where(|x| 1 / x == 0) }", "divisor")
        self.check(header + "{ xs.count_where(|x| x + 1 == 2) }", "overflow")
        self.check(header + "{ xs.count_where(|x| foo(x) == 0) } fn foo(x:u64)->u64 { x }",
                   "no_panic")
        self.check(header + "{ xs.count_where(|x| foo(x) == 0) } "
                   "fn foo(x:u64)->u64 no_panic requires x != 0 { x }", "cannot establish requires")
        self.check("fn f()->u64 no_panic { let a:[u64] = [1 / 0]; 0 }", "divisor")

    def test_generic_layout_with_borrow_and_effect(self):
        program = """
struct Pair { a:u64, b:u64 }
fn note!<T>(borrow log:Console, first:T, borrow xs:[u64], last:T) -> T no_panic {
    let second = last;
    let items:[u64] = [7,8,9];
    log.print!(xs.count_where(|item| item < 7));
    log.print!(items[0]);
    if xs.len() == 0 { first } else { second }
}
fn main!(borrow log:Console)->u64 no_panic {
    let xs:[u64] = [3, 7, 4];
    let empty:[u64] = [];
    let n = note!(borrow log, 12, borrow empty, 17);
    let a = Pair { a:2, b:3 };
    let b = Pair { a:42, b:5 };
    log.print!(n);
    note!(borrow log, a, borrow xs, b).a
}
"""
        self.check(program)
        backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            backends.append("x64")
        for backend in backends:
            binary = self.source.with_suffix(".out")
            self.compiler.build(self.source, binary, backend=backend)
            self.assertEqual(subprocess.check_output([binary], text=True, timeout=5), "0\n7\n12\n2\n7\n42\n")


if __name__ == "__main__":
    unittest.main(verbosity=2)
