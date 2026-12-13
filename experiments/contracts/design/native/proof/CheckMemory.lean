import Lifetime

/-! Executable preconditions for the memory probe. Decide the same
predicates used by the proof, including aliasing of *capacity*, not
merely the initialized prefix. Callers must bound untrusted sizes before
invoking these finite checks. -/
namespace Kernel.Buffer
open Shift X86

instance (m p n) : Decidable (Mapped m p n) := by unfold Mapped; infer_instance
instance (p n q k) : Decidable (Apart p n q k) := by unfold Apart; infer_instance

instance (d e) : Decidable (Separate d e) :=
  decidable_of_iff ((∀ i, i < 48 → ¬inside e (d.ptr+i)) ∧
    (∀ i, i < d.size → ¬inside e (d.data+i))) (by
      constructor
      · rintro ⟨a,b⟩ j (h | h)
        · have x := a (j-d.ptr) (by omega)
          rwa [show d.ptr + (j-d.ptr) = j by omega] at x
        · have x := b (j-d.data) (by omega)
          rwa [show d.data + (j-d.data) = j by omega] at x
      · intro s
        exact ⟨fun i hi => s _ (.inl ⟨by omega, by omega⟩),
          fun i hi => s _ (.inr ⟨by omega, by omega⟩)⟩)

instance (m d) : Decidable (Valid m d) :=
  decidable_of_iff (Mapped m d.ptr 48 ∧ Mapped m d.data d.size ∧
    Apart d.ptr 48 d.data d.size ∧ d.ptr + 48 < modulus ∧ d.data + d.size < modulus ∧
    0 < d.width ∧ d.len ≤ d.cap ∧ load m d.ptr = some d.len ∧
    load m (d.ptr+8) = some d.cap ∧ load m (d.ptr+16) = some d.width ∧
    load m (d.ptr+32) = some d.data)
    (by constructor <;> rintro ⟨a,b,c,d,e,f,g,h,i,j,k⟩ <;> exact ⟨a,b,c,d,e,f,g,h,i,j,k⟩)

instance (m p x) : Decidable (AtAttack m p x) :=
  decidable_of_iff (load m p = some x.tick.val ∧ load m (p+8) = some x.key.val ∧
    load m (p+16) = some x.velocity.val)
    (by constructor <;> rintro ⟨a,b,c⟩ <;> exact ⟨a,b,c⟩)

instance (m d xs) : Decidable (Borrowed m d xs) :=
  decidable_of_iff (Valid m d ∧ d.width = 24 ∧ d.len = xs.length ∧
    ∀ i (h : i < xs.length), AtAttack m (d.slot i) xs[i])
    (by constructor <;> rintro ⟨a,b,c,d⟩ <;> exact ⟨a,b,c,d⟩)

instance (m p t) : Decidable (RecordAt m p t) :=
  decidable_of_iff (load m p = some t.number ∧ load m (p+8) = some t.channel ∧
    load m (p+16) = some t.notes.ptr)
    (by constructor <;> rintro ⟨a,b,c⟩ <;> exact ⟨a,b,c⟩)

instance (m d xs) : Decidable (Queue m d xs) :=
  decidable_of_iff (Valid m d ∧ d.width = 24 ∧ d.len = xs.length ∧
    (∀ i (h : i < xs.length), RecordAt m (d.slot i) xs[i]) ∧
    (∀ t ∈ xs, Borrowed m t.notes t.attacks ∧ Separate d t.notes) ∧
    xs.Pairwise fun x y => Separate x.notes y.notes)
    (by constructor <;> rintro ⟨a,b,c,d,e,f⟩ <;> exact ⟨a,b,c,d,e,f⟩)

instance (m d out) : Decidable (Fresh m d out) :=
  decidable_of_iff (Mapped m out d.width ∧ out + d.width < modulus ∧
    Apart out d.width d.ptr 48 ∧ Apart out d.width d.data d.size)
    (by constructor <;> rintro ⟨a,b,c,d⟩ <;> exact ⟨a,b,c,d⟩)

instance (out d) : Decidable (FreeOf out d) := by unfold FreeOf; infer_instance

instance (m d xs out) : Decidable (Vacant m d xs out) :=
  decidable_of_iff (Fresh m d out ∧ ∀ t ∈ xs, FreeOf out t.notes)
    (by constructor <;> rintro ⟨a,b⟩ <;> exact ⟨a,b⟩)

def ready (m : Memory) (d : Desc) (xs : List Track) (i out : Nat) :=
  decide (i < xs.length ∧ Queue m d xs ∧ Vacant m d xs out)

theorem ready_sound {m d xs i out image} (ok : Installed image)
    (checked : ready m d xs i out = true) :
    ∃ (h : i < xs.length) (n : Memory), execute image m d.ptr i out = some (.done n) ∧
      Transferred m n d xs i out h ∧
      Survivor (discard n d.shorter (xs.eraseIdx i)) d (xs.eraseIdx i) out xs[i] := by
  obtain ⟨h,q,v⟩ := of_decide_eq_true checked
  obtain ⟨n,run,moved⟩ := transfer q ok h v
  exact ⟨h,n,run,moved,survives q v moved⟩

end Kernel.Buffer
