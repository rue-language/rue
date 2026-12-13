import RueGold.Transfer
import RueGold.Refine

/-! A small, conservative checker for the executable semantics.
A successful analysis must cover every evaluation in the input rectangle.
An unsuccessful analysis is inconclusive. -/
namespace RueGold

def hull (a b : Interval) : Interval :=
  if a.hi < a.lo then b
  else if b.hi < b.lo then a
  else ⟨min a.lo b.lo, max a.hi b.hi⟩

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

private theorem fits_lookup {ctx : List Interval} {env : List Nat} {i : Nat} {r : Interval}
    (h : Fits ctx env) (hr : ctx[i]? = some r) :
    ∃ n, env[i]? = some n ∧ Holds r n := by
  induction ctx generalizing env i with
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

/-- An impossible path contributes the empty interval. A live path whose
    body cannot be checked propagates failure instead. -/
def arm (path : Option (List Interval)) (visit : List Interval → Option Interval) :
    Option Interval :=
  match path with
  | none => some ⟨1, 0⟩
  | some ctx => visit ctx

def infer (ctx : List Interval) : Expr → Option Interval
  | .lit n => if n ≤ maxWord then some ⟨n, n⟩ else none
  | .var slot => ctx[slot]?
  | .bin op a b => do transfer op (← infer ctx a) (← infer ctx b)
  | .letE a b => do infer ((← infer ctx a) :: ctx) b
  | .branch c a b yes no => do
    let _ ← infer ctx a
    let _ ← infer ctx b
    let u ← arm (narrow ctx c a b true) (fun path => infer path yes)
    let v ← arm (narrow ctx c a b false) (fun path => infer path no)
    some (hull u v)

/-- Soundness by induction over expressions, including the checked
    condition and just the selected branch at run time. -/
theorem infer_sound {ctx : List Interval} {env : List Nat} {e : Expr} {r : Interval}
    (fits : Fits ctx env) (ok : infer ctx e = some r) :
    ∃ n, eval env e = .ok n ∧ Holds r n := by
  induction e generalizing ctx env r with
  | lit n =>
    simp only [infer, Option.ite_some_none_eq_some] at ok
    obtain ⟨hn, rfl⟩ := ok
    exact ⟨n, if_pos hn, Nat.le_refl _, Nat.le_refl _, hn⟩
  | var slot =>
    obtain ⟨n, hn, inside⟩ := fits_lookup (i := slot) fits (by simpa [infer] using ok)
    exact ⟨n, by simp [eval, hn], inside⟩
  | bin op a b ia ib =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨u, hu, v, hv, ht⟩ := ok
    obtain ⟨x, hx, px⟩ := ia fits hu
    obtain ⟨y, hy, py⟩ := ib fits hv
    obtain ⟨n, hn, inside⟩ := transfer_sound px py ht
    exact ⟨n, by simp [eval, hx, hy, Bind.bind, Except.bind, hn], inside⟩
  | letE a b ia ib =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨u, hu, hb⟩ := ok
    obtain ⟨x, hx, px⟩ := ia fits hu
    have inner : Fits (u :: ctx) (x :: env) := ⟨px, fits⟩
    obtain ⟨n, hn, inside⟩ := ib inner hb
    exact ⟨n, by simp [eval, hx, Bind.bind, Except.bind, hn], inside⟩
  | branch c a b yes no ia ib iy ino =>
    simp only [infer, Bind.bind, Option.bind_eq_some_iff, Option.some.injEq] at ok
    obtain ⟨u, hu, v, hv, yRange, yesOk, nRange, noOk, rfl⟩ := ok
    obtain ⟨x, hx, _⟩ := ia fits hu
    obtain ⟨y, hy, _⟩ := ib fits hv
    obtain ⟨path, reachable, valid⟩ := narrow_sound (c := c) fits hx hy
    cases h : test c x y with
    | true =>
      rw [h] at reachable
      rw [reachable] at yesOk
      obtain ⟨n, hn, inside⟩ := iy valid (r := yRange) yesOk
      exact ⟨n, by simp [eval, hx, hy, Bind.bind, Except.bind, h, hn], hull_sound (.inl inside)⟩
    | false =>
      rw [h] at reachable
      rw [reachable] at noOk
      obtain ⟨n, hn, inside⟩ := ino valid (r := nRange) noOk
      exact ⟨n, by simp [eval, hx, hy, Bind.bind, Except.bind, h, hn], hull_sound (.inr inside)⟩

def validRange (r : Interval) : Bool := decide (r.lo ≤ r.hi ∧ r.hi ≤ maxWord)

def certify (ctx : List Interval) (post : Interval) (e : Expr) : Bool :=
  ctx.all validRange && validRange post &&
    match infer ctx e with
    | none => false
    | some r => decide (post.lo ≤ r.lo ∧ r.hi ≤ post.hi)

/-- The promise means normal return with the claimed bound, for every
    admissible input. A trap cannot satisfy the promise. -/
def Safe (ctx : List Interval) (post : Interval) (e : Expr) : Prop :=
  ∀ env, Fits ctx env → ∃ n, eval env e = .ok n ∧ Holds post n

theorem certify_sound {ctx : List Interval} {post : Interval} {e : Expr}
    (h : certify ctx post e = true) : Safe ctx post e := by
  intro env fits
  simp only [certify, Bool.and_eq_true] at h
  obtain ⟨_, hc⟩ := h
  cases hr : infer ctx e with
  | none => simp [hr] at hc
  | some r =>
    simp [hr] at hc
    obtain ⟨n, hn, inside⟩ := infer_sound fits hr
    exact ⟨n, hn, Nat.le_trans hc.1 inside.1, Nat.le_trans inside.2.1 hc.2, inside.2.2⟩

theorem certify_inhabited {ctx : List Interval} {post : Interval} {e : Expr}
    (h : certify ctx post e = true) : Fits ctx (ctx.map Interval.lo) := by
  have good : ctx.all validRange = true := by
    simp only [certify, Bool.and_eq_true] at h
    exact h.1.1
  clear h
  induction ctx with
  | nil => trivial
  | cons r rs ih =>
    simp only [List.all_cons, Bool.and_eq_true] at good
    have h := of_decide_eq_true good.1
    exact ⟨⟨Nat.le_refl _, h.1, Nat.le_trans h.1 h.2⟩, ih good.2⟩

end RueGold
