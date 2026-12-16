# Rue for agents

Rue reads like Rust. These are the differences that cost turns. The rue-mcp
server serves this text as its `primer` tool and as the resource
`rue://primer`. `//crates/rue-mcp:primer-test` compiles every code block.

- **`.` is the only separator:** `Color.Red`, `Point.origin()`,
  `util.helper()`. Rue source has no `::`.
- **Enums** have unit and tuple variants only. Construct with
  `Shape.Rect(3, 4)`; match with `Shape.Rect(w, h) => ...`. A match must be
  exhaustive or end with `_`.
- **No `impl` blocks.** A struct's body holds its fields, then its methods.
  Methods take `self`, `borrow self` or `inout self`; one without `self` is
  called as `Point.origin()`. No `;` follows a `fn`, `struct` or `enum`;
  a `const` (an import too) ends with one.
- **Structs move.** Using a moved value is an error. `@copy struct` copies
  (all fields Copy); a `linear struct` must be consumed on every path.
- **No `&` or `&mut`:** `borrow x: T` reads, `inout x: T` mutates, and the
  call repeats the mode: `f(borrow a, inout b)`.
- **Generics are comptime parameters, not `<T>`:**
  `fn larger(comptime T: type, a: T, b: T) -> T`, called as
  `larger(i32, 1, 2)`. A function returning `type` builds a type.
- **Absent:** tuples, closures, `if let`, or-patterns (`A | B =>`), ranges
  (`0..3`) and `as` casts. Convert integers with `@intCast(x)`, which takes
  its type from context. Count with `while`, as below.
- **Types:** `i8`..`i64`, `u8`..`u64`, `isize`, `usize`, `f32`, `f64`,
  `bool`; integer overflow panics. String literals are `str`; `std.strbuf.StrBuf`
  grows.
- **Modules:** `const util = @import("util.rue");` and
  `const std = @import("std");`. Items are private to their directory unless
  `pub`.
- **`main`** returns `i32`, the exit code, or nothing: `fn main() {}`.
- **Builtins:** `@dbg`, `@panic`, `@assert`, `@assert_eq`, `@intCast`;
  `println("hi")` is a plain function.
- **Loops:** `while`, `loop`, `for x in array`.
- **Reserved words** that bite as names: `type`, `in`, `const`, `pub`,
  `borrow`, `inout`, `linear`, `comptime`, `checked`, `unchecked`, `drop`,
  `ptr`, `yield`, `extern`, `interface`, `impl`.
- **Tests** are `test "name" { ... }` items, run by `rue test root.rue`.

```rue
enum Shape { Circle(i32), Rect(i32, i32), Empty }

fn area(s: Shape) -> i32 {
    match s {
        Shape.Circle(r) => 3 * r * r,
        Shape.Rect(w, h) => w * h,
        Shape.Empty => 0,
    }
}

fn main() -> i32 {
    area(Shape.Rect(3, 4)) + area(Shape.Empty)
}
```

```rue
@copy
struct Point {
    x: i32,
    y: i32,
    fn origin() -> Point { Point { x: 0, y: 0 } }
    fn sum(borrow self) -> i32 { self.x + self.y }
}

struct Counter { n: i32 }

fn bump(inout c: Counter, by: i32) {
    c.n += by;
}

fn total(borrow c: Counter) -> i32 { c.n }

fn main() -> i32 {
    let p = Point.origin();
    let q = p; // copied: p stays usable
    let mut c = Counter { n: 1 };
    bump(inout c, 2);
    total(borrow c) + p.sum() + q.x
}
```

```rue
fn larger(comptime T: type, a: T, b: T) -> T {
    if a > b { a } else { b }
}

fn main() -> i32 {
    let mut best = 0;
    for x in [4, 9, 2] {
        best = larger(i32, best, x);
    }
    let mut i: u8 = 0;
    while i < 3 {
        i += 1;
    }
    best + @intCast(i)
}

test "larger picks the bigger value" {
    @assert_eq(larger(i32, 3, 9), 9);
}
```

## Working with rue-mcp

- **Renames, signatures, struct fields:** `rename`, `change-signature`,
  `add-field`, not text edits. Targets: `f`, `T.method`,
  `E.Variant` or `file.rue::f`.
- **Before a change:** `impact`, not grep.
- **Finding code:** `outline` by `name` or `kind`, then `show`.
- **Changing one:** `edit`; for few lines, op `patch`.
- **Similar sites:** `find`, then `rewrite`, with `$holes`.
- **Constants to enum:** `introduce-enum`.
- **A primitive to a type:** `introduce-newtype` (field of two
  kinds: `split-field`).
- **Errors:** dry-run `newDiagnostics`, no compile-fix.
- **Writing what a dry run checked:** `commit` its `plan`.
- **Many calls:** one `script`; per-site logic: a Rue codemod
  (`rue-tool run`).
- **In a shell:** `rue-tool <tool> --flag v`; `rue-tool script s.jsonl
  --root main.rue` (`{"tool": ...}` lines).
