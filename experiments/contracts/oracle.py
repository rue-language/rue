"""Concrete interpreter for Rue contracts examples, using Python integers.

Run with ``python3 oracle.py FILE``. The interpreter checks declared requires,
ensures, record field refinements and variant payloads during concrete execution.
Stream entry points read bytes from stdin and return an exit status.
"""

import argparse
from collections import deque
from dataclasses import dataclass
import operator
from pathlib import Path
import re
import sys
from typing import Callable, Optional, Union


MAX = (1 << 64) - 1
UNSIGNED = {"u8": 255, "u16": 65535, "u32": (1 << 32) - 1, "u64": MAX}
SCALARS = {**UNSIGNED, "bool": 1}
MAX_INPUT = 16 * 1024 * 1024
DEFAULT_FUEL = 10_000
RESERVED = frozenset("""
    _ borrow fn inout let linear mut if else while loop for in match return yield break
    comptime continue true false struct enum impl self Self drop pub const checked ptr
    i8 i16 i32 i64 u8 u16 u32 u64 bool type f32 f64 interface unchecked
""".split())
TOKEN = re.compile(r'[ \t\r\n]+|//[^\n]*|"(?:[^"\\\r\n]|\\[^\r\n])*"|'
                   r"[a-zA-Z_][a-zA-Z_0-9]*|[0-9]+|"
                   r"->|=>|==|!=|<=|>=|&&|\|\||\.\.|[(){}\[\]:;,.!=+*/%<>|-]|.")
ESCAPES = {"\\": "\\", '"': '"', "n": "\n", "r": "\r", "t": "\t"}
RELATION = {"==": operator.eq, "!=": operator.ne, "<": operator.lt,
            "<=": operator.le, ">": operator.gt, ">=": operator.ge}
ARITHMETIC = {"+": operator.add, "-": operator.sub, "*": operator.mul,
              "/": operator.floordiv, "%": operator.mod}
PRECEDENCE = {"||": 1, "&&": 2, **dict.fromkeys(RELATION, 3),
              "+": 4, "-": 4, "*": 5, "/": 5, "%": 5}


class SourceError(ValueError):
    pass


class ContractViolation(ValueError):
    pass


class Trap(ArithmeticError):
    pass


class EvaluationLimit(RuntimeError):
    pass


class Narrow(int):
    """An unsigned word whose type survives let bindings and calls."""

    def __new__(cls, value, ty):
        word = super().__new__(cls, value)
        word.ty = ty
        return word


def checked_word(ty, value):
    if not 0 <= value <= UNSIGNED[ty]:
        raise Trap(f"{ty} overflow converting {value}")
    return int(value) if ty == "u64" else Narrow(value, ty)


@dataclass
class Local:
    # Scope copies share a cell so assignment can update an outer binding.
    # Reading the variable always yields an immutable scalar snapshot.
    ty: str
    lo: int
    hi: int
    value: Union[int, bool] = 0

    def store(self, name, value):
        if value_type(value) != self.ty:
            raise SourceError(f"{name} expects {self.ty}, got {value_type(value)}")
        if not self.lo <= value <= self.hi:
            raise ContractViolation(f"{name} invariant [{self.lo}, {self.hi}] violated by {value}")
        self.value = value


@dataclass
class Function:
    params: dict
    bang: bool
    console: bool
    type_parameter: Optional[str]
    result_type: str
    requires: list
    ensures: list
    body: tuple
    no_panic: bool


@dataclass(frozen=True)
class Record:
    name: str
    values: tuple


@dataclass(frozen=True)
class Variant:
    name: str
    tag: str
    payload: Optional[Union[int, Record, "Variant"]] = None


@dataclass(frozen=True)
class Opaque:
    # Preserve the generic boundary through copies and forwarding. Even a
    # concrete runtime instantiation cannot be used as a typed loan of T.
    value: object


@dataclass(frozen=True)
class ScalarInput:
    """Keep a snapshot of external words. Box narrow values only when read."""
    element: str
    words: Union[bytes, tuple]

    def __len__(self):
        return len(self.words)

    def __getitem__(self, index):
        value = self.words[index]
        if self.element == "bool":
            return bool(value)
        return checked_word(self.element, value)


@dataclass(frozen=True)
class Slice:
    element_type: str
    values: Union[bytes, tuple, list, ScalarInput]


@dataclass
class Buffer:
    element_type: str
    values: list

    def view(self):
        # The view shares storage. Only Buffer permits mutation.
        return Slice(self.element_type, self.values)


@dataclass
class Execution:
    emit: Optional[Callable[[int], None]]
    write: Optional[Callable[[bytes], None]]
    fuel: int = DEFAULT_FUEL


def value_type(value):
    if type(value) is int:
        return "u64"
    if type(value) is bool:
        return "bool"
    if isinstance(value, Narrow):
        return value.ty
    if isinstance(value, Opaque):
        return "<opaque>"
    if isinstance(value, Buffer):
        return f"Buffer<{value.element_type}>"
    if isinstance(value, Slice):
        return f"[{value.element_type}]"
    if isinstance(value, (Record, Variant)):
        return value.name
    raise SourceError("expected a Rue value")


