"""Concrete interpreter for Rue contracts examples, using Python integers.

Run with ``python3 oracle.py FILE``. The interpreter checks declared requires,
ensures and record field refinements during concrete execution.
"""

import argparse
from dataclasses import dataclass
import operator
from pathlib import Path
import re
import sys
from typing import Optional


MAX = (1 << 64) - 1
TOKEN = re.compile(r"[ \t\r\n]+|//[^\n]*|[a-zA-Z_][a-zA-Z_0-9]*|[0-9]+|"
                   r"->|==|!=|<=|>=|[(){}:;,.!=+*/%<>-]|.")
RELATION = {"==": operator.eq, "!=": operator.ne, "<": operator.lt,
            "<=": operator.le, ">": operator.gt, ">=": operator.ge}
ARITHMETIC = {"+": operator.add, "-": operator.sub, "*": operator.mul,
              "/": operator.floordiv, "%": operator.mod}


class SourceError(ValueError):
    pass


class ContractViolation(ValueError):
    pass


class Trap(ArithmeticError):
    pass


class EvaluationLimit(RuntimeError):
    pass


@dataclass
class Function:
    params: dict
    type_parameter: Optional[str]
    result_type: str
    requires: list
    ensures: list
    body: tuple


@dataclass(frozen=True)
class Record:
    name: str
    values: tuple


def value_type(value):
    return value.name if isinstance(value, Record) else "u64"


class Parser:
    def __init__(self, source):
        tokens = (match.group() for match in TOKEN.finditer(source))
        self.tokens = (token for token in tokens
                       if not token.isspace() and not token.startswith("//"))
        self.current = next(self.tokens, "")
        self.following = next(self.tokens, "")
        self.console = None
        self.records = {}
        self.scope = set()

    def take(self):
        token = self.current
        self.current, self.following = self.following, next(self.tokens, "")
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
        if not re.fullmatch(r"[a-zA-Z_][a-zA-Z_0-9]*", token):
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

    def relation(self):
        token = self.take()
        if token not in RELATION:
            raise SourceError(f"expected comparison, found {token!r}")
        return token

    def type_name(self, type_parameter):
        name = self.name()
        if name not in ("u64", type_parameter) and name not in self.records:
            raise SourceError(f"unknown type {name!r}")
        return name

    def record_declaration(self):
        name = self.name()
        if name in ("Console", "u64") or name in self.records:
            raise SourceError(f"duplicate type {name!r}")
        self.expect("{")
        fields = {}
        while not self.accept("}"):
            field = self.name()
            if field in fields:
                raise SourceError(f"duplicate field {name}.{field}")
            self.expect(":")
            self.expect("u64")
            fields[field] = (self.relation(), self.number()) if self.current in RELATION else None
            if not self.accept(","):
                self.expect("}")
                break
        if not 1 <= len(fields) <= 16:
            raise SourceError(f"{name} must declare 1 to 16 fields")
        self.records[name] = fields

    def declarations(self):
        while self.accept("struct"):
            self.record_declaration()
        functions = {}
        while self.current:
            self.expect("fn")
            name = self.name()
            if name in functions:
                raise SourceError(f"duplicate function {name!r}")
            self.accept("!")
            type_parameter = None
            if self.accept("<"):
                type_parameter = self.name()
                if type_parameter in ("u64", "Console") or type_parameter in self.records:
                    raise SourceError(f"type parameter {type_parameter!r} conflicts with an existing type")
                self.expect(">")
            self.expect("(")
            self.console = None
            if self.accept("borrow"):
                self.console = self.name()
                self.expect(":")
                self.expect("Console")
                if self.current != ")":
                    self.expect(",")
            params = {}
            while self.current != ")":
                param = self.name()
                if param in params:
                    raise SourceError(f"duplicate parameter {param!r}")
                self.expect(":")
                params[param] = self.type_name(type_parameter)
                if not self.accept(","):
                    break
            self.expect(")")
            if type_parameter is not None and type_parameter not in params.values():
                raise SourceError(f"{name} must use {type_parameter} in a parameter type")
            self.expect("->")
            result_type = self.type_name(type_parameter)
            self.accept("no_panic")
            requires = []
            while self.accept("requires"):
                param = self.name()
                if param not in params:
                    raise SourceError(f"unknown parameter {param!r}")
                requires.append((param, self.relation(), self.number()))
            ensures = []
            while self.accept("ensures"):
                self.expect("result")
                ensures.append((self.relation(), self.number()))
            self.expect("{")
            self.scope = set(params)
            body = self.body(tail=True)
            self.expect("}")
            functions[name] = Function(params, type_parameter, result_type, requires, ensures, body)
        if not functions:
            raise SourceError("expected at least one function")
        return functions

    def body(self, tail=False):
        outer_scope = self.scope.copy()
        statements = []
        while self.current == "let" or (self.current == self.console and self.following == "."):
            if self.accept("let"):
                name = self.name()
                self.expect("=")
                statements.append(("let", name, self.expression()))
                self.scope.add(name)
            else:
                self.expect(self.console)
                self.expect(".")
                self.expect("print")
                self.expect("!")
                self.expect("(")
                statements.append(("print", None, self.expression()))
                self.expect(")")
            self.expect(";")
        result = self.expression(tail)
        self.scope = outer_scope
        return ("block", statements, result)

    def expression(self, tail=False):
        left = self.product(tail)
        while self.current in ("+", "-"):
            op = self.take()
            left = (op, left, self.product())
        return left

    def product(self, tail=False):
        left = self.postfix(tail)
        while self.current in ("*", "/", "%"):
            op = self.take()
            left = (op, left, self.postfix())
        return left

    def postfix(self, tail=False):
        value = self.atom(tail)
        while self.accept("."):
            value = ("field", value, self.name())
        return value

    def atom(self, tail=False):
        if self.accept("("):
            value = self.expression()
            self.expect(")")
            return value
        if self.accept("if"):
            left = self.expression()
            op = self.relation()
            right = self.expression()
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
            return ("if", (op, left, right), yes, no)
        if self.current and self.current[0].isdigit():
            return ("number", self.number())
        name = self.name()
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
        if self.accept("borrow"):
            self.expect(self.console)
            if self.current != ")":
                self.expect(",")
        args = []
        while not self.accept(")"):
            args.append(self.expression())
            if not self.accept(","):
                self.expect(")")
                break
        return ("call", name, args)


