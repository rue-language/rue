---
id: 0091
title: "Struct patterns: exhaustive field destructuring with no rest form"
status: accepted
tags: [language, syntax, semantics, patterns, ownership]
feature-flag: struct_patterns
created: 2026-09-11
accepted: 2026-09-10
implemented:
spec-sections: ["5.1:2", "5.1:18", "5.1:19", "5.1:20", "5.1:21", "5.1:23", "5.1:24"]
superseded-by:
relates: ["RUE-1884", "RUE-2175", "RUE-2540", "RUE-2557", "RUE-613", "RUE-246", "ADR-0005", "ADR-0037", "ADR-0038"]
---

# ADR-0091: Struct patterns: exhaustive field destructuring with no rest form

## Status

Accepted on 2026-09-10 by Steve (the RUE-1884 ruling). Phase 1, `let`
patterns, is implemented behind the `struct_patterns` preview feature.

Amended on 2026-12-12 (RUE-2540): a struct pattern over a declared-linear
struct with no destructor is a complete consuming destructure, the one
exception to Decision item 3's "no new ownership rule". The Decision section's
"Amendment (2026-12-12)" states the rule. It ships under the same preview gate.

## Summary

A struct pattern binds every field of a struct value by name:
`let Point { x, y } = p;`, with renames (`y: py`), per-binding mutability
(`mut x`), and discards (`z: _`). A pattern has no rest form, so it must name
every field the struct declares. Adding a field to a struct is therefore a
compile-time error at every pattern over that struct until the pattern names
the field, which is the property the feature exists for.

## Context

Hand-written per-type code (a serializer, a hasher, an equality function, a
debug renderer) must name every field. Nothing tells its author when the
struct gains a field and one of those functions is not updated: the program
compiles and is wrong, and for agent-written code that is the worst class of
failure, because no compiler signal starts the correction loop. Rust's idiom of
writing a rest-less struct pattern precisely to get "new field breaks the
build" is the interim answer to `derive` until reflection over concrete types
is designed (RUE-246).

Rue had field-access destructuring of declared-linear values (3.8:33) and
enum payload patterns (4.7:30), but no struct pattern in `let` or `match`.

## Decision

1. **Surface.** `let_pattern` gains `struct_pattern = type "{" [ field_patterns ] "}"`.
   The head is written with the type grammar, so it takes every form a `let`
   annotation does: a struct name, a module-qualified name, or a
   type-constructor call. A field pattern is `f: b`, the shorthand `f`
   (mirroring field-init shorthand, RUE-613), `f: mut b` or `mut f`, or the
   discard `f: _`. `mut` belongs to a binding and is written inside the
   pattern; `let mut T { ... }` is a syntax error that says so.
2. **No rest form.** The pattern must name every declared field exactly once.
   A missing field is E0400 naming every missing field, an unknown field is
   E0401, a repeated field is E0402. Whether a later `..` is ever admitted is
   deliberately left open; admitting it would give up the property above.
3. **Semantics by desugaring.** A struct pattern is the sequence of let
   statements it stands for: the initializer is bound once to an unnameable
   temporary, then each field is `let b = t.f;` (or `let _ = t.f;`) in source
   order. Every rule those statements already have applies unchanged:
   shadowing and scope (5.1:10, 5.1:12), the wildcard discard (5.1:16), Copy
   versus move of a field read, the linear must-consume obligation (E0478 on a
   discarded linear field), and the destructor-prefix rule (E0456 on a move
   field of a struct with a destructor). No new ownership rule is introduced,
   with one exception added by the 2026-12-12 amendment below: a head declared
   `linear` (spec 5.1:23, 5.1:24).
4. **Head checks.** The head must name a struct type (E0213, a new code) and
   the initializer must have exactly that type (E0206).
5. **Preview gate.** The feature ships behind `--preview struct_patterns`
   until its second phase lands.
6. **Match arms (phase 2).** A struct pattern may be a match arm's own
   pattern over a struct scrutinee, or occupy a payload position of a
   variant pattern (`R.Ok(Point { x, y })`). It is irrefutable, so it makes
   a match exhaustive by itself and every later arm unreachable, and in a
   payload position it covers that position as a binding does. It binds
   exactly as the `let` form does: the matched value — the scrutinee, or the
   payload field moved out of its variant — is bound to the arm's unnameable
   temporary and each field pattern is the corresponding `let` of a field
   read, run before the arm body in the body's scope. A field position of a
   struct pattern is a binder only; nesting inside it is not part of this
   ADR.

### Implementation shape

The parser produces `LetPattern::Struct`. RIR lowering emits the temporary's
`Alloc`, one new `StructPattern` instruction naming the temporary, the head
type and the field list (a `pattern fields` payload family), and one `Alloc`
of a `FieldGet` per field. Semantic analysis checks the `StructPattern`
instruction — preview gate, head resolution, type agreement, and the
exhaustive field list — before the projections are analyzed, and emits no
value for it. Nothing downstream of AIR changes.

