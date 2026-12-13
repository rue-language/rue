import Std

/-!
Executable judgments for Rue's design experiment.

The rule library is shared by two clients. Certification computes
obligations and effects from the typed program. PolicyWire separately
tests statements emitted by a frontend. Arithmetic results quantify over
values satisfying the incoming facts. Facts verifies branch transfers,
and Authority connects graph traversal to concrete call and output sites.
-/

namespace RuePolicy

def maxWord : Nat := 18446744073709551615

structure Interval where
  lo : Nat
  hi : Nat
  deriving Repr, DecidableEq

def Interval.valid (i : Interval) : Bool := decide (i.lo ≤ i.hi ∧ i.hi ≤ maxWord)

def Interval.holds (i : Interval) (x : Nat) : Prop := i.lo ≤ x ∧ x ≤ i.hi

/-- Introduction of a named refinement, including at a call or field boundary. -/
def fits (value target : Interval) : Bool :=
  value.valid && target.valid && decide (target.lo ≤ value.lo ∧ value.hi ≤ target.hi)

theorem fits_sound {value target : Interval} {x : Nat}
    (ok : fits value target = true) (hx : value.holds x) :
    target.holds x ∧ x ≤ maxWord := by
  simp only [fits, Interval.valid, Bool.and_eq_true, decide_eq_true_eq] at ok
  unfold Interval.holds at *
  omega

theorem fits_complete {value target : Interval}
    (hv : value.valid = true) (ht : target.valid = true)
    (safe : ∀ x, value.holds x → target.holds x) : fits value target = true := by
  have le := (of_decide_eq_true hv).1
  have l := (safe value.lo ⟨Nat.le_refl _, le⟩).1
  have r := (safe value.hi ⟨le, Nat.le_refl _⟩).2
  simp only [fits, hv, ht, Bool.and_eq_true, decide_eq_true_eq, l, r, and_self]

inductive Op where
  | lt | le | gt | ge | eq | ne
  deriving Repr, DecidableEq

def Op.holds (op : Op) (x y : Nat) : Prop :=
  match op with
  | .lt => x < y
  | .le => x ≤ y
  | .gt => x > y
  | .ge => x ≥ y
  | .eq => x = y
  | .ne => x ≠ y

/-- Compare every possible pair in the product of the closed intervals. -/
def separated (op : Op) (a b : Interval) : Bool :=
  match op with
  | .lt => decide (a.hi < b.lo)
  | .le => decide (a.hi ≤ b.lo)
  | .gt => decide (a.lo > b.hi)
  | .ge => decide (a.lo ≥ b.hi)
  | .eq => decide (a.lo = b.hi ∧ a.hi = b.lo)
  | .ne => decide (a.hi < b.lo ∨ b.hi < a.lo)

theorem separated_sound {op : Op} {a b : Interval} {x y : Nat}
    (ok : separated op a b = true) (hx : a.holds x) (hy : b.holds y) :
    op.holds x y := by
  unfold Interval.holds at *
  cases op <;> simp only [separated, Op.holds, decide_eq_true_eq] at * <;> omega

/-- Completeness for two independent intervals. Overlap refutes disequality
at the larger lower endpoint. All other cases need only the extreme pairs. -/
theorem separated_complete {op : Op} {a b : Interval}
    (ha : a.valid = true) (hb : b.valid = true)
    (safe : ∀ x y, a.holds x → b.holds y → op.holds x y) :
    separated op a b = true := by
  have la := (of_decide_eq_true ha).1
  have lb := (of_decide_eq_true hb).1
  have left := safe a.lo b.hi ⟨Nat.le_refl _, la⟩ ⟨lb, Nat.le_refl _⟩
  have right := safe a.hi b.lo ⟨la, Nat.le_refl _⟩ ⟨Nat.le_refl _, lb⟩
  cases op with
  | ne =>
    apply decide_eq_true
    by_cases h : a.hi < b.lo ∨ b.hi < a.lo
    · exact h
    · have bad := safe (max a.lo b.lo) (max a.lo b.lo)
        (by unfold Interval.holds; omega) (by unfold Interval.holds; omega)
      exact False.elim (bad rfl)
  | _ => simp only [separated, Op.holds, decide_eq_true_eq] at * <;> omega

