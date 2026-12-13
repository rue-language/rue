"""Exercise native copies with different widths and opposing enum payloads."""
from random import Random


def scalar(rng, ty):
    if ty == "bool":
        value = rng.randrange(2)
        return ("true" if value else "false"), value
    value = rng.randrange(1 << int(ty[1:]))
    return f"{ty}({value})", value


def record(rng, name, types):
    literals, values = zip(*(scalar(rng, t) for t in types))
    fields = ", ".join(f"f{i}: {t}" for i, t in enumerate(types))
    init = ", ".join(f"f{i}: {v}" for i, v in enumerate(literals))
    outputs = []
    for i, t in enumerate(types):
        expr = f"x.f{i}" if t != "bool" else f"if x.f{i} {{ 1 }} else {{ 0 }}"
        outputs.append(f"out.print!({expr});")
    return (f"struct {name} {{ {fields} }}", f"{name} {{ {init} }}", " ".join(outputs), values)


def programs():
    """Generate expected output directly from the literals, before either parse."""
    rng = Random(197)
    widths = ["u8", "u16", "u32", "u64", "bool"]
    for i in range(96):
        a = rng.choices(widths, k=1 + i % 15)
        b = a[::-1] if i % 3 else rng.choices(widths, k=rng.randint(1, 15))
        if i == 0:
            a = b = ["u64"] * 15
        if i == 1:
            a, b = ["u8"], ["u16"] * 15
        first, av, write_a, xs = record(rng, "A", a)
        second, bv, write_b, ys = record(rng, "B", b)
        # At 35 pushes we have copied across three capacity changes.
        # Index 30 holds A and 12 changes from A to B by copying 19.
        source = f"""{first}
{second}
enum K {{ X(A), Y(B), Z }}
struct T {{ key: u8, k: K }}
fn copy(v: T) -> T {{ v }}
fn get(borrow r: [T], i: u64) -> T {{ r[i] }}
fn show!(borrow out: Console, k: K) -> u64 {{
    match k {{
        K.X(x) => {{ {write_a} 1 }},
        K.Y(x) => {{ {write_b} 2 }},
        K.Z => {{ 3 }}
    }}
}}
fn main!(borrow out: Console) -> u64 {{
    let a = T {{ key: u8(9), k: K.X({av}) }};
    let b = T {{ key: u8(45), k: K.Y({bv}) }};
    let z = T {{ key: u8(2), k: K.Z }};
    let base: [T] = [a, b, z];
    let mut r: Buffer<T> = [];
    for i in 0..35 {{ r.push!(copy(get(borrow base, i % 3))); }}
    r.set!(12, get(borrow r, 19));
    let x = show!(borrow out, copy(get(borrow r, 30)).k);
    let y = show!(borrow out, r[12].k);
    let t = show!(borrow out, base[2].k);
    x + y + t + u64(r[12].key)
}}
"""
        yield source, b"".join(f"{n}\n".encode() for n in xs + ys), 1 + 2 + 3 + 45
