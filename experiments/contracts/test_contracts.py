"""Run with python3 experiments/contracts/test_contracts.py from the repo."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from testing import compiler_for_tests
from ruex import HERE, review


MAX = (1 << 64) - 1
SAMPLES = HERE / "samples"


class Contracts(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.temp = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.temp.cleanup)
        cls.compiler = compiler_for_tests(cls.temp.name)
        cls.source = Path(cls.temp.name) / "test.ruex"

    def request(self, program, expected=0, mode="check"):
        self.source.write_text(program, encoding="utf-8")
        run = subprocess.run([self.compiler.frontend, mode, self.source],
                             capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, expected, (program, run.stdout, run.stderr))
        return run.stdout

    def reject(self, program, why):
        self.assertIn(why, self.request(program, 1, "emit"))

    def native(self, program):
        self.source.write_text(program, encoding="utf-8")
        binary = self.source.with_suffix(".out")
        self.compiler.build(self.source, binary)
        run = subprocess.run([binary], capture_output=True, text=True, timeout=5)
        self.assertEqual(run.returncode, 0, run.stderr)
        return int(run.stdout)

    def test_native(self):
        self.assertEqual(self.native((SAMPLES / "ratio.ruex").read_text()), 42)
        self.assertEqual(self.native("fn main() -> u64 no_panic { 100 - 20 / 2 * 3 - 4 % 3 }"), 69)
        self.assertEqual(self.native(f"fn main() -> u64 no_panic {{ {MAX} }}"), MAX)

    def test_branch_refinement(self):
        for cond, yes, no in [
                ("x == 0", "0", "42 / x"), ("x != 0", "42 % x", "0"),
                ("x >= 1", "x - 1", "0"), ("x < 1", "0", "x - 1"),
                (f"x < {MAX}", "x + 1", "0"), ("x <= 3", "x * 3", "x - 2"),
                ("x > 0", "1 / x", "0"), ("x < 0", "x / 0", "0"),
                (f"x > {MAX}", "x + 1", "x")]:
            self.request(f"fn f(x:u64)->u64 no_panic {{ if {cond} {{ {yes} }} else {{ {no} }} }}")
        self.reject("fn f(x:u64)->u64 no_panic { if x == 0 { return 1; } 1 / (x - 1) }",
                    "divisor may be zero")
        self.reject("fn f(x:u64)->u64 no_panic { (if x == 0 { 0 } else { 1 / x }) + (1 / x) }",
                    "divisor may be zero")

    def test_scoped_bindings(self):
        self.assertEqual(self.native((SAMPLES / "distance.ruex").read_text()), 42)
        self.assertEqual(self.native(f"fn main()->u64 no_panic {{ if {MAX} > 5 {{ 9 }} else {{ 0 }} }}"), 9)
        self.reject("fn f(x:u64)->u64 { let x = x; x }", "duplicate local")
        self.reject("fn f()->u64 { let x = x; x }", "unknown parameter or local")
        self.reject("fn f(x:u64)->u64 { if x == 1 { let y = x; y } else { y } }",
                    "unknown parameter or local")
        self.reject("fn f(x:u64)->u64 no_panic { let unused = 1 / x; 1 }", "divisor")
        self.reject("fn f(x:u64)->u64 no_panic { if 1 / x > 0 { 1 } else { 2 } }", "divisor")
        self.reject("fn f(x:u64)->u64 { if x { 0 } else { 1 } }", "comparison")

    def test_relational_guards(self):
        head = "fn f(a:u64,b:u64)->u64 no_panic "
        for guard in [f"a <= {MAX} - b", f"{MAX} - b >= a", f"b < {MAX} - a"]:
            self.request(head + f"{{ if {guard} {{ b + a }} else {{ 0 }} }}")
            self.reject(head + f"{{ if {guard} {{ 0 }} else {{ a + b }} }}", "overflow")
        self.request(head + f"{{ if a > {MAX} - b {{ return {MAX}; }} a + b }}")
        self.request(head + "ensures result == 0 { a - a }")
        delta = head + "requires a <= 100 requires b >= 10 ensures result <= 90 " + (
            "{ if b <= a { a - b } else { 0 } }")
        self.request(delta)
        self.reject(delta.replace("90", "89"), "cannot establish ensures")
        addition = head + "requires a >= 10 requires b >= 3 ensures result >= 13 " + (
            f"{{ if b <= {MAX} - a {{ a + b }} else {{ 20 }} }}")
        self.request(addition)
        self.reject(addition.replace("13 ", "14 "), "cannot establish ensures")
        self.request(head + "ensures result == 1 { if b == 0 { 1 } else { b / b + b % b } }")
        self.request(head + "{ if a == b { b - a } else { 0 } }")
        self.request(head + "{ if a <= b { if b > 5 { b - a } else { 0 } } else { a - b } }")
        self.reject(head + "{ if a >= b { a - b } else { a - b } }", "underflow")
        self.reject(head + "{ if a != b { b - a } else { 0 } }", "underflow")
        self.reject(head + "{ (if a < b { b - a } else { 1 }) / (a - b) }", "underflow")
        self.reject(head + "{ if a <= b { a + b } else { 0 } }", "overflow")
        self.reject(head + "{ a / a }", "divisor")

    def test_product_guard(self):
        head = "fn f(a:u64,b:u64,c:u64)->u64 no_panic "
        zero = "{ if b == 0 { return 0; } "
        for guard in [f"a <= {MAX} / b", f"{MAX} / b >= a", f"a < {MAX} / b", f"a == {MAX} / b"]:
            self.request(head + zero + f"if {guard} {{ b * a }} else {{ 0 }} }}")
            self.reject(head + zero + f"if {guard} {{ 0 }} else {{ a * b }} }}", "overflow")
        self.request(head + zero + f"if b > {MAX} / b {{ return 0; }} b * b }}")
        checked = head + zero + f"if a > {MAX} / b {{ return 0; }} a * b }}"
        self.request(checked)
        self.reject(checked.replace("a * b", "a * c"), "overflow")
        self.reject(checked.replace("a * b", "a + b"), "overflow")
        self.reject(checked.replace(" / b", " - b"), "overflow")
        self.reject(checked.replace("if b == 0 { return 0; }", ""), "divisor")
        # Guarded multiplication proves safety. Taking the sum's lower
        # bound here would accept a false postcondition when a is zero.
        self.reject(head + "requires b >= 1 ensures result >= 1 " +
                    f"{{ if a > {MAX} / b {{ return 1; }} a * b }}", "cannot establish ensures")
        self.reject("fn f!(inout xs:Buffer<u64>, a:u64)->u64 no_panic { "
                    f"if a == 0 {{ return 0; }} if xs.len() > {MAX} / a {{ return 0; }} "
                    "xs.push!(0); xs.len() * a }", "overflow")

    def test_immutable_recalculation(self):
        source = (HERE / "evals" / "line_total.ruex").read_text()
        self.request(source.replace("247500", "210375"))
        self.reject(source.replace("247500", "210374"), "cannot establish ensures")
        head = ("fn f(x:u64)->u64 no_panic requires x <= 100 ensures result <= 12 "
                "{ let a = x * 2; let b = a + 2; ")
        self.request(head + "if x <= 5 { b } else { 0 } }")
        self.reject(head + "if x <= 5 { b } else { a } }", "cannot establish ensures")
        self.reject(head + "let y = if x <= 5 { b } else { 0 }; b }", "cannot establish ensures")
        self.request(head + "if b <= 12 { if x <= 10 { b } else { 0 } } else { 0 } }")

    def test_arithmetic_oracle(self):
        # Independent enumeration with unbounded Python integers, including
        # endpoint and overflow cases that cannot be evaluated in u64.
        spans = [(0, 0), (0, 2), (1, 3), (4, 7), (MAX // 2, MAX // 2 + 2),
                 (MAX - 2, MAX), (MAX, MAX)]
        for a, b in spans:
            for c, d in spans:
                for op, operation in [("+", int.__add__), ("-", int.__sub__),
                                      ("*", int.__mul__), ("/", int.__floordiv__),
                                      ("%", int.__mod__)]:
                    code = (f"fn f(x:u64,y:u64)->u64 no_panic "
                            f"requires x >= {a} requires x <= {b} "
                            f"requires y >= {c} requires y <= {d} ")
                    try:
                        values = [operation(x, y) for x in range(a, b+1) for y in range(c, d+1)]
                        safe = min(values) >= 0 and max(values) <= MAX
                    except ZeroDivisionError:
                        safe = False
                    if safe and op != "%":
                        code += f"ensures result >= {min(values)} ensures result <= {max(values)} "
                    body = f"{{ x {op} y }}"
                    if safe:
                        self.request(code + body)
                    else:
                        self.reject(code + body, "no_panic:")

    def test_interface_obligations(self):
        require = "fn half(x:u64)->u64 no_panic requires x >= 2 ensures result >= 1 { x / 2 }"
        self.request("fn g()->u64 no_panic ensures result > 0 { half(3) } " + require)
        self.reject(require + " fn g()->u64 { half(1) }", "requires for half.x")
        self.reject("fn g(x:u64)->u64 no_panic { f(x) } fn f(x:u64)->u64 { x }",
                    "missing guarantee on call to f")
        self.reject("fn f(x:u64)->u64 ensures result <= 2 { x }", "cannot establish ensures")
        self.reject("fn f(x:u64)->u64 requires x < 0 { x }", "empty contract")
        self.reject("fn f(x:u64)->u64 requires x != 5 { x }", "contract !=")
        self.reject("fn f(x:u64)->u64 no_panic { x + 1 } fn main()->u64 { 0 }", "overflow")
        self.reject("fn f(x:u64)->u64 no_panic { x - 1 }", "underflow")
        self.assertTrue(self.request((SAMPLES / "rejected.ruex").read_text(), 1).startswith("2:7:"))

    def test_unsigned_literal_and_syntax_errors(self):
        for code, why in [
                ("", "at least one"), ("fn f()->u64 { 1 } fn f()->u64 { 2 }", "duplicate function"),
                ("fn f(x:u64,x:u64)->u64 { x }", "duplicate parameter"),
                ("fn main()->u64 { main(1) }", "wrong number"),
                ("fn main(x:u64)->u64 { x }", "takes no arguments"),
                ("fn f()->u64 { 42 }", "expected fn main"),
                ("fn f(x:u64)->u64 { if x < 0 { missing() } else { x } }", "unknown function"),
                ("fn f()->u64 { x }", "unknown parameter"),
                ("fn f()->u64 {", "expected u64 expression"),
                ("fn f()->u64 { 1 } garbage", "expected 'fn'"),
                ("fn f(x:u64)->u64 { 3 + if x == 0 { return 1; } x }", "tail position"),
                ("fn f()->u64 { 0xff }", "decimal digits"),
                (f"fn f()->u64 {{ {MAX+1} }}", "exceeds u64"),
                ("fn f()->u64 {" + "(" * 80 + "0" + ")" * 80 + "}", "nesting limit")]:
            self.reject(code, why)

    def test_export_rejects_authority(self):
        self.source.write_text("fn f(borrow log: Console)->u64 no_panic { 0 }", encoding="utf-8")
        result = subprocess.run([self.compiler.frontend, "export", self.source, "f"],
                                capture_output=True, text=True, timeout=5)
        self.assertEqual(result.returncode, 1)
        self.assertIn("cannot export", result.stdout)

    def test_contract_review(self):
        ratio = self.compiler.interface(SAMPLES / "ratio.ruex")
        changed = self.compiler.interface(SAMPLES / "weakened.ruex")
        self.assertEqual(list(review(ratio, changed)),
                         ["main: dropped no_panic", "main: weaker result guarantee"])
        self.assertEqual(list(review(changed, ratio)), [])
        self.assertEqual(ratio["divide"]["requires"], [[0, MAX], [1, MAX]])
        narrower = dict(ratio["divide"], requires=[[0, 5], [1, MAX]])
        self.assertEqual(list(review(ratio, dict(ratio, divide=narrower))),
                         ["divide: argument 1 rejects previously allowed values"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
