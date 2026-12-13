import RueData.Layout

/-! A private 64-bit argument identifies a value stored either in packed
memory or in descending word slots. The top bit distinguishes the two.
The address range assumption is explicit. No alignment is required. -/
namespace RueData.Handle
open Layout

def sign : Nat := 9223372036854775808
def mask : Nat := 18446744073709551615

inductive Rep where
  | bytes
  | stack
  deriving DecidableEq, Repr

def encode (r : Rep) (base : Nat) : Nat :=
  match r with
  | .bytes => base
  | .stack => mask - base

def decode (h : Nat) : Rep × Nat :=
  if h < sign then (.bytes, h) else (.stack, mask - h)

theorem fits (r : Rep) (base : Nat) (ok : base < sign) :
    encode r base ≤ mask := by
  cases r <;> simp [encode, sign, mask] at * <;> omega

private theorem negative (base : Nat) (ok : base < sign) : ¬mask - base < sign := by
  simp only [sign, mask] at *
  omega

theorem round_trip (r : Rep) (base : Nat) (ok : base < sign) :
    decode (encode r base) = (r, base) := by
  cases r with
  | bytes => exact if_pos ok
  | stack =>
    simp [encode, decode, negative base ok]
    simp only [sign, mask] at *
    omega

/-- Reborrowing advances the encoded handle in both cases, even though
the physical stack address decreases. -/
def advance (h : Nat) (fields : Slots) : Nat :=
  h + if h < sign then fields.sum else 8 * fields.length

def valid (r : Rep) (base : Nat) (fields : Slots) : Prop :=
  base < sign ∧ match r with
  | .bytes => base + fields.sum < sign
  | .stack => 8 * fields.length ≤ base

def field (r : Rep) (base : Nat) (fields : Slots) : Nat :=
  match r with
  | .bytes => base + fields.sum
  | .stack => base - 8 * fields.length

theorem subloan (r : Rep) (base : Nat) (fields : Slots) (ok : valid r base fields) :
    let h := advance (encode r base) fields
    h ≤ mask ∧ decode h = (r, field r base fields) := by
  have inRange : field r base fields < sign := by
    cases r <;> simp only [valid, field] at * <;> omega
  have step : advance (encode r base) fields = encode r (field r base fields) := by
    cases r with
    | bytes => simp [advance, encode, field, ok.1]
    | stack =>
      simp [advance, encode, field, negative base ok.1]
      simp only [valid, sign, mask] at *
      omega
  rw [step]
  exact ⟨fits _ _ inRange, round_trip _ _ inRange⟩

theorem compose (r : Rep) (base : Nat) (a b : Slots) (ok : valid r base a) :
    advance (advance (encode r base) a) b = advance (encode r base) (a ++ b) := by
  cases r with
  | bytes =>
    have h : base + a.sum < sign := ok.2
    simp [advance, encode, ok.1, h, Nat.add_assoc]
  | stack =>
    have h : ¬mask - base + 8 * a.length < sign := by
      have := negative base ok.1
      omega
    simp [advance, encode, negative base ok.1, h, Nat.mul_add, Nat.add_assoc]

/-- Load through an encoded pointer. In the byte branch the list begins
at address zero. The other branch models an existing stack word by its
address. The packed case never consults this function. -/
def load (bytes : List UInt8) (words : Nat → Nat) (h : Nat) (ws : Slots) (i : Nat) : Nat :=
  match decode h with
  | (.bytes, base) => read ws (bytes.drop base) i
  | (.stack, base) => words (base - 8 * i)

/-- A borrowed field of a packed struct can be decoded in place. All of
the field's own slots are preserved, even if there are unrelated bytes
at either end. This uses the same packing and read operations as the
executable collection model. -/
theorem bytes_read {before widths xs ys : List Nat} {front data : List UInt8}
    (prefixOk : pack before xs = some front) (fieldOk : pack widths ys = some data)
    (lo hi : List UInt8) (words : Nat → Nat) (i : Nat)
    (ok : valid .bytes lo.length before) :
    load (lo ++ front ++ data ++ hi) words (advance (encode .bytes lo.length) before) widths i =
      slot ys i := by
  unfold load
  rw [(subloan _ _ _ ok).2]
  change read widths ((lo ++ front ++ data ++ hi).drop (lo.length + before.sum)) i = _
  rw [← (pack_length prefixOk).2, ← List.length_append, List.append_assoc, List.drop_left]
  exact read_pack fieldOk hi i

theorem stack_read (base : Nat) (before widths : Slots) (bytes : List UInt8)
    (words : Nat → Nat) (i : Nat) (ok : valid .stack base before) :
    load bytes words (advance (encode .stack base) before) widths i =
      words (base - 8 * (before.length + i)) := by
  unfold load
  rw [(subloan _ _ _ ok).2]
  simp [field, Nat.sub_sub, Nat.mul_add]

/-- Adding a packed byte offset to a word-layout handle is wrong.
In the running example the field starts after a single u8. -/
theorem wrong_offset :
    decode (encode .stack 4096 + 1) = (.stack, 4095) ∧
    decode (advance (encode .stack 4096) [1]) = (.stack, 4088) := by decide +kernel

end RueData.Handle
