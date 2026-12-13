# How local is a block check?

The first block needs only its body, its parameters and the contracts of
its direct targets. **Where those contracts sit in a list still matters.**
Moving 4,096 disconnected blocks from after the join to just before it
increased the first block's target lookup work from 11 to 4,107 list cells.
The checker still visited exactly two outgoing edges.

Run [Costs.lean](../Costs.lean) from `experiments/phase1` with Lean 4.33.1.

```sh
lake build PhaseOne.Packet PhaseOne.Index
for i in 1 2 3; do lake env lean --run Costs.lean; done
```

## Fan-in and disconnected blocks

A chain of *n* sources carries two distinct rights. Each source can jump
to the join in reverse order. All except the last can also continue to the
next source in original order. The join exits. Extra blocks exit directly
and have no incoming edges. The synthetic checker uses exact parameter
equality and allows success with any output stock.

| Sources | Extra blocks | Edges, all | Target list cells, first / all | First block, µs | Whole region, µs |
| ---: | --- | ---: | ---: | ---: | ---: |
| 8 | none | 16 | 11 / 107 | 7.0 | 57 |
| 64 | none | 128 | 67 / 6,239 | 7.2 | 466 |
| 256 | none | 512 | 259 / 98,687 | 8.6 | 2,352 |
| 1,024 | none | 2,048 | 1,027 / 1,574,399 | 12.7 | 17,028 |
| 8 | 4,096 after join | 4,112 | 11 / 107 | 7.4 | 9,430 |
| 8 | 4,096 before join | 4,112 | 4,107 / 32,875 | 23.7 | 9,617 |

Without padding, [Checker.check](../PhaseOne/Machine.lean) visits *2n*
edges including the exit. Repeated lookup of the last label and the
successive chain labels costs *3n(n+1)/2 − 1* list cells. A table indexed
by label could avoid these walks. The experiment also checks two controls.
A forbidden exit in a disconnected block invalidates only the whole-region
decision. Changing the join's required order invalidates the first block
itself. Reusing a local decision requires tracking those contracts.

## Width and loop count

For one jump carrying *w* distinct rights, [gather](../PhaseOne/Edge.lean)
visits *w(w+1)/2* list cells for either permutation. The additional
`List.Perm` decision uses Lean's `List.isPerm`, which searches and erases.
Identity repeatedly finds the head. Reversal repeatedly finds the tail.
An indexed slot table and a bitmap of used slots could check these
explicit arguments in linear time.

| Rights | Slot list cells | First block, identity, µs | First block, reverse, µs |
| ---: | ---: | ---: | ---: |
| 4 | 10 | 4.2 | 4.4 |
| 16 | 136 | 9.2 | 12.7 |
| 64 | 2,080 | 31.9 | 87.7 |
| 128 | 8,256 | 68.9 | 325.8 |

The [packet](../PhaseOne/Packet.lean) checker sees one graph with 9
blocks, 22 operations, 11 edges and 15 argument slots (74.2 µs). The
host supplies the loop count only at execution. With stop always false,
0, 1, 32 and 256 rounds reached success in 5, 40, 1,125 and 8,965 steps.
The probe checks the final clock and that the last step enters the exit.

## Measurement limits

`first` calls `Checker.body` on the head block and `all` calls
`Checker.check`. All timed cases must pass, so counts follow directly
from the syntax with no short circuit. The two cell columns sum index
plus one per argument lookup and internal target lookup respectively.
They exclude guard reads, permutation tests, equality and instruction
internals. Timings include those costs.

Each invocation warms each case once and prints the median nanoseconds
per check over seven timed batches. The tables give the median of three
invocations on x86-64 Linux. The interpreter, input reference read,
result check and loop overhead are included. Proof checking, construction,
counting and packet execution are outside the timer. Scheduling noise is
visible even across medians (e.g. 8.9–10.2 ms for the last whole region).
Use these timings for qualitative scaling only.
## Follow-up experiment with an array

[Index](../PhaseOne/Index.lean) projects the parameters to an array and
checks straight-line instructions with a monadic fold. `Checker.equivalent`
proves both implementations give the same Boolean for every input. The
`cached` row measures one block with a prepared table. `indexed` includes
table construction and checks the entire graph. The label column counts
linked-list cells for target lookup only, so it is zero for these rows.
Argument lookup and permutation costs remain.

Three more runs under the same protocol gave these medians. These are
paired with a new run of the original implementation in the same process.

| Graph | First, list / cached array (µs) | Whole, list / indexed (ms) |
| --- | ---: | ---: |
| 1,024 sources | 14.4 / 7.0 | 16.67 / 8.06 |
| 4,096 unrelated blocks after the join | 7.7 / 7.5 | 9.73 / 11.01 |
| 4,096 unrelated blocks before the join | 27.5 / 7.8 | 10.46 / 11.08 |

Precomputing an index helps repeated checks of a distant destination.
It can cost more for a whole graph full of exits. The array still needs
a valid association between a label and its contract across edits.