/-- One directed path fact can suffice even if the intervals overlap. -/
def entails (known required : Op) : Bool :=
  match known, required with
  | .lt, .le | .lt, .ne | .gt, .ge | .gt, .ne | .eq, .le | .eq, .ge => true
  | p, q => decide (p = q)

theorem entails_sound {p q : Op} {x y : Nat}
    (ok : entails p q = true) (h : p.holds x y) : q.holds x y := by
  cases p <;> cases q <;> simp [entails, Op.holds] at * <;> omega

/-- Order and equality have just three cases. A single directed fact
proves a comparison exactly when it does so on the three sample pairs. -/
theorem entails_complete {p q : Op}
    (safe : ∀ x y, p.holds x y → q.holds x y) : entails p q = true := by
  have less := safe 0 1
  have same := safe 0 0
  have more := safe 1 0
  cases p <;> cases q <;> simp [Op.holds, entails] at less same more ⊢

/-- A sufficient test. This does not combine multiple facts, or combine
facts with intervals, to derive further comparisons. -/
def relation (op : Op) (a b : Interval) (facts : List Op) : Bool :=
  a.valid && b.valid && (separated op a b || facts.any (fun p => entails p op))

theorem relation_sound {op : Op} {a b : Interval} {facts : List Op} {x y : Nat}
    (ok : relation op a b facts = true) (hx : a.holds x) (hy : b.holds y)
    (evidence : ∀ p ∈ facts, p.holds x y) : op.holds x y := by
  simp only [relation, Bool.and_eq_true, Bool.or_eq_true, List.any_eq_true] at ok
  rcases ok.2 with ok | ⟨p, member, ok⟩
  · exact separated_sound ok hx hy
  · exact entails_sound ok (evidence p member)

inductive Obligation where
  | range (value target : Interval)
  | invariant (op : Op) (a b : Interval) (facts : List Op)

def Obligation.check : Obligation → Bool
  | .range value target => fits value target
  | .invariant op a b facts => relation op a b facts

/-- This predicate refers to concrete numbers, independently of the check. -/
def Obligation.sound : Obligation → Prop
  | .range value target =>
    ∀ x, value.holds x → target.holds x ∧ x ≤ maxWord
  | .invariant op a b facts =>
    ∀ x y, a.holds x → b.holds y → (∀ p ∈ facts, p.holds x y) → op.holds x y

/-- A declaration lists the distinct capabilities it may use. The list of
forwarded capabilities at a call must match the callee's signature in order. -/
structure Call where
  name : String
  forwarded : List String
  deriving Repr, DecidableEq

structure Decl where
  name : String
  modName : String
  exported : Bool
  grants : List String
  calls : List Call
  outputs : List String
  deriving Repr, DecidableEq

abbrev Graph := List Decl

def acceptsCall (g : Graph) (caller : Decl) (call : Call) : Bool :=
  decide (∃ callee ∈ g, callee.name = call.name ∧
    (callee.modName = caller.modName ∨ callee.exported = true) ∧
    call.forwarded = callee.grants ∧ callee.grants ⊆ caller.grants)

def acceptsDecl (g : Graph) (f : Decl) : Bool :=
  decide (f.grants.Nodup ∧ f.outputs ⊆ f.grants) && f.calls.all (acceptsCall g f)

def acceptsGraph (g : Graph) : Bool :=
  decide (g.map Decl.name).Nodup && g.all (acceptsDecl g)

def accepts (obligations : List Obligation) (g : Graph) : Bool :=
  obligations.all Obligation.check && acceptsGraph g

