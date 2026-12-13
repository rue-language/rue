//! Recursive descent over the ownership dialect, with a precedence parser for
//! expressions. Tokens borrow the source. Only the lookahead and AST survive a
//! token boundary, so a long input does not require a second copy as tokens.
use crate::ast::{Decl, Expr, FnDecl, Kind, Module, Pattern, Stmt, E, S};
use crate::ir::{Enum, Record, Ty};

type Parsed<T> = Result<T, String>;
// Reserve three more nodes for the deepest leaf of a 64-decision
// kernel (return statement, subtraction and its right operand).
const MAX_DEPTH: usize = 64 + 3;

#[derive(Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    line: usize,
    column: usize,
}

#[derive(Clone, Copy)]
struct Lexer<'a> {
    rest: &'a str,
    line: usize,
    column: usize,
}

impl<'a> Lexer<'a> {
    fn next(&mut self) -> Token<'a> {
        while let Some(ch) = self.rest.chars().next() {
            if self.rest.starts_with("//") {
                let n = self.rest.find('\n').unwrap_or(self.rest.len());
                self.column += self.rest[..n].chars().count();
                self.rest = &self.rest[n..];
            } else if ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch) {
                self.rest = &self.rest[ch.len_utf8()..];
                if ch == '\n' {
                    self.line += 1;
                    self.column = 1;
                } else {
                    self.column += 1;
                }
            } else {
                break;
            }
        }

        let s = self.rest;
        let n = match s.as_bytes() {
            [] => 0,
            [b'a'..=b'z' | b'A'..=b'Z' | b'_', ..] => s
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                .count(),
            [b'0'..=b'9', ..] => s.bytes().take_while(u8::is_ascii_digit).count(),
            [b'-', b'>', ..]
            | [b'=' | b'!' | b'<' | b'>', b'=', ..]
            | [b'=', b'>', ..]
            | [b':', b':', ..]
            | [b'&', b'&', ..]
            | [b'|', b'|', ..]
            | [b'.', b'.', ..] => 2,
            _ => s.chars().next().unwrap().len_utf8(),
        };
        let tok = Token {
            text: &s[..n],
            line: self.line,
            column: self.column,
        };
        self.rest = &s[n..];
        // Identifiers, numbers and operators are ASCII. An unknown token
        // occupies one Unicode scalar and produces a parser diagnostic.
        self.column += tok.text.chars().count();
        tok
    }
}

fn reserved(name: &str) -> bool {
    matches!(
        name,
        "_" | "borrow"
            | "fn"
            | "inout"
            | "let"
            | "linear"
            | "mut"
            | "if"
            | "else"
            | "while"
            | "loop"
            | "for"
            | "in"
            | "match"
            | "return"
            | "yield"
            | "break"
            | "comptime"
            | "continue"
            | "true"
            | "false"
            | "struct"
            | "enum"
            | "impl"
            | "self"
            | "Self"
            | "drop"
            | "pub"
            | "const"
            | "checked"
            | "ptr"
            | "i8"
            | "i16"
            | "i32"
            | "i64"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "bool"
            | "type"
            | "f32"
            | "f64"
            | "interface"
            | "unchecked"
            | "module"
            | "use"
            | "opaque"
            | "using"
            | "capability"
            | "move"
            | "where"
            | "invariant"
            | "spec"
            | "over"
            | "through"
    )
}

const RELATION: u8 = 3;

fn precedence(op: &str) -> u8 {
    match op {
        "||" => 1,
        "&&" => 2,
        "==" | "!=" | "<" | "<=" | ">" | ">=" => RELATION,
        "+" | "-" => 4,
        "*" | "/" | "%" => 5,
        _ => 0,
    }
}

pub fn parse(file: &str, source: &str) -> Parsed<Module> {
    let mut lexer = Lexer {
        rest: source,
        line: 1,
        column: 1,
    };
    let tok = lexer.next();
    Parser { file, lexer, tok }.module()
}

struct Parser<'a> {
    file: &'a str,
    lexer: Lexer<'a>,
    tok: Token<'a>,
}

impl<'a> Parser<'a> {
    fn at(&self) -> String {
        format!("{}:{}:{}", self.file, self.tok.line, self.tok.column)
    }

    fn expected(&self, what: &str) -> String {
        let got = match self.tok.text {
            "" => "end of input".to_owned(),
            s if s.len() > 64 => format!("{:?}…", s.chars().take(64).collect::<String>()),
            s => format!("{s:?}"),
        };
        format!("{}: expected {what}, found {got}", self.at())
    }

