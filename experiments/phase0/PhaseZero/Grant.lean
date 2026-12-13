import PhaseZero.Split
import PhaseZero.Storage

/-!
Two proposals for authority. The weaker alternative treats a live object
identifier as a right. The stronger one derives subranges from a caller's
grant context. Both operate on the same store. A pointer literal is valid
data, but no rule turns data into authority. A successful variable lookup
means the caller explicitly delegated that binding to this entire job.

Addresses here index *objects*. Widths count bytes inside that object.
The list representation models disjoint storage, not materialized copies
or a flat-address implementation. A store and a context come from a trusted
host. The untrusted job consists only of borrows and a schedule.
-/
namespace PhaseZero.Grant
open Split Storage

structure Root where
  key : Ptr
  width : Nat
  deriving DecidableEq, Repr

abbrev Context := List Root

inductive Source where
  | input (slot : Nat)
  | literal (key : Ptr)
  | slice (parent : Source) (offset width : Nat)
  deriving DecidableEq, Repr

structure View where
  slot : Nat
  root : Root
  start : Nat
  width : Nat
  deriving DecidableEq, Repr

def derive (ctx : Context) : Source → Option View
  | .input i => ctx[i]?.map fun r => ⟨i, r, 0, r.width⟩
  | .literal _ => none
  | .slice src off n => do
    let v ← derive ctx src
    guard (off + n ≤ v.width)
    return {v with start := v.start + off, width := n}

theorem origin {ctx src v} (ok : derive ctx src = some v) :
    ctx[v.slot]? = some v.root ∧ v.start + v.width ≤ v.root.width := by
  induction src generalizing v with
  | literal => contradiction
  | input i =>
    simp only [derive, Option.map_eq_some_iff] at ok
    obtain ⟨r, h, rfl⟩ := ok
    exact ⟨h, by simp⟩
  | slice src off n ih =>
    cases parent : derive ctx src with
    | none => simp [derive, parent] at ok
    | some w =>
      obtain ⟨binds, sub⟩ := ih parent
      by_cases fits : off + n ≤ w.width
      · simp [derive, parent, guard, fits] at ok
        subst v
        exact ⟨binds, by dsimp; omega⟩
      · simp [derive, parent, guard, fits, failure] at ok

structure Job where
  first : Source
  second : Source
  actions : Script
  deriving Repr

/-- Both ranges must come from the same binding, partition the entire
    object in order and independently give all rights back at scope exit. -/
def prepare (ctx : Context) (j : Job) : Option (View × View) := do
  let l ← derive ctx j.first
  let r ← derive ctx j.second
  guard (l.slot = r.slot ∧ l.start = 0 ∧ l.width = r.start ∧
    l.width + r.width = l.root.width ∧ acceptsAt l.width l.root.width j.actions = true)
  return (l, r)

structure Admitted (ctx : Context) (j : Job) (l r : View) : Prop where
  fromLeft : derive ctx j.first = some l
  fromRight : derive ctx j.second = some r
  issued : ctx[l.slot]? = some l.root
  binding : l.slot = r.slot
  common : l.root = r.root
  zero : l.start = 0
  boundary : l.width = r.start
  full : l.width + r.width = l.root.width
  protocol : acceptsAt l.width l.root.width j.actions = true

theorem partition {ctx j l r} (ok : prepare ctx j = some (l,r)) : Admitted ctx j l r := by
  simp only [prepare, guard, bind, Option.bind_eq_some_iff, pure] at ok
  obtain ⟨a, ha, b, hb, _, h, eq⟩ := ok
  cases eq
  split at h
  · rename_i legal
    obtain ⟨slots, zero, boundary, full, checked⟩ := legal
    have bound := (origin ha).1
    have same := (origin hb).1
    rw [← slots, bound] at same
    exact ⟨ha, hb, bound, slots, Option.some.inj same, zero, boundary, full, checked⟩
  · contradiction

structure Allocation where
  generation : Nat
  bytes : Bytes
  deriving DecidableEq, Repr

abbrev Store := Nat → Option Allocation

def live (h : Store) (r : Root) : Option Bytes := do
  let a ← h r.key.address
  guard (a.generation = r.key.generation ∧ a.bytes.length = r.width)
  return a.bytes

def replace (h : Store) (p : Ptr) (xs : Bytes) : Store :=
  fun i => if i = p.address then some ⟨p.generation, xs⟩ else h i

def invoke (ctx : Context) (j : Job) (d e : Device) (h : Store) : Option Store := do
  let (l, _) ← prepare ctx j
  let input ← live h l.root
  let out ← schedule l.width j.actions d e input
  return replace h l.root.key out

/-- Trusted entry obligation. Each delegated binding denotes a live
    allocation of the promised generation and exact width. -/
def Ready (ctx : Context) (h : Store) : Prop :=
  ∀ (i : Nat) r, ctx[i]? = some r → ∃ xs, live h r = some xs

theorem live_size {h r xs} (ok : live h r = some xs) : xs.length = r.width := by
  cases atKey : h r.key.address with
  | none => simp [live, atKey] at ok
  | some a =>
    by_cases okSlot : a.generation = r.key.generation ∧ a.bytes.length = r.width
    · simp [live, atKey, guard, okSlot] at ok
      subst xs
      exact okSlot.2
    · simp [live, atKey, guard, okSlot, failure] at ok

/-- Safety, erasure of the two loan monitors and exact frame preservation
    for a job admitted against a live context. -/
theorem sound {ctx j l r h} (ok : prepare ctx j = some (l, r)) (ready : Ready ctx h)
    (d e : Device) :
    ∃ xs, live h l.root = some xs ∧
      let out := output l.width j.actions d e xs
      invoke ctx j d e h = some (replace h l.root.key out) ∧
      out.length = l.root.width ∧
      ∀ i, i ≠ l.root.key.address → replace h l.root.key out i = h i := by
  have cert := partition ok
  obtain ⟨xs, current⟩ := ready _ _ cert.issued
  have size := live_size current
  have valid : acceptsAt l.width xs.length j.actions = true := size.symm ▸ cert.protocol
  obtain ⟨ran, length⟩ := recombine _ _ d e _ valid
  refine ⟨xs, current, ?_, length.trans size, ?_⟩
  · simp [invoke, ok, current, ran]
  · intro i ne
    simp [replace, ne]

/-- A concrete write must have a grant even if other bindings are stale.
    There is no condition on a target address chosen by the client. -/
theorem confined {ctx j d e h h'} (ran : invoke ctx j d e h = some h')
    (i : Nat) (changed : h' i ≠ h i) :
    ∃ (slot : Nat) (r : Root), ctx[slot]? = some r ∧ r.key.address = i ∧ (live h r).isSome := by
  cases prep : prepare ctx j with
  | none => simp [invoke, prep] at ran
  | some pair =>
    obtain ⟨l,r⟩ := pair
    cases current : live h l.root with
    | none => simp [invoke, prep, current] at ran
    | some xs =>
      cases result : schedule l.width j.actions d e xs with
      | none => simp [invoke, prep, current, result] at ran
      | some ys =>
        simp [invoke, prep, current, result] at ran
        subst h'
        refine ⟨l.slot, l.root, (partition prep).issued, ?_, by simp [current]⟩
        apply Classical.byContradiction
        intro ne
        exact changed (by simp [replace, Ne.symm ne])

end PhaseZero.Grant
