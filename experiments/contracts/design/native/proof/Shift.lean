import Std

/-!
Byte moves used by the native buffer removal routine. A missing address faults
on either a read or a write. A mapped byte permits both. Addresses are natural
numbers. The caller must rule out machine address wraparound. The model
reports failure without observing the machine state after a fault.
-/

namespace Kernel.Shift

abbrev Memory := Nat → Option (Fin 256)

def Mapped (m : Memory) (p n : Nat) : Prop :=
  ∀ i, i < n → (m (p + i)).isSome = true

def put (m : Memory) (p : Nat) (v : Fin 256) : Memory :=
  fun a => if a = p then some v else m a

private theorem put_mapped {m : Memory} {p : Nat} {x : Fin 256}
    (live : m p = some x) (v : Fin 256) (a : Nat) :
    (put m p v a).isSome = (m a).isSome := by
  by_cases h : a = p
  · subst a
    simp [put, live]
  · simp [put, h]

/-- REP MOVSB with a clear direction flag. Each step reads from the state
left by the preceding write, even when the two regions overlap. -/
def copy (m : Memory) (src dst : Nat) : Nat → Option Memory
  | 0 => some m
  | n + 1 => do
    let x ← m src
    let _ ← m dst
    copy (put m dst x) (src + 1) (dst + 1) n

/-- A left shift may have arbitrarily large overlap. A forward copy to a
higher address requires separation. Both regions keep their mapping status. -/
theorem copy_ok {m : Memory} {src dst n : Nat}
    (readable : Mapped m src n) (writable : Mapped m dst n)
    (safe : dst ≤ src ∨ src + n ≤ dst) :
    ∃ m', copy m src dst n = some m' ∧
      (∀ i, i < n → m' (dst + i) = m (src + i)) ∧
      (∀ a, (a < dst ∨ dst + n ≤ a) → m' a = m a) ∧
      (∀ a, (m' a).isSome = (m a).isSome) := by
  induction n generalizing m src dst with
  | zero =>
    exact ⟨m, rfl, by simp, fun _ _ => rfl, fun _ => rfl⟩
  | succ n ih =>
    obtain ⟨x, hx⟩ := Option.isSome_iff_exists.mp (readable 0 (by omega))
    obtain ⟨y, hy⟩ := Option.isSome_iff_exists.mp (writable 0 (by omega))
    simp only [Nat.add_zero] at hx hy
    have stay := put_mapped hy x
    have tail {p : Nat} (h : Mapped m p (n+1)) : Mapped (put m dst x) (p+1) n := by
      intro i hi
      rw [stay, show p + 1 + i = p + (i + 1) by omega]
      exact h (i+1) (by omega)
    obtain ⟨r, moved, inside, outside, mapped⟩ :=
      ih (tail readable) (tail writable) (by omega)
    refine ⟨r, ?_, ?_, ?_, fun a => (mapped a).trans (stay a)⟩
    · simp [copy, hx, hy, moved]
    · intro i hi
      cases i with
      | zero =>
        rw [Nat.add_zero, outside _ (by omega)]
        simp [put, hx]
      | succ i =>
        rw [show dst + (i+1) = dst + 1 + i by omega, inside i (by omega)]
        simp [put, show src + (i + 1) ≠ dst by omega, show src + 1 + i = src + (i+1) by omega]
    · intro a ha
      rw [outside _ (by omega)]
      simp [put, show a ≠ dst by omega]

/-- A successful byte move requires both regions to have been mapped
from the outset. This holds even for copies that overwrite unread bytes. -/
theorem copy_mapped {m m' : Memory} {src dst n : Nat}
    (ok : copy m src dst n = some m') : Mapped m src n ∧ Mapped m dst n := by
  induction n generalizing m src dst with
  | zero => simp [Mapped]
  | succ n ih =>
    cases hx : m src with
    | none => simp [copy, hx] at ok
    | some x =>
      cases hy : m dst with
      | none => simp [copy, hx, hy] at ok
      | some y =>
        simp only [copy, hx, hy, Option.bind_eq_bind, Option.bind_some] at ok
        obtain ⟨r, w⟩ := ih ok
        have whole {p : Nat} {v : Fin 256} (head : m p = some v)
            (tail : Mapped (put m dst x) (p+1) n) : Mapped m p (n+1) := by
          intro i hi
          cases i with
          | zero => simp [head]
          | succ i =>
            have atByte := tail i (by omega)
            rw [put_mapped hy, show p + 1 + i = p + (i+1) by omega] at atByte
            exact atByte
        exact ⟨whole hx r, whole hy w⟩

theorem copy_fault {m : Memory} {src dst n : Nat}
    (hole : ¬Mapped m src n ∨ ¬Mapped m dst n) : copy m src dst n = none := by
  cases ok : copy m src dst n with
  | none => rfl
  | some m' =>
    obtain ⟨r, w⟩ := copy_mapped ok
    exact (hole.elim (fun h => h r) (fun h => h w)).elim

end Kernel.Shift
