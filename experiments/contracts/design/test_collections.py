"""Source rules for nested owners. These tests need neither Lean nor a C compiler."""

import unittest

from .bridge import balanced
from .compiler import Error, Workspace
from .test_design import compile_text

TRACK = """
struct Track { events: Buffer<u64> }
fn size(borrow t: Track) -> u64 { return t.events.len(); }
fn count(borrow ts: [Track]) -> u64 { return ts.len(); }
fn consume(ts: Buffer<Track>) -> u64 { return ts.len(); }
fn one(borrow a: Track, b: Track) -> u64 { return size(borrow a); }
fn two(b: Track, borrow a: Track) -> u64 { return size(borrow a); }
"""
NEW = """
let mut xs: Buffer<Track> = [];
let mut ys: Buffer<Track> = [];
let mut ev: Buffer<u64> = [];
let first = Track { events: move ev };
xs.push!(move first);
"""


class Collections(unittest.TestCase):
    def reject(self, use, why, **kw):
        with self.subTest(use=use), self.assertRaisesRegex(Error, why):
            compile_text(NEW + use + " return 0;", TRACK, **kw)

    def test_loan_is_not_a_transfer(self):
        compile_text(NEW + "return size(borrow xs[0]);", TRACK)
        for expr in ("let t=xs[0];", "let b=xs[0].events;", "ys.push!(xs[0]);"):
            self.reject(expr, "cannot move")
        self.reject("ys.push!(move first);", "moved")
        self.reject("let x=xs.remove!(0); ys.push!(x);", "requires move")
        self.reject("let x=xs.remove!(0); ys.push!(move x); ys.push!(move x);", "moved")
        with self.assertRaisesRegex(Error, "cannot move"):
            compile_text("return 0;", TRACK + "fn bad(borrow ts:[Track])->Track{return ts[0];}")

    def test_conflicting_arguments(self):
        for call in ("one(borrow xs[0],xs.remove!(1))", "two(xs.remove!(1),borrow xs[0])"):
            self.reject("let r=" + call + ";", "available mutable")
        self.reject("let t=xs.remove!(consume(move xs));", "while borrowed")
        self.reject("let t=xs[xs.remove!(0).events.len()];", "available mutable")
        self.reject("xs.push!(xs.remove!(0));", "available mutable")
        self.reject("xs.set!(xs.remove!(0).events.len(),ys.remove!(0));", "available mutable")
        compile_text(NEW + "return two(xs.remove!(0),borrow ys[0]);", TRACK)
        compile_text(NEW + "ys.push!(xs.remove!(0)); return count(borrow ys);", TRACK)

    def test_shared_iteration_locks_the_root(self):
        for use in (
            "xs.push!(ys.remove!(0));",
            "xs.set!(0,ys.remove!(0));",
            "let x=xs.remove!(0);",
        ):
            self.reject("for b in borrow xs[0].events {" + use + "}", "available mutable")
        self.reject("for t in borrow xs { ys.push!(move t); }", "cannot move")
        self.reject("for t in borrow xs { for x in move xs {} }", "borrowed")
        compile_text(
            NEW
            + """
            for t in borrow xs {
                for b in borrow t.events { let n=count(borrow xs); }
                let n=ys.len();
            }
            ys.push!(xs.remove!(0)); return consume(move ys);""",
            TRACK,
        )

    def test_loop_consumes_even_if_empty(self):
        self.reject("for t in move ys {} let n=ys.len();", "moved")
        self.reject("for t in move xs { let n=xs.len(); }", "moved")
        self.reject("for t in move xs { let n=consume(move ys); }", "loop would")
        self.reject("for b in move input {}", "owned buffer")
        self.reject("for b in move xs[0].events {}", "named buffer")
        compile_text(NEW + "for t in move xs { ys.push!(move t); } return ys.len();", TRACK)

    def test_filter_only_at_scope_exit(self):
        compile_text(
            NEW
            + """
            for t in move xs {
                let mut scratch: Buffer<u64> = [];
                if size(borrow t) > 0 {
                    if input.len() > 0 { ys.push!(move t); }
                }
            }
            return ys.len();""",
            TRACK,
        )
        self.reject("for t in move xs { if true { ys.push!(move t); } let n=1; }", "after if")
        self.reject("for t in move xs { if true { let n=consume(move ys); } }", "after if")
        self.reject(
            "for t in move xs { if true { ys.push!(move t); } else { return 2; } "
            "let n=size(borrow t); }",
            "moved",
        )

    def test_storage(self):
        compile_text("""
            let mut xs:Buffer<Buffer<u64>>=[];
            let mut ys:Buffer<u64>=[];
            xs.push!(move ys);
            let mut child=xs.remove!(0);
            child.push!(1);
            xs.push!(move child);
            return xs[0][0];""")
        self.reject("xs.push!(true);", "expected Track")
        self.reject("ys.set!(0,move xs);", "expected Track")
        self.reject("let mut x:Buffer<Buffer<[u64]>>=[];", "store borrowed")
        self.reject("let mut x:Buffer<[Track]>=[];", "store borrowed")

    def test_refinements_survive_iteration(self):
        decl = """type Velocity=u64 where 1<=self<=127;
        struct Note { start:u64, stop:u64, power:Velocity, invariant start < stop }"""
        compile_text(
            "return 0;",
            decl
            + """
            fn span(borrow notes:[Note])->u64 no_panic {
                for n in borrow notes {
                    let s=n.start;
                    let e=n.stop;
                    return e-s;
                }
                return 0;
            }
            fn rate(n:u64)->u64 no_panic {
                if n==0 { return 0; }
                return 255/n;
            }""",
        )
        for item, why in (
            ("start:1,stop:1,power:64", "invariant"),
            ("start:0,stop:1,power:128", "Velocity"),
        ):
            with self.assertRaisesRegex(Error, why):
                compile_text(
                    "let mut xs:Buffer<Note>=[]; xs.push!(Note{" + item + "}); return 0;", decl
                )
        # Do not transfer path equality through a mutable local.
        with self.assertRaisesRegex(Error, "may panic"):
            compile_text(
                "return 0;", "fn f(n:u64)->u64 no_panic {let mut x=n; let y=x; x=0; return x-y;}"
            )

    def test_unchecked_access_vs_safe_iteration(self):
        compile_text(
            "return 0;",
            TRACK
            + """
            fn walk(xs:Buffer<Track>)->u64 no_panic {
                for t in borrow xs { let n=t.events.len(); }
                for t in move xs { return t.events.len(); }
                return 0;
            }""",
        )
        for use in (
            "let t=xs.remove!(0);",
            "let n=xs[0].events.len();",
            "let mut e:Buffer<u64>=[]; xs.set!(0,Track{events:move e});",
        ):
            with self.assertRaisesRegex(Error, "no_panic"):
                compile_text(
                    "return 0;", TRACK + "fn bad()->u64 no_panic {" + NEW + use + "return 0;}"
                )

    def test_opaque_elements(self):
        lib = ("lib", "module Lib; pub opaque struct Data { bytes:Buffer<u64> }")

        def build(body):
            return Workspace().build(
                [
                    lib,
                    (
                        "app",
                        """module App; use Lib;
                fn f(xs:Buffer<Data>)->u64 { for row in borrow xs { """
                        + body
                        + """ } return xs.len(); }
                pub fn main()->u64{return 0;}""",
                    ),
                ]
            )

        build("")
        with self.assertRaisesRegex(Error, "opaque"):
            build("return row.bytes.len();")

    def test_abort_never_excuses_a_bad_release(self):
        balanced({"created": 2, "drops": [0], "trap": True})
        for trap, drops in ((False, [0]), (True, [1, 1]), (True, [-1]), (True, [2])):
            with self.assertRaises(Error):
                balanced({"created": 2, "drops": drops, "trap": trap})
