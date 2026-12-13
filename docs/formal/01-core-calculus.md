# The Rue Core Calculus

This is the keystone of the formal semantics: the small calculus that surface Rue
elaborates into, and the precise home of ownership, moves, borrows, drops, and
linear consumption. Read `README.md` first for how this relates to the surface
language and the prose spec.

Notation is deliberately plain ASCII so it can be transcribed into a proof
assistant or an interpreter without re-typesetting. Judgment forms are introduced
where they are first used. Paragraphs tagged **[open]** are modeling decisions
that a maintainer should confirm; everything else is a proposed commitment.

Every paragraph of §5, §6 and §7 carries a citable id, written `core:X.Y:Z`:
`core:` then the section, a colon, then the paragraph's number within it,
counting from 1. `core:5.3:4` is the fourth paragraph of §5.3,
`core:6.13.3:5` the fifth of §6.13.3, and `core:7:3` the third of §7 itself.
What gets a number is a prose paragraph, a top-level list item, a quoted
block, or a rule display together with the paragraph that leads into it; a
rule display with no lead-in paragraph belongs to the preceding paragraph's
id. The leading `core:` keeps these apart from the prose specification's
`X.Y:Z` ids. Ids are append-only, as the specification's are: a paragraph
inserted mid-section takes a letter suffix after the number it follows (`4a`
after `4`), and a deleted paragraph's id is retired, not reused. A
cross-reference check fails on a citation of an id this document does not
declare.

---

## 1. What the core is, in one paragraph

After elaboration (desugaring + comptime + monomorphization), a Rue program is a
set of first-order, fully-monomorphic function definitions over a small set of
types, with no `comptime`, no generics, and no `&&`/`||`/`while` sugar and no
method-call sugar — save for the one method form that is not sugar, the
accessor call, which survives into the core for the reason §2 gives. The core
makes precise what it means to *run* such a program and what it
means for one to be *well-formed* — where "well-formed" includes the entire
ownership discipline that is Rue's memory-safety guarantee.

---

## 2. Abstract syntax

```
Types
  T ::= int(w, s)              -- integer of width w ∈ {8,16,32,64}, signedness s ∈ {signed, unsigned}
      | float(w)               -- IEEE 754 binary-w floating point, w ∈ {32, 64}  (the surface f32 / f64; 3.12:1)
      | bool
      | unit
      | never                  -- the ! type; no values
      | S                      -- a (monomorphic) struct-type name
      | E                      -- a (monomorphic) enum-type name
      | [T; n]                 -- array of n ≥ 0 elements of type T

Type declarations
  D ::= struct S { f1: T1, ..., fk: Tk }             -- struct; qualifier assigned by §3
      | enum   E { K1(T̄1), ..., Kn(T̄n) }             -- enum (sum); variant Ki has payload tuple T̄i = Ti1..Ti_{ai} (ai ≥ 0)
  (an elaborated anonymous struct is just a struct name S with a generated identity;
   a discriminant-only, C-like enum is the ai = 0 case for every variant)

Places (lvalues — expressions that denote a location)
  p ::= x                      -- a local binding
      | p . f                  -- field projection
      | p [ e ]                -- array index (e a value expression of an int type)

Expressions
  e ::= lit                    -- integer / bool / unit literal
      | p                      -- a place used in VALUE context (see §4 — this is a USE)
      | e1 ⊕ e2                -- primitive arithmetic / bitwise op (operands are Copy scalars)
      | ⊖ e                    -- primitive unary op: neg / not / bitnot (operand a Copy scalar)
      | e1 ≟ e2                -- primitive equality compare (== / !=); operands are BORROWED, not moved (§4.1, 4.3:3f)
      | e1 ⋚ e2                -- primitive ordering compare (< > <= >=); operands are Copy scalars (4.3:1)
      | S { f1: e1, ..., fk: ek }        -- struct value construction
      | E :: K ( e1, ..., em )           -- enum value construction (variant K of E with payload e1..em; m = arity of K)
      | [ e1, ..., en ]        -- array value construction
      | g ( a1, ..., am )      -- call of function g with argument forms a_i (see below)
      | p . f ( e1, ..., ek )  -- ACCESSOR call (ADR-0062): result is a PLACE, not a value — §5.8, (Accessor-Call)
      | @drop ( p )            -- explicit drop of place p (§5.3 statics, §6.11 dynamics; 3.9:37-39)
      | @panic ( s )           -- diverging trap; s a string-valued operand (§5.8 (Panic), §5.7; §6.12, (D-Panic))
      | @dbg ( e )             -- append e's rendering to the observable output (§5.8 (Dbg); §6.9, §6.12)
      | @intCast ( e )         -- integer-to-integer conversion; traps unless the value fits (§5.8 (Int-Cast); §6.4)
      | @f ( e1, ..., ek )     -- FLOAT INTRINSIC (§5.8, §6.4): @f ∈ { @int_to_float, @float_to_int, @float_cast,
                               --   @total_cmp, @sqrt, @floor, @ceil, @trunc, @round }; k = 1 except @total_cmp's k = 2
      | if e0 { e1 } else { e2 }
      | match e0 { pat1 => e1, ..., patk => ek }
      | let μ x = e1 ; e2      -- binding; scope of x is e2; μ ∈ {∅, mut} is the binding's mutability mark (§5)
      | e1 ; e2                -- sequence; e1's value is DISCARDED (well-formed unless it carries a linear value — §5.3, 3.8:64)
      | loop { e }             -- infinite loop; exited only by break
      | break                  -- exit the nearest enclosing loop, value unit
      | return e               -- exit the enclosing function with e's value
      | assign p = e           -- assignment (a statement form; value unit)

Patterns (a match arm's head; matched against an enum scrutinee)
  pat ::= E :: K ( x1, ..., xa )   -- variant pattern for variant K of arity a: binds the a payload components to fresh locals
                                   -- (a = 0 for a discriminant-only variant, written E::K)

Argument forms (how an argument is passed — the call-site mode)
  a ::= e                      -- by value: the parameter takes ownership (move) or a copy
      | inout p                -- by exclusive reference: an exclusive loan of place p
      | borrow p               -- by shared reference: a shared loan of place p

Function definitions
  F ::= fn g ( m1 x1: T1, ..., mk xk: Tk ) -> T { e }     -- m_i ∈ {∅, inout, borrow}; a by-value (m_i = ∅)
                                                          --   parameter may additionally carry the μ = mut mark,
                                                          --   binding exactly as a `let mut` local does
      | fn A . f ( r self: A, x1: T1, ..., xk: Tk ) -> r T { b }
                                -- ACCESSOR (ADR-0062): r ∈ {borrow, inout}, the SAME r on receiver and result;
                                --   value parameters are by-value (6.6:4-6.6:7); body b below

Accessor bodies (the only place `yield` appears)
  b ::= yield p_y              -- the single non-diverging exit: a place rooted at the receiver `self`
                               --   (a projection chain, possibly through a nested accessor call), with an
                               --   empty continuation after it
      | e_guard ; b            -- a guard that either falls through or diverges (a trap, @panic) — §5.8

Programs
  P ::= D* F*                  -- with exactly one  fn main() -> (int(32,signed) | unit)
```

Several forms above look like surface sugar and are not; each is a core form
because no core form it could elaborate *into* exists (RUE-1600). **Accessor
calls keep their method-call spelling**: an ordinary surface method call
elaborates to `g(p, ē)` / `g(borrow p, ē)`, but an accessor *yields a place*,
and §2 has neither a by-reference return nor a first-class reference for one to
become — the deliberate absence RUE-1012 records as a forward-compatibility
contract. So `p.f(ē)` is typed by (Accessor-Call) at the **place sort**
`place(m, T)` (§5, §5.8) and reduced by inlining the accessor's body, not by
`(D-Call)` (§5.8). The `yield` body form exists for the same reason: it is the
only way to write "this function's result is that place", and it is confined to
`b` — no `F` body and no expression position admits it. The four intrinsic
forms are likewise not instances of the `g(a1..am)` call production: `@drop`
takes a *place* operand and both consumes it and runs its drop glue (§5.3,
§6.11); `@panic` is `never`-typed and hands no value to its context (§5.7,
§6.12); `@dbg`'s effect is on the observable output, which no user function has
(§6.9); and `@intCast` takes its **result** type from the use site rather than
from a signature (`4.13:26`), which no monomorphic `F` signature in §2 can
express, and it traps (`4.13:28`), which no user function does. Their operand
sorts are not the argument forms `a` either: a place; a
string-valued expression, whose type is one the core's `T` does not yet list —
the string types arrive with the deferred slice statics (§5.7's `⊳` note,
§6.13.4), and a literal one is an `H0` static allocation (§6.13.2), though the
operand need not be a literal (verified: `@panic(m)` for a string binding `m`
compiles); a value expression of an integer, float, `bool`, or string type (verified: the
compiler's `@dbg` accepts exactly integer, float, `bool`, and string operands, rejecting an
aggregate with E0702 — the string case again riding with the slice statics);
and, for `@intCast`, a value expression of an integer type (`4.13:25`).
Elaboration has already resolved `@intCast`'s result type, exactly as it
resolves a literal's (§5.8), so the core sees the concrete `int(w,s)` in the
form's own typing rule.
The float intrinsics `@f` are not instances of `g(a1..am)` either, for a
different reason: three of them take their **result** type from context rather
than from a signature (`3.12:16`, `3.12:17`, `3.12:19`; `4.13:139`–`4.13:141`),
which no monomorphic `F` signature in §2 can express, and `@float_to_int` traps
(`3.12:18`), which no user function does. Elaboration has already resolved each
one's result type, exactly as it resolves a literal's (§5.8), so the core sees
the concrete width in the form's own typing rule.

Notes on what is **absent by design** (lives in elaboration, `02-elaboration.md`):
`comptime`, comptime/`type` parameters, generics, method-call syntax **other
than an accessor's** (the one surviving case, just above), `Self`,
`&&`/`||` (→ `if`), `else if` (→ nested `if`), `while c { b }` (→
`loop { if c { b } else { break } }`), block syntax (→ `let`/`;` sequences),
`@import`/modules (→ a flat set of `F` after resolution), integer-literal *base*
(→ the value); and, closing the inventory gaps of RUE-1279:

- **surface shadowing** (`3.8:12/13`) → elaboration **α-renames** binders so
  every binding in a function body has a distinct name (the Barendregt
  convention); the core never sees a shadowed name, which is what licenses §6.7's
  never-restored environment entries;
- **const items** → comptime evaluation inlines each use as the resolved value;
  no core form remains;
- **repeat arrays** `[v; n]` → the surface restricts the element to a `Copy`
  type (E0905, verified against the compiler), so the form elaborates to
  `let t = v; [t, …, t]` — one evaluation of the operand, then `n`
  value-context *copies* (§4.2); no non-`Copy` instance exists to need an
  evaluate-once move semantics;
- **postfix `?`** → the enclosing-function early-return desugaring over the
  scrutinized enum (a `match` whose failure arm rebuilds the failure value and
  `return`s it, and whose success arm yields the payload binding). The
  desugaring is ownership-relevant — the scrutinee is *used* (§4.2) and the
  failure arm's `return` is a §5.7 divergence point — which is why it must be
  specified in `02-elaboration.md` rather than treated as transparent sugar;
- **`_` in payload-binding position** → a fresh, unnameable binding, governed
  by §5.6 exactly like its named siblings (an `Affine` payload it covers drops
  at the arm's end, interleaved with the named siblings in the §5.6
  reverse-declaration order; a `Linear` one makes the arm ill-formed).
  The **bare payload-carrying variant pattern** `E.A` — a variant of arity
  `n ≥ 1` written with no binding list — elaborates to the all-wildcard form
  `E.A(_, …, _)` and therefore to `n` such fresh unnameable bindings; it is not
  a separate core form and carries no separate rule. The compiler agrees with
  this story as of RUE-1592 (ratified 2026-08-22): the earlier divergence
  RUE-1270 recorded here — sibling drops skipped, then eagerly pre-body dropped,
  by a partial payload binding, and a linear discarded payload silently
  drop-glued rather than rejected — is resolved in the core's favor, so no
  divergence remains in this area;
- **struct patterns** (`5.1:18`–`5.1:24`, `4.7:42`–`4.7:44`, preview) → the
  sequence of `let`s `5.1:21` states: the initializer bound once to an
  unnameable temporary, then one field-read `let` per field in source order.
  That elaboration is the pattern's whole meaning except over a struct declared
  `linear`. With no destructor, `5.1:23` makes the pattern a complete consuming
  destructure of the temporary: its field reads are partial moves and the
  pattern itself discharges the temporary's obligation. The core has no rule
  for that, since (Use-Declared-Linear-Destructure) §5.1 consumes the whole
  place at the first field read, so **a struct pattern over a declared-`linear`
  head is excluded from the mechanized fragment, pending RUE-2557**, which
  either adds a matching core rule or makes the exclusion permanent. With a
  destructor, `5.1:24` rejects the pattern, so no core image is needed;
- **no-argument `@panic()`** → the message form (§6.12, D-Panic) with the
  fixed message `panic` (verified: the compiler emits the bare word and exits
  101);
