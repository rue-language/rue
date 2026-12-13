# Choosing a core by trying to break it

This note records the initial one-cell experiment. The [Phase Zero decision](DECISION.md)
covers the later experiments and supersedes its work plan.

## Starting hypothesis

Perhaps possession of a single kind of token explains memory, capabilities,
control transfer and effects. The first experiment forced us to distinguish
three questions.

1. **Which lifetime does this name identify?** A byte address can outlive many
   allocations. A generator slot can outlive many suspensions.
2. **What entitles this computation to act?** Knowing a name does not demonstrate
   a grant. A client can guess a future generation, or duplicate a raw frame.
3. **What is currently legal?** During a transfer, even an authentic handle
   cannot justify a CPU store. After requesting cancellation it cannot justify
   another request either.

The common structure worth keeping is a resource changing hands under a
protocol. Whether all three questions should be expressed by one type
constructor is open. The program model below deliberately makes it possible
to see which property fails.

## The smallest experiment

### Values and control

A language fragment is parameterized by its primitive actions A. Its trees are

```text
b ::= skip | one a | seq b b | branch b b | repeat n b
```

A program checks from an input summary S to an output summary T. A primitive
consults a partial function δ(a,S). Sequence passes the first output to the
second block. A branch requires permission to read a flag, checks both arms
and combines their summaries. A repeat checks the body once and requires its
output summary to equal its input. It does so even at count zero. No path
search, unrolling or inference of invariants occurs.

Three parameters give the judgment meaning.

* W is a concrete world on which a monitored operation can refuse.
* V is a smaller implementation state with total operations.
* R(S,W,V) relates each possible summary to worlds and implementation states.

For each primitive, prove that whenever δ(a,S) = T and R(S,W,V), the monitor
takes the step to some W′ and R(T,W′,exec(a,V)). Prove that enabled flag
reads succeed and agree. Prove that either arm's relation implies the
relation at its merged summary. [Block.sound](PhaseZero/Block.lean) then
lifts these local obligations to **all finite programs** by induction.

This is the key departure from collecting proofs of examples. The hypotheses
are obligations on primitive semantics and the checker. The conclusion covers
every accepted composition, including loops with arbitrarily large natural
counts. A new control construct would require extending the theorem. There is
no implicit panic outcome. Refusal in this experiment means the reference
machine encountered an illegal operation. It propagates through the interpreter,
so successful evaluation rules out a refused intermediate instruction.

### Physical separation

The heap H is a partial map from natural byte addresses to slots. A slot is
a generation and an optional byte. A missing address is outside a fragment.
A vacant slot is present and conveys the right to reuse that location. Free
advances its generation. Reuse preserves that new generation. A pointer is
an address and generation, and a live read requires both to match.

Disjointness compares **addresses**. Comparing whole pointers instead would
allow two purported owners of the same physical byte from different lifetimes.
[Storage.incompatible](PhaseZero/Storage.lean) rules this out.

For heap assertions P and F, the separating conjunction P ∗ F holds when
the heap splits into disjoint fragments satisfying P and F. For an action a
that behaves identically on every disjoint extension of a successful input,
`Storage.frame` proves the usual rule

```text
          {P} a {Q}
    ───────────────────────
      {P ∗ F} a {Q ∗ F}
```

In this small logic triples require success. An arbitrary action does not get
the rule for free. Writes and frees have locality proofs. The device proof
uses the write frame rule, and `Parallel.locality` in turn proves locality
for a complete checked task. The frame is present in the theorem and absent
from the static checker. The proof uses mathematical unbounded generations.
Wrapping machine counters, byte layout, allocator exhaustion, pointer arithmetic
and shared fractions remain outside this model.

### A protocol with an adversary

The public summary has six possible values. It pairs CPU access, device access
or a stopping device with an awake or parked bit. In the concrete monitor an
optional request records whether a cancellation has been sent. The monitor
also stores a heap, a suspension bit, a round and an instruction history.
The smaller interpreter keeps only the current byte, round and history.

```text
                  start             stop
         CPU ─────────────▶ Device ────────▶ Stopping
          ▲                    │                 │
          └──────── wait ──────┴──── wait ───────┘
```

Only the CPU can write or divide by a nonzero literal. Park preserves the
access state and disables all actions except wake, including a silent flag
read. The external inputs are two arbitrary functions of round number, one
returning a flag, one returning either no reply or a byte. Wait advances the
round. A device may write the last byte even after stop. Since the CPU cannot
access that byte in the meantime, the model delivers the write at wait.
We **assume** the environment has relinquished access at that point. There is
no proof of eventual progress of a real device, and no handling of a device
which lies about quiescence.