class Parser:
    def __init__(self, source):
        self.positions = deque()
        self.tokens = self.lex(source)
        self.current = next(self.tokens, "")
        self.following = next(self.tokens, "")
        self.third = next(self.tokens, "")
        self.fourth = next(self.tokens, "")
        self.console = None
        self.records = {}
        self.enums = {}
        # Insertion order preserves the source order of interleaved type declarations.
        self.widths = {}
        self.depths = {}
        self.scope = set()
        self.spec_calls = None

    def lex(self, source):
        # Only potential spec sources need positions. Keep character offsets
        # for the tokens in the lookahead window, including the current one.
        located = "spec" in source
        for match in TOKEN.finditer(source):
            token = match.group()
            if token[0] in " \t\r\n" or token.startswith("//"):
                continue
            if located:
                self.positions.append(match.start())
            yield token

    def take(self):
        token = self.current
        if self.positions:
            self.positions.popleft()
        self.current, self.following = self.following, self.third
        self.third, self.fourth = self.fourth, next(self.tokens, "")
        return token

    def accept(self, token):
        if self.current == token:
            self.take()
            return True
        return False

    def expect(self, token):
        if not self.accept(token):
            raise SourceError(f"expected {token!r}, found {self.current!r}")

    def name(self):
        token = self.take()
        if token in RESERVED or not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]*", token):
            raise SourceError(f"expected name, found {token!r}")
        return token

    def number(self):
        token = self.take()
        if not re.fullmatch(r"[0-9]+", token):
            raise SourceError(f"expected a decimal u64, found {token!r}")
        digits = token.lstrip("0") or "0"
        if len(digits) > 20 or int(digits) > MAX:
            raise SourceError("literal exceeds u64")
        return int(digits)

    def string(self):
        token = self.take()
        if len(token) < 2 or not token.endswith('"'):
            raise SourceError("expected a complete string literal")
        result = bytearray()
        characters = iter(token[1:-1])
        for char in characters:
            if char == "\\":
                escaped = next(characters, None)
                if escaped not in ESCAPES:
                    raise SourceError(f"unsupported string escape {escaped!r}")
                result.append(ord(ESCAPES[escaped]))
            else:
                if not " " <= char <= "~":
                    raise SourceError("string literals require printable ASCII")
                result.append(ord(char))
        return bytes(result)

    def relation(self):
        token = self.take()
        if token not in RELATION:
            raise SourceError(f"expected comparison, found {token!r}")
        return token

    def type_name(self, type_parameter):
        if self.current in SCALARS:
            return self.take()
        name = self.name()
        if name != type_parameter and name not in self.records and name not in self.enums:
            raise SourceError(f"unknown type {name!r}")
        return name

    def element_type(self):
        self.expect("[")
        element = self.type_name(None)
        self.expect("]")
        return element

    def buffer_element(self, binding=False):
        self.expect("Buffer")
        self.expect("<")
        element = self.type_name(None)
        if not binding or not self.accept(">="):
            self.expect(">")
            if binding:
                self.expect("=")
        return element

    def declared_type(self):
        name = self.name()
        if name in ("Console", "Buffer", "u64") or name in self.records or name in self.enums:
            raise SourceError(f"duplicate type {name!r}")
        self.expect("{")
        return name

    def scalar_bound(self, ty="u64"):
        if self.current not in RELATION:
            return None
        if ty not in UNSIGNED:
            raise SourceError("expected unsigned type for a bound")
        op, limit = self.relation(), self.number()
        if op == "!=" and limit not in (0, UNSIGNED[ty]):
            raise SourceError(f"a != contract requires zero or the {ty} maximum")
        self.interval(ty, [(op, limit)])
        return op, limit

    @staticmethod
    def interval(ty, predicates):
        lo, hi = 0, SCALARS[ty]
        for op, n in predicates:
            if op == "!=":
                op = ">" if n == 0 else "<"
            if op in ("==", ">", ">="):
                lo = max(lo, n + (op == ">"))
            if op in ("==", "<", "<="):
                hi = min(hi, n - (op == "<"))
        if lo > hi:
            raise SourceError("empty contract interval")
        return lo, hi

    def register_type(self, name, members, *, enum):
        types = [ty for ty, _ in members.values()]
        widths = [0 if ty is None else self.widths.get(ty, 1) for ty in types]
        width = 1 + max(widths) if enum else sum(widths)
        if width > 17:
            raise SourceError(f"{name} exceeds 17 logical words")
        depth = 1 + max(self.depths.get(ty, 0) for ty in types)
        if depth > 32:
            raise SourceError(f"{name} exceeds 32 nested type declarations")
        self.widths[name] = width
        self.depths[name] = depth

    def record_declaration(self):
        name = self.declared_type()
        fields = {}
        while not self.accept("}"):
            field = self.name()
            if field in fields:
                raise SourceError(f"duplicate field {name}.{field}")
            self.expect(":")
            ty = self.type_name(None)
            fields[field] = (ty, self.scalar_bound(ty))
            if not self.accept(","):
                self.expect("}")
                break
        if not 1 <= len(fields) <= 16:
            raise SourceError(f"{name} must declare 1 to 16 fields")
        self.register_type(name, fields, enum=False)
        self.records[name] = fields

    def enum_declaration(self):
        name = self.declared_type()
        variants = {}
        while not self.accept("}"):
            tag = self.name()
            if tag in variants:
                raise SourceError(f"duplicate variant {name}.{tag}")
            payload = bound = None
            if self.accept("("):
                payload = self.type_name(None)
                bound = self.scalar_bound(payload)
                self.expect(")")
            variants[tag] = (payload, bound)
            if not self.accept(","):
                self.expect("}")
                break
        if not 1 <= len(variants) <= 16:
            raise SourceError(f"{name} must declare 1 to 16 variants")
        self.register_type(name, variants, enum=True)
        self.enums[name] = variants

    def postconditions(self, params, result_type):
        ensures = []
        length_bound = False
        while self.accept("ensures"):
            if result_type not in UNSIGNED:
                raise SourceError("ensures requires an unsigned result")
            self.expect("result")
            if self.following and self.following[0].isdigit():
                if self.current not in RELATION:
                    raise SourceError("expected a comparison after result")
                op, bound = self.scalar_bound(result_type)
            else:
                op = self.relation()
                bound = self.name()
                if (length_bound or result_type != "u64" or op != "<="
                        or not params.get(bound, "").startswith("[")):
                    raise SourceError("length postcondition needs 'result <= parameter.len()' on a borrowed slice")
                self.expect(".")
                self.expect("len")
                self.expect("(")
                self.expect(")")
                length_bound = True
            ensures.append((op, bound))
        if ensures:
            self.interval(result_type, [(op, n) for op, n in ensures if type(n) is int])
        return ensures

    def declarations(self):
        while self.current in ("struct", "enum"):
            if self.take() == "struct":
                self.record_declaration()
            else:
                self.enum_declaration()
        functions = {}
        while self.accept("fn"):
            name = self.name()
            if name in functions or name in self.enums or name in self.records:
                raise SourceError(f"duplicate function {name!r}")
            self.bang = self.accept("!")
            type_parameter = None
            if self.accept("<"):
                type_parameter = self.name()
                if (type_parameter in ("u64", "Console", "Buffer")
                        or type_parameter in self.records or type_parameter in self.enums):
                    raise SourceError(f"type parameter {type_parameter!r} conflicts with an existing type")
                self.expect(">")
            self.expect("(")
            self.console = None
            params = {}
            while self.current != ")":
                borrowed = self.accept("borrow")
                mutable = not borrowed and self.accept("inout")
                param = self.name()
                if param in params or param == self.console:
                    raise SourceError(f"duplicate parameter {param!r}")
                self.expect(":")
                if mutable:
                    if not self.bang:
                        raise SourceError("inout parameters require a '!' function")
                    params[param] = f"Buffer<{self.buffer_element()}>"
                elif not borrowed:
                    params[param] = self.type_name(type_parameter)
                elif not params and self.console is None and self.accept("Console"):
                    self.console = param
                elif self.current == "[":
                    params[param] = f"[{self.element_type()}]"
                else:
                    # The loan is a parameter mode, never a first-class type.
                    # Only concrete types (not an opaque T) can be borrowed.
                    if name == "main":
                        raise SourceError("main cannot accept a borrowed value parameter")
                    params[param] = "&" + self.type_name(None)
                if not self.accept(","):
                    break
            self.expect(")")
            if self.bang and self.console is None and not any(t.startswith("Buffer<") for t in params.values()):
                raise SourceError("'!' requires a Console or inout Buffer")
            if type_parameter is not None and type_parameter not in params.values():
                raise SourceError(f"{name} must use {type_parameter} in a parameter type")
            self.expect("->")
            result_type = self.type_name(type_parameter)
            no_panic = self.accept("no_panic")
            requires = []
            while self.accept("requires"):
                param = self.name()
                if param not in params:
                    raise SourceError(f"unknown parameter {param!r}")
                ty = params[param].removeprefix("&")
                if ty not in UNSIGNED:
                    raise SourceError("requires needs an unsigned parameter")
                bound = self.scalar_bound(ty)
                if bound is None:
                    raise SourceError("expected a comparison after parameter")
                requires.append((param, *bound))
            for param in {p for p, _, _ in requires}:
                self.interval(params[param].removeprefix("&"),
                              [(op, n) for p, op, n in requires if p == param])
            ensures = self.postconditions(params, result_type)
            self.expect("{")
            self.scope = set(params)
            self.mutable = set()
            body = self.body(tail=True)
            self.expect("}")
            functions[name] = Function(params, self.bang, self.console is not None, type_parameter,
                                       result_type, requires, ensures, body, no_panic)
        if not functions:
            raise SourceError("expected at least one function")
        return functions

    def specifications(self, source, functions):
        # Convert successive boundaries once, preserving every byte between
        # the opening and closing braces, including comments and whitespace.
        cursor = offset = 0

        def byte_offset(after=0):
            nonlocal cursor, offset
            if not self.positions:
                raise SourceError("unterminated specification")
            position = self.positions[0] + after
            offset += len(source[cursor:position].encode("utf-8"))
            cursor = position
            return offset

        production_end = byte_offset()
        specs = []
        targets = set()
        while self.current:
            self.expect("spec")
            name = self.name()
            if len(specs) >= 8:
                raise SourceError("at most 8 specifications per file")
            if name not in functions or name in targets:
                raise SourceError(f"unknown or duplicate spec target {name!r}")
            targets.add(name)
            spec = {"function": name}
            if self.accept("over"):
                self.expect("[")
                alphabet = []
                while not self.accept("]"):
                    byte = self.number()
                    if byte > 255 or byte in alphabet:
                        raise SourceError("spec alphabet requires distinct bytes")
                    alphabet.append(byte)
                    if not self.accept(","):
                        self.expect("]")
                        break
                if not alphabet:
                    raise SourceError("empty spec alphabet")
                self.expect("through")
                spec.update(alphabet=alphabet, max_length=self.number())
            spec["start"] = byte_offset(after=1)
            self.expect("{")

            # Reuse the token cursor, but no declarations from another
            # program. Resolve forward references after reading all helpers.
            self.records, self.enums, self.widths, self.depths = {}, {}, {}, {}
            self.spec_calls = set()
            model = self.declarations()
            if self.current == "spec":
                raise SourceError("nested specifications are not allowed")
            if name not in model:
                raise SourceError(f"spec must define {name!r}")
            for called in self.spec_calls:
                if called not in model:
                    raise SourceError(f"unknown function {called!r} in spec for {name!r}")
            spec["end"] = byte_offset()
            self.expect("}")
            specs.append(spec)
        return production_end, specs

    def body(self, tail=False, loop=False):
        outer_scope = self.scope.copy()
        outer_mutable = self.mutable.copy()
        statements = []
        while True:
            if self.accept("let"):
                mutable = self.accept("mut")
                name = self.name()
                if name == self.console or name in self.scope:
                    raise SourceError(f"duplicate binding {name!r}")
                if mutable:
                    self.expect(":")
                    if self.current in SCALARS:
                        ty = self.take()
                        bound = self.scalar_bound(ty)
                        lo, hi = self.interval(ty, [bound] if bound else [])
                        self.expect("=")
                        statements.append(("mut", name, ty, lo, hi, self.expression()))
                        self.mutable.add(name)
                    else:
                        element = self.buffer_element(binding=True)
                        self.expect("[")
                        self.expect("]")
                        statements.append(("let", name, ("buffer", element)))
                else:
                    element = self.element_type() if self.accept(":") else None
                    self.expect("=")
                    initializer = self.array(element) if element is not None else self.expression()
                    statements.append(("let", name, initializer))
                self.scope.add(name)
            elif self.accept("for"):
                if not (tail or loop):
                    raise SourceError("for requires a function or loop statement list")
                index = self.name()
                if index in self.scope or index == self.console:
                    raise SourceError(f"duplicate binding {index!r}")
                self.expect("in")
                start = self.expression()
                self.expect("..")
                end = self.expression()
                self.expect("{")
                self.scope.add(index)
                body = self.body(loop=True)
                self.scope.remove(index)
                self.expect("}")
                statements.append(("for", index, start, end, body))
                continue
            elif self.following == "=":
                if not (tail or loop):
                    raise SourceError("assignment requires a function or loop statement list")
                target = self.name()
                if target not in self.mutable:
                    raise SourceError(f"assignment needs a mutable scalar, found {target!r}")
                self.expect("=")
                statements.append(("assign", target, self.expression()))
            elif self.following == "." and self.third in ("push", "set") and self.fourth == "!":
                receiver = self.name()
                self.expect(".")
                operation = self.name()
                self.expect("!")
                self.expect("(")
                index = None
                if operation == "set":
                    index = self.expression()
                    self.expect(",")
                statements.append((operation, receiver, (index, self.expression())))
                self.expect(")")
            elif self.current == self.console and self.following == ".":
                if not self.bang:
                    raise SourceError("Console output requires a '!' function")
                self.expect(self.console)
                self.expect(".")
                operation = self.name()
                if operation not in ("print", "write"):
                    raise SourceError("expected Console print! or write!")
                self.expect("!")
                self.expect("(")
                if operation == "write" and self.current.startswith('"'):
                    argument = ("bytes", self.string())
                else:
                    argument = self.expression()
                statements.append((operation, None, argument))
                self.expect(")")
            else:
                break
            self.expect(";")
        result = ("number", 0) if loop else self.expression(tail)
        self.scope = outer_scope
        self.mutable = outer_mutable
        return ("block", statements, result)

    def expression(self, tail=False, minimum=1):
        left = ("!", self.expression(minimum=6)) if self.accept("!") else self.postfix(tail)
        while PRECEDENCE.get(self.current, 0) >= minimum:
            op = self.take()
            left = (op, left, self.expression(minimum=PRECEDENCE[op] + 1))
            if op in RELATION and self.current in RELATION:
                raise SourceError("parenthesize consecutive comparisons")
        return left

    def array(self, element):
        if element == "u8" and self.current.startswith('"'):
            raw = self.string()
            # Each byte needs a literal and an array item in the native
            # 256-node body, plus a binding and at least one result node.
            if len(raw) > 127:
                raise SourceError("byte literal exceeds function node limit")
            return ("literal", raw)
        self.expect("[")
        items = []
        while not self.accept("]"):
            items.append(self.expression())
            if not self.accept(","):
                self.expect("]")
                break
        return ("array", element, items)

    def postfix(self, tail=False):
        value = self.atom(tail)
        while self.current in ("[", "."):
            if self.accept("["):
                value = ("index", value, self.expression())
                self.expect("]")
                continue
            self.expect(".")
            name = self.name()
            if name == "len" and self.accept("("):
                self.expect(")")
                value = ("len", value)
            elif name == "count_where" and self.accept("("):
                self.expect("|")
                binding = self.name()
                if binding == self.console or binding in self.scope:
                    raise SourceError(f"duplicate binding {binding!r}")
                self.expect("|")
                outer_scope = self.scope
                self.scope = outer_scope | {binding}
                condition = self.expression()
                self.scope = outer_scope
                self.expect(")")
                value = ("count", value, binding, condition)
            else:
                value = ("field", value, name)
        return value

    def variant_tag(self, name):
        self.expect(".")
        tag = self.name()
        if tag not in self.enums[name]:
            raise SourceError(f"unknown variant {name}.{tag}")
        return tag

    def match_expression(self):
        subject = self.expression()
        self.expect("{")
        name = self.current
        if name not in self.enums:
            raise SourceError("expected an enum name in match")
        arms = {}
        while not self.accept("}"):
            self.expect(name)
            tag = self.variant_tag(name)
            if tag in arms:
                raise SourceError(f"duplicate match arm {name}.{tag}")
            binding = None
            if self.enums[name][tag][0] is not None:
                self.expect("(")
                binding = self.name()
                if binding == self.console or binding in self.scope:
                    raise SourceError(f"duplicate binding {binding!r}")
                self.expect(")")
            self.expect("=>")
            self.expect("{")
            outer = self.scope
            self.scope = outer.copy()
            if binding is not None:
                self.scope.add(binding)
            arms[tag] = (binding, self.body())
            self.scope = outer
            self.expect("}")
            if not self.accept(","):
                self.expect("}")
                break
        for tag in self.enums[name]:
            if tag not in arms:
                raise SourceError(f"non-exhaustive match, missing {name}.{tag}")
        return ("match", subject, name, arms)

    def argument(self):
        if self.accept("inout"):
            return ("inout", self.name())
        if not self.accept("borrow"):
            return self.expression()
        # Only named places can be borrowed. One optional subscript at the
        # root may be followed by any number of record projections.
        name = self.name()
        if self.current not in ("[", "."):
            return ("borrow", name)
        place = ("name", name)
        if self.accept("["):
            place = ("index", place, self.expression())
            self.expect("]")
        while self.accept("."):
            place = ("field", place, self.name())
        return ("loan", place)

    def atom(self, tail=False):
        if self.accept("match"):
            return self.match_expression()
        if self.accept("("):
            value = self.expression()
            self.expect(")")
            return value
        if self.accept("if"):
            condition = self.expression()
            self.expect("{")
            if self.accept("return"):
                if not tail:
                    raise SourceError("return guard must be in tail position")
                yes = self.expression()
                self.expect(";")
                self.expect("}")
                no = self.body(tail=True)
            else:
                yes = self.body()
                self.expect("}")
                self.expect("else")
                self.expect("{")
                no = self.body()
                self.expect("}")
            return ("if", condition, yes, no)
        if self.current and self.current[0].isdigit():
            return ("number", self.number())
        if self.current in ("true", "false"):
            return ("bool", self.take() == "true")
        if self.current in UNSIGNED:
            ty = self.take()
            self.expect("(")
            value = self.expression()
            self.expect(")")
            return ("cast", ty, value)
        name = self.name()
        if name in self.enums and name not in self.scope and name != self.console:
            tag = self.variant_tag(name)
            payload = None
            if self.enums[name][tag][0] is not None:
                self.expect("(")
                payload = self.expression()
                self.expect(")")
            elif self.current == "(":
                raise SourceError(f"{name}.{tag} takes no payload")
            return ("variant", name, tag, payload)
        if name in self.records and name not in self.scope and name != self.console and self.accept("{"):
            values = []
            for field in self.records[name]:
                if values:
                    self.expect(",")
                self.expect(field)
                self.expect(":")
                values.append(self.expression())
            self.accept(",")
            self.expect("}")
            return ("record", name, values)
        writes = self.accept("!")
        if not self.accept("("):
            if writes:
                raise SourceError("expected '(' after bang")
            return ("name", name)
        console = self.current == "borrow" and self.following == self.console
        if console:
            if writes and not self.bang:
                raise SourceError("forwarded Console output requires a '!' function")
            self.take()
            self.take()
            if self.current != ")":
                self.expect(",")
        args = []
        while not self.accept(")"):
            args.append(self.argument())
            if not self.accept(","):
                self.expect(")")
                break
        if self.spec_calls is not None:
            self.spec_calls.add(name)
        return ("call", name, args, writes, console)


