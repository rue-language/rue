# Values, layouts and executable semantics

The small example here has two independent questions. Does a match recover the reading we stored? How many bytes did the buffer use to store it? We can check both without trusting a layout printed by the compiler.

For [scoped loans](LOANS.md), follow a borrowed reading through a call, a field projection and a replacement. The interpreter models the contents read during the call. Separate [address laws](RueData/Handle.lean) describe how generated code locates them.

## Follow one value

[This is the whole program](examples/sample.ruex).

```rue
struct Sample { channel: u8, reading: u16 }
enum Entry { Empty, Ready(Sample), Failed(u32) }

fn latest(item: Entry) -> u16 no_panic {
    let log: [Entry] = [Entry.Empty, item];
    match log[1] {
        Entry.Ready(s) => { s.reading },
        Entry.Failed(code) => { u16(0) },
        Entry.Empty => { u16(0) }
    }
}
```

Run from `experiments/contracts` with Python, Lean 4.33.1 and Lake. Lake uses [the neighboring flow project](../flow/README.md) by relative path.

```sh
python3 formal/data/check_data.py formal/data/examples/sample.ruex \
    --entry latest --args '[["variant","Entry","Ready",["record","Sample",[3,513]]]]'
```

Expect `value` 513, with result bytes `[1,2]` and layouts `[[1,2],[1,4,2]]`. The command runs a Python interpreter and Lean. Changing `log[1]` to `log[0]` in a copy still yields agreement, now on zero. Agreement alone cannot tell us which position to read.

[Sample.lean](RueData/Sample.lean) proves that `latest` returns the supplied reading for **every** channel and reading, and zero for an empty entry or **every** failure code. [Pin.lean](RueData/Pin.lean) proves that decoding a particular JSON value gives exactly that typed program. A build check compares the value with [sample.json](examples/sample.json). [The audit](audit_data.py) compares the source translation with the fixture, then substitutes the wrong index. The changed program fails the correspondence check and loses a reading of 65,535.

## Follow the bytes

A logical slot holds one scalar or one enum tag. By-value calls, returns and ordinary locals use a 64-bit word per slot. Arrays and buffers store an element as a sequence of little-endian slots. A slice borrows that storage. Copying a value out preserves it across later replacement or growth.

1. `bool` and `u8` take one byte, `u16` two, `u32` four and `u64` eight. An interval bound leaves the width unchanged.
2. A struct concatenates its fields' layouts in source order. `Sample` gives `[1,2]`.
3. An enum starts with a one-byte tag numbered from zero in declaration order. Take the maximum width **at each payload slot**, treating absent slots as zero. `Empty` needs no slots, `Ready` needs `[1,2]` and `Failed` needs `[4]`. The resulting `Entry` uses `[1,4,2]`, seven bytes in a collection and three words at a call. Widening zero-extends. Unused payload slots are zeroed.

| Value | Bytes at increasing addresses |
| --- | --- |
| `Entry.Empty` | `00 00 00 00 00 00 00` |
| `Entry.Ready(Sample { channel: u8(3), reading: u16(513) })` | `01 03 00 00 00 01 02` |
| `Entry.Failed(u32(65535))` | `02 ff ff 00 00 00 00` |

Every element of a type uses the same loads and stores, regardless of tag. The cost shows up with opposing shapes such as `[8,1]` and `[1,8]`. The payload occupies 16 bytes even though each alternative by itself needs nine. This layout is minimal **under the fixed slot positions rule**. Other representations can be smaller.

Elements grow towards lower addresses. For a one-past-the-end address `end`, element `i` starts at `end - (i + 1) * stride`. Add the sum of preceding slot widths to find a field. There is no padding between elements. A stack allocation rounds the entire array up to words. This is a private x86-64 representation. Files and foreign interfaces need their own encoding.

## What is checked

