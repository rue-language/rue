import Correct

/-!
Validation takes independent source and machine bytes. A simple parser
proposes a witness. Reprinting that witness must reproduce every byte of
the reviewed source. Equality with the encoding covers the entire function,
including both subtrees and all jump displacements. No debug metadata,
asserted facts, producer output other than the bytes or bundled proofs
are inputs.
-/
namespace Kernel
open X86

def parseVar : Nat → Option Var
  | 97 => some .a | 98 => some .b | 99 => some .c | 100 => some .d
  | _ => none

def parseRel : Text → Option (Rel × Text)
  | 60 :: 61 :: 32 :: xs => some (.le,xs)
  | 62 :: 61 :: 32 :: xs => some (.ge,xs)
  | 61 :: 61 :: 32 :: xs => some (.eq,xs)
  | 33 :: 61 :: 32 :: xs => some (.ne,xs)
  | 60 :: 32 :: xs => some (.lt,xs)
  | 62 :: 32 :: xs => some (.gt,xs)
  | _ => none

private def trim (xs : Text) := xs.dropWhile (· == 32)

/-- Parse a candidate leaf. Only the exact decimal spelling emitted by
the grammar passes the subsequent whole-file comparison. -/
private def leaf (xs : Text) : Option (Tree × Text) := do
  match xs with
  | x :: 32 :: 45 :: 32 :: y :: 59 :: 10 :: tail =>
      return (.sub (← parseVar x) (← parseVar y), tail)
  | x :: 59 :: 10 :: tail =>
      if let some key := parseVar x then return (.arg key, tail)
      if h : x - 48 < 256 then return (.lit ⟨x-48,h⟩, tail)
      none
  | _ =>
      let digits := xs.takeWhile fun x => 48 ≤ x && x ≤ 57
      if digits.length > 3 then none
      let k := digits.foldl (fun n d => 10*n + (d-48)) 0
      if h : k < 256 then return (.lit ⟨k,h⟩, xs.drop (digits.length+2))
      none

/-- At most 64 nested decisions. Expected punctuation and layout are checked
by exact reprinting, even where the parser skips fixed byte sequences. -/
def parseTree : Nat → Text → Option (Tree × Text)
  | 0, _ => none
  | n+1, text => do
    match trim text with
    | 105 :: 102 :: 32 :: x :: 32 :: tests =>  -- if
      let (op, y :: rest) ← parseRel tests | none
      let (l, more) ← parseTree n (rest.drop 3)
      let (r, tail) ← parseTree n ((trim more).drop 9)
      return (.test (← parseVar x) op (← parseVar y) l r, (trim tail).drop 2)
    | 114 :: rest => leaf (rest.drop 6)  -- return
    | _ => none

def parse (text : Text) : Option Tree :=
  (parseTree 65 (text.drop header.length)).map Prod.fst

def accepts (text : Text) (code : Bytes) (t : Tree) : Bool :=
  decide (text = source t) && safe [] t && fits t && decide (code = encode t)

def validate (text : Text) (code : Bytes) : Option Tree := do
  let t ← parse text
  if !accepts text code t then none
  return t

/-- The same *parsed source* is safe and agrees with decoding the supplied
bytes for all input words and initial RAX, CF and ZF values. -/
def Corresponds (text : Text) (code : Bytes) (t : Tree) : Prop :=
  text = source t ∧ safe [] t = true ∧ fits t = true ∧ code = encode t ∧
    ∀ s : State, ∃ n, eval s.args t = some n ∧ n < 2^64 ∧ run code.length code s = some n

theorem accepted {text code t} (h : accepts text code t = true) :
    Corresponds text code t := by
  simp only [accepts, Bool.and_eq_true_iff, decide_eq_true_eq] at h
  rcases h with ⟨⟨⟨rfl, safeT⟩, fitsT⟩, rfl⟩
  exact ⟨rfl, safeT, fitsT, rfl, executes t safeT fitsT⟩

theorem validation_sound {text code t} (h : validate text code = some t) :
    parse text = some t ∧ Corresponds text code t := by
  unfold validate at h
  cases p : parse text with
  | none => simp [p] at h
  | some u =>
    by_cases a : accepts text code u = true
    · simp [p, a] at h
      subst t
      exact ⟨rfl, accepted a⟩
    · simp [p, a] at h

/-- Changing even an unreachable byte invalidates the old certificate. -/
theorem unique_bytes {text original changed t u}
    (good : validate text original = some t) (other : validate text changed = some u) :
    original = changed := by
  obtain ⟨p,_,_,_,a,_⟩ := validation_sound good
  obtain ⟨q,_,_,_,b,_⟩ := validation_sound other
  rw [p] at q
  cases q
  exact a.trans b.symm


/-- The code may be followed by the rest of an executable. RET must be
reached *inside* the validated function, whatever the following bytes are. -/
theorem installed {text code t} (v : validate text code = some t) (s : State) (tail : Bytes) :
    ∃ n, eval s.args t = some n ∧ n < 2^64 ∧ run code.length (code ++ tail) s = some n := by
  obtain ⟨_,_,_,size,rfl,law⟩ := validation_sound v
  obtain ⟨n,ans,b,_⟩ := law s
  exact ⟨n,ans,b, lower size s ans tail (Nat.le_refl _)⟩


/-- The compiler installs this leaf at the beginning of the text segment.
No claim about the loader, entry point or application call sites follows. -/
def checkImage (src : Text) (code image : Bytes) : Option Tree := do
  let t ← validate src code
  if (image.drop 4096).take code.length = code then some t else none

theorem image_sound {src code image t} (h : checkImage src code image = some t) (s : State) :
    parse src = some t ∧ src = source t ∧
    ∃ n, eval s.args t = some n ∧ n < 2^64 ∧ run code.length (image.drop 4096) s = some n := by
  unfold checkImage at h
  cases p : validate src code with
  | none => simp [p] at h
  | some u =>
    by_cases eq : (image.drop 4096).take code.length = code
    · simp [p,eq] at h
      subst t
      have law := installed p s ((image.drop 4096).drop code.length)
      have split := List.take_append_drop code.length (image.drop 4096)
      rw [eq] at split
      rw [split] at law
      exact ⟨(validation_sound p).1,(validation_sound p).2.1,law⟩
    · simp [p,eq] at h

end Kernel
