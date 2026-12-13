import RueData.Core

/-! Packing nominal data into collection elements. A slot is one logical
word. The layout lists its storage width in bytes. A variant widens slots
by **position**, including the slots of any nested tags. -/
namespace RueData
namespace Layout

abbrev Slots := List Nat
abbrev Table := List (String × Slots)

def scalarWidth : RueFlow.Ty → Nat
  | .bool | .u8 => 1
  | .u16 => 2
  | .u32 => 4
  | .u64 => 8

def shape (table : Table) : Ty → Option Slots
  | .scalar ty => some [scalarWidth ty]
  | .named name => table.lookup name

def overlay : Slots → Slots → Slots
  | [], ys => ys
  | x :: xs, [] => x :: xs
  | x :: xs, y :: ys => max x y :: overlay xs ys

def payloadSlots (members : List Slots) : Slots :=
  members.foldr overlay []

def extend (table : Table) (d : Decl) : Option Table := do
  let members ← d.members.mapM fun m => match m.ty with
    | some t => shape table t
    | none => if d.isEnum then some [] else none
  let ws := if d.isEnum then 1 :: payloadSlots members else members.flatten
  guard (0 < ws.length && ws.length ≤ 17)
  return (d.name, ws) :: table

/-- Only preceding definitions are available when calculating a layout.
Schema well-formedness, including unique names, is checked separately. -/
def build (types : Schema) : Option Table :=
  types.foldlM extend []

def offset (ws : Slots) (i : Nat) : Nat := (ws.take i).sum

/-- Every recursive descent crosses a reference to an earlier declaration.
One more level suffices for scalar leaves. Fill the inactive words of each
nested variant before concatenating it with the next field. -/
def words (types : Schema) (table : Table) : Nat → Value → Option (List Nat)
  | 0, _ => none
  | _ + 1, .atom x => some [x.n]
  | n + 1, .record name fields => do
    let d ← getDecl types name
    guard (!d.isEnum && fieldsOk d.members fields)
    return (← fields.mapM (words types table n)).flatten
  | n + 1, .variant name tag payload => do
    let d ← getDecl types name
    let m ← d.member tag
    guard (d.isEnum && m.accepts payload)
    let i := d.members.findIdx (·.name == tag)
    let ws ← table.lookup name
    let vs ← match payload with
      | none => some []
      | some v => words types table n v
    guard (vs.length + 1 ≤ ws.length)
    return i :: (vs ++ List.replicate (ws.length - (vs.length + 1)) 0)

def little : Nat → Nat → List UInt8
  | 0, _ => []
  | w + 1, x => x.toUInt8 :: little w (x / 256)

def pack : Slots → List Nat → Option (List UInt8)
  | [], [] => some []
  | w :: ws, x :: xs => do
    guard (x < 256 ^ w)
    return little w x ++ (← pack ws xs)
  | _, _ => none

end Layout

/-- Slot widths in source order, for comparison with other compilers. -/
def layouts (types : Schema) : Option (List (List Nat)) := do
  let table ← Layout.build types
  return table.reverse.map Prod.snd

/-- Bytes in ascending address order within one array or buffer element. -/
def packed (types : Schema) (v : Value) : Option (List UInt8) := do
  let table ← Layout.build types
  let ws ← Layout.shape table v.ty
  let vs ← Layout.words types table (types.length + 1) v
  Layout.pack ws vs

namespace Layout

/-- Treat an absent payload position as having width zero. -/
def slot (xs : List Nat) (i : Nat) := xs[i]?.getD 0

theorem overlay_length (xs ys : Slots) :
    (overlay xs ys).length = max xs.length ys.length := by
  induction xs generalizing ys with
  | nil => simp [overlay]
  | cons x xs ih =>
    cases ys with
    | nil => simp [overlay]
    | cons y ys => simp [overlay, ih, Nat.succ_max_succ]

theorem overlay_slot (xs ys : Slots) (i : Nat) :
    slot (overlay xs ys) i = max (slot xs i) (slot ys i) := by
  induction xs generalizing ys i with
  | nil => simp [overlay, slot]
  | cons x xs ih =>
    cases ys with
    | nil => simp [overlay, slot]
    | cons y ys =>
      cases i with
      | zero => simp [overlay, slot]
      | succ i => exact ih ys i

