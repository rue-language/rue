import PhaseOne.Safety

/-! Count *identities*, including those escrowed or discharged. A key can
name an indivisible atom of a larger grant. Fresh allocation in this theorem
requires a corresponding reserve in the starting world. -/
namespace PhaseOne

variable {F K Op V R W Key : Type} {c : Checker F K Op} {m : Sem V R W Op}
    {fv : F → V → Prop} {fr : K → R → Prop} {Good : W → List R → Prop}
    {p : Region F K Op}

structure Ledger (W R Key : Type) where
  privateKeys : W → List Key
  activeKeys : R → List Key

def Ledger.stock (l : Ledger W R Key) (w : W) (rs : List R) :=
  l.privateKeys w ++ rs.flatMap l.activeKeys

def Ledger.counts (l : Ledger W R Key) (s : State V R W Op) :=
  l.stock s.world s.env.rights

/-- One obligation per checked instruction. No assumption on the control
graph, destination contracts, ordering, number of transfers or fuel. -/
def Accounts (l : Ledger W R Key) (c : Checker F K Op) (m : Sem V R W Op)
    (fv : F → V → Prop) (fr : K → R → Prop) (Good : W → List R → Prop) :=
  ∀ {o s t e w e' w'}, c.op o s = some t → Env.Rel fv fr s e → Good w e.rights →
    m.op o e w = some (e',w') → (l.stock w' e'.rights).Perm (l.stock w e.rights)

variable {l : Ledger W R Key}

theorem Laws.conserve (law : Laws c m fv fr Good) (acc : Accounts l c m fv fr Good)
    (checked : c.check p) (n : Nat) {s : State V R W Op} (inv : Valid c fv fr Good p s) :
    ∃ u, m.run (erase p) n s = some u ∧ (l.counts u).Perm (l.counts s) := by
  let held := fun w rs => Good w rs ∧ (l.stock w rs).Perm (l.counts s)
  have stronger : Laws c m fv fr held := by
    refine ⟨?_,?_,law.guard,law.fits⟩
    · intro w rs rs' h eq
      exact ⟨law.perm h.1 eq,
        ((eq.flatMap_right l.activeKeys).append_left (l.privateKeys w)).trans h.2⟩
    · intro o f t e w ok rel h
      obtain ⟨e',w',next,r,g⟩ := law.op ok rel h.1
      exact ⟨_,_,next,r,g,(acc ok rel h.1 next).trans h.2⟩
  obtain ⟨u,r,v⟩ := stronger.safe checked n (s := s) ⟨⟨inv.1,.refl _⟩,inv.2⟩
  exact ⟨u,r,v.1.2⟩

/-- In particular a live grant cannot include a new key, two copies of
the same initially exclusive key, or one already owned by the private world. -/
theorem Ledger.confinement {s u : State V R W Op}
    (same : (l.counts u).Perm (l.counts s)) (unique : (l.counts s).Nodup) :
    let live := u.env.rights.flatMap l.activeKeys
    live.Nodup ∧ ∀ x ∈ live, x ∈ l.counts s ∧ x ∉ l.privateKeys u.world := by
  have valid := List.nodup_append.mp (same.nodup_iff.mpr unique)
  exact ⟨valid.2.1, fun x hx =>
    ⟨same.mem_iff.mp (List.mem_append_right _ hx),fun h => valid.2.2 x h x hx rfl⟩⟩

/-- A copyable block may be closed over disjoint resources twice. Closing
over the same nonempty exclusive footprint twice breaks initial validity. -/
theorem doubleCapture {xs ys : List Key} {x : Key} (a : x ∈ xs) (b : x ∈ ys) :
    ¬(xs ++ ys).Nodup :=
  fun h => (List.nodup_append.mp h).2.2 x a x b rfl

end PhaseOne
