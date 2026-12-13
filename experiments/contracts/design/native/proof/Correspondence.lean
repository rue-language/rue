import Collections
import Lifetime

/-! One-step correspondence with the existing ownership interpreter.
Both projects keep their independent Lake builds. Run compare.sh after
building them. The relation covers the two local bindings affected by
removeElement and their whole trees, not arbitrary program states. -/
namespace Kernel.Buffer.Model
open Shift RueMachine

def note (a : Score.Attack) : Value :=
  .record [("tick",.atom a.tick.val),("key",.atom a.key.val),("velocity",.atom a.velocity.val)]

def track (ids : Nat → Nat) (t : Track) : Value :=
  .record [("number",.atom t.number),("channel",.atom t.channel),
    ("attacks",.buffer (ids (owner t)) (t.attacks.map note).toArray)]

def contents (ids : Nat → Nat) (xs : List Track) := (xs.map (track ids)).toArray

/-- Relate live descriptor addresses to the abstract heap. IDs are
physical words at offset 40. Payloads alone cannot distinguish owners. -/
structure Linked (s : State) (m : Memory) (ids : Nat → Nat) (p : Nat) (xs : List Track) : Prop where
  unique : ((p :: xs.map owner).map ids).Nodup
  live : ∀ a ∈ p :: xs.map owner, load m (a+40) = some (ids a) ∧ s.heap[ids a]? = some true

theorem erase {ids : Nat → Nat} {xs : List Track} {i : Nat} :
    (contents ids xs).eraseIdxIfInBounds i = contents ids (xs.eraseIdx i) := by
  apply Array.ext'
  simp [contents,List.eraseIdx_eq_take_drop_succ]

theorem preserves_ids {s m n ids d xs i out h}
    (link : Linked s m ids d.ptr xs) (q : Queue m d xs) (fresh : Vacant m d xs out)
    (t : Transferred m n d xs i out h) :
    Linked s n ids d.ptr (xs[i] :: xs.eraseIdx i) := by
  have perm := ((extract_perm h).map owner).cons d.ptr
  refine ⟨(perm.map ids).nodup_iff.mp link.unique,?_⟩
  intro a ha
  have old := perm.mem_iff.mpr ha
  obtain ⟨word,alive⟩ := link.live a old
  refine ⟨(load_eq (p:=a+40) (q:=a+40) ?_).trans word,alive⟩
  intro j hj
  have lo := (extent q.valid (i:=i) (by rw [q.len]; exact h)).1
  have endPos := (tail_extent q.valid (i:=i) (by rw [q.len]; exact h)).2
  rcases List.mem_cons.mp old with eq | member
  · have od := fresh.root.descriptor
    have sep := q.valid.separate
    unfold Apart at od sep
    exact t.bytes.frame _ (by omega) (by omega) (by omega)
  · obtain ⟨x,hx,rfl⟩ := List.mem_map.mp member
    have slot : inside x.notes (owner x + 40 + j) := Or.inl (by unfold owner; omega)
    have sep := (q.children x hx).2.symm _ slot
    unfold inside at sep
    refine t.bytes.frame _ ?_ (by omega) (by omega)
    by_cases overlap : owner x + 40 + j < out ∨ out + d.width ≤ owner x + 40 + j
    · exact overlap
    exfalso
    have w := q.width
    have e := fresh.children x hx (owner x+40+j-out) (by omega)
    rw [show out+(owner x+40+j-out) = owner x+40+j by omega] at e
    exact e slot

theorem remove_agrees {s m ids d xs out image i x}
    (checked : Installed image) (q : Queue m d xs) (link : Linked s m ids d.ptr xs)
    (binding : s.locals.lookup x = some ⟨.buffer (ids d.ptr) (contents ids xs),false⟩)
    (h : i < xs.length) (vacant : Vacant m d xs out) (dst : String)
    (fresh : s.locals.lookup dst = none) :
    ∃ n u, execute image m d.ptr i out = some (.done n) ∧
      Transferred m n d xs i out h ∧
      removeElement dst x i s = .ok () u ∧
      u.locals.lookup x = some ⟨.buffer (ids d.ptr) (contents ids (xs.eraseIdx i)), false⟩ ∧
      u.locals.lookup dst = some ⟨track ids xs[i], false⟩ ∧
      Linked u n ids d.ptr (xs[i] :: xs.eraseIdx i) ∧
      u.heap = s.heap ∧ u.drops = s.drops ∧ u.output = s.output := by
  obtain ⟨n,run,t⟩ := transfer q checked h vacant
  have keep := preserves_ids link q vacant t
  have distinct : x ≠ dst := by
    intro e
    rw [← e,binding] at fresh
    contradiction
  let u := (s.bindValue x (.buffer (ids d.ptr) (contents ids (xs.eraseIdx i)))).bindValue
    dst (track ids xs[i])
  refine ⟨n,u,run,t,?_,?_,List.lookup_cons_self,⟨keep.unique,keep.live⟩,rfl,rfl,rfl⟩
  · have active := (link.live d.ptr (by simp)).2
    have selected : (contents ids xs)[i]? = some (track ids xs[i]) := by
      simp [contents,List.getElem?_eq_getElem h]
    rw [remove_effect binding active selected dst,erase]
  · simp [u,State.bindValue,RueMachine.erase, List.lookup_cons, distinct, beq_eq_false_iff_ne.mpr distinct]

theorem trap_agrees {s m ids d xs image i x}
    (checked : Installed image) (q : Queue m d xs) (link : Linked s m ids d.ptr xs)
    (binding : s.locals.lookup x = some ⟨.buffer (ids d.ptr) (contents ids xs),false⟩)
    (bad : xs.length ≤ i) (out : Nat) (dst : String) :
    execute image m d.ptr i out = some (.trapped Score.trapPC m) ∧
    removeElement dst x i s = .error .trap s := by
  have active := (link.live d.ptr (by simp)).2
  have past : (contents ids xs).size ≤ i := by simpa [contents] using bad
  exact ⟨no_write checked q.valid.len (by rw [q.len]; exact bad) out,
    (bounds_trap binding active past dst dst).1⟩

end Kernel.Buffer.Model

#print axioms Kernel.Buffer.Model.remove_agrees
#print axioms Kernel.Buffer.Model.trap_agrees
