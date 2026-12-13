# When a track owns its notes

A queue owns a buffer of tracks. Each track owns another buffer. Reading a track should be cheap, taking one should be visible, and a caller should be free to keep a track after the queue dies.

```rue
let n = pending[0].events.len();
ready.push!(pending.remove!(0));
return ready[0].events[0];
```

The read leaves the queue intact. The second line takes the first track, shifts its siblings left and transfers the entire track into `ready`. It neither clones nor releases the events. This is the rule I would keep.

## Check it in two minutes

Start in `experiments/contracts`. [Use the standalone compiler](native/README.md#compile-without-a-proof-build) with Rust and binutils, or follow the reference path below with Python 3.9+ and a C11 compiler.

```sh
python3 -m design run design/examples/handoff.ruex
```

[Handoff](examples/handoff.ruex) queues the notes 60 and 67. Expect result **60**, four created buffers and releases **[2,1,3,0]**. IDs 0 and 1 are the two queues. IDs 2 and 3 contain the notes. Each queue releases its contents before releasing its own storage. The later queue dies first.

Now change the selection in a temporary copy.

```sh
copy=$(mktemp)
sed 's/remove!(0)/remove!(1)/' design/examples/handoff.ruex > "$copy"
python3 -m design run "$copy"
```

Expect **67** and **[3,1,2,0]**. Both programs are ownership-safe. Even if the notes are equal, the release order reveals which one moved.

To check the proofs and both backends, use Lean 4.33.1 with Lake. The full audit uses Linux and GNU linker wrapping.

```sh
python3 -m design.audit
d=design/examples/tracks
python3 -m design run --lean "$d/midi.ruex" "$d/audition.ruex" < "$d/audition.mid"
```

The [five-track example](examples/tracks/README.md) should select **tracks 3 and 5**. It parses a bounded subset of format 1 MIDI, keeps the newest take per channel, and ranks the survivors. It replaces old storage, borrows candidates, moves winners and returns a new list. Changing `b > d` to `b >= d` still returns 2 and releases every buffer, but selects track 4 instead of 5. The audit checks this counterexample against a separate decoder and stable sort.

## Source rules

| Expression | Meaning |
| --- | --- |
| `Buffer<T>` | Own each stored value. Scalars, records and other buffers can be elements. A borrowed slice `[T]` can only appear at a borrowing boundary. |
| `xs[i]` | Copy a copyable value. For an owner, permit a read or reborrow rooted at `xs`. Writing `let t = xs[i];` for an owning track fails. |
| `xs.push!(move t);` | Append the complete owner. A constructor, owning call or removal can supply a fresh value directly. |
| `xs.set!(i, move t);` | Evaluate index and replacement in order. Check bounds, release the old subtree in full, then install the replacement. |
| `xs.remove!(i)` | Check bounds, return the element by value and keep sibling order. The returned owner is now the caller's responsibility. |
| `for t in borrow xs` | Visit in source order. The binding lends access to an owning element for one iteration. The entire source stays reserved. |
| `for t in move xs` | Consume the named buffer even if empty. Each iteration owns one element. It may transfer or return it. Otherwise the element dies at iteration exit. |

Mutations require a named mutable buffer. A borrowed projection reserves its root, including across nested indexing and in either argument order. Moving or mutating another buffer remains legal. To reorder within a buffer, first bind the removed item, then append it. Nested `xs.push!(xs.remove!(0));` conflicts with the outer write. Only whole owners move. Fields of a record are immutable.

Return releases live locals in reverse binding order. A record releases fields in reverse declaration order. A buffer releases the last remaining element first, then works backward and releases its own storage last. Early return from a consuming loop therefore releases any untransferred current item, the unread suffix in reverse order and the source buffer. [Returning the current item](examples/choose.ruex) skips that item. The caller can read it and eventually drops it. A bounds panic aborts without unwinding. Prior output and prior releases remain observable.

`no_panic` permits both traversals because the compiler controls the bound and access. It conservatively rejects direct indexing, removal and replacement. A user may still perform a fallible operation inside an ordinary loop. OOM and external resource limits are outside this contract.

## A filter needs only one branch

```rue
for t in move tracks {
    if t.events[0] < 128 {
        kept.push!(move t);
    }
}
```

The first rule we tried required both arms to leave identical owners live before cleaning up. That rejected this [filter](examples/filter.ruex) because only one arm moves `t`. The revised rule performs the block's cleanup inside each arm of a **final conditional**. At the join, `t` is gone on both paths. This works through nested final conditionals. If another statement follows the conditional, the usual join rule applies. Neither arm can lose an owner needed on the next iteration.

The compiler currently lowers consuming iteration to repeated stable removal at index zero. This can take quadratic time. The observable contract is visit and destruction order. A cursor over the remaining suffix could implement it later.

## What the agents tried

Two independent agents got [one playlist task](trials/playlist/task.txt), a syntax sheet and a prescribed traversal form. They wrote one submission each without running it or consulting the compiler. One borrowed a slice and the other took a buffer. Both first submissions passed. With one agent per form, this gives evidence of usability and no basis for ranking either spelling.

```sh
for mode in borrow move; do
    printf '\003\200\007\377\001\002' | python3 -m design run --lean "design/trials/playlist/$mode.ruex"
done
```

Both print `0, 3, 2, 7` on separate lines and return 2. The program creates all six tracks before playback. Byte 128 mutes a track. Byte 255 ends playback immediately.

| Program | Release IDs | Explanation |
| --- | --- | --- |
| [Borrow](trials/playlist/borrow.ruex) | `6 5 4 3 2 1 0` | The owner retains the whole list until its call returns. |
| [Move](trials/playlist/move.ruex) | `1 2 3 4 6 5 0` | The four visited items die in order, then the two unread items and the list. |
| [Choose](examples/choose.ruex) | `1 6 5 4 3 0 2` | A separate example returns the first high byte. Owner 2 outlives the list. |
| [Filter](examples/filter.ruex) | `2 4 0 6 5 3 1 7` | Another example keeps every low byte. The result list is ID 7. |

## What has been checked

* [Handoff](formal/Handoff.lean) checks decoding and ownership of the [pinned plan](formal/handoff.json) and its index-1 variant. For any two `u64` payloads, the model returns the selected one with the predicted releases and no live buffers. Both concrete entry points have kernel-checked JSON replies. The audit recompiles the sources and compares the plans with the fixtures.
* [Collection operations](formal/Collections.lean) cover indexed reads, bounds traps, stable removal, replacement and transfer. The proofs track the recursive resource IDs of arbitrary elements. Given appropriate live, disjoint owners and a valid index, replacement releases exactly the displaced subtree. The resulting buffer is still safe to drop.
* [Traversal](formal/Traversal.lean) compares cleanup schedules for arbitrary splits and nested values, assuming valid initial owners. Discarding visited elements early gives the same final heap as ordinary cleanup. Returning an element or filtering under an arbitrary predicate preserves every retained resource until the caller releases it. These proofs concern the model's release operations. The link from a particular compiled loop to its schedule is tested.
* [Static checking](formal/OwnershipCheck.lean) invalidates outstanding views after a root changes. A separate review found a forged plan that assigned to a loop index, causing Lean to run three iterations and C only one. The checker now rejects that write. [Raw plans](ownership_cases.py) exercise leaks, extra releases, stale aliases, shifted siblings, branch joins, loop back edges and scope boundaries. A second matrix compares 2,916 loan judgments with independent enumeration of structural paths.
* [Differential tests](collection_audit.py) compare all observable fields, including creation count, release order and abort status. Each of the four traversal programs sees 596 inputs. The [nested stress test](examples/nested/stress.ruex) uses 452 normal and 30 out-of-bounds cases, up to 1,282 logical buffers. The MIDI program sees 278 files, including partial failure inside track five. The audit also runs both queue choices and one MIDI mutation. These are 3,147 program/input comparisons. A linker probe independently counts live native allocations on normal exits.

```sh
python3 -m unittest design.test_design design.test_collections
python3 -m design.audit --lean-only
# After building the model, repeat just the collection checks with GCC sanitizers.
# The probe still counts allocations where the environment lacks LeakSanitizer.
ASAN_OPTIONS=detect_leaks=0:halt_on_error=1 python3 -m design.collection_audit --sanitize
```

The parser, source-to-plan translation, static projection as a whole and generated C remain outside the proofs. The MIDI program as a whole has bounded test evidence. A [separate machine-code proof](native/proof/README.md) covers the comparison, one call site and the candidate scoring loop. The [memory proof](native/MEMORY.md) connects indexing and removal to byte memory and compares a move with the Lean interpreter. Its validity policy and ranking rule are human choices. The most awkward part of the program is reporting errors. It currently uses a zero track number and an empty buffer. An enum that owns its payload would let the success path return real tracks and the failure path return a specific decoding error.
