"""Regression tests for decisions made at the Rue source boundary."""

import unittest
from itertools import product
from operator import eq, ge, gt, le, lt, ne

from .bridge import HERE
from .compiler import Error, Workspace


def compile_text(body, pre="", *, explicit=True):
    text = f"module Test; {pre} pub fn main(borrow input: [u64]) -> u64 {{ {body} }}"
    return Workspace(explicit=explicit).build([("test.ruex", text)])


PRE = """
fn eat(xs: Buffer<u64>) -> u64 { return xs.len(); }
fn pair(borrow xs: [u64], n: u64) -> u64 { return n; }
fn other(n: u64, borrow xs: [u64]) -> u64 { return n; }
fn item(borrow n: u64, b: Buffer<u64>) -> u64 { return n; }
"""
NEW = "let mut xs:Buffer<u64>=[]; xs.push!(2); "


class Source(unittest.TestCase):
    def reject(self, body, why, pre=PRE, **kw):
        with self.assertRaisesRegex(Error, why):
            compile_text(body, pre, **kw)

    def test_conflicts(self):
        for use in [
            "pair(borrow xs, eat(move xs))",
            "other(eat(move xs), borrow xs)",
            "item(borrow xs[0], move xs)",
            "xs[eat(move xs)]",
        ]:
            self.reject(NEW + "return " + use + ";", "while borrowed")
        self.reject(NEW + "xs.push!(eat(move xs)); return 2;", "while borrowed")
        self.reject(NEW + "return pair(borrow eat(move xs),0);", "named place")
        compile_text(NEW + "let n = xs[0]; return item(borrow n,move xs);", PRE)

    def test_branch_and_loop_lifetimes(self):
        self.reject(NEW + "if false { let n = eat(move xs); } return 2;", "after if")
        self.reject(NEW + "for i in 0..1 { let n = eat(move xs); } return 2;", "loop would")
        compile_text(NEW + "for i in 0..input.len() { return eat(move xs); } return xs.len();", PRE)
        compile_text(NEW + "if true { return eat(move xs); } return eat(move xs);", PRE)
        self.reject(NEW + "let x = eat(move xs); return xs.len();", "moved")
        self.reject(NEW + "let x = eat(xs); return xs.len();", "moved", explicit=False)
        self.reject(NEW + "return eat(xs);", "requires move")
        self.reject("let x=3; return move x;", "only owners")
        self.reject("return 1; return 2;", "after return")

    def test_cannot_launder_loans(self):
        self.reject(
            "return 0;",
            "cannot move",
            """
            fn bad(borrow b:Buffer<u64>)->Buffer<u64> { return move b; }""",
        )
        self.reject(
            "return 0;",
            "cannot move",
            """
            struct T { data: Buffer<u64> }
            fn bad(t:T)->Buffer<u64> { return t.data; }""",
            explicit=False,
        )
        self.reject("let y = input; return 0;", "slice")
        self.reject(
            NEW + "let out = Pair { a: move xs, b: move xs }; return 0;",
            "moved",
            "struct Pair { a:Buffer<u64>, b:Buffer<u64> }",
        )
        self.reject(NEW + "return eat(move xs);", "needs|unknown", "")
        self.reject(NEW + "return eat(move xs);", "expected", "fn eat(x:bool)->u64{return 2;}")

    def test_no_panic_is_checked(self):
        for e in ("0-1", "18446744073709551615+1", "8 / 0", "3 % 0", "9223372036854775808*2"):
            self.reject("return 0;", "panic", f"fn f()->u64 no_panic {{return {e};}}")
        self.reject(
            "return 0;", "panic", "fn f()->u64 {return 1;} fn g()->u64 no_panic {return f();}"
        )
        self.reject("return 0;", "panic", "fn f(borrow x:[u64])->u64 no_panic {return x[0];}")
        plan, _ = compile_text(
            "return 0;",
            """type Digit = u64 where 1 <= self <= 9;
            fn f(a: Digit, b: Digit)->u64 no_panic {
                if a < b { return b - a; }
                return a - b;
            }""",
        )
        helper, main = plan["functions"]
        self.assertIs(helper["no_panic"], True)
        self.assertIs(main["no_panic"], False)

    def test_range_storage(self):
        alias = "type Digit = u64 where 1 <= self <= 9;"
        for body in (
            "let x:Digit = 0;",
            "let mut x: Digit = 1; x = 11;",
            "let mut xs: Buffer<Digit>=[]; xs.push!(10);",
            "let mut xs: Buffer<Digit>=[]; xs.push!(1); xs.set!(0,0);",
        ):
            self.reject(body + " return 1;", "cannot establish", alias)
        compile_text(
            "let x = input[0]; if x >= 1 && x <= 9 { let d: Digit = x; return d; } return 0;", alias
        )

    def test_internal_names(self):
        compile_text(NEW + "return pair(borrow input, eat(move xs));", PRE)
        Workspace().build(
            [
                ("A", "module A; struct ready {x:u64}"),
                (
                    "B",
                    (
                        "module B; pub fn main(borrow v1:[u64])->u64{let ready=true;"
                        "if ready {return v1.len();} return 0;}"
                    ),
                ),
            ]
        )

    def test_capability_contracts(self):
        self.reject(
            "return bad(2);", "missing capability", "fn bad(x:u64)->u64 { return clock.time(x); }"
        )
        self.reject(
            "return 0;",
            "needs !",
            """
            capability Time {fn stamp!(n:u64)}
            fn record(using clock:Time)->u64 {clock.stamp!(0); return 1;}""",
        )
        for label in ("foo", "custom"):
            ws = Workspace(providers={"Cost": label})
            with self.assertRaisesRegex(Error, "provide"):
                ws.build(
                    [
                        (
                            "A",
                            """module A; capability Cost {fn price(n:u64)->u64}
                    fn custom(n:u64)->u64 {return n;}
                    pub fn main!(using rate:Cost)->u64 {return rate.price(1);}""",
                        )
                    ]
                )
        for name in ("stamp", "len"):
            plan, policy = Workspace(providers={"Clock": "test"}).build(
                [
                    (
                        "A",
                        f"""module A;
                capability Clock {{ fn {name}(n:u64)->u64 }}
                pub fn test(t:u64)->u64 {{ return 1; }}
                pub fn main!(using h:Clock)->u64 {{return h.{name}(2);}}""",
                    )
                ]
            )
            main = plan["functions"][-1]
            self.assertEqual(main["using"], ["Clock"])
            self.assertEqual(main["module"], "A")
            self.assertIs(main["public"], True)
            for key in ("name", "module", "public", "using", "no_panic"):
                self.assertEqual(main[key], policy["functions"][-1][key])
            main["using"].clear()
            self.assertEqual(policy["functions"][-1]["using"], ["Clock"])

    def test_representation_change(self):
        scalar = "module A; pub struct X { n: u64 }"
        owned = "module A; pub struct X { n: Buffer<u64> }"
        before = "module B; use A; pub fn read() -> X { return X { n: 1 }; }"
        after = "module B; use A; pub fn read() -> X {" + NEW + "return X {n:move xs};}"
        client = ("C", "module C; use B; pub fn main() -> u64 { let r = read(); return 1; }")
        w = Workspace()
        w.build([("A", scalar), ("B", before), client])
        sources = [("A", owned), ("B", after), client]
        plan, _ = w.build(sources)
        self.assertNotIn("C", w.reused)
        self.assertEqual(plan, Workspace().build(sources)[0])
        self.assertEqual(plan["functions"][-1]["body"][-2], ["drop", "v0"])

    def test_new_owner_requires_a_visible_transfer(self):
        # A library can change the representation behind an opaque type.
        # The client has no later use to expose an accidental transfer.
        old = """module Lib; pub opaque struct Message { id: u64 }
            pub fn make()->Message {return Message{id:1};}
            pub fn send(m:Message)->u64 {return m.id;}"""
        new = """module Lib; pub opaque struct Message { data: Buffer<u64> }
            pub fn make()->Message {let mut xs:Buffer<u64>=[];xs.push!(1);
                                    return Message{data:move xs};}
            pub fn send(m:Message)->u64 {return m.data.len();}"""
        client = "module App; use Lib; pub fn main()->u64 {let m=make();return send(m);}"
        w = Workspace()
        w.build([("lib", old), ("app", client)])
        with self.assertRaisesRegex(Error, "requires move m"):
            w.build([("lib", new), ("app", client)])
        marked = w.build([("lib", new), ("app", client.replace("send(m)", "send(move m)"))])
        w = Workspace(explicit=False)
        w.build([("lib", old), ("app", client)])
        silent = w.build([("lib", new.replace("move ", "")), ("app", client)])
        self.assertEqual(marked, silent)

    def test_transitive_ranges(self):
        a = "module A; pub type X = u64 where 1 <= self <= 1;"
        b = "module B; use A; pub fn read()->X{return 1;}"
        c = (
            "C",
            (
                "module C; use B; type Y=u64 where 1 <= self <= 1;"
                "pub fn main()->u64 {let y:Y=read();return y;}"
            ),
        )
        w = Workspace()
        w.build([("A", a), ("B", b), c])
        with self.assertRaisesRegex(Error, "cannot establish Y"):
            w.build(
                [("A", a.replace("<= 1;", "<= 2;")), ("B", b.replace("return 1", "return 2")), c]
            )

    def test_interface_cache(self):
        lib = "module A; pub fn num()->u64{return 1;}"
        client = ("B", "module B; use A; pub fn main()->u64{return num();}")
        w = Workspace()
        p, h = w.build([("A", lib), client])
        p["functions"][1]["body"].clear()
        h["functions"][1]["calls"].clear()
        sources = [("A", lib.replace("return 1", "return 2")), client]
        self.assertEqual(w.build(sources), Workspace().build(sources))
        self.assertEqual(w.reused, ["B"])
        with self.assertRaisesRegex(Error, "private"):
            w.build([("A", lib.replace("pub ", "")), client])

    def test_booking_mutants(self):
        folder = HERE / "examples/booking"
        originals = [
            (p, p.read_text())
            for p in (folder / name for name in ("prices.ruex", "calendar.ruex", "app.ruex"))
        ]
        for pattern, before, after in [
            ("opaque", "let summary", "let n = day.accepted; let summary"),
            ("moved", "return quote!", "let x = tally(move day); return quote!"),
            ("invariant", "lo < hi {", "lo <= hi {"),
            ("panic", "w.hi - w.lo", "w.lo - w.hi"),
            ("grant", "using rate, using out", "using out, using rate"),
            ("private", "let summary", "let y = duration(0); let summary"),
            ("imported", "use Calendar;", ""),
        ]:
            with self.subTest(before=before), self.assertRaisesRegex(Error, pattern):
                Workspace(providers={"Tariff": "graduated"}).build(
                    [(p, s.replace(before, after)) for p, s in originals]
                )


