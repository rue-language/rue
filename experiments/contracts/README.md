# A compiler for a small Rue with contracts

This branch asks whether a programmer can read a short signature, rely on its arithmetic safety, and spot a change that breaks callers. The frontend is written in **Rue**. It accepts a deliberately small language in `.ruex` files, checks every function, and emits ordinary Rue for the existing compiler to turn into native code. No production compiler behavior, stable language rules or build targets change.

## Try it

From the repository root, use Python 3.9+ and the repository's usual DotSlash setup. To use an already built compiler, set `RUE` to its absolute path.

```sh
export RUE="$(scripts/rue-bin)"
cd experiments/contracts
python3 ruex.py run samples/ratio.ruex             # prints 42
python3 ruex.py check samples/rejected.ruex        # diagnostic at 2:7, exit 1
python3 ruex.py contracts samples/ratio.ruex       # JSON Lines
python3 ruex.py diff samples/ratio.ruex samples/weakened.ruex  # exit 3
python3 ruex.py emit samples/ratio.ruex            # inspect the lowered program
python3 ruex.py build samples/ratio.ruex -o /tmp/rue-ratio
python3 test_contracts.py
python3 bench.py
```

The Python driver stages the frontend and four existing [ruelex](../../examples/ruelex) modules under a temporary import root, since the host restricts file imports to that tree. Each invocation rebuilds the frontend to avoid stale code. Tests and the timing probe each build it once. The driver also compares JSON summaries. All parsing, proof checks and lowering live in the Rue modules.

## What the checker knows

```rue
fn divide(n: u64, d: u64) -> u64 no_panic requires d != 0 {
    n / d
}

fn ratio(n: u64, d: u64) -> u64 no_panic {
    if d == 0 { return 0; }
    divide(n, d)
}
```

On the continuing path through `ratio`, the interval for `d` is [1, 18446744073709551615]. That establishes the precondition. Remove the guard and the failure points to the argument at the call site. Remove the precondition instead and the failure is in the definition of `divide`.

- [syntax.rue](syntax.rue) builds an expression tree with source locations, a declaration index and parameter slots. Names are local to a single file. Calls may refer forward. The parser rechecks decimal spellings because the reused lexer saturates oversized integers.
- [bounds.rue](bounds.rue) computes inclusive intervals using checked endpoint arithmetic. It tests for overflow **before** doing a potentially overflowing operation. An inverted interval marks an unreachable branch.
- [check.rue](check.rue) checks the entire file before any emission. It narrows facts in each arm, restores them on exit and joins possible results. A caller sees only declared guarantees. Each call must establish the parameter ranges even in an unmarked function. A live call from a `no_panic` function must also target a `no_panic` function.
- [emit.rue](emit.rue) prints normalized contracts or regenerates a closed program with fresh names from the checked tree. The host compiler still enforces runtime safety. No solver, runtime contract instrumentation or unchecked arithmetic is introduced.

### Language boundary

A file contains one or more declarations of the following form. Brackets in this grammar mean optional and braces around a grammar production mean repetition.

```text
fn name(params) -> u64 [no_panic]
    { requires parameter comparison decimal }
    { ensures result comparison decimal }
    { expression }
```

Parameters have the form `name: u64`. Expressions support parameters, decimal u64 literals, calls, parentheses, left-associative `+ - * / %` with ordinary precedence, and `if parameter comparison decimal { expr } else { expr }`. A function can start with one or more `if … { return expr; }` guards before its final expression. Only `== != < <= > >=` comparisons are supported. In contracts, `!=` is restricted to the two endpoints of u64 so each contract denotes one exact interval. Empty contracts are rejected. Branch facts may lose precision at interior holes. The prototype limits nesting and argument lists through a depth budget of 64, individual operator chains to 64 and bodies to 256 nodes.

`check` and `contracts` accept libraries. Native emission requires a nullary `main` returning u64. The generated host entry prints that value and exits successfully. Unmarked functions may trap under the host's normal rules.

### What a green check means

`no_panic` checks the modeled arithmetic traps and transitive calls. `ensures` bounds normal results. Neither promises termination, stack availability, host correctness, or successful I/O. Recursive contracts are conditional on return. Unsupported source forms are errors. The interval domain can reject correct programs, for example `x - x` for arbitrary `x` loses the correlation between operands. No general theorem prover or production safety claim is implied.

`diff` treats every definition as reviewable. It reports removed functions, changed arity, dropped panic guarantees, narrower accepted inputs and wider possible outputs. Exit 3 requests review. Equivalent intervals, argument renames and reordering declarations are harmless here. A changed constant inside a body can still produce the same summary. This tool **cannot establish behavioral equivalence**.

## How to evaluate the next step

1. **Try to break the checker.** The tests compare 245 combinations of small endpoint intervals and operations against unbounded Python integers, exercise malformed programs and compile native examples. Extend differential tests to generated control flow and compare with the formal model on their shared fragment. Keep the host's checks until the proof rules have independent validation.
2. **Measure the cost of local reasoning.** The probe reports fresh process medians and median absolute deviations for generated files. It includes launch, file reading, lexing, parsing and checking. It excludes bootstrap, lowering and native compilation. It cannot show whether the [250 ms full-build goal](../../docs/designs/0071-release-quality-compiler-performance-contract.md) is reachable. Measure changes against identical inputs, including a body edit that preserves its signature and a contract edit that invalidates callers.
3. **Add one real program.** Introduce borrowed slices, indexed traversal and an executable behavioral property for [Lattice's outdegree](../../examples/lattice/topology.rue). Compare against an independent edge counter. Keep tested properties distinct from statically established facts. Explore allocation and destructor effects before expanding what `no_panic` covers.
4. **Decide on a backend later.** Keep the Rust compiler as bootstrap and reference while the subset grows. Only attempt a self-hosted build when it can express this frontend. Require a reproducible rebuild and deliberate checks for disagreements with the reference.

The public [Blood overview](https://blood-lang.org/) describes typed effects, refinements and per-function rechecks. The experiment isolates a small part of that design space. It does not implement effect handlers, caching or a Blood-compatible language.
