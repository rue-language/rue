import Machine

/-!
Nested buffers. The exact state equations refer to the interpreter in
Machine.lean. The list laws quantify over arbitrary values, not just scalar
elements, so a removed element can own any number of nested allocations.
-/
namespace RueMachine

variable {s t u : State} {x y d : String} {a b i : Nat}
         {xs ys : Array Value} {old v : Value}

def State.bindValue (s : State) (name : String) (value : Value) : State :=
  {s with locals := (name, ⟨value,false⟩) :: erase name s.locals}

private theorem writable_ok (owner : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (active : s.heap[a]? = some true) :
    writable x s = .ok (a,xs) s := by
  simp only [writable, lookup, live, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure,
    get, getThe, MonadStateOf.get, EStateM.get, owner, active]

/-- A failed index check has no effects on the heap or the assignment
source. Effects from computing the operands occurred before this state. -/
theorem bounds_trap (owner : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (active : s.heap[a]? = some true) (past : xs.size ≤ i) (d y : String) :
    removeElement d x i s = .error .trap s ∧ replaceElement x i y s = .error .trap s := by
  have bad : xs[i]? = none := by simp [past]
  simp only [removeElement, replaceElement, writable_ok owner active, bad,
    Bind.bind, EStateM.bind, throw, throwThe, MonadExceptOf.throw, EStateM.throw, and_self]

/-- Removal changes the two local bindings. No allocation, release, or
write to the output occurs. The new binding is an owner, not a loan. -/
theorem remove_effect (owner : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (active : s.heap[a]? = some true) (atIndex : xs[i]? = some old) (d : String) :
    removeElement d x i s =
      .ok () ((s.bindValue x (.buffer a (xs.eraseIdxIfInBounds i))).bindValue d old) := by
  simp only [removeElement, Bind.bind, EStateM.bind, writable_ok owner active, atIndex]
  rfl

/-- Replacement consumes its argument, releases exactly the selected
element's subtree, and installs the replacement in the original slot. -/
theorem replace_effect (owner : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (active : s.heap[a]? = some true) (atIndex : xs[i]? = some old)
    (received : consume y s = .ok v t) (released : dropValue old t = .ok () u) :
    replaceElement x i y s = .ok () (u.bindValue x (.buffer a (xs.setIfInBounds i v))) ∧
    Released t u old.ids.reverse := by
  refine ⟨?_, drop_effect released⟩
  simp only [replaceElement, Bind.bind, EStateM.bind, writable_ok owner active, atIndex,
    received, released]
  rfl

/-- Stable removal closes the gap without reordering either side. -/
theorem remove_order (atIndex : xs[i]? = some old) :
    xs.toList = xs.toList.take i ++ old :: xs.toList.drop (i+1) ∧
    (xs.eraseIdxIfInBounds i).toList = xs.toList.take i ++ xs.toList.drop (i+1) := by
  have h : xs.toList[i]? = some old := by simpa using atIndex
  obtain ⟨hi, eq⟩ := List.getElem?_eq_some_iff.mp h
  exact ⟨by rw [← eq, ← List.drop_eq_getElem_cons hi, List.take_append_drop],
    by rw [Array.toList_eraseIdxIfInBounds, List.eraseIdx_eq_take_drop_succ]⟩

theorem replace_order (atIndex : xs[i]? = some old) (v : Value) :
    (xs.setIfInBounds i v).toList = xs.toList.take i ++ v :: xs.toList.drop (i+1) := by
  have h : xs.toList[i]? = some old := by simpa using atIndex
  obtain ⟨hi, _⟩ := List.getElem?_eq_some_iff.mp h
  rw [Array.toList_setIfInBounds, List.set_eq_take_append_cons_drop, if_pos hi]

theorem elementIds_append (l r : List Value) :
    elementIds (l ++ r) = elementIds l ++ elementIds r := by
  induction l with
  | nil => simp [elementIds]
  | cons x l ih => simp [elementIds, ih, List.append_assoc]

/-- The most recently appended element is released first. The buffer
allocation itself is released last, even in an empty buffer. -/
theorem buffer_cleanup (done : dropValue (.buffer a xs) s = .ok () t) :
    Released s t ((elementIds xs.toList).reverse ++ [a]) := by
  simpa [Value.ids] using drop_effect done

private theorem perm_middle_group (before group after : List Nat) :
    (before ++ group ++ after).Perm (before ++ after ++ group) := by
  rw [List.append_assoc, List.append_assoc]
  exact List.perm_append_comm.append_left before

private theorem split_ids (atIndex : xs[i]? = some old) :
    elementIds xs.toList = elementIds (xs.toList.take i) ++
      old.ids ++ elementIds (xs.toList.drop (i+1)) := by
  simpa [elementIds_append, elementIds, List.append_assoc] using
    congrArg elementIds (remove_order atIndex).1

private theorem swap_groups (before l middle r : List Nat) :
    (before ++ l ++ middle ++ r).Perm (before ++ r ++ middle ++ l) := by
  have first := perm_middle_group before l (middle ++ r)
  have last := (perm_middle_group before r middle).symm.append_right l
  simp only [List.append_assoc] at first last ⊢
  exact first.trans last

/-- Every allocation of the original buffer and its incoming element
occurs exactly as often in the updated buffer and the outgoing element. -/
theorem replace_ids (atIndex : xs[i]? = some old) (a : Nat) (v : Value) :
    ((Value.buffer a xs).ids ++ v.ids).Perm
      ((Value.buffer a (xs.setIfInBounds i v)).ids ++ old.ids) := by
  simp only [Value.ids, replace_order atIndex v, elementIds_append, split_ids atIndex, elementIds]
  simpa only [List.append_assoc, List.cons_append] using
    swap_groups (a :: elementIds (xs.toList.take i)) old.ids
      (elementIds (xs.toList.drop (i+1))) v.ids

/-- A pair of buffers, used to compare all their resources at once. -/
def pair (a b : Nat) (xs ys : Array Value) : Value :=
  .record [("from", .buffer a xs), ("to", .buffer b ys)]

/-- The same multiset of allocations belongs to the two buffers before and
after removal followed by append. This includes every nested descendant. -/
theorem remove_transfer (atIndex : xs[i]? = some old) (a b : Nat) (ys : Array Value) :
    (pair a b xs ys).ids.Perm
      (pair a b (xs.eraseIdxIfInBounds i) (ys.push old)).ids := by
  have after := (remove_order atIndex).2
  have split := split_ids atIndex
  simp only [pair, Value.ids, fieldIds, after, Array.toList_push, elementIds_append,
    split, elementIds, List.append_nil]
  simpa only [List.append_assoc, List.cons_append] using
    perm_middle_group (a :: elementIds (xs.toList.take i)) old.ids
      (elementIds (xs.toList.drop (i+1)) ++ b :: elementIds ys.toList)

/-- If the original pair could be destroyed without a leak or double drop,
then the new owners can be destroyed too, and conversely. -/
theorem transfer_drop_iff (atIndex : xs[i]? = some old) (a b : Nat) (ys : Array Value)
    (s : State) :
    (∃ t, dropValue (pair a b xs ys) s = .ok () t) ↔
    (∃ t, dropValue (pair a b (xs.eraseIdxIfInBounds i) (ys.push old)) s = .ok () t) := by
  have same := remove_transfer atIndex a b ys
  rw [drop_iff, drop_iff, same.nodup_iff]
  exact and_congr Iff.rfl (forall_congr' fun _ => imp_congr same.mem_iff Iff.rfl)

private theorem lookup_other {x y : String} (h : x ≠ y) (ls : Store) :
    (erase x ls).lookup y = ls.lookup y := by
  induction ls with
  | nil => rfl
  | cons c ls ih =>
    rcases c with ⟨k,v⟩
    by_cases hk : k = x
    · subst k
      simpa [erase, List.lookup_cons, beq_eq_false_iff_ne.mpr h.symm] using ih
    · by_cases hy : y = k
      · subst y
        simp [erase, hk]
      · simpa [erase, List.lookup_cons, hk, beq_eq_false_iff_ne.mpr hy] using ih

private theorem bind_other (h : x ≠ y) (s : State) (v : Value) :
    (s.bindValue x v).locals.lookup y = s.locals.lookup y := by
  simp only [State.bindValue, List.lookup_cons, beq_eq_false_iff_ne.mpr h.symm, lookup_other h]

private theorem consume_owner (found : s.locals.lookup d = some ⟨old,false⟩)
    (owns : old.ids ≠ []) :
    consume d s = .ok old {s with locals := erase d s.locals} := by
  simp [consume, lookup, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, get, getThe,
    MonadStateOf.get, EStateM.get, modify, modifyGet, MonadStateOf.modifyGet,
    EStateM.modifyGet, found, owns]

/-- If two owners could be dropped together, replacing an in-bounds slot
succeeds. Only the displaced subtree is released at this point. The
incoming binding is gone, and dropping the resulting collection reaches
the same heap as dropping both original owners. -/
theorem replace_safe (src : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (dst : s.locals.lookup y = some ⟨v,false⟩) (owns : v.ids ≠ []) (xy : x ≠ y)
    (atIndex : xs[i]? = some old)
    (valid : dropValue (.record [("buffer",.buffer a xs), ("incoming",v)]) s = .ok () t) :
    let updated := Value.buffer a (xs.setIfInBounds i v)
    ∃ u w, replaceElement x i y s = .ok () u ∧
      u.locals.lookup x = some ⟨updated,false⟩ ∧ u.locals.lookup y = none ∧
      u.drops.toList = s.drops.toList ++ old.ids.reverse ∧
      (∀ j, u.heap[j]? = if j ∈ old.ids then some false else s.heap[j]?) ∧
      dropValue updated u = .ok () w ∧ w.heap = t.heap := by
  intro updated
  have original := drop_effect valid
  have perm : (Value.record [("buffer",.buffer a xs), ("incoming",v)]).ids.reverse.Perm
      (updated.ids ++ old.ids) := by
    apply (List.reverse_perm _).trans
    simpa only [Value.ids, fieldIds, List.append_nil, updated] using replace_ids atIndex a v
  obtain ⟨newUnique, oldUnique, disjoint⟩ :=
    List.nodup_append.mp (perm.nodup_iff.mp original.distinct)
  have liveIds (j : Nat) (h : j ∈ updated.ids ++ old.ids) : s.heap[j]? = some true :=
    original.existed j (perm.mem_iff.mpr h)
  have active : s.heap[a]? = some true := liveIds a (by simp [updated, Value.ids])
  let consumed := {s with locals := erase y s.locals}
  obtain ⟨u, released⟩ := (drop_iff consumed old).mpr
    ⟨oldUnique, fun j h => liveIds j (List.mem_append_right _ h)⟩
  obtain ⟨done, effect⟩ := replace_effect src active atIndex (consume_owner dst owns) released
  have remaining : ∀ j ∈ updated.ids, (u.bindValue x updated).heap[j]? = some true := by
    intro j h
    have keep : j ∉ old.ids := fun bad => disjoint j h j bad rfl
    change u.heap[j]? = _
    rw [effect.heap, if_neg (by simpa using keep)]
    exact liveIds j (List.mem_append_left _ h)
  obtain ⟨w, final⟩ := (drop_iff _ _).mpr ⟨newUnique, remaining⟩
  refine ⟨_, w, done, List.lookup_cons_self, ?_, effect.trace, ?_, final, ?_⟩
  · rw [bind_other xy, effect.locals]
    exact lookup_erased _ _
  · intro j
    simpa [State.bindValue] using effect.heap j
  · apply Array.ext_getElem?
    intro j
    simp only [(drop_effect final).heap, original.heap, perm.mem_iff, List.mem_reverse,
      List.mem_append, State.bindValue, effect.heap]
    by_cases h : j ∈ updated.ids <;> simp [h]

/-- Executing `to.push!(from.remove!(i))` on distinct buffer owners.
The intermediate name cannot still own the element. Both updated
bindings remain owners, with no change to the heap or to either trace. -/
theorem transfer_effect (src : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (dst : s.locals.lookup y = some ⟨.buffer b ys,false⟩)
    (left : s.heap[a]? = some true) (right : s.heap[b]? = some true)
    (atIndex : xs[i]? = some old) (owns : old.ids ≠ [])
    (xy : x ≠ y) (dy : d ≠ y) (dx : d ≠ x) :
    ∃ t, (do removeElement d x i; appendElement y d : Run Unit) s = .ok () t ∧
      t.locals.lookup d = none ∧
      t.locals.lookup x = some ⟨.buffer a (xs.eraseIdxIfInBounds i),false⟩ ∧
      t.locals.lookup y = some ⟨.buffer b (ys.push old),false⟩ ∧
      t.heap = s.heap ∧ t.drops = s.drops ∧ t.output = s.output := by
  let after := (s.bindValue x (.buffer a (xs.eraseIdxIfInBounds i))).bindValue d old
  have dest : after.locals.lookup y = some ⟨.buffer b ys,false⟩ := by
    unfold after
    rw [bind_other dy, bind_other xy, dst]
  have temp : after.locals.lookup d = some ⟨old,false⟩ := List.lookup_cons_self
  let consumed := {after with locals := erase d after.locals}
  refine ⟨consumed.bindValue y (.buffer b (ys.push old)), ?_, ?_, ?_,
    List.lookup_cons_self, rfl, rfl, rfl⟩
  · have fresh : after.heap[b]? = some true := right
    have selected : removeElement d x i s = .ok () after := remove_effect src left atIndex d
    simp only [Bind.bind, EStateM.bind, selected, appendElement, writable_ok dest fresh, consume_owner temp owns]
    rfl
  · rw [bind_other dy.symm]
    exact lookup_erased _ _
  · rw [bind_other xy.symm]
    change (erase d after.locals).lookup x = _
    rw [lookup_other dx]
    unfold after
    rw [bind_other dx]
    exact List.lookup_cons_self

/-- Reading an element containing any allocation produces a loan. This
applies both to the buffer owner and to views passed as parameters. -/
theorem read_effect {k : String} {loan copy : Bool}
    (source : s.locals.lookup x = some ⟨.buffer a xs,loan⟩)
    (active : s.heap[a]? = some true)
    (index : s.locals.lookup k = some ⟨.atom i,copy⟩) (atIndex : xs[i]? = some old)
    (p : Program) (child : Block) (d : String) :
    step p child (.read d x k) {s with fuel := s.fuel + 1} =
      .ok none {s with locals := (d, ⟨old,!old.ids.isEmpty⟩) :: erase d s.locals} := by
  simp only [step, tick, contents, atom, live, lookup, save,
    Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, get, getThe,
    MonadStateOf.get, EStateM.get, set, MonadStateOf.set, EStateM.set,
    modify, modifyGet, MonadStateOf.modifyGet, EStateM.modifyGet,
    source, active, index, atIndex]

/-- A consumed iterator can wrap the body and its trailing cleanup inside
one scope. A result returned by the child, including an early return, is
propagated unchanged. -/
theorem scope_effect (p : Program) (child : Block) (body : List Instr) (s : State) :
    step p child (.scope body) {s with fuel := s.fuel+1} = child body s := by
  simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get, EStateM.get,
    set, MonadStateOf.set, EStateM.set]

end RueMachine
