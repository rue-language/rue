import Collections

/-! A cleanup schedule for a consuming loop, specialized to the case where
visited elements are released locally or retained by a returned owner.
The prefix/suffix partition is arbitrary. Body effects on unrelated storage
and the correspondence between a compiled loop and this partition are
tested separately. The releases below are the interpreter's actual operations. -/
namespace Traversal
open RueMachine

def visited : List Value → List Nat
  | [] => []
  | x :: xs => x.ids.reverse ++ visited xs

def schedule (a : Nat) (done rest : List Value) :=
  visited done ++ (Value.buffer a rest.toArray).ids.reverse

def finish (a : Nat) : List Value → List Value → Run Unit
  | [], rest => dropValue (.buffer a rest.toArray)
  | x :: xs, rest => do
    dropValue x
    finish a xs rest

private theorem chain (xs ys : List Nat) :
    (do releaseAll xs; releaseAll ys : Run Unit) = releaseAll (xs ++ ys) := by
  induction xs with
  | nil => simp [releaseAll]
  | cons x xs ih =>
    simp only [List.cons_append, releaseAll, bind_assoc, ih]

/-- Visit each prefix element in source order. Drop the unvisited suffix
in reverse element order, followed by the outer storage. -/
theorem finish_order (a : Nat) (done rest : List Value) :
    finish a done rest = releaseAll (schedule a done rest) := by
  induction done with
  | nil => rfl
  | cons x xs ih =>
    simp only [finish, dropValue, ih, chain, schedule, visited, List.append_assoc]

theorem visited_perm (xs : List Value) : (visited xs).Perm (elementIds xs) := by
  induction xs with
  | nil => exact .nil
  | cons x xs ih => exact (List.reverse_perm x.ids).append ih

/-- The order can change, but compared with dropping the original borrowed
collection later, every resource (including the outer one) occurs as often. -/
theorem schedule_perm (a : Nat) (done rest : List Value) :
    (schedule a done rest).Perm (Value.buffer a (done ++ rest).toArray).ids := by
  unfold schedule
  apply ((visited_perm done).append (List.reverse_perm _)).trans
  simp only [Value.ids, elementIds_append]
  exact List.perm_middle

/-- For a successful ordinary buffer cleanup, a consuming traversal of any
prefix succeeds, leaves exactly the same heap, and has the predicted trace. -/
theorem same_heap {a : Nat} {done rest : List Value} {s t : State}
    (borrowed : dropValue (.buffer a (done ++ rest).toArray) s = .ok () t) :
    ∃ u, finish a done rest s = .ok () u ∧ Released s u (schedule a done rest) ∧
      u.heap = t.heap := by
  have orig := drop_effect borrowed
  have perm := (schedule_perm a done rest).trans (List.reverse_perm _).symm
  obtain ⟨u, hu⟩ := releaseAll_ready (perm.nodup_iff.mpr orig.distinct)
    (s := s) (fun i h => orig.existed i (perm.mem_iff.mp h))
  have r := releaseAll_effect hu
  refine ⟨u, by rw [finish_order]; exact hu, r, ?_⟩
  apply Array.ext_getElem?
  intro i
  simp only [r.heap, orig.heap, perm.mem_iff]

/-- All three cases use the same criterion. Cleanup followed by dropping
the returned value must cover the original resources with multiplicity. -/
private theorem keep_alive {a : Nat} {done rest : List Value} {chosen source : Value} {s t : State}
    (valid : dropValue source s = .ok () t)
    (perm : (schedule a done rest ++ chosen.ids.reverse).Perm source.ids) :
    ∃ u, finish a done rest s = .ok () u ∧ Released s u (schedule a done rest) ∧
      (∀ i ∈ chosen.ids, u.heap[i]? = some true) ∧
      (∃ v, dropValue chosen u = .ok () v ∧ v.heap = t.heap) := by
  have original := drop_effect valid
  have both := perm.trans (List.reverse_perm _).symm
  obtain ⟨v, full⟩ := releaseAll_ready (both.nodup_iff.mpr original.distinct)
    (s := s) (fun i h => original.existed i (both.mem_iff.mp h))
  have all := releaseAll_effect full
  rw [← chain] at full
  simp only [Bind.bind, EStateM.bind] at full
  cases h : releaseAll (schedule a done rest) s with
  | error => simp [h] at full
  | ok _ u =>
    simp only [h] at full
    refine ⟨u, by rw [finish_order]; exact h, releaseAll_effect h, ?_, v, full, ?_⟩
    · intro i hi
      exact (releaseAll_effect full).existed i (by simpa using hi)
    · apply Array.ext_getElem?
      intro i
      simp only [all.heap, original.heap, both.mem_iff]

/-- If the loop returns the current element, this changes who must release
its descendants. The caller can still drop all of them after loop cleanup. -/
theorem return_owner {a : Nat} {done rest : List Value} {chosen : Value} {s t : State}
    (valid : dropValue (.buffer a (done ++ chosen :: rest).toArray) s = .ok () t) :
    ∃ u, finish a done rest s = .ok () u ∧ Released s u (schedule a done rest) ∧
      (∀ i ∈ chosen.ids, u.heap[i]? = some true) ∧
      (∃ v, dropValue chosen u = .ok () v ∧ v.heap = t.heap) := by
  have perm : (schedule a done rest ++ chosen.ids.reverse).Perm
      (Value.buffer a (done ++ chosen :: rest).toArray).ids := by
    apply ((schedule_perm a done rest).append (List.reverse_perm _)).trans
    simp only [Value.ids, elementIds_append, elementIds,
      List.cons_append, List.append_assoc]
    exact (List.perm_append_comm.append_left _).cons _
  exact keep_alive valid perm

/-- A stable filter, including the case that every element is transferred
and the case that the result is empty. A decision concerns a whole element,
never individual fields. -/
theorem partition_ids (p : Value → Bool) (xs : List Value) :
    (elementIds (xs.filter (fun v => !p v)) ++ elementIds (xs.filter p)).Perm
      (elementIds xs) := by
  induction xs with
  | nil => simp [elementIds]
  | cons v xs ih =>
    cases h : p v <;> simp [h, elementIds, List.append_assoc]
    · exact ih.append_left v.ids
    · exact (List.perm_append_comm_assoc _ _ _).trans (ih.append_left v.ids)

/-- Begin with source buffer a and empty destination b, jointly droppable.
Release rejected elements as encountered, then a. Every resource in the
resulting b remains live, and dropping b later yields exactly the old
cleanup heap. This theorem quantifies over the predicate and nested values. -/
theorem filter_owner {a b : Nat} {xs : List Value} {s t : State} (p : Value → Bool)
    (valid : dropValue (pair a b xs.toArray #[]) s = .ok () t) :
    let rejected := xs.filter (fun v => !p v)
    let out := Value.buffer b (xs.filter p).toArray
    ∃ u, finish a rejected [] s = .ok () u ∧ Released s u (schedule a rejected []) ∧
      (∀ i ∈ out.ids, u.heap[i]? = some true) ∧
      (∃ v, dropValue out u = .ok () v ∧ v.heap = t.heap) := by
  apply keep_alive valid
  apply ((schedule_perm _ _ _).append (List.reverse_perm _)).trans
  simp only [pair, Value.ids, fieldIds,
    elementIds, List.append_nil, List.cons_append]
  apply List.Perm.cons
  exact List.perm_middle.trans (((partition_ids p xs).cons b).trans
    (List.perm_append_singleton _ _).symm)

end Traversal
