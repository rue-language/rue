"""Exercise native self-tail calls and the cases that require a live frame."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from testing import compiler_for_tests


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class TailCalls(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "test.ruex"
        cls.binary = cls.source.with_suffix(".out")

    def assert_output(self, source, stdout):
        self.source.write_text(source, encoding="utf-8")
        self.compiler.build(self.source, self.binary, backend="x64")
        run = subprocess.run([self.binary], capture_output=True, text=True, timeout=5)
        self.assertEqual((run.returncode, run.stdout, run.stderr), (0, stdout, ""))

    def test_deep_tail_calls_swap_parameters_and_keep_effect_order(self):
        self.assert_output("""
fn tick!(borrow out: Console, value: u64) -> u64 {
    out.print!(value);
    value
}

fn rotate!(borrow out: Console, steps: u64, a: u64, b: u64) -> u64 {
    if steps == 0 { return a * 100 + b; }
    let remaining = steps - 1;
    if steps == 1 {
        out.print!(999);
        rotate!(borrow out, remaining, tick!(borrow out, b), tick!(borrow out, a))
    } else {
        rotate!(borrow out, remaining, b, a)
    }
}

fn main!(borrow out: Console) -> u64 { rotate!(borrow out, 300001, 3, 7) }
""", "999\n7\n3\n703\n")

    def test_tail_calls_forward_incoming_slices_and_records(self):
        self.assert_output("""
struct Pair { first: u64, second: u64 }

fn seek(n: u64, borrow a: [u64], value: Pair, borrow b: [u64]) -> u64 {
    if n == 0 { return a.len() * 1000 + b.len() * 100 + a[0] * 10 + b[0] + value.second * 10000; }
    let next = Pair { first: value.second, second: value.first };
    seek(n - 1, borrow b, next, borrow a)
}

fn main() -> u64 {
    let a: [u64] = [3, 4];
    let b: [u64] = [7];
    seek(300001, borrow a, Pair { first: 9, second: 8 }, borrow b)
}
""", "91273\n")

    def test_tail_call_borrowing_a_local_array_keeps_its_frame(self):
        self.assert_output("""
fn walk(n: u64, borrow previous: [u64]) -> u64 {
    let current: [u64] = [n];
    if n == 0 { return previous[0]; }
    walk(n - 1, borrow current)
}

fn main() -> u64 {
    let starting: [u64] = [99];
    walk(8, borrow starting)
}
""", "1\n")

    def test_tail_call_to_different_specialization_uses_a_new_frame(self):
        self.assert_output("""
struct Pair { first: u64, second: u64 }

fn descend<T>(payload: T, n: u64) -> u64 {
    let saved = payload;
    if n == 0 { return 42; }
    descend(Pair { first: 1, second: 2 }, n - 1)
}

fn main() -> u64 {
    let saved = 77;
    descend(7, 300001) + saved
}
""", "119\n")

    def test_shared_body_with_tagged_return_reuses_frame(self):
        # One-word records and unit enums share a body. In that body the
        # type argument can change even though the frame layout stays fixed.
        self.assert_output("""
enum State { A, B }
struct Item { n:u64 }
fn descend<T>(v:T, n:u64)->State no_panic {
    if n == 0 { return State.B; }
    descend(Item { n:n }, n - 1)
}
fn main()->u64 no_panic {
    match descend(State.A, 1000001) { State.A => { 0 }, State.B => { 1 } }
}
""", "1\n")

    def test_recursive_operand_still_returns_to_its_caller(self):
        self.assert_output("""
fn count(n: u64) -> u64 {
    if n == 0 { return 0; }
    1 + (if n > 1 { count(n - 1) } else { 0 })
}

fn main() -> u64 { count(10) }
""", "10\n")


if __name__ == "__main__":
    unittest.main(verbosity=2)
