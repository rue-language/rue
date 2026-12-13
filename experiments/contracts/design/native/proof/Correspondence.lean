import Collections
import Reclaim

/-! Removal and destruction correspondence with the existing ownership interpreter.
Both projects keep their independent Lake builds. Run compare.sh after
building them. The relation covers the two local bindings affected by
removeElement and their whole trees. The destruction proof compares
individual values, their allocation IDs and their effects on the heap. -/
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

private theorem notes_plain (xs : List Score.Attack) : elementIds (xs.map note) = [] := by
  induction xs with
  | nil => rfl
  | cons x xs ih => simp [elementIds, note, Value.ids, fieldIds, ih]

theorem track_ids (ids : Nat → Nat) (t : Track) :
    (track ids t).ids = [ids (owner t)] := by
  simp [track, Value.ids, fieldIds, notes_plain]

theorem buffer_ids (ids : Nat → Nat) (p : Nat) (xs : List Track) :
    (Value.buffer (ids p) (contents ids xs)).ids = ((p :: xs.map owner).map ids) := by
  have el : elementIds (xs.map (track ids)) = (xs.map owner).map ids := by
    induction xs with
    | nil => rfl
    | cons t xs ih => simp only [List.map_cons, elementIds, track_ids, ih, List.singleton_append]
  simp only [contents, Value.ids, List.toList_toArray, el, List.map_cons]

private theorem combine {s t u : State} {first last : List Nat}
    (left : Released s t first) (right : Released t u last) :
    Released s u (first ++ last) := by
  have apart (i : Nat) (h : i ∈ last) : i ∉ first := by
    intro bad
    have active := right.existed i h
    rw [left.heap, if_pos bad] at active
    contradiction
  refine ⟨List.nodup_append.mpr ⟨left.distinct,right.distinct,?_⟩,?_,?_,?_,
    right.output.trans left.output, right.locals.trans left.locals⟩
  · intro i hi j hj eq
    exact apart j hj (eq ▸ hi)
  · intro i hi
    rcases List.mem_append.mp hi with h | h
    · exact left.existed i h
    · have live := right.existed i h
      rwa [left.heap, if_neg (apart i h)] at live
  · intro i
    simp only [right.heap,left.heap,List.mem_append]
    by_cases h : i ∈ last <;> simp [h]
  · rw [right.trace,left.trace,List.append_assoc]

open Release

/-- The interpreter starts with all represented allocations live.
The native event log is exactly the list appended by `dropValue`,
in reverse slot order and then the container itself. `Released` also
requires no duplicate ID and preserves every other heap slot. -/
theorem drop_agrees {image s m ids d xs count}
    (link : Linked s m ids d.ptr xs)
    (ok : Release.checks image = true) (h : Ready m ids d xs)
    (enough : (requests d xs).length ≤ count) (fits : count < modulus) :
    ∃ es u, destroy image m d.ptr xs.length count =
      some (Pages.erase m (requests d xs), count-(requests d xs).length, es) ∧
      dropValue (.buffer (ids d.ptr) (contents ids xs)) s = .ok () u ∧
      log es = ((d.ptr :: xs.map owner).map ids).reverse ∧
      Released s u (log es) := by
  have ready : ∃ u, dropValue (.buffer (ids d.ptr) (contents ids xs)) s = .ok () u := by
    rw [drop_iff,buffer_ids]
    refine ⟨link.unique,?_⟩
    intro i hi
    obtain ⟨a,ha,rfl⟩ := List.mem_map.mp hi
    exact (link.live a ha).2
  obtain ⟨u,done⟩ := ready
  refine ⟨_,u,destroy_ok ok h enough fits,done,log_order h,?_⟩
  rw [log_order h, ← buffer_ids]
  exact drop_effect done

/-- `remove_agrees` leaves a link with the extracted track at the head
of the logical list. Destruction of just the shortened queue skips that
track. Its child is still live and a separate final drop releases it
exactly once. Together the two logs account for every original ID. -/
theorem drop_after_remove {image s m ids d xs count t}
    (link : Linked s m ids d.ptr (t :: xs))
    (ok : Release.checks image = true) (h : Ready m ids d xs)
    (enough : (requests d xs).length ≤ count) (fits : count < modulus) :
    ∃ es u v, destroy image m d.ptr xs.length count =
      some (Pages.erase m (requests d xs), count-(requests d xs).length, es) ∧
      dropValue (.buffer (ids d.ptr) (contents ids xs)) s = .ok () u ∧
      log es = ((d.ptr :: xs.map owner).map ids).reverse ∧
      Released s u (log es) ∧
      ids (owner t) ∉ log es ∧ u.heap[ids (owner t)]? = some true ∧
      dropValue (track ids t) u = .ok () v ∧
      Released s v (log es ++ [ids (owner t)]) ∧
      (log es ++ [ids (owner t)]).Perm ((d.ptr :: (t :: xs).map owner).map ids) := by
  have shifted : ((d.ptr :: (t :: xs).map owner).map ids).Perm
      (ids (owner t) :: (d.ptr :: xs.map owner).map ids) := List.Perm.swap _ _ _
  have ⟨skip,unique⟩ := List.nodup_cons.mp (shifted.nodup_iff.mp link.unique)
  have remaining : Linked s m ids d.ptr xs := by
    refine ⟨unique,fun a ha => link.live a ?_⟩
    rcases List.mem_cons.mp ha with rfl | member
    · exact List.mem_cons_self
    · exact List.mem_cons_of_mem _ (List.mem_cons_of_mem _ member)
  obtain ⟨es,u,run,done,rank,released⟩ := drop_agrees remaining ok h enough fits
  have skipped : ids (owner t) ∉ log es := by rwa [rank,List.mem_reverse]
  have live : u.heap[ids (owner t)]? = some true := by
    rw [released.heap,if_neg skipped]
    exact (link.live _ (by simp)).2
  have ready : ∃ v, dropValue (track ids t) u = .ok () v := by
    rw [drop_iff,track_ids]
    simp [live]
  obtain ⟨v,last⟩ := ready
  have final := drop_effect last
  rw [track_ids,List.reverse_singleton] at final
  refine ⟨es,u,v,run,done,rank,released,skipped,live,last,combine released final,?_⟩
  rw [rank]
  exact (List.perm_append_comm.trans ((List.reverse_perm _).cons _)).trans shifted.symm