    fn depth(&self, used: usize) -> Parsed<()> {
        if used > MAX_DEPTH {
            return Err(format!("{}: nesting exceeds {MAX_DEPTH}", self.at()));
        }
        Ok(())
    }

    fn bump(&mut self) -> &'a str {
        let old = self.tok.text;
        self.tok = self.lexer.next();
        old
    }

    fn eat(&mut self, s: &str) -> bool {
        if self.tok.text == s {
            self.bump();
            true
        } else {
            false
        }
    }

    fn need(&mut self, s: &str) -> Parsed<()> {
        if !self.eat(s) {
            return Err(self.expected(&format!("{s:?}")));
        }
        Ok(())
    }

    fn name(&mut self) -> Parsed<String> {
        let s = self.tok.text;
        if !s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') || reserved(s) {
            return Err(self.expected("an identifier"));
        }
        Ok(self.bump().to_owned())
    }

    fn number(&mut self) -> Parsed<u64> {
        let n = self
            .tok
            .text
            .parse()
            .map_err(|_| self.expected("a u64 literal"))?;
        self.bump();
        Ok(n)
    }

    fn list<T>(
        &mut self,
        end: &str,
        mut item: impl FnMut(&mut Self) -> Parsed<T>,
    ) -> Parsed<Vec<T>> {
        let mut values = Vec::new();
        if !self.eat(end) {
            loop {
                values.push(item(self)?);
                if !self.eat(",") {
                    self.need(end)?;
                    break;
                }
            }
        }
        Ok(values)
    }

    // A variant has either no payload (bare name) or exactly one value.
    // Its declaration, constructor and pattern all use the same convention.
    fn parenthesized<T>(&mut self, item: impl FnOnce(&mut Self) -> Parsed<T>) -> Parsed<Option<T>> {
        if !self.eat("(") {
            return Ok(None);
        }
        let value = item(self)?;
        self.need(")")?;
        Ok(Some(value))
    }

    fn ty(&mut self, level: usize) -> Parsed<Ty> {
        self.depth(level)?;
        if self.eat("[") {
            let elem = self.ty(level + 1)?;
            self.need("]")?;
            Ok(format!("[{elem}]"))
        } else if self.eat("Buffer") {
            self.need("<")?;
            let elem = self.ty(level + 1)?;
            // In Buffer<T>=[], the comparison token closes the type and
            // leaves a standalone assignment at the following column.
            if self.tok.text == ">=" {
                self.tok.text = "=";
                self.tok.column += 1;
            } else {
                self.need(">")?;
            }
            Ok(format!("Buffer<{elem}>"))
        } else if matches!(self.tok.text, "u64" | "bool") {
            Ok(self.bump().to_owned())
        } else {
            self.name()
        }
    }

    fn field(&mut self) -> Parsed<(String, Ty)> {
        let name = self.name()?;
        self.need(":")?;
        Ok((name, self.ty(0)?))
    }

    fn mode(&mut self) -> &'static str {
        if self.eat("borrow") {
            "borrow"
        } else if self.eat("using") {
            "using"
        } else {
            "value"
        }
    }

    fn module(mut self) -> Parsed<Module> {
        self.need("module")?;
        let name = self.name()?;
        self.need(";")?;
        let mut uses = Vec::new();
        while self.eat("use") {
            uses.push(self.name()?);
            self.need(";")?;
        }
        let mut decls = Vec::new();
        while !self.tok.text.is_empty() {
            decls.push(self.declaration()?);
        }
        Ok(Module { name, uses, decls })
    }

    fn declaration(&mut self) -> Parsed<Decl> {
        let at = self.at();
        let public = self.eat("pub");
        let opaque = self.eat("opaque");
        if opaque && self.tok.text != "struct" {
            return Err(self.expected("struct after opaque"));
        }
        let kind = if self.eat("type") {
            let name = self.name()?;
            self.need("=")?;
            self.need("u64")?;
            self.need("where")?;
            let lo = self.number()?;
            self.need("<=")?;
            self.need("self")?;
            self.need("<=")?;
            let hi = self.number()?;
            self.need(";")?;
            Kind::Range(name, lo, hi)
        } else if self.eat("struct") {
            let name = self.name()?;
            self.need("{")?;
            let mut fields = Vec::new();
            let mut invariants = Vec::new();
            while self.tok.text != "}" {
                if self.eat("invariant") {
                    let lhs = self.name()?;
                    if precedence(self.tok.text) != RELATION {
                        return Err(self.expected("a comparison in the invariant"));
                    }
                    let op = self.bump().to_owned();
                    invariants.push((lhs, op, self.name()?));
                } else {
                    fields.push(self.field()?);
                }
                if !self.eat(",") {
                    break;
                }
            }
            self.need("}")?;
            Kind::Struct(
                Record {
                    name,
                    fields,
                    invariants,
                },
                opaque,
            )
        } else if self.eat("enum") {
            let name = self.name()?;
            self.need("{")?;
            let mut variants = Vec::new();
            while self.tok.text != "}" {
                let variant = self.name()?;
                let payload = self.parenthesized(|p| p.ty(0))?;
                variants.push((variant, payload));
                if !self.eat(",") {
                    break;
                }
            }
            self.need("}")?;
            Kind::Enum(Enum { name, variants })
        } else if self.eat("capability") {
            let name = self.name()?;
            self.need("{")?;
            self.need("fn")?;
            let method = self.name()?;
            let output = self.eat("!");
            self.need("(")?;
            self.name()?;
            self.need(":")?;
            self.need("u64")?;
            self.need(")")?;
            if !output {
                self.need("->")?;
                self.need("u64")?;
            }
            self.need("}")?;
            Kind::Capability(name, method, output)
        } else if self.eat("fn") {
            let name = self.name()?;
            let bang = self.eat("!");
            self.need("(")?;
            let params = self.list(")", |p| {
                let mode = p.mode().to_owned();
                let (id, ty) = p.field()?;
                Ok((mode, id, ty))
            })?;
            self.need("->")?;
            let result = self.ty(0)?;
            let safe = self.eat("no_panic");
            let body = self.block(0)?;
            Kind::Fn(FnDecl {
                name,
                bang,
                params,
                result,
                safe,
                body,
            })
        } else {
            return Err(self.expected("a declaration"));
        };
        Ok(Decl { at, public, kind })
    }

    fn block(&mut self, level: usize) -> Parsed<Vec<Stmt>> {
        self.depth(level)?;
        self.need("{")?;
        let mut body = Vec::new();
        while !self.eat("}") {
            if self.tok.text.is_empty() {
                return Err(self.expected("a closing brace"));
            }
            body.push(self.statement(level + 1)?);
        }
        Ok(body)
    }

    fn statement(&mut self, level: usize) -> Parsed<Stmt> {
        self.depth(level)?;
        let at = self.at();
        let kind = if self.eat("if") {
            self.conditional(level)?
        } else if self.eat("match") {
            let value = self.value(level)?;
            self.need("{")?;
            let mut arms = Vec::new();
            while !self.eat("}") {
                let at = self.at();
                let ty = self.name()?;
                self.need("::")?;
                let variant = self.name()?;
                let binder = self.parenthesized(Self::name)?;
                self.need("=>")?;
                let body = self.block(level)?;
                arms.push(Pattern {
                    at,
                    ty,
                    variant,
                    binder,
                    body,
                });
                self.eat(",");
            }
            S::Match(value, arms)
        } else if self.eat("for") {
            let name = self.name()?;
            self.need("in")?;
            if matches!(self.tok.text, "borrow" | "move") {
                let mode = self.bump().to_owned();
                S::Each(name, mode, self.value(level)?, self.block(level)?)
            } else {
                let lo = self.value(level)?;
                self.need("..")?;
                S::For(name, lo, self.value(level)?, self.block(level)?)
            }
        } else {
            let simple = if self.eat("return") {
                S::Return(self.value(level)?)
            } else if self.eat("let") {
                let mutable = self.eat("mut");
                let name = self.name()?;
                let ty = if self.eat(":") {
                    Some(self.ty(0)?)
                } else {
                    None
                };
                self.need("=")?;
                S::Let(name, mutable, ty, self.value(level)?)
            } else {
                let name = self.name()?;
                if self.eat("=") {
                    S::Assign(name, self.value(level)?)
                } else {
                    self.need(".")?;
                    let method = self.name()?;
                    self.need("!")?;
                    self.need("(")?;
                    S::Effect(name, method, self.list(")", |p| p.value(level))?)
                }
            };
            self.need(";")?;
            simple
        };
        Ok(Stmt { at, kind })
    }

    fn conditional(&mut self, mut level: usize) -> Parsed<S> {
        // Each successful test contributes facts to the following guard.
        // An else on a conjunction needs explicit nesting in this dialect.
        let first = self.expr(RELATION, level, &mut 0)?;
        let mut guards = Vec::new();
        while self.eat("&&") {
            level += 1;
            guards.push(self.expr(RELATION, level, &mut 0)?);
        }
        let mut yes = self.block(level)?;
        if !guards.is_empty() && self.tok.text == "else" {
            return Err(format!(
                "{}: use nested ifs for a conjunction with else",
                self.at()
            ));
        }
        for test in guards.into_iter().rev() {
            yes = vec![Stmt {
                at: test.at.clone(),
                kind: S::If(test, yes, vec![]),
            }];
        }
        let no = if self.eat("else") {
            self.block(level)?
        } else {
            vec![]
        };
        Ok(S::If(first, yes, no))
    }

    fn value(&mut self, level: usize) -> Parsed<Expr> {
        self.expr(1, level, &mut 0)
    }

    fn primary(&mut self, level: usize, height: &mut usize) -> Parsed<Expr> {
        let at = self.at();
        let kind = if self.eat("(") {
            let inner = self.expr(1, level, height)?;
            self.need(")")?;
            return Ok(inner);
        } else if self.eat("[") {
            self.need("]")?;
            E::Empty
        } else if self.eat("move") {
            E::Move(self.name()?)
        } else if matches!(self.tok.text, "true" | "false") {
            E::Lit(u64::from(self.bump() == "true"), "bool".into())
        } else if self.tok.text.starts_with(|c: char| c.is_ascii_digit()) {
            E::Lit(self.number()?, "u64".into())
        } else {
            let name = self.name()?;
            // A brace can also open an if or for body. A record initializer
            // always starts with a named field followed by a colon.
            let mut ahead = self.lexer;
            if self.eat("::") {
                let variant = self.name()?;
                let payload = self.parenthesized(|p| p.expr(1, level, height).map(Box::new))?;
                E::Variant(name, variant, payload)
            } else if self.tok.text == "{" && {
                ahead.next();
                ahead.next().text == ":"
            } {
                self.bump();
                E::Pack(
                    name,
                    self.list("}", |p| {
                        let field = p.name()?;
                        p.need(":")?;
                        Ok((field, p.expr(1, level, height)?))
                    })?,
                )
            } else if matches!(self.tok.text, "!" | "(") {
                let bang = self.eat("!");
                self.need("(")?;
                E::Call(
                    name,
                    bang,
                    self.list(")", |p| {
                        let mode = p.mode();
                        let arg = if mode == "using" {
                            Expr {
                                at: p.at(),
                                kind: E::Name(p.name()?),
                            }
                        } else {
                            p.expr(1, level, height)?
                        };
                        Ok((mode.to_owned(), arg))
                    })?,
                )
            } else {
                E::Name(name)
            }
        };
        Ok(Expr { at, kind })
    }

    // Limit both recursive descent (level) and the tree consumed later
    // (height). Iterative parsing alone would allow an unbounded left spine
    // from e.g. x.f.f.f or a+b+c, enough to overflow a later pass or Drop.
    fn expr(&mut self, min: u8, level: usize, parent_height: &mut usize) -> Parsed<Expr> {
        self.depth(level + 1)?;
        let at = self.at();
        let mut height = 0;
        let mut term = self.primary(level + 1, &mut height)?;
        loop {
            height += 1;
            self.depth(level + height)?;
            let kind = if self.eat(".") {
                let field = self.name()?;
                let mut ahead = self.lexer;
                if field == "remove" && self.eat("!") {
                    self.need("(")?;
                    let index = self.expr(1, level + 1, &mut height)?;
                    self.need(")")?;
                    E::Remove(Box::new(term), Box::new(index))
                } else if field == "len" && self.tok.text == "(" && ahead.next().text == ")" {
                    self.bump();
                    self.bump();
                    E::Len(Box::new(term))
                } else if self.eat("(") {
                    let arg = self.expr(1, level + 1, &mut height)?;
                    self.need(")")?;
                    E::Service(Box::new(term), field, Box::new(arg))
                } else {
                    E::Field(Box::new(term), field)
                }
            } else if self.eat("[") {
                let index = self.expr(1, level + 1, &mut height)?;
                self.need("]")?;
                E::At(Box::new(term), Box::new(index))
            } else {
                let prec = precedence(self.tok.text);
                if prec < min {
                    break;
                }
                if prec < RELATION {
                    return Err(format!("{}: use nested if statements", self.at()));
                }
                let op = self.bump().to_owned();
                let rhs = self.expr(prec + 1, level + 1, &mut height)?;
                E::Bin(op, Box::new(term), Box::new(rhs))
            };
            term = Expr {
                at: at.clone(),
                kind,
            };
        }
        *parent_height = (*parent_height).max(height);
        Ok(term)
    }
}

#[cfg(test)]
mod tests;
