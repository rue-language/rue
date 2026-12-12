# Experiment log

Work lives on `experiment/panic-contracts`. Each decision below applies only to the experiment. Revisit a decision when a workload breaks its assumptions.

| Question | Evidence and current decision | Next falsification test |
| --- | --- | --- |
| 1. Can panic and refinement checks stay small? | Keep checked u64 intervals, explicit `no_panic` and local ordering facts. Generated control flow and native traps agree with the concrete interpreter. | Measure false rejections on indexing and loops. Keep runtime checks while validating the proof rules. |
| 2. How much data modeling and generic machinery earns its cost? | Keep nominal records with checked field bounds. Both backends share the resolved types and layouts. The [canvas](samples/records.ruex) trial proves an index bound without restating coordinate requirements. | One opaque type parameter works for both records and numbers. Recheck the origin rule and code sharing if adding type-dependent operations or destructors. |
| 3. Can scoped access express real iteration? | Keep read-only borrowed slices and ordered counting. The [outdegree port](samples/outdegree.ruex) proves a length-relative result bound and passes an independent histogram trial. | Test dynamic input and a compiler workload before deciding how to support mutation or a more general iteration protocol. |
| 4. Can agents check behavior separately from interfaces? | Keep a separate finite `verify` command. It catches all three [billing mutants](evals/README.md) that pass `diff`. | Try a specification written by an agent that sees only the brief. Measure missed bugs, refusals and time. |
| 5. Which effects deserve type-level visibility? | Keep arithmetic panic separate from a borrowed Console and a checked `!` for writes. The [report sample](samples/report.ruex) and negative trials exercise propagation and accidental writes. | Measure signature and call-site noise with a second authority before generalizing the effect syntax. |
| 6. Can an independent backend keep up? | Keep direct x64 alongside host Rue and a separate interpreter for comparison. All three agree on the tested scalar and multiword values, including calls with 16-field records. | Compare on richer data, larger call graphs and the compiler itself. Check runtime speed as well as build latency. |
| 7. Can the experiment build its compiler? | Open. Rust builds the Rue frontend today. Direct x64 builds programs without invoking Rust after that initial step. | Write a compiler workload entirely in the target language. Require two consecutive rebuilds to agree and run independent conformance tests on both outputs. |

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
