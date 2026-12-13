"""Independent buffer behavior and cross-checks with compiled programs."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from oracle import ContractViolation, MAX, Program, SourceError, Trap
from testing import compiler_for_tests


GROWTH = """
struct Token { kind: u64 <= 3, start: u64, end: u64 }

fn main() -> u64 {
    let mut tokens: Buffer<Token> = [];
    let n = fill!(inout tokens, 0);
    let first = tokens[0];
    tokens.push!(tokens[0]);
    tokens.set!(0, Token { kind: 2, start: 11, end: 42 });
    let seen = count(borrow tokens, borrow tokens);
    n * 10000 + seen * 100 + first.end + tokens[0].end + tokens[n].end
}

fn fill!(inout items: Buffer<Token>, i: u64) -> u64 {
    if i == 65 { return items.len(); }
    items.push!(Token { kind: i % 4, start: i, end: i + 1 });
    fill!(inout items, i + 1)
}

fn count(borrow a: [Token], borrow b: [Token]) -> u64 {
    a.count_where(|t| t.kind == 2) + b.count_where(|t| t.start == 0)
}
"""

ORDER = """
fn main!(borrow out: Console) -> u64 {
    let mut a: Buffer<u64> = [];
    a.push!(8);
    put!(borrow out, inout a, INDEX)
}
fn put!(borrow log: Console, inout xs: Buffer<u64>, i: u64) -> u64 {
    xs.set!(show!(borrow log, i), show!(borrow log, xs[0] + 1));
    log.print!(10);
    xs[0]
}
fn show!(borrow out: Console, n: u64) -> u64 { out.print!(n); n }
"""

PREFIX = "fn main()->u64 { let mut xs:Buffer<u64> = []; xs.push!(7); "
HELPERS = """
fn add!(inout v:Buffer<u64>)->u64 { v.push!(1); 0 }
fn write!(inout v:Buffer<u64>, n:u64)->u64 { v.push!(n); 0 }
fn swap!(n:u64, inout v:Buffer<u64>)->u64 { v.set!(0, n); 0 }
fn share(borrow v:[u64], n:u64)->u64 { v.len() + n }
fn inspect(n:u64, borrow v:[u64])->u64 { v.len() + n }
fn pair!(inout v:Buffer<u64>, inout w:Buffer<u64>)->u64 { v.len() + w.len() }
fn copy!(borrow v:[u64], inout w:Buffer<u64>)->u64 { w.push!(v[0]); 0 }
"""


class BufferInterpreter(unittest.TestCase):
    def test_growth_record_copy_reborrow_and_fresh_storage(self):
        program = Program(GROWTH)
        # 16 original twos plus the replacement at index zero. Only the
        # appended copy still has start zero. Both saved copies retain end 1.
        self.assertEqual([program.run(), program.run()], [651844, 651844])
        distinct = PREFIX + """
        let mut other: Buffer<u64> = [];
        let copied = copy!(borrow xs, inout other);
        let added = add!(inout xs);
        other[0] * 10 + xs.len()
        }""" + HELPERS
        self.assertEqual(Program(distinct).run(), 72)

    def test_effects_before_bounds_trap(self):
        for index in (0, 1, MAX):
            with self.subTest(index=index):
                output = []
                program = Program(ORDER.replace("INDEX", str(index)))
                if index == 0:
                    self.assertEqual(program.run(emit=output.append), 9)
                    self.assertEqual(output, [0, 9, 10])
                else:
                    with self.assertRaisesRegex(Trap, f"index {index} out of bounds"):
                        program.run(emit=output.append)
                    self.assertEqual(output, [index, 9])

    def test_same_buffer_cannot_have_a_second_loan_or_nested_mutation(self):
        for expression in (
            "pair!(inout xs, inout xs)",
            "copy!(borrow xs, inout xs)",
            "write!(inout xs, xs.len())",
            "swap!(xs[0], inout xs)",
            "share(borrow xs, add!(inout xs))",
            "inspect(add!(inout xs), borrow xs)",
            "xs[add!(inout xs)]",
            "xs.push!(add!(inout xs)); 0",
            "xs.set!(add!(inout xs), 5); 0",
            "xs.count_where(|n| add!(inout xs) == n)",
        ):
            with self.subTest(expression=expression), self.assertRaises(SourceError):
                Program(PREFIX + expression + " }" + HELPERS).run()

    def test_mutation_requires_exact_element_type_and_write_access(self):
        for expression in (
            "let y = xs; y.len()",
            "xs",
            "add(inout xs)",
            "add!(borrow xs)",
            "let fixed:[u64] = [0]; add!(inout fixed)",
            "let fixed:[u64] = [0]; fixed.set!(0, 9); 0",
            "xs.push!(Point { x: 1 }); 0",
            "xs.set!(0, Point { x: 1 }); 0",
            "let mut empty: Buffer<u64> = [5]; 0",
        ):
            with self.subTest(expression=expression), self.assertRaises(SourceError):
                Program("struct Point { x: u64 } " + PREFIX + expression + " }" + HELPERS).run()
        for body in ("a.push!(2); 0", "a.set!(0, 3); 0", "add!(inout a)"):
            source = PREFIX + "read(borrow xs) } fn read(borrow a:[u64])->u64 { " + body + " }"
            with self.subTest(body=body), self.assertRaises(SourceError):
                Program(source + HELPERS).run()
        with self.assertRaisesRegex(SourceError, "inout parameters"):
            Program("fn missing(inout a:Buffer<u64>)->u64 { 0 }")
        with self.assertRaisesRegex(SourceError, "Console parameter"):
            Program(ORDER.replace("INDEX", "0").replace("put!(borrow out, ", "put!(")).run()
        with self.assertRaises(ContractViolation):
            Program(GROWTH.replace("kind: 2, start", "kind: 4, start")).run()


class BufferNative(unittest.TestCase):
    def test_compiled_results_match_interpreter(self):
        programs = [GROWTH, ORDER.replace("INDEX", "0"), ORDER.replace("INDEX", str(MAX))]
        backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            backends.append("x64")
        with tempfile.TemporaryDirectory(prefix="ruex-buffer-oracle-") as work:
            compiler = compiler_for_tests(work)
            path = Path(work) / "buffer.ruex"
            binary = path.with_suffix(".out")
            for source in programs:
                path.write_text(source, encoding="utf-8")
                output = []
                try:
                    output.append(Program(source).run(emit=output.append))
                    status = 0
                except Trap:
                    status = 101
                expected = "".join(f"{value}\n" for value in output)
                for backend in backends:
                    with self.subTest(backend=backend, expected=expected):
                        compiler.build(path, binary, backend=backend)
                        run = subprocess.run([binary], text=True, capture_output=True, timeout=5)
                        self.assertEqual((run.returncode, run.stdout), (status, expected), run.stderr)


if __name__ == "__main__":
    unittest.main()
