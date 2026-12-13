# Who owns the error?

Consider a decoder that returns either a song or an error. A song owns tracks. Each track owns notes. On success the caller gets the entire tree. If the last event is broken, every partial allocation must be cleaned up before the caller sees the error.

[The MIDI decoder](examples/diagnostic/midi.ruex) now expresses that contract in its return type.

```rue
pub enum DecodeResult {
    Success(Song),
    InvalidHeader,
    Truncated(u64),
    InvalidTrack(u64),
    TrailingBytes(u64),
    TooLarge(u64),
}
```

A success moves the tracks into a song and the song into the result. An error such as `return DecodeResult::InvalidTrack(i);` leaves cleanup of the partial tracks with the decoder. The [reporter](examples/diagnostic/report.ruex) has to handle all six possibilities. No variant needs a fictitious track or an empty buffer to signal failure.

## Try it

From `experiments/contracts`, choose a new output directory. Use Linux x86-64 with 4 KiB pages and `mincore`, Rust (tested with 1.92.0), a host linker, GNU binutils, coreutils, awk and Lean 4.33.1 with Lake. The script builds and executes local code. It requires no previous Rue compiler, Python or C source generation.

```sh
sh design/native/demo.sh /tmp/rue-enums
cd /tmp/rue-enums
./diagnose < short.mid
./diagnose < malformed.mid
```

Both files are 161 bytes long. The difference is observable even if you never read the decoder.

| Input | Decoder result | Output | Release IDs |
| --- | --- | --- | --- |
| `short.mid` | `Truncated(161)` | 161 | 4 3 2 1 0 |
| `malformed.mid` | `InvalidTrack(5)` | 5 | 5 4 3 2 1 0 |

The first file lacks part of the final chunk. The second has a complete chunk containing a broken event, so the decoder had already allocated the fifth track's notes. Both runs return normally. The [example guide](examples/diagnostic/README.md) lists all results, including the complete song. The demo also runs the original audition program and selects tracks 3 and 5.

## The smallest complete program

[This fixture](formal/payload.ruex) runs both arms. The first arm in the program has tag 1. The first variant in the declaration has tag 0.

```rue
module Payload;

enum Chunk { Data(Buffer<u64>), Missing }

fn count(chunk: Chunk) -> u64 no_panic {
    match move chunk {
        Chunk::Missing => { return 0; }
        Chunk::Data(bytes) => { return bytes.len(); }
    }
}

pub fn main() -> u64 {
    let mut data: Buffer<u64> = [];
    data.push!(42);
    let zero = count(Chunk::Missing);
    return zero + count(Chunk::Data(move data));
}
```

There is one allocation and one release. `count` takes ownership of its argument. The `Data` arm receives the buffer in a new local and computes its length before cleanup. The `Missing` arm has nothing to release. An empty `Data` buffer also returns zero, but it must still release its descriptor.

### Rules

* Declare one or more distinct variants. Each carries zero or one value. Use a struct for multiple fields. Types must already exist. Stored slices, recursive definitions and private payload types leaking through public enums are rejected.
* Qualify constructors and arms with the type name. Use `Chunk::Missing` without parentheses. A payload constructor takes one argument whose type and refinements must meet its declaration.
* An enum is affine if **any** of its variants can own a resource. A named value of that type needs `move`, even when the active tag is empty. This keeps checking independent of which branch produced it. Plain enums copy. A fresh call, constructor or removal can be matched directly.
* `match` is a statement. Every variant must occur exactly once in any order. Each payload gets one immutable binder scoped to its arm. The binder can be read, borrowed or moved. To mutate an owned buffer, move it into a new `let mut` binding. A fresh value may be returned from inside an arm.
* All arms reaching a common continuation must agree on which outer owners remain. An early return cleans up the enclosing scopes. An abort preserves earlier output and completed releases and does no unwinding. A typed error is an ordinary return.
* Only the active payload contributes resources to a drop. Replacing an element destroys the displaced payload. Removing an element transfers it. Owned payloads may themselves contain buffers of enums.
* This version has no guards, catch-all patterns, recursive patterns or `match borrow`. In particular, an owning element borrowed from `slots[i]` cannot be consumed. Use `slots.remove!(i)` when the intent really is to take the value.

## What the demo establishes

1. The Rust compiler emits a [plan](formal/payload.json). The demo compares it byte for byte with the fixture read by Lean. The full review also compares plans and policy evidence from a second frontend.
2. [Enums.lean](formal/Enums.lean) checks constructor transfer, exact arm coverage, consumption on each checked path, selected-arm execution and release of only the active payload. [Payload.lean](formal/Payload.lean) proves the two `count` arms for any live scalar buffer and for `Missing`. It proves the fixture returns 1 and releases allocation 0. Removing cleanup from the data arm makes the independent checker reject the plan.
3. [The installed match](native/proof/Chunk.lean.in) checks 155 bytes of `count` after its argument copy, a separate 29-byte cleanup callback and the relocated buffer destructor, unmapping helper and release prefix. For a valid `Data` descriptor with the same logical length and allocation ID, the model returns that length and releases that ID. `Missing` returns zero without reading a payload. The review changes one byte of the tag comparison and requires Lean to reject the edited file.
4. [The queue proof](native/MEMORY.md) covers a different executable. It connects removal of a track, destruction of its former queue and rescoring the surviving notes. The hardware checks use before and after snapshots, actual release IDs and Linux mapping queries.

Both native models assume the reviewed instruction sequences are reached with valid frames, memory, ownership and resource preconditions. They abstract registers and system services. For `count`, the tag and argument slot are inputs after the prologue, and the result is the word delivered through the caller's result place. General source translation, the whole MIDI application and arbitrary generated destructors remain outside the proof.

## What the evaluations found

The [telemetry trial](native/tests/telemetry.ruex) asks the reverse question. Can an error carry an owned buffer? A corrupt packet returns the original checksum evidence to the caller. A deliberately changed version prints the same numbers and returns the same code, but copies the evidence and allocates a seventh buffer. [The test](native/tests/enum_trial.py) distinguishes the two histories. It covers 402 input streams, 10 invalid sources and 13 altered plans. Matching by borrow would let the program inspect queued statuses before deciding which entries to remove.

A separate [refinement test](native/tests/diagnostics.py) exposes a verifier boundary. Both frontends reject a zero constructor argument for a payload refined to 1 through 10. Change a checked plan's literal from 2 to 0 and retain the old numeric obligations. The ownership check and the separate policy check still succeed, although the interpreter traps on division by zero. Recompiling the source and comparing the plan catches the edit. The Rust emitter accepts source only. A future checker should reconstruct the obligations from their actual operands and control flow.

After the demo, these commands run both evaluations with Python 3.9+ and `cc` from `experiments/contracts`.

```sh
(cd design/formal && lake build)
python3 -m design.native.tests.enum_trial /tmp/rue-enums/ruec
python3 -m design.native.tests.diagnostics /tmp/rue-enums/ruec
```
