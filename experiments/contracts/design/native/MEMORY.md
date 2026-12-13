# Does a removed track survive the queue?

Yes, provided the queue owns its children exclusively and the result has a fresh place to live. There is a subtle reason to test this. After a removal, the **old final slot still contains a pointer**. Following every pointer in the allocation can free a buffer twice. Following only the live prefix gives the right ownership accounting.

## Try the check

Run this in `experiments/contracts` on Linux x86-64 with 4 KiB pages, `mincore` and Rust (tested on 1.92.0), its host linker, GNU binutils, coreutils, awk and Lean 4.33.1 with Lake. Choose a new directory.

```sh
sh design/native/demo.sh /tmp/rue-memory
```

Look for `Replay.checked_lifetime`, the successful kernel replay, a comparison of 2,704 bytes, the hardware checks and `Selected tracks 3 and 5`. No previous Rue compiler, Python or C source generation is required. The hardware probe executes a local build only after checking the expected whole-file digest. The formal checks cover specific instructions in that file.

The [MIDI application](../examples/tracks/audition.ruex) contains this line.

```rue
picks.push!(latest.remove!(pos));
```

The call to `remove!` copies a 24-byte record to a temporary, decrements the length, then shifts the later records one place left. The record contains the track number, the channel and a pointer to a buffer of attacks. It does not copy the attacks.

Consider the [three-track proof fixture](proof/Witness.lean). B and C have identical payloads and different child buffers. Removing A shifts 48 bytes left by 24. The source and destination overlap.

| State | Slot 0 | Slot 1 | Slot 2 | Result | Logical owners |
| --- | --- | --- | --- | --- | --- |
| Before | A | B | C | vacant | A, B, C |
| After | B | C | C (stale) | A | B, C, A |
| After discarding the queue | inaccessible | inaccessible | inaccessible | A | A |

Lean checks that these preconditions can actually hold and rejects the same operation if the destination overlaps A's notes. The general result works at any valid index, including removing the only element or the final element.

## What each proof buys us

| File | Checked claim |
| --- | --- |
| [Memory](proof/Memory.lean) | Little-endian reads and writes, descriptor bounds, capacity, non-overlap and no wrap in the index calculation. The installed 22-byte `at` routine at offset 15659 decodes to an unsigned check, a stride and a data-pointer load. Invalid indices transfer to the trap handler before reading those last two fields. |
| [Borrow](proof/Borrow.lean) | The score loop's reader obtains tick, key and velocity from the three actual words of a live attack. `fetch_ok` connects those bytes to a list element. This removes the earlier assumption that the lookup helper returns the requested record. |
| [Shift](proof/Shift.lean) | Each iteration of `REP MOVSB` reads memory left by the previous write. A forward left shift preserves the original source even with overlap. Missing bytes fault. The proof makes no rollback promise on a memory fault. |
| [Take](proof/Take.lean) | The 51-byte routine at offset 15731 uses the checked address, copies the selected value out, decrements LEN and reloads the count and stride before copying the suffix. The theorem covers every positive slot width with a valid descriptor, a mapped result and non-wrapping ranges. Only the result, eight length bytes and shifted suffix may change. |
| [Transfer](proof/Transfer.lean) | The remaining records have their previous order with one index erased. The selected child and all remaining children are still live. Their descriptor addresses form a permutation of the original owners with no duplicates. The stale final bytes are unchanged and an attempt to index them traps. |
| [Lifetime](proof/Lifetime.lean) | Check the 26-byte call at offset 14328. Its arguments come from RBP minus 24 and 192, and the output starts at RBP minus 272. Invalidate the source descriptor, its allocation and every remaining child's storage. All of the selected track's fields and notes are still readable. |
| [Correspondence](proof/Correspondence.lean) | Under an initial relation linking live addresses to logical IDs at descriptor offset 40, one native removal agrees with [the ownership interpreter](../formal/Collections.lean). Both local bindings match, the logical heap, output and release log are unchanged, and the same IDs are live afterward. A failed bounds check traps in both models. |

## Which pages disappear?

[The replay](proof/Midi.lean.in) checks two versions of the lifetime experiment. `checked_transfer` models reclamation by making the source tree's bytes inaccessible. `checked_lifetime` runs a model of the installed destructor and the page requests it actually issues. Both then read the transferred pointer and compute the same ranking decision for up to 8,192 attacks. The application itself pushes the temporary into another buffer. This composition deliberately destroys the source earlier.

