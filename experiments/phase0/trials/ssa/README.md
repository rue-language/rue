# Could SSA be Rue's equivalent of Lisp forms?

**Research recommendation.** Try a small, lexically scoped language of
values, computations and named control destinations with arguments. Give
each destination a contract over the **whole incoming transfer**. Let
programs manipulate open fragments of this language as data, with explicit
requirements for what must be supplied to run them. Keep source syntax,
the mathematical object and its efficient in-memory representation separate.

This is a candidate to test against the [Phase Zero results](../../EXTENSION.md).
The [one new Lean probe](Joins.lean) reuses existing operations. It
doesn't implement a calculus, staging system or compiler.

## A two-byte test

A producer closes after issuing two read leases. L protects byte 10 and R
protects byte 20. Return the left byte on true and the right byte on false.
Release both leases and recycle the buffer before returning. A jump binds
all arguments simultaneously. Only one edge runs.

```text
entry(flag, L, R)
    if flag then jump finish(L, R) else jump finish(R, L)

finish(first, second)
    x = read(first)
    drop(first)
    drop(second)
    recycle()
    return x
```

Here is what a program editor, agent or optimizer could get wrong.

| False edge | Ordinary types | Resource check | Required result |
| --- | --- | --- | --- |
| `finish(R,L)` | Fits | Both released | 20 |
| `finish(L,L)` | Fits | Second drop refuses, R outstanding | No result |
| `finish(L,R)` | Fits | Both released | Returns 10, wrong |

Saying that each parameter can be L or R loses a crucial relationship.
For resource safety the tuple must be a permutation of the two live
leases. For the policy the **first** lease must also be the one selected
by the flag. This is a small example where a relation at the edge
can replace storing both complete incoming histories. A linear pair
destructured once can encode the same relationship.

Each edge has two slots with two possible sources each. Of the 16 ways
to wire both edges, 16 have the same ordinary operand types by construction,
four pass the per-edge permutation check, and one passes the policy check.
`observe` and `safety_iff` relate the local test to the actual Phase Zero
monitor. `checked` proves the policy test is necessary and sufficient for
this family over **all pairs of bytes and both flags**, including equal
bytes that hide a bad edit. We observe refusal or a result after recycling.
Order of release is deliberately unobserved. There is no claim about
arbitrary programs, aliases or transformations.

We also tried a small metaprogram. Treat the two lists of arguments as
data and swap the two edges. This preserves the resource check and reverses
the answer. Negate the already computed flag as well and the rewrite is
valid. `invert` proves this for **any** continuation represented as a
function of the argument pair. It receives exactly the same arguments.
This proof does not allow duplicating evaluation of an effectful condition.

Run from `experiments/phase0` with the pinned Lean toolchain.

```sh
lake build PhaseZero.Views
lake env lean trials/ssa/Joins.lean
```

Expect `(16, 4, 1)` and axiom inventories. This standalone probe is outside
the Phase Zero package audit. The [task](task.md) went to one fresh agent
with no conversation history, implementation, execution or retries.
It independently proposed simultaneous permutation checking, both edits
above, and duplication of the block only on mutually exclusive paths with
the same ordered inputs and operations. The investigator encoded and
checked the cases. This is one qualitative observation. It measures
neither human confidence nor general agent performance.

## What deserves to be fundamental?

Consider a **region** as a fragment with one entry and named exits. Here
“region” refers to control flow. It has no implied memory lifetime. A
basic block is one small part of such a fragment. A region can loop
internally and can contain other regions.

