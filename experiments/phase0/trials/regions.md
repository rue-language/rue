# What a subrange borrow taught us

Can we check two regions independently while one may still be in use?
For exclusive, nonempty partitions, fixed private replies and a structured
join, **yes**. This experiment changed the job scheduler after review.

## The programs and oracle

Three fresh agents with no parent conversation participated in this round.
The author read only [A](split.md). The maintainer read A and [B](split-review.md).
Each submitted once without a compiler. No retry or repair feedback.
[SplitTrials](../PhaseZero/SplitTrials.lean) preserves the terms in `author`,
`proposal` and `repair`. Both first submissions were accepted. The maintenance
agent correctly predicted that the supplied proposal would also be accepted.

The policy is a list equation, independent of the command interpreter. Starting
with two nonempty regions, write the first output bytes as 0 and 7. For the
left tail, retain any late reply at each position or the old byte if absent.
Under B, also halve each of those bytes. Halve the original right tail.
`answers` proves this for arbitrary lengths, data and device streams. Checking
that the right actions occur during suspension additionally requires reading
the submitted schedule. The equation observes final bytes only.

The author's hazard was zeroing before wait. The maintainer found a second
one. Starting from `[2,8] | [0]` and a late reply `[6,10]`, the proposal
produced `[0,10] | [3]`. The required result was `[0,5] | [7]`. The repair
halves right before setting its first byte and halves left after wait.
`wrong_answer` replays the counterexample in the kernel.

## Authority and interference

* [Lane](../PhaseZero/Lane.lean) reuses the six protocol states. A worker
  holds one lexical region and addresses bytes by local offset. Its checked
  actions cannot substitute a payload. Replacing the entire Lean world
  remains possible outside this interface.
* [Split.shuffle](../PhaseZero/Split.lean) proves that every finite schedule
  whose two projections check can run against a refusing monitor. The two
  workers produce the same data as executing their projections in isolation.
  The result holds even when one is suspended. `recombine` restores the
  original width with both grants returned. The theorem compares final data
  and protocol status. It does not let an optimizer reorder external effects.
* [Grant](../PhaseZero/Grant.lean) resolves a binding in the caller's explicit
  context. Nested slices can only shrink. `partition` requires a common
  binding, no gap and no overlap. `confined` proves that every changed
  allocation was granted and live. `sound` additionally proves successful
  execution with the exact resulting store under the host liveness condition.
  `SplitTrials.guessed` contrasts this with using a guessed live name.
  The host delegates **every** slot in this context. Choosing an accessible
  slot by number uses existing authority. No source expression can add one.
* The independent reviewer saw only Lane, Split, Grant and Interface, with
  instructions to find an attack or falsify a stronger claim. Both submitted
  attacks are retained in [Batch](../PhaseZero/Batch.lean). The first made
  slots 0 and 1 name the same live object. Two jobs writing 1 and 2 in
  different orders gave different final bytes. `Batch.independent` now
  compares resolved allocation identities. `Batch.commute` proves the
  common final store in both serial orders with private devices. The second
  counterexample made two disjoint workers consume one shared queue.
  Swapping waits changed `[1,2]` into `[2,1]` with identical worker programs.
  This motivates tracking authority over effects separately from memory.

The store here maps object addresses to lists of bytes. The earlier byte
heap is a separate representation. These theorems do not establish equivalence
to raw pointers or a copying cost. A real device contract would have to
guarantee footprint confinement, release of access at wait and the semantics
of cancellation. There is no progress guarantee for a device that never replies.

## Cost experiment

Run `lake exe costs`. The bounded gate `lake exe costs --check` runs during
`./check.sh`. [Source](../Costs.lean) builds *the same worker programs* for
two strategies. Each owns a separate cell, starts a transfer and may request
stop on its private flag. All prefixes precede the waits. A simple whole-state
analysis enumerates all possible combinations of pending requests. The local
one uses only per-worker summaries. A negative workload adds a duplicate
stop to the last worker, with its first failing flag combination halfway
through the enumeration.

One shared x86-64 run, median of seven timed batches in native Lean, rounded
to microseconds per complete check.

| Workers | Configurations | Local accept | Joint accept | Local reject | Joint reject |
| ---: | ---: | ---: | ---: | ---: | ---: |
| 4 | 16 | 3.4 | 9.9 | 3.6 | 7.6 |
| 8 | 256 | 6.5 | 182 | 6.7 | 107 |
| 12 | 4,096 | 11.3 | 4,184 | 12.0 | 2,256 |
| 16 | 65,536 | 13.3 | 99,186 | 12.2 | 54,549 |
| 256 | omitted | 202 | — | 252 | — |
| 4,096 | omitted | 3,761 | — | 3,395 | — |
| 16,384 | omitted | 14,259 | — | 14,951 | — |

The deterministic tests verify all combinations through 12 flags and
acceptance and late rejection through 16,384 independent workers. A separate
test of `Split.acceptsAt` interleaves the actions of two regions, including
a late out-of-range edit. On valid scripts, 64, 1,024 and 8,192 actions took
2.9, 56.9 and 499 microseconds. That checker uses two projections and two
linear scans. Each action is constant cost for machine-sized indices.
The current recursive reference implementation allocates intermediate lists.

These are algorithm comparisons on prepared inputs, including row construction,
result checking and loop overhead. They exclude grant lookup, alias checks, I/O,
parsing, native compilation and proof elaboration. The joint algorithm is a
deliberately simple baseline. This does not measure all possible symbolic
alternatives. The proof for two independently scheduled ranges and the
benchmark for many private workers have different scopes.
