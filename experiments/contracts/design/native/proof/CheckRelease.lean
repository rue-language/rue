import Reclaim
import CheckMemory

/-! Decide the additional layout conditions needed for real destruction.
Even an output beyond the end of the data bytes can alias page padding. -/
namespace Kernel.Buffer.Release
open Shift

instance (m ids d f) : Decidable (Header m ids d f) :=
  decidable_of_iff (load m (d.ptr+24) = some f ∧ load m (d.ptr+40) = some (ids d.ptr) ∧
    ids d.ptr ≠ modulus-1 ∧ d.ptr % 4096 = 0 ∧ (d.cap ≠ 0 → d.data % 4096 = 0))
    (by constructor <;> rintro ⟨a,b,c,d,e⟩ <;> exact ⟨a,b,c,d,e⟩)

instance (m ids d xs) : Decidable (Ready m ids d xs) :=
  decidable_of_iff (Queue m d xs ∧ Header m ids d callback ∧ ∀ t ∈ xs, Header m ids t.notes 0)
    (by constructor <;> rintro ⟨a,b,c⟩ <;> exact ⟨a,b,c⟩)

instance (d xs out) : Decidable (StackSpace d xs out) := by unfold StackSpace; infer_instance

def prepared (m : Memory) (ids : Nat → Nat) (d : Desc) (xs : List Track) (out : Nat) :=
  decide (Ready m ids d xs ∧ ((d.ptr :: xs.map owner).map ids).Nodup ∧ StackSpace d xs out)

theorem prepared_sound {m ids d xs out image count}
    (p : prepared m ids d xs out = true) (ok : checks image = true)
    (enough : (requests d xs).length ≤ count) (fits : count < modulus) :
    ∃ n es, destroy image m d.ptr xs.length count =
      some (n,count-(requests d xs).length,es) ∧
      log es = ((d.ptr :: xs.map owner).map ids).reverse ∧ (log es).Nodup ∧
      ∀ k, k < 24 → n (out+k) = m (out+k) := by
  obtain ⟨r,u,space⟩ := of_decide_eq_true p
  refine ⟨_,_,destroy_ok ok r enough fits,log_order r,?_,?_⟩
  · rw [log_order r]; exact (List.reverse_perm _).nodup_iff.mpr u
  · exact fun k hk => (Pages.erase_ok m _).frame _ (fun s hs => space s hs k hk)

end Kernel.Buffer.Release
