import PhaseZero.Storage
import PhaseZero.Yield

/-!
Can the notion of an allocation lifetime also describe a suspension lifetime?
One authoritative slot. Its marker byte has no data significance. The
client in follow supplies tickets and requests only. SlotState itself is
ordinary Lean data and can be forged or rolled back outside that boundary.
Generations model freshness, not authentication of a guessed current name.
-/
namespace PhaseZero.Ticket
open Storage Yielding

structure SlotState where
  address : Nat
  cells : Heap
  frame : Frame

structure Response where
  events : Trace
  ticket : Option Ptr
  state : SlotState

def advance (keep : Nat → Bool) (s : SlotState) (p : Ptr) (cmd : Request) :
    Option Response := do
  guard (p.address == s.address)
  let h ← free s.cells p
  let closed := { s with cells := h, frame := ⟨[]⟩ }
  match cmd with
  | .cancel => return ⟨s.frame.rest.map Event.release ++ [.cancelled], none, closed⟩
  | .pull =>
    let (events, next) := resume keep s.frame
    match next with
    | .finished => return ⟨events ++ [.done], none, closed⟩
    | .yielded x tail =>
      let (q, h') ← reuse h p.address 0
      return ⟨events ++ [.give x], some q, {s with frame := tail, cells := h'}⟩

private theorem released (ids : List Nat) :
    (ids.map Event.release).filterMap Event.identity = ids := by
  induction ids <;> simp_all [Event.identity]

private theorem consumed {keep s p cmd out} (ok : advance keep s p cmd = some out) :
    ∃ h, free s.cells p = some h ∧ Reach h out.state.cells ∧
      out.events.filterMap Event.identity ++ out.state.frame.rest = s.frame.rest := by
  cases addr : (p.address == s.address) with
  | false => simp [advance, addr, guard, failure] at ok
  | true =>
    cases h : free s.cells p with
    | none => simp [advance, addr, guard, h] at ok
    | some f =>
      refine ⟨f, rfl, ?_⟩
      cases cmd with
      | cancel =>
        simp [advance, addr, guard, h] at ok
        cases ok
        refine ⟨.refl, ?_⟩
        simp only [List.filterMap_append, released]
        simp [Event.identity]
      | pull =>
        obtain ⟨dropped, drops, split⟩ := Yielding.partition keep s.frame
        generalize r : resume keep s.frame = pair at *
        obtain ⟨events, next⟩ := pair
        cases next with
        | finished =>
          simp [advance, addr, guard, h, r] at ok
          cases ok
          refine ⟨.refl, ?_⟩
          simp only [Step.owned, List.append_nil] at drops split
          simp only [drops, List.filterMap_append, released]
          simp [Event.identity, split]
        | yielded x rest =>
          cases u : reuse f p.address 0 with
          | none => simp [advance, addr, guard, h, r, u] at ok
          | some pair =>
            obtain ⟨q, g⟩ := pair
            simp [advance, addr, guard, h, r, u] at ok
            cases ok
            refine ⟨.acquire .refl u, ?_⟩
            simp only [Step.owned] at drops split
            simp only [drops, List.filterMap_append, released]
            simpa [Event.identity] using split

theorem no_replay {keep s p cmd out} (ok : advance keep s p cmd = some out)
    (later : SlotState) (path : Reach out.state.cells later.cells)
    (filter : Nat → Bool) (other : Request) :
    advance filter later p other = none := by
  obtain ⟨h, freed, first, _⟩ := consumed ok
  have total : Reach h later.cells := by
    generalize later.cells = g at path ⊢
    induction path with
    | refl => exact first
    | store _ a ih => exact .store ih a
    | release _ a ih => exact .release ih a
    | acquire _ a ih => exact .acquire ih a
  have stale := (retired_forever freed total 0).2.2
  cases addr : (p.address == later.address) <;>
    simp [advance, guard, addr, failure, stale]

/-- Only this function threads the authoritative state. A failed request
    refuses the whole observation. Clients may stop with a live frame. -/
def follow (keep : Nat → Bool) (s : SlotState) :
    List (Ptr × Request) → Option (Trace × SlotState)
  | [] => some ([], s)
  | (p, cmd) :: xs => do
    let out ← advance keep s p cmd
    let (events, last) ← follow keep out.state xs
    return (out.events ++ events, last)

/-- Even hostile sequences of names cannot introduce or duplicate an
    element on a successful path. Unprocessed elements remain in the slot.
    Per-identity uniqueness needs distinct input IDs. -/
theorem accounted {keep s xs events last}
    (ok : follow keep s xs = some (events, last)) :
    events.filterMap Event.identity ++ last.frame.rest = s.frame.rest := by
  induction xs generalizing s events with
  | nil => simp [follow] at ok; obtain ⟨rfl, rfl⟩ := ok; rfl
  | cons pair xs ih =>
    obtain ⟨p, cmd⟩ := pair
    cases a : advance keep s p cmd with
    | none => simp [follow, a] at ok
    | some out =>
      cases b : follow keep out.state xs with
      | none => simp [follow, a, b] at ok
      | some answer =>
        obtain ⟨tail, finish⟩ := answer
        simp [follow, a, b] at ok
        obtain ⟨rfl, rfl⟩ := ok
        rw [List.filterMap_append, List.append_assoc, ih b]
        obtain ⟨_, _, _, partition⟩ := consumed a
        exact partition

/-- A well-behaved client hands off each new ticket once. Empty script cancels. -/
def run (keep : Nat → Bool) (s : SlotState) (p : Ptr) : List Request → Option Trace
  | [] | .cancel :: _ => (advance keep s p .cancel).map Response.events
  | .pull :: more => do
    let r ← advance keep s p .pull
    match r.ticket with
    | none => return r.events
    | some q => return r.events ++ (← run keep r.state q more)

/-- For a linear client the slot, tickets and all generation checks can
    disappear without changing a single release, transfer or final event. -/
theorem erase (keep : Nat → Bool) (script : List Request) (p : Ptr) (s : SlotState)
    (addr : p.address = s.address) (live : read s.cells p = some 0) :
    run keep s p script = some (drive keep s.frame script) := by
  induction script generalizing p s with
  | nil =>
    have freed := (recycle live 0).1
    cases h : free s.cells p <;> simp [h] at freed
    simp [run, advance, guard, addr, h, drive]
  | cons cmd more ih =>
    have cycled := recycle live 0
    cases h : free s.cells p with
    | none => simp [h] at cycled
    | some f =>
      cases cmd with
      | cancel => simp [run, advance, guard, addr, h, drive]
      | pull =>
        have fresh := cycled.1
        simp only [h] at fresh
        cases r : resume keep s.frame with
        | mk events next =>
          cases next with
          | finished => simp [run, advance, guard, addr, h, drive, r]
          | yielded x tail =>
            let q : Ptr := ⟨p.address, p.generation + 1⟩
            let t : SlotState :=
              ⟨s.address, put s.cells p.address ⟨q.generation, some 0⟩, tail⟩
            have rest := ih q t addr cycled.2.1
            simp only [run, advance, guard, beq_iff_eq, addr, ↓reduceIte, h,
              r, drive, pure, bind, Option.bind] at *
            simp_all [q, t]

end PhaseZero.Ticket
