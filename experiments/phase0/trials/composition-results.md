# When does an agent need more context?

## Polling and calibration

The packet task uses a split transfer, a nested stop handler, an arithmetic
commit and an arbitrary repeat count. The caller wants to add 64 to a value
that has already been halved. Its entire arithmetic expression should be
one addition. We varied the amount of information available at the call
boundary.

Each author was a fresh participant given a single prompt, no compiler, no
repository context and no retries. The two prompts differ in both information
and instructions, so this is a pair of design probes, not a controlled test
of a model's ability. The proof and test harness are separate from submissions.

| Interface | First submission | Checked outcome |
| --- | --- | --- |
| [Forget the return range](composition.md), 2,033 bytes | [`fallback`](../PhaseZero/PacketTrial.lean). The agent stated the original computation fails the range check and used the permitted extra halving. | Accepted. Returns 65 on a nested reply of 4, where the intended policy returns 66. It meets only the fallback policy. |
| [Supply a verified upper bound](return.md), 1,133 bytes | `requested`. The agent justified the edit with 127 + 64 ≤ 255. | Accepted with range propagation. Same syntax tree is rejected under the earlier rule. Exact requested behavior. |

Both answers are preserved as Lean terms. The measured input sizes count
the whole task files in UTF-8. No token counts or cross-model inference.
The successful direct edit does not require the agent to inspect the
callee. The experimental checker does inspect the attached definition when
verifying its contract and computing its bound.

[PacketTrial.checked](../PhaseZero/PacketTrial.lean) proves both policies
against the monitored implementations for every starting packet, sample
index, pair of device streams, query environment and finite round count.
The specification `next` has four byte equations, independent of the
instruction interpreter. Its operands are bytes, and `bounded` and `no_wrap`
justify the mathematical reading of the final addition. [Compose.safe](../PhaseZero/Compose.lean)
covers all accepted stage trees at positive width, including mixed branches
and repeats. Its observations are packet contents and commit count.

### A reviewer found another exact program

We asked a fresh reviewer to challenge the conclusion using the two prompts
and the four modules Compose, PacketTrial, Calls and Numbers. The initial
claim that no accepted term could perform this operation was too broad.
The first prompt described no arithmetic parity test. The full arithmetic
calculus has one. Inspect parity, halve and repeat seven times. At the leaf
the accumulator is zero for any real call result. The chosen path identifies
the original seven bits and can add a known constant.

The reviewer supplied the recurrence in `Review.lookupByte`. It has 128
leaves and 763 arithmetic nodes versus one for the direct add.
`Review.exactLookup` checks all 128 values in the kernel. `Review.same`
connects the finite table to arbitrary packets and round counts.
`Review.accepted` shows that the original checker accepts the tree.
Our conclusion is about the **cost and simplicity of expressing intent**.
The parity solution was outside the documented local interface.

The reviewer also flagged three assumptions. The exported checker now
refuses width zero. The model renews the query environment at each arithmetic
commit, so two consecutive calls before a commit see the same snapshot.
Lean byte literals already have modular semantics. A future frontend must
reject out-of-range source literals before conversion. [Regression](../PhaseZero/Regression.lean)
makes these constraints executable. It also changes a legal callee to return
255. The old bound would authorize a subsequent addition that wraps to 63.
Checking the new definition rejects it. An incremental compiler must invalidate
dependents when an exported fact weakens.

### Feedback costs

One native run of `lake exe costs` on prepared trees. Each timing is the
median of seven batches of 1,024 checks, including an IO reference read and
result comparison on each iteration. These times exclude compiling Lean,
proof search, parsing, agent generation and linking.

| Term | Nanoseconds per check |
| --- | ---: |
| Direct edit, rejected without bound | 933 |
| Permitted fallback | 957 |
| Direct edit, verified bound | 957 |
| Same, one million loop iterations | 934 |
| Parity tree without bound | 15,410 |

The near-equality of the two direct timings is consistent with checking the
loop body once. A sub-microsecond toy check is no evidence of a particular
production build time.

## Library substitution

A fourth fresh participant had only the [constructor promise](builder.md).
They rejected a vendor's zero-leak implementation. Two successful calls and
one failure suffice to observe release of 1 before 2 instead of 2 before 1.
They also predicted that a successful four-owner buffer filtered for even
owners, pulled once, releases 1, hands off 2, releases 3 and 4, and frees
the reservation. The caller remains responsible for owner 2.

[Handoff.review](../PhaseZero/Handoff.lean) checks both failure traces with
error 7 and the successful trace. Reservation, pull and handoff requests
are implicit in the harness. A cancellation **event** marks the end of
cleanup, after releases 3 and 4. The prompt's cancellation **request**
precedes that cleanup. `Handoff.substitute` proves trace equality with
the specification for every finite input and every implementation satisfying
the primitive laws. [Init.Challenges.cannot_certify](../PhaseZero/Init.lean)
shows why no choice of private invariant rescues the three broken variants.

## Rerun

`lake exe study` checks 28 + 36 projection-preserving schedules, 18,504 packet
cases and 2,048 counter cases, then displays the construction traces.
The packet cases vary stop flag, all 256 replies plus absence, four initial
head bytes, counts 0, 1 and 3 and three left-device inputs. The first
version used only late writes, which hid changes in initial bytes on
positive rounds. The review prompted the addition of absent replies and
partial writes that alternate by sample and offset. Other inputs are fixed. The executable
compares the monitored requested program, erased version and parity tree
against the independent spec. General claims above rely on proofs.

## Final review of the claims

An additional fresh reviewer compared the decision and review documents with
the proofs. They flagged a distinction between handling a query and having
permission to read a flag. The follow-up [Poll](../PhaseZero/Poll.lean)
experiment preserves the counterexample. Installing a masking handler and
asking a question passes the closed-program checker even if no answer affects
the result. The added authority gate rejects this example without a grant.
Every program it admits without a grant expands to code that completes with
the polling primitive replaced by unconditional refusal. The reviewer also
flagged the fixed late reply, which led to the broader packet sweep above.
