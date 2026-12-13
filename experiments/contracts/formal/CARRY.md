# Proof-carrying compilation

**Can a reviewer check an optimization without the compiler that proposed it?** For one small language, yes. An experimental Rue compiler emits word code that uses ordinary 64-bit arithmetic. A proof binds the exact byte sequence to the checked expression on a declared domain. The consumer reconstructs that proof using its own tools and a source file chosen by the reviewer.

Start with [the guided review](../REVIEW.md) for the short path. Commands here run from `experiments/contracts`. The verifier needs Python 3.9+ and the pinned Lean 4.33.1 with Lake. The producer and native object output target Linux x86-64 with `cc`.

## Verify what you received

```sh
python3 formal/carry.py verify samples/seconds.ruex advance \
    formal/examples/clock-plan --law advance
```

Expect `verified` with `scope` equal to `decoded word plan`. Supply the function and law yourself. Omitting `--law` requests an interval claim, which cannot substitute for the clock package's exact claim. Use `--expect-source SHA256` and `--expect-spec SHA256` to pin independently reviewed inputs. A digest supplied by the producer alone cannot authenticate the source or the verifier.

| Package file | How to review it |
| --- | --- |
| [claim.json](examples/clock-plan/claim.json) | Check the function, claim and source identity. Each arithmetic instruction has a zero-based byte offset, operator and omitted guard. |
| [core.json](examples/clock-plan/core.json) | Compare the domain, result and branch with the selected function. Variable 0 is the parameter here. |
| [reference.json](examples/clock-plan/reference.json) | Check the isolated Rue `spec` if the exact claim includes one. |
| [code.hex](examples/clock-plan/code.hex) | The literal word program, in lowercase hex. Byte 49 is `3c`, decimal 60. |
| [Proof.lean](examples/clock-plan/Proof.lean) | Inspect `bytecode` and `exact_answer`. The consumer checks a locally generated theorem on the same bytes. |
| [native.s](examples/clock-plan/native.s) | Compare the annotated operations with the plan. The native renderer is independently tested. |

The consumer reads an independently supplied source snapshot and parses it with the Python interpreter. It constructs the closed Lean term, decodes the hex and regenerates the proof locally. The kernel checks the term's canonical export, safety, representability and exact emitted code. Only then does the consumer reconstruct the assembly, manifest and file inventory and compare every byte. It never imports a bundled Lean file or assembles a bundled assembly file. Treat the local tools, Lean installation and project as trusted inputs.

This proves a property of the **selected extracted function and bytes**. It cannot establish who produced the files or whether the whole source module passes Rue's type checker. The producer additionally checks the module, compares two parses and checks spec boundaries. The normal compiler remains independent of Lean.

## Produce a package

After [rebuilding Rue](../README.md#rebuild-the-compiler), choose a new output directory for each package.

```sh
frontend=/tmp/rue-native/stage3
python3 formal/carry.py build samples/seconds.ruex advance /tmp/clock-plan \
    --frontend "$frontend" --seed /tmp/ruex --law advance --all
python3 formal/carry.py build samples/ratio.ruex divide /tmp/division-plan \
    --frontend "$frontend"
python3 formal/carry.py verify samples/ratio.ruex divide /tmp/division-plan \
    --object /tmp/division.o
```

The optional `--seed` adds a comparison with the original seed backend. The producer refuses to publish an unproved program. `--all` demands exhaustive execution for a small domain. Larger domains use the [deterministic test policy](README.md#reading-a-result). The mathematical proof covers every allowed input in either case.

A successful producer exits 0 with `built`. A successful consumer exits 0 with `verified`. Reject missing output or any nonzero exit. Exit 2 means incomplete evidence, such as insufficient analysis or a tool failure. Exit 3 indicates a mismatch or rejected certificate. The proof package directory and optional object must be new. Keep the object outside the package.

## Why a missing guard can be safe

The [Rue emitter](../native/plan.ruex) writes candidate instructions with no arithmetic guards. A candidate from `plan FILE NAME` alone carries **no guarantee**. The [Lean machine](RueGold/Plan.lean) defines their meaning on words. Addition, subtraction and multiplication wrap. Division and remainder by zero have no valid execution. The proof shows that execution on a valid input agrees with checked mathematical arithmetic, including all intermediate operations on the taken path.

* `Plan.lower_correct` handles a successful source evaluation, an arbitrary operand stack and an arbitrary continuation. An executed zero divisor would invalidate the proof.
* `Plan.decode_encode` proves that the byte decoder inverts the encoder on representable programs, including the ends of both branch arms. `Replay.emitted` checks that the candidate's exact bytes equal this encoding.
* `Plan.bytes_safe` combines the lowering theorem with source safety. For every valid input it gives an actual successful decoded execution, the identical checked result and the declared result bound. This single theorem covers all arithmetic sites in the plan. The human-readable site list is regenerated from the byte offsets. Its labels are outside the proof.
* For an exact law, `Replay.exact_answer` additionally equates that execution to the specified mathematical function. An interval proof alone permits a wrong answer in range.

The [x86-64 renderer](word_x64.py) checks the instruction structure, local slots and stack balance. It implements `int rue_checked(const uint64_t *args, size_t len, uint64_t *out)`. The caller supplies readable arguments and a writable output. The wrapper checks the count, required non-null pointers and unsigned bounds while copying arguments to local storage. Rejection returns 1 without changing the output. Success stores the result and returns 0. In particular, zero is rejected before entering the division example's unchecked body. The renderer accepts up to 4,096 plan bytes, 128 branch levels and 64 inputs.

The optional native object is assembled from locally regenerated text. The assembly, ABI, system assembler and machine behavior are outside the Lean theorem. A native invocation executes local code without sandboxing.

## Reproduce the experiments

```sh
python3 review.py --full --seed /tmp/ruex
python3 formal/audit.py --frontend /tmp/rue-native/stage3 --seed /tmp/ruex
(cd formal && python3 -m unittest test_word_x64)
python3 evals/conformance.py --frontend /tmp/ruex --object
```

The extended audit checks the library and axiom dependencies, the clock, distance, saturating multiplication, division and a scoped remainder. It checks malformed bytes, stale source and spec pins, substitution of a weaker claim, mutation of every package file and refusal of unsafe division. The unit tests exercise the wrapper, aliasing, malformed plans and unsigned arithmetic. Conformance tests exercise the wider compiler independently of Lean.
