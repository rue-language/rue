# An executable specification for scalar Rue

For the isolated language-design trial see [the ownership, refinement and capability model](../design/README.md#evidence-and-boundaries). It has a separate [Lake project](../design/formal/lakefile.toml) including the [leak counterexample](../design/formal/EchoCheck.lean).

For nested structs, enums, typed matches and packed storage, see the [data model](data/README.md). It includes a proof for a complete match, a MIDI pitch-bend law and a separate bytecode proof for a short-circuit loop.

For `bool`, narrow integers, mutable state and loops, see the [typed executable semantics](flow/README.md). That project proves two program properties in the interpreter and compares the model to native execution. The word-code proof below retains its original scope.

For a guided first run, see [how to review Rue](../REVIEW.md). The [proof-carrying compiler](CARRY.md) now proves the behavior of the exact unchecked word bytes as well as the scalar expression. You can verify a [complete example](examples/clock-plan/claim.json) without a Rue compiler.

For programs with calls, see the [linked specification](link/README.md) and the [Gregorian calendar](../applications/calendar/README.md). That project extends the scalar model with acyclic calls, a proof for installing each function and behavioral laws that compose. The remainder of this guide describes the original single-function project.

Start with [the clock](../samples/seconds.ruex). One function subtracts 86,340 near midnight and adds 60 otherwise. Its isolated Rue `spec` uses a remainder. The specification in [Laws.lean](RueGold/Laws.lean) asks a third question in mathematical naturals.

```lean
def clock : List Nat → Nat
  | [s] => (s + 60) % 86400
  | _ => 0
```

`Fits` requires exactly one input in `[0, 86399]`. The fallback case is unreachable for those inputs. The theorem requires normal return with the exact value **and** a result in range. Proving this for the Rue reference matters because its intermediate addition uses checked words. The [replay](examples/Clock.lean) proves that both exported expressions satisfy this law and agree for every valid input.

This is an independent language experiment. The Lean project has no external package dependencies. Ordinary checking, builds and self-hosting do not invoke Lean.

## Run it

Use the pinned Lean 4.33.1 with Lake. From `experiments/contracts`, the standalone project and clock proof need only Lean.

```sh
cd formal
lake build
lake env lean examples/Clock.lean
lake env leanchecker -v RueGold
cd ..
```

To check actual source, use x86-64 Linux, Python 3.9+, `cc` and the [rebuilt experimental compiler](../README.md#rebuild-the-compiler). In the commands below `/tmp/ruex` is the seed. Omit `--seed` to run with just the self-hosted compiler.

```sh
frontend=/tmp/rue-native/stage3
"$frontend" core samples/seconds.ruex advance
python3 formal/gold.py --frontend "$frontend" --seed /tmp/ruex \
    samples/seconds.ruex advance --law advance --all --proof /tmp/Clock.lean
(cd formal && lake env lean /tmp/Clock.lean)
python3 formal/gold.py --frontend "$frontend" samples/ratio.ruex divide
python3 formal/gold.py --frontend "$frontend" samples/saturate.ruex saturate --law saturate
python3 formal/audit.py --frontend "$frontend" --seed /tmp/ruex
```

`--proof` creates a new file only on success. The checked-in clock replay is a regression fixture. The audit regenerates it from the compiler and compares the complete file. Review changes to the model, domain and term before replacing the fixture.

For a direct query, the Lean executable reads a single JSON object on stdin. The compiler's output is already a valid request. Add `inputs` to evaluate vectors and `law` to compare with a model.

```sh
"$frontend" core samples/seconds.ruex advance |
    python3 -c 'import json,sys; print(json.dumps(dict(json.load(sys.stdin),inputs=[[0],[86339],[86340],[86399]],law="advance")))' |
    formal/.lake/build/bin/rue-gold
```

The results are `60, 86399, 0, 59`. The executable is useful for exploration. A proof additionally requires checking the exported term and its theorem with the Lean kernel.

## What to ask for

Without `--law` the claim is safety for **every** input satisfying the preconditions. An unmarked function can earn a safety proof. An embedded `spec` is outside this claim. The analysis tracks closed intervals and narrows either side of comparisons between a variable and a literal. It keeps both branches when it loses a correlation. In particular, `x < y` does not give it the relational fact needed for `y - x`.

With `--law` the requested claim is exact behavior on a reviewed domain. Each law packages a program, a mathematical function, a correctness proof and an input witness. The last field rules out a proof by empty domain.

| Law | Reviewed source | Mathematical answer | Inputs covered by the proof |
| --- | --- | --- | --- |
| `advance` | [Clock and embedded reference](../samples/seconds.ruex) | `(s + 60) % 86400` | All 86,400 seconds |
| `distance` | [Unsigned distance](../samples/distance.ruex) | `max(x, y) - min(x, y)` | All 2¹²⁸ word pairs |
| `saturate` | [Saturating product](../samples/saturate.ruex) | `min(2⁶⁴ - 1, x * y)` | All 2¹²⁸ word pairs |

The latter two have direct proofs even though the interval checker is inconclusive. The clock has a second reviewed term for its isolated reference. When the selected function has a `spec`, exact mode requires a proof of that reference too. Only the clock currently has one. The function name alone never selects a proof. Local names disappear during extraction. A changed body such as `60 + seconds` needs a new proof even if exhaustive execution agrees.

## How the pieces correspond

1. [The native compiler](../native/core.ruex) checks the module, then emits [one scalar tree](../native/IR.md#checked-scalar-export). The [bridge](bridge.py) reconstructs it from the independent Python parser, compares canonical bytes including the newline and checks the public contracts. For a selected reference it also checks spec byte offsets and extracts the isolated source from the same snapshot.
2. [Core](RueGold/Core.lean) evaluates word expressions left to right in mathematical naturals. It checks every intermediate result. A fault stops evaluation immediately. [The stack machine](RueGold/Machine.lean) instead lowers to instructions. It shares the primitive operations. `Machine.lower_correct` covers arbitrary continuations, environments and operand stacks. `execute_correct` preserves both the answer and the first fault.
3. [Transfer](RueGold/Transfer.lean), [Refine](RueGold/Refine.lean) and [Checker](RueGold/Checker.lean) define the executable analysis. `transfer_sound` covers arithmetic. `narrow_sound` ensures the taken branch keeps every possible input. `infer_sound` lifts these results to expressions. `certify_sound` proves safety when checking succeeds and `certify_inhabited` supplies a witness.
4. [Fast](RueGold/Fast.lean) evaluates with `UInt64` operations and no arithmetic guards. `Fast.run_correct` covers successful executions. `Fast.erase_checks` lifts this to **all** allowed inputs of a safe function. The default native backends retain runtime checks. [Plan](RueGold/Plan.lean) proves that the separately emitted word program also preserves the answer on every admissible input, through actual decoding. Native assembly remains outside the theorem.
5. [Replay](examples/Clock.lean) reconstructs a closed term. The kernel checks that [Wire.encode](RueGold/Wire.lean) produces the exact UTF-8 bytes of each export. It then checks either a reduction of `certify` or an equality to a proved term. Short literal chunks keep kernel reduction costs down. The JSON decoder and hash comments do not serve as proof rules.
6. [The driver](gold.py) also compares concrete executions across the Lean evaluator, stack machine, Python interpreter, native ELF and assembly, and optionally seed assembly. It checks the unchecked evaluator on every successful row. Division and remainder by zero are distinct in Lean and Python. The native runtime uses one diagnostic for both. The [audit](audit.py) replays the library, checks axiom dependencies against `propext`, `Quot.sound` and `Classical.choice`, exercises all 30 comparison/arithmetic combinations, and tries to reuse invalid proofs.

## Reading a result

| Exit | Status | Interpretation |
| --- | --- | --- |
| 0 | `proved` | The kernel checked the requested claim about the extracted program. All requested execution comparisons passed. |
| 2 | `inconclusive` | No applicable proof, unsupported source, failed setup, stale pin or exceeded budget. |
| 3 | `different` | A counterexample, disagreement between checking paths or rejected proof. Inspect `first` or `reason`. |

Require the expected function, claim, source and compiler identities as well as the status. Pin the reviewed Lean project with `--expect-spec SHA256` using `spec_sha256` from a trusted run. This covers the Lean sources, toolchain pin and Lake files. The older `ruex.py verify` pin covers the Rue reference blocks and has a different meaning. The report separately identifies the bridge, compilers, source snapshot, canonical export, tested vectors and answers, proof file and any checked reference. Hashes identify content. They do not authenticate the tools.

Testing is deterministic. Domains up to 256 cases are always exhaustive. Larger domains use edge cases and 256 seeded draws, deduplicated. `--all` requests complete enumeration up to 100,000 cases. Each case accepts at most 64 words, and each backend starts at most 128 separate panic runs. Replay uses a 45 second timeout and Lean's 1,536 MiB memory setting. A failed or missing run is incomplete evidence.

**Trust boundary.** The proofs start at an extracted expression. The parser, source-to-tree correspondence, compiler's own verifier, native code generators, ABI and operating system are outside them. Two independent parses and native tests help detect discrepancies. The driver runs local code without sandboxing. Calls, effects, loops, borrowing, buffers and full-program equivalence are outside this first calculus. Use the existing [finite spec runner](../README.md#executable-specifications-in-source) for broader language coverage.

## Optional historical comparison

The [separate project](history/Correspondence.lean) proves agreement with historical RueCore on the five arithmetic operations and their traps for word inputs, plus comparisons of already evaluated values. It expresses equality and inequality in terms of order. It imports the historical definitions only for this cross-check.

```sh
cd formal/history
lake build
lake env leanchecker -v Correspondence
```
