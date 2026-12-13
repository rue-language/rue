import RueGold.Core
import RueCore.Dynamics

/-! Optional comparison with the historical RueCore machine. The operands here
are values. The theorems concern primitive operations only. -/
namespace RueGold

def Op.toCore : Op → RueCore.BinOp
  | .add => .add
  | .sub => .sub
  | .mul => .mul
  | .div => .div
  | .rem => .rem

/-- Preserve the three distinct arithmetic panics. The last case makes the
translation total on expressions, though `arith` never returns `invalid`. -/
def toOpRes : Result → RueCore.OpRes
  | .ok n => .val (.int .w64 .unsigned n)
  | .error .overflow => .trap .overflow
  | .error .divZero => .trap .divZero
  | .error .remZero => .trap .remZero
  | .error .invalid => .confused

theorem inBounds_u64 (n : Nat) :
    RueCore.InBounds .w64 .unsigned n ↔ n ≤ maxWord := by
  change 0 ≤ (n : Int) ∧ (n : Int) ≤ (maxWord : Int) ↔ _
  omega

private theorem checkWord (n : Nat) :
    toOpRes (if n ≤ maxWord then .ok n else .error .overflow) =
      RueCore.intResult .w64 .unsigned n := by
  simp only [RueCore.intResult, inBounds_u64]
  split <;> rfl

/-- Every pair of u64 operands gives the same value or the same panic in both
models. For subtraction we must check for underflow before using Nat subtraction. -/
theorem arith_eq_binOpInt (op : Op) {x y : Nat} (hx : x ≤ maxWord) (hy : y ≤ maxWord) :
    toOpRes (arith op x y) = RueCore.binOpInt op.toCore .w64 .unsigned x y := by
  cases op with
  | add => exact checkWord (x + y)
  | mul => exact checkWord (x * y)
  | sub =>
    rw [arith, Op.toCore, RueCore.binOpInt, RueCore.intResult]
    by_cases h : y ≤ x
    · rw [if_pos h, ← Int.ofNat_sub h, if_pos ((inBounds_u64 _).mpr (by omega))]
      rfl
    · have out : ¬ RueCore.InBounds .w64 .unsigned ((x : Int) - y) := by
        change ¬ (0 ≤ (x : Int) - y ∧ _)
        omega
      rw [if_neg h, if_neg out]
      rfl
  | div =>
    by_cases h : y = 0
    · subst y
      rfl
    · have bound := Nat.le_trans (Nat.div_le_self x y) hx
      rw [arith, Op.toCore, RueCore.binOpInt, ← Int.ofNat_tdiv,
        RueCore.intResult, if_pos ((inBounds_u64 _).mpr bound)]
      simp [h, toOpRes]
  | rem =>
    by_cases h : y = 0
    · subst y
      rfl
    · have bound := Nat.le_trans (Nat.le_of_lt (Nat.mod_lt x (Nat.pos_of_ne_zero h))) hy
      rw [arith, Op.toCore, RueCore.binOpInt, ← Int.ofNat_tmod,
        RueCore.intResult, if_pos ((inBounds_u64 _).mpr bound)]
      simp [h, toOpRes]

theorem arith_eq_evalBinOp (M : RueCore.FloatSig) (op : Op) {x y : Nat}
    (hx : x ≤ maxWord) (hy : y ≤ maxWord) :
    toOpRes (arith op x y) =
      RueCore.evalBinOp M op.toCore (.int .w64 .unsigned x) (.int .w64 .unsigned y) :=
  arith_eq_binOpInt op hx hy

/-- RueCore omits borrowing equality. On already evaluated words, equality
is the conjunction of both weak orderings and inequality is the disjunction
of both strict orderings. This makes no claim about loans. -/
def coreTest (M : RueCore.FloatSig) (c : Cmp) (x y : Nat) : RueCore.OpRes :=
  let cmp op := RueCore.evalBinOp M op (.int .w64 .unsigned x) (.int .w64 .unsigned y)
  match c with
  | .lt => cmp .lt
  | .le => cmp .le
  | .gt => cmp .gt
  | .ge => cmp .ge
  | .eq => match cmp .le with
    | .val (.bool true) => cmp .ge
    | r => r
  | .ne => match cmp .lt with
    | .val (.bool false) => cmp .gt
    | r => r

theorem test_eq_coreTest (M : RueCore.FloatSig) (c : Cmp) (x y : Nat) :
    RueCore.OpRes.val (.bool (test c x y)) = coreTest M c x y := by
  cases c <;> simp [coreTest, RueCore.evalBinOp, RueCore.binOpInt, test]
  · by_cases h : x ≤ y
    · simp [h, show y ≤ x ↔ x = y from by omega]
    · simp [h, show x ≠ y from by omega]
  · by_cases h : x < y
    · simp [h, Nat.ne_of_lt h]
    · simp [h, show y < x ↔ x ≠ y from by omega]

end RueGold
