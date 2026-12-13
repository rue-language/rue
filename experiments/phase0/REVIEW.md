# How to review the claims

Begin with an example where two versions pass safety and disagree. Then
inspect the general theorem. Decide whether its observation captures what
you care about. Every example below uses the package in this directory.

## Five minutes with the packet

Run `./check.sh` with Lean 4.33.1 and Lake on PATH. You should see the
original 53,217-tree sweep, the two region schedules, the packet comparison,
the checked counter and visible constructor traces. The build also checks
the proofs. After building, `lake exe study` runs the new examples alone.

The packet starts at `[0,0,0,0]`. No split transfer delivers a byte. A
second device returns 4 with its stop flag clear. What should be committed?

1. The left pair stays at zero. The right pair is halved and its first
   byte is replaced by 7.
2. The second device replaces the head with 4. Its callee halves that to 2.
3. Adding 64 gives **66**. The fallback halves again and gives **65**.
   Both executions are memory-safe. They implement different policies.

Read the [two policies and independent equation](PhaseZero/PacketTrial.lean)
first. `PacketTrial.checked` states that the full monitored run produces
exactly the corresponding packet for arbitrary finite repetitions. Changing
the callee to return 255 invalidates the signature the caller depends on.
[Regression.invalidate](PhaseZero/Regression.lean) exhibits refusal versus
silent wrap to 63 if the unchecked execution were used anyway.

To ask Lean what is actually quantified, run

```sh
lake env lean --stdin <<'LEAN'
import PhaseZero
open PhaseZero
#check Block.sound
#check Grant.confined
#check Split.shuffle
#check Compose.safe
#check PacketTrial.checked
#check Handoff.substitute
#print axioms PacketTrial.checked
#print axioms Handoff.substitute
#eval Compose.check false 4 (PacketTrial.requested 1)
#eval Compose.check true 4 (PacketTrial.requested 1)
#eval PacketTrial.spec false PacketTrial.fourReply 1 ⟨0,0,0,0,0⟩
LEAN
```

The first checker rejects. The second returns `some 255`, the bound after
commit, which intentionally forgets the head fact. The stronger bound
`127` was needed between call and addition. The packet ends in sample 1.

For a negative control, change only the divisor of the earlier maintenance
program in a temporary file. No tracked files are touched.

```sh
tmp=$(mktemp -d)
sed '/^def repair /,/^def expectedRound /s/\.div 2/.div 3/' \
  PhaseZero/Trials.lean > "$tmp/BadDivisor.lean"
lake env lean "$tmp/BadDivisor.lean"
```

Lean should exit unsuccessfully at the proof of the single-round policy.
The changed divisor is legal. The earlier safety proof still elaborates.

## Proof and trust inventory

The conclusions below are theorems **within** the indicated model. Names
are given relative to their namespace. Predicates on providers, active
contexts and equality of observations are part of each claim.

