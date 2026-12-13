import Borrow
import Take

/-! A Track owns its attack buffer. The owner identity is a live
descriptor address, never its payload or the stale bytes in free slots.
Pairwise disjoint footprints exclude shared child descriptors and data. -/
namespace Kernel.Buffer
open Shift X86

def inside (d : Desc) (a : Nat) : Prop :=
  (d.ptr ≤ a ∧ a < d.ptr+48) ∨ (d.data ≤ a ∧ a < d.data+d.size)
instance (d : Desc) (a : Nat) : Decidable (inside d a) := by unfold inside; infer_instance

def Separate (d e : Desc) := ∀ a, inside d a → ¬inside e a

theorem Separate.symm {d e} (s : Separate d e) : Separate e d :=
  fun a e' d' => s a d' e'

theorem Separate.ne {d e} (s : Separate d e) : d.ptr ≠ e.ptr := by
  intro eq
  exact s d.ptr (Or.inl ⟨Nat.le_refl _,by omega⟩) (Or.inl ⟨by omega,by omega⟩)

theorem reborrow {m n d xs} (b : Borrowed m d xs)
    (same : ∀ a, inside d a → n a = m a) : Borrowed n d xs := by
  have head (k : Nat) (stop : k+8 ≤ 48) :
      load n (d.ptr+k) = load m (d.ptr+k) :=
    load_eq (fun _ _ => same _ (Or.inl ⟨by omega,by omega⟩))
  have v := b.valid
  refine ⟨⟨?_, ?_, v.separate, v.bound, v.room, v.positive, v.count,
    (head 0 (by decide)).trans v.len, (head 8 (by decide)).trans v.cap,
    (head 16 (by decide)).trans v.width, (head 32 (by decide)).trans v.data⟩, b.width, b.len, ?_⟩
  · intro j hj
    rw [same _ (Or.inl ⟨by omega,by omega⟩)]
    exact v.descriptor j hj
  · intro j hj
    rw [same _ (Or.inr ⟨by omega,by omega⟩)]
    exact v.storage j hj
  · intro i hi
    have a := b.contents i hi
    obtain ⟨lo,high⟩ := extent v (i:=i) (by rw [b.len]; exact hi)
    rw [b.width] at high
    have field (k : Nat) (stop : k+8 ≤ 24) :
        load n (d.slot i+k) = load m (d.slot i+k) :=
      load_eq (fun _ _ => same _ (Or.inr ⟨by omega,by omega⟩))
    exact ⟨(field 0 (by decide)).trans a.tick, (field 8 (by decide)).trans a.key,
      (field 16 (by decide)).trans a.velocity⟩

structure Track where
  number : Nat
  channel : Nat
  notes : Desc
  attacks : List Score.Attack

structure RecordAt (m : Memory) (p : Nat) (t : Track) : Prop where
  number : load m p = some t.number
  channel : load m (p+8) = some t.channel
  notes : load m (p+16) = some t.notes.ptr

theorem relocate {m n p q t} (r : RecordAt m p t)
    (copied : ∀ k, k < 24 → n (q+k) = m (p+k)) : RecordAt n q t := by
  have field (j : Nat) (stop : j+8 ≤ 24) : load n (q+j) = load m (p+j) := by
    apply load_eq
    intro k hk
    rw [Nat.add_assoc, Nat.add_assoc]
    exact copied _ (by omega)
  exact ⟨(field 0 (by decide)).trans r.number, (field 8 (by decide)).trans r.channel,
    (field 16 (by decide)).trans r.notes⟩

structure Queue (m : Memory) (d : Desc) (xs : List Track) : Prop where
  valid : Valid m d
  width : d.width = 24
  len : d.len = xs.length
  records : ∀ i (h : i < xs.length), RecordAt m (d.slot i) xs[i]
  children : ∀ t ∈ xs, Borrowed m t.notes t.attacks ∧ Separate d t.notes
  exclusive : xs.Pairwise fun x y => Separate x.notes y.notes

def FreeOf (out : Nat) (d : Desc) := ∀ j, j < 24 → ¬inside d (out+j)

structure Vacant (m : Memory) (d : Desc) (xs : List Track) (out : Nat) : Prop where
  root : Fresh m d out
  children : ∀ t ∈ xs, FreeOf out t.notes

