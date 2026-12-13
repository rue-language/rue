import Memory

/-! Refine the score reader using the installed helper, a descriptor
and the three little-endian words copied by REP MOVSQ. -/
namespace Kernel.Buffer
open Shift X86

structure AtAttack (m : Memory) (p : Nat) (x : Score.Attack) : Prop where
  tick : load m p = some x.tick.val
  key : load m (p+8) = some x.key.val
  velocity : load m (p+16) = some x.velocity.val

structure Borrowed (m : Memory) (d : Desc) (xs : List Score.Attack) : Prop where
  valid : Valid m d
  width : d.width = 24
  len : d.len = xs.length
  contents : ∀ i (h : i < xs.length), AtAttack m (d.slot i) xs[i]

def attack (m : Memory) (p : Nat) : Option Score.Attack := do
  let tick ← load m p
  let key ← load m (p+8)
  let velocity ← load m (p+16)
  if h : tick < 2^64 ∧ key < 128 ∧ velocity < 128 then
    some ⟨⟨tick,h.1⟩,⟨key,h.2.1⟩,⟨velocity,h.2.2⟩⟩
  else none

theorem read_attack {m p x} (a : AtAttack m p x) : attack m p = some x := by
  simp [attack, a.tick, a.key, a.velocity]

def reader (image : Bytes) (m : Memory) : Score.Reader where
  len := load m
  fetch := fun p i => do
    let helper ← lookup image
    let .address q ← index helper m p i | none
    attack m q

theorem fetch_ok {m d xs image} (b : Borrowed m d xs)
    (ok : lookup image = some access) :
    Score.Represents (reader image m) d.ptr xs := by
  refine ⟨b.valid.len.trans (congrArg some b.len), ?_⟩
  intro i
  by_cases h : i < xs.length
  · have ix := index_ok b.valid (i:=i) (by rw [b.len]; exact h)
    simp [reader, ok, ix, read_attack (b.contents i h), List.getElem?_eq_getElem h]
  · have ix := index_trap (op:=access) b.valid.len (i:=i) (by rw [b.len]; omega)
    simp [reader, ok, ix, List.getElem?_eq_none (by omega : xs.length ≤ i)]

/-- Validated indexed loads on the actual image replace the assumption
that indexed reads magically return the corresponding list element. -/
theorem borrowed_decision {m d xs image} (b : Borrowed m d xs)
    (atOk : lookup image = some access)
    (ok : Score.matchesScore image = true) (rank : Call.matchesMidi image = true)
    (f : Call.Frame) (ptr : (f 112).val = d.ptr) (scratch : Score.Slots)
    (s : State) (limit : xs.length ≤ 8192) :
    ∃ out, Score.runAt (reader image m) f scratch s image = some (Call.midiPC + 40, out) ∧
      (out 184).val = Examples.wins xs.length (Score.total xs) (f 48).val (f 64).val ∧
      out 48 = f 48 ∧ out 64 = f 64 :=
  Score.decision ok rank _ _ _ _ (by rw [ptr]; exact fetch_ok b atOk) limit

end Kernel.Buffer
