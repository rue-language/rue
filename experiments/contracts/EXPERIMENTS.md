# Experiment log

Work lives on `experiment/panic-contracts`. Each decision below applies only to the experiment. Revisit a decision when a workload breaks its assumptions.

| Question | Evidence and current decision | Next falsification test |
| --- | --- | --- |
| 1. Can panic and refinement checks stay small? | Keep checked u64 intervals, explicit `no_panic` and local ordering facts. Generated control flow and native traps agree with the concrete interpreter. | Measure false rejections on indexing and loops. Keep runtime checks while validating the proof rules. |
| 2. How much data modeling and generic machinery earns its cost? | Open. An independent review recommended one typed representation shared by both lowerings. | Use nominal records with a validated constructor, then specialize a parametric helper on two distinct types. Track code growth. |
| 3. Can scoped access express real iteration? | Open. Immutable lexical bindings work. | Traverse Lattice-style adjacency offsets with a borrowed slice, reject invalid access, and compare outdegrees with an edge counter. |
| 4. Can agents check behavior separately from interfaces? | Keep a separate finite `verify` command. It catches all three [billing mutants](evals/README.md) that pass `diff`. | Try a specification written by an agent that sees only the brief. Measure missed bugs, refusals and time. |
| 5. Which effects deserve type-level visibility? | Keep arithmetic panic separate from a borrowed Console and a checked `!` for writes. The [report sample](samples/report.ruex) and negative trials exercise propagation and accidental writes. | Measure signature and call-site noise with a second authority before generalizing the effect syntax. |
| 6. Can an independent backend keep up? | Keep direct x64 alongside host Rue and a separate interpreter for comparison. All three agree on the tested scalar fragment. | Compare on richer data, larger call graphs and the compiler itself. Check runtime speed as well as build latency. |
| 7. Can the experiment build its compiler? | Open. Rust builds the Rue frontend today. Direct x64 builds programs without invoking Rust after that initial step. | Write a compiler workload entirely in the target language. Require two consecutive rebuilds to agree and run independent conformance tests on both outputs. |

## Findings from agent trials

The checker review singled out branch coverage and loss of correlation. A separate interpreter now executes generated tests over small domains, including 1,014 calls to six generated functions, plus unsigned boundary cases and arithmetic traps. Guard mutations are rejected. The checker handles `x - x` exactly and still conservatively rejects `x - (x / 2)`.

A separate billing trial found that introducing a local subtotal could break a proof. Replaying only immutable arithmetic intervals in binding order after a branch now preserves that bound. The trial also needed a way to run a named function over a public domain. The current runner uses a dedicated export, eliminating the earlier dependency on private generated names. It checks both inputs from snapshots, limits enumeration, validates result ranges and reports the first mismatch. A separate interpreter and Python Decimal model reduce dependence on shared compiler assumptions.

An adversarial review highlighted correlated backend bugs. A test now deliberately changes emitted assembly so both the specification and implementation give the same wrong result for one input. Native-only comparison reports equality. The optional independent interpreter cross-check catches the disagreement on either side. Both unmodified billing programs agree with the interpreter across the entire domain.

The console trial exposed a second proof limitation. A guarded difference of overlapping intervals was safe but lost its result bound. Keeping the largest possible minuend minus the smallest possible subtrahend now proves `remaining <= 100` in the sample. The trial also checks that a capability never shifts the numeric arguments in a contract.

## Timing baseline for the scalar compiler

One local x86-64 Linux run of `python3 bench.py`. Times are milliseconds, median ± median absolute deviation of eleven fresh processes after one warmup. The checker column measures signature and body checks including source reading and parsing. The build adds a single entry function, emits assembly for all definitions and runs the system assembler and linker via `cc`. The driver verifies the resulting binary prints 42 outside the timed region.

| Ratio functions | Library bytes | Check | x64 build |
| ---: | ---: | ---: | ---: |
| 1 | 111 | 0.73 ± 0.09 | 27.74 ± 0.97 |
| 100 | 11,190 | 8.94 ± 0.57 | 38.59 ± 2.52 |
| 1,000 | 112,890 | 83.62 ± 3.86 | 134.48 ± 3.42 |

These are generated single-file functions, with no optimization pipeline, compiler bootstrap or cross-module work. The [250 ms goal](../../docs/designs/0071-release-quality-compiler-performance-contract.md) concerns a pinned release-quality Lattice build on the reference machine. The small probe can track local regressions. It cannot predict the Lattice result.
