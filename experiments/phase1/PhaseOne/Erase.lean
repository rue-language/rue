import PhaseOne.Safety

namespace PhaseOne

variable {Op V R W S X : Type}

def Env.project (r : R → S) (e : Env V R) : Env V S :=
  ⟨e.values,e.rights.map r⟩

def State.project (r : R → S) (f : W → X) (s : State V R W Op) : State V S X Op :=
  ⟨s.pc,s.env.project r,f s.world⟩

theorem gather_project (r : R → S) (rs : List R) (is : List Nat) :
    gather (rs.map r) is = (gather rs is).map (List.map r) := by
  induction is with
  | nil => rfl
  | cons i is ih =>
    simp only [gather,List.getElem?_map,ih]
    cases rs[i]? <;> cases gather rs is <;> rfl

theorem Term.project (t : Term) (test : V → Option Bool) (e : Env V R) (r : R → S) :
    t.transfer test (e.project r) =
      (t.transfer test e).map (fun p => (p.1,p.2.project r)) := by
  have he : t.select test (e.project r) = t.select test e := by cases t <;> rfl
  unfold transfer
  rw [he]
  cases t.select test e with
  | none => rfl
  | some p =>
    obtain ⟨d,a⟩ := p
    simp only [Args.bind, Env.project,gather_project, Option.bind_some, Bind.bind, Option.pure_def]
    cases gather e.values a.values <;> cases gather e.rights a.rights <;> rfl

/-- A cheaper instruction needs to agree only where the reference
instruction succeeds. This is deliberately one-way. -/
structure Projection (m : Sem V R W Op) (fast : Sem V S X Op) (r : R → S) (f : W → X) : Prop where
  test : m.test = fast.test
  instr : ∀ {o e w e' w'}, m.op o e w = some (e',w') →
    fast.op o (e.project r) (f w) = some (e'.project r,f w')

variable {m : Sem V R W Op} {fast : Sem V S X Op} {r : R → S} {f : W → X}
    {p : Code Op} {s u : State V R W Op}

theorem Projection.step (h : Projection m fast r f) (ok : m.step p s = some u) :
    fast.step p (s.project r f) = some (u.project r f) := by
  obtain ⟨pc,e,w⟩ := s
  cases pc with
  | atDest d =>
    cases d with
    | exit k => cases ok; rfl
    | label i =>
      simp only [Sem.step,Option.map_eq_some_iff] at ok
      obtain ⟨_,eq,rfl⟩ := ok
      simp [Sem.step,State.project,eq]
  | inside os t =>
    cases os with
    | nil =>
      simp only [Sem.step,Option.map_eq_some_iff] at ok
      obtain ⟨_,eq,rfl⟩ := ok
      simp [Sem.step,State.project,← h.test,Term.project,eq]
    | cons o os =>
      simp only [Sem.step,Option.map_eq_some_iff] at ok
      obtain ⟨⟨_,_⟩,eq,rfl⟩ := ok
      simp [Sem.step,State.project,h.instr eq]

theorem Projection.run (h : Projection m fast r f) {n : Nat} (ok : m.run p n s = some u) :
    fast.run p n (s.project r f) = some (u.project r f) := by
  induction n generalizing s with
  | zero => cases ok; rfl
  | succ n ih =>
    obtain ⟨_,next,more⟩ := Option.bind_eq_some_iff.mp ok
    rw [Sem.run,h.step next]
    exact ih more

/-- Local frame rule. Instructions can access only their own partition.
The frame may hold resources, but cannot share a mutable observation
channel with the active world. Disjointness of keys is an input premise
when interpreting this pair as a single exclusive resource store. -/
def Sem.framed (m : Sem V R W Op) (A : Type) : Sem V R (W × A) Op :=
  ⟨fun o e w => (m.op o e w.1).map fun u => (u.1,u.2,w.2),m.test⟩

theorem Sem.frame (m : Sem V R W Op) {A : Type} (a : A)
    {n : Nat} (ok : m.run p n s = some u) :
    (m.framed A).run p n (s.project id (·,a)) = some (u.project id (·,a)) := by
  have sim : Projection m (m.framed A) id (·,a) := by
    refine ⟨rfl,?_⟩
    intro o e w e' w' h
    have same (v : Env V R) : v.project id = v := by simp [Env.project]
    simp [framed,same,h]
  exact sim.run ok

end PhaseOne
