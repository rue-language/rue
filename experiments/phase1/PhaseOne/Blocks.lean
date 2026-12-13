import PhaseOne.Edge

/-! A label is a position in the current region's block table. A basic
block has one parameter environment, a straight line of instructions and
one terminator. The successor receives a new environment. Instructions
and parameter descriptions are parameters of this syntax. -/
namespace PhaseOne

inductive Outcome where
  | success
  | failure
  deriving Repr, DecidableEq

inductive Term where
  | go (edge : Jump)
  | branch (condition : Nat) (yes no : Jump)
  | leave (outcome : Outcome) (args : Args)
  deriving Repr, DecidableEq

structure Block (F K Op : Type) where
  params : Env F K
  body : List Op
  term : Term
  deriving Repr, DecidableEq

abbrev Region (F K Op : Type) := List (Block F K Op)

inductive Destination where
  | label (pc : Nat)
  | exit (outcome : Outcome)
  deriving Repr, DecidableEq

variable {F K Op V R : Type}

def Jump.route (j : Jump) := (Destination.label j.target, j.args)

/-- Refusal here means a missing or ill-typed branch operand. -/
def Term.select (test : V → Option Bool) (s : Env V R) : Term → Option (Destination × Args)
  | .go edge => some edge.route
  | .branch i yes no => do
    let x ← s.values[i]?
    let flag ← test x
    return (if flag then yes else no).route
  | .leave k args => some (.exit k, args)

/-- All successors are checked. The branch itself takes only one edge. -/
def Term.check (guardOK : Nat → Bool) (edgeOK : Destination → Args → Bool) : Term → Bool
  | .go edge => edgeOK (.label edge.target) edge.args
  | .branch i yes no =>
    guardOK i && edgeOK (.label yes.target) yes.args && edgeOK (.label no.target) no.args
  | .leave k args => edgeOK (.exit k) args

theorem Term.selected {test : V → Option Bool} {s : Env V R} {guardOK : Nat → Bool}
    {edgeOK : Destination → Args → Bool} (term : Term)
    (ok : term.check guardOK edgeOK)
    (safe : ∀ i, guardOK i → ∃ x b, s.values[i]? = some x ∧ test x = some b) :
    ∃ d a, term.select test s = some (d, a) ∧ edgeOK d a := by
  cases term with
  | go j => exact ⟨_, _, rfl, ok⟩
  | leave k args => exact ⟨_, _, rfl, ok⟩
  | branch i yes no =>
    simp only [check, Bool.and_eq_true] at ok
    obtain ⟨x,b,hx,hb⟩ := safe i ok.1.1
    cases b
    · exact ⟨_, _, by simp [select, hx, hb, Jump.route], ok.2⟩
    · exact ⟨_, _, by simp [select, hx, hb, Jump.route], ok.1.2⟩

/-- A branch rewrite on an open exit. Negation applies to the already
computed bit, leaving the computation that produced it untouched. -/
theorem Term.invert {A : Type} (test : V → Option Bool) (s : Env V R) (i : Nat)
    (yes no : Jump) (next : Destination × Args → Option A) :
    ((Term.branch i no yes).select (fun v => (test v).map (!·)) s).bind next =
    ((Term.branch i yes no).select test s).bind next := by
  cases h : s.values[i]? with
  | none => simp [select, h]
  | some x =>
    cases e : test x with
    | none => simp [select, h, e]
    | some b => cases b <;> simp [select, h, e]

/-- Route into a block or a named exit. The static pass retains the
resource permutation test. Checked execution can omit it. -/
def Term.transfer (test : V → Option Bool) (s : Env V R) (term : Term) :
    Option (Destination × Env V R) := do
  let (d, a) ← term.select test s
  return (d, ← a.bind s)

/-- Each edge has to satisfy the destination's *whole* entry contract.
It may constrain identities jointly or require particular facts. -/
def Term.valid (guardOK : Nat → Bool) (accept : Destination → Env F K → Bool)
    (s : Env F K) (term : Term) : Bool :=
  term.check guardOK (fun d a => (a.check s).any (accept d))

/-- If the source facts hold and the guard test is justified, one
accepted edge is taken. Parameter binding preserves the pointwise
facts in destination order and every linear identity, even on a back
edge. This lemma concerns a terminator, not evaluation of the body. -/
theorem Term.sound {fv : F → V → Prop} {fr : K → R → Prop}
    {s : Env F K} {w : Env V R} {guardOK : Nat → Bool}
    {accept : Destination → Env F K → Bool} {test : V → Option Bool} (term : Term)
    (ok : term.valid guardOK accept s)
    (safe : ∀ i, guardOK i → ∃ x b, w.values[i]? = some x ∧ test x = some b)
    (rel : Env.Rel fv fr s w) :
    ∃ d t w', term.transfer test w = some (d,w') ∧ accept d t ∧
      Env.Rel fv fr t w' ∧ w'.rights.Perm w.rights := by
  unfold valid at ok
  obtain ⟨d, a, selected, good⟩ := term.selected ok safe
  cases eq : a.check s with
  | none => simp [eq] at good
  | some t =>
    obtain ⟨w', bound, match', stock⟩ := Args.sound eq rel
    exact ⟨d, t, w', by simp [transfer, selected, bound], by simpa [eq] using good,
      match', stock⟩

end PhaseOne
