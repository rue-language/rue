import Std

/-!
Can a filtering, owning generator suspend without a primitive continuation?
Compare a direct loop to a machine whose entire suspended frame is the suffix
of the buffer it still owns. Both consume a finite trace of client decisions.
Decisions take effect at suspension points only, including before the first pull.
An absent client cancels. Cleanup visits the remaining elements in buffer order.

Identities are abstract. A give transfers ownership to the client. Its later
disposal is outside this generator's trace. Release is the generator's disposal.
-/
namespace Yielding

inductive Request where
  | pull
  | cancel
  deriving Repr, DecidableEq

inductive Event where
  | give (id : Nat)
  | release (id : Nat)
  | done
  | cancelled
  deriving Repr, DecidableEq

abbrev Trace := List Event

/-- Reference semantics. A rejected element leaves the current pull outstanding. -/
def direct (keep : Nat → Bool) (ids : List Nat) (script : List Request) : Trace :=
  match script with
  | .pull :: more =>
    match ids with
    | [] => [.done]
    | x :: xs =>
      if keep x then .give x :: direct keep xs more
      else .release x :: direct keep xs (.pull :: more)
  | _ => ids.map Event.release ++ [.cancelled]

structure Frame where
  rest : List Nat
  deriving Repr, DecidableEq

/-- The client gets both the element and the next frame, or neither. -/
inductive Step where
  | yielded (id : Nat) (next : Frame)
  | finished
  deriving Repr, DecidableEq

/-- One ordinary function call. The trace is instrumentation for the proof. -/
private def scan (keep : Nat → Bool) : List Nat → Trace × Step
  | [] => ([], .finished)
  | x :: xs =>
    if keep x then ([], .yielded x ⟨xs⟩)
    else
      let (released, result) := scan keep xs
      (.release x :: released, result)

def resume (keep : Nat → Bool) (frame : Frame) : Trace × Step := scan keep frame.rest

def Step.owned : Step → List Nat
  | .finished => []
  | .yielded x next => x :: next.rest

/-- A single call partitions the old frame. Only the skipped prefix is destroyed.
This statement is independent of the caller and does not assume how it will resume. -/
theorem partition (keep : Nat → Bool) (frame : Frame) :
    ∃ dropped : List Nat, (resume keep frame).1 = dropped.map Event.release ∧
      dropped ++ (resume keep frame).2.owned = frame.rest := by
  obtain ⟨ids⟩ := frame
  induction ids with
  | nil => exact ⟨[], rfl, rfl⟩
  | cons x xs ih =>
    cases hx : keep x with
    | true => exact ⟨[], by simp [resume, scan, hx], by simp [resume, scan, hx, Step.owned]⟩
    | false =>
      obtain ⟨dropped, hrelease, hrest⟩ := ih
      refine ⟨x :: dropped, ?_, ?_⟩
      · simp [resume, scan, hx] at hrelease ⊢
        exact hrelease
      · simp [resume, scan, hx] at hrest ⊢
        exact hrest

/-- A receiver may now own the element independently of the next frame. -/
theorem separate (keep : Nat → Bool) (frame : Frame) (fresh : frame.rest.Nodup)
    {x : Nat} {next : Frame} (h : (resume keep frame).2 = .yielded x next) :
    x ∉ next.rest ∧ next.rest.Nodup := by
  obtain ⟨_, _, rest⟩ := partition keep frame
  rw [h] at rest
  rw [← rest] at fresh
  exact List.nodup_cons.mp (List.nodup_append.mp fresh).2.1

/-- The driver uses the returned frame exactly once. No suspension mechanism. -/
def drive (keep : Nat → Bool) (frame : Frame) : List Request → Trace
  | .pull :: more =>
    let (released, result) := resume keep frame
    released ++ match result with
    | .finished => [.done]
    | .yielded x next => .give x :: drive keep next more
  | _ => frame.rest.map Event.release ++ [.cancelled]

theorem simulation (keep : Nat → Bool) (ids : List Nat) (script : List Request) :
    drive keep ⟨ids⟩ script = direct keep ids script := by
  induction ids generalizing script with
  | nil => cases script with
    | nil => rfl
    | cons cmd more => cases cmd <;> rfl
  | cons x xs ih =>
    cases script with
    | nil => rfl
    | cons cmd more =>
      cases cmd with
      | cancel => rfl
      | pull =>
        cases hx : keep x with
        | false =>
          rw [direct, if_neg (by simp [hx]), ← ih]
          simp [drive, resume, scan, hx]
        | true => simp [drive, resume, scan, direct, hx, ih]

def Event.identity : Event → Option Nat
  | .give x | .release x => some x
  | _ => none

def Event.transferred : Event → Option Nat
  | .give x => some x
  | _ => none

def pulls : List Request → Nat
  | .pull :: more => pulls more + 1
  | _ => 0

/-- Every input identity has exactly one event in order, assuming distinct inputs. -/
theorem conservation (keep : Nat → Bool) (ids : List Nat) (script : List Request) :
    (drive keep ⟨ids⟩ script).filterMap Event.identity = ids := by
  rw [simulation]
  induction ids generalizing script with
  | nil =>
    cases script with
    | nil => rfl
    | cons cmd more => cases cmd <;> rfl
  | cons x xs ih =>
    cases script with
    | nil => simp [direct, List.filterMap_map, Function.comp_def, Event.identity]
    | cons cmd more =>
      cases cmd with
      | cancel => simp [direct, List.filterMap_map, Function.comp_def, Event.identity]
      | pull => cases hx : keep x <;> simp [direct, hx, Event.identity, ih]

private theorem cancel_no_give (ids : List Nat) :
    (ids.map Event.release ++ [Event.cancelled]).filterMap Event.transferred = [] := by
  induction ids with
  | nil => rfl
  | cons x xs ih => exact ih

/-- A leak-free implementation can still hand out the wrong elements. -/
theorem selection (keep : Nat → Bool) (ids : List Nat) (script : List Request) :
    (drive keep ⟨ids⟩ script).filterMap Event.transferred =
      (ids.filter keep).take (pulls script) := by
  rw [simulation]
  induction ids generalizing script with
  | nil =>
    cases script with
    | nil => rfl
    | cons cmd more => cases cmd <;> rfl
  | cons x xs ih =>
    cases script with
    | nil => exact cancel_no_give (x :: xs)
    | cons cmd more =>
      cases cmd with
      | cancel => exact cancel_no_give (x :: xs)
      | pull =>
        cases hx : keep x with
        | false =>
          rw [direct, if_neg (by simp [hx]), List.filter_cons_of_neg (by simp [hx])]
          exact ih (.pull :: more)
        | true => simp [direct, hx, Event.transferred, ih, pulls]

example : drive (· % 2 == 0) ⟨[1, 2, 3, 4]⟩ [.pull, .cancel, .pull] =
    [.release 1, .give 2, .release 3, .release 4, .cancelled] := by decide

example : drive (· % 2 == 0) ⟨[1, 2, 3, 4]⟩ [.pull, .pull, .pull] =
    [.release 1, .give 2, .release 3, .give 4, .done] := by decide

/-- Lean permits copying an old frame. One-shot use must be enforced elsewhere. -/
theorem replay (x : Nat) :
    let f : Frame := ⟨[x]⟩
    let run := drive (fun _ => true) f [.pull, .pull]
    (run ++ drive (fun _ => true) f [.pull, .pull]).filterMap Event.transferred = [x, x] := by
  rfl

end Yielding
