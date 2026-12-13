# Experiment log

Work lives on `experiment/panic-contracts`. Each decision below applies only to the experiment. Revisit a decision when a workload breaks its assumptions.

| Question | Evidence and current decision | Next falsification test |
| --- | --- | --- |
| 1. Can panic and refinement checks stay small? | Keep checked u64 intervals, explicit `no_panic` and local ordering facts. Generated control flow and native traps agree with the concrete interpreter. | Measure false rejections on indexing and loops. Keep runtime checks while validating the proof rules. |
| 2. How much data modeling and generic machinery earns its cost? | Keep nominal records with checked field bounds. Both backends share the resolved types and layouts. The [canvas](samples/records.ruex) trial proves an index bound without restating coordinate requirements. | One opaque type parameter works for both records and numbers. Recheck the origin rule and code sharing if adding type-dependent operations or destructors. |
| 3. Can scoped access express real iteration? | Keep read-only borrowed slices and ordered counting. The [outdegree port](samples/outdegree.ruex) proves a length-relative result bound and passes an independent histogram trial. | The compiler reads dynamic input through a borrowed slice. Try replacing parser recursion with an explicit bounded iteration construct and compare code size, clarity and stack use. |
| 4. Can agents check behavior separately from interfaces? | Keep a separate finite `verify` command. It catches all three [billing mutants](evals/README.md) that pass `diff`. | A [blind URL-decoder trial](evals/README.md#percent-decoding) found 192 wrong answers after a safety repair. Test whether changing the brief leads both agents to the same mistake. |
| 5. Which effects deserve type-level visibility? | Keep arithmetic panic separate from a borrowed Console and a checked `!` for writes. The [report sample](samples/report.ruex), byte filter and compiler exercise propagation and accidental writes. Stdin is an immutable parameter supplied by the runner. | Measure signature and call-site noise with a second authority before generalizing the effect syntax. |
| 6. Can an independent backend keep up? | Keep direct x64 alongside host Rue and a separate interpreter for comparison. All three agree on the tested scalar and multiword values, including calls with 16-field records. | The two compiler builds emit identical C on the bootstrap source. Compare code quality and runtime costs on larger programs before selecting an optimization pipeline. |
| 7. Can the experiment build its compiler? | Keep the [self-hosted subset](bootstrap/README.md) as an executable test. It reaches identical C and native executables. The richer checker still uses a Rust seed. | Port static contract checking into the bootstrap language before considering a change of seed. Measure the cost of doing so without general heap ownership. |

## How far can source verification reach into the executable?

Keep the [Rust implementation](design/native/README.md) of the ownership dialect independent of the Python frontend and C backend. Use [a compiler in Rue](design/native/producer/README.md) to produce native code for a restricted sublanguage. A successful safety check on this compiler still permits it to emit the wrong conditional jump. [An independent validator](design/native/proof/README.md) caught that mutation. When the compiler and specification change together, only a separate statement of intent can detect a policy mistake. The MIDI example pins the earlier-channel tie rule.

A second test changed where the caller loaded its operands. The leaf proof still passed. Checking the actual load, relative call and store sequence catches this class of mistakes for one reviewed call. An independent review then zeroed the file headers without touching either sequence. Replay now checks the ELF layout and file length too. Changing the input to the score from velocity to key changed a single instruction byte and picked the wrong track while passing all of those checks.

The [scoring proof](design/native/proof/Score.lean) now starts from a borrowed list of attacks, computes the sum and feeds it to the comparison. [Try the one-byte mistake](design/native/proof/README.md#reproduce-the-scoring-error). The [memory proof](design/native/MEMORY.md) connects that list to bytes, checks the runtime lookup and shows that a transferred track survives abstract disposal of its source. One stale pointer remains in the old final slot. [The destructor proof](design/native/MEMORY.md#which-pages-disappear) now checks the installed callback, the reverse traversal, the unmapping requests and the survivor under page-level memory assumptions.

## Can an error own data?

[Owned enums](design/ENUMS.md) make normal failures explicit. A MIDI decoding error releases the unfinished track. A telemetry error returns its checksum evidence to the caller. Both fit one consuming match rule. Keep the rule for this trial. The telemetry author wanted to inspect queued statuses without removing them, so a borrowed match is worth exploring.

## Can an earlier proof cover a new instruction?

The [stale evidence test](design/native/tests/diagnostics.py) exposed a zero divisor in an ownership-correct plan. Both source compilers rejected the bad source. The old numeric checker accepted an earlier report. Keep [certification from the plan](design/VERIFYING.md) as the verification boundary. The checker now derives obligations and call edges directly, including on unreachable arms. A passing report about a different set of operands cannot satisfy the checker.

One agent wrote a monitor with refined enum payloads and traversals. Across 614 operand edits, 207 passed ownership and shape checking. Of those, 23 trapped on our 31 inputs. Certification rejected all 23. Another 80 passed certification but changed the answer. A [separate behavioral specification](design/examples/monitor.spec) catches even a valid substitution of one nonzero denominator for another. Keep both kinds of check. The next proof challenge is to show that abstract facts remain true in all reachable interpreter states.

## Findings from agent trials

The checker review singled out branch coverage and loss of correlation. A separate interpreter now executes generated tests over small domains, including 1,014 calls to six generated functions, plus unsigned boundary cases and arithmetic traps. Guard mutations are rejected. The checker handles `x - x` exactly and still conservatively rejects `x - (x / 2)`.

A separate billing trial found that introducing a local subtotal could break a proof. Replaying only immutable arithmetic intervals in binding order after a branch now preserves that bound. The trial also needed a way to run a named function over a public domain. The current runner uses a dedicated export, eliminating the earlier dependency on private generated names. It checks both inputs from snapshots, limits enumeration, validates result ranges and reports the first mismatch. A separate interpreter and Python Decimal model reduce dependence on shared compiler assumptions.

An adversarial review highlighted correlated backend bugs. A test now deliberately changes emitted assembly so both the specification and implementation give the same wrong result for one input. Native-only comparison reports equality. The optional independent interpreter cross-check catches the disagreement on either side. Both unmodified billing programs agree with the interpreter across the entire domain.

The console trial exposed a second proof limitation. A guarded difference of overlapping intervals was safe but lost its result bound. Keeping the largest possible minuend minus the smallest possible subtrahend now proves `remaining <= 100` in the sample. The trial also checks that a capability never shifts the numeric arguments in a contract.

The records trial reconstructs a point from a linear index, then computes the index again. All 480,000 valid offsets matched the identity function on x64 with an independent interpreter replay. Multiplying by a stride of 799 still satisfies the result bounds. The executable spec finds 479,200 disagreements, starting at offset 800, which maps to 799.

## Timing baseline for the scalar compiler

One local x86-64 Linux run of `python3 bench.py`. Times are milliseconds, median ± median absolute deviation of eleven fresh processes after one warmup. The checker column measures signature and body checks including source reading and parsing. The build adds a single entry function, emits assembly for all definitions and runs the system assembler and linker via `cc`. The driver verifies the resulting binary prints 42 outside the timed region.

| Ratio functions | Library bytes | Check | x64 build |
| ---: | ---: | ---: | ---: |
| 1 | 111 | 0.73 ± 0.09 | 27.74 ± 0.97 |
| 100 | 11,190 | 8.94 ± 0.57 | 38.59 ± 2.52 |
| 1,000 | 112,890 | 83.62 ± 3.86 | 134.48 ± 3.42 |

These are generated single-file functions, with no optimization pipeline, compiler bootstrap or cross-module work. The [250 ms goal](../../docs/designs/0071-release-quality-compiler-performance-contract.md) concerns a pinned release-quality Lattice build on the reference machine. The small probe can track local regressions. It cannot predict the Lattice result.

After adding record types, another local run on the same 1,000-function generator measured 91.73 ± 9.18 ms to check and 140.97 ± 5.10 ms to build. The preceding compiler measured 114.91 ± 31.25 ms and 140.68 ± 9.72 ms in an adjacent run. Noise is too high here to attribute a speedup or a small regression to the type pass.

## Generic specialization

An agent implementing a gate and delay selector found that even `84 / identity(2)` required an extra guard. Because an abstract T can only come from a T input, a generic result now joins the intervals of those arguments. Tests check that a possible zero in either position still causes refusal. The argument's origin is guaranteed by the type system. Which argument the function selects is a separate behavioral question.

Run `python3 bench.py --generics` on x86-64 Linux with GNU `size`. This holds 64 two-word record declarations, 64 callers and 6,958 source bytes constant. The independent variable is the number of nominally distinct instantiations of the same selector. Sizes are bytes of the assembled object's .text section. They exclude the linker and C runtime. Time covers a fresh compiler process through assembly output, with eleven samples after warmup.

| Distinct types | Before sharing | After sharing | After sharing, ms ± MAD |
| ---: | ---: | ---: | ---: |
| 1 | 5,502 | 5,502 | 8.59 ± 0.73 |
| 8 | 5,992 | 5,502 | 7.76 ± 0.33 |
| 32 | 7,672 | 5,502 | 7.78 ± 0.32 |
| 64 | 9,912 | 5,502 | 7.52 ± 0.32 |

Each duplicate cost 70 bytes here. The native backend can share the code because every operation on T depends only on its calling convention. The type checker and host backend preserve each nominal identity. Differential tests pass distinct values through mutual recursion, including a scalar and a one-field record with different return conventions. The timing spread gives no evidence of a compile-time speedup.

## Scoped iteration

The port targets the [actual Lattice edge-list scan](../../examples/lattice/topology.rue), which visits every edge and compares its `before` task. Borrowing is explicit and second class. The native backend passes two words, an address and a length. The array lives in its owner's frame. Neither backend requires a heap allocation for this operation. Reuse, forwarding, nested counts with observable output, malformed length guards, empty lists, and index traps are covered by tests.

A first attempt to lower an owner's length as a method call failed because the seed compiler exposes that method on borrowed views only. The host emitter now uses the known length directly for a local array. The dynamic length remains in the borrowed view. The [behavioral trial](evals/README.md#outdegree) catches four wrong implementations that pass all declared guarantees.

A fresh local 1,000-function probe after adding slices measured 86.09 ± 4.37 ms to check and 165.74 ± 10.36 ms to build. This measures the ongoing cost to scalar code. It does not measure a complete Lattice build.

## Self-hosting and build cost

The [bootstrap compiler](bootstrap/README.md) is a 19,363-byte compiler workload written entirely in the experimental surface language. Its scanner, recursive descent parser and C emitter process their own source. A second build using the host backend agrees on all 32,330 bytes of generated C. Two subsequent generations agree on both the source and executable bytes. The C runtime and toolchain remain trusted. The full contracts frontend remains a separate Rue program built by the Rust compiler.

Run `python3 bench.py --selfhost`. The local machine used x86-64 Linux with Debian GCC 14.2.0. Each row is the median and median absolute deviation of eleven fresh processes after a warmup. The frontend is already built. Timed translation includes reading the source and writing generated text through pipes. The final row includes the generated C, `cc -O1 -foptimize-sibling-calls` and linking.

| Operation on the same compiler source | ms ± MAD |
| --- | ---: |
| Full frontend check | 16.21 ± 1.51 |
| Full frontend through x64 assembly and link | 98.65 ± 13.17 |
| Stage 1 generates C | 4.15 ± 0.76 |
| Stage 3 generates C | 2.95 ± 0.20 |
| Stage 3 generates C and builds a new compiler | 296.30 ± 25.73 |

The compiler written in the bootstrap subset performs less semantic analysis than the full frontend. The translation-only rows omit all C type checking. A separate run of the 1,000-function scalar workload measured 92.14 ± 4.58 ms for checking and 159.46 ± 6.45 ms through direct native linking.

**Decision.** Keep the C path for reproducibility and independent comparisons. Investigate direct native code generation for interactive builds. C compilation alone consumes most of a rebuild and the combined median already exceeds 250 ms on this small input. Neither path has run the required release-quality Lattice workload. No result here qualifies as an ADR-0071 measurement.

**Failures that changed the design.** A reviewer found that a 500,000-byte comment or a 250,000-byte string could exhaust the compiler stack. The scanner now keeps its per-byte recursion in tail position. The x64 backend evaluates new arguments before reusing the original frame, keeps the frame for references to local arrays, and preserves the caller across specialization changes. Tests exercise argument swaps, effect order, forwarded borrows, 300,001 recursive steps and the original long inputs. Tail recursion also turned an infinite loop from a stack failure into a timeout. Both cause an inconclusive verification result. A lone carriage return in a comment previously changed a result from 2 to 3. All readers now agree that only LF ends the comment.

## Recommendation after seven experiments

Keep explicit panic promises, local arithmetic proofs, bounded records, scoped read-only views, capability passing and finite behavioral checks together for the next trial. They caught complementary errors in real programs. The [percent decoder](evals/README.md#percent-decoding) needed a stronger helper precondition before the checker accepted it. A separate executable specification then found an actual logic error that the type system allowed. Its repaired implementation agrees on every input to the two-digit decoder.

Keep generics limited to representation-independent operations for now. Defer general resumable effect handlers, arbitrary logical predicates and a production self-hosting switch. The current evidence shows a use for typed authority and small, predictable checks. It leaves open how well larger programs can express resource ownership, handle fallible I/O and avoid accidental shared errors in specifications. A useful next test would be a mutable token buffer shared by the scanner and parser with a checked borrowing boundary.

## Follow-up — from a checked helper to a checked filter

The two-digit decoder already agreed with its specification for all 65,536 inputs. The surrounding filter still lacked a panic guarantee, and a change in how it advanced its cursor could duplicate output without changing the decoder.

**Decision.** Keep two small additions. A guard on the remaining length proves constant-offset reads and advances. A [bounded stream comparison](README.md#compare-complete-filters) tests what the user of a command actually observes. The full filter now declares `no_panic` and `ensures result <= 2`. The interval admits status 1. The executable specification distinguishes exactly when to produce 0 or 2 and which bytes to write.

The [behavioral trial](evals/README.md#whole-filter-verification) caught all four deliberate changes to output order, error handling and cursor advancement. A [separate stress test](evals/README.md#cursor-proof-stress-test) replayed accepted cursor proofs on small slices. An independent reviewer also found two safe cases the checker rejected. Equality guards now work in either direction for subtraction, and two length reads of the same view compare equal even in unreachable arms.

A local `python3 bench.py` run measured 87.08 ± 2.62 ms for checking 1,000 scalar functions and 150.72 ± 5.58 ms for direct native builds. Those functions exercise the existing scalar path. The small differences from earlier runs are within normal variation. The stream sweeps are separate commands and add no enumeration to ordinary builds.

**Next question.** Can the scanner and parser share a mutable token buffer while preserving these guarantees? Try one owner with a scoped writer, then read-only views. Measure allocations and compile time against the current scanner. Insist on a test that rejects a live view across buffer growth and an executable comparison of emitted tokens on malformed input.

## One owner and scoped mutation

The new [compiler outline tool](native/README.md) uses one owner for each of its three buffers. The scanner grows the token buffer. Once scanning returns, the parser borrows the tokens and writes a separate delimiter table and declaration index. None of the functions needs an explicit lifetime or a panic effect. The parser accepts 60,000 nested delimiter pairs and can outline its own source. It still skips function bodies.

**Decision.** Keep scoped `inout` and explicit read-only views for the next compiler trial. Checking all arguments together rejects a saved view across a possible reallocation, even if the compiler changes argument evaluation order. It also rejects passing the length alongside the writer. Introducing a local for the length works. Appending preserves a minimum length, so an immediate read of the first element is safe. Old upper bounds may be stale. Adding operations that shrink storage would require revisiting this rule.

The [allocator and scanner trials](evals/README.md#buffers-and-tokenization) checked record layout, drops, lexical behavior and injected allocation failures. The earlier C bootstrap still produces the same stage 3 binary. The new tool deliberately retains the full token stream for reuse by later passes. Run `python3 bench.py --buffers` to compare it with counting tokens without retaining them. Measurements below use the same machine and input for each row, with eleven fresh processes after warmup, in ms ± MAD.

| Scan mode | Outline source, 3,329 tokens | 10,000 generated functions, 360,000 tokens |
| --- | ---: | ---: |
| Count tokens | 2.50 ± 0.46 | 32.51 ± 2.24 |
| Store all tokens | 4.62 ± 2.32 | 50.84 ± 5.38 |
| Store, pair delimiters and print outline | 3.74 ± 0.83 | 84.77 ± 21.31 |

The full frontend checked the 13,705-byte tool in 10.18 ± 2.04 ms and built it through native linking in 93.26 ± 14.72 ms. The separate 1,000-function scalar run measured 149.19 ± 41.59 ms to check and 169.01 ± 6.19 ms to build. The short runs and the scalar check were noisy. These measurements show an appreciable cost for retaining 360,000 tokens. They neither isolate an ownership-checking overhead nor establish a release-quality Lattice time.

**Next question.** Can the scanner report distinct failures and byte offsets through the type system, with callers required to account for each possibility? The current parser encodes failures as integers.

## Make ordinary errors values

The [compiler](native/README.md) no longer subtracts one from lexical error codes to recover byte positions. Lexing distinguishes an invalid byte, an invalid escape and an unterminated string. The subsequent two passes use typed errors with token positions. The representation of an open delimiter link inside the stack still uses zero as the empty link. That detail stays inside the algorithm.

**Decision.** Keep closed enums, exhaustive expression matches and refined payloads. These compose with scoped mutation and `no_panic`. Resist adding special error propagation syntax until more examples show which conversions deserve a shortcut. Nested handling in [divide.ruex](samples/divide.ruex) is verbose, but it makes the rule about trailing input clear. For instance `1/0x` reports bad syntax before attempting division. The [independent comparison](evals/README.md#typed-failure-trial) observed 18,907 ordinary failures on 20,118 cases, all returned with the expected bytes and exit code. Safety alone could not distinguish these cases.

The tag costs a word and every value reserves room for its largest payload. In the scanner that makes a temporary `Lexeme` four words while the retained `Token` is still three. The x64 backend now reuses the caller's result area across self-tail calls returning aggregates. A stress test exposed a shared generic body that called itself with a different nominal type of the same layout. Matching the emitted symbol fixed the stack growth. The regression covers 1,000,001 calls. A separate host failure on borrowed arrays of enums required lowering those arrays through the seed language's growable storage.

The 15,322-byte outline tool checked in 13.72 ± 1.81 ms and built through x64 linking in 94.49 ± 7.05 ms. Counting, retaining and outlining 360,000 tokens took 40.57 ± 4.99, 53.44 ± 9.15 and 88.77 ± 21.02 ms respectively. The scalar 1,000-function check and build took 101.45 ± 10.07 and 155.50 ± 10.31 ms. These are medians ± MAD of 11 fresh processes after warmup. Changes to both the program and emitted code, plus run-to-run variance, make a per-match cost hard to isolate. This remains a much smaller workload than release-quality Lattice.

**Next question.** How much can a reviewer learn from a machine-checkable behavioral claim attached to a program? Require explicit input coverage, reproducible counterexamples and a way to distinguish a failed run from a passing comparison.

## Review the claim and its domain

[Source-level specs](README.md#executable-specifications-in-source) now name a target, carry an independently scoped reference and generate an explicit finite comparison. The [clock](samples/seconds.ruex) checks all valid seconds since midnight. Two agents separately wrote the [line-ending filter and state machine](samples/lines.ruex). A run records the exact source and specification commitments, coverage, result hashes, first counterexample and verification limits. The compiler and the independent parser must agree on the source boundaries.

**Decision.** Keep static compatibility checks in ordinary compilation. Make execution a separate command and let a reviewer pin the reference and domain. All [six mutants](evals/README.md#independent-line-ending-trial) disagreed with their counterpart on the intended domain. A reduced alphabet hid the duplicate-LF bug on all 3,906 remaining inputs. The pinned comparison refused that run. A reviewer still needs to decide whether the reference and the original domain capture the intended behavior.

`python3 bench.py --specs` compared the same production code without and with the appended spec. Rows show ms ± MAD of eleven fresh runs after warmup. The runner also compared generated assembly byte for byte. Both pairs matched.

| Program | Check alone | Check with spec | Build alone | Build with spec |
| --- | ---: | ---: | ---: | ---: |
| Clock | 0.62 ± 0.06 | 0.95 ± 0.16 | 33.99 ± 6.10 | 28.50 ± 2.62 |
| Line filter | 1.23 ± 0.11 | 2.33 ± 0.24 | 62.36 ± 2.21 | 71.12 ± 5.82 |

A single explicit verification took 1.66 s for 86,400 clock inputs and 2.09 s for 9,331 filter inputs. The ordinary scalar workload took 85.32 ± 2.29 ms to check 1,000 functions and 140.12 ± 4.37 ms through x64 linking. The small build differences include linker noise. These experiments support separating verification from the edit and build path. They leave the release-quality 250 ms Lattice goal open.

## A native compiler that checks and rebuilds itself

The full [native compiler](native/README.md) is now 191,385 bytes of experimental Rue in 352 functions. Its own parser, type and access checking, contract verification, specialization and x86-64 printer run in the self-built executable. It can compile programs with structs, enums, generic calls, arrays, scoped buffers, streams and embedded specifications. It verifies its own declared promises. Only 31 of its functions currently declare `no_panic`. Compiler bugs in the rest can still trap.

Run `python3 rebuild.py --frontend /tmp/ruex --out /tmp/rue-native`. The initial seed emitted 1,384,175 bytes of assembly. Each subsequent compiler emitted 765,914 bytes for the same source. Stages 2 and 3 produced byte-identical binaries. Another build starting at stage 3 reproduced that binary. The compiler also produced the same assembly with an empty PATH. Modifying the diagnostic for a possible zero divisor in the source changed the next generation's response to a division test.

| Artifact | SHA-256 on the measurement host |
| --- | --- |
| Combined experimental source | `d8d06d1a31ca4222895c2651493da9fb88a0bf9afe00fa108af2e49bc5186684` |
| Assembly produced by stages 1, 2 and 3 | `dcb3e8161bd7c8d9115d3a060af8be25d4c9f3200d37d5fb0c846a0edd3541ad` |
| Stage 2 and stage 3 binaries | `5621f021a96cce5e785c94979a606daf84e02e0a7fddc400ec862e4b7120cf53` |

The [conformance run](evals/README.md#native-compiler-conformance) found agreement with the seed on 809 programs. It also exercises the independent interpreter and engine-specific stress tests. A separate probe during development found that the new checker rejected `x + x` after `x <= MAX - x`. Equal operands were routed through a special rule for subtraction and division which missed the addition guard. This now has a regression test. The scanner, parser and compilers can still share mistakes, especially in the interpretation of the language rules.

### Build timing and the C decision

Run `python3 bench.py --frontend /tmp/ruex --native` and `python3 bench.py --frontend /tmp/rue-native/stage3`. Measurements are ms ± MAD over eleven fresh processes after warmup. Both runs below used the same final source on x86-64 Linux. They include process startup. The assembly row includes reading the compiler and emitting text through pipes. The cached link row includes translation, assembly and linking against an already built argument adapter. The following row also compiles that C adapter from scratch. No behavioral sweeps are part of a build.

| Operation | Run 1 | Run 2 |
| --- | ---: | ---: |
| Seed checks the full compiler | 149.32 ± 20.78 | 140.22 ± 19.88 |
| Seed through assembly | 157.27 ± 10.76 | 190.39 ± 5.17 |
| Stage 3 checks the full compiler | 36.97 ± 8.57 | 41.84 ± 4.74 |
| Stage 3 through assembly | 56.06 ± 3.96 | 73.87 ± 21.74 |
| Stage 3 through linking with cached adapter | 214.38 ± 16.25 | 228.80 ± 35.08 |
| Stage 3 including adapter rebuild | 312.55 ± 55.15 | 326.99 ± 30.06 |
| Smaller compiler through generated C and cc | 323.79 ± 29.87 | 290.54 ± 36.50 |
| Same smaller source through native with cached stream adapter | 94.15 ± 7.57 | 82.65 ± 16.78 |
| Same smaller source through native with stream adapter rebuild | 136.53 ± 26.12 | 103.49 ± 12.10 |
| Stage 3 checks 1,000 scalar functions | 21.71 ± 7.32 | 23.05 ± 5.45 |
| Stage 3 builds 1,000 scalar functions with main | 95.03 ± 19.22 | 125.68 ± 15.66 |

An earlier 177,333-byte version before the diagnostic text landed measured 99.29 ± 2.74 ms for the cached build. Host variability was large enough that the difference cannot be attributed to diagnostics alone. The smaller program is the unchanged 19,363-byte C-emitting bootstrap compiler. Both routes build a compiler that reproduces its generated C. The C route compiles with `-O1`, and the direct backend emits simple stack code. The quality of generated programs remains an open comparison.

**Decision.** Use direct assembly for the experimental self-build. Keep the earlier C generator as a cross-check for the subset it understands. Its toolchain cost is materially higher on the same source and it cannot compile the richer language. The adapter, test harnesses and system toolchain remain trusted. These runs establish neither production readiness nor the 250 ms release-quality Lattice target. They measure a different, much smaller input and an unoptimized backend.

**Next experiment.** Profile the cost of assembly and linking separately from language checking. Compare direct object emission on the same compiler and a larger application. Add a frozen third-party corpus of valid and invalid programs, and broaden the compiler's own panic guarantees before trusting it on unattended builds.

## Direct ELF and a larger application

**Decision.** Use direct ELF objects for the experimental Linux x86-64 self-build. Keep assembly as a readable second code generator and retain checks in generated programs. Both compile the same checked program and use the same calling convention. A shared error in parsing, verification or layout can still affect both.

The [object path](native/README.md#direct-objects) builds the 255,193-byte compiler in 462 functions. Stages 1, 2 and 3 each emitted the same 194,288-byte object. Its assembly counterpart was 935,904 bytes. Stages 2 and 3 linked to identical executables. Starting again with the ELF-capable stage 3 also reproduced that executable.

| Artifact | SHA-256 on the measurement host |
| --- | --- |
| Combined source | `507dd396847609cf31dfc1641ccfa94aaff9067f1c32919e9714a17c7228ac08` |
| ELF object | `ead2474f691bb2b5327ceb6829857abd5c7772e952ce5a54c83d770db70c173a` |
| Stage 3 executable | `916b31a0fcbc2ead742c7605b1e73bf81570cda4837afaf6c7b6e6afdf032303` |

### Build cost

Run `python3 bench.py --frontend /tmp/ruex --object` after bootstrapping the current seed. Each column is a separate run on the same host. Times are medians in ms ± median absolute deviation over 11 fresh processes after a warmup. The full builds alternate order and use the same stage 3 compiler, input file and cached C adapter. The harness checks the executable bytes outside the timer. It reads the toolchain's stdout via a pipe so Python timeout polling has less influence on link timings. Use the comparisons within this table for this version.

| Operation | Run 1 | Run 2 |
| --- | ---: | ---: |
| Check only | 43.85 ± 4.15 | 35.24 ± 0.85 |
| Through assembly emission | 70.62 ± 13.26 | 47.77 ± 3.29 |
| Through object emission | 65.27 ± 9.13 | 55.39 ± 6.91 |
| Assemble and link existing assembly | 79.83 ± 6.86 | 74.84 ± 3.89 |
| Link existing object | 26.77 ± 3.53 | 23.91 ± 1.25 |
| Full build via assembly | 127.13 ± 6.27 | 138.20 ± 11.68 |
| Full build via object | 77.01 ± 2.47 | 92.60 ± 8.39 |
| Object path, including rebuilding the adapter | 145.13 ± 8.81 | 151.10 ± 14.55 |

The measured reduction in self-build time was 33–39% with a cached adapter. Object emission itself sometimes cost more than printing assembly. Skipping the assembler gave the consistent saving. Rebuilding the C adapter and linking still cost enough to matter. These runs exclude executable specification sweeps. The release-quality Lattice target remains untested.

### What changed in the language

Using Rue to implement the verifier exposed two recurring proof obligations. [The rules](native/PANIC.md) now track a captured length as a lower bound on the same collection and recognize an unsigned multiplication guarded by the quotient limit. That let us replace a split-word multiplication workaround with three lines. The compiler checks 198 `no_panic` functions including the verifier, name index, instruction encoding helpers and ELF serialization. Parsing and type resolution still need work. The [conformance suite](evals/README.md#direct-object-checks) also tests incorrect guards, malformed instructions and missing fixups.

### Application check

[CSV to JSON Lines](applications/README.md) is a 17,892-byte program with 21 checked production functions. Both native paths matched all 70,726 embedded cases and the 2,603 CLI comparisons. The small whole-filter domain leaves many interactions to the differential tests. The filter validates a table before producing JSON, gives byte offsets for errors and rejects output above 64 MiB.

Run `python3 applications/benchmark.py --frontend /tmp/rue-native/stage3` with the ELF-capable compiler. The build includes linking a cached stream adapter. Each execution processes 10,000 quoted records in 220,009 input bytes and compares 370,000 output bytes with a known result. Timings include process launch and pipes with the same median and deviation convention as above.

| Operation | Run 1 | Run 2 |
| --- | ---: | ---: |
| Build with assembly | 47.87 ± 9.52 | 33.89 ± 1.51 |
| Build with ELF | 34.68 ± 2.42 | 34.61 ± 2.44 |
| Run assembly build | 26.83 ± 6.68 | 21.53 ± 0.36 |
| Run ELF build | 22.17 ± 2.60 | 23.36 ± 1.21 |

There is no consistent speed advantage on the smaller application. The system link cost is a large fraction of either build. Next, test whether a reviewed external corpus and independent, adversarial changes to the whole-filter specification expose disagreements the current checks miss.

## Executable scalar laws

**Can we distinguish safety from intent, and check the correspondence mechanically?** The [Lean project](formal/README.md) gives an independent meaning to checked scalar expressions. The native compiler exports its checked tree. The independent parser reconstructs the same tree, and the Lean kernel checks that the proved expression encodes to those exact bytes. Proof replay runs on demand outside of compilation.

* The [clock proof](formal/examples/Clock.lean) covers the implementation and the isolated Rue reference on every second of the day. Running all 86,400 inputs agreed across checked Lean evaluation, the Lean stack machine, Python, seed assembly, native assembly and native ELF. Unchecked word evaluation matched every successful result.
* A one-second error in the implementation passed the interval proof. The exact law returned input `0`, expected `60`, actual `59`. Making the same mistake in the reference alone also failed. Commuting the addition passed exhaustive execution but the old proof no longer applied. The driver returned `inconclusive`. Changing a byte in the certificate's export or attaching the clock law to the wrong expression failed kernel replay.
* [Distance](samples/distance.ruex) and [saturating multiplication](samples/saturate.ruex) need relational facts beyond the interval analysis. Direct proofs cover all 2¹²⁸ input pairs per function. The concrete runs covered 512 pairs each. The [audit](formal/audit.py) also generated 30 programs over all 36 pairs in `0..5` for 1,080 cases including 81 traps. The checker certified 12 of the programs. The runtime distinguishes overflow from a zero divisor. Lean and Python also distinguish division from remainder by zero.
* Kernel reduction of one long JSON string consumed over 6 GiB in a stress case with 60 additions of zero. Comparing a byte builder with short UTF-8 chunks brought replay of the same expression down to about a second on the test machine. This case is in the audit.
* The native build reached a fixed point at 469 functions. The [conformance run](evals/README.md#native-compiler-conformance) passed 208 tests with 430 accepted and 411 rejected inputs. These are separate checks on implementation behavior.

**Decision.** Keep the mathematical law and the input domain independently reviewable. Pin them when evaluating an agent's implementation. The [check erasure theorem](formal/RueGold/Fast.lean) establishes that arithmetic guards can be omitted in a UInt64 model on proved inputs. Keep native guards until the compiler's lowering and calling assumptions have a comparable justification.

## Proof-carrying word code

**Can we omit guards in a real compiler output and check the result without trusting that compiler?** The [opt-in producer and consumer](formal/CARRY.md) use the same independently reviewed mathematical law. The consumer has no dependency on a Rue compiler. It requires the original source, an explicit function and claim, the proposed package, and its own copy of the checker and Lean project.

The self-hosted compiler produced a [60-byte clock](formal/examples/clock-plan/code.hex). The kernel checked its exact decoding and result for every admissible input. The optimized body omits underflow and overflow checks at byte offsets 37 and 57. The native entry still rejects out-of-domain input. Changing the literal at byte 49 from 60 to 59 left 60 correct readings and 86,340 wrong ones. Lean rejected the changed bytes. See [the guided review](REVIEW.md) to reproduce this.

* The compiler reached a byte-identical fixed point with 473 functions, 199 checked for `no_panic`. The ordinary suite passed 211 tests. The 430 accepted and 411 rejected conformance inputs agreed. Ordinary compiler paths still emit checked arithmetic.
* The Lean audit replayed the library and checked 30 axiom dependency lists. The five packages exercised 87,952 valid native inputs across clock, distance, saturated multiplication, division and a scoped remainder. The clock covered all 86,400 inputs. The two full-word pair laws were tested on 512 pairs each. Their mathematical proofs cover all 2¹²⁸ pairs.
* Substituting any of the six clock package files was detected. Additional tests rejected missing and trailing bytes, the wrong arithmetic opcode, stale pins, an attempted weaker claim and a possible division by zero. Seven renderer tests covered structure, argument aliasing, invalid inputs and unsigned comparisons.
* An independent review exposed two boundary problems. Writing an object inside its own package would invalidate the file inventory. The consumer now rejects that path. The independent parser accepted some reserved identifiers, unexpected whitespace and mismatched scalar and stream specifications. The verifier now rejects those cases. Checking a selected expression still leaves full source acceptance to the language compiler.

**Decision.** Keep the proof tied to the actual bytes. Never treat a successful test run or the compiler's own assertion as permission to omit a guard. The next gap is the mapping from decoded instructions to the native body and its argument checks.

## Verified calls and replacement

**Can a changed implementation keep its callers’ proofs?** The [linked checker](formal/link/README.md) composes per-function proofs in dependency order. A local safety proof relies on callee signatures. A local behavioral proof also relies on the callees' mathematical meanings. The [calendar](applications/calendar/README.md) has six functions, six static calls and 921 bytes of word code. Its proof covers every triple of unsigned words. The [percentage program](samples/ratio.ruex) exercises nested calls and a path-dependent division precondition.

* Changing the last test of `leap` and swapping its branches gave different bytes. Lean accepted the new local step and law, and the replacement theorem reused the other five functions' proof terms. This is logical reuse. The current driver still replays the complete proof.
* Inserting a special case to skip leap day in year 4000 passed the general safety proof and all 2,021 sampled comparisons. The calendar theorem failed. A separate theorem proved that the faulty word code returned 0 for 4000-02-29 while the calendar specification returned 1,460,664. That witness distinguishes a bug from an incomplete proof tactic.
* [The audit](formal/link/audit_link.py) replayed the library and checked axiom dependencies of 40 declarations. It rejected a stricter yet locally valid helper precondition, cyclic and unresolved calls, wrong arities, and a swap of two binary call targets that retained all six units. A four-function example with a nullary call and nested arguments passed on all eight inputs.
* The self-hosted compiler reached a byte-identical fixed point at 479 functions, 199 checked for `no_panic`. The 214 tests passed, with agreement on 430 accepted and 411 rejected conformance inputs. All 14 word renderer tests passed. The original scalar proof audit also passed.
* Four native paths agreed with Python on 3,720,790 inputs. The calendar [sweep](applications/calendar/sweep.py) covered 3,652,059 valid dates and 68,731 invalid triples. All five little-endian output streams had SHA-256 `a20c0224b11dda5aaa038ea902bfd0251c4c08000fa50d81b18ae3d29db3f17a`.

**Decision.** Keep safety and exact behavior as separate reviewable claims. Require both for a behavioral replacement. The next questions are how to check the final native calling convention mechanically and how to cache reusable proofs safely when identifiers or dependencies change.

## Scalars, loops and a real file format

Can an executable specification keep up as the language grows? The [typed Lean project](formal/flow/README.md) makes the type and execution rules for new features independently runnable. The [language reference](LANGUAGE.md#local-state-and-bounded-iteration) describes the accepted surface syntax.

* **One state change with a local explanation.** An unsigned local may carry an invariant. Every assignment must preserve it. Range endpoints are read once. Inside a range over a slice the compiler knows why that slice is safe to read. It forgets mutable path facts at loop boundaries. This rejects some harmless fixed-count increments. It also prevents the first iteration's divisor or index check from justifying all subsequent iterations.
* **One change that stays safe and gets the answer wrong.** In the [image converter](applications/ppm/gray.ruex), replace 500 with 499 in `luma`. Every operation still fits. Blue 250 now rounds to 28 instead of 29. The [pixel theorem](applications/ppm/Luma.lean) covers all 2⁴⁸ inputs to the original. The altered function fails the exact-body check, and a separate lemma establishes a concrete wrong answer.
* **One complete loop proof.** [Zero.any_length](formal/flow/RueFlow/Zero.lean) proves the result of a scan with assignment and short circuiting for every representable byte-slice length, with a sufficient step budget. The audit also exercises the fixed-budget corollary on short examples and at the limit of 19,999 bytes.

### Evidence from the implementation run

| Check | Result |
| --- | --- |
| Bootstrap from the original seed and from a native ELF compiler | Both reached the same binary. The combined source has 537 functions, including 216 checked for `no_panic`. |
| [Conformance](evals/conformance.py) and word-code regression tests | 228 tests passed. Both frontends agreed on the common corpus of 430 accepts and 411 rejections. Another 14 word-code backend tests passed. |
| [Typed audit](formal/flow/audit_flow.py) | 31 theorem dependency checks, 3,283 scans, 10 negative cases, 17 runtime cases, two altered functions and all 65,536 byte pairs. |
| Image conversion | 114 files through the formal model and Python. Both native backends matched the [independent reference](applications/ppm/sweep.py) on 12,370 framed cases, seven CLI cases and all 16,777,216 8-bit colors. |
| Cost on one shared x86-64 Linux machine | Median 3.2 ms to check and 3.4 ms to emit an object for the converter. For each command, discard one warmup and time 31 fresh `stage3 check` or `stage3 obj` processes with stdout discarded. Includes process startup. Excludes linking, rebuilding the compiler and optional proof replay. |

These measurements characterize this workload. No large-project compile-time claim follows from a single-file converter. At this stage narrow values still took a word in collections. The [linked word-code proofs](formal/link/README.md) still cover the original pure `u64` fragment. The next experiment takes one range loop through a checked bytecode plan.


## Nested values, packed collections and one checked loop

Can a program carry a nested event across functions, through a growing buffer and out through a borrowed slice? [The MIDI decoder](applications/midi/README.md) does this with a 26-byte frame. Calling code uses nine logical words. Fixed slot positions permit copying without branching on the tag. [The tradeoff](formal/data/README.md#follow-the-bytes) is wasted space when the largest fields occur at different positions in different variants.

| Check | Observed result |
| --- | --- |
| Bootstrap | The original seed and a native compiler reached the same binary. 227 of 580 functions carry `no_panic`. |
| [Regression suite](test_data.py) | 239 tests and 14 word-code tests passed. The common seed corpus still has 430 accepts and 411 rejections. Its hash changed because legal nested members were replaced in the rejection tests by invalid forward references or bounds. |
| [Data audit](formal/data/audit_data.py) | 29 theorem dependency checks, 12 malformed terms, 500 generated values, all 256 packet inputs and 108 binary files. Both backends matched all 840 bytes from three packet allocations and 208 from the note example. |
| [Generated copy programs](formal/data/shapes.py) | 96 programs with 52 distinct strides from 4 to 122 bytes. All 1,640 numbers matched the initial literals and expected results through the model, the Python interpreter and both native paths. Replacing the typed identity with a generic one preserved the native results. |
| [MIDI sweep](applications/midi/sweep.py) | 11,187 framed inputs plus four CLI cases per backend. The altered decoder passed safety checking and still got the release of middle C wrong. |
| [Bytecode proof](formal/data/RueData/Scan.lean) | Changing byte 9 from 0 to 10 makes the loop skip the second byte in `[1,0]`. The kernel checks both the rejection and the resulting wrong answer. |
| Local compile time | On one shared Linux x86-64 machine, median 3.1 ms to check the MIDI program and 3.6 ms to emit an object. One warmup followed by 31 fresh `stage3` processes per command, stdout discarded. Includes startup and excludes linking, rebuilding and Lean. |

The open question was how much of a value must cross a call. The next experiment compares copying and borrowing and checks what happens when storage changes.

## Borrow a single value

[The design](formal/data/LOANS.md) lets the caller lend `borrow frames[i]` while keeping the buffer. Readers can pass a field onward. All arguments share the same reservation window, including the code that computes the indexes. A saved value is a copy. A loan expires when the call returns.

* [The snapshot theorem](formal/data/RueData/Observe.lean) covers every pair of 16-bit readings. Moving a read past replacement preserves safety and breaks the specification. [Separate address laws](formal/data/RueData/Handle.lean) cover packed and word layouts.
* The [data audit](formal/data/audit_data.py) checked 51 theorem dependencies and rejected 29 invalid loan programs alongside 12 earlier malformed terms. Guard pages checked all byte values on both native backends. The compiler reached the same executable from both seeds, with 228 of 596 functions checked for `no_panic`. All 251 compiler tests and 14 word-code tests passed.
* The [MIDI analysis](applications/midi/README.md#count-overlapping-notes-with-scoped-borrows) added 30 model cases and 2,081 cases per backend. Dropping the channel from the counter index passed the bounds check and changed the answer. The proof requires equality of both channel and key for the counters to coincide.
* The [cost experiment](evals/loan_cost.md) used a 51-byte record. A function reading two fields needed six bytes of loads and eight bytes of arguments with a loan, compared with 51 and 128 by value. Direct access in the caller was fastest. A single `u8` needed one byte of loads and one argument word either way.

**Next question.** Can passing the first few arguments in registers cut the cost of small helper calls without slowing the compiler down? Compare the same three variants, include a mixed call that spills onto the stack, and check self-compilation and tail calls before changing the default.

## Which transfers should be visible?

We deferred register arguments and isolated [a language trial](design/README.md). Its Python frontend targets a structured instruction plan and C. The earlier self-hosted executable is unchanged. The same plan can be checked and run in Lean. No new backend optimization was needed.

* [Four independent submissions](design/trials/README.md) passed 3,842 program/input comparisons. Both dialects were usable. Retain `move` for review of representation changes. Reconsider the spelling after more trials.
* [An owning packet](design/examples/echo.ruex) round-trips all 64-bit inputs in Lean. Removing one cleanup changes none of the answers and leaks the buffer every time. The kernel checks both programs and the validator's rejection of the leak.
* [A calendar and its client](design/examples/booking/README.md) use a range, an ordered interval, two capabilities and an opaque owning type. The interval invariant discharges a subtraction obligation. A different pricing provider changes the bill without a source edit. Each provider matched a separate oracle on 292 files including every possible byte pair grouped by starting slot.
* The first draft of the [sensor reference](design/examples/sensor.spec) forgot to print the discarded count. The empty stream exposed this. The [booking reference](design/examples/booking/graduated.spec) later exposed a charge of 60 instead of 36 on the 103rd input. Both failures remain regression cases.
* [Agent review](design/test_design.py) caught stale cache entries after a change in a transitive dependency. A new range could admit an illegal value. A new buffer field could lose a cleanup. Imported interface fingerprints now propagate through intermediate modules.
* In one run the three-module booking example took 2.93 ms with a new workspace and 1.81 ms reusing checked bodies. These are medians of 31 in-process CPU measurements using the Python prototype. They include parsing and plan construction and exclude disk access, Lean, C emission and linking. [Reproduce the measurement](design/audit.py) before drawing performance conclusions.

## Can an owning container hold other owners?

The [track experiment](design/COLLECTIONS.md) supports both borrowing and consuming loops. Keep both for now. Indexing lends access to an owning value. Explicit removal takes it. A final conditional can clean up per arm, so a filter can keep some elements without writing an explicit discard branch.

* [Two independent agents](design/trials/playlist/task.txt) solved the same task on their first submissions. All 596 inputs per program matched an independent result and cleanup prediction. The traces distinguish keeping all tracks until the end from releasing tracks during playback.
* [Lean](design/formal/Traversal.lean) checks heap equivalence for arbitrary nested values and arbitrary traversal prefixes. It also checks survival of returned and filtered elements. The [two-track program](design/formal/Handoff.lean) has a stronger proof at the instruction level. Changing one index preserves ownership and changes the selected payload.
* A [format 1 MIDI program](design/examples/tracks/README.md) replaced an earlier take, retained two winning tracks and released the rest. A one-character tie-break change still returns two and chooses the wrong second track. An independent decoder and ranking oracle caught it.
* A reviewer changed a raw plan to assign to a loop index. Lean executed three iterations, C only one. Index bindings are now read-only in the plan checker. The source already had this constraint.

**Open question.** Can a closed enum own the success or error payload? The MIDI decoder currently fabricates a track numbered zero on failure. Try replacing that convention with an exhaustive match. Check what happens to partial results on every exit before considering special propagation syntax.
