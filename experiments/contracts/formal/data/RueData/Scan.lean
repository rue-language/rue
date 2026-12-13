import RueFlow.Zero

/-! Bytecode for existential search over borrowed byte slices. A small
fuelled machine fetches instructions from the supplied bytes. Checking
the artifact and executing it are independent operations. -/
namespace RueData.Scan

open RueFlow

structure Frame where
  pc : Nat
  index : Nat
  found : Bool
  scratch : UInt8
  deriving Repr

inductive Action where
  | go (next : Frame)
  | done (result : Bool)

/-- Absolute branch targets are byte offsets. Invalid fetches, out-of-range
loads and word overflow fail. A comparison overwrites the flag. Skipping
the load *and* the comparison when the flag is true is therefore essential. -/
def step (bytes : List UInt8) (input : Array UInt8) (s : Frame) : Option Action := do
  let op ← bytes[s.pc]?
  if op == 64 then
    let target ← bytes[s.pc + 1]?
    return .go {s with pc := if s.index < input.size then s.pc + 2 else target.toNat}
  if op == 65 then
    let target ← bytes[s.pc + 1]?
    return .go {s with pc := if s.found then target.toNat else s.pc + 2}
  if op == 66 then
    let x ← input[s.index]?
    return .go {s with pc := s.pc + 1, scratch := x}
  if op == 67 then
    let value ← bytes[s.pc + 1]?
    return .go {s with pc := s.pc + 2, found := s.scratch == value}
  if op == 68 then
    guard (s.index < Ty.u64.cap)
    return .go {s with pc := s.pc + 1, index := s.index + 1}
  if op == 69 then
    let target ← bytes[s.pc + 1]?
    return .go {s with pc := target.toNat}
  if op == 70 then return .done s.found
  none

def execute (bytes : List UInt8) (input : Array UInt8) : Nat → Frame → Option Bool
  | 0, _ => none
  | ticks + 1, s =>
    match step bytes input s with
    | some (.go t) => execute bytes input ticks t
    | some (.done b) => some b
    | none => none

def run (bytes : List UInt8) (input : Array UInt8) (fuel : Nat) : Option Bool :=
  execute bytes input fuel ⟨0, 0, false, 0⟩

/-- Bound check, branch on flag, load, compare, increment, backedge, halt. -/
def code (needle : UInt8) : List UInt8 :=
  [64, 10, 65, 7, 66, 67, needle, 68, 69, 0, 70]

def accepts (needle : UInt8) (bytes : List UInt8) : Bool :=
  bytes == code needle

theorem accepted (needle : UInt8) (bytes : List UInt8) :
    accepts needle bytes = true ↔ bytes = code needle := by
  simp [accepts]

variable {needle : UInt8} {xs : Array UInt8} {n i : Nat} {b : Bool} {r x : UInt8}

theorem probe (lt : i < xs.size) :
    step (code needle) xs ⟨0, i, b, r⟩ = some (.go ⟨2, i, b, r⟩) := by
  change some (Action.go ⟨if i < xs.size then 2 else 10, i, b, r⟩) = _
  rw [if_pos lt]

theorem finish (b : Bool) (r : UInt8) :
    execute (code needle) xs (n + 2) ⟨0, xs.size, b, r⟩ = some b := by
  have halt : step (code needle) xs ⟨0, xs.size, b, r⟩ =
      some (.go ⟨10, xs.size, b, r⟩) := by
    change some (Action.go ⟨if xs.size < xs.size then 2 else 10, xs.size, b, r⟩) = _
    rw [if_neg (Nat.lt_irrefl _)]
  rw [execute, halt]
  rfl

theorem backedge (fits : i < Ty.u64.cap) :
    execute (code needle) xs (n + 2) ⟨7, i, b, r⟩ =
    execute (code needle) xs n ⟨0, i + 1, b, r⟩ := by
  have inc : step (code needle) xs ⟨7, i, b, r⟩ =
      some (.go ⟨8, i + 1, b, r⟩) := by
    change (do
      guard (i < Ty.u64.cap)
      return Action.go ⟨8, i + 1, b, r⟩ : Option Action) = _
    simp [guard, fits]
  rw [execute, inc]
  rfl

theorem skip (lt : i < xs.size) (fits : i < Ty.u64.cap) :
    execute (code needle) xs (n + 4) ⟨0, i, true, r⟩ =
    execute (code needle) xs n ⟨0, i + 1, true, r⟩ := by
  rw [execute, probe lt]
  exact backedge fits

theorem inspect (lt : i < xs.size) (fits : i < Ty.u64.cap) (got : xs[i]? = some x) :
    execute (code needle) xs (n + 6) ⟨0, i, false, r⟩ =
    execute (code needle) xs n ⟨0, i + 1, x == needle, x⟩ := by
  have load : step (code needle) xs ⟨4, i, false, r⟩ = some (.go ⟨5, i, false, x⟩) := by
    change (do
      let byte ← xs[i]?
      return Action.go ⟨5, i, false, byte⟩) = _
    rw [got]
    rfl
  rw [execute, probe lt]
  change execute (code needle) xs (n + 4) ⟨4, i, false, r⟩ = _
  rw [execute, load]
  exact backedge fits

/-- Loop invariant. The flag at the backedge reflects precisely the
portion of the slice already visited. -/
def Seen (needle : UInt8) (xs : Array UInt8) (limit : Nat) : Prop :=
  ∃ j, j < limit ∧ xs[j]? = some needle

