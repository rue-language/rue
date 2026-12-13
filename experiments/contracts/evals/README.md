# Behavioral evaluations

## When an error owns the evidence

An agent wrote [a telemetry reassembler](../design/native/tests/telemetry.ruex) against the proposed enum syntax. The first submission ran unchanged. [The trial](../design/native/tests/enum_trial.py) covers 402 streams, including corrections, retractions and 176 single-bit packet edits. It compares both source compilers, Lean, native execution, C and independent predictions. Ten invalid source changes and thirteen altered ownership plans are rejected.

A checksum mismatch returns a buffer with channel, observed checksum and expected checksum. Cloning it preserves the output `1 22 21` and result 4 but increases allocations from six to seven. A different change removes a bounds guard and leaves only the output and releases before the abort. The author wanted to inspect a queued status without taking ownership. See the [language rules](../design/ENUMS.md). One submission does not measure how often other agents would succeed.

## Rerouting a shipment

An agent wrote [a dispatch program](../design/native/tests/ownership.ruex) where each shipment owns two buffers. The [test](../design/native/tests/ownership_trial.py) compares 164 input streams against an independent prediction, Lean, C and native execution. It exercises cancellation, rerouting, growth, index 255 and six bounds failures.

Changing `waiting.remove!(arg)` to `waiting.remove!(0)` dispatches the first shipment regardless of the request. One input shows the wrong delivery order. On another, rerouting hides the error in both the output and the return value. The first four release IDs change from `2 3 4 5` to `4 5 2 3`. A check that counts releases would miss this. [Replay the trial](../design/native/MEMORY.md#compare-with-the-processor).

## Blind decision task

An agent received the four-argument decision grammar and a task to pick the stronger of two channels. Compare the smaller score of each pair first, then the larger score, and award exact ties to channel 1. The agent wrote [its first submission](../design/native/examples/pairs.ruex) without inspecting the compiler or trying the program. The assignment permits either order within each pair.

[The separate mathematical law](../design/native/proof/Examples.lean) uses `min` and `max`. `pairs_rule` proves the submission meets it for every input, and `native_pairs` carries the result to 171 machine bytes. [The review](../design/native/README.md#reproduce-the-evaluation) also compares 16,561 hardware executions with sorting both pairs independently. The agent repeated the tie logic for each possible order. A helper call with its own checked summary would avoid that repetition. One submission is evidence about this task alone.

## Playlist traversal

Compare [borrowed and consuming traversal](../design/COLLECTIONS.md#what-the-agents-tried) on the same playlist. Two independent submissions agree on results. The audit also predicts and checks the different release orders. Try [a MIDI ranking mutation](../design/examples/tracks/README.md#check-the-ranking-rule) that satisfies ownership and returns the correct count while choosing the wrong track.

## Ownership and representation changes

Compare [four independent submissions](../design/trials/README.md) to two tasks, one per transfer rule. Run `python3 -m design.audit` from the parent directory to replay the programs and the deliberate failures.

## Borrowing individual values

[Compare copying and borrowing](loan_cost.md) in emitted x86-64 instructions and CPU time. The [guard-page test](loan_guard.py) runs as part of `python3 review.py --full` from the parent directory.

## Line-total billing

A wholesale catalog prices items from 0 to 2,500 cents and accepts 0 to 99 units per line. Fewer than 10 units cost the unit price times the quantity. At 10 or more units, charge 85% of the subtotal and round once to the nearest cent, with half-cent ties rounded up. Ten five-cent units therefore cost 43 cents. The result must fit within 0 to 247,500 cents, and valid inputs must avoid arithmetic traps.

Run `python3 experiments/contracts/evals/billing.py` from the repository root on x86-64 Linux with `cc` and the usual compiler setup or `RUE` set to a built Rue compiler.

The [implementation](line_total.ruex) multiplies by 85, adds 50 and divides by 100. The [executable spec](expected.ruex) groups the subtotal into 20-cent amounts priced at 17 cents each and handles the remainder explicitly. The [independent model](billing.py) uses Python Decimal with half-up rounding. All three agree on every valid input.

| Program | Native/model mismatches out of 250,100 |
| --- | ---: |
| Reference | 0 |
| Off-by-one discount threshold | 2,500 |
| Wrong discount rate | 224,998 |
| Ties round down | 20,875 |

All three faulty programs pass the static checker and have identical declared interfaces to the reference. The native runner fails the evaluation if the reference disagrees with the model or a mutant escapes detection. The CLI tests also pin the mismatch counts. See [the verification commands](../README.md#two-kinds-of-review).

The true maximum for the reference is 210,375 cents. In the original agent trial the checker lost precision when the subtotal had a name. It could prove that bound only after repeating multiplication inside each branch. The checker now recomputes immutable arithmetic facts after narrowing the quantity. A regression test accepts 210,375 and refuses 210,374. These fixtures keep the original, broader guarantee so that the three mutations still isolate the behavioral gap.

## Outdegree

Run `python3 experiments/contracts/evals/outdegree.py`. The runner wraps the [outdegree sample](../samples/outdegree.ruex) with a function taking six bounded integers. The edge count ranges from zero through two. Both endpoints and the queried task take values from zero through two. The 729 argument tuples cover 273 distinct ordered edge-list and task pairs, including loops and duplicate edges. Unused endpoints in the shorter lists account for repeated cases.

The independent Python model constructs a histogram of edge sources. The program and every mutant ran natively and through the interpreter. Those two executions agreed with each other in every case. All candidates retained the result bound, modeled panic safety and declared interface.

| Implementation | Mismatches against the histogram out of 729 |
| --- | ---: |
| Original | 0 |
| Count destinations | 252 |
| Count sources at or below the task ID | 198 |
| Count sources different from the task | 378 |
| Always return zero | 216 |

A bound can protect downstream allocations while still accepting a function that always returns zero. Only the behavioral test distinguishes that implementation here. Larger graphs remain outside this enumeration.

## Percent decoding

Two agents received the same brief in independent contexts. One wrote an explicit lookup specification for two ASCII hexadecimal digits. The other built a filter that turns percent escapes into bytes. Both could consult the language guide and run the checker. Neither saw the other's code. The brief pinned the function's domain to two bytes and allowed results from 0 through 256, with 256 reserved for invalid pairs.

The first implementation failed checking because a helper subtracted 97 without a lower bound. Adding only the missing 97 through 102 precondition let the checker verify that helper and its callers. The [first decoder](hex_first.ruex) retains that version. It accepts letters in the low digit only when the high digit is lowercase. That loses 16 choices of high digit times 12 low-digit letters. The executable spec found all 192 disagreements, starting with `%0A` where the decoder returned 256 instead of 10.

The implementation agent then received a suggestion to check each digit separately with a bounded invalid marker. Its revision passed the checker on its first attempt. The [revised filter](../samples/unescape.ruex) and [spec](hex_spec.ruex) are formatted for reading with equivalent guards. The spec lists all 22 valid ASCII codes separately. The revised implementation uses arithmetic on three ranges.

Run from `experiments/contracts` after building the frontend described in the [guide](../README.md).

```sh
python3 ruex.py --frontend /tmp/ruex verify evals/hex_first.ruex --against evals/hex_spec.ruex --function decode --oracle
python3 ruex.py --frontend /tmp/ruex verify samples/unescape.ruex --against evals/hex_spec.ruex --function decode --oracle
```

The first exits 3. The second exits 0 after 65,536 comparisons. The native and interpreted results agree on both sides. A separate filter test covers malformed and truncated escapes, mixed case, embedded NUL, literal `+` and all 256 output bytes repeated 1,024 times on x64. This is one trial with a supplied contract and a hint during repair. It cannot estimate general agent success rates or show that both agents interpreted the brief correctly.

## Whole-filter verification

The [specification](unescape_spec.ruex) was written by a separate agent given the byte-level brief and language guide, without access to the implementation or its tests. It keeps a state for ordinary input, a percent sign, or one pending digit. It consumes exactly one input byte per step and uses two ASCII tables. The [implementation](../samples/unescape.ruex) uses arithmetic digit conversion and reads three bytes together when it sees a percent sign.

Run `python3 evals/streams.py` from `experiments/contracts`. The runner creates four temporary variants from the checked sample. All preserve its declared interface and still agree with the scalar specification on all 65,536 pairs. Each stream run uses the eight-byte alphabet `00 25 2b 30 41 47 66 ff` and lengths zero through four. Each native result is checked against independent execution of the same source.

| Program | Differences out of 4,681 | Shortest failing input in hex | Observable difference |
| --- | ---: | --- | --- |
| Original | 0 | — | — |
| Accept a truncated escape | 865 | `25` | Exit 0 instead of 2 |
| Emit a percent sign before reporting an invalid pair | 880 | `25 00 00` | Extra byte `25` on exit 2 |
| Resume at the low digit | 144 | `25 30 30` | Output `00 30` instead of `00` |
| Emit ordinary bytes after the recursive call | 3,421 | `00 2b` | Reversed bytes `2b 00` |

A second sweep includes adjacent escapes by taking lengths zero through six over `%`, `0`, `A` and `f`. It found no difference in 5,461 inputs. The two domains overlap.

```sh
python3 ruex.py --frontend /tmp/ruex verify-stream samples/unescape.ruex \
    --against evals/unescape_spec.ruex --alphabet-hex 25304166 --max-length 6
```

## Cursor proof stress test

Run `python3 evals/lookahead.py`. The [generator](lookahead.py) varies comparison direction, all six operators, branch selection, aliases, offsets, cursor source and which slice is read. Bounds and offsets include both ends of u64. The checker accepted 2,576 of 10,368 programs. Every accepted function ran in the independent interpreter for 25 combinations of two slice lengths and seven scalar indices, including the two largest u64 values. None of the 450,800 calls trapped. The check does not establish that every rejection was necessary or cover all possible slice lengths.

## Buffers and tokenization

Run `python3 evals/buffers.py` and `python3 evals/scanner.py` from `experiments/contracts`. Both take an optional `--frontend /tmp/ruex`.

The [allocation harness](buffers.c) wraps the native allocator at link time and checks live blocks, guards around each block and normal cleanup. The [program generator](buffers.py) also injects failures at initial allocation and during growth. Both failures exited 1. An empty buffer used zero allocations. For 300,001 scalar pushes through a tail-recursive writer the harness saw 17 allocations, 17 frees and 6,291,456 bytes live at peak. A nested case balanced all 16 allocations. Records of widths 1, 2, 3, 7 and 16 words each took 14 allocations and 14 frees for 50,001 elements, with all fields preserved. This does not detect every possible invalid read or cover the host allocator.

The [scanner comparison](scanner.py) runs an independent Python lexer over the source corpus, generated inputs, all byte values and long individual tokens. At the buffer milestone the scanner agreed on 75,086 tokens in 1,057 inputs, including the first error position on 677 invalid inputs. Corpus counts change as programs are added. These checks concern tokenization, including malformed inputs. They say nothing about the correctness of subsequent type checking.

## Typed failure trial

Run `python3 evals/failures.py`. The [driver](failures.py) compares the [division command](../samples/divide.ruex) on x64 and in the independent interpreter with a Python reference using decimal regular expressions and unbounded integers. It compares the full output, including the first bad byte, and the exit status. The domain includes all 19,531 strings of length zero through six over `019/x`, numbers within ten of 2⁶⁴ in either operand, leading zeros and every byte after `1/`. Deduplication leaves 20,118 cases.

| Outcome | Exit | Matching cases |
| --- | ---: | ---: |
| Quotient | 0 | 1,211 |
| Invalid syntax | 2 | 18,559 |
| Overflow | 3 | 154 |
| Zero divisor | 4 | 194 |

All five functions declare `no_panic`. Every error above returned through an enum and reached the program's ordinary output path. The distribution reflects a deliberately adversarial domain. It does not estimate a production error rate. The test covers neither resource exhaustion nor a failing output stream.

The scanner comparison now checks which of three errors the program returned as well as its location. The typed version agreed on all 76,027 tokens over 1,060 inputs including 679 invalid inputs at this milestone.

## Independent line-ending trial

Run `python3 evals/specs.py` from `experiments/contracts`. The [driver](specs.py) checks a [paired implementation and reference](../samples/lines.ruex), changes one side at a time and then tests a weakened domain.

Two fresh agents got the same byte-level brief and the language guide. They worked in separate directories without seeing the other program or its tests. Each pair of CR and LF becomes one LF. Any other CR or LF becomes one LF. Copy every other byte except NUL, which stops processing with exit 2 after emitting the normalized prefix. An immediately preceding CR must produce LF. On EOF exit 0 without appending anything extra.

One agent used lookahead and one used a finite state machine. Both recorded a first attempt before testing. Both final programs were byte-identical to those attempts. The reference is indented inside the specification. The verifier compared all 9,331 strings of length zero through five over `00 0a 0d 41 80 ff`, including every prefix of each tested string. Both native executions agreed with their respective independent interpreter executions. The programs agreed with one another.

| Changed side | Change | Differences | Shortest witness in hex |
| --- | --- | ---: | --- |
| Implementation | Return success on NUL | 5,425 | `00` |
| Implementation | Emit an extra LF after CR LF | 757 | `0d0a` |
| Implementation | Reject non-ASCII bytes | 5,978 | `80` |
| Implementation | Invert the lookahead test | 3,452 | `0d00` |
| Reference | Retain the CR state past an ordinary byte | 444 | `0d410a` |
| Reference | Omit a bare LF | 3,509 | `0a` |

A mismatch establishes a disagreement. It cannot identify which side is right. Both reference changes were first rejected by the pinned digest and then run without a pin to obtain the witnesses.

**The false green.** Remove LF from the alphabet and the extra-LF mutant agrees on all 3,906 remaining cases. Pinning the original `spec_set_sha256` makes this run inconclusive before it executes a case. Even with a pin, an omitted case in the original brief can survive both implementations. One successful pair of agents does not establish a general success rate.

## Native compiler conformance

Run `python3 evals/conformance.py --frontend /tmp/ruex`. The [runner](conformance.py) builds the full native compiler, runs the unit suite and records the unique byte snapshots submitted directly to the seed by the test process. It reruns both the seed and stage 3 on those files, including malformed sources. A crash, missing diagnostic, changed acceptance decision, different JSON contract, different specification boundary or different specialization inventory fails the run. The comparison normalizes local symbol numbering while preserving sharing of native bodies. Rejected inputs may receive different diagnostic wording or a different first error.

For the initial full rebuild all 191 tests passed. The compilers agreed on 418 accepted and 391 rejected inputs. The corpus SHA-256 was `85bb79dee912b98008edec0a53260d56ca4a869ae6a4355f302937e8e7017ff6`. The count is a property of the captured suite, including generated examples. It excludes submissions made from subprocesses that start their own Python interpreter. The comparison does not execute arbitrary captured programs.

[Bootstrap tests](../test_rebuild.py) exercise the native compiler with the seed removed from PATH, check source sensitivity, compare sample behavior with the independent interpreter, reject bad contracts, test panic exit status and run a 300,001-step enum buffer program. Run the following after `rebuild.py` for larger independent sweeps.

```sh
python3 evals/lookahead.py --frontend /tmp/rue-native/stage3
python3 evals/scanner.py --frontend /tmp/rue-native/stage3
python3 evals/buffers.py --frontend /tmp/rue-native/stage3
python3 evals/failures.py --frontend /tmp/rue-native/stage3
python3 evals/specs.py --frontend /tmp/rue-native/stage3
```

The self-built checker accepted 2,576 of 10,368 cursor programs. All 450,800 interpreter calls on accepted programs returned without a trap. The scanner matched 123,560 tokens on 1,087 inputs including 679 errors. The allocation checks, 20,118 division comparisons and six line-ending mutations also reproduced the earlier results. The compiler and seed share the intended language rules, which can themselves be wrong.

## Direct object checks

Run these commands with a rebuilt seed and its native compiler from the [guide](../README.md#rebuild-the-compiler).

```sh
python3 evals/conformance.py --frontend /tmp/ruex --object
python3 evals/products.py --frontend /tmp/rue-native/stage3
python3 evals/lookahead.py --frontend /tmp/rue-native/stage3 --snapshots
python3 applications/evaluate.py --binary /tmp/csvjson --stress
```

The ELF self-build passed 206 tests. The native checker agreed with the seed on 429 accepted and 411 rejected programs. The corpus SHA-256 was `0808e3de0181a3815c01ff290cd2f8733050c697c1c9d4e94e7b4b397b3b8598`. The [object tests](../test_object.py) check deterministic emission without PATH, executable identity, ELF structure and stack permissions, sample behavior, panic output ordering, generic values spanning 17 words, specification transcripts and deliberate compiler defects.

The [product probe](products.py) compiles the verifier's own interval code and exports a scalar test function through both native backends. It checks the error code and both result endpoints against Python integers for 134,404 input pairs per backend. The probe loads generated code into the Python process, so use a trusted compiler and source tree.

The [saved-length sweep](lookahead.py) generated 1,776 new programs. Both compilers accepted 280. Each accepted set completed 49,000 concrete interpreter calls without a trap. The original cursor sweep again completed 450,800 calls. Finite runs can expose unsound acceptances and cannot establish soundness for every program.

Build `/tmp/csvjson` using the [application instructions](../applications/README.md) before running its stress test. The application suite reports actual CLI behavior separately from finite specification sweeps.
