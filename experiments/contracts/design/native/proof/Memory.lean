import Shift
import Score

/-! Little-endian, byte-addressed memory. A missing byte means a fault.
Only the descriptor ranges and live slots mentioned in a theorem must
be mapped. Addresses and offset arithmetic are checked before using
unbounded natural-number intervals in the proof. -/
namespace Kernel.Buffer
open Shift X86

abbrev modulus := 2^64

def read (m : Memory) (p : Nat) : Nat → Option Nat
  | 0 => some 0
  | n+1 => do
    let lo ← m p
    let hi ← read m (p+1) n
    return lo.val + 256 * hi

def load (m : Memory) (p : Nat) := read m p 8

def write (m : Memory) (p : Nat) : Nat → Nat → Memory
  | 0, _ => m
  | n+1, x => write (Shift.put m p (Fin.ofNat 256 x)) (p+1) n (x/256)

def store (m : Memory) (p x : Nat) := write m p 8 x

theorem read_eq {m₁ m₂ : Memory} {p q n : Nat}
    (same : ∀ i, i < n → m₁ (p+i) = m₂ (q+i)) : read m₁ p n = read m₂ q n := by
  induction n generalizing p q with
  | zero => rfl
  | succ n ih =>
    have l : m₁ p = m₂ q := same 0 (by omega)
    have h := ih (p:=p+1) (q:=q+1) (fun i hi => by
      rw [show p+1+i=p+(i+1) by omega, show q+1+i=q+(i+1) by omega]
      exact same (i+1) (by omega))
    simp [read, l, h]

theorem load_eq {m₁ m₂ : Memory} {p q : Nat}
    (same : ∀ i, i < 8 → m₁ (p+i) = m₂ (q+i)) : load m₁ p = load m₂ q :=
  read_eq same

theorem outside (m : Memory) (p n x a : Nat) (away : a < p ∨ p+n ≤ a) :
    write m p n x a = m a := by
  induction n generalizing m p x with
  | zero => rfl
  | succ n ih =>
    rw [write, ih _ _ _ (by omega)]
    simp [Shift.put, show a ≠ p by omega]

theorem roundtrip (m : Memory) (p n x : Nat) (small : x < 256^n) :
    read (write m p n x) p n = some x := by
  induction n generalizing m p x with
  | zero => simp [read, show x = 0 by simpa using small]
  | succ n ih =>
    have h : x / 256 < 256^n := (Nat.div_lt_iff_lt_mul (by decide)).mpr
      (by simpa [Nat.pow_succ] using small)
    rw [write, read, outside _ _ _ _ _ (by omega), ih _ _ _ h]
    simp [Shift.put, Fin.ofNat, Nat.mod_add_div]

theorem store_load (m : Memory) (p x : Nat) (small : x < modulus) :
    load (store m p x) p = some x :=
  roundtrip m p 8 x small

theorem mapped_write (m : Memory) (p n x : Nat) (mapped : Mapped m p n) (a : Nat) :
    (write m p n x a).isSome = (m a).isSome := by
  induction n generalizing m p x with
  | zero => rfl
  | succ n ih =>
    have stay (j : Nat) : (Shift.put m p (Fin.ofNat 256 x) j).isSome = (m j).isSome := by
      by_cases e : j = p
      · subst j; simp [Shift.put]; exact mapped 0 (by omega)
      · simp [Shift.put, e]
    rw [write, ih, stay]
    intro i hi
    rw [stay, show p+1+i=p+(i+1) by omega]
    exact mapped _ (by omega)

def Apart (p n q k : Nat) : Prop := p+n ≤ q ∨ q+k ≤ p

structure Desc where
  ptr : Nat
  len : Nat
  cap : Nat
  width : Nat
  data : Nat

def Desc.slot (d : Desc) (i : Nat) := d.data + i * d.width
def Desc.size (d : Desc) := d.cap * d.width