- **`for` loops** (`4.8:23`–`4.8:29`) → **deferred, and deliberately given no
  elaboration** (RUE-1600). `4.8:26` makes iteration a shared borrow of the
  collection *for the loop's duration*: the collection stays usable afterward
  and no element is moved out of it. §5.4's loans are strictly call-scoped, so
  the core has no loan extent a loop-duration borrow could elaborate into, and
  §5.8's accessor extent (the enclosing full expression) is not one either.
  Inventing a loop-extent loan class is a change to the *framework*, not a
  desugaring, and belongs with the first-class-reference question already open
  at §5.4 and §9 (item 3) — so `for` has no core image, and this entry states
  the gap rather than papering it. The compiler implements the surface form
  (verified: `for x in a { … }` over an `[T; 2]` with `T` droppable compiles,
  `a[1]` is readable after the loop, and both elements drop exactly once, at
  `a`'s scope exit);
- **`continue`** (`4.8:8/9/10/13`, `4.8:27`) → the enclosing loop's **back
  edge**, never-typed exactly like `break` (`4.8:10`; §5.7). It is not a
  distinct core form and needs no rule of its own (statically it makes the
  `⟨continue, Σ⟩` abrupt-completion context §5.7's loop rules read as a back edge), but the
  elaboration is only half-stated: `break`'s unwind drops are pinned by §6.10's
  `unwind-drops(H, φ', φ)`, and **`continue`'s are not specified here** —
  which scopes the back edge discards, and in what order, is left open, so a
  second implementation cannot derive the iteration-local drop trace from this
  document. The compiler does run the iteration's scope drops at the
  `continue` (verified: a `while` body binding a droppable local drops it once
  per iteration, on the `continue` turn exactly as on the fall-through turn).
  Writing that down is an `02-elaboration.md` obligation, recorded here rather
  than left silent.

**Elaboration prunes unreachable bodies** (RUE-1600). The surface→core mapping
is applied to the bodies reachable from `main`, and only those: the semantic
compilation unit is the root module and its transitive imports, but ordinary
function and method bodies are analyzed *on demand* from `main`, and an error
inside an unreferenced body is not reported at all (`10.5:4`; verified: a
function whose body is `x + true` compiles with an unused-function warning and
no error). Two things rest on this assumption, so it is stated here rather than
assumed silently:

- a function whose parameter type is **uninhabited** — a zero-variant enum,
  which `6.3:12` admits and which can never be constructed — can never be
  called, so it is never reached and never elaborated.
  `enum Never {}  fn absurd(n: Never) -> i32 { match n {} }` is a well-formed
  surface program (verified: it compiles with only an unused-function warning)
  with **no core image**, which is exactly what licenses §5.5's "no `E` here is
  uninhabited" and its exclusion of the zero-arm `match`;
- consequently the §7 theorems quantify over **elaborated** — that is,
  reachable — code. An unreachable surface body lies outside them, and outside
  the compiler's analysis too (`10.5:4`), so the two artifacts are silent about
  exactly the same programs.

**Floating point is in the core (maintainer ruling, 2026-09-10).** `f32` and
`f64` are the `float(32)` and `float(64)` above, with their own statics (§5.8),
their own trap-free dynamics (§6.4), and their equality a stated case of the
structural relation `≈` rather than the out-of-model leaf the RUE-2007 note in
§6.4 used to describe. A value of `float(w)` is modeled as an **abstract IEEE
754 binary-w datum, not a bit pattern**:

```
  𝔽_w  =  { the finite values of IEEE 754 binary-w, with -0 and +0 distinct }
          ∪ { -inf, +inf }
          ∪ { NaN(-), NaN(+) }               -- a NaN carries a SIGN and no payload
```

`3.12:1` fixes exactly this set ("the finite numbers, the two infinities, and
the NaNs, with `-0.0` and `+0.0` distinct values"), and a datum — not a
representation — is what the language's operations observe. The bit-level
question was checked before deciding, because one operation looks like an
exception. `@total_cmp` is specified by `3.12:32` as returning zero "when the
two operands have the same bit pattern", and ADR-0065 §8 orders NaNs "by sign
and payload bit pattern". A NaN's **sign** is therefore observable, and is
modeled: `3.12:44` makes the sign of a produced NaN implementation-defined, and
`3.12:45` says it is observable only through `@total_cmp` or by inspecting the
bits — and Rue offers no way to inspect a float's bits, which leaves
`@total_cmp`. A NaN's **payload** is not observable: `@bitCast` reinterprets an
integer's bits at another *integer* type only (`4.13:118`, `4.13:119`), no
float↔integer reinterpretation intrinsic exists — ADR-0065 §8 records its
absence as the very reason `@total_cmp` had to ship — and no literal, operator,
or intrinsic names a particular payload. Nothing a core program can write
distinguishes two same-sign NaNs, so modeling a payload would add unobservable
state; the residual distance between `3.12:32`'s bit-pattern wording and this
coarser model is recorded as §9 item 5 rather than papered over.

Two model parameters follow from the same paragraphs. Both are fixed per
target, not chosen by a rule:

```
  σ_NaN ∈ { -, + }     -- the sign of a NaN the target's hardware produces (3.12:44, Appendix B.1: negative on
                       --   x86-64, positive on AArch64). Every NaN a §6.4 float rule CREATES is NaN(σ_NaN); a
                       --   NaN merely PROPAGATED from an operand keeps that operand's sign (§6.4).
  rnd_w                -- round to nearest, ties to even: the IEEE 754 default rounding attribute, which 3.12:9
                       --   fixes for literals and 3.12:21 for arithmetic. Rue has no dynamic rounding mode, so
                       --   no rule takes one as an argument.
```

Reduction stays deterministic once `σ_NaN` and the propagation choice — which
operand's NaN comes out when both are NaNs — are fixed, so §6.12's "total,
deterministic, and observable" claim survives unchanged: the differential
oracle fixes both to the target it is comparing against, exactly as `3.12:44`
requires an implementation to document its choice. §9 item 5 carries the
residual; x86-64 and AArch64 both take the first operand's.

**[open]** Raw pointers and `unchecked` code (chapter 9) are
initially *out* of the core and added as a distinguished, clearly-marked
extension; their whole point is to step outside the guarantees the core proves,
so they are modeled separately rather than threaded through every rule.

**Buffer-backed container types are inside the machine; slice statics are not
yet.** The RUE-390 modeling decision is ratified (2026-07-14): the machine's
store is a **block store** (§6.1) — memory blocks, not a
language-level heap — and the buffer-backed abstract data types `ArrayBuf(T)` /
`StrBuf` are brought inside the proved perimeter by specification equations over it
(§6.13), so the §7 theorems now quantify over buffer cells as well
(conditional on the trusted-code obligations of §6.13.5). What remains outside the
*grammar* above: the surface slice forms (`[T]`, `str`, `Str(N)`) and the
mode-position compatibility relation `⊳` that creates views at call sites (the
external-call note in §6.9, string content equality in §6.4, the `⊳` examples
in §5.7). Those mentions remain *forward references* — but they now have
something to refer to: giving slices their §5 statics is the separate slices
work, designed against the view values §6.13.2 already defines.

---

## 3. The multiplicity lattice

Every type has a **qualifier** describing its substructural behavior — how many times
a value of it may be used, and whether it may be discarded (dropped):

```
  qual(T) ∈ { Copy, Affine, Linear }

  Copy    : may be used any number of times (contraction);  may be dropped (weakening).
  Affine  : may be used at most once (no contraction);       may be dropped (weakening).
  Linear  : must be used exactly once (no contraction);      must NOT be dropped (no weakening).
```

Assignment of the qualifier:

```
  qual(int(_,_)) = qual(float(_)) = qual(bool) = qual(unit) = Copy
  qual(never)    = Copy            -- vacuous: no values, so any qualifier is sound; Copy is simplest
  qual([T; n])   = Linear   if n > 0 and qual(T) = Linear
                  = Affine   if n > 0 and qual(T) = Affine
                  = Affine   if n = 0 and qual(T) ≠ Copy    -- carries nothing (3.8:74): droppable, but NOT duplicable
                  = Copy     if qual(T) = Copy      -- includes every n when T:Copy

  For a struct  S { f1: T1, ..., fk: Tk }  with declared attribute attr(S):
    let base = ⊔ { qual(Ti) }            -- the join (Copy ⊑ Affine ⊑ Linear) over fields
    qual(S) = Linear         if attr(S) = linear   OR base = Linear    -- infectious (3.8:58, 3.8:57)
             = Copy           if attr(S) = @copy    (well-formed only if base = Copy and S declares no destructor — 3.8:18, 3.9:31)
             = Affine         otherwise

  For an enum  E { K1(T̄1), ..., Kn(T̄n) }  with T̄i = Ti1..Ti_{ai}:
    qual(E) = ⊔ { qual(Tij) : 1 ≤ i ≤ n, 1 ≤ j ≤ ai }    -- join over EVERY payload component of EVERY variant (6.3:19)
             = Copy   when there are no payload components  -- discriminant-only ⇒ empty join ⇒ Copy (6.3:19, 3.8:2)
```

These equations are a definition by recursion, and the recursion is
well-founded because the prose makes it so. A struct's fields and an enum's
payload components may name other declared types — a struct field may be an
enum, an enum payload a struct — so read literally the struct and enum
equations are mutually recursive, and a by-value cycle such as
`struct S { x0: E }` / `enum E { K(S), L }` would satisfy both at more than one
assignment. `3.0:5` forbids exactly that: a declaration that contains itself by
value, directly or through other declarations' fields, payloads, or array
elements, is ill-formed (E0483 — the compiler reports the cycle, `S -> E -> S`).
The **by-value "names" relation** over declarations — `S` names `T` when a
field of `S`, a payload component of `S`, or the element type of such a field
or component has type `T` — is therefore well-founded on every program the
core admits, `qual` is defined by recursion on it, and each declaration's
qualifier is the unique solution of its equation. A mechanization may record each
declaration's qualifier and check the equation instead of recomputing it, as long
as the check is stated over the whole environment at once: checking structs
given the enums' qualifiers and enums given the structs' is the same condition
only because no cycle exists.

`qual(float(w)) = Copy` is stated by the prose: `3.12:2a` classifies both
float types as Copy and `3.8:2` lists them, so the core takes `Copy` directly
(the derivation from `3.12:26`, `3.9:31`, and `3.8:58` that an earlier draft
relied on now merely agrees with it).

An enum has no `@copy`/`linear` attribute of its own: its qualifier is exactly the
join of its variants' payload qualifiers (`6.3:19`). It is `Copy` iff every payload
of every variant is `Copy` (a discriminant-only enum, whose join is empty, is the
degenerate `Copy` case); `Affine` if some payload is `Affine` and none `Linear`;
`Linear` if some payload is `Linear` — and a `Linear` enum must be consumed
exactly like a `Linear` struct (`6.3:19`, matching ADR-0039). The join is over
*all* variants because the active variant is not known statically; the qualifier is
the type's worst case, while the *drop* at run time touches only the active
payload (§5.6, §6).

The lattice order is `Copy ⊑ Affine ⊑ Linear` (more restrictive is higher); `⊔`
is the least upper bound. **Infectiousness is just the join**: a struct is at
least as restrictive as its most-restrictive field. A `@copy` declaration is
well-formed only when the field join is already `Copy` (`3.8:18`) and the struct
declares no destructor (`3.9:31`); a `linear` declaration forces `Linear`
regardless of fields.

A struct that declares a **destructor** must not declare a field whose type
carries a linear value (`3.9:44`) — neither a field of a `linear` struct type
nor one that is linear by infection, at any depth. `3.9:34` forbids moving a
field out of a value whose type declares a destructor, so such a field could
be discharged only by the drop glue §6.11 runs *after* the destructor, which
is exactly the implicit discard of a linear value §5.6 forbids. This is the
declaration-site half of the same destructor/linear separation whose
field-move half is `3.9:34`, and it is a well-formedness condition on the
declaration rather than a clause of `qual(S)`: the assignment above is stated
for declarations that already satisfy it, and a violation is rejected where
the struct is declared (E0462) rather than at a use. A *declared*-`linear`
struct may still have a destructor when none of its fields carries a linear
value, and a struct with no destructor may carry linear fields freely — which
is how a `Linear`-by-infection struct reaches §5.3's `@drop` at all.

A zero-length array of a non-`Copy` element type is `Affine`, not `Copy`:
prose `3.8:74` grants it *droppability* only — its must-consume obligation is
vacuously satisfied because it holds no values — and says nothing about
duplicability. The compiler agrees: `let b = a; let c = a;` on an `[NC; 0]`
with `NC` non-Copy is a use-after-move error (E0205). (An earlier draft of
this table classified every `[T; 0]` as `Copy`; that over-granted contraction
— RUE-526.)

> This replaces the prose enumerations `3.8:2` (the Copy list, which includes
> discriminant-only enums), `3.8:3` (structs affine by default), `3.8:18/20`
> (`@copy` field constraint), `3.8:57/58` (carries-linear, infectious), and
> `6.3:19` (enum multiplicity = the payload join) with one lattice and one join.

There is no fourth qualifier. Explicit duplication of an `Affine` value is an
ordinary function `g_dup : S -> S`, needing no directive and no lattice
change — the former `@handle` directive was retired on exactly this
observation (RUE-199).

---

## 4. THE KEYSTONE: places, values, and *use*

Rue's prose says a value is moved when it is "assigned to another variable,
passed as an argument, or returned" (`3.8:7`); that a linear value is consumed
when "passed, returned, or destructured" (`3.8:33`); and that Copy values may be
"used" repeatedly (`3.8:9`). These are three overlapping, individually incomplete
enumerations of one underlying notion. The core defines that notion once.

### 4.1 Place context vs. value context

Every occurrence of a place expression `p` in a program sits in exactly one of two
syntactic contexts:

- **Place context** — the occurrence denotes a *location*, and the value stored
  there is not consumed by appearing here. There are exactly these place
  contexts:
  - the target of an assignment: the `p` in `assign p = e`;
  - the base of a projection: the `p` in `p.f` and the `p` in `p[e]`;
  - the operand of a by-reference argument: the `p` in `inout p` and `borrow p`;
  - the operands of an equality compare: the `p` in `p ≟ e` and `e ≟ p` (`==`
    / `!=`). Equality **borrows** its operands — each operand place is read
    through a shared loan, its value inspected but not consumed, exactly as a
    `borrow p` argument (`4.3:3f`). An affine or linear operand is therefore
    still Owned afterward and its move obligation is undischarged; `let c = a;
    a == b` is well-formed. (Contrast: arithmetic/bitwise `⊕` operates only on
    `Copy` scalars, so *its* operands are ordinary value-context uses below —
    the copy-vs-borrow distinction is immaterial there.)
- **Value context** — every other occurrence. The occurrence must *produce a
  value*: operands of an arithmetic or bitwise `⊕` (always `Copy` scalars, so
  the use copies), the scrutinee of `if`/`match`, a struct-field or
  array-element initializer, a by-value argument `e`, the operand of `return`,
  the tail expression of a `let`/`;`-sequence, and so on.

### 4.2 Definition: *use*

> **Definition (use).** A **use** of a place `p` of type `T` is the appearance of
> `p` as an expression in *value context* (the `e ::= p` production of §2). Its
> effect is selected first by the static use plan recorded during elaboration
> (§5.1), then by `qual(T)`. A declared-linear destructure plan is the
> central override: it consumes the selected enclosing place even when `T` is
> `Copy`, and transfers the selected leaf while disposing of the residue.
>
> - if the plan is `Declared(d,π)`, the use applies
>   `(Use-Declared-Linear-Destructure)` (§5.1), consuming `d` and producing the
>   selected leaf;
> - if the plan is `Untrackable(DeclaredLinearDynamic)`, the use is ill-formed: an
>   untrackable index cannot identify the declared-linear destructure target;
> - otherwise, if the plan is `Untrackable(OrdinaryDynamic)` and `qual(T) = Copy`,
>   the use **copies** —
>   the value at `p` is duplicated and `p` remains in whatever ownership state
>   it had;
> - otherwise, if `qual(T) ∈ {Affine, Linear}`, the use **moves** (equivalently,
>   *consumes*) — the value at `p` is transferred out; `p` becomes `MovedOut`
>   (§5). A later use of `p`, or of any place under it, is ill-formed; and `p` is
>   not dropped at scope exit.
>
> A use of a *projection* `p.f` (or `p[c]` with `c` a constant) in value context
> is ordinarily a **partial** move: it moves exactly the sub-place `p.f`, leaving sibling
> sub-places of `p` in their prior state (`3.8:22`). A use of a whole place moves
> the whole place — and requires the whole place: using an aggregate any of
> whose sub-places is already `MovedOut` is ill-formed (`3.8:26`; the
> `fully-owned` premise of §5.1).

For the declared-linear plan, write `dl(Γ,p) = (d, π)` when `d` is the longest proper
prefix of the projected place `p` whose type is a struct declared `linear`, and
`π` is the nonempty path from `d` to the selected leaf. `dl` is defined only
when every index in the complete path is a compile-time constant; an
untracked/dynamic index makes it undefined. Thus `d` is the smallest enclosing
declared-linear place, not necessarily the root binding. The selected path may
pass through nested structs and constant-index arrays. The ordinary partial
move rule remains in force when no declared-linear plan or applicable fallback
plan is recorded, including for structs that are linear only by infection. A
projection rooted at a destructor's own `self` never receives a declared-linear
plan: Copy reads are ordinary observations, while moves of `self` or its fields
are rejected by the destructor rules (3.9:33–34).

For an untrackable path, elaboration records an explicit `uf(Γ,p)` annotation
instead of leaving the dynamic semantics to rediscover `Γ`. It records whether
the path has an applicable declared-linear prefix; the destructor's own `self`
is excluded as above. Such a prefix makes a value-context use ill-formed: the
selected place cannot be identified precisely, so the existing E0904
dynamic-index restriction applies. Without an applicable prefix, the path uses
`OrdinaryDynamic` (including its existing move rejection). The
complete use plan is therefore `Declared(d,π)`, `Untrackable(uf(Γ,p))`,
`Ordinary`, or `Borrowed` (for by-reference/equality place reads), and is
carried into §6 as elaboration metadata.

Two static restrictions bound *which ordinary partial moves* may be made:

- **No moves out of a destructor-bearing value** (`3.9:34`, E0456): a partial
  move of `p.f` (or `p[c]`) is ill-formed if the type of `p` — or of any
  enclosing place along the path — declares a user destructor. The destructor
  runs on the whole value at drop and would observe the moved-out part. Borrowing such a
  sub-place, or moving the *whole* value, remains legal.
- **Element moves only at the root** (`3.8:68`, E0904): an index step `[c]`
  may appear in a moved path only applied directly to the root binding — `x[c]`
  or `x[c].f…` moves are legal (for constant `c`), but an array reached through
  any projection (`x.f[c]`), or indexed by a non-constant, cannot be moved out
  of. This is what keeps Σ's constant-index path tracking finite and decidable.

That is the entire notion. Everything the prose enumerated is now a corollary:

| Prose rule | Now a corollary of §4.2 |
|---|---|
| `3.8:5` use-after-move is an error | using `p` requires `p` Owned (§5); a moved `p` is MovedOut |
| `3.8:7` moved when assigned / passed / returned | all three are value contexts ⇒ uses ⇒ moves (for non-Copy) |
| `3.8:9/11` Copy used repeatedly / copied into params | Copy use = copy and ownership state unchanged unless a declared-linear projection plan overrides it |
| `3.8:22` field access is a partial move | the projection clause of §4.2 |
| `3.8:33` linear consumed when passed/returned/destructured | value-context use of a Linear place moves it; a declared-linear projection plan consumes its enclosing place even for a Copy leaf |
| `3.8:53/54` reading a Copy field through a moved ancestor is an error | the base `p` of `p.f` must be Owned (§5, ProjRead) |
| `4.3:3f` equality borrows its operands | equality operands are *place context* (§4.1), not a value-context use ⇒ no move; a shared loan for the compare |

The prose paragraphs above should be **rewritten** to reference this single
definition rather than re-list contexts. (This is the concrete form of the
"implicit return" fix, applied to ownership: name the compositional rule, delete
the folk enumeration.)

### 4.3 The analogous fix for expression value (the "implicit return" item)

The same discipline resolves the original complaint. There is no "implicit
return." Instead, two compositional rules (dynamic semantics, §6):

- a `let x = e1 ; e2` sequence, and a bare `e1 ; e2`, **evaluate to the value of
  their tail** (`e2`);
- a function call **evaluates to the value its body evaluates to** (§6, Call/Ret).

A function "with no `return`" returns its body's value because *its body is an
expression that evaluates to a value* — not because of any implicit action. The
prose `6.1:4/5` and the block chapter `4.5` are rewritten to state these two
rules; the word "implicit" disappears.

---

## 5. Static semantics: typing with ownership

<a id="core:5:1"></a>**[core:5:1]** Ownership is flow-sensitive, so the type judgment threads an **ownership state**.

```
  Ownership state
    Σ : Path ⇀ { Owned, MovedOut }        -- absence of a path ⇒ Uninit (not yet bound / fully moved)
    Path ::= x | Path.f | Path[c]         -- static access paths; array index tracked only for constants c

  Type context
    Γ : x ⇀ (T, μ)     -- the declared type and mutability mark of each in-scope binding (both fixed at the binder;
                       --   Γ ⊢ x : T abbreviates the type component, and μ(x) reads the mark)

  Loan state (for exclusivity)
    Λ : set of currently-outstanding loans, each  ( root(p), {shared | exclusive} )

  Result sorts (what the judgment's right-hand side may be)
    R ::= T                      -- a VALUE of type T: every rule in §5 except (Accessor-Call)
        | place(m, T)            -- a PLACE of type T held under a loan of mode m ∈ {shared, exclusive}
                                 --   (§5.8, (Accessor-Call), ADR-0062); admissible in PLACE contexts only (§4.1)
```

<a id="core:5:2"></a>**[core:5:2]** `Σ(p)` is the state recorded for the exact path `p`. A base path can be `Owned`
while one of its descendants is `MovedOut` after a partial move; rules that hand
an aggregate to another context therefore use the stronger predicate
`fully-owned(Σ,p)`, meaning `Σ(p)=Owned` and no path strictly under `p` is
`MovedOut`. A place `p` is **mutable** when its root is a `μ = mut` binding (a
`let mut` local or a `mut`-marked by-value parameter — the grammar's binding
mark, §2, which elaboration carries over from the surface `mut`), an `inout`
parameter, or a projection through either; unmarked bindings, unmarked
parameters, and `borrow` parameters are not mutable roots. The mark is
static-only: no §6 rule consults it, and it has no dynamic image — mutability
is a well-formedness discipline, not a runtime property. (RUE-1279: an earlier
draft's binding form had no mark, leaving this paragraph and (Assign)'s
mutability premise undefined for every elaborated program.)

<a id="core:5:3"></a>**[core:5:3]** The main judgment:

```
    Γ ; Σ ; Λ  ⊢  e  ⇒  R  ⊣  Σ'
```

<a id="core:5:4"></a>**[core:5:4]** read: "under bindings Γ, starting ownership Σ and loans Λ, expression `e` is
well-formed, has result sort `R`, and leaves ownership Σ'." Every rule below
writes `T` for `R` — the value case, and the only one until §5.8. The single
place-sorted result is (Accessor-Call)'s `place(m, T)` (RUE-1600: the sort was
used there before it was introduced); §4.1's place contexts are exactly where
such a result may appear, and §5.8 enumerates them. (Λ is scoped to a single call
and does not change across `e`; it is threaded only so the use/assign rules can
consult it — see 5.4. It is written on the turnstile, not on the output, for that
reason.)

<a id="core:5:5"></a>**[core:5:5]** **Λ is ambiently empty in the current core** (RUE-526 hygiene note): (Fn)
checks every body under `∅`, and (Call) builds `Λ_call` but discharges it
*locally* — by the consistency check and by rechecking `fully-owned` for every
loaned root against the state at call entry — rather than threading it into the
argument subexpression judgments. So the "not loaned in Λ" premises of
(Use-Copy)/(Use-Move)/(@Drop)/(Assign) can never fire today; they are retained
because they become load-bearing the moment any extension lets a loan span a
judgment (first-class references, §5.4's **[open]**, or argument-list
threading). This is not a soundness gap for the current language: loans begin
at call entry, *after* all argument evaluation (see (Call)), so a mutation or
overwrite of a to-be-loaned root inside a sibling argument completes before the
loan exists — the loan then observes the new, valid value (verified against the
compiler: the overwrite's drop glue runs during argument evaluation and the
callee reads the updated value through the borrow) — and a *move* of a loaned
root anywhere in the argument list is caught by the entry recheck (prose
`6.1:36`, E0208).

<a id="core:5:6"></a>**[core:5:6]** Function bodies are checked with an entry ownership state and parameter
discipline determined by the signature:

```
  g : fn (m1 x1:T1, ..., mm xm:Tm) -> Tr { e_body }
  Γ0 = [x1↦T1, ..., xm↦Tm]
  Σ0 = [xi↦Owned for every parameter xi]
  Γ0;Σ0;∅ ⊢ e_body ⇒ Tr ⊣ Ωf              Ωf = Σf;Δf  or  ⊥;Δf
  Δf has no ⟨break, _⟩ and no ⟨continue, _⟩      -- a break outside a loop is ill-formed (§5.7)
  Ends = { Σf | Ωf = Σf;Δf } ∪ { Σ_edge | ⟨κ, Σ_edge⟩ ∈ Δf, κ ∈ {ret, diverge} }
  for every by-value parameter xi (mi = ∅) and every Σ_edge ∈ Ends:
    ¬ residual-linear(Σ_edge, xi, Ti)            -- §5.6 at this edge; ⟨panic, _⟩ abrupt-completion contexts are exempt (the process aborts)
  for every parameter xi:
    mi = borrow  ⇒ xi and every path under xi is read-only, never moved out, and may be re-lent only as borrow
    mi = inout   ⇒ xi may be read, written, and forwarded, but never moved out
    mi = ∅       ⇒ xi is an owned by-value local subject to the ordinary use/drop rules
  ───────────────────────────────────────────────────────────────────────── (Fn)
  g is well-formed
```

<a id="core:5:7"></a>**[core:5:7]** `Ωf` carries the normal ownership state (if one exists) together with every
reachable diverging edge and the state in force there, so the rule reads the
edge snapshots off the judgment itself rather than off the shape of the
derivation (RUE-2234's judgment-form rewrite; earlier text projected an
`edge-observations` set out of the derivation tree). The
`residual-linear` premise is §5.6's scope-exit obligation stated *in* the
judgment rather than beside it (RUE-1600). The body's end is where the
by-value parameters' scopes end, so a parameter still carrying linear content
in `Σf` is a leak, exactly as a `let` binding would be; body-local bindings
discharge the same obligation at their own scope exits inside `e_body` (§5.6),
and `borrow`/`inout` parameters are exempt because the caller owns them
(`3.8:62`). Without this, `Σf` was derived by (Fn) and then never used, and the
must-consume check — the entire point of the `Linear` qualifier — lived only in
§5.6's prose. Verified against the compiler: a by-value `linear` parameter the
body never consumes is E0406 ("parameter 't' is passed by value, so this
function owns it and must consume it"), as is a body-local `let` binding of
one.

<a id="core:5:8"></a>**[core:5:8]** Its second clause covers the paths that never reach a normal state. A body
ending in `return` has `Ωf = ⊥;Δf` (§5.7) with no normal state to discharge at: the function's scopes
end at the `return` instead, so the obligation must hold in the state its
`⟨ret, Σ_edge⟩` abrupt-completion context records — the state in force *there* — the same "consumed on only some paths" discipline §5.5's join applies
to branches (`3.8:50`). **Compiler agreement (RUE-1614, resolved).** The
divergence recorded here — the obligation checked only at fall-through scope
exits, so a linear binding consumed on the fall-through path but still live
across a conditional early `return` was accepted, its destructor running on
the return path (an implicit drop of a value the program never consumed,
which is what `3.8:32/62/66` forbid) — **no longer reproduces** (re-verified
2026-08-23, RUE-1614). The compiler now enforces the residual obligation at
every early-exit edge, against the state in force at the edge after the
operand's own consumptions: `return` and the `?` failure path check every
open scope plus the by-value parameters (a destructor's `self` stays exempt,
`3.8:62`), and `break`/`continue` check exactly the scopes the edge unwinds,
so a linear bound outside the loop stays consumable after it. The surface
spec's `3.8:51` — which had stated the diverging-path exemption broadly
enough to read as an amnesty — now states the same edge rule.

<a id="core:5:9"></a>**[core:5:9]** The `borrow` and `inout` restrictions are **callee-polarity** rules: the caller
may not touch a lent place while the loan is live, while the callee may touch the
parameter only in the mode it received. They are not represented by inserting the
parameters into ambient `Λ`; doing so would make an `inout` parameter unreadable
by the ordinary `(Use-Copy)` premise.

### 5.1 Use and copy (the keystone, as a rule)

<a id="core:5.1:1"></a>**[core:5.1:1]**

```
  Γ ⊢ p : T       planΓ(p) = Ordinary(Copy,T)
  Σ(p) = Owned         p not exclusively loaned in Λ
  ───────────────────────────────────────────────────────────────────────── (Use-Copy)
  Γ ; Σ ; Λ  ⊢  p  ⇒  T  ⊣  Σ

  Γ ⊢ p : T       planΓ(p) = Ordinary(qual(T),T)
  qual(Γ ⊢ p : T) ∈ {Affine, Linear}    fully-owned(Σ, p)    p not loaned in Λ
  no proper prefix of p has a type that declares a destructor       -- 3.9:34 (E0456); moving the WHOLE value is fine
  any index step in p is a constant [c] applied directly to the root binding    -- 3.8:68 (E0904)
  ───────────────────────────────────────────────────────────────────────── (Use-Move)
  Γ ; Σ ; Λ  ⊢  p  ⇒  T  ⊣  Σ[ p ↦ MovedOut,  and every path strictly under p removed ]
```

```
  Γ ⊢ p : T       planΓ(p) = Untrackable(OrdinaryDynamic,T)
  qual(T) = Copy  Σ(p) = Owned    p not exclusively loaned in Λ
  no applicable declared-linear prefix in p
  ─────────────────────────────────────────────────────── (Use-Untrackable-Dynamic-Copy)
  Γ ; Σ ; Λ ⊢ p ⇒ T ⊣ Σ
```

<a id="core:5.1:2"></a>**[core:5.1:2]** There is no successful static rule for `Untrackable(OrdinaryDynamic,T)` when
`qual(T) ∈ {Affine,Linear}`: the existing dynamic-index move restriction
rejects that use. There is also no successful static rule when an untrackable
path has an applicable declared-linear prefix: that use is rejected with E0904
because its destructure target cannot be tracked without a compile-time index. The
destructor-`self` exemption above classifies its Copy reads as
`Untrackable(OrdinaryDynamic)` without a declared-linear plan.

<a id="core:5.1:3"></a>**[core:5.1:3]** The ordinary rules above are selected only when elaboration records the
corresponding `Ordinary` plan. They are overridden for a statically trackable projection
whose path has a declared-linear prefix. Define the ordered residue traversal
`residue(T, π)` recursively: at a struct step, visit fields in declaration
order, recurse into the selected field, and retain every unselected field; at
an array step, visit elements in ascending constant-index order, recurse into
the selected element, and retain every unselected element. The traversal ends
at the selected leaf, which is not residue. `linear-residue(T, π)` is true when
one of the retained places carries a linear value (and false for an empty
array's empty traversal). `drop-residue(T, π)` is the subsequence of that same
traversal whose retained places are legally droppable; it is ordered by the
traversal, so nested residue is visited before a later sibling.

```
  Γ ⊢ p : T       planΓ(p) = Declared(d,π) -- §4.2: longest declared-linear prefix
  Γ ⊢ d : S       S is a struct declared `linear`
  fully-owned(Σ,d)       d not loaned in Λ
  ¬ linear-residue(S,π)
  no proper prefix q of p has a user-defined destructor
                                      -- every enclosing value, including d (3.9:34)
  ───────────────────────────────────────────────────────── (Use-Declared-Linear-Destructure)
  Γ ; Σ ; Λ ⊢ p ⇒ T ⊣ Σ[ d ↦ MovedOut, and every path strictly under d removed ]
```

<a id="core:5.1:4"></a>**[core:5.1:4]** Here `T` is bound by the `Γ ⊢ p : T` premise as the type of the selected leaf;
the rule consumes the place `d`, not necessarily the root binding, and leaves
declared-linear ancestors owned.
The dynamic counterpart (§6.3) returns the selected leaf and immediately
executes `drop-residue(S,π)` exactly once before the consumed place becomes
`MovedOut`. A whole-value custom destructor on `d`, or on any enclosing value
along the path from the root to `d`, is therefore unsafe for this projection;
the same all-enclosing-value restriction as 3.9:34 applies even though only
`d` is consumed. A destructor on a legally droppable unselected residue is run
by its ordinary drop glue. The `linear-residue` premise rejects the access
before any residue can be silently dropped. An untrackable path is not treated
as ordinary merely because `dl` is undefined: a declared-linear prefix selects
the E0904 rejection, while a path without one uses
`Untrackable(OrdinaryDynamic)`. By-reference and equality operands are
`Borrowed` place uses and do not invoke this rule.

<a id="core:5.1:5"></a>**[core:5.1:5]** The `(Use-Copy)` and `(Use-Move)` rules are read only with an `Ordinary` plan;
this prevents overlap when a selected leaf is Copy inside a declared-linear
destructure or an ordinary untrackable dynamic read. §5.3's `(@Drop)` and
`(@Drop-Copy)` are read the same way: `@drop(p)` leaves `p` `MovedOut`, so
where elaboration records `Declared(d,π)` for `p` the intrinsic consumes `d`
and destroys its droppable residue exactly as a use does, rather than marking
the projected leaf alone. It then runs the **selected leaf's** own drop glue
(§6.11) — the one step a use does not take, because a use hands that leaf to
its context instead — so the residue's drops precede the leaf's. Verified
against the compiler: after
`@drop(d.f)` on a `d` of declared-`linear` type — for a `Copy` field `f` as
much as for a droppable one — a later use of `d` is E0205, so the whole of `d`
was consumed; and `@drop(x.b)` on `linear struct L { p: S1, b: S2 }` runs
`p`'s destructor before `b`'s.
The rule is intentionally distinct from infectious linearity: a struct that is
linear only because a field carries a linear value follows ordinary partial
move and residual checking.

<a id="core:5.1:6"></a>**[core:5.1:6]** `fully-owned(Σ, p)` (§5 preamble) is the **no-use-after-move** premise
strengthened to the whole subtree (`3.8:5/24/26/53`): a use requires that `p`
owns its value *and* that no sub-place of `p` has been partially moved out —
handing an aggregate with a moved-out part to a new owner is ill-formed (`3.8:26`; the
compiler's E0205 "use of partially moved value"). (Use-Copy) needs only
`Σ(p) = Owned`: every sub-place of a `Copy` type is itself `Copy`, so no
descendant can be `MovedOut`, and the two premises coincide there. The second
(Use-Move) premise is the destructor-field restriction and the third the
root-index restriction, both from §4.2. `Use-Move` records the consumption; the
`p not loaned` premise forbids moving a place that is currently borrowed
(`3.8`/exclusivity). Reading a place that is only *projected from* uses the
ProjRead rule instead:

```
  Σ(p) = Owned      -- the base must currently own its storage (3.8:53)
  ───────────────── (Owned-Base)         -- side condition used by p.f / p[e] in any context
```

### 5.2 Assignment and reinitialization

<a id="core:5.2:1"></a>**[core:5.2:1]**

```
  Γ ; Σ ; Λ ⊢ e ⇒ T ⊣ Σ1       Γ ⊢ p : T       (mutability & loan side-conditions)
  Σ1(p) = MovedOut  ∨  ¬carries_linear(T)                  -- 3.8:77: no implicit linear drop-on-overwrite
  p takes an index step at array place a  ⇒  fully-owned(Σ1, a)   -- 3.8:72, 7.1:46: a = the outermost such place
  p's prior value, if Owned and droppable, is dropped BEFORE the store (dynamic, §6)
  ─────────────────────────────────────────────────────────────────────────────── (Assign)
  Γ ; Σ ; Λ ⊢ (assign p = e) ⇒ unit ⊣ Σ1[ p ↦ Owned ]      -- reinitialization (3.8:55)
```

<a id="core:5.2:2"></a>**[core:5.2:2]** Assigning to a `MovedOut` place makes it `Owned` again (`3.8:55/56`). Assigning to
an already-`Owned` place whose type does **not** carry a linear value drops the old
value first (`3.8` overwrite-drop). Overwriting an already-`Owned` place whose type
*does* carry a linear value is **ill-formed** (`3.8:77`): the second premise, checked
on the post-RHS state `Σ1`, admits the assignment only when `p` is `MovedOut` (the
reinitialization idiom, where there is nothing to drop) or `T` carries no linear
value. This closes the theorem-5 hole (RUE-387): without it, the overwrite-drop
would implicitly consume a linear value that the program never explicitly consumed.
The `Σ1` (rather than `Σ`) reading of the premise makes `p = e` legal when `e` itself
consumes `p` (`x = f(x)`), matching the RHS-first drop order.

<a id="core:5.2:3"></a>**[core:5.2:3]** **The array side condition, as a premise.** Writing *into* an array while any
element is moved out is rejected (`3.8:72`, `7.1:46`, E0480). The third premise
states it: where `Γ ⊢ p : T` reaches its leaf through an index step taken at an
array place — `a[c] = e` and `a[c].f = e` alike — the rule demands
`fully-owned(Σ1, a)` of the **outermost** such place `a`. (Any array place on
the path would do, since `fully-owned` is hereditary; the outermost is the one
the mechanization checks.) That is **stronger** than the second
premise read at `p`: `Σ1(p) = MovedOut ∨ ¬carries_linear(T)` at `a[c]` would
admit reinitializing exactly the element that was moved out, and `3.8:77`
forbids it in as many words — "assigning into the array — to an element or
through an element — is itself an error …, including at the exact constant
index that was moved out" — because an element write does not reinstate
per-element ownership (`7.1:46`). The recovery is the whole-array reassignment
`a = […]`, which is this rule's ordinary case (no index step is *taken* at the
array) and which makes every element `Owned` again. A runtime index can never
establish `Σ1(p) = MovedOut`, so a linear element assignment through one is
always rejected.

### 5.3 Sequencing, discard, and the linear leak check

<a id="core:5.3:1"></a>**[core:5.3:1]** Expression evaluation carries an output result `Ω`: an optional normal
ownership state together with the set of **abrupt-completion contexts** made by the
reachable diverging edges of the expression:

```
  Ω ::= Σ;Δ | ⊥;Δ
  Δ ::= finite set of ⟨κ, Σ_edge⟩          -- the ownership state in force where the edge fires
  κ ::= ret | break | continue | diverge | panic
```

<a id="core:5.3:2"></a>**[core:5.3:2]** `Σ;Δ` means that evaluation can reach the next expression normally with state
`Σ` and may also leave through the edges in `Δ`; `⊥;Δ` means it cannot
complete normally. A `⟨ret, Σ_e⟩` abrupt-completion context is made by a `return` firing in
state `Σ_e`, `⟨break, Σ_e⟩` by a `break`, `⟨diverge, Σ_e⟩` by a loop entered in
state `Σ_e` that never exits or by a call, in state `Σ_e`, to a callee declared
`never`, and `⟨panic, Σ_e⟩` by the explicit process-aborting edge;
`⟨continue, Σ_e⟩` is made by no rule of this section (§5.7 says what it is
for). Write `Δ − κ` for `Δ` with every abrupt-completion context of kind `κ` removed, and
`Δ ∋ κ` for "some abrupt-completion context in `Δ` has kind `κ`". The **provenance** `δ(Δ)` is
the projection that forgets the states and folds the exit kinds together:

```
  δ(Δ) ⊆ {⊥_exit, ⊥_diverge, ⊥_panic}
  ⊥_exit ∈ δ(Δ)     iff  Δ has a ⟨ret, _⟩, ⟨break, _⟩, or ⟨continue, _⟩
  ⊥_diverge ∈ δ(Δ)  iff  Δ has a ⟨diverge, _⟩
  ⊥_panic ∈ δ(Δ)    iff  Δ has a ⟨panic, _⟩
```

<a id="core:5.3:3"></a>**[core:5.3:3]** Every consumer that needs only *whether* a kind of edge is reachable — §5.5's
join, §5.6's exemption of the panic edge — reads `δ(Δ)`; the consumers that
need the state *at* an edge — (Fn)'s residual check and the loop rules' back-edge
and exit sets (§5.7) — read `Δ` itself.

<a id="core:5.3:4"></a>**[core:5.3:4]** **Threading.** Every rule of §5 written with bare states — `⊣ Σ₁`, `⊣ Σ₂`, … —
is read over `Ω`: a premise `⊣ Σᵢ` abbreviates `⊣ Σᵢ;Δᵢ` (the subexpression
can complete normally, and may also leave through the edges in `Δᵢ`), and the rule's
conclusion `⊣ Σ'` abbreviates `⊣ Σ';(Δ₁ ∪ … ∪ Δₙ)` over the premises the rule
derives. So (Seq), (Let), (Assign), (Call), the aggregate, projection, and
operator rules of §5.8, and every strict context carry a `break` or `return`
reachable inside a subexpression outward whether or not it sits in tail
position — a `break` in an `if` in a `let` initializer reaches the enclosing
(Loop-Break) exactly as one in the body's last statement does. Only the rules
that say more about `Δ` than this union are written out over `Ω`: the
`-Bottom` rules, (Seq) and (Let) (whose tail may itself diverge), (Sub-Never),
the branch join (§5.5), the §5.7 forms, (Fn), (Call-Bottom), and (Panic).
Where a rule adds the abrupt-completion contexts of a prefix that can complete normally to an outcome, it writes
`Ω ⊕ Δ`: `(Σ';Δ') ⊕ Δ = Σ';(Δ' ∪ Δ)` and `(⊥;Δ') ⊕ Δ = ⊥;(Δ' ∪ Δ)`, so the
outcome keeps its own normal-or-divergent shape and gains the prefix's
edges. A conclusion written `⊣ Σ'` with no premise deriving a `Δ` is
`Σ';∅`. This is separate from the surface result type:
a call with a diverging argument may retain its declared result type while
producing that argument's provenance. The dead-source checker may still visit
unreachable syntax for diagnostics, but those visits do not derive a reachable `Σ`.

<a id="core:5.3:5"></a>**[core:5.3:5]** Strict evaluation contexts evaluate their hole before the surrounding
construct can produce its value. Let `E_strict` range over the operand,
receiver, argument, initializer, condition, index, and field/value positions of
assignment, calls, aggregates, projections, strict operators, and intrinsics.
Short-circuit `&&` and `||` are derived as conditionals (§2.4) and are not
strict in their right operand. The generic propagation rule is:

```
  Γ ; Σ ; Λ ⊢ e ⇒ T ⊣ ⊥;Δ_e
  ─────────────────────────────────────────────── (Strict-Bottom)
  Γ ; Σ ; Λ ⊢ E_strict[e] ⇒ T_E ⊣ ⊥;Δ_e
```

<a id="core:5.3:6"></a>**[core:5.3:6]** `T_E` is the construct's ordinary surface result type (for example `unit` for
assignment or `Tr` for a call); strict evaluation does not rewrite it to
`never`. A non-strict context such as a sequence tail is not in `E_strict`:
(Seq) and (Let) below carry a divergent tail through their own conclusion. This single rule covers assignment,
aggregate construction, indexing/field access, call receivers and arguments,
intrinsic operands, and control-flow conditions without duplicating one bottom
rule per syntax form.

```
  Γ ; Σ ; Λ ⊢ e1 ⇒ T1 ⊣ Σ1;Δ_1    T1 ≠ never   carries_linear(T1) = false -- 3.8:64
  Γ ; Σ1 ; Λ ⊢ e2 ⇒ T2 ⊣ Ω_2                        -- Ω_2 = Σ2;Δ_2 or ⊥;Δ_2
  ─────────────────────────────────────────────────────────────────── (Seq)
  Γ ; Σ ; Λ ⊢ (e1 ; e2) ⇒ T2 ⊣ Ω_2 ⊕ Δ_1

  Γ ; Σ ; Λ ⊢ e1 ⇒ T1 ⊣ ⊥;Δ_1
  ─────────────────────────────────────────────────────────────────── (Seq-Bottom)
  Γ ; Σ ; Λ ⊢ (e1 ; e2) ⇒ never ⊣ ⊥;Δ_1

  Γ ; Σ ; Λ ⊢ e1 ⇒ T1 ⊣ Σ1;Δ_1       Γ, x:T1 ; Σ1[x ↦ Owned] ; Λ ⊢ e2 ⇒ T2 ⊣ Ω_2
  ───────────────────────────────────────────────────────────────────────────── (Let)
  Γ ; Σ ; Λ ⊢ (let x = e1 ; e2) ⇒ T2 ⊣ Ω_2 ⊕ Δ_1

  Γ ; Σ ; Λ ⊢ e1 ⇒ T1 ⊣ ⊥;Δ_1
  ─────────────────────────────────────────────────────────────────── (Let-Bottom)
  Γ ; Σ ; Λ ⊢ (let x = e1 ; e2) ⇒ never ⊣ ⊥;Δ_1
```

<a id="core:5.3:7"></a>**[core:5.3:7]** Discarding a value whose type *carries a linear value* is ill-formed (`3.8:64` —
`carries_linear(T)` is `qual(T) = Linear` lifted through the aggregates: the
field join for a struct, the element type for an array **of nonzero length**
(a zero-length array carries nothing, `3.8:74` — which is why §3 gives it the qualifier
`Affine`, droppable, when its element type is non-Copy), and the **payload join
over all variants** for an enum (`6.3:19`) reaching Linear). Because `qual` is
itself defined as exactly these joins (§3), `carries_linear(T) ⟺ qual(T) =
Linear` for every type — including enums, whose qualifier is the payload join, and
zero-length arrays, whose qualifier never reaches Linear.
`let x = e1 ; e2` is like `Seq` but binds `x` (with `x` Owned in Σ for `e2`) and
imposes no discard check on `e1`.

<a id="core:5.3:8"></a>**[core:5.3:8]** (Seq) and (Let) require only the *prefix* to complete normally: a tail that diverges —
`(unit ; loop { unit })`, `let x = 1 ; return x` — makes the whole sequence
divergent, `Ω_2 = ⊥;Δ_2`, with the prefix's abrupt-completion contexts `Δ_1` added, so a
`break` in the prefix is still seen by the enclosing loop. `(Seq-Bottom)` and
`(Let-Bottom)` are the cases where the *prefix* diverges: once `e1` diverges,
there is no reachable tail and therefore no `Σ2` to propagate. The surface
checker may still analyze `e2` to issue unreachable-code diagnostics and report
ordinary errors in unreachable source, but that analysis does not create a
reachable ownership path or change the block's `never` type. A semicolon after
a diverging expression thus has the same result as a tail-position divergence;
`@assert`, whose analyzed type is `unit`, does not satisfy this rule.

<a id="core:5.3:9"></a>**[core:5.3:9]** The `@drop(p)` intrinsic is the deliberate, visible discharge of a value's drop
obligation (`3.9`). For `Affine`/`Linear` operands it consumes the operand, runs
the same drop glue that scope exit would run, and leaves the source moved out so
no later scope-exit drop runs for that place. It is the only non-move operation
that can satisfy a linear obligation. For `Copy` operands, `@drop` has no drop
glue and no ownership effect.

```
  Γ ⊢ p : T        qual(T)=Copy        Σ(p)=Owned
  ─────────────────────────────────────────────────────── (@Drop-Copy)
  Γ;Σ;Λ ⊢ @drop(p) ⇒ unit ⊣ Σ

  Γ ⊢ p : T        qual(T)∈{Affine,Linear}        Σ(p)=Owned        p not loaned in Λ
  no proper prefix of p has a type that declares a destructor       -- 3.9:34 (E0456); @drop of the WHOLE value is fine
  any index step in p is a constant [c] applied directly to the root binding    -- 3.8:68 (E0904)
  if p has a MovedOut descendant, no still-owned linear sub-place remains below p
  ─────────────────────────────────────────────────────── (@Drop)
  Γ;Σ;Λ ⊢ @drop(p) ⇒ unit ⊣ Σ[ p ↦ MovedOut, and every path strictly under p removed ]
```

<a id="core:5.3:10"></a>**[core:5.3:10]** The last two premises are (Use-Move)'s, for the same reason (RUE-1600):
`@drop(p)` leaves `p` `MovedOut`, so when `p` is a projection it *is* a partial
move, and §4.2's two restrictions on which projections may be partially moved
apply unchanged. Without them the core accepted `@drop(o.f)` on an `Outer` that
declares a destructor — leaving a moved-out part the destructor would observe, and a
field the automatic cleanup after it would drop a second time. Verified against
the compiler: `@drop(o.a)` where `Outer` has a `drop fn` is E0456;
`@drop(w.arr[0])` (an index step reached through a field) and `@drop(a[i])`
with a non-constant `i` are both E0904; `@drop(a[0])` at the root is accepted
and drops exactly that element. (@Drop-Copy) needs neither premise: a `Copy`
place is moved by nothing, and the compiler agrees — `@drop(o.a)` on a `Copy`
field of a destructor-bearing `Outer` compiles, as does `@drop(a[i])` on a
`Copy`-element array at a *dynamic* index, both with no drop glue and no
ownership effect.

<a id="core:5.3:11"></a>**[core:5.3:11]** `Σ(p) = Owned`, not `fully-owned(Σ, p)`, is the right strength here: `@drop`
hands the value to no new owner, and §6.11's `⊘`-skip drops a partially moved
value correctly — the very walk §5.6 schedules when that value merely leaves
scope. The added residual-linear side condition applies only when such a
partial state exists: a still-owned linear sub-place cannot be silently
discarded, while the root's own linear obligation is discharged by `@drop` as
usual. Thus after `eat(o.a)`, `@drop(o)` drops the owned residue of `o` and
marks the whole place moved; it does not revisit the already moved `o.a`.

### 5.4 Borrows and the law of exclusivity

<a id="core:5.4:1"></a>**[core:5.4:1]** A call evaluates its arguments and then, for the duration of the call, holds
*loans* on the places passed by reference. Within one call:

```
  For each argument a_i of call g(a1..am):
    a_i = e         : ordinary value context — Use-Copy / Use-Move on any places in e
    a_i = borrow p  : requires fully-owned(Σ,p); adds (root(p), shared)   to Λ_call
    a_i = inout p   : requires fully-owned(Σ,p); adds (root(p), exclusive) to Λ_call; p mutable

  Well-formed only if Λ_call is CONSISTENT:  a root may appear
    - any number of times as shared,  OR
    - exactly once as exclusive,
    - never both.                                            -- law of exclusivity (6.1:20, 6.1:30)
  At the concrete `(Call)` rule, every loaned root is rechecked against the final
  argument state at call entry.
```

<a id="core:5.4:2"></a>**[core:5.4:2]** While `(root(p), _) ∈ Λ`, `p` and every path under/over it may not be moved
(`Use-Move` premise) nor, for a shared loan, mutated. The law of exclusivity is
deliberately **root-granular**: a loan of any projection or subrange covers the
entire root, so two `inout` loans of disjoint fields or ranges of the same root
are ill-formed. This is a conservative static rule; future `split_at_mut`-style
APIs must express disjointness by producing distinct roots. Loans are
**second-class**: they exist only for the call's dynamic extent and cannot be
returned, stored, or outlive the call — this is what lets Rue omit lifetimes.

<a id="core:5.4:3"></a>**[core:5.4:3]** **[open]** The core models loans as strictly call-scoped; if a future
first-class-reference feature is adopted (a live ADR question, deferred), this
section is where it lands.

<a id="core:5.4:4"></a>**[core:5.4:4]** **Borrow of a value (elaboration, RUE-953).** The rule above is stated over
`borrow p` with `p` a place, and that is the whole of the core: surface syntax
also admits `borrow e` for an arbitrary `e`, and it is *elaborated away* before
these rules apply. Elaboration is a source-to-source function on the argument,
choosing between two forms:

```
  borrow e   with   e comptime-evaluable and infallible
      ⇝  borrow ℓ_e        where ℓ_e is e's immortal static allocation in H0 (§6.13.2)

  borrow e   otherwise
      ⇝  let x_fresh = e in  borrow x_fresh    -- x_fresh unnameable, scoped to the call
```

<a id="core:5.4:5"></a>**[core:5.4:5]** Neither form is a new rule. The promoted form loans an `H0` allocation, which
by §6.13.2 is minted before `main` and never tombstoned: `Σ(ℓ_e) = Owned` holds
everywhere, no scope contains it, and §5.6 therefore schedules nothing for it —
that is the precise content of "no drop glue". The temporary form is an
ordinary `let` whose binding scope is the call, so §5.6 governs it unchanged:
if `qual(T)` is droppable the drop is scheduled at the call's exit, and if
`residual-linear(Σ, x_fresh, T)` the program is **ill-formed** — which is the
right answer, since `x_fresh` is unnameable and so can never be consumed. The
must-consume rejection of `f(borrow make_token())` is thus a corollary of
§5.6, not an added premise.

<a id="core:5.4:6"></a>**[core:5.4:6]** The elaboration is a function of the *argument's syntax alone*: it commits to
the promoted form only on a value-independent, enumerated set of infallible
forms (literals, constants, and the total operators over them — notably not `/`
or `%`, whose traps are value-dependent). A value-dependent promotion rule is
unsound to weaken later, which is the history Rust's RFC 1414 → RFC 3027 records.

<a id="core:5.4:7"></a>**[core:5.4:7]** An **equality compare** `e1 ≟ e2` reads each place operand through the same
kind of shared loan, scoped to the compare rather than a call: it requires
`Σ(p) = Owned`, takes a `(root(p), shared)` loan for the compare's duration,
and leaves Σ unchanged (no move — §4.1, `4.3:3f`). Two shared reads are always
consistent, so an operand may even appear on both sides (`a == a` is
well-formed). This is why comparing an affine or linear value does not
discharge its move obligation. This eager-read model keeps the left operand's
temporary shared loan from overlapping evaluation of the right operand. If future
slice/view equality defers reading either side, it must add an explicit
loan-extent rule; otherwise an expression such as `v[0..2] == g(inout v)` could
dangle after `g` reallocates. The executable oracle's current copy-in/copy-out
model masks that class and is not evidence that deferred view equality is sound.

### 5.5 Control flow and the branch join

<a id="core:5.5:1"></a>**[core:5.5:1]** `if` and `match` type each arm under the *same* input Σ and must **reconcile**
their output contexts:

```
  Γ;Σ;Λ ⊢ e0 ⇒ bool ⊣ Σ0
  Γ;Σ0;Λ ⊢ e1 ⇒ T ⊣ Σ1        Γ;Σ0;Λ ⊢ e2 ⇒ T ⊣ Σ2
  Σ' = join(Σ1, Σ2)      -- see below
  ─────────────────────────────────────────────────────── (If)
  Γ;Σ;Λ ⊢ if e0 { e1 } else { e2 } ⇒ T ⊣ Σ'
```

<a id="core:5.5:2"></a>**[core:5.5:2]** `join` is taken path by path. Where the two branches agree it is that state.
Where they disagree — the path is `MovedOut` on one branch and `Owned` on the
other — the program is ill-formed exactly when the `Owned` side still has
**residual linear content** at that path, `residual-linear(Σ_owned, p, T)` in
§5.6's sense (`3.8:50` — a linear value consumed on only some paths); otherwise
the join is `MovedOut`, conservatively treating the value as gone. Copy uses do
not move their places, so Copy branches never produce `MovedOut` and a Copy
place remains `Owned` at the join. The dynamic state retains the path-specific
move state; the array-element drop behavior of `3.8:73` is the separate rule
that says how a joined array's elements are dropped on paths where they remain.

<a id="core:5.5:3"></a>**[core:5.5:3]** The disagreement test is the **residual** one for the same reason §5.6's
scope-exit check is (RUE-526, RUE-1591): keyed on `carries_linear(T)` — the
binding's *type* — it would reject the legal idiom of consuming exactly the
linear part of an infectious carrier on one path and the whole carrier on the
other. Verified against the compiler:
`let h = Holder { t: token, n: 0 }; if c { @drop(h) } else { @drop(h.t) }` is
accepted although `h` is a linear-carrying place that is `MovedOut` on one
branch and `Owned` on the other, because the `Owned` branch has no linear
content left at `h`; while consuming `h.t` on one branch only is E0443 ("linear
value is not consumed on all paths"), which is the residual test firing one
level down. On a whole binding with no partial move under it the two readings
coincide, so nothing the type-level reading accepted is lost. `3.8:60` already
states the sub-place keying normatively — an infectious carrier's must-consume
obligation "attaches to its linear *sub-places* rather than to the carrier as a
whole" — so this is a reading of an existing paragraph rather than an inference
the compiler's behavior forced.
A branch ending in any never-typed divergence has a divergent output context
(`⊥;Δ_i`, with `δ(Δ_i)` naming the kind: `⊥_exit`, `⊥_diverge`, or `⊥_panic`)
and is excluded from the join (`3.8:51`); its *type* is `never`, which
(Sub-Never), §5.7, coerces to the sibling arm's type `T`, so a diverging arm
still satisfies the (If)/(Match) same-type premise. Written over `Ω`, the
branch rules' `join` is: the normal state is `join` of the normal states of the
arms that can complete normally (`⊥` when no arm can), and the set of abrupt-completion contexts is
`Δ_0 ∪ ⋃ᵢ Δ_i` — the condition's (or scrutinee's) own abrupt-completion contexts `Δ_0`, from
its judgment `⊣ Σ0;Δ_0`, together with every arm's `Δ_i`, whether or not it can complete normally.
A branch preserves every reachable edge of its condition and of every arm,
which is what lets (Fn) and (Loop-Break) see an edge that fires inside one
arm, or an early `return` inside a condition that itself can still complete normally.

<a id="core:5.5:4"></a>**[core:5.5:4]** `match` is the elimination form for enums, and its arms join exactly as `if`'s do.
Typing the scrutinee is a value-context **use** of it (§4.2): a move-typed enum is
*consumed* by the match, and each arm's variant pattern binds that variant's
payload components as fresh Owned locals — this is the "destructured" consumption
context of `3.8:33` and `6.3:17`. The scrutinee must be covered exhaustively (one
arm per variant of `E`), so exactly one arm's payload is live in any run:

```
  Γ;Σ;Λ ⊢ e0 ⇒ E ⊣ Σ0          E = enum { K1(T̄1), ..., Kn(T̄n) }   with T̄i = Ti1..Ti_{ai}
  arms are exhaustive: exactly the variants K1..Kn, arm i headed by pat_i = Ki(x_{i1}, ..., x_{i,ai})  (fresh locals)
  for each i:   Γ, x_{i1}:Ti1, ..., x_{i,ai}:Ti_{ai} ;  Σ0[ x_{ij} ↦ Owned ] ;  Λ   ⊢ ei ⇒ T ⊣ Σi'
  Σ' = join(Σ1, ..., Σn)      -- restricted to paths live before the match; each pattern local x_{ij} leaves scope at arm end (§5.6)
  ─────────────────────────────────────────────────────────────────────────────────────── (Match)
  Γ;Σ;Λ ⊢ match e0 { K1(x̄1) => e1, ..., Kn(x̄n) => en } ⇒ T ⊣ Σ'
```

<a id="core:5.5:5"></a>**[core:5.5:5]** Typing `e0 ⇒ E` moves the scrutinee out when `qual(E) ∈ {Affine, Linear}` and
copies it when `qual(E) = Copy` (the (Use-Move)/(Use-Copy) split of §5.1),
exactly as for any other place. The payload locals `x_{ij}` are ordinary Owned
bindings and are governed by §5.6 at the arm's end: a `Linear`-carrying payload
that an arm neither moves nor consumes is a leak error, and an `Affine` payload it
drops (once) — this is the formal content of "binding a variant's payload moves it
out; a moved-out payload runs its destructor exactly once when its binding leaves
scope" (`6.3:17`). Diverging arms contribute their abrupt-completion contexts (`Δ_i`, with
provenance `⊥_exit`, `⊥_diverge`, or `⊥_panic`) and are excluded from the
state join, as with `if`; only the first two retain the conservative non-panic
residual check.

<a id="core:5.5:6"></a>**[core:5.5:6]** The core `match` is deliberately the **match-compilation form**: an enum
scrutinee, exactly one arm per variant, no wildcards, no guards. Everything
else the surface `match` chapter (4.7) allows is an **elaboration obligation**
(`02-elaboration.md`), stated here so the gap is not silent (RUE-526): a
wildcard or `_` arm duplicates into one arm per remaining variant; several
patterns targeting one body duplicate the body; surface first-match ordering
is resolved *by* that duplication (each core variant arm is the textually
first surface arm covering it); an integer or bool scrutinee elaborates to
nested `if` chains on `≟` (bool and integer matches are exhaustiveness-checked
at the surface, and an integer match's residual arm is the `_` the surface
requires); and a zero-arm `match` on an uninhabited scrutinee is `never`-typed
at the surface and does not reach the core (no `E` here is uninhabited — every
core enum has at least one variant). That last clause is not a claim about the
*surface*, which does admit a zero-variant enum (`6.3:12`): it holds because a
function taking an uninhabited parameter can never be called, and elaboration
therefore never reaches its body — §2's reachability-pruning assumption
(`10.5:4`), which is where that gap is stated and where `fn absurd(n: Never)
-> i32 { match n {} }` is accounted for. The (Match) rule below therefore never
needs an ordering or overlap side condition.

<a id="core:5.5:7"></a>**[core:5.5:7]** Enum construction is the dual introduction form, evaluated like a struct literal:
each payload argument is a value-context use, and the result owns the tag and the
supplied payload.

```
  E = enum { ..., Kj(T̄j), ... }  with T̄j = Tj1..Tj_{aj}
  Γ;Σ;Λ ⊢ e1 ⇒ Tj1 ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ Tj2 ⊣ Σ2     ...     Γ;Σ_{aj-1};Λ ⊢ e_{aj} ⇒ Tj_{aj} ⊣ Σaj
  ─────────────────────────────────────────────────────────────────────────────── (Enum-Intro)
  Γ;Σ;Λ ⊢ E::Kj(e1, ..., e_{aj}) ⇒ E ⊣ Σaj
```

### 5.6 Scope exit: the drop obligation and the leak check

<a id="core:5.6:1"></a>**[core:5.6:1]** When a binding `x: T` introduced by `let` (or a by-value parameter) leaves scope
in state `Owned`:

- <a id="core:5.6:2"></a>**[core:5.6:2]** if `residual-linear(Σ, x, T)` (below): **ill-formed** — a linear value
  reached end of scope unconsumed (`3.8:32/62/66`). This is the must-use check.
- <a id="core:5.6:3"></a>**[core:5.6:3]** else if `qual(T) = Copy`: nothing happens (no drop).
- <a id="core:5.6:4"></a>**[core:5.6:4]** else (`Affine`, droppable, non-linear): a **drop** is scheduled (dynamic §6):
  the value's destructor, if any, runs, then its droppable *contents* drop,
  skipping any sub-place that is `MovedOut`. The contents depend on the type:
  - a **struct** drops its droppable fields in declaration order (`3.9`);
  - an **array** drops its droppable elements in ascending index order (`3.9`);
  - an **enum** drops the payload of its **active** variant only — the variant
    selected by the run-time discriminant — running that payload's drop glue
    exactly once, and nothing for a discriminant-only active variant (`6.3:20`).
    Which variant is active is a *dynamic* fact, so this drop cannot be unrolled
    statically the way a struct's fields can; §6 reads the tag and drops the one
    live payload. A payload already moved out (e.g. through a `match` binding,
    §5.5) left the enum `MovedOut` and is skipped here, so it is never dropped
    twice (`6.3:20`).

<a id="core:5.6:5"></a>**[core:5.6:5]** The leak check is keyed on the **residual** ownership state, not on the
binding's *type* alone (RUE-526): after a partial move, the linear obligation
attaches to whatever linear content is still present. `carries_linear(T)` at
the binding's type would over-reject the legal idiom of consuming exactly the
linear part of an infectious carrier (`let h = Holder { t: token, n: 0 };
consume(h.t);` — `qual(Holder) = Linear` by the join, yet prose and compiler
both let the non-linear residue drop). The compiler reached this model in
RUE-1591: it previously treated `consume(h.t)` on an infectious carrier as a
whole-value destructuring consumption, which both leaked the residue's drop
glue and over-rejected reads of a Copy sibling. Precisely:

```
  residual-linear(Σ, p, T) =
    false                                            if Σ(p) = MovedOut (or p is under a MovedOut prefix)
    true                                             if T is a declared-linear struct and p remains Owned
                                                     -- the obligation is the live VALUE's (3.8:74)
    ∃ field f:  residual-linear(Σ, p.f, T_f)         if T = struct { …, f: T_f, … }
    ∃ tracked element [c]:  residual-linear(Σ, p[c], T')   ∨  (untracked residue carries linear)
                                                     if T = [T'; n], n > 0
    qual(T) = Linear                                if T is an enum (payload paths are not statically tracked)
    false                                            if T is a scalar ([T'; 0] has no elements: false)
```

<a id="core:5.6:6"></a>**[core:5.6:6]** An `Owned` binding with **no** residual linear content but *some* residual
droppable content falls to the third bullet: its scope-exit drop walks the
value skipping every `MovedOut` sub-place, exactly as §6.11's `⊘`-skip does
dynamically. A **declared**-`linear` struct's obligation belongs to the live
value itself, not to its fields (`3.8:74`); the empty `linear struct MustUse` of
`3.8:75` is the motivating case. A declared-linear projection is different:
the `Use-Declared-Linear-Destructure` rule (§5.1) marks its selected place
`MovedOut` and destroys its legally droppable residue before this scope-exit
check. The first clause therefore makes that consumed place non-residual. Any
declared-linear ancestor remains `Owned` and is checked here, along with its
unrelated residue. An infectious carrier has no value-level declaration and is
instead handled by the recursive field/element clauses.

<a id="core:5.6:7"></a>**[core:5.6:7]** Parameters passed `inout`/`borrow`, and a destructor's own `self`, are exempt from
the must-consume and drop obligations here (`3.8:62`): the caller (resp. the drop
glue) owns them.

> <a id="core:5.6:8"></a>**[core:5.6:8]** This section is the precise content behind "implicitly drops"/"goes out of
> scope": end-of-scope is where drop *and* the linear leak check happen, driven by
> the ownership state Σ, not by syntax.

<a id="core:5.6:9"></a>**[core:5.6:9]** An explicit statically-known `@panic` is a distinct aborting divergence, not a
scope exit. It transfers to the process panic outcome without evaluating any
scope-end action: the residual-linear premise is not applied on that edge and
no destructor or synthesized drop glue runs. The state a `⟨ret, Σ⟩`, `⟨break, Σ⟩`, or
`⟨continue, Σ⟩` abrupt-completion context records — the ordinary unwinding exits (`return`,
`break`, `continue`, and `?` failure) — retains the §5.6 obligation at that
edge. `⊥_diverge` does not assert that a
scope dynamically unwinds (an infinite loop does not run drop glue), but the
current conservative ownership check retains the non-panic residual condition
for such an edge; only `⊥_panic` is exempt. A branch may therefore exclude all
divergent states from its ownership join while every non-panic abrupt-completion context it
carries outward is still checked, on its own recorded state, where it is
consumed ((Fn), (Loop-Break)); a `⟨panic, _⟩` abrupt-completion context beside them exempts
nothing but itself.

### 5.7 Divergence and never-coercion

<a id="core:5.7:1"></a>**[core:5.7:1]** Prose `3.4` gives Rue its **single** type coercion: the never type `!`
(`never` here) coerces to any type. The core realizes this as one subsumption
rule, plus typing rules that give the diverging expression forms type `never`.

<a id="core:5.7:2"></a>**[core:5.7:2]** The expressions that *have* type `never` are those that transfer control away
instead of yielding a value to their context (`3.4:1/2`): `return e`, `break`,
and an infinite `loop { e }` — one whose body **syntactically contains no
`break` targeting it**, the same purely syntactic classification the prose
(`4.8:21`) and the compiler use; reachability of a `break` that is present is
not consulted. (Surface `continue` elaborates to the loop's back-edge and is
likewise never-typed; it is not a distinct core form — see §2's inventory entry
for what that elaboration still owes, namely `continue`'s unwind drops, which
are unspecified here where `break`'s are pinned by §6.10. `@panic(...)` **is** a
never form — it elaborates to a diverging call of type `!`, matching `3.4:2`
(which lists it among the control-transfer forms) and the compiler's HM, AIR,
and CFG contracts, which all type a `@panic` expression at `!`; its *dynamics*
are the `↯user` trap of §6.12. This resolves the former RUE-512 question in
favour of `!`-typing: `@panic` participates in never-coercion (Sub-Never)
exactly like `return`, so it may inhabit any value context. `@assert` is **not**
a never form — it returns on the success path and is typed `unit`.)

<a id="core:5.7:3"></a>**[core:5.7:3]** For ownership provenance, every judgment's output result `Ω` (§5.3) carries
the set `Δ` of **abrupt-completion contexts** made by the reachable diverging edges of the
expression, each with the ownership state in force where it fires: `⟨ret, Σ⟩`
for a `return`, `⟨break, Σ⟩` for a `break`, `⟨diverge, Σ_h⟩` for a loop that never
exits, at its loop-head state `Σ_h` (below), and `⟨panic, Σ⟩` for the explicit
process-aborting edge. The projection `δ(Δ)` names the kinds: a diverging edge
that ends one or more language scopes is `⊥_exit`, divergence with no reachable
scope exit (such as an infinite loop) is `⊥_diverge`, and the explicit abort is
`⊥_panic`. All are type-level `never` and contribute no state to a branch join.
A `ret`, `break`, or `continue` abrupt-completion context (`⊥_exit` in `δ`) carries the §5.6
scope-exit/drop obligation at its recorded state. A `diverge` abrupt-completion context
(`⊥_diverge`) does not assert that any scope is unwound; its non-returning
control flow is handled by the surrounding reachability rules, and the
compiler's conservative non-panic residual check is retained at its recorded
state (a linear by-value parameter live at `loop { }` is E0406, by (Fn)). Only
a `panic` abrupt-completion context (`⊥_panic`) is exempt from that static check. Throughout,
`outside_loop(Σ)` is `Σ` restricted to the bindings in scope at the enclosing
loop's entry: a loop-local binding's scope ends within the iteration, so it
never survives to be compared or joined.

<a id="core:5.7:4"></a>**[core:5.7:4]** An abrupt-completion context enters `Δ` only from a derivation that reaches its edge. That is
not a side condition on the rules but a corollary of their shape: the bottom
rules ((Strict-Bottom), (Seq-Bottom), (Let-Bottom), (Return-Bottom),
(Call-Bottom), (Panic-Operand), (Loop-Div)) type nothing past a diverging
subexpression, so an edge in unreachable syntax has no derivation and adds no
abrupt-completion context. A wrapper form adds its own abrupt-completion context only when its operand or body has
a path that completes normally; when that subexpression is already divergent, the wrapper
propagates `Δ` unchanged. Sequenced siblings contribute only when the preceding
sibling can complete normally, while a branch preserves the union of all arms' abrupt-completion contexts
even when the branch itself has an arm that can complete normally (§5.5). This is the discipline
the rules below use, and it prevents an unreachable later `@panic` from
rewriting an earlier non-panic divergence.

```
  Γ;Σ;Λ ⊢ e ⇒ T_ret ⊣ Σ_e;Δ_e  T_ret = the enclosing function's declared return type
  e can complete normally
  ─────────────────────────────────────────────── (Return-Value)
  Γ;Σ;Λ ⊢ return e ⇒ never ⊣ ⊥; (Δ_e ∪ {⟨ret, Σ_e⟩})

  Γ;Σ;Λ ⊢ e ⇒ T_ret ⊣ ⊥;Δ_e
  ─────────────────────────────────────────────── (Return-Bottom)
  Γ;Σ;Λ ⊢ return e ⇒ never ⊣ ⊥;Δ_e

  ───────────────────────── (Break)      -- well-formed only inside a loop; hands unit to the loop
  Γ;Σ;Λ ⊢ break ⇒ never ⊣ ⊥;{⟨break, Σ⟩}

  Γ;Σ_h;Λ ⊢ e ⇒ unit ⊣ Σ_e;Δ_e   Σ_h = head(Σ, e)      -- the loop-head state, defined below (3.8:79)
  e contains no `break` targeting this loop (syntactic — 4.8:21)
  ─────────────────────────────────────────────────────── (Loop-Div-Backedge)
  Γ;Σ;Λ ⊢ loop { e } ⇒ never ⊣ ⊥; ((Δ_e − continue) ∪ {⟨diverge, Σ_h⟩})

  Γ;Σ_h;Λ ⊢ e ⇒ unit ⊣ ⊥;Δ_e      Σ_h = head(Σ, e)
  e contains no `break` targeting this loop
  ─────────────────────────────────────────────────────── (Loop-Div)
  Γ;Σ;Λ ⊢ loop { e } ⇒ never ⊣ ⊥; (Δ_e − continue) ∪ { ⟨diverge, Σ_h⟩ if Δ_e ∋ continue }
```

<a id="core:5.7:5"></a>**[core:5.7:5]** **The loop-head state.** Every `loop` rule types its body once, at the state
`Σ_h` in force at the loop head on *every* iteration — the entry state joined
with the states at the body's own reachable back edges:

```
  head(Σ, e) = Σ_h   where
    Γ;Σ_h;Λ ⊢ e ⇒ unit ⊣ Ω_h
    B_h = { Σ_e | Ω_h = Σ_e;Δ_h } ∪ { Σ_c | ⟨continue, Σ_c⟩ ∈ Δ_h }     -- the reachable back-edge states
    outside_loop(Σ_h) = join({ outside_loop(Σ) } ∪ { outside_loop(Σ_b) | Σ_b ∈ B_h })   -- §5.5's join (3.8:79)
```

<a id="core:5.7:6"></a>**[core:5.7:6]** `Σ_h` is a fixpoint: typing the body from it reaches back edges whose states,
joined with the entry state, give `Σ_h` again. The least one is computed by
iteration — start from `Σ`, type the body, join the entry with the back-edge
states it reaches, and repeat until the state stops changing. That terminates:
the join only turns `Owned` paths `MovedOut` and never back, over finitely
many paths. When the body reaches no back edge (`B_h = ∅`), `Σ_h = Σ`. §5.5's
join is partial, and where it is undefined — a linear-carrying outer path
`Owned` at entry and `MovedOut` at a back edge (`3.8:50`) — there is no `Σ_h`
and the loop is ill-formed.

<a id="core:5.7:7"></a>**[core:5.7:7]** `break` yields no value to its *own* context, so its type is `never`; the "value
unit" of the grammar (§2) is what it hands to the enclosing loop, not the type of
the `break` expression. The output context of each form is a divergent state
that §5.5's join excludes: a branch ending in one of these forms contributes no
ownership state to the merge.

<a id="core:5.7:8"></a>**[core:5.7:8]** `⟨continue, Σ⟩` is produced by no rule of this section. It is the abrupt-completion context the
elaboration of surface `continue` (§2) makes at the state where the `continue`
fires, listed so that the back-edge sets below are closed under that
elaboration; a program written directly in the core reaches a loop's back edge
only by ordinary body completion. A `break`-less loop whose body can complete normally re-
enters itself forever, so it makes a `⟨diverge, Σ_h⟩` abrupt-completion context at its loop-head
state and, like the break-exited loop below, types its body at that state
(`3.8:79`; a move of an outer binding in `loop { eat(v0); }` makes `v0`
`MovedOut` at the head, so the body's `eat(v0)` has nothing to move: E0205
"moved in a previous iteration", whether or not the loop can exit). A
`break`-less loop whose body never completes normally does not
re-enter itself: it is exited only by its body's own `return`/`panic`
abrupt-completion contexts, which pass through unchanged, and it makes no
`⟨diverge, _⟩` abrupt-completion context of its own.

<a id="core:5.7:9"></a>**[core:5.7:9]** A `loop` that *is* exited by a `break` — the complement of (Loop-Div)'s
syntactic premise, and the target of every elaborated `while` — is `unit`-typed
(`4.8:21`: type `()` even when every `break` is unreachable; the classification
is the same purely syntactic one as (Loop-Div)'s). Its ownership story has two
halves: the **back edge**, which re-enters the body, and the **break edges**,
which exit it. Both are read off the body's own judgment:

```
  Γ;Σ_h;Λ ⊢ e ⇒ unit ⊣ Ω_e    Σ_h = head(Σ, e)      Ω_e = Σ_e;Δ_e  or  ⊥;Δ_e
  e contains a break targeting this loop (syntactic — 4.8:21)
  B = { Σ_e | Ω_e = Σ_e;Δ_e } ∪ { Σ_c | ⟨continue, Σ_c⟩ ∈ Δ_e }     -- the states at the reachable back edges
  X = { Σ_x | ⟨break, Σ_x⟩ ∈ Δ_e }                                   -- the states at the reachable exits
  Δ_out = (Δ_e − break) − continue                                   -- this loop consumes its own edges
  Ω_exit = join({ outside_loop(Σ_x) | Σ_x ∈ X }) ; Δ_out          if X ≠ ∅   -- reachable exits (3.8:80)
  Ω_exit = ⊥ ; Δ_out ∪ { ⟨diverge, Σ_h⟩ if B ≠ ∅ }                if X = ∅
  ─────────────────────────────────────────────────────── (Loop-Break)
  Γ;Σ;Λ ⊢ loop { e } ⇒ unit ⊣ Ω_exit
```

<a id="core:5.7:10"></a>**[core:5.7:10]** `B` contains the body's normal completion state when it has one, plus every
`continue` abrupt-completion context; `X` contains every `break` abrupt-completion context. Because an abrupt-completion context
exists only for a reached edge, both sets contain exactly the *reachable*
back-edge and exit states, with no separate reachability filter: an
unreachable targeting `break` can make the loop syntactically (Loop-Break) —
that is `4.8:21`'s classification — while contributing nothing to `X`. The
existing `while` desugaring represents its reachable false-condition exits
(including the initial zero-iteration check) as targeting `break` edges, so
they are in `X` like any other. `for` has no core image in §2, so its
iterator-exhaustion exit required by 3.8:80 remains a surface/compiler
obligation and is not modeled by this rule. `X = ∅` means the loop has no
reachable exit: it has no post-loop ownership state and diverges. If it also
has a reachable back edge (`B ≠ ∅`) it re-enters itself forever and completes abruptly with
`⟨diverge, Σ_h⟩` at its loop-head state exactly as (Loop-Div-Backedge) does; if it
has neither (every path through the body returns or panics, and its only
`break` is unreachable) the body's own `ret`/`panic` abrupt-completion contexts are its only
exits and it makes no `diverge` abrupt-completion context of its own, exactly as
(Loop-Div) does — the two forms differ only in `4.8:21`'s syntactic type, never
in how they complete abruptly. These
abrupt-completion contexts record static ownership states only; they do not specify which
loop-local scopes a `continue` dynamically unwinds or the order of its drops,
which remains outside this rule's scope.

- <a id="core:5.7:11"></a>**[core:5.7:11]** **The loop-head state (3.8:79).** The body is typed once, at `Σ_h`, the
  entry state joined with every reachable back-edge state. So the one typing
  pass covers every iteration. It rejects a use of an outer binding that an
  earlier iteration moved and did not restore: `loop { eat(v0); }` has `v0`
  `MovedOut` at the head, and its `eat(v0)` is E0205, as the compiler reports
  it. It admits both idioms that restore before use:
  - move-then-reassign within an iteration (`eat(d); d = mk();`): the back edge
    is `Owned`, so `Σ_h = Σ`;
  - reassign-then-move (`d = mk(); eat(d);`): `d` is `MovedOut` at the head,
    and (Assign) reinitializes it before the body uses it (§5.2).

  The second is deliberately accepted by the compiler (the `reassign_before_move_ok`
  CLI case). An earlier revision of this section demanded that every back-edge
  state *equal* the entry state, which rejected it. If `B_h` is empty — every
  path through the body breaks, returns, or panics — `Σ_h = Σ`. Paths rooted
  *inside* the loop are exempt through `outside_loop`.
- <a id="core:5.7:12"></a>**[core:5.7:12]** **The reachable exit states.** Each reachable targeting `break` contributes
  the ownership state in force where it fires *on any iteration* — read off the
  body typed at `Σ_h`, not at the entry state — restricted to paths rooted
  outside the loop — read (Break) as *handing* `unit` to its innermost enclosing loop at that
  state while its own context sees `never ⊣ ⊥;{⟨break, Σ⟩}`.
  The loop's output context is §5.5's `join` over those states (3.8:80): a
  linear-carrying path must agree across every reachable exit (`3.8:50` —
  consumed on only some exits is ill-formed), and an affine, non-Copy move-type
  path joins to `MovedOut` if any reachable exit has it `MovedOut`. Copy paths
  remain `Owned` because Copy uses never move. Loop-local bindings live at an
  exit are not part of `X`; their §5.6 obligations are discharged at the exit
  itself, where their scopes end (dynamically, §6.10's unwind). For arrays,
  `3.8:73` supplies the separate per-element path-specific dropping behavior.
- <a id="core:5.7:13"></a>**[core:5.7:13]** **Nesting.** A loop removes its own `break` and `continue` abrupt-completion contexts from
  what it passes outward (`Δ_out`), so an inner loop's `break` is never an
  outer loop's exit and an inner loop's back edge is never the outer loop's;
  `return` and `panic` abrupt-completion contexts pass through every enclosing loop to (Fn).
  The core has no labelled `break`, so "innermost enclosing loop" is the only
  target there is. The compiler agrees: an outer binding moved inside an inner
  `loop { …; break; }` whose outer loop then reaches its own back edge is
  E0205 "moved in a previous iteration".
- <a id="core:5.7:14"></a>**[core:5.7:14]** **Compiler agreement.** The compiler computes the post-loop state from the
  reachable exit-edge join required by (Loop-Break) and 3.8:80. It types the
  body at the loop-head state, iterated from the entry to a fixpoint, and reads
  the exits off that pass, so a `break` taken on a later iteration, after an
  earlier iteration moved an outer binding, contributes its moved state
  (RUE-2354, resolved). A value moved
  in a breaking arm is `MovedOut` after the loop, while moving and reassigning
  it before the `break` leaves it usable after the loop (§5.2's
  reinitialization). Copy uses remain usable after every exit because they do
  not move their source places. A linear binding consumed on one `break` path
  and not the other is E0443 at the exit join; consumed on both, accepted.
  **RUE-1615, resolved.** The back-edge check is gated on an actually reachable
  return to the loop head: when every path through the body breaks, `B` is
  empty, so a move in `loop { eat(t); break; }` is checked only against the
  at-break exit state and is not incorrectly rejected as a move in a previous
  iteration. Explicit `continue` edges and ordinary reachable body-completion
  paths remain back edges and retain the recheck required by 3.8:79.

> <a id="core:5.7:15"></a>**[core:5.7:15]** **Rewritten into judgment form (RUE-2234, 2026-09-22).** The previous text
> obtained `B` and `X` from `edge-observations(D)`, a projection defined over
> the *derivation* `D` of the body rather than over its judgment, and (Fn)
> likewise read an `Edge(D_body)` set off the derivation tree. That left three
> things ambiguous for a second implementation: which edges are "reachable"
> (a filter stated in prose beside the projection, not by the rules), what
> state a `⊥_diverge` edge carries into (Fn)'s residual-linear check (the
> projection recorded one, the rules never said which), and whether a
> `break`-less loop is subject to back-edge invariance at all —
> (Loop-Div-Backedge) had no such premise although the compiler enforces it
> (E0205 "moved in a previous iteration" in `loop { eat(v0); }`). The
> abrupt-completion contexts `Δ` are now a component of every judgment (§5.3): reachability is
> a corollary of the bottom rules typing nothing past a diverging
> subexpression, every abrupt-completion context carries its state, the diverge abrupt-completion context of a
> loop carries its loop-head state, and both `loop` forms type their body at
> that state. Against the old text, three verdicts changed:
>
> - **Toward the compiler:** the old (Loop-Div-Backedge) had no back-edge
>   premise and accepted `loop { eat(v0); }`. The new one rejects it, as the
>   compiler does.
> - **Toward the compiler:** the old (Loop-Break) demanded that every back-edge
>   state *equal* the entry state (as `3.8:79` literally reads). That rejected
>   reassign-then-move, `loop { if … { break; } d = mk(); eat(d); }`, which the
>   compiler accepts on purpose (its back-edge recheck,
>   `crates/rue-air/src/sema/control_flow.rs`; the `reassign_before_move_ok`
>   CLI case). The loop-head state admits it, and admits the breakless form
>   too. A first revision of this rewrite had extended the equality to breakless
>   loops; the maintainer review caught it.
> - **Away from the compiler as it then stood, where it was unsound:** the exits
>   are read at the loop-head state. So a `break` on a later iteration, after an
>   earlier iteration moved an outer binding, contributes its moved state to the
>   post-loop join (`3.8:80`). The compiler read exits off its first pass only,
>   and accepted a use after the loop that double-dropped. RUE-2354 changed the
>   compiler to this reading.
>
> Every other probe recorded on RUE-2321 (the RUE-1615 and RUE-1614 shapes,
> move-then-reassign across the back edge, the break-edge join on affine and
> linear bindings, `return`, `@panic` and `continue` inside a body, a linear
> parameter live at a diverging loop, an unreachable `break` beside a
> `return`, nested loops) agrees with the old text's reading and with the
> compiler. `3.8:79` now states the loop-head state too (RUE-2355).
>
> The Lean mechanization (`docs/formal/lean`) states the `return`
> obligation inside its `ret` rule, at the return's own context, rather than as
> an abrupt-completion context consumed by (Fn); the two are the same check, and the loop slice
> (RUE-2326) may keep that architecture — check each edge where it fires — so
> long as the sets `B` and `X` it computes are the ones these rules define.

<a id="core:5.7:16"></a>**[core:5.7:16]** A `never`-typed expression is accepted wherever a value of any type is expected —
this is the coercion, stated as **subsumption on the bottom type** (`3.4:3/4`):

```
  Γ;Σ;Λ ⊢ e ⇒ never ⊣ Ω
  ───────────────────────── (Sub-Never)      -- for any type T
  Γ;Σ;Λ ⊢ e ⇒ T ⊣ Ω
```

<a id="core:5.7:17"></a>**[core:5.7:17]** Because `never` has no values (`3.4:1`), this coercion is vacuously sound: there
is no run-time value to convert, so re-typing a diverging expression at `T`
cannot misclassify any value. It also creates no ownership obligation: `never` is
zero-sized (`3.4:9`) and §3 sets `qual(never) = Copy`, so a `never`-typed
expression has nothing to move, drop, or leak, and (Sub-Never) leaves its
outcome `Ω` untouched — in particular a divergent `⊥;Δ` stays divergent, with
its abrupt-completion contexts, when it is re-typed.

<a id="core:5.7:18"></a>**[core:5.7:18]** (Sub-Never) is what makes §5.5's (If)/(Match) admit a diverging arm while their
premises still demand a single common type `T`. In
`if c { 5 } else { return 0 }` the `else` arm has type `never`, which
(Sub-Never) re-types to `i32` to meet the `then` arm; the whole `if` is `i32`,
and since the `else` arm's output context is divergent provenance (and is
excluded) the branch join is just the
`then` arm's state. When *every* arm diverges (`3.4:6`, e.g.
`if c { return 1 } else { return 0 }`), the principal type is `never`, which
(Sub-Never) then coerces to whatever the surrounding context needs (there, the
function's `i32` return type). This is the only coercion **on values**: every
other value-typing rule demands exact type identity. Mode-position compatibility
for by-reference arguments is a separate relation on places and views and does
not create a stored value of another type. Its symbol, used in §2's note and
§6.13.2, is defined to exactly its current extent (RUE-1279 — previously used
but never introduced): **`⊳` relates the type of a place passed by reference to
the parameter type it may satisfy**. Over the core grammar of §2 — which has no
slice types — `⊳` is the identity relation, `T ⊳ T`, and every (Call)/(Fn) rule
already assumes exactly that. The non-identity instances are the slice-statics
work's to define, enumerated so the deferral is not silent: `[T; N] ⊳ [T]`,
`Str(N) ⊳ str`, `StrBuf ⊳ str`, and static string storage `⊳ str` — each minting
a `view⟨A | o, k⟩` (§6.13.2) at the by-ref argument position rather than
converting any stored value.

### 5.8 Leaf, operator, aggregate, and call forms

<a id="core:5.8:1"></a>**[core:5.8:1]** §5.5 gave the rules for the branching and enum forms (`if`/`match`, enum
intro/elim) and §5.7 the diverging forms (`return`/`break`, (Loop-Div)) together
with the break-exited loop ((Loop-Break), RUE-1278). This subsection completes
the statics with the remaining expression forms of §2 — literals, primitive
arithmetic/bitwise, equality compare, struct and array construction, calls,
accessor calls, and the `@panic`/`@dbg` intrinsics — closing the "thin
statics" gap (RUE-308).
None of these adds ownership machinery beyond the *use* discipline of §4.2 and
the loan discipline of §5.4; they are collected here so §5 covers every §2
expression form, not because they introduce anything new. Each threads the
ownership state Σ left-to-right through its subexpressions (evaluation order
`4.0`). The `return`/`break`/`loop` diverging forms are **not** restated here
(they live in §5.7), and neither are `match`/enum construction (§5.5). Of the
intrinsic forms, `@drop(p)` is typed in §5.3; `@panic` and `@dbg` get one rule
each below — `@panic` among them despite diverging, because §5.7 states its
`!`-typing in prose only — so that the "every §2 expression form" claim above
stays true now that all three are §2 productions (RUE-1600).

<a id="core:5.8:2"></a>**[core:5.8:2]** **Literals.** A literal denotes a fresh `Copy` value of its own type and reads no
place, so Σ is unchanged.

```
  lit is an integer / float / bool / unit literal of type T   -- T ∈ { int(w,s), float(w), bool, unit }
  ─────────────────────────────────────────────────────── (Lit)
  Γ;Σ;Λ ⊢ lit ⇒ T ⊣ Σ
```

<a id="core:5.8:3"></a>**[core:5.8:3]** An integer literal's width and signedness are fixed *before* the core: elaboration
has already resolved the surface "an integer literal defaults to `i32` unless the
context requires another type" (`4.1:3`) into a concrete `int(w, s)`, so the core
sees only the resolved type (`4.1:2` for integers, `4.1:5` for `true`/`false`,
`4.1:7` for `()`).

<a id="core:5.8:4"></a>**[core:5.8:4]** A **float** literal is resolved before the core by the same mechanism, and this
rule mirrors the integer case exactly. `3.12:7` takes the literal's concrete
type from its context and `3.12:8` defaults it to `f64` when the context
supplies none — the float counterpart of `4.1:3`'s `i32` default; `3.12:9`
rounds the exact written decimal to that type under `rnd_w` (§2 — nearest,
ties to even), converting the text directly with no intermediate width;
`3.12:10` rejects at compile time a literal that would round to an infinity;
and `3.12:11` admits an *integer* literal wherever a float type is expected,
where it denotes that same rounded value. The *resolution* is `comptime_float`
inference (`3.12:3`, `4.1:13`, `4.1:14`), which elaboration discharges, so the
core sees a resolved `float(w)` literal and never a `comptime_float` — just as
it never sees an unresolved integer literal.

<a id="core:5.8:5"></a>**[core:5.8:5]** `3.12:10` is **not** discharged that way. It is a legality rule, and (Lit)
carries it as a premise on a float literal exactly as the integer case carries
§6.1's `n_T` bound: the written decimal's exact value must lie **below** the
width's round-to-nearest overflow threshold, `max_{𝔽_w}` plus half an ulp
(`2^128 - 2^103` at `f32`, `2^1024 - 2^970` at `f64`). Below it `3.12:9` rounds
and the literal denotes a finite value; at or above it the rounding yields
`±inf` and the program must be refused with `E0206`. The premise is exact
arithmetic on the decimal, so it needs nothing of `rnd_w` beyond the threshold
(`RueCore.FloatLit.RoundsFinite`, `RueCore.Typed.floatLit`; both sides of the
boundary are pinned against the compiler). *Underflow* is not covered by it:
`3.12:10` speaks of an infinity only, and a literal too small for the width
rounds to `±0` and is legal.

<a id="core:5.8:6"></a>**[core:5.8:6]** **Primitive arithmetic / bitwise `⊕`.** Both operands share one integer type and
the result has that same type; the operands are `Copy` scalars, so each is an
ordinary value-context use that *copies* (§4.2) and the only effect on Σ is
whatever uses the operand subexpressions themselves perform.

```
  Γ;Σ;Λ ⊢ e1 ⇒ int(w,s) ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ int(w,s) ⊣ Σ2     ⊕ ∈ { +,-,*,/,%, &,|,^,<<,>> }
  ─────────────────────────────────────────────────────────────────────────────────────── (Arith)
  Γ;Σ;Λ ⊢ e1 ⊕ e2 ⇒ int(w,s) ⊣ Σ2
```

<a id="core:5.8:7"></a>**[core:5.8:7]** The same-type/same-result-type shape is `4.2:1`. Overflow, division-by-zero, and
remainder-by-zero are *dynamic* panics (§6), not typing errors. (Equality `≟` is
a separate rule below because, unlike `⊕`, it *borrows* rather than copies its
operands.)

<a id="core:5.8:8"></a>**[core:5.8:8]** **Unary operators `⊖`.** The three unary forms are typed like one-operand
`⊕`: the operand is a `Copy` scalar, used by value (a copy), and the result
has the operand's type — `bool` for `not`. Negation demands a *signed*
operand (`4.2:6`; rejecting `neg` on unsigned is `4.2:14`); `not` demands
`bool` (`4.4:2`); `bitnot` any integer (`4.3a:3/4`). Their dynamics are in
§6.4 (`neg` traps on `min_T`; `not`/`bitnot` are total).

```
  Γ;Σ;Λ ⊢ e ⇒ int(w,signed) ⊣ Σ'                Γ;Σ;Λ ⊢ e ⇒ bool ⊣ Σ'            Γ;Σ;Λ ⊢ e ⇒ int(w,s) ⊣ Σ'
  ───────────────────────────── (Neg)           ───────────────────── (Not)      ─────────────────────────── (BitNot)
  Γ;Σ;Λ ⊢ neg e ⇒ int(w,signed) ⊣ Σ'            Γ;Σ;Λ ⊢ not e ⇒ bool ⊣ Σ'        Γ;Σ;Λ ⊢ ~ e ⇒ int(w,s) ⊣ Σ'
```

<a id="core:5.8:9"></a>**[core:5.8:9]** **Ordering compare `⋚`.** Ordering works **only on the numeric types** —
integers by the rule here and floats by `(Float-Ord)` below (`4.3:5`; ordering
a bool, string, unit, or aggregate is rejected, `4.3:6`) — so unlike
`≟` there is no borrow subtlety: both operands are `Copy` scalars and their
occurrences are ordinary value-context uses (copies), exactly as for `⊕`.

```
  Γ;Σ;Λ ⊢ e1 ⇒ int(w,s) ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ int(w,s) ⊣ Σ2     ⋚ ∈ { <, >, <=, >= }
  ─────────────────────────────────────────────────────────────────────────── (Ord)
  Γ;Σ;Λ ⊢ e1 ⋚ e2 ⇒ bool ⊣ Σ2
```

<a id="core:5.8:10"></a>**[core:5.8:10]** This closes the citation from prose `4.3:1`/`4.3:5`, which referenced the §6.4
ordering dynamics before these static rules existed (RUE-526).

<a id="core:5.8:11"></a>**[core:5.8:11]** **Equality compare `≟`.** Comparison of two values of the same type yields `bool`.
Unlike `⊕`, a place appearing **directly** as an operand is read through a
call-scoped *shared loan* and is **not** moved, even when its type is `Affine` or
`Linear` — this side condition overrides the default (Use-Move) of §4.2 for the
operand position, exactly the equality-compare loan of §5.4 (`4.3:3f`).

```
  Γ;Σ;Λ ⊢ e1 ⇒ T ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ T ⊣ Σ2     ≟ ∈ { ==, != }
  a place operand p is read through a (root(p), shared) loan and is NOT moved  (§4.1, §5.4, 4.3:3f)
  ─────────────────────────────────────────────────────────────────────── (Eq)
  Γ;Σ;Λ ⊢ e1 ≟ e2 ⇒ bool ⊣ Σ2
```

<a id="core:5.8:12"></a>**[core:5.8:12]** The result is always `bool` (`4.3:1`); equality is defined for scalars, `unit`,
strings, and the aggregate types — structs, arrays, enums (`4.3:2`) — and
recurses structurally without ever consuming an operand. Because a place operand
leaves Σ untouched, its move obligation is undischarged: `let c = a; a ≟ b` is
well-formed, and two shared reads are always consistent, so `a == a` is too
(§5.4). Σ2 reflects only the uses performed *inside* compound operand
subexpressions (e.g. `f() == g()`), never a move of a directly-named operand
place.

<a id="core:5.8:13"></a>**[core:5.8:13]** **Float arithmetic, negation, and comparison.** The four arithmetic operators
work at one float type shared by both operands and produce that type. A float
is a `Copy` scalar (§3), so each operand occurrence is an ordinary
value-context copy and the only effect on Σ is whatever the operand
subexpressions themselves perform — the same shape as `(Arith)`, with a
different type and, in §6.4, without any trap.

```
  Γ;Σ;Λ ⊢ e1 ⇒ float(w) ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ float(w) ⊣ Σ2     ⊕ ∈ { +,-,*,/ }
  ─────────────────────────────────────────────────────────────────────────── (Float-Arith)
  Γ;Σ;Λ ⊢ e1 ⊕ e2 ⇒ float(w) ⊣ Σ2

  Γ;Σ;Λ ⊢ e ⇒ float(w) ⊣ Σ'
  ────────────────────────────────────── (Float-Neg)
  Γ;Σ;Λ ⊢ neg e ⇒ float(w) ⊣ Σ'

  Γ;Σ;Λ ⊢ e1 ⇒ float(w) ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ float(w) ⊣ Σ2     ⋚ ∈ { <, >, <=, >= }
  ─────────────────────────────────────────────────────────────────────────── (Float-Ord)
  Γ;Σ;Λ ⊢ e1 ⋚ e2 ⇒ bool ⊣ Σ2
```

<a id="core:5.8:14"></a>**[core:5.8:14]** The single `w` shared by both operands is `3.12:13`: there is no implicit
widening, so `(Float-Arith)` and `(Float-Ord)` reject an `f32`/`f64` mix, and no
rule of §5 relates a float operand to an integer one (`3.12:14`) — the only
bridges are the conversion intrinsics below. `(Float-Neg)` is `3.12:24` and
`4.2:14`: where `(Neg)` restricts integer negation to a *signed* type, float
negation applies to every float type, and §6.4 makes it total rather than
trapping on a minimum. `(Float-Ord)` is `4.3:5`, which orders floats as well as
integers; `3.12:27`'s partiality is entirely dynamic — statically the result is
`bool` like any other compare. Equality needs no float rule of its own: `(Eq)`
already types `e1 ≟ e2` at any shared `T`, and at `T = float(w)` its borrow side
condition is vacuous, a float being `Copy` and so never moved by a use.

<a id="core:5.8:15"></a>**[core:5.8:15]** Three operator forms are rejected on floats **by the absence of a rule**, which
is how §5 rejects everything it does not admit:

- <a id="core:5.8:16"></a>**[core:5.8:16]** `%` — `(Arith)` admits it only at `int(w,s)` and `(Float-Arith)` omits it, so
  `e1 % e2` at a float type has no derivation (`3.12:25`; the exact truncated
  remainder is the library's `std.math.rem`, ADR-0065 Amendment 1 §7);
- <a id="core:5.8:17"></a>**[core:5.8:17]** the bitwise and shift operators `& | ^ << >> ~` — `(Arith)` and `(BitNot)`
  admit them only at `int(w,s)`, and a float is a datum rather than a bit
  pattern here (§2), so there is nothing for them to act on;
- <a id="core:5.8:18"></a>**[core:5.8:18]** `not` — `(Not)` demands `bool` (`4.4:2`).

<a id="core:5.8:19"></a>**[core:5.8:19]** **Float conversions and the float intrinsics.** The `@f` forms of §2 are the
only bridges between `float(w)` and the rest of the types. Each takes its
result type from context (`3.12:16`, `3.12:17`, `3.12:19`), which elaboration
has already resolved to the concrete `int(w',s')` / `float(w')` the rules name;
their operands are `Copy` scalars used by value, so Σ threads left-to-right
through them and nothing more.

```
  Γ;Σ;Λ ⊢ e ⇒ int(w',s') ⊣ Σ'
  ────────────────────────────────────────────────── (Int-To-Float)
  Γ;Σ;Λ ⊢ @int_to_float(e) ⇒ float(w) ⊣ Σ'

  Γ;Σ;Λ ⊢ e ⇒ float(w) ⊣ Σ'
  ────────────────────────────────────────────────── (Float-To-Int)
  Γ;Σ;Λ ⊢ @float_to_int(e) ⇒ int(w',s') ⊣ Σ'

  Γ;Σ;Λ ⊢ e ⇒ float(w) ⊣ Σ'        w' ≠ w
  ────────────────────────────────────────────────── (Float-Cast)
  Γ;Σ;Λ ⊢ @float_cast(e) ⇒ float(w') ⊣ Σ'

  Γ;Σ;Λ ⊢ e1 ⇒ float(w) ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ float(w) ⊣ Σ2
  ────────────────────────────────────────────────── (Total-Cmp)
  Γ;Σ;Λ ⊢ @total_cmp(e1, e2) ⇒ int(32,signed) ⊣ Σ2

  Γ;Σ;Λ ⊢ e ⇒ float(w) ⊣ Σ'        ⊙ ∈ { @sqrt, @floor, @ceil, @trunc, @round }
  ────────────────────────────────────────────────── (Float-Round)
  Γ;Σ;Λ ⊢ ⊙(e) ⇒ float(w) ⊣ Σ'
```

<a id="core:5.8:20"></a>**[core:5.8:20]** `(Int-To-Float)` accepts an operand of any integer type, signed or unsigned
(`3.12:16`, `4.13:139`); `(Float-To-Int)`'s result may likewise be signed or
unsigned (`3.12:17`, `4.13:140`), and it is the one float form whose *dynamics*
can trap (`3.12:18`; §6.4, `(D-Float-To-Int-Trap)`); `(Float-Cast)` converts
between the two widths and only between them, `w' ≠ w` (`3.12:19`,
`4.13:141`); `(Total-Cmp)` takes two operands of one float type and yields
`i32` (`3.12:31`, `4.13:142`); and `(Float-Round)` is the five same-type unary
intrinsics of `3.12:34` / `4.13:143`. None of the five touches Σ beyond its
operands' own uses, and a *diverging* operand needs no bottom rule here:
(Strict-Bottom) (§5.7) already ranges over intrinsic operands.

<a id="core:5.8:21"></a>**[core:5.8:21]** **The integer conversion `@intCast`.** The integer-to-integer conversion has
the same shape as the float ones: elaboration has resolved the target type
from the use site (`4.13:26`, `4.13:27` — an unresolved or non-integer target
is a compile-time error, E0709), the operand is an integer of any width and
signedness (`4.13:25`), and the operand is a `Copy` scalar used by value, so Σ
threads through it and nothing more. Whether the value *survives* the
conversion is dynamic, not a typing question: `4.13:28` traps when the source
value cannot be represented exactly in the target type, and §6.4's
`(D-Int-Cast-Trap)` is that trap.

```
  Γ;Σ;Λ ⊢ e ⇒ int(w',s') ⊣ Σ'
  ────────────────────────────────────────────────── (Int-Cast)
  Γ;Σ;Λ ⊢ @intCast(e) ⇒ int(w,s) ⊣ Σ'
```

<a id="core:5.8:22"></a>**[core:5.8:22]** Unlike `(Float-Cast)` there is no `w' ≠ w` side condition: `4.13:24`–`4.13:28`
put none on the source, so a cast between two types that happen to coincide is
well-formed and, dynamically, the identity. A *diverging* operand needs no
bottom rule here either — (Strict-Bottom) (§5.7) already ranges over intrinsic
operands.

<a id="core:5.8:23"></a>**[core:5.8:23]** **Struct construction.** Each field initializer is a value-context use of the
declared field type — a move for a non-`Copy` field, a copy for a `Copy` one
(§4.2) — and the result owns every field.

```
  S = struct { f1: T1, ..., fk: Tk }        all k fields supplied, each exactly once  (3.6:5, 3.6:6, 3.6:15)
  Γ;Σ;Λ ⊢ e1 ⇒ T1 ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ T2 ⊣ Σ2     ...     Γ;Σ_{k-1};Λ ⊢ ek ⇒ Tk ⊣ Σk
  ─────────────────────────────────────────────────────────────────────────────── (Struct-Intro)
  Γ;Σ;Λ ⊢ S { f1: e1, ..., fk: ek } ⇒ S ⊣ Σk
```

<a id="core:5.8:24"></a>**[core:5.8:24]** Initializers are typed in the order written and Σ is threaded through them,
matching the source-order evaluation of `3.6:16`/`4.0:9` even though the stored
value places each field in its *declaration* slot (`3.6:9`). A well-formed
literal supplies every field exactly once (`3.6:5`, `3.6:6`); a surface literal
written field-out-of-order (`3.6:15`) is presented here in declaration order by
elaboration without loss of generality. The result owns all fields, so
`qual(S)` is the field join of §3.

<a id="core:5.8:25"></a>**[core:5.8:25]** **Array construction.** All `n` elements share one element type `T`, and the
result has type `[T; n]`.

```
  Γ;Σ;Λ ⊢ e1 ⇒ T ⊣ Σ1     Γ;Σ1;Λ ⊢ e2 ⇒ T ⊣ Σ2     ...     Γ;Σ_{n-1};Λ ⊢ en ⇒ T ⊣ Σn      n ≥ 0
  ─────────────────────────────────────────────────────────────────────────────── (Array-Intro)
  Γ;Σ;Λ ⊢ [ e1, ..., en ] ⇒ [T; n] ⊣ Σn
```

<a id="core:5.8:26"></a>**[core:5.8:26]** Every element is a value-context use of `T` (`3.5:3`, `7.1:3` — one shared
element type),
typed left-to-right with Σ threaded, and the array owns all `n` elements;
`qual([T; n])` is given by §3 (`3.5:1` for the type form). The empty array `[]`
(`n = 0`) is the zero-sized `[T; 0]` and uses nothing; §3's table gives it
`Copy` when `qual(T)` is and `Affine` otherwise — droppable because it carries
nothing (`3.8:74`), but not duplicable (RUE-526).

<a id="core:5.8:27"></a>**[core:5.8:27]** **Call.** A call's type is the callee's return type; its arguments are checked
against the parameter list, each in its call-site mode. By-value arguments are
value-context uses that thread Σ; by-reference arguments take a call-scoped loan
and leave Σ unchanged, per §5.4.

```
  g : fn ( m1 x1:T1, ..., mm xm:Tm ) -> Tr        -- the (monomorphic) signature of g
  the m argument forms a1..am match the m parameters in count and mode  (4.10:3)
  for each i, threading Σ left-to-right (Σ0 = Σ):
      a_i = e          (mi = ∅):       Γ;Σ_{i-1};Λ ⊢ e ⇒ Ti ⊣ Σi                          -- by value: value-context use, §4.2
      a_i = borrow p   (mi = borrow):  fully-owned(Σ_{i-1},p);            Σi = Σ_{i-1};  add (root(p), shared)    to Λ_call   -- §5.4
      a_i = inout p    (mi = inout):   fully-owned(Σ_{i-1},p), p mutable; Σi = Σ_{i-1};  add (root(p), exclusive) to Λ_call   -- §5.4
  Λ_call is CONSISTENT  (law of exclusivity, §5.4)
  for every (r, _) in Λ_call: fully-owned(Σm,r)       -- loans begin at call entry, after all argument evaluation
  Tr ≠ never
  ─────────────────────────────────────────────────────────────────────────────── (Call)
  Γ;Σ;Λ ⊢ g ( a1, ..., am ) ⇒ Tr ⊣ Σm

  Γ ⊢ g : (T₁, ..., Tₘ) → Tr       m = |a₁, ..., aₘ|       Tr = never
  Γ;Σᵢ₋₁;Λᵢ₋₁ ⊢ aᵢ ⇒ Uᵢ ⊣ Ωᵢ       (1 ≤ i ≤ m), with Σ₀ = Σ and Λ₀ = Λ
  Ωᵢ = Σᵢ;Δᵢ for every argument reached before the first one that cannot complete normally
  Δ_args = union of the Δᵢ of the arguments reached
  Δ_call = Δ_args ∪ {⟨diverge, Σm⟩}  if every argument can complete normally (Σm = the state after the last)
            Δ_args                    otherwise
  ─────────────────────────────────────────────────────────────────────────────── (Call-Bottom)
  Γ;Σ;Λ ⊢ g ( a1, ..., am ) ⇒ never ⊣ ⊥;Δ_call
```

<a id="core:5.8:28"></a>**[core:5.8:28]** The result type is the callee's return type `Tr` (`4.10:5`); the argument count
must match the parameter count (`4.10:3`) and each argument's type its parameter
(`4.10:4`). A by-value argument moves a non-`Copy` value into the parameter and
copies a `Copy` one (§4.2), recording that in Σ; a `borrow`/`inout` argument
leaves Σ unchanged and instead contributes a loan to `Λ_call`, which must satisfy
the law of exclusivity (§5.4). Those loans begin at call entry, not at the
syntactic point where their argument forms are checked, so the final `Σm` must
still fully own every loaned root. This rejects a same-argument-list loan plus
consuming or partial move of the same root while preserving access-point
evaluation patterns where a read finishes before the `inout` access begins.
For a normally reached call whose declared return type is `never`, the callee's
body is not re-analyzed at the call site: the call contributes conservative
`⟨diverge, Σm⟩` abrupt-completion context, at the state after its arguments. If an earlier
argument diverges, the call is never reached and only that argument's
abrupt-completion contexts are propagated; a callee that happens
to panic internally therefore does not turn an ordinary call into an exempt
panic edge. The three views agree on this rule (the RUE-523 reconciliation recorded by
RUE-526): the entry recheck here is prose `6.1:36`, which the compiler
enforces as E0208 — the core stated the rule first, the prose and compiler
followed. The
loans are second-class — released when the call returns — so the output Σm
carries only the moves performed by the by-value arguments. Because the core is
fully monomorphic (§1), `g` names a single concrete signature: there is no
overload or generic instantiation to resolve at the call.

<a id="core:5.8:29"></a>**[core:5.8:29]** **Intrinsic forms `@panic` / `@dbg`.** `@panic` transfers control away instead
of yielding a value, so it is typed exactly like the §5.7 diverging forms —
`never` — and (Sub-Never) then admits it wherever a value of any type is
expected. Its output provenance is `⊥_panic` only when its message evaluates
normally; if the message diverges, the intrinsic propagates that operand
provenance. `@dbg` is an ordinary `unit`-typed expression whose operand is a
value-context use.

```
  Γ;Σ;Λ ⊢ s ⇒ (a string type) ⊣ Σ_s;Δ_s
  s can complete normally
  ─────────────────────────────────────── (Panic)        -- dynamics: §6.12, (D-Panic)
  Γ;Σ;Λ ⊢ @panic(s) ⇒ never ⊣ ⊥;(Δ_s ∪ {⟨panic, Σ_s⟩})

  Γ;Σ;Λ ⊢ s ⇒ (a string type) ⊣ ⊥;Δ_s
  ─────────────────────────────────────── (Panic-Operand)
  Γ;Σ;Λ ⊢ @panic(s) ⇒ never ⊣ ⊥;Δ_s

  Γ;Σ;Λ ⊢ e ⇒ T ⊣ Σ'        T ∈ { int(w,s), float(w), bool }   -- plus the surface's String, with the slice statics
  ─────────────────────────────────────── (Dbg)          -- dynamics: §6.9's intrinsic note
  Γ;Σ;Λ ⊢ @dbg(e) ⇒ unit ⊣ Σ'
```

<a id="core:5.8:30"></a>**[core:5.8:30]** `(Panic)`'s `⊥_panic` is what makes a panicking branch contribute nothing to
§5.5's join, exactly as `return`/`break` do, while its provenance means that
§5.6 performs no scope-exit check or drop on that edge — verified against the
compiler: an `if` arm that moves a value and then panics leaves that value
usable after the `if`, and it drops exactly once on the arm that can complete normally.
`(Dbg)`'s operand restriction is the compiler's
(E0702); its dynamics append the operand's rendering to the observable output,
which is why `@dbg` is part of the `Outcome` the differential harness compares
(§6.12). The `float(w)` case is `3.12:39`. This document fixes no *rendering*
for any type — the text a `@dbg` produces for an integer, a `bool`, or a float
is prose (`3.12:40`–`3.12:42` for the float cases, including `NaN`, `inf`,
`-inf`, and `-0.0`), and the differential harness compares the two artifacts'
output rather than deriving it from a rule here. What the calculus does fix
is the rendering's domain: `render(v)` is defined only on the values `(Dbg)`
admits, and it reads only what those values observably are, their integer,
float, or boolean datum. Every one of them is `Copy` and names no allocation
(§6.1), so the output is never a function of an identity the machine mints:
not a binding location `ℓ`, not a buffer identity `A`, and not the identity
the mechanization gives each aggregate (RUE-2323). That is what keeps the
observable output independent of which fresh identities a run happens to
choose. The surface's `String` case, when it arrives with the slice statics,
renders its bytes (`4.13:8a`), read through its buffer, and never the buffer's
identity.

<a id="core:5.8:31"></a>**[core:5.8:31]** **Accessor calls (ADR-0062).** The accessor definition form `fn A.f(…) -> r T
{ b }`, its `yield` body form `b`, and the call expression `p.f(e1..ek)` are §2
productions (RUE-1600 added them; the note there says why an accessor call
cannot be desugared to an ordinary call). Spelled out, an accessor is a method
of the form

```
  A.f : fn ( self_mode self : A, x1:T1, ..., xk:Tk ) -> result_mode T { e_guard ; yield p_y }
```

<a id="core:5.8:32"></a>**[core:5.8:32]** whose body is well-formed iff every non-diverging exit is the single trailing
`yield` of a place `p_y` rooted at the receiver parameter — a projection chain
`self.f…[e]…` (possibly through a nested accessor call), whose guards `e_guard`
either diverge (trap, `@panic`) or fall through, with an empty post-`yield`
continuation. Value parameters are by-value (prose `6.6:4`–`6.6:7`). The
receiver and result modes pair exactly (`borrow`/`borrow` or `inout`/`inout`),
and an `inout` result requires a mutable addressable receiver. A call produces
a mode-bearing place, not a value:

```
  Γ;Σ;Λ ⊢ receiver place p ⇒ A     fully-owned(Σ, p)
  for each i, threading Σ left-to-right (Σ0 = Σ):
      Γ;Σ_{i-1};Λ ⊢ e_i ⇒ Ti ⊣ Σi                       -- by-value guard inputs, §4.2
  A.f is a well-formed accessor with element type T
  mode(result_mode) = shared if result_mode = borrow, exclusive if result_mode = inout
  add (root(p), mode(result_mode)) to Λ_expr    -- extent: the enclosing FULL EXPRESSION
  Λ_expr ∪ Λ_call of every call in that extent is CONSISTENT   (law of exclusivity, §5.4)
      -- a call loan on a place reached through this result belongs to the entry above (core:5.8:34)
  ─────────────────────────────────────────────────────────────────────── (Accessor-Call)
  Γ;Σ;Λ ⊢ p.f(e1, ..., ek) ⇒ place(mode(result_mode), T) ⊣ Σk
```

<a id="core:5.8:33"></a>**[core:5.8:33]** The **full expression** of an occurrence (RUE-1279 — the loan extent above,
previously undefined) is the largest enclosing §2 expression that is not itself
a proper subexpression of another: walk outward from the occurrence and stop at
the first *full-expression position* — the bound expression `e1` of
`let μ x = e1; e2`, the discarded `e1` of `e1; e2`, the right-hand side of
`assign`, the operand of `return`, the scrutinee of an `if`/`match`, or an
entire arm body, loop body, or function body. The expression occupying that
position is the full expression; an accessor loan taken anywhere inside it
lives until precisely that expression has reduced to a value (or been
discarded by an unwinding form, §6.9/§6.10). This is the same granularity at
which §6.7's temporaries die, so the loan cannot outlive any storage it
depends on.

<a id="core:5.8:34"></a>**[core:5.8:34]** The result is usable in **place contexts only**: it may be read (a `Copy`-shaped
read; reading out an owning value would mint a second owner and is rejected —
the same argument as the RUE-651 `get` gate), projected further, passed as a
`borrow` argument, be the receiver of a `borrow self` method, or compared
(§5.4's compare loan). A `place(exclusive, T)` result, or a place projected
from one, may also be passed as an `inout` argument or be the receiver of an
`inout self` method (prose `6.6:10`, `6.6:15`). (The compiler currently
rejects the `borrow`-argument form for an exclusive result, though it accepts
the `borrow self` form; RUE-2661.) None of these by-reference
uses is a new access of `root(p)`: the call loan `(Call)` takes for a `borrow`
or `inout` argument, or for a `borrow self` or `inout self` receiver, on a
place reached through the result is attributed to the result's own
`(root(p), mode(result_mode))` entry in `Λ_expr`, and is not added to that
call's `Λ_call` again as an entry on `root(p)`. The (Accessor-Call) premise
"`Λ_expr ∪ Λ_call` … CONSISTENT" therefore does not set a result against its
own use: `set(inout v.get_mut(i))` and `v.get_mut(i).reset()` are consistent,
and so is a `borrow self` method on an exclusive result. The attribution covers
only places reached through the result, and it only stops a use from being
checked against its own result's entry. Every other use of `root(p)` in the
extent is either an entry of its own or a use checked against `Λ`, and stays
checked against the result's loan (prose `6.6:10`). For example, an exclusive
use is rejected against any accessor result: an `inout` argument or
`inout self` receiver on `root(p)` or a place under it is an entry, while an
assignment to it or a move of it is caught by the "loaned in `Λ`" premises of
§5.1/§5.2 (core:5.4:2). A shared use of a place under `root(p)` not reached
through the result is rejected against an exclusive result, in either order.
Such a use is a `borrow` argument or `borrow self` receiver, a plain read
(`two(p.d.v, p.cm().get())`), a compare, or an address formation
(`@raw`/`@raw_mut`/`@field_ptr`). The calculus states the `borrow`-argument,
receiver, and compare cases as loans; the compare loan (core:5.4:7) is scoped
to the compare itself. Two cases are unstated. Reads are unstated because
core:5.4:2 forbids moving and (under a shared loan) mutating, but says nothing
about reading under an exclusive loan (RUE-2662). Address formation is unstated
because it is not yet in the core. A conflict between a result's
attributed use and another argument of the same call, as in
`use(borrow v.get_ref(i), inout v)`, is still rejected: the result's entry in
`Λ_expr` and the call's `(root(v), exclusive)` entry are inconsistent. The
compiler reports that case through its argument-exclusivity check (E0430,
prose `6.6:10`) rather than E0259. That is a choice of diagnostic, not a
different rule. A
`place(shared, T)` result, or a place projected from one, is not mutable, so
(Call)'s `p mutable` premise fails for it as an `inout` argument or as the
receiver of an `inout self` method: it is rejected with E0259 when `root(p)` is
mutable (prose `6.6:10`), and by the mutability premise itself, E0203, when it
is not (prose `6.1:43`). Whether a result may be the receiver of an
`inout self` **accessor** is left open (RUE-2530). It may **not** be
returned, stored, bound by a `let`, or captured in an aggregate — each escape
would let the loan outlive its extent (prose `6.6:9`–`6.6:11`). Unlike `(Call)`'s
loans, which are discharged at the call, the accessor loan joins the enclosing
full expression's loan set `Λ_expr` — the same extent generalization the §5.4
equality-compare paragraph anticipates — so an exclusive use of `root(p)`
anywhere in that extent is inconsistent (`use(v.get_ref(i), g(inout v))` is the
canonical rejection). This is the first construct that makes the dormant
"loaned in Λ" premises of §5.1/§5.2 observable within a single judgment; no new
§7 theorem shapes are introduced — the result's extent is bounded by its
expression, so second-classness, view-intact, loan-extent-nesting, and
handle-uniqueness quantify over it unchanged.

<a id="core:5.8:35"></a>**[core:5.8:35]** Dynamically an accessor call is not a `(D-Call)`: the call reduces **by the
accessor's inlined body** — the guards run in the caller (and may trap, §6.12)
and the redex is then replaced by the projected place itself, `(ℓ, π·π_y)` for
a user accessor over §6.9's by-ref place plumbing, or `view⟨A | o, 1⟩` for the
trusted `ArrayBuf(T).get_ref` bridge (§6.13.3). No activation record is pushed and no
calling convention for
"returning a place" exists; that absence is the RUE-1012 forward-compatibility
contract.

<a id="core:5.8:36"></a>**[core:5.8:36]** For an exclusive result, assignment through the yielded place is a place write:
the right-hand side is evaluated first, then the destination's old value is
dropped, then the new value is stored. The ordinary linear-overwrite premise
therefore applies to the yielded destination; a live linear value cannot be
silently overwritten unless reinitialization is proven. Shared results may
coexist, while an exclusive result conflicts with every shared or exclusive
loan on the same root in either evaluation order. This phase remains
root-granular and excludes coroutine bodies, `Option(inout T)`, and
path-granular disjointness.

---

## 6. Dynamic semantics (small-step, with an executable presentation)

<a id="core:6:1"></a>**[core:6:1]** This section gives the small-step operational semantics for **every** core form
of §2. It has two executable presentations that must agree with it: the
mechanization's definitional interpreter (`lean/`, ADR-0097), which
`03-metatheory.md` proves semantically equivalent to the reduction relation here
on the programs its checker accepts: in both directions, the small-to-big one
modulo fuel (`RueCore.eval_big_to_small`, `RueCore.eval_small_to_big`), and with
divergence agreeing too (`RueCore.eval_diverges_iff`); and
`crates/rue-oracle` — the executable reference
interpreter that runs a core program and produces its exit code, its `@dbg`
output, its panics, and its drop trace, and is differential-tested against the
compiler on the RUE-50 corpus. Each rule group below cites the oracle function
or CFG-instruction arm that realizes it (in `crates/rue-oracle/src/lib.rs`;
cited by *name*, not line number, so the citations survive the oracle growing —
RUE-526), so the paper semantics and the
executable semantics are one artifact read two ways: **the thing that governs the
spec is the thing we can run.** Where a rule and the interpreter disagree, one of
them is a bug (RUE-305) — that is the point of pinning both.

> <a id="core:6:2"></a>**[core:6:2]** The oracle interprets over the compiler's typed **CFG**, not directly over the
> §2 surface AST; the CFG is that AST after control flow is made explicit
> (`if`/`match`/`loop` become `Branch`/`Switch`/`Goto`, `let`/`;` become straight-
> line SSA). The reduction below is over the §2 forms; the correspondence is the
> obvious one, noted per group. Any place where the two could observably differ
> is a differential-test obligation.

### 6.1 The machine configuration

<a id="core:6.1:1"></a>**[core:6.1:1]**

```
  Block ids      A ∈ BlockId                 -- memory-block identities (the RUE-390 ruling: memory blocks, not addresses)
  Locations      ℓ ∈ Loc ⊂ BlockId           -- binding allocations: one single-cell allocation per live let-binding or by-value parameter
  Cell contents  c ::= v | ⊘                 -- ⊘ = uninitialised / moved-out (the dynamic image of Σ's absence/MovedOut, §5)
                   | { c1,…,ck }_S | [ c1,…,cn ] | Kj⟨ c1,…,ca ⟩   -- an aggregate holding contents, so a ⊘ can sit at any depth (§6.11)
  Allocations    a ::= [ c1, …, cn ]         -- live: n ≥ 0 cells (a binding allocation always has exactly one)
                     | †                      -- dead: the identity is spent, its storage gone, and it is never reused (§6.13)
  Store          H : BlockId ⇀ a             -- the block store
  Values         v ::= n_T                    -- a scalar integer n of type T = int(w,s), with min_T ≤ n ≤ max_T
                     | f_T                     -- a float datum f ∈ 𝔽_w of type T = float(w) (§2's value set; §6.4)
                     | b                       -- b ∈ { true, false }
                     | ⟨⟩                      -- unit
                     | { v1, …, vk }_S         -- a struct-S value (fields in declaration order)
                     | [ v1, …, vn ]           -- an array value (elements in ascending index)
                     | Kj⟨ v1, …, va ⟩         -- an enum value: variant tag Kj (0-based index j) + payload v1..va (a = 0 ⇒ just the tag)
                     | buf⟨A⟩                  -- an owned pointer: the opaque identity of a buffer allocation (§6.13)
                     | view⟨A | o, k⟩          -- a second-class view of k cells of allocation A starting at cell o (§6.13)
  Environment    ρ : Var ⇀ Loc × Path        -- per activation record: each in-scope binding → its root cell and a projection path
                                             --   (RUE-1279: declared here once, not silently widened at §6.9. Every
                                             --   by-value binding has path ε, and ρ(x) = ℓ abbreviates ρ(x) = (ℓ, ε)
                                             --   throughout §6.3–§6.8; only §6.9's by-ref parameter bindings carry a
                                             --   non-ε path, composed under any further projection)
  Drop scope     s = [ℓ1, …, ℓq]             -- cells with a drop obligation at this scope's exit, in creation order (dropped newest-first)
  Activation record
                 φ = ⟨ ρ ; σ ⟩ ,  σ = [s1, …, sr]   -- a stack of r ≥ 1 open drop scopes; σ's top is the innermost scope
  Control stack  K ::= halt                    -- bottom: nothing pending; a returned value is the program result
                     | ret(E, φ) · K           -- a caller suspended in evaluation context E (§6.2), activation record φ, awaiting a callee's value
                     | loopβ(E, e_body, φ) · K -- a loop boundary: the loop's evaluation context E (§6.2), its body e_body, and the
                                             --   activation record φ to resume; break unwinds to here and yields ⟨⟩ to E
  Config         C ::= ⟨ H ; φ ; K ; e ⟩       -- the current activation record φ, evaluating expression e
                     | ↯κ                        -- halted in a trap of category κ ∈ { overflow, div-zero, rem-zero, bounds, cast-overflow, user } (exit 101)
                     | ✓n                        -- halted normally with process exit code n
```

<a id="core:6.1:2"></a>**[core:6.1:2]** The reduction relation is `C → C'`. The store `H` is global (locations never
alias across activation records except through the by-reference sharing of §6.9); `φ` and `K`
carry the per-call control state the sketch attributed to `K`. This matches the
oracle's `Interp`/`Frame` types: a `Frame` is `φ`, its
`locals`/`params` vectors are the cells reachable through `ρ`, and its evaluation
proceeds block-by-block exactly as `E`-decomposition proceeds redex-by-redex.

<a id="core:6.1:3"></a>**[core:6.1:3]** The store's allocations come in two kinds, distinguished only by how they are
minted (the RUE-390 ruling: stack storage and dynamically allocated buffers
are both memory blocks, separated only where the semantics requires
it). **Binding allocations** `ℓ ∈ Loc` are minted by `(D-Let)`, `(D-Match)`,
and `(D-Call)`, always hold exactly one cell, and are tombstoned by the scope
exit that drops them; `H(ℓ) = c` and `H[ℓ ↦ c]` throughout §6.3–§6.11
abbreviate the one-cell forms `H(ℓ) = [c]` and `H[ℓ ↦ [c]]`, so every rule in
those sections reads unchanged. **Buffer allocations** are minted, read,
written, resized, and tombstoned only by the machine operations and container
specification equations of §6.13; no §2 expression form touches one directly. A
fresh identity is one not in `dom(H)`; dead allocations stay in the domain as
`†`, so an identity is never reused — which is what makes a stale `buf⟨A⟩` or
`view⟨A | o, k⟩` permanently dead rather than accidentally valid again.

<a id="core:6.1:4"></a>**[core:6.1:4]** `n_T` records the value's integer type because overflow, comparison signedness,
and bitwise width all depend on it; the oracle carries the same information out of
band on each CFG instruction's `ty` field. `f_T` records its width for the same
kind of reason — rounding, the comparison predicates, and `@total_cmp`'s order
are all width-dependent, and `𝔽_32` and `𝔽_64` are disjoint value sets (§2).
A float cell is `Copy` (§3), so it is read by `(D-Use-Copy)` and never moved,
never marked `⊘`, never registered in a drop scope, and never names an
allocation: floats add nothing at all to the store discipline of this section.
A discriminant-only enum value `Kj⟨⟩` is stored as its bare tag (the oracle's
`Value::Int` tag); a payload-carrying `Kj⟨v1..va⟩` as the tagged aggregate
(`Value::Aggregate`, RUE-285).

<a id="core:6.1:5"></a>**[core:6.1:5]** Five **unwinding helpers** on activation records, used by the rules below, all defined in terms of
the drop relation `drop(H, ℓ)` of §6.11 (which is itself a no-op on a `⊘` or
`Copy` cell, so these fold harmlessly over non-droppable bindings):

```
  drop-retire(H, ℓ)              = drop(H, ℓ) [ℓ ↦ †]              -- scope-exit teardown of one binding: run its drop, then tombstone it
  push-scope(⟨ρ;σ⟩)              = ⟨ρ; [] :: σ⟩                    -- open a fresh, empty innermost scope
  run-scope-drops(H, ⟨ρ; s::σ⟩) = drop-retire the cells of s newest-first, yielding H'; resulting activation record ⟨ρ; σ⟩   -- close ONE (innermost) scope
  run-all-scope-drops(H, φ)      = iterate run-scope-drops until φ has no open drop scopes (teardown of the whole activation record, on return)
  unwind-drops(H, φ', φ)         = run-scope-drops repeatedly on φ' until its open-drop-scope stack equals φ's (break: down to a boundary)
```

<a id="core:6.1:6"></a>**[core:6.1:6]** A scope gains a cell to drop when a `let` (§6.7) or a `match` arm (§6.6) binds one;
`inout`/`borrow` parameters are deliberately never recorded (§6.9), which is how
they escape the drop obligation (§5.6). Tombstoning the binding allocation after
its drop is the RUE-390 change: a scope-exited cell's identity is dead, so any
residual access to it — which a well-typed program never performs (§7,
no-use-after-drop) — is *stuck* rather than silently readable. Overwrite-drop
(§6.8) and `@drop` (§6.11) do **not** tombstone: the binding stays live and
reinitializable there.

### 6.2 Evaluation order: contexts, search, and panic propagation

<a id="core:6.2:1"></a>**[core:6.2:1]** Evaluation is left-to-right, inheriting the prose order `4.0:3–9` verbatim (the
same order §5 threads Σ through). This is fixed by a grammar of single-hole
**evaluation contexts** `E`, whose hole marks the one subexpression reduced next:

```
  E ::= [·]
      | E ⊕ e  | v ⊕ E                                   -- arithmetic / bitwise / shift operands, left then right
      | E ≟ e  | v ≟ E                                   -- equality operands (the operand is BORROWED, not moved — §6.3)
      | ⊖ E                                              -- unary neg / not / bitnot
      | S{ f1=v1, …, f_{i-1}=v_{i-1}, fi=E, f_{i+1}=e, … }  -- struct field i (earlier fields already values)
      | [ v1, …, v_{i-1}, E, e_{i+1}, … ]                -- array element i
      | Kj( v1, …, v_{i-1}, E, e_{i+1}, … )              -- enum payload component i
      | E . f  | E [ e ]  | v [ E ]                       -- projection base, then index
      | g( v̄, …, E, … )                                  -- a by-VALUE call argument (a by-ref arg is a place, not reduced — §6.9)
      | @dbg( E )  | @panic( E )  | @f( v̄, …, E, … )     -- intrinsic operands: @dbg's and @panic's message (§6.12), and a
                                                         --   float intrinsic's operands, left to right (§5.8, §6.4)
      | if E { e1 } else { e2 }                          -- scrutinee
      | match E { … }                                    -- scrutinee
      | let x = E ; e2                                   -- bound expression (e2 not entered until E is a value)
      | E ; e2                                           -- discarded expression
      | assign p = E                                     -- right-hand side FIRST (5.2:14), before any index of p
      | assign p[ v̄, E, e … ] = v                       -- then p's index subexpressions, left to right (below)
      | return E
      | endscope(ℓ̄) in E                                 -- the administrative scope-close form of §6.7 (RUE-1277: without
                                                         --   this context, a let's body could never take a step)
```

<a id="core:6.2:2"></a>**[core:6.2:2]** A place `p` used in value context (the `e ::= p` production) is a redex once its
index subexpressions are values; the contexts `E[e]`/`v[E]` reduce those indices
left-to-right first (as `resolve_path` does). An assignment **target** is the
other way round (`5.2:14`, normative, with its worked example
`arr[tap(1)] = tap(2)` printing `2` then `1`): `assign p = E` reduces the
right-hand side to a value first, then `p`'s index subexpressions left to right
(`assign p[ v̄, E, e … ] = v`), and only then is the place resolved — every
bounds check at its step — for (D-Assign)'s overwrite-drop and store (§6.8). A
trap or an unwinding `return` in an index therefore abandons an
already-evaluated right-hand side, which no rule drops (§6.12: a panic runs no
drops; §6.9: a `return` drops the activation record's cells, not the values held in the
context it discards). The two structural
rules that drive every reduction:

```
  ⟨ H ; φ ; K ; r ⟩ → ⟨ H' ; φ' ; K' ; e' ⟩          -- r is a redex reduced by a §6.3–§6.11 rule
  ───────────────────────────────────────────────────────────────── (Search)
  ⟨ H ; φ ; K ; E[r] ⟩ → ⟨ H' ; φ' ; K' ; E[e'] ⟩

  a redex rule fires ↯κ                                -- a trap (§6.12)
  ─────────────────────────────────── (Panic-Lift)     -- for any context E
  ⟨ H ; φ ; K ; E[r] ⟩ → ↯κ
```

<a id="core:6.2:3"></a>**[core:6.2:3]** The `Call`/`Return`/`break` steps that rewrite `φ`/`K` appear below
with the activation record explicit. Most state the context of their focus:
`(D-Call)` at `E[ g(a1,…,am) ]` (§6.9), `(D-Loop-Enter)` at
`E[ loop { e } ]` (§6.10), and the unwinding rules at `E'[return v]` /
`E'[break]` (`core:6.2:4`). The rest, `(D-Return-Value)` (§6.9) and
`(D-Loop-Iter)` (§6.10), fire only when the whole focus is a value, and a
value is never a redex for (Search). A rule that states the context of its
focus is **not** lifted by (Search): the context it states is the whole
context of the focus, so it never fires under a further one. Lifted,
`(D-Call)` or `(D-Loop-Enter)` would run the body inside the outer context
instead of recording that context in its `ret` or `loopβ` frame (RUE-2398).
(Panic-Lift) is why a trap anywhere abandons the whole configuration: a panic
is not a value and no context can consume it, so it propagates to the top and
halts (`Interp::run`).

<a id="core:6.2:4"></a>**[core:6.2:4]** `return v` and `break` have the same *shape* of behavior — no context can
consume them, so they discard the context around them — but unlike a panic
they unwind **with drops**: `(D-Return)`/`(D-Return-Value)` (§6.9) and
`(D-Break)` (§6.10) fire on `E[return v]` / `E[break]` for any context `E`,
discarding `E` (including any pending `endscope` markers inside it) and
running the discarded scopes' drops from the activation record's drop scopes σ instead.
That is why §6.7 registers every binding's cell in σ *as well as* in its
`endscope` marker: the marker is the normal-path close, and σ is what survives
when an unwinding form throws the marker away (RUE-1277). The value
(`v`, or `⟨⟩` for `break`) then goes to the context its target frame recorded:
a caller's `ret(E, φ)` or a loop boundary's `loopβ(E, e, φ)` (§6.1).

### 6.3 Literals and the use of a place (copy / move)

<a id="core:6.3:1"></a>**[core:6.3:1]** A literal is already a value; it takes no step except to *be* one. Its width and
signedness were resolved by elaboration (§5.8), so the machine stores the concrete
`n_T` / `b` / `⟨⟩` (`Const`/`BoolConst`).

<a id="core:6.3:2"></a>**[core:6.3:2]** Using a place `p` in value context is the operational side of §4.2 / §5.1. At
static elaboration, every such use receives a closed annotation `μ`; it is one
of `Declared(d,π_s,T)`, `Untrackable(f,T)`, or `Ordinary(qual(T),T)`. The
`Untrackable` annotation contains the concrete `uf` data from §4.2, including
whether an applicable declared-linear prefix exists. Such a prefix is rejected
during static checking; otherwise the action is `OrdinaryDynamic`. A place in a
by-reference or equality context receives `Borrowed` instead. Thus the dynamic
rules consume elaboration metadata; they never consult `Γ`, recompute a
declared-linear prefix, or recover constant-index provenance after reduction.

<a id="core:6.3:3"></a>**[core:6.3:3]** Let `p` resolve, under ρ, to a root cell `ℓ` and an evaluated projection path
`π` (field indices and already-reduced array indices, §6.2); write `H(ℓ)@π` for the
sub-value reached by following `π` into `H(ℓ)`, and `H[ℓ@π ↦ ⊘]` for the store
with that sub-position replaced by the moved-out marker. Reading navigates the
stored aggregate exactly as `place_read` does.

<a id="core:6.3:4"></a>**[core:6.3:4]** The declared-linear projection case is a distinct redex. If the elaboration
annotation is `μ = Declared(d,π_s,T)` and `d` resolves to `ℓ@π_d`, let
`split(H(ℓ)@π_d, π_s) = (v, [r_1, ..., r_m])` expose the selected leaf `v` and
the ordered unselected residue values. `split` walks structs in declaration
order and arrays in ascending constant-index order; at each selected step it
recurses, and at each unselected step it appends the whole value. Define
`destructure(H, ℓ@π_d, π_s) = (H', v)` by first applying `drop*` to
`[r_1, ..., r_m]` left-to-right and then setting the consumed place `ℓ@π_d` to
`⊘` in the resulting store. Thus each legally droppable residue is destroyed
immediately and exactly once, while a linear residue is excluded by the
`(Use-Declared-Linear-Destructure)` premise before this redex can fire.

```
  ρ(root(p)) = ℓ      μ = Declared(d,π_s,T)   d resolves to ℓ@π_d
  H(ℓ)@π_d is the aggregate selected by d      H(ℓ)@(π_d·π_s) = v
  (H',v) = destructure(H, ℓ@π_d, π_s)
  ───────────────────────────────────────────────────────── (D-Use-Declared-Linear)
  ⟨ H ; φ ; K ; p ⟩ → ⟨ H' ; φ ; K ; v ⟩
```

<a id="core:6.3:5"></a>**[core:6.3:5]** Only the selected place `d` is replaced by `⊘`; a declared-linear ancestor and
all of its unrelated residue remain in the store and retain their ownership
obligations. The selected value `v` is the result transferred to the context,
not a value dropped by `destructure`. The aggregate nodes on the path from
`ℓ@π_d` down to `v`'s parent are neither transferred nor dropped: once the leaf is
handed on and the residue dropped, each of them holds only `⊘`s and ends
without a drop or a destructor run (`3.9:34` keeps a destructor-bearing value
off the path). That ending is a dead-remainder consumption, the same one a
`match` gives its scrutinee (§6.6). An untrackable path follows its closed
`Untrackable` fallback annotation below; it is not silently reclassified as an
ordinary path after reduction. A by-reference or equality projection is not a
value-context use and never fires this rule.

<a id="core:6.3:6"></a>**[core:6.3:6]** For an untrackable path with an applicable declared-linear prefix, static
checking rejects the use with E0904 before evaluation: no dynamic redex may discharge an
unidentified linear sibling obligation. Otherwise, `μ =
Untrackable(OrdinaryDynamic,T)` retains the ordinary dynamic-index behavior: a
Copy read leaves storage live, while a non-Copy move is rejected by the static
dynamic-index rule.

```
  ρ(root(p)) = ℓ      μ = Untrackable(OrdinaryDynamic,T)
  qual(T) = Copy      H(ℓ)@π = v
  ─────────────────────────────────────────────── (D-Use-Untrackable-Dynamic-Copy)
  ⟨ H ; φ ; K ; p ⟩ → ⟨ H ; φ ; K ; v ⟩
```

```
  ρ(root(p)) = ℓ      μ = Ordinary(Copy,T)      H(ℓ)@π = v
  ─────────────────────────────────────────────────────────────────── (D-Use-Copy)
  ⟨ H ; φ ; K ; p ⟩ → ⟨ H ; φ ; K ; v ⟩                         -- the cell is left untouched

  ρ(root(p)) = ℓ      μ = Ordinary(qual(T),T)  H(ℓ)@π = v
  qual(T) ∈ {Affine,Linear}
  ─────────────────────────────────────────────────────────────────── (D-Use-Move)
  ⟨ H ; φ ; K ; p ⟩ → ⟨ H[ℓ@π ↦ ⊘] ; φ ; K ; v ⟩               -- whole- or partial-place move; source becomes ⊘
```

<a id="core:6.3:7"></a>**[core:6.3:7]** `(D-Use-Move)` writes `⊘` at exactly the sub-position moved (the whole cell for a
whole-place use, one field/element for a projection — the *partial move* of
§4.2), so the later scope-exit drop of `ℓ` (§6.11) skips it and cannot free it a
second time. In a **well-typed** program `H(ℓ)@π` is never `⊘` when a use fires —
that is the no-use-after-move theorem (§7); the oracle nonetheless treats a read
of an absent cell as a hard error (`get_local`) so a violation is
caught rather than masked. The oracle achieves the `⊘`-marking *statically* — the
compiler's drop elaboration omits the drop of a moved place, so no runtime marker
is needed (`run_drop`'s note); the paper machine marks it
dynamically. The two are observably identical: the same values are dropped the
same number of times.

<a id="core:6.3:8"></a>**[core:6.3:8]** Equality operands are the exception (§4.1, §5.4, `4.3:3f`): the operand place is
**read through a shared loan and not moved**, regardless of whether its path
would otherwise receive a declared or untrackable plan. The explicit place-read
redex is:

```
  p occurs as the operand of `≟`       μ = Borrowed
  ρ(root(p)) = ℓ                       H(ℓ)@π = v
  ─────────────────────────────────────────────── (D-Use-Shared-Read)
  ⟨ H ; φ ; K ; p ⟩ → ⟨ H ; φ ; K ; v ⟩
```

<a id="core:6.3:9"></a>**[core:6.3:9]** It leaves the cell `Owned`; no destructure, fallback action, or drop is run.
By-reference arguments likewise carry `Borrowed` place metadata but are
consumed by the call's loan rules rather than this value-producing redex. The
oracle simply reads both equality operands without disturbing storage (`cmp`).

### 6.4 Primitive operators

<a id="core:6.4:1"></a>**[core:6.4:1]** All operands are `Copy` scalars, already reduced to `n_T`, `f_T`, or `b` by
§6.2. The integer operator rules below are stated over `n_T` at
`T = int(w,s)` and the float ones over `f_T` at `T = float(w)`, and **no
operator rule's premises are met by both** — which is what keeps the integer
traps off floats without any rule having to say so. Only `(D-Eq)`, which is
stated over arbitrary values, spans the two, and it does so through the leaf
clauses of `≈`.

<a id="core:6.4:2"></a>**[core:6.4:2]** **Arithmetic `+ - *` and unary `neg`** compute over ℤ and **trap on overflow** —
Rue arithmetic never wraps (`3.1:6/13`). Let `n1 ⊕_ℤ n2` be the exact integer
result:

```
  min_T ≤ (n1 ⊕_ℤ n2) ≤ max_T          ⊕ ∈ { +, -, * }
  ───────────────────────────────────────────────────── (D-Arith)
  (n1)_T ⊕ (n2)_T  →  (n1 ⊕_ℤ n2)_T

  (n1 ⊕_ℤ n2) < min_T   or   (n1 ⊕_ℤ n2) > max_T
  ───────────────────────────────────────────────────── (D-Arith-Trap)
  (n1)_T ⊕ (n2)_T  →  ↯overflow
```

<a id="core:6.4:3"></a>**[core:6.4:3]** `(D-Arith)`/`(D-Arith-Trap)` are `arith` + `range_check`: the interpreter computes in `i128` (wide enough that no host
overflow precedes the range check) and traps when the result leaves `[min_T,
max_T]`. `neg` is the unary case: `neg (min_T)_T → ↯overflow` because `-min_T >
max_T` for a signed `T` (`Neg`).

<a id="core:6.4:4"></a>**[core:6.4:4]** **Division and remainder `/ %`** add two extra traps before the range check
(`divmod`):

```
  n2 ≠ 0    ¬(s = signed ∧ n1 = min_T ∧ n2 = -1)      q = n1 quot n2 (truncated toward zero)
  ───────────────────────────────────────────────────────────────────────────── (D-Div)
  (n1)_{int(w,s)} / (n2)_{int(w,s)}  →  (q)_{int(w,s)}

  (n2)_T = 0_T                                    ───────────────────────── (D-Div-Zero)
                                                  (n1)_T / (n2)_T → ↯div-zero

  s = signed    n1 = min_T    n2 = -1             ─────────────────────────── (D-Div-Overflow)
                                                  (n1)_T / (n2)_T → ↯overflow
```

<a id="core:6.4:5"></a>**[core:6.4:5]** `%` is identical with `q` the truncated remainder `n1 rem n2`, trapping
`↯rem-zero` on a zero divisor and `↯overflow` on `min_T % -1` (the hardware
`idiv` faults there even though the mathematical remainder is 0 — `divmod`'s remainder arm).

<a id="core:6.4:6"></a>**[core:6.4:6]** **Float arithmetic `+ - * /` and unary `neg` never trap** (`3.12:21`). Write
`f1 ⊕_w f2` for the IEEE 754 binary-`w` operation named by `⊕`: the exact
mathematical result on the two data, rounded by `rnd_w` (§2 — nearest, ties to
even), together with the special cases IEEE 754 fixes for zero, infinite, and
NaN operands. `⊕_w` is a **total function** `𝔽_w × 𝔽_w → 𝔽_w` (§7's lemma), so
one rule suffices and there is no companion trap rule:

```
  ⊕ ∈ { +, -, *, / }        f = f1 ⊕_w f2          -- defined for every f1, f2 ∈ 𝔽_w
  ───────────────────────────────────────────────────────────────── (D-Float-Arith)
  (f1)_{float(w)} ⊕ (f2)_{float(w)}  →  (f)_{float(w)}

  ───────────────────────────────────────────────────────────────── (D-Float-Neg)
  neg (f)_{float(w)}  →  (-f)_{float(w)}      -- sign flip only: -(+0) = -0, -NaN(σ) = NaN(-σ) (3.12:24)
```

<a id="core:6.4:7"></a>**[core:6.4:7]** None of `(D-Arith-Trap)`, `(D-Div-Zero)`, or `(D-Div-Overflow)` applies to a
float redex: each is stated over `n_T` at an integer `T`, so its premises are
never met. That is exactly the divergence `3.12:22` names — the integer
division rule "does not apply to floating-point operands" — and `3.12:23`'s
answer for overflow. Spelled out, as *corollaries of* `⊕_w` rather than as
extra rules:

```
  f1 finite and ≠ ±0,  f2 = ±0    ⟹  f1 / f2 = ±inf, sign = sign(f1) xor sign(f2)   (3.12:22)
  f1 = ±0  and  f2 = ±0           ⟹  f1 / f2 = NaN(σ_NaN)                           (3.12:22)
  exact result too large for 𝔽_w  ⟹  rnd_w yields ±inf of the exact result's sign   (3.12:23)
  exact result too small for 𝔽_w  ⟹  rnd_w yields ±0 of the exact result's sign     (3.12:23)
  either operand a NaN            ⟹  the result is a NaN                            (IEEE 754)
```

<a id="core:6.4:8"></a>**[core:6.4:8]** The last clause fixes only that a NaN comes out, because that is all IEEE 754
promises. Which NaN splits two ways. A NaN an **invalid operation creates** —
`0/0`, `inf - inf`, `0 · inf`, `inf/inf`, `@sqrt` of a negative — is
`NaN(σ_NaN)` (`3.12:44`). A NaN that is merely **propagated** from an operand
keeps *that operand's* sign, `σ_NaN` notwithstanding; and which operand wins
when both are NaNs is target-defined (§9 item 5, RUE-2283 — x86-64 and AArch64
both take the first). So a rule may not assume a propagated NaN's sign, and the
mechanization does not: `RueCore.FloatLaws.arith_nan` says `isNaN` and no
more, and the propagation its executable instance implements is checked against
the compiler rather than assumed.

<a id="core:6.4:9"></a>**[core:6.4:9]** `neg` on a float is not the integer `neg` of `(D-Arith)`: "`neg (min_T)_T →
↯overflow`" is a statement about `int(w,signed)`, while `3.12:24` makes float
negation total — it flips a sign bit and changes nothing else, on `-0.0` and on
a NaN alike. No float arithmetic redex can step to a panic.

<a id="core:6.4:10"></a>**[core:6.4:10]** **Comparison `≟` and the ordering compares `< > <= >=`** yield `bool`
(`cmp`). Integer scalars compare by their integer value, respecting
signedness (the value `n_T` already carries the sign). A **float** scalar
compares by the IEEE 754 predicate at its width (`3.12:27`, `4.3:5`): `-0.0`
and `+0.0` compare equal and neither is less than the other (`3.12:28`), and
when either operand is a NaN the two are *unordered*, so every ordering compare
is `false` and `!=` is the only compare that is `true`.

```
  ⋚ ∈ { <, >, <=, >= }      r = the IEEE 754 binary-w predicate named by ⋚, applied to (f1, f2)
  ───────────────────────────────────────────────────────────────── (D-Float-Ord)
  (f1)_{float(w)} ⋚ (f2)_{float(w)}  →  r        -- r = false whenever f1 or f2 is a NaN (3.12:27)
```

<a id="core:6.4:11"></a>**[core:6.4:11]** Only `==`/`!=` may reach an aggregate (ordering on aggregates is a §5 type
error); there they compare **structurally** — a struct field-by-field, an array
element-by-element, an enum same-tag-and-equal-payload, recursing into nested
aggregates (RUE-285) — and compare a value of each canonical text rung (`str`,
`Str(N)`, or `StrBuf`) by its byte content (`4.3:2`):

```
  v1 ≈ v2  ⟺  v1 and v2 are structurally equal      (integer / bool / unit scalars by value; FLOAT scalars by the
                                                     IEEE 754 equality of 3.12:27; aggregates componentwise;
                                                     strings by content)
  ─────────────────────────────────────────────────────────────────────────────────── (D-Eq)
  v1 == v2 → (v1 ≈ v2)                v1 != v2 → ¬(v1 ≈ v2)
```

<a id="core:6.4:12"></a>**[core:6.4:12]** **`≈` is a partial equivalence on the core's types, and a total predicate
(RUE-2007, amended by RUE-2158).** Every `T` of §2 bottoms out in an
`int(w, s)`, `float(w)`, `bool`, or `unit` leaf, and the canonical text rungs
added by §6.13.4 compare by byte content. The float leaf is the whole reason
the qualification is needed; its clause of `≈` is IEEE 754 equality
(`3.12:27`, `3.12:28`):

```
  (f1)_{float(w)} ≈ (f2)_{float(w)}  ⟺  f1 and f2 are the same finite value,
                                        or both +inf, or both -inf,
                                        or both zeros of either sign  (-0.0 ≈ +0.0, 3.12:28)
                                    and NEVER when either is a NaN    (3.12:27)
```

<a id="core:6.4:13"></a>**[core:6.4:13]** Every other leaf relation is reflexive, so `≈` is symmetric and transitive
everywhere, and reflexive everywhere *except* through a NaN: `¬(v ≈ v)` for any
`v` reaching a NaN, at any depth (`3.12:29`). `≈` is therefore a *partial*
equivalence — a partial equivalence *relation* in the usual sense, symmetric
and transitive without being reflexive, not a partially **defined** one. It
remains a **total predicate**: every pair of well-typed values is either related
or not, so `(D-Eq)` still fires on every pair and progress is untouched. What
`≈` loses is reflexivity, not definedness. Prose `4.3:3b` and `4.3:3g`, which
cite this rule, say the same, and now cite it exactly: the float leaf they
describe is in the model, not outside it.

<a id="core:6.4:14"></a>**[core:6.4:14]** The float leaf is **conservative for §7**. `≈` occurs in exactly two rule
statements in this document — `(D-Eq)` here and the container equations of
§6.13.4 — and neither appeals to reflexivity: `(D-Eq)` only forwards `≈`'s truth
value into a `bool`, and `≟` neither moves nor drops its operands (§4.1, §6.3),
so no ownership, drop, or progress obligation is stated in terms of `v ≈ v`. The
two `a == a` remarks in §5.4 and §5.8 are claims about **the law of exclusivity**, not
about the value produced, and the meta-level `=` of `(D-Use-Shared-Read)` and of
§7's preservation statement is identity on model values, which stays reflexive
whatever IEEE says. A leaf whose equality is irreflexive therefore invalidates no
§7 theorem; it changes which `bool` a compare produces and nothing else.

<a id="core:6.4:15"></a>**[core:6.4:15]** Equality also reaches values through the container **searches** §6.13.3 leaves as
compositions rather than writing out (`index_of`, `contains`): those evaluate `≟`
and so inherit this answer without naming `≈`. A buffer holding a `NaN` does not
report that it `contains` one, for the same reason the aggregate around a `NaN`
is not equal to itself. That is a corollary of the rule, not an exception to
it, and it is why prose `4.3:3g`'s pointer at `@total_cmp` is advice about
comparison rather than about the current search methods — the total order itself
is `(D-Total-Cmp)` below, and a container that needs reflexivity uses it.

<a id="core:6.4:16"></a>**[core:6.4:16]** **Bitwise `& | ^ ~` and shifts `<< >>`** operate on the `w`-bit two's-complement
representation and never trap (`bitop`/`shift`). Write `β_w(n)` for
the `w`-bit pattern of `n` and `val_{w,s}(β)` for its reinterpretation at
signedness `s`:

```
  ⊛ ∈ { &, |, ^ }        β = β_w(n1) ⊛_bits β_w(n2)
  ───────────────────────────────────────────────────── (D-Bit)
  (n1)_{int(w,s)} ⊛ (n2)_{int(w,s)} → ( val_{w,s}(β) )_{int(w,s)}

  (n1)_{int(w,s)}  ~  → ( val_{w,s}( ¬β_w(n1) ) )_{int(w,s)}       -- bitwise complement (BitNot)
```

<a id="core:6.4:17"></a>**[core:6.4:17]** Shifts mask the shift amount modulo the operand width `w` (`4.3a:10`); `>>` on a
signed type is arithmetic (sign-replicating), on an unsigned type logical
(`shift`):

```
  k = amt mod w  (EUCLIDEAN: 0 ≤ k < w)        β = β_w(n) shifted left by k, masked to w bits
  ───────────────────────────────────────────────────────────────── (D-Shl)
  (n)_{int(w,s)} << (amt)_T → ( val_{w,s}(β) )_{int(w,s)}

  k = amt mod w  (EUCLIDEAN: 0 ≤ k < w)        β = ( arithmetic-if-signed / logical-if-unsigned ) right shift of β_w(n) by k
  ───────────────────────────────────────────────────────────────── (D-Shr)
  (n)_{int(w,s)} >> (amt)_T → ( val_{w,s}(β) )_{int(w,s)}
```

<a id="core:6.4:18"></a>**[core:6.4:18]** `mod` above is fixed to the **Euclidean** remainder — the representative in
`[0, w)` — because the amount can be negative and `4.3a:10` does not reach
that case. `4.3a:9` gives the amount the shifted value's own type, so on a
signed type `amt < 0` is writable, while `4.3a:10` speaks only of an amount
"greater than or equal to the bit width". Under the Euclidean reading
`1 << (-1)` at `int(8,signed)` shifts by 7 and yields `-128`, and
`(-8) >> (-1)` shifts by 7 and yields `-1`; the compiler agrees at every
width (verified by hand). The truncating reading, which would make `k`
negative and the rules undefined there, is therefore not the one.

<a id="core:6.4:19"></a>**[core:6.4:19]** `not` on `bool` is `not true → false`, `not false → true` (`Not`).

<a id="core:6.4:20"></a>**[core:6.4:20]** **The float intrinsics `@f`** (§2, §5.8) reduce by their specification equations,
like every other intrinsic with no core body (§6.9's intrinsic note). Four of
the five groups are total; `@float_to_int` is the one float form that traps.

```
  n ∈ ℤ is the operand's value        f = rnd_w(n)
  ───────────────────────────────────────────────────────────────── (D-Int-To-Float)
  @int_to_float( (n)_{int(w',s')} )  →  (f)_{float(w)}            -- never traps (3.12:16)

  f is neither a NaN nor ±inf         t = f truncated toward zero        T' = int(w',s')
  min_{T'} ≤ t ≤ max_{T'}
  ───────────────────────────────────────────────────────────────── (D-Float-To-Int)
  @float_to_int( (f)_{float(w)} )  →  (t)_{T'}                    -- truncation toward zero (3.12:17)

  f is a NaN, or f = ±inf, or  t = f truncated toward zero and t ∉ [min_{T'}, max_{T'}]
  ───────────────────────────────────────────────────────────────── (D-Float-To-Int-Trap)
  @float_to_int( (f)_{float(w)} )  →  ↯overflow                   -- (3.12:18, 8.1:7)

  w' ≠ w        f' = rnd_{w'}(f)
  ───────────────────────────────────────────────────────────────── (D-Float-Cast)
  @float_cast( (f)_{float(w)} )  →  (f')_{float(w')}              -- never traps (3.12:19)

  k < 0 if f1 ≺_w f2        k = 0 if f1 = f2 (the same datum)        k > 0 if f2 ≺_w f1
  ───────────────────────────────────────────────────────────────── (D-Total-Cmp)
  @total_cmp( (f1)_{float(w)}, (f2)_{float(w)} )  →  (k)_{int(32,signed)}

  ⊙ ∈ { @sqrt, @floor, @ceil, @trunc, @round }        f' = ⊙_w(f)
  ───────────────────────────────────────────────────────────────── (D-Float-Round)
  ⊙( (f)_{float(w)} )  →  (f')_{float(w)}                         -- never traps (3.12:37)
```

<a id="core:6.4:21"></a>**[core:6.4:21]** **The integer conversion `@intCast`** reduces by the same shape, and the
same partition keeps progress intact: the value is carried across when it
denotes a value of the target type and traps when it does not (`4.13:28`).
The conversion is on the *value*, not on the bit pattern — reinterpretation is
`@bitCast`'s job (`4.13:118`, `4.13:119`), which is a different intrinsic.

```
  T' = int(w,s)        min_{T'} ≤ n ≤ max_{T'}
  ───────────────────────────────────────────────────────────────── (D-Int-Cast)
  @intCast( (n)_{int(w',s')} )  →  (n)_{T'}

  T' = int(w,s)        n < min_{T'}  or  n > max_{T'}
  ───────────────────────────────────────────────────────────────── (D-Int-Cast-Trap)
  @intCast( (n)_{int(w',s')} )  →  ↯cast-overflow          -- (4.13:28)
```

<a id="core:6.4:22"></a>**[core:6.4:22]** `↯cast-overflow` is §6.12's sixth category. It is kept apart from `↯overflow`
because the two are distinguishable at the process boundary: the compiler and
the oracle report `integer cast overflow` here and `integer overflow` for the
arithmetic traps (verified against both), so a model that merged them would
make a real difference invisible to the differential harness. `(D-Int-Cast)`
covers the identity case `int(w,s) → int(w,s)` without a side condition, since
`(Int-Cast)` imposes none.

<a id="core:6.4:23"></a>**[core:6.4:23]** `(D-Float-To-Int)` and `(D-Float-To-Int-Trap)` **partition** `𝔽_w`, which is
what keeps progress intact for the one trapping form. `3.12:18` states the
guard both ways — the conversion succeeds exactly when `MIN - 1 < f < MAX + 1`
for the result type's bounds, equivalently when `f` is not a NaN and its
truncation lies in `[min_{T'}, max_{T'}]` — and the two readings agree, with
both infinities failing under either. The trap is **not** a new category: it is
`↯overflow`, the same `overflow` §6.12 already lists, reported as `integer
overflow` (`8.1:7`). Float *arithmetic* still never reaches it (`3.12:23`).

<a id="core:6.4:24"></a>**[core:6.4:24]** `rnd_{w'}` in `(D-Float-Cast)` is exact when `w' > w` (widening is
value-preserving, `3.12:19`), rounds to nearest with ties to even when
`w' < w`, and yields `±inf` when the operand's magnitude is too large for
`𝔽_{w'}`; on a special it carries the class across, an infinity giving the same
infinity and a NaN giving a NaN. A converted NaN is a **propagated** NaN, not
one the conversion creates, so it keeps the operand's sign rather than taking
`σ_NaN` — the same split as the arithmetic clause above, and verified against
the compiler, which casts a negative `f64` NaN to a negative `f32` NaN
(`RueCore.FloatLaws.narrow_nan`, `RueCore.FloatLaws.cast_nan`).

<a id="core:6.4:25"></a>**[core:6.4:25]** `≺_w` is the IEEE 754 `totalOrder` predicate on `𝔽_w` (`3.12:32`):

```
  NaN(-)  ≺  -inf  ≺  the negative finite values (descending magnitude)  ≺  -0
          ≺  +0  ≺  the positive finite values (ascending magnitude)  ≺  +inf  ≺  NaN(+)
```

<a id="core:6.4:26"></a>**[core:6.4:26]** — a **total** order, under which `k = 0` holds exactly when the two operands
are the same datum. That is this model's reading of `3.12:32`'s "the same bit
pattern" (§2's representation decision, and §9 item 5 for the residual). It is
the total order `4.3:3g` points at, and it is total precisely where `≈` is not:
`@total_cmp(f, f) = 0` for every `f`, NaN included.

<a id="core:6.4:27"></a>**[core:6.4:27]** `⊙_w` is the total function `3.12:35` and `3.12:36` define: the IEEE 754 square
root for `@sqrt` (`NaN(σ_NaN)` on a negative operand, `-0.0` on `-0.0`, `+inf`
on `+inf`), and rounding toward `-inf`, toward `+inf`, toward zero, and to
nearest with ties *away* from zero for `@floor`, `@ceil`, `@trunc`, and
`@round` — each exact, since an integral value near `f` is always
representable. `3.12:37` fixes the special cases and makes all five trap-free.

<a id="core:6.4:28"></a>**[core:6.4:28]** **The oracle runs the float rules** (corrected 2026-09-21; this paragraph said
the opposite). Every §6 rule group names the `crates/rue-oracle` function that
realizes it, and the float groups are no exception: `(D-Float-Arith)`,
`(D-Float-Neg)` and `(D-Float-Ord)` are `eval_float_operation`, and
`(D-Int-To-Float)`, `(D-Float-To-Int)`, `(D-Float-Cast)`, `(D-Total-Cmp)` and
`(D-Float-Round)` are `eval_float_intrinsic`. The interpreter decodes each
operand's IEEE bit pattern at the instruction's width, performs the operation,
and re-encodes — so no float operation traps but `@float_to_int`, a division
by zero yields an infinity or a NaN, and comparison is the partial order
`3.12:27` fixes.

<a id="core:6.4:29"></a>**[core:6.4:29]** The earlier text claimed the interpreter reported floats as a *modeled gap*
instead, on the ground that it stores scalars as integer bit patterns and
would therefore model bit equality where `3.12:27` asks for IEEE equality.
That is no longer true of the code, and the specific worry is answered:
`nan == nan` is `false`, `nan != nan` is `true`, `-0.0 == 0.0` is `true`, every
ordering compare against a NaN is `false`, an `f32` prints the digits that
identify it as an `f32`, and `@float_to_int` of an infinity traps — each read
off the interpreter itself. `SemanticGapKind::FloatArithmetic` survives in the
enum with no site that raises it.

<a id="core:6.4:30"></a>**[core:6.4:30]** So the RUE-50 differential obligation on the float rules is **live**: the
Lean↔oracle pair of ADR-0097's differential testing compares the float corpus like any
other, and step 5 of the README's rubric is met for this construct. One thing
the harness cannot compare away is `σ_NaN` (§2): it is fixed per target, so a
case whose answer depends on it — only `@total_cmp` can see it — is a case the
two views agree on per target and not across them. The float corpus therefore
reads a NaN's sign nowhere, and that is **structural** rather than a property
of the seed: no hand-written case applies `@total_cmp` to a NaN, and the
generator cannot produce one, because it draws `@total_cmp`'s operands as float
*literals* and a literal is finite (`3.12:10`) and so never a NaN
(`RueCore.Gen`). A case that did read a sign would need the exporter to carry
the target's `σ_NaN`.

### 6.5 Aggregate introduction and projection

<a id="core:6.5:1"></a>**[core:6.5:1]** A struct, array, or enum literal is a redex once **all** its components are values
(the `E` contexts of §6.2 reduce them left-to-right, threading `H`). It steps to
the corresponding aggregate value, owning every component (`StructInit`/
`ArrayInit`):

```
  ────────────────────────────────────────────────── (D-Struct)
  S{ f1=v1, …, fk=vk } → { v1, …, vk }_S

  ────────────────────────────────────────────────── (D-Array)
  [ v1, …, vn ] → [ v1, …, vn ]                       -- (n ≥ 0; the empty array [] is the zero-sized [T;0])
```

<a id="core:6.5:2"></a>**[core:6.5:2]** Projection in value context is subsumed by the place-use rules of §6.3 (a
projection `p.f` / `p[e]` is a place). A statically trackable projection from a
declared-linear place uses `(D-Use-Declared-Linear)` there; an untrackable
projection with an applicable declared-linear prefix is rejected by the E0904 rule above,
and only an `OrdinaryDynamic` plan without such a prefix uses the ordinary
copy/partial-move rules. An **array index is
bounds-checked** at the moment the path is navigated, and an out-of-range or negative index traps
(`resolve_path`/`place_read`):

```
  0 ≤ i < n
  ───────────────────────────────── (D-Index)         -- [v0,…,v_{n-1}] @ [i] = vi (then §6.3 destructures, copies, or moves)
  reading [ v0, …, v_{n-1} ][ i ] yields vi

  i < 0   or   i ≥ n
  ───────────────────────────────── (D-Index-Trap)
  reading [ v0, …, v_{n-1} ][ i ] → ↯bounds
```

### 6.6 Enum introduction and the `match` elimination

<a id="core:6.6:1"></a>**[core:6.6:1]** Enum construction evaluates its payload left-to-right (§6.2) and builds the tagged
value; a discriminant-only variant is just its tag (`EnumVariant`):

```
  ────────────────────────────────────────────────── (D-Enum-Intro)
  E::Kj( v1, …, va ) → Kj⟨ v1, …, va ⟩                -- a = 0 ⇒ the bare tag Kj⟨⟩
```

<a id="core:6.6:2"></a>**[core:6.6:2]** `match` first reduces its scrutinee to an enum value `Kj⟨v1,…,va⟩` (a
value-context **use** of the scrutinee, §5.5: a move for a non-`Copy` enum — its
source cell became `⊘` by §6.3 — a copy otherwise). The tag `Kj` selects the one
covering arm (exhaustiveness, §5.5, guarantees exactly one), which **binds the
payload components to fresh cells** and reduces the arm body in a new scope owning
those cells; the other arms never come into being (`Terminator::Switch` +
`EnumPayloadGet`):

```
  arm j is  Kj(x1, …, xa) => ej        ℓ1..ℓa fresh        ρ' = ρ[ x1↦ℓ1, …, xa↦ℓa ]
  H' = H[ ℓ1↦v1, …, ℓa↦va ]           φ = ⟨ρ; s::σ⟩        φ' = ⟨ρ'; (s ++ [ℓ1,…,ℓa])::σ⟩
  ────────────────────────────────────────────────────────────────────────────────── (D-Match)
  ⟨ H ; φ ; K ; match Kj⟨v1,…,va⟩ { …, Kj(x1..xa) => ej, … } ⟩  →  ⟨ H' ; φ' ; K ; endscope([ℓ1,…,ℓa]) in ej ⟩
```

<a id="core:6.6:3"></a>**[core:6.6:3]** The payload cells are bound exactly as a `let` binds one (§6.7): appended to the
innermost drop scope *and* owed to the arm's `endscope` marker, so their drops
run **when the arm's body becomes a value** — the arm's end, `6.3:17`'s timing —
rather than at some later activation-record pop, and an unwinding `return`/`break` inside
the arm still finds them in σ after discarding the marker (RUE-1277; an earlier
draft pushed a whole scope here and never closed it on the value path). The
scrutinee value is **consumed** by the match: its payload now lives in the
`ℓi`, so it is not dropped again, and each `xi` is an ordinary `Owned` binding
governed by §6.11 at the arm's end (a `Linear` payload the arm neither moves nor
consumes is the leak the statics already rejected; an `Affine` one is dropped
once, newest-first with its sibling bindings by `(D-EndScope)`). This is the
operational content of "binding a variant's payload moves it out; a moved-out
payload runs its destructor exactly once when its binding leaves scope"
(`6.3:17`, `6.3:20`). The enum container itself — the tagged node whose
payload `(D-Match)` has just handed to the `ℓi` — therefore ends here without a
drop: no drop glue walks it and no destructor runs (an enum declares none, §3).
Call this ending a dead-remainder consumption: what ends is the dead
remainder, every member a `⊘`. It is narrower than the sense of "consume" used
elsewhere here, the discharge of a value's obligation (§4.2, core:7:8), which a
drop can also perform; a dead-remainder consumption is never a drop. Apart from
what a trap abandons (§6.12) and the pending operand temporaries RUE-2316
records, it is the one way an owned value ends other than by a drop (§6.11);
§6.3's declared-linear destructure ends the containers on its path the same
way. A statement that every owned value ends exactly once has to count both
endings (the mechanization records a dead-remainder consumption as a `consume`
event, RUE-2427). A `Copy` scrutinee was copied rather than moved and holds
nothing owned, so its match ends no dead remainder. `if` is the two-armed boolean special case:

```
  ─────────────────────────────────────── (D-If-T)          ─────────────────────────────────────── (D-If-F)
  if true { e1 } else { e2 } → e1                            if false { e1 } else { e2 } → e2
```

<a id="core:6.6:4"></a>**[core:6.6:4]** `if`'s arms are entered directly (they open drop scopes for their own `let`-bindings by
§6.7); the boolean scrutinee is `Copy`, so no drop attends the branch itself.

### 6.7 `let`, sequencing, and scope-exit drop

<a id="core:6.7:1"></a>**[core:6.7:1]** `let x = v ; e2` allocates a fresh cell for `x`, binds it, and reduces the body in
a scope in which **`x` has a drop obligation**. That obligation is recorded in **two places at
once**, and the redundancy is load-bearing (RUE-1277): the cell is appended to
the activation record's innermost open drop scope `s` — so the activation-record-level unwinding of
`return` (§6.9) and `break` (§6.10) can find and drop it — *and* the body is
wrapped in the administrative runtime form `endscope(ℓ̄) in e` (not a §2 surface
form), which is the normal-path close: it runs the drops of exactly the cells
`ℓ̄` when `e` has become a value, and removes them from the drop scope so no
later exit drops them again.

```
  ℓ fresh        φ = ⟨ρ; s::σ⟩
  ─────────────────────────────────────────────────────────────────── (D-Let)
  ⟨ H ; φ ; K ; let x = v ; e2 ⟩ → ⟨ H[ℓ↦v] ; ⟨ρ[x↦ℓ]; (s ++ [ℓ])::σ⟩ ; K ; endscope([ℓ]) in e2 ⟩

  φ = ⟨ρ; s::σ⟩        ℓ1,…,ℓq is a suffix of s (see below)
  ─────────────────────────────────────────────────────────────────── (D-EndScope)     -- ℓ̄ dropped-and-tombstoned newest-first (§6.1)
  ⟨ H ; φ ; K ; endscope([ℓ1,…,ℓq]) in v ⟩ → ⟨ drop-retire(H, ℓq) ; …; drop-retire(H, ℓ1) ; ⟨ρ; (s minus ℓ1..ℓq)::σ⟩ ; K ; v ⟩
```

<a id="core:6.7:2"></a>**[core:6.7:2]** where `drop(H, ℓ)` is the drop relation of §6.11 (a no-op on a `⊘` or `Copy`
cell). The suffix side condition is an invariant, not a check the machine
performs: cells are appended to the innermost drop scope in creation order, an
`endscope` closes the most recently created ones, and nothing between a
binding's creation and its `endscope` can leave a *younger* cell in the same
drop scope (a nested `let`'s or `match`'s marker closes before the enclosing one by
expression nesting; a nested `loop` pushes and — by `(D-Loop-Iter)`/
`(D-Break)` — fully pops its *own* drop scopes; a call runs in its own
activation record). Nested `let`s nest their `endscope`s, so cells are dropped in **reverse
declaration order** (RAII) — the innermost/newest binding first.

<a id="core:6.7:3"></a>**[core:6.7:3]** The environment `ρ[x↦ℓ]` is never restored when the binding dies, and no rule
needs it to be: elaboration **α-renames** binders so every binding in a
function body has a distinct name (the Barendregt convention — surface
shadowing, `3.8:12/13`, is resolved *by renaming* before the core, like every
other surface-to-core translation in §2's absent-by-design list). A dead
binder's name is therefore never looked up again — Γ-scoping (§5) already
rejects any occurrence outside the binder's `e2` — so the stale `ρ` entry is
unobservable. A bare sequence
`e1 ; e2` evaluates `e1` to a value and **discards** it; because §5.3 guarantees
`e1` carries no linear value, the discarded temporary is simply dropped (a no-op
for a `Copy` value) and control passes to `e2`:

```
  ─────────────────────────────────────────────────────────── (D-Seq)
  ⟨ H ; φ ; K ; v1 ; e2 ⟩ → ⟨ drop(H, v1) ; φ ; K ; e2 ⟩       -- drop the discarded temporary, then continue
```

<a id="core:6.7:4"></a>**[core:6.7:4]** (The oracle realizes both via the compiler's explicit `Drop` CFG instructions,
which its elaboration inserts at exactly these scope/temporary boundaries and the
interpreter executes with `run_drop`; `drop(H, v)` on an already-
owned temporary value is `drop` on a cell whose contents is `v` and never `⊘`.)

### 6.8 Assignment: overwrite-drop and reinitialisation

<a id="core:6.8:1"></a>**[core:6.8:1]** `assign p = v` stores `v` into the cell/sub-position `p` denotes. If that position
currently holds an `Owned` droppable value, it is **dropped first** (overwrite-
drop, §5.2, `3.8:55`); reinitialising a `⊘` (moved-out) position drops nothing.
The result is `⟨⟩` and the position becomes `Owned` (`place_write`):

```
  ρ(root(p)) = ℓ      H(ℓ)@π = c      H1 = ( drop(H, c-at-ℓ@π) if c ≠ ⊘ else H )      H2 = H1[ ℓ@π ↦ v ]
  ─────────────────────────────────────────────────────────────────────────────────────────────────── (D-Assign)
  ⟨ H ; φ ; K ; assign p = v ⟩ → ⟨ H2 ; φ ; K ; ⟨⟩ ⟩
```

<a id="core:6.8:2"></a>**[core:6.8:2]** (The compiler elaborates the overwrite-drop as an explicit `Drop` emitted before
the store, so the oracle's `place_write` needs only to overwrite — the drop
instruction ran first; consistent with `3.8` overwrite-drop.) By the (Assign)
premise (§5.2, `3.8:77`), whenever the dropped value `c ≠ ⊘` here has a type that
carries a linear value the program was rejected statically — so this rule only ever
drops non-linear (`Affine`/`Copy`) contents on overwrite, and a linear position it
reaches is necessarily `⊘` (nothing to drop). No linear value is implicitly dropped
at an assignment.

### 6.9 Calls, parameters, and return

<a id="core:6.9:1"></a>**[core:6.9:1]** A call `g(a1, …, am)` evaluates its arguments left-to-right (§6.2). A by-value
argument reduces to a value `vi` that is **moved or copied into** the parameter
cell (per §4.2 — the source place, if any, was already marked `⊘` by §6.3). A
by-reference argument `inout p` / `borrow p` is **not** reduced to a value:
instead the parameter cell *is* the argument place's cell — the callee and caller
share storage for the call's dynamic extent, so a write through an `inout`
parameter is visible to the caller on return (`6.1:18`), and a `borrow` parameter
is read-only. Let `g` be `fn g(m1 x1:T1, …, mm xm:Tm) -> Tr { e_body }`:

```
  for each i:  arg a_i  is  either  a value v_i (by-value: fresh cell ℓ_i, H'(ℓ_i)=v_i, parameter path ε)
                          or  a by-ref place p_i resolving to root cell ℓ_i = ρ(root(p_i)) and projection path π_i
  ρ_g = [ xi↦(ℓ_i, ε) for by-value params; xi↦(ℓ_i, π_i) for by-ref params ]
  φ_g = ⟨ ρ_g ; [ [by-value ℓ_i only] ] ⟩        -- by-ref params owe NO drop (§5.6)
  ────────────────────────────────────────────────────────────────────────────────────────────── (D-Call)
  ⟨ H ; φ ; K ; E[ g(a1,…,am) ] ⟩ → ⟨ H' ; φ_g ; ret(E, φ)·K ; e_body ⟩
```

<a id="core:6.9:2"></a>**[core:6.9:2]** The callee's entry scope holds a drop obligation **only** for the by-value parameter cells;
`inout`/`borrow` parameters are owned by the caller and are exempt (§5.6,
`3.8:62`). A by-ref binding carries both the root cell and the projection path
that was passed; reading or writing parameter `xi` therefore reaches exactly the
field/element argument, not the caller's whole root cell. By-value bindings are
the special case with projection path `ε`; earlier notation such as
`ρ(root(p)) = ℓ` refers to the first component of this binding and composes the
stored parameter path with the source projection `π`. When the body reduces to a
value `v`, the activation record is popped: its open drop scopes' drops run (freeing the by-value
params and any still-live locals), and `v` is handed back to the suspended caller
context:

```
  ────────────────────────────────────────────────────────────────────────── (D-Return-Value)
  ⟨ H ; φ_g ; ret(E, φ)·K ; v ⟩ → ⟨ run-all-scope-drops(H, φ_g) ; φ ; K ; E[v] ⟩

  K_g = loopβ(_,_,_)·…·loopβ(_,_,_)·ret(E, φ)·K        -- zero or more loop boundaries, discarded with the activation record
  ────────────────────────────────────────────────────────────────────────── (D-Return)
  ⟨ H ; φ_g ; K_g ; E'[return v] ⟩ → ⟨ run-all-scope-drops(H, φ_g) ; φ ; K ; E[v] ⟩

  K_main = loopβ(_,_,_)·…·loopβ(_,_,_)·halt
  ────────────────────────────────────────────────────────────────────────── (D-Return-Main)
  ⟨ H ; φ_main ; K_main ; E'[return v] ⟩ → ⟨ run-all-scope-drops(H, φ_main) ; φ_main ; halt ; v ⟩
```

<a id="core:6.9:3"></a>**[core:6.9:3]** `(D-Return-Value)` is the "a function evaluates to the value its body evaluates
to" rule of §4.3 — there is no implicit action, the body simply *is* an
expression that reduced to `v`. `(D-Return)` is the explicit form, and it fires
with `return v` **in any evaluation context `E'`** (RUE-1277 — the unwinding
analogue of (Panic-Lift), §6.2): `let y = (return 100); …` and
`1 + (if c { return 0 } else { 2 })` — the `3.4:5`/`3.4:6b` shapes — reduce by
discarding `E'`, every pending `endscope` marker inside it included, along with
any loop boundaries the activation record pushed onto `K`. The drops those markers would
have run are not lost: every bound cell is also registered in the activation record's drop
scopes (§6.7), and `run-all-scope-drops` walks exactly those drop scopes, so an
early return runs every live binding's drop, newest-first per scope
(`3.9:18` — verified against the compiler: an early return with two live
destructor-bearing locals runs both destructors, then the caller's). The activation record
is then discarded and `v` handed to the suspended caller context (the oracle's
`Terminator::Return`, with the compiler having placed the pre-return `Drop`s).
`(D-Return-Main)` is the same firing at the bottom of the stack, where there is
no suspended caller: the result configuration is the value configuration that
§6.12's (Result-Ok) consumes. (Without these context forms, a nested `return`
was a *stuck* configuration — D-Return required the activation record's whole expression to
be `return v`, which after one reduction under a `let` it never again was.) The oracle models `inout` by
**copy-in / copy-out** rather than true sharing — it copies the argument in, runs
the callee, then copies each `inout` parameter's final value back into the caller
place (the copy-in/copy-out note on `call`). Under the law of exclusivity (§5.4) an `inout`
place is unaliased for the call's duration, so copy-out is observably identical to
the shared-cell rule above; the paper machine takes the sharing form because it is
simpler to state and the two agree exactly on well-typed programs.

<a id="core:6.9:4"></a>**[core:6.9:4]** A call whose callee is an intrinsic with no core body (e.g. `@dbg` or
`@to_string`) reduces by the intrinsic's specification equation rather than by
`(D-Call)`; these are elaboration-level primitives, and the oracle dispatches them
directly (`@dbg` appends its argument's rendering
to the observable output). The core-form call rule above governs
every user function.

### 6.10 `loop` and `break`

<a id="core:6.10:1"></a>**[core:6.10:1]** `loop { e }` pushes a loop boundary and enters the body in a fresh scope; when the
body reduces to a value (necessarily `⟨⟩`, discarded), its scope drops run and the
loop **re-enters** its body — so a value's storage from one iteration is reclaimed
before the next, exactly as a `let` inside the loop body drops each turn (in the
oracle the loop is `Goto`/`Branch`/`Switch` back-edges, and the
compiler places a `Drop` on the back-edge that `run_drop` executes each turn).
`break` unwinds to the nearest loop boundary, running the drops of every scope it
discards, and the whole `loop` yields `⟨⟩` to its own evaluation context. Like
`(D-Call)`, `(D-Loop-Enter)` is stated with the context `E` around the `loop`
explicit and records it in the boundary, so `E` is neither entered by the body
nor lost by a `break`:

```
  ─────────────────────────────────────────────────────────────────── (D-Loop-Enter)
  ⟨ H ; φ ; K ; E[ loop { e } ] ⟩ → ⟨ H ; push-scope(φ) ; loopβ(E, e, φ)·K ; e ⟩

  ─────────────────────────────────────────────────────────────────── (D-Loop-Iter)
  ⟨ H ; φ' ; loopβ(E, e, φ)·K ; v ⟩ → ⟨ run-scope-drops(H, φ') ; push-scope(φ) ; loopβ(E, e, φ)·K ; e ⟩

  ─────────────────────────────────────────────────────────────────── (D-Break)      -- unwinds scopes down to the loop boundary
  ⟨ H ; φ' ; loopβ(E, e, φ)·K ; E'[break] ⟩ → ⟨ unwind-drops(H, φ', φ) ; φ ; K ; E[⟨⟩] ⟩
```

<a id="core:6.10:2"></a>**[core:6.10:2]** Like `(D-Return)`, `(D-Break)` fires with `break` **in any evaluation context
`E'`** (RUE-1277): `1 + (if c { break } else { 2 })` reduces by discarding
`E'` — pending `endscope` markers included — and running the discarded
bindings' drops from the drop scopes that §6.7 registered them in, via
`unwind-drops`, then hands `⟨⟩` to the context `E` the boundary recorded at
`(D-Loop-Enter)`: `f(loop { break })` and `let y = loop { break }; e2` resume
as `f(⟨⟩)` and `let y = ⟨⟩; e2`, as the compiler does (RUE-2398), just as a callee's
value resumes the `E` of `ret(E, φ)`. The innermost loop boundary is necessarily the top of `K`
(a `break` in a callee would be ill-formed, §5.7, and any inner loop the body
entered pushed — and by exiting, popped — its own boundary above this one).

<a id="core:6.10:3"></a>**[core:6.10:3]** `unwind-drops(H, φ', φ)` runs the scope-exit drops of every scope open in `φ'`
that is not already open in the enclosing `φ`. A `loop` containing no `break`
never fires `(D-Break)` and so runs forever — its static type is `never` (§5.7,
`Loop-Div`), consistent with its never yielding a value to its context. A loop
with one or more `break`s is (Loop-Break)'s `unit`-typed form (§5.7), and every
`break` fires the same `(D-Break)` regardless of which one it is. (There is no
value-carrying `break` anywhere: `break expr` is a compile-time error at the
surface, `4.8:22`.)

### 6.11 Drop

<a id="core:6.11:1"></a>**[core:6.11:1]** `drop(H, ℓ)` and `drop(H, c)` are the operational core of Rue's memory safety.
Dropping a cell holding `⊘` — a moved-out or uninitialised position — does
**nothing** (this single skip is what makes double-free impossible, §7). Otherwise
the value's user destructor, if any, runs **first**, then its droppable *contents*
drop in `3.9` order (`run_drop`):

```
  drop(H, ⊘)                       = H                                   -- moved-out / uninitialised: skip
  drop(H, n_T) = drop(H, f_T) = drop(H, b) = drop(H, ⟨⟩) = H             -- scalars are Copy: nothing to drop
  drop(H, { c1,…,ck }_S)           = drop*( H , [c1,…,ck] )              -- S declares NO destructor: fields in DECLARATION order
  drop(H, { c1,…,ck }_S)           = drop*( H1[ℓ↦†] , [c1',…,ck'] )      -- S declares a destructor: see the construction below
  drop(H, [ c1,…,cn ])             = drop*( H , [c1,…,cn] )              -- elements in ASCENDING index order
  drop(H, Kj⟨ c1,…,ca ⟩)           = drop*( H , [c1,…,ca] )              -- ONLY the ACTIVE variant Kj's payload (6.3:20)
```

<a id="core:6.11:2"></a>**[core:6.11:2]** where `drop*(H, [c1,…,cm])` folds `drop` over the list left-to-right.

<a id="core:6.11:3"></a>**[core:6.11:3]** The aggregate rules are stated over **cell contents** rather than over values,
and that is load-bearing. §6.1's value forms write an aggregate's members as
values `v_i`, but what a cell holds after a partial move is a tree with moved-out parts
in it: the `⊘` a (D-Use-Move) writes at `ℓ@π` sits at a field slot or an array
element, not only at the root of the cell. So the members range over §6.1's
cell contents `c`, whose aggregate forms hold contents rather than values,
and the first rule's skip is therefore reached at **every** depth:
`drop(H, [ v1, ⊘, v3 ])` drops `v1` and then `v3` and nothing else, which is
`3.8:73`'s "elements that were moved out … are not dropped; … untouched
elements are dropped, in ascending index order". Read over values alone the
rules would have no clause at all for what a constant-index element move
(`3.8:68`) leaves behind, and the `⊘`-skip that makes §7's double-free argument
work would apply only to a whole cell.

<a id="core:6.11:4"></a>**[core:6.11:4]** The destructor case is a **nested machine run** — the formal shape of "the
destructor runs as an ordinary call" (RUE-1279; earlier drafts typed `dtor_S`
as a store function `H → H` while *saying* it could step and trap, with no
definition connecting the two):

```
  S declares  drop fn S(self) { e_dtor }        ℓ fresh
  ⟨ H[ℓ ↦ {c1,…,ck}_S] ; ⟨ [self↦(ℓ,ε)] ; [[]] ⟩ ; halt ; e_dtor ⟩  →*  ⟨ H1 ; _ ; halt ; ⟨⟩ ⟩
  H1(ℓ) = { c1', …, ck' }_S             -- the residual fields; no ci or ci' can be ⊘ (see the vacuity note below)
```

<a id="core:6.11:5"></a>**[core:6.11:5]** The destructor body runs in its own activation record whose single drop scope is
**empty**: `self` is exempt from the drop obligation (§5.6 — otherwise
dropping `self` would re-run the destructor, an infinite regress), so the
nested run's activation-record pop drops only the destructor's own locals. Afterward the
cell contents `c1',…,ck'` as the nested run left them — not the original
`c1,…,ck` — drop in declaration order; the scratch cell `ℓ` is then tombstoned.

<a id="core:6.11:6"></a>**[core:6.11:6]** **The `⊘` case here is vacuous for well-formed programs** (RUE-1600), and the
rule is written this way only so it stays honest if that ever changes. No `ci`
and no `ci'` can be `⊘`: reaching this rule means `S` declares a destructor, and
`3.9:34` forbids moving a field out of *any* value whose type declares one, so
the operand reaches the rule moved-out-free. That includes `self` inside that type's
own destructor, while `3.9:33` forbids moving `self` as a whole, so a
destructor body has no way to consume a sub-place of the value being dropped
either. Both halves are verified against the compiler:
`eat(self.a)` inside `drop fn Outer` is E0456 ("cannot move field `a` out of a
value of type 'Outer', which has a destructor"), and `eat(self)` is E0442
("cannot move `self` out of the destructor for 'Outer'"); `@drop(self.a)`
takes the same E0456 path (§5.3). The residual-vs-original distinction
therefore has no observable consequence today — it is the general shape, kept
because the `⊘`-skip that makes it safe is §7's double-free argument and
should not have to be re-derived if `3.9:34` is ever relaxed. `drop` and `→` are
thus defined by **mutual recursion**, as the least pair of relations closed
under all the rules of §6; a `drop` whose nested run diverges makes the
enclosing configuration diverge, and one whose nested run traps `↯κ` makes the
enclosing configuration `↯κ` ((Panic-Lift) extends through the nesting). A
destructor is permitted to have no observable effect, but need not. For an **abstract
data type** `S` — `StrBuf`, an `ArrayBuf(T)` instance — the destructor is a
source-defined `drop fn` whose body contains unchecked code, so in the model
it steps by the type's specification equation for drop instead (§6.13.3: drop the live
buffer cells in ascending index order, skipping `⊘`, then tombstone the
allocation — never "no observable effect", which was the `@free`-as-no-op
vacuity RUE-390 closed). The **enum** case reads the runtime tag `Kj` to
recurse into the *active* variant's payload only: an inactive variant's payload
has no storage, and a discriminant-only active variant (`a = 0`) drops nothing
(`run_drop`'s enum arm). A payload already moved out by a `match` binding (§6.6) left the
enum place `⊘`, so it is skipped here and never dropped twice.

<a id="core:6.11:7"></a>**[core:6.11:7]** Because a destructor is a normal function, dropping can itself step the machine
(and can even trap — a destructor that overflows halts with `↯overflow`, exactly
as the oracle would, since `run_drop` calls back into `call`). Drops are therefore
sequenced, not atomic; `endscope`/`return`/`break`/overwrite all expand to `drop`
applications in the orders fixed above.

<a id="core:6.11:8"></a>**[core:6.11:8]** The surface intrinsic `@drop(p)` is the explicit version of the same relation.
For a non-`Copy` place resolving to `ℓ@π`, it runs `drop(H, H(ℓ)@π)` — whose
recursive walk skips every already-`⊘` sub-place — writes `⊘` back to `ℓ@π`,
and returns `⟨⟩`; for a `Copy` place it returns `⟨⟩` without changing the
store. Thus an explicit drop consumes a linear value exactly once, destroys a
partially moved place's owned residue in the same order as scope exit, and
suppresses the later scope-exit drop through the original place.

### 6.12 Traps and the top-level result

<a id="core:6.12:1"></a>**[core:6.12:1]** The six trap categories — `overflow` (integer arithmetic, integer `neg`,
`min_T / -1`, `min_T % -1` (`8.1:3`), and `@float_to_int` on a NaN or out of
range — `3.12:18`, `8.1:7`), `div-zero`, `rem-zero`, `bounds` (a negative or out-of-range array
index), `cast-overflow` (an `@intCast` whose value does not fit the target
type — `4.13:28`, §6.4's `(D-Int-Cast-Trap)`; reported as `integer cast
overflow`, which is why it is a category of its own rather than a producer of
`overflow`), and `user` (an explicit `@panic`) — each abandon the configuration to
`↯κ` and halt the program with the panic exit code of Appendix B (101),
regardless of surrounding context (§6.2, Panic-Lift). They are **total,
deterministic, and observable**: an alternate compiler must reproduce the same
trap on the same input (`3.1:6/13`, `8.1`–`8.3`). Floating point adds no
category and only one producer: `@float_to_int` joins the `overflow` list above
(`8.1:7`), while float arithmetic, negation, comparison, `@float_cast`,
`@total_cmp`, and the five rounding intrinsics never trap at all (`3.12:21`,
`3.12:23`, `3.12:24`, `3.12:19`, `3.12:32`, `3.12:37`) — §6.4.

<a id="core:6.12:2"></a>**[core:6.12:2]** The `user` category is `@panic`'s specification equation (RUE-526 — previously the
paper machine had no rule for it). `@panic` is an intrinsic (§6.9's
external-call note): it evaluates its message operand, appends
`panic: <message>` to the observable output, and abandons the configuration:

```
  ────────────────────────────────────────── (D-Panic)
  @panic(v_msg)  →  ↯user                    -- after emitting "panic: v_msg" to the observable output
```

<a id="core:6.12:3"></a>**[core:6.12:3]** Statically `@panic(…)` is a diverging `!`-typed call (§5.7); dynamically it
yields no value at all — `↯user` is lifted past every context by
(Panic-Lift). Verified against the compiler: a `@panic` prints its message and
exits 101, indistinguishable from the four machine traps at the process
boundary. (The RUE-512 typing question is settled at §5.7 in favour of `!`; this
dynamic equation is unchanged — `!`-typing only sharpens the static side,
letting `@panic` inhabit any value context via never-coercion.) The top-level
result is fixed by running `main` from the **initial configuration**, whose
three components are constructed from the elaborated program `P` (RUE-1279 —
previously named by the rules below but never built):

```
  H0     = one live allocation per distinct string literal occurring in P,
           minted before main and never tombstoned (§6.13.2), and nothing else
  e_main = the body of P's unique  fn main
  φ_main = ⟨ ∅ ; [[]] ⟩            -- main takes no parameters: an empty environment
                                   --   and one open, empty drop scope
```

```
  ⟨ H0 ; φ_main ; halt ; e_main ⟩ →* ⟨ H ; φ_main ; halt ; v ⟩
  ────────────────────────────────────────────────────────────── (Result-Ok)
  program result = ✓( n mod 256 )        where v = n_{int(32,signed)}, or ✓0 if v = ⟨⟩

  ⟨ H0 ; φ_main ; halt ; e_main ⟩ →* ↯κ
  ────────────────────────────────────────────────────────────── (Result-Panic)
  program result = ✓101
```

<a id="core:6.12:4"></a>**[core:6.12:4]** `main`'s returned `i32` is masked to a byte for the process exit code, and a
`unit`-returning `main` exits 0 (`Interp::run`); any trap exits 101
(`Interp::run`). These two rules, plus the observable `@dbg` output accumulated
during reduction and the exact runtime diagnostic emitted by a trap, are
precisely the `Outcome` (`exit_code`, `stdout`, `stderr`, `panic`) the differential
harness compares against the compiled binary (RUE-50). Both executions retain
stderr only up to the same fixed bound and reject overflow or a truncated native
prefix, so bounded observation cannot manufacture agreement.

<a id="core:6.12:5"></a>**[core:6.12:5]** The interpreter implementing this whole relation is the executable oracle
(`crates/rue-oracle`; README § "The executable oracle" / RUE-50). Every rule group
above names the function that realizes it, so a change to either must be mirrored
in the other or the differential tests will diverge — which is the mechanism that
keeps the paper semantics and the running semantics one artifact.

### 6.13 The block store: buffers, views, and container specification equations

<a id="core:6.13:1"></a>**[core:6.13:1]** This section is the ratified RUE-390 modeling decision (maintainer ruling,
2026-07-14): the machine models **memory blocks**, not a language-level
heap. §6.1's store already gives every binding a single-cell allocation; this
section adds the multi-cell **buffer allocations** that back `ArrayBuf(T)` and
`StrBuf`, the machine operations on them, the two value forms that name them,
and the specification equations of the abstract data types over those
operations. What it deliberately does **not** add: a malloc-style heap, a
global allocator, an allocation algorithm, arenas or pages, address
arithmetic, or a reclamation policy. Those are runtime/library concerns (the
allocator design is RUE-878); an allocation here is an identity plus cells
plus liveness, nothing more. The payoff is stated in §7: use-after-free
becomes a *stuck state* — the safety theorems become falsifiable, and
provable, for exactly the types real programs use (the vacuity RUE-390
reported).

#### 6.13.1 Machine operations on buffer allocations

<a id="core:6.13.1:1"></a>**[core:6.13.1:1]**

```
  mint(H, n)        = (A, H[A ↦ [⊘, …, ⊘]])      where A ∉ dom(H); n ≥ 0 cells, all ⊘
  H(A).i            = ci                           iff H(A) = [c0, …, c_{m-1}] and 0 ≤ i < m      -- cell read
  H[A.i ↦ c]                                       defined under the same conditions               -- cell write
  tombstone(H, A)      = H[A ↦ †]                    iff H(A) is live
  realloc(H, A, n') = (A', H2[A ↦ †])             where H(A) = [c0, …, c_{m-1}] is live,
                                                   (A', H1) = mint(H, n'),
                                                   H2 = H1[A'.i ↦ ci  for 0 ≤ i < min(m, n')]
```

<a id="core:6.13.1:2"></a>**[core:6.13.1:2]** Three commitments, each load-bearing:

- <a id="core:6.13.1:3"></a>**[core:6.13.1:3]** **Partiality is stuckness, not a trap.** An operation on a `†` allocation, or
  outside a live allocation's cells, has no rule — the configuration is
  **stuck**, deliberately distinct from the defined `↯` traps of §6.12. A trap
  is defined behavior an alternate compiler must reproduce; a stuck
  configuration is a state a well-typed program must never reach, which is
  precisely what gives §7's progress theorem content over buffers. The checked
  containers below establish every operation's precondition themselves (each
  equation bounds-checks against its own `len` before touching a cell, and
  traps `↯bounds` at *its* boundary), so their uses of these operations never
  stick — that unreachability is now theorem content, not vacuity.
- <a id="core:6.13.1:4"></a>**[core:6.13.1:4]** **Identities are never reused.** `mint` freshness is `A ∉ dom(H)`, and dead
  allocations remain in the domain as `†`, so no fresh identity ever collides
  with a tombstoned one. A dangling handle or view is permanently dead — it cannot
  come back to life aliasing an unrelated later allocation. (This is the
  abstract form of provenance; concrete address reuse is the runtime's
  business, invisible here.)
- <a id="core:6.13.1:5"></a>**[core:6.13.1:5]** **`realloc` moves identity.** Growth mints a *fresh* allocation, copies the
  preserved cells, and tombstones the old identity (the ruling's stated initial
  model). Every stale copy of the old handle, and every view into it, is dead
  the moment the container grows — the dangling-after-realloc class that §5.4's
  deferred-view-equality warning describes is stuck here, not silently
  readable.

#### 6.13.2 Buffer handles and views

<a id="core:6.13.2:1"></a>**[core:6.13.2:1]** Two §6.1 value forms name allocations:

- <a id="core:6.13.2:2"></a>**[core:6.13.2:2]** `buf⟨A⟩` — an **owned pointer**. It is opaque: no §2 expression form
  and no §6.3–§6.11 rule operates on it; it exists only as the abstracted
  pointer field inside an abstract data type's header struct (the `ptr mut T` of
  `std/arraybuf.rue`, the `ptr mut u8` of `std/strbuf.rue`'s header),
  and only the specification equations below touch the allocation it names. Every
  buffer-backed abstract data type declares a destructor, so its qualifier is `Affine` (§3,
  never `@copy`) and core code cannot duplicate a header — and with it a
  handle — by (Use-Copy); handle uniqueness inside the *trusted code* is obligation
  (O1) of §6.13.5.
- <a id="core:6.13.2:3"></a>**[core:6.13.2:3]** `view⟨A | o, k⟩` — a **second-class view**: cells `o … o+k-1` of allocation
  `A`. Views are the model's slices (`borrow [T]` / `inout [T]` / `str` —
  ADR-0043's second-class fat pointer, `ptr` + runtime `len`, abstracted to
  identity + offset + length). A view is created at a by-ref argument position
  by the mode-position compatibility relation `⊳` (§5.7's examples) and lives
  exactly as long as the call's loan (§5.4): it cannot be returned, stored, or
  otherwise escape, so its loan root — the container place it was created
  from — outlives it by construction. Reading through a view is `H(A).(o+i)`
  for `i < k`, with the range check performed by the view's own accessors (the
  `__rue_str_byte_at` equation of §6.13.4 traps `↯bounds` first); under the
  str ruling (RUE-386) a `Str(N)`/`StrBuf` borrow in `str` position *is* such
  a view, so that ruling and this model line up one-to-one.

<a id="core:6.13.2:4"></a>**[core:6.13.2:4]** A **static string literal** is an immortal live allocation: the initial store
`H0` (§6.12) contains one live allocation per distinct literal, minted before
`main` and never tombstoned. `"hello" : str` is `view⟨A_lit | 0, 5⟩`, and its
`Copy`, storable, cannot-dangle status (ADR-0043's static-backed exemption
from the second-class rule) is literal: no reduction exists that could kill
`A_lit`.

<a id="core:6.13.2:5"></a>**[core:6.13.2:5]** One scope cut, stated so it is not silent: the equations below mint views only
over **buffer** allocations. A view of a *fixed stack array* (`borrow a[i..j]`
with `a : [T; N]`) still rides §6.9's by-ref place mechanism (a `(ℓ, π)`
binding), because a binding allocation holds its array as one structured cell,
not as `N` cells. Unifying the two — either by giving array-holding bindings
cell-vector allocations or by adding a path component to views — is the
slice-statics work this machinery was sequenced to unblock, deliberately not
decided here.

#### 6.13.3 `ArrayBuf(T)`: representation, invariant, and specification equations

<a id="core:6.13.3:1"></a>**[core:6.13.3:1]** `ArrayBuf(T)` is an ordinary source-defined library type (`std/arraybuf.rue`,
per ADR-0043 — not a compiler builtin), but its method bodies contain
`checked {}` blocks over the raw intrinsics, which are **outside the core**
(§2). The model therefore gives each public method a **specification equation**:
the same device §6.9 uses for intrinsics with no core body, applied at the
container's public boundary. The real body must refine its equation —
obligation (O4) of §6.13.5. An `ArrayBuf(T)` instantiation's values are

```
  { h ; len ; cap }_ArrayBuf(T)        h ::= buf⟨A⟩ | null        len, cap : u64
```

<a id="core:6.13.3:2"></a>**[core:6.13.3:2]** (`null` abstracts the no-allocation empty state — `@int_to_ptr(zero)` over a
`u64` binding `zero = 0` in the source; `@int_to_ptr` takes exactly a `u64`, so
a bare `0` literal is not the spelling.) The **representation invariant** `Inv`
holds at every method boundary — entry and exit of every specification equation, and
at the destructor:

```
  Inv({ h ; len ; cap }):
    h = null      ⇒  len = cap = 0
    h = buf⟨A⟩    ⇒  H(A) is live with exactly cap cells;
                     cells 0 … len-1 are values of T (not ⊘);
                     cells len … cap-1 are ⊘
    qual(T) ≠ Linear            -- the RUE-388 instantiation gate (@require_droppable, E0499)
```

<a id="core:6.13.3:3"></a>**[core:6.13.3:3]** Mid-equation the invariant may be broken (a grow is mid-flight between `mint`
and the header update); it must be re-established on exit — obligation (O2).
The `⊘` in cells `len … cap-1` is the RUE-390 "⊘-skip extension": per-cell
initializedness now exists for dynamically allocated elements, and the
destructor's skip below has a `⊘` to write for a buffer element exactly as
§6.11's has for a stack cell.

<a id="core:6.13.3:4"></a>**[core:6.13.3:4]** The specification equations: `self` is an `inout` place for the mutators, so
header updates write the caller's cell per §6.9's sharing rule. Each equation
is the model of the corresponding `std/arraybuf.rue` body, together with the
`std/rawbuf.rue` layer it delegates its storage to — the one place that holds
the `checked {}` blocks over `@alloc`/`@realloc`/`@free`/`@ptr_read`/
`@ptr_write`/`@ptr_offset` and turns a cell count into the byte size
`cap * @intCast(@size_of(T))` at alignment `@intCast(@align_of(T))` the
byte-oriented allocation family takes (ADR-0059 Phase 3):

```
  new()                     →  { null ; 0 ; 0 }                                  -- no allocation until first push
  with_capacity(0)          →  { null ; 0 ; 0 }
  with_capacity(n), n > 0   →  { buf⟨A⟩ ; 0 ; n }         where (A, H') = mint(H, n)

  len(borrow self)          →  self.len        capacity → self.cap        is_empty → self.len == 0

  reserve(inout self, additional):
    required = len + additional
    required ≤ cap  →  ⟨⟩                                   -- enough spare: no effect
    required > cap:    cap' = grow(cap, required);          -- amortized doubling: double from max(cap, 4) until ≥ required
                       (A', H') = ( mint(H, cap')           if h = null
                                  | realloc(H, A, cap')     if h = buf⟨A⟩ );     -- the old identity dies (§6.13.1)
                       h ↦ buf⟨A'⟩;  cap ↦ cap'   →  ⟨⟩

  push(inout self, x):
    reserve(self, 1);  let buf⟨A⟩ = h;                      -- h ≠ null after reserve: cap ≥ 1
    H[A.len ↦ x];  len ↦ len + 1                           →  ⟨⟩

  pop(inout self):
    len = 0   →  None
    len > 0:     v = H(A).(len-1);  H[A.(len-1) ↦ ⊘];  len ↦ len - 1   →  Some(v)
                                                            -- the element MOVES out: exactly one owner (RUE-651)
  get(borrow self, i):          -- well-formed only for trivially-droppable T (E0711, RUE-651)
    i < len   →  Some(H(A).i)                               -- a COPY; the cell is untouched
    i ≥ len   →  None

  get_ref(borrow self, i):      -- checked source-defined read accessor (RUE-1017)
    i < len   →  view⟨A | i, 1⟩                             -- a §5.4-governed loaned place
    i ≥ len   →  ↯bounds                                      -- guard traps before yield

  set(inout self, i, x):
    i ≥ len   →  ⟨⟩                                         -- out of bounds: ignored (the source's contract)
    i < len:     drop(H, H(A).i);  H[A.i ↦ x]   →  ⟨⟩       -- old element dropped first (RUE-646): no leak

  clear(inout self):
    for i = 0 … len-1 ascending:  drop(H, H(A).i);  H[A.i ↦ ⊘]
    len ↦ 0                                       →  ⟨⟩     -- capacity kept

  free(inout self):
    clear's element drops;  tombstone(H, A) if h = buf⟨A⟩;
    h ↦ null;  len ↦ 0;  cap ↦ 0                  →  ⟨⟩     -- early release; the later destructor is then a no-op

  drop (the §6.11 abstract-data-type destructor):
    for i = 0 … len-1 ascending:  drop(H, H(A).i), skipping any ⊘
    tombstone(H, A) if h = buf⟨A⟩
```

<a id="core:6.13.3:5"></a>**[core:6.13.3:5]** In `pop`/`get`/`set`/`clear`, `A` names the handle's allocation implicitly:
the guard (`len > 0`, resp. `i < len`) plus `Inv`'s `h = null ⇒ len = 0`
forces `h = buf⟨A⟩` on every arm that touches a cell. The remaining methods
(`get_or`/`pop_or`, `first`/`last`, `index_of`/`contains`, `swap`/`reverse`,
`with_capacity`'s non-zero arm via `reserve`, the `from_str`/`extend_from`
bridges) are compositions of the equations above plus ordinary core
evaluation; they add no new machine operation. Notes, each carrying a
citation:

- <a id="core:6.13.3:6"></a>**[core:6.13.3:6]** **`pop` writes `⊘`** where the source merely decrements `len` past the slot:
  observably identical (the cell is beyond the new `len` either way, and `Inv`
  reclassifies it), but the `⊘` states *why* the destructor will not drop it —
  the returned value is now the element's sole owner. This is `3.9`'s
  exactly-once discipline, mechanized for heap elements.
- <a id="core:6.13.3:7"></a>**[core:6.13.3:7]** **`get` copies**, which is why it is gated to trivially-droppable `T` at the
  surface (E0711, RUE-651): a by-copy read of a drop-glue element would create
  a second owner of that element's own buffer — in the model, two values
  holding the same inner `buf⟨A⟩`, violating (O1) and double-freeing at drop.
  The equation makes the aliasing visible. The borrow-returning read that
  would lift the gate (`get_ref`, RUE-1017) must produce a §5.4-governed loan,
  not a value. Its trusted source body is `yield checked {
  @place(@ptr_offset(...)) };`; `@place` is not a general user intrinsic and
  the checked bridge is accepted only in this receiver-rooted accessor context.
- <a id="core:6.13.3:8"></a>**[core:6.13.3:8]** **Growth invalidates references** (§6.13.1's `realloc`): a view into the old
  buffer held by an enclosing call would now be stuck — but §5.4's exclusivity
  already rejects that shape (`v[0..2] == g(inout v)`): the `inout` loan
  needed to reach `push` conflicts with any live view of `v`. The model and
  the loan rules close the same hole from opposite sides.
- <a id="core:6.13.3:9"></a>**[core:6.13.3:9]** **The destructor's `⊘`-skip** covers mid-equation states and future move-out
  APIs (a `swap_remove`, a `take_at`) as well as `pop`'s tombstoned slot; under
  `Inv` at boundaries the skip fires only past `len`, so drop glue runs
  exactly once per live element, ascending (`3.9` order, RUE-646).
- <a id="core:6.13.3:10"></a>**[core:6.13.3:10]** **Capacity policy** (`grow`: double from `max(cap, 4)` until ≥ required)
  mirrors the source's current contract and is observable only through
  `capacity()`; a policy change is a library change that amends the equation,
  not a soundness matter. `StrBuf`'s floor is 16 (§6.13.4).
- <a id="core:6.13.3:11"></a>**[core:6.13.3:11]** **Resource exhaustion is outside the model.** `mint`/`realloc` are total
  here; the real bodies fail fast — a byte-size arithmetic overflow or a null
  allocation is `@panic("out of memory")` — per ADR-0043's explicit
  fallible-allocation non-decision. This is a stated (O4) refinement escape:
  the implementation may abort where the model allocates, and nothing else.

#### 6.13.4 `StrBuf`, `Str(N)`, and `str`

<a id="core:6.13.4:1"></a>**[core:6.13.4:1]** `StrBuf` is the `u8` refinement of the trio's growable rung plus the
byte-string convention (ADR-0043; the RUE-386 two-types ruling), and like
`ArrayBuf` it is **source-defined** (`std/strbuf.rue`) over the byte-oriented
unchecked intrinsics — `@byte_copy` for bulk moves, `@ptr_read`/`@ptr_write`
over a `ptr u8` for single bytes, and
`@ptr_to_int`/`@int_to_ptr`/`@ptr_offset` directly, plus the `@alloc` of the
copy-on-write arm below, with the growable `{buf, cap}` allocation itself
delegated to the same `std/rawbuf.rue` core `ArrayBuf` uses (ADR-0059) — so the
same specification-equation device applies at its public boundary. Its value is
`{ h ; len ; cap }_StrBuf` over `u8` cells, with one representation twist the
source pins in its header comment: **`cap = 0` is the non-owning state.**

```
  Inv({ h ; len ; cap }_StrBuf):
    cap > 0   ⇒  h = buf⟨A⟩, H(A) live with exactly cap cells, cells 0 … len-1 bytes, cells len … cap-1 ⊘
                 (the value OWNS A: it tombstones A at free/drop)
    cap = 0   ⇒  h = null and len = 0                          -- new()
              ∨  h names an immortal static-literal allocation with ≥ len live byte cells (§6.13.2)
                 (NON-owning: free/drop must not tombstone it — a literal-backed value)
```

<a id="core:6.13.4:2"></a>**[core:6.13.4:2]** The `cap = 0` literal-backed state is why a `StrBuf` built from a literal is
safe to store indefinitely: the allocation it does not own is one of `H0`'s
immortal literals, which no reduction can tombstone. Mutation of such a value
first performs **copy-on-write** (`grow`'s `cap = 0` arm): mint a fresh
allocation, copy the live cells, and only then write — the non-owned
allocation is never written through and never tombstoned. Equations, as `u8`
instances of §6.13.3 with these deltas:

- <a id="core:6.13.4:3"></a>**[core:6.13.4:3]** `grow(self, additional)` is `reserve` with the copy-on-write arm: `cap = 0`
  mints and copies (never `realloc`s an allocation it does not own); `cap > 0`
  is §6.13.3's `realloc` arm. The doubling floor is 16.
- <a id="core:6.13.4:4"></a>**[core:6.13.4:4]** `push`/`append_byte` appends one raw byte; a byte ≥ `0x80` may make the
  content invalid UTF-8, which the byte-string model permits (ADR-0035) —
  strictness lives at the decode boundary only.
- <a id="core:6.13.4:5"></a>**[core:6.13.4:5]** `push_str(self, other)` **consumes** `other` (a by-value `Self` — its
  header's move obligation discharges into the call, §4.2) and appends its
  live cells; `append_borrowed`/`append_str`/`append_bytes` are the
  non-consuming forms over a `borrow` loan. `concat` mints a third allocation
  and copies both operands' cells.
- <a id="core:6.13.4:6"></a>**[core:6.13.4:6]** `clone`/`copy` **mint** a fresh allocation and copy the live cells — always,
  even for an empty or literal-backed value — a deep copy with a new
  identity, never a second handle to the same allocation. Likewise every
  cross-container bridge (`from_str`, `from_bytes`, `to_bytes`,
  `from_byte_range`): the source's own contract line — "no bridge aliases or
  transfers either container's private allocation" — is obligation (O1)
  stated in the trusted code's voice.
- <a id="core:6.13.4:7"></a>**[core:6.13.4:7]** The trapping index form `s[i]` (`StrBuf` or a `str` view) checks `i < len`
  (resp. `i < k` for `view⟨A | o, k⟩`) and traps out of range exactly like
  array indexing (§6.5; ADR-0035's byte indexing); the machine cell read it
  then performs is in range by construction, so it never sticks. (The source
  spells the trap `@panic("index out of bounds")` pending a source-accessible
  bounds-trap primitive — its comment tracks that; observably it is the
  canonical bounds diagnostic. The Option-returning `byte_at` is the
  non-trapping companion.)
- <a id="core:6.13.4:8"></a>**[core:6.13.4:8]** `clear` drops nothing (`u8` is `Copy`) and resets `len` to 0, keeping the
  capacity. `free` tombstones only an owned allocation (`cap > 0`) and resets to
  `new()`'s state; the `drop fn` likewise tombstones only when `cap > 0` — the
  non-owning arm of `Inv` is what makes that conditional correct.
- <a id="core:6.13.4:9"></a>**[core:6.13.4:9]** Equality (§6.4's `≈`) on each canonical text rung compares **content** — the
  live cells in order (`equals_borrowed`) — never allocation identity: two
  distinct allocations with equal bytes are `≈`-equal (`4.3:2`).
- <a id="core:6.13.4:10"></a>**[core:6.13.4:10]** The **UTF-8 decoder methods** (`char_scalar`, `char_next`, and their `_lossy`
  variants, still runtime calls dispatched by the oracle) are deliberately
  **not pinned here**: their strict forms introduce a trap category (invalid
  UTF-8) that §6.12's taxonomy does not yet carry, so their equations belong to
  a string-decode amendment of their own. A cut, stated rather than silent.

<a id="core:6.13.4:11"></a>**[core:6.13.4:11]** `Str(N)` is `[u8; N]` plus the convention — a fixed array, already fully
inside §6.3–§6.11; a `Str(N)` borrow in `str` position becomes a view per
§6.13.2 (RUE-386).

#### 6.13.5 The trusted-code refinement obligation (RustBelt-style)

<a id="core:6.13.5:1"></a>**[core:6.13.5:1]** The §7 theorems quantify over core programs whose container-method calls step
by the equations above. The real implementations — the `checked {}` blocks of
`std/arraybuf.rue` and `std/strbuf.rue` over the raw and byte intrinsics —
are **unchecked code, outside the core by design** (§2): the core type system
does not verify them, and no amount of core soundness can. They carry instead
a stated proof obligation, discharged per method at the trusted-code boundary (by
review today; by mechanized verification when `03-metatheory.md` exists), in
exactly the position RustBelt gives `Vec`'s unsafe internals:

- <a id="core:6.13.5:2"></a>**[core:6.13.5:2]** **(O1) Unique handle.** No operation fabricates or duplicates a live buffer
  identity: at every method boundary, distinct live container values hold
  distinct allocations, and no other value holds any. This is the invariant
  that extends exclusivity (§7) to buffer roots: a buffer's cells are
  reachable only through its one owning header, so §5.4's root-granular loans
  on the header place cover the cells, and the root-separation lemma extends
  to allocations.
- <a id="core:6.13.5:3"></a>**[core:6.13.5:3]** **(O2) Representation invariant.** Every method entered on a representation
  satisfying `Inv` re-establishes `Inv` at exit — and at every call it makes
  back into user code (element drop glue must observe the container
  mid-teardown only through values it owns).
- <a id="core:6.13.5:4"></a>**[core:6.13.5:4]** **(O3) Footprint.** A method touches only its own allocation(s) and its
  arguments — never another allocation, live or dead.
- <a id="core:6.13.5:5"></a>**[core:6.13.5:5]** **(O4) Refinement.** The method's observable behavior — result value, header
  effect, traps, `@dbg` output, and the cells' contents — equals its specification
  equation's.

<a id="core:6.13.5:6"></a>**[core:6.13.5:6]** A violation inside a checked block is a **trusted-code bug**, not a refutation of
the core theorems; conversely, the theorems say nothing about a program that
adds new unchecked code without discharging the same four obligations. This
conditionality is the ruling's Rust/RustBelt-style separation, stated rather
than hidden: the abstract machine names every addressable allocation and
proves safety over them, while allocators and container internals remain
replaceable abstractions with proof obligations.

#### 6.13.6 Oracle correspondence and the differential obligation

<a id="core:6.13.6:1"></a>**[core:6.13.6:1]** Today the oracle dispatches only the residual true builtins — `@to_string`
(both signednesses), the trapping `str` byte index, and the UTF-8 decode
family (`string_builtin`, with `preflight_string_builtin` enforcing the
modeled signatures) — over immutable byte-content values, a copy-in/copy-out
realization that, as with `inout` (§6.9), is observably identical to the
shared-allocation form *given* exclusivity and (O1). The container methods
themselves are ordinary CFG bodies to the oracle, and every intrinsic they
rest on is a registered **model gap** (`Intrinsic::Allocate` / `Reallocate` /
`Free` / `PointerRead` / `PointerWrite` / `ByteRead` / `ByteWrite` /
`ByteCopy` in the oracle's gap registry) — so `ArrayBuf` and `StrBuf`
programs currently fall outside differential coverage entirely. The
differential-test obligation this section creates: interpret the container
methods *at their public boundary, by these equations* — the same dispatch
strategy `string_builtin` uses for the residual builtins — rather than by
their raw bodies; the gap registry names the exact dispatch points to
replace. Until that lands, the §6.13.3/§6.13.4 equations are validated
against the compiler by the spec/CLI suites only, and the
equations-vs-source correspondence rests on review — a gap recorded here so
it is not mistaken for coverage.

---

## 7. Soundness — what we get to state, and then prove

<a id="core:7:1"></a>**[core:7:1]** With §5 (statics) and §6 (dynamics) precise, Rue's guarantees become *theorems*
rather than hopes. Stated now; proved in `03-metatheory.md`.

<a id="core:7:2"></a>**[core:7:2]** They quantify over **elaborated** core programs — which, by §2's
reachability-pruning assumption (`10.5:4`), are the bodies reachable from
`main`. A surface body no call reaches has no core image and so lies outside
every theorem below; it lies outside the compiler's analysis for the same
reason, so the two artifacts are silent about exactly the same programs, and
neither claims anything about an uninhabited-parameter function such as
`fn absurd(n: Never) -> i32 { match n {} }` (RUE-1600).

- <a id="core:7:3"></a>**[core:7:3]** **Type safety (progress + preservation).** A well-typed core program does not
  get stuck: it either reduces, halts with a value, or halts with one of the
  defined panics. Types are preserved under reduction. The mechanization states
  this over its interpreter instead (ADR-0097): a well-typed program evaluates
  to a well-typed value, a defined panic, or exhausted fuel, never to a named
  stuck state. The two readings meet through the semantic equivalence
  `03-metatheory.md` proves for checked programs, in both directions, the
  small-to-big one modulo fuel (`RueCore.eval_big_to_small`,
  `RueCore.eval_small_to_big`; divergence agrees too, `RueCore.eval_diverges_iff`).
  It carries progress over to §6's reduction (`RueCore.step_progress`), and
  preservation only in a semantic form, SafeAt invariance (`RueCore.step_safeAt`).
  For `match`, progress rests
  on **exhaustiveness** (§5.5): a well-typed enum value carries one of the
  variants `K1..Kn`, and the arms cover exactly those, so some arm always
  matches — a `match` is never stuck on an uncovered tag.

- <a id="core:7:4"></a>**[core:7:4]** **No use-after-move.** In a well-typed program, no ordinary, declared-linear,
  or untrackable dynamic use redex is applied to a `MovedOut` place. *Because:*
  the static plan requires `fully-owned(Σ,p)` or `fully-owned(Σ,d)` for a
  consumed place, while `Borrowed` place reads require an owned base;
  preservation maintains the invariant that Σ faithfully tracks the store's
  initialization. The dynamic declared rule therefore cannot navigate through
  a moved-out part before its `split`.

- <a id="core:7:5"></a>**[core:7:5]** **No double-free.** Every stored value's destructor runs at most once. The
  argument below goes place by place, and §6.1's values carry no identity to
  follow a value across moves, so against §6 as written it is a place-wise
  claim; RUE-2412 owns that gap. The mechanization states it per value, over
  minted identities (`03-metatheory.md`, "No double-free"). *Because:*
  an ordinary move sets its consumed place to `MovedOut`, and the
  declared-linear rule transfers its selected leaf, applies each planned
  droppable residue drop exactly once in order, then sets `d ↦ MovedOut`/`⊘`;
  the Drop rule (§6) skips that consumed place and its moved-out descendants.
  Thus neither the selected leaf nor residue is dropped again through the old
  owner. For an **enum** this holds through two mechanisms at
  once: the Drop rule recurses into the *active* variant's payload only, so an
  inactive variant's (non-existent) payload is never freed; and a payload moved
  out by a `match` binding leaves the enum place `MovedOut`, so the arm's binding
  becomes the sole owner and the scope-exit drop of the scrutinee is skipped
  (`6.3:20`). Neither the tag switch nor the match can free a payload twice.
  For **buffer cells** the same shape holds one level down (§6.13.3): `pop`
  and the teardown loops write `⊘` as they move or drop cells, the
  destructor's walk skips `⊘`, and `tombstone` is defined only on a live
  allocation — a second `free`, or a destructor after `free`, meets the
  `h = null` reset or sticks, and never frees twice. §6.13.1's never-reused
  identities close the aliasing half: a dead identity cannot come back as
  somebody else's allocation.

- <a id="core:7:6"></a>**[core:7:6]** **No use-after-drop / no leak of drops.** Every `Owned`, droppable,
  non-moved place is dropped exactly once, at the end of its scope, and never read
  afterward. *Because:* §5.6 schedules the drop, §6 executes it at the scope's
  close — the binding's `endscope` on the normal path, or the σ-walk of a
  `return`/`break` unwind or activation-record pop on the early-exit paths (§6.7, §6.9,
  §6.10; each cell is dropped by exactly one of these, since `endscope`
  un-registers what it drops and an unwind discards the markers whose cells it
  drops) — and Σ shows no path live past that point. Scope exit now also *tombstones* the
  binding's allocation (§6.1, `drop-retire`), so a read past the drop is
  **stuck** rather than silently possible — this bullet, too, is now
  falsifiable rather than structural. For buffers: every minted allocation is
  tombstoned exactly once, by its unique owner's `free`, grow, or destructor
  (§6.13.3 under (O1)), so buffer storage neither leaks nor outlives its
  owner.

- <a id="core:7:7"></a>**[core:7:7]** **No use-after-free** *(new with RUE-390)*. In a well-typed program, under
  the §6.13.5 obligations, no reduction applies a §6.13.1 machine operation to
  a dead allocation: every `H(A)` an equation touches is live. *Because:*
  views are second-class — a view exists only inside a call whose loan covers
  the container place it was created from (§5.4), and while that loan is live
  the owner can be neither moved (Use-Move's loan premise) nor reached by a
  `free`/grow/destructor (exclusivity) — so no reduction that tombstones an
  allocation can fire under a live view; and handles are unique (O1), so no
  *other* place can reach the allocation to kill it. Previously this theorem
  was unstatable: `@free` was modeled as a no-op and buffer cells were not in
  `H` at all (the RUE-390 vacuity). Now a use-after-free is a **stuck
  configuration**, which progress forbids — the claim is falsifiable, and the
  oracle obligation of §6.13.6 is what will falsify it mechanically if the
  trusted code or the equations are wrong.

- <a id="core:7:8"></a>**[core:7:8]** **Linear values are consumed exactly once.** No value whose type carries a
  linear value reaches end of scope `Owned` (§5.6 rejects it) or is discarded
  (§5.3 rejects it) or is consumed on only some paths (§5.5 join rejects it) or is
  **overwritten by an assignment while still live** (§5.2's (Assign) premise
  rejects it, `3.8:77` — the RUE-387 hole: without this premise the overwrite-drop
  of §6.8 would consume the old linear value implicitly). A declared-linear
  projection additionally requires `fully-owned(Σ,d)`, rejects every linear
  residue before execution, transfers exactly its selected leaf, drops only the
  legally droppable residue once in the elaborated order, and then marks `d`
  `MovedOut`/`⊘`; its selected leaf is consequently the sole new owner. No
  value is used twice (`Use-Move` consumes an ordinary moved value).
  Hence exactly once. This
  now covers **enums**: `qual(E)` is the payload join (§3), so a `Linear`-payload
  enum is itself `Linear` and `carries_linear(E)` holds (§5.3); letting it reach
  end of scope unconsumed is rejected exactly as for a linear struct (`6.3:19`),
  and consuming it by a `match` that binds and consumes the linear payload
  discharges the obligation (§5.5). Symmetrically, an `Affine`-payload enum is
  dropped exactly once at scope exit via its active payload (§5.6), unless a
  `match` already moved that payload out.

- <a id="core:7:9"></a>**[core:7:9]** **Exclusivity / no aliased mutation.** At any point in a well-typed reduction,
  no location is reachable through both a live exclusive loan and any other live
  access. *Because:* §5.4's `Λ` consistency admits either one exclusive or many
  shared loans of a root, never both, and loans are second-class (do not escape
  the call). This is the data-race-freedom precondition and the MVS invariant.
  Buffer cells inherit the guarantee through (O1): they are reachable only
  through their unique owning header, so a loan of that root is a loan of the
  cells — no new rule is needed, which is precisely why the RUE-390 ruling
  wanted allocations abstract.

<a id="core:7:10"></a>**[core:7:10]** **Floats add no obligation to any of the seven** (RUE-2158). `qual(float(w))`
is `Copy` (§3), so a float value is never moved, never leaves a `⊘` behind, has
no drop glue, is never registered in a drop scope, and never names an
allocation: the no-use-after-move, no-double-free, no-use-after-drop,
no-use-after-free, consumed-exactly-once, and exclusivity bullets quantify over
float values vacuously, and no lemma about loans, views, or handles acquires a
new case. Preservation is immediate: every §6.4 float rule replaces a
`float(w)` redex with a `float(w)` value, `(D-Float-To-Int)` with the
`int(w',s')` its typing rule gives, `(D-Total-Cmp)` with an `int(32,signed)`,
and the compares with a `bool`. Progress is the only theorem that is owed
anything at all, and what it is owed is exactly the lemma below — that a float
redex can always take its step. Equality is handled separately by §6.4's `≈`
paragraph, which shows that the reflexivity the float leaf costs is appealed to
by no theorem here.

<a id="core:7:11"></a>**[core:7:11]** The eventual metatheory proof also owes these explicit lemmas:

- <a id="core:7:12"></a>**[core:7:12]** **Loan/drop non-interference.** No live loan root may be in a drop scope that
  is being dropped or in an overwrite target whose old contents are being
  dropped. This is what prevents drop glue from invalidating storage reachable
  through a live by-ref parameter.
- <a id="core:7:13"></a>**[core:7:13]** **Loan-extent nesting.** If a callee forwards a by-ref parameter as another
  loan, the inner loan's extent is dominated by the outer loan's call extent.
  This makes root-granular checking compose transitively across calls.
- <a id="core:7:14"></a>**[core:7:14]** **Root separation.** Distinct roots occupy disjoint storage in the tree store.
  Exclusivity is stated per root, so the proof must justify that different roots
  cannot alias the same mutable location.
- <a id="core:7:15"></a>**[core:7:15]** **View-intact.** For the lifetime of a loaned root, there is no `⊘` beneath the
  loaned place. This follows from `fully-owned` at loan creation plus the
  no-move-while-loaned premise, and it is the invariant the §6.13.2 view rules
  rely on when runtime indices prevent per-element ownership tracking.
- <a id="core:7:16"></a>**[core:7:16]** **Totality of the float operations.** For each `w ∈ {32, 64}`: `⊕_w` is a
  total function `𝔽_w × 𝔽_w → 𝔽_w`, `rnd_w` is total into `𝔽_w`, `≺_w` is a
  total order on `𝔽_w`, each `⊙_w` of §6.4 is total on `𝔽_w`, and the premises
  of `(D-Float-To-Int)` and `(D-Float-To-Int-Trap)` partition `𝔽_w`. This is
  what makes every float redex able to step — the one progress obligation
  floats create (`3.12:21`, `3.12:23`, `3.12:32`, `3.12:37`, and `3.12:18` for
  the partition). It is a statement about IEEE 754, discharged against the
  standard rather than against Rue.
- <a id="core:7:17"></a>**[core:7:17]** **Handle-uniqueness preservation.** Reduction preserves (O1): every live
  buffer allocation is named by exactly one live handle (plus, transiently,
  the views its loans justify). The §6.13 equations must be audited to
  preserve it (`clone` mints, `realloc` tombstones, `free` nulls the header) —
  and this lemma is the formal hook the RUE-388 lift (linear elements via
  container/element multiplicity propagation) will be designed against, per
  the ruling.

<a id="core:7:18"></a>**[core:7:18]** These seven are the memory-safety-without-GC claim, decomposed. Note which of
them was *unprovable* against the prose spec until now: all of them, because
each rests on "use", "moved", "consumed", "dropped" being defined — which
§3–§6 finally do. And note which were **vacuous for the flagship collection
types** until the block store: the double-free, use-after-drop, and
use-after-free bullets (RUE-390) — now stated over buffer cells, with their
conditionality on the trusted-code obligations made explicit in §6.13.5 rather
than hidden.

---

## 8. Traceability: prose paragraphs this core subsumes

For the spec-traceability discipline (`crates/rue-spec`), the correspondence so
far. As breadth is filled in, each new rule adds its citation. The §6 rows below
also correspond, function-for-function, to `crates/rue-oracle` — the executable
witness of the dynamic semantics (RUE-50), cited inline in each §6 rule group;
the float rows are the one exception, whose oracle correspondence §6.4 records
as owed rather than discharged.

| Formal notion | Prose paragraphs it formalizes / replaces |
|---|---|
| §2 elaboration inventory — *recorded as deferred, not subsumed* | 4.8:23–29 (`for`), 4.8:8/9/10/13, 4.8:27 (`continue`) |
| §2 reachability-pruning assumption (+ §7's quantification) | 10.5:4, 6.3:12 |
| §5.8 (Panic)/(Dbg) intrinsic statics | 3.4:2, 8.1–8.3 (`@panic`); 3.12:39 (`@dbg`'s float operand) |
| §3 multiplicity lattice (with the destructor/linear-field well-formedness condition on declarations, and the by-value well-foundedness that makes `qual` a recursive definition) | 3.0:5, 3.8:1–3, 3.8:14/16/18/20, 3.8:30/32/37, 3.8:57/58, 3.8:74, 3.9:31, 3.9:44, 6.3:19 |
| §4.2 definition of *use* (+ §5.1 premises) | 3.8:5, 3.8:7, 3.8:9, 3.8:11, 3.8:22, 3.8:26, 3.8:33, 3.8:53, 3.8:68, 3.9:34 |
| §5.1 declared-linear projection destructure (smallest place, residue gate, and ownership transition) | 3.8:33, 3.8:60, 3.8:74, 3.9:34 |
| §4.1/§5.4 equality borrows its operands | 4.3:3f |
| §5.5 match / enum elim + intro | 6.3:17, 3.8:33 (destructure), 4.7 (match) |
| §5.8 leaf/operator/aggregate/call statics | 4.1:2/5/7, 4.2:1/6/14, 4.3:1/2/5/6, 4.3a:3/4, 4.4:2, 3.6:5/6/15/16, 3.5:1/2, 4.10:3/4/5/7, 6.1:36 |
| §5.8 (Int-Cast) + §6.4 `(D-Int-Cast)`/`(D-Int-Cast-Trap)` | 4.13:24–4.13:28 |
| §5.8 (Accessor-Call) + accessor body WF (ADR-0062) | 6.6:2–6.6:17 |
| §5.6 enum drop (active payload) | 6.3:20 |
| §4.3 expression/return value | 4.5:3 (→ value, not just type), 6.1:4/5, 4.9:1/7 |
| §5.2 assignment / reinit | 3.8:55/56, 3.8:72, 3.8:77 |
| §5.3 discard leak check / explicit `@drop` (including its reading of §4.2's use plan) | 3.8:64/65, 3.8:33, 3.9:37–39 |
| §5.4 borrows / exclusivity | 6.1:14–35, 6.1:20, 6.1:30 |
| §5.5 branch join | 3.8:50/51, 3.8:73 |
| §5.6 scope exit: residual leak check + drop | 3.8:32/50/62/66/71/74, 3.9:1/2/4/13/15/18/28 |
| §5.7 divergence + never-coercion; (Loop-Div)/(Loop-Break) loop typing, the loop-head state over reachable back edges, and the break-edge join | 3.4:1/2/3/4/6/6a/8, 3.4:9, 4.8:21, 3.8:50/51/79/80 |
| §6.2 evaluation order (contexts, left-to-right) | 4.0:3–9 |
| §6.3 dynamic use: declared-linear destructure, copy vs. ordinary move; equality borrows | 3.8:5/7/22/33/60/68/74, 3.9:1/2/13/15/28/34, 4.3:3f |
| §6.4 operator dynamics: arith/div/mod, compare, bitwise/shift; the `≈` partial-equivalence note (its float leaf below) | 4.2:1, 4.3:1/2, 4.3:3b, 4.3:3g, 4.3a:10, 3.1:6/13 |
| §2 `float(w)` + the IEEE-datum representation decision; §3 `qual(float(w)) = Copy`; §6.1 float values | 3.12:1, 3.12:2, 3.12:44, 3.12:45 |
| §5.8 float literal typing (`comptime_float` resolved by elaboration, as for integers) | 3.12:3, 3.12:7–11, 4.1:13/14 |
| §5.8 float operator statics: same-width `+ - * /`, float `neg`, ordering; `%`, bitwise/shift, and `not` rejected by absence | 3.12:13, 3.12:14, 3.12:25, 4.2:14, 4.3:5 |
| §6.4 float dynamics: trap-free arithmetic, division by zero, overflow to infinity, sign-flip `neg`, the IEEE compares, and `≈` at a float leaf | 3.12:21–24, 3.12:27–29 |
| §5.8/§6.4 float intrinsics: the three conversions (with `@float_to_int`'s `↯overflow` trap), `@total_cmp`'s `totalOrder`, and the rounding five | 3.12:15–19, 3.12:31/32, 3.12:34–37, 4.13:139–143, 8.1:7 |
| §6.5 aggregate intro + projection (declared-linear selection and bounds) | 3.5:2, 3.6:16, 3.8:33/60/68, 3.9:34, 4.11:14, 4.12:9, 8.2 |
| §6.6 enum intro + match dynamics | 6.3:17, 4.7:16 |
| §6.7/§6.8 let/seq/scope-drop (σ registration + `endscope`), assignment overwrite-drop; α-renamed shadowing | 4.5:3, 3.8:12/13, 3.8:55/64, 3.9 |
| §6.9 call / return / inout copy-out; nested-`return` unwind with scope drops | 6.1:4/5/18, 4.9:1/7, 3.4:5/6b, 3.9:18 |
| §6.10 loop / break dynamics | 4.8:18/21/22, 3.4:2 |
| §6.11 drop relation (active enum payload; skip moved; explicit `@drop`; residue order) | 3.9:1/2/4/13/15/18/28/37–39, 6.3:20 |
| §6.12 overflow/bounds/div-zero/cast-overflow/`@panic` traps + exit code | 3.1:6/13, 4.13:5c, 4.13:28, 8.1, 8.2, 8.3, Appendix B |
| §6.13 block store: handles, views, container equations | 3.7, 3.9 (drop order), 4.3:2 (string content equality); design citations: the RUE-390 ruling, ADR-0035/0041/0043, the RUE-386 str ruling, the RUE-388 linear-element gate |
| §7 soundness | the informal safety intent throughout ch. 3 and 8 |

---

## 9. Immediate open decisions for a maintainer

Collected from the **[open]** tags, for the design conversation before this is
locked:

1. **Comptime as elaboration (README).** Confirm the runtime core is formalized
   first and comptime/monomorphization is a separate later layer. (Recommended.)
2. **Raw pointers / `unchecked` out of the core initially (§2).** Model chapter 9
   as a marked extension that explicitly steps outside the §7 guarantees, rather
   than threading it through every rule. (Recommended.) The RUE-390 ruling
   keeps this: §6.13 models buffers as memory blocks reached only
   through container specification equations — raw pointers themselves stay outside
   the core, and the containers' unchecked internals carry the §6.13.5
   obligations instead.
3. **Loans strictly second-class (§5.4).** Confirm loans never escape a call in
   the core; first-class references remain a deferred design question.
4. **Array index paths (§5).** Ownership tracks only *constant* index paths
   (matching `3.8:68/70`); dynamic-index moves are forbidden. Confirm this stays
   as the core rule (it is what keeps the ownership analysis decidable without
   dependent types).
5. **Two float-side prose silences the RUE-2158 amendment could not close
   itself (§2, §6.4).** Giving `f32`/`f64` their own place in the core forced
   questions the prose does not answer. The core takes the conservative reading
   rather than inventing one, and they are marked here rather than left implicit
   (the `Copy` classification, the other silence that amendment found, is now
   stated by `3.12:2a` and closed):
   - **NaN payloads.** `3.12:32` defines `@total_cmp`'s zero case as the
     operands having "the same bit pattern", and ADR-0065 §8 orders NaNs "by
     sign and payload bit pattern" — but no paragraph says which payload an
     operation *produces* (`3.12:44` pins only the sign), and nothing in the
     language constructs or inspects one: `@bitCast` reinterprets an integer at
     another integer type only (`4.13:118`, `4.13:119`), and ADR-0065 §8 and
     its Future Work record the absence of a float↔integer reinterpretation as
     deliberate. §2 therefore models a NaN as sign-only, so `(D-Total-Cmp)`
     yields `0` for two same-sign NaNs where a literal bit-pattern reading
     might not. Confirm that reading — or, if a payload is meant to be
     observable, `𝔽_w` needs a payload component and `3.12:44` needs a
     companion paragraph fixing which payload an operation yields.
   - **Which NaN an operation propagates.** `3.12:44` fixes the sign of a NaN a
     float operation *creates*, and no paragraph says what happens to a NaN that
     is only passed through. IEEE 754 leaves it to the implementation; every
     target Rue has propagates the operand's NaN unchanged — sign and all, and
     the *first* operand's when both are NaNs — which is observable through
     `@total_cmp` and nowhere else. §6.4 therefore states the clause as "the
     result is a NaN" and records the propagation as target-defined, and the
     mechanization assumes no more than that
     (`RueCore.FloatLaws.arith_nan`/`narrow_nan`). Confirm the propagation as
     normative, or `3.12:44` needs a companion sentence for it too.

