# Experimental Rue compiler

This branch investigates what you can learn about a program **without reading its implementation**. A signature can promise safe arithmetic and a range of answers. An executable specification can distinguish two implementations with the same signature. Try changing one rounding rule and see which tool notices.

The frontend, checker and both code generators are written in Rue. The existing Rust compiler builds the frontend. After that the x64 path needs only the frontend and a system assembler and linker via `cc`. The host path emits ordinary Rue for the existing compiler. All experimental files live here. This is a subset running alongside the main language.

## Try it

Use Python 3.9+ and the repository's DotSlash setup. Run the first two lines from the repository root. If you have a built Rue compiler, set `RUE` to its absolute path instead of using `scripts/rue-bin`.

```sh
export RUE="$(scripts/rue-bin)"
cd experiments/contracts
python3 ruex.py bootstrap -o /tmp/ruex
python3 ruex.py --frontend /tmp/ruex run samples/distance.ruex --backend x64
python3 ruex.py --frontend /tmp/ruex run samples/ratio.ruex --backend host
python3 ruex.py --frontend /tmp/ruex check samples/rejected.ruex
python3 ruex.py --frontend /tmp/ruex contracts samples/ratio.ruex
python3 ruex.py --frontend /tmp/ruex diff samples/ratio.ruex samples/weakened.ruex
```

Both runs print `42`. The rejected example fails at 2:7. The diff reports two weakened guarantees and exits 3. Omit `--frontend /tmp/ruex` to rebuild the compiler on each invocation, useful while editing the frontend. For a standalone binary, replace `run` with `build` and supply `-o PATH`. Use `emit` and `asm` to inspect lowerings. The host is the default. The x64 backend and `verify` require x86-64 Linux with `cc`.

## What the checker establishes

```rue
fn divide(n: u64, d: u64) -> u64 no_panic requires d != 0 {
    n / d
}

fn ratio(n: u64, d: u64) -> u64 no_panic {
    if d == 0 { return 0; }
    divide(n, d)
}

fn distance(a: u64, b: u64) -> u64 no_panic {
    if a < b { b - a } else { a - b }
}
```

In `ratio`, the continuing path gives `d` the interval [1, 18446744073709551615]. Remove the guard and the call fails its precondition. Remove the precondition and the division in `divide` fails. In `distance`, an ordering between two stable values justifies the subtraction even though their individual ranges overlap.

* [syntax.rue](syntax.rue) uses the existing [ruelex](../../examples/ruelex) lexer, rechecks decimal literals for overflow, allocates permanent slots for bindings and indexes declarations before checking bodies. Forward calls work. The driver stages a temporary import tree to satisfy the host's import rules.
* [bounds.rue](bounds.rue) represents inclusive intervals and checks endpoint arithmetic before evaluating it. [check.rue](check.rue) checks every definition against its declaration. Live calls must establish the declared input ranges. A caller can rely only on the declared result and panic guarantees, including for recursion.
* Branches narrow both operands, retain ordering facts, and recompute the intervals of immutable arithmetic locals in binding order. Facts are restored on exit. The checker recognizes `x - x`, guarded `x / x` and `x % x`, and addition after `a <= 18446744073709551615 - b`. Calls are never assumed to repeat a previous result.
* [emit.rue](emit.rue) regenerates ordinary Rue or emits JSON Lines. [x64.rue](x64.rue) emits GNU assembly with a private stack calling convention. Arithmetic checks stay in the executable. Arithmetic failure prints a diagnostic and exits 101 without unwinding. [oracle.py](oracle.py) is a separate Python parser and concrete interpreter with an execution budget. Run `python3 oracle.py samples/ratio.ruex` to try it.

### Language boundary

A file has one or more `fn name(params) -> u64` definitions. After the return type come optional `no_panic`, zero or more `requires parameter comparison decimal`, then zero or more `ensures result comparison decimal`. Each definition ends in a braced block.

Parameters have the form `name: u64`. A block can bind immutable locals with `let name = expression;` and ends in an expression. Shadowing a live binding is an error. Expressions support decimal u64 literals, names, calls, parentheses, left-associative `+ - * / %` with ordinary precedence and `if expression comparison expression { … } else { … }`. A function can use `if … { return expr; }` guards before its final expression. Comparisons are `== != < <= > >=`. In contracts, `!=` only accepts the two endpoints of u64 so each contract denotes an exact interval. Empty contracts are rejected. Nesting and argument lists share a depth budget of 64, operator chains have a limit of 64 and bodies have a limit of 256 nodes.

`check` and `contracts` accept libraries. Executable emission requires a nullary `main` returning u64. The generated entry prints that value. Unmarked functions may trap. A live call from a `no_panic` function requires a `no_panic` target.

**Scope of the claims.** The checker covers modeled arithmetic traps and transitive calls. Result intervals describe normal returns. There is no guarantee of termination, stack space, successful I/O or a correct compiler. Correct programs such as `x - (x / 2)` for arbitrary `x` can fail checking due to lost correlation. The Rust compiler still seeds this experiment. A reproducible self-host build is an open milestone.

## Two kinds of review

`diff` compares the checked public promises of every function. It reports removals, changed arity, dropped panic guarantees, narrower inputs and wider result intervals. Equivalent intervals, argument renames and reordered declarations are harmless here.

```sh
python3 ruex.py --frontend /tmp/ruex diff evals/line_total.ruex evals/wrong_rate.ruex
python3 ruex.py --frontend /tmp/ruex verify evals/line_total.ruex --against evals/expected.ruex --function line_total
python3 ruex.py --frontend /tmp/ruex verify evals/wrong_rate.ruex --against evals/expected.ruex --function line_total
```

The first command finds no declared change. The second compares all 250,100 possible input pairs and succeeds. The third returns 3. Its first counterexample is `{"args":[1,11],"expected":9,"actual":10}`.

[verify.py](verify.py) checks both files from private snapshots. The named functions must declare `no_panic`, and the candidate must preserve the specification's declared guarantees. The specification controls the input domain. A [small C harness](sweep.c) enumerates its Cartesian product through a private checked-function export. This ABI trusts the harness to obey the input contract. The result is JSON with status `equal` (0), `different` (3), or `inconclusive` (2) on a refusal or incomplete execution. Invalid programs fail checking separately. Each execution has a ten-second budget and the domain is limited to one million cases. This is exhaustive comparison on one backend over those inputs. A mistaken specification or a shared compiler bug can still give false confidence. The [billing experiment](evals/README.md) adds a separate decimal model.

## Reproduce the evidence

```sh
python3 -m unittest discover -v
python3 evals/billing.py
python3 bench.py
```

Tests include 245 interval arithmetic cases against unbounded integers, generated control flow, overflow and zero-divisor traps, scope and contract regressions, execution against a separate interpreter, and mutations of the billing rule. See the [experiment log](EXPERIMENTS.md) for decisions, measurements and open questions.
