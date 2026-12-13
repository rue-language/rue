import Std

/-!
An owned fragment maps physical byte addresses to slots. A missing slot conveys
no rights. A vacant slot carries the allocator's exclusive right to reuse that
address. An occupied slot carries exclusive access to this lifetime of the byte.
Generations are mathematical naturals in the semantics. No assumption of a
runtime tag, a global allocator, bounded address space or pointer arithmetic.

A pointer is a copyable name, never sufficient authority on its own. Clients
must start with separate fragments. Constructing a singleton is a specification
operation on fragments, not an executable language instruction.
-/
namespace Storage

structure Ptr where
  address : Nat
  generation : Nat
  deriving Repr, DecidableEq, BEq, Hashable

structure Slot where
  generation : Nat
  value : Option UInt8
  deriving Repr, DecidableEq

abbrev Heap := Nat → Option Slot

def empty : Heap := fun _ => none

def put (h : Heap) (a : Nat) (s : Slot) : Heap :=
  fun x => if x = a then some s else h x

def singleton (p : Ptr) (v : UInt8) : Heap :=
  put empty p.address ⟨p.generation, some v⟩

def read (h : Heap) (p : Ptr) : Option UInt8 := do
  let s ← h p.address
  if s.generation = p.generation then s.value else none

private def replaceLive (h : Heap) (p : Ptr) (s : Slot) : Option Heap :=
  (read h p).map fun _ => put h p.address s

def write (h : Heap) (p : Ptr) (v : UInt8) : Option Heap :=
  replaceLive h p ⟨p.generation, some v⟩

def free (h : Heap) (p : Ptr) : Option Heap :=
  replaceLive h p ⟨p.generation + 1, none⟩

def reuse (h : Heap) (address : Nat) (v : UInt8) : Option (Ptr × Heap) := do
  let s ← h address
  if s.value.isSome then none
  else some (⟨address, s.generation⟩, put h address ⟨s.generation, some v⟩)

@[simp] theorem put_here (h : Heap) (a : Nat) (s : Slot) :
    put h a s a = some s := by simp [put]

theorem read_iff {h : Heap} {p : Ptr} {v : UInt8} :
    read h p = some v ↔ h p.address = some ⟨p.generation, some v⟩ := by
  cases hx : h p.address with
  | none => simp [read, hx]
  | some s =>
    cases s with
    | mk g b =>
      by_cases hg : g = p.generation <;> simp [read, hx, hg]

