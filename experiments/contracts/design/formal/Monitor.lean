import Lean.Data.Json

/-!
The objective is the largest upward change in percent between consecutive
valid samples. Invalid samples break adjacency. The two specifications
round at different points. This proof is about the algorithms on arbitrary
lists. The audit separately compares both Rue plans to this executable
definition over the domain in monitor.spec.
-/
namespace Monitor

def rise (a b : Nat) : Nat :=
  if 0 < a ∧ a < b ∧ b ≤ 100 then 100 * (b - a) / a else 0

def peak (previous : Nat) : List Nat → Nat
  | [] => 0
  | x :: tail => max (rise previous x) (peak x tail)

/-- Track a ratio with a 100% baseline and subtract the baseline only at
the end. Even if a previous sample is too large, a valid next sample can
never raise the baseline relative to that denominator. -/
def ratio (a b : Nat) : Nat :=
  if a ≠ 0 ∧ b ≤ 100 then 100 * b / a else 0

def scan (previous best : Nat) : List Nat → Nat
  | [] => best - 100
  | x :: tail => scan x (max best (ratio previous x)) tail

theorem adjacent (a b : Nat) : ratio a b - 100 = rise a b := by
  unfold ratio rise
  split
  · rename_i h
    split
    · rename_i up
      have eq : 100 * b = 100 * (b - a) + 100 * a := by omega
      rw [eq, Nat.add_mul_div_right _ _ up.1, Nat.add_sub_cancel]
    · apply Nat.sub_eq_zero_of_le
      exact (Nat.div_le_iff_le_mul (by omega : 0 < a)).mpr (by omega)
  · split <;> omega

theorem invariant (previous best : Nat) (xs : List Nat) :
    scan previous best xs = max (best - 100) (peak previous xs) := by
  induction xs generalizing previous best with
  | nil => simp [scan, peak]
  | cons x tail ih =>
    rw [scan, ih, peak, ← adjacent]
    omega

theorem equivalent (xs : List Nat) : scan 0 100 xs = peak 0 xs := by
  simp [invariant]

theorem bounded (previous : Nat) (xs : List Nat) : peak previous xs ≤ 9900 := by
  induction xs generalizing previous with
  | nil => simp [peak]
  | cons x tail ih =>
    rw [peak]
    refine Nat.max_le.mpr ⟨?_, ih x⟩
    unfold rise
    split
    · exact Nat.le_trans (Nat.div_le_self _ _) (by omega)
    · omega

def reply (line : String) : Except String Lean.Json := do
  let bytes ← (← (← Lean.Json.parse line).getArr?).toList.mapM Lean.Json.getNat?
  if bytes.any (· > 255) then throw "expected input bytes"
  return Lean.toJson (peak 0 bytes)

end Monitor

def main : IO Unit := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    match Monitor.reply line with
    | .ok n => output.putStrLn n.compress
    | .error msg => throw (IO.userError msg)
    output.flush
