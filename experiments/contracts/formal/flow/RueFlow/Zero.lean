import RueFlow.Laws
import RueFlow.Pins

/-! A whole-function proof for examples/contains_zero.ruex. Every element
of the input may be arbitrary. The worst case uses ten evaluator ticks per
iteration. The branch that already knows the answer uses just five. -/
namespace RueFlow.Zero

set_option maxHeartbeats 1200000
set_option maxRecDepth 4096

def probe : Expr :=
  .or (.name "found") (.binary .eq (.index "xs" (.name "i")) (.cast .u8 (.number 0)))

def body : Expr := .block [.assign "found" probe] (.number 0)

def step (p : Program) (i : Nat) : Run Unit := scope do
  let index ← liftResult (checked .u64 i)
  declare "i" {val := .atom index}
  let _ ← eval p 511 body

def before (xs : Array Scalar) (b : Bool) (fuel : Nat) : State :=
  ⟨[("found", ⟨.atom (truth b), some (domain .bool)⟩),
    ("xs", {val := .seq .u8 false xs})], #[], fuel⟩

def within (i : Scalar) (xs : Array Scalar) (b : Bool) (fuel : Nat) : State :=
  let prev := before xs b fuel
  {prev with locals := ("i", {val := .atom i}) :: prev.locals}

variable {p : Program} {xs : Array Scalar} {fuel : Nat}

theorem probe_true (i : Scalar) :
    eval p 510 probe (within i xs true (fuel + 2)) =
      .ok (.atom (truth true)) (within i xs true fuel) := by
  rfl

theorem read_at {i : Nat} (fit : i ≤ Ty.u64.cap) {x : Scalar} (got : xs[i]? = some x) :
    let here := fun n => within ⟨.u64, i, fit⟩ xs false n
    eval p 508 (.index "xs" (.name "i")) (here (fuel + 2)) = .ok (.atom x) (here fuel) := by
  let here := within ⟨.u64, i, fit⟩ xs false
  change ((do
    let some v := xs[i]? | throw .index
    return Value.atom v) : Run Value) (here fuel) = _
  rw [got]
  rfl

def test : Expr := .binary .eq (.index "xs" (.name "i")) (.cast .u8 (.number 0))

theorem compare_false {i : Nat} (fit : i ≤ Ty.u64.cap) {x : Scalar} (got : xs[i]? = some x)
    (t : x.ty = .u8) :
    let here := within ⟨.u64, i, fit⟩ xs false
    eval p 509 test (here (fuel + 5)) =
      .ok (.atom (truth (x.n == 0))) (here fuel) := by
  let here := within ⟨.u64, i, fit⟩ xs false
  change EStateM.bind (eval p 508 (.index "xs" (.name "i"))) (fun v => do
    let a ← asScalar v
    let b ← asScalar (← eval p 508 (.cast .u8 (.number 0)))
    return Value.atom (← liftResult (binary .eq a b))) (here (fuel + 4)) = _
  have h : eval p 508 (.index "xs" (.name "i")) (here (fuel + 4)) =
      .ok (.atom x) (here (fuel + 2)) := read_at fit got
  simp only [EStateM.bind, h]
  rcases x with ⟨k,n,tag⟩
  change k = .u8 at t
  subst k
  rfl

theorem probe_false {i : Nat} (fit : i ≤ Ty.u64.cap) {x : Scalar} (got : xs[i]? = some x)
    (t : x.ty = .u8) :
    let here := within ⟨.u64, i, fit⟩ xs false
    eval p 510 probe (here (fuel + 7)) =
      .ok (.atom (truth (x.n == 0))) (here fuel) := by
  let here := within ⟨.u64, i, fit⟩ xs false
  change EStateM.bind (eval p 509 test) (fun v => do
    return Value.atom (truth (← asBool v))) (here (fuel + 5)) = _
  have h : eval p 509 test (here (fuel + 5)) =
      .ok (.atom (truth (x.n == 0))) (here fuel) := compare_false fit got t
  simp only [EStateM.bind, h]
  cases (x.n == 0) <;> rfl

theorem assign_probe {index : Scalar} {b next : Bool} {cost : Nat}
    (ok : eval p 510 probe (within index xs b (fuel + cost)) =
      .ok (.atom (truth next)) (within index xs b fuel)) :
    executeStmt (eval p 510) (.assign "found" probe)
      (within index xs b (fuel + cost + 1)) = .ok () (within index xs next fuel) := by
  change EStateM.bind (eval p 510 probe) (fun v => do
    let x ← asScalar v
    let old ← readCell "found"
    let c ← liftResult (assign old x)
    save "found" c) (within index xs b (fuel + cost)) = _
  simp only [EStateM.bind, ok]
  cases next <;> rfl