structure Valid (m : Memory) (d : Desc) : Prop where
  descriptor : Mapped m d.ptr 48
  storage : Mapped m d.data d.size
  separate : Apart d.ptr 48 d.data d.size
  bound : d.ptr + 48 < modulus
  room : d.data + d.size < modulus
  positive : 0 < d.width
  count : d.len ≤ d.cap
  len : load m d.ptr = some d.len
  cap : load m (d.ptr+8) = some d.cap
  width : load m (d.ptr+16) = some d.width
  data : load m (d.ptr+32) = some d.data

theorem extent {m : Memory} {d : Desc} (v : Valid m d) {i : Nat} (h : i < d.len) :
    d.data ≤ d.slot i ∧ d.slot i + d.width ≤ d.data + d.size := by
  have c := Nat.mul_le_mul_right d.width (Nat.le_trans h v.count)
  change (i+1)*d.width ≤ d.cap*d.width at c
  rw [Nat.succ_mul] at c
  unfold Desc.slot Desc.size
  omega

theorem contained {m : Memory} {p n q k : Nat} (h : Mapped m p n)
    (lo : p ≤ q) (hi : q+k ≤ p+n) : Mapped m q k := by
  intro j hj
  rw [show q+j=p+(q+j-p) by omega]
  exact h _ (by omega)

-- The exact CMP / JAE / MOV / IMUL / ADD / RET form. Decode both
-- displacements from the installed bytes, including the JAE target.
structure Access where
  faultPC : Nat
  stride : Nat
  base : Nat
  deriving DecidableEq, Repr

def decodeAt (pc : Nat) : Bytes → Option Access
  | [0x48,0x3b,0x37,0x0f,0x83,a,b,c,d,0x48,0x8b,0x47,w,
      0x48,0x0f,0xaf,0xc6,0x48,0x03,0x47,p,0xc3] =>
    if a < 256 ∧ b < 256 ∧ c < 256 ∧ d < 128 ∧ w < 128 ∧ p < 128 then
      some ⟨pc + 9 + (a + 256*(b + 256*(c + 256*d))), w, p⟩
    else none
  | _ => none

def access : Access := ⟨Score.trapPC, 16, 32⟩
def lookup (image : Bytes) := decodeAt Score.atPC ((image.drop Score.atPC).take 22)

inductive Result where
  | address (a : Nat)
  | trap (pc : Nat)
  deriving Repr, DecidableEq

/-- CMP compares RSI with the length as unsigned words. The low product
of IMUL and the ADD each wrap independently. A missing byte is distinct
from a control transfer to the trap routine. -/
def index (op : Access) (m : Memory) (p i : Nat) : Option Result := do
  let n ← load m p
  if i ≥ n then return .trap op.faultPC
  let width ← load m ((p + op.stride) % modulus)
  let base ← load m ((p + op.base) % modulus)
  return .address ((base + (i * width) % modulus) % modulus)

theorem index_ok {m : Memory} {d : Desc} (v : Valid m d) {i : Nat} (h : i < d.len) :
    index access m d.ptr i = some (.address (d.slot i)) := by
  have e := (extent v h).2
  have room := v.room
  have bound := v.bound
  unfold Desc.slot at *
  have a : d.ptr+16 < modulus := by omega
  have b : d.ptr+32 < modulus := by omega
  have k : d.data+i*d.width < modulus := by omega
  simp [index, access, v.len, Nat.not_le.mpr h, Nat.mod_eq_of_lt a, Nat.mod_eq_of_lt b,
    v.width, v.data, Nat.mod_eq_of_lt k]

/-- Bounds failure requires only LEN. Even reading a missing data pointer
would give a different result. -/
theorem index_trap {op : Access} {m : Memory} {p i n : Nat}
    (len : load m p = some n) (h : n ≤ i) :
    index op m p i = some (.trap op.faultPC) := by
  simp [index, len, h]

end Kernel.Buffer
