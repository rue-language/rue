"""Specialization, ABI and interface tests independent of generated symbol names."""
import json
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

from bench import generic_workload
from ruex import review
from testing import compiler_for_tests


class Specialization(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory()
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "program.ruex"

    def inventory(self, source):
        self.source.write_text(source, encoding="utf-8")
        output = self.compiler.request("instances", self.source)
        self.assertEqual(output, self.compiler.request("instances", self.source))
        return [json.loads(line) for line in output.splitlines()]

    def test_distinct_types_and_repeated_calls(self):
        for count in (1, 8, 64):
            rows = self.inventory(generic_workload(count))
            self.assertEqual(len(rows), 65 + count)
            helpers = [row for row in rows if row["function"] == "select"]
            self.assertEqual([row["type_argument"] for row in helpers],
                             [f"R{i:02d}" for i in range(count)])
            self.assertEqual({(r["argument_words"], r["result_words"]) for r in helpers}, {(5, 2)})
            asm = self.compiler.request("asm", self.source)
            host = self.compiler.request("emit", self.source)
            self.assertEqual(len({r["native_body"] for r in helpers}), 1)
            self.assertEqual(len(re.findall(r"^\.Lfn_\d+:$", asm, re.M)), 66)
            self.assertEqual(len(re.findall(r"^fn _rue_fn_\d+\(", host, re.M)), len(rows))

    def test_mutual_recursion_and_transitive_substitution(self):
        rows = self.inventory("""
            struct Pair { a:u64, b:u64 }
            fn left<T>(x:T, i:u64)->T no_panic {
                if i == 0 { x } else { right(i - 1, x) }
            }
            fn right<U>(n:u64, y:U)->U no_panic { left(y,n) }
            fn unused<T>(x:T)->T { x }
            fn main()->u64 no_panic {
                let pair = left(Pair { a:42, b:8 }, 3);
                right(3, pair.a)
            }
        """)
        self.assertEqual([(r["function"], r["type_argument"]) for r in rows],
                         [("main", None), ("left", "Pair"), ("right", "u64"),
                          ("right", "Pair"), ("left", "u64")])
        self.assertEqual([(r["argument_words"], r["result_words"]) for r in rows],
                         [(0, 1), (3, 2), (2, 1), (3, 2), (2, 1)])

    def test_single_field_record_and_scalar_have_different_abis(self):
        rows = self.inventory("""
            struct A { n:u64 }
            struct B { other:u64 <= 7 }
            fn id<T>(x:T)->T no_panic { x }
            fn main()->u64 { id(A { n:10 }).n + id(B { other:2 }).other + id(30) }
        """)
        bodies = {r["type_argument"]:r["native_body"] for r in rows if r["function"] == "id"}
        self.assertEqual(bodies["A"], bodies["B"])
        self.assertNotEqual(bodies["A"], bodies["u64"])

    def test_generic_parameter_names_are_local(self):
        def interface(source):
            self.source.write_text(source, encoding="utf-8")
            return self.compiler.interface(self.source)

        generic = "fn f<T>(x:T)->T no_panic { x }"
        before = interface(generic)
        self.assertEqual(before, interface(generic.replace("T", "Item")))
        self.assertEqual(before["f"]["types"]["result"], {"parameter": 0})
        concrete = interface("fn f(x:u64)->u64 no_panic { x }")
        self.assertTrue(list(review(before, concrete)))

    def test_expansion_budget(self):
        # A small source can fan out into one copy per (helper, type) pair.
        records = "".join(f"struct R{i} {{ v:u64 }}\n" for i in range(65))
        helpers = "".join(f"fn h{i}<T>(x:T)->T {{ h{i+1}(x) }}\n" for i in range(63))
        helpers += "fn h63<T>(x:T)->T { x }\n"
        calls = "".join(f"fn c{i}(x:R{i})->R{i} {{ h0(x) }}\n" for i in range(65))
        self.source.write_text(records + helpers + calls, encoding="utf-8")
        self.compiler.request("check", self.source)
        run = subprocess.run([self.compiler.frontend, "instances", self.source],
                             text=True, capture_output=True, timeout=10)
        self.assertEqual(run.returncode, 1)
        self.assertIn("specialization budget", run.stdout)


if __name__ == "__main__":
    unittest.main(verbosity=2)