| In the semantics | What it buys | What it leaves open |
| --- | --- | --- |
| Values with stable binders, products, alternatives, primitive operations | Substitution for copyable values, a precise evaluation order for computations | Source names, numbering, graph storage, instruction layout |
| Local destinations with typed parameter tuples, branching and tail transfer | A join is a shared destination. A back edge must meet the same contract as initial entry. | Flat CFG versus nested representation in memory, choice of loop syntax |
| A resource context and a rule for framing out independent state | Distinguish names, permissions, dependencies and obligations. Check consumption jointly along each edge. | Which rights are inferred, stored or represented at runtime |
| An operational world with storage, explicit outcomes and observable events | State what refusal, suspension, failure, divergence and success mean. Compare actual executions. | Which target operations erase safely, memory ordering, scheduling |
| Separately verified boundaries | Permit local checking against published promises and explicit assumptions about private state | How much the ordinary checker can prove automatically |

A useful reading of the candidate judgment is “under these facts and rights,
this fragment may perform the specified operations and can transfer to these
destinations, satisfying the contract of whichever one it takes.” Add a
behavioral relation when a caller needs a particular answer. A set of
possible operations cannot state their order or count. A proof about
completed exits alone cannot rule out divergence or permanent suspension.

Three rules matter particularly.

1. **Alternative edges can spend the same incoming right.** Only the
   selected edge takes control. Two operands on the same edge cannot
   each claim that exclusive right. Concurrent branches must split or
   otherwise synchronize access. Matching names alone cannot prove
   disjointness. Distinct read leases may protect overlapping bytes.
2. **A reusable label differs from an owned activation.** A loop may
   enter a block a thousand times. Each entry must establish its contract
   afresh. A particular suspended frame can have a single right to resume
   or cancel. Its captured obligations need a lawful disposition on
   either path. Lexical visibility by itself grants no permission.
3. **Keep common values in scope and account for changed resources.**
   Passing k unchanged values over n edges explicitly would write k × n
   operand occurrences. A lexical binder, a shared context and a frame
   rule can avoid many of those occurrences. The cost of validating
   capture, separation and joins still needs measuring. Ordinary SSA
   permits uses of dominating definitions without threading them through
   each block. A list of resume arguments need not describe a whole
   suspended frame. Count free variables, callers, hidden obligations
   and outstanding effects too.

## Why this combination?

### Control flow and functional languages