The relation R fixes the whole heap to the separating composition of one live
cell and a fixed disjoint frame. It fixes pending status, suspension, round and
trace as well. The world and implementation start related by construction.
The whole-program proof quantifies over every pointer, disjoint frame, byte,
round, prior trace and input stream. Only the instruction trace is observable
in this experiment. Polling permission is checked even though the poll is
silent. Temporal properties involving the instant of polling need another
observation or structural check.

### Competing rules

| Rule | Experiment | Decision |
| --- | --- | --- |
| Stop returns CPU access | `start, stop, put 0` passes even though the device may still write. | Reject. |
| Both arms must return identical summaries | Proved sound. Rejects conditional cancellation followed by one shared wait. | Keep as a fast first attempt. |
| Join stopping and device as device | Permits a duplicate cancellation on the stopping path. | Reject. |
| Keep a bounded list of possible summaries | A later action must work for every member. The shared wait succeeds. A second stop fails. | Keep as a fallback here. |
| Preserve every possible past flag correlation | Would accept the safe correlated example in [Challenges](PhaseZero/Challenges.lean). | Defer. Unbounded path tracking risks losing predictable checking cost. |

A loop around a single start with literal count one, followed by a wait, is
safe and rejected. Even lists with the same members in different orders may
fail the structural loop check. These are expressiveness costs, with two
verified false negatives in `Challenges`. Growing to many resources risks
an exponential product of states. A small constant for **one** cell gives
us no evidence that arbitrary whole-heap combinations are affordable.

## Is suspension primitive?

We compared a generator consuming an owned buffer to a machine with the
remaining suffix as its entire frame. A filter releases skipped elements in
order. A pull transfers one matching element or finishes. Cancelling releases
the unconsumed suffix. A client going silent at a suspension point cancels by
definition. The [direct loop and frame driver](PhaseZero/Yield.lean) have equal
traces for every finite script and pure filter. A second theorem checks the
transferred identities against a filtered prefix, independent of the trace
comparison. An unprotected frame can be copied and replayed.

[Tickets](PhaseZero/Ticket.lean) reuse the heap lifetime model. Each successful
request consumes the current marker. Yielding creates a new lifetime at the
same slot, even though the address stays fixed. `follow` lets a client supply
any sequence of names and commands to one authoritative state. On success,

```text
transferred and released IDs in order ++ IDs still owned = initial IDs
```

Refusing a stale name and accounting for the contents of the slot are distinct
theorems. `Challenges.forged` duplicates an element by installing a previous
frame under a fresh ticket outside `follow`. `Challenges.guessed` uses a current
pointer guessed before reuse. Both succeed. We need an account of the origin of
rights and an abstraction boundary that forbids state substitution.

The result supports deriving **this kind** of one-shot generator. It leaves
open stack capture, self-references, loans into suspended frames, effect handler
reentry, interleaving, infinite sessions and cross-thread transfer. One-shot
use alone cannot establish cleanup if a caller can abandon an operation
without a protocol for relinquishing its outstanding obligations.

## Follow-up tests from this experiment

These questions led to the [region trials](trials/regions.md) and the
[call-boundary trials](trials/composition-results.md).

Try a single allocation split into two exclusive subranges. Lend one to an
operation that can suspend. Allow mutation of the other. Make it impossible
to widen the loan, substitute a payload, cancel and immediately reuse the
borrowed bytes, or join two unrelated halves. Require recombination after
the loan is returned. A guessed name must carry no authority, even if it is
the numerically correct name. Compare explicit evidence passed at the boundary
with evidence inferred inside the block. Challenge both with blind agent edits.

The crucial scaling test is whether the frame rule lets us check independent
resources separately without enumerating their product. Retain a candidate
only if it extends the local proof, supports the positive examples, refuses
the adversarial edits and has measured checking costs. A useful later test
would suspend across a nested call and discharge a handler exactly once.

## Research context

[Oxide](https://arxiv.org/abs/1903.00982) illustrates how ownership can be
approached with a flow-sensitive static judgment. [RustBelt](https://plv.mpi-sws.org/rustbelt/popl18/)
motivates semantic obligations for abstractions. [Hazel](https://cambium.inria.fr/~fpottier/publis/de-vilhena-pottier-sleh.pdf)
motivates testing one-shot control against a frame rule. These are research
influences. This experiment uses its own small separation algebra in Lean.
Shared invariants, recursive higher-order state and real concurrency could
justify investigating [Iris in Lean](https://github.com/leanprover-community/iris-lean)
later. No result about those features follows from the present proofs.
