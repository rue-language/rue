# Panic guarantees in the compiler

The seed and each native generation check the compiler's own `no_panic` declarations. The [rebuild](README.md#what-rebuild-means) compares their interfaces. The current compiler checks 228 of 596 functions. At `bb5ad0b` it checked 31 of 352. See `no_panic_functions` in `report.json` for the current count, or run `./stage3 contracts compiler.ruex` in the build directory to inspect individual functions.

* Checked casts and arithmetic use the target width at each operation. A non-panicking conversion needs an upper bound no larger than the destination maximum. A mutable scalar carries a declared interval, checked at initialization and every assignment. The newest write supersedes earlier facts. Immutable snapshots retain their original values. On entry to a possible loop and after it, the verifier drops mutable refinements back to the declared intervals. An index below a saved slice length can justify a read of that same slice. [Regression cases](../test_flow.py) exercise stale facts and wrong-collection reads.
* [Name indexing](module.ruex) and [lookup](arena.ruex) check token spans, hash inputs, bucket offsets and collision links. Decimal parsing checks multiplication by ten before adding the next digit.
* [Interval arithmetic](interval.ruex), [path guards](guard.ruex) and the [verifier](verify.ruex) are checked through `verify!`. An unavailable fact cannot establish a bound. The proof visitor takes a checked 0 or 1 flag for whether the function under analysis declares `no_panic`.
* [Diagnostic formatting](diagnostic.ruex) checks the dispatch from `explain!` to the individual messages.
* The [instruction helpers](obj_code.ruex) accept only bytes in 0 through 255. Fragment sizes, kinds and end offsets have checked field bounds. The [runtime emitter](obj_runtime.ruex), [fixup pass](object.ruex) and [ELF writer](elf.ruex) have checked panic guarantees. A missing target fails before serialization.

## Two proof rules motivated by compiler code

The first checked version of `proof_product` split one operand into 32-bit halves and checked the carry before summing its partial products. That workaround made a basic overflow check hard to audit. Both compilers now recognize a direct comparison with the unsigned quotient limit.

```rue
fn proof_product(x:u64, y:u64, at:u64)->ProofRange no_panic {
    if y == 0 { return proof_exact(0); }
    if x > 18446744073709551615 / y { return proof_error(at, 400); }
    proof_exact(x * y)
}
```

The division needs its own zero check. Both operands must denote the same stable values in the guard and the product. Reordering the factors works. Re-reading a growable buffer's length after a mutation cannot reuse this upper bound. If the intervals alone cannot establish more, the guarded product retains the full u64 result range.

The instruction encoder also needs the final fragment of a nonempty slice. A saved length is always a lower bound on the current length of the same collection. It can prove an index safe either through a strict comparison or by subtracting a positive literal. The subtraction must independently be safe. The proof follows chains of immutable locals and keeps binding identities separate. **A future shrink, clear or buffer replacement operation must invalidate these facts.**

## Nested values and loop entry

A stable field guard refers to a binding and an absolute logical slot within it. For `p.left.n` and `p.right.n` the final field ordinal may be zero in both cases. [The verifier](verify.ruex) adds the offsets along the entire path. [Regression tests](../test_data.py) reject using a check on the left to divide by the right.

Inside a taken range loop with a literal start and an end derived from a saved collection length, the start is also a valid index into that collection. This knowledge ends with the loop body. An empty range never established that fact. The proof relies on the same no-shrink rule as saved lengths.

An indexed [loan](../formal/data/LOANS.md) carries the same bounds obligation as a value read. Borrowed scalar arguments must satisfy the callee’s preconditions. The permission checker separately rejects overlapping writes even in code that does not claim `no_panic`.

## Evidence and limits

[Mutation tests](../test_object.py) check that both compilers reject a missing multiplication guard and a malformed instruction byte. The [product sweep](../evals/products.py) compares both native versions of `proof_product` to Python integers for 134,404 pairs. It covers powers of two, neighbors of the maximum safe factor and random operands. The [index sweep](../evals/lookahead.py) tries to falsify accepted proofs with concrete interpreter calls. See [the results](../evals/README.md#direct-object-checks).

These checks cover modeled arithmetic, indexing, byte output and calls. They leave semantic correctness, termination, stack space, allocation and I/O unproved. Body parsing, type resolution and much of expression lowering are still unmarked. A checked verifier can implement the wrong rule. Retaining independent implementations, mutation tests and concrete execution is essential.
