import PhaseOne.Lease

namespace PhaseOne.Lease

def finish : Block Ty Phase Op :=
  ⟨⟨[],[.live,.live]⟩,[.read,.release,.release,.recycle],.leave .success ⟨[0],[]⟩⟩

/-- True selects the left source. No other ordinary argument is live at finish. -/
def wire (a b : Bool) : Jump :=
  ⟨1,⟨[],[if a then 0 else 1,if b then 0 else 1]⟩⟩

def program (a b c d : Bool) : Region Ty Phase Op :=
  [⟨⟨[.bit],[.live,.live]⟩,[],.branch 0 (wire a b) (wire c d)⟩,finish]

def input (f : Bool) : Env V R := ⟨[.inl f],[(true,.live),(false,.live)]⟩

theorem validInput (a b c d f : Bool) (x y : UInt8) :
    Valid checker val right Good (program a b c d) (start (input f) ⟨x,y,[]⟩) :=
  ⟨by simp [Good,ledger,Ledger.stock,start,input],
   ⟨⟨[.bit],[.live,.live]⟩,[],.branch 0 (wire a b) (wire c d)⟩,
   rfl,.cons trivial .nil,.cons rfl (.cons rfl .nil)⟩

/-- Agreement, accounting and confinement after any number of steps,
including prefixes that end with a live lease or a receipt. -/
theorem checked {p : Region Ty Phase Op} {s : State V R World Op}
    (ok : checker.check p) (valid : Valid checker val right Good p s) (n : Nat) :
    ∃ u, monitor.run (erase p) n s = some u ∧ Valid checker val right Good p u ∧
      (ledger.counts u).Perm (ledger.counts s) ∧
      fast.run (erase p) n (s.project Prod.fst id) = some (u.project Prod.fst id) := by
  obtain ⟨u,run,h⟩ := laws.safe ok n valid
  obtain ⟨v,run',eq⟩ := laws.conserve accounts ok n valid
  rw [run] at run'
  cases run'
  exact ⟨u,run,h,eq,projection.run run⟩

/-- Observe the byte only at success with no rights and both keys retired.
Ignore retirement order. -/
def observe (a b c d f : Bool) (x y : UInt8) : Option UInt8 := do
  let s ← monitor.run (erase (program a b c d)) 8 (start (input f) ⟨x,y,[]⟩)
  match s.pc,s.env.values,s.env.rights with
  | .atDest (.exit .success),[.inr n],[] =>
    if s.world.retired.Perm [true,false] then some n else none
  | _,_,_ => none

theorem behavior (a b c d f : Bool) (x y : UInt8) :
    observe a b c d f x y =
    if (if f then a == b else c == d) then none
    else some (if (if f then a else c) then x else y) := by
  cases f <;> cases a <;> cases b <;> cases c <;> cases d <;> rfl

theorem accepts (a b c d : Bool) :
    checker.check (program a b c d) = true ↔ a ≠ b ∧ c ≠ d := by
  cases a <;> cases b <;> cases c <;> cases d <;> decide

theorem safety_iff (a b c d : Bool) (x y : UInt8) :
    checker.check (program a b c d) = true ↔ ∀ f, (observe a b c d f x y).isSome := by
  simp [accepts,behavior,Bool.forall_bool,and_comm]

theorem policy_iff (a b c d : Bool) :
    (∀ f x y, observe a b c d f x y = some (if f then x else y)) ↔
      (a,b,c,d) = (true,false,false,true) := by
  constructor
  · intro h
    have h1 := h true 10 20
    have h2 := h false 10 20
    rw [behavior] at h1 h2
    cases a <;> cases b <;> cases c <;> cases d <;> simp_all
  · intro h
    cases h
    intro f x y
    cases f <;> rfl

/-- Without the input invariant, an otherwise perfect block can refuse.
A raw interpreter that omits the check then silently retires L twice. -/
theorem forgedCapture :
    let code := erase (program true false false true)
    let s : State V R World Op := start ⟨[.inl true],[(true,.live),(true,.live)]⟩ ⟨10,20,[]⟩
    checker.check (program true false false true) = true ∧
      monitor.run code 8 s = none ∧
      (fast.run code 8 (s.project Prod.fst id)).map (·.world.retired) = some [true,true] := by
  decide

end PhaseOne.Lease
