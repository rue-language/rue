# Rue, Phase Zero

**A language for agents to write and humans to trust.**

What has to be in a systems language's core? We tried to break several answers
by modeling small programs in Lean, proving their behavior and asking fresh
agents to implement, change and challenge them. This package is self-contained.
It imports Lean's standard library and no prior Rue compiler or language model.

**[Current recommendation](EXTENSION.md)**. A dependency can survive the
operation that created it. Track who may act, what remains owed and which
outcomes a caller may assume. Verify public promises at the provider.
The strongest combined test so far is a pair of stored read leases that
survive producer shutdown, a disjoint write and a partially completed
generic traversal. The client can then release both and reuse the address.

| Start here | What to look for |
| --- | --- |
| [Phase Zero extension](EXTENSION.md) | The four decisions, evidence that changed the proposal, limits and the minimum to carry forward |
| [SSA research and two-byte test](trials/ssa/README.md) | Lexical blocks, continuations, ownership, and what it means to transform a program as data |
| [Extension trials](trials/extension/README.md) | Five blind tasks and two reviews, including a hidden ownership counterexample |
| [First decision and challenge matrix](DECISION.md) | The candidate mathematical core, which alternatives failed, open risks and Phase One proposal |
| [Human review guide](REVIEW.md) | A five-minute example, a negative control, exact theorem names and trust assumptions |
| [First experiment](DESIGN.md) | The original one-cell model, separation logic and motivations |
| [Initial agent evaluations](trials/README.md) | How a review caught a silent flag read during suspension |
| [Borrowed regions and costs](trials/regions.md) | Grants, arbitrary finite interleavings, late replies, shared queues and checker scaling |
| [Local edits and library substitution](trials/composition-results.md) | How one additional fact made a 763-node workaround unnecessary |

## Earlier experiment — one program, three questions

Take a four-byte packet. One worker lends the first pair to a device, suspends
and later requests cancellation. A second worker can change the other pair
while the first is suspended. After the device relinquishes access, run a
nested query on the first byte, then calibrate it.

Three questions require different evidence.

* **May the second worker write?** Only inside its own region. The first
  worker's request to stop does not restore its permission to write.
* **Will adding 64 overflow?** The nested call returns at most 127. The
  checker can use that fact, proved from the body, without a general solver.
* **Is it the right answer?** With a reply of 4, the call returns 2. Adding
  64 gives 66. Halving again before addition is also safe and gives 65.
  [The independent equation](PhaseZero/PacketTrial.lean) distinguishes them.

A possible surface spelling follows. These are design sketches. The executable
programs are the linked Lean terms. There is no parser for this notation.

```rue
fn calibrate(packet: Packet<4>, rounds: Count, io: Ports) -> Packet<4> {
    repeat rounds {
        split packet at 2 as (left, right) {
            let pending = io.left.start!(move left)
            while_suspended pending {
                right.halve!()
                right[0] = 7
            }
            pending.request_stop!()
            left = pending.wait!()
        }
        packet[0] = listen!(io.query, packet[0]) + 64
    }
    return packet
}

fn listen(port: QueryPort, x: Byte) -> Byte where result <= 127 {
    let pending = port.start!(move x)
    suspend
    let sample = finish!(pending)   // handles stop, waits and clears if requested
    return sample / 2
}
```

The [checked version](PhaseZero/PacketTrial.lean) uses explicit park and wake
operations. Each arithmetic commit advances the sample index. [Compose.safe](PhaseZero/Compose.lean)
covers arbitrary accepted combinations of these stages. The proof observes
the output bytes and commit count. [Calls](PhaseZero/Calls.lean) separately
checks the nested calls' instruction traces.

A second program starts with fallible construction and ends with a one-shot
generator.

```rue
fn owners(inputs: Inputs) -> Result<Generator<Owner>, BuildError> {
    let ready = try Buffer.build(inputs, acquire!)
    return Ok(filter(move ready, keep))
}
```

Cancel during construction and the initialized prefix unwinds in reverse.
Cancel after a pull and the remaining owners are released in forward order.
The recipient owns what was transferred. [Handoff.substitute](PhaseZero/Handoff.lean)
proves that a buffer implementation satisfying the representation obligations
preserves those visible effects, including the final release of the reservation.

## Run the evidence

With Lean 4.33.1 and Lake on PATH, from `experiments/phase0` run

```sh
./check.sh
lake exe probe bench
lake exe costs
```

The first command builds, replays the proof package with Lean's kernel, checks
axiom dependencies, and runs the deterministic comparisons. No external
libraries or SMT solver are required. The last two commands measure prepared
checker inputs. Timing is deliberately outside the regression gate.

Look for 53,217 small branch programs, 28 and 36 schedules for the two
borrow trials, 18,504 packet cases and 2,048 counter cases. These are finite
tests. Run `lake exe extension` for the latest examples alone, including 9,653
tree and budget cases. Theorems quantify over the inputs described in the [inventory](REVIEW.md).

Phase Zero concludes with a design recommendation. There is no proof about
all future Rue programs or generated binaries. The next question is whether
one unified syntax and operational semantics can preserve these guarantees
without hiding the interesting work inside trusted primitives.
