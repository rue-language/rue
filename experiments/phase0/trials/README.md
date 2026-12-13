# Agent trials and reproducibility

The question was whether an unfamiliar agent could implement and maintain
a small protocol from a local contract, then challenge its guarantees. This
is an exploratory evaluation with six fresh agent contexts, all from the same
model family. Two additional implementation agents worked on the heap and
generator models. They are excluded from the six.

## Procedure

Each programming participant started without the parent conversation, read
[interface.md](interface.md) and exactly one task with a single shell read, and
was asked to submit its first term without executing it. No edits or retries.
The submitted terms are preserved in [Trials.lean](../PhaseZero/Trials.lean)
with indentation adjusted. One definition represents the two identical
author responses. The review prompt supplied the original proposal separately.
Proofs, harness and observations were added by the investigator. The challenge
and audit agents received the files under review instead of a programming task.

| Task | First response | Check |
| --- | --- | --- |
| [Author A](author.md) | `author`. Pointed out that a late reply must precede the zeroing store. | Passed original checker and policy. |
| [Author B](author.md) | Same term. Interpreted the returned byte as the value held at round end, since a reply itself is external. | Passed original checker and policy. |
| [Maintenance](review.md) | Predicted acceptance and diagnosed a missing reply. Provided `repair`. | Counterexample and correction both verified. |
| Adversarial design | Identified shared wait, literal one-iteration loop, duplicate stop and the assumption of device quiescence. | [Flow](../PhaseZero/Flow.lean) and [Challenges](../PhaseZero/Challenges.lean) reproduce them. |
| Independent audit | Identified forged frame, guessed pointer, missing flag-read guard, correlation loss and need for distinct IDs. | Saved counterexamples, tightened the guard and proved accounting for a state-threaded client. |
| [Changed interface](refactor.md) | `refactor`. Predicted rejection under the earlier rule. | `changed_rule` and `refactor_checked` confirm both the distinction and the policy. |

The four submitted programming terms passed on the first attempt. That is
three distinct tasks with small, explicit specifications. No estimate of
success on larger programs or superiority to another language is justified.
We have no token, cross-model or human-comparison data. The two identical
author submissions are weak evidence about diversity.

### The smallest disagreement

Given one round, a starting byte of 2, no cancellation and no device reply,
the author program halves 2 and returns 1. That is correct under the author
policy. The maintenance policy requires returning 0 on absence. The agent
added a zeroing write before each start. An absent reply now preserves 0.
A real reply overwrites the zero. The stopping arm still clears after wait
to cover a late reply. Zero rounds preserve the initial byte. Both versions
pass the safety checker. `repaired_byte` states the final value directly
in terms of the last round's flag and reply, without a trace interpreter.

### Why the review changed the model

The adversarial participant saw only the initial block rules, device semantics
and interface. The task was to find a safe rejected program, an unsound
relaxation and an overclaim. A shared wait motivated keeping both possible
states. The independent auditor read the proof files and prompts, looking for
mismatches between the intended guarantees and the theorems.

The original execution trace could not distinguish reading the stop flag
before wake from reading it afterwards. `Challenges.silent_change` proves
equality in the erased interpreter for those two programs. Both checkers and
the monitor now require permission to poll. Another witness reattaches
the original payload to a fresh ticket and gets two copies of the first
element. `Ticket.follow` threads the authoritative state internally and admits
only names and commands. `Ticket.accounted` covers arbitrary successful prefixes
through that interface. A language implementation would need to maintain
that boundary.

## Program sweep

[Main.lean](../Main.lean) enumerates one optional primitive before a branch,
two arms of zero or one primitive each and zero to two primitives afterwards.
The eight primitives include division by zero, legal division and a write.
There are 9 × 9 × 9 × 73 = 53,217 trees. For each tree the probe exercises
both flag values with initial byte 12 and a fixed reply stream. It checks
monitor success, return rights, final byte, trace, round count and a separate
cell. This sampled operational test complements the general proofs.

| Check | Accepted | Accepted and failed the operational test |
| --- | ---: | ---: |
| Exact join | 281 | 0 |
| Keep alternatives | 287 | 0 |
| Forget a stop request on one branch | 285 | 1 |

The operational test passed 287 trees. A previous run before the flag-read
fix passed 299. The 12 removed cases were an actual change to what the
language permits. This corpus does not cover nested branches, correlation,
multiple cells or loops.

## Checking cost

`lake exe probe bench` uses native Lean code for the checker. The table gives
one run in microseconds per tree on a shared x86-64 Xeon Platinum 8573C.
Each cell is the median of seven separately timed batches of 512, 64 or 8
checks respectively. Each check varies the outer repeat count. Tree
construction is outside the timer except for the repeat wrapper. The timer
includes loop overhead and two batched IO reference operations. Repeated
runs vary with scheduling.

| Nodes | Exact | Alternatives | Exact first, equal arms | Exact first, unequal arms |
| ---: | ---: | ---: | ---: | ---: |
| 128 | 2.5 | 7.8 | 2.6 | 8.0 |
| 1,024 | 19.1 | 76.7 | 20.1 | 60.3 |
| 8,192 | 158.5 | 456.7 | 164.2 | 518.3 |

The first three columns use the same balanced tree of independent choices
with equal exit rights. The last uses repeated conditional cancellation with
a shared wait and requires fallback. The fallback can revisit the tree,
and this workload hits its first unequal join early. These timings exclude
proof elaboration, parsing, compilation, process startup and linking.

Each analysis visits each syntactic node at most once per pass. Equality of
the six states is constant cost. The alternatives checker deduplicates after
every primitive and merge. For a bound k on alternatives the list operations
cost at most O(k²) per node, with k ≤ 6 in this experiment. The obvious
product of many independent cells would destroy that bound. This is a design
pressure to measure on the next experiment, not a compiler latency claim.

## Next evaluation

Give a fresh agent a transfer function's interface and a request to move
one subrange across a suspension point. Keep the private implementation
hidden. Ask another agent to modify the caller and a third to review the
change. Before running trials, fix the independent policy and adversarial
cases, including a valid submission, an invented name, a widened grant and
a valid but wrong byte selection. Record first-pass acceptance, behavior,
repair attempts and context needed. Keep precision failures separate from
behavior failures.
