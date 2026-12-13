# Verified function calls

The question is whether a reviewer can accept a changed helper without reopening every caller. [The calendar](../../applications/calendar/README.md) has two callers of the same leap-year function. Its safety proof allows either a zero or a one. Its behavioral proof requires exactly the right bit. This distinction determines which replacements preserve the root theorem.

## Replay a package

Use Python 3.9+ on Linux or macOS and Lean 4.33.1 with Lake. The only Lake dependency is the [local scalar project](../README.md). From `experiments/contracts`, check the source and all 15 files of the bundled package with your own verifier.

```sh
cal=applications/calendar
python3 formal/link/compose.py verify "$cal/ordinal.ruex" ordinal "$cal/proof" --law calendar
```

Expect `verified`, six functions, six calls and 921 code bytes. The [claim](../../applications/calendar/proof/claim.json) records the source, both Lean projects, input and output bounds, each function's static sites and the hashes of the other files. The checker recovers the graph from source and regenerates the proof script and assembly. It asks Lean to check only locally generated proof text and compares every file byte for byte. No Rue compiler is required. The command never executes supplied assembly or Lean files from the package.

**Specify the claim you intend to check.** Passing `--law calendar` requires the exact calendar relationship, including the full input domain. Omitting `--law` requests a different, safety-only package. The verifier rejects one in place of the other. Use `--expect-source SHA256` and `--expect-spec SHA256` for pins obtained independently. The latter includes the Lean code, toolchain pins and Lake files of both projects. It does not identify the Python verifier. Keep a trusted checkout of that code too.

## The proof in four steps

1. **Check a function against interfaces.** [Core](RueLink/Core.lean) defines the checked meaning of a call with fresh parameters. [Checker](RueLink/Checker.lean) calculates conservative bounds. For every reachable call, `checkArgs_sound` establishes the argument preconditions. `certify_sound` guarantees that the body succeeds in its declared result range, given any implementation satisfying those interfaces. `certify_inhabited` supplies a real input.
2. **Check actual code.** [Machine](RueLink/Machine.lean) lowers a term to a stack program. It proves decoding reverses encoding and `bytes_correct` transfers each successful source evaluation to unchecked UInt64 execution. The [call instruction](../../native/IR.md#calls-in-word-code) preserves earlier operands, supplies the callee with its arguments in order and returns one word. [Simulation](RueLink/Simulation.lean) allows checked source calls to be replaced by already verified bytecode calls.
3. **Install one definition.** A [Step](RueLink/Link.lean) requires a fresh identifier, resolved calls with correct arities even under dead branches, safety, representable operands and equality of the exact emitted bytes to the lowering. `link` preserves the existing guarantees while adding the new function. The source enforces every precondition. The target checks only external entry. `composed` proves successful return of the same in-range value on every permitted input.
4. **Prove what the answer means.** [Model](RueLink/Model.lean) separates mathematical evaluation from word arithmetic. Each `Implements` proof uses the direct callees' [mathematical functions](RueLink/Laws.lean). `link_models` composes these local proofs. `exact_answer` combines agreement with safety. The [calendar certificate](../../applications/calendar/proof/Proof.lean) ends with `all_dates`, `tight_bound` and `reuse`. The last abstracts over a new body and new bytes for `leap`. Keeping its signature and proving its meaning suffices to reuse all five other local proofs.

An exact law needs a reviewed model, its symbol table and a local proof for each body. [proof.py](proof.py) provides templates for two examples. The [calendar](RueLink/Calendar.lean) compares a closed formula with a sum of year and month lengths. The [percentage program](../../samples/ratio.ruex) returns zero when the denominator is zero, otherwise `min(100, floor(100 × part / total))` for `part ≤ 184467440737095516` and every word `total`. Other eligible graphs can use the generic safety proof. A failed tactic may simply need a better lemma.

## Produce, test and inspect

With the [self-hosted compiler and seed](../../README.md#rebuild-the-compiler) on x86-64 Linux, use fresh output paths. Omit `--seed` to skip the independent seed comparison. The audit builds its own temporary packages.

```sh
frontend=/tmp/rue-native/stage3
cal=applications/calendar
python3 formal/link/compose.py build "$cal/ordinal.ruex" ordinal /tmp/dates --frontend "$frontend" --seed /tmp/ruex --law calendar
python3 formal/link/compose.py verify "$cal/ordinal.ruex" ordinal /tmp/dates --law calendar --object /tmp/dates.o
python3 applications/calendar/sweep.py --frontend "$frontend" --seed /tmp/ruex --object /tmp/dates.o
python3 formal/link/compose.py build samples/ratio.ruex percent /tmp/percent --frontend "$frontend" --law percentage
python3 formal/link/audit_link.py --frontend "$frontend" --seed /tmp/ruex
(cd formal && python3 -m unittest test_word_x64 link.test_linked_x64)
```

The producer compares the [compiler export](../../native/core.ruex) with an independent [source extraction](../bridge.py), then checks the candidate bytes from [plan.ruex](../../native/plan.ruex). The [Lean encoder](RueLink/Wire.lean) reproduces the exact JSON for each extracted definition. The executable [Lean request handler](Main.lean) checks both source and word execution against concrete inputs. The driver compares them with Python and native runs. `--all` requests complete testing of domains of at most 100,000 cases. Kernel proofs quantify over the full permitted domain regardless of test size.

`compose.py` exits 0 for `built` or `verified`, 2 for `inconclusive` and 3 for `different`. Unsupported input, an incomplete proof or a resource limit can produce 2. A concrete disagreement, changed artifact or wrong pin can produce 3. Accept only 0 for the requested claim. Use [the audit](audit_link.py) to replay the library with `leanchecker`, inspect the proof dependencies and try mutations. Run `python3 review.py --lean` for the two [replacement experiments](experiment.py) without a native compiler.

## What to trust

The proof starts at the extracted typed scalar terms and ends at execution of the literal word programs in Lean. Review the law and domain, the extraction and verifier, and the Lean toolchain. The kernel checks the proofs. The axiom audit permits only `propext`, `Classical.choice` and `Quot.sound`. The source parser, JSON adapter, hashes, whole compiler, resource behavior, assembly renderer, assembler, ABI and hardware remain outside that theorem. Production and execution tests run local code without a sandbox. Use trusted tools and objects.

The optional `--object` must name a new file outside the package. The verifier assembles its own [x86-64 translation](linked_x64.py) only after successful replay and file comparison. The public System V entry is `int rue_checked(const uint64_t *args, size_t len, uint64_t *out)`. Supply readable inputs and a writable output. Status 1 rejects invalid arity, required null pointers or out-of-range inputs without writing the result. Status 0 writes one word. Private calls have real stack frames. The renderer omits internal precondition and arithmetic guards. Ordinary Rue builds retain their checks and never invoke Lean.

The reachable graph must be acyclic, pure, first-order and explicitly `no_panic` with scalar `u64` parameters and results. It can use immutable locals, guards, branches, arithmetic and nested calls. Embedded Rue `spec` blocks on reachable functions are rejected until they too can be proved. Unrelated definitions and `main` are outside the claim. The compiler can reject a file that the independent extractor handles. Exact templates pin production function order. The consumer limits the graph to 64 functions, 64 inputs per function, 4,096 bytes per body, 128 nested branches and one million expanded operations counting both branch arms. A replay has a 45-second limit and a Lean memory setting of 1,536 MiB.
