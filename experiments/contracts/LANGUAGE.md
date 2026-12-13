# Experimental Rue language reference

**New language design trial.** See the [separate rules and executable examples](design/README.md) for ownership transfers, semantic types, modules and capabilities. Try [nested collections and consuming loops](design/COLLECTIONS.md) with the [standalone compiler](design/native/README.md) or `python3 -m design`. The [decision grammar and machine semantics](design/native/proof/README.md) describe a small part of that trial. This page continues to describe programs accepted by the self-hosted compiler.

**Draft for `.ruex` programs on the experimental branch.** Start by asking what a caller can learn without reading a function body. Rue separates which inputs are legal, what a successful return promises, which resources the function may change, and whether it may panic. A separate specification can say **which answer is right**.

**Borrowing one value.** See [the rules](#borrow-one-value) and [a complete example with a proof](formal/data/LOANS.md).

**Nested structs and enums.** Follow [one complete match](formal/data/README.md) through its type rules, packed bytes and proof. See the [MIDI decoder](applications/midi/events.ruex) for a complete program using them together.

**Iteration.** Try [bounded iteration](#local-state-and-bounded-iteration) and [the executable Lean rules](formal/flow/README.md) for scalar types, local state and loops. On x86-64 Linux run `python3 ruex.py run formal/flow/examples/lines8.ruex` from this directory. Expect `2`. The original bootstrap seed accepts the earlier subset.

## Read one whole program

Advance a 24-hour clock by one minute. The input and result count seconds since midnight. At 23:59:59 the next reading should be 00:00:59.

<!-- run: 59 -->
```rue
fn advance(seconds: u64) -> u64 no_panic
    requires seconds < 86400
    ensures result < 86400
{
    if seconds >= 86340 { seconds - 86340 } else { seconds + 60 }
}

fn main() -> u64 no_panic { advance(86399) }

spec advance {
    fn advance(t: u64) -> u64 no_panic
        requires t < 86400
        ensures result < 86400
    {
        (t + 60) % 86400
    }
}
```

| Text to review | What it means |
| --- | --- |
| `requires seconds < 86400` | Every caller must establish that the input is a second of this day. |
| `ensures result < 86400` | Every normal return is another second of this day. |
| `no_panic` | The checker must rule out the modeled traps on the allowed inputs. |
| `fn advance` with no bang or capability parameters | The function cannot print or mutate the caller's storage. |
| `spec advance` | On the reference domain the answer must agree with the separately written formula. |

**Try to break it.** Change only `seconds + 60` to `seconds + 59`. Each guarantee in the function signature still holds. The specification now fails at midnight, when the answer is 59 and the formula gives 60. Changing `main` to pass `86400` instead makes the program fail at compile time. These are different mistakes.

All five Rue examples on this page are complete files. Run them together with `python3 review.py` or follow the [guided review](REVIEW.md). To run one without building a compiler, save it as `example.ruex` and run `python3 oracle.py example.ruex` from `experiments/contracts`. This independent interpreter exercises the chosen inputs. Use [the compiler](README.md#try-it) for static checking and [the verification commands](#what-counts-as-evidence) for the behavior claim.

## Values, evaluation and panic

A file declares its types, then one or more functions, then any specifications. Top-level names are unique. Functions can call later definitions, themselves and each other. Checking a library needs no entry point.

* `u8`, `u16`, `u32` and `u64` hold unsigned integers from zero to 2 raised to their bit width minus one. Decimal literals are `u64`. Write `u8(42)` for a byte. Conversions such as `u16(byte)` or `u8(word)` accept unsigned inputs and panic if the result cannot fit. Arithmetic requires matching types and retains that width. An out-of-range literal is a source error. Each arithmetic operation checks its **own** result. For instance, `(0 - 1) + 1` fails at the subtraction. Division rounds down. Remainder satisfies `x = (x / y) * y + x % y` for positive `y`.
* Evaluate operands, arguments and initializers once, left to right. A block runs its statements in order and yields its last expression. A plain `let` binding is immutable and visible after its initializer to the end of that block. A new binding cannot shadow a live one.
* `bool` has two values, `true` and `false`. Comparisons of matching unsigned types yield `bool`. Booleans also support `==` and `!=`. Prefix `!` negates a Boolean. `&&` skips its right side after false and `||` skips it after true. Both sides must type check. Conditions and `count_where` predicates require `bool`. There are no implicit conversions. `if` evaluates its condition and exactly one arm. Both arms must produce the same type. Only the outer function block allows a guard of the form `if condition { return expression; }`. Its false path is the rest of the function.
* Overflow, underflow, division or remainder by zero, out-of-bounds access and a numeric byte write above 255 cause a panic. The native runner preserves earlier output, diagnoses the first fault and exits 101. There is no catch, resumption or unwinding.

**`no_panic` is independent of `!`.** An unmarked arithmetic function may panic without touching any external resource. A function may write output and still be panic-free. Neither annotation promises termination, sufficient stack or memory, or successful operating-system I/O.

## Contracts and branch facts

<!-- run: 42 -->
```rue
fn divide(n: u64, d: u64) -> u64 no_panic requires d != 0 {
    n / d
}

fn average_or_zero(total: u64, count: u64) -> u64 no_panic {
    if count == 0 { return 0; }
    divide(total, count)
}

fn main() -> u64 no_panic { average_or_zero(126, 3) }
```

This prints 42. After the guard, `count` is in the interval [1, 2⁶⁴ − 1]. That fact discharges the call's obligation. Delete the guard and the call fails checking. Delete `divide`'s precondition and its own division fails checking.

1. A `requires` clause narrows an unsigned parameter. An `ensures` clause narrows an unsigned result on normal return. Clauses on one value intersect. Empty intersections are illegal. In declarations `!=` may exclude only 0 or the maximum of the declared type, keeping the set an exact interval. In program conditions `!=` can compare arbitrary words.
2. On each reachable call the caller establishes the callee's preconditions, even in functions allowed to panic. The caller can use the declared guarantees, including on recursive calls. A `no_panic` caller additionally needs a `no_panic` callee. The checker checks every definition, including unused ones.
3. Branch facts apply only on their paths. For instance, `if a < b { b - a } else { a - b }` can never underflow. The checker tracks selected relations on stable values. Two calls with identical arguments do not establish identity. Save a result in a local if later checks depend on it.
4. Static analysis is conservative. The compiler can reject a mathematically safe expression such as `x - (x / 2)` for unrestricted `x` in a `no_panic` function. A failed proof is a reason to investigate. A concrete counterexample carries stronger information.

## Data and expected failure

<!-- run: 1439 -->
```rue
struct Time { hour: u64 < 24, minute: u64 < 60 }
enum Reading { Valid(Time), Invalid }

fn read_time(h: u64, m: u64) -> Reading no_panic {
    if h >= 24 { return Reading.Invalid; }
    if m >= 60 { return Reading.Invalid; }
    Reading.Valid(Time { hour: h, minute: m })
}

fn minutes(t: Time) -> u64 no_panic ensures result < 1440 {
    t.hour * 60 + t.minute
}

fn main() -> u64 no_panic {
    match read_time(23, 59) {
        Reading.Valid(t) => { minutes(t) },
        Reading.Invalid => { 0 }
    }
}
```

This prints 1439. The call `read_time(24, 0)` would instead yield `Reading.Invalid`. Bad input is represented by an ordinary value. The caller chooses what to do with it.

A `struct` is a named, immutable, copyable value with 1–16 ordered fields. Each field holds a scalar, an earlier struct or an earlier enum. Only unsigned fields may have a bound, with at most one per field. Construction must supply every field in declaration order and establish every bound, even without `no_panic`. Projection gives the declared guarantee. Different names define distinct types even with identical fields.

An `enum` has 1–16 named variants. Each carries nothing or one value of any legal field type, including another enum. Construction checks the payload. `match` evaluates its subject once and runs the arm for its tag. Write each variant exactly once, bind any payload to a fresh name, and return the same type in every arm. An added variant therefore exposes missing cases. A program can still bind and ignore an enum value.

Declarations are ordered, so a type cannot include itself, directly or indirectly. Declare a struct to group multiple values in one payload. A type can nest at most 32 named declarations and use at most 17 logical slots. A scalar takes one slot. A struct adds its field counts. An enum takes one tag slot and the maximum payload slot count. The compiler rejects larger values at the declaration.

Native locals and calls use one word per slot. Collections pack a scalar to its byte width, with one byte for a Boolean. A struct concatenates layouts. An enum uses a one-byte tag, then the widest choice at each payload position. There is no implicit conversion between scalar types. Indexing, projection and matching produce copies. The [layout guide](formal/data/README.md#follow-the-bytes) gives exact examples. These details describe the current implementation and may change.

## One generic parameter

<!-- run: 28 -->
```rue
fn choose<T>(flag: u64, a: T, b: T) -> T no_panic {
    if flag == 0 { a } else { b }
}

fn main() -> u64 no_panic {
    let divisor = choose(1, 2, 3);
    84 / divisor
}
```

The result is 28. A generic function has one type parameter that occurs in at least one input. The arguments determine a single consistent substitution. An opaque `T` can be copied, selected and forwarded. The body cannot inspect its fields, do arithmetic on it or construct a fresh `T`. A normal return of type `T` therefore comes from a `T` argument. Here both candidates are positive, so division is safe even if the implementation of `choose` changes.

## Local state and bounded iteration

Read [a complete byte scanner](formal/flow/examples/contains_zero.ruex), [a saturating counter](formal/flow/examples/lines8.ruex) or [a binary image converter](applications/ppm/gray.ruex). All three compile with the self-hosted compiler. You can also [execute them in Lean](formal/flow/README.md).

* `let mut count: u16 <= 100 = u16(0);` introduces a scalar variable. The type is required. One optional bound on an unsigned variable acts as an invariant. The checker must establish it on initialization and on **every** assignment, even outside `no_panic`. `count = value;` evaluates the right side with the old value in scope, then replaces the local. An ordinary `let snapshot = count;` keeps its original value. Changing a private local requires no capability or bang.
* `for i in start..end { statements }` evaluates two `u64` endpoints once, left to right. The immutable index takes each value from `start` up to but excluding `end`. An empty or reversed range does nothing. Changing an endpoint variable in the body cannot extend the loop. Each trip introduces fresh bindings. The index and body locals leave scope at the closing brace.
* Loops and assignments can appear directly in function bodies and loop bodies. A loop body has no trailing result. Nested loops work. Use `count = if condition { a } else { b };` for a conditional update. There is no `break`, `continue`, `while` or return from a loop.
* In `for i in 0..xs.len()` the checker knows that `xs[i]` is safe. This also works for an immutable alias of that length. Neither `xs[i + 1]` nor `ys[i]` follows from the loop bound alone. At loop entry and exit the checker falls back to declared mutable invariants. It does not simulate a loop to discover an invariant. A guard such as `if count < u16(100)` can justify incrementing a bounded counter by one inside that branch.
* `let tag: [u8] = "P6";` makes an immutable two-element byte array with no terminator. The same ASCII escapes work as for `write!`. These literals consume two syntax nodes per byte within the 256-node function limit. There is no general string type.

## Mutation, borrowing and the bang

<!-- run: 1 -->
```rue
fn record!(inout log: Buffer<u64>, t: u64) -> u64 no_panic {
    log.push!(t);
    log.len()
}

fn late(borrow log: [u64]) -> u64 no_panic ensures result <= log.len() {
    log.count_where(|t| t >= 720)
}

fn main() -> u64 no_panic {
    let mut log: Buffer<u64> = [];
    let first = record!(inout log, 719);
    let second = record!(inout log, 720);
    late(borrow log)
}
```

This counts one reading at or after noon. `record!` needs a bang because it can change storage supplied by its caller. `main` owns that storage privately. Its own signature can stay plain. The call site still spells `record!`.

| Form | Rule |
| --- | --- |
| `let times: [u64] = [719, 720];` | Fixed, immutable local array. It may be empty. |
| `let mut log: Buffer<u64> = [];` | Growable owner, initially empty. Only `push!` and `set!` mutate it. |
| `borrow log` | Read-only view for a call. Readers can overlap and forward the view. |
| `inout log` | Exclusive access to a buffer for the whole call, including evaluation of other arguments. |
| `log[i]` | Copy the element at zero-based index `i`. The index must be below the current length. |
| `log.set!(i, value);` | Evaluate index and value in order, check the index, then replace one element. |
| `log.count_where(\|t\| t >= 720)` | Visit each element once in order. Count true results. Hold a shared view throughout the predicate. |

An element is a scalar, record or enum. Owners and views cannot escape a block or call, become fields, or instantiate generics. No operation shrinks a buffer. A saved length can establish a lower bound after growth. It cannot provide a current upper bound. A `no_panic` read needs evidence about the **same** collection. One additional result clause, `ensures result <= log.len()`, can refer to a borrowed input slice.

The call `record!(inout log, log.len())` conflicts with its own exclusive access. Bind the length first. A method such as `log.push!(log[0]);` may read its receiver during argument evaluation if the index is valid. It cannot mutate the receiver through a nested call. Types, effect permissions and access conflicts are checked even in unreachable code.

## Borrow one value

A parameter `borrow frame: Frame` grants read access to a single existing value for the duration of a call. The type can be any concrete scalar, struct or enum. A loan cannot target an opaque type parameter. The caller chooses the value with a place such as `borrow frame`, `borrow frames[i]` or `borrow frames[i].position.tick`. A place starts at a binding. Bind a temporary before lending it.

Readers can share storage and forward access to a field. Using the parameter in an ordinary value expression copies its contents. This permits returning a snapshot. Loans themselves can appear only as call arguments. A function cannot return or store the loan.

Before evaluating any argument, reserve all directly borrowed owners for the whole call. For example, `combine(borrow log[0], grow!(inout log))` conflicts even if the arguments are reversed. This protects against relocation and writes to any element of the same buffer, including writes hidden in an index expression. Other owners remain available. Evaluate arguments and indexes once in source order, with the usual bounds checks. The restriction ends when the call returns. The next statement may grow the buffer.

## Console and entry points

A function may accept `borrow out: Console` as its first parameter. Only the entry point receives this authority from the runner. Other functions can forward it with `borrow out`. A plain function may forward it to another plain function. To print, write or call a console writer, the enclosing function must also carry `!`. A function with `inout` requires `!`. Every bang needs a console or an `inout` parameter, and calls must match the declared spelling.

`out.print!(n);` emits decimal digits and a newline. `out.write!(n);` emits one byte. `out.write!("ok\n");` accepts printable ASCII with escapes `\n`, `\r`, `\t`, `\"` and `\\`. Both numeric operations accept any unsigned width. An ASCII literal can also initialize a `[u8]` binding. See the [report](samples/report.ruex) and [division command](samples/divide.ruex).

An executable needs `main` returning `u64`. With only the optional console parameter, the runner prints the return value and a newline. A stream entry adds `borrow input: [u64]` after any console. It receives stdin as one word per byte. Its return value becomes the process exit status for 0–255, or 1 above that, with no implicit print. The native runner caps input at 16 MiB.

## Compact grammar

`?` means optional, `*` zero or more and `+` one or more. `list(X)` denotes one or more comma-separated items. Names such as `recordName`, `enumName` and `typeParam` refer to declarations in scope. This outlines the forms above. Scope, typing and contract rules still apply.

```text
file       = (record | enum)* function+ spec*
record     = "struct" name "{" list(name ":" fieldType) "}"
enum       = "enum" name "{" list(name ("(" fieldType ")")?) "}"
fieldType  = unsigned bound? | "bool" | recordName | enumName
function   = "fn" name "!"? ("<" name ">")? "(" list(param)? ")" "->" valueType
             "no_panic"? ("requires" name bound)*
             ("ensures" "result" (bound | "<=" name ".len()"))* body
param      = name ":" valueType | "borrow" name ":" ("Console" | "[" element "]" | element)
           | "inout" name ":" "Buffer" "<" element ">"
valueType  = element | typeParam
element    = scalar | recordName | enumName
scalar     = unsigned | "bool"
unsigned   = "u8" | "u16" | "u32" | "u64"
bound      = cmp decimal
cmp        = "==" | "!=" | "<" | "<=" | ">" | ">="
body       = "{" (step | guard)* expr "}"
step       = statement | name "=" expr ";" | "for" name "in" expr ".." expr "{" step* "}"
guard      = "if" condition "{" "return" expr ";" "}"
block      = "{" statement* expr "}"
statement  = binding ";" | output ";" | mutation ";"
binding    = "let" name "=" expr
           | "let" "mut" name ":" (unsigned bound? | "bool") "=" expr
           | "let" name ":" "[" "u8" "]" "=" string
           | "let" name ":" "[" element "]" "=" "[" list(expr)? "]"
           | "let" "mut" name ":" "Buffer" "<" element ">" "=" "[" "]"
output     = name "." ("print!" "(" expr ")" | "write!" "(" (expr | string) ")")
mutation   = name "." ("push!" "(" expr ")" | "set!" "(" expr "," expr ")")
condition  = expr
expr       = andExpr ("||" andExpr)*
andExpr    = comparison ("&&" comparison)*
comparison = sum (cmp sum)?
sum        = product (("+" | "-") product)*
product    = unary (("*" | "/" | "%") unary)*
unary      = "!" unary | projection
projection = atom ("." name)*
atom       = decimal | name | "(" expr ")" | constructor | collectionRead
           | "true" | "false" | unsigned "(" expr ")"
           | name "!"? "(" list(argument)? ")"
           | "if" condition block "else" block
           | "match" expr "{" list(pattern "=>" block) "}"
argument   = expr | "borrow" place | "inout" name
place      = name ("[" expr "]")? ("." name)*
constructor = recordName "{" list(name ":" expr) "}"
            | enumName "." name ("(" expr ")")?
pattern    = enumName "." name ("(" name ")")?
collectionRead = name ("[" expr "]" | ".len()" | ".count_where(" "|" name "|" condition ")")
spec       = "spec" name ("over" "[" list(decimal) "]" "through" decimal)?
             "{" (record | enum)* function+ "}"
```

Operators at the same precedence associate left. Names are case-sensitive and match `[A-Za-z_][A-Za-z0-9_]*`, excluding [reserved words](native/arena.ruex). Space, tab, CR and LF separate tokens. `//` begins a comment through LF or end of file. The [scanner](native/scan.ruex), [signature parser](native/signature.ruex) and [body parser](native/body.ruex) give the exact token and punctuation rules.

## What counts as evidence

A `spec` contains a separate program with its own names, including a function with the target name. Up to eight specs may follow the production functions, one per target. Both targets require `no_panic`. The implementation must accept the reference's whole domain and provide at least its result guarantees. Ordinary compilation checks these obligations and leaves the reference out of the executable.

For scalar comparisons the target has only `u64` inputs and result, with no console. The reference's input intervals define the Cartesian product to compare. A stream specification such as `spec main over [10, 65] through 3` covers every string of zero to three bytes over that alphabet. The alphabet must be nonempty with distinct byte values. The two stream entries must agree on console and bang. Compare both output bytes and exit status.

| Question | Evidence | What can still go wrong |
| --- | --- | --- |
| Can a caller rely on the signature? | [Contract checks](native/verify.ruex) and [guard tests](test_contracts.py) | The checker can miss a proof or have a bug. The clock’s range still permits every second in the day. |
| Can a function use that resource? | [Type and access checks](native/resolve.ruex), [console tests](test_effects.py) and [borrow tests](test_buffers.py) | Authority to write does not guarantee successful I/O. |
| Does the program agree with the reference? | [Finite verification](README.md#executable-specifications-in-source) and [mutation tests](test_specs.py) | The reference or chosen domain can be wrong. Inspect the domain, especially the stream alphabet. |
| Do checked arithmetic, local state and loops have the expected behavior? | [Typed interpreter and loop laws](formal/flow/README.md), [compiler regressions](test_flow.py) and [pixel proof](applications/ppm/README.md) | Two selected functions have universal semantic proofs. An ordinary differential run covers the supplied inputs. |
| Does a borrowed element give a stable reading? | [Loan rules, snapshot and address proofs](formal/data/LOANS.md), [compiler tests](test_loans.py) | The modeled examples have proofs. Native stack lifetime and pointer use have tests. |
| Does a value survive storage? | [Layout laws, interpreter and heap checks](formal/data/README.md), [compiler regressions](test_data.py) | Lean proves reads after successful packing in the model. Actual machine loads, copies, growth and replacement have differential tests. |
| Does a mathematical law hold for all allowed inputs? | [Lean proofs and replay](formal/README.md) for extracted pure scalar expressions and [acyclic calls](formal/link/README.md) | The parser, native code generation, full type system and resource behavior remain outside the proof. |

To review the clock, start with [its source](samples/seconds.ruex), [mathematical law](formal/RueGold/Laws.lean) and [compiled bytecode proof](formal/examples/clock-plan/Proof.lean). Decide first whether the formula and domain capture the behavior you want. That decision is the part a successful verification run cannot make for you.

## How verified calls compose

Ordinary Rue permits recursion. The optional [linking experiment](formal/link/README.md) starts with a smaller domain. Select a pure `no_panic` function with `u64` inputs and result. Include every function it names, recursively, even in unreachable branches. Each one must belong to the same subset. Forward calls work, cycles fail, and each shared helper appears only once.

A call evaluates its arguments from left to right in the caller's scope. The caller must establish every callee precondition on that path. A callee starts with fresh parameters, and the caller can use its declared result range. A safety proof works for any callee implementation satisfying that signature. An exact behavioral proof also requires a mathematical meaning for each helper.

In [the calendar](applications/calendar/ordinal.ruex), `leap(year)` promises a word at most one. A function that always returns zero would satisfy that promise. The [calendar rule](formal/link/RueLink/Calendar.lean) tells both callers which years must receive a one. Try [changing one helper](applications/calendar/README.md) to see what evidence survives.
