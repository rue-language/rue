# Tree construction and cleanup

[Tree.lean](../PhaseOne/Tree.lean) combines the [recursive copy](../../phase0/PhaseZero/Recursive.lean)
and [stopping initializer](../../phase0/PhaseZero/Init.lean) tests.
A pending visit names a subtree and its logical depth. Block 0 takes the
worklist as a value and one builder as a linear argument. Block 7 takes
a failure and the builder to unwind. Only the latter carries live owners.
A successful return transfers a packed preorder tree with payloads, slot
identities, depths and child bits.

## Evidence

- `checked` checks 14 block signatures and bodies, including 16
  instructions, 18 internal edges and two exits. This cost is independent
  of the input tree. Both loops have a single linear parameter.
- `contract` proves finite execution through the shared `Sem.run` from
  the empty builder for every finite input and budget. The exact exit,
  remaining rights and trace agree with a recursive specification. That
  specification unwinds enclosing scopes and destroys a completed left
  subtree if the right fails. The machine pops one owner per iteration.
  `unwind` proves that each pop succeeds given the saved depth bounds.
  `balanced` proves that failure releases the reverse of the acquired
  slots and success publishes the acquired slots in order.
- `requirement` characterizes the specification at valid starting
  offsets. Construction succeeds exactly when the remaining slots
  cover every node, the available frames cover the height and every
  scripted initializer succeeds.
- `Challenges.different_failures` executes both seven-node, height-four
  [witnesses](../../phase0/PhaseZero/ExtensionTrials.lean) through the
  shared machine with five slots and three frames.

| Tree | First failure (slot, depth) | Release order |
| --- | --- | --- |
| X | Stack (4, 3) | 3, 2, 1, 0 |
| Y | Allocation (5, 2) | 4, 3, 2, 1, 0 |

`Challenges.partial_init` covers any error code or cancellation.
Effects 3, 4 and 5 survive. Slot 2 is freed raw. Owners 1 and 0 are
destroyed in order. The initializer with effect 6 is never started.

## Attacks and scope

| Edit | Shape check | Result |
| --- | --- | --- |
| Omit the builder on the release back edge | Reject | Incomplete linear arguments |
| Release a raw reservation | Reject | Wrong builder stage |
| Exchange the two cleanup targets | Accept | On a leaf with zero budgets, release refuses on step 17 |
| Check slots before stack | Accept | On the same input, reports allocation failure |

The shape checker has no refinement linking the cleanup guard to the
builder contents. The third row rules out deriving progress from that
checker alone. The proof of `simulation` justifies those conditions
directly for this graph. It supplies no generic `Laws` instance. The
fourth row needs a behavioral contract even with a progress proof.

The model assumes fresh monotone slots, immutable input, atomic scripted
initializer results and total destruction at the saved depth. Effects are
inert observations. The frame budget is a logical depth policy, excluding
the host stack, worklist and trace storage. Published owners leave this
model at success. The test does not verify a later destructor at a changed
depth. Traversal uses a linear number of machine steps. Repeated lengths
and list appends can cost quadratic time. Lean proof checking is separate
from both costs.
## Rechecking a changed graph

[Boundary](../PhaseOne/Boundary.lean) proves that no shared instruction
laws admitting the initial state can rescue the shape checker. Publication
itself is allowed on unfinished work. [Paths](../PhaseOne/Paths.lean)
repairs progress with **local edge facts**. In particular, the success
edge of the stack check justifies a depth inequality. The success edge of
the slot check justifies a stock inequality. Both are needed to reserve.
Both legal orders pass. Failure requires the tested budget to be exhausted.
The cleanup branches carry nonempty versus empty builders. The wrong edge
fails for every choice of annotations (`Paths.rejects`).

The rows are finite, caller-supplied proof hints. `Paths.check` compares
their expansion with the actual erased program and checks the target
contracts. `Paths.safe` proves prefix safety under a separate invariant
for this restricted block language. It does not guarantee the chosen
priority. For that stronger promise [`Tree.reuse`](../PhaseOne/Trials.lean)
reuses the original proof for edits with exact code correspondence up
to labels. The cloned guard passes that test. Neither changed priority
nor swapped cleanup passes with the identity map.

[`Bridge.Trees.trees`](../Bridge.lean) compares actual machine execution
with the original Phase Zero builder on shared inputs. All initializer
calls in that comparison are effect-free and successful. The budget can
still cause either failure.
