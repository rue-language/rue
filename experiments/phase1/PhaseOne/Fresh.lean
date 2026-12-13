import PhaseOne.Lease
import PhaseOne.Packet
import PhaseOne.Stored
import PhaseOne.Jobs
import PhaseOne.Tree

/-! Local SSA binders. Slot zero is newest. The old values must form an
unchanged suffix, so each old index shifts by the number of new binders.
Two slots may hold equal data. Rights and the world may change independently.
The scope ends at the terminator, which selects a new argument tuple. -/
namespace PhaseOne

section

variable {F K Op V R W : Type} {c : Checker F K Op} {m : Sem V R W Op}

def Checker.Fresh (c : Checker F K Op) : Prop :=
  ∀ {o s t}, c.op o s = some t → s.values <:+ t.values

def Sem.Fresh (m : Sem V R W Op) : Prop :=
  ∀ {o e w e' w'}, m.op o e w = some (e',w') → e.values <:+ e'.values

theorem Checker.Fresh.checkPrefix (fresh : c.Fresh) (ops : List Op) {s t : Env F K}
    (ok : ops.foldlM (fun a o => c.op o a) s = some t) : s.values <:+ t.values := by
  induction ops generalizing s with
  | nil => cases ok; exact List.suffix_rfl
  | cons o os ih =>
    rw [List.foldlM_cons] at ok
    obtain ⟨_,step,more⟩ := Option.bind_eq_some_iff.mp ok
    exact (fresh step).trans (ih more)

/-- Even an unchecked program retains every old binding on a successful
straight-line prefix. No claim of progress is needed here. -/
theorem Sem.Fresh.runPrefix (fresh : m.Fresh) (ops : List Op)
    {p : Code Op} {rest : List Op} {term : Term} {e : Env V R} {w : W}
    {u : State V R W Op}
    (run : m.run p ops.length ⟨.inside (ops ++ rest) term,e,w⟩ = some u) :
    u.pc = .inside rest term ∧ e.values <:+ u.env.values := by
  induction ops generalizing e w with
  | nil => cases run; exact ⟨rfl,List.suffix_rfl⟩
  | cons o os ih =>
    simp only [List.length_cons,List.cons_append,Sem.run,Sem.step,
      Option.bind_eq_some_iff,Option.map_eq_some_iff] at run
    obtain ⟨_,⟨⟨e',w'⟩,step,rfl⟩,more⟩ := run
    obtain ⟨pc,old⟩ := ih more
    exact ⟨pc,(fresh step).trans old⟩

