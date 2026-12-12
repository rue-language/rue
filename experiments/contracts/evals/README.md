# Behavioral evaluations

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
