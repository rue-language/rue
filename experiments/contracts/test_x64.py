"""Run the independent Linux x86-64 backend against the host Rue backend."""
import platform
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

from testing import compiler_for_tests


MAX = (1 << 64) - 1


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class X64(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(temp.cleanup)
        cls.compiler = compiler_for_tests(temp.name)
        cls.source = Path(temp.name) / "test.ruex"

    def run_backend(self, program, backend):
        self.source.write_text(program, encoding="utf-8")
        binary = self.source.with_suffix(".out")
        self.compiler.build(self.source, binary, backend=backend)
        run = subprocess.run([binary], capture_output=True, text=True, timeout=5)
        return run.returncode, run.stdout, run.stderr

    def assert_backends(self, program, expected):
        for backend in ("x64", "host"):
            with self.subTest(backend=backend):
                self.assertEqual(self.run_backend(program, backend), expected)

    def test_wide_calls_and_local_slots(self):
        program = """
            fn main() -> u64 {
                let value = 70;
                wide(10, 20, 30, 40, 50, 60, add_one(add_one(value)), 80)
            }
            fn wide(a: u64, b: u64, c: u64, d: u64, e: u64, f: u64, g: u64, h: u64) -> u64 {
                let pair = if g + 1 > h { let piece = 0; piece }
                    else { let piece = h / b; g * a + piece };
                (pair + c + d) + (e + f)
            }
            fn add_one(x: u64) -> u64 { let next = x + 1; next }
        """
        self.assert_backends(program, (0, "904\n", ""))

    def test_recursive_guard(self):
        program = """
            fn fib(x: u64) -> u64 {
                if x <= 1 { return x; }
                let smaller = x - 1;
                fib(smaller) + fib(smaller - 1)
            }
            fn main() -> u64 { fib(10) }
        """
        self.assert_backends(program, (0, "55\n", ""))

    def test_full_width_arithmetic(self):
        program = f"""
            fn main() -> u64 {{
                let n = {MAX} - 1;
                n / 3 * 2 + n % 5
            }}
        """
        result = (MAX - 1) // 3 * 2 + (MAX - 1) % 5
        self.assert_backends(program, (0, f"{result}\n", ""))

    def test_unsigned_comparisons(self):
        midpoint = (1 << 63) - 1
        for op, result in [("<", 2), ("<=", 3), (">", 4), (">=", 5), ("==", 1), ("!=", 6)]:
            with self.subTest(op=op):
                program = f"""
                    fn select(x: u64, y: u64) -> u64 {{
                        if x * 1 {op} y / 1 {{ 1 }} else {{ 0 }}
                    }}
                    fn main() -> u64 {{
                        select({MAX}, {midpoint}) * 4 +
                        select({midpoint}, {MAX}) * 2 + select({MAX}, {MAX})
                    }}
                """
                self.assert_backends(program, (0, f"{result}\n", ""))

    def test_untaken_branch_does_not_trap(self):
        program = f"""
            fn choose(n: u64, d: u64) -> u64 {{
                if d == 0 {{ n }} else {{ n / d }}
            }}
            fn main() -> u64 {{ choose({MAX}, 0) }}
        """
        self.assert_backends(program, (0, f"{MAX}\n", ""))

    def test_runtime_traps(self):
        for op, lhs, rhs, reason in [
                ("+", MAX, 1, "integer overflow"),
                ("-", 0, 1, "integer overflow"),
                ("*", MAX, 2, "integer overflow"),
                ("/", MAX, 0, "division by zero"),
                ("%", MAX, 0, "division by zero")]:
            with self.subTest(op=op):
                # Fail with a binary operand and additional call frame on the stack.
                program = (f"fn operation(x: u64, y: u64) -> u64 {{ x {op} y }} "
                           f"fn main() -> u64 {{ 1 + operation({lhs}, {rhs}) }}")
                self.assert_backends(program, (101, "", f"error: {reason}\n"))


if __name__ == "__main__":
    unittest.main(verbosity=2)
