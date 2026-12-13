import Init

/-! A proleptic Gregorian day count. The specification adds the lengths of
whole years and then whole months. The closed forms below are proved equal
to those sums, independently of the program or its compiler. -/
namespace RueLink.Calendar

def leap (y : Nat) : Nat :=
  if y % 400 = 0 then 1 else if y % 100 = 0 then 0 else if y % 4 = 0 then 1 else 0

/-- Length of a calendar month. The domain check in `ordinal` restricts m
to January through December. -/
def daysInMonth (y m : Nat) : Nat :=
  if m = 2 then 28 + leap y else
  if m = 4 ∨ m = 6 ∨ m = 9 ∨ m = 11 then 30 else 31

def years : Nat → Nat
  | 0 => 0
  | n + 1 => years n + (365 + leap (n + 1))

def months (y : Nat) : Nat → Nat
  | 0 => 0
  | n + 1 => months y n + daysInMonth y (n + 1)

/-- Day 1 is January 1 of year 1. An impossible date or a year outside
the supported range returns 0, which cannot be a valid day number. -/
def ordinal (y m d : Nat) : Nat :=
  if 1 ≤ y ∧ y ≤ 9999 ∧ 1 ≤ m ∧ m ≤ 12 ∧ 1 ≤ d ∧ d ≤ daysInMonth y m then
    years (y - 1) + months y (m - 1) + d
  else 0

def beforeYear (y : Nat) : Nat :=
  let n := y - 1
  365 * n + n / 4 + n / 400 - n / 100

def beforeMonth (y m : Nat) : Nat :=
  if m ≤ 2 then (m - 1) * 31 else (153 * (m - 3) + 2) / 5 + 59 + leap y

private theorem div_step (n k : Nat) (hk : 1 < k) :
    (n + 1) / k = n / k + if (n + 1) % k = 0 then 1 else 0 := by
  have pos : 0 < k := by omega
  have rem := Nat.mod_lt n pos
  rw [Nat.add_div pos, Nat.div_eq_of_lt hk, Nat.mod_eq_of_lt hk, Nat.add_zero,
      ← Nat.mod_add_mod]
  by_cases h : k ≤ n % k + 1
  · rw [if_pos h, show n % k + 1 = k by omega, Nat.mod_self, if_pos rfl]
  · rw [if_neg h, Nat.mod_eq_of_lt (Nat.lt_of_not_ge h), if_neg (by omega)]

theorem years_eq (n : Nat) :
    years n = 365 * n + n / 4 + n / 400 - n / 100 := by
  induction n with
  | zero => rfl
  | succ n ih =>
    have h100 : (n + 1) % 400 = 0 → (n + 1) % 100 = 0 :=
      fun h => Nat.mod_eq_zero_of_dvd (Nat.dvd_trans (by decide : 100 ∣ 400) (Nat.dvd_of_mod_eq_zero h))
    have h4 : (n + 1) % 100 = 0 → (n + 1) % 4 = 0 :=
      fun h => Nat.mod_eq_zero_of_dvd (Nat.dvd_trans (by decide : 4 ∣ 100) (Nat.dvd_of_mod_eq_zero h))
    have bound := Nat.div_le_self n 100
    rw [years, ih, leap, div_step n 4 (by decide), div_step n 400 (by decide),
        div_step n 100 (by decide)]
    apply Nat.eq_sub_of_add_eq
    by_cases a : (n + 1) % 400 = 0
    · rw [if_pos a, if_pos a, if_pos (h100 a), if_pos (h4 (h100 a))]
      omega
    by_cases b : (n + 1) % 100 = 0
    · simp only [if_neg a, if_pos b, if_pos (h4 b)]
      omega
    simp only [if_neg a, if_neg b]
    split <;> omega

theorem months_eq (y m : Nat) (lo : 1 ≤ m) (hi : m ≤ 12) :
    months y (m - 1) = beforeMonth y m := by
  have h : m = 1 ∨ m = 2 ∨ m = 3 ∨ m = 4 ∨ m = 5 ∨ m = 6 ∨
      m = 7 ∨ m = 8 ∨ m = 9 ∨ m = 10 ∨ m = 11 ∨ m = 12 := by omega
  rcases h with rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl | rfl <;>
    simp [months, daysInMonth, beforeMonth] <;> omega

theorem ordinal_eq (y m d : Nat) :
    ordinal y m d =
      if 1 ≤ y ∧ y ≤ 9999 ∧ 1 ≤ m ∧ m ≤ 12 ∧ 1 ≤ d ∧ d ≤ daysInMonth y m then
        beforeYear y + beforeMonth y m + d
      else 0 := by
  unfold ordinal
  split
  · rename_i ok
    rw [years_eq, months_eq y m ok.2.2.1 ok.2.2.2.1]
    rfl
  · rfl

/-- The sentinel and all valid dates are disjoint. -/
theorem ordinal_pos_iff (y m d : Nat) :
    0 < ordinal y m d ↔
      1 ≤ y ∧ y ≤ 9999 ∧ 1 ≤ m ∧ m ≤ 12 ∧ 1 ≤ d ∧ d ≤ daysInMonth y m := by
  unfold ordinal
  split <;> omega

private theorem months_mono {m n : Nat} (y : Nat) (h : m ≤ n) :
    months y m ≤ months y n := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => rw [months]; exact Nat.le_trans ih (Nat.le_add_right _ _)

private theorem years_mono {m n : Nat} (h : m ≤ n) : years m ≤ years n := by
  induction h with
  | refl => exact Nat.le_refl _
  | step _ ih => rw [years]; exact Nat.le_trans ih (Nat.le_add_right _ _)

/-- The upper bound is exact, attained by 9999-12-31. -/
theorem ordinal_le (y m d : Nat) : ordinal y m d ≤ 3652059 := by
  unfold ordinal
  split
  · rename_i ok
    obtain ⟨ylo, yhi, mlo, mhi, _, dhi⟩ := ok
    have subtotal : months y (m - 1) + daysInMonth y m = months y m := by
      cases m with
      | zero => contradiction
      | succ m => rfl
    have wholeYear : years (y - 1) + months y 12 = years y := by
      have days : months y 12 = 365 + leap y := by
        simp [months, daysInMonth]
        omega
      rw [days]
      cases y with
      | zero => contradiction
      | succ y => rfl
    have full := months_mono y mhi
    have all := years_mono yhi
    rw [years_eq 9999] at all
    omega
  · exact Nat.zero_le _

example : ordinal 1 1 1 = 1 := by decide
example : ordinal 1900 2 29 = 0 := by rw [ordinal_eq]; decide
example : ordinal 2000 2 29 = 730179 := by rw [ordinal_eq]; decide
example : ordinal 9999 12 31 = 3652059 := by rw [ordinal_eq]; decide

end RueLink.Calendar
