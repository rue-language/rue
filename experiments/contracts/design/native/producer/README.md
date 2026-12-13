# A Rue compiler for four-word decisions

The [self-hosted compiler](../../../native/README.md) builds [choosec.ruex](choosec.ruex). This new compiler reads a small fragment of the ownership dialect and emits native x86-64 function bytes. It uses the [self-hosted compiler's scanner](../../../native/scan.ruex), records token spans into the source, parses both branches of each decision and patches forward jumps into a buffer of bytes. Its own implementation uses the earlier dialect, so it cannot compile itself.

## Try the complete chain

Use x86-64 Linux and GNU binutils. Start in `experiments/contracts`. To obtain the self-hosted compiler, follow [the rebuild instructions](../../../README.md#rebuild-the-compiler) or reuse an existing `stage3`. Building and running the producer needs no Python, C compiler or Rust compiler once you have that executable. The independent validator uses Lean 4.33.1, Lake and their native build toolchain.

```sh
cd design/native
stage=/tmp/rue-native/stage3
work=$(mktemp -d)
sh producer/build.sh "$stage" "$work/choosec"
"$work/choosec" < examples/distance.ruex > "$work/distance.bin" &&
    objdump -D -b binary -m i386:x86-64 "$work/distance.bin"
sh producer/test.sh "$work/choosec"
(cd proof && lake build)
validate=$PWD/proof/.lake/build/bin/rue-validate
"$validate" examples/distance.ruex "$work/distance.bin"
sh producer/mutate.sh "$stage" "$validate"
```

[Distance](../examples/distance.ruex) compiles into 19 bytes. A comparison and a conditional jump select one of two subtractions. At offset 3, `73 07` jumps seven bytes when `a >= b`. Both paths return the larger word minus the smaller one. [Rank](../examples/rank.ruex) and [pairs](../examples/pairs.ruex) exercise nested decisions.

```text
48 39 f7  73 07
48 89 f0  48 29 f8  c3
48 89 f8  48 29 f0  c3
```

The output is the body of `choose`. It takes unsigned words in RDI, RSI, RDX and RCX and returns a word in RAX under the System V AMD64 calling convention. It makes no calls and requires a valid return address on the stack. A raw file is a candidate for [independent translation validation](../proof/Validate.lean). Do not execute a candidate on the strength of a successful compilation alone.

## What gets checked

The producer recognizes the exact module, function signatures and driver token sequences shown in the examples. The driver is there so that the general compiler can also run the source. Each subtree is a decision or a return.

* A decision compares two of `a`, `b`, `c`, `d` with `<`, `<=`, `>`, `>=`, `==` or `!=`. Both branches are required.
* A return gives an argument, a decimal constant from 0 to 255, or the difference of two arguments. The latter requires equal argument names or an enclosing comparison that proves the subtraction safe. Each branch inherits its own copy of the known order relationships. There is no transitive inference.
* The producer accepts comments and flexible whitespace. The Lean validator independently requires the exact [canonical spelling](../proof/Source.lean) of the whole source, down to the trailing newline. It also checks the arithmetic and the exact lowering. Its theorem concerns the four-word function.
* Input is limited to 1 MiB and decisions to 64 levels. A true branch can occupy at most 127 bytes because a signed forward short jump must reach the false branch. The producer checks the whole tree and driver before emitting a byte.
* Require exit 0. Rejected inputs exit 2 without writing code. Host errors can leave partial output. Discard it on failure.

The build checks every Rue function in the combined compiler for a `no_panic` contract, including the scanner. The self-hosted checker verifies modeled arithmetic, index accesses, byte conversions and calls. Its checks exclude stack space, termination, allocation and operating system failures.

[The mutation test](mutate.sh) demonstrates why this still needs an independent check.

| Edit to the compiler | What catches it |
| --- | --- |
| Remove the displacement bound before narrowing to a byte | The self-hosted compiler reports a possible conversion failure. |
| Remove the token bound before incrementing a cursor | The self-hosted compiler reports possible overflow. |
| Emit `JB` in place of `JAE` | The altered producer passes its own safety checks. Lean rejects the wrong branch in the produced code. |
| Emit `JA` in place of `JAE` | Both distance programs yield zero on a tie. Lean rejects the altered bytes for the original source and accepts them for `a <= b`. The certificate requires the specified lowering, even when a different translation is equivalent. |
| Skip the guest subtraction check | The altered producer accepts an unsafe source. Lean rejects its candidate even though it contains the requested instructions. |

[The byte comparison](test.sh) uses GNU `as` as a second encoder. It checks all 96 combinations of two registers and a comparison, every allowed literal, guarded subtraction, branch and nesting boundaries, and rejection without partial output. The tests never execute candidate functions.

[The same script](test.sh) also tests every single-guard subtraction with distinct guard operands. Four argument values can realize at most four distinct ranks. Replacing each value with its rank preserves every comparison and whether a subtraction underflows. Enumerating all four-tuples of ranks 0–3 gives an independent oracle. Of the 2,304 trees tested, 720 are safe and the producer accepts exactly these.

## Build and runtime boundaries

[build.sh](build.sh) prepends the Rue scanner, asks the supplied compiler for an ELF object and checks its contracts report. The optional third argument selects a modified compiler source for the mutation test. GNU `as` and `ld` link a freestanding static executable. The [stream adapter](stream.S) translates stdin into the older descending word-slice layout. It provides unbuffered byte writes, allocation, copying, cleanup and fatal errors through Linux system calls. It checks the mapping count when Rue returns.

The adapter implements only the runtime needs of this compiler. Stage 3 always emits references to decimal and string printers. Neither is used here. The link explicitly routes those unsupported operations to a fatal exit instead of providing a general-purpose C library. The adapter, scanner, compiler executable and host tools are outside the Lean theorem. The validator consumes the reviewed source and candidate function bytes independently.
