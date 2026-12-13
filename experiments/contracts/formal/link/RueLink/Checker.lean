import RueLink.Core

/-! A caller sees only signatures. Each argument must fit the corresponding
parameter on every feasible path. The runtime dispatch can be any implementation
that meets those signatures. -/
namespace RueLink
open RueGold (Expr Cmp Interval Fits Holds maxWord validRange test transfer transfer_sound
  hull arm narrow narrow_sound)

/-- Narrow only the conditions the scalar checker understands. -/
private def atom : Term → Option Expr
  | .lit n => some (.lit n)
  | .var i => some (.var i)
  | _ => none

private def refine (slots : List Interval) (c : Cmp) (a b : Term) (taken : Bool) :
    Option (List Interval) :=
  match atom a, atom b with
  | some x, some y => narrow slots c x y taken
  | _, _ => some slots

private theorem atom_eval {d : Dispatch} {env : List Nat} {t : Term} {e : Expr} {n : Nat}
    (shape : atom t = some e) (ok : eval d env t = some n) :
    RueGold.eval env e = .ok n := by
  cases t <;> simp [atom] at shape <;> subst e
  · simp only [eval, word?, Option.ite_some_none_eq_some] at ok
    obtain ⟨h, rfl⟩ := ok
    exact if_pos h
  · simp only [eval, Bind.bind, Option.bind_eq_some_iff, word?,
      Option.ite_some_none_eq_some] at ok
    obtain ⟨v, hv, _, rfl⟩ := ok
    simp [RueGold.eval, hv]

private theorem refine_sound {slots : List Interval} {d : Dispatch} {env : List Nat}
    {c : Cmp} {a b : Term} {x y : Nat} (fits : Fits slots env)
    (ha : eval d env a = some x) (hb : eval d env b = some y) :
    ∃ next, refine slots c a b (test c x y) = some next ∧ Fits next env := by
  unfold refine
  split
  · rename_i lhs rhs left right
    exact narrow_sound fits (atom_eval left ha) (atom_eval right hb)
  · exact ⟨slots, rfl, fits⟩

private theorem hull_sound {a b : Interval} {n : Nat}
    (h : Holds a n ∨ Holds b n) : Holds (hull a b) n := by
  unfold Holds at *
  unfold hull
  split
  · omega
  split
  · omega
  simp only
  omega

private theorem fits_lookup {slots : List Interval} {env : List Nat} {i : Nat} {r : Interval}
    (h : Fits slots env) (hr : slots[i]? = some r) :
    ∃ n, env[i]? = some n ∧ Holds r n := by
  induction slots generalizing env i with
  | nil => simp at hr
  | cons hd tl ih =>
    cases env with
    | nil => simp [Fits] at h
    | cons x xs =>
      simp only [Fits] at h
      cases i with
      | zero =>
        simp only [List.getElem?_cons_zero, Option.some.injEq] at hr
        subst r
        exact ⟨x, rfl, h.1⟩
      | succ j => simpa only [List.getElem?_cons_succ] using ih (i := j) (env := xs) h.2 (by simpa using hr)

private def within (actual required : Interval) : Bool :=
  decide (required.lo ≤ actual.lo ∧ actual.hi ≤ required.hi)

private theorem within_sound {actual required : Interval} {n : Nat}
    (ok : within actual required = true) (inside : Holds actual n) : Holds required n := by
  obtain ⟨lo, hi⟩ := of_decide_eq_true ok
  exact ⟨Nat.le_trans lo inside.1, Nat.le_trans inside.2.1 hi, inside.2.2⟩

/- Only an impossible branch may skip its body. A call sees only its
    callee's input intervals and declared result interval. -/
