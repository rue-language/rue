# What must survive a boundary?

**Phase Zero recommendation for Rue.** Give a caller a verified contract
for the lifetime of its dependencies, the rights and obligations on each
exit, and the behavior it can rely on. A right can travel with a suspended
computation or a stored value. A name alone tells you none of that.

This extends the [first decision](DECISION.md). We would change its emphasis
on scoped exclusive grants. We now have a concrete reason to support a
dependency that survives the scope of the operation that produced it.
We would also split the proposed effect component into permission to act
and the effects a caller may observe.

## A single test that changed our minds

A producer takes a two-byte view of `[10,20,30,40]`. It grants two clients
independent read access to that same range. It advances and disappears.
The owner writes 99 to byte 2. Both readers must still see 20 at byte 1.

Now store the two leases with some metadata. Give the metadata to a generic
operation that converts one item and stops on the next. Can the caller
preserve both reads, return both permissions and recycle the buffer?

**Yes, under explicit premises.** [Stored.pipeline](PhaseZero/Stored.lean)
proves the result for any finite list and any verified callback meeting the
private resource obligation. Start comparing bytes **after issuance**, with
a valid book and matching data. Every stored lease must already exist at
that point. The surrounding trace must pass the view checker. At traversal
entry the producer must have closed and the inputs must account for every
remaining lease, with no duplicates or overlap with private rights.
The traversal passes no mutable ledger argument. The model relies on the
stated interpretation of rights, including any captured state.

The result includes completed and pending owners. Dropping just the
completed owners leaves a live lease. Copying the first name twice also
fails. `Stored.Example.reusable` discharges the premises for the pair above
with any callback body that passes the concrete publication check.

The distinction between **a local proof** and **a short-lived resource** is
important. The client can reason locally about a dependency that persists
after its producer has gone away. That is the design result. The experiment
does not settle how a programmer expresses the dependency.

## Four decisions

### 1. Preserve the dependency on storage independently of the producer

[Views](PhaseZero/Views.lean) compares two useful promises.

| Representation | After the producer closes | After a write to the viewed byte |
| --- | --- | --- |
| Borrow scoped strictly to the producer | Access ends too early for this client | Outside that borrow's scope |
| Range plus current owner access | A valid range still resolves | Reads the new byte |
| Range with a live read lease | Each independent holder can still read | The write is refused until the last overlapping lease ends |

The first row is a design comparison. The other two execute in Lean.
A whole-allocation freeze would also protect the bytes but would reject
the disjoint write. A stable range, a revocable lookup and a copied snapshot
are different promises. A snapshot alone would not test zero-copy access.

- **Identity** distinguishes two allocations at the same address.
- **Validity** establishes that the range is live and the index fits.
- **Authority** determines which reads, writes, releases and transfers are
  permitted. A retained read right also constrains other writers.

`Views.stable` proves an actual byte result for every in-range index over
arbitrary checked finite traces when the lease is live at both ends.
`retired` rules out its resurrection. `erase` permits a relative lookup on
the resulting data. A range alone does not imply byte stability
(`changed`). A copied name alone cannot keep the lease alive.

This could be expressed with lifetime variables tying a view to the backing
store, a region discipline, or explicit dependencies. A mutable value model
could carry a range and borrow the owner at each access. It would need a
separate stability rule to promise unchanged bytes. We have no evidence
requiring a particular type notation, runtime reference counts or tags.

**Limit and falsifier.** One allocation, unbounded logical names, known
ranges and a trusted whole permission context. The book cannot authenticate
which client submits a drop. It assumes exclusive control of the underlying
data and a match between checked and executed operations. It scans live
leases for a write or drop. Draining many individually can be quadratic.
Reject this representation as a default checker if ordinary stored views
require scanning unrelated clients or whole-program alias search. Test
partitioned contexts and range indexes before committing to it.

### 2. Check polymorphic clients once and publish promises deliberately

[Abstract.substitute](PhaseZero/Abstract.lean) checks a stopping traversal
parametrically over input and output representations, callback state,
resource keys, permissions and event types. The monitor must succeed and
match the erased worker on state, events and result. Successful items
preserve their keys in order. On a stop the **unconverted** current item
and untouched tail remain owed. The callback's state and trace can change
even on that stop. These are semantic parameters in Lean. Rue has no
generic type checker yet.

A reviewer found a counterexample to using return keys as the entire
ownership proof. Return key 7, remember 7 privately and erase an unrelated
private 9. The caller sees the right keys, and even the private count stays
the same. [Footprint.conserve](PhaseZero/Footprint.lean) requires a separate
interpretation of which state and events carry rights. Over a traversal,
the initial rights equal those retained or transferred, with an arbitrary
unrelated frame carried along. Distinct incoming rights remain distinct.
A record of a name can be inert. A delivery to another owner needs a
source. This law covers net movement across callback boundaries. It cannot
see temporary operations, or model new or destroyed rights across a boundary.
The interpretation itself must be justified by a representation invariant.
It cannot expose unmodeled aliases.

**Proposed rule.** The provider declares public promises. A checker can
suggest them. Verify each implementation against the declaration. Infer
stronger facts locally. Callers depend only on the declaration. A weaker
declaration requires rechecking affected callers. [Published](PhaseZero/Published.lean)
implements this split for one poll permission, one possible log and one
byte bound. The earlier packet experiment computed a bound from the
attached body. That still serves as a comparison.

| Edit | Provider check | Client adding 128 with poll permission and no log budget |
| --- | --- | --- |
| Private bound 63 becomes 127, public bound stays 127 | Both pass | Still fits. On input 255 the result changes from 191 to 255. |
| Change public bound to 191 | A private 127 still fits | Reject. The promise now permits 128, which would wrap. |
| Log only when stopping, keep the no-log promise | Reject | A signature-only check would still pass. Linking requires the provider proof. |

