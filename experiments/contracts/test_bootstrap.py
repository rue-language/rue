"""Check the self-hosted fixed point against held-out source and independent runtimes."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest
from unittest.mock import patch

from oracle import Program, Trap
from selfhost import bootstrap, compile_source, emit
from testing import compiler_for_tests


MAX = (1 << 64) - 1
ORDINARY = b"""
// Keep a closing brace in this comment: }
fn main() -> u64 {
    let grouped = 096 / 04 / 3 * 2 + 22 % 5 * 3 - 1;
    let score = if 18446744073709551615 > 9223372036854775807 {
        weigh(1, 2, 3, 4, 5, 6, 7, 8)
    } else { 1 / 0 };
    grouped * 10000 + score * 100 + gcd(18446744073709551615, 99)
}

fn gcd(a: u64, b: u64) -> u64 {
    if b == 0 { return a; }
    gcd(b, a % b)
}

fn weigh(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64, h: u64) -> u64 {
    a * 8 + b * 7 + c * 6 + d * 5 + e * 4 + f * 3 + g * 2 + h
}
"""

ORDER = br"""
fn main!(borrow out: Console) -> u64 {
    out.write!("{ // quote \" and slash \\ } ??/ ??=\t\r\n");
    let pair = combine(tick!(borrow out, 65), tick!(borrow out, 66));
    out.print!(pair);
    let delta = tick!(borrow out, 68) - tick!(borrow out, 67);
    let branch = if tick!(borrow out, 69) < tick!(borrow out, 70) {
        tick!(borrow out, 71)
    } else { tick!(borrow out, 72) };
    out.write!("\n");
    delta + branch
}

fn tick!(borrow out: Console, byte: u64) -> u64 {
    out.write!(byte);
    byte
}

fn combine(a: u64, b: u64) -> u64 { a * 100 + b }
"""

STREAM = br"""
fn main!(borrow out: Console, borrow input: [u64]) -> u64 {
    out.write!("[");
    let hash = digest!(borrow out, 0, borrow input, 0);
    out.write!("]");
    hash
}

fn digest!(borrow out: Console, i: u64, borrow bytes: [u64], hash: u64) -> u64 {
    if i >= bytes.len() { return hash; }
    let byte = bytes[i];
    out.write!(byte);
    digest!(borrow out, i + 1, borrow bytes, (hash * 17 + byte) % 251)
}
"""


def oracle_result(source, stdin):
    program = Program(source.decode("ascii"))
    chunks = []

    def emit(value):
        chunks.append(f"{value}\n".encode("ascii"))

    inputs = {"input_bytes": stdin} if program.is_stream else {}
    try:
        result = program.run(emit=emit, write=chunks.append, **inputs)
    except Trap:
        return 101, b"".join(chunks)
    if program.is_stream:
        status = result if result <= 255 else 1
    else:
        emit(result)
        status = 0
    return status, b"".join(chunks)


def digest(data, multiplier):
    result = 0
    for byte in data:
        result = (result * multiplier + byte) % 251
    return result


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class Bootstrap(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory(prefix="ruex-test-bootstrap-")
        cls.addClassCleanup(work.cleanup)
        cls.work = Path(work.name)
        cls.compiler = compiler_for_tests(cls.work)
        bootstrap(cls.compiler, cls.work)
        cls.stages = [cls.work / f"stage{i}" for i in (1, 2, 3)]

    def compare_native(self, source, cases):
        path = self.work / "held_out.ruex"
        path.write_bytes(source)
        for stdin, expected in cases:
            self.assertEqual(oracle_result(source, stdin), expected, stdin)

        binary = self.work / "held_out"
        for stage in (*self.stages, "x64"):
            with self.subTest(stage=str(stage)):
                if stage == "x64":
                    self.compiler.build(path, binary, backend="x64")
                else:
                    compile_source(stage, source, binary)
                for stdin, expected in cases:
                    with self.subTest(stdin=stdin, expected=expected):
                        result = subprocess.run([binary], input=stdin, capture_output=True, timeout=5)
                        self.assertEqual((result.returncode, result.stdout), expected, result.stderr)

    def test_compiler_reaches_a_fixed_point(self):
        source = (self.work / "compiler.ruex").read_bytes()
        expected = (self.work / "stage2.c").read_bytes()
        self.assertTrue(expected)
        self.assertEqual((self.work / "stage3.c").read_bytes(), expected)
        self.assertEqual(self.stages[1].read_bytes(), self.stages[2].read_bytes())
        run = subprocess.run([self.stages[-1]], input=source, capture_output=True, timeout=45, check=True)
        self.assertEqual(run.stdout, expected)

    def test_build_refuses_to_overwrite_source(self):
        with tempfile.TemporaryDirectory() as temp:
            core = Path(temp)
            for name in ("scan", "expr", "block", "compiler"):
                (core / f"{name}.ruex").write_bytes(name.encode())
            with patch("selfhost.CORE", core), self.assertRaisesRegex(RuntimeError, "overwrite"):
                bootstrap(self.compiler, core)
            self.assertEqual((core / "compiler.ruex").read_bytes(), b"compiler")

    def test_detects_changed_c_even_if_the_compiler_would_optimize_it_away(self):
        def change(stage, source):
            generated = emit(stage, source)
            return generated + b" " if stage.name == "stage2" else generated

        with patch("selfhost.emit", change), self.assertRaisesRegex(RuntimeError, "disagrees"):
            bootstrap(self.compiler, self.work / "changed")

    def test_long_tokens_do_not_consume_one_frame_per_byte(self):
        body = b'a' * 250_000
        source = (b'//' + b'x' * 500_000 +
                  b'\nfn main!(borrow out:Console)->u64{out.write!("' + body + b'");0}')
        for stage in self.stages:
            with self.subTest(stage=stage):
                generated = emit(stage, source)
                self.assertIn(body, generated)
                self.assertNotIn(b'x' * 100, generated)

    def test_only_lf_ends_a_comment(self):
        self.compare_native(b"fn main()->u64 {\n// comment\r 1 +\n2\n}", [(b"", (0, b"2\n"))])

    def test_compiler_source_mutation_changes_generated_programs(self):
        source = (self.work / "compiler.ruex").read_bytes()
        # Replace the operation selected for '+' inside the compiler itself.
        changed = source.replace(b'out.write!("add")', b'out.write!("sub")')
        self.assertNotEqual(changed, source)
        mutant = self.work / "mutant"
        compile_source(self.stages[-1], changed, mutant)
        for compiler, expected in ((mutant, b"38\n"), (self.stages[-1], b"42\n")):
            binary = self.work / "probe"
            compile_source(compiler, b"fn main()->u64{40+2}", binary)
            self.assertEqual(subprocess.check_output([binary], timeout=5), expected)

    def test_scalar_calls_guards_and_precedence(self):
        self.compare_native(ORDINARY, [(b"", (0, b"222003\n"))])
        mutant = ORDINARY.replace(b"22 % 5", b"22 / 5")
        self.assertNotEqual(mutant, ORDINARY)
        self.compare_native(mutant.replace(b"\n", b"\r\n"), [(b"", (0, b"282003\n"))])

    def test_effect_order_and_escaped_string_boundaries(self):
        expected = b'{ // quote " and slash \\ } ??/ ??=\t\r\nAB6566\nDCEFG\n72\n'
        self.compare_native(ORDER, [(b"", (0, expected))])

    def test_stream_binary_input_recursive_borrow_and_mutation(self):
        # Cover every byte without exhausting the oracle's recursion budget.
        data = [b"", b"\x00\xff\x80\r\n", *(bytes(range(i, i + 64)) for i in range(0, 256, 64))]
        cases = [(value, (digest(value, 17), b"[" + value + b"]")) for value in data]
        self.compare_native(STREAM, cases)
        mutant = STREAM.replace(b"hash * 17", b"hash * 19")
        mutant_cases = [(value, (digest(value, 19), b"[" + value + b"]")) for value in data]
        self.assertNotEqual(cases, mutant_cases)
        self.compare_native(mutant, mutant_cases)

    def test_stream_exit_status_boundaries(self):
        self.compare_native(b"""
