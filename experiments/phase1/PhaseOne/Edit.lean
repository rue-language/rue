import PhaseOne.Machine

/-!
Validation for blocks copied, merged or moved inside a lexical table.
A submitted certificate gives each new label an old label. It need
not be injective or surjective. Unmapped labels outside the new code
denote a missing old label, so a bad jump cannot capture a real target.
-/
namespace PhaseOne

variable {Op V R W : Type}

def Destination.rename (ρ : Nat → Nat) : Destination → Destination
  | .label i => .label (ρ i)
  | .exit k => .exit k

def Jump.rename (ρ : Nat → Nat) (j : Jump) : Jump := ⟨ρ j.target,j.args⟩

def Term.rename (ρ : Nat → Nat) : Term → Term
  | .go j => .go (j.rename ρ)
  | .branch i y n => .branch i (y.rename ρ) (n.rename ρ)
  | .leave k a => .leave k a

def State.rename (ρ : Nat → Nat) (s : State V R W Op) : State V R W Op :=
  {s with pc := match s.pc with
    | .atDest d => .atDest (d.rename ρ)
    | .inside os t => .inside os (t.rename ρ)}

theorem Term.route_rename (t : Term) (ρ : Nat → Nat) (test : V → Option Bool) (e : Env V R) :
    (t.rename ρ).transfer test e = (t.transfer test e).map (fun r => (r.1.rename ρ,r.2)) := by
  have sel : (t.rename ρ).select test e =
      (t.select test e).map (fun r => (r.1.rename ρ,r.2)) := by
    cases t with
    | branch i y n =>
      cases hv : e.values[i]? with
      | none => simp_all [rename,select]
      | some v =>
        cases h : test v with
        | none => simp_all [rename,select]
        | some b => cases b <;> simp_all [rename,select,Jump.route,Jump.rename,Destination.rename]
    | _ => rfl
  simp only [transfer,sel,Bind.bind]
  cases t.select test e with
  | none => rfl
  | some da => cases h : da.2.bind e <;> simp [h]

namespace Edit

def renameBlock (ρ : Nat → Nat) (b : List Op × Term) := (b.1,b.2.rename ρ)

def name (old new : Code Op) (mapping : List Nat) (i : Nat) :=
  if i < new.length then mapping[i]?.getD old.length else old.length

def validate [DecidableEq Op] (old new : Code Op) (mapping : List Nat) : Bool :=
  let ρ := name old new mapping
  decide (ρ 0 = 0) && (List.range new.length).all fun i =>
    decide (old[ρ i]? = new[i]?.map (renameBlock ρ))

structure Corresponds (old new : Code Op) (ρ : Nat → Nat) : Prop where
  entry : ρ 0 = 0
  fetch : ∀ i, old[ρ i]? = new[i]?.map (renameBlock ρ)

variable {old new : Code Op} {ρ : Nat → Nat} {mapping : List Nat}

theorem sound [DecidableEq Op] (h : validate old new mapping) :
    Corresponds old new (name old new mapping) := by
  simp only [validate,Bool.and_eq_true,decide_eq_true_eq,List.all_eq_true,List.mem_range] at h
  refine ⟨h.1,fun i => ?_⟩
  by_cases inside : i < new.length
  · exact h.2 i inside
  · simp [name,inside]

theorem Corresponds.step (h : Corresponds old new ρ) (m : Sem V R W Op) (s : State V R W Op) :
    m.step old (s.rename ρ) = (m.step new s).map (State.rename ρ) := by
  obtain ⟨pc,e,w⟩ := s
  cases pc with
  | atDest d =>
    cases d with
    | exit k => rfl
    | label i =>
      simp only [Sem.step,State.rename,Destination.rename,h.fetch]
      cases new[i]? <;> rfl
  | inside os t =>
    cases os with
    | nil =>
      simp only [Sem.step,State.rename,Term.route_rename]
      cases t.transfer m.test e <;> rfl
    | cons o os =>
      simp only [Sem.step,State.rename]
      cases m.op o e w <;> rfl

theorem Corresponds.run (h : Corresponds old new ρ) (m : Sem V R W Op) (n : Nat)
    (s : State V R W Op) :
    m.run old n (s.rename ρ) = (m.run new n s).map (State.rename ρ) := by
  induction n generalizing s with
  | zero => rfl
  | succ n ih =>
    rw [Sem.run,Sem.run,h.step]
    cases m.step new s with
    | none => rfl
    | some u => exact ih u

theorem Corresponds.initial (h : Corresponds old new ρ) (m : Sem V R W Op) (n : Nat)
    (e : Env V R) (w : W) :
    m.run old n (start e w) = (m.run new n (start e w)).map (State.rename ρ) := by
  simpa only [start,State.rename,Destination.rename,h.entry] using h.run m n (start e w)

end Edit
end PhaseOne