def relations(compile_case=compile_text):
    """Check path reasoning against the three relative orders, with and without mutation."""
    ops = {"<": lt, "<=": le, "==": eq, "!=": ne, ">=": ge, ">": gt}
    modes = {
        "local": ("let x=input[0]; let y=input[1];", "x", "y", ""),
        "field": ("let p=Pair{a:input[0],b:input[1]};", "p.a", "p.b", ""),
        "left": ("let mut x=input[0]; let y=input[1];", "x", "y", "x=input[2];"),
        "right": ("let x=input[0]; let mut y=input[1];", "x", "y", "y=input[2];"),
        "saved": ("let mut z=input[0]; let x=z; let y=input[1];", "x", "y", "z=input[2];"),
        "index": (
            "let mut xs:Buffer<u64>=[]; xs.push!(input[0]); let y=input[1];",
            "xs[0]",
            "y",
            "xs.set!(0,input[2]);",
        ),
    }
    count = 0
    for mode, cond, want, flip, early in product(modes, ops, ops, (False, True), (False, True)):
        pre, x, y, mutation = modes[mode]
        lhs, rhs = (y, x) if flip else (x, y)
        use = mutation + f"let zed=Bound{{a:{lhs},b:{rhs}}};return zed.a;"
        tail = "return 0;}" + use if early else use + "} return 0;"
        body = pre + f"if {x} {cond} {y} {{ " + tail
        decl = f"struct Pair {{a:u64,b:u64}} struct Bound {{a:u64,b:u64,invariant a {want} b}}"
        try:
            compile_case(body, decl)
            accepted = True
        except Error as e:
            if "cannot prove" not in str(e):
                raise
            accepted = False
        expected = True
        for i, j, k in product(range(3), repeat=3):
            if ops[cond](i, j) == early:
                continue
            a, b = k if mode in ("left", "index") else i, k if mode == "right" else j
            if not ops[want](*((b, a) if flip else (a, b))):
                expected = False
                break
        if accepted != expected:
            raise AssertionError((body, decl, expected))
        count += 1
    return count