def split_specs(source: str) -> tuple[int, list[dict]]:
    """Return the production end and each standalone spec's UTF-8 byte range."""
    if "spec" in source:
        program = Program(source)
        if program.specs:
            return program.production_end, program.specs
    return len(source.encode("utf-8")), []


class Program:
    def __init__(self, source):
        try:
            parser = Parser(source)
            self.functions = parser.declarations()
            self.records = parser.records
            self.enums = parser.enums
            self.widths = parser.widths
            self.specs = []
            if parser.current == "spec":
                self.production_end, self.specs = parser.specifications(source, self.functions)
            elif parser.current:
                raise SourceError(f"expected a function or spec, found {parser.current!r}")
        except RecursionError as exc:
            raise SourceError("input exceeds interpreter nesting limit") from exc

    @property
    def is_stream(self):
        main = self.functions.get("main")
        return main is not None and main.result_type == "u64" and tuple(main.params.values()) == ("[u64]",)

    def run(self, name="main", *args, emit=None, write=None, input_bytes=None, fuel=DEFAULT_FUEL):
        """Evaluate a bounded call, forwarding decimal values and byte chunks to the supplied sinks."""
        if type(fuel) is not int or fuel < 0:
            raise ValueError("fuel must be a nonnegative integer")
        if name == "main" and self.is_stream:
            if args or (input_bytes is not None and not isinstance(input_bytes, bytes)):
                raise SourceError("stream main expects input_bytes as bytes")
            if input_bytes is not None and len(input_bytes) > MAX_INPUT:
                raise SourceError("stream input exceeds 16 MiB")
            args = (Slice("u64", input_bytes or b""),)
        elif input_bytes is not None:
            raise SourceError("input_bytes requires a stream main")
        elif args:
            fn = self.functions.get(name)
            if fn is None or len(fn.params) != len(args):
                raise SourceError(f"unknown function or wrong argument count for {name!r}")
            args = tuple(self.entry_arg(t, arg) for t, arg in zip(fn.params.values(), args))
        try:
            result = self.call(name, args, Execution(emit, write, fuel))
            return int(result) if isinstance(result, Narrow) else result
        except RecursionError as exc:
            raise EvaluationLimit("interpreter stack limit exceeded") from exc

    def entry_arg(self, ty, arg):
        """Decode external values only at the boundary. Internal calls never coerce."""
        ty = ty.removeprefix("&")
        if ty == "bool" and type(arg) in (int, bool) and arg in (0, 1):
            return bool(arg)
        if ty in UNSIGNED and (type(arg) is int or isinstance(arg, Narrow) and arg.ty == ty):
            if not 0 <= arg <= UNSIGNED[ty]:
                raise SourceError(f"argument {arg} outside {ty}")
            return checked_word(ty, arg)
        if ty in SCALARS:
            raise SourceError(f"expected an argument of type {ty}")
        if ty.startswith("[") and isinstance(arg, (bytes, list, tuple)):
            if len(arg) > MAX_INPUT:
                raise SourceError("slice input exceeds 16 Mi elements")
            element = ty[1:-1]
            if element in self.widths:
                return Slice(element, tuple(self.entry_arg(element, item) for item in arg))
            values = arg if isinstance(arg, bytes) else tuple(arg)
            if not isinstance(values, bytes) or element == "bool":
                types = (int, bool) if element == "bool" else (int,)
                limit = SCALARS[element]
                if any(type(item) not in types or not 0 <= item <= limit for item in values):
                    raise SourceError(f"slice input requires {element} elements")
            return Slice(element, ScalarInput(element, values))
        if ty in self.widths and value_type(arg) != ty:
            raise SourceError(f"expected an argument of type {ty}, got {value_type(arg)}")
        if isinstance(arg, Record) and arg.name in self.records:
            fields = self.records[arg.name]
            if len(fields) != len(arg.values):
                raise SourceError(f"{arg.name} expects {len(fields)} fields")
            values = tuple(self.entry_arg(t, v) for (t, _), v in zip(fields.values(), arg.values))
            self.check_fields(arg.name, values)
            return Record(arg.name, values)
        elif isinstance(arg, Variant):
            expected, _ = self.enums.get(arg.name, {}).get(arg.tag, (None, None))
            if expected is not None and arg.payload is not None:
                arg = Variant(arg.name, arg.tag, self.entry_arg(expected, arg.payload))
            self.check_variant(arg)
        elif type(arg) is not int or not 0 <= arg <= MAX:
            raise SourceError(f"expected an argument of type {ty}")
        return arg

    @staticmethod
    def check_member(label, value, ty, bound):
        # Aggregate operands have been checked at construction or entry.
        # Testing their nominal type suffices for immutable values.
        if value_type(value) != ty:
            raise SourceError(f"expected {ty} in {label}")
        if bound is not None:
            op, limit = bound
            if not RELATION[op](value, limit):
                raise ContractViolation(f"{label} requires {op} {limit}, got {value}")

    def check_fields(self, name, values):
        fields = self.records[name]
        if len(values) != len(fields):
            raise SourceError(f"{name} expects {len(fields)} fields")
        for (field, (ty, bound)), value in zip(fields.items(), values):
            self.check_member(f"{name}.{field}", value, ty, bound)

    def check_variant(self, value):
        label = f"{value.name}.{value.tag}"
        if value.name not in self.enums or value.tag not in self.enums[value.name]:
            raise SourceError(f"unknown variant {label}")
        expected, bound = self.enums[value.name][value.tag]
        payload = value.payload
        if expected is None:
            if payload is not None:
                raise SourceError(f"{label} takes no payload")
        else:
            self.check_member(label, payload, expected, bound)

    def call(self, name, args, execution):
        fn = self.functions.get(name)
        if fn is None or len(fn.params) != len(args):
            raise SourceError(f"unknown function or wrong argument count for {name!r}")
        substitution = None
        env = {}
        for (param, expected), arg in zip(fn.params.items(), args):
            actual = value_type(arg)
            if expected == fn.type_parameter:
                if isinstance(arg, (Slice, Buffer)):
                    raise SourceError(f"{name} cannot instantiate {expected} with a slice or buffer")
                if substitution is not None and actual != substitution:
                    raise SourceError(f"{name} inferred both {substitution} and {actual} for {expected}")
                substitution = actual
                arg = Opaque(arg)
            elif actual != expected.removeprefix("&"):
                raise SourceError(f"{name} expected an argument of type {expected} for {param}, got {actual}")
            env[param] = arg
        for param, op, number in fn.requires:
            if not RELATION[op](env[param], number):
                raise ContractViolation(f"{name} requires {param} {op} {number}")
        result = self.value(fn.body, env, execution)
        if fn.result_type == fn.type_parameter:
            if not isinstance(result, Opaque):
                raise SourceError(f"{name} returned {value_type(result)}, expected {substitution} "
                                  f"from a {fn.type_parameter} argument")
            result = result.value
        expected = substitution if fn.result_type == fn.type_parameter else fn.result_type
        actual = value_type(result)
        if actual != expected:
            raise SourceError(f"{name} returned {actual}, expected {expected}")
        for op, bound in fn.ensures:
            number = len(env[bound].values) if isinstance(bound, str) else bound
            if not RELATION[op](result, number):
                wanted = f"{bound}.len() ({number})" if isinstance(bound, str) else number
                raise ContractViolation(f"{name} ensures result {op} {wanted}, got {result}")
        return result

    def slice(self, receiver, env):
        if receiver[0] != "name":
            raise SourceError("expected a slice binding")
        name = receiver[1]
        view = env.get(name)
        if not isinstance(view, (Slice, Buffer)):
            raise SourceError(f"{name!r} is not an array, slice or buffer")
        return view

    def arguments(self, args, env, execution):
        # Reserve roots without evaluating indices. Every sibling (including
        # another loan's index) then sees the same rights, in either order.
        # Owners cannot alias, so names identify the storage being reserved.
        loans = {}
        for arg in args:
            kind = arg[0]
            if kind == "loan":
                root = arg[1]
                while root[0] in ("field", "index"):
                    root = root[1]
                name = root[1]
            elif kind in ("borrow", "inout"):
                name = arg[1]
            else:
                continue
            if name not in env:
                raise SourceError(f"unknown binding {name!r}")
            view = env[name]
            if name in loans and (kind == "inout" or isinstance(loans[name], Buffer)):
                raise SourceError(f"conflicting loans of {name!r}")
            if kind == "inout":
                if not isinstance(view, Buffer):
                    raise SourceError(f"inout requires a mutable buffer, found {name!r}")
            elif isinstance(view, Buffer):
                view = view.view()
            elif isinstance(view, Local):
                view = view.value
            elif isinstance(view, Opaque):
                raise SourceError(f"cannot borrow opaque value {name!r}")
            loans[name] = view
        if not loans:
            return [self.value(arg, env, execution) for arg in args]
        siblings = env.copy()
        for name, view in loans.items():
            if isinstance(view, Buffer):
                del siblings[name]
            else:
                siblings[name] = view
        # Evaluate projections as ordinary reads exactly once, in source
        # order. The callee receives the immutable value, never a handle.
        return [loans[arg[1]] if arg[0] in ("borrow", "inout")
                else self.value(arg[1] if arg[0] == "loan" else arg, siblings, execution)
                for arg in args]

    def mutate(self, name, operands, env, execution):
        owner = env.get(name)
        if not isinstance(owner, Buffer):
            raise SourceError(f"{name!r} requires a mutable buffer")
        # Reads of the receiver are permitted in both operands. Evaluate
        # index and value once, in source order, before testing bounds.
        scope = env | {name: owner.view()}
        index, item = operands
        position = self.value(index, scope, execution) if index is not None else None
        value = self.value(item, scope, execution)
        if value_type(value) != owner.element_type:
            raise SourceError(f"{name!r} expects elements of type {owner.element_type}")
        if position is None:
            owner.values.append(value)
        elif type(position) is not int:
            raise SourceError("set! expects a u64 index")
        elif position >= len(owner.values):
            raise Trap(f"index {position} out of bounds for length {len(owner.values)}")
        else:
            owner.values[position] = value

    def predicate(self, condition, env, execution):
        value = self.value(condition, env, execution)
        if type(value) is not bool:
            raise SourceError("condition requires a bool")
        return value

    def value(self, expr, env, execution):
        execution.fuel -= 1
        if execution.fuel < 0:
            raise EvaluationLimit("interpreter step limit exceeded")
        kind, *parts = expr
        if kind in ("number", "bytes", "bool"):
            return parts[0]
        if kind == "cast":
            ty, operand = parts
            value = self.value(operand, env, execution)
            if value_type(value) not in UNSIGNED:
                raise SourceError(f"conversion to {ty} requires an unsigned word")
            return checked_word(ty, value)
        if kind == "!":
            return not self.predicate(parts[0], env, execution)
        if kind in ("&&", "||"):
            left = self.predicate(parts[0], env, execution)
            if left == (kind == "||"):
                return left
            return self.predicate(parts[1], env, execution)
        if kind == "name":
            if parts[0] not in env:
                raise SourceError(f"unknown binding {parts[0]!r}")
            value = env[parts[0]]
            if isinstance(value, Local):
                return value.value
            if isinstance(value, Buffer):
                raise SourceError("a buffer cannot be used as a value")
            if isinstance(value, Slice):
                raise SourceError("a slice must be borrowed or used through a slice operation")
            return value
        if kind == "call":
            name, args, bang, console = parts
            target = self.functions.get(name)
            if target and target.bang != bang:
                raise SourceError(f"call must match the '!' marker on {name}")
            if target and target.console != console:
                raise SourceError(f"call must match the Console parameter on {name}")
            if target:
                for (param, ty), arg in zip(target.params.items(), args):
                    given = arg[0] in ("borrow", "loan")
                    if given != ty.startswith(("&", "[")):
                        if ty.startswith("["):
                            raise SourceError("a slice must be borrowed at a call")
                        raise SourceError(f"call must match the borrow mode of {name}.{param}")
            values = self.arguments(args, env, execution)
            return self.call(name, values, execution)
        if kind == "buffer":
            return Buffer(parts[0], [])
        if kind == "literal":
            return Slice("u8", tuple(Narrow(b, "u8") for b in parts[0]))
        if kind == "array":
            element, items = parts
            values = tuple(self.value(item, env, execution) for item in items)
            if any(value_type(item) != element for item in values):
                raise SourceError(f"array initializer needs elements of type {element}")
            return Slice(element, values)
        if kind == "len":
            return len(self.slice(parts[0], env).values)
        if kind == "index":
            receiver, index = parts
            view = self.slice(receiver, env)
            if isinstance(view, Buffer):
                env = env | {receiver[1]: view.view()}
            values = view.values
            position = self.value(index, env, execution)
            if type(position) is not int:
                raise SourceError("index must be a u64")
            if position >= len(values):
                raise Trap(f"index {position} out of bounds for length {len(values)}")
            return values[position]
        if kind == "count":
            receiver, binding, condition = parts
            scope = env.copy()
            view = self.slice(receiver, env)
            if isinstance(view, Buffer):
                scope[receiver[1]] = view.view()
            count = 0
            for item in view.values:
                scope[binding] = item
                count += self.predicate(condition, scope, execution)
            return count
        if kind == "variant":
            name, tag, operand = parts
            payload = self.value(operand, env, execution) if operand is not None else None
            value = Variant(name, tag, payload)
            self.check_variant(value)
            return value
        if kind == "match":
            subject, name, arms = parts
            value = self.value(subject, env, execution)
            if not isinstance(value, Variant) or value.name != name:
                raise SourceError(f"match expected {name}, got {value_type(value)}")
            binding, body = arms[value.tag]
            scope = env if binding is None else env | {binding: value.payload}
            return self.value(body, scope, execution)
        if kind == "record":
            name, fields = parts
            values = tuple(self.value(field, env, execution) for field in fields)
            self.check_fields(name, values)
            return Record(name, values)
        if kind == "field":
            expr, name = parts
            record = self.value(expr, env, execution)
            if isinstance(record, Record):
                for field, value in zip(self.records[record.name], record.values):
                    if field == name:
                        return value
            raise SourceError(f"unknown field {name!r}")
        if kind == "block":
            statements, result = parts
            scope = env.copy()
            for statement, name, *operands in statements:
                expr = operands[-1]
                if statement == "let":
                    if name in scope:
                        raise SourceError(f"duplicate binding {name!r}")
                    scope[name] = self.value(expr, scope, execution)
                elif statement == "mut":
                    ty, lo, hi, initializer = operands
                    cell = Local(ty, lo, hi)
                    cell.store(name, self.value(initializer, scope, execution))
                    scope[name] = cell
                elif statement == "assign":
                    cell = scope.get(name)
                    if not isinstance(cell, Local):
                        raise SourceError(f"assignment needs a mutable scalar, found {name!r}")
                    cell.store(name, self.value(expr, scope, execution))
                elif statement == "for":
                    start, end, body = operands
                    lo = self.value(start, scope, execution)
                    hi = self.value(end, scope, execution)
                    if type(lo) is not int or type(hi) is not int:
                        raise SourceError("loop bounds must be u64")
                    # range is lazy. Each iteration evaluates a fresh block,
                    # charging fuel even when the statement list is empty.
                    for i in range(lo, hi):
                        self.value(body, scope | {name: i}, execution)
                elif statement in ("push", "set"):
                    self.mutate(name, expr, scope, execution)
                elif statement == "print":
                    value = self.value(expr, scope, execution)
                    if value_type(value) not in UNSIGNED:
                        raise SourceError("print! expects an unsigned word")
                    if execution.emit is not None:
                        execution.emit(int(value))
                else:
                    value = self.value(expr, scope, execution)
                    if not isinstance(value, bytes):
                        if value_type(value) not in UNSIGNED:
                            raise SourceError("write! expects a byte value or string literal")
                        if value > 255:
                            raise Trap(f"arithmetic overflow writing byte {value}")
                        value = bytes((value,))
                    if execution.write is not None:
                        execution.write(value)
            return self.value(result, scope, execution)
        if kind == "if":
            condition, yes, no = parts
            branch = yes if self.predicate(condition, env, execution) else no
            return self.value(branch, env, execution)
        left, right = (self.value(part, env, execution) for part in parts)
        ty = value_type(left)
        if ty != value_type(right):
            raise SourceError(f"{kind} requires operands of the same type")
        if kind in RELATION:
            if ty not in UNSIGNED and not (ty == "bool" and kind in ("==", "!=")):
                raise SourceError("comparison requires unsigned words or boolean equality")
            return RELATION[kind](left, right)
        if ty not in UNSIGNED:
            raise SourceError("arithmetic requires unsigned operands")
        if kind in ("/", "%") and right == 0:
            raise Trap(f"zero divisor in {left} {kind} {right}")
        result = ARITHMETIC[kind](left, right)
        if not 0 <= result <= UNSIGNED[ty]:
            raise Trap(f"{ty} overflow in {left} {kind} {right}")
        return checked_word(ty, result)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()

    def write(data):
        sys.stdout.buffer.write(data)
        sys.stdout.buffer.flush()

    def emit(value):
        write(f"{value}\n".encode("ascii"))

    try:
        program = Program(args.source.read_bytes().decode("utf-8"))
        input_bytes = None
        if program.is_stream:
            try:
                input_bytes = sys.stdin.buffer.read(MAX_INPUT + 1)
            except OSError as exc:
                print(f"could not read stream input: {exc}", file=sys.stderr)
                return 1
            if len(input_bytes) > MAX_INPUT:
                print("stream input exceeds 16 MiB", file=sys.stderr)
                return 1
        result = program.run(emit=emit, write=write, input_bytes=input_bytes)
        if program.is_stream:
            return result if result <= 255 else 1
        emit(result)
    except Trap as exc:
        print(f"trap: {exc}", file=sys.stderr)
        return 101
    except (OSError, ValueError, EvaluationLimit) as exc:
        print(exc, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
