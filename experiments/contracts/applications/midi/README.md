# A MIDI timeline in experimental Rue

[events.ruex](events.ruex) reads a binary format-0 Standard MIDI File from stdin. It decodes the entire track into a `Buffer<Frame>`, then writes a CSV timeline in absolute ticks. A malformed final event leaves stdout empty.

## Play through a note by hand

Run these commands from `experiments/contracts` on x86-64 Linux after [rebuilding the compiler](../../README.md#rebuild-the-compiler).

```sh
frontend=/tmp/rue-native/stage3
python3 ruex.py --frontend "$frontend" build applications/midi/events.ruex --backend obj -o /tmp/events
python3 -c 'from applications.midi.sweep import DEMO; import sys; sys.stdout.buffer.write(DEMO)' > /tmp/note.mid
/tmp/events < /tmp/note.mid
```

```csv
tick,channel,event,number,value
0,0,ppqn,0,480
0,0,tempo,0,500000
0,1,on,60,100
480,1,off,60,0
480,0,end,0,0
```

The file sets 480 ticks per quarter note and a tempo of 500,000 microseconds per quarter note. It plays middle C on channel 1 for half a second. The four bytes `83 60 3c 00` advance the clock 480 ticks, reuse the earlier note-on status, and release key 60 with velocity zero.

## Format and limits

* The six-byte header body specifies format 0, one track and a positive ticks-per-quarter-note division. SMPTE timing and additional chunks are unsupported. The track length must match exactly. The native input adapter accepts up to 16 MiB.
* Delta times and payload sizes use one to four groups of seven bits, most significant first, with no redundant leading zero. The last event must be an end-of-track meta event with an empty payload.
* Channel events use channels 1–16 and seven-bit data. Running status persists across channel messages. Meta and system-exclusive events clear it. The columns `number` and `value` give the key and velocity for `on` and `off`, key and amount for `pressure`, or controller and amount for `control`. Program, channel pressure (`touch`) and unsigned pitch wheel position (`bend`) use only `value`.
* Channel 0 carries file information. Tempo requires three bytes and a positive value. Other meta events report the type in `value`. System-exclusive and escape events report the payload length. Those payloads are opaque, so this decoder checks their framing only.
* Status 0 means success, 2 a header or chunk size error, and 3 a malformed track. A runtime or adapter failure can return 1. The 17 functions declare `no_panic`, which checks modeled arithmetic and bounds faults. It provides no guarantee about available memory or successful I/O.

## Why store a frame?

A `Frame` pairs a timestamp and parser state with one tagged event. For example, a note is nested inside `Event.Channel`, a `Voice` and `Command.Key`. The decoder appends one frame per event. Once the final frame is known to be `Meta.End`, the writer borrows the completed slice. It can emit the timeline in order without parsing the track again.

The nine logical words of a frame occupy **26 bytes** in the buffer. The packed slot widths are `[1,1,4,1,1,1,8,8,1]`. The four-byte slot can hold a tempo or a packet length, while two eight-byte slots hold absolute ticks and the next input offset. The native sweep forces the buffer to grow with over 16,000 events.

## What is proved?

```rue
fn bend(a: u8, b: u8) -> Command no_panic
    requires a < 128 requires b < 128
{
    Command.Bend(u16(a) + u16(b) * u16(128))
}
```

Pitch bend sends the low group first. [Bend.lean](Bend.lean) proves that the executable data model evaluates this helper on **every pair of legal bytes** to the checked `Command.Bend` variant without a trap or output. `MIDI.round_trip` proves that splitting any of the 16,384 wheel positions into remainder and quotient by 128 and passing those bytes to the helper recovers the original position.

The proof uses the actual evaluator, including the casts, arithmetic, preconditions and enum payload check. The kernel checks that the model's JSON decoder maps the two reviewed JSON values to the proven function and enum. The sweep compares those exact values to the compiler's checked export. This leaves source extraction, native code generation and the rest of the application outside the theorem.

## Reproduce the checks

Use Lean 4.33.1 with Lake. The first check below exercises the complete file decoder. The second runs the native sweep and replays the proof.

```sh
(cd formal/data && lake build)
python3 formal/data/check_data.py applications/midi/events.ruex --frontend "$frontend" --hex "$(python3 -c 'from applications.midi.sweep import DEMO; print(DEMO.hex())')"
python3 applications/midi/sweep.py --frontend "$frontend" --proof
```

[sweep.py](sweep.py) uses a separate Python reader that consumes octets sequentially. The shared set of 108 examples includes truncations, running-status errors, invalid lengths and ticks above 2³². The native sweep checks the raw status and exact stdout for **11,187 framed cases per backend**, including every single-byte substitution of the demo, all seven channel message families on every channel, and every pitch wheel position. Four CLI cases per backend include a 64 KiB escape and a late truncation after 16,385 notes.

The sweep also compiles a change that ignores the zero-velocity rule. The altered program still passes the safety checker and produces `on` instead of `off` at tick 480. This is an observable error even though every number fits.
