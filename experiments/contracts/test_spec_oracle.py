"""Executable specifications as independent programs with UTF-8 byte spans."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from oracle import MAX, Program, SourceError, split_specs


SCALAR = "fn f(n:u64)->u64 no_panic requires n<=50 { n }"
STREAM = "fn main!(borrow out:Console, borrow input:[u64])->u64 no_panic"
MODEL = "spec f { " + SCALAR + " }"


class SpecInterpreter(unittest.TestCase):
    def test_no_specs_and_contextual_name(self):
        for source in [
            SCALAR,
            "// spec f { 雪\r\n" + SCALAR,
            'fn main!(borrow out:Console)->u64 { out.write!("} spec main {"); 7 }',
            "fn spec()->u64 { 3 } fn main()->u64 { let spec = spec(); spec }",
        ]:
            with self.subTest(source=source):
                self.assertEqual(split_specs(source), (len(source.encode()), []))
        source = "fn spec()->u64 { 3 } spec spec { fn spec()->u64 { 6 } }"
        self.assertEqual(Program(source).run("spec"), 3)
        self.assertEqual(split_specs(source)[1][0]["function"], "spec")

    def test_exact_spans_and_separate_programs(self):
        code = ("// 🐾 'spec' here is a comment\r\n"
                "struct Box { value:u64 }\r"
                "fn f(n:u64)->u64 no_panic requires n<=50 { Box { value:n }.value }\n"
                + STREAM + ' { out.write!("spec f {"); 0 }\n'
                "// spec g { fn fake() \r still a comment }\r\n")
        h1 = "spec f // { 🌱\r\n{"
        b1 = ("\r\n// } spec f { \r\nstruct Box { other:u64 }\n"
              "fn f(n:u64)->u64 no_panic requires n<=50 { helper(n) }\n"
              "fn helper(n:u64)->u64 no_panic { Box { other:n }.other }\r\n ")
        between = "}\r\n// á\r\n"
        h2 = "spec main over [0, 10, 13, // ] ⚑\n 65, 255,] through 5 {"
        b2 = ("\t" + STREAM + r''' {
            out.write!("\"} // { spec f {\\");
            if input.len() == 0 { helper() } else { 1 }
        }
        fn helper()->u64 no_panic { 2 }
        // closing } in a comment
        ''')
        source = code + h1 + b1 + between + h2 + b2 + "}// trailing }"
        start1 = len((code + h1).encode())
        start2 = len((code + h1 + b1 + between + h2).encode())
        end, specs = split_specs(source)
        self.assertEqual(end, len(code.encode()))
        self.assertEqual(specs, [
            {"function": "f", "start": start1, "end": start1 + len(b1.encode())},
            {"function": "main", "start": start2, "end": start2 + len(b2.encode()),
             "alphabet": [0, 10, 13, 65, 255], "max_length": 5},
        ])
        production = Program(source)
        self.assertEqual(production.run("f", 42), 42)
        self.assertEqual(production.run(input_bytes=b""), 0)
        self.assertNotIn("helper", production.functions)
        for body, spec in zip((b1, b2), specs):
            block = source.encode()[spec["start"]:spec["end"]].decode()
            self.assertEqual(block, body)
            reference = Program(block)
            if spec["function"] == "f":
                self.assertEqual(reference.run("f", 37), 37)
            else:
                self.assertEqual(reference.run(input_bytes=b""), 2)

    def test_cli_runs_only_production(self):
        code = "fn main()->u64 { 7 } spec main { fn main()->u64 { 8 } }"
        with tempfile.TemporaryDirectory() as work:
            source = Path(work) / "program.ruex"
            source.write_bytes(code.encode())
            run = subprocess.run([sys.executable, Path(__file__).with_name("oracle.py"), source],
                                 capture_output=True, timeout=5)
        self.assertEqual((run.returncode, run.stdout, run.stderr), (0, b"7\n", b""))

    def test_invalid_structure_and_isolation(self):
        for source in [
            MODEL, MODEL + SCALAR, SCALAR + MODEL + SCALAR, SCALAR + MODEL + MODEL,
            SCALAR + "spec missing { fn missing()->u64 { 1 } }",
            SCALAR + "spec f { fn missing()->u64 { 1 } }",
            SCALAR + "spec f {}", SCALAR + MODEL[:-1], SCALAR + MODEL + "}",
            SCALAR + "spec f { " + SCALAR + MODEL + " }",
            SCALAR + "spec f { fn f()->u64 { 1 + } }",
            SCALAR + "spec f { fn f()->u64 { 1 } // }\r}",
            SCALAR + "fn helper()->u64 {1} spec f { fn f()->u64 {helper()} }",
            "struct X { k:u64 }" + SCALAR + "spec f { fn f(x:X)->u64 { x.k } }",
            SCALAR + "fn g()->u64 {0} spec f { fn f()->u64 {1} fn h()->u64 {1} }"
                     "spec g { fn g()->u64 {h()} }",
        ]:
            with self.subTest(source=source), self.assertRaises(SourceError):
                split_specs(source)
            with self.subTest(source=source), self.assertRaises(SourceError):
                Program(source)

    def test_alphabet_and_length(self):
        main = STREAM + " { 0 }"
        for domain in [
            "over [] through 1", "over [256] through 1", "over [0,00] through 1",
            "over [-1] through 2", "over [0xff] through 3", "over [0 1] through 2",
            "over [1,,] through 1", "over [1]", "through 2", "over [1] through -1",
            "over [1] through 0x10", f"over [1] through {MAX + 1}",
        ]:
            with self.subTest(domain=domain), self.assertRaises(SourceError):
                split_specs(main + " spec main " + domain + " {" + main + "}")
        for length in (0, MAX):
            source = main + f" spec main over [255,0] through {length} " + "{" + main + "}"
            spec = split_specs(source)[1][0]
            self.assertEqual((spec["alphabet"], spec["max_length"]), ([255, 0], length))

    def test_spec_limit(self):
        def source(count):
            functions = [f"fn f{i}()->u64 {{ {i} }}" for i in range(count)]
            return "".join(functions) + "".join(f"spec f{i} {{{fn}}}" for i, fn in enumerate(functions))

        self.assertEqual(len(split_specs(source(8))[1]), 8)
        with self.assertRaisesRegex(SourceError, "at most 8"):
            split_specs(source(9))


if __name__ == "__main__":
    unittest.main(verbosity=2)
