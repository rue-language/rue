import RueLink.Core

/-! Interpret a function against mathematical models of its dependencies.
A successful checked result fixes the value of this interpretation. Proving
that a result exists on the whole input domain is a separate obligation. -/
namespace RueLink
open RueGold

abbrev Models := Nat → List Nat → Nat

def ModelsAgree (m : Models) (d : Dispatch) : Prop :=
  ∀ i xs n, d i xs = some n → m i xs = n

def mathOp : Op → Nat → Nat → Nat
  | .add => (· + ·)
  | .sub => (· - ·)
  | .mul => (· * ·)
  | .div => (· / ·)
  | .rem => (· % ·)

mutual
def mathEval (m : Models) (env : List Nat) : Term → Nat
  | .lit n => n
  | .var i => env[i]?.getD 0
  | .bin op a b => mathOp op (mathEval m env a) (mathEval m env b)
  | .letE a b => mathEval m (mathEval m env a :: env) b
  | .branch c a b y n =>
    if test c (mathEval m env a) (mathEval m env b) then mathEval m env y else mathEval m env n
  | .call i args => m i (mathArgs m env args)

def mathArgs (m : Models) (env : List Nat) : Args → List Nat
  | .nil => []
  | .cons head tail => mathEval m env head :: mathArgs m env tail
end

private theorem word_ok {x n : Nat} (h : word? x = some n) : x = n := by
  unfold word? at h
  split at h <;> simp_all

private theorem checked_ok {op : Op} {x y n : Nat}
    (h : checked op x y = some n) : mathOp op x y = n := by
  cases op <;> simp only [checked, arith, mathOp] at * <;> split at h <;>
    simp [Except.toOption] at h <;> exact h

mutual
theorem math_correct {m : Models} {d : Dispatch} {env : List Nat} {e : Term} {n : Nat}
    (agree : ModelsAgree m d) (ok : eval d env e = some n) : mathEval m env e = n := by
  cases e with
  | lit x =>
    rw [mathEval]
    rw [eval] at ok
    exact word_ok ok
  | var i =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, hw⟩ := ok
    rw [mathEval, hx, Option.getD_some, word_ok hw]
  | bin op a b =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, y, hy, result⟩ := ok
    rw [mathEval, math_correct agree hx, math_correct agree hy, checked_ok result]
  | letE a b =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, result⟩ := ok
    rw [mathEval, math_correct agree hx, math_correct agree result]
  | branch c a b y z =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, v, hv, result⟩ := ok
    rw [mathEval, math_correct agree hx, math_correct agree hv]
    split at result
    · rename_i h
      rw [if_pos h, math_correct agree result]
    · rename_i h
      rw [if_neg h, math_correct agree result]
  | call i args =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨xs, hx, v, call, hw⟩ := ok
    rw [mathEval, mathArgs_correct agree hx, agree i xs v call, word_ok hw]
termination_by structural e

theorem mathArgs_correct {m : Models} {d : Dispatch} {env : List Nat} {args : Args}
    {xs : List Nat} (agree : ModelsAgree m d) (ok : evalArgs d env args = some xs) :
    mathArgs m env args = xs := by
  cases args with
  | nil => simpa only [evalArgs, Option.some.injEq, mathArgs] using ok
  | cons head tail =>
    simp only [evalArgs, Bind.bind, Option.bind_eq_some_iff, pure, Option.some.injEq] at ok
    obtain ⟨x, hx, ys, hy, rfl⟩ := ok
    rw [mathArgs, math_correct agree hx, mathArgs_correct agree hy]
termination_by structural args
end

end RueLink