theorem payload_length (members : List Slots) (a : Slots) (ha : a ∈ members) :
    a.length ≤ (payloadSlots members).length := by
  induction members with
  | nil => contradiction
  | cons x xs ih =>
    change a.length ≤ (overlay x (payloadSlots xs)).length
    rw [overlay_length]
    rcases List.mem_cons.mp ha with rfl | h
    · exact Nat.le_max_left ..
    · exact Nat.le_trans (ih h) (Nat.le_max_right ..)

/-- A pointwise least upper bound. No variant's payload can be truncated,
and no smaller width would suffice at a position holding a widest slot. -/
theorem payload_minimal (members : List Slots) (i w : Nat) :
    slot (payloadSlots members) i ≤ w ↔ ∀ a ∈ members, slot a i ≤ w := by
  induction members with
  | nil => simp [payloadSlots, slot]
  | cons x xs ih =>
    change slot (overlay x (payloadSlots xs)) i ≤ w ↔ _
    simp [overlay_slot, Nat.max_le, ih]

theorem payload_slot (members : List Slots) (a : Slots) (ha : a ∈ members) (i : Nat) :
    slot a i ≤ slot (payloadSlots members) i :=
  (payload_minimal members i _).mp (Nat.le_refl _) a ha

theorem offset_succ (ws : Slots) (i : Nat) :
    offset ws (i + 1) = offset ws i + slot ws i := by
  unfold offset slot
  rw [List.take_add_one, List.sum_append]
  cases ws[i]? <;> simp

theorem slot_in_stride (ws : Slots) (i : Nat) :
    offset ws i + slot ws i ≤ ws.sum := by
  rw [← offset_succ]
  have total := congrArg List.sum (List.take_append_drop (i + 1) ws)
  rw [List.sum_append] at total
  exact total ▸ Nat.le_add_right _ _

def fromLittle : List UInt8 → Nat
  | [] => 0
  | b :: tail => b.toNat + 256 * fromLittle tail

@[simp] theorem little_length (w n : Nat) :
    (little w n).length = w := by
  induction w generalizing n <;> simp_all [little]

