import PhaseZero.Block

namespace PhaseZero

inductive Op where
  | start | stop | wait | park | wake
  | put (value : UInt8)
  | div (divisor : UInt8)
  deriving Repr, DecidableEq

abbrev Program := Block Op

inductive Access where
  | cpu | device | stopping
  deriving Repr, DecidableEq

structure Rights where
  access : Access
  parked : Bool
  deriving Repr, DecidableEq

def entry : Rights := ⟨.cpu, false⟩

/-- An instruction's complete public contract. No search or heap inspection. -/
def rule : Op → Rights → Option Rights
  | .wake, ⟨a, true⟩ => some ⟨a, false⟩
  | .park, ⟨a, false⟩ => some ⟨a, true⟩
  | .start, ⟨.cpu, false⟩ => some ⟨.device, false⟩
  | .stop, ⟨.device, false⟩ => some ⟨.stopping, false⟩
  | .wait, ⟨.device, false⟩ | .wait, ⟨.stopping, false⟩ => some entry
  | .put _, ⟨.cpu, false⟩ => some entry
  | .div d, ⟨.cpu, false⟩ => if d = 0 then none else some entry
  | _, _ => none

def awake (s : Rights) := !s.parked

def accepts (b : Program) : Bool := decide (b.check awake rule entry = some entry)

end PhaseZero