class Program:
    def __init__(self, source):
        try:
            parser = Parser(source)
            self.functions = parser.declarations()
            self.records = parser.records
        except RecursionError as exc:
            raise SourceError("input exceeds interpreter nesting limit") from exc

    def run(self, name="main", *args, emit=None):
        """Evaluate one bounded call, passing each Console value to emit if provided."""
        for arg in args:
            if isinstance(arg, Record) and arg.name in self.records:
                self.check_fields(arg.name, arg.values)
            elif type(arg) is not int or not 0 <= arg <= MAX:
                raise SourceError("arguments must be u64 integers or records declared by the program")
        fuel = [10_000]
        try:
            return self.call(name, args, fuel, emit)
        except RecursionError as exc:
            raise EvaluationLimit("interpreter stack limit exceeded") from exc

    def check_fields(self, name, values):
        fields = self.records[name]
        if len(values) != len(fields):
            raise SourceError(f"{name} expects {len(fields)} fields")
        for (field, bound), value in zip(fields.items(), values):
            if type(value) is not int or not 0 <= value <= MAX:
                raise SourceError(f"expected u64 in {name}.{field}")
            if bound is not None:
                op, limit = bound
                if not RELATION[op](value, limit):
                    raise ContractViolation(f"{name}.{field} requires {op} {limit}, got {value}")

    def call(self, name, args, fuel, emit):
        fn = self.functions.get(name)
        if fn is None or len(fn.params) != len(args):
            raise SourceError(f"unknown function or wrong argument count for {name!r}")
        substitution = None
        for (param, expected), arg in zip(fn.params.items(), args):
            actual = value_type(arg)
            if expected == fn.type_parameter:
                if substitution is not None and actual != substitution:
                    raise SourceError(f"{name} inferred both {substitution} and {actual} for {expected}")
                substitution = actual
            elif actual != expected:
                raise SourceError(f"{name} expected an argument of type {expected} for {param}, got {actual}")
        env = dict(zip(fn.params, args))
        for param, op, number in fn.requires:
            if not RELATION[op](env[param], number):
                raise ContractViolation(f"{name} requires {param} {op} {number}")
        result = self.value(fn.body, env, fuel, emit)
        expected = substitution if fn.result_type == fn.type_parameter else fn.result_type
        actual = value_type(result)
        if actual != expected:
            raise SourceError(f"{name} returned {actual}, expected {expected}")
        for op, number in fn.ensures:
            if not RELATION[op](result, number):
                raise ContractViolation(f"{name} ensures result {op} {number}, got {result}")
        return result

    def value(self, expr, env, fuel, emit):
        fuel[0] -= 1
        if fuel[0] < 0:
            raise EvaluationLimit("interpreter step limit exceeded")
        kind, *parts = expr
        if kind == "number":
            return parts[0]
        if kind == "name":
            if parts[0] not in env:
                raise SourceError(f"unknown binding {parts[0]!r}")
            return env[parts[0]]
        if kind == "call":
            name, args = parts
            values = [self.value(arg, env, fuel, emit) for arg in args]
            return self.call(name, values, fuel, emit)
        if kind == "record":
            name, fields = parts
            values = tuple(self.value(field, env, fuel, emit) for field in fields)
            self.check_fields(name, values)
            return Record(name, values)
        if kind == "field":
            expr, name = parts
            record = self.value(expr, env, fuel, emit)
            if isinstance(record, Record):
                for field, value in zip(self.records[record.name], record.values):
                    if field == name:
                        return value
            raise SourceError(f"unknown field {name!r}")
        if kind == "block":
            statements, result = parts
            scope = env.copy()
            for statement, name, expr in statements:
                if statement == "let":
                    if name in scope:
                        raise SourceError(f"duplicate binding {name!r}")
                    scope[name] = self.value(expr, scope, fuel, emit)
                else:
                    value = self.value(expr, scope, fuel, emit)
                    if emit is not None:
                        emit(value)
            return self.value(result, scope, fuel, emit)
        if kind == "if":
            (op, left, right), yes, no = parts
            lhs = self.value(left, env, fuel, emit)
            rhs = self.value(right, env, fuel, emit)
            return self.value(yes if RELATION[op](lhs, rhs) else no, env, fuel, emit)
        left, right = (self.value(part, env, fuel, emit) for part in parts)
        if kind in ("/", "%") and right == 0:
            raise Trap(f"zero divisor in {left} {kind} {right}")
        result = ARITHMETIC[kind](left, right)
        if not 0 <= result <= MAX:
            raise Trap(f"u64 overflow in {left} {kind} {right}")
        return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    try:
        program = Program(args.source.read_text(encoding="utf-8"))
        print(program.run(emit=lambda value: print(value, flush=True)))
    except Trap as exc:
        print(f"trap: {exc}", file=sys.stderr)
        return 1
    except (OSError, ValueError, EvaluationLimit) as exc:
        print(exc, file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main())
