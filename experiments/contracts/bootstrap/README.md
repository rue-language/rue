# Rebuilding the bootstrap compiler

The four `.ruex` files in this directory form a small compiler that can compile its own source. It reads a source file on stdin and writes C11 to stdout. The original Rue compiler and the experimental frontend can both be taken out of the loop once you have a working stage. The checked frontend supports a larger language and still needs the original Rust compiler.

## Run it

Start in `experiments/contracts` with `RUE` pointing at a built compiler as in the [guide](../README.md). The seed build needs x86-64 Linux, Python 3.9+, and a system `cc` with GCC-compatible flags. The host cross-check also needs reopenable `/dev/stdin` and `/dev/stdout`.

```sh
python3 ruex.py bootstrap -o /tmp/ruex
python3 selfhost.py --frontend /tmp/ruex --out /tmp/rue-boot --cross-check-host
cd /tmp/rue-boot
cmp stage2.c stage3.c
cmp stage2 stage3
./stage3 < compiler.ruex > replay.c && cmp replay.c stage3.c
cd -
```

The build exits with an error on any failed stage or comparison. It prints hashes and timings in JSON on success. Omit `--cross-check-host` to skip the alternative host route. To use stage 3 on a new program without invoking either seed compiler, run these commands from `experiments/contracts`.

```sh
python3 selfhost.py --stage /tmp/rue-boot/stage3 samples/checksum.ruex -o /tmp/checksum
printf Rue | /tmp/checksum
```

The [checksum](../samples/checksum.ruex) prints 186. The standalone path runs the given compiler, then invokes `cc` on its output. It still uses [runtime.h](runtime.h) for checked arithmetic, slices and output, plus [stream.c](../stream.c) for stdin. A failed translation can produce a partial C prefix. Always check the exit status before feeding any output to `cc`.

## What happens at each stage

1. The repository's Rust compiler builds the full frontend from `.rue` sources. [selfhost.py](../selfhost.py) concatenates the four files in a fixed order and retains the exact input as `compiler.ruex`.
2. The frontend parses and checks this program and generates [x64 assembly](../x64.rue). A system assembler and linker build stage 1. With `--cross-check-host` the same program also passes through [host Rue](../emit.rue) and the original compiler. That binary must emit identical C.
3. Stage 1 reads `compiler.ruex` and emits `stage2.c`. The system C compiler reads those bytes via stdin to build stage 2. Stage 2 repeats this to build stage 3. The driver requires equality of both generated sources and both executables. Stage 3 must also regenerate the same C.
4. [Integration tests](../test_bootstrap.py) compare all three stages against direct x64 and the independent Python interpreter on other programs. They also edit the compiler's own lowering of addition to emit subtraction, rebuild it, and check that `40 + 2` becomes 38 under the mutant and 42 under the original.

## How the compiler works

* [scan.ruex](scan.ruex) reads bytes, matches identifiers and keywords, checks escapes, skips comments and finds matching braces.
* [expr.ruex](expr.ruex) parses arithmetic by precedence and emits a sequence of C statements. Each expression writes one result variable. It saves the arguments of a call in order before making the call, preserving observable effects. It validates decimal overflow, removes leading zeros and escapes question marks in string literals to avoid C trigraphs.
* [block.ruex](block.ruex) handles bindings, guards, branches and output. A tail guard either returns immediately or falls through to the rest of the block.
* [compiler.ruex](compiler.ruex) walks the input twice. Prototypes allow mutual recursion. Definitions and an entry wrapper follow. The C compiler checks names, arity and types using distinct structs for borrowed slices and the Console. The generated code uses checked unsigned operations even in optimized builds.

The Python driver knows the ordered filenames and the build procedure. The parser, scanner and code generator all run inside the compiled experimental language.

## Boundary of the experiment

The bootstrap subset has u64 functions, immutable scalar lets, conditional expressions, early return guards, calls, arithmetic, comparisons, borrowed `[u64]` parameters with indexing and `len()`, and effectful functions with a leading borrowed Console. Bang and Console go together here. A plain function that accepts a Console without writing is available only in the full frontend. Input is ASCII source with `//` comments.

The core rejects contract annotations, records, generics, array declarations and `count_where`. It makes no static panic guarantees. Use the full frontend for those features and for checking language rules such as shadowing in a nested scope. The bootstrap parser has a failure status instead of source diagnostics, and the C compiler can diagnose type and link errors. Acceptance of malformed syntax and resource limits can differ between the two implementations.

The rebuild demonstrates a fixed point for the same source, runtime, target and toolchain. It cannot rule out a shared compiler or runtime bug. The current C invocation uses `-O1 -foptimize-sibling-calls`. Deeply nested source and non-tail calls can still exhaust stack space. The C optimizer's tail-call behavior is platform-dependent. These compilers are experimental and intended for trusted builds. See the [timings and decisions](../EXPERIMENTS.md#self-hosting-and-build-cost).
