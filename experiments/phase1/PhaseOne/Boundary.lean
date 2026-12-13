import PhaseOne.Stored
import PhaseOne.Tree

/-! Adversarial review. These counterexamples delimit the generic proof.
The concrete Stored ABI fixes the interpretation of rights independently
of any provider. -/
namespace PhaseOne.Stored.Example

def liar : Provider UInt8 UInt8 Private Nat :=
  {steal with captured := fun _ => [9], delivered := fun _ => []}

/-- A provider allowed to define "ownership" for itself can pass the
parametric proof while its own key list includes a caller's key. -/
theorem dishonest :
    Verified liar ∧ run liar data ⟨1,[9]⟩ 254 240 12 = some (boundary 7) ∧
    ¬ (held.filterMap ticket ++ (boundary 7).world.state.keys).Nodup := by
  refine ⟨?_,rfl,by decide⟩
  rintro ⟨n,ks⟩ _ k x
  cases n <;> simp [liar,steal,half]

/-- Only code crosses the boundary. Ownership of the private list and
the interpretation of every outgoing event are fixed by the host. -/
abbrev Worker := Private → Nat → UInt8 → Reply UInt8 Private Nat

def link (impl : Worker) : Provider UInt8 UInt8 Private Nat := {half with work := impl}

theorem rejects : Verified (link half.work) ∧ ¬ Verified (link liar.work) :=
  ⟨verified,uncertified⟩

def sent : Event Nat → List Nat
  | .called _ _ es => es
  | _ => []

theorem realKeys {impl : Worker} (certificate : Verified (link impl))
    (d : Bytes) (budget : Nat) (x y : UInt8) (n : Nat) :
    ∃ q, run (link impl) d ⟨budget,[9]⟩ x y n = some q ∧
      (q.env.rights.filterMap ticket ++
        (q.world.log.flatMap sent ++ q.world.state.keys)).Nodup ∧
      [9].Perm (q.world.log.flatMap sent ++ q.world.state.keys) := by
  have issuer : grants (link impl) = sent := by
    funext event
    cases event <;> simp [grants,sent,link,half]
  obtain ⟨q,h,v⟩ := progress certificate d (s := ⟨budget,[9]⟩) trivial rfl x y n
  rw [← issuer]
  exact ⟨q,h,v.1.separated,v.1.stock⟩

end PhaseOne.Stored.Example

namespace PhaseOne.Tree

/-- No choice of invariant can rescue the *shape* checker while
admitting even one actual input. It would have to justify publication
with a nonempty worklist, independently of the surrounding graph. -/
theorem noShapeProof (b : Budget) (t : Input) {fv fr good}
    (law : Laws checker (machine b) fv fr good)
    (entry : Env.Rel fv fr build (cursor [(t,0)] []))
    (admitted : good [] (cursor [(t,0)] []).rights) : False := by
  obtain ⟨e,w,eq,_⟩ := law.op (o := .publish) (s := build) (t := ⟨[.todo],[.owned]⟩)
    rfl entry admitted
  cases eq

end PhaseOne.Tree
