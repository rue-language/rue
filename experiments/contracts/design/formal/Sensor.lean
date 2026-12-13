import Lean.Data.Json

/-!
The specification first filters the entire input, then keeps the *last*
reading of each run by looking one element ahead. The executable oracle
keeps the *first* reading of each run, skipping invalid bytes in place.
The equivalence theorem is independent of the instruction interpreter.
-/
namespace Sensor

def valid (x : Nat) : Bool := decide (1 ≤ x ∧ x ≤ 127)

def collapse : List Nat → List Nat
  | [] => []
  | [x] => [x]
  | x :: y :: tail =>
    if x = y then collapse (y :: tail) else x :: collapse (y :: tail)

def spec (xs : List Nat) := collapse (xs.filter valid)

private def skip (previous : Option Nat) : List Nat → List Nat
  | [] => []
  | x :: tail => if previous = some x then tail else x :: tail

private theorem head (x : Nat) (xs : List Nat) :
    ∃ tail, collapse (x :: xs) = x :: tail := by
  induction xs generalizing x with
  | nil => exact ⟨[], rfl⟩
  | cons y ys ih =>
    by_cases h : x = y
    · subst y
      rw [collapse, if_pos rfl]
      exact ih x
    · exact ⟨collapse (y :: ys), by simp [collapse, h]⟩

private theorem cons (x : Nat) (xs : List Nat) :
    collapse (x :: xs) = x :: skip (some x) (collapse xs) := by
  cases xs with
  | nil => rfl
  | cons y ys =>
    obtain ⟨tail, ht⟩ := head y ys
    rw [collapse, ht]
    by_cases h : x = y <;> simp [skip, h]

private def remaining (prev : Option Nat) (xs : List Nat) := skip prev (spec xs)

private theorem step (prev : Option Nat) (x : Nat) (xs : List Nat) :
    remaining prev (x :: xs) =
      if valid x ∧ prev ≠ some x then x :: remaining (some x) xs else remaining prev xs := by
  by_cases h : valid x
  · simp only [remaining, spec, List.filter_cons, h, if_true, cons, skip]
    by_cases p : prev = some x <;> simp [p]
  · simp [remaining, spec, h]

/-- Accepted readings have the right range, with no adjacent duplicates.
The previous reading persists even across runs of invalid inputs. -/
def canonical (prev : Option Nat) : List Nat → Prop
  | [] => True
  | x :: xs => (1 ≤ x ∧ x ≤ 127) ∧ prev ≠ some x ∧ canonical (some x) xs

private theorem normal (prev : Option Nat) (xs : List Nat) :
    canonical prev (remaining prev xs) := by
  induction xs generalizing prev with
  | nil => trivial
  | cons x xs ih =>
    rw [step]
    split
    · next h => exact ⟨of_decide_eq_true h.1, h.2, ih _⟩
    · exact ih _

private theorem untouched (prev : Option Nat) (xs : List Nat) (h : canonical prev xs) :
    remaining prev xs = xs := by
  induction xs generalizing prev with
  | nil => rfl
  | cons x xs ih =>
    rw [step, if_pos ⟨decide_eq_true h.1, h.2.1⟩, ih _ h.2.2]

private theorem initial (xs : List Nat) : remaining none xs = spec xs := by
  unfold remaining
  cases spec xs <;> rfl

theorem readings (xs : List Nat) : canonical none (spec xs) := by
  rw [← initial]
  exact normal _ _

theorem idempotent (xs : List Nat) : spec (spec xs) = spec xs := by
  rw [← initial (spec xs)]
  exact untouched _ _ (readings xs)

/-- Single traversal, carrying the previous accepted reading, the output
in reverse, and a count of every discarded byte. -/
def scan (prev : Option Nat) (rev : List Nat) (dropped : Nat) : List Nat → List Nat × Nat
  | [] => (rev.reverse, dropped)
  | x :: xs =>
    if valid x ∧ prev ≠ some x then scan (some x) (x :: rev) dropped xs
    else scan prev rev (dropped + 1) xs

private theorem invariant (prev : Option Nat) (rev : List Nat) (dropped : Nat) (xs : List Nat) :
    let r := scan prev rev dropped xs
    r.1 = rev.reverse ++ remaining prev xs ∧
    r.1.length + r.2 = rev.length + dropped + xs.length := by
  induction xs generalizing prev rev dropped with
  | nil => simp [scan, remaining, spec, collapse, skip]
  | cons x xs ih =>
    simp only [scan, step, List.length_cons]
    split
    · have h := ih (some x) (x :: rev) dropped
      simp only [List.reverse_cons, List.append_assoc, List.singleton_append,
        List.length_cons] at h
      exact ⟨h.1, by rw [h.2]; omega⟩
    · have h := ih prev rev (dropped + 1)
      exact ⟨h.1, by rw [h.2]; omega⟩

def run (xs : List Nat) := scan none [] 0 xs

theorem one_pass (xs : List Nat) : (run xs).1 = spec xs := by
  simpa [run, initial] using (invariant none [] 0 xs).1

theorem accounting (xs : List Nat) : (run xs).1.length + (run xs).2 = xs.length := by
  simpa [run] using (invariant none [] 0 xs).2

def report (xs : List Nat) : List Nat × Nat :=
  let (kept, discarded) := run xs
  (kept ++ [discarded], kept.length)

theorem report_correct (xs : List Nat) :
    report xs = (spec xs ++ [xs.length - (spec xs).length], (spec xs).length) := by
  have h := accounting xs
  rw [one_pass] at h
  simp only [report, one_pass, show (run xs).2 = xs.length - (spec xs).length by omega]

open Lean (Json toJson)

def reply (s : String) : Except String Json := do
  let bytes ← (← (← Json.parse s).getArr?).toList.mapM Json.getNat?
  if bytes.any (· > 255) then throw "expected bytes"
  let (output, result) := report bytes
  return Json.mkObj [("output", toJson output), ("result", toJson result)]

end Sensor

def main : IO Unit := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    let json := match Sensor.reply line with
      | .ok j => j
      | .error message => Lean.Json.mkObj [("error", Lean.toJson message)]
    output.putStrLn json.compress
    output.flush
