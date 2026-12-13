import RueGold.Core

/-! Inclusive interval arithmetic for the checked u64 operators. -/
namespace RueGold

/-- For a positive factor, Rue's division guard characterizes safe products. -/
theorem product_capacity_iff {x y : Nat} (hy : 0 < y) :
    x ≤ maxWord / y ↔ x * y ≤ maxWord :=
  Nat.le_div_iff_mul_le hy

theorem product_guard_iff {x y : Nat} :
    (y = 0 ∨ x ≤ maxWord / y) ↔ x * y ≤ maxWord := by
  by_cases hy : y = 0
  · simp [hy]
  · rw [or_iff_right hy, product_capacity_iff (Nat.pos_of_ne_zero hy)]

/-- `none` signals a possible arithmetic fault or a malformed endpoint.
    As in `bounds.rue`, reversed intervals describe unreachable paths. -/
def transfer (op : Op) (a b : Interval) : Option Interval :=
  if a.lo ≤ maxWord ∧ a.hi ≤ maxWord ∧ b.lo ≤ maxWord ∧ b.hi ≤ maxWord then
    if a.lo ≤ a.hi ∧ b.lo ≤ b.hi then
      match op with
      | .add => if a.hi ≤ maxWord - b.hi then some ⟨a.lo + b.lo, a.hi + b.hi⟩ else none
      | .sub => if b.hi ≤ a.lo then some ⟨a.lo - b.hi, a.hi - b.lo⟩ else none
      | .mul =>
        if b.hi = 0 ∨ a.hi ≤ maxWord / b.hi then some ⟨a.lo * b.lo, a.hi * b.hi⟩ else none
      | .div => if 0 < b.lo then some ⟨a.lo / b.hi, a.hi / b.lo⟩ else none
      | .rem => if 0 < b.lo then some ⟨0, min a.hi (b.hi - 1)⟩ else none
    else some ⟨1, 0⟩
  else none

/-- Every pair of represented operands evaluates without a fault and lands
    in the returned interval. The operands need not be independent. -/
theorem transfer_sound {op : Op} {a b r : Interval} {x y : Nat}
    (hx : Holds a x) (hy : Holds b y) (ht : transfer op a b = some r) :
    ∃ n, arith op x y = .ok n ∧ Holds r n := by
  obtain ⟨xl, xh, xw⟩ := hx
  obtain ⟨yl, yh, _⟩ := hy
  have nonempty := And.intro (Nat.le_trans xl xh) (Nat.le_trans yl yh)
  unfold transfer at ht
  rw [if_pos nonempty, Option.ite_none_right_eq_some] at ht
  obtain ⟨⟨_, _, _, bw⟩, ht⟩ := ht
  cases op <;> simp only [Option.ite_some_none_eq_some] at ht <;> obtain ⟨guard, rfl⟩ := ht
  case add =>
    have upper := Nat.add_le_add xh yh
    have safe := Nat.le_trans upper ((Nat.le_sub_iff_add_le bw).mp guard)
    exact ⟨x + y, if_pos safe, Nat.add_le_add xl yl, upper, safe⟩
  case sub =>
    have safe := Nat.le_trans yh (Nat.le_trans guard xl)
    exact ⟨x - y, if_pos safe,
      Nat.le_trans (Nat.sub_le_sub_right xl b.hi) (Nat.sub_le_sub_left yh x),
      Nat.le_trans (Nat.sub_le_sub_right xh y) (Nat.sub_le_sub_left yl a.hi),
      Nat.le_trans (Nat.sub_le x y) xw⟩
  case mul =>
    have upper := Nat.mul_le_mul xh yh
    have safe := Nat.le_trans upper (product_guard_iff.mp guard)
    exact ⟨x * y, if_pos safe, Nat.mul_le_mul xl yl, upper, safe⟩
  case div =>
    have nz := Nat.ne_of_gt (Nat.lt_of_lt_of_le guard yl)
    exact ⟨x / y, if_neg nz, Nat.div_le_div xl yh nz,
      Nat.div_le_div xh yl (Nat.ne_of_gt guard), Nat.le_trans (Nat.div_le_self x y) xw⟩
  case rem =>
    have pos := Nat.lt_of_lt_of_le guard yl
    have lt := Nat.lt_of_lt_of_le (Nat.mod_lt x pos) yh
    exact ⟨x % y, if_neg (Nat.ne_of_gt pos), Nat.zero_le _,
      Nat.le_min.mpr ⟨Nat.le_trans (Nat.mod_le x y) xh, Nat.le_sub_one_of_lt lt⟩,
      Nat.le_trans (Nat.mod_le x y) xw⟩

end RueGold
