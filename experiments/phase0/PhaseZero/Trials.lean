import PhaseZero.Flow

/-! Blind first submissions. The two authors gave identical terms (also the
    suggested helper in the *different* maintenance task). See trials/. -/
namespace PhaseZero.Trials

def author (n : Nat) : Program :=
  .repeat n
    (.seq (.one .start)
      (.seq (.one .park)
        (.seq (.one .wake)
          (.branch
            (.seq (.one .stop)
              (.seq (.one .wait) (.one (.put 0))))
            (.seq (.one .wait) (.one (.div 2)))))))

def repair (n : Nat) : Program :=
  .repeat n
    (.seq (.one (.put 0))
    (.seq (.one .start)
    (.seq (.one .park)
    (.seq (.one .wake)
      (.branch
        (.seq (.one .stop) (.seq (.one .wait) (.one (.put 0))))
        (.seq (.one .wait) (.one (.div 2))))))))

/-- Independent policy on the input stream. There is no instruction
    interpreter here. Events in the specification are in forward order. -/
def expectedRound (clear : Bool) (e : Env) (v : Result) : Result :=
  let cancelled := e.stop v.round
  let fallback := if clear then 0 else v.byte
  let x := if cancelled then 0 else (e.reply v.round).getD fallback / 2
  let events : List Op :=
    (if clear then [.put 0] else []) ++ [.start, .park, .wake] ++
    (if cancelled then [.stop, .wait, .put 0] else [.wait, .div 2])
  ⟨x, v.round + 1, events.reverse ++ v.past⟩

def expected (clear : Bool) (e : Env) : Nat → Result → Result
  | 0, v => v
  | n+1, v => expected clear e n (expectedRound clear e v)

def submitted (clear : Bool) (n : Nat) : Program :=
  if clear then repair n else author n

theorem accepted (clear : Bool) (n : Nat) :
    accepts (submitted clear n) = true := by cases clear <;> rfl

private theorem one (clear : Bool) (e : Env) (v : Result) :
    execute e (submitted clear 1) v = expectedRound clear e v := by
  cases clear <;> cases h : e.stop v.round <;>
    simp [submitted, author, repair, execute, Block.run, Block.iterate, exec, h, expectedRound]

theorem behavior (clear : Bool) (e : Env) (n : Nat) (v : Result) :
    execute e (submitted clear n) v = expected clear e n v := by
  induction n generalizing v with
  | zero => cases clear <;> rfl
  | succ n ih =>
    have first : execute e (submitted clear (n+1)) v =
        execute e (submitted clear n) (execute e (submitted clear 1) v) := by
      cases clear <;> rfl
    rw [first, one, ih, expected]

/-- Cover the actual monitor, including all intermediate memory operations. -/
theorem endToEnd (clear : Bool) (e : Env) (n : Nat) (v : Result)
    (p : Storage.Ptr) (f : Storage.Heap) (apart : f p.address = none) :
    monitor p e (submitted clear n) (realize p f entry v) =
      some (realize p f entry (expected clear e n v)) := by
  rw [safe _ (accepted clear n) p f apart e v, behavior]

/-- A direct statement about the final byte alone, independent of any trace
    oracle. For n+1 rounds, only the last flag and reply matter. -/
theorem repaired_byte (e : Env) (n : Nat) (v : Result) :
    (execute e (repair (n+1)) v).byte =
      if e.stop (v.round + n) then 0 else (e.reply (v.round + n)).getD 0 / 2 := by
  change (execute e (submitted true (n+1)) v).byte = _
  rw [behavior]
  induction n generalizing v with
  | zero => rfl
  | succ n ih =>
    rw [expected, ih]
    simp only [expectedRound, Nat.add_right_comm v.round 1 n, Nat.add_assoc]

def absent : Env := ⟨fun _ => false, fun _ => none⟩

theorem counterexample :
    accepts (author 1) = true ∧
    (execute absent (author 1) ⟨2, 0, []⟩).byte = 1 ∧
    (execute absent (repair 1) ⟨2, 0, []⟩).byte = 0 := by decide

/-- Fresh first attempt after the join rule changed. Here the policy says
    to retain a late reply even when cancellation has been requested. -/
def refactor (n : Nat) : Program :=
  .repeat n
    (.seq (.one .start)
      (.seq (.one .park)
        (.seq (.one .wake)
          (.seq (.branch (.one .stop) .skip)
            (.seq (.one .wait) (.one (.div 2)))))))

theorem changed_rule (n : Nat) :
    accepts (refactor n) = false ∧ Flow.acceptsAll (refactor n) = true := by
  exact ⟨rfl, rfl⟩

def retainRound (e : Env) (v : Result) : Result :=
  let events : List Op := [.start, .park, .wake] ++
    (if e.stop v.round then [.stop] else []) ++ [.wait, .div 2]
  ⟨(e.reply v.round).getD v.byte / 2, v.round + 1, events.reverse ++ v.past⟩

def retain (e : Env) : Nat → Result → Result
  | 0, v => v
  | n+1, v => retain e n (retainRound e v)

theorem refactor_behavior (e : Env) (n : Nat) (v : Result) :
    execute e (refactor n) v = retain e n v := by
  have single (x : Result) : execute e (refactor 1) x = retainRound e x := by
    cases h : e.stop x.round <;>
      simp [refactor, execute, Block.run, Block.iterate, exec, h, retainRound]
  induction n generalizing v with
  | zero => rfl
  | succ n ih =>
    change execute e (refactor n) (execute e (refactor 1) v) = _
    rw [single, ih, retain]

theorem refactor_checked (e : Env) (n : Nat) (v : Result)
    (p : Storage.Ptr) (f : Storage.Heap) (apart : f p.address = none) :
    monitor p e (refactor n) (realize p f entry v) =
      some (realize p f entry (retain e n v)) := by
  rw [Flow.safeAll _ (changed_rule n).2 p f apart e v, refactor_behavior]

end PhaseZero.Trials
