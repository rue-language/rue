import RueData.Typing
import RueData.Eval

/-! Constructor/eliminator laws. These quantify over arbitrary declarations and
field lists, including nested ADTs. They refer to the same definitions called
by the evaluator, independent of the transport and the machine layout. -/
namespace RueData

theorem accepted_value {m : Member} {v : Value} (h : m.accepts (some v) = true) :
    m.ty = some v.ty ∧ (∀ x, v = .atom x → m.bound.holds x.n) := by
  cases v <;> simp_all [Member.accepts]

theorem fields_project {ms : List Member} {vs : List Value} {name : String} {m : Member}
    (valid : fieldsOk ms vs = true) (found : ms.find? (·.name == name) = some m) :
    ∃ v, getField name ms vs = some v ∧ m.accepts (some v) = true := by
  induction ms generalizing vs with
  | nil => simp at found
  | cons head tail ih =>
    cases vs with
    | nil => simp [fieldsOk] at valid
    | cons v vs =>
      simp [fieldsOk] at valid
      by_cases eq : head.name = name
      · simp [eq] at found
        subst m
        exact ⟨v, by simp [getField, eq], valid.1⟩
      · simp [eq] at found
        simpa [getField, Ne.symm eq] using ih valid.2 found

theorem record_projection {s : Schema} {name field : String} {d : Decl} {m : Member}
    {xs : List Value} {recVal : Value} (decl : getDecl s name = some d)
    (built : makeRecord s name xs = .ok recVal) (known : d.member field = some m) :
    ∃ v, project s recVal field = .ok v ∧
      m.ty = some v.ty ∧ (∀ x, v = .atom x → m.bound.holds x.n) := by
  simp [makeRecord, decl, Bind.bind, Except.bind, Pure.pure, Except.pure,
    throwThe, throw, MonadExceptOf.throw] at built
  split at built
  · contradiction
  rename_i ok
  simp at ok
  split at built
  · contradiction
  rename_i valid
  simp at valid
  injection built with eq
  subst recVal
  obtain ⟨v, atField, accepted⟩ := fields_project valid known
  refine ⟨v, ?_, accepted_value accepted⟩
  simp [project, decl, ok.1, atField, Pure.pure, Except.pure]

/-- A constructed variant cannot miss in an exhaustive match, even with a
different arm order. The selected tag carries the declaration's payload. -/
theorem variant_selection {s : Schema} {name tag : String} {d : Decl}
    {arms : List Arm} {payload : Option Value} {v : Value}
    (decl : getDecl s name = some d)
    (built : makeVariant s name tag payload = .ok v)
    (complete : exhaustive d arms = true) :
    v = .variant name tag payload ∧
      ∃ m a, d.member tag = some m ∧ m.accepts payload = true ∧
        lookupArm arms tag = some a ∧ a.tag = tag := by
  simp [makeVariant, decl, Bind.bind, Except.bind, Pure.pure, Except.pure,
    throwThe, throw, MonadExceptOf.throw] at built
  split at built
  · contradiction
  cases hm : d.member tag with
  | none => simp [hm] at built
  | some m =>
    simp [hm] at built
    split at built
    · contradiction
    rename_i valid
    simp at valid
    injection built with eq
    have memberName : m.name = tag := beq_iff_eq.mp (List.find?_some (p := fun item : Member => item.name == tag) hm)
    have selected := List.all_eq_true.mp complete m (List.mem_of_find?_eq_some hm)
    rw [memberName] at selected
    obtain ⟨a, ha⟩ := Option.isSome_iff_exists.mp selected
    exact ⟨eq.symm, m, a, rfl, valid, ha, beq_iff_eq.mp (List.find?_some (p := fun arm : Arm => arm.tag == tag) ha)⟩

/-- Restriction changes only permissions. Lookup still identifies exactly
the same binding. No uniqueness assumption about names is needed here. -/
theorem restrict_lookup (c : Context) (roots : List String) (x : String) :
    (c.restrict roots).locals.lookup x =
      if x ∈ roots then (c.locals.lookup x).map Local.readOnly else c.locals.lookup x := by
  rcases c with ⟨locals, bang, console⟩
  simp only [Context.restrict]
  induction locals with
  | nil => simp
  | cons head rest ih =>
    rcases head with ⟨key, slot⟩
    by_cases h : x = key
    · subst key
      split <;> simp_all
    · have ne : (x == key) = false := beq_eq_false_iff_ne.mpr h
      simpa [List.lookup_cons, ne] using ih

