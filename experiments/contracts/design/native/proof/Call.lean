import Examples

/-!
A call into a validated leaf, including the caller-side load, relative
call and store instructions. The SysV call/return pair uses a valid
return address on a separate part of the stack. Each memory cell below
is one accessible, aligned u64 at RBP minus the given byte distance.
This model starts when execution reaches the first load. It neither
assumes that every call in the image targets this function nor proves
how the caller computed the four values.
-/
namespace Kernel.Call
open X86 Examples

abbrev Frame := Nat → Fin (2^64)
structure Site where
  a : Nat
  b : Nat
  c : Nat
  d : Nat
  target : Nat
  dst : Nat
  deriving DecidableEq, Repr

/-- All six disp32 fields used here are negative. Return their magnitudes. -/
def back : Bytes → Option (Nat × Bytes)
  | a :: b :: c :: d :: rest =>
    if a < 256 ∧ b < 256 ∧ c < 256 ∧ 128 ≤ d ∧ d < 256 then
      some (2^32 - (a + 256 * (b + 256 * (c + 256 * d))), rest)
    else none
  | _ => none

/-- ModR/M 10 rrr 101 specifies a word at RBP plus a signed disp32. -/
def slot (opcode reg : Nat) : Bytes → Option (Nat × Bytes)
  | 0x48 :: op :: m :: rest => do
    if op != opcode || m != 0x85 + 8*reg then none
    let (n, tail) ← back rest
    if n % 8 != 0 then none
    return (n,tail)
  | _ => none

/-- Decode four loads into RDI, RSI, RDX, RCX, CALL rel32 and a store
from RAX. CALL uses the PC after its five bytes as the displacement base. -/
def decodeSite (pc : Nat) (bytes : Bytes) : Option Site := do
  let (a,t₁) ← slot 0x8b 7 bytes
  let (b,t₂) ← slot 0x8b 6 t₁
  let (c,t₃) ← slot 0x8b 2 t₂
  let (d,0xe8::t₄) ← slot 0x8b 1 t₃ | none
  let (n,t₅) ← back t₄
  if n > pc + 33 then none
  let (dst,[]) ← slot 0x89 0 t₅ | none
  return ⟨a,b,c,d,pc + 33 - n,dst⟩

def args (site : Site) (f : Frame) : Args
  | .a => f site.a | .b => f site.b | .c => f site.c | .d => f site.d

def write (f : Frame) (d n : Nat) : Frame :=
  fun i => if i = d then Fin.ofNat (2^64) n else f i

/-- The PC and the target are offsets from the same base in a flat
executable mapping. Running out of bytes or fuel cannot report success. -/
def invoke (pc : Nat) (siteBytes image : Bytes) (f : Frame) (fuel : Nat) (initial : State) :
    Option (Nat × Frame) := do
  let site ← decodeSite pc siteBytes
  let n ← run fuel (image.drop site.target) {initial with args := args site f}
  return (pc + 40, write f site.dst n)

/-- General composition. A validated function and a decoded caller
targeting it give the source result in the decoded destination and
preserve every other word in the caller's modeled memory. -/
theorem compose {text code image t site pc caller}
    (valid : checkImage text code image = some t)
    (decoded : decodeSite pc caller = some site)
    (target : site.target = 4096)
    (f : Frame) (initial : State) :
    ∃ n, eval (args site f) t = some n ∧ n < 2^64 ∧
      invoke pc caller image f code.length initial =
        some (pc + 40, write f site.dst n) := by
  obtain ⟨_,_,n,h,b,machine⟩ := image_sound valid {initial with args := args site f}
  refine ⟨n,h,b,?_⟩
  simp only [invoke, decoded, Option.bind_eq_bind, Option.bind_some, target, machine]
  rfl

theorem store_exact (f : Frame) (d n : Nat) (lt : n < 2^64) :
    (write f d n d).val = n ∧ ∀ i, i ≠ d → write f d n i = f i := by
  simp [write, Fin.ofNat, Nat.mod_eq_of_lt lt]
  intro i h
  simp [h]

/-- This is the reviewed layout in the MIDI application. The four
offsets are the candidate attack count and velocity sum, then those
of the incumbent. The destination is a temporary, distinct from each. -/
def midiPC := 0x33d6
def midiSite : Site := ⟨152,176,48,64,4096,184⟩

def matchesMidi (image : Bytes) : Bool :=
  decide (decodeSite midiPC ((image.drop midiPC).take 40) = some midiSite) &&
  decide ((image.drop 4096).take rankBytes.length = rankBytes)

/-- The native application claim begins with four arbitrary words at
the reviewed stack slots. It ends with the exact policy result in the
fifth slot, immediately after the store, even in the case of a tie. -/
theorem audition {image} (ok : matchesMidi image = true) (f : Frame) (s : State) :
    invoke midiPC ((image.drop midiPC).take 40) image f rankBytes.length s =
      some (midiPC + 40, write f 184 (wins (f 152).val (f 176).val (f 48).val (f 64).val)) := by
  simp only [matchesMidi, Bool.and_eq_true_iff, decide_eq_true_eq] at ok
  have installedRank : checkImage rankText rankBytes image = some rank := by
    simp [checkImage,checked_rank,ok.2]
  obtain ⟨n,e,_,result⟩ := compose installedRank ok.1 rfl f s
  have law := ranking_rule (args midiSite f)
  rw [e] at law
  rw [Option.some.inj law] at result
  exact result

end Kernel.Call
