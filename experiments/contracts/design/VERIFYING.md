# What justifies this division?

The verifier takes **one typed program**. It reconstructs the facts needed for each operation, checks them, and identifies each numeric obligation by its instruction location. You can test it without trusting the compiler's explanation of why the program is safe.

Start with [this program](formal/divisor.ruex).

```rue
module Range;
type Nonzero = u64 where 1 <= self <= 10;
enum Divisor { Value(Nonzero) }
pub fn main() -> u64 no_panic {
    match Divisor::Value(2) {
        Divisor::Value(n) => { return 10 / n; }
    }
}
```

### Try to break it

From `experiments/contracts` with Lean 4.33.1 and Lake, use the checked-in [plan](formal/divisor.json). No Rust compiler or Python installation is needed for these commands.

```sh
(cd design/formal && lake build rue-check Divisor)
check=design/formal/.lake/build/bin/rue-check
"$check" --require < design/formal/divisor.json
sed 's/\["lit","v0",2\]/["lit","v0",0]/' design/formal/divisor.json |
    "$check" --require
```

The first invocation exits 0. The second **should exit 1**. It reports `main.body[1]`, `Divisor::Value(v0) needs Nonzero` and the failed range check `["range",0,0,1,10]`. A valid change to `3` still passes, now with an interval of `[3,3]`. This distinguishes a proof about the instruction from a comparison against a fixed file.

| Site in the original plan | Derived fact | Why it matters |
| --- | --- | --- |
| `main.body[1]` | The singleton interval `[2,2]` fits `[1,10]`. | The value entering the constructor satisfies the payload contract. |
| `main.body[2].case[0][1]` | The bound payload has interval `[1,10]`, contained in `[1,2⁶⁴−1]`. | The right operand of division cannot be zero. |

Body positions and case tags start at zero. A `range` row holds the observed lower and upper bounds followed by the required bounds. A `relation` row holds the required comparison, both operand intervals and the known directed comparisons. The report also lists the reconstructed effect graph. Ownership, call safety, boolean types and traversal bounds are checked directly, so their checks do not inflate the number of numeric rows.

The old failure is reproducible. The zero plan has valid ownership. A separate report claiming the constructor used `2` is internally consistent. Running the altered plan as data in the interpreter traps. [The regression](native/tests/diagnostics.py) checks all three observations, then requires rejection with the old numeric report present and with every old numeric obligation deleted. The standalone checker has no input for such a report.

### Check a fresh compilation

The [Rust compiler](native/README.md) emits the same plan format. On x86-64 Linux with Rust, a host linker, GNU binutils and Lean, try the following from `experiments/contracts`.

```sh
work=$(mktemp -d)
sh design/native/build.sh "$work/ruec"
sh design/native/tests/derive.sh "$work"
cat "$work/monitor.checked"
```

The script compares the compiler's output with the fixture, checks the good and altered plans, then compiles and executes [the monitor](examples/monitor.ruex). Its largest rise is 9,900% from 1 to 100. To check your own file, run `"$work/ruec" plan my.ruex | design/formal/.lake/build/bin/rue-check --require`. Only pass the plan to Lean. The Rust compiler accepts source, never an externally edited plan.

The default checker protocol is one JSON value per line with one reply per request. Check each reply's `ok` field. Use `--require` for a single plan in a script. It accepts multiline JSON and fails the process on malformed or rejected input. Older plans that lack the new contract fields need to be regenerated.

With Python 3.9+ the independent frontend provides the same checks and a formatted explanation.

```sh
(cd design/formal && lake build)
python3 -m design explain design/examples/monitor.ruex
python3 -m design verify design/examples/monitor.ruex --against design/examples/monitor.spec
python3 -m design.mutations
```

`verify` checks both plans before comparing observations. `--lean` on `check`, `plan`, `run` and `build` invokes the same checker. The reference driver additionally checks its separate frontend report and compares declarations, effects and calls. Numeric rows can differ because the plan includes intermediate copies and projections. The frontend rows have no authority to discharge the derived checks. Ordinary source compilation still works without Lean.