theorem extract_perm {α} {xs : List α} {i : Nat} (h : i < xs.length) :
    xs.Perm (xs[i] :: xs.eraseIdx i) := by
  induction xs generalizing i with
  | nil => simp at h
  | cons x xs ih =>
    cases i with
    | zero => exact List.Perm.refl _
    | succ i =>
      have h' : i < xs.length := by simpa using h
      exact ((ih h').cons x).trans (.swap _ _ _)

def owner (t : Track) := t.notes.ptr

structure Transferred (m m' : Memory) (d : Desc) (xs : List Track) (i out : Nat)
    (h : i < xs.length) : Prop where
  bytes : Removed m m' d i out
  remaining : Queue m' d.shorter (xs.eraseIdx i)
  extracted : RecordAt m' out xs[i]
  live : Borrowed m' xs[i].notes xs[i].attacks
  unique : (owner xs[i] :: (xs.eraseIdx i).map owner).Nodup
  conserved : (xs.map owner).Perm (owner xs[i] :: (xs.eraseIdx i).map owner)
  -- Even the bytes at the old final slot are accounted for. They cannot
  -- be observed through the shorter descriptor's index operation.
  stale : ∀ j, j < 24 → m' (d.slot (d.len-1)+j) = m (d.slot (d.len-1)+j)
  rejected : index access m' d.ptr (d.len-1) = some (.trap Score.trapPC)

theorem transfer {m d xs image i out} (q : Queue m d xs) (ok : Installed image)
    (h : i < xs.length) (vacant : Vacant m d xs out) :
    ∃ n, execute image m d.ptr i out = some (.done n) ∧ Transferred m n d xs i out h := by
  have hi : i < d.len := q.len.symm ▸ h
  obtain ⟨n,run,r⟩ := remove_ok ok q.valid hi vacant.root
  have width := q.width
  have endPos := (tail_extent q.valid hi).2
  have lo := (extent q.valid hi).1
  have children (t : Track) (ht : t ∈ xs) : Borrowed n t.notes t.attacks ∧ Separate d t.notes := by
    obtain ⟨b,sep⟩ := q.children t ht
    refine ⟨reborrow b ?_,sep⟩
    intro a ha
    have root := sep.symm a ha
    unfold inside at root
    refine r.frame _ ?_ (by omega) (by omega)
    by_cases e : a < out ∨ out+d.width ≤ a
    · exact e
    · have safe := vacant.children t ht (a-out) (by omega)
      rw [show out + (a-out) = a by omega] at safe
      exact (safe ha).elim
  have perm := (extract_perm h).map owner
  have nodup : (xs.map owner).Nodup := List.pairwise_map.mpr
    (q.exclusive.imp (fun s => s.ne))
  have bij := perm.nodup_iff.mp nodup
  refine ⟨n,run,r,?_,relocate (q.records i h) (by rw [← width]; exact r.result),
    (children _ (List.getElem_mem h)).1, bij, perm, ?_, index_trap r.valid.len (Nat.le_refl _)⟩
  · have len : (xs.eraseIdx i).length = xs.length-1 := by simp [List.length_eraseIdx,h]
    refine ⟨r.valid, width, ?_, ?_, ?_, ?_⟩
    · simp [Desc.shorter, q.len, len]
    · intro j hj
      have e : j < d.len-1 := by rw [len, ← q.len] at hj; exact hj
      by_cases lt : j < i
      · rw [List.getElem_eraseIdx_of_lt hj lt]
        apply relocate (q.records j (by omega))
        rw [← width]
        exact slot_frame r q.valid hi vacant.root (by omega) (Or.inl lt)
      · rw [List.getElem_eraseIdx_of_ge hj (by omega)]
        apply relocate (q.records (j+1) (by omega))
        rw [← width]
        exact slot_shift r q.valid hi (by omega) e
    · exact fun t ht => children t ((List.eraseIdx_sublist xs i).subset ht)
    · exact q.exclusive.sublist (List.eraseIdx_sublist xs i)
  · rw [← width]
    exact slot_frame r q.valid hi vacant.root (by omega) (Or.inr rfl)

end Kernel.Buffer
