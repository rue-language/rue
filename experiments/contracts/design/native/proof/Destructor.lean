import Release

/-! Induct over the *live prefix*, from the back. Physically stale
copies in unused capacity cannot add an extra callback. The induction
reestablishes a valid shorter queue in memory after each child unmap. -/
namespace Kernel.Buffer.Release
open Shift X86

theorem Header.preserve {m n ids d fn} (h : Header m ids d fn)
    (same : ∀ a, inside d a → n a = m a) : Header n ids d fn := by
  have field (k : Nat) (endAt : k+8 ≤ 48) :
      load n (d.ptr+k) = load m (d.ptr+k) :=
    load_eq (fun _ _ => same _ (.inl ⟨by omega,by omega⟩))
  exact ⟨(field 24 (by decide)).trans h.drop, (field 40 (by decide)).trans h.id,
    h.user,h.aligned,h.data⟩

theorem leaf_ok {m ids p t} (r : RecordAt m p t) (v : Valid m t.notes)
    (info : Header m ids t.notes 0) :
    leaf m p = some (event ids t.notes) := by
  simp [leaf,r.notes,info.drop,storage_ok v info]

private theorem decrement {m ids d xs t} (h : Ready m ids d (xs ++ [t])) :
    let b := store m d.ptr (d.len-1)
    last m d.ptr d.len = some (Pages.erase b (ranges t.notes),event ids t.notes) := by
  let b := store m d.ptr (d.len-1)
  have q := h.queue
  have v := q.valid
  have len : d.len = xs.length+1 := by simpa using q.len
  have index : xs.length < d.len := by omega
  have head (k : Nat) (start : 8 ≤ k) :
      load b (d.ptr+k) = load m (d.ptr+k) :=
    load_eq (fun _ _ => outside _ _ _ _ _ (by omega))
  have reload : load b d.ptr = some xs.length := by
    have small := len_small v
    rw [show xs.length = d.len-1 by omega]
    exact store_load _ _ _ (by omega)
  have record : RecordAt m (d.slot xs.length) t := by
    have r := q.records xs.length (by simp)
    simpa using r
  obtain ⟨lo,hi⟩ := extent v index
  have sep := v.separate
  unfold Apart at sep
  have width := q.width
  have recB : RecordAt b (d.slot xs.length) t :=
    relocate record (fun _ _ => outside _ _ _ _ _ (by omega))
  have ht : t ∈ xs ++ [t] := by simp
  obtain ⟨notes,far⟩ := q.children t ht
  have same (a : Nat) (ha : inside t.notes a) : b a = m a := by
    have ne := far.symm a ha
    unfold inside at ne
    exact outside _ _ _ _ _ (by omega)
  have release := leaf_ok recB (reborrow notes same).valid ((h.leaves t ht).preserve same)
  have bound := v.room
  have address : (d.data + xs.length*d.width) % modulus = d.slot xs.length := by
    unfold Desc.slot at *
    exact Nat.mod_eq_of_lt (by omega)
  change last m d.ptr d.len = some (Pages.erase b (ranges t.notes),event ids t.notes)
  unfold last
  change (do
    let i ← load b d.ptr
    let stride ← load b (d.ptr+16)
    let base ← load b (d.ptr+32)
    if (← load b (d.ptr+24)) != callback then none else
      let e ← leaf b ((base + (i * stride) % modulus) % modulus)
      return (e.requests.foldl Pages.unmap b,e)) = _
  simp [reload,head 16 (by decide),head 24 (by decide),head 32 (by decide),
    h.root.drop,v.width,v.data,address,release,Pages.erase,event]

private theorem shorter {m ids d xs t} (h : Ready m ids d (xs ++ [t])) :
    Ready (Pages.erase (store m d.ptr (d.len-1)) (ranges t.notes)) ids d.shorter xs := by
  let b := store m d.ptr (d.len-1)
  let n := Pages.erase b (ranges t.notes)
  have q := h.queue
  have v := q.valid
  have len : d.len = xs.length+1 := by simpa using q.len
  have ht : t ∈ xs ++ [t] := by simp
  obtain ⟨notes,far⟩ := q.children t ht
  have same (a : Nat) (ha : inside d a) : n a = b a :=
    (Pages.erase_ok b _).frame a (untouched notes.valid (h.leaves t ht) v h.root far.symm ha)
  have touched (a : Nat) (ha : inside d a) : (n a).isSome = (m a).isSome := by
    rw [same a ha]
    exact mapped_write m d.ptr 8 _ (fun i hi => v.descriptor i (by omega)) a
  have field (k : Nat) (start : 8 ≤ k) (stop : k+8 ≤ 48) :
      load n (d.ptr+k) = load m (d.ptr+k) :=
    load_eq (fun _ _ => (same _ (.inl ⟨by omega,by omega⟩)).trans (outside _ _ _ _ _ (by omega)))
  have small := len_small v
  have size : load n d.ptr = some (d.len-1) :=
    (load_eq (p:=d.ptr) (q:=d.ptr) (fun _ _ => same _ (.inl ⟨by omega,by omega⟩))).trans
      (store_load m _ _ (by omega))
  have valid : Valid n d.shorter :=
    ⟨fun i hi => (touched (d.ptr+i) (.inl ⟨by omega,by omega⟩)).trans (v.descriptor i hi),
     fun i hi => by change i < d.size at hi; exact (touched (d.data+i) (.inr ⟨by omega,by omega⟩)).trans (v.storage i hi),
     v.separate,v.bound,v.room,v.positive,Nat.le_trans (Nat.sub_le _ _) v.count,
     size,(field 8 (by decide) (by decide)).trans v.cap,
     (field 16 (by decide) (by decide)).trans v.width,
     (field 32 (by decide) (by decide)).trans v.data⟩
  have old (x : Track) (hx : x ∈ xs) := List.mem_append_left [t] hx
  have prefixFrame (x : Track) (hx : x ∈ xs) (a : Nat) (ha : inside x.notes a) :
      n a = m a := by
    obtain ⟨borrow,disjoint⟩ := q.children x (old x hx)
    have sep := (List.pairwise_append.mp q.exclusive).2.2 x hx t (by simp)
    have stay := untouched notes.valid (h.leaves t ht) borrow.valid (h.leaves x (old x hx)) sep.symm ha
    have ne := disjoint.symm a ha
    unfold inside at ne
    exact ((Pages.erase_ok b _).frame a stay).trans (outside _ _ _ _ _ (by omega))
  refine ⟨⟨valid,q.width,by simp [Desc.shorter,len],?_,?_,(List.pairwise_append.mp q.exclusive).1⟩,
    ⟨(field 24 (by decide) (by decide)).trans h.root.drop,
      (field 40 (by decide) (by decide)).trans h.root.id,h.root.user,h.root.aligned,h.root.data⟩,
    fun x hx => (h.leaves x (old x hx)).preserve (prefixFrame x hx)⟩
  · intro i hi
    have r := q.records i (by simp; omega)
    rw [List.getElem_append_left hi] at r
    obtain ⟨lo,high⟩ := extent v (i:=i) (by omega)
    have sep := v.separate
    have w := q.width
    unfold Apart at sep
    change RecordAt n (d.slot i) xs[i]
    exact relocate r (fun _ _ => (same _ (.inr ⟨by omega,by omega⟩)).trans
      (outside _ _ _ _ _ (by omega)))
  · intro x hx
    obtain ⟨borrow,sep⟩ := q.children x (old x hx)
    exact ⟨reborrow borrow (prefixFrame x hx),sep⟩