theorem seen_succ (got : xs[i]? = some x) :
    Seen needle xs (i + 1) ↔ Seen needle xs i ∨ x = needle := by
  constructor
  · rintro ⟨j, _, hj⟩
    by_cases eq : i = j
    · subst j
      rw [got] at hj
      exact .inr (Option.some.inj hj)
    · exact .inl ⟨j, by omega, hj⟩
  · rintro (⟨j, _, h⟩ | eq)
    · exact ⟨j, by omega, h⟩
    · exact ⟨i, by omega, by rw [got, eq]⟩

theorem seen_all (needle : UInt8) (xs : Array UInt8) :
    Seen needle xs xs.size ↔ needle ∈ xs := by
  constructor
  · rintro ⟨i, _, got⟩
    exact Array.mem_iff_getElem?.mpr ⟨i, got⟩
  · intro member
    obtain ⟨i, h, eq⟩ := Array.mem_iff_getElem.mp member
    exact ⟨i, h, by rw [Array.getElem?_eq_getElem h, eq]⟩

theorem sweep (fits : xs.size ≤ Ty.u64.cap) (left : Nat) (len : i + left = xs.size)
    (enough : left * 6 + 2 ≤ n) (flag : b = true ↔ Seen needle xs i) (r : UInt8) :
    ∃ found, execute (code needle) xs n ⟨0, i, b, r⟩ = some found ∧
             (found = true ↔ needle ∈ xs) := by
  induction left generalizing i n b r with
  | zero =>
    have eq : i = xs.size := by omega
    subst i
    refine ⟨b, ?_, flag.trans (seen_all ..)⟩
    rw [show n = (n - 2) + 2 by omega]
    exact finish b r
  | succ left ih =>
    have lt : i < xs.size := by omega
    have fit : i < Ty.u64.cap := by omega
    let x := xs[i]
    have got : xs[i]? = some x := Array.getElem?_eq_getElem lt
    cases b with
    | true =>
      rw [show n = n - 4 + 4 by omega, skip lt fit]
      refine ih (i := i + 1) (n := n - 4) (b := true) (by omega) (by omega) ?_ r
      rw [seen_succ got]
      exact iff_of_true rfl (.inl (flag.mp rfl))
    | false =>
      rw [show n = n - 6 + 6 by omega, inspect lt fit got]
      refine ih (i := i + 1) (n := n - 6) (b := x == needle) (by omega) (by omega) ?_ x
      simp [seen_succ got, ← flag]

/-- Every accepted artifact terminates on every word-length input given
six ticks per byte plus two. Its answer is exactly slice membership. -/
theorem exact (needle : UInt8) (bytes : List UInt8) (ok : accepts needle bytes = true)
    (xs : Array UInt8) (fits : xs.size ≤ Ty.u64.cap)
    (fuel : Nat) (enough : xs.size * 6 + 2 ≤ fuel) :
    ∃ found, run bytes xs fuel = some found ∧ (found = true ↔ needle ∈ xs) := by
  rw [(accepted ..).mp ok]
  exact sweep (i := 0) (b := false) fits xs.size (by omega) enough (by simp [Seen]) 0

/-- End-to-end agreement for the recognized RueFlow source term and the
corresponding checked scan plan. Each machine has its own step budget. -/
theorem contains_zero (p : Program) (f : Fn) (matchesBody : Pins.isContainsZero f = true)
    (bytes : List UInt8) (ok : accepts 0 bytes = true)
    (xs : Array UInt8) (fits : xs.size ≤ Ty.u64.cap)
    (ticks : Nat) (enough : xs.size * 10 + 7 ≤ ticks)
    (fuel : Nat) (room : xs.size * 6 + 2 ≤ fuel) :
    ∃ found rest, invoke (eval p 512) f [RueFlow.Zero.input (xs.map asByte)] {fuel := ticks} =
      .ok (.atom (truth found)) ⟨[], #[], rest⟩ ∧ run bytes xs fuel = some found ∧
      (found = true ↔ (0 : UInt8) ∈ xs) := by
  obtain ⟨a, rem, src, spec⟩ := RueFlow.Zero.any_length p f matchesBody xs fits ticks enough
  obtain ⟨b, tgt, want⟩ := Scan.exact 0 bytes ok xs fits fuel room
  have same : b = a := by
    have iff := want.trans spec.symm
    cases b <;> cases a <;> first | rfl | simp at iff
  exact ⟨a, rem, src, by rw [tgt, same], spec⟩

/-- Changing any compare immediate changes which plans are accepted. -/
theorem check_immediate (k j : UInt8) : accepts k (code j) = true ↔ j = k := by
  simp [accepted, code]

/-- The checker detects a change to *any* encoded byte, including a
branch target. The position must refer to a byte in the artifact. -/
theorem check_edit (k j : UInt8) (pos : Nat) (h : pos < (code k).length) :
    accepts k ((code k).set pos j) = true ↔ j = (code k)[pos] := by
  rw [accepted]
  constructor
  · intro heq
    have at_pos := congrArg (fun bytes : List UInt8 => bytes[pos]?) heq
    simpa [List.getElem?_set, h] using at_pos
  · intro same
    subst j
    simp

/-- Offset 9 is the target of the unconditional jump. A jump to the
return instruction inspects just one byte of every nonempty slice. -/
def wrongJump : List UInt8 := (code 0).set 9 10

theorem reject_jump : accepts 0 wrongJump = false := by decide +kernel

theorem wrong_jump : run wrongJump #[1, 0] 14 = some false ∧
    run (code 0) #[1, 0] 14 = some true := by decide +kernel

theorem reject_immediate : accepts 0 (code 1) = false := by decide +kernel

theorem wrong_immediate : run (code 1) #[0] 8 = some false ∧
    run (code 0) #[0] 8 = some true := by decide +kernel

end RueData.Scan
