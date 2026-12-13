# From an ownership program to an executable

[Audition](../examples/tracks/README.md) reads a Standard MIDI File, groups takes by channel and picks two for a musician to preview. The compiler here takes both Rue modules all the way to an x86-64 executable. Lean checks the installed instructions for a ranking decision and [what happens in memory when a track leaves the queue](MEMORY.md).

The [owned enum guide](../ENUMS.md) follows a second executable through a consuming match, including a missing payload. The demo also [checks a monitor and rejects a zero divisor](../VERIFYING.md) directly from the typed plans.

**Try it from `experiments/contracts`** on x86-64 Linux with 4 KiB pages, `mincore`, Rust (tested on 1.92.0), its host linker, GNU binutils including `ld`, coreutils including `sha256sum`, awk and Lean 4.33.1 with Lake. Give the script a new directory.

```sh
sh design/native/demo.sh /tmp/rue-demo
```

Look for `PASS kernel replay` and `Selected tracks 3 and 5`. Compare [the expected report](../examples/tracks/README.md) with `/tmp/rue-demo/report.txt`. The eight `drop` lines in `trace.txt` should read `2 0 4 1 6 5 3 7`. The command builds the compiler, installs a 39-byte candidate from [the Rue producer](producer/README.md), checks the emitted file, compares a native removal against Lean over 2,704 bytes of real memory and runs the application. The raw candidate is included so you can do this without an earlier compiler. Pass an absolute path to a trusted `stage3` as a second argument to regenerate it and require byte equality.

## What is self-hosted?

| Component | Written in | Job |
| --- | --- | --- |
| [Earlier compiler](../../native/README.md) | Earlier experimental Rue | Compiles its own source to the same native executable across bootstrap stages. It also builds `choosec`. |
| [choosec](producer/choosec.ruex) | Earlier experimental Rue | Parses four-argument decision functions in the new syntax and writes machine instructions. It cannot compile itself. |
| [ruec](main.rs) | Rust, standard library only | Compiles the [ownership dialect](../README.md), including the full MIDI application. This compiler does not yet compile itself. |
| [Reference frontend](../compiler.py) and [C generator](../emit.py) | Python | Let us change rules quickly, keep the older experiments runnable and cross-check independent translations. |
| [Executable specification](../formal/Machine.lean) and [translation validator](proof/README.md) | Lean | Execute structured ownership plans and, separately, check a limited source-to-machine translation. |

The earlier language can express a compiler for decisions. It lacks the new syntax and ownership rules. Keeping both lets us write a meaningful part in Rue today and compare three different readings of the same source. Only the comparison suite needs Python and generated C here. Rust's normal host build and Lean's own toolchain still have native build dependencies.

## Compile without a proof build

```sh
out=$(mktemp -d)
sh design/native/build.sh "$out/ruec"
PATH='' "$out/ruec" check design/examples/handoff.ruex
PATH='' "$out/ruec" build design/examples/handoff.ruex -o "$out/handoff"
PATH='' "$out/handoff"
```

Expect `result 60` and drops `2 1 3 0`. The compiler writes a new file and refuses to overwrite one. A built `ruec` compiles programs directly with no assembler, linker, Python or C compiler on its path. Generated executables have no dynamic interpreter or libc dependency.

* `check` reads modules in dependency order and checks types, ownership, grants, effects and `no_panic`. Use `--provide Tariff=graduated` for a provider defined by an earlier module. `--implicit` selects the comparison rule for ownership transfer.
* `plan` emits a complete input for [Lean certification](../VERIFYING.md). `policy` emits a separate report for frontend comparisons. No unchecked plan input can reach this compiler's emitter.
* `build -o PATH` uses the general backend. `--kernel choose=FILE` requests a particular machine implementation of a pure, checked function. [The binder](kernel.rs) regenerates its exact bytes from the application's typed plan, refusing a different body, signature or effect. **Binding does not run Lean.** Use the demo or [replay instructions](proof/README.md) to check the actual bytes separately.

## What is proved?

[Read the comparison](examples/rank.ruex) and [the mathematical rule](proof/Examples.lean). A take wins if it has more attacks or if counts tie and it has a strictly greater velocity sum. Keeping the incumbent on an exact tie matters. Replacing `b > d` with `b >= d` passes the safety checks, returns the same number of picks and quietly substitutes track 4 for track 5. Lean proves a counterexample with both counts 2 and both sums 160.

For all `2^256` combinations of four input words, the reviewed function's **actual 39 bytes** implement that rule in the [x86 model](proof/X86.lean). The [call proof](proof/Call.lean) starts when control reaches four loads with valid score slots and ends after storing the decision. It covers 40 more bytes in the caller. Replay also checks the expected ELF headers, mapped extent and entry address. A [second proof](proof/Score.lean) starts earlier, from a borrowed list of up to 8,192 attacks and two incumbent words. Its block model checks 278 bytes of the score routine and 103 bytes of caller preparation. It proves the score uses the attack count and the sum of all velocities, then composes that result with the verified comparison.

