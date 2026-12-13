import PhaseZero.Published

/-!
Does the interface grow with the implementation? A selector between two
checked providers with the same representation can keep a fixed signature.
The opposite pressure comes from distinct observable rights, even for a
single decision. A summary answering *all* authorization queries exactly
must distinguish every different subset of independently required rights.
-/
namespace PhaseZero.Width
open Abstract Published

/-- A pure choice. Either callee may be selected. -/
def join (l r : Promise) : Promise :=
  ⟨l.poll || r.poll, l.log || r.log, if l.bound.toNat < r.bound.toNat then r.bound else l.bound⟩

variable {K : Type}

abbrev Valid (d : Promise) (mon : Monitor Bool Nat (Item K) K K)
    (impl : Worker Nat (Item K) K K) :=
  Verified (d.policy K) Prod.fst id (fun _ _ => True) mon impl

theorem selector {l r : Promise}
    {ml mr : Monitor Bool Nat (Item K) K K} {wl wr : Worker Nat (Item K) K K}
    (left : Valid l ml wl) (right : Valid r mr wr) (pick : Item K → Bool) :
    Valid (join l r) (fun g n x => if pick x then ml g n x else mr g n x)
      (fun n x => if pick x then wl n x else wr n x) := by
  intro g auth n inv x
  have access : permits l.poll g ∧ permits r.poll g := by
    cases g <;> simp_all [Promise.policy, join, permits]
  have lo : (l.policy K).limit ≤ ((join l r).policy K).limit := by
    simp [Promise.policy, join]
    split <;> omega
  have hi : (r.policy K).limit ≤ ((join l r).policy K).limit := by
    simp [Promise.policy, join]
    split <;> omega
  dsimp only
  split
  · obtain ⟨ok, good, effects, key⟩ := left g access.1 n inv x
    refine ⟨ok, good, ?_, fun y h => ⟨(key y h).1, Nat.le_trans (key y h).2 lo⟩⟩
    intro e h
    have yes : l.log = true := effects e h
    simp [join, Promise.policy, yes]
  · obtain ⟨ok, good, effects, key⟩ := right g access.2 n inv x
    refine ⟨ok, good, ?_, fun y h => ⟨(key y h).1, Nat.le_trans (key y h).2 hi⟩⟩
    intro e h
    have yes : r.log = true := effects e h
    simp [join, Promise.policy, yes]

/-- A finite row of independently grantable ports. Denote a requirement
or an offered grant by its membership bits. -/
abbrev Row (n : Nat) := Fin n → Bool

def enough {n : Nat} (needs grant : Row n) : Bool :=
  (List.finRange n).all fun i => permits (needs i) (grant i)

theorem enough_iff {n : Nat} (a b : Row n) :
    enough a b = true ↔ ∀ i, a i = true → b i = true := by
  simp [enough, permits]
  apply forall_congr'
  intro i
  cases a i <;> simp

/-- No assumption about how summaries are represented. If every subset
is expressible and arbitrary callers may offer any subset, exact admission
forces at least one distinguishable summary per row. -/
theorem distinguish {n : Nat} {T : Type} (encode : Row n → T) (answer : T → Row n → Bool)
    (correct : ∀ a g, answer (encode a) g = enough a g) :
    Function.Injective encode := by
  intro a b same
  have self (r : Row n) : enough r r = true := (enough_iff _ _).mpr fun _ h => h
  have ab : enough a b = true := by rw [← correct, same, correct, self]
  have ba : enough b a = true := by rw [← correct, ← same, correct, self]
  funext i
  exact Bool.eq_iff_iff.mpr ⟨(enough_iff _ _).mp ab i, (enough_iff _ _).mp ba i⟩

theorem distinct_ports :
    let left : Row 2 := fun i => i.val == 0
    let right : Row 2 := fun i => i.val == 1
    enough left left = true ∧ enough right left = false := by decide

end PhaseZero.Width
