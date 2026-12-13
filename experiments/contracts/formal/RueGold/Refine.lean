import RueGold.Core

/-! Path-sensitive bounds for comparisons with literal words. -/
namespace RueGold

private def onPath (c : Cmp) (taken : Bool) : Cmp :=
  if taken then c else
    match c with
    | .lt => .ge
    | .le => .gt
    | .gt => .le
    | .ge => .lt
    | .eq => .ne
    | .ne => .eq

private def swap (c : Cmp) : Cmp :=
  match c with
  | .lt => .gt
  | .le => .ge
  | .gt => .lt
  | .ge => .le
  | .eq => .eq
  | .ne => .ne

private theorem onPath_true (c : Cmp) (x y : Nat) :
    test (onPath c (test c x y)) x y = true := by
  unfold onPath
  split
  · assumption
  · cases c <;> simp [test] at * <;> omega

private theorem swap_test (c : Cmp) (x y : Nat) :
    test (swap c) y x = test c x y := by
  cases c <;> simp [swap, test, eq_comm]

-- A single interval can exclude a point only at an endpoint. Keep the
-- original bounds for an interior exclusion. An inverted range is empty.
private def restrict (r : Interval) (c : Cmp) (n : Nat) : Interval :=
  match c with
  | .lt => if n = 0 then ⟨1, 0⟩ else ⟨r.lo, min r.hi (n - 1)⟩
  | .le => ⟨r.lo, min r.hi n⟩
  | .gt => ⟨max r.lo (n + 1), r.hi⟩
  | .ge => ⟨max r.lo n, r.hi⟩
  | .eq => ⟨max r.lo n, min r.hi n⟩
  | .ne =>
    if r.lo = n then ⟨n + 1, r.hi⟩
    else if r.hi = n then ⟨r.lo, n - 1⟩
    else r

private theorem restrict_sound {r : Interval} {c : Cmp} {x n : Nat}
    (h : Holds r x) (ht : test c x n = true) :
    Holds (restrict r c n) x := by
  cases c <;> simp [test, restrict, Holds] at *
  all_goals repeat' split
  all_goals (try dsimp) <;> omega

private def narrowSlot (c : Cmp) (n : Nat) : List Interval → Nat → Option (List Interval)
  | [], _ => none
  | r :: rs, 0 =>
    let s := restrict r c n
    if s.lo ≤ s.hi ∧ s.lo ≤ maxWord then some (s :: rs) else none
  | r :: rs, i + 1 => (narrowSlot c n rs i).map (r :: ·)

private theorem narrowSlot_sound {ctx : List Interval} {env : List Nat}
    {c : Cmp} {i x n : Nat} (h : Fits ctx env)
    (hx : env[i]? = some x) (ht : test c x n = true) :
    ∃ ctx', narrowSlot c n ctx i = some ctx' ∧ Fits ctx' env := by
  induction env generalizing ctx i with
  | nil => simp at hx
  | cons z zs ih =>
    cases ctx with
    | nil => simp [Fits] at h
    | cons r rs =>
      simp only [Fits] at h
      cases i with
      | zero =>
        simp at hx
        subst z
        have hs := restrict_sound h.1 ht
        have valid := And.intro (Nat.le_trans hs.1 hs.2.1) (Nat.le_trans hs.1 hs.2.2)
        exact ⟨restrict r c n :: rs, by simp [narrowSlot, valid], hs, h.2⟩
      | succ i =>
        simp at hx
        obtain ⟨rs', he, hf⟩ := ih h.2 hx
        exact ⟨r :: rs', by simp [narrowSlot, he], h.1, hf⟩

/-- Return the bounds on the selected path. Only an impossible path may
return `none`, assuming both operands evaluated successfully. -/
def narrow (ctx : List Interval) (c : Cmp) (a b : Expr) (taken : Bool) :
    Option (List Interval) :=
  match a, b with
  | .var i, .lit n => narrowSlot (onPath c taken) n ctx i
  | .lit n, .var i => narrowSlot (swap (onPath c taken)) n ctx i
  | .lit m, .lit n => if test c m n = taken then some ctx else none
  | _, _ => some ctx

private theorem eval_var_ok {env : List Nat} {i x : Nat}
    (h : eval env (.var i) = .ok x) : env[i]? = some x := by
  simp only [eval] at h
  split at h <;> simp_all

private theorem eval_lit_ok {env : List Nat} {n x : Nat}
    (h : eval env (.lit n) = .ok x) : n = x := by
  simp only [eval] at h
  split at h <;> simp_all

/-- Every execution follows a retained branch, with all values still covered. -/
theorem narrow_sound {ctx : List Interval} {env : List Nat} {c : Cmp} {a b : Expr}
    {x y : Nat} (h : Fits ctx env) (ha : eval env a = .ok x) (hb : eval env b = .ok y) :
    ∃ ctx', narrow ctx c a b (test c x y) = some ctx' ∧ Fits ctx' env := by
  unfold narrow
  split
  · rw [eval_lit_ok hb]
    exact narrowSlot_sound h (eval_var_ok ha) (onPath_true c x y)
  · rw [eval_lit_ok ha]
    exact narrowSlot_sound h (eval_var_ok hb) (by rw [swap_test, onPath_true])
  · rw [eval_lit_ok ha, eval_lit_ok hb, if_pos rfl]
    exact ⟨ctx, rfl, h⟩
  · exact ⟨ctx, rfl, h⟩

-- The last minute of the day and its complement.
example : narrow [⟨0, 86399⟩] .ge (.var 0) (.lit 86340) true =
    some [⟨86340, 86399⟩] := by rfl
example : narrow [⟨0, 86399⟩] .ge (.var 0) (.lit 86340) false =
    some [⟨0, 86339⟩] := by rfl

-- A nonzero divisor in a later slot. An interior exclusion must stay coarse.
example : narrow [⟨0, 9⟩, ⟨0, maxWord⟩] .ne (.var 1) (.lit 0) true =
    some [⟨0, 9⟩, ⟨1, maxWord⟩] := by rfl
example : narrow [⟨0, 9⟩] .eq (.lit 5) (.var 0) false = some [⟨0, 9⟩] := by rfl

-- Neither strict endpoint may wrap around.
example : narrow [⟨0, maxWord⟩] .lt (.lit maxWord) (.var 0) true = none := by rfl
example : narrow [⟨0, maxWord⟩] .lt (.var 0) (.lit 0) true = none := by rfl
example : narrow [⟨0, maxWord⟩] .eq (.var 0) (.lit maxWord) false =
    some [⟨0, maxWord - 1⟩] := by rfl

end RueGold