theorem fromLittle_little (w n : Nat) (fits : n < 256 ^ w) :
    fromLittle (little w n) = n := by
  induction w generalizing n with
  | zero => simp at fits; simp [little, fromLittle, fits]
  | succ w ih =>
    rw [Nat.pow_succ] at fits
    have rest := (Nat.div_lt_iff_lt_mul (by decide : 0 < 256)).mpr fits
    rw [little, fromLittle, ih _ rest]
    change (UInt8.ofNat n).toNat + 256 * (n / 256) = n
    rw [UInt8.toNat_ofNat']
    exact Nat.mod_add_div n 256

theorem pack_cons {w x : Nat} {ws vs : List Nat} {bytes : List UInt8} :
    pack (w :: ws) (x :: vs) = some bytes ↔
    x < 256 ^ w ∧ ∃ rest, pack ws vs = some rest ∧ bytes = little w x ++ rest := by
  by_cases h : x < 256 ^ w
  · cases hp : pack ws vs <;> simp [pack, guard, h, hp, eq_comm]
  · simp [pack, guard, h, failure]

theorem pack_length {ws vs : List Nat} {bytes : List UInt8}
    (ok : pack ws vs = some bytes) : vs.length = ws.length ∧ bytes.length = ws.sum := by
  induction ws generalizing vs bytes with
  | nil => cases vs <;> simp_all [pack]
  | cons w ws ih =>
    cases vs with
    | nil => contradiction
    | cons x vs =>
      obtain ⟨_, rest, tail, rfl⟩ := pack_cons.mp ok
      obtain ⟨len, stride⟩ := ih tail
      simp [len, stride]

/-- Random access to a logical word at its own byte offset. -/
def read (ws : Slots) (bytes : List UInt8) (i : Nat) : Nat :=
  fromLittle ((bytes.drop (offset ws i)).take (slot ws i))

/-- A load at any slot recovers exactly the corresponding original word.
Even arbitrary bytes from a neighboring element leave the result unchanged. -/
theorem read_pack {ws vs : List Nat} {bytes : List UInt8}
    (ok : pack ws vs = some bytes) (suffix : List UInt8) (i : Nat) :
    read ws (bytes ++ suffix) i = slot vs i := by
  induction ws generalizing vs bytes i with
  | nil => cases vs <;> simp_all [pack, read, slot, fromLittle]
  | cons w ws ih =>
    cases vs with
    | nil => contradiction
    | cons x vs =>
      obtain ⟨fits, rest, tail, rfl⟩ := pack_cons.mp ok
      rw [List.append_assoc]
      cases i with
      | zero =>
        have front := @List.take_left UInt8 (little w x) (rest ++ suffix)
        rw [little_length] at front
        change fromLittle (((little w x ++ (rest ++ suffix)).drop 0).take w) = x
        rw [List.drop_zero, front, fromLittle_little w x fits]
      | succ i =>
        have skip := @List.drop_left UInt8 (little w x) (rest ++ suffix)
        rw [little_length] at skip
        change fromLittle (((little w x ++ (rest ++ suffix)).drop
          (w + offset ws i)).take (slot ws i)) = slot vs i
        rw [← List.drop_drop, skip]
        exact ih tail i

theorem pack_zeroes (ws : Slots) :
    ∃ bytes, pack ws (List.replicate ws.length 0) = some bytes := by
  induction ws with
  | nil => exact ⟨[], rfl⟩
  | cons w ws ih =>
    obtain ⟨rest, h⟩ := ih
    rw [List.length_cons, List.replicate_succ]
    exact ⟨_, pack_cons.mpr ⟨Nat.pow_pos (by decide), rest, h, rfl⟩⟩

theorem pack_widen {small vs : List Nat} {bytes : List UInt8}
    (ok : pack small vs = some bytes) (large : Slots)
    (len : small.length ≤ large.length) (wider : ∀ i, slot small i ≤ slot large i) :
    ∃ out, pack large (vs ++ List.replicate (large.length - small.length) 0) = some out := by
  induction small generalizing large vs bytes with
  | nil =>
    cases vs with
    | nil => simpa using pack_zeroes large
    | cons x vs => contradiction
  | cons w small ih =>
    cases vs with
    | nil => contradiction
    | cons x vs =>
      cases large with
      | nil => contradiction
      | cons z large =>
        obtain ⟨fits, rest, tail, _⟩ := pack_cons.mp ok
        have next : ∀ i, slot small i ≤ slot large i := fun i => wider (i + 1)
        obtain ⟨out, h⟩ := ih tail large (Nat.le_of_succ_le_succ len) next
        have bigger : x < 256 ^ z :=
          Nat.lt_of_lt_of_le fits (Nat.pow_le_pow_right (by decide) (wider 0))
        simp only [List.length_cons, Nat.succ_sub_succ_eq_sub, List.cons_append]
        exact ⟨_, pack_cons.mpr ⟨bigger, out, h, rfl⟩⟩

theorem slot_padding (vs : Slots) (n i : Nat) :
    slot (vs ++ List.replicate n 0) i = slot vs i := by
  by_cases h : i < vs.length
  · simp [slot, List.getElem?_append_left h]
  · have hi := Nat.le_of_not_gt h
    simp only [slot, List.getElem?_append_right hi, List.getElem?_eq_none hi,
      List.getElem?_replicate]
    split <;> rfl

/-- Any payload storable by itself fits in its enum, including nested tags.
The representation uses exactly the stride and every inactive slot reads 0. -/
theorem pack_variant {members : List Slots} {a vs : Slots} {bytes : List UInt8}
    (present : a ∈ members) (ok : pack a vs = some bytes)
    (tag : Nat) (fits : tag < 256) :
    let ws := payloadSlots members
    ∃ out, pack (1 :: ws) (tag :: (vs ++ List.replicate (ws.length - vs.length) 0)) = some out ∧
      out.length = 1 + ws.sum ∧ ∀ suffix i, read (1 :: ws) (out ++ suffix) i = slot (tag :: vs) i := by
  intro ws
  obtain ⟨rest, h⟩ := pack_widen ok ws (payload_length _ _ present) (payload_slot _ _ present)
  rw [← (pack_length ok).1] at h
  have good := (pack_cons (w := 1) (x := tag) (bytes := little 1 tag ++ rest)).mpr ⟨fits, rest, h, rfl⟩
  refine ⟨_, good, (pack_length good).2, ?_⟩
  intro suffix i
  rw [read_pack good]
  cases i with
  | zero => rfl
  | succ i => exact slot_padding _ _ i

/-- Concatenating field layouts yields the concatenation of the encoded
fields. No padding is introduced at a record boundary. -/
theorem pack_append {a b xs ys : List Nat} {p q : List UInt8}
    (left : pack a xs = some p) (right : pack b ys = some q) :
    pack (a ++ b) (xs ++ ys) = some (p ++ q) := by
  induction a generalizing xs p with
  | nil =>
    cases xs with
    | nil =>
      have h : [] = p := Option.some.inj left
      subst p
      exact right
    | cons x xs => contradiction
  | cons w a ih =>
    cases xs with
    | nil => contradiction
    | cons x xs =>
      obtain ⟨fits, rest, tail, rfl⟩ := pack_cons.mp left
      exact pack_cons.mpr ⟨fits, rest ++ q, ih tail, List.append_assoc ..⟩

/-- Array indices run from high addresses to low addresses. Slot numbers
within an element run from low to high. Offsets start at the lowest byte. -/
def address (ws : Slots) (count i k : Nat) : Nat :=
  (count - (i + 1)) * ws.sum + offset ws k

theorem disjoint_elements (ws : Slots) (count i j k l : Nat) (before : i < j) (valid : j < count) :
    address ws count j k + slot ws k ≤ address ws count i l := by
  have row : count - (j + 1) + 1 ≤ count - (i + 1) := by omega
  have bound := Nat.mul_le_mul_right ws.sum row
  rw [Nat.succ_mul] at bound
  unfold address
  have := slot_in_stride ws k
  omega

/-- In a packed collection, read the logical word at a particular index. -/
def load (ws : Slots) (count : Nat) (data : List UInt8) (i k : Nat) : Nat :=
  fromLittle ((data.drop (address ws count i k)).take (slot ws k))

theorem load_pack {ws vs : List Nat} {bytes : List UInt8}
    (ok : pack ws vs = some bytes) (count i : Nat) (lo hi : List UInt8)
    (position : lo.length = (count - (i + 1)) * ws.sum) (k : Nat) :
    load ws count (lo ++ bytes ++ hi) i k = slot vs k := by
  unfold load address
  rw [← position, ← List.drop_drop, List.append_assoc, List.drop_left]
  exact read_pack ok hi k

/-- Connect the public packing function to both the stride and the bytes
at each physical index. This covers every successfully serialized value. -/
theorem packed_reads {types : Schema} {v : Value} {bytes : List UInt8}
    (ok : packed types v = some bytes) :
    ∃ table ws vs, build types = some table ∧ shape table v.ty = some ws ∧
      words types table (types.length + 1) v = some vs ∧
      vs.length = ws.length ∧ bytes.length = ws.sum ∧
      ∀ count i (lo hi : List UInt8),
        lo.length = (count - (i + 1)) * ws.sum →
        ∀ k, load ws count (lo ++ bytes ++ hi) i k = slot vs k := by
  simp only [packed, Bind.bind, Option.bind_eq_some_iff] at ok
  obtain ⟨table, ht, ws, hs, vs, hv, result⟩ := ok
  obtain ⟨len, stride⟩ := pack_length result
  exact ⟨table, ws, vs, ht, hs, hv, len, stride, load_pack result⟩

-- The first variant payload has two small fields. The second payload
-- widens only the first slot. The following bool remains at byte seven.
private def fixture : Schema := [
  ⟨"Pair", false, [
    ⟨"a", some (.scalar .u8), RueFlow.domain .u8⟩,
    ⟨"b", some (.scalar .u16), RueFlow.domain .u16⟩]⟩,
  ⟨"Choice", true, [
    ⟨"Empty", none, RueFlow.domain .u64⟩,
    ⟨"Pair", some (.named "Pair"), RueFlow.domain .u64⟩,
    ⟨"Wide", some (.scalar .u32), RueFlow.domain .u32⟩]⟩,
  ⟨"Envelope", false, [
    ⟨"item", some (.named "Choice"), RueFlow.domain .u64⟩,
    ⟨"ok", some (.scalar .bool), RueFlow.domain .bool⟩]⟩]

example : layouts fixture = some [[1, 2], [1, 4, 2], [1, 4, 2, 1]] := by decide +kernel

example : packed fixture (.variant "Choice" "Empty" none) = some [0, 0, 0, 0, 0, 0, 0] := by
  decide +kernel

example : packed fixture (.variant "Choice" "Wide" (some (.atom ⟨.u32, 0x01020304, by decide⟩))) =
    some [2, 4, 3, 2, 1, 0, 0] := by decide +kernel

example : packed fixture (.record "Envelope" [
    .variant "Choice" "Pair" (some (.record "Pair" [
      .atom ⟨.u8, 254, by decide⟩, .atom ⟨.u16, 0xbeef, by decide⟩])),
    .atom (RueFlow.truth true)]) = some [1, 254, 0, 0, 0, 239, 190, 1] := by decide +kernel

end Layout
end RueData
