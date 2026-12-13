import PhaseOne.Blocks

/-! First local interface task and a simultaneous back edge. -/
namespace PhaseOne.EdgeTrials

inductive Ty where
  | bit
  | byte
  deriving Repr, DecidableEq

def src : Env Ty Unit := ⟨[.bit,.byte], [(),(),()]⟩
def dst : Env Ty Unit := ⟨[.byte,.byte], [(),(),()]⟩

def passes (t : Term) :=
  t.valid (fun i => decide (src.values[i]? = some .bit))
    (fun d s => decide (d = .label 1 ∧ s = dst)) src

def test : Bool ⊕ UInt8 → Option Bool
  | .inl b => some b
  | .inr _ => none

def entry (flag : Bool) (x : UInt8) : Env (Bool ⊕ UInt8) Nat :=
  ⟨[.inl flag, .inr x], [10,20,30]⟩

/-- First submission, trials/edge.md. -/
def submitted : Term :=
  .branch 0 ⟨1, ⟨[1,1], [2,0,1]⟩⟩ ⟨1, ⟨[1,1], [1,2,0]⟩⟩

def edit (order : List Nat) : Term :=
  .branch 0 ⟨1, ⟨[1,1], [2,0,1]⟩⟩ ⟨1, ⟨[1,1], order⟩⟩

theorem policy (flag : Bool) (x : UInt8) :
    passes submitted = true ∧
    submitted.transfer test (entry flag x) =
      some (.label 1, ⟨[.inr x,.inr x], if flag then [30,10,20] else [20,30,10]⟩) := by
  cases flag <;> exact ⟨by decide, rfl⟩

theorem changed :
    passes (edit [2,0,1]) = true ∧
    (edit [2,0,1]).transfer test (entry false 42) ≠
      submitted.transfer test (entry false 42) := by decide

theorem rejected :
    passes (edit [1,1,0]) = false ∧
    passes (edit [1,2]) = false ∧
    passes (edit [1,2,3]) = false ∧
    passes (.go ⟨1, ⟨[0,1],[0,1,2]⟩⟩) = false ∧
    passes (.go ⟨1, ⟨[1,2],[0,1,2]⟩⟩) = false ∧
    passes (.go ⟨2, ⟨[1,1],[0,1,2]⟩⟩) = false := by decide

/-- Label 0 has one self edge that exchanges both pairs of parameters. -/
def loopBlock : Block Ty Unit Empty :=
  ⟨⟨[.byte,.byte],[(),()]⟩, [], .go ⟨0, ⟨[1,0],[1,0]⟩⟩⟩

theorem backEdge (a b : UInt8) (l r : Nat) :
    loopBlock.term.valid (fun _ => false)
      (fun d s => decide (d = .label 0 ∧ s = loopBlock.params)) loopBlock.params = true ∧
    loopBlock.term.transfer (fun _ => none) (⟨[a,b],[l,r]⟩ : Env UInt8 Nat) =
      some (.label 0, ⟨[b,a],[r,l]⟩) := by
  exact ⟨by decide, rfl⟩

end PhaseOne.EdgeTrials