### Safety and intent

The monitor compares adjacent readings in 1 through 100. Invalid readings break adjacency. It stores a `Sample::Up(Rise)` only after both bounds and `old < new` have been established. A second traversal consumes the buffer. In `relative`, subtraction uses the record invariant and division uses the lower bound on `old`. A guard on the difference supplies the multiplication bound.

A plausible bug is to divide by `r.new`. Either denominator is nonzero. The [independent Rue specification](examples/monitor.spec) finds the first disagreement on `[1,2]`. The rise is 100% of the original reading. The wrong program returns 50%.

[Monitor.lean](formal/Monitor.lean) proves that, for every list of natural numbers, the maximum of the individual percentage increases equals the largest ratio with a 100% baseline subtracted at the end. It also proves the 9,900% upper bound. [The audit](mutations.py) separately compares **both actual Rue plans** with the executable mathematical definition on 1,555 byte streams of length zero through four over six values. That last comparison covers only the selected inputs. Extending the algorithm proof to arbitrary compiled programs remains open.

We also rewired one operand at a time. The experiment changes local references in the typed plan without changing its declarations. The interpreter evaluates altered plans only as data.

| Test | Result |
| --- | ---: |
| Operand edits attempted | 614 |
| Passed the ownership and shape checks | 207 |
| Passed the full verifier | 105 |
| Trapped on at least one of 31 short inputs | 23 |
| Trapping edits accepted by the full verifier | 0 |
| Certified edits that disagreed with the mathematical specification on those inputs | 80 |

Passing the 31 cases cannot establish equivalence. The 80 counterexamples are why a specification of the answer belongs alongside a safety check.

### Where the proofs start and stop

* [Certification](formal/Certification.lean) combines ownership, numeric obligations, traversal checks and authority for one plan. `site_sound` quantifies over every returned numeric obligation. [Divisor](formal/Divisor.lean) checks the two concrete JSON plans in the kernel. `verified_body` derives the obligations for the parameterized body and proves that every passing literal yields exactly `10 / n` in the interpreter.
* [Derive](formal/Derive.lean) checks declarations and numeric boundaries, including assignments, return values, call arguments, field reads, enum payloads, constructors and collection writes. All slot definitions are distinct within a function. Any slot assigned anywhere in the function loses its stable identity, even on an earlier path. A copy can take a fresh snapshot. A branch exports its guard only when the other arm exits. Loop bodies cannot export facts to the next iteration.
* [Arithmetic](formal/Arithmetic.lean) connects local obligations to machine steps. [Facts](formal/Facts.lean) proves that branch narrowing and directed comparisons preserve true incoming facts for stable paths. [IndexSafety](formal/IndexSafety.lean) recognizes the exact traversal header, source and index, protecting them across nested operations. Its iteration proof requires a safe body tail preserving the loop invariant. A general proof that every reachable machine state satisfies the inferred facts and loop invariants remains open.
* [Authority](formal/Authority.lean) walks every arm, including dead code. Functions retain their module, visibility, `no_panic` bit and ordered grants. Outputs name their capability and queries identify the linked provider. `certified_authority` proves that any such use along any syntactic call path from the actual entry requires a grant there.
* The input contract is the program's own declarations. Replacing both the program and its specification can change the promise. Check source identity, interfaces and the intended behavior separately. The source parsers, general translation to the plan, arbitrary native code, resource exhaustion and OS behavior remain outside these proofs. Separate [native proofs](native/proof/README.md) cover selected machine code.

For the full language audit and the adversarial suites, add a C11 compiler and a linker supporting GNU `--wrap`. Run `python3 -m design.audit` and `python3 -m unittest design.test_derive design.test_authority`. The audit replays the Lean modules with `leanchecker`, checks theorem dependencies and rereads serialized proof fixtures. The [native review](native/README.md#reproduce-the-evaluation) also compares the direct executable and C backend against the interpreter.
