"""Concrete generic calls and differential checks against both native backends."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

from oracle import EvaluationLimit, MAX, Program, SourceError
from testing import compiler_for_tests
from verify import compare


GENERIC = f"""
struct Pair {{ first: u64, second: u64 }}
struct Label {{ first: u64, second: u64 }}

fn main() -> u64 no_panic {{ combine(FLAG) }}
fn combine(flag: u64) -> u64 no_panic requires flag <= 3 {{
    let left = Pair {{ first: 2, second: 3 }};
    let right = Pair {{ first: 4, second: 5 }};
    let pair = reorder(flag, left, right);
    if pair.second == 5 {{ scalar(flag) }} else {{ tag(left) }}
}}

fn reorder<Element>(n: u64, left: Element, right: Element) -> Element no_panic {{
    if n == 0 {{ return left; }}
    let next = n - 1;
    reorder(next, right, left)
}}

fn scalar(n: u64) -> u64 no_panic requires n <= 3 {{
    reorder(n, 22, choose(n, 71, echo({MAX})))
}}

fn choose<T>(flag: u64, left: T, right: T) -> T no_panic {{
    let chosen = if flag == 0 {{ left }} else {{ right }};
    echo(chosen)
}}

fn echo<payload>(value: payload) -> payload no_panic {{ value }}
fn tag<Thing>(ignored: Thing) -> u64 no_panic ensures result == 41 {{ 41 }}
fn pair() -> Pair no_panic {{ Pair {{ first: 7, second: 9 }} }}
fn label() -> Label no_panic {{ Label {{ first: 7, second: 9 }} }}
"""

EFFECTS = f"""
struct Item {{ value: u64 }}
fn main!(borrow out: Console) -> u64 no_panic {{
    let number = report!(borrow out, 10, {MAX});
    let item = report!(borrow out, 20, Item {{ value: 30 }});
    out.print!(number);
    item.value
}}
fn report!<T>(borrow out: Console, tag: u64, item: T) -> T no_panic {{
    out.print!(tag);
    echo(item)
}}
fn echo<ItemType>(value: ItemType) -> ItemType no_panic {{ value }}
"""


class GenericInterpreter(unittest.TestCase):
    def test_inference_and_forwarding(self):
        program = Program(GENERIC.replace("FLAG", "1"))
        self.assertEqual([program.run("combine", i) for i in range(4)], [41, MAX, 41, MAX])
        self.assertEqual(program.run("scalar", 2), 22)
        pair = program.run("pair")
        self.assertEqual(program.run("choose", 1, pair, pair), pair)
        self.assertEqual(program.run("tag", pair), 41)
        self.assertEqual(program.run(), MAX)

    def test_nominal_mismatch_and_return_types(self):
        program = Program(GENERIC.replace("FLAG", "0"))
        pair = program.run("pair")
        label = program.run("label")
        self.assertEqual(pair.values, label.values)
        with self.assertRaisesRegex(SourceError, "both Pair and Label"):
            program.run("choose", 0, pair, label)
        with self.assertRaisesRegex(SourceError, "both u64 and Pair"):
            program.run("choose", 0, 1, pair)
        malformed = Program("struct R { x: u64 } fn bad<T>(x: T) -> T { 1 } "
                            "fn main() -> u64 { bad(R { x: 2 }).x }")
        with self.assertRaisesRegex(SourceError, "bad returned u64, expected R"):
            malformed.run()
        with self.assertRaisesRegex(SourceError, "must use Unused"):
            Program("fn bad<Unused>(value:u64) -> u64 { value }")

    def test_effects_and_recursion_limit(self):
        output = []
        self.assertEqual(Program(EFFECTS).run(emit=output.append), 30)
        self.assertEqual(output, [10, 20, MAX])
        with self.assertRaises(EvaluationLimit):
            Program("fn recur<T>(x:T) -> T { recur(x) }").run("recur", 1)


class GenericNative(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        work = tempfile.TemporaryDirectory(prefix="ruex-generic-oracle-")
        cls.addClassCleanup(work.cleanup)
        cls.compiler = compiler_for_tests(work.name)
        cls.source = Path(work.name) / "generic.ruex"
        cls.binary = Path(work.name) / "generic"
        cls.backends = ["host"]
        if platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc"):
            cls.backends.append("x64")

    def compare_native(self, source):
        output = []
        output.append(Program(source).run(emit=output.append))
        expected = "".join(f"{value}\n" for value in output)
        self.source.write_text(source, encoding="utf-8")
        for backend in self.backends:
            with self.subTest(backend=backend):
                self.compiler.build(self.source, self.binary, backend=backend)
                run = subprocess.run([self.binary], capture_output=True, text=True, timeout=5)
                self.assertEqual((run.returncode, run.stdout), (0, expected), run.stderr)

    def test_shared_machine_code_preserves_order_and_layout(self):
        self.compare_native("""
struct Code { v:u64 <= 9 }
struct Index { index:u64 < 100 }
struct Pair { x:u64, y:u64 }
struct Row { left:u64 <= 30, right:u64 }
fn relay<T>(n:u64,x:T,y:T)->T no_panic {
    if n == 0 { x } else { step(n - 1, y, x) }
}
fn step<U>(n:u64,x:U,y:U)->U no_panic { relay(n,x,y) }
fn main!(borrow log:Console)->u64 no_panic {
    log.print!(relay(3, Code {v:2}, Code {v:8}).v);
    log.print!(relay(4, Index {index:6}, Index {index:7}).index);
    log.print!(relay(5, Pair {x:1,y:2}, Pair {x:3,y:4}).y);
    log.print!(relay(6, Row {left:5,right:6}, Row {left:7,right:8}).left);
    relay(1, 99, 42)
}
""")

    def test_recursive_generic_calls(self):
        for flag in range(4):
            with self.subTest(flag=flag):
                self.compare_native(GENERIC.replace("FLAG", str(flag)))

    def test_generic_console_calls(self):
        self.compare_native(EFFECTS)

    def test_verify_scalar_wrappers_around_generics(self):
        if "x64" not in self.backends:
            self.skipTest("requires x86-64 Linux and cc")
        self.source.write_text(GENERIC.replace("FLAG", "0"), encoding="utf-8")
        reference = self.source.with_name("spec.ruex")
        reference.write_text(f"fn combine(flag: u64) -> u64 no_panic requires flag <= 3 {{ "
                             f"if flag % 2 == 0 {{ 41 }} else {{ {MAX} }} }}", encoding="utf-8")
        report = compare(self.compiler, self.source, reference, "combine", oracle=True)
        self.assertEqual((report["status"], report["cases"], report["oracle"]), ("equal", 4, True))


if __name__ == "__main__":
    unittest.main(verbosity=2)
