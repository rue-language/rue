import Memory

/-! Native take on one live descriptor. The byte template has one
backward CALL, then two REP MOVSBs with the LEN write between them.
As in Score, assume a clear direction flag and separate control stack.
The output must be a fresh place. -/
namespace Kernel.Buffer
open Shift X86

def takePC := 0x3d73
def takeCode : Bytes :=
  [0x48,0x83,0xec,8] ++ Score.rel [0xe8] (takePC+4) Score.atPC ++
  [0x48,0x83,0xc4,8,                   -- restore RSP
   0x49,0x89,0xf8, 0x49,0x89,0xf1,    -- R8 = descriptor, R9 = index
   0x48,0x89,0xd7, 0x48,0x89,0xc6,    -- RDI = result, RSI = slot
   0x49,0x8b,0x48,16, 0xf3,0xa4,      -- WIDTH bytes copied out
   0x49,0xff,0x08, 0x49,0x8b,0x08,    -- DEC LEN, load new LEN
   0x4c,0x29,0xc9, 0x49,0x0f,0xaf,0x48,16, -- (new LEN - R9) * WIDTH
   0x48,0x89,0xc7, 0xf3,0xa4, 0xc3]   -- RDI = slot, move tail, RET

def Installed (image : Bytes) : Prop :=
  lookup image = some access ∧ (image.drop takePC).take 51 = takeCode

inductive Outcome where
  | done (m : Memory)
  | trapped (pc : Nat) (m : Memory)

/-- Execute the fixed instruction sequence, reloading LEN and WIDTH
from the current memory at every use. The 64-bit ALU wraps. A trap
transfers to the handler with the data memory unchanged. -/
def remove (op : Access) (m : Memory) (p i out : Nat) : Option Outcome := do
  match ← index op m p i with
  | .trap pc => return .trapped pc m
  | .address slot =>
    let width ← load m (p+16)
    let m₁ ← Shift.copy m slot out width
    let n ← load m₁ p
    let m₂ := store m₁ p ((n + modulus - 1) % modulus)
    let len ← load m₂ p
    let stride ← load m₂ (p+16)
    let count := ((len + modulus - i) % modulus * stride) % modulus
    let m₃ ← Shift.copy m₂ ((slot+width) % modulus) slot count
    return .done m₃

def execute (image : Bytes) (m : Memory) (p i out : Nat) : Option Outcome := do
  if (image.drop takePC).take 51 != takeCode then none
  remove (← lookup image) m p i out

theorem installed {image : Bytes} (ok : Installed image) (m : Memory) (p i out : Nat) :
    execute image m p i out = remove access m p i out := by
  simp [execute, ok.1, ok.2]

theorem no_write {image m p i n} (ok : Installed image)
    (len : load m p = some n) (bad : n ≤ i) (out : Nat) :
    execute image m p i out = some (.trapped Score.trapPC m) := by
  rw [installed ok]
  unfold remove
  rw [index_trap len bad]
  rfl

structure Fresh (m : Memory) (d : Desc) (out : Nat) : Prop where
  mapped : Mapped m out d.width
  fits : out + d.width < modulus
  descriptor : Apart out d.width d.ptr 48
  storage : Apart out d.width d.data d.size

def Desc.shorter (d : Desc) : Desc := {d with len := d.len - 1}
def Desc.tailBytes (d : Desc) (i : Nat) := (d.len-1-i) * d.width