private theorem loop_reverse {m ids d} {ys : List Track} (h : Ready m ids d ys.reverse) :
    children m d.ptr ys.length = some (events ids d ys.reverse) := by
  induction ys generalizing m d with
  | nil =>
    have zero : d.len = 0 := h.queue.len
    simp [children,h.queue.valid.len,zero,storage_ok h.queue.valid h.root,events,order]
  | cons t ys ih =>
    rw [List.reverse_cons] at h ⊢
    have nz : d.len ≠ 0 := by simp [h.queue.len]
    have done := ih (shorter h)
    have rootEvent : event ids d.shorter = event ids d := rfl
    simp only [events,order,List.map_append,List.map_singleton] at done ⊢
    rw [rootEvent] at done
    simp only [show d.shorter.ptr = d.ptr from rfl] at done
    rw [List.length_cons, children]
    simp only [h.queue.valid.len,Option.bind_eq_bind,Option.bind_some,if_neg nz,
      decrement h,done,List.reverse_append,List.reverse_singleton,List.map_cons,List.cons_append,List.nil_append]
    rfl

theorem walk_ok {image m ids d xs} (ok : checks image = true) (h : Ready m ids d xs) :
    walk image m d.ptr xs.length = some (events ids d xs) := by
  have e := loop_reverse (ys:=xs.reverse) (m:=m) (d:=d) (ids:=ids) (by simpa using h)
  simp only [List.reverse_reverse,List.length_reverse] at e
  simp [walk,guard,ok,h.root.drop,e]

theorem Ready.member {m ids d xs} (h : Ready m ids d xs) {k} (hk : k ∈ order d xs) :
    Valid m k ∧ ∃ fn, Header m ids k fn := by
  simp [order] at hk
  rcases hk with ⟨t,ht,rfl⟩ | rfl
  · exact ⟨(h.queue.children t ht).1.valid,0,h.leaves t ht⟩
  · exact ⟨h.queue.valid,callback,h.root⟩

theorem Ready.good {m ids d xs} (h : Ready m ids d xs) :
    ∀ r ∈ requests d xs, Pages.Good r := by
  intro r hr
  obtain ⟨k,hk,mem⟩ := List.mem_flatMap.mp hr
  obtain ⟨v,_,info⟩ := h.member hk
  exact Release.good v info r mem

theorem log_order {m ids d xs} (h : Ready m ids d xs) :
    log (events ids d xs) = ((d.ptr :: xs.map owner).map ids).reverse := by
  have all : (events ids d xs).filter (fun e => e.id != modulus-1) = events ids d xs := by
    apply List.filter_eq_self.mpr
    intro e he
    obtain ⟨k,hk,rfl⟩ := List.mem_map.mp he
    obtain ⟨_,_,info⟩ := h.member hk
    exact bne_iff_ne.mpr info.user
  rw [log,all]
  simp [events,order,event,owner,List.map_reverse,Function.comp_def]

theorem destroy_ok {image m ids d xs count} (ok : checks image = true)
    (h : Ready m ids d xs) (enough : (requests d xs).length ≤ count) (fits : count < modulus) :
    destroy image m d.ptr xs.length count =
      some (Pages.erase m (requests d xs), count-(requests d xs).length, events ids d xs) := by
  have eq : (events ids d xs).flatMap Event.requests = requests d xs := by
    simp [events,event,requests,List.flatMap_map]
  have pages : Pages.checks image = true := (Bool.and_eq_true _ _ |>.mp ok).1
  have run := Pages.run_eq (m:=m) pages h.good enough fits
  simp [destroy,walk_ok ok h,eq,run]

end Kernel.Buffer.Release
