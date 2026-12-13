"""Emit C11 for a checked Rue plan.

An immutable view is a shallow copy of a descriptor. The ownership rules
prevent invalidating a view before its last use and supply explicit drops
on every returning path. Replacement also drops the overwritten value.
IDs count logical buffers, including empty ones, independently of reallocations.
"""

import re

RUNTIME = r"""#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef void (*Drop)(const void *);

typedef struct {
    uint64_t id, len, cap;
    size_t width;
    Drop drop_element;
    unsigned char *data;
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

Buffer create(size_t width, Drop drop_element) {
    if (created == UINT64_MAX) exhausted();
    return (Buffer){.id = created++, .width = width, .drop_element = drop_element};
}

// Slots hold the C object representation of the checked element type.
// Always memcpy into a typed local, including in a destructor.
void drop_buffer(const void *item) {
    Buffer b;
    memcpy(&b, item, sizeof b);
    if (b.drop_element) {
        while (b.len > 0) b.drop_element(b.data + (--b.len) * b.width);
    }
    free(b.data);
    fprintf(stderr, "drop %" PRIu64 "\n", b.id);
}

void push(Buffer *b, const void *item) {
    if (b->len == b->cap) {
        if (b->cap > UINT64_MAX / 2) exhausted();
        uint64_t cap = b->cap ? 2 * b->cap : 8;
        if (cap > SIZE_MAX / b->width) exhausted();
        unsigned char *data = realloc(b->data, (size_t)cap * b->width);
        if (!data) exhausted();
        b->data = data;
        b->cap = cap;
    }
    memcpy(b->data + b->len * b->width, item, b->width);
    ++b->len;
}

unsigned char *at(Buffer b, uint64_t i) {
    if (i >= b.len) trap();
    return b.data + i * b.width;
}

void put(Buffer b, uint64_t i, const void *item) {
    unsigned char *slot = at(b, i);
    if (b.drop_element) b.drop_element(slot);
    memcpy(slot, item, b.width);
}

void take(Buffer *b, uint64_t i, void *result) {
    unsigned char *slot = at(*b, i);
    memcpy(result, slot, b->width);
    // The old last slot ceases to be live. Removal transfers, never drops.
    --b->len;
    if (i < b->len) memmove(slot, slot + b->width, (b->len - i) * b->width);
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
    enums = {t["name"]: t["variants"] for t in plan["types"] if "variants" in t}
    scalars = {"u64", "bool"} | {r[0] for r in plan["ranges"]}

    def ctype(ty):
        if ty in scalars:
            return "uint64_t"
        if ty.startswith(("Buffer<", "[")):
            return "Buffer"
        return "struct t_" + ident(ty)

    def destructor(ty):
        if ty.startswith("Buffer<"):
            return "drop_buffer"
        if ty in owning:
            prefix = "drop_enum_" if ty in enums else "drop_record_"
            return prefix + ident(ty)
        return None

    def variant(ty, tag, local):
        choices = enums[ty]
        if type(tag) is not int or not 0 <= tag < len(choices):
            raise ValueError(f"invalid {ty} tag {tag!r}")
        if (choices[tag][1] is None) != (local is None):
            raise ValueError(f"wrong payload arity for {ty} tag {tag}")
        return f"payload.p_{tag}"

    def enum_body(choices):
        # The tag is always present. Omit the union for fieldless enums.
        code.append("    uint64_t tag;")
        payloads = [(i, t) for i, (_, t) in enumerate(choices) if t is not None]
        if payloads:
            code.append("    union {")
            for i, t in payloads:
                code.append(f"        {ctype(t)} p_{i};")
            code.append("    } payload;")
        return [
            f"    if (x.tag == {i}) {callback}(&x.payload.p_{i});"
            for i, t in payloads
            if (callback := destructor(t))
        ]

    def record_body(fields):
        for field, ty in fields:
            code.append(f"    {ctype(ty)} m_{ident(field)};")
        if not fields:
            code.append("    uint64_t empty;")
        return [
            f"    {callback}(&x.m_{ident(field)});"
            for field, ty in reversed(fields)
            if (callback := destructor(ty))
        ]

    # Declarations are ordered by dependency. A helper per owning type
    # keeps the emitted code linear even with many occurrences of a type.
    owning = set()
    for decl in plan["types"]:
        name = decl["name"]
        code.append(f"{ctype(name)} {{")
        cleanup = enum_body(enums[name]) if name in enums else record_body(decl["fields"])
        code.append("};")
        if cleanup:
            owning.add(name)
            code.append(f"void {destructor(name)}(const void *item) {{")
            code.append(f"    {ctype(name)} x;")
            code.append("    memcpy(&x, item, sizeof x);")
            code.extend(cleanup)
            code.append("}")

    def block(instructions, depth):
        indent = "    " * depth

        def line(s):
            code.append(indent + s)

        for op, d, *args in instructions:
            if op == "scope":
                line("{")
                block(d, depth + 1)
                line("}")
                continue
            v = var(d)
            if op == "ret":
                line(f"return {v};")
            elif op == "drop":
                callback = destructor(types[d])
                if not callback:
                    raise ValueError(f"dropping non-owner {d}")
                line(f"{callback}(&{v});")
            elif op == "out":
                line(f'printf("%" PRIu64 "\\n", {v});')
            elif op == "push":
                line(f"push(&{v}, &{var(args[0])});")
            elif op == "put":
                line(f"put({v}, {var(args[0])}, &{var(args[1])});")
            elif op in ("at", "remove"):
                buf, idx = map(var, args)
                line(f"{ctype(types[d])} {v};")
                if op == "remove":
                    line(f"take(&{buf}, {idx}, &{v});")
                else:
                    line(f"memcpy(&{v}, at({buf}, {idx}), sizeof {v});")
            elif op == "set":
                line(f"{v} = {var(args[0])};")
            elif op == "case":
                line(f"switch ({v}.tag) {{")
                for tag, dest, body in args[0]:
                    field = variant(types[d], tag, dest)
                    line(f"case {tag}: {{")
                    if dest is not None:
                        x = var(dest)
                        line(f"    {ctype(types[dest])} {x} = {v}.{field}; (void){x};")
                    block(body, depth + 1)
                    line("    break;")
                    line("}")
                # Impossible for a checked plan with an exhaustive match.
                line("default: abort();")
                line("}")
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
                    elem = types[d][len("Buffer<") : -1]
                    rhs = f"create(sizeof({ctype(elem)}), {destructor(elem) or 'NULL'})"
                elif op in ("copy", "move"):
                    rhs = var(args[0])
                elif op == "pack":
                    rhs = "{" + (", ".join(map(var, args[0])) or "0") + "}"
                elif op == "variant":
                    tag, src = args
                    field = variant(types[d], tag, src)
                    data = f", .{field} = {var(src)}" if src is not None else ""
                    rhs = f"{{.tag = {tag}{data}}}"
                elif op == "get":
                    rhs = f"{var(args[0])}.m_{ident(args[1])}"
                elif op == "len":
                    rhs = f"{var(args[0])}.len"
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
                "    Buffer input = {.width = sizeof(uint64_t)};",
                "    int c;",
                "    while ((c = getchar()) != EOF) {",
                "        uint64_t byte = (uint64_t)c;",
                "        push(&input, &byte);",
                "    }",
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
