# Audition the latest takes in a MIDI file

Suppose each MIDI channel represents one instrument and later tracks on the same channel are revised takes. Which two parts should a musician preview first? This example keeps the latest take per channel, then ranks the survivors by attack count and total attack velocity. On exact ties, the channel that appeared first wins.

This is an application policy. The MIDI format itself assigns no meaning to the order of takes.

## Check the native ranking decision

Run `sh design/native/demo.sh /tmp/rue-demo` from `experiments/contracts` on x86-64 Linux with Rust, binutils and Lean 4.33.1. The [standalone compiler](../../native/README.md) builds both modules. A [separate proof](../../native/proof/README.md) connects [the ranking source](../../native/examples/rank.ruex) to its installed instructions and the call in `best`. It also checks the native score loop from a valid borrowed list and two incumbent scores. [Try summing keys instead of velocities](../../native/proof/README.md#reproduce-the-scoring-error). The [memory proof](../../native/MEMORY.md) checks indexed reads and moving the selected track out of its queue. Input decoding and the rest of track selection are covered by tests.

## Run the reference example

From `experiments/contracts` with Python, `cc` and Lean 4.33.1 installed, run

```sh
(cd design/formal && lake build)
d=design/examples/tracks
python3 -m design run --lean "$d/midi.ruex" "$d/audition.ruex" < "$d/audition.mid"
```

[The five-track file](audition.mid) contains a conductor track and four musical parts. [The decoder](midi.ruex) retains only positive-velocity Note On attacks. [The selector](audition.ruex) replaces track 2 with track 5 on channel 2, even though the new take has fewer notes.

The first two output lines are ticks per quarter note (`480`) and the number of selected tracks (`2`). Each row below then appears as seven decimal lines, one value per line.

| Track | Channel | Attacks | Velocity sum | First tick | First key | Last attack tick |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 3 | 1 | 3 | 268 | 0 | 60 | 960 |
| 5 | 2 | 2 | 160 | 0 | 48 | 240 |

Track and channel numbers start at 1. The last tick is the time of the last attack, even if the last release is later. The Rue result is the selected track count, between 0 and 2. A malformed or unsupported file gives result 3 and no printed values. The result and resource trace appear on stderr.

## Follow a transfer

Each `Track` owns a `Buffer<Attack>`. The decoder returns a `Buffer<Track>`. During `for t in move tracks` the loop takes responsibility for one track at a time. Finding a slot borrows the destination while searching. When the search returns, the caller can safely replace or append an owning record.

```rue
for t in move tracks {
    let pos = slot(borrow latest, t.channel);
    if pos == latest.len() {
        latest.push!(move t);
    } else {
        latest.set!(pos, move t);
    }
}
```

Then `best(borrow latest)` traverses the candidates without consuming them. The statement `picks.push!(latest.remove!(pos));` transfers the selected record directly into the shortlist and preserves the order of the other candidates. Returning the shortlist leaves the caller responsible for its buffers.

For the example, the predicted release order is `[2,0,4,1,6,5,3,7]`.

| Released IDs | Reason |
| --- | --- |
| 2 | The replacement on channel 2 releases the old take immediately. |
| 0 | Consuming traversal ends with an empty input buffer. |
| 4, 1, 6 | The selector returns the winners. The unselected track and the silent conductor are released in reverse slot order, then their container. |
| 5, 3, 7 | The caller finishes printing and releases the shortlist, children first. |

The late-error fixture ends inside the last track's third Note On, with a valid outer chunk length. Its error path releases the partial fifth track, the four earlier tracks and their container, followed by the empty error result. Expect `[5,4,3,2,1,0,6]`.

## Check the ranking rule

Try changing `b > d` to `b >= d` in a copy of `audition.ruex`. Both versions pass static checks and return 2. Track 4 now wins the second slot instead of 5. The two takes have identical scores. Only the original preserves the earlier channel's priority.

[The independent Python reference](reference.py) reads chunks with a byte stream, groups by channel using insertion order and applies a stable sort. It also predicts the release sequence, including partial allocation on malformed files. The generated corpus covers all truncation points in the example, malformed events, running status, timing and size boundaries, growth and ranking ties. Use `python3 design/examples/tracks/reference.py` to regenerate the MIDI fixture and `python3 -m design.audit` to compare the model and generated C with the reference.

A [second decoder](../diagnostic/README.md) uses owned enum payloads to distinguish a truncated file from a malformed track. Its output describes all tracks. This audition example keeps the original selection policy and machine layout so the earlier proofs can be replayed.

## Input contract

* Standard MIDI File format 1 with a six-byte header payload, 1–128 consecutive `MTrk` chunks and no trailing bytes. Maximum file size is 8,192 bytes. Timing uses 1–32,767 ticks per quarter note. SMPTE division is unsupported.
* Channel messages accept running status. A meta event clears it. Delta times and meta lengths use canonical one- to four-byte variable-length quantities. Meta payloads are opaque except for the required empty End of Track at the exact end of each chunk. System and SysEx messages are unsupported.
* Each track may contain positive-velocity Note Ons from at most one channel. Other channel events may use any channel. Zero-velocity Note Ons are releases. Tracks with no attacks are grouped under an internal channel code of zero and never selected.
* This is a bounded structural decoder. It does not validate note pairing, interpret sustain, enforce tempo placement, render audio or convert ticks to physical time.
