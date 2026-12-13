# Initial Phase Zero decision

**Read the [extension](EXTENSION.md) for the current recommendation.**
This first round established the case for local summaries and scoped grants.
The extension adds persistent dependencies, public promises, private
obligations, recursion budgets and a broader control experiment.

**Recommend a small structured calculus of value computations and scoped
resource transfers.** Require a local contract at a boundary. Inside a
block, infer cheap facts. Preserve the facts that a caller needs to check
its own work. Keep permission proofs out of execution when a simulation
justifies their removal.

One experiment on the value of exported facts added 64 to a
returned byte. A callee had already halved it. An agent given only the type
`Byte` could implement a permitted fallback, which gave a different answer.
A reviewer found one exact, 763-node workaround in the full arithmetic
calculus. Its size is not a lower bound. An agent given the additional guarantee `result ≤ 127` needed
a single arithmetic node. [The experiment](trials/composition-results.md)
includes all three terms, the distinguishing input and the proofs.

The conclusion is deliberately narrow. A useful fact at a boundary can
make the caller simpler, faster to check and easier to review. We do not
know which facts will pay for themselves across a large project.

## Proposed semantic core

The following is a research decision for Phase One. Phase Zero supplies
executable fragments and two compositions. There is no theorem here about
every program of a future Rue.

### 1. Values and control

Start with finite integers, truth values, products, tagged alternatives
and named bindings. Use explicit alternatives for recoverable failure.
Provide checked operations with total results and a direct operation when
its precondition follows from local facts. The abstract monitor can refuse
an invalid step. An accepted block must exclude refusal. Neither refusal nor
panic is an ordinary result of an accepted program.

Use sequencing, branching, one scoped loop and named calls. The existing
generic kernel is [Block](PhaseZero/Block.lean). Repeats here are finite.
Products, sums, functions and handlers in the experiments have specialized
representations. Their general surface types and lowering remain decisions
for a later design. Keep return and transfer of control single-use. A
suspended state has an owner and a protocol for termination or cancellation.

### 2. Resources and authority

Write a judgment as

```text
Γ ; Δ  ⊢  b  ⇒  Γ′ ; Δ′  ! E
```

Γ records copyable values and cheap facts. Δ records the grants in scope,
their footprints, current access state and any remaining obligations.
E describes required external operations and their authority. A grant
names a particular origin, a permissible region and a protocol state.
Passing permission can consume or narrow a grant. Disjoint splits can be
recombined when all corresponding obligations return. No arithmetic on a
pointer produces a grant. No operation can silently discard an outstanding
cleanup obligation.

A block's summary describes what a caller may rely on. The caller must
provide the entry grants and account for every exit. Sequential composition
feeds one exit into the next entry. A branch must validate any later action
on **every** possible exit. Retain alternatives locally where needed. A loop
checks preservation of its entry invariant once. A call checks its required
rights and effects. A separate obligation ties its summaries to its body.

A minimal implementation of Γ is an upper bound. A minimal implementation
of Δ is one cell with six access states. A minimal implementation of E is
an outstanding stop query. These were separate executable experiments
until [Compose](PhaseZero/Compose.lean) linked the three for packet processing.
The full judgment above is a proposal for generalizing them.

### 3. Semantics and proof discipline

Use a monitored reference world W, a smaller execution state V, a summary S
and a relation R(S,W,V). If the deterministic checker maps S to T, then
for every permitted initial pair and external input the reference program
must succeed, the executions must agree on the chosen observations, and
R(T,W′,V′) must hold on exit. For a finite block, [Block.sound](PhaseZero/Block.lean)
derives this from primitive, guard and branch-merge obligations. A new
primitive owes these obligations. A new control construct owes a composition
lemma or a semantics-preserving translation into existing constructs.

For disjoint resources, prove an additional locality obligation. The small
separation logic in [Storage](PhaseZero/Storage.lean) makes this precise.
If a local action on a fragment succeeds, adding a disjoint fragment preserves
that action's result and the exact additional fragment. This is enough for
the experiments here. Shared mutable invariants, higher-order store and weak
memory are reasons to revisit a richer logic such as Iris. We took no such
dependency.

The relation must imply agreement on each promised observation. The generic
theorem alone only guarantees that R holds on exit. A weak relation would let
the two programs disagree about their results.

The checked observation must be stated **before** evaluating an implementation.
It can be a returned value, a trace of externally relevant operations, the
contents of memory, the order of releases, or a combination. Two programs
with equal final bytes can still differ in authority, resource lifetime or
visible effects. The [silent poll](PhaseZero/Challenges.lean) illustrates this.
Conversely, a [shared queue](PhaseZero/Batch.lean) can make identical
per-worker code produce different outputs when the wait order changes.

## Challenge matrix