| Implementation | Checked statement | What the reader still has to accept |
| --- | --- | --- |
| [Block](PhaseZero/Block.lean) | `sound` lifts a local simulation, guard agreement and covering join to every finite accepted tree. | Each instantiation owes those premises. No proof of arbitrary recursion or nontermination. |
| [Device](PhaseZero/Device.lean), [Flow](PhaseZero/Flow.lean) | `safe` and `safeAll` preserve a concrete cell, frame, round and exact reverse instruction log under erasure. | One request, one suspension slot, external reply and flag functions. Wait completes and excludes future writes. Polls are silent. |
| [Storage](PhaseZero/Storage.lean), [Parallel](PhaseZero/Parallel.lean) | `retired_forever` excludes a stale name along permitted transitions. `frame` and `independent` lift local operations to disjoint heaps. | Unbounded generations. No guessing resistance, allocator proof or interleaved weak memory. |
| [Grant](PhaseZero/Grant.lean) | `origin`, `partition` and `confined` require actual grants for writes. `sound` gives normalized output under `Ready`. | Host supplies the context. Every context slot is available to this job. The caller cannot replace the store. The host remains responsible for external aliases. |
| [Lane](PhaseZero/Lane.lean), [Split](PhaseZero/Split.lean), [Batch](PhaseZero/Batch.lean) | `lawful`, `shuffle`, `recombine` and `commute` cover arbitrary finite schedules inside one partition and both serial orders for independent jobs. | Lists model contiguous logical regions. No proof relates a list to physical allocation. Same private response streams are used across schedules. No shared FIFO guarantee. |
| [Numbers](PhaseZero/Numbers.lean) | `sound`, `infallible` and `tryCount_result` relate mathematical execution to byte execution and exact overflow reporting. | Operands are already bytes. Mathematical loop counts, one register and a restricted set of operations. |
| [Calls](PhaseZero/Calls.lean) | `safeCall` works with any final continuation. `direct_expand`, `erased_expand` and `safeClosed` bridge direct, inlined and erased code. | Finite definition trees, built-in deep query handlers, single resumption by construction, no external mutable aliases or first-class resumptions. |
| [Poll](PhaseZero/Poll.lean) | `withoutPort` compiles an admitted closed tree without poll permission to a block that runs even if every poll would refuse. | The base call checker permits any caller to install a handler. `Poll.admit` is a separate conservative host gate, including dead branches. It assumes authority to initiate other I/O. |
| [Compose](PhaseZero/Compose.lean) | `returns` proves a conservative call bound. `safe` gives successful monitored execution, width, final head bound and agreement with the erased packet interpreter. | Stages operate on a positive-width delegated packet. Calls use an isolated cell at the same logical key, assume query permission and recheck attached bodies. Packet delegation is assumed, without an invocation of the grant checker. Queries renew per commit. Only bytes and commit count are observed. |
| [PacketTrial](PhaseZero/PacketTrial.lean) | `checked` proves both agent policies. `Review.same` proves the longer baseline encoding agrees with the direct one. | Four-byte input, specific workflow, total input functions. The intended policy is a human choice. |
| [Init](PhaseZero/Init.lean) | `counted_laws`, `simulation`, `stage` and `unwind` establish ordered partial cleanup for every finite script. | Reserve succeeds. The item constructor owns its own temporary cleanup. Cancellation occurs between calls. Push and count update are atomic. Destructors are total logical events. |
| [Yield](PhaseZero/Yield.lean), [Ticket](PhaseZero/Ticket.lean) | `simulation` and `selection` give exact traces and transfers. `accounted` covers arbitrary successful prefixes with client-supplied names. `erase` requires passing the returned ticket on each pull. | Finite script, fixed pure filter, authoritative state, no client rollback. Distinct initial identities are needed for per-owner uniqueness. |
| [Handoff](PhaseZero/Handoff.lean) | `substitute` covers every implementation satisfying `Init.Laws`. `published` accounts for every published identity through release or transfer. | The free event represents a promised deallocation. There is no machine allocator or lifetime proof for the consumer after transfer. |

## What runs and what is trusted

* [PhaseZero.lean](PhaseZero.lean) is the import root of the proof package.
  [Audit.lean](Audit.lean) inspects its declarations. Replay uses Lean's own
  kernel and the audit admits only standard `propext`, `Quot.sound` and
  `Classical.choice` dependencies. The reported declaration count includes
  generated lemmas. No new proof axioms are needed.
* [Main](Main.lean), [Study](Study.lean) and [Costs](Costs.lean) are drivers
  for demonstrations, finite comparisons and timing. They are outside the
  proof package. Kernel replay does not verify the native Lean compiler
  or benchmark code.
* There is no Rue parser, native translation or device implementation under
  these proofs. The source sketches have no formal elaborator. In particular,
  Lean itself can truncate an out-of-range byte literal. See the tested
  checked-literal function in [Regression](PhaseZero/Regression.lean).
* The formal experiments share selected definitions. The policy equations
  avoid the interpreters they test. Their authors still chose what to observe.
  No proof can decide that a policy captures the user's intent.
