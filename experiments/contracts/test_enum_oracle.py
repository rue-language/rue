"""Concrete enum construction, dispatch and contract checks."""
import unittest

from oracle import ContractViolation, MAX, Program, Record, SourceError, Variant


TYPES = """
struct Token { kind: u64 <= 9 }
enum Outcome { End, Ok(Token), Bad(u64 <= 255), }
struct Other { kind: u64 <= 9 }
enum Similar { End, Ok(Other), Bad(u64 <= 255) }
"""

DECODE = """
fn decode(v: Outcome) -> u64 {
    match v {
        Outcome.Bad(x) => { let n = x + 100; n },
        Outcome.End => { let n = 0; n },
        Outcome.Ok(x) => { let n = x.kind; n },
    }
}
fn error(code: u64) -> Outcome requires code <= 255 { Outcome.Bad(code) }
fn token() -> Outcome { Outcome.Ok(Token { kind: 4 }) }
fn end() -> Outcome { Outcome.End }
"""


class EnumInterpreter(unittest.TestCase):
    def test_values_and_scoped_arms(self):
        program = Program(TYPES + DECODE)
        token = program.run("token")
        self.assertEqual(token, Variant("Outcome", "Ok", Record("Token", (4,))))
        self.assertEqual(program.run("decode", token), 4)
        self.assertEqual(program.run("decode", program.run("end")), 0)
        for code in (0, 255):
            self.assertEqual(program.run("decode", program.run("error", code)), code + 100)

    def test_dispatch_once_and_only_selected_arm_executes(self):
        program = Program(TYPES + """
            fn make!(borrow log: Console) -> Outcome {
                log.print!(1);
                Outcome.Ok(Token { kind: 5 })
            }
            fn main!(borrow out: Console) -> u64 {
                match make!(borrow out) {
                    Outcome.End => { 1 / 0 },
                    Outcome.Ok(tok) => { out.print!(tok.kind); tok.kind },
                    Outcome.Bad(code) => { out.print!(code); 99 }
                }
            }
        """)
        output = []
        self.assertEqual(program.run(emit=output.append), 5)
        self.assertEqual(output, [1, 5])

    def test_arrays_buffers_generics_and_nested_matches(self):
        program = Program(TYPES + DECODE + """
            fn choose<T>(n: u64, a: T, b: T) -> T { if n == 0 { a } else { b } }
            fn count(borrow xs: [Outcome]) -> u64 {
                xs.count_where(|v| match v {
                    Outcome.Ok(x) => { x.kind }, Outcome.End => { 0 }, Outcome.Bad(b) => { b }
                } > 0)
            }
            fn copy!(inout dst: Buffer<Outcome>, borrow src: [Outcome]) -> Outcome {
                dst.push!(choose(1, src[0], src[1]));
                dst.push!(src[2]);
                let prior = dst[1];
                dst.set!(1, src[0]);
                prior
            }
            fn main() -> u64 {
                let src: [Outcome] = [Outcome.End, token(), Outcome.Bad(2)];
                let mut dst: Buffer<Outcome> = [];
                let old = copy!(inout dst, borrow src);
                let next = match old {
                    Outcome.Ok(t) => { Outcome.Ok(t) },
                    Outcome.Bad(b) => { match dst[1] {
                        Outcome.End => { Outcome.Bad(b) },
                        Outcome.Ok(t) => { Outcome.Ok(t) },
                        Outcome.Bad(c) => { Outcome.Bad(c) }
                    } },
                    Outcome.End => { old }
                };
                decode(next) + count(borrow src) * 10 + count(borrow dst)
            }
        """)
        self.assertEqual(program.run(), 123)

    def test_payload_contracts_at_construction_and_external_boundary(self):
        program = Program(TYPES + DECODE)
        with self.assertRaisesRegex(ContractViolation, "Outcome.Bad requires <= 255, got 256"):
            Program(TYPES + "fn bad() -> Outcome { Outcome.Bad(256) }").run("bad")
        with self.assertRaisesRegex(ContractViolation, "Outcome.Bad requires <= 255"):
            program.run("decode", Variant("Outcome", "Bad", MAX))
        with self.assertRaisesRegex(ContractViolation, "Token.kind requires <= 9"):
            program.run("decode", Variant("Outcome", "Ok", Record("Token", (10,))))
        for value in [
            Variant("Outcome", "Ok", Record("Other", (1,))),
            Variant("Outcome", "End", 0), Variant("Outcome", "Ok"), Variant("Outcome", "Unknown"),
            Variant("Outcome", "Bad", -1), Variant("Outcome", "Bad", True),
            Variant("Similar", "End"), Variant("Token", "End"), Record("Outcome", (0,)),
        ]:
            with self.subTest(value=value), self.assertRaises(SourceError):
                program.run("decode", value)

    def test_nominal_types(self):
        for body in [
            "decode(Similar.End)",
            "decode(Outcome.Ok(Other { kind: 2 }))",
            "decode(Outcome.Bad(Token { kind: 1 }))",
            "let a: [Outcome] = [Similar.End]; a.len()",
            "let mut b: Buffer<Outcome> = []; b.push!(Similar.End); b.len()",
            "match Similar.End { Outcome.End => {0}, Outcome.Ok(x) => {1}, Outcome.Bad(x) => {2} }",
            "if Outcome.End == Outcome.End { 1 } else { 0 }",
        ]:
            with self.subTest(body=body), self.assertRaises(SourceError):
                Program(TYPES + DECODE + "fn main() -> u64 {" + body + "}").run()
        with self.assertRaisesRegex(SourceError, "both Outcome and Similar"):
            Program(TYPES + """
                fn first<T>(l: T, r: T) -> T { l }
                fn main() -> u64 { decode(first(Outcome.End, Similar.End)) }
            """ + DECODE).run()

    def test_exhaustiveness_and_pattern_errors_even_in_unselected_branches(self):
        prefix = "enum E { Yes(u64), No } enum F { No } fn f(v:E)->u64 { if 0 == 1 { match v {"
        for arms in [
            "", "E.No => {0}", "E.Yes(x) => {x}, E.Yes(y) => {y}, E.No => {0}",
            "E.Yes(x) => {x}, F.No => {0}", "E.Yes(x) => {x}, _ => {0}",
            "E.Yes => {1}, E.No => {0}", "E.Yes(_) => {1}, E.No => {0}",
            "E.Yes(x) => {x}, E.No(y) => {y}", "E.Yes(x) => {x}, E.Other => {0}",
            "E.Yes(x) => x, E.No => {0}", "E.Yes(x) => {x} E.No => {0}",
            "E.Yes(v) => {v}, E.No => {0}", "E.Yes(x) => {let x = 3; x}, E.No => {0}",
            "E.Yes(x) => {if x > 0 {return x;} 1}, E.No => {0}",
        ]:
            with self.subTest(arms=arms), self.assertRaises(SourceError):
                Program(prefix + arms + "} } else { 0 } }")
        with self.assertRaisesRegex(SourceError, "unknown binding"):
            Program("enum E { A(u64) } fn main()->u64 { let v = match E.A(3) { E.A(x) => {x} }; x }").run()
        with self.assertRaisesRegex(SourceError, "duplicate binding"):
            Program("enum E { A(u64) } fn main!(borrow out:Console)->u64 { match E.A(3) { E.A(out) => {0} } }")

    def test_declaration_limits_and_constructor_shape(self):
        tags = ", ".join(f"V{i}" for i in range(16))
        wide = "enum E {" + tags + "} fn last()->E { E.V15 }"
        self.assertEqual(Program(wide).run("last"), Variant("E", "V15"))
        for decl in [
            "enum E {}", "enum E {" + tags + ", V16}", "enum E { A, A(u64) }",
            "enum E { A(E) }", "enum E { A(R) } struct R { x:u64 }",
            "enum E { A(F) } enum F { B }", "enum E { A } struct E { x:u64 }",
            "enum E { A(u64 != 1) }", "enum E { A(u64 < 0) }",
        ]:
            with self.subTest(decl=decl), self.assertRaises(SourceError):
                Program(decl + " fn main()->u64 { 0 }")
        for ctor in ("E.A", "E.A()", "E.A(1, 2)", "E.B()", "E.B(1)", "E.C"):
            with self.subTest(ctor=ctor), self.assertRaises(SourceError):
                Program("enum E { A(u64), B } fn f()->E {" + ctor + "}")


if __name__ == "__main__":
    unittest.main(verbosity=2)