private theorem drop_step {s t : State} {x p xs}
    (found : s.locals.lookup x = some ⟨.buffer p xs,false⟩)
    (effect : dropValue (.buffer p xs) {s with locals := RueMachine.erase x s.locals} = .ok () t)
    (program : Program) (child : Block) :
    step program child (.drop x) {s with fuel := s.fuel+1} = .ok none t := by
  simp [step, tick, consume, RueMachine.lookup, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure,
    get, getThe, MonadStateOf.get, EStateM.get, set, MonadStateOf.set, EStateM.set,
    modify, modifyGet, MonadStateOf.modifyGet, EStateM.modifyGet, found, Value.affine, effect]

/-- Run the removal and immediately drop the shortened queue. The new
owner still has a live ID, and its local binding is accessible after
the source binding has gone. The native log accounts for every other
original ID in exact order, even when the removed slot was the last. -/
theorem remove_then_drop {s m ids d xs out image i x count}
    (checked : Installed image) (ok : Release.checks image = true)
    (ready : Ready m ids d xs) (link : Linked s m ids d.ptr xs)
    (binding : s.locals.lookup x = some ⟨.buffer (ids d.ptr) (contents ids xs),false⟩)
    (h : i < xs.length) (vacant : Vacant m d xs out) (dst : String)
    (fresh : s.locals.lookup dst = none) (space : StackSpace d xs out)
    (program : Program) (child : Block)
    (enough : (requests d.shorter (xs.eraseIdx i)).length ≤ count) (fits : count < modulus) :
    let rest := xs.eraseIdx i
    let rs := requests d.shorter rest
    ∃ n es u v,
      execute image m d.ptr i out = some (.done n) ∧ Transferred m n d xs i out h ∧
      destroy image n d.ptr rest.length count = some (Pages.erase n rs,count-rs.length,es) ∧
      Survivor (Pages.erase n rs) d rest out xs[i] ∧
      leaf (Pages.erase n rs) out = some (event ids xs[i].notes) ∧
      removeElement dst x i s = .ok () u ∧
      step program child (.drop x) {u with fuel := u.fuel+1} = .ok none v ∧
      v.locals.lookup x = none ∧ v.locals.lookup dst = some ⟨track ids xs[i],false⟩ ∧
      log es = ((d.ptr :: rest.map owner).map ids).reverse ∧
      Released {u with locals := RueMachine.erase x u.locals} v (log es) ∧
      ids (owner xs[i]) ∉ log es ∧ v.heap[ids (owner xs[i])]? = some true ∧
      v.drops.toList = s.drops.toList ++ log es ∧
      (log es ++ [ids (owner xs[i])]).Perm ((d.ptr :: xs.map owner).map ids) := by
  intro rest rs
  obtain ⟨n,u,ran,moved,removed,src,_,linked,_,history,_⟩ :=
    remove_agrees checked ready.queue link binding h vacant dst fresh
  let pre := {u with locals := RueMachine.erase x u.locals}
  have assoc : Linked pre n ids d.shorter.ptr (xs[i] :: rest) :=
    ⟨linked.unique,linked.live⟩
  obtain ⟨es,v,_,gone,dropped,rank,released,skip,live,_,_,all⟩ :=
    drop_after_remove assoc ok (after_take ready vacant moved).1 enough fits
  obtain ⟨alive,info⟩ := kept_alive ready vacant space moved
  have original := (((extract_perm h).map owner).cons d.ptr).map ids
  refine ⟨n,es,u,v,ran,moved,gone,alive,leaf_ok alive.value alive.notes.valid info,
    removed,drop_step src dropped program child,?_,?_,
    rank,released,skip,live,released.trace.trans ?_,all.trans original.symm⟩
  · rw [released.locals]
    exact lookup_erased _ _
  · rw [released.locals]
    have different : dst ≠ x := by
      intro e
      rw [e,binding] at fresh
      contradiction
    change (RueMachine.erase x u.locals).lookup dst = _
    have active := (link.live d.ptr (by simp)).2
    have selected : (contents ids xs)[i]? = some (track ids xs[i]) := by
      simp [contents,List.getElem?_eq_getElem h]
    have e := remove_effect binding active selected dst
    rw [removed] at e
    cases e
    simp [State.bindValue,RueMachine.erase,different]
  · simp [pre,history]

end Kernel.Buffer.Model

#print axioms Kernel.Buffer.Model.remove_agrees
#print axioms Kernel.Buffer.Model.trap_agrees
#print axioms Kernel.Buffer.Model.drop_agrees
#print axioms Kernel.Buffer.Model.drop_after_remove
#print axioms Kernel.Buffer.Model.track_ids
#print axioms Kernel.Buffer.Model.buffer_ids
#print axioms Kernel.Buffer.Model.remove_then_drop
