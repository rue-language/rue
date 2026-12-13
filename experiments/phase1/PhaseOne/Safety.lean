import PhaseOne.Machine

namespace PhaseOne

variable {F K Op V R W : Type} {c : Checker F K Op} {m : Sem V R W Op}
    {fv : F → V → Prop} {fr : K → R → Prop} {Good : W → List R → Prop}
    {p : Region F K Op}

/-- A logical invariant indexed by the actual machine control point.
The exit postcondition refers to the declared interface. -/
def Valid (c : Checker F K Op) (fv : F → V → Prop) (fr : K → R → Prop)
    (Good : W → List R → Prop) (p : Region F K Op) (s : State V R W Op) : Prop :=
  Good s.world s.env.rights ∧
  match s.pc with
  | .atDest (.label i) => ∃ b, p[i]? = some b ∧ Env.Rel fv fr b.params s.env
  | .atDest (.exit k) => ∃ t, c.exits k t ∧ Env.Rel fv fr t s.env
  | .inside os term => ∃ t, c.body p term os t ∧ Env.Rel fv fr t s.env

theorem Laws.enter (law : Laws c m fv fr Good)
    {d : Destination} {t : Env F K} {e : Env V R} {w : W}
    (ok : c.accept p d t) (rel : Env.Rel fv fr t e) (hw : Good w e.rights) :
    Valid c fv fr Good p ⟨.atDest d,e,w⟩ := by
  refine ⟨hw, ?_⟩
  cases d with
  | exit k => exact ⟨t,ok,rel⟩
  | label i =>
    cases eq : p[i]? with
    | none => simp [Checker.accept, eq] at ok
    | some b => exact ⟨b,eq,law.fits rel (by simpa [Checker.accept,eq] using ok)⟩

/-- Progress and preservation for one step. Labels are looked up only
in the current region. A back edge uses no induction on the graph. -/
theorem Laws.step (law : Laws c m fv fr Good) (checked : c.check p)
    {s : State V R W Op} (inv : Valid c fv fr Good p s) :
    ∃ s', m.step (erase p) s = some s' ∧ Valid c fv fr Good p s' := by
  obtain ⟨pc,e,w⟩ := s
  cases pc with
  | atDest d =>
    cases d with
    | exit k => exact ⟨_, rfl, inv⟩
    | label i =>
      obtain ⟨hw,b,hb,rel⟩ := inv
      have mem := List.mem_of_getElem? hb
      have all := (Bool.and_eq_true_iff.mp checked).2
      exact ⟨⟨.inside b.body b.term,e,w⟩, by simp [Sem.step,erase,hb],
        hw,b.params,List.all_eq_true.mp all _ mem,rel⟩
  | inside os term =>
    obtain ⟨hw,t,ht,rel⟩ := inv
    cases os with
    | nil =>
      obtain ⟨d,t',e',next,ok,r,perm⟩ := term.sound (test := m.test)
        (guardOK := c.guardOK t) (accept := c.accept p) ht
        (fun _ h => law.guard rel h) rel
      exact ⟨_, by simp [Sem.step,next], law.enter ok r (law.perm hw perm)⟩
    | cons o os =>
      change c.body p term (o::os) t = true at ht
      cases eq : c.op o t with
      | none => simp [Checker.body,eq] at ht
      | some t' =>
        obtain ⟨e',w',next,r,g⟩ := law.op eq rel hw
        exact ⟨⟨.inside os term,e',w'⟩, by simp [Sem.step,next],
          g,t',by simpa [Checker.body,eq] using ht,r⟩

theorem Laws.safe (law : Laws c m fv fr Good) (checked : c.check p)
    (n : Nat) {s : State V R W Op} (inv : Valid c fv fr Good p s) :
    ∃ s', m.run (erase p) n s = some s' ∧ Valid c fv fr Good p s' := by
  induction n generalizing s with
  | zero => exact ⟨_,rfl,inv⟩
  | succ n ih =>
    obtain ⟨_,next,h⟩ := law.step checked inv
    obtain ⟨_,more,h'⟩ := ih h
    exact ⟨_,by rw [Sem.run,next]; exact more,h'⟩

theorem Laws.fromEntry (law : Laws c m fv fr Good) (checked : c.check p)
    (n : Nat) {b : Block F K Op} (first : p[0]? = some b) {e : Env V R} {w : W}
    (rel : Env.Rel fv fr b.params e) (hw : Good w e.rights) :
    ∃ s', m.run (erase p) n (start e w) = some s' ∧ Valid c fv fr Good p s' :=
  law.safe checked n ⟨hw,b,first,rel⟩

end PhaseOne
