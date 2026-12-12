# Line-total billing evaluation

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