theorem step_body {index : Scalar} {b next : Bool} {cost : Nat}
    (ok : eval p 510 probe (within index xs b (fuel + 1 + cost)) =
      .ok (.atom (truth next)) (within index xs b (fuel + 1))) :
    eval p 511 body (within index xs b (fuel + 1 + cost + 2)) =
      .ok (.atom ⟨.u64, 0, Nat.zero_le _⟩) (within index xs next fuel) := by
  have update := assign_probe ok
  unfold body
  rw [eval]
  have consumed : tick (within index xs b (fuel + 1 + cost + 2)) =
      .ok () (within index xs b (fuel + 1 + cost + 1)) := rfl
  simp only [consumed, update, scope, List.forIn_cons, List.forIn_nil,
    Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, EStateM.get, EStateM.modifyGet,
    modify, get, modifyGet, getThe, MonadStateOf.get, MonadStateOf.modifyGet]
  rfl

theorem step_ok {i : Nat} (fit : i ≤ Ty.u64.cap) {b next : Bool} {cost : Nat}
    (ok : eval p 510 probe (within ⟨.u64, i, fit⟩ xs b (fuel + 1 + cost)) =
      .ok (.atom (truth next)) (within ⟨.u64, i, fit⟩ xs b (fuel + 1))) :
    step p i (before xs b (fuel + 1 + cost + 2)) = .ok () (before xs next fuel) := by
  have runBody := step_body ok
  have check : checked .u64 i = .ok ⟨.u64, i, fit⟩ := by simp [checked, fit]
  unfold step
  rw [check]
  have start : declare "i" {val := .atom ⟨.u64, i, fit⟩} (before xs b (fuel + 1 + cost + 2)) =
      .ok () (within ⟨.u64, i, fit⟩ xs b (fuel + 1 + cost + 2)) := rfl
  simp only [scope, liftResult, Bind.bind, Pure.pure, EStateM.bind, EStateM.pure,
    EStateM.get, EStateM.modifyGet, modify, get, modifyGet, getThe, MonadStateOf.get,
    MonadStateOf.modifyGet, start, runBody]
  rfl

/-- The mathematical property is an existential over positions. It does
not specify an implementation, traversal order or accumulator. -/
def HasZero (xs : Array Scalar) (limit : Nat) : Prop :=
  ∃ j, j < limit ∧ ∃ x, xs[j]? = some x ∧ x.n = 0

theorem seen_succ {i : Nat} {x : Scalar} (got : xs[i]? = some x) :
    HasZero xs (i+1) ↔ HasZero xs i ∨ x.n = 0 := by
  constructor
  · rintro ⟨j, lt, v, found, zero⟩
    by_cases eq : i = j
    · subst j
      rw [got] at found
      cases found
      exact Or.inr zero
    · exact Or.inl ⟨j, by omega, v, found, zero⟩
  · rintro (⟨j, lt, v, found, zero⟩ | zero)
    · exact ⟨j, by omega, v, found, zero⟩
    · exact ⟨i, by omega, x, got, zero⟩

def Progress (xs : Array Scalar) (i : Nat) (s : State) : Prop :=
  ∃ found remaining, s = before xs found remaining ∧ (xs.size - i) * 10 + 1 ≤ remaining ∧
    (found = true ↔ HasZero xs i)

theorem progress_step (p : Program) (small : xs.size ≤ Ty.u64.cap)
    (bytes : ∀ (i : Nat) (x : Scalar), xs[i]? = some x → x.ty = .u8)
    (i : Nat) (st : State) (_ : 0 ≤ i) (lt : i < xs.size) (inv : Progress xs i st) :
    ∃ next, step p i st = .ok () next ∧ Progress xs (i+1) next := by
  obtain ⟨found, left, rfl, fuelOk, good⟩ := inv
  have fit : i ≤ Ty.u64.cap := by omega
  let x := xs[i]
  have got : xs[i]? = some x := Array.getElem?_eq_getElem lt
  cases found with
  | true =>
    let rest := left - 5
    refine ⟨before xs true rest, ?_, true, rest, rfl, by unfold rest; omega, ?_⟩
    · rw [show left = rest + 1 + 2 + 2 by unfold rest; omega]
      exact step_ok (cost := 2) fit (probe_true _)
    · rw [seen_succ got]
      exact iff_of_true rfl (.inl (good.mp rfl))
  | false =>
    let rest := left - 10
    refine ⟨before xs (x.n == 0) rest, ?_, (x.n == 0), rest, rfl, by unfold rest; omega, ?_⟩
    · rw [show left = rest + 1 + 7 + 2 by unfold rest; omega]
      exact step_ok (cost := 7) fit (probe_false fit got (bytes i x got))
    · simp [seen_succ got, ← good]

