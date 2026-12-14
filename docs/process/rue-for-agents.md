# Rue for agents

Rue reads like Rust. These are the differences that cost turns. The rue-mcp
server serves this text as its `primer` tool and as the resource
`rue://primer`. Every code block below is compiled by
`//crates/rue-mcp:primer-test`.

- **`.` is the only separator.** Use it for paths and members alike:
  `Color.Red`, `Point.origin()`, `util.helper()`. Rue source has no `::`;
  `Type::method` appears only in rue-mcp tool arguments.
- **Enums** have unit and tuple variants only, never struct variants.
  - Construct with `Shape.Rect(3, 4)`.
  - Match with `Shape.Rect(w, h) => ...`; a match must be exhaustive, or use `_`.
- **No `impl` blocks.** A struct's fields and methods share one body.
  - Methods take `self`, `borrow self` or `inout self`.
  - An associated function has no `self` and is called as `Point.origin()`.
- **Structs are move types.** A by-value use moves the value, and using it
  again is an error.
  - `@copy struct` copies instead; all its fields must be Copy.
  - A `linear struct` must be consumed on every path.
- **Parameter modes replace references.** There is no `&` or `&mut`.
  - `borrow x: T` reads; `inout x: T` mutates.
  - The call site repeats the mode: `f(borrow a, inout b)`.
- **Generics are comptime parameters.** Write
  `fn larger(comptime T: type, a: T, b: T) -> T` and call it as
  `larger(i32, 1, 2)`. A function returning `type` builds a type.
- **Modules.**
  - Import with `const util = @import("util.rue");`, and the standard library
    with `const std = @import("std");`.
  - Items are private to their directory unless marked `pub`.
- **`main`** returns `i32`, the exit code. Integers are `i8` to `i64` and
  `u8` to `u64`; overflow panics.
- **Builtins** start with `@`: `@dbg`, `@panic`, `@assert`, `@assert_eq`.
- **Loops** are `while`, `loop` and `for x in array`.
- **Reserved keywords** that bite as names: `checked`, `unchecked`, `drop`,
  `ptr`, `yield`, `extern`, `interface`, `impl`.
- **Tests** are `test "name" { ... }` items. Run them with
  `rue test root.rue`.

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
    c.n = c.n + by;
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
    best
}

test "larger picks the bigger value" {
    @assert_eq(larger(i32, 3, 9), 9);
}
```

## Working with rue-mcp

- **Renaming or changing a signature:** use `rename` or `change-signature`,
  not text edits.
- **Many similar sites:** use `rewrite` with `$holes`; check them first with
  `find`.
- **Errors:** read the dry run's `newDiagnostics` instead of looping on
  compile and fix.
