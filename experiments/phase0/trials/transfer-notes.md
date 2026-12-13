# Who may answer a suspended call?

[Transfer.lean](../PhaseZero/Transfer.lean) tests a single conservation law.
Give each job a unique identity and one cleanup obligation. At every finite
prefix, the multiset of live identities plus all discharges equals the input.
A live job belongs to its running worker, a designated handler, or the FIFO.
Every accepted action consumes the current key. A surviving job gets the
next epoch. A rejected request changes nothing and the history can continue.

| Control transfer | Who can act next? | What happens to cleanup? |
| --- | --- | --- |
| Call | Callee. A return restores the saved caller. | Travels with the job. Only an empty call stack allows normal completion. |
| Park | Named handler. A pure answer resumes the worker. | Remains live until cancellation or completion. |
| Send | FIFO until an eligible worker claims the head. | Claim transfers the whole suspended job to that worker. |
| Poll | Current handler with a separate host grant. | The read and the one-shot answer happen atomically. |
| Cancel | Nobody for that job. | Discharges once, discarding the saved callers. |

## Evidence

Use `lake env lean PhaseZero/Transfer.lean` from the experiment directory.
All declarations below live under `PhaseZero.Transfer`.

* `history`, `Safe.custody` and `Safe.no_replay` cover arbitrary finite
  schedules, including refusals. If no jobs are left, every input has one
  discharge. `fifo` proves a successful claim takes the head and leaves
  later queued jobs in order.
* `reply_iff` gives the exact local permission test after lookup.
  `Safe.authorized` relates every recorded read to a host grant and sample.
  `no_read` proves that a history without reads produces the same world for
  any replacement sample function.
* `Series.erase` compares a repeated call to a direct fold. Each call parks
  with a handler or sends to an otherwise idle queue and is claimed by that
  handler. The queue route assumes claim permission. A poll anywhere in
  the finite script requires read permission, even after a cancellation.
  Every scheduled action succeeds. The live set ends empty. The direct fold
  preserves the ordered reads, their actors and values, and the final result
  or cancellation. It omits dispatch, keys, saved callers and the queue.
* `Challenge.contention` breaks that equivalence under competition. Swap
  only the two claims. One schedule cancels job 7. The other reads true and
  completes normally. Both discharge exactly once. `Challenge.independent`
  exposes an unauthorized read if queue access implies read access.
  `Challenge.replay` lets a stale cancellation kill a later suspension if
  lookup uses only the job identity. `Challenge.boundaries` shows why input
  identities must be distinct.

## Limits

The host authenticates actors, protects the world from rollback, and supplies
a fixed bit per job. Epochs never wrap. Keys can be guessed. An actor can
exercise a right it holds even if it guessed the current epoch. Cancellation
here is immediate because no external writer remains active. Saved callers
own no extra obligations. There is no fairness, eventual cleanup, crash,
weak memory, or concurrent implementation theorem. Atomic lookup, action
and commit are an assumption.

The executable monitor scans the live list to locate and remove a job and
appends its successor. These scans are linear in live jobs, with structural
equality costs. The audit log grows by one receipt per accepted action.
The direct fold has no such state. Its proof hides administrative events
only for the isolated schedule above. It justifies no erasure for races.
