# Rue, Phase Zero

**A language for agents to write and humans to trust.** This is a clean-room
experiment in choosing a formal core. No compiler, runtime or earlier language
definition is imported. The executable definitions and proofs use Lean 4.33.1
and its standard library.

Start with a design question. **When can I write to a buffer after I ask a device
to stop?** If a late write can still arrive, the right answer is “after the device
has relinquished access.” That gives two different operations, request and wait.
It also gives a way to falsify a proposed language rule.

Here is a possible spelling of one of the programs. Only the [Lean term
`refactor`](PhaseZero/Trials.lean) is executable. Syntax is open.

```rue
fn sample(io: Device, byte: Byte, rounds: Count) -> Byte {
    repeat rounds {
        let pending = io.start!(move byte)
        suspend
        if stop_requested() {
            pending.request_stop!()
        }
        byte = pending.wait!()
        byte = byte / 2
    }
    return byte
}
```

A reply replaces the byte. No reply preserves it. A cancellation request can
still deliver a reply. This variant keeps even a late reply. The pseudocode
combines waking with resumption, the Lean program spells out both. Its final
byte and entire instruction trace have been checked for arbitrary initial bytes,
finite round counts, flags and replies. A different cancellation policy is a
different behavioral specification.

## Read this first

* [What should constitute the core?](DESIGN.md) gives the mathematical model,
  alternatives, rejected rules, assumptions and next tests.
* [Agent trials](trials/README.md) includes the prompts, submitted terms,
  behavior changes, adverse cases and cost measurements.
* [The public rules](PhaseZero/Interface.lean) fit on a page.
  [The counterexamples](PhaseZero/Challenges.lean) give small ways to break
  overly broad claims.

## Reproduce

From `experiments/phase0` with Lean and Lake on PATH, run

```sh
./check.sh
lake exe probe bench
```

The script builds the library and probe, runs `leanchecker PhaseZero`,
checks theorem dependencies with [Audit.lean](Audit.lean), and runs the
[probe](Main.lean). No downloaded libraries or SMT solver are required.
The audit rejects project axioms and theorem dependencies outside
`propext`, `Quot.sound` and `Classical.choice`. Its count includes generated
lemmas. Kernel replay uses the Lean toolchain, and does not independently
validate the model or Lean itself.

Look for **281** acceptances by the exact checker and **287** by the
alternatives checker among **53,217** small programs. The deliberately broken
join accepts one program that fails the operational test. In the missing
reply example, two safe policies give **1** and **0**. For the generator,
the first pull returns **10**, the stale pull fails, and the fresh pull
returns **20**. You can change a term in `Trials.lean`, for example change the
repair's divisor to 3. The operation remains legal. The behavioral proof
should stop building.

## Claims you can inspect

| Question | Mechanized answer | Boundary |
| --- | --- | --- |
| Can a legal program be refused? | [`Block.sound`](PhaseZero/Block.lean), [`safe`](PhaseZero/Device.lean), [`safeAll`](PhaseZero/Flow.lean) relate every accepted tree to an independently executable monitor. | One cell, one outstanding request, one parked computation, bounded repeats. All waits in the model complete. |
| What can disappear at runtime? | The unchecked byte interpreter produces the exact result, round count and instruction trace of an accepted block. [`Ticket.erase`](PhaseZero/Ticket.lean) erases the ticket mechanism for a client passing each next ticket once. | Semantic simulations. No source parser, native code or physical device is verified. |
| Who can affect my memory? | [`Storage.frame`](PhaseZero/Storage.lean) lifts local triples to disjoint heaps. [`Parallel.independent`](PhaseZero/Parallel.lean) proves equality of final heaps in both serial orders of two successful disjoint checked tasks. | Separate private environments. No interleaving, shared I/O ordering or weak memory theorem. |
| Does an old name work after reuse? | `Storage.retired_forever` and `Ticket.no_replay` reject it on every permitted subsequent heap history. | A guessed current name can work. Generation establishes freshness only. |
| Does a suspended generator need primitive continuations? | [`Yielding.simulation`](PhaseZero/Yield.lean) equates a direct filtering loop and a suffix frame, including ordered cleanup. `Ticket.accounted` handles client-supplied requests against one threaded state. | Finite scripts. Per-identity uniqueness requires distinct input identities. Restoring a saved world is outside the client interface. |
| Did an agent implement the intended policy? | [`Trials.endToEnd`, `repaired_byte` and `refactor_checked`](PhaseZero/Trials.lean) specify three policies independently of the checker. | A person still has to agree with the policy. The trace records instructions, not silent branch reads or elapsed time. |

**Recommendation.** Retain the separation between provenance, authority,
and protocol state. Keep the local simulation theorem as the admission
criterion for new primitives. Try ordinary state machines for generators first.
Before settling the core, test an actual borrowed subrange across suspension
and prove where its authority came from.