A client adding 192 cannot rely on the private 63. The replacement can
produce 64 and wrap to zero. Exact answers require a separate behavioral
contract. Richer refinements could express one. The range experiment
doesn't justify requiring general theorem search in everyday checking.

[Width.selector](PhaseZero/Width.lean) composes two providers behind a pure
choice, using the union of requirements and the larger bound. The three
fields stay fixed under repeated composition in this restricted family.
`Width.distinguish` shows the opposing constraint. If every subset of n
independent permissions is expressible and every caller subset must be
answered exactly from the summary alone, the encoding must distinguish all
2^n subsets. This needs n bits in a fixed-width code. It does **not** require
enumerating the subsets. A bit set suffices. Measure the number of
independent caller-visible distinctions as well as body size.

**Limit and falsifier.** The generic obligations are Lean proofs. Only the
restricted provider has an automatic checker. Revisit the boundary if
common uses require repeated body inspection or summaries that grow with
private call depth even at fixed observable requirements. Broader callbacks
that lend from an input, suspend, allocate or change the key relation
need new contracts.

### 3. Include the resources needed to discharge an obligation

[Recursive](PhaseZero/Recursive.lean) compares checked recursive copying
with an independent flat list of allocation requests. `contract` proves
agreement on any finite binary tree, including starting inside another
operation. Failed construction releases exactly the acquired prefix in
reverse, even if the right child fails after completing a left subtree.
No implicit unwind or failed cleanup is needed under the stated budgets.

Two numbers, node count and height, decide success exactly (`summary`).
They cannot determine the first failure (`Challenges.cannot_predict`).
An independent agent found this second pair of trees. Both have seven
nodes and height four. Give each five slots and three frames.

| Tree | First failure | Releases in order |
| --- | --- | --- |
| X | Stack at slot 4, depth 3 | 3, 2, 1, 0 |
| Y | Allocation at slot 5, depth 2 | 4, 3, 2, 1, 0 |

[Exact shapes and proof](PhaseZero/ExtensionTrials.lean). Returning just
“insufficient resources” would permit a cheaper test but changes the
observable contract. Even a successfully returned tree carries a future
cost. `cleanup` proves that this destructor needs the height in available
frames. A one-node tree copied with one frame cannot be destroyed with
that same limit from one frame deeper.

**Limit and falsifier.** Empty children cost nothing, stack is checked
first, slots are fresh and monotone, and destructors are total and
allocation-free. A summary visits each node once with two natural counters.
The executable specification's lists can cost quadratic time. The proof
models logical budgets, excluding Lean's own stack and trace storage.
It covers structural recursion, with no general termination or physical
stack theorem. A constant-space destructor could change the required
budget. If cleanup can fail or block, the obligation must specify what
happens then. Do not assume recursive destruction is universally free.

### 4. Share custody across control transfers and keep distinct permissions

[Transfer.history](PhaseZero/Transfer.lean) follows any finite sequence of
requests, including rejected ones. Each initially distinct job has exactly
one live custodian or one recorded discharge. A call saves its caller,
suspension delegates a reply, and only the queue head can be claimed. A consumed key cannot be replayed, even when the same actor
gets the same job again. The right to answer does not confer permission to
read a device. `no_read` shows independence from the sample function in
histories without read events.

`Series.erase` lets a repeated call with one designated handler reduce to
a direct fold over answers. This covers direct parking and an otherwise
idle queue. The queued route requires permission to claim. Any poll in
the script requires read permission, even after cancellation. It preserves
reads and final completion or cancellation. With
competing claimants the simplification fails. One ordering cancels job 7,
another reads true and finishes. Both account for the job exactly once.

**Limit and falsifier.** Authenticated actors, protected state, atomic
requests, nonwrapping epochs, one obligation per job and no outstanding
external writer on cancellation. The monitor scans active jobs and keeps
a receipt for each accepted request. Only the isolated translation erases
administration. A worker can hold a job forever. The proof gives safety,
with no fairness, weak-memory, lock-free implementation or eventual cleanup
claim. Saved frames with independent resources or an in-flight writer would
invalidate immediate whole-job cancellation. [Protocol details](trials/transfer-notes.md).

## Minimal commitments for Phase One

| Put in the foundation | Derive or leave open |
| --- | --- |
| Values and explicit outcomes. Declare the observations of each boundary. | Surface spelling, exact refinement language and inference conveniences. |
| Distinct origins, live dependencies and access rights. Track obligations through all exits, including private state and outgoing transfers. | Lifetime syntax, physical layouts, grant representation, alias algorithms and general shared mutable storage. |
| Verified public contracts with a substitution principle and a rule for framing out unrelated resources. | Concrete generics syntax, separate compilation format and cache protocol. |
| Explicit failure at finite resource boundaries and the means to finish cleanup. | Default allocation strategy, recursion policy and implementation of destructors. |
| One current custodian for each exclusive obligation. Separate control, permission and visible effects. | First-class continuations, coroutine primitives, handler syntax, scheduler and memory model. |

These are requirements on the next semantics. A single general theorem
joining all four experiments remains open. The first test of such a
calculus should be whether it can **derive** the stored-view client from
local rules, preserve the same observations, and reject the hidden-rights
counterexample. Retain the earlier packet, split job and failure tests.
No surface language, compiler or integration change is part of this decision.

[Run and inspect the evidence](REVIEW.md) ·
[Agent tasks and independent audits](trials/extension/README.md)
