"""Small, compiler-independent tests for the CSV command and its reference set."""
import unittest

from evidence import commitment, fingerprint
from oracle import Program
from .evaluate import SOURCE, examples, success


def observe(program, data):
    output = bytearray()
    code = program.run(input_bytes=data, write=output.extend,
                       emit=lambda n: output.extend(f"{n}\n".encode("ascii")))
    return code, bytes(output)


class CsvJson(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.source = SOURCE.read_bytes()
        cls.program = Program(cls.source.decode("utf-8"))

    def test_examples(self):
        for data, code, expected in examples():
            with self.subTest(data=data):
                self.assertEqual(observe(self.program, data), (code, expected))

    def test_escaped_size_is_exact(self):
        # Shrink just the budget passed to validate so we can exercise
        # both sides of the limit inside the interpreter's step budget.
        data, _, expected = success(b'a,"b""c"\n1,2\n"\\","\x00\t"')
        production = self.source[:self.program.production_end].decode("utf-8")
        marker = "rows, rows, 0, 67108864)"
        self.assertEqual(production.count(marker), 1)

        def limited(n):
            return Program(production.replace(marker, f"rows, rows, 0, {n})"))

        self.assertEqual(observe(limited(len(expected)), data), (0, expected))
        code, output = observe(limited(len(expected) - 1), data)
        self.assertEqual(code, 6)
        self.assertEqual(output, f"output exceeds 64 MiB at byte {data.rindex(b',') + 1}\n".encode())

    def test_reviewed_specifications(self):
        specs = {block["function"]: commitment(self.source, block) for block in self.program.specs}
        self.assertEqual(fingerprint(specs),
                         "d95bac9a4980a242fbb12d98278e874f2b472cd0422d0a2009ebf8969b8ca4ad")