In a match arm the parser produces `Pattern::Struct` (or a
`PatternElement::Struct` payload position) and RIR lowering emits a
`RirPattern::Struct` record carrying the hidden local's name, the head type
and the field names, plus the per-field `Alloc`s of `FieldGet`s, which wrap
the arm body in a block. Semantic analysis treats the record as one level of
the arm's placement: it performs the same head and field checks, allocates
the matched value — the scrutinee, or the `EnumPayloadGet` projection of its
payload position — into the hidden local, and leaves the field reads to the
body's leading `let`s. A struct pattern contributes a wildcard column to a
variant group's pattern matrix, so nested variant patterns beside it still
decide exhaustiveness. A match over a struct scrutinee emits no AIR `Match`
at all: its first arm always runs, so that arm's block is the match's value.

### Amendment (2026-12-12): declared-linear heads

Adopted on PR #3337 (RUE-2540), following the review recommendation.

**Why.** Item 3 makes the pattern exactly its desugaring. For a struct
declared `linear` that desugaring fails. Under 3.8:33 a field read out of a
declared-linear value consumes the whole value. So the second field read of
`let L { a, b } = l;` is a use after move (E0205). And `let L {} = l;` reads no
field at all, so `l` is never consumed (E0406). A pattern over a linear struct
was usable only with exactly one field. That is not a property anyone chose; it
fell out of the desugaring.

**Rule.** For a head declared `linear` with no destructor (spec 5.1:23):

- the pattern consumes the head as a complete consuming destructure: the
  temporary's must-consume obligation is discharged by the pattern itself, so
  `let L {} = l;` consumes `l`;
- each field read is an ordinary partial move (3.8:22), not a one-field
  destructure, so every field can be bound;
- a bound linear field keeps its obligation in its binding;
- a linear field still cannot be discarded (E0478) or omitted (E0400).

For a head declared `linear` with a destructor (spec 5.1:24), the pattern stays
rejected. A struct pattern never runs a destructor implicitly, so it cannot
consume the value: a named field is E0456 (3.9:34), and an empty pattern is
E0406 at the pattern. Such a value is consumed whole, by passing it on or by
`@drop`.

Only the ownership effect is 3.8:33's. Evaluation and drop order stay item 3's:
field reads run in source order, a discarded field drops at its own
`let _ = t.f;`, and a bound field drops with its binding. 3.8:33's
declaration-order destruction of residue does not apply. A pattern names every
field, so no residue is left for it to destroy.

**Formal core.** The core calculus has no matching rule. A struct pattern over a
declared-linear head is therefore excluded from the mechanized fragment
(`docs/formal/01-core-calculus.md` §2, `docs/formal/WHAT-IT-MEANS.md`) until
RUE-2557 either adds a core destructure rule or makes the exclusion permanent.

## Implementation Phases

- [x] **Phase 1: `let` struct patterns** - RUE-1884 (this ADR's initial
  implementation).
- [x] **Phase 2: struct patterns in `match` arms** - RUE-2175: a top-level
  struct pattern over a struct scrutinee and a struct pattern in an enum
  payload position (`R.Ok(Point { x, y })`), spec 4.7:42 through 4.7:45.
- [ ] **Stabilization**: drop the preview gate now that phase 2 has landed
  and the spec cases run without it.
- [ ] **Core calculus for declared-linear heads** - RUE-2557: settle the
  RUE-2540 destructure rule in the calculus, or exclude these heads from the
  verified fragment, before stabilization.

## Consequences

### Positive

- A field added to a struct fails every pattern that does not bind it, at the
  use site, with the missing fields named.
- No new ownership rules except for declared-linear heads: the desugaring
  inherits the let statement's.
- Renames and per-binding `mut` cover the usual reasons to write a pattern
  instead of a sequence of field reads.

### Negative

- A pattern over a wide struct is verbose, and there is no `..` to shorten
  it; that verbosity is the point.
- A struct with a destructor cannot be destructured by move: its move fields
  are E0456 exactly as a field move is. Copy fields still bind.
- The lowering introduces an unnameable temporary per pattern; `--emit rir`
  shows it as `_@rue:destructure:N`.

## Open Questions

- Whether a rest form `..` is ever admitted (the ruling asked this to be
  recorded; the answer is deliberately deferred).
- Nested patterns inside a field position (`Line { a: Point { x, y }, b }`,
  `Cell { c: Color.Red }`) are not part of either phase: a field pattern is a
  binder only.

## References

- [ADR-0005: Preview Features](0005-preview-features.md)
- [ADR-0037: Exclusivity model: access-point based](0037-exclusivity-model-access-point-based.md)
- [ADR-0038: Error handling: sum types, Result/Option, and must-check via linearity](0038-error-handling-sum-types-result-must-check.md)
- [Let Statements, §5.1](../spec/src/05-statements/01-let-statements.md)
- [Match Expressions, §4.7](../spec/src/04-expressions/07-match-expressions.md)
- RUE-1884, RUE-2175, RUE-613, RUE-246
