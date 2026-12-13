import PhaseZero.Flow

/-!
Lift separation from atomic writes to checked programs. Each task has a
private environment and log. We compare final heaps after the two serial
schedules. This is not a theorem about interleaved instructions, shared
devices or the order in which an outside observer sees the events.
-/
namespace PhaseZero.Parallel
open Storage Flow

/-- Try the cheap exact analysis first. Both establish the same contract. -/
def valid (b : Program) := accepts b || acceptsAll b

theorem simulation {b : Program} (ok : valid b = true)
    (p : Ptr) (f : Heap) (apart : f p.address = none) (e : Env) (v : Result) :
    monitor p e b (realize p f entry v) =
      some (realize p f entry (execute e b v)) := by
  rcases Bool.or_eq_true_iff.mp ok with h | h
  · exact safe b h p f apart e v
  · exact safeAll b h p f apart e v

/-- A complete task needs an entry grant for a live byte and returns the heap. -/
def task (p : Ptr) (e : Env) (b : Program) (h : Heap) : Option Heap := do
  let _ ← read h p
  let m ← monitor p e b {heap := h}
  return m.heap

private def without (h : Heap) (p : Ptr) : Heap :=
  fun a => if a = p.address then none else h a

private theorem split {h : Heap} {p : Ptr} {x : UInt8} (live : read h p = some x) :
    join (singleton p x) (without h p) = h := by
  funext a
  by_cases here : a = p.address
  · subst a
    simp [join, Storage.singleton, read_iff.mp live]
  · simp [join, Storage.singleton, Storage.empty, put, without, here]

theorem effect {b : Program} (ok : valid b = true) (e : Env)
    {h : Heap} {p : Ptr} {x : UInt8} (live : read h p = some x) :
    task p e b h = write h p (execute e b {byte := x}).byte := by
  have apart : without h p p.address = none := by simp [without]
  have run := simulation ok p (without h p) apart e {byte := x}
  have store := update p x (execute e b {byte := x}).byte (without h p) apart
  have initial : realize p (without h p) entry {byte := x} = {heap := h} := by
    simp [realize, split live, entry, Access.pending]
  rw [initial] at run
  rw [split live] at store
  simp [task, live, run, store, realize]

/-- Any successful monitored task, including a conditional cancellation
    followed by a shared wait, is a local action on its surrounding heap. -/
theorem locality {b : Program} (ok : valid b = true) (p : Ptr) (e : Env) :
    Storage.Local (task p e b) := by
  intro h h' f ran apart
  cases live : read h p with
  | none => simp [task, live] at ran
  | some x =>
    rw [effect ok e live] at ran
    rw [effect ok e (read_join live f)]
    exact write_local p _ ran apart

theorem independent {b c : Program} (left : valid b = true) (right : valid c = true)
    {p q : Ptr} {e d : Env} {l r l' r' : Heap} (apart : Disjoint l r)
    (x : task p e b l = some l') (y : task q d c r = some r') :
    (task p e b (join l r) >>= task q d c) = some (join l' r') ∧
    (task q d c (join l r) >>= task p e b) = some (join l' r') ∧ Disjoint l' r' :=
  commute (locality left p e) (locality right q d) apart x y

end PhaseZero.Parallel