/-- Free and reoccupy any live byte. Its old name can neither read nor mutate it. -/
theorem recycle {h : Heap} {p : Ptr} {old : UInt8} (live : read h p = some old)
    (v : UInt8) :
    let q : Ptr := ⟨p.address, p.generation + 1⟩
    let h' := put h q.address ⟨q.generation, some v⟩
    (free h p >>= fun vacancy => reuse vacancy p.address v) = some (q, h') ∧
    read h' q = some v ∧ read h' p = none ∧ write h' p old = none ∧ free h' p = none := by
  simp [free, write, replaceLive, read_iff.mp live, reuse, read]
  funext x
  by_cases e : x = p.address <;> simp [put, e]

/-- Finite successful traces of the three mutating operations on one fragment.
Reading preserves the entire state. The meta-level constructors put and
singleton are deliberately absent from this transition relation. -/
inductive Reach (h : Heap) : Heap → Prop
  | refl : Reach h h
  | store {f g p v} : Reach h f → write f p v = some g → Reach h g
  | release {f g p} : Reach h f → free f p = some g → Reach h g
  | acquire {f g a v p} : Reach h f → reuse f a v = some (p, g) → Reach h g

private theorem monotone_put {h : Heap} {a x b : Nat} {s t u : Slot}
    (here : h a = some s) (there : h x = some t)
    (bound : b ≤ s.generation) (newer : t.generation ≤ u.generation) :
    ∃ r, put h x u a = some r ∧ b ≤ r.generation := by
  by_cases eq : a = x
  · subst a
    rw [there] at here
    cases here
    exact ⟨_, put_here .., Nat.le_trans bound newer⟩
  · exact ⟨s, by simp [put, eq, here], bound⟩

theorem generation_mono {h f : Heap} {a : Nat} {s : Slot}
    (path : Reach h f) (atStart : h a = some s) :
    ∃ r, f a = some r ∧ s.generation ≤ r.generation := by
  induction path with
  | refl => exact ⟨s, atStart, Nat.le_refl _⟩
  | @store f g p v _ step ih | @release f g p _ step ih =>
    obtain ⟨t, here, lt⟩ := ih
    cases r : read f p with
    | none => simp [write, free, replaceLive, r] at step
    | some old =>
      simp [write, free, replaceLive, r] at step
      subst g
      apply monotone_put here (read_iff.mp r) lt
      simp
  | @acquire f g x v p _ step ih =>
    obtain ⟨t, here, lt⟩ := ih
    cases r : f x with
    | none => simp [reuse, r] at step
    | some slot =>
      cases e : slot.value <;> simp [reuse, r, e] at step
      obtain ⟨_, rfl⟩ := step
      exact monotone_put here r lt (Nat.le_refl _)

theorem retired_forever {h f g : Heap} {p : Ptr} (freed : free h p = some f)
    (later : Reach f g) (v : UInt8) :
    read g p = none ∧ write g p v = none ∧ free g p = none := by
  cases live : read h p with
  | none => simp [free, replaceLive, live] at freed
  | some old =>
    simp [free, replaceLive, live] at freed
    subst f
    obtain ⟨s, atEnd, lt⟩ := generation_mono later (put_here ..)
    have ne : s.generation ≠ p.generation := Nat.ne_of_gt lt
    simp [read, write, free, replaceLive, atEnd, ne]

/-- Separation tests the address, even when the two pointer generations differ. -/
def Disjoint (h f : Heap) : Prop := ∀ a, h a = none ∨ f a = none

theorem incompatible {h f : Heap} {p q : Ptr} {x y : UInt8}
    (left : read h p = some x) (right : read f q = some y)
    (overlap : p.address = q.address) : ¬ Disjoint h f := by
  intro d
  have l := read_iff.mp left
  have r := read_iff.mp right
  rw [overlap] at l
  exact (d q.address).elim (by simp [l]) (by simp [r])

/-- Only used as a separating composition with a proof of Disjoint. -/
def join (h f : Heap) : Heap := fun a => (h a).or (f a)

theorem Disjoint.symm {h f : Heap} (d : Disjoint h f) : Disjoint f h :=
  fun a => (d a).symm

theorem join_comm {h f : Heap} (d : Disjoint h f) : join h f = join f h := by
  funext a
  rcases d a with e | e <;> cases x : h a <;> cases y : f a <;> simp_all [join]

theorem read_join {h : Heap} {p : Ptr} {v : UInt8} (r : read h p = some v)
    (f : Heap) : read (join h f) p = some v := by
  apply read_iff.mpr
  simp [join, read_iff.mp r]

abbrev Action := Heap → Option Heap
abbrev Assertion := Heap → Prop

/-- A successful operation on the local footprint gives the same update in
every larger disjoint heap, leaving the external fragment intact and separate. -/
def Local (op : Action) : Prop :=
  ∀ {h h' f : Heap}, op h = some h' → Disjoint h f →
    op (join h f) = some (join h' f) ∧ Disjoint h' f

private theorem replace_local (p : Ptr) (s : Slot) :
    Local (fun h => replaceLive h p s) := by
  intro h h' f step d
  cases r : read h p with
  | none => simp [replaceLive, r] at step
  | some v =>
    simp [replaceLive, r] at step
    subst h'
    constructor
    · simp [replaceLive, read_join r f]
      funext x
      by_cases e : x = p.address <;> simp [join, put, e]
    · intro x
      by_cases e : x = p.address
      · subst x
        have := d p.address
        simp [read_iff.mp r] at this
        exact Or.inr this
      · simpa [put, e] using d x

theorem write_local (p : Ptr) (v : UInt8) : Local (fun h => write h p v) :=
  replace_local p _

theorem free_local (p : Ptr) : Local (fun h => free h p) :=
  replace_local p _

def sep (P F : Assertion) : Assertion := fun whole =>
  ∃ h f, Disjoint h f ∧ whole = join h f ∧ P h ∧ F f

def Triple (P : Assertion) (op : Action) (Q : Assertion) : Prop :=
  ∀ h, P h → ∃ h', op h = some h' ∧ Q h'

theorem frame {P Q : Assertion} {op : Action} (locality : Local op)
    (spec : Triple P op Q) (F : Assertion) : Triple (sep P F) op (sep Q F) := by
  rintro _ ⟨h, f, d, rfl, hp, hf⟩
  obtain ⟨h', step, hq⟩ := spec h hp
  obtain ⟨lifted, separate⟩ := locality step d
  exact ⟨_, lifted, h', f, separate, rfl, hq, hf⟩

def point (p : Ptr) (v : UInt8) : Assertion := fun h => h = singleton p v

theorem write_frame (p : Ptr) (old new : UInt8) (F : Assertion) :
    Triple (sep (point p old) F) (fun h => write h p new) (sep (point p new) F) := by
  apply frame (write_local p new)
  intro h hp
  change h = singleton p old at hp
  subst h
  refine ⟨singleton p new, ?_, rfl⟩
  simp [write, replaceLive, read, singleton]
  funext a
  by_cases e : a = p.address <;> simp [put, e]

/-- Two local actions checked on disjoint fragments can be run in either
serial order. This models a scoped pair of atomic operations. -/
theorem commute {a b : Action} {l r l' r' : Heap}
    (la : Local a) (lb : Local b) (d : Disjoint l r)
    (x : a l = some l') (y : b r = some r') :
    (a (join l r) >>= b) = some (join l' r') ∧
    (b (join l r) >>= a) = some (join l' r') ∧ Disjoint l' r' := by
  obtain ⟨left, dl⟩ := la x d
  obtain ⟨right, dr⟩ := lb y d.symm
  obtain ⟨afterL, both⟩ := lb y dl.symm
  obtain ⟨afterR, _⟩ := la x dr.symm
  rw [join_comm dl.symm, join_comm both] at afterL
  rw [join_comm d.symm] at right
  rw [join_comm dr.symm] at afterR
  exact ⟨by rw [left]; exact afterL, by rw [right]; exact afterR, both.symm⟩

end Storage
