# Check the source and the installed instructions

The proof boundary is one function called `choose`. You can supply its source and machine bytes separately. There is no requirement to trust how the compiler produced the bytes. You do need to decide whether the source or its independent mathematical law is what you wanted.

## Replay, then try to fool it

Run the [demo](../README.md) first. From `experiments/contracts`, inspect exactly what the demonstration checks.

```sh
d=/tmp/rue-demo
cat "$d/rank.ruex"
objdump -D -b binary -m i386:x86-64 "$d/rank.bin"
readelf -lW "$d/audition"
dd if="$d/audition" bs=1 skip=13270 count=40 status=none |
    od -An -tx1
sh design/native/proof/replay.sh --midi "$d/rank.ruex" "$d/rank.bin" "$d/audition"
```

Expect three independent Lean declarations to be checked and a final `PASS`. Now make ties favor the challenger, leaving the machine code untouched.

```sh
sed 's/b > d/b >= d/' "$d/rank.ruex" > "$d/wrong.ruex"
sh design/native/proof/replay.sh "$d/wrong.ruex" "$d/rank.bin"
```

Expect failure with `function bytes differ from checked source`. If both source and code change together, the generic validator may legitimately accept both. The `--midi` check pins the reviewed policy too. [The tie proof](Examples.lean) distinguishes two safe programs on exactly this edit.

## What can be accepted?

The examples [distance](../examples/distance.ruex), [rank](../examples/rank.ruex) and [pairs](../examples/pairs.ruex) show the entire surface language. Four unsigned 64-bit parameters, all six comparisons between parameters, nested two-way decisions, and a return of a parameter, 0–255 or a checked difference. A difference needs equal operands or a direct ordering fact from an enclosing branch. There is no inferred transitive closure. At most 64 decisions may be nested. Each true branch must fit a forward short jump of at most 127 bytes.

The source file must use exactly the canonical ASCII spelling, including whitespace, module declaration and the test driver. The source theorem covers `choose`. The driver's byte reads and argument preparation are tested separately. The semantics quantify over four **full words**, even though the sample driver supplies only octets.

| Step | Claim to review |
| --- | --- |
| [Source.lean](Source.lean) | `source` spells each tree. `eval` uses natural numbers and fails on underflow. `safe_total` proves a result below `2^64` for every accepted safe tree and inputs satisfying its facts. |
| [X86.lean](X86.lean) | Decode actual machine bytes, registers, flags and forward branches. SUB wraps at 64 bits. A return exposes RAX. Failed decoding and exhausted fuel cannot report a value. |
| [Correct.lean](Correct.lean) | `lower` proves by induction that encoded bytes execute the source result regardless of following bytes. It checks both jump directions, ModR/M operands and displacements. |
| [Validate.lean](Validate.lean) | `validation_sound` connects the original source and proposed code. Parsing proposes a witness. Reprinting must reproduce **every** source byte and encoding must reproduce every function byte. `unique_bytes` excludes any alternate encoding for that source. `installed` and `image_sound` let the rest of the program follow the return. |
| [Examples.lean](Examples.lean) | Three separate mathematical laws state unsigned distance, strict lexicographic ranking and ranking unordered pairs. These say more than translation agreement. |
| [Layout.lean](Layout.lean) | Check the first 232 bytes against the exact ELF64 file header and three program headers for this file length. Require an RX mapping of the whole file at `0x400000`, entry after the function, separate zeroed RW page at `0x20000000` and RW stack declaration. `mapped` proves the entry lies inside the declared code mapping and the mappings are disjoint. |
| [Call.lean](Call.lean) | `compose` combines a decoded call site with a validated leaf. `audition` proves the concrete argument selection, target and result for any initial words at the reviewed MIDI slots. |

## Exact scope of a replay

[replay.sh](replay.sh) takes a private copy of each supplied file. It runs the [compiled validator](Main.lean), extracts literal bytes and invokes Lean on the consumer's own templates. The source file never becomes executable Lean text. [Literals.lean](Literals.lean) reads bytes and file size into literal terms. File I/O, extraction, the correspondence of these terms to the disk snapshot, the proof environment and the suitability of the machine model must be trusted.

1. [Replay.certified](Replay.lean.in) reduces the checks on the actual function and source in Lean. For every initial register state and arbitrary trailing bytes, the accepted function returns the same result as source evaluation within the function's byte length in instruction steps.
2. With an image, [Replay.checked_layout](Layout.lean.in) specializes the header and image checks. The script compares the code to the bytes at file offset 4096. The theorem applies to any image with the measured length, headers and those function bytes.
3. With `--midi`, [Replay.checked_call](Midi.lean.in) additionally checks 40 bytes at file offset `0x33d6` (13270). Four loads take candidate count and sum from RBP minus 152 and 176, then incumbent count and sum from RBP minus 48 and 64. The signed relative call targets offset 4096. The following store writes RAX to RBP minus 184. On return from the sequence the modeled PC is 13310. The other frame words are unchanged. A layout change requires fresh review.

The code model assumes a flat mapping, valid disjoint aligned frame slots, an ordinary call stack with a valid return address, the System V register convention and execution reaching the first load. Nothing proves how those slots were populated, that the continuation uses the answer correctly, or that all calls pass through this site. Other instructions can change while the check succeeds. The result does **not** authenticate a file or license running arbitrary executables. Linux, CPU behavior and the rest of the compiler are outside these theorems.

## Fast checks and proof checks

```sh
cd design/native/proof
sh audit.sh
.lake/build/bin/rue-validate --midi /tmp/rue-demo/rank.ruex /tmp/rue-demo/rank.bin /tmp/rue-demo/audition
```

`audit.sh` builds with Lean 4.33.1, re-reads the fixtures, replays the libraries with `leanchecker` and checks dependencies of 23 named results. Only `propext`, `Quot.sound` and `Classical.choice` are allowed. There are no proof holes or calls to `native_decide`. The fast command runs compiled code and caps source and function files at 1 MiB and images at 4 MiB. Literal replay is deliberately smaller (4,096 source bytes and 512 function bytes) to bound reduction costs. Require a successful Lean run. A failed replay, including running out of resources, gives no certificate.
