import PhaseZero.Views

/-!
A finite research probe for the two jumps in task.md. No Rue syntax or
general SSA checker. Fix two independent input bytes and the entire lease
context. Observe refusal or the byte returned after successful recycling.
Inspect all sixteen edits that can choose any input in each argument slot.
-/
namespace RueJoinProbe
open PhaseZero.Views

def input : Storage.Ptr := ⟨4,0⟩
def initialBook := initial input 2

-- True selects the left lease, false the right.
def lease (left : Bool) : Lease :=
  let i := if left then 0 else 1
  ⟨i,⟨input,i,1⟩⟩

def ledger : Book := ⟨input,2,none,2,[lease false, lease true]⟩

theorem issued :
    check initialBook [.take 1, .take 1, .close] = some ledger := by decide

abbrev Edge := Bool × Bool
abbrev Plan := Edge × Edge

def jump (p : Plan) (flag : Bool) : Edge := if flag then p.1 else p.2

def finish (x y : UInt8) (e : Edge) : Option UInt8 := do
  let v ← read ledger [x,y] (lease e.1) 0
  let _ ← check ledger [.drop (lease e.1), .drop (lease e.2), .recycle []]
  return v

def target (x y : UInt8) (flag : Bool) := if flag then x else y

-- Both operands always have the right ordinary type. The joint check
-- additionally consumes each available lease once on the selected edge.
def balanced (e : Edge) := e.1 != e.2
def correct (flag : Bool) (e : Edge) := balanced e && e.1 == flag

theorem observe (x y : UInt8) (e : Edge) :
    finish x y e = if balanced e then some (target x y e.1) else none := by
  obtain ⟨a,b⟩ := e
  cases a <;> cases b <;> rfl

theorem safety_iff (e : Edge) :
    balanced e = true ↔ ∀ x y, (finish x y e).isSome = true := by
  simp only [observe]
  cases balanced e <;> simp

/-- Checking against a policy for ALL inputs distinguishes even a swap
that happens to leave the result unchanged on equal bytes. -/
theorem policy_iff (flag : Bool) (e : Edge) :
    correct flag e = true ↔ ∀ x y, finish x y e = some (target x y flag) := by
  constructor
  · intro h x y
    simp [correct] at h
    rw [observe, if_pos h.1, h.2]
  · intro h
    specialize h 10 20
    obtain ⟨a,b⟩ := e
    cases flag <;> cases a <;> cases b <;> revert h <;> decide

def both (test : Bool → Edge → Bool) (p : Plan) :=
  test true (jump p true) && test false (jump p false)

/-- In this fragment, the two edge checks suffice for all possible runs. -/
theorem checked (p : Plan) :
    both correct p = true ↔
      ∀ flag x y, finish x y (jump p flag) = some (target x y flag) := by
  simp only [both, Bool.and_eq_true, policy_iff]
  constructor
  · intro h flag
    cases flag
    · exact h.2
    · exact h.1
  · intro h
    exact ⟨h true,h false⟩

def plans : List Plan :=
  let args := [true,false].flatMap fun a => [true,false].map fun b => (a,b)
  args.flatMap fun a => args.map fun b => (a,b)

def original : Plan := ((true,false),(false,true))
def constantLeft : Plan := (original.1,original.1)

theorem counts :
    plans.length = 16 ∧ plans.Nodup ∧
    (plans.filter (both fun _ => balanced)).length = 4 ∧
    plans.filter (both correct) = [original] := by decide

theorem counterexamples :
    finish 10 20 (true,true) = none ∧
    both (fun _ => balanced) constantLeft = true ∧
    finish 10 20 (jump original false) = some 20 ∧
    finish 10 20 (jump constantLeft false) = some 10 := by decide

/-- A tiny code transformation. The fragment has an open exit. Swap the
edge descriptions and negate the already computed condition. The exit
can observe argument order, reject, log effects, etc. It receives exactly
the same pair once. The proof never needs to inspect its definition. -/
def swapEdges (p : Plan) : Plan := (p.2,p.1)

theorem invert {α : Type} (p : Plan) (flag : Bool) (exit : Edge → α) :
    exit (jump (swapEdges p) (!flag)) = exit (jump p flag) := by
  cases flag <;> rfl

theorem swapAlone :
    both (fun _ => balanced) (swapEdges original) = true ∧
    finish 10 20 (jump (swapEdges original) true) = some 20 ∧
    finish 10 20 (jump original true) = some 10 := by decide

-- Code can be reused. A live capture cannot be silently reused.
theorem repeated :
    let a := lease true
    let b := lease false
    check ledger [.drop a, .drop a] = none ∧
    (check ledger [.drop a, .drop b]).isSome = true := by decide

#print axioms checked
#print axioms safety_iff
#print axioms counts
#print axioms invert
#eval (plans.length, (plans.filter (both fun _ => balanced)).length, (plans.filter (both correct)).length)
end RueJoinProbe