Why check the score too? Changing `total + note.velocity` to `total + note.key` in [energy](../examples/tracks/audition.ruex) changes **one byte** at file offset 12797. It selects tracks 3 and 4. The comparison and its caller are identical. Only the extended proof distinguishes the field read. The [memory proof](MEMORY.md) starts with valid descriptors and checks indexed lookup, overlapping copies and ownership transfer in a small machine model. It also checks the specific Track callback and buffer destructor with a page-level unmapping model. The ordinary compiler pipeline, decoder, allocator, other generated destructors, OS loader and hardware remain outside the proof. [The proof guide](proof/README.md) gives the exact assumptions and a way to try breaking them.

## Implementation choices

[Parsing](parse.rs) feeds [checking and lowering](check.rs), then [typed instructions](ir.rs) feed the [emitter](x64.rs). Ordinary functions take a result pointer and an array of argument pointers. Locals use frame slots, records have inline fields and a buffer occupies one descriptor pointer. An enum occupies one tag word and room for its largest payload. Construction clears unused storage. The cleanup routine tail-calls the active payload’s callback if needed. A move transfers cleanup responsibility in the plan. The compiler emits type-specific cleanup in reverse order. This simple internal calling convention prioritizes observable behavior. Only a bound decision uses four word registers and returns in RAX.

The [runtime](runtime.S) uses Linux system calls for byte input, decimal output and mappings. Logical IDs let tests compare release order across implementations with different allocators. A normal exit checks for unbalanced mappings. A modeled panic prints the trace so far and exits 101 without unwinding. Resource or I/O failures use 102. [ELF emission](elf.rs) separates read-only executable code from zero-filled writable state and declares a non-executable stack.

Restrictions include a 67-level combined syntax budget, a 4 MiB static budget for the acyclic Rue frame chain (additional stack space is needed for helpers), a single platform and whole-program compilation. The [ownership dialect's limits](../README.md) still apply. There is no incremental cache, general spec command or source debugger here. Keep using `python3 -m design verify` for bounded comparisons against `.spec` files.

## Reproduce the evaluation

With a trusted [rebuilt earlier compiler](../../README.md#rebuild-the-compiler), Python 3.9+, `cc` and GNU ld, run this from `experiments/contracts`. This executes locally built code.

```sh
sh design/native/review.sh /absolute/path/to/stage3
```

The script includes the Rust and runtime suites, Lean proof and axiom checks, assembler comparisons, altered compilers, literal replays, cross-checks against the Lean ownership interpreter and five JSON reports. It is separate from `python3 review.py --full`, which checks the earlier compiler and reference implementation.

| Evidence | What is compared |
| --- | --- |
| [General compilation](audit.py) | 19 programs on 8,072 inputs including 216 panics, plus 128 [generated queue programs](tests/queues.py) on 768 inputs. Compare both frontends' plans and policy evidence, Lean, independent predictions, C and direct executables. Include exact stdout, status and order of drops. |
| [Plan verification](../VERIFYING.md) | Derive checks from both compilers, reject stale evidence, probe capability uses and compare a monitor with an independent answer on 259 inputs across Lean, C and direct executables. |
| Static rejection | 40 invalid programs, 864 relation checks and tests for use after transfer, stale facts and missing grants. |
| [Rue producer](producer/README.md) | 354 byte comparisons against GNU as, 2,304 guarded differences against order enumeration, rejection tests and five deliberately altered compilers. |
| [Machine trials](kernels.py) | Three functions on 49,683 full-width inputs on real hardware, plus 629 driver inputs per function per backend. Reject all 1,832 single-bit function edits. |
| [Memory](MEMORY.md) | Compare before and after snapshots, 5,600 removals, eight bounds traps and 40,965 score decisions. Reject 792 one-bit instruction edits and six snapshot changes. |
| [Destruction](proof/Destructor.lean) | Check 280 releases and the corresponding pages, plus corrupted callbacks, log order, all 1,416 one-bit changes in callback, drop, unmap and prefix, and eight validator mutations. |
| [Enums](../ENUMS.md) | Replay the compiled `Chunk` fixture, tamper with its tag test and compare 402 telemetry streams and 1,574 diagnostic MIDI cases. |
| [Shipment queue](tests/ownership_trial.py) | Run 164 input streams, including six traps. Compare nested releases even when two programs give identical results and output. |
| MIDI | Run ordinary and bound code on 278 files and 1,296 single-bit edits of the fixture. Reject the wrong-field program, 12 scoring edits, six caller edits and seven changes to the ELF layout or file length. |

The general report includes median elapsed milliseconds over 11 fresh `ruec` processes per command for Handoff, MIDI and booking. File I/O and process startup are included. The proof build and Rust bootstrap run separately. These small file timings do not predict large-project performance.
