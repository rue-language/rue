# How to review experimental Rue

## Check a compiled decision, a move and an enum

Start with the [owned enum guide](design/ENUMS.md). The demo builds two 161-byte inputs that fail at different stages. Compare `short.trace` with `malformed.trace` in the output directory. The failed fifth track owns an extra buffer in only one of these runs. Check `Replay.checked_destroy`, `Replay.checked_lifetime` and `InstalledChunk.data` in the proof output.

[Follow one track through a removal](design/native/MEMORY.md). The demo below checks the installed instructions, compares a real heap with the Lean model and tests whether a moved child survives destruction of its former queue.

Start in `experiments/contracts` on x86-64 Linux with Rust, GNU binutils and Lean 4.33.1. Run `sh design/native/demo.sh /tmp/rue-demo` with a fresh output path. Expect tracks 3 and 5. [Try changing the tie rule](design/native/proof/README.md) and see which checks fail. This exercises a second implementation of the ownership dialect, a standalone Rust compiler with optional machine code from a compiler written in Rue.

The [native review](design/native/README.md#reproduce-the-evaluation) has a separate command, `sh design/native/review.sh /absolute/path/to/stage3`. It checks the proof libraries and actual bytes, runs full-width hardware trials and compares the two ownership compilers. The `review.py` commands below cover the earlier compiler and reference experiments.

## Review the ownership experiment

Run `python3 -m design.audit` for the reference implementation alone, or `python3 -m design.audit --lean-only` without C compilation. It requires Lean 4.33.1 and Lake. The native tests use `cc` and a linker supporting GNU `--wrap`. [The design guide](design/README.md) shows how to inspect the pinned program that returns the right value even after removing its cleanup. [The booking example](design/examples/booking/README.md) shows a pricing mistake that passes the ownership checks. For a short check, [change one index in a queue](design/COLLECTIONS.md). The quick review checks the source tests and pinned Echo and Handoff plans. The longer reviews include the design audit.

Start with the [language reference](LANGUAGE.md). Each of its five programs is a complete, runnable example. The reference describes what the language means today, including which rules are still experimental. The [Lean specification](formal/README.md) gives a narrower set of rules that a computer can check.

## Check borrowing

Read the [snapshot program and its proof](formal/data/LOANS.md). What should happen to a saved reading after the buffer changes? `python3 review.py` checks one example and a four-note chord. With `--lean` it replays the theorem for every pair of 16-bit readings, checks 29 invalid loan terms and compares 30 MIDI inputs with the model. With `--full` it also exercises both native backends on 2,081 note analysis cases each and checks individual loads next to inaccessible memory. The guard-page probes require x86-64 Linux, `cc` and GNU binutils including `nm` and `objcopy`. To inspect generated code or time it, run the separate [benchmark](evals/loan_cost.md).

## Check the data model

Start with [eleven lines of Rue](formal/data/examples/sample.ruex). Decide what `latest` should do if the second entry is a reading. [The model and reproduction steps](formal/data/README.md) show how Lean checks the result for every valid input. The audit also changes the lookup to index 0. Both indexes are safe. Only one gives the intended answer.

* `python3 review.py` runs the examples with Python. In the [MIDI decoder](applications/midi/README.md), it checks a note release at tick 480 and catches a change that turns the note back on.
* `python3 review.py --lean` replays the proofs, rejects a modified loop jump, checks 12 malformed terms and compares 500 generated values, 256 packet inputs and 108 MIDI files with Lean.
* `python3 review.py --full` also rebuilds the compiler, inspects bytes in real native allocations and runs 11,191 MIDI cases per backend. Use `--seed /absolute/path/to/ruex` to supply an existing compiler. See [the native requirements](#4-rebuild-from-the-repository).

Proofs cover the model's layout and selected functions. The full decoder and generated machine code are tested. A MIDI file can still have the wrong meaning even when every bounds check succeeds.

## Try the new language in two minutes

Read [the zero scanner](formal/flow/examples/contains_zero.ruex). Its entire claim is that a Boolean result tells you whether a slice contains a zero. The key step in the [proof](formal/flow/RueFlow/Zero.lean) is `progress_step`. After one iteration the flag describes one more byte of the input. The proof allows any word-sized length given enough interpreter steps. A separate theorem covers up to 19,999 bytes in the default interpreter budget.

Now look at [one pixel](applications/ppm/README.md). RGB `(0, 0, 250)` has a weighted shade of 28.5. We want ties to round up. Both 28 and 29 fit the return type and pass `no_panic`. The [pixel proof](applications/ppm/Luma.lean) settles which one the reviewed function returns for every 16-bit triple.

Run from the directory containing [review.py](review.py).

```sh
python3 review.py
python3 formal/flow/check.py formal/flow/examples/contains_zero.ruex \
    --entry contains_zero --law contains_zero --args '[[1,0,2]]'
python3 formal/flow/check.py applications/ppm/gray.ruex \
    --entry luma --law luma --args '[0,0,250]'
```

The first command uses Python alone. Expect a newline count test, a byte search and a tiny image that changes from 29 to 28 when the rounding constant changes. The other commands use Lean 4.33.1 and Lake. Expect `value` 1 and 29 respectively. `--law` requires an exact match with the function in the proof. Edit a temporary copy of the converter, replacing `sum + u32(500)` with `sum + u32(499)`. The same law check must now decline the claim. Omit `--law luma` to see the altered answer.

`python3 review.py --lean` also checks both altered examples, replays Lean proofs with the kernel, audits dependencies of 31 theorems, and runs the [typed evaluator](formal/flow/README.md) on valid and malformed files. The source parsers and the checker for `no_panic` are outside the theorem. With `--full` the compiler must export the expected trees. Both native backends must agree with the image reference on 12,377 file cases and every 8-bit RGB triple. The [full audit](formal/flow/audit_flow.py) is available separately.

**For the six-function example**, start with [the missing leap day](applications/calendar/README.md). Open [calendar.html](applications/calendar/calendar.html) locally, select **Year 4000 bug**, then try March 1. The two dates expose two different callers of the same faulty helper. The commands below check both this calendar and the smaller clock.

**The first thing to review is the claim.** Picture a 24-hour clock with no dates, time zones or leap seconds. Given any second since midnight, advance exactly one minute, retaining the seconds. The input and output must each lie between 0 and 86,399 inclusive. A valid call must finish without a panic. If that isn't the intended behavior, even a flawless proof of it gives you the wrong program.

## 1. See a mistake that passes the type checker

Open [clock.html](clock.html) locally in a browser. It works offline. Select **Change 60 to 59**. The demo changes one byte of the actual word code, then runs every second of the day with a small JavaScript interpreter. Try midnight and 23:59:00. The same faulty program gets one answer wrong and the other right.

| Input | Expected | With the error | Why |
| --- | --- | --- | --- |
| 00:00:00 | 00:01:00 | 00:00:59 | The addition is off by one. |
| 23:58:59 | 23:59:59 | 23:59:58 | Last input that takes the addition branch. |
| 23:59:00 | 00:00:00 | 00:00:00 | The other branch subtracts 86,340. |
| 23:59:59 | 00:00:59 | 00:00:59 | Testing only the program's `main` would miss the bug. |

All 86,400 answers are still in range. Only 60 are right.

## 2. Check the source yourself

Run these commands in the directory containing [review.py](review.py), which is `experiments/contracts` in the repository. The first command uses only the Python 3.9+ standard library.

```sh
python3 review.py
```

Expect the five examples to return `59 42 1439 28 1`. The script checks the [clock implementation and its independent Rue specification](samples/seconds.ruex) on every input. Its third calculation splits time into minutes and seconds, advances the minute modulo 1,440, then puts the pieces back together. It also checks that the one-second mutation fails at midnight. This is a test of the source through a Python interpreter. You can read the whole calculation in `quick()`.

The same command also compares [the calendar](applications/calendar/ordinal.ruex) with Python’s `datetime` at nine boundary inputs. It then changes the leap rule and shows that February 29 of year 4000 incorrectly returns zero instead of 1,460,664.

## 3. Replay the proof without building Rue

Use [Lean](https://lean-lang.org/install/) with Lake and the toolchain in [lean-toolchain](formal/lean-toolchain). With `elan` installed, the first run can download Lean 4.33.1. On Linux or macOS, run the following command.

```sh
python3 review.py --lean
```

This repeats the source checks, independently reconstructs the [60-byte package](formal/examples/clock-plan/claim.json) and checks the proof with the Lean kernel. Then the script makes the same single-byte change in a temporary copy. **Expect a pass for the original and rejection of the changed bytes.** The command exits unsuccessfully if the changed program is accepted.

Three short passages are worth reading.

1. [`Laws.clock`](formal/RueGold/Laws.lean) says exactly what answer to expect. Read the domain in `Laws.advance` too. `Fits` checks the argument count and bounds. The witness `inhabited` rules out vacuous success on an empty domain.
2. [`Replay.exact_answer`](formal/examples/clock-plan/Proof.lean) says that the literal bytes in `code` decode and execute to that answer for every valid input. `Replay.agrees` covers the separate Rue reference. `Replay.emitted` pins the exact bytes to the proved lowering.
3. [`Plan.bytes_safe`](formal/RueGold/Plan.lean) is the general theorem behind that result. Even an executed division by zero would prevent the required successful return.

The proof starts at the extracted scalar expression. A reviewer still trusts the extraction, the local checker and the chosen mathematical specification. To review someone else's change, keep your own checked-out copy of the verifier and Lean project. Supply the source and claim you intend to review. The [consumer](formal/CARRY.md) regenerates the proof and assembly locally. It never runs code supplied in a package.

### Follow a call through the calendar proof

1. Read `ordinal` in [Calendar.lean](formal/link/RueLink/Calendar.lean). It sums lengths of years and months. Compare it with the constant-time [Rue source](applications/calendar/ordinal.ruex).
2. Find `all_dates` in the [certificate](applications/calendar/proof/Proof.lean). It covers every triple of 64-bit words, including impossible dates. The six calls are preserved in the emitted code. The verifier also rejects redirecting `before_year` to `leap`, even though both take one year.
3. Find `reuse` in that certificate. [The replay](formal/link/experiment.py) applies the theorem to new bytes for `leap`. It also proves a concrete counterexample for the buggy version. Expect both the successful replacement and the counterexample in the output of `--lean`.

## 4. Rebuild from the repository

This step needs the full checkout, x86-64 Linux, `cc` and the repository's [Rue setup](README.md#try-it). It also runs the earlier steps.

```sh
python3 review.py --full
```

Set `RUE` to the absolute path of your built original Rue compiler, or let the repository select it. To reuse a seed, add `--seed /path/to/ruex`. The rebuild must produce identical compiler binaries across the last two generations. The five original examples must agree across both native backends and the seed. The new programs run through the two self-hosted backends. The compiler must reproduce every file of the clock and calendar packages from source. The verified word code and its separate x86-64 translation must both pass exhaustive clock comparison.

[The calendar sweep](applications/calendar/sweep.py) compares four native paths against Python on 3,720,790 inputs. It covers all valid dates plus invalid and high-word boundary cases. Expect a failure if any path is skipped or disagrees.

**Where confidence stops.** The Lean proofs cover pure scalar expressions and [acyclic calls](formal/link/README.md#what-to-trust) in the extracted subset. The whole parser, type checker, native renderer, assembler and ABI remain outside that proof. No amount of clock testing proves them correct in general. The [extended audit](formal/CARRY.md#reproduce-the-experiments) checks additional functions, first faults, the proof's axiom dependencies and deliberately tampered packages.

The normal compiler retains its runtime checks. Proof-carrying compilation is a separate, opt-in experiment.
