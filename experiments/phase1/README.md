# Rue Phase One

[Research plan and acceptance tests](PLAN.md) ·
[Phase Zero evidence](../phase0/EXTENSION.md) ·
[SSA investigation](../phase0/trials/ssa/README.md)

## First milestone — basic blocks with arguments

Each block declares parameters. A jump supplies their arguments together.
For example, these two edges lead to exactly the same block.

```text
entry(flag, byte | A, B, C)
    if flag
        jump use(byte, byte | C, A, B)
    else
        jump use(byte, byte | B, C, A)
```

Here the bar separates ordinary values from active linear slots. The byte
may be copied. Each edge must forward each linear slot once, in any order
the destination permits. Exactly one edge runs. A back edge exchanging
`(a,b)` binds `(b,a)` simultaneously. All sources refer to the old
environment. No φ instructions or predecessor identifiers are needed.

- [Edge](PhaseOne/Edge.lean) defines checking and binding. `Args.sound`
  lifts static slot selection into the related runtime environment. A
  pure edge preserves the multiset of actual linear identities. Initial
  distinctness, when needed, is a separate condition. Distinct slots
  alone cannot rule out hidden aliases in the input.
- [Blocks](PhaseOne/Blocks.lean) defines the syntax. `Term.sound` proves
  that a justified guard and an accepted terminator select a destination
  satisfying its declared contract, preserving the static-to-runtime
  relation and all linear items. `Term.invert` swaps the edges and negates
  the computed condition for an arbitrary continuation.
- [EdgeTrials](PhaseOne/EdgeTrials.lean) checks the example and a self
  edge. It also rejects missing, duplicated or invalid operands, the wrong
  value type, and an unknown destination. An equally well-typed edit to
  the false edge changes the first resource from B to C.

Run `./check.sh` here with the pinned Lean toolchain. This builds the
package, replays the proofs and audits theorem dependencies.

The [first local task](trials/edge.md) had one fresh agent, one prompt
and one unaided submission, recorded as `submitted`. It gave the correct
terminator and identified the false-branch counterexample. The investigator
added the policy proof and negative cases. This is a qualitative probe.

This first result covers a single transfer. It assumes a justified guard
and a supplied test of the destination contract. Whole-program progress,
storage semantics and the rest of the plan remain open.
