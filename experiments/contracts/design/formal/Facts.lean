import Derive

/-!
A valuation assigns a number to each immutable snapshot or projection.
A mutable operand can still have a known interval at comparison time,
but there is no stable path on which to record a fact about it.

These lemmas cover the transfer of path facts at a branch. They assume
incoming facts are true and the saved comparison describes the bit tested.
They do not assume the new bounds or directed relations are true.
-/
namespace RueDerive

open RuePolicy

abbrev Valuation := Path → Nat

def Operand.describes (a : Operand) (v : Valuation) (n : Nat) : Prop :=
  a.bounds.holds n ∧ ∀ p, a.path = some p → v p = n

def Facts.holds (s : Facts) (v : Valuation) : Prop :=
  (∀ p i, (p,i) ∈ s.bounds → i.holds (v p)) ∧
  (∀ p q r, ((p,q),r) ∈ s.relations → r.holds (v p) (v q))

variable {s : Facts} {v : Valuation} {a b : Operand} {x y : Nat} {r : Op}

theorem Facts.refine_sound (valid : s.holds v) (ha : a.describes v x) :
    (s.refine a).describes v x := by
  refine ⟨?_, ha.2⟩
  simp only [refine]
  cases p : a.path with
  | none => exact ha.1
  | some key =>
    simp only [Option.bind_some]
    cases h : s.bounds.lookup key with
    | none => exact ha.1
    | some i =>
      have mem : (key,i) ∈ s.bounds := by
        obtain ⟨_, _, equal, _⟩ := List.lookup_eq_some_iff.mp h
        simp [equal]
      rw [← ha.2 key p]
      exact valid.1 key i mem

theorem Facts.record_sound {p q : Path} (valid : s.holds v) (fact : r.holds (v p) (v q)) :
    (s.record p r q).holds v := by
  refine ⟨valid.1, ?_⟩
  intro u w op member
  simp only [record, List.mem_cons, Prod.mk.injEq] at member
  rcases member with ⟨⟨rfl, rfl⟩, rfl⟩ | ⟨⟨rfl, rfl⟩, rfl⟩ | old
  · exact fact
  · exact (flipRel_sound _ _ _).mpr fact
  · exact valid.2 _ _ _ old

theorem Facts.limit_sound (valid : s.holds v) (ha : a.describes v x)
    (hb : b.describes v y) (fact : r.holds x y) :
    (s.limit a r b).holds v := by
  unfold limit
  cases p : a.path with
  | none => exact valid
  | some key =>
    refine ⟨?_, valid.2⟩
    intro q i mem
    rcases List.mem_cons.mp mem with eq | old
    · cases eq
      rw [ha.2 key p]
      exact narrow_sound ha.1 hb.1 fact
    · exact valid.1 _ _ old

theorem Facts.assume_sound {slot : String} {g : Guard} {positive : Bool}
    (valid : s.holds v) (saved : s.tests.lookup slot = some g)
    (ha : g.lhs.describes v x) (hb : g.rhs.describes v y)
    (outcome : positive = true ↔ g.rel.holds x y) :
    (s.assume slot positive).holds v := by
  let op := if positive then g.rel else negateRel g.rel
  have fact : op.holds x y := by
    unfold op
    split
    · exact outcome.mp (by assumption)
    · rename_i no
      exact (negateRel_sound _ _ _).mpr (fun h => no (outcome.mpr h))
  have left := refine_sound valid ha
  have right := refine_sound valid hb
  have one := limit_sound valid left right fact
  have both := limit_sound one right left ((flipRel_sound _ _ _).mpr fact)
  simp only [assume, saved, Id.run]
  cases pa : (s.refine g.lhs).path <;> cases pb : (s.refine g.rhs).path <;>
    first | exact both | exact record_sound both (by rw [left.2 _ pa, right.2 _ pb]; exact fact)

theorem Facts.known_sound (valid : s.holds v) (ha : a.describes v x)
    (hb : b.describes v y) (used : r ∈ s.known a b) : r.holds x y := by
  cases pa : a.path <;> cases pb : b.path <;>
    simp only [known, pa, pb, List.mem_eraseDups, List.not_mem_nil] at used <;> try contradiction
  rename_i p q
  rw [← ha.2 p pa, ← hb.2 q pb]
  have directed : ∀ op ∈ s.relations.filterMap
      (fun (key,t) => if key == (p,q) then some t else none), op.holds (v p) (v q) := by
    intro op mem
    obtain ⟨⟨⟨u,w⟩,t⟩, entry, eq⟩ := List.mem_filterMap.mp mem
    simp at eq
    rcases eq with ⟨⟨rfl, rfl⟩, rfl⟩
    exact valid.2 _ _ _ entry
  split at used
  · rename_i eq
    rcases List.mem_cons.mp used with h | old
    · simp [Op.holds, h, eq_of_beq eq]
    · exact directed r old
  · exact directed r used

/-- An actual comparison selects the corresponding environment. A stale
condition bit would be unsound here. Context.binary never saves a guard for
a comparison destination written by any assignment in the function. -/
theorem Facts.branch_sound {slot : String} {g : Guard} {k : RueMachine.Op}
    {st after : RueMachine.State} {bit : Nat}
    (valid : s.holds v) (saved : s.tests.lookup slot = some g)
    (ha : g.lhs.describes v x) (hb : g.rhs.describes v y)
    (test : comparison k = some g.rel) (ran : RueMachine.binary k x y st = .ok bit after) :
    (s.assume slot (bit != 0)).holds v := by
  obtain ⟨z, result, _, pos⟩ := comparison_sound test x y st
  rw [ran] at result
  cases result
  exact assume_sound valid saved ha hb (by simpa using pos)

/-- Unlike the generic arithmetic rule, the facts used by subtraction
are computed here. Only the interpretation of the incoming environment
and the two operands is required. -/
theorem Facts.arithmetic_safe {k : RueMachine.Op} {o : Obligation}
    (valid : s.holds v) (ha : a.describes v x) (hb : b.describes v y)
    (va : a.bounds.valid) (vb : b.bounds.valid)
    (site : arithmetic k a.bounds b.bounds (s.known a b) = some o)
    (accepted : o.check) (st : RueMachine.State) :
    ∃ z, RueMachine.binary k x y st = .ok z st ∧ z ≤ maxWord :=
  arithmetic_sound site accepted va vb ha.1 hb.1 (fun _ h => known_sound valid ha hb h) st

end RueDerive
