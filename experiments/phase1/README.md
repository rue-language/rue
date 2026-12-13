# Rue Phase One · a resource-aware SSA experiment

**Can an agent change a small piece of a systems program, check it
locally and show a person exactly what stayed true?** This is the
executable Lean 4 experiment on `experiment/panic-contracts`.

Start with [what broke and what we should keep](DECISION.md).
The [evidence ledger](COVERAGE.md) lists the actual claims, assumptions
and remaining gaps. The [plan](PLAN.md) records the observations we
chose in advance. [Independent trials](trials/README.md) include the
counterexamples that changed the design.

## Read a program in a minute

```text
entry(flag | L, R)
    if flag then jump finish(L, R) else jump finish(R, L)

finish(first, second)
    x = read(first)
    release(first)
    release(second)
    recycle()
    return x
```

This is explanatory notation for the [actual two blocks](PhaseOne/Join.lean).
L and R are distinct permissions to read the left and right bytes. The bar
separates copyable data from linear arguments. Every jump supplies all the
destination's parameters. It reads every argument in the old scope before
binding any in the new one. No φ instructions or predecessor register.
A loop is a jump to an earlier label with the same obligations.

Put 10 on the left and 20 on the right. Change the **false** edge.

| Arguments to finish | Safety check | Result on false |
| --- | --- | --- |
| R, L | Pass | 20, the requested answer |
| L, L | Refuse | R lost and L duplicated |
| L, R | Pass | 10, the wrong answer |

The checker can establish safety for an edit without establishing intent.
`Lease.policy_iff` proves the intended wiring is the only one that works
for **every** byte pair and both flags. An optimizer can use a separate
[validated edit](PhaseOne/Edit.lean) to copy a block while preserving its
behavior. An agent implementing a new policy needs a new specification.

## Run it

From `experiments/phase1` with Lean and Lake 4.33.1 on PATH, run

```sh
./check.sh
./compare.sh
```

`check.sh` builds the library, replays its modules with Lean's kernel
checker, audits loaded theorem dependencies, checks that every Lean file
in `PhaseOne/` is included and runs [Demo.lean](Demo.lean). The audit
rejects declared axioms in the library and permits only `propext`,
`Classical.choice` and `Quot.sound` as theorem dependencies. The count
includes generated lemmas. This uses the trusted Lean toolchain.

`compare.sh` builds the relevant modules of the sibling Phase Zero package,
checks and replays [Bridge.lean](Bridge.lean) and audits both correspondence
proofs. Neither library depends on the other. To replay the entire earlier
suite, run `(cd ../phase0 && ./check.sh && lake env lean trials/ssa/Joins.lean)`.

After building, the shortest tour is `lake env lean --run Demo.lean`.
It executes the cases below and stops on a failed check.

| Look for | Why it matters |
| --- | --- |
| 16 wirings, four safe, one correct | Linear arguments constrain ownership. The policy constrains order. |
| Two reads of 20 and an attempted duplicate 7 | Stored dependencies survive producer exit. Check private state too. |
| 66 and 65 | An extra halving is safe and changes calibration. |
| Stack at slot 4, allocation at slot 5 | Same tree size and height, different first failure and reverse cleanup. |
| Shape check true, branch check false | A broken release loop would otherwise refuse on step 17. |
| Cancel and release versus read and finish | Which queue claimant wins is observable. |

## Challenge the proof

Here is a small executable change. Keep the types, arity and number of
uses unchanged. Ask for the result of the false branch on different data.

```sh
lake env lean --stdin <<'LEAN'
import PhaseOne
open PhaseOne Lease
#eval checker.indexed (program true false true false)
#eval observe true false true false false 34 91
#eval observe true false false true false 34 91
#check policy_iff
#check Laws.safe
#check SSA.frame
#check Stored.Example.realKeys
#check Tree.noShapeProof
#check Tree.Paths.safe
#check Tree.reuse
#print axioms Packet.erasedBehavior
LEAN
```

Expect `true`, `some 34`, `some 91`. Try a repeated linear input and
the first answer changes to `false`. For example use `program true false
true true`. The safety theorem requires a checked region, a valid state
and an instruction proof. The tree example shows why all three matter.

## Find the actual rules

1. [Edge](PhaseOne/Edge.lean) and [Blocks](PhaseOne/Blocks.lean) define
   lexical slots, linear argument checks, branches and explicit exits.
2. [Machine](PhaseOne/Machine.lean) defines the checker, erased code and
   small steps. [Safety](PhaseOne/Safety.lean) gives the invariant at
   each program point. [Core](PhaseOne/Core.lean) collects the instruction
   proof obligations and concrete instances.
3. Walk through [stored leases](trials/stored.md), the [packet loop](trials/packet.md),
   [tree copy](trials/tree.md) or [suspended jobs](trials/jobs.md).
   [Checking cost](trials/cost.md) gives the reproducible scaling probe.

This is a research calculus. There is no Rue parser, production compiler,
native code proof, SMT dependency or integration with trunk in this phase.
