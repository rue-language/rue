# A calendar with a replaceable leap-year rule

**What should this program do?** Given three unsigned 64-bit integers, count the days since the start of year 1, including the date itself. Use the Gregorian rules throughout years 1 to 9999, even before their historical adoption. Return zero for every invalid date, including every other year. There is no year zero, time zone or historical calendar switch.

Open [calendar.html](calendar.html) locally. Select **Year 4000 bug**, then **4000-03-01**, then **Valid rewrite**. This works offline. The page executes the emitted word code, traces each call and computes the expected answer by summing year and month lengths. It displays the results of an earlier proof run. You can replay the proofs yourself.

| Date | Expected | With the bug | Reason |
| --- | ---: | ---: | --- |
| 0001-01-01 | 1 | 1 | The count starts at one. |
| 1900-02-29 | 0 | 0 | A century without a multiple of 400 has 28 days in February. |
| 2000-02-29 | 730,179 | 730,179 | The program's example `main` still passes. |
| 4000-02-29 | 1,460,664 | 0 | One caller rejects a real leap day. |
| 4000-03-01 | 1,460,665 | 1,460,664 | A second caller counts one day too few. |
| 9999-12-31 | 3,652,059 | 3,652,059 | Whole years use a separate formula. |

## Read the claim before the code

Start with the first 30 lines of [Calendar.lean](../../formal/link/RueLink/Calendar.lean). A leap year is divisible by 4, except centuries must also be divisible by 400. The mathematical specification adds the length of every preceding year and every preceding month, then the day. The only special result is zero. The theorem `ordinal_pos_iff` characterizes valid dates, and `ordinal_le` bounds the result.

The [Rue implementation](ordinal.ruex) computes the same answer in constant time. It counts multiples of 4, 100 and 400 in the completed years. For the months starting in March it uses two five-month runs of 153 days each. Lean proves those formulas equal to the sums by induction on years and a case split on months.

```text
ordinal
├── days_in_month ── leap
├── before_year
└── before_month ─── since_march
                 └── leap
```

Each of the six functions has one body. There are six call sites because two functions share `leap`. The [claim](proof/claim.json) records each site and its target. `main` is a demonstration outside the selected graph.

In [Proof.lean](proof/Proof.lean), search for `theorem all_dates`. Its three assumptions say only that the inputs fit in words. Every triple, including all impossible dates, returns the mathematical answer. That is a proof over 2¹⁹² inputs. `tight_bound` improves the source's conservative upper bound of 3,652,200 to 3,652,059. `behavior` connects the checked source expression and the exact 921 bytes of executable word code.

## Try to break it

Run the following commands from `experiments/contracts`.

```sh
python3 review.py
python3 review.py --lean
```

The first uses Python 3.9+ and compares boundary cases to `datetime.date.toordinal()`. The second needs Lean 4.33.1 with Lake, checks the word code without a Rue compiler, and [replays both changes](../../formal/link/experiment.py).

* **A plausible mistake.** Add `if year == 4000 { return 0; }` at the start of `leap`. It still returns zero or one. The complete arithmetic and call safety proof succeeds. So do all 2,021 sample comparisons. The exact law fails, and a separate Lean theorem proves the counterexample at 4000-02-29. A failed proof attempt alone would tell us much less.
* **A correct replacement.** Flip the final equality and swap the two results. The bytes change. The new body must satisfy its old signature, compile to the new bytes and implement the same leap rule. The `reuse` theorem takes these obligations and uses the original proof terms for the other five functions. The demonstration replays the certificate from scratch. It measures logical reuse, without a build cache for individual proofs.

## Check the native implementation

With the full repository, the [Rue build setup](../../README.md#try-it), x86-64 Linux and `cc`, run `python3 review.py --full`. This also rebuilds the compiler, reproduces every file under `proof/` and checks that both replacement helpers match the compiler output.

The [sweep](sweep.py) compares ordinary native object code, ordinary native assembly, seed assembly and a separately rendered object with Python's calendar. It tries all 9,999 × 12 × 31 combinations plus 1,162 unusual triples, including oversized words that could look valid after truncation. All four paths agreed on 3,720,790 inputs, including all 3,652,059 valid dates. This tests the native translation. The [proof boundary](../../formal/link/README.md#what-to-trust) ends at decoded word code.