[Appel](https://www.cs.princeton.edu/~appel/papers/ssafun.pdf) shows how
SSA of scalar variables corresponds to nested functional bindings.
[Kelsey, ``3–5](https://mumble.net/~kelsey/papers/cps-ssa.ps.gz) gives
translations with a restricted continuation discipline. General escaping
continuations need additional machinery. A direct-style alternative,
[Maurer et al., *Compiling without Continuations*](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/11/join-points-pldi17.pdf),
treats local tail-called join points explicitly. This gives a reason to
avoid forcing every source function into unrestricted continuation-passing
style (CPS). [Levy's call-by-push-value](https://www.cs.bham.ac.uk/~pbl/papers/thesisqmwphd.pdf)
makes a different distinction, between a value and a computation.
Reuse that distinction when deciding what can be duplicated or moved
across an effect. We have no need yet to adopt its full calculus.

**The closest formal starting point** is [Ghalayini and Krishnaswami,
*The Denotational Semantics of SSA*, ``2–5](https://arxiv.org/abs/2411.09347).
Their λSSA has lexically scoped blocks, expressions with effects, and
regions with one entry and multiple possible exits. A region may also
loop forever. Figure 8 is a particularly good starting point. The paper
reports Lean mechanizations of substitution, initiality and a TSO model,
with parts of the denotational argument on paper. Its soundness and
completeness are about an equational theory. They establish no general
ownership or compiler-correctness theorem for Rue.

**The precise mismatch** is in the rules for variables. Ordinary variables
can be ignored or repeated. In `5 the pure fragment supports copying
and discarding. Putting an exclusive grant into that context would inherit
those privileges. Test a separate resource context with a frame rule
and prove substitution again. An operation can be silent and still consume
a right. Effect purity alone cannot authorize duplication.

A real alternative is [Leißa and Griebler, *SSA without Dominance for
Higher-Order Programs*](https://arxiv.org/abs/2604.09961) (2026).
They compute dependencies using free variables and maintain them
incrementally on a mutable graph. [Thorin](https://anydsl.github.io/Thorin.html)
is a practical example of CPS in a graph. These make sense as comparisons
if closures and incremental edits strain lexical nesting. A reachability
test still cannot tell whether a visible resource was consumed.

### Resource flow and authority

- [Wadler on linear types](https://homepages.inf.ed.ac.uk/wadler/papers/linear/linear.ps)
  gives the basis for consuming a value to permit destructive update.
  [Swift Ownership SSA](https://github.com/swiftlang/swift/blob/main/docs/SIL/Ownership.md)
  distinguishes ordinary uses from lifetime-ending uses along paths, with
  explicit treatment of dead ends. [Futhark's alias rules](https://futhark.readthedocs.io/en/latest/language-reference.html#alias-propagation)
  show why an in-place update needs a story about aliases. For Rue every
  permitted failure and cancellation exit must account for the rights it
  inherits.
- [Typed Assembly Language, `2](https://www.cs.cornell.edu/talc/papers/tal-toplas.pdf)
  checks a label's register requirements at each jump. [Crary, Walker
  and Morrisett](https://www.cs.cornell.edu/talc/papers/capabilities.pdf)
  use static region capabilities and preconditions, even for nonlexical
  lifetimes. A label with a contract has substantial precedent.
- [Reynolds on separation logic](https://www.cs.cmu.edu/~jcr/seplogic.pdf)
  and [RustBelt, `5](https://plv.mpi-sws.org/rustbelt/popl18/paper.pdf)
  motivate reasoning about independent state and the validity of borrowing
  abstractions. The earlier [private-state counterexample](../../PhaseZero/Footprint.lean)
  still applies. An explicit graph cannot reveal rights hidden in an
  unmodeled representation.
- [Aeneas](https://arxiv.org/abs/2206.07185) uses a borrow-oriented
  intermediate language and backward functions to recover updates on
  ending borrows. [Ho, Fromherz and Protzenko, ``4–5](https://arxiv.org/abs/2404.02680)
  relate symbolic checking, borrow semantics and pointer execution, and
  address merging symbolic states. This is a close precedent for proving
  the link from local resource checking to actual storage. Reproducing
  that connection for Rue remains open.
- [Tang et al., *Soundly Handling Linearity*](https://arxiv.org/abs/2307.09383)
  show how discarding or replaying a continuation can violate linearity.
  [WasmFX](https://arxiv.org/abs/2308.08347) demonstrates one-shot control
  at a lower level with dynamic enforcement. A [December 2026 evaluation](https://arxiv.org/abs/2612.03634)
  reports tradeoffs between switching support and program transformation
  depending on stack depth and workload. The [isolated Rue example](../../PhaseZero/Transfer.lean)
  lets us eliminate a particular queue. It says little about deep escaping
  stacks or contention.

### Compiler engineering and Lean

[MLIR](https://mlir.llvm.org/docs/LangRef/) and
[Cranelift](https://docs.rs/cranelift-frontend/latest/cranelift_frontend/struct.FunctionBuilder.html)
give working models for block arguments. MLIR's
[conditional branch](https://mlir.llvm.org/docs/Dialects/ControlFlowDialect/#cfcond_br-cfcondbranchop)
even allows both edges to the same block with different arguments.
Its builtin [token](https://mlir.llvm.org/docs/LangRef/#token-type)
permits new uses and forbids forwarding on branch edges. Rue's exclusive
rights would need different rules. [LLVM MemorySSA](https://llvm.org/docs/MemorySSA.html)
tracks possible memory dependencies, with alias analysis to refine them.
A new memory version in that analysis supplies no exclusive access right.

[Lean-MLIR's paper, ``3.3 and 5](https://arxiv.org/abs/2407.03685)
formalizes generic SSA with structured regions and proves peephole rewrite
results, including pure rewrites in an effectful setting. That is a useful
reference for local rewrites. The [λSSA artifact](https://github.com/imbrem/debruijn-ssa/tree/toplas-artifact)
is closer for control. I inspected the papers, repository READMEs and toolchain pins.
I did not build either external development. The λSSA artifact pins Lean
4.13.0-rc3, the [Lean-MLIR checkout](https://github.com/opencompl/lean-mlir)
inspected pins nightly-2025-12-01 and this package uses 4.33.1. Start by
reproducing the relevant lemmas in a small comparison. No dependency has
been selected.

[CompCertSSA](https://compcertssa.gitlabpages.inria.fr/) separates
generating SSA from validating the result. [Vellvm](https://vellvm.github.io/vellvm/)
separates an abstract specification from an executable interpreter proved
to refine it. [Explicit Refinement Types](https://www.cl.cam.ac.uk/~nk480/ert.pdf)
gives a Lean-checked precedent for explicit proof evidence and erasure.
Together they suggest keeping routine checking small, verifying checker
soundness separately, and letting expensive or experimental producers
supply checkable evidence. The cost and completeness of that checker
are still research questions.

## The Lisp idea

[McCarthy](https://www-formal.stanford.edu/jmc/recursive.pdf) showed how
to represent functions as symbolic expressions and interpret those
expressions. Julia offers a direct contemporary comparison. Its
[macros](https://docs.julialang.org/en/v1/manual/metaprogramming/) operate
on expressions while [IRTools](https://fluxml.ai/IRTools.jl/latest/)
exposes blocks, arguments and instructions for programmatic transformation.
SSA alone doesn't give a language that ability. It takes a deliberate
decision to make typed fragments ordinary manipulable data.

I would want a quoted fragment to describe what it expects from its
surroundings, including the exits it can jump to. A template for “release
the lease supplied here” can be used many times. Binding it to a particular
live lease creates a different object. Copying syntax cannot duplicate the
permission needed to execute it. The same idea applies to the editor's own
references into a graph under construction.

- [Racket syntax objects](https://docs.racket-lang.org/reference/syntax-model.html)
  preserve binding information and source locations. Stable binder identity
  matters more than printed names or temporary numbers.
- [Contextual modal type theory](https://www.cs.cmu.edu/~fp/papers/tocl07.pdf)
  gives a language for open terms and substitutions. [MetaOCaml](https://okmij.org/ftp/ML/MetaOCaml.html)
  shows a practical staged approach to scope and type safety. Neither
  reference by itself supplies our proposed resource discipline.
- [MLIR's Transform dialect](https://mlir.llvm.org/docs/Dialects/Transform/)
  describes handles invalidated by editing a target. A Rue agent could
  edit a snapshot and submit a replacement through a checked interface.

Distinguish a source macro creating new behavior, a maintenance edit
preserving advertised contracts and an optimization claiming equivalent
observable behavior. The third owes a stronger argument. Keep source
syntax for formatting, comments, diagnostics and author intent. Expose
the scoped semantic fragment for transformations. Derive an efficient
graph for compiler work. Insisting on a single byte-for-byte representation
for all three would solve no problem demonstrated here.

## Next discriminating experiment

Compare lexical blocks and direct-style functional join points on the
same observations. Use a flat block graph as a translation target.
Require a two-way correspondence for a small fragment, allowing
administrative steps to disappear. Include a loop that changes the
custodian, a callback with hidden state, and cancellation with a pending
release. Compare the amount of evidence an edit must revisit, the work
at a join and the proof burden for capture-avoiding substitution.

Keep the simplest design that preserves the observations and can check the
next block from its declared boundary. Reconsider it if ordinary loops
require enumerating histories, if a supposedly local edit inspects unrelated
bodies, or if making an escaping frame safe requires a hidden global ledger.
This study leaves that choice, the surface language and Phase One open.
