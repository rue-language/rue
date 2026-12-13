"""Emit C11 for a checked Rue plan. No implicit cleanup or reference counting.

An immutable view is a shallow copy of a descriptor. The ownership rules
prevent invalidating a view before its last use and supply explicit drops
on every returning path. Only a drop frees storage. IDs count logical
buffers, including empty ones, independently of physical reallocations.
"""

import re

RUNTIME = r"""#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>

typedef struct {
    uint64_t id, len, cap;
    uint64_t *data;
} Buffer;
static uint64_t created;

_Noreturn void trap(void) {
    fprintf(stderr, "created %" PRIu64 "\ntrap\n", created);
    exit(101);
}

_Noreturn void exhausted(void) {
    fputs("resource limit\n", stderr);
    exit(102);
}

Buffer create(void) {
    if (created == UINT64_MAX) exhausted();
    return (Buffer){.id = created++};
}

void release(Buffer b) {
    free(b.data);
    fprintf(stderr, "drop %" PRIu64 "\n", b.id);
}

void push(Buffer *b, uint64_t x) {
    if (b->len == b->cap) {
        if (b->cap > UINT64_MAX / 2) exhausted();
        uint64_t cap = b->cap ? 2 * b->cap : 8;
        if (cap > SIZE_MAX / sizeof(uint64_t)) exhausted();
        uint64_t *data = realloc(b->data, (size_t)cap * sizeof(uint64_t));
        if (!data) exhausted();
        b->data = data;
        b->cap = cap;
    }
    b->data[b->len++] = x;
}

uint64_t *at(Buffer b, uint64_t i) {
    if (i >= b.len) trap();
    return b.data + i;
}

uint64_t add(uint64_t a, uint64_t b) {
    if (b > UINT64_MAX - a) trap();
    return a + b;
}
uint64_t sub(uint64_t a, uint64_t b) {
    if (b > a) trap();
    return a - b;
}
uint64_t mul(uint64_t a, uint64_t b) {
    if (b && a > UINT64_MAX / b) trap();
    return a * b;
}
uint64_t quotient(uint64_t a, uint64_t b) {
    if (!b) trap();
    return a / b;
}
uint64_t remainder_u64(uint64_t a, uint64_t b) {
    if (!b) trap();
    return a % b;
}
"""

ARITHMETIC = {"+": "add", "-": "sub", "*": "mul", "/": "quotient", "%": "remainder_u64"}


def ident(s):
    if not re.fullmatch(r"[A-Za-z_0-9]+", s):
        raise ValueError(f"invalid plan identifier {s!r}")
    return s


def var(s):
    return "v_" + ident(s)


def binary(op, x, y):
    if op in ARITHMETIC:
        return f"{ARITHMETIC[op]}({var(x)}, {var(y)})"
    if op in ("<", "<=", ">", ">=", "==", "!="):
        return f"{var(x)} {op} {var(y)}"
    raise ValueError(f"invalid binary operator {op!r}")


