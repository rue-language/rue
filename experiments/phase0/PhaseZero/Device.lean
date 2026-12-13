import PhaseZero.Interface
import PhaseZero.Storage

/-!
One outstanding device transfer into a single cell. The device may complete
even after being asked to stop. A wait is the point where the environment
guarantees quiescence and delivers any last write. It may take arbitrarily
long in reality. This model covers completed interactions only.

Two independently executable semantics share the external input. The first
monitors a physical store, an outstanding request and a suspension slot.
The second has a byte and observations only. Reverse logs are instrumentation.
-/
namespace PhaseZero
open Storage

structure Env where
  stop : Nat → Bool
  reply : Nat → Option UInt8

structure Machine where
  heap : Heap
  pending : Option Bool := none
  asleep : Bool := false
  round : Nat := 0
  past : List Op := []

structure Result where
  byte : UInt8
  round : Nat := 0
  past : List Op := []
  deriving Repr, DecidableEq, BEq

def step (p : Ptr) (e : Env) (op : Op) (m : Machine) : Option Machine := do
  let next := {m with past := op :: m.past}
  if m.asleep then
    guard (op == .wake)
    return {next with asleep := false}
  match op with
  | .wake => none
  | .park => return {next with asleep := true}
  | .start =>
    guard m.pending.isNone
    return {next with pending := some false}
  | .stop =>
    guard (m.pending == some false)
    return {next with pending := some true}
  | .wait =>
    guard m.pending.isSome
    let heap ← match e.reply m.round with
      | none => some m.heap
      | some v => write m.heap p v
    return {next with pending := none, heap, round := m.round + 1}
  | .put v =>
    guard m.pending.isNone
    let heap ← write m.heap p v
    return {next with heap}
  | .div d =>
    guard (m.pending.isNone && d != 0)
    let value ← read m.heap p
    let heap ← write m.heap p (value / d)
    return {next with heap}

def exec (e : Env) (op : Op) (v : Result) : Result :=
  let next := {v with past := op :: v.past}
  match op with
  | .put x => {next with byte := x}
  | .div d => {next with byte := v.byte / d}
  | .wait => {next with byte := (e.reply v.round).getD v.byte, round := v.round + 1}
  | _ => next

def execute (e : Env) (b : Program) (v : Result) : Result :=
  b.run (exec e) (fun r => e.stop r.round) v

/-- Branches are silent, but require an active computation. -/
def poll (e : Env) (m : Machine) : Option Bool :=
  if m.asleep then none else some (e.stop m.round)

def monitor (p : Ptr) (e : Env) (b : Program) (m : Machine) : Option Machine :=
  b.eval (step p e) (poll e) m

def Access.pending : Access → Option Bool
  | .cpu => none
  | .device => some false
  | .stopping => some true

/-- The frame is an arbitrary *fixed* fragment independent of the cell.
    Equality here also fixes the complete trace and completed round count. -/
def realize (p : Ptr) (f : Heap) (s : Rights) (v : Result) : Machine :=
  ⟨join (singleton p v.byte) f, s.access.pending, s.parked, v.round, v.past⟩

def Matches (p : Ptr) (f : Heap) (s : Rights) (m : Machine) (v : Result) : Prop :=
  m = realize p f s v

private theorem live (p : Ptr) (v : UInt8) (f : Heap) :
    read (join (singleton p v) f) p = some v :=
  read_join (read_iff.mpr (put_here ..)) f

theorem update (p : Ptr) (x y : UInt8) (f : Heap) (apart : f p.address = none) :
    write (join (singleton p x) f) p y = some (join (singleton p y) f) := by
  have d : Disjoint (singleton p x) f := by
    intro a
    by_cases eq : a = p.address
    · exact Or.inr (eq ▸ apart)
    · simp [Storage.singleton, Storage.put, Storage.empty, eq]
  obtain ⟨h, step', l, r, _, joined, hl, hr⟩ :=
    write_frame p x y (· = f) _ ⟨_, _, d, rfl, rfl, rfl⟩
  change l = singleton p y at hl
  change write (join (singleton p x) f) p y = some h at step'
  rw [step', joined, hl, hr]

theorem primitive (e : Env) (p : Ptr) (f : Heap) (apart : f p.address = none) :
    Block.Local awake rule (Matches p f) (step p e) (exec e)
      (poll e) (fun v => e.stop v.round) := by
  constructor
  · rintro a ⟨s, b⟩ t m v ok rfl
    refine ⟨realize p f t (exec e a v), ?_, rfl⟩
    cases a <;> cases s <;> cases b <;> simp [rule, entry] at ok
    all_goals
      try have nonzero := And.left ok
    all_goals
      try replace ok := And.right ok
      subst t
      simp_all [step, exec, realize, Access.pending, live, update p _ _ f apart, guard]
    all_goals first | rfl | cases e.reply v.round <;> rfl
  · rintro s _ _ h rfl
    simp [awake] at h
    simp [poll, realize, h]

/-- For every accepted block and every response stream, running against a
    disjoint surrounding heap never refuses. Erasing permissions and the
    pointer preserves the trace, the byte and the exact surrounding heap. -/
theorem safe (b : Program) (ok : accepts b = true)
    (p : Ptr) (f : Heap) (apart : f p.address = none) (e : Env) (v : Result) :
    monitor p e b (realize p f entry v) =
      some (realize p f entry (execute e b v)) := by
  have checked : b.check awake rule entry = some entry := of_decide_eq_true ok
  obtain ⟨_, ran, rfl⟩ := Block.sound (primitive e p f apart) (Block.exactCovers _) b checked
    (show Matches p f entry (realize p f entry v) v from rfl)
  exact ran

end PhaseZero