| Question | Executable rule and evidence |
| --- | --- |
| Is the program well formed? | [Core](RueData/Core.lean), [builder](RueData/Build.lean), [wire decoder](RueData/Wire.lean) and [typing](RueData/Typing.lean) cover named declarations, projected types, payload binding, exhaustiveness and result types. The audit submits 12 malformed terms directly to Lean. |
| What does it do? | [Eval](RueData/Eval.lean) executes calls, control flow, local stores, output and whole-value collection operations with dynamic checks. [Laws](RueData/Laws.lean) proves properties of projection and variant selection. [The MIDI proof](../../applications/midi/Bend.lean) evaluates the actual pitch-bend helper for arbitrary legal bytes and proves a round trip for all 16,384 positions. |
| Does the representation preserve the value? | [Layout](RueData/Layout.lean) proves the pointwise maximum, that a storable payload fits the overlay, concatenation, zero filling, stride, and recovery of each logical word after successful packing. It also proves separation of distinct in-bounds elements and reads at the modeled addresses. |
| Did the compiler use these bytes? | [The comparison driver](check_data.py) checks the compiler export against a separate parse and compares values, output and packed bytes with Lean. [The heap probe](probe.c) intercepts allocation and release during real native execution, checks guard bytes and copies the contents immediately before release. |

[The copy test](shapes.py) builds 96 programs from a fixed random seed. Each program creates two record types with different combinations of field widths. It puts them inside an enum, then puts the enum in a record and pushes 35 values through a buffer. The expected output comes directly from the initial literals. Lean and Python run the monomorphic program. With `--frontend`, both backends also run a second version that substitutes a generic identity function for the typed copy.

[The packet program](examples/packets.ruex) exercises a 15-byte stride, including a nested tag, a Boolean and a payload that sometimes has no data. It grows through capacities 8, 16 and 32, replaces four elements and reads an earlier copy. The audit compares all 840 allocated bytes across the three releases, including the untouched pattern in spare capacity. It separately checks all 208 bytes of the [MIDI program](../../applications/midi/README.md)'s initial allocation and the resulting CSV. These tests cover both native backends.

The model is monomorphic. It accepts local buffers, borrowed slices, individual loans, Console, loops, calls and scalar interval contracts. It excludes generic functions, `inout`, relative length postconditions and embedded `spec` blocks. The compiler's `data` export caps combined declarations at 1,024. Model evaluation starts with 200,000 steps and depth 512. Resource exhaustion gives no evidence of correctness. The model checks bounds dynamically. The compiler's static `no_panic` analysis, source parsing, translation to machine instructions, allocation and I/O remain outside the proofs.

## Replay and try a broken loop

```sh
python3 formal/data/audit_data.py

# Also check generated code, with a rebuilt self-hosted frontend on x86-64 Linux.
frontend=/tmp/rue-native/stage3
python3 ruex.py --frontend "$frontend" layout formal/data/examples/sample.ruex
python3 ruex.py --frontend "$frontend" data formal/data/examples/sample.ruex
python3 formal/data/audit_data.py --frontend "$frontend"
"$frontend" scan-plan formal/flow/examples/contains_zero.ruex contains_zero | od -An -tx1
```

See the [rebuild instructions](../../README.md#rebuild-the-compiler). With `--frontend`, source comparisons check the compiler's program and layout export. For `main` the driver also executes both native paths. The audit replays `RueData` through `leanchecker` and inspects the axiom dependencies of 51 named theorems, permitting only `propext`, `Classical.choice` and `Quot.sound`.

The last command should give `40 0a 41 07 42 43 00 44 45 00 46`. These 11 bytes implement one recognized short-circuit byte search. [Scan.exact](RueData/Scan.lean) proves membership for any needle and any slice whose length `n` fits in a word, with at least `6*n + 2` machine ticks. `Scan.contains_zero` connects the zero case to the [recognized source function](../flow/examples/contains_zero.ruex) given `10*n + 7` interpreter steps. `check_edit` shows that changing any byte fails validation. Changing the jump target at offset 9 from zero to ten makes `[1,0]` incorrectly return false. The audit checks that counterexample in the kernel. This proof covers that specific bytecode family. General loops and the x86-64 instruction streams remain outside its scope.