def emit(plan: dict) -> str:
    """Use function locals for resolved types, including each pack destination."""
    code = [RUNTIME]
    records = {t["name"]: t["fields"] for t in plan["types"]}
    scalars = {"u64", "bool"} | {r[0] for r in plan["ranges"]}

    def ctype(ty):
        if ty in scalars:
            return "uint64_t"
        if ty.startswith(("Buffer<", "[")):
            return "Buffer"
        return "struct t_" + ident(ty)

    def drop(ty, value):
        if ty.startswith("Buffer<"):
            return f"release({value});"
        if ty in owning:
            return f"drop_{ident(ty)}({value});"
        return ""

    # Declarations are ordered by dependency. A helper per owning record
    # keeps the emitted code linear even with many occurrences of a type.
    owning = set()
    for name, fields in records.items():
        code.append(f"{ctype(name)} {{")
        for field, ty in fields:
            code.append(f"    {ctype(ty)} m_{ident(field)};")
        if not fields:
            code.append("    uint64_t empty;")
        code.append("};")
        cleanup = [drop(ty, f"x.m_{ident(field)}") for field, ty in reversed(fields)]
        if any(cleanup):
            owning.add(name)
            code.append(f"void drop_{ident(name)}({ctype(name)} x) {{")
            code.extend("    " + line for line in cleanup if line)
            code.append("}")

    def block(instructions, depth):
        indent = "    " * depth

        def line(s):
            code.append(indent + s)

        for op, d, *args in instructions:
            v = var(d)
            if op == "ret":
                line(f"return {v};")
            elif op == "drop":
                action = drop(types[d], v)
                if not action:
                    raise ValueError(f"dropping non-owner {d}")
                line(action)
            elif op == "out":
                line(f'printf("%" PRIu64 "\\n", {v});')
            elif op == "push":
                line(f"push(&{v}, {var(args[0])});")
            elif op == "put":
                line(f"*at({v}, {var(args[0])}) = {var(args[1])};")
            elif op == "set":
                line(f"{v} = {var(args[0])};")
            elif op == "if":
                line(f"if ({v}) {{")
                block(args[0], depth + 1)
                if args[1]:
                    line("} else {")
                    block(args[1], depth + 1)
                line("}")
            elif op == "for":
                lo, hi, body = args
                # Capture the exclusive bound before any assignments in the body.
                line(
                    f"for (uint64_t {v} = {var(lo)}, end_{v} = {var(hi)}; {v} < end_{v}; ++{v}) {{"
                )
                block(body, depth + 1)
                line("}")
            else:
                if op == "lit":
                    n = args[0]
                    if not isinstance(n, int) or not 0 <= n < 2**64:
                        raise ValueError(f"invalid literal {n!r}")
                    rhs = f"UINT64_C({int(n)})"
                elif op == "new":
                    rhs = "create()"
                elif op in ("copy", "move"):
                    rhs = var(args[0])
                elif op == "pack":
                    rhs = "{" + (", ".join(map(var, args[0])) or "0") + "}"
                elif op == "get":
                    rhs = f"{var(args[0])}.m_{ident(args[1])}"
                elif op == "len":
                    rhs = f"{var(args[0])}.len"
                elif op == "at":
                    rhs = f"*at({var(args[0])}, {var(args[1])})"
                elif op == "bin":
                    rhs = binary(*args)
                elif op == "call":
                    rhs = f"f_{ident(args[0])}({', '.join(map(var, args[1]))})"
                else:
                    raise ValueError(f"unknown instruction {op!r}")
                line(f"{ctype(types[d])} {v} = {rhs}; (void){v};")

    functions = {f["name"]: f for f in plan["functions"]}
    for name, f in functions.items():
        types = f["locals"]
        params = ", ".join(f"{ctype(t)} {var(x)}" for _, x, t in f["params"])
        code.append(f"{ctype(f['result'])} f_{ident(name)}({params or 'void'}) {{")
        for _, x, _ in f["params"]:
            code.append(f"    (void){var(x)};")
        block(f["body"], 1)
        code.append("}")

    entry = functions[plan["entry"]]
    arg = "input" if entry["params"] else ""
    code.append("int main(void) {")
    if arg:
        code.extend(
            (
                "    Buffer input = {0};",
                "    int c;",
                "    while ((c = getchar()) != EOF) push(&input, (uint64_t)c);",
                "    if (ferror(stdin)) exhausted();",
            )
        )
    code.append(f"    uint64_t result = f_{ident(entry['name'])}({arg});")
    if arg:
        code.append("    free(input.data);")
    code.extend(
        (
            '    fprintf(stderr, "created %" PRIu64 "\\nresult %" PRIu64 "\\n", created, result);',
            "    return 0;",
            "}",
            "",
        )
    )
    return "\n".join(code)