| Question | Evidence and falsifier | Decision |
| --- | --- | --- |
| Panic-free arithmetic | [Numbers](PhaseZero/Numbers.lean) proves monitored natural arithmetic agrees with byte execution. Checking only the first increment at 254 admits a later wrap. | Keep a small deterministic proof rule and an explicit fallible alternative. |
| Mutable loops | The smoothing loop restores a bound for all counts. Starting at zero, even one increment is rejected because it changes the loop entry bound. [Counter proof](PhaseZero/Numbers.lean) gives the exact fallible result. | Keep loop entry invariants. Defer general relational inference and unbounded recursion. |
| Allocation identity | [Storage.retired_forever](PhaseZero/Storage.lean) excludes reuse of an old name. [Challenges.guessed](PhaseZero/Challenges.lean) succeeds with a guessed current generation. | Separate lifetime identity from authority. Do not require runtime generation tags by default. |
| Grant provenance and borrowing | [Grant.origin, partition, confined](PhaseZero/Grant.lean) derive a subrange and its grant from the caller. [Attacks](PhaseZero/SplitTrials.lean) include literals, stale and missing grants, widening, gaps, overlap and unrelated joins. | Use scoped bindings with narrowable exclusive grants. Host issuance remains trusted. |
| Suspension and cancellation | [Split.shuffle and recombine](PhaseZero/Split.lean) cover all finite interleavings of two checked projections. [Premature reuse](PhaseZero/Challenges.lean) admits a write before quiescence. | Separate a stop request from release of access. Preserve a suspended worker's obligations. |
| Independent checking and parallel work | [Batch.commute and Fifo](PhaseZero/Batch.lean) expose slot aliasing and a queue whose result depends on order. [Costs](trials/regions.md) quantifies the cost of joining all worker choices. | Factor independent regions. Check resolved identity and effect independence before allowing reordering. Do not infer concurrency safety from memory disjointness alone. |
| Owning buffers and partial initialization | [Init](PhaseZero/Init.lean) compares nested scopes with a prefix count. A wrong count leaks or refuses. Wrong-order cleanup preserves the error code but changes the trace. | Derive prefix counts for in-order construction with atomic publication. Cleanup order belongs in the contract. |
| Trusted library operations | [Init.Laws](PhaseZero/Init.lean) and [Handoff.substitute](PhaseZero/Handoff.lean) compare an abstract constructor to any implementation satisfying its private invariant, including a consumer after publication. No invariant certifies the three broken variants. | Require a reviewed representation obligation per primitive with explicit assumptions. Defer unchecked source features. |
| One-shot generators | [Yield](PhaseZero/Yield.lean) equates a direct loop and ordinary state machine. [Ticket](PhaseZero/Ticket.lean) rejects stale names. Replaying a copied raw state can duplicate a transfer. | Derive stackless generators from owned state. Keep frame integrity in the interface. Defer escaping continuations. |
| Nested functions | [Calls.expands, safeCall](PhaseZero/Calls.lean) compare separately checked rights contracts to inlining for finite trees. An unchecked signature can hide a transfer. | Check calls from local summaries and verify bodies separately. Revalidate affected users when summaries change. |
| Effects and handlers | [Calls.direct_expand, replay, conflicting_copies](PhaseZero/Calls.lean) test one scoped query, deep reinstatement and a continuation containing a wait. Replaying that wait on one evolving machine fails. Copies can both succeed and disagree. | Keep scoped authority and one-shot control. Derive these built-in handlers. Defer general handler values and multi-shot capture. |
| Who may read a device? | [Poll.withoutPort](PhaseZero/Poll.lean) proves success of the expanded program against an always-refusing poll when admitted without a grant. A masking handler still reads the flag. | Keep effect handling separate from authority. This additional gate covers only polling. |
| Useful composition | [Compose.safe](PhaseZero/Compose.lean) and [PacketTrial.checked](PhaseZero/PacketTrial.lean) connect borrowing, calls, a query, arithmetic and repetition. [Regression.invalidate](PhaseZero/Regression.lean) shows a stale fact admitting a wrap. | Export a small set of justified facts. Attach dependencies to the exact interface promise. |
| Can an agent spot a policy change? | [Initial trials](trials/README.md), [split trials](trials/regions.md) and [composition trials](trials/composition-results.md) involved six early participants, three region participants and two packet authors with one reviewer. They exposed changes that passed weaker checks. Human trust remains unmeasured. | Require an independent policy for an intended answer. Track safety, policy and cost separately. |

## What would change the decision?

The proposed design earns another experiment.
If realistic borrowed frames require global search, if summaries grow
in proportion to callees, if independent effects cannot be expressed
without a whole-program schedule, or if local signatures cause systematic
agent errors, reconsider the primitives. Keep the counterexamples and swap
out the design.

## Phase One proposal

1. Write one executable syntax and small-step semantics for the chosen
   fragment. Include typed operands, declared grants, scope exit and explicit
   failure. Distinguish a suspended state from termination and refusal. State
   observations and assumptions on the environment up front.
2. Generalize the local simulation relation to this syntax. Prove progress
   under the stated environment assumptions, preservation of values, grants
   and pending obligations, frame preservation and agreement after erasure.
   Treat divergence, blocking and cancellation explicitly before adding
   unlimited loops. Test nontrivial witnesses and regressions for each rule.
3. Derive calls, restricted handlers and owning traversal where supported.
   Require replay of the split job, packet and fallible constructor through
   that same syntax. Prove origin and non-duplication at every transfer,
   including across nested calls. Prove or explicitly assume the relationship
   between a logical allocation and physical storage.
4. Repeat the blind trials, including edits by different agent families
   when available. Measure required context, retries, rechecking costs and
   adverse examples. Check that erasing evidence preserves the chosen
   behavior and keeps ordinary calls and non-suspending code inexpensive.

These are proposed exit tests for the next research phase. Production
compiler work, native correctness and integration are separate decisions.
