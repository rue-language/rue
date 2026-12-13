import RueLink.Core

/-! An unchecked dispatcher may accept additional inputs. A caller whose
checked execution succeeds only needs preservation of successful calls. -/
namespace RueLink

def Extends (s t : Dispatch) : Prop :=
  ∀ i xs n, s i xs = some n → t i xs = some n

mutual
theorem eval_mono {s t : Dispatch} {env : List Nat} {e : Term} {n : Nat}
    (sim : Extends s t) (h : eval s env e = some n) : eval t env e = some n := by
  cases e with
  | lit | var => exact h
  | bin op a b =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at h ⊢
    obtain ⟨x, hx, y, hy, ok⟩ := h
    exact ⟨x, eval_mono sim hx, y, eval_mono sim hy, ok⟩
  | letE a b =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at h ⊢
    obtain ⟨x, hx, body⟩ := h
    exact ⟨x, eval_mono sim hx, eval_mono sim body⟩
  | branch c a b yes no =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at h ⊢
    obtain ⟨x, hx, y, hy, arm⟩ := h
    refine ⟨x, eval_mono sim hx, y, eval_mono sim hy, ?_⟩
    split at arm
    · rename_i ht
      rw [if_pos ht]
      exact eval_mono sim arm
    · rename_i ht
      rw [if_neg ht]
      exact eval_mono sim arm
  | call i args =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at h ⊢
    obtain ⟨xs, given, z, called, ok⟩ := h
    exact ⟨xs, evalArgs_mono sim given, z, sim i xs z called, ok⟩
termination_by structural e

theorem evalArgs_mono {s t : Dispatch} {env : List Nat} {args : Args} {xs : List Nat}
    (sim : Extends s t) (h : evalArgs s env args = some xs) :
    evalArgs t env args = some xs := by
  cases args with
  | nil => exact h
  | cons a rest =>
    simp only [evalArgs, Bind.bind, Option.bind_eq_some_iff] at h ⊢
    obtain ⟨x, hx, tail, ht, ok⟩ := h
    exact ⟨x, eval_mono sim hx, tail, evalArgs_mono sim ht, ok⟩
termination_by structural args
end

end RueLink
