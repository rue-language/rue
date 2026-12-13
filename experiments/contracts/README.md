# Experimental Rue compiler

**Can an edited program pass with yesterday’s proof?** [Change a divisor to zero](design/VERIFYING.md) and try it. Lean now derives obligations from the typed program. [A sensor monitor](design/examples/monitor.ruex) and its [independent specification](design/examples/monitor.spec) show why a safe division can still produce the wrong answer.

**Who owns the error?** [The owned enum guide](design/ENUMS.md) shows how a decoder can return a song or a typed error. Follow a [compiled match](design/formal/payload.ruex) through both arms, then [watch a track outlive its queue](design/native/MEMORY.md#which-pages-disappear). The demo below runs both checks.

**From source to a real x86 call.** Run `sh design/native/demo.sh /tmp/rue-demo` from this directory on x86-64 Linux with Rust, binutils and Lean 4.33.1. The [native ownership compiler](design/native/README.md) builds the MIDI application directly. The [earlier self-hosted Rue compiler](native/README.md) builds a [small compiler written in Rue](design/native/producer/README.md) for the ranking function. [Lean checks the installed instructions](design/native/proof/README.md) for every possible set of four 64-bit scores. The [memory and ownership guide](design/native/MEMORY.md) follows a track through `remove!`, including a stale pointer in the old final slot. The new general compiler is written in Rust.

**Language design trial.** Start with [a buffer of tracks](design/COLLECTIONS.md) or run `python3 -m design run design/examples/handoff.ruex`. [The design guide](design/README.md) covers moves, invariants, modules and capabilities. Its syntax differs from the self-hosted language described below. The Python and C path remains available as a reference.

**Borrow one value.** Follow [a borrowed reading from source to machine code](formal/data/LOANS.md), including why a `u8` takes eight argument bytes. The [MIDI analyzer](applications/midi/README.md#count-overlapping-notes-with-scoped-borrows) counts overlapping notes with borrowed frames. [Measured costs](evals/loan_cost.md) compare borrowing, passing a copy and accessing fields directly.

**Start here.** Read [the language reference](LANGUAGE.md) for five complete programs and a compact grammar. Follow [the guided review](REVIEW.md) to check the claims yourself. From this directory `python3 review.py` runs the examples and mutation tests with only Python. Add `--lean` to replay the proofs without building Rue.

**Nested values in the self-hosted compiler.** [Read a MIDI track](applications/midi/README.md) into a `Buffer<Frame>`. A frame holds a timestamp, cursor, running status and one of several kinds of event. It takes nine words across a call and 26 bytes in the buffer. [Follow a seven-byte example](formal/data/README.md) from a struct inside an enum to the Lean proofs and the test that inspects actual native allocations.

**Scalars and loops.** Write a [byte scanner](formal/flow/examples/contains_zero.ruex) or [convert a color image to grayscale](applications/ppm/README.md). `bool`, short-circuit logic, checked `u8`, `u16` and `u32` operations, byte literals, mutable scalars and `for` loops all have [executable Lean rules](formal/flow/README.md). Two proofs connect actual function bodies to their intended answers. Start with these commands from `experiments/contracts` in a full checkout on x86-64 Linux.

```sh
python3 ruex.py run formal/flow/examples/lines8.ruex
python3 ruex.py check applications/ppm/gray.ruex
printf 'P6\n1 1\n255\n\000\000\372' | python3 ruex.py run applications/ppm/gray.ruex | od -An -tu1
```

Expect `2`, a successful check, and a P5 image ending in shade `29`. See [how to review the evidence](REVIEW.md) for a Python-only start and a separate proof replay.

**Try [the missing leap day](applications/calendar/README.md).** Open [calendar.html](applications/calendar/calendar.html) locally and swap one helper shared by two callers. A wrong version passes the safety proof and 2,021 sample tests. Lean proves a specific wrong answer. A correct rewrite reuses five other functions’ proofs. [Verified calls](formal/link/README.md) connect the checked program to all 921 bytes of emitted word code across six functions.

This branch investigates what you can learn about a program **without reading its implementation**. A signature can promise safe arithmetic and a range of answers. An executable specification can distinguish two implementations with the same signature. Try changing one rounding rule and see which tool notices.

The **[executable Lean specification](formal/README.md)** gives a precise meaning to checked scalar expressions. It proves the [clock implementation and its embedded specification](formal/examples/Clock.lean) agree on every allowed input, and proves exact laws for unsigned distance and saturating multiplication over all pairs of words. Lean is optional and runs separately from normal compilation.

The **[native compiler](native/README.md)** is written in experimental Rue. It checks its own contracts, emits x86-64 ELF objects or assembly and rebuilds itself byte for byte on Linux. It supports the experimental language in this guide. The original Rue language has a larger and different feature set.

The **seed frontend** is written in the repository's existing Rue language and built with the Rust compiler. Its two backends emit native assembly or ordinary Rue. It understands the earlier language used to bootstrap the compiler. New scalar types and loops need the self-hosted frontend. The separate [C bootstrap](bootstrap/README.md) implements a smaller language and remains available as an independent comparison.

The [CSV to JSON Lines application](applications/README.md) is a complete example of a filter with checked panic guarantees, typed errors and executable specifications. The [experiment log](EXPERIMENTS.md#direct-elf-and-a-larger-application) compares compiler paths on the same inputs.

## Try it

Use Python 3.9+ and the repository's DotSlash setup. Run the first two lines from the repository root. If you have a built Rue compiler, set `RUE` to its absolute path instead of using `scripts/rue-bin`.

```sh
export RUE="$(scripts/rue-bin)"
cd experiments/contracts
python3 ruex.py bootstrap -o /tmp/ruex
python3 ruex.py --frontend /tmp/ruex run samples/distance.ruex --backend x64
python3 ruex.py --frontend /tmp/ruex run samples/ratio.ruex --backend host
python3 ruex.py --frontend /tmp/ruex check samples/rejected.ruex
python3 ruex.py --frontend /tmp/ruex contracts samples/ratio.ruex
python3 ruex.py --frontend /tmp/ruex diff samples/ratio.ruex samples/weakened.ruex
```

Both runs print `42`. The rejected example fails at 2:7. The diff reports two weakened guarantees and exits 3. Omit `--frontend /tmp/ruex` to rebuild the compiler on each invocation, useful while editing the frontend. For a standalone binary, replace `run` with `build` and supply `-o PATH`. Use `emit` and `asm` to inspect lowerings. On x86-64 Linux the CLI rebuilds the self-hosted compiler for ordinary commands by default. `run` and `build` use direct ELF (`obj`), or assembly (`x64`) with an explicit `--frontend` so a supplied seed works too. Both native paths require `cc`. For repeated use, [build once](#rebuild-the-compiler) and supply `--frontend /tmp/rue-native/stage3`. `bootstrap`, `emit`, `--backend host` and the defaults on other platforms use the earlier seed language. `verify` and `verify-stream` need x86-64 Linux.

## What the checker establishes

```rue
fn divide(n: u64, d: u64) -> u64 no_panic requires d != 0 {
    n / d
}

fn ratio(n: u64, d: u64) -> u64 no_panic {
    if d == 0 { return 0; }
    divide(n, d)
}

fn distance(a: u64, b: u64) -> u64 no_panic {
    if a < b { b - a } else { a - b }
}
```

In `ratio`, the continuing path gives `d` the interval [1, 18446744073709551615]. Remove the guard and the call fails its precondition. Remove the precondition and the division in `divide` fails. In `distance`, an ordering between two stable values justifies the subtraction even though their individual ranges overlap.

* [syntax.rue](syntax.rue) uses the existing [ruelex](../../examples/ruelex) lexer, rechecks decimal literals for overflow, allocates permanent slots for bindings and indexes declarations before checking bodies. Forward calls work. The driver stages a temporary import tree to satisfy the host's import rules.
* [bounds.rue](bounds.rue) represents inclusive intervals and checks endpoint arithmetic before evaluating it. [check.rue](check.rue) checks every definition against its declaration. Live calls must establish the declared input ranges. A caller can rely only on the declared result and panic guarantees, including for recursion.
* Branches narrow both operands, retain ordering facts, and recompute the intervals of immutable arithmetic locals in binding order. Facts are restored on exit. The checker recognizes `x - x`, guarded `x / x` and `x % x`, and addition after `a <= 18446744073709551615 - b`. Calls are never assumed to repeat a previous result.
* [emit.rue](emit.rue) regenerates ordinary Rue or emits JSON Lines. [x64.rue](x64.rue) emits GNU assembly with a private stack calling convention. Arithmetic checks stay in the executable. Arithmetic failure prints a diagnostic and exits 101 without unwinding. [oracle.py](oracle.py) is a separate Python parser and concrete interpreter with an execution budget. Run `python3 oracle.py samples/ratio.ruex` to try it.

### Language boundary

A file has optional record and enum declarations and one or more `fn name(params) -> Type` definitions. After the return type come optional `no_panic`, zero or more `requires parameter comparison decimal`, then zero or more `ensures result comparison decimal`. Each definition ends in a braced block.

Value parameters name a scalar, generic parameter or nominal type. See [the grammar](LANGUAGE.md#compact-grammar) for mutable scalars, ranges, casts and Boolean expressions. The optional first capability parameter is described below. A block can bind immutable locals with `let name = expression;` and ends in an expression. Shadowing a live binding is an error. Expressions support decimal u64 literals, names, calls, parentheses, left-associative `+ - * / %` with ordinary precedence and `if condition { … } else { … }`. A function can use `if … { return expr; }` guards before its final expression. Comparisons are `== != < <= > >=`. In contracts, `!=` only accepts the two endpoints of the unsigned type so each contract denotes an exact interval. Empty contracts are rejected. Nesting and argument lists share a depth budget of 64, operator chains have a limit of 64 and bodies have a limit of 256 nodes.

`check` and `contracts` accept libraries. Executable emission requires a `main` returning u64. The ordinary entry accepts an optional borrowed Console and prints the result. A [stream entry](#binary-input-and-output) can also borrow stdin and return an exit status. Unmarked functions may trap. A live call from a `no_panic` function requires a `no_panic` target.

**Scope of the claims.** The checker covers modeled arithmetic and indexing traps and transitive calls. Result intervals describe normal returns. There is no guarantee of termination, stack space, successful I/O or a correct compiler. Correct programs such as `x - (x / 2)` for arbitrary `x` can fail checking due to lost correlation. Building the seed from scratch depends on the Rust compiler. A native stage 3 executable can rebuild the full experimental compiler without that seed.

## A checked data model

```rue
struct CanvasPoint {
    column: u64 < 800,
    row: u64 < 600,
}

fn pixel_index(point: CanvasPoint) -> u64 no_panic ensures result < 480000 {
    point.row * 800 + point.column
}
```

Every live construction must establish the field bounds. This includes construction in functions that have no panic guarantee. A caller with a `CanvasPoint` already has the evidence that `pixel_index` needs. Fields of different values are tracked separately. A check on one point's row cannot establish a fact about another point.

Declare records before functions. Each has one to sixteen ordered fields. The self-hosted compiler accepts any scalar or earlier struct or enum as a field. An unsigned field may have one comparison to a decimal constant. Construct a value with `CanvasPoint { column: 42, row: 0 }`. Write fields in declaration order. Values are immutable and copyable. A second declaration with identical fields describes a distinct type. Functions may take or return records. Numeric `requires` and `ensures` remain scalar. A projection uses the declared field bounds, so it can forget more precise facts about a particular initializer.

The self-hosted compiler [resolves types](native/resolve.ruex) and [computes the layout](native/layout.ruex) once per declaration. Both native paths pass values in logical slot order and reserve space in the caller's frame for a returned record. The earlier [seed compiler](typing.rue) supports records with `u64` fields and a smaller choice of payloads.

The [canvas program](samples/records.ruex) clamps a cursor, computes its index and reconstructs a point from the index. The independent specification of that round trip is the identity function.

```sh
python3 ruex.py --frontend /tmp/ruex run samples/records.ruex --backend x64
python3 ruex.py --frontend /tmp/ruex verify samples/records.ruex --against evals/identity.ruex --function round_trip --oracle
```

The first command prints 479323. The second checks all 480,000 possible offsets. The verification boundary accepts scalar arguments and results. A verified function can use records internally.

## Typed failures

```rue
enum Digit { Value(u64 <= 9), Invalid }

fn digit(b: u64) -> Digit no_panic {
    if b < 48 { return Digit.Invalid; }
    if b > 57 { return Digit.Invalid; }
    Digit.Value(b - 48)
}

fn double_digit(b: u64) -> u64 no_panic ensures result <= 18 {
    match digit(b) {
        Digit.Value(n) => { n * 2 },
        Digit.Invalid => { 0 }
    }
}
```

The constructor must establish the payload bound. In the first arm the binding `n` inherits that bound, so doubling is safe. The second arm chooses a recovery policy. A `match` evaluates the subject once, runs one arm and returns its value. Each pattern names the enum and variant. The compiler requires exactly one arm per variant and a common result type. Adding a case points callers to the missing pattern. There are no wildcards, implicit propagation, exceptions or handlers. A function can still bind and ignore a result.

Enums have one to sixteen variants. Each carries zero or one value of any permitted field type. Bind the entire payload to a fresh name in its arm. Use braced expressions for the arms, separated by commas. Return guards are limited to the surrounding function block. The checker visits every arm, even for a known tag. Enums are copyable values usable with generics, slices and buffers. Recursive payloads and generic enum declarations are outside this trial.

At calls the native layout has one tag word plus enough words for the widest variant. Arrays and buffers pack the tag into one byte and use the maximum byte width at each payload position. Unused slots are zero. Values are limited to 17 logical slots and 32 levels of named types. Use `python3 ruex.py layout applications/midi/events.ruex` to inspect widths in declaration order.

The [division command](samples/divide.ruex) parses two unsigned decimal integers with a literal slash between them. Each parse returns a value and end position, an empty operand or an overflow position. The outer function handles all three and checks the divisor. Only `main!` decides how to display a failure. No function in this program needs a panic effect.

```sh
python3 ruex.py --frontend /tmp/ruex build samples/divide.ruex --backend x64 -o /tmp/divide
printf '84/2' | /tmp/divide
printf '1/0' | /tmp/divide
python3 evals/failures.py --frontend /tmp/ruex
```

The first pipeline prints 42 and exits 0. The second prints `division by zero` and exits 4. Malformed syntax and overflow exit 2 and 3 with a byte offset. Whitespace, including a trailing newline, is a syntax error.

## Parametric functions

```rue
fn choose<T>(flag: u64, preferred: T, alternate: T) -> T no_panic
    requires flag <= 1
{
    if flag == 0 { preferred } else { alternate }
}

fn main() -> u64 no_panic {
    let divisor = choose(0, 2, 3);
    84 / divisor
}
```

One type parameter must occur in at least one input. Calls infer it from the arguments, and every occurrence must agree. A generic function can select, forward and return an opaque value. Even an unused definition cannot do arithmetic on that value or inspect its fields. Concrete parameters retain their usual operations and contracts. An effectful generic is spelled `fn report!<T>(...)`.

The signature above says something useful about the result. **The language has no way to manufacture a new T.** A normal return must come from one of the T arguments. The checker therefore knows that the divisor lies in [2, 3] without reading the implementation of `choose`. It still considers both arguments when the flag is constant. The inference applies only to a return type of T. A function returning a concrete u64 could always return zero.

The [departure example](samples/generic.ruex) uses the same function to select a gate and a delay. Run it and inspect the emitted versions.

```sh
python3 ruex.py --frontend /tmp/ruex run samples/generic.ruex --backend x64
python3 ruex.py --frontend /tmp/ruex instances samples/generic.ruex
python3 bench.py --generics
```

[The specialization pass](specialize.rue) walks calls starting at every ordinary function. It visits each distinct pair of a generic definition and concrete argument once, including across recursive calls. `instances` reports the nominal types, word counts and native body IDs as JSON Lines. IDs are local to a compilation. The host backend keeps nominally distinct functions. The x64 backend shares code between same-width records after checking. A one-field record and a scalar use different return conventions. Code generation refuses expansion beyond 4,096 generic versions or 262,144 expanded generic syntax nodes. Checking and signature review do not expand generics.

## Scoped borrowing and traversal

The [Lattice implementation](../../examples/lattice/topology.rue) counts the edges leaving a task. Here is the [experimental port](samples/outdegree.ruex).

```rue
struct Edge { before: u64, after: u64 }

fn outdegree(borrow edges: [Edge], task: u64) -> u64 no_panic
    ensures result <= edges.len()
{
    edges.count_where(|edge| edge.before == task)
}

fn main() -> u64 no_panic ensures result <= 3 {
    let edges: [Edge] = [
        Edge { before: 0, after: 1 },
        Edge { before: 1, after: 2 },
        Edge { before: 1, after: 3 }
    ];
    outdegree(borrow edges, 1)
}
```

The local array owns a fixed number of values, possibly zero. Its element type is explicit and must be a scalar, a concrete record or an enum. A borrowed slice is a read-only view of that storage for the duration of a call. You can borrow the same array again, or forward a view to another function. Storing, returning, mutating or passing it as a generic value is rejected. For exclusive access to a buffer see [`inout`](#growable-storage-and-exclusive-access).

`count_where` visits every element once in order. Its scoped binding is visible only in the Boolean predicate. The predicate may capture surrounding values and call functions under the usual effect and panic rules. The count never exceeds the length. Indexing `xs[i]` checks the bound at runtime and aborts with status 101 on failure. In a `no_panic` function, use a guard such as `if i >= xs.len() { return 0; }` or an index known to fit a local array. A guard for a different view does not suffice.

Save a length in an immutable binding to reuse it across checks. After a checked subtraction by a positive literal, the result is strictly below the original length. The rule also works after a buffer grows, since no operation can shrink it. A saved length never proves an upper bound on the current length of a mutable buffer.

```rue
fn last_or_zero(borrow xs:[u64])->u64 no_panic {
    let n = xs.len();
    if n == 0 { return 0; }
    xs[n - 1]
}
```

For multiplication the checker recognizes the usual unsigned limit test. The operands must be stable, such as immutable parameters or local fields. The condition must itself be safe. [The compiler](native/interval.ruex) uses this idiom to check product bounds.

```rue
fn saturating_product(x:u64, y:u64)->u64 no_panic {
    if y == 0 { return 0; }
    if x > 18446744073709551615 / y { return 18446744073709551615; }
    x * y
}
```

One postcondition can be relative to a named input slice. The checker proves `result <= xs.len()` for zero, lengths, counts and calls carrying the same guarantee. It follows immutable bindings and requires both branches to satisfy the promise. When the caller supplies a three-element array, the result has an upper bound of three. Summaries record the zero-based parameter position in `result_le_length_of`, excluding the console. The review command flags a removed bound or a change of the referenced argument.

```sh
python3 ruex.py --frontend /tmp/ruex run samples/outdegree.ruex --backend x64
python3 evals/outdegree.py
```

The sample prints 2. The [graph trial](evals/README.md#outdegree) checks which edges count, a stronger property than the result bound.

## Growable storage and exclusive access

```rue
fn collect!(inout values: Buffer<u64>, n: u64) -> u64 no_panic {
    if n == 0 { return values.len(); }
    values.push!(n);
    collect!(inout values, n - 1)
}

fn first(borrow values: [u64]) -> u64 no_panic {
    if values.len() == 0 { return 0; }
    values[0]
}

fn main() -> u64 no_panic {
    let mut values: Buffer<u64> = [];
    let count = collect!(inout values, 42);
    first(borrow values)
}
```

A buffer starts empty and owns its allocation until its block returns. It can hold a scalar, a concrete record or an enum. Use `push!(value);` to append and `set!(index, value);` to replace an element. Replacement checks the index after evaluating the index and value in order. Indexing gives a copy. Reading a saved copy remains safe after the owner grows. Each successful push raises the known minimum length on that path. A previous upper bound can become stale after growth.

A function that takes an `inout` buffer needs a bang. This exposes a `Buffer.mutate` effect on the signature. A function that owns its only mutable storage can stay plain, even when calling a helper with `inout`. The surrounding program cannot observe that allocation through a returned value. Console writes still need their own authority and bang.

The [access checker](access.rue) enforces these rules statically, including in unreachable code.

* `borrow values` gives a read-only `[u64]` view for the duration of a call. Multiple readers may overlap. After the call the owner can grow again.
* `inout values` requires exclusive access across **all** arguments of the call. `copy!(borrow values, inout values)` and `insert!(inout values, values.len())` are errors. Bind a length to a local first when needed. This rule is deliberately independent of argument order.
* Iteration holds a read-only view throughout its predicate. The arguments to indexing, `push!` and `set!` can read the receiver, so `values.push!(values[0]);` is legal. They cannot mutate it through a nested call. A saved pointer could otherwise be invalidated by growth.
* Neither an owner nor a view is a first-class value. You cannot return it, assign it to another owner, store it in a record or hide it in a generic parameter. This leaves no escaping references to annotate with lifetimes.

The native backend reserves space for eight elements on the first push and doubles capacity when full. It frees storage on every normal return, including a return guard. A trap aborts the program. Allocation failure is a separate process resource failure that exits 1 on x64. `no_panic` covers arithmetic and index errors, with no guarantee of available memory. The host path uses the seed compiler's `ArrayBuf` in programs with dynamic buffers, including for fixed arrays in those programs.

The [new compiler's scanner and declaration parser](native/README.md) exercise these rules. Build the outline tool and run it on an example.

```sh
python3 native.py --frontend /tmp/ruex -o /tmp/rue-outline
/tmp/rue-outline < samples/outdegree.ruex
```

## Authority, effects and the bang

```rue
fn report!(borrow out: Console, completed: u64, target: u64) -> u64 no_panic
    requires target <= 100
    ensures result <= 100
{
    let remaining = if completed <= target { target - completed } else { 0 };
    out.print!(completed);
    out.print!(target);
    remaining
}

fn main!(borrow log: Console) -> u64 no_panic {
    report!(borrow log, 18, 60)
}
```

Try `python3 ruex.py --frontend /tmp/ruex run samples/report.ruex --backend x64`. The two explicit lines are 18 and 60. The runner prints the result 42.

The entry point can accept one borrowed console. A function can forward the borrow as its first argument, never manufacture it, store it in a numeric binding or return it. The first parameter declares what the caller must supply. On a function with a Console, a bang declares that the function may write to it. Removing the bang from a printing function, omitting it at a call site or forwarding the call from a plain function is an error. A plain function can borrow the console and pass it to another plain function. The checker enforces this rule in dead code too. Panic is an independent property. A write can be panic-free under the modeled arithmetic rules.

This experiment has one console with decimal and raw byte output. Console parameters are erased after checking. Both backends evaluate arguments and operands left to right. A print statement emits an unsigned decimal and a newline, then continues with the rest of the block. The check covers the language's permission to request output. It gives no guarantee about the OS accepting it. The final display of a program result belongs to the runner.

## Binary input and output

A command-line filter declares a final `borrow input: [u64]` parameter on `main`, after any Console parameter. It receives a read-only view with one value per byte of stdin. The runner reads up to 16 MiB before calling the program. The returned value becomes its exit status for 0 through 255, or 1 for larger values. There is no automatic result print.

`out.write!(value);` writes a single byte. Above 255 it traps, so `no_panic` requires a proof of that bound. `out.write!("Rue\n");` accepts printable ASCII text with `\n`, `\r`, `\t`, `\"` and `\\` escapes. These literals are specific to `write!`. Use `out.write!(0);` for NUL. Both forms require a borrowed Console and an enclosing bang, just like `print!`.

```sh
python3 ruex.py --frontend /tmp/ruex build samples/unescape.ruex --backend x64 -o /tmp/unescape
printf '%s' 'Rue%20works%21%0A' | /tmp/unescape
python3 ruex.py --frontend /tmp/ruex verify samples/unescape.ruex --against evals/hex_spec.ruex --function decode --oracle
```

The [filter](samples/unescape.ruex) prints `Rue works!` and a newline. It preserves ordinary bytes, including `+`. An incomplete or invalid escape stops it with status 2 after any earlier output. The [blind agent trial](evals/README.md#percent-decoding) compares its two-digit decoder across every pair of byte values. It does not prove arbitrary stream behavior.

The native [adapter](stream.c) stores each byte in an eight-byte word. The host uses the seed compiler's file API through `/dev/stdin` and `/dev/stdout`, which must be reopenable. It allocates `ArrayBuf` storage for slices in stream programs. Its output path opens the device per write and is intended for cross-checking. The native backend reuses the frame for a self-call in tail position with the same native layout, including aggregate returns. Borrowing a local array or owing cleanup of a local buffer prevents reuse. Deep non-tail recursion can still exhaust the stack. The interpreter also has a 10,000-step budget per invocation.

## Two kinds of review

`diff` compares the checked public promises of every function. It reports removals, changed arity, dropped panic guarantees, narrower inputs, wider result intervals, changed capability parameters, changes to the bang and any change to a record or enum signature. The optional `types` object in the JSON summary contains record names, ordered fields and their inclusive ranges. For enums it contains ordered variants and their optional payloads and bounds. Type parameters are identified by position, so renaming T is harmless. Numeric interval entries for record and opaque values are full-range placeholders. Equivalent intervals, argument renames and reordered declarations are harmless here.

```sh
python3 ruex.py --frontend /tmp/ruex diff evals/line_total.ruex evals/wrong_rate.ruex
python3 ruex.py --frontend /tmp/ruex verify evals/line_total.ruex --against evals/expected.ruex --function line_total
python3 ruex.py --frontend /tmp/ruex verify evals/wrong_rate.ruex --against evals/expected.ruex --function line_total
```

The first command finds no declared change. The second compares all 250,100 possible input pairs and succeeds. The third returns 3. Its first counterexample is `{"args":[1,11],"expected":9,"actual":10}`.

[verify.py](verify.py) checks both files from private snapshots. The named functions must be free of console authority and declare `no_panic`, and the candidate must preserve the specification's declared guarantees. The specification controls the input domain. A [small C harness](sweep.c) enumerates its Cartesian product through a private checked-function export. This ABI trusts the harness to obey the input contract. The result is JSON with status `equal` (0), `different` (3), or `inconclusive` (2) on a refusal or incomplete execution. Invalid programs fail checking separately. Each execution has a ten-second budget and the domain is limited to one million cases. This is exhaustive comparison on one backend over those inputs. A mistaken specification or a shared compiler bug can still give false confidence. The [billing experiment](evals/README.md) adds a separate decimal model.

Add `--oracle` for a second reading of both source files. The independent parser and interpreter replay **every** tuple against the same private snapshots. If either native result disagrees with the interpreter, the report is inconclusive and includes a counterexample. Each side gets a 30-second interpreter budget and each call gets a step limit. The default native-only mode is useful for iteration. Use the extra check for reviewing compiler changes.

```sh
python3 ruex.py --frontend /tmp/ruex verify evals/line_total.ruex --against evals/expected.ruex --function line_total --oracle
```

## Executable specifications in source

```rue
fn advance(seconds: u64) -> u64 no_panic requires seconds < 86400 ensures result < 86400 {
    if seconds >= 86340 { seconds - 86340 } else { seconds + 60 }
}

spec advance {
    fn advance(t: u64) -> u64 no_panic requires t < 86400 ensures result < 86400 {
        (t + 60) % 86400
    }
}
```

A `spec` block contains its own program. Define the named function again, using any helpers and types declared inside the block. Neither program sees names from the other. The compiler checks the reference independently and the two signatures together. The implementation must accept the reference's whole input domain and keep its declared result guarantees. Both entry points need `no_panic`. This static check is part of an ordinary build. The reference is absent from emitted code. Use `verify` for finite comparisons or the optional Lean driver for a supported scalar law.

Place up to eight specs after all functions, one per target. Use pure u64 signatures for a scalar comparison. Each reference parameter's inclusive interval contributes a dimension of the domain. For byte filters use `spec main over [0, 10, 13, 65, 128, 255] through 5 { … }`, with a complete stream program inside. The alphabet is a nonempty list of distinct bytes. The length limit includes zero and the stated maximum.

```sh
python3 ruex.py --frontend /tmp/ruex specs samples/seconds.ruex
python3 ruex.py --frontend /tmp/ruex verify samples/seconds.ruex
python3 ruex.py --frontend /tmp/ruex verify samples/lines.ruex
python3 evals/specs.py --frontend /tmp/ruex
python3 bench.py --frontend /tmp/ruex --specs
```

[The clock](samples/seconds.ruex) covers 86,400 inputs. [The line normalizer](samples/lines.ruex) covers 9,331. Use `specs` to inspect half-open byte ranges in the original file. `contracts` marks a target with `has_spec`, and `diff` flags a removed or changed specification. Neither is evidence that the program agrees with the reference.

### Checking a mathematical law

With the [rebuilt compiler](#rebuild-the-compiler) and the pinned Lean toolchain, try the same clock with the [formal driver](formal/README.md).

```sh
python3 formal/gold.py --frontend /tmp/rue-native/stage3 --seed /tmp/ruex \
    samples/seconds.ruex advance --law advance --all
```

Changing `seconds + 60` to `seconds + 59` preserves the declared range and panic guarantee. The exact law reports the first mismatch at midnight. The kernel checks the exported expressions. Native machine code is tested separately, exhaustively for this clock.

### Reviewing a verification report

1. Review the reference and domain first. Save `spec_set_sha256` outside the implementation change. On later runs use `verify FILE --expect-spec DIGEST`. The digest covers each target, the exact reference bytes including comments and whitespace, and any stream alphabet and length. Moving a block or editing only implementation code leaves this digest unchanged.
2. Require exit 0, schema `rue.spec.v1`, status `equal` and the intended `source_sha256`. [The runner](evidence.py) takes one source snapshot, compares compiler and interpreter byte boundaries, then checks both programs using native execution and independent interpreter replay. A report includes source, production, frontend and verifier hashes, the limits and one entry per comparison. `cases` counts input tuples or byte strings. It does not count internal replays.
3. Exit 3 means a difference. Look at `checks[].first` for the first unequal tuple or shortest byte string, ordered lexicographically on ties. Stream observations include exit status and stdout in hex. Each entry hashes both complete result sequences. Scalar hashes use consecutive little-endian u64 values. Stream hashes use a little-endian u64 exit code, u64 output length and raw bytes per case.
4. Exit 2 and `inconclusive` mean evidence is incomplete, including when there are no specs, the pin differs, an engine disagrees with its interpreter, a budget is exceeded, or checking fails. Reject partial, malformed or missing reports. Some setup errors may occur before the driver can emit JSON.

Per spec the limit is 1,000,000 scalar cases or 100,000 stream cases. Stream inputs are at most 32 bytes, with at most 4,096 output bytes per case and 16 MiB per program. Each side gets ten seconds for native execution, thirty seconds for interpreted replay and 10,000 interpreter steps per call. Compilation, input parsing and host memory are outside these execution budgets. The runner executes native code locally and provides no sandbox. It trusts the machine, toolchain, harnesses and verifier. The digests identify inputs and results and provide no signature or proof of compiler correctness. The [mutation trial](evals/README.md#independent-line-ending-trial) shows how a reduced alphabet can hide an error.

## Compare complete filters

The checked [percent decoder](samples/unescape.ruex) can look two bytes ahead. First it checks `i < input.len()`, making `input.len() - i` safe. If at least three bytes remain, it can advance by three or read at offsets zero through two.

```rue
fn third(borrow input: [u64], i: u64) -> u64 no_panic {
    if i >= input.len() { return 0; }
    let remaining = input.len() - i;
    if remaining < 3 { return 0; }
    input[i + 2]
}
```

Changing the last line to `input[i + 3]` fails checking. The proof follows immutable names for the remaining length and requires the same cursor and slice for a read. This rule covers literal offsets. Runtime bounds checks stay in the executable.

`verify-stream` checks every input up to a chosen length over the supplied byte alphabet, including the empty string. Its entry point is `main` with a borrowed `[u64]` input and an optional Console. Both definitions must promise `no_panic` and the candidate must preserve the specification's entry contract. File-local helpers can differ.

```sh
python3 ruex.py --frontend /tmp/ruex verify-stream samples/unescape.ruex \
    --against evals/unescape_spec.ruex --alphabet-hex 00252b30414766ff --max-length 4
```

This checks 4,681 inputs over NUL, `%`, `+`, `0`, `A`, `G`, `f` and byte 255. The [independent specification](evals/unescape_spec.ruex) reads one byte at a time and uses a state machine. The [driver](verify_stream.py) runs both programs through x64 and independently interprets each input on both sides. It compares bytes and raw results across backends, then compares stdout and process exit status across programs, including output before an error. A return above 255 maps to exit 1.

A mismatch exits 3 and includes the shortest counterexample in hex, with ties broken by unsigned byte order. An incomplete run or a disagreement between backends exits 2 with `inconclusive`. Exit 0 means equality on exactly the reported domain. Two implementations can agree on a mistaken specification, or differ on inputs beyond the chosen bounds.

The [native harness](stream_sweep.c) calls each program's `rue_stream` entry repeatedly in a single process. It supplies the same slice layout as the CLI and records each call's output boundary separately. This checks program behavior in memory. The actual stdin adapter has separate integration tests. Limits are 32 input bytes, 100,000 cases, 4,096 output bytes per case and 16 MiB total output per program. Each side gets ten seconds of native execution and 30 seconds of oracle replay, subject to the interpreter's per-call budget.

## Rebuild the compiler

Start with the seed from the quick start. The [native rebuild](rebuild.py) checks each generation's contracts, compares generated code and requires identical stage 2 and 3 executables.

```sh
python3 rebuild.py --frontend /tmp/ruex --object --out /tmp/rue-native
frontend=/tmp/rue-native/stage3
python3 rebuild.py --frontend "$frontend" --object-seed --out /tmp/rue-again
python3 ruex.py --frontend "$frontend" verify samples/lines.ruex --backend obj
python3 ruex.py --frontend "$frontend" run samples/seconds.ruex --backend obj
```

The last command prints 59. With `--object` the seed generates assembly for the first compiler. The subsequent compilers generate ELF objects directly. With `--object-seed` a previous ELF-capable compiler can supply the first object too. Use the current seed when coming from a version without the new proof rules. Omit both switches to use the independent assembly path throughout.

The self-built frontend accepts `--backend obj` and `--backend x64` for builds, runs and verification. The former uses `cc` for linking and `nm` for entry discovery on ordinary builds. Use `obj FILE` directly on [the standalone compiler](native/README.md) for binary output. The `host` backend and `emit` remain seed-only. With no `--frontend` the Python CLI bootstraps a temporary native compiler on demand for `obj`.

### Earlier C experiment

The [small bootstrap compiler](bootstrap/README.md) reads its own source and emits C11. A rebuild checks the generated C and executable bytes across generations. See the guide for the language subset, architecture and trust boundary.

```sh
python3 selfhost.py --frontend /tmp/ruex --out /tmp/rue-boot --cross-check-host
python3 selfhost.py --stage /tmp/rue-boot/stage3 samples/checksum.ruex -o /tmp/checksum
printf Rue | /tmp/checksum
```

The checksum prints 186. The second command uses the rebuilt compiler and a system C compiler.

## Reproduce the evidence

```sh
python3 -m unittest discover -v
python3 evals/billing.py
python3 evals/outdegree.py
python3 evals/streams.py
python3 evals/lookahead.py
python3 evals/buffers.py
python3 evals/scanner.py
python3 bench.py --buffers
python3 bench.py
python3 bench.py --selfhost
python3 bench.py --native
python3 evals/conformance.py --frontend /tmp/ruex
```

Tests include 245 interval arithmetic cases against unbounded integers, generated control flow, overflow and zero-divisor traps, scope and contract regressions, execution against a separate interpreter, and mutations of the billing rule. See the [experiment log](EXPERIMENTS.md) for decisions, measurements and open questions.
