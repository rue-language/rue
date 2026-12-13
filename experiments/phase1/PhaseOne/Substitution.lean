import PhaseOne.Safety

namespace PhaseOne

variable {F K Op : Type} {c : Checker F K Op} {p q : Region F K Op}

/-- Every outgoing dependency of a block is a parameter contract or a
published exit. No other body needs to be in the editor's view. -/
theorem Checker.locality (c : Checker F K Op)
    (same : p.map Block.params = q.map Block.params)
    (t : Term) (os : List Op) (s : Env F K) : c.body p t os s = c.body q t os s := by
  have agree : c.accept p = c.accept q := by
    funext d e
    cases d with
    | exit => rfl
    | label i =>
      have h := congrArg (fun xs => xs[i]?) same
      simp only [List.getElem?_map] at h
      unfold accept
      cases hp : p[i]? <;> cases hq : q[i]? <;> simp_all
  induction os generalizing s with
  | nil => simp [body,agree]
  | cons o os ih => simp only [body,funext ih]

/-- Replacing one open block with the same live-ins. Only the new body
is checked against the old interface, even if callers include itself.
No assumption that the replacement preserves behavior. -/
theorem Checker.replace (c : Checker F K Op) (before after : Region F K Op)
    (old new : Block F K Op) (same : old.params = new.params)
    (ok : c.check (before ++ old :: after))
    (localOK : c.body (before ++ old :: after) new.term new.body new.params) :
    c.check (before ++ new :: after) := by
  have signatures :
      (before ++ old :: after).map Block.params = (before ++ new :: after).map Block.params := by
    simp [same]
  have all := List.all_eq_true.mp (Bool.and_eq_true_iff.mp ok).2
  apply Bool.and_eq_true_iff.mpr
  refine ⟨by cases before <;> rfl, List.all_eq_true.mpr ?_⟩
  intro b member
  rw [← c.locality signatures]
  by_cases fresh : b = new
  · subst b; exact localOK
  · apply all
    simp [fresh] at member
    simp only [List.mem_append,List.mem_cons]
    exact member.imp_right Or.inr

end PhaseOne