fn main(borrow input: [u64]) -> u64 { input.len() }
""", [(b"", (0, b"")), (b"x" * 255, (255, b"")), (b"x" * 256, (1, b""))])

    def test_trap_preserves_prior_output_and_stops_execution(self):
        operations = [("+", MAX, 1), ("-", 0, 1), ("*", MAX, 2), ("/", 42, 0), ("%", 42, 0)]
        for op, a, b in operations:
            with self.subTest(op=op):
                source = f"""
fn main!(borrow out: Console) -> u64 {{
    out.write!("before");
    let result = evaluate({a}, {b});
    out.write!("after");
    result
}}
fn evaluate(a: u64, b: u64) -> u64 {{ a {op} b }}
""".encode("ascii")
                self.compare_native(source, [(b"", (101, b"before"))])

        self.compare_native(b"""
fn main!(borrow out: Console, borrow input: [u64]) -> u64 {
    out.print!(input.len());
    input[input.len()]
}
""", [(b"", (101, b"0\n")), (b"ab", (101, b"2\n"))])
        self.compare_native(b"""
fn main!(borrow out: Console) -> u64 {
    out.write!("before");
    out.write!(256);
    out.write!("after");
    0
}
""", [(b"", (101, b"before"))])

    def test_reject_invalid_subset_input(self):
        invalid = {
            "overflowing literal": b"fn main()->u64 { 18446744073709551616 }",
            "incomplete body": b"fn main()->u64 { if 1 == 2 { 1 } else { 2 }",
            "unknown call": b"fn main()->u64 { never_declared(1) }",
            "invalid string escape": br'fn main!(borrow out: Console)->u64 { out.write!("\q"); 0 }',
            "missing let semicolon": b"fn main()->u64 { let x = 1 x }",
            "extended contract syntax": b"fn main()->u64 no_panic ensures result <= 1 { 0 }",
            "typed binding": b"fn main()->u64 { let x: u64 = 1; x }",
            "nominal record syntax": b"struct R { field: u64 } fn main()->u64 { 0 }",
            "generic syntax": b"fn id<T>(v:T)->T { v } fn main()->u64 { id(1) }",
            "borrow console as a slice": (
                b"fn len(borrow xs:[u64])->u64 { xs.len() } "
                b"fn main!(borrow out:Console)->u64 { len(borrow out) }"),
            "borrow a slice as console": (
                b"fn report!(borrow out:Console)->u64 { out.print!(0); 0 } "
                b"fn main(borrow input:[u64])->u64 { report!(borrow input) }"),
            "mint console from a number": b"fn main()->u64 { let out = 1; out.print!(7); 0 }",
        }
        for description, source in invalid.items():
            with self.subTest(description=description), self.assertRaises(subprocess.CalledProcessError):
                compile_source(self.stages[-1], source, self.work / "invalid")


if __name__ == "__main__":
    unittest.main(verbosity=2)
