"""Byte streams and ordered Console output across the oracle and native backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile
import unittest

from oracle import MAX_INPUT, Program, SourceError, Trap
from testing import compiler_for_tests
from ruex import HERE


ORACLE = Path(__file__).with_name("oracle.py")
BINARY = b"\x00\xff\x80\r\n"

ECHO = """
fn main!(borrow out: Console, borrow source: [u64]) -> u64 {
    source.count_where(|byte| echo!(borrow out, byte) == byte)
}
fn echo!(borrow out: Console, value: u64) -> u64 {
    out.write!(value);
    value
}
"""

MIXED = r"""
fn main!(borrow out: Console, borrow source: [u64]) -> u64 {
    out.write!("// \"\\\n\r\t");
    out.print!(source.len());
    let zeros = source.count_where(|byte| surround!(borrow out, byte) == 0);
    out.write!("done");
    zeros
}
fn surround!(borrow out: Console, value: u64) -> u64 {
    let framing: [u64] = [60, 62];
    out.write!(framing[0]);
    out.write!(value);
    out.write!(framing[1]);
    value
}
"""

BAD_BYTE = """
fn main!(borrow out: Console, borrow source: [u64]) -> u64 {
    out.print!(2);
    out.write!("before ");
    fail!(borrow out, source.len() + 256)
}
fn fail!(borrow out: Console, value: u64) -> u64 {
    out.write!(value);
    out.write!("unreachable");
    0
}
"""

ORDINARY = r"""
fn main!(borrow out: Console) -> u64 no_panic {
    out.write!("hello\n");
    out.write!(0);
    out.write!(255);
    out.print!(42);
    9
}
"""

STATUS = """
fn main(borrow source: [u64]) -> u64 no_panic {
    if source.len() == 0 { 255 } else { source.len() }
}
"""


class StreamInterpreter(unittest.TestCase):
    def test_callbacks_preserve_output_order(self):
        events = []
        program = Program(MIXED)
        self.assertTrue(program.is_stream)
        self.assertEqual(program.run(input_bytes=b"\x00\xff", emit=events.append, write=events.append), 1)
        self.assertEqual(events, [b'// "\\\n\r\t', 2, b"<", b"\x00", b">", b"<", b"\xff", b">", b"done"])
        self.assertEqual(Program(ECHO).run(), 0)

    def test_bad_bytes_and_literals(self):
        output = []
        with self.assertRaisesRegex(Trap, "overflow.*byte 256"):
            Program(BAD_BYTE).run(write=output.append)
        self.assertEqual(output, [b"before "])
        for literal in (r'"\x00"', r'"\0"', '"é"', '"a\tb"', '"a\nb"'):
            with self.subTest(literal=literal), self.assertRaises(SourceError):
                Program(f"fn main!(borrow out:Console)->u64 {{ out.write!({literal}); 0 }}")

    def test_oracle_cli(self):
        with tempfile.TemporaryDirectory(prefix="ruex-stream-oracle-cli-") as work:
            source = Path(work) / "input.ruex"
            for program, data, status, expected in (
                (ECHO, BINARY, 5, BINARY),
                (ECHO, b"", 0, b""),
                (ORDINARY, BINARY, 0, b"hello\n\x00\xff42\n9\n"),
                (STATUS, b"", 255, b""),
                (STATUS, b"x" * 256, 1, b""),
                (BAD_BYTE, b"", 101, b"2\nbefore "),
                ("// Comment continues after CR\r ^\nfn main() -> u64 { 7 }", b"", 0, b"7\n"),
            ):
                with self.subTest(data=data, status=status, expected=expected):
                    source.write_bytes(program.encode("utf-8"))
                    run = subprocess.run([sys.executable, ORACLE, source], input=data,
                                         capture_output=True, timeout=5)
                    self.assertEqual((run.returncode, run.stdout), (status, expected), run.stderr)

    def test_oracle_input_limit(self):
        with tempfile.TemporaryDirectory(prefix="ruex-stream-oracle-limit-") as work:
            source = Path(work) / "input.ruex"
            source.write_text("fn main(borrow xs: [u64]) -> u64 { if xs.len() > 0 { 3 } else { 0 } }",
                              encoding="utf-8")
            for size, status in ((MAX_INPUT, 3), (MAX_INPUT + 1, 1)):
                with self.subTest(size=size):
                    run = subprocess.run([sys.executable, ORACLE, source], input=bytes(size),
                                         capture_output=True, timeout=5)
                    self.assertEqual((run.returncode, run.stdout), (status, b""), run.stderr)
                    if status == 1:
                        self.assertIn(b"16 MiB", run.stderr)


class StreamNative(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory(prefix="ruex-stream-native-")
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "stream.ruex"
        cls.binary = Path(work.name) / "stream"
        cls.backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            cls.backends.append("x64")

    def compare_native(self, source, cases):
        self.source.write_text(source, encoding="utf-8")
        oracle_runs = [subprocess.run([sys.executable, ORACLE, self.source], input=data,
                                      capture_output=True, timeout=5) for data in cases]
        for backend in self.backends:
            with self.subTest(backend=backend):
                self.compiler.build(self.source, self.binary, backend=backend)
                for data, expected in zip(cases, oracle_runs):
                    run = subprocess.run([self.binary], input=data, capture_output=True, timeout=5)
                    self.assertEqual((run.returncode, run.stdout), (expected.returncode, expected.stdout),
                                     (data, run.stderr, expected.stderr))

    def test_unescape_filter(self):
        source = HERE / "samples/unescape.ruex"
        cases = {
            b"": (0, b""),
            b"a+b%20%0A%fF%00": (0, b"a+b \n\xff\x00"),
            b"%2520": (0, b"%20"),
            b"abc%": (2, b"abc"),
            b"%20%0": (2, b" "),
            b"a%xy": (2, b"a"),
        }
        for backend in self.backends:
            self.compiler.build(source, self.binary, backend=backend)
            for data, expected in cases.items():
                with self.subTest(backend=backend, data=data):
                    run = subprocess.run([self.binary], input=data, capture_output=True, timeout=5)
                    self.assertEqual((run.returncode, run.stdout), expected, run.stderr)
            if backend == "x64":
                # Each pair is a valid escape, exercising tail calls and all 256 outputs.
                alphabet = bytes(range(256))
                encoded = b"".join(b"%%%02X" % byte for byte in alphabet)
                self.assertEqual(subprocess.check_output([self.binary], input=encoded * 1024, timeout=5),
                                 alphabet * 1024)

    def test_native_binary_and_empty_streams(self):
        self.compare_native(ECHO, [BINARY, b"", bytes(range(256))])

    def test_native_nested_effects_and_ordinary_display(self):
        self.compare_native(MIXED, [BINARY, b""])
        self.compare_native(ORDINARY, [BINARY])

    def test_native_trap_and_return_status(self):
        self.compare_native(BAD_BYTE, [b"", b"input"])
        self.compare_native(STATUS, [b"", b"x" * 7, b"x" * 255, b"x" * 256])


if __name__ == "__main__":
    unittest.main(verbosity=2)
