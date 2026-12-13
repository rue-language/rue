"""Independent byte-plan fixtures and C ABI checks for the unchecked renderer."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

if __package__:
    from .word_x64 import MAX, arithmetic_sites, assembly
else:
    from word_x64 import MAX, arithmetic_sites, assembly


def literal(n):
    return b"\x01" + n.to_bytes(8, "little")


def load(slot):
    return b"\x02" + slot.to_bytes(8, "little")


halt, enter, leave = b"\x00", b"\x03", b"\x04"
add, sub, mul, div, rem = (bytes([x]) for x in range(16, 21))
lt = b"\x22"


class PlanStructure(unittest.TestCase):
    def test_invalid_ranges(self):
        for ranges in (None, [1], [[0]], [[0, 1, 2]], [[0, True]], [[-1, 2]], [[2, 1]],
                       [[0, MAX + 1]], [[0, 1]] * 65):
            with self.subTest(ranges=ranges), self.assertRaises(ValueError):
                assembly(literal(2) + halt, ranges)

    def test_reject_malformed_plans(self):
        x, y = literal(2), literal(3)
        too_deep = (x+y+lt)*129 + x+halt + (y+halt+halt)*129
        for plan in (None, b"", halt, b"\xff", x[:-1], x, x+halt+halt, x+y+halt, load(1)+halt,
                     enter+x+leave+halt, x+leave+halt, x+enter+x+halt, x+enter+leave+halt,
                     x+enter+y+add+leave+halt, x+add+halt, y+lt+x+halt+y+halt+halt, x+y+lt+x+halt,
                     x+y+lt+x+halt+y+x+halt+halt, x+y+lt+halt+y+halt+halt,
                     x+x+y+lt+x+add+halt+y+halt+add+halt, too_deep, bytes(4097)):
            with self.subTest(plan=repr(plan)[:80]), self.assertRaises(ValueError):
                assembly(plan, [[0, MAX]])

    def test_arithmetic_locations_include_both_arms(self):
        plan = load(0)+literal(5)+lt + load(0)+literal(1)+add+halt + load(0)+literal(1)+sub+halt + halt
        self.assertEqual(arithmetic_sites(plan, [[0, MAX]]),
                         [{"offset": 37, "op": "+"}, {"offset": 57, "op": "-"}])
        body = assembly(plan, [[0, MAX]]).split(".Lbody:")[1].split(".Lreturn:")[0]
        self.assertEqual([line for line in body.splitlines() if line.startswith("j")],
                         ["jae .Lno_18", "jmp .Lend_18"])


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class NativePlan(unittest.TestCase):
    def run_plan(self, plan, ranges, checks):
        harness = """
#include <assert.h>
#include <stddef.h>
#include <stdint.h>
extern int rue_checked(const uint64_t *, size_t, uint64_t *);
int main(void) {
    uint64_t out = 77;
""" + checks + "\n}\n"
        with tempfile.TemporaryDirectory() as tmp:
            main = Path(tmp) / "test.c"
            main.write_text(harness)
            binary = Path(tmp) / "test"
            subprocess.run(["cc", "-O2", main, "-x", "assembler", "-", "-o", binary],
                           input=assembly(plan, ranges), check=True, text=True, timeout=10)
            subprocess.run([binary], check=True, timeout=5)

    def test_preconditions_and_aliasing(self):
        self.run_plan(load(0)+load(1)+div+halt, [[MAX-2, MAX], [2, 3]], """
    uint64_t a[] = {UINT64_MAX-3, 2};
    assert(rue_checked(NULL, 2, &out) == 1);
    assert(rue_checked(a, 0, &out) == 1);
    assert(rue_checked(a, 3, &out) == 1);
    assert(rue_checked(a, 2, NULL) == 1);
    assert(rue_checked(a, 2, &out) == 1);
    a[0] = UINT64_MAX-2;
    for (int i = 0; i <= 4; ++i) {
        a[1] = i;
        if (i < 2 || i > 3) assert(rue_checked(a, 2, &out) == 1);
    }
    assert(out == 77);
    a[1] = 3;
    assert(!rue_checked(a, 2, &out) && out == (UINT64_MAX-2)/3);
    a[0] = UINT64_MAX;
    a[1] = 2;
    assert(!rue_checked(a, 2, a) && a[0] == UINT64_MAX/2);
""")

    def test_no_parameters_and_max_literal(self):
        self.run_plan(literal(MAX)+halt, [], """
    assert(!rue_checked(NULL, 0, &out) && out == UINT64_MAX);
    assert(rue_checked(NULL, 1, &out) == 1 && out == UINT64_MAX);
""")

    def test_nested_bindings_and_pending_operands(self):
        # 3 + (let x = a * 2; if x < b { let y = b - x; y % 5 } else { x / b })
        plan = (literal(3)+load(0)+literal(2)+mul+enter + load(0)+load(2)+lt
                + load(2)+load(0)+sub+enter+load(0)+literal(5)+rem+leave+halt
                + load(0)+load(2)+div+halt + leave+add+halt)
        sites = arithmetic_sites(plan, [[0, 10], [1, 10]])
        self.assertEqual([s["op"] for s in sites], ["*", "-", "%", "/", "+"])
        self.run_plan(plan, [[0, 10], [1, 10]], """
    for (uint64_t a = 0; a <= 10; ++a) for (uint64_t b = 1; b <= 10; ++b) {
        uint64_t args[] = {a, b}, x = 2*a;
        assert(!rue_checked(args, 2, &out));
        assert(out == 3 + (x < b ? (b-x)%5 : x/b));
    }
""")

    def test_unsigned_branches(self):
        for code, op in enumerate(("==", "!=", "<", "<=", ">", ">="), 32):
            plan = load(0)+load(1)+bytes([code])+literal(1)+halt+literal(0)+halt+halt
            with self.subTest(op=op):
                self.run_plan(plan, [[0, MAX]] * 2, f"""
    uint64_t edges[] = {{0, 1, INT64_MAX, UINT64_C(1)<<63, UINT64_MAX}};
    for (int i = 0; i < 5; ++i) for (int j = 0; j < 5; ++j) {{
        uint64_t args[] = {{edges[i], edges[j]}};
        assert(!rue_checked(args, 2, &out));
        assert(out == (args[0] {op} args[1]));
    }}
""")


if __name__ == "__main__":
    unittest.main()
