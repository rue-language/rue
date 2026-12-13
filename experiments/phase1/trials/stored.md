# Stored views through a stopping traversal

[Stored.lean](../PhaseOne/Stored.lean) checks seven blocks. The client
has two metadata items, naming leases 7 and 8 on the same prefix. Its
contract reserves private key 9. The concrete callback halves a byte if
it has budget left. On a stop it sends its private supply to a receiver.

| Label | Live rights on entry | Work and successors |
| --- | --- | --- |
| 0 | Ready owner | Issue 7, share with 8, advance, close. Reorder the rights for 1. |
| 1 | 7, 8, closed owner | Write 99 to byte 2, then go to 2. |
| 2 | 7, 8, closed owner | Attempt 7. Pass the reply and both inputs to 3 on conversion or 4 on stop. |
| 3 | 7, 8, closed owner | Attempt 8. Pass both replies and inputs to 5 on conversion or 6 on stop. |
| 4, 5, 6 | 7, 8, closed owner | Read and release 7, then read and release 8. Recycle and return the new owner. Only 5 returns success. |

With one successful poll, input 254 yields 127 and input 240 remains
pending. Both readers fetch byte 1 from the edited buffer and see 20.
The first release occurs before the second read. The stop transfers key
9 and cleanup returns an owner of the replacement data. The two original
input values remain in the return tuple as metadata. The replies record
which items were converted. Those ordinary values confer no access.

## What each proof establishes

- `checked` accepts the graph without a callback body. `laws` discharges
  the instruction obligations for every provider satisfying `Verified`.
  `progress` applies the shared `Laws.fromEntry` to any finite prefix.
  `original` connects each live ticket to either initial prefix byte.
  `retired` rules out reads from the reused generation.
- `reaches` gives an exact execution equation for arbitrary input and
  output types, callback state, events, buffer and metadata. It accounts
  for both stops and full completion. It also holds for an unverified
  callback. `pipeline` composes this equation with prefix safety to
  establish that the final state satisfies the provider invariant and
  the captured and delivered claims account for exactly key 9.
- `Example.sameCount` substitutes captured 7 for 9 while returning 7.
  After 12 transitions the program counter, environment, buffer, event
  log, budget and private count still agree. `Example.cannotLink` derives
  a contradiction from the machine laws at this boundary. This uses
  `Good.separated` on the actual interpreted private state. It rejects
  this implementation even though the graph itself still checks.
- `Example.rejected` changes one cleanup path, the write address, or the
  reserve. The checker rejects a stale read, an outstanding or twice
  dropped lease, overlap with either surviving reader and a collision
  with private stock. It permits an overlapping write once both leases
  end. `Example.unchecked` bypasses checking and sees 99 twice.

## Scope and cost

The pair specializes the [Phase Zero client](../../phase0/PhaseZero/Stored.lean)
to one four-byte allocation, a single issuance round, two-byte prefix,
one reuse and two unrolled attempts. The advance skips a byte without
issuing another grant. No proof here covers arbitrary traversal lengths,
aliasing between allocations or an external writer. The cursor and
generation are linear owner states. The runtime still updates and checks
the list of rights. No erasure theorem removes that administration.

The model assumes trusted interpretations of captured and delivered
rights and inert metadata. A dishonest interpretation can omit an alias.
The Lean callback is total and receives only its private state, a key
name and one payload. Its proof concerns net movement at each boundary.
The graph checker alone cannot establish that proof. Nor does the exit
check specify success policy, return values or log order. Those follow
from the separate execution equation for this graph.

The static pass visits 22 instructions and nine edges across seven
blocks. At most three linear slots and six ordinary slots are live.
Only the static pass checks the write footprint and separation from the
reserve. The list implementation scans rights per operation and can take
quadratic time for duplicate checks in the combined live and private
stock. The checker never traverses a callback body or the execution log.
Execution needs 19 transitions on an immediate stop and 22 otherwise,
including label entry and transfer. Exits absorb extra fuel. These are
machine and checker costs, independent of Lean proof replay time.
## What if the callback lies about its footprint?

[Boundary](../PhaseOne/Boundary.lean) implements the independent reviewer's
stronger attack. Give `steal` an interpretation that always reports [9]
and ignores deliveries. `dishonest` proves the generic provider condition
holds. The actual list at the first return still contains 7 while the caller
owns 7. This is a counterexample to trusting a provider's own projections.

The corrected example accepts only a `Worker`. The host wraps it with
`link` and fixes the meanings of private storage and event delivery.
`rejects` excludes the hostile code while admitting the halving worker.
For every worker meeting that fixed proof obligation, `realKeys` gives
separation of actual live, delivered and private identities at every
prefix. This is a proof obligation on a Lean function. An arbitrary foreign
callback still needs a trusted correspondence to that function.
