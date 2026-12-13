import PhaseOne.Blocks

/-! A region is a lexical scope. Its labels are local, and block parameters
are the entire set of live-ins. The dynamic machine has no entry contracts.
W is the world (including any private state and event log). -/
namespace PhaseOne

structure Checker (F K Op : Type) where
  op : Op → Env F K → Option (Env F K)
  guardOK : Env F K → Nat → Bool
  fits : Env F K → Env F K → Bool -- actual, required
  exits : Outcome → Env F K → Bool

structure Sem (V R W Op : Type) where
  op : Op → Env V R → W → Option (Env V R × W)
  test : V → Option Bool

inductive Control (Op : Type) where
  | atDest (d : Destination)
  | inside (todo : List Op) (term : Term)
  deriving Repr, DecidableEq

structure State (V R W Op : Type) where
  pc : Control Op
  env : Env V R
  world : W
  deriving Repr, DecidableEq

abbrev Code (Op : Type) := List (List Op × Term)

variable {F K Op V R W : Type}

def erase (p : Region F K Op) : Code Op := p.map fun b => (b.body,b.term)

def Checker.accept (c : Checker F K Op) (p : Region F K Op) :
    Destination → Env F K → Bool
  | .label i, s => p[i]?.any fun b => c.fits s b.params
  | .exit k, s => c.exits k s

def Checker.body (c : Checker F K Op) (p : Region F K Op) (term : Term) :
    List Op → Env F K → Bool
  | [], s => term.valid (c.guardOK s) (c.accept p) s
  | o :: os, s => (c.op o s).any (c.body p term os)

def Checker.check (c : Checker F K Op) (p : Region F K Op) : Bool :=
  !p.isEmpty && p.all fun b => c.body p b.term b.body b.params

def start (env : Env V R) (w : W) : State V R W Op := ⟨.atDest (.label 0), env, w⟩

/-- Exits absorb extra fuel. Only a refused transition returns none. -/
def Sem.step (m : Sem V R W Op) (p : Code Op) :
    State V R W Op → Option (State V R W Op)
  | ⟨.atDest (.exit k), e, w⟩ => some ⟨.atDest (.exit k), e, w⟩
  | ⟨.atDest (.label i), e, w⟩ => p[i]?.map fun b => ⟨.inside b.1 b.2,e,w⟩
  | ⟨.inside [] t, e, w⟩ =>
    (t.transfer m.test e).map fun r => ⟨.atDest r.1,r.2,w⟩
  | ⟨.inside (o::os) t, e, w⟩ =>
    (m.op o e w).map fun r => ⟨.inside os t,r.1,r.2⟩

def Sem.run (m : Sem V R W Op) (p : Code Op) :
    Nat → State V R W Op → Option (State V R W Op)
  | 0, s => some s
  | n+1, s => (m.step p s).bind (m.run p n)

/-- The instruction-set proof obligations. Good can relate the *whole*
private world to the live rights, and must be independent of slot order. -/
structure Laws (c : Checker F K Op) (m : Sem V R W Op)
    (fv : F → V → Prop) (fr : K → R → Prop) (Good : W → List R → Prop) : Prop where
  perm : ∀ {w rs rs'}, Good w rs → rs'.Perm rs → Good w rs'
  op : ∀ {o s t e w}, c.op o s = some t → Env.Rel fv fr s e → Good w e.rights →
    ∃ e' w', m.op o e w = some (e',w') ∧ Env.Rel fv fr t e' ∧ Good w' e'.rights
  guard : ∀ {s e i}, Env.Rel fv fr s e → c.guardOK s i →
    ∃ x b, e.values[i]? = some x ∧ m.test x = some b
  fits : ∀ {s t e}, Env.Rel fv fr s e → c.fits s t → Env.Rel fv fr t e

end PhaseOne
