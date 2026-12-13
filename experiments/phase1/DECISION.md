# What Rue should keep from Phase One

**Keep basic blocks with arguments as the foundation for the next experiment.
Require a contract on each outgoing path. Leave the instruction set open.**

The biggest design change came from one bad jump. A failed tree copy has to
destroy everything it has built. Our first checker knew the loop had one builder. It accepted this edit.

```text
cleanup(error | builder)
    any = has_live_cell(builder)
    if any
        jump discard(error | builder)    // should release one and loop
    else
        jump release(error | builder)    // should discard the empty builder
```

Every transfer has the right number of arguments of the right types.
Take a one-node input with no stack or slots. The copy reports a stack
failure, then tries to release a nonexistent cell. Step 17 refuses.
That would be a safety bug in a language promising no implicit panic.

[The counterexample](PhaseOne/Tree.lean) shows a bad path. Separately,
[`noShapeProof`](PhaseOne/Boundary.lean) proves that **no** interpretation
of this checker satisfying the shared instruction laws admits even one
ordinary starting tree. The checker allows an immediate attempt to publish.
The machine refuses because the initial worklist is nonempty.

## Two different repairs

1. **Prove the next operation is legal.** [Paths](PhaseOne/Paths.lean)
   adds local rules. The true edge of the test carries a nonempty builder
   whose saved cells fit the frame budget. The false edge carries an empty
   one. A rule has to match the actual instructions and arguments. For
   every accepted graph in this restricted family and every finite prefix,
   the machine can continue or has exited. No alternative annotations
   rescue the swapped branch.
2. **Prove a transformation preserves the answer.** [Edit](PhaseOne/Edit.lean)
   compares the erased code exactly under a map from new labels to old
   ones, including the entry, all operands, both ordered edges and the
   exit. A label may have several copies. [`Tree.reuse`](PhaseOne/Trials.lean) transports the entire
   construction result to certified edits, including a cloned cleanup
   guard. The validator needs the old code. Transferring the result also
   needs its proof. Check public interfaces separately.

Try another edit. Check allocation before stack. Now a zero-budget
copy can report allocation failure first. Both priorities pass the
new safety rules. Only stack-first implements our chosen policy. The
behavior validator rejects this change. An agent needs to know **which
promise it is being asked to preserve**.

## The proposed foundation

- A lexical region is a table of mutually visible labels. A block binds
  its complete input tuple and extends it with fresh ordinary values.
  There are no implicit captures. Transfer is simultaneous, with all
  inputs read in the old scope. A jump can reorder, copy or forget ordinary
  arguments. Each live linear slot travels exactly once per chosen edge.
- A contract describes the whole transfer. It can relate a name, the
  storage it depends on, the permission being conveyed and the cost of a
  future obligation. Some facts depend on which edge was taken. We should
  let an instruction publish a small number of alternative postconditions.
  The builder uses finite tags and two budget flags, plus an invariant
  about the depth of every saved cell.
- An instruction changes state under an explicit contract. The authority
  to poll, the fact that a read happened, and the effect visible to a
  caller can differ. A masked result still needs permission. A call may
  move rights to private state or a receiver even on failure. The caller
  can trust only an independently justified account of that state.
- Refusal is outside the behavior of an admitted execution. Recoverable
  failure is an ordinary exit. A parked job has a new custodian. A
  blocked worker in this model keeps its current one. A divergent loop
  can keep changing the order of live rights forever. No proof of prefix
  safety promises an exit, a wakeup or eventual destruction.

[Core](PhaseOne/Core.lean) packages the required freshness and safety
proofs. [Stock](PhaseOne/Stock.lean) adds explicit identity accounting.
A key can represent a cell, a job, a subrange or a discharged claim. A
permutation of top-level slots alone cannot see an alias inside a queue.
We require a valid initial world and honest interpretation of every key.
A separate frame rule preserves disjoint, inaccessible state. It offers
no permission to reorder reads from a common device.

## What the common machinery actually does

Four instruction sets discharge the shared `SSA` obligations. The lease
join, packet and job instances also discharge `Accounts`. The stored-view
instance uses its own invariant for issuance and private delivery. The
tree rules prove progress separately over the **same** machine. This is
one operational calculus with several instruction sets and two styles of
proof. There is no theorem that a program may freely mix them. A common
branch-sensitive judgment is the next design problem.

The strongest comparisons actually [import both experiments](Bridge.lean).
For packets the old monitored program agrees with the new erased machine
on the four final bytes and sample index for every input stream, round
count and both policies under the stated host mapping. For ordinary finite
trees with successful initializers the new machine agrees with the old
recursive constructor, including the packed shape and payloads, failure
location and acquired identities. Failure releases in reverse order.
Success transfers ownership. These statements exclude native translation.
See the [coverage table](COVERAGE.md).

The functional reading of a label as a tail call works. [`Sem.joins`](PhaseOne/Functions.lean)
equates the two interpreters for any number of block visits and any final
continuation, observing the same world, values, rights and refusals. This
uses the same primitive and argument semantics on both sides. We can keep
the block representation agents edit directly. The comparison gives no
reason to add a second primitive for local join points. It says nothing
about unrestricted closures, delimited continuations or general beta reduction.

An open block can be copied. Closing both copies over the same exclusive
key at once violates the starting separation premise. This leaves room
for sequential reuse once ownership returns. `doubleCapture` rules out
the simultaneous overlap at the key level. `forgedCapture` shows why an erased executor
must never become an admission check. Duplicate a lease at entry and that
executor can silently retire the same identity twice. The current lexical
table has no nested quotations, hygiene system or escaping closure values.

## What I would do next

Make the builder's path information an ordinary part of the shared
instruction interface. Require a successful result, failed attempt,
pending operation or cancellation to carry its own arguments and rights.
Try one loop that repeatedly lends a stored view to a fallible callback,
suspends and hands off the obligation through a queue, then resumes or
cancels. Make it handle arbitrary list length and fresh job epochs with
one finite block contract. The present unrolled traversal and exact queue
signatures do not get us there. Requeue the same job with a new epoch.
Try cancelling it with the old key and recycling the buffer while the
view is still live. Reject both attacks while proving prefix custody
and exact cleanup on both legal exits.

Keep the cheap checker and put the hard work in proving the small rules.
[Indexed contracts](PhaseOne/Index.lean) eliminated the measured walk
through unrelated bodies per edge without changing a decision. A full
check still builds the table and visits every body. Wide linear tuples
still cost too much. Do not add a general solver on the current evidence.

Reconsider this foundation if the combined loop needs complete histories
at joins, rechecking the safety of a body-only edit under unchanged
contracts needs unrelated bodies, or a worker passing the host-fixed
ownership contract can still duplicate a live caller key.
I would run that combined experiment before designing syntax or a runtime. This is a vote
for the control and contract model. It is too early to freeze a language.