variable {budget : Nat}

theorem run_loop (p : Program) (enough : xs.size * 10 ≤ budget) (small : xs.size ≤ Ty.u64.cap)
    (bytes : ∀ (i : Nat) (x : Scalar), xs[i]? = some x → x.ty = .u8) :
    ∃ found remaining, loop (step p) 0 xs.size (before xs false (budget + 1)) =
      .ok () (before xs found (remaining+1)) ∧ (found = true ↔ HasZero xs xs.size) := by
  have zero : Progress xs 0 (before xs false (budget + 1)) := by
    refine ⟨false, (budget + 1), rfl, by omega, ?_⟩
    simp [HasZero]
  obtain ⟨final, ran, done⟩ :=
    loop_total (step p) (Progress xs) 0 xs.size _ zero (progress_step p small bytes)
  rw [Nat.zero_max] at done
  obtain ⟨found, remaining, rfl, enough, result⟩ := done
  cases remaining with
  | zero => omega
  | succ n => exact ⟨found, n, ran, result⟩

def loopStmt : Stmt := .loop "i" (.number 0) (.len "xs") body
def binding : Stmt := .mutable "found" .bool (domain .bool) (.boolean false)
def input (xs : Array Scalar) : Value := .seq .u8 false xs

theorem run_stmt (budget : Nat) (small : xs.size ≤ Ty.u64.cap) :
    executeStmt (eval p 511) loopStmt (before xs false (budget + 4)) =
    loop (step p) 0 xs.size (before xs false (budget + 1)) := by
  have bound := small
  have length : eval p 511 (.len "xs") (before xs false (budget + 2)) =
      .ok (.atom ⟨.u64, xs.size, bound⟩) (before xs false (budget + 1)) := by
    change EStateM.bind (liftResult (checked .u64 xs.size))
      (fun x => pure (Value.atom x)) (before xs false (budget + 1)) = _
    rw [show checked .u64 xs.size = .ok ⟨.u64, xs.size, bound⟩ by simp [checked, bound]]
    rfl
  change EStateM.bind (eval p 511 (.len "xs")) (fun v => do
    let stop ← asIndex v
    loop (step p) 0 stop) (before xs false (budget + 2)) = _
  simp only [EStateM.bind, length]
  rfl

def waiting (xs : Array Scalar) (fuel : Nat) : State :=
  ⟨[("xs", {val := input xs})], #[], fuel⟩

theorem run_body (small : xs.size ≤ Ty.u64.cap) {found : Bool} {rest : Nat}
    (ran : loop (step p) 0 xs.size (before xs false (budget + 1)) =
      .ok () (before xs found (rest+1))) :
    eval p 512 Pins.containsZero.body (waiting xs (budget + 7)) =
      .ok (.atom (truth found)) (waiting xs rest) := by
  have consumed : tick (waiting xs (budget + 7)) = .ok () (waiting xs (budget + 6)) := rfl
  have init : executeStmt (eval p 511) binding (waiting xs (budget + 6)) =
      .ok () (before xs false (budget + 4)) := rfl
  have stmt := (run_stmt budget small).trans ran
  have last : eval p 511 (.name "found") (before xs found (rest+1)) =
      .ok (.atom (truth found)) (before xs found rest) := rfl
  change eval p 512 (.block [binding, loopStmt] (.name "found")) _ = _
  rw [eval]
  simp only [scope, List.forIn_cons, List.forIn_nil, consumed, init, stmt, last,
    Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, EStateM.get, EStateM.modifyGet,
    modify, get, modifyGet, getThe, MonadStateOf.get, MonadStateOf.modifyGet]
  rfl

