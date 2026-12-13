# Executable semantics for typed values and loops

The [data model](../data/README.md) adds named values, matches and packed storage. It also relates the zero scanner below to an 11-byte loop with a checked jump target.

What should happen when a loop assigns to a variable used in its own range? Both endpoints are read once. A loop over `0..end` with `end` initially 3 and `end = end + 1;` as its body finishes with 6. The [evaluator](RueFlow/Eval.lean) defines this behavior, and the [audit](audit_flow.py) executes it through two independent parses and both native code generators.

## Read a program and its theorem

[The complete scanner](examples/contains_zero.ruex) uses a borrowed slice. Neither the slice nor any outside state changes.

```rue
fn contains_zero(borrow xs: [u8]) -> bool no_panic {
    let mut found: bool = false;
    for i in 0..xs.len() {
        found = found || xs[i] == u8(0);
    }
    found
}
```

At the start of iteration `i`, `found` is true exactly when the prefix ending before `i` contains a zero. Once true, the short circuit skips subsequent reads. The loop still advances the index. [Zero.lean](RueFlow/Zero.lean) proves that each step preserves this invariant and that the final result is true exactly when `0 ∈ bytes`, with no error or output.

* `RueFlow.Zero.any_length` covers every array of bytes whose length `n` fits in `u64`, with at least `10*n + 7` evaluator steps. These are visits in the model, unrelated to CPU timing.
* `RueFlow.Zero.pinned` specializes the result to `run` with its default 200,000 steps and lengths up to 19,999 bytes. [The recognizer](RueFlow/Pins.lean) checks the exact modeled function including its names, parameter, body and result. An equivalent rewrite can require a fresh proof.
* [The image converter](../../applications/ppm/README.md) uses the same model. `PPM.all_pixels` proves a separate rounding law for [its pixel function](../../applications/ppm/Luma.lean) on all 2⁴⁸ inputs. The parser and file conversion loops have differential tests.

## Run the rules

From `experiments/contracts` with Python 3.9+ and Lean 4.33.1 with Lake, run the following. The first two commands need no compiled Rue binary.

```sh
python3 formal/flow/check.py formal/flow/examples/contains_zero.ruex \
    --entry contains_zero --law contains_zero --args '[[65,0,66]]'
python3 formal/flow/check.py applications/ppm/gray.ruex \
    --entry luma --law luma --args '[0,0,250]'
python3 formal/flow/audit_flow.py
```

Expect 1 (true) and 29. Try `[[65,66]]` for false. JSON uses 0 and 1 for Boolean inputs and results. The inner array is the single slice argument. The audit replays the kernel proofs, checks theorem dependencies against the standard Lean axioms, tests all 65,536 byte pairs and tries to pass two altered functions off as the originals.

For native comparison, use a [rebuilt compiler](../../native/README.md) on x86-64 Linux. A full checkout can build it directly with the first command. Use a trusted program and compiler because these commands run native code.

```sh
python3 rebuild.py --object --out /tmp/rue-native
frontend=/tmp/rue-native/stage3
python3 ruex.py --frontend "$frontend" flow formal/flow/examples/lines8.ruex
python3 formal/flow/check.py formal/flow/examples/lines8.ruex --frontend "$frontend"
python3 formal/flow/check.py applications/ppm/gray.ruex --frontend "$frontend" \
    --hex 50360a3120310a3235350a0000fa
python3 formal/flow/audit_flow.py --frontend "$frontend" --all-rgb8
```

`flow` prints the full checked tree for the model. The next two commands run programs that count two newlines and convert one pixel respectively. The last command adds both native backends and an exhaustive 8-bit RGB pass to the audit.

## What each check establishes

1. [An independent Python parser](../../oracle.py) reads a snapshot of the source. [The bridge](check.py) translates it to Lean terms. One version retains Boolean operators and byte literals. The other expands them into branches and arrays.
2. With `--frontend` the [self-hosted compiler](../../native/flow.ruex) separately parses and checks that snapshot and exports the normalized tree. The bridge requires exact agreement on all modeled fields, including function order and dead branches. It distinguishes JSON `false` from the integer `0`.
3. [Lean](Main.lean) decodes each version, checks the entire program, then evaluates the requested entry. The bridge compares both answers to Python execution, including faults and the output written before a fault. `--law` also requires that the direct definition match the one used in the selected proof.
4. For `main` with `--frontend` the bridge runs real assembly and ELF executables. It checks exit status, stdout and stderr. For a named helper the bridge checks the compiler export without running the helper natively. The audit separately exercises helpers via full programs or the byte-pair harness.

Exit 0 means agreement on the requested input. Exit 3 indicates a concrete discrepancy. Exit 2 means inconclusive, including an unsupported program, an unmatched law or an exhausted budget. Both model runs have a 200,000-step cap and a depth bound of 512. Extra blocks in the expanded tree can exhaust the budget before the direct term does. The audit tests the direct scanner at 19,999 bytes separately.

## Where to look for each rule

| Question | Executable definition | Evidence |
| --- | --- | --- |
| What is a legal scalar? | [Core](RueFlow/Core.lean) defines the widths, checked conversions and operations. Each scalar carries a proof of its bound. | [Laws](RueFlow/Laws.lean) covers narrowing, overflow, arithmetic and byte round trips. [pairs.ruex](examples/pairs.ruex) exercises every pair of bytes. |
| Does the whole program type check? | [Typing](RueFlow/Typing.lean) checks declarations, calls, both arms, capabilities, collection access and local stores before running. | Ill-typed terms include a dead arm, a mixed-width comparison and assignment to an index. |
| What order do effects occur in? | [Eval](RueFlow/Eval.lean) defines scopes, calls, mutation, ranges, short circuits, output and faults. | [Laws](RueFlow/Laws.lean) proves store and loop properties including `loop_total`. The audit checks prefix output, skipped failures and endpoint snapshots. |
| Does the compiler reject unsafe uses? | The native [contract checker](../../native/verify.ruex) and [guard analysis](../../native/guard.ruex) track types, ranges and stable operands. | [Regressions](../../test_flow.py) include stale facts, wrong slices, lifetime errors and narrow overflows. |

**Scope.** The model covers monomorphic scalar results, scalar and borrowed scalar-slice inputs, fixed arrays, local buffers, Console, calls, interval contracts, iteration and assignments. It checks preconditions, postconditions and variable invariants at execution. It excludes records, enums, generics, `inout` parameters, relative length postconditions and embedded `spec` blocks. The surface grammar, `no_panic` analysis and static interval inference remain compiler responsibilities. The model does not prove the parser, elaboration, native translation, I/O system or resource availability. [Verified word code and linked calls](../link/README.md) still use the smaller pure `u64` language.

## Adding a feature

Start with the term, its type rule and an executable meaning in Lean. State what can fail and which effects survive. Give a small Rue example and a negative case that would distinguish a plausible wrong implementation. Extend the independent parser, checked export and both native paths. Add the cases to [the audit](audit_flow.py) and [review](../../review.py). For any universal claim, include a named theorem and an explicit connection between the program and the theorem. Keep unsupported forms out of earlier proof formats until their semantics and proof obligations are covered.
