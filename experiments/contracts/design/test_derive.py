"""Attack the typed instruction boundary, keeping the frontend evidence fixed.

Run python3 -m unittest design.test_derive after building design/formal.
Altered plans are data for Lean only. Never send one to a native backend.
"""

import unittest
from copy import deepcopy
from itertools import product

from . import bridge
from .compiler import Error, Workspace
from .examples.monitor import inputs, peak
from .syntax import MAX

LEVEL = "type Level = u64 where 1 <= self <= 100;"

# Report the largest rise as a percentage of the preceding valid reading.
# An invalid sample breaks the sequence. No input accesses by index.
MONITOR = (bridge.HERE / "examples" / "monitor.ruex").read_text()


def source(body, declarations="", *, safe=True):
    header = "pub fn main() -> u64" + (" no_panic" if safe else "")
    return f"module Trial; {declarations} {header} {{ {body} }}"


def one(body, opcode):
    """Select one instruction, failing if lowering no longer has this shape."""
    (instruction,) = (op for op in body if op[0] == opcode)
    return instruction


class Derivation(unittest.TestCase):
    def compile(self, text):
        plan, policy = Workspace().build([("probe.ruex", text)])
        bridge.validate((plan, policy))
        self.assertIsInstance(bridge.derive(plan), list)
        return plan, policy

    def reject(self, plan, policy, *, witness=None):
        if witness is not None:
            (trace,) = bridge.model(plan, [witness])
            self.assertTrue(trace["trap"], trace)
        with self.assertRaises(Error):
            bridge.derive(plan)
        with self.assertRaises(Error):
            bridge.validate((plan, policy))

    def test_monitor(self):
        plan, _ = self.compile(MONITOR)
        rows = inputs()
        answers = list(bridge.model(plan, rows))
        self.assertEqual(len(answers), len(rows))
        for data, got in zip(rows, answers):
            self.assertEqual(got["result"], peak(data), data)
            self.assertEqual(got["drops"], [0], data)

    def test_edited_constructor(self):
        text = source(
            """match D::Value(2) {
                D::Value(n) => { return 10 / n; }
            }""",
            LEVEL + "enum D { Value(Level) }",
        )
        plan, policy = self.compile(text)
        before = bridge.derive(plan)
        literal = one(plan["functions"][0]["body"], "lit")
        literal[2] = 3
        self.assertNotEqual(before, bridge.derive(plan))
        literal[2] = 0
        self.reject(plan, policy, witness=b"")
        # Removing the old proofs completely must not rescue the bad plan.
        policy["obligations"] = []
        with self.assertRaises(Error):
            bridge.validate((plan, policy))

    def test_boundaries_even_in_panicking_functions(self):
        buf = "let mut xs: Buffer<Level> = []; "
        for decl, body in (
            ("", "let n: Level = 2;"),
            ("", "let mut n: Level = 1; n = 2;"),
            ("", buf + "xs.push!(2);"),
            ("", buf + "xs.push!(1); xs.set!(0, 2);"),
            ("struct R { n: Level }", "let r = R { n: 2 };"),
            ("enum D { Value(Level) }", "let d = D::Value(2);"),
            ("fn f() -> Level { return 2; }", "let y = f();"),
            ("fn f(x: Level) -> u64 { return x; }", "let y = f(2);"),
            ("fn f(borrow x: Level) -> u64 { return x; }", "let x = 2; let y = f(borrow x);"),
        ):
            with self.subTest(body=body, decl=decl):
                plan, policy = self.compile(source(body + " return 0;", LEVEL + decl, safe=False))
                (literal,) = (
                    op
                    for f in plan["functions"]
                    for op in f["body"]
                    if op[0] == "lit" and op[2] == 2
                )
                for n in (0, 101):
                    literal[2] = n
                    self.reject(plan, policy)

    def test_forged_destinations(self):
        buf = "let mut xs: Buffer<u64> = []; xs.push!(0); "
        for op, decl, body in (
            ("lit", "", "return 0;"),
            ("copy", "", "let x = 0; return x;"),
            ("bin", "", "return 4 - 4;"),
            ("call", "fn f() -> u64 { return 0; }", "return f();"),
            ("len", "", "let mut xs: Buffer<u64> = []; return xs.len();"),
            ("get", "struct R { x: u64 }", "let r = R { x: 0 }; return r.x;"),
            ("at", "", buf + "return xs[0];"),
            ("remove", "", buf + "return xs.remove!(0);"),
        ):
            with self.subTest(op=op):
                plan, policy = self.compile(source(body, LEVEL + decl, safe=False))
                f = plan["functions"][-1]
                f["locals"][one(f["body"], op)[1]] = "Level"
                self.reject(plan, policy)

    def test_arithmetic_limits(self):
        for x, op, y, edit in (
            (MAX - 1, "+", 1, 2),
            (1, "-", 1, 2),
            (2, "*", MAX // 2, MAX // 2 + 1),
            (MAX, "/", 1, 0),
            (MAX, "%", 1, 0),
        ):
            with self.subTest(op=op):
                plan, policy = self.compile(source(f"return {x} {op} {y};"))
                body = plan["functions"][0]["body"]
                right = one(body, "bin")[4]
                (literal,) = (i for i in body if i[0] == "lit" and i[1] == right)
                literal[2] = edit
                self.reject(plan, policy, witness=b"")

    def test_relations_on_both_paths(self):
        # These three input pairs cover every relative ordering. Use actual
        # machine results to decide which edited guards still suffice.
        samples = [b"", b"0", b"01"]
        for early, rel, reverse in product(
            (False, True), ("<", "<=", "==", "!=", ">=", ">"), (False, True)
        ):
            with self.subTest(early=early, rel=rel, reverse=reverse):
                body = (
                    "if x < y { return 0; } return x - y;"
                    if early
                    else "if x >= y { return x - y; } return 0;"
                )
                plan, policy = self.compile(f"""module Delta;
                    fn delta(x: u64, y: u64) -> u64 no_panic {{ {body} }}
                    pub fn main(borrow s: [u64]) -> u64 no_panic {{ return delta(s.len(), 1); }}
                """)
                check = plan["functions"][0]["body"][0]
                self.assertEqual(check[0], "bin")
                check[2] = rel
                if reverse:
                    check[3], check[4] = check[4], check[3]
                if any(t["trap"] for t in bridge.model(plan, samples)):
                    self.reject(plan, policy)
                else:
                    bridge.derive(plan)

    def test_guard_clobbers(self):
        decl = """fn inverse(n: u64) -> u64 no_panic {
            let yes = true;
            if n != 0 { return 12 / n; }
            return 0;
        }"""
        for clobber, arg in (("condition", 0), ("operand", 2), ("inside", 2)):
            with self.subTest(clobber=clobber):
                plan, policy = self.compile(source(f"return inverse({arg});", decl))
                code = plan["functions"][0]["body"]
                branch = one(code, "if")
                _, cond, _, n, zero = one(code, "bin")
                if clobber == "inside":
                    branch[2].insert(0, ["scope", [["set", n, zero]]])
                else:
                    write = [cond, one(code, "copy")[1]] if clobber == "condition" else [n, zero]
                    code.insert(code.index(branch), ["set", *write])
                self.reject(plan, policy, witness=b"")

    def test_back_edge(self):
        plan, policy = self.compile(
            source(
                "return tick(1);",
                """
            fn tick(n: u64) -> u64 no_panic {
                if n == 0 { return 0; }
                for i in 0..2 { let q = 12 / n; }
                return 1;
            }
        """,
            )
        )
        code = plan["functions"][0]["body"]
        _, _, _, n, zero = one(code, "bin")
        one(code, "for")[4].append(["set", n, zero])
        self.reject(plan, policy, witness=b"")

    def test_dot_in_slot_name_is_not_a_projection(self):
        plan, policy = self.compile(
            source(
                "return f(R { n: 2 }, 0);",
                """
            struct R { n: u64 }
            fn f(r: R, other: u64) -> u64 no_panic {
                if r.n == 0 { return 0; }
                return 12 / r.n;
            }
        """,
            )
        )
        f = plan["functions"][0]
        alias = f["params"][0][1] + ".n"
        param = f["params"][1]
        f["locals"][alias] = f["locals"].pop(param[1])
        param[1] = alias
        division = next(i for i in f["body"] if i[0] == "bin" and i[2] == "/")
        division[4] = alias
        self.reject(plan, policy, witness=b"")

    def test_match_record_and_traversal(self):
        original, policy = self.compile(MONITOR)
        for edit in ("zero", "swap", "fields", "binder", "bound", "index", "remove", "drain"):
            with self.subTest(edit=edit):
                plan = deepcopy(original)
                classify, relative, main = plan["functions"]
                code = main["body"]
                shared = one(code, "for")
                consume = one(one(code, "scope")[1], "for")
                remove = one(consume[4], "remove")
                data = bytes([2, 4])
                if edit == "zero":
                    classify["body"][1][2] = "!="
                    data = bytes([2])
                elif edit == "swap":
                    outer = classify["body"][5]
                    inner = one(outer[2], "if")
                    one(inner[2], "pack")[2].reverse()
                elif edit == "fields":
                    minus = next(i for i in relative["body"] if i[0] == "bin" and i[2] == "-")
                    minus[3], minus[4] = minus[4], minus[3]
                elif edit == "binder":
                    binder = one(consume[4], "case")[2][1][1]
                    main["locals"][binder] = "Level"
                    data = None
                elif edit == "bound":
                    code.insert(code.index(shared), ["lit", "stop", 3])
                    main["locals"]["stop"] = "u64"
                    shared[3] = "stop"
                elif edit == "index":
                    one(shared[4], "at")[3] = shared[3]
                elif edit == "remove":
                    remove[3] = consume[1]
                else:
                    main["locals"]["extra"] = "Sample"
                    consume[4].append(["remove", "extra", *remove[2:]])
                self.reject(plan, policy, witness=data)

    def test_contract_metadata_and_calls(self):
        decl = """fn unsafe() -> u64 { return 3 / 0; }
                  fn safe() -> u64 no_panic { return 3 / 1; }"""
        original, policy = self.compile(source("return safe();", LEVEL + decl))
        for edit in ("missing", "truthy", "callee", "retarget", "empty", "large"):
            with self.subTest(edit=edit):
                plan = deepcopy(original)
                _, safe, main = plan["functions"]
                if edit == "missing":
                    del main["no_panic"]
                elif edit == "truthy":
                    main["no_panic"] = "true"
                elif edit == "callee":
                    safe["no_panic"] = False
                elif edit == "retarget":
                    one(main["body"], "call")[2] = "unsafe"
                elif edit == "empty":
                    plan["ranges"][0][1] = 101
                else:
                    plan["ranges"][0][2] = MAX + 1
                self.reject(plan, policy, witness=b"" if edit == "retarget" else None)
