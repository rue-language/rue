import RueData.Typing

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

end RueData
