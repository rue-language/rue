"""Surface syntax for the isolated design experiment. Keep positions for diagnostics."""

import re
from dataclasses import dataclass

from oracle import MAX, PRECEDENCE, RELATION, RESERVED, TOKEN

# A qualified variant starts a match arm. Keep its separator distinct
# from the single colon in a field initializer after an opening brace.
TOKENS = re.compile(r"::|" + TOKEN.pattern)


class Error(ValueError):
    pass


@dataclass(frozen=True)
class Node:
    at: str
    op: str
    args: tuple


KEYWORDS = RESERVED | {
    "module",
    "use",
    "opaque",
    "using",
    "capability",
    "move",
    "where",
    "invariant",
    "spec",
    "over",
    "through",
}


class Parser:
    def __init__(self, file, source):
        self.file = str(file)
        self.source = source
        self.tokens = [
            (m[0], m.start())
            for m in TOKENS.finditer(source)
            if not m[0][0].isspace() and not m[0].startswith("//")
        ]
        self.tokens.append(("", len(source)))
        self.i = 0

    @property
    def at(self):
        pos = self.tokens[self.i][1]
        line = self.source.count("\n", 0, pos) + 1
        col = pos - self.source.rfind("\n", 0, pos)
        return f"{self.file}:{line}:{col}"

    @property
    def tok(self):
        return self.tokens[self.i][0]

    def accept(self, text):
        if self.tok != text:
            return False
        self.i += 1
        return True

    def need(self, text):
        if not self.accept(text):
            raise Error(f"{self.at}: expected {text!r}, found {self.tok!r}")

    def name(self):
        t = self.tok
        if not re.fullmatch("[a-zA-Z_][a-zA-Z_0-9]*", t) or t in KEYWORDS:
            raise Error(f"{self.at}: expected an identifier, found {t!r}")
        self.i += 1
        return t

    def number(self):
        n = self.tok.lstrip("0") or "0"
        if not re.fullmatch("[0-9]+", self.tok) or len(n) > 20 or int(n) > MAX:
            raise Error(f"{self.at}: expected a u64 literal")
        self.i += 1
        return int(n)

    def listing(self, end, parse):
        if self.accept(end):
            return []
        items = [parse()]
        while self.accept(","):
            items.append(parse())
        self.need(end)
        return items

    def ty(self):
        if self.accept("["):
            elem = self.ty()
            self.need("]")
            return "[" + elem + "]"
        if self.accept("Buffer"):
            self.need("<")
            elem = self.ty()
            if self.tok == ">=":
                self.tokens[self.i] = ("=", self.tokens[self.i][1] + 1)
            else:
                self.need(">")
            return "Buffer<" + elem + ">"
        for name in ("u64", "bool"):
            if self.accept(name):
                return name
        return self.name()

    def field(self):
        name = self.name()
        self.need(":")
        return [name, self.ty()]

    def payload(self, parse):
        if not self.accept("("):
            return None
        item = parse()
        self.need(")")
        return item

    def param(self):
        mode = "borrow" if self.accept("borrow") else "using" if self.accept("using") else "value"
        return [mode, *self.field()]

    def parse(self):
        self.need("module")
        mod = self.name()
        self.need(";")
        uses = []
        while self.accept("use"):
            uses.append(self.name())
            self.need(";")
        declarations = []
        while self.tok:
            at = self.at
            public = self.accept("pub")
            opaque = self.accept("opaque")
            kind = self.tok
            if kind not in ("struct", "enum", "type", "capability", "fn") or (
                opaque and kind != "struct"
            ):
                raise Error(f"{self.at}: expected a declaration")
            self.i += 1
            name = self.name()
            item = {"at": at, "module": mod, "public": public, "kind": kind, "name": name}
            if kind == "type":
                for word in ("=", "u64", "where"):
                    self.need(word)
                lo = self.number()
                for word in ("<=", "self", "<="):
                    self.need(word)
                item["bounds"] = [lo, self.number()]
                self.need(";")
            elif kind == "struct":
                self.need("{")
                fields, invariants = [], []
                while self.tok != "}":
                    if self.accept("invariant"):
                        a = self.name()
                        op = self.tok
                        if op not in RELATION:
                            raise Error(f"{self.at}: expected invariant comparison")
                        self.i += 1
                        invariants.append([a, op, self.name()])
                    else:
                        fields.append(self.field())
                    if not self.accept(","):
                        break
                self.need("}")
                item.update(fields=fields, invariants=invariants, opaque=opaque)
            elif kind == "enum":
                self.need("{")
                variants = []
                while self.tok != "}":
                    variants.append([self.name(), self.payload(self.ty)])
                    if not self.accept(","):
                        break
                self.need("}")
                item["variants"] = variants
            elif kind == "capability":
                self.need("{")
                self.need("fn")
                item["method"] = self.name()
                item["output"] = self.accept("!")
                self.need("(")
                self.name()
                self.need(":")
                self.need("u64")
                self.need(")")
                if not item["output"]:
                    self.need("->")
                    self.need("u64")
                self.need("}")
            else:
                bang = self.accept("!")
                self.need("(")
                params = self.listing(")", self.param)
                self.need("->")
                item.update(
                    bang=bang,
                    params=params,
                    result=self.ty(),
                    safe=self.accept("no_panic"),
                    body=self.block(),
                )
            declarations.append(item)
        return mod, uses, declarations

    def block(self):
        self.need("{")
        body = []
        while not self.accept("}"):
            body.append(self.statement())
        return body

    def statement(self):
        at = self.at
        if self.accept("match"):
            source = self.expr()
            self.need("{")
            arms = []
            while not self.accept("}"):
                start = self.at
                ty = self.name()
                self.need("::")
                name = self.name()
                binder = self.payload(self.name)
                self.need("=>")
                arms.append((start, ty, name, binder, self.block()))
                self.accept(",")
            return Node(at, "match", (source, arms))
        if self.accept("if"):
            # A conjunction with no else is nested control flow. Each
            # successive condition sees the previous one's true facts.
            conditions = [self.expr(3)]
            while self.accept("&&"):
                conditions.append(self.expr(3))
            yes = self.block()
            if len(conditions) > 1 and self.tok == "else":
                raise Error(f"{self.at}: use nested ifs for a conjunction with else")
            for cond in reversed(conditions[1:]):
                yes = [Node(cond.at, "if", (cond, yes, []))]
            no = self.block() if self.accept("else") else []
            return Node(at, "if", (conditions[0], yes, no))
        if self.accept("for"):
            name = self.name()
            self.need("in")
            if self.tok in ("borrow", "move"):
                mode = self.tok
                self.i += 1
                source = self.expr()
                return Node(at, "each", (name, mode, source, self.block()))
            lo = self.expr()
            self.need("..")
            return Node(at, "for", (name, lo, self.expr(), self.block()))
        if self.accept("return"):
            stmt = Node(at, "return", (self.expr(),))
        elif self.accept("let"):
            mutable = self.accept("mut")
            name = self.name()
            ty = self.ty() if self.accept(":") else None
            self.need("=")
            stmt = Node(at, "let", (name, mutable, ty, self.expr()))
        else:
            name = self.name()
            if self.accept("="):
                stmt = Node(at, "assign", (name, self.expr()))
            else:
                self.need(".")
                method = self.name()
                self.need("!")
                self.need("(")
                stmt = Node(at, "effect", (name, method, self.listing(")", self.expr)))
        self.need(";")
        return stmt

    def initializer(self):
        name = self.name()
        self.need(":")
        return name, self.expr()

    def arg(self):
        if self.accept("using"):
            return "using", self.name()
        return ("borrow" if self.accept("borrow") else "value"), self.expr()

    def expr(self, minimum=1):
        at = self.at
        if self.accept("("):
            e = self.expr()
            self.need(")")
        elif self.accept("["):
            self.need("]")
            e = Node(at, "empty", ())
        elif self.accept("move"):
            e = Node(at, "move", (self.name(),))
        elif self.tok in ("true", "false"):
            e = Node(at, "lit", (int(self.tok == "true"), "bool"))
            self.i += 1
        elif self.tok.isdecimal():
            e = Node(at, "lit", (self.number(), "u64"))
        else:
            name = self.name()
            if self.accept("::"):
                e = Node(at, "variant", (name, self.name(), self.payload(self.expr)))
            elif (
                self.tok == "{"
                and self.i + 2 < len(self.tokens)
                and self.tokens[self.i + 2][0] == ":"
            ):
                self.need("{")
                e = Node(at, "pack", (name, self.listing("}", self.initializer)))
            elif self.tok in ("!", "("):
                bang = self.accept("!")
                self.need("(")
                e = Node(at, "call", (name, bang, self.listing(")", self.arg)))
            else:
                e = Node(at, "name", (name,))
        while True:
            if self.accept("."):
                field = self.name()
                if field == "remove" and self.accept("!"):
                    self.need("(")
                    index = self.expr()
                    self.need(")")
                    e = Node(at, "remove", (e, index))
                elif field == "len" and self.tok == "(" and self.tokens[self.i + 1][0] == ")":
                    self.need("(")
                    self.need(")")
                    e = Node(at, "len", (e,))
                elif self.accept("("):
                    arg = self.expr()
                    self.need(")")
                    e = Node(at, "service", (e, field, arg))
                else:
                    e = Node(at, "field", (e, field))
            elif self.accept("["):
                e = Node(at, "at", (e, self.expr()))
                self.need("]")
            elif PRECEDENCE.get(self.tok, 0) >= minimum:
                op = self.tok
                if op in ("&&", "||"):
                    raise Error(f"{self.at}: use nested if statements")
                self.i += 1
                e = Node(at, "bin", (op, e, self.expr(PRECEDENCE[op] + 1)))
            else:
                return e
