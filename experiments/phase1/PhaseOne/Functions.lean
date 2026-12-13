import PhaseOne.Machine

/-! Functional join points. A destination is a tail call with the entire
tuple and world. A body is a function of its continuation, with a fixed
lexical table. No mutable program counter, phi environment, or predecessor
parameter occurs in this interpretation. -/
namespace PhaseOne

variable {Op V R W A : Type}
abbrev Kont (V R W A : Type) := Destination → Env V R → W → Option A

namespace Sem

variable (m : Sem V R W Op)

def tailCall (k : Kont V R W A) (term : Term) :
    List Op → Env V R → W → Option A
  | [], e, w => do
    let (d,args) ← term.select m.test e
    k d (← args.bind e) w
  | o::os, e, w => do
    let (e',w') ← m.op o e w
    tailCall k term os e' w'

def dispatch (p : Code Op) (k : Kont V R W A) : Kont V R W A
  | .exit result, e, w => k (.exit result) e w
  | .label i, e, w => do
    let b ← p[i]?
    m.tailCall k b.2 b.1 e w

/-- Continue only at an actual boundary. -/
def resume (k : Kont V R W A) : State V R W Op → Option A
  | ⟨.atDest d,e,w⟩ => k d e w
  | _ => none

/-- One block costs a fetch, the instructions, and a transfer. A
missing label still gets a fetch so that refusal is observable. -/
def cost (p : Code Op) : Destination → Nat
  | .exit _ => 0
  | .label i => ((p[i]?).map (·.1.length) |>.getD 0) + 2

def boundary (p : Code Op) (k : Kont V R W A) : Kont V R W A :=
  fun d e w => (m.run p (cost p d) ⟨.atDest d,e,w⟩).bind (resume k)

theorem tailCall_eq (p : Code Op) (os : List Op) (t : Term) (k : Kont V R W A)
    (e : Env V R) (w : W) :
    m.tailCall k t os e w =
      (m.run p (os.length + 1) ⟨.inside os t,e,w⟩).bind (resume k) := by
  induction os generalizing e w with
  | nil =>
    simp only [tailCall,List.length_nil,run,step,Term.transfer,
      Bind.bind]
    cases t.select m.test e with
    | none => rfl
    | some da => cases h : da.2.bind e <;> simp [h,resume]
  | cons o os ih =>
    rw [tailCall,List.length_cons,run,step]
    cases h : m.op o e w with
    | none => rfl
    | some r => exact ih r.1 r.2

/-- Equality in either direction, including refusal, for arbitrary open
continuations observing the full exit, env and world. -/
theorem dispatch_eq (p : Code Op) (k : Kont V R W A) :
    m.dispatch p k = m.boundary p k := by
  funext d e w
  cases d with
  | exit _ => rfl
  | label i =>
    simp only [dispatch,boundary,cost,run,step]
    cases p[i]? with
    | none => rfl
    | some b => exact m.tailCall_eq p b.1 b.2 k e w

def repeatK (f : Kont V R W A → Kont V R W A) (k : Kont V R W A) :
    Nat → Kont V R W A
  | 0 => k
  | n+1 => f (repeatK f k n)

theorem joins (p : Code Op) (k : Kont V R W A) (visits : Nat) :
    repeatK (m.dispatch p) k visits = repeatK (m.boundary p) k visits := by
  rw [show m.dispatch p (A := A) = m.boundary p by exact funext (m.dispatch_eq p)]

end Sem
end PhaseOne
