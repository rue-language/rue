import PhaseZero.PacketTrial
import PhaseZero.SplitTrials
import PhaseZero.Batch

/-! Further falsifiers motivated by review of the abstraction boundary. -/
namespace PhaseZero.Regression
open Compose PacketTrial

/-- A call with the same pre- and post-rights can make a cached numeric
    summary stale. Replacing the provider must revalidate its bound. -/
def changed : Calls.Cmd := .seq listen (.op (.put 255))
def stale : Block Stage :=
  .seq (.one (.call changed)) (.one (.math (.one (.add 64))))

theorem invalidate :
    Calls.acceptsClosed listen = true ∧ Calls.acceptsClosed changed = true ∧
    bound listen = 127 ∧ bound changed = 255 ∧ check true 4 stale = none ∧
    stale.eval (watch fourReply) (some ∘ guardZero) ⟨[0,0,0,0],0⟩ = none ∧
    stale.run (bare fourReply) guardZero ⟨[0,0,0,0],0⟩ = ⟨[63,0,0,0],1⟩ := by decide +kernel

/-- The outer oracle is per committed sample. A call starts with a fresh
    local round of zero, even if the previous stage was another call. -/
def twoCalls : Block Stage := .seq (.one (.call listen)) (.one (.call listen))

def changing : Inputs := {fourReply with query :=
  fun _ => ⟨fun _ => false, fun r => some (if r == 0 then 4 else 80)⟩}

theorem snapshot :
    check true 1 twoCalls = some 127 ∧
    twoCalls.run (bare changing) guardZero ⟨[0],0⟩ = ⟨[2],0⟩ := by decide

/-- A semantic operand is already a byte. Checked literal formation
    would be a separate elaboration obligation in a surface language. -/
def literal (n : Nat) : Option UInt8 := if n < 256 then some n.toUInt8 else none

theorem literal_exact {n : Nat} {b : UInt8} (ok : literal n = some b) : b.toNat = n := by
  unfold literal at ok
  split at ok
  · rename_i h
    cases ok
    simp [Nat.toUInt8, Nat.mod_eq_of_lt h]
  · contradiction

example : (256 : UInt8) = 0 ∧ literal 256 = none ∧ literal 255 = some 255 := by decide

end PhaseZero.Regression
