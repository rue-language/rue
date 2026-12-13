import PhaseZero.Init
import PhaseZero.Ticket

/-!
Partially built owners unwind in reverse. After successful publication a
different protocol applies. The client can pull elements until it stops.
The reservation stays live throughout that phase. An element handed to the
client leaves the cleanup obligation of this component.
-/
namespace PhaseZero.Handoff

inductive Event where
  | init (e : Init.Event)
  | consume (e : Yielding.Event)
  deriving Repr, DecidableEq

abbrev Script := List Yielding.Request

def spec (calls : List Init.Attempt) (keep : Nat → Bool) (requests : Script) : List Event :=
  let b := Init.direct calls
  b.events.map Event.init ++ match b.result with
  | .stopped _ => []
  | .ready ids =>
    (Yielding.direct keep ids requests).map Event.consume ++ [.init .free]

def slot (p : Storage.Ptr) (ids : List Nat) : Ticket.SlotState :=
  ⟨p.address, Storage.singleton p 0, ⟨ids⟩⟩

def run {σ : Type} (ops : Init.Ops σ) (p : Storage.Ptr) (calls : List Init.Attempt)
    (keep : Nat → Bool) (requests : Script) : Option (List Event) := do
  let b ← Init.build ops calls
  let events := b.events.map Event.init
  match b.result with
  | .stopped _ => return events
  | .ready ids =>
    let tail ← Ticket.run keep (slot p ids) p requests
    return events ++ (tail.map Event.consume ++ [.init .free])

/-- A library satisfying its private representation obligation can replace
    the specification under an actual consumer, even on cancellation.
    Ticket state is private. This observation includes the final free. -/
theorem substitute {σ : Type} {ops : Init.Ops σ} {inv}
    (laws : Init.Laws ops inv) (p : Storage.Ptr) (calls : List Init.Attempt)
    (keep : Nat → Bool) (requests : Script) :
    run ops p calls keep requests = some (spec calls keep requests) := by
  unfold run spec
  rw [Init.simulation laws]
  cases b : Init.direct calls with
  | mk result events =>
    cases result with
    | stopped => simp
    | ready ids =>
      have ok : Storage.read (slot p ids).cells p = some 0 := by
        exact Storage.read_iff.mpr (Storage.put_here ..)
      have ran := Ticket.erase keep requests p (slot p ids) rfl ok
      simp [ran]
      exact congrArg (List.map Event.consume) (Yielding.simulation keep ids requests)

def owner : Event → Option Nat
  | .consume e => e.identity
  | _ => none

/-- Equality of lists accounts for order and multiplicity. Inputs must
    have distinct owner identities to infer a once-per-identity guarantee. -/
theorem published (p : Storage.Ptr) (items : List Init.Built)
    (keep : Nat → Bool) (requests : Script) :
    ∃ events, run Init.counted p (items.map .ok) keep requests = some events ∧
      events.filterMap owner = items.map Init.Built.id := by
  let ids := items.map Init.Built.id
  have ok : Storage.read (slot p ids).cells p = some 0 := Storage.read_iff.mpr (Storage.put_here ..)
  have runTail := Ticket.erase keep requests p (slot p ids) rfl ok
  have success : run Init.counted p (items.map .ok) keep requests = some
      ((items.flatMap Init.Built.log).map Event.init ++
      ((Yielding.drive keep (slot p ids).frame requests).map Event.consume ++ [.init .free])) := by
    unfold run
    rw [Init.publish Init.counted_laws]
    simp [ids] at runTail
    simp [runTail, ids]
  refine ⟨_, success, ?_⟩
  have noId (events : List Init.Event) : (events.map Event.init).filterMap owner = [] := by
    induction events <;> simp_all [owner]
  have picked (events : Yielding.Trace) :
      (events.map Event.consume).filterMap owner = events.filterMap Yielding.Event.identity := by
    rw [List.filterMap_map]
    rfl
  simp only [List.filterMap_append, noId, picked]
  simp [owner, slot, Yielding.conservation, ids]

def attempt (id : Nat) : Init.Attempt := .ok ⟨[],id⟩

def interrupted := [attempt 1, attempt 2, .halt [] (.error 7)]
def complete := [attempt 1, attempt 2, attempt 3, attempt 4]

def trial (ops : Init.Ops Init.Buffer) (calls : List Init.Attempt) :=
  run ops ⟨17,0⟩ calls (· % 2 == 0) [.pull]

theorem review :
    trial Init.counted interrupted = some
      [.init (.acquire 1), .init (.acquire 2), .init (.halt (.error 7)),
       .init (.release 2), .init (.release 1), .init .free] ∧
    trial Init.Challenges.forward interrupted = some
      [.init (.acquire 1), .init (.acquire 2), .init (.halt (.error 7)),
       .init (.release 1), .init (.release 2), .init .free] ∧
    trial Init.counted complete = some
      [.init (.acquire 1), .init (.acquire 2), .init (.acquire 3), .init (.acquire 4),
       .consume (.release 1), .consume (.give 2), .consume (.release 3),
       .consume (.release 4), .consume .cancelled, .init .free] := by decide

end PhaseZero.Handoff