/-- Every borrowed root is read-only while checking every argument,
irrespective of its position or how many projections the borrow selects. -/
theorem reserve_shared {c : Context} {args : List Expr} {arg : Expr} {x : String} {slot : Local}
    (present : arg ∈ args) (root : arg.borrowRoot = some x)
    (localSlot : c.locals.lookup x = some slot) :
    (c.reserve args).locals.lookup x = some slot.readOnly := by
  have h := List.mem_filterMap.mpr ⟨arg, present, root⟩
  rw [Context.reserve, restrict_lookup, if_pos h, localSlot]
  rfl

/-- Independent mutable slots and owners retain their original permissions. -/
theorem reserve_other (c : Context) {args : List Expr} {x : String}
    (other : ∀ arg ∈ args, arg.borrowRoot ≠ some x) :
    (c.reserve args).locals.lookup x = c.locals.lookup x := by
  have h : x ∉ args.filterMap Expr.borrowRoot := by
    intro inArgs
    obtain ⟨arg, present, root⟩ := List.mem_filterMap.mp inArgs
    exact other arg present root
  rw [Context.reserve, restrict_lookup, if_neg h]

/-- The loan wrapper spends one tick and evaluates its place exactly once.
This equality includes arbitrary index effects, errors, output and fuel. -/
theorem loan_once (child : Expr → Run Datum) (s : State) {place : Expr} {x : String}
    (valid : (Expr.loan place).borrowRoot = some x) :
    evalArgument child (.loan place) {s with fuel := s.fuel + 1} = child place s := by
  simp only [evalArgument, valid, Option.isNone_some, Bool.false_eq_true, if_false]
  rfl

/-- All three write forms are rejected at a borrowed root. The result
does not depend on the type or effects of the write's operands. -/
theorem reserve_rejects_writes {c : Context} {args : List Expr} {arg : Expr} {x : String}
    {slot : Local} (present : arg ∈ args) (root : arg.borrowRoot = some x)
    (binding : c.locals.lookup x = some slot)
    (child : Context → Expr → Check Kind) (i e : Expr) :
    let check := checkStmt child (c.reserve args)
    (check (.assign x e)).isOk = false ∧
    (check (.push x e)).isOk = false ∧
    (check (.set x i e)).isOk = false := by
  have h := reserve_shared present root binding
  cases k : slot.kind <;>
    simp [checkStmt, checkBuffer, Context.find, h, Local.readOnly, k,
      Bind.bind, Except.bind, Pure.pure, Except.pure, throw, throwThe,
      MonadExceptOf.throw, Except.isOk, Except.toBool]

/-- Loan syntax cannot be used as an ordinary expression. In particular,
putting a loan under a block to disguise it as a call argument fails. -/
theorem loan_direct_only (p : Program) (c : Context) (depth : Nat) (place : Expr) (x : String) :
    (infer p depth c (.loan place)).isOk = false ∧
    (infer p depth c (.borrow x)).isOk = false := by
  cases depth <;> exact ⟨rfl, rfl⟩

/-- Once an argument reserves the root, no further nested call's reservation
can restore write access. The nested calls can borrow the same root again. -/
theorem reserve_nested {c : Context} {args : List Expr} {arg : Expr} {x : String}
    {slot : Local} (present : arg ∈ args) (root : arg.borrowRoot = some x)
    (binding : c.locals.lookup x = some slot) (calls : List (List Expr)) :
    (calls.foldl Context.reserve (c.reserve args)).locals.lookup x = some slot.readOnly := by
  have h := reserve_shared present root binding
  generalize c.reserve args = locked at h ⊢
  induction calls generalizing locked with
  | nil => exact h
  | cons args rest ih =>
    apply ih
    rw [Context.reserve, restrict_lookup, h]
    split
    · rcases slot with ⟨k, _⟩
      cases k <;> rfl
    · rfl

end RueData
