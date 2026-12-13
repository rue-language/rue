import PhaseZero.Abstract

/-!
Conservation in the caller's return values does not account for private
state or externally transferred rights. Give state and events an explicit
interpretation as bags of *obligations*. Reading a name in a log need not
convey any rights. An effect can transfer a private obligation to a receiver.
The law observes only net movement at callback boundaries. It cannot see
temporary actions. Accounting for fresh or destroyed rights across the
boundary would need additional ledger entries.
-/
namespace PhaseZero.Footprint
open Abstract

variable {S A B G E K : Type}

structure Meaning (S E K : Type) where
  privateKeys : S → List K
  delivered : E → List K

/-- The callback already owes the input key to its caller on either exit.
Additional rights delivered to others must come from the private supply. -/
def Balanced (m : Meaning S E K) (p : Policy G E) (inv : G → S → Prop)
    (work : Worker S A B E) : Prop :=
  ∀ g, p.access g → ∀ s, inv g s → ∀ a,
    let r := work s a
    (m.privateKeys s).Perm (r.events.flatMap m.delivered ++ m.privateKeys r.state)

variable {m : Meaning S E K} {p : Policy G E} {pre : A → K} {post : B → K}
  {inv : G → S → Prop} {mon : Monitor G S A B E} {work : Worker S A B E}

theorem supply (law : Verified p pre post inv mon work) (bal : Balanced m p inv work)
    {g : G} (auth : p.access g) {s : S} (good : inv g s) (xs : List A) :
    let o := walk work s xs
    (m.privateKeys s).Perm (o.events.flatMap m.delivered ++ m.privateKeys o.state) := by
  induction xs generalizing s with
  | nil => exact List.Perm.refl _
  | cons a xs ih =>
    have step := bal g auth s good a
    simp only [walk]
    cases (work s a).converted with
    | none => exact step
    | some y =>
      have tail := ih (law g auth s good a).2.1
      simp only [prepend, List.flatMap_append, List.append_assoc]
      exact step.trans (List.Perm.append_left _ tail)

/-- A client can frame out *arbitrary* unrelated obligations. The
permutation excludes loss as well as duplication. Disjoint inputs imply
that no private or delivered claim aliases a returned claim. -/
theorem conserve (law : Verified p pre post inv mon work) (bal : Balanced m p inv work)
    {g : G} (auth : p.access g) {s : S} (good : inv g s) (xs : List A) (frame : List K)
    (initial : (frame ++ xs.map pre ++ m.privateKeys s).Nodup) :
    let o := walk work s xs
    let final := frame ++ (o.done.map (fun y => post y.1) ++ o.pending.map pre) ++
      (o.events.flatMap m.delivered ++ m.privateKeys o.state)
    (frame ++ xs.map pre ++ m.privateKeys s).Perm final ∧ final.Nodup := by
  have acc := (substitute law auth good xs).2.2
  dsimp only
  rw [acc.debts]
  have all := List.Perm.append_left (frame ++ xs.map pre) (supply law bal auth good xs)
  exact ⟨all, all.nodup initial⟩

namespace Challenge

def policy : Policy Unit Nat := ⟨fun _ => true, fun _ => true, 0⟩
def stock : Meaning (List Nat) Nat Nat := ⟨id, fun n => [n]⟩

/-- The callback returns the item and stores its *name*. -/
def remember : Worker (List Nat) Nat Nat Nat := fun s x => ⟨x :: s, [], some (x,0)⟩

def lift (f : Worker (List Nat) Nat Nat Nat) : Monitor Unit (List Nat) Nat Nat Nat :=
  fun _ s x => some (f s x)

theorem remembers :
    Verified policy id id (fun _ _ => True) (lift remember) remember := by
  simp [Verified, policy, remember, lift]

/-- If each saved name also confers a right, an initially empty closure
can double-count a single input key. Ordinary return checking allows it. -/
theorem double_count :
    ¬ Balanced stock policy (fun _ _ => True) remember ∧
    (walk remember [] [4]).state ++ ((walk remember [] [4]).done.map Prod.fst) = [4,4] := by
  refine ⟨fun bad => ?_, rfl⟩
  have impossible := (bad () rfl [] trivial 4).length_eq
  contradiction

/-- Storing a *name* with no authority is fine. -/
theorem harmless : Balanced ⟨fun _ => [], fun _ => []⟩ policy
    (fun _ _ => True) remember (K := Nat) := by
  intro g _ s _ a
  exact List.Perm.refl _

/-- Actually move one private key to a receiver for each converted item.
An empty supply stops before consuming the current item. -/
def forward : Worker (List Nat) Nat Nat Nat
  | [], _ => ⟨[], [], none⟩
  | k :: ks, x => ⟨ks, [k], some (x,0)⟩

theorem forwards :
    Verified policy id id (fun _ _ => True) (lift forward) forward ∧
    Balanced stock policy (fun _ _ => True) forward := by
  constructor <;> intro g _ s _ a <;> cases s <;>
    simp [lift, policy, forward, stock]

theorem movement :
    let o := walk forward [7,8] [1,2,3,4]
    o.events = [7,8] ∧ o.state = [] ∧ o.done = [(1,0),(2,0)] ∧ o.pending = [3,4] := by
  decide

end Challenge
end PhaseZero.Footprint
