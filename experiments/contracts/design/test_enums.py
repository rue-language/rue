"""Source and C regression tests for consuming enum matches."""

import shutil
import tempfile
import unittest
from pathlib import Path

from .bridge import native_build, native_run
from .compiler import Error, Workspace
from .test_design import compile_text

PACKET = """
struct Pair { left: Buffer<u64>, right: Buffer<u64> }
enum Packet { Empty, Bytes(Buffer<u64>), Pair(Pair), }
struct Wrapped { packet: Packet }
enum Message { Stop, Data(Wrapped) }
fn decode(n: u64) -> Packet {
    if n == 0 { return Packet::Empty; }
    let mut x: Buffer<u64> = [];
    x.push!(n);
    if n == 1 { return Packet::Bytes(move x); }
    let mut y: Buffer<u64> = [];
    y.push!(n + 1);
    return Packet::Pair(Pair { left: move x, right: move y });
}
"""
ARMS = "{ Packet::Pair(p) => {} Packet::Bytes(b) => {} Packet::Empty => {} }"


class Enums(unittest.TestCase):
    def reject(self, body, why):
        with self.subTest(body=body), self.assertRaisesRegex(Error, why):
            compile_text(body + " return 0;", PACKET)

    def test_declarations(self):
        for decl in (
            "enum E {}",
            "enum E { A, A(u64) }",
            "enum E { A(u64, bool) }",
            "enum E { A() }",
            "enum E { A(E) }",
            "enum E { A(Buffer<E>) }",
            "enum E { A(Buffer<[u64]>) }",
            "enum E { A([u64]) }",
            "struct Private { n: u64 } pub enum E { A(Private) }",
        ):
            with self.subTest(decl=decl), self.assertRaises(Error):
                compile_text("return 0;", decl)

    def test_arity_coverage_and_scope(self):
        for expr, why in (
            ("Packet::Empty(0)", "arity"),
            ("Packet::Empty()", "identifier"),
            ("Packet::Bogus", "unknown variant"),
            ("Packet::Bytes", "arity"),
            ("Packet::Bytes(0)", "expected Buffer"),
            ("Packet : : Empty", "expected"),
        ):
            self.reject("let p = " + expr + ";", why)
        start = "match decode(1) "
        for before, after, why in (
            ("Packet::Pair(p) => {}", "", "missing"),
            ("Packet::Pair(p)", "Packet::Empty", "repeated"),
            ("Packet::Pair(p)", "Message::Data(p)", "arm of Packet"),
            ("Empty", "Empty(n)", "arity"),
            ("Bytes(b)", "Bytes", "arity"),
            ("Bytes(b)", "Bytes(input)", "shadowed"),
            ("Bytes(b)", "Bytes(_)", "identifier"),
            ("Bytes(b) => {}", "Bytes(b) => { b.push!(3); }", "mutable"),
        ):
            self.reject(start + ARMS.replace(before, after), why)
        self.reject(start + ARMS + " let n = b.len();", "unknown binding")

    def test_ownership_applies_to_all_tags(self):
        start = "let x = Packet::Empty; "
        self.reject(start + "match x " + ARMS, "requires move")
        self.reject(start + "match move x " + ARMS + "let y = move x;", "moved owner")
        self.reject("let mut q:Buffer<Packet>=[]; match q[0] " + ARMS, "loan")
        self.reject("let mut xs:Buffer<u64>=[]; let x = Packet::Bytes(xs);", "requires move")
        self.reject("let x=Wrapped{packet:decode(0)}; match x.packet " + ARMS, "loan")
        implicit = start + "match x " + ARMS + "return 0;"
        compile_text(implicit, PACKET.replace("move ", ""), explicit=False)
        with self.assertRaisesRegex(Error, "cannot move"):
            compile_text(
                "return 0;",
                PACKET + "fn bad(borrow x:Packet)->u64 {match move x " + ARMS + "return 0;}",
            )

    def test_continuing_arms_agree(self):
        bind = "let y = Packet::Empty; "
        use = "match decode(1) " + ARMS.replace("Empty => {}", "Empty => {let z=move y;}")
        self.reject(bind + use, "inconsistent ownership after match")
        # All arms leave this scope. Its unused locals can die separately.
        compile_text("if true {" + bind + use + "} return 0;", PACKET)
        # Returning paths have no join obligation.
        compile_text(
            bind + use.replace("move y;", "move y; return 1;") + "let z=move y; return 0;",
            PACKET,
        )
        self.reject(bind + "for i in 0..1 {match move y " + ARMS + "}", "loop would")

    def test_plain_cases_are_copyable_and_preserve_ranges(self):
        decl = """
        type Positive = u64 where 1 <= self <= 10;
        enum Count { Missing, Some(Positive) }
        fn invert(x: Count) -> u64 no_panic {
            match x { Count::Some(n) => { return 100 / n; }, Count::Missing => {} }
            match x { Count::Missing => { return 0; } Count::Some(n) => {return n;} }
        }
        """
        compile_text("return invert(Count::Some(5));", decl)
        with self.assertRaisesRegex(Error, "establish Positive"):
            compile_text("return invert(Count::Some(0));", decl)

    def test_public_layout_participates_in_cache(self):
        w = Workspace()
        app = (
            "app",
            "module App; use Lib; pub fn main()->u64{let x=E::A; let y=x; return 0;}",
        )

        def build(variants, vis="pub"):
            lib = ("lib", f"module Lib; {vis} enum E {{{variants}}}")
            plan, _ = w.build([lib, app])
            return plan["functions"][0]["body"][0]

        self.assertEqual(build("A,B(u64)"), ["variant", "v0", 0, None])
        self.assertEqual(build("B(u64),A"), ["variant", "v0", 1, None])
        self.assertNotIn("App", w.reused)
        with self.assertRaisesRegex(Error, "requires move"):
            build("A,B(Buffer<u64>)")
        with self.assertRaisesRegex(Error, "private"):
            build("A,B(u64)", "")

    @unittest.skipUnless(shutil.which("cc"), "needs a C11 compiler")
    def test_drop_only_active_payload(self):
        plan, _ = compile_text(
            """
            let mut q: Buffer<Packet> = [];
            q.push!(decode(2));
            q.push!(decode(1));
            q.push!(decode(0));
            q.set!(0, Packet::Empty);
            let extra = Message::Data(Wrapped { packet: decode(3) });
            match q.remove!(input[0]) {
                Packet::Bytes(b) => { return b[0]; }
                Packet::Pair(p) => { return p.right[0]; }
                Packet::Empty => { return 0; }
            }
            """,
            PACKET,
        )
        with tempfile.TemporaryDirectory() as folder:
            exe = Path(folder) / "packet"
            native_build(plan, exe)
            for index, result, drops in (
                (0, 0, [2, 1, 5, 4, 3, 0]),
                (1, 1, [2, 1, 3, 5, 4, 0]),
                (3, None, [2, 1]),
            ):
                trace = native_run(exe, bytes([index]))
                self.assertEqual(trace["result"], result)
                self.assertEqual(trace["trap"], result is None)
                self.assertEqual(trace["drops"], drops)
                self.assertEqual(trace["created"], 6)
