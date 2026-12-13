"""The scanner and declaration parser share three growing buffers."""
from pathlib import Path
import platform
import re
import shutil
import subprocess
import tempfile
import unittest

from native import sources
from oracle import Program
from ruex import HERE
from testing import compiler_for_tests


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class DeclarationIndex(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.work = Path(work.name)
        cls.compiler = compiler_for_tests(cls.work)
        cls.source = cls.work / "index.ruex"
        cls.source.write_bytes(sources())
        cls.binary = cls.work / "outline"
        cls.compiler.build(cls.source, cls.binary, "x64")

    def run_index(self, data, expected, status=0, binary=None):
        run = subprocess.run([binary or self.binary], input=data, capture_output=True, timeout=10)
        self.assertEqual((run.returncode, run.stdout, run.stderr), (status, expected, b""))

    def test_compiler_indexes_its_own_declarations(self):
        data = self.source.read_bytes()
        names = re.findall(rb"^(struct|enum|fn) ([A-Za-z_0-9]+)", data, re.M)
        expected = b"".join(kind + b" " + name + b"\n" for kind, name in names)
        self.run_index(data, expected)
        checked = self.compiler.interface(self.source)
        self.assertTrue(all(header["no_panic"] for header in checked.values()))
        self.assertEqual([name.decode() for kind, name in names if kind == b"fn"], list(checked))

    def test_examples_and_deep_delimiters(self):
        self.run_index((HERE / "samples/outdegree.ruex").read_bytes(),
                       b"struct Edge\nfn outdegree\nfn main\n")
        self.run_index(b'fn nested()->u64 {' + b'(' * 60_000 + b'0' + b')' * 60_000 + b'}',
                       b"fn nested\n")
        self.run_index(b'// braces {(}\nfn x!(borrow out:Console)->u64 {out.write!("]}");0}',
                       b"fn x\n")
        self.run_index(b'fn choose<T>(x:T)->T { x }', b"fn choose\n")
        self.run_index(b"", b"")

    def test_errors_have_byte_offsets_and_no_partial_outline(self):
        for data, diagnostic in (
            (b'fn a()->u64{0}\n#', b"invalid byte at offset 15\n"),
            (b'"\\z"', b"invalid escape at byte 2\n"),
            (b'  "open', b"unterminated string at byte 2\n"),
            (b')', b"unmatched delimiter at byte 0\n"),
            (b'fn a()->u64{0}\nx', b"invalid declaration at byte 15\n"),
            (b'fn a()->u64{([)]}', b"unmatched delimiter at byte 14\n"),
            (b'fn a()->u64{0', b"unmatched delimiter at byte 11\n"),
            (b'fn a(){}', b"invalid declaration at byte 0\n"),
            (b'struct 3 {}', b"invalid declaration at byte 7\n"),
        ):
            with self.subTest(data=data):
                self.run_index(data, diagnostic, 1)

    def test_host_and_oracle_agree(self):
        host = self.work / "host"
        self.compiler.build(self.source, host, "host")
        program = Program(self.source.read_text())
        for data in (b"fn f()->u64{1}", b"fn f()->u64{(}", b"struct X{x:u64}", b"@"):
            chunks = []
            status = program.run(input_bytes=data, write=chunks.append,
                                 emit=lambda n: chunks.append(f"{n}\n".encode()))
            for binary in (host, self.binary):
                self.run_index(data, b"".join(chunks), status, binary)
