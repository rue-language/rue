# What changes when a provider changes?

[Packet.lean](../PhaseOne/Packet.lean) runs the four-byte packet task on
the block machine. Rebuild with `lake build PhaseOne.Packet`. All theorem
names below are in `PhaseOne.Packet`.

## One round

The owner splits into left and right pairs. The left worker starts a
transfer and parks. While it is parked, the right worker halves both
bytes and writes 7 to its first byte. The left worker wakes, requests
stop and waits. A late reply may replace either left byte independently.
Only now can the pairs reunite.

The provider polls the stop flag. On stop it returns zero. Otherwise
it halves the sample reply, using the updated first byte if that reply
is absent. The caller adds 64, writes back just the first byte and
advances the clock. These are separate instructions and edges.

| Labels | Entry obligation | Exit |
| --- | --- | --- |
| 0, 1 | Whole allocation | Finish or split and launch |
| 2 | Idle right, parked left | Forward left first |
| 3 | Parked left, idle right | Wait, merge and enter 6 |
| 6, 7, 8 | Whole allocation | Poll and branch, then pass one byte and the allocation to 4 |
| 4 | Byte within the public bound, whole allocation | Calibrate and jump back to 0 |
| 5 | Whole allocation | Return it on success |

Both slot swaps use ordinary simultaneous edge arguments. `premature`
rejects an overlapping write, an early merge, a wrong-side store and a
duplicated initial pair. `orderMatters` changes the wait order of two workers
sharing a queue. For any first two replies x,y, the outputs are (x,y)
and (y,x). Memory disjointness alone cannot justify the rewrite.

## Separate decisions

`review` checks the caller and `publish` checks the provider. Each sees a
table of parameter signatures. `boundary` proves that their conjunction
equals checking the linked program. The provider's arithmetic list can
vary in length without changing that table. `substitute` gives prefix
safety for every published replacement under adequate host authority.
Each arrival at label 4 has a byte satisfying the public upper bound.

| Edit | Evidence |
| --- | --- |
| Replace two halvings by one under public bound 127 | `edits` keeps the addition of 128 safe. On input 255 the result moves from 191 to 255. |
| Weaken the public bound to 191 | The same caller fails review even though the one-halving provider still passes. |
| Assume the private bound 63 and add 192 | `stale` rejects the replacement under that stronger promise. Forcing the invalid link wraps 64 + 192 to zero. |
| Ignore the poll result | `authority` still requires a port. A masked poll leaves a read receipt and no public log. Logging only on stop needs its own budget. |
| Forget the bound and halve again | `calibration` accepts the fallback. A reply of 4 gives 65. The requested computation under the verified bound gives 66. |

## What the proofs cover

`laws` proves the instruction obligations of the generic machine.
`accounts` interprets one whole grant as the two identities tracked by
the shared ledger. `noWrap` uses the machine invariant at an arithmetic
instruction to prove that byte execution agrees with natural arithmetic.
`projection` removes protocol and permission checks while retaining
the tuple shape. `behavior` and `erasedBehavior` prove termination and
the same explicit four-byte equation for the two concrete policies,
arbitrary initial bytes, any finite round count and any host streams.
They include the final clock, FIFO position, poll receipts, wait order,
public log and return slot. Logs are newest first.

This experiment assumes one exclusively controlled allocation, total
host functions, confined late writes and quiescence at wait. The sample
reply is supplied as data. Poll authority controls access to the stop
flag. Parking records a lane state while the rest of the machine runs.
There is no OS scheduler or device progress theorem. The call has a fixed
entry and return label. The provider language has a finite arithmetic
list, two paths and an optional stop log. Reviewing it checks even an
unreachable stop path. General callbacks, variable partitions, recursive
calls and physical aliasing are outside this result.

Checking visits each block once, independently of the round count.
The nine-label table is fixed. Private arithmetic uses slot zero and
each edge exports a fixed-size tuple. Longer private lists increase
provider work linearly for machine-sized constants. Generic list lookup
at a deep slot and checking wide permutations have different costs.