theorem obligations_sound {os : List Obligation} {g : Graph}
    (ok : accepts os g = true) {o : Obligation} (mem : o ∈ os) : o.sound := by
  have h := List.all_eq_true.mp (Bool.and_eq_true_iff.mp ok).1 o mem
  cases o with
  | range a b => exact fun _ hx => fits_sound h hx
  | invariant op a b facts => exact fun _ _ hx hy evidence => relation_sound h hx hy evidence

theorem unique_name {g : Graph} (ok : acceptsGraph g = true) {f h : Decl}
    (hf : f ∈ g) (hh : h ∈ g) (same : f.name = h.name) : f = h := by
  have nd := of_decide_eq_true (Bool.and_eq_true_iff.mp ok).1
  obtain ⟨i, hi, rfl⟩ := List.mem_iff_getElem.mp hf
  obtain ⟨j, hj, rfl⟩ := List.mem_iff_getElem.mp hh
  have h₁ : i < (g.map Decl.name).length := by simpa
  have h₂ : j < (g.map Decl.name).length := by simpa
  have eq : i = j := (List.getElem_inj (h₀ := h₁) (h₁ := h₂) nd).mp (by
    simpa only [List.getElem_map] using same)
  subst j
  rfl

theorem declared {g : Graph} (ok : acceptsGraph g = true) {f : Decl} (mem : f ∈ g) :
    f.outputs ⊆ f.grants ∧ ∀ c ∈ f.calls, ∃ h ∈ g, h.name = c.name ∧
      (h.modName = f.modName ∨ h.exported = true) ∧
      c.forwarded = h.grants ∧ h.grants ⊆ f.grants := by
  have h := List.all_eq_true.mp (Bool.and_eq_true_iff.mp ok).2 f mem
  simp only [acceptsDecl, acceptsCall, Bool.and_eq_true, decide_eq_true_eq, List.all_eq_true] at h
  exact ⟨h.1.2, h.2⟩

theorem delegation {g : Graph} (ok : acceptsGraph g = true) {f h : Decl}
    (hf : f ∈ g) (hh : h ∈ g) {c : Call} (site : c ∈ f.calls) (target : h.name = c.name) :
    (h.modName = f.modName ∨ h.exported = true) ∧
    c.forwarded = h.grants ∧ h.grants ⊆ f.grants := by
  obtain ⟨d, hd, name, checks⟩ := (declared ok hf).2 c site
  rwa [unique_name ok hd hh (name.trans target.symm)] at checks

/-- Paths follow the supplied call sites and names alone. They contain no
assumption about visibility, authority or whether a site is ever executed. -/
inductive Reach (g : Graph) (entry : Decl) : Decl → Prop
  | start (mem : entry ∈ g) : Reach g entry entry
  | step {f h : Decl} {c : Call} (path : Reach g entry f) (mem : h ∈ g)
      (site : c ∈ f.calls) (target : h.name = c.name) : Reach g entry h

theorem transitive {g : Graph} {entry h : Decl} (ok : acceptsGraph g = true)
    (path : Reach g entry h) : h ∈ g ∧ h.grants ⊆ entry.grants := by
  induction path with
  | start mem => exact ⟨mem, List.Subset.refl _⟩
  | step _ mem site target ih =>
    exact ⟨mem, List.Subset.trans (delegation ok ih.1 mem site target).2.2 ih.2⟩

theorem output_authorized {os : List Obligation} {g : Graph} {entry h : Decl}
    (ok : accepts os g = true) (path : Reach g entry h) : h.outputs ⊆ entry.grants := by
  have hg := (Bool.and_eq_true_iff.mp ok).2
  obtain ⟨mem, granted⟩ := transitive hg path
  exact List.Subset.trans (declared hg mem).1 granted

theorem no_output {os : List Obligation} {g : Graph} {entry h : Decl}
    (ok : accepts os g = true) (pureEntry : entry.grants = []) (path : Reach g entry h) :
    h.outputs = [] := by
  have auth := output_authorized ok path
  rw [pureEntry] at auth
  exact List.eq_nil_of_subset_nil auth

end RuePolicy