/-- The entire function, including parameter, declaration, loop and result
checks, always returns a boolean describing the bytes. It emits no output. -/
theorem run_budget (p : Program) (xs : Array Scalar) (enough : xs.size * 10 ≤ budget) (small : xs.size ≤ Ty.u64.cap)
    (bytes : ∀ (i : Nat) (x : Scalar), xs[i]? = some x → x.ty = .u8) :
    ∃ found rest, invoke (eval p 512) Pins.containsZero [input xs] {fuel := budget + 7} =
      .ok (.atom (truth found)) ⟨[], #[], rest⟩ ∧ (found = true ↔ HasZero xs xs.size) := by
  obtain ⟨found, rest, ran, correct⟩ := run_loop p enough small bytes
  refine ⟨found, rest, ?_, correct⟩
  have entered : enter Pins.containsZero.params [input xs] {fuel := budget + 7} =
      .ok () (waiting xs (budget + 7)) := rfl
  have complete := run_body small ran
  unfold invoke
  simp only [Bind.bind, Pure.pure, EStateM.bind, EStateM.get,
    EStateM.modifyGet, modify, get, modifyGet, getThe, MonadStateOf.get,
    MonadStateOf.modifyGet, entered, complete]
  cases found <;> rfl

theorem contains_zero (p : Program) (xs : Array Scalar) (small : xs.size ≤ 19999)
    (bytes : ∀ (i : Nat) (x : Scalar), xs[i]? = some x → x.ty = .u8) :
    ∃ found rest, run p Pins.containsZero [input xs] =
      .ok (.atom (truth found)) ⟨[], #[], rest⟩ ∧ (found = true ↔ HasZero xs xs.size) :=
  run_budget (budget := 199993) p xs (by omega) (by simp only [Ty.cap]; omega) bytes

theorem hasZero_iff (bytes : Array UInt8) :
    HasZero (bytes.map asByte) (bytes.map asByte).size ↔ (0 : UInt8) ∈ bytes := by
  constructor
  · rintro ⟨i, _, x, eq, zero⟩
    rw [Array.getElem?_map, Option.map_eq_some_iff] at eq
    obtain ⟨v, atIndex, rfl⟩ := eq
    have vz : v = 0 := UInt8.toNat_inj.mp zero
    exact Array.mem_iff_getElem?.mpr ⟨i, by rw [atIndex, vz]⟩
  · intro member
    obtain ⟨i, h, eq⟩ := Array.mem_iff_getElem.mp member
    exact ⟨i, by simpa using h, asByte 0,
      by rw [Array.getElem?_map, Array.getElem?_eq_getElem h, eq]; rfl, rfl⟩

/-- The recognizer ties the example delivered over the wire to the complete
checked theorem. The property refers only to ordinary array membership. -/
theorem pinned (p : Program) (f : Fn) (matchesBody : Pins.isContainsZero f = true)
    (bytes : Array UInt8) (small : bytes.size ≤ 19999) :
    ∃ found rest, run p f [input (bytes.map asByte)] =
      .ok (.atom (truth found)) ⟨[], #[], rest⟩ ∧ (found = true ↔ (0 : UInt8) ∈ bytes) := by
  rw [Pins.containsZero_ok f matchesBody, ← hasZero_iff bytes]
  apply contains_zero p _ (by simpa using small)
  intro i x eq
  rw [Array.getElem?_map, Option.map_eq_some_iff] at eq
  obtain ⟨v, _, rfl⟩ := eq
  rfl

/-- For any word-sized length, seven setup and return ticks plus ten
per element are sufficient. This theorem parameterizes the evaluator
budget, unlike the fixed-budget CLI corollary above. -/
theorem any_length (p : Program) (f : Fn) (matchesBody : Pins.isContainsZero f = true)
    (bytes : Array UInt8) (fits : bytes.size ≤ Ty.u64.cap)
    (ticks : Nat) (enough : bytes.size * 10 + 7 ≤ ticks) :
    ∃ found rest, invoke (eval p 512) f [input (bytes.map asByte)] {fuel := ticks} =
      .ok (.atom (truth found)) ⟨[], #[], rest⟩ ∧ (found = true ↔ (0 : UInt8) ∈ bytes) := by
  rw [Pins.containsZero_ok f matchesBody, ← hasZero_iff bytes,
      show ticks = ticks - 7 + 7 by omega]
  apply run_budget p _ (by rw [Array.size_map]; omega) (by simpa using fits)
  intro i x eq
  rw [Array.getElem?_map, Option.map_eq_some_iff] at eq
  obtain ⟨v, _, rfl⟩ := eq
  rfl

end RueFlow.Zero
