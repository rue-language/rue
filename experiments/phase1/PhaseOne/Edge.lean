import Std

/-!
Simultaneous basic block parameter binding. Slot 0 denotes the first
element in the source environment, including any local bindings visible
at the terminator. Every source is read from the same environment.

Ordinary arguments may copy and forget. A pure transfer must forward
every active linear slot exactly once. The distinction is about use,
independent of the representation or equality of the slot contents.
-/
namespace PhaseOne

structure Args where
  values : List Nat
  rights : List Nat
  deriving Repr, DecidableEq

structure Jump where
  target : Nat
  args : Args
  deriving Repr, DecidableEq

structure Env (V R : Type) where
  values : List V
  rights : List R
  deriving Repr, DecidableEq

variable {V R X Y : Type}

def gather (xs : List V) : List Nat → Option (List V)
  | [] => some []
  | i :: is => xs[i]?.bind fun v => (gather xs is).map (v :: ·)

/-- Pure projection. Resource accounting is a separate static check. -/
def Args.bind (a : Args) (s : Env V R) : Option (Env V R) := do
  let vs ← gather s.values a.values
  let rs ← gather s.rights a.rights
  return ⟨vs,rs⟩

def Args.linear (a : Args) (count : Nat) : Bool :=
  decide (a.rights.Perm (List.range count))

def Args.check (a : Args) (s : Env V R) : Option (Env V R) :=
  if a.linear s.rights.length then a.bind s else none

/-- Pointwise relation for two environments (such as facts and values). -/
inductive Aligned (rel : V → X → Prop) : List V → List X → Prop where
  | nil : Aligned rel [] []
  | cons {v x vs xs} : rel v x → Aligned rel vs xs → Aligned rel (v::vs) (x::xs)

namespace Aligned

variable {rel : V → X → Prop} {vs : List V} {xs : List X}

theorem length (h : Aligned rel vs xs) : vs.length = xs.length := by
  induction h <;> simp_all

theorem lookup (h : Aligned rel vs xs) {i : Nat} {v : V} (atSlot : vs[i]? = some v) :
    ∃ x, xs[i]? = some x ∧ rel v x := by
  induction h generalizing i with
  | nil => simp at atSlot
  | cons first _ ih =>
    cases i with
    | zero =>
      cases atSlot
      exact ⟨_, rfl, first⟩
    | succ i => exact ih atSlot

theorem gathered (h : Aligned rel vs xs) {is : List Nat} {out : List V}
    (ok : gather vs is = some out) :
    ∃ ys, gather xs is = some ys ∧ Aligned rel out ys := by
  induction is generalizing out with
  | nil => cases ok; exact ⟨_,rfl,.nil⟩
  | cons i is ih =>
    simp only [gather, Option.bind_eq_some_iff, Option.map_eq_some_iff] at ok
    obtain ⟨v, slot, rest, tail, rfl⟩ := ok
    obtain ⟨x, got, pair⟩ := h.lookup slot
    obtain ⟨ys, more, pairs⟩ := ih tail
    exact ⟨_, by simp [gather, got, more], .cons pair pairs⟩

end Aligned

def Env.Rel (fv : V → X → Prop) (fr : R → Y → Prop) (s : Env V R) (w : Env X Y) :=
  Aligned fv s.values w.values ∧ Aligned fr s.rights w.rights

private theorem range_lookup (xs : List V) :
    (List.range xs.length).filterMap (fun i => xs[i]?) = xs := by
  induction xs with
  | nil => rfl
  | cons x xs ih =>
    rw [List.length_cons, List.range_succ_eq_map, List.filterMap_cons_some
      (show (x::xs)[0]? = some x from rfl), List.filterMap_map]
    exact congrArg (x :: ·) ih

theorem gather_perm {xs : List V} {is : List Nat}
    (all : is.Perm (List.range xs.length)) :
    ∃ out, gather xs is = some out ∧ out.Perm xs := by
  have complete : ∀ js : List Nat, (∀ j ∈ js, j < xs.length) →
      gather xs js = some (js.filterMap fun i => xs[i]?) := by
    intro js bound
    induction js with
    | nil => rfl
    | cons j js ih =>
      have ok := List.getElem?_eq_getElem (bound j List.mem_cons_self)
      rw [gather, ok, List.filterMap_cons_some ok,
        ih (fun i h => bound i (List.mem_cons_of_mem _ h))]
      rfl
  have valid : ∀ i ∈ is, i < xs.length :=
    fun _ h => List.mem_range.mp (all.mem_iff.mp h)
  have perm := all.filterMap (fun i => xs[i]?)
  rw [range_lookup] at perm
  exact ⟨_, complete _ valid, perm⟩

/-- Checking a transfer on static slots suffices for the simultaneous
runtime binding. The runtime tuple is in the new argument order, and all
resource identities with their multiplicities are preserved. -/
theorem Args.sound {fv : V → X → Prop} {fr : R → Y → Prop}
    {s t : Env V R} {w : Env X Y} {a : Args}
    (ok : a.check s = some t) (matchesEnv : Env.Rel fv fr s w) :
    ∃ w', a.bind w = some w' ∧ Env.Rel fv fr t w' ∧ w'.rights.Perm w.rights := by
  simp only [check, linear, decide_eq_true_eq] at ok
  split at ok
  · rename_i perm
    simp only [Args.bind, Bind.bind, Pure.pure, Option.bind_eq_some_iff, Option.some.injEq] at ok
    obtain ⟨_, hv, _, hr, rfl⟩ := ok
    obtain ⟨ys, vy, relV⟩ := matchesEnv.1.gathered hv
    obtain ⟨rs, ry, relR⟩ := matchesEnv.2.gathered hr
    rw [matchesEnv.2.length] at perm
    obtain ⟨_, eq, p⟩ := gather_perm (xs := w.rights) perm
    rw [ry] at eq
    cases eq
    exact ⟨⟨ys, rs⟩, by simp [Args.bind, vy, ry], ⟨relV, relR⟩, p⟩
  · contradiction

end PhaseOne
