import Rules
import Machine

/-!
Interpret a machine operator as either a branch predicate or an arithmetic
obligation. The arithmetic proof connects the obligation to the machine's
actual trap checks. Its hypotheses are local to an instruction. Establishing
that the incoming intervals and comparisons describe the operands at that
site is a separate dataflow problem.
-/
namespace RueDerive

open RuePolicy

def comparison : RueMachine.Op → Option Op
  | .lt => some .lt
  | .le => some .le
  | .gt => some .gt
  | .ge => some .ge
  | .eq => some .eq
  | .ne => some .ne
  | .add | .sub | .mul | .div | .rem => none

def arithmetic (op : RueMachine.Op) (a b : Interval) (facts : List Op) :
    Option Obligation :=
  match op with
  | .add => some (.range a ⟨0, maxWord - b.hi⟩)
  | .sub => some (.invariant .ge a b facts)
  | .mul => some (.range a ⟨0, maxWord / max b.hi 1⟩)
  | .div | .rem => some (.range b ⟨1, maxWord⟩)
  | .lt | .le | .gt | .ge | .eq | .ne => none

theorem binary_coverage (op : RueMachine.Op) (a b : Interval) (facts : List Op) :
    (arithmetic op a b facts).isSome = (comparison op).isNone := by
  cases op <;> rfl

def flipRel : Op → Op
  | .lt => .gt
  | .le => .ge
  | .gt => .lt
  | .ge => .le
  | .eq => .eq
  | .ne => .ne

def negateRel : Op → Op
  | .lt => .ge
  | .le => .gt
  | .gt => .le
  | .ge => .lt
  | .eq => .ne
  | .ne => .eq

theorem flipRel_sound (r : Op) (x y : Nat) :
    (flipRel r).holds y x ↔ r.holds x y := by
  cases r <;> simp [flipRel, Op.holds] <;> omega

theorem negateRel_sound (r : Op) (x y : Nat) :
    (negateRel r).holds x y ↔ ¬ r.holds x y := by
  cases r <;> simp [negateRel, Op.holds] <;> omega

/-- The nonzero branch of an actual machine comparison is exactly the
predicate chosen by the verifier. -/
theorem comparison_sound {op : RueMachine.Op} {r : Op}
    (test : comparison op = some r) (x y : Nat) (s : RueMachine.State) :
    ∃ z, RueMachine.binary op x y s = .ok z s ∧ z ≤ 1 ∧ (z ≠ 0 ↔ r.holds x y) := by
  cases op <;> simp [comparison] at test <;> subst r <;>
    simp [RueMachine.binary, RueMachine.bit, Pure.pure, EStateM.pure, Op.holds] <;>
    split <;> simp_all

/-- A disequality removes at most one endpoint. A general hole cannot
be represented by a single closed interval. -/
private def candidate (a : Interval) (r : Op) (b : Interval) : Interval :=
  match r with
  | .lt => if b.hi = 0 then a else ⟨a.lo, min a.hi (b.hi - 1)⟩
  | .le => ⟨a.lo, min a.hi b.hi⟩
  | .gt => ⟨max a.lo (b.lo + 1), a.hi⟩
  | .ge => ⟨max a.lo b.lo, a.hi⟩
  | .eq => ⟨max a.lo b.lo, min a.hi b.hi⟩
  | .ne =>
    if b.lo = b.hi then
      ⟨if a.lo = b.lo then a.lo + 1 else a.lo, if a.hi = b.hi then a.hi - 1 else a.hi⟩
    else a

/-- Conservative fallback for an impossible branch. Do not use an empty
interval or a wrapped endpoint as a proof of anything on that path. -/
def narrow (a : Interval) (r : Op) (b : Interval) : Interval :=
  let c := candidate a r b
  if c.valid then c else a

theorem narrow_valid {a : Interval} (r : Op) (b : Interval) (ha : a.valid = true) :
    (narrow a r b).valid = true := by
  simp only [narrow]
  split <;> assumption

