"""Concrete interpreter for Rue contracts examples, using Python integers.

Run with ``python3 oracle.py FILE``. The interpreter checks declared requires
and ensures on the calls it executes. It does no static proof or lowering.
"""

import argparse
from dataclasses import dataclass
import operator
from pathlib import Path
import re
import sys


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
    params: list
    requires: list
    ensures: list
    body: tuple


class Parser:
    def __init__(self, source):
        tokens = (match.group() for match in TOKEN.finditer(source))
        self.tokens = (token for token in tokens
                       if not token.isspace() and not token.startswith("//"))
        self.current = next(self.tokens, "")
        self.following = next(self.tokens, "")
        self.console = None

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

    def declarations(self):
        functions = {}
        while self.current:
            self.expect("fn")
            name = self.name()
            if name in functions:
                raise SourceError(f"duplicate function {name!r}")
            self.accept("!")
            self.expect("(")
            self.console = None
            if self.accept("borrow"):
                self.console = self.name()
                self.expect(":")
                self.expect("Console")
                if self.current != ")":
                    self.expect(",")
            params = []
            while self.current != ")":
                param = self.name()
                if param in params:
                    raise SourceError(f"duplicate parameter {param!r}")
                params.append(param)
                self.expect(":")
                self.expect("u64")
                if not self.accept(","):
                    break
            self.expect(")")
            self.expect("->")
            self.expect("u64")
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
            body = self.body(tail=True)
            self.expect("}")
            functions[name] = Function(params, requires, ensures, body)
        if not functions:
            raise SourceError("expected at least one function")
        return functions

    def body(self, tail=False):
        statements = []
        while self.current == "let" or (self.current == self.console and self.following == "."):
            if self.accept("let"):
                name = self.name()
                self.expect("=")
                statements.append(("let", name, self.expression()))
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
        return ("block", statements, result)

    def expression(self, tail=False):
        left = self.product(tail)
        while self.current in ("+", "-"):
            op = self.take()
            left = (op, left, self.product())
        return left

    def product(self, tail=False):
        left = self.atom(tail)
        while self.current in ("*", "/", "%"):
            op = self.take()
            left = (op, left, self.atom())
        return left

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
            self.functions = Parser(source).declarations()
        except RecursionError as exc:
            raise SourceError("input exceeds interpreter nesting limit") from exc

    def run(self, name="main", *args, emit=None):
        """Evaluate one bounded call, passing each Console value to emit if provided."""
        if any(type(arg) is not int or not 0 <= arg <= MAX for arg in args):
            raise SourceError("arguments must be u64 integers")
        fuel = [10_000]
        try:
            return self.call(name, args, fuel, emit)
        except RecursionError as exc:
            raise EvaluationLimit("interpreter stack limit exceeded") from exc

    def call(self, name, args, fuel, emit):
        fn = self.functions.get(name)
        if fn is None or len(fn.params) != len(args):
            raise SourceError(f"unknown function or wrong argument count for {name!r}")
        env = dict(zip(fn.params, args))
        for param, op, number in fn.requires:
            if not RELATION[op](env[param], number):
                raise ContractViolation(f"{name} requires {param} {op} {number}")
        result = self.value(fn.body, env, fuel, emit)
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