/-- On an accepted prefix the checker and machine extend the scope by
the same number of slots. The residual body is still checked. -/
theorem Laws.freshPrefix {fv : F → V → Prop} {fr : K → R → Prop}
    {Good : W → List R → Prop} (law : Laws c m fv fr Good)
    (static : c.Fresh) (dynamic : m.Fresh) (ops : List Op)
    {p : Region F K Op} {rest : List Op} {term : Term}
    {s : Env F K} {e : Env V R} {w : W}
    (ok : c.body p term (ops ++ rest) s)
    (rel : Env.Rel fv fr s e) (good : Good w e.rights) :
    ∃ t e' w', ops.foldlM (fun a o => c.op o a) s = some t ∧
      m.run (erase p) ops.length ⟨.inside (ops ++ rest) term,e,w⟩ =
        some ⟨.inside rest term,e',w'⟩ ∧
      c.body p term rest t ∧ Env.Rel fv fr t e' ∧ Good w' e'.rights ∧
      s.values <:+ t.values ∧ e.values <:+ e'.values ∧
      t.values.length - s.values.length = e'.values.length - e.values.length := by
  induction ops generalizing s e w with
  | nil => exact ⟨s,e,w,rfl,rfl,ok,rel,good,List.suffix_rfl,List.suffix_rfl,by simp⟩
  | cons o os ih =>
    cases check : c.op o s with
    | none => simp [Checker.body,check] at ok
    | some u =>
      obtain ⟨v,z,step,r,g⟩ := law.op check rel good
      obtain ⟨t,e',w',fold,run,body,r',g',hs,he,_⟩ :=
        ih (by simpa [Checker.body,check] using ok) r g
      exact ⟨t,e',w',by simpa [List.foldlM_cons,check] using fold,
        by simpa [Sem.run,Sem.step,step] using run,body,r',g',
        (static check).trans hs,(dynamic step).trans he,by rw [rel.1.length,r'.1.length]⟩

end

namespace Lease

theorem freshChecker : checker.Fresh := by
  intro o s t ok
  simp only [checker,infer] at ok
  split at ok <;> cases ok <;> simp

theorem freshMonitor : monitor.Fresh := by
  intro o e w e' w' ok
  simp only [monitor,exec] at ok
  split at ok <;> (try split at ok) <;> cases ok <;> simp

theorem freshFast : fast.Fresh := by
  intro o e w e' w' ok
  simp only [fast,erased] at ok
  split at ok <;> cases ok <;> simp

end Lease

namespace Packet

theorem freshChecker (d : Budget) : (checker d).Fresh := by
  intro o s t ok
  simp only [checker,checkOp,Bind.bind,Pure.pure,Option.bind_eq_some_iff,Option.some.injEq] at ok
  obtain ⟨_,_,fs,step,_,_,rfl⟩ := ok
  cases o with
  | fetch | act => cases step; simp
  | put =>
    obtain ⟨x,_,step⟩ := Option.bind_eq_some_iff.mp step
    cases x <;> cases step <;> simp
  | «calc» =>
    obtain ⟨x,_,step⟩ := Option.bind_eq_some_iff.mp step
    cases x <;> try contradiction
    obtain ⟨_,_,step⟩ := Option.bind_eq_some_iff.mp step
    cases step
    simp

private theorem freshExecute {h : Host} {o : Op} {vs xs : List Val} {w w' : World}
    (ok : execute h vs w o = some (xs,w')) : vs <:+ xs := by
  cases o with
  | fetch | act => cases ok; simp
  | «calc» | put =>
    obtain ⟨x,_,ok⟩ := Option.bind_eq_some_iff.mp ok
    cases x <;> cases ok <;> simp

theorem freshMachine (a : Budget) (h : Host) : (machine a h).Fresh := by
  intro o e w e' w' ok
  simp only [machine,runOp,Bind.bind,Pure.pure,Option.bind_eq_some_iff] at ok
  obtain ⟨_,_,⟨xs,z⟩,step,_,_,eq⟩ := ok
  cases eq
  exact freshExecute step

theorem freshFast (h : Host) : (fast h).Fresh := by
  intro o e w e' w' ok
  simp only [fast,Bind.bind,Pure.pure,Option.bind_eq_some_iff] at ok
  obtain ⟨⟨xs,z⟩,step,eq⟩ := ok
  cases eq
  exact freshExecute step

end Packet

namespace Stored

theorem freshChecker (reserve : List Nat) : (checker reserve).Fresh := by
  intro o s t ok
  simp only [checker,checkOp,Bind.bind,Pure.pure,Option.bind_eq_some_iff] at ok
  obtain ⟨_,_,ok⟩ := ok
  split at ok
  · obtain ⟨_,step,eq⟩ := Option.bind_eq_some_iff.mp ok
    cases eq
    unfold infer at step
    split at step <;> (try split at step) <;> cases step <;> simp
  · contradiction

theorem freshMachine {A B S E : Type} (p : Provider A B S E) : (machine p).Fresh := by
  intro o e w e' w' ok
  simp only [machine,Bind.bind,Pure.pure,Option.bind_eq_some_iff] at ok
  obtain ⟨_,_,⟨xs,z⟩,step,eq⟩ := ok
  cases eq
  unfold perform at step
  split at step <;> first | cases step; simp | skip
  obtain ⟨x,_,step⟩ := Option.bind_eq_some_iff.mp step
  cases x <;> cases step <;> simp

end Stored

namespace Jobs

theorem freshChecker (g : Grants) : (checker g).Fresh := by
  intro o s t ok
  obtain ⟨_,_,rfl⟩ := Option.map_eq_some_iff.mp ok
  exact List.suffix_append _ _

theorem freshSem (g : Grants) (s : Sample) : (sem g s).Fresh := by
  intro o e w e' w' ok
  obtain ⟨_,_,eq⟩ := Option.map_eq_some_iff.mp ok
  cases eq
  exact List.suffix_append _ _

end Jobs

namespace Tree

theorem freshChecker : checker.Fresh := by
  intro o s t ok
  simp only [checker] at ok
  split at ok
  · rename_i h
    subst s
    cases ok
    cases o <;> simp [signature,flagged,build,raw,called,stopping,drain,failed]
  · contradiction

theorem freshMachine (b : Budget) : (machine b).Fresh := by
  intro o e w e' w' ok
  simp only [machine,perform] at ok
  split at ok <;> try contradiction
  all_goals
    split at ok <;> (try split at ok) <;> cases ok <;>
      simp [bit,cursor,change,unwinding,stoppingAt]

end Tree

namespace Overwrite

def checker : Checker Unit Unit Unit where
  op _ s := some s
  guardOK _ _ := false
  fits s t := decide (s = t)
  exits _ _ := true

def machine : Sem Bool Unit Unit Unit where
  op _ e w := some (⟨e.values.map (!·),e.rights⟩,w)
  test := some

/-- An instruction that negates every existing bit is type preserving.
Even unchanged static facts do not imply immutable runtime bindings. -/
theorem counterexample :
    Laws checker machine (fun _ _ => True) Eq (fun _ _ => True) ∧
    checker.Fresh ∧ ¬ machine.Fresh := by
  refine ⟨⟨fun _ _ => trivial,?_,?_,?_⟩,?_,?_⟩
  · intro o s t e w ok rel _
    cases ok
    refine ⟨_,_,rfl,⟨?_,rel.2⟩,trivial⟩
    suffices flip : ∀ {vs : List Unit} {xs : List Bool}, Aligned (fun _ _ => True) vs xs →
        Aligned (fun _ _ => True) vs (xs.map (!·)) from flip rel.1
    intro vs xs h
    induction h with
    | nil => exact .nil
    | cons _ _ ih => exact .cons trivial ih
  · intro s e i rel ok
    cases ok
  · intro s t e rel fits
    cases (of_decide_eq_true fits : s = t)
    exact rel
  · intro o s t ok
    cases ok
    exact List.suffix_rfl
  · intro fresh
    have h := fresh (o := ()) (e := ⟨[true],[]⟩) (w := ()) rfl
    cases h.eq_of_length rfl

end Overwrite

end PhaseOne
