# Who owns a suspended job?

[Jobs.lean](../PhaseOne/Jobs.lean) uses ordinary blocks with a live slot
for each active, parked or closing job. A single queue slot owns every job
in its FIFO, in order. A suspended caller's stack is data inside the job.
The ledger counts the identities inside each slot. An edge moving one
queue handle moves every obligation in it.

Run `lake build PhaseOne.Jobs` from the Phase One package. The theorems
below are in `PhaseOne.Jobs`, with examples in `Trial`.

## What the shared machine proves

`laws` discharges the instruction obligations of the shared machine.
`accounts` connects the same instruction semantics to the shared ledger.
Given a checked region, matching entry arguments and a valid initial
world, `history` applies `Laws.fromEntry` at any finite step count. The
machine can make that many steps, counting stutters on exit. All job
identities still have one custodian or one discharge. Either exit must
return the queue empty with every job discharged. This includes failure.
The proof allows the machine to run forever without taking an exit.

The local argument is `movement`. An operation consumes one current key,
preserves all other keys and either discharges that job or advances its
epoch. A pure edge can reorder slots but cannot duplicate or drop one.
`Good.preserve` relates those moves to the receipt log. `Good.spent`
rules out every logged key, even after a job returns to the same handler.
`Trial.forged` rejects an initial job duplicated inside the FIFO.

## Observing the difference

| Experiment | Checked result |
| --- | --- |
| `Trial.blocked` | With readiness fixed false the worker retains the active job. Every two steps return to the identical configuration. |
| `Trial.suspended` | Eight steps into a ready call, custody has passed to the handler or FIFO. The callee cannot return on the parked slot. |
| `Trial.cleanup` | Cancellation leaves a closing job at a separate block. Skipping release and double release both fail checking. The valid path releases once and returns failure. |
| `Trial.masked` | Actor 1 may claim and supply a bit. A masked poll still requires a read grant. If executed without one the instruction refuses. Actor 2 can poll and discard the result, leaving an observable read. |
| `Trial.replay` | Replacing epoch 3 by epoch 1 fails checking and execution. Resolving a stale cancellation by identity alone wrongly starts cleanup. |
| `Trial.contention` | Change only which claimant goes first. The loser cannot claim the same key. Actor 1 cancels and releases job 7. Actor 2 reads and finishes it. |

`Trial.safe` instantiates the prefix theorem for the call graph.
`Trial.isolated` compares one ready call and one designated handler with
a direct specification. Both routes agree on the exit, returned value,
remaining slots and ordered reads, cancellations, releases and finishes.
This projection hides dispatch and epochs. The contention test gives a
reason to retain them when analyzing other schedules. `no_read` separately
proves that a successful finite execution with no read receipts keeps its
entire final state under any replacement sample function.

## Scope and cost

The host must authenticate actor annotations, protect slots against
fabrication and rollback, and serialize operations. Keys are guessable
and epochs are unbounded. Permission tables and the sample per job are
fixed. Cancellation assumes no outstanding external writer and no extra
obligations in saved callers. Release is total for the matching cleaner.
The blocked loop models a fixed unavailable input. There is no wake,
fairness, weak memory or crash theorem. The losing request is a separate
probe on the actual winning state. The checked program never needs to
recover from an illegal instruction.

The checker sees exact epochs, caller stacks and queue contents. It
compares whole entry contracts and appends to a list on enqueue. A run
of enqueues can cost quadratic time, apart from argument checks and
structural equality. Claim inspects the head. The reverse log grows by
one receipt per operation and is never searched during execution.
Exact epoch contracts preclude using a single unchanged label for
arbitrarily many fresh suspensions. The general safety theorem covers
checked loops, while the behavioral comparison concerns a single call.