1. [Release](proof/Release.lean) checks 122 bytes of `drop_buffer`, the 18-byte generated Track callback and the five-byte release prefix. The loop decrements the live length, computes the final slot and calls the callback on its address. The callback finds the child descriptor pointer at offset 16. A buffer holding plain attacks skips child traversal.
2. [Destructor](proof/Destructor.lean) proves that each step leaves a valid shorter queue after the child pages disappear. Each nonempty allocation releases capacity times width bytes, then the 48-byte descriptor. An empty buffer with reserved capacity still releases its data. Zero capacity means descriptor only. The user IDs passed to the output routine are exactly the remaining child IDs in reverse order, then the queue ID.
3. [Pages](proof/Pages.lean) checks the 32-byte unmapping helper and rounds each successful request to 4 KiB pages. The mapping count decreases once per call. A failed system call and a counter underflow have different effects. The former leaves those pages in place, the latter reaches the resource handler after they disappear.
4. [Reclaim](proof/Reclaim.lean) proves the requests touch disjoint pages, the remaining tree is gone and the transferred notes survive. The [fixture](proof/Witness.lean) places a hypothetical output 128 bytes past a descriptor's base. It avoids every object but shares a page with that descriptor. Lean accepts the byte-level move precondition and rejects the lifetime precondition.
5. [Correspondence](proof/Correspondence.lean) connects native removal followed by destruction with the actual interpreter instructions. From initially distinct live IDs it proves the old binding disappears, the selected binding is live, and its ID completes the permutation of original owners exactly once.

## Compare with the processor

The [Rust probe](tests/memory.rs) uses the installed machine instructions with their relative offsets preserved. The probe embeds the entire trusted ELF at its original base and compares the embedded bytes with the input file. It creates nine tracks, selects the fourth and captures two memory snapshots around the native call. Each snapshot contains the real addresses, descriptors, output and all capacity bytes of the queue and its nine children. The snapshots stay in a temporary directory.

[Trace.lean](proof/Trace.lean) maps these bytes into the model. [CheckMemory.lean](proof/CheckMemory.lean) decides the same preconditions used by the transfer proof. The checker executes the operation on the first snapshot and compares every byte of the second. It invalidates the source in the model, then scores the result against three incumbents. Six edited snapshots and a forged output address must fail. The compiled checker is an executable test. The separate kernel replay checks the general theorems.

The hardware probe also removes three records from a growing buffer, destroys the source and reads the moved children from the destination. It checks actual release IDs and balanced mappings. Other tests exercise 5,600 removals over ten widths, eight failing accesses against read-only memory, 40,965 score decisions and every one-bit edit to the 99 newly checked instruction bytes. Mutated instructions are never run.

The release run destroys the source immediately after the first removal. [CheckRelease](proof/CheckRelease.lean) checks the initial metadata, distinct IDs, alignment and result placement. The executable model recomputes the source release trace, reads the surviving track, then computes its release. An unrelated empty buffer is released last. Linux `mincore` checks the actual pages before and after the operations. A separate run exercises 280 releases over queue sizes 0, 1, 8, 9 and 257, including a 48-page child allocation. The suite rejects 1,416 one-bit edits of the newly reviewed bytes, three forged release histories and three changed callback pointers.

To repeat the hardware run after the demo, or to check the correspondence between the two Lean projects, use these commands.

```sh
n=design/native
sh "$n/tests/memory.sh" /tmp/rue-memory/audition "$n/proof/.lake/build/bin/rue-memory"
(cd design/formal && lake build)
sh "$n/proof/compare.sh"
```

For the separate [agent-written shipment task](tests/ownership.ruex) run `python3 -m design.native.tests.ownership_trial /tmp/rue-memory/ruec` after both builds. This also needs Python and `cc`. A deliberately wrong queue dispatches the first parcel regardless of the requested index. Rerouting can hide the mistake in both output and return value. The release order still exposes it.

## Where trust remains

* The proof begins with valid descriptors, accessible memory, exclusive child ownership, a fresh output place, separate valid frames and control stack, stable mappings and a clear direction flag. Disjointness is checked within the described tree. The model cannot discover an unrelated owner hidden elsewhere.
* The score model and removal proof use a small x86 semantics for specific instruction sequences. They assume the modeled calling conventions and that execution reaches those sequences. The general compiler, OS, processor, snapshot capture and file I/O are outside the proof.
* The normal destruction proof starts with the descriptor pointer loaded, the reviewed callback addresses, valid distinct page-aligned allocations, enough mappings in a separate counter and successful OS operations. It covers Track and Attack cleanup. It ends at the modeled unmaps and ID output requests. Formatting, actual kernel behavior, frame setup, allocation, growth, replacement, general destructor synthesis and the complete MIDI decoder still rely on tests.
* `mincore` observes selected mappings before and after release. It cannot detect every transient mapping change.
* The link to the interpreter covers removal, failure and the removal-then-drop sequence on corresponding states. It does not establish that the frontend translates every source program correctly. The separate [source-to-machine theorem](proof/README.md) covers canonical four-word decisions. [Owned enums](../ENUMS.md) include a second installed example.
