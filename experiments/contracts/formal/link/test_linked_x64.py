"""Structural and executable tests for the private stack calling convention."""
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile
import unittest

if __package__:
    from . import linked_x64 as link
else:
    import linked_x64 as link

MAX = link.word_x64.MAX
WORD = [0, MAX]
halt, enter, leave = b"\x00", b"\x03", b"\x04"
add, mul, div, eq = b"\x10", b"\x12", b"\x13", b"\x20"


def literal(value):
    return b"\x01" + value.to_bytes(8, "little")


def load(slot):
    return b"\x02" + slot.to_bytes(8, "little")


def call(target, arity):
    return b"\x05" + target.to_bytes(8, "little") + arity.to_bytes(8, "little")


def unit(key, args, body):
    return {"id": key, "function": f"f_{key}", "requires": args, "ensures": WORD, "plan": body + halt}


class Linking(unittest.TestCase):
    def test_sites_and_cross_format_rejection(self):
        leaf = unit(42, [WORD, [1, MAX]], load(0) + load(1) + div)
        root = unit(3, [WORD], load(0) + literal(5) + call(42, 2))
        self.assertEqual(link.sites([leaf, root], 3), {
            42: [{"op": "/", "offset": 18}],
            3: [{"op": "call", "offset": 18, "target": 42, "arity": 2}],
        })
        with self.assertRaises(ValueError):
            link.word_x64.assembly(root["plan"], root["requires"])

    def test_reject_unlinked_or_inconsistent_input(self):
        leaf = unit(7, [], literal(1))
        root = unit(0, [], call(7, 0))
        for units in ([], [root], [leaf], [root, leaf], [leaf, root, root],
                      [leaf, dict(root, function="f_7")], [leaf, unit(0, [], literal(2))],
                      [leaf, unit(0, [], call(0, 0))], [dict(leaf, plan=call(0, 0)+halt), root],
                      [dict(leaf, ensures=[2, 1]), root], [leaf, dict(root, id=False)],
                      [leaf, unit(0, [], call(7, 0)[:-2])], [leaf, unit(0, [], literal(1)+call(7, 1))]):
            with self.subTest(units=units), self.assertRaises(ValueError):
                link.assembly(units, 0)

    def test_argument_underflow_cannot_steal_slots_or_operands(self):
        leaf = unit(1, [WORD], load(0))
        x = literal(1)
        for body in (call(1, 1), x+enter+call(1, 1)+leave,
                     x+x+x+eq+call(1, 1)+halt+x+halt+add):
            with self.subTest(body=body), self.assertRaises(ValueError):
                link.assembly([leaf, unit(0, [], body)], 0)

    def test_limit_shared_expansion(self):
        units = [unit(0, [], literal(0))]
        for i in range(1, 21):
            twice = call(i-1, 0) * 2 + add
            units.append(unit(i, [], twice))
        with self.assertRaisesRegex(ValueError, "operation budget"):
            link.assembly(units, 20)


@unittest.skipUnless(platform.system() == "Linux" and platform.machine() == "x86_64"
                     and shutil.which("cc"), "requires x86-64 Linux and cc")
class Calls(unittest.TestCase):
    def check(self, units, checks):
        text = link.assembly(units, units[-1]["id"])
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
                           input=text, text=True, check=True, timeout=10)
            subprocess.run([binary], check=True, timeout=5)
        return text

    def test_shared_body_and_argument_order(self):
        digits = [[0, 9]] * 3
        pack = unit(57, digits, load(0)+literal(100)+mul + load(1)+literal(10)+mul+add + load(2)+add)
        # Save the forward result, then reuse the same code with reversed arguments.
        root = unit(2, digits, load(0)+load(1)+load(2)+call(57, 3)+enter
                    + load(0)+literal(1000)+mul + load(3)+load(2)+load(1)+call(57, 3)+add+leave)
        text = self.check([pack, root], """
    uint64_t args[] = {1, 2, 10};
    assert(rue_checked(args, 3, &out) == 1 && out == 77);
    assert(rue_checked(NULL, 3, &out) == 1 && out == 77);
    assert(rue_checked(args, 2, &out) == 1 && out == 77);
    for (uint64_t n = 0; n < 1000; ++n) {
        args[0] = n/100; args[1] = n/10%10; args[2] = n%10;
        uint64_t result = n*1000 + args[2]*100 + args[1]*10 + args[0];
        assert(!rue_checked(args, 3, args) && args[0] == result);
    }
""")
        self.assertEqual(text.count(".Lunit_57:"), 1)
        self.assertEqual(text.count("call .Lunit_57\n"), 2)

    def test_two_levels_with_identically_positioned_branches(self):
        fallback = unit(9, [], literal(41))
        divide = unit(4, [WORD, [1, MAX]], load(0)+load(1)+div)
        choose = unit(3, [WORD, WORD], load(1)+literal(0)+eq
                      + call(9, 0)+halt + load(0)+load(1)+call(4, 2)+halt)
        root = unit(2, [WORD, WORD], load(0)+literal(0)+eq
                    + literal(0)+load(1)+call(3, 2)+halt + load(0)+load(1)+call(3, 2)+halt)
        self.check([fallback, divide, choose, root], """
    uint64_t edges[] = {0, 1, 7, UINT64_C(1)<<63, UINT64_MAX};
    for (int i = 0; i < 5; ++i) for (int j = 0; j < 5; ++j) {
        uint64_t pair[] = {edges[i], edges[j]};
        assert(!rue_checked(pair, 2, &out));
        assert(out == (pair[1] ? pair[0]/pair[1] : 41));
    }
""")

    def test_nullary_chain(self):
        units = [unit(0, [], literal(42))]
        units.extend(unit(i, [], call(i-1, 0)) for i in range(1, 64))
        self.check(units, "assert(!rue_checked(NULL, 0, &out) && out == 42);")
        with self.assertRaises(ValueError):
            link.assembly(units + [unit(64, [], call(63, 0))], 64)


if __name__ == "__main__":
    unittest.main()