theorem narrow_sound {a b : Interval} {r : Op} {x y : Nat} (hx : a.holds x)
    (hy : b.holds y) (test : r.holds x y) : (narrow a r b).holds x := by
  simp only [narrow]
  split
  · cases r <;> simp only [candidate, Interval.holds, Op.holds] at * <;>
      (repeat' split) <;> (try dsimp only) <;> omega
  · exact hx

/-- A passing arithmetic check excludes a trap and produces a word.
For division and remainder the lower bound applies to the *second*
operand. For products a zero upper bound is safe at every left operand. -/
theorem arithmetic_sound {op : RueMachine.Op} {a b : Interval} {facts : List Op}
    {o : Obligation} {x y : Nat}
    (derived : arithmetic op a b facts = some o) (ok : o.check = true)
    (ha : a.valid = true) (hb : b.valid = true)
    (hx : a.holds x) (hy : b.holds y)
    (known : ∀ p ∈ facts, p.holds x y) (s : RueMachine.State) :
    ∃ z, RueMachine.binary op x y s = .ok z s ∧ z ≤ maxWord := by
  have xWord := Nat.le_trans hx.2 (of_decide_eq_true ha).2
  cases op <;> simp only [arithmetic, Option.some.injEq, reduceCtorEq] at derived <;>
    first | contradiction | subst o
  case add =>
    have upper := (fits_sound ok hx).1.2
    have bound := (of_decide_eq_true hb).2
    have safe : x + y ≤ RueMachine.maxWord := by
      change x + y ≤ maxWord
      change x ≤ maxWord - b.hi at upper
      have := hy.2
      omega
    exact ⟨x + y, by rw [RueMachine.binary, RueMachine.checked, if_pos safe]; rfl, safe⟩
  case sub =>
    have safe : y ≤ x := relation_sound ok hx hy known
    exact ⟨x - y, by rw [RueMachine.binary, if_pos safe]; rfl,
      Nat.le_trans (Nat.sub_le x y) xWord⟩
  case mul =>
    have upper : x ≤ maxWord / max b.hi 1 := (fits_sound ok hx).1.2
    have safe : x * y ≤ RueMachine.maxWord :=
      Nat.le_trans (Nat.mul_le_mul_left x (Nat.le_trans hy.2 (Nat.le_max_left _ _)))
        ((Nat.le_div_iff_mul_le (by omega)).mp upper)
    exact ⟨x * y, by rw [RueMachine.binary, RueMachine.checked, if_pos safe]; rfl, safe⟩
  case div =>
    have safe : y ≠ 0 := Nat.ne_of_gt (fits_sound ok hy).1.1
    exact ⟨x / y, by rw [RueMachine.binary, if_neg safe]; rfl,
      Nat.le_trans (Nat.div_le_self x y) xWord⟩
  case rem =>
    have safe : y ≠ 0 := Nat.ne_of_gt (fits_sound ok hy).1.1
    exact ⟨x % y, by rw [RueMachine.binary, if_neg safe]; rfl,
      Nat.le_trans (Nat.mod_le x y) xWord⟩

/-- Both edges of a branch. The direction of the narrowed comparison is
determined by the concrete bit returned by the machine. -/
theorem guard_sound {op : RueMachine.Op} {r : Op} {a b : Interval}
    {x y z : Nat} {s t : RueMachine.State}
    (test : comparison op = some r) (ran : RueMachine.binary op x y s = .ok z t)
    (hx : a.holds x) (hy : b.holds y) :
    let used := if z = 0 then negateRel r else r
    used.holds x y ∧ (narrow a used b).holds x ∧ (narrow b (flipRel used) a).holds y := by
  obtain ⟨w, run, _, result⟩ := comparison_sound test x y s
  rw [ran] at run
  cases run
  let used := if z = 0 then negateRel r else r
  have fact : used.holds x y := by
    unfold used
    split
    · exact (negateRel_sound r x y).mpr (fun h => result.mpr h (by assumption))
    · exact result.mp (by assumption)
  exact ⟨fact, narrow_sound hx hy fact,
    narrow_sound hy hx ((flipRel_sound used x y).mpr fact)⟩

open RueMachine (step tick atom lookup erase)

/-- Once the inputs satisfy the static facts, any binary instruction
whose derived obligation passes will complete in one tick. This includes
comparisons, for which the obligation set is empty. The destination is
updated with a word, with no change to the heap or observable trace. -/
theorem binary_step {a b : Interval} {facts : List Op} {op : RueMachine.Op}
    {x y : Nat} {lhs rhs : String} {borrowX borrowY : Bool}
    (p : RueMachine.Program) (child : RueMachine.Block) (s : RueMachine.State) (d : String)
    (left : s.locals.lookup lhs = some ⟨.atom x, borrowX⟩)
    (right : s.locals.lookup rhs = some ⟨.atom y, borrowY⟩)
    (ha : a.valid = true) (hb : b.valid = true)
    (hx : a.holds x) (hy : b.holds y)
    (known : ∀ r ∈ facts, r.holds x y)
    (safe : ∀ o, arithmetic op a b facts = some o → o.check = true) :
    ∃ z, z ≤ maxWord ∧
      step p child (.bin d op lhs rhs) {s with fuel := s.fuel + 1} =
        .ok none {s with locals := (d, ⟨.atom z, false⟩) :: erase d s.locals} := by
  have run : ∃ z, RueMachine.binary op x y s = .ok z s ∧ z ≤ maxWord := by
    cases derived : arithmetic op a b facts with
    | some o => exact arithmetic_sound derived (safe o derived) ha hb hx hy known s
    | none =>
      have h := binary_coverage op a b facts
      cases test : comparison op with
      | none => simp [derived, test] at h
      | some r =>
        obtain ⟨z, result, bit, _⟩ := comparison_sound test x y s
        exact ⟨z, result, Nat.le_trans bit (by decide)⟩
  obtain ⟨z, result, bound⟩ := run
  refine ⟨z, bound, ?_⟩
  simp only [step, tick, atom, lookup, Bind.bind, EStateM.bind, get, getThe,
    MonadStateOf.get, EStateM.get, set, MonadStateOf.set, EStateM.set,
    Pure.pure, EStateM.pure, left, right, result]
  rfl

end RueDerive
