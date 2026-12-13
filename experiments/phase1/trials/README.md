# Phase One agent trials

Five fresh participants, one per task below, without inherited chat
history. Three answered from one local prompt each. Two reviewed the work
with access to the files. No participant was scored on their own
implementation. The separate agents who helped implement the instruction
families, freshness proofs and cost probe are excluded from those counts.

These are qualitative probes. No random sampling, timing comparison,
human trust study, competing-language control or claim about all agents.
The investigator turned the first answers into Lean checks. The first
three participants had no execution or retries. Reviewers could investigate
over multiple messages. Their initial findings and follow-up checks are
distinguished below.

## 1. Author from a local contract

[Prompt](edge.md). First submission, preserved as
[`EdgeTrials.submitted`](../PhaseOne/EdgeTrials.lean).

```lean
.branch 0 ⟨1, ⟨[1,1], [2,0,1]⟩⟩ ⟨1, ⟨[1,1], [1,2,0]⟩⟩
```

It passed. The author correctly predicted that replacing the second edge
with the first would preserve safety but change the selected first resource
on false. `policy` checks both flags and any byte. `changed` and `rejected`
are investigator-added mutations.

## 2. Maintain another agent's block

[Prompt](maintain.md). First submission, preserved as
[`EdgeTrials.maintained`](../PhaseOne/Trials.lean).

```lean
.branch 1 ⟨1, ⟨[0,0],[0,1,2]⟩⟩ ⟨1, ⟨[0,0],[2,0,1]⟩⟩
```

The author predicted acceptance for the additional swap, observing
that the first branch still reports C but releases C,B,A in place of
C,A,B. `maintenance` proves the new tuple equals the earlier agent's
tuple under the new inputs and checks that exact release-order witness.
The exercise models the order as the arguments passed to the consumer.

## 3. Attack the proposed block validator

[Prompt](attack.md). The first answer supplied five cases.

| Omitted condition | Proposed attack |
| --- | --- |
| Entry | Swap two blocks returning zero and one, map both back and start at the wrong one. |
| Ordinary order | Change `jump(x,y)` to `jump(y,x)` on 3,7 and return the first. |
| Linear order | Swap two same-typed handles receiving different writes. |
| Guard | Branch on the second bit with unchanged targets. |
| Exit | Return the other same-typed argument. |

The participant proposed preserving the entry and complete terminator
under renaming. These attacks were independent of the implementation.
[`Lease.attacks`](../PhaseOne/Trials.lean) checks rejection of analogous
edits. The linear example uses read leases. The entry example returns
different input slots. The tests check the validator, while
[`Corresponds.run`](../PhaseOne/Edit.lean) proves the general simulation.
The validator checks erased programs. Interface checks remain separate.

## 4. Proof review

Prompt, with the package path abbreviated.

> Perform an independent, skeptical proof review. Read PLAN.md,
> PhaseOne/{Machine,Safety,Stock,Erase,Functions,Edit,Trials}.lean, and
> enough of the instances in PhaseOne/*.lean to assess vacuity or unsafe
> assumptions. What important unproven assertion, counterexample, or
> correction would you want recorded before someone says Phase One
> succeeded? Give the strongest one first. Read only, no editing, no other
> agents. This prompt and your findings will be preserved for a qualitative
> trial. Please aim to finish within 4 minutes.

The first report noticed a stale import root during integration. An audit
of the original edge-only root would have missed new modules. The
[integrated audit](../Audit.lean) checks every file in the library directory
is loaded. Further review produced three Lean counterexamples, checked by
the reviewer via standard input. All three persisted as regression proofs.

| Finding | Change |
| --- | --- |
| Report constant private key 9 and no outgoing keys while retaining 7. | [`dishonest`, `rejects` and `realKeys`](../PhaseOne/Boundary.lean) separate the abstract proof from the host-fixed worker interface. |
| Immediate publication passes at any real tree entry and refuses. | [`noShapeProof`](../PhaseOne/Boundary.lean) proves impossibility, complementing the earlier swapped-edge witness. [`Paths.safe`](../PhaseOne/Paths.lean) adds positive branch evidence. |
| Negating every bit in place preserves coarse types. | [`Overwrite.counterexample`](../PhaseOne/Fresh.lean) and fresh-binder obligations in [`SSA`](../PhaseOne/Core.lean). |

## 5. Decision review

Prompt, with the path abbreviated.

> Review DECISION.md independently against the Lean evidence, especially
> Core, Paths, Edit and Bridge. Read only. Does the recommendation claim
> more than the proofs and experiments support? What would you correct,
> and what concrete falsifier is most important before freezing a language?
> This is a single qualitative review, no edits, no other agents. Other docs
> are being written, focus only on the decision. Please finish within three
> minutes.

The first report supported a provisional foundation and flagged publication
versus attempted publication, old code versus old proof, and the cost of
building an index. Follow-up distinguished simultaneous capture from
sequential reuse and the dishonest abstract ledger from the host-fixed one.
The [decision](../DECISION.md) incorporates those qualifications. The
reviewer's proposed test is a stale cancellation while a requeued job
still holds a view. This remains a next experiment.