mutual
def infer (ctx : Contracts) (slots : List Interval) : Term → Option Interval
  | .lit n => if n ≤ maxWord then some ⟨n, n⟩ else none
  | .var slot => slots[slot]?
  | .bin op a b => do transfer op (← infer ctx slots a) (← infer ctx slots b)
  | .letE a b => do infer ctx ((← infer ctx slots a) :: slots) b
  | .branch c a b yes no => do
    let _ ← infer ctx slots a
    let _ ← infer ctx slots b
    let u ← arm (refine slots c a b true) (fun path => infer ctx path yes)
    let v ← arm (refine slots c a b false) (fun path => infer ctx path no)
    some (hull u v)
  | .call id args => do
    let sig ← ctx id
    if checkArgs ctx slots args sig.inputs then some sig.post else none

/-- Walk the two lists together, consuming one parameter per argument.
    Fail if either list ends before the other. -/
def checkArgs (ctx : Contracts) (slots : List Interval) : Args → List Interval → Bool
  | .nil, [] => true
  | .cons a rest, param :: params =>
    match infer ctx slots a with
    | none => false
    | some r => within r param && checkArgs ctx slots rest params
  | _, _ => false
end

mutual
theorem infer_sound {ctx : Contracts} {d : Dispatch} {slots : List Interval}
    {env : List Nat} {e : Term} {r : Interval}
    (covered : Covers ctx d) (fits : Fits slots env) (ok : infer ctx slots e = some r) :
    ∃ n, eval d env e = some n ∧ Holds r n := by
  cases e with
  | lit n =>
    simp only [infer, Option.ite_some_none_eq_some] at ok
    obtain ⟨hn, rfl⟩ := ok
    exact ⟨n, if_pos hn, Nat.le_refl _, Nat.le_refl _, hn⟩
  | var slot =>
    obtain ⟨n, hn, inside⟩ := fits_lookup (i := slot) fits (by simpa [infer] using ok)
    exact ⟨n, by simp [eval, hn, word?, inside.2.2], inside⟩
  | bin op a b =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨u, hu, v, hv, ht⟩ := ok
    obtain ⟨x, hx, px⟩ := infer_sound covered fits hu
    obtain ⟨y, hy, py⟩ := infer_sound covered fits hv
    obtain ⟨n, hn, inside⟩ := transfer_sound px py ht
    exact ⟨n, by simp [eval, hx, hy, checked, hn, Except.toOption], inside⟩
  | letE a b =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨u, hu, hb⟩ := ok
    obtain ⟨x, hx, px⟩ := infer_sound covered fits hu
    have inner : Fits (u :: slots) (x :: env) := ⟨px, fits⟩
    obtain ⟨n, hn, inside⟩ := infer_sound covered inner hb
    exact ⟨n, by simp [eval, hx, hn], inside⟩
  | branch c a b yes no =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff, Option.some.injEq] at ok
    obtain ⟨u, hu, v, hv, yRange, yesOk, nRange, noOk, rfl⟩ := ok
    obtain ⟨x, hx, _⟩ := infer_sound covered fits hu
    obtain ⟨y, hy, _⟩ := infer_sound covered fits hv
    obtain ⟨path, reachable, valid⟩ := refine_sound (c := c) fits hx hy
    cases h : test c x y with
    | true =>
      rw [h] at reachable
      rw [reachable] at yesOk
      obtain ⟨n, hn, inside⟩ := infer_sound (e := yes) (r := yRange) covered valid yesOk
      exact ⟨n, by simp [eval, hx, hy, h, hn], hull_sound (.inl inside)⟩
    | false =>
      rw [h] at reachable
      rw [reachable] at noOk
      obtain ⟨n, hn, inside⟩ := infer_sound (e := no) (r := nRange) covered valid noOk
      exact ⟨n, by simp [eval, hx, hy, h, hn], hull_sound (.inr inside)⟩
  | call id args =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff, Option.ite_some_none_eq_some] at ok
    obtain ⟨sig, lookup, valid, rfl⟩ := ok
    obtain ⟨values, actual, inputs⟩ := checkArgs_sound covered fits valid
    obtain ⟨n, returns, inside⟩ := covered id sig lookup values inputs
    exact ⟨n, by simp [eval, actual, returns, word?, inside.2.2], inside⟩
