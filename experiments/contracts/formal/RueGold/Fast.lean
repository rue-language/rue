import RueGold.Checker

/-! Removing arithmetic checks is a conditional optimization. The word
evaluator uses Lean's UInt64 operations, including modular overflow.
Its result has meaning only on inputs where the checked semantics succeeds. -/
namespace RueGold.Fast

def op : Op → UInt64 → UInt64 → UInt64
  | .add => (· + ·)
  | .sub => (· - ·)
  | .mul => (· * ·)
  | .div => (· / ·)
  | .rem => (· % ·)

def run (env : List UInt64) : Expr → UInt64
  | .lit n => UInt64.ofNat n
  | .var i => env[i]?.getD 0
  | .bin f a b => op f (run env a) (run env b)
  | .letE a b => run (run env a :: env) b
  | .branch c a b y n =>
    if test c (run env a).toNat (run env b).toNat then run env y else run env n

theorem op_correct {f : Op} {x y : UInt64} {n : Nat}
    (h : arith f x.toNat y.toNat = .ok n) : (op f x y).toNat = n := by
  have hx := x.toNat_lt
  have hy := y.toNat_lt
  cases f <;> simp only [arith] at h <;> split at h <;>
    simp only [reduceCtorEq, Except.ok.injEq] at h <;> try contradiction
  case add.isTrue g =>
    unfold maxWord at g
    rw [op, UInt64.toNat_add, Nat.mod_eq_of_lt (by omega), h]
  case sub.isTrue g =>
    rw [op, UInt64.toNat_sub, show 2 ^ 64 - y.toNat + x.toNat = 2 ^ 64 + n by omega,
        Nat.add_mod_left, Nat.mod_eq_of_lt (by omega)]
  case mul.isTrue g =>
    unfold maxWord at g
    rw [op, UInt64.toNat_mul, Nat.mod_eq_of_lt (by omega), h]
  case div.isFalse => rw [op, UInt64.toNat_div, h]
  case rem.isFalse => rw [op, UInt64.toNat_mod, h]

/-- A successful checked execution is exactly the unchecked word result.
The hypothesis accounts for every intermediate computation on the path. -/
theorem run_correct {env : List UInt64} {e : Expr} {n : Nat}
    (h : eval (env.map UInt64.toNat) e = .ok n) : (run env e).toNat = n := by
  induction e generalizing env n with
  | lit m =>
    simp only [eval] at h
    split at h
    · rename_i hm
      cases h
      rw [run, UInt64.toNat_ofNat', Nat.mod_eq_of_lt (by unfold maxWord at hm; omega)]
    · contradiction
  | var i =>
    simp only [eval, List.getElem?_map] at h
    cases g : env[i]? <;> simp [run, g] at h ⊢
    exact h
  | bin f a b ha hb =>
    cases l : eval (env.map UInt64.toNat) a <;>
      cases r : eval (env.map UInt64.toNat) b <;>
      simp only [eval, l, r, Bind.bind, Except.bind, reduceCtorEq] at h <;> try contradiction
    rw [run]
    apply op_correct
    rw [ha l, hb r]
    exact h
  | letE a b ha hb =>
    cases l : eval (env.map UInt64.toNat) a <;>
      simp only [eval, l, Bind.bind, Except.bind, reduceCtorEq] at h <;> try contradiction
    rw [run]
    apply hb
    rw [List.map_cons, ha l]
    exact h
  | branch c a b y z ha hb hy hz =>
    cases l : eval (env.map UInt64.toNat) a <;>
      cases r : eval (env.map UInt64.toNat) b <;>
      simp only [eval, l, r, Bind.bind, Except.bind, reduceCtorEq] at h <;> try contradiction
    rw [run, ha l, hb r]
    split at h
    · rename_i ht
      rw [if_pos ht]
      exact hy h
    · rename_i ht
      rw [if_neg ht]
      exact hz h

private theorem roundtrip {ctx : List Interval} {env : List Nat} (fits : Fits ctx env) :
    (env.map UInt64.ofNat).map UInt64.toNat = env := by
  induction ctx generalizing env with
  | nil => cases env <;> simp_all [Fits]
  | cons r ctx ih =>
    cases env with
    | nil => contradiction
    | cons x xs =>
      obtain ⟨⟨_, _, hw⟩, tail⟩ := fits
      unfold maxWord at hw
      rw [List.map_cons, List.map_cons, ih tail, UInt64.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]

theorem erase_checks {ctx : List Interval} {post : Interval} {e : Expr} {env : List Nat}
    (safe : Safe ctx post e) (fits : Fits ctx env) :
    eval env e = .ok (run (env.map UInt64.ofNat) e).toNat := by
  obtain ⟨n, success, _⟩ := safe env fits
  rw [success, run_correct (env := env.map UInt64.ofNat) (n := n) (by rw [roundtrip fits, success])]

/-- Erasing checks unconditionally would turn a trap into a normal result. -/
example : eval [] (.bin .sub (.lit 0) (.lit 1)) = .error .overflow ∧
    (run [] (.bin .sub (.lit 0) (.lit 1))).toNat = maxWord := ⟨rfl, by decide⟩

end RueGold.Fast
