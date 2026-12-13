import PhaseOne.Edit
import PhaseOne.EdgeTrials
import PhaseOne.Join
import PhaseOne.Tree

namespace PhaseOne

namespace EdgeTrials

/-- Unaided maintenance submission for trials/maintain.md. -/
def maintained : Term :=
  .branch 1 ⟨1, ⟨[0,0],[0,1,2]⟩⟩ ⟨1, ⟨[0,0],[2,0,1]⟩⟩

def changedOrder : Term :=
  .branch 1 ⟨1, ⟨[0,0],[0,2,1]⟩⟩ ⟨1, ⟨[0,0],[2,1,0]⟩⟩

def newEntry (b : Bool) (x : UInt8) : Env (Bool ⊕ UInt8) Nat :=
  ⟨[.inr x,.inl b],[30,10,20]⟩

def accepts (t : Term) :=
  t.valid (fun i => i == 1) (fun d s => decide (d = .label 1 ∧ s = dst))
    ⟨[.byte,.bit],[(),(),()]⟩

theorem maintenance (b : Bool) (x : UInt8) :
    accepts maintained = true ∧ accepts changedOrder = true ∧
    maintained.transfer test (newEntry b x) = submitted.transfer test (entry b x) ∧
    (changedOrder.transfer test (newEntry true x)).map (·.2.rights) = some [30,20,10] := by
  cases b <;> exact ⟨by decide,by decide,rfl,rfl⟩

end EdgeTrials

namespace Lease

/-- A live divergent computation exchanges custody every trip.
After two trips it is at exactly its starting configuration. -/
def exchange : Region Ty Phase Op :=
  [⟨⟨[],[.live,.live]⟩,[],.go ⟨0,⟨[],[1,0]⟩⟩⟩]

def spin (x y : Bool) (w : World) : State V R World Op :=
  start ⟨[],[(x,.live),(y,.live)]⟩ w

theorem diverges (w : World) (n : Nat) :
    checker.check exchange = true ∧
    monitor.run (erase exchange) (4*n) (spin true false w) = some (spin true false w) ∧
    monitor.run (erase exchange) (4*n+2) (spin true false w) = some (spin false true w) := by
  have loop (x y : Bool) :
      monitor.run (erase exchange) (4*n) (spin x y w) = some (spin x y w) := by
    induction n with
    | zero => rfl
    | succ n ih => rw [Nat.mul_succ]; exact ih
  exact ⟨by decide,loop _ _,loop false true⟩

/-- Adversarial changes to entry, branch, ordinary, linear and return operands. -/
theorem attacks :
    let a : Args := ⟨[0,1],[]⟩
    let b : Args := ⟨[1,0],[]⟩
    let f : Term := .leave .success ⟨[0],[]⟩
    let g : Term := .leave .success ⟨[1],[]⟩
    let p : Term → Code Op := fun t => [([],t),([],f)]
    let q : Term → Code Op := fun t => [([],t),([],f),([],g)]
    Edit.validate (p g) [([],f),([],g)] [1,0] = false ∧
    Edit.validate (p (.go ⟨1,a⟩)) (p (.go ⟨1,b⟩)) [0,1] = false ∧
    Edit.validate (erase (program true false false true))
      (erase (program true false true false)) [0,1] = false ∧
    Edit.validate (q (.branch 0 ⟨1,a⟩ ⟨2,a⟩)) (q (.branch 1 ⟨1,a⟩ ⟨2,a⟩)) [0,1,2] = false ∧
    Edit.validate (p f) (p g) [0,1] = false := by decide

end Lease

namespace Tree

/-- Clone the cleanup guard so the release back edge has its own test.
The clone still branches to the original release and discard bodies. -/
def clone := program.set 12 ⟨drain,[.release],jump 14⟩ ++ [⟨drain,[.live],branchTo 12 13⟩]

def certify (p : Region Ty Stage Op) (ids : List Nat) :=
  checker.check p && Edit.validate code (erase p) ids

theorem repaired :
    certify clone (List.range 14 ++ [7]) = true ∧
    certify Challenges.exchanged (List.range 14) = false ∧
    certify Challenges.slotFirst (List.range 14) = false := by decide

/-- Transfer the exact specification, including the release order, to
every edit certified against this proven graph. No execution samples. -/
theorem reuse {p : Region Ty Stage Op} {ids : List Nat} (ok : certify p ids)
    (b : Budget) (t : Input) :
    ∃ n, (machine b).run (erase p) n (initial t) = some (finish (copy b t)) := by
  obtain ⟨n,h⟩ := simulation b t
  have valid := Edit.sound (Bool.and_eq_true_iff.mp ok).2
  have eq := valid.initial (machine b) n (cursor [(t,0)] []) []
  change (machine b).run code n (initial t) =
     ((machine b).run (erase p) n (initial t)).map _ at eq
  rw [h] at eq
  refine ⟨n,?_⟩
  obtain ⟨⟨pc,e,w⟩,run,exit⟩ := Option.map_eq_some_iff.mp eq.symm
  rw [run]
  cases v : copy b t with
  | mk out events =>
    rw [v] at exit
    cases out <;> cases pc with
    | inside => cases exit
    | atDest d =>
      cases d with
      | label => cases exit
      | exit k => exact congrArg some exit

end Tree
end PhaseOne