termination_by structural e

theorem checkArgs_sound {ctx : Contracts} {d : Dispatch} {slots : List Interval}
    {env : List Nat} {args : Args} {params : List Interval}
    (covered : Covers ctx d) (fits : Fits slots env) (ok : checkArgs ctx slots args params = true) :
    ∃ values, evalArgs d env args = some values ∧ Fits params values := by
  cases args with
  | nil =>
    cases params with
    | nil => exact ⟨[], rfl, trivial⟩
    | cons => contradiction
  | cons a rest =>
    cases params with
    | nil => contradiction
    | cons r rs =>
      cases hr : infer ctx slots a with
      | none => simp [checkArgs, hr] at ok
      | some actual =>
        simp only [checkArgs, hr, Bool.and_eq_true] at ok
        obtain ⟨n, hn, inside⟩ := infer_sound covered fits hr
        obtain ⟨ns, hns, remaining⟩ := checkArgs_sound covered fits ok.2
        exact ⟨n :: ns, by simp [evalArgs, hn, hns], within_sound ok.1 inside, remaining⟩
termination_by structural args
end

def certify (ctx : Contracts) (f : Func) : Bool :=
  f.sig.inputs.all validRange && validRange f.sig.post &&
    match infer ctx f.sig.inputs f.body with
    | none => false
    | some r => within r f.sig.post

/-- Replacing a callee with any implementation honoring the same
    contracts preserves this caller's safety and return bound. -/
theorem certify_sound {ctx : Contracts} {d : Dispatch} {f : Func}
    (covered : Covers ctx d) (ok : certify ctx f = true) : Safe d f := by
  intro env fits
  simp only [certify, Bool.and_eq_true] at ok
  cases hr : infer ctx f.sig.inputs f.body with
  | none => simp [hr] at ok
  | some r =>
    simp [hr] at ok
    obtain ⟨n, hn, inside⟩ := infer_sound covered fits hr
    exact ⟨n, hn, within_sound ok.2 inside⟩

theorem certify_inhabited {ctx : Contracts} {f : Func}
    (ok : certify ctx f = true) : Fits f.sig.inputs (f.sig.inputs.map Interval.lo) := by
  have good : f.sig.inputs.all validRange = true := by
    simp only [certify, Bool.and_eq_true] at ok
    exact ok.1.1
  -- The scalar checker's input witness applies to the same parameter
  -- rectangle regardless of the caller body.
  have base : RueGold.certify f.sig.inputs ⟨0, 0⟩ (.lit 0) = true := by
    simp [RueGold.certify, good, validRange, RueGold.infer]
  exact RueGold.certify_inhabited base

section
-- A client of an opaque two-argument function. Its second argument must
-- be positive. No implementation is available to the checker.
private def requiresPositive : Contracts
  | 0 => some ⟨[⟨0, maxWord⟩, ⟨1, maxWord⟩], ⟨0, 100⟩⟩
  | _ => none

private def client (body : Term) : Func :=
  ⟨1, "client", ⟨[⟨0, maxWord⟩], ⟨0, 100⟩⟩, body⟩

private def invoke : Term := .call 0 (.cons (.lit 42) (.cons (.var 0) .nil))

example : certify requiresPositive (client (.branch .eq (.var 0) (.lit 0) (.lit 0) invoke)) = true := by decide
example : certify requiresPositive (client (.branch .lt (.lit 0) (.var 0) invoke (.lit 0))) = true := by decide
example : certify requiresPositive (client invoke) = false := by decide
example : certify requiresPositive (client (.call 0 (.cons (.lit 1) .nil))) = false := by decide
example : certify requiresPositive (client (.call 1 .nil)) = false := by decide
end

end RueLink