/-- A frame rule on individual bytes. The previous final slot lies
outside all three writes, even when its contents are still pointers. -/
structure Removed (m m' : Memory) (d : Desc) (i out : Nat) : Prop where
  valid : Valid m' d.shorter
  result : ∀ j, j < d.width → m' (out+j) = m (d.slot i+j)
  moved : ∀ j, j < d.tailBytes i → m' (d.slot i+j) = m (d.slot i+d.width+j)
  frame : ∀ a, (a < out ∨ out+d.width ≤ a) → (a < d.ptr ∨ d.ptr+8 ≤ a) →
    (a < d.slot i ∨ d.slot i+d.tailBytes i ≤ a) → m' a = m a
  mapped : ∀ a, (m' a).isSome = (m a).isSome

theorem tail_extent {m d} (v : Valid m d) {i : Nat} (h : i < d.len) :
    d.slot i + d.tailBytes i = d.slot (d.len-1) ∧
    d.slot i + d.width + d.tailBytes i ≤ d.data + d.size := by
  have eq : d.slot i + d.tailBytes i = d.slot (d.len-1) := by
    unfold Desc.slot Desc.tailBytes
    rw [Nat.add_assoc, ← Nat.add_mul, show i+(d.len-1-i)=d.len-1 by omega]
  have hi := (extent v (i:=d.len-1) (by omega)).2
  exact ⟨eq, by omega⟩

theorem len_small {m d} (v : Valid m d) : d.len < modulus := by
  have c := Nat.mul_le_mul_left d.cap v.positive
  have b := v.room
  have k := v.count
  unfold Desc.size at b
  rw [Nat.mul_one] at c
  omega

private theorem step {a : Option α} {x : α} (eq : a = some x)
    {f : α → Option β} {r : Option β} (next : f x = r) : a.bind f = r := by
  rw [eq]; exact next

theorem remove_ok {m d image i out}
    (ok : Installed image) (v : Valid m d) (h : i < d.len) (fresh : Fresh m d out) :
    ∃ m', execute image m d.ptr i out = some (.done m') ∧ Removed m m' d i out := by
  have hd := v.separate
  have od := fresh.descriptor
  have os := fresh.storage
  unfold Apart at hd od os
  obtain ⟨lo,hi⟩ := extent v h
  have endPos := (tail_extent v h).2
  have room := v.room
  have small := len_small v
  -- First MOVSB, from the selected slot to the result place.
  obtain ⟨a, copyOut, result, sameA, mapA⟩ :=
    Shift.copy_ok (contained v.storage lo hi) fresh.mapped (by omega)
  have header (j : Nat) (hj : j+8 ≤ 48) :
      load a (d.ptr+j) = load m (d.ptr+j) :=
    load_eq (fun _ _ => sameA _ (by omega))
  have lenA : load a d.ptr = some d.len := (header 0 (by decide)).trans v.len
  -- Decrement the descriptor's length before reloading the count and stride.
  let b := store a d.ptr (d.len-1)
  have lenB : load b d.ptr = some (d.len-1) := store_load _ _ _ (by omega)
  have mapB (k : Nat) : (b k).isSome = (m k).isSome := by
    refine (mapped_write a d.ptr 8 (d.len-1) ?_ k).trans (mapA k)
    intro j hj
    rw [mapA]; exact v.descriptor j (by omega)
  have sameB (k : Nat) (away : k < d.ptr ∨ d.ptr+8 ≤ k) : b k = a k :=
    outside _ _ _ _ _ away
  have widthB : load b (d.ptr+16) = some d.width :=
    (load_eq (p:=d.ptr+16) (q:=d.ptr+16) (fun _ _ => sameB _ (by omega))).trans
      ((header 16 (by decide)).trans v.width)
  have storageB : Mapped b d.data d.size := fun j hj => (mapB _).trans (v.storage j hj)
  -- Second MOVSB. The destination can overlap the unread source range.
  obtain ⟨c, copyTail, moved, sameC, mapC⟩ := Shift.copy_ok
    (contained storageB (q:=d.slot i+d.width) (by omega) endPos)
    (contained storageB (q:=d.slot i) (k:=d.tailBytes i) lo (by omega)) (by omega)
  have invariant (k : Nat) : (c k).isSome = (m k).isSome := (mapC k).trans (mapB k)
  have frame (k : Nat) (r : k < out ∨ out+d.width ≤ k)
      (l : k < d.ptr ∨ d.ptr+8 ≤ k)
      (s : k < d.slot i ∨ d.slot i+d.tailBytes i ≤ k) : c k = m k :=
    (sameC k s).trans ((sameB k l).trans (sameA k r))
  have other (j : Nat) (start : 8 ≤ j) (stop : j+8 ≤ 48) :
      load c (d.ptr+j) = load m (d.ptr+j) :=
    load_eq (fun _ _ => frame _ (by omega) (by omega) (by omega))
  refine ⟨c, ?_, ?_, ?_, ?_, frame, invariant⟩
  · have dec : (d.len + modulus - 1) % modulus = d.len - 1 := by
      rw [show d.len + modulus - 1 = d.len - 1 + modulus by omega,
        Nat.add_mod_right, Nat.mod_eq_of_lt (by omega)]
    have sub : (d.len - 1 + modulus - i) % modulus = d.len - 1 - i := by
      rw [show d.len - 1 + modulus - i = d.len - 1 - i + modulus by omega,
        Nat.add_mod_right, Nat.mod_eq_of_lt (by omega)]
    have shift : d.slot i + d.width < modulus := by omega
    have count : (d.len-1-i) * d.width < modulus := by
      change d.tailBytes i < modulus
      omega
    rw [installed ok]
    unfold remove
    apply step (index_ok v h)
    apply step v.width
    apply step copyOut
    apply step lenA
    dsimp only
    rw [dec]
    apply step lenB
    apply step widthB
    rw [sub, Nat.mod_eq_of_lt count, Nat.mod_eq_of_lt shift]
    apply step copyTail
    rfl
  · have lenC : load c d.ptr = load b d.ptr := load_eq (fun _ _ => sameC _ (by omega))
    exact ⟨fun j hj => (invariant _).trans (v.descriptor j hj),
      fun j hj => (invariant _).trans (v.storage j hj),
      v.separate, v.bound, v.room, v.positive, Nat.le_trans (Nat.sub_le _ _) v.count,
      lenC.trans lenB, (other 8 (by decide) (by decide)).trans v.cap,
      (other 16 (by decide) (by decide)).trans v.width,
      (other 32 (by decide) (by decide)).trans v.data⟩
  · intro j hj
    rw [sameC _ (by omega), sameB _ (by omega), result _ hj]
  · intro j hj
    rw [moved _ hj, sameB _ (by omega), sameA _ (by omega)]


theorem slot_order (d : Desc) {j k : Nat} (h : j ≤ k) : d.slot j ≤ d.slot k :=
  Nat.add_le_add_left (Nat.mul_le_mul_right d.width h) _

theorem next_slot (d : Desc) (j : Nat) : d.slot (j+1) = d.slot j + d.width := by
  simp [Desc.slot, Nat.add_mul, Nat.add_assoc]

/-- Lifting the byte frame to slots also covers the stale final copy.
Deleting an element preserves the prefix and moves the suffix one place
left without touching spare capacity. -/
theorem slot_frame {m m' d i out} (r : Removed m m' d i out)
    (v : Valid m d) (h : i < d.len) (fresh : Fresh m d out)
    {j : Nat} (hj : j < d.len) (outsideSlot : j < i ∨ j = d.len-1) :
    ∀ k, k < d.width → m' (d.slot j+k) = m (d.slot j+k) := by
  have od := fresh.storage
  have hd := v.separate
  unfold Apart at *
  obtain ⟨lo, hi⟩ := extent v hj
  have bound : d.slot j+d.width ≤ d.slot i ∨ d.slot j = d.slot i + d.tailBytes i := by
    rw [← next_slot, (tail_extent v h).1]
    exact outsideSlot.imp (fun e => slot_order d e) (fun e => congrArg d.slot e)
  intro k hk
  exact r.frame _ (by omega) (by omega) (by omega)

theorem slot_shift {m m' d i out} (r : Removed m m' d i out)
    (v : Valid m d) (h : i < d.len) {j : Nat} (lo : i ≤ j) (hi : j < d.len-1) :
    ∀ k, k < d.width → m' (d.slot j+k) = m (d.slot (j+1)+k) := by
  have left := slot_order d lo
  have right := slot_order d (j:=j+1) hi
  rw [next_slot] at right
  have e := (tail_extent v h).1
  intro k hk
  rw [next_slot, show d.slot j+k=d.slot i+(d.slot j+k-d.slot i) by omega,
    r.moved _ (by omega)]
  congr 1
  omega

end Kernel.Buffer
