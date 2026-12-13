# Phase One research plan

Use **basic blocks with parameters** as the only SSA control representation.
Each terminator supplies one complete argument tuple per edge. The chosen
edge reads all arguments in the old environment and binds them together in
the destination. There is no predecessor register and no φ instruction.
Local instructions bind fresh values in lexical scope. A back edge follows
the same contract as any other jump.

## Observations fixed before the experiments

Distinguish a refused step from an explicit failure, termination, a blocked
or suspended configuration, and a finite prefix of a longer computation.
Observe the actual returned values, origins still held, release and transfer
events, accesses and any policy-relevant order. A resource count alone
cannot detect substituting one identity for another. Do not infer termination
from prefix safety or intended behavior from type safety.

Write a contract for each block. Validate every edge from its source and
the target contract. Check immutable operands against available facts.
For the exclusive obligations delegated across a pure jump, demand exact
coverage on that edge. The same obligation can appear on alternative edges.
Changing the stock requires a separate justified operation. Require an
independent validity condition on the input world and its private resources.

## Evidence to seek

| Experiment | Required observation or attack |
| --- | --- |
| [Two-lease join](../phase0/trials/ssa/README.md) | Both argument orders work. Duplication, loss and out-of-scope sources refuse. A safe reversal violates policy. |
| [Stored views](../phase0/PhaseZero/Stored.lean) | Retained bytes survive producer exit, disjoint edits and callback stop. Account for private state, progress through cleanup and stale reads. |
| [Borrowed regions](../phase0/trials/regions.md) | Disjoint writes, waiting before recombination and interference through shared effects. |
| [Packet](../phase0/trials/composition-results.md) | Distinguish published promises from private inference, and correct calibration from safe fallback. |
| [Recursive resources](../phase0/PhaseZero/Recursive.lean) | Distinguish allocation and stack failure and observe release order on partial construction. |
| [Transfers](../phase0/trials/transfer-notes.md) | Unique custody, no replay, separate authority to poll, cancellation and competing claims. |

For each result record which part follows from the shared calculus, which
assumptions concern primitives or the host, and what remains outside the
proof. Compare local join points and scoped blocks, including capture and
rewrites of an open exit. Track checker cost separately from proof time.
Use independent interface-only and adversarial agent trials with preserved
first attempts. See the [initial decisions](../phase0/EXTENSION.md).
