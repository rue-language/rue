import RueLink.Core

/-! A word stack machine with first-order calls. The dispatch function
takes arguments in source order and returns a single result or failure.
Dispatch is shared with the source semantics, so each callee can be
validated independently of its callers. -/
namespace RueLink.Machine

open RueGold (Cmp Op arith test maxWord)

inductive Code where
  | halt
  | push (n : Nat) (k : Code)
  | load (slot : Nat) (k : Code)
  | apply (op : Op) (k : Code)
  | enter (k : Code)
  | leave (k : Code)
  | branch (cmp : Cmp) (yes no k : Code)
  | call (target arity : Nat) (k : Code)
  deriving Repr

mutual
def lower : Term → Code → Code
  | .lit n, k => .push n k
  | .var i, k => .load i k
  | .bin op a b, k => lower a (lower b (.apply op k))
  | .letE a b, k => lower a (.enter (lower b (.leave k)))
  | .branch c a b y n, k => lower a (lower b (.branch c (lower y .halt) (lower n .halt) k))
  | .call i args, k => lowerArgs args (.call i args.length k)

def lowerArgs : Args → Code → Code
  | .nil, k => k
  | .cons a args, k => lower a (lowerArgs args k)
end

private def defined : Op → UInt64 → Bool
  | .div | .rem => fun y => decide (y.toNat ≠ 0)
  | _ => fun _ => true

abbrev Words := List UInt64

/-- Arithmetic wraps modulo 2^64. Zero divisors, missing slots or stack
underflow are undefined. A call pops just its own arguments, reverses
them into a fresh frame and leaves the caller's slots intact. -/
def run (d : Dispatch) : Code → Words → Words → Option (Words × Words)
  | .halt, env, stack => some (env, stack)
  | .push n k, env, stack => run d k env (UInt64.ofNat n :: stack)
  | .load i k, env, stack => do run d k env ((← env[i]?) :: stack)
  | .apply op k, env, y :: x :: stack =>
    if defined op y then run d k env (RueGold.Fast.op op x y :: stack) else none
  | .enter k, env, n :: stack => run d k (n :: env) stack
  | .leave k, _ :: env, stack => run d k env stack
  | .branch c yes no k, env, y :: x :: stack => do
    let (slots, operands) ← if test c x.toNat y.toNat then run d yes env stack else run d no env stack
    run d k slots operands
  | .call i arity k, env, stack => do
    if arity > stack.length then none else
      let args := (stack.take arity).reverse.map UInt64.toNat
      let n ← d i args
      run d k env (UInt64.ofNat n :: stack.drop arity)
  | _, _, _ => none

private theorem word_ok {x n : Nat} (h : word? x = some n) : x = n ∧ n ≤ maxWord := by
  unfold word? at h
  split at h
  · cases h
    exact ⟨rfl, by assumption⟩
  · contradiction

private theorem toNat {n : Nat} (h : n ≤ maxWord) : (UInt64.ofNat n).toNat = n := by
  unfold maxWord at h
  rw [UInt64.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]

private theorem arith_ok {op : Op} {x y n : Nat} (hx : x ≤ maxWord) (hy : y ≤ maxWord)
    (h : checked op x y = some n) :
    n ≤ maxWord ∧ defined op (UInt64.ofNat y) = true ∧
    RueGold.Fast.op op (UInt64.ofNat x) (UInt64.ofNat y) = UInt64.ofNat n := by
  have success : arith op x y = .ok n := by
    unfold checked at h
    cases g : arith op x y <;> simp [g, Except.toOption] at h
    exact congrArg Except.ok h
  have word : (RueGold.Fast.op op (UInt64.ofNat x) (UInt64.ofNat y)).toNat = n := by
    apply RueGold.Fast.op_correct
    rw [toNat hx, toNat hy, success]
  refine ⟨?_, ?_, ?_⟩
  · have := (RueGold.Fast.op op (UInt64.ofNat x) (UInt64.ofNat y)).toNat_lt
    unfold maxWord
    omega
  · cases op <;> simp [defined, toNat hy]
    all_goals intro zero; simp [arith, zero] at success
  · rw [← word, UInt64.ofNat_toNat]

/-- Pushing arguments from left to right produces a reversed prefix of
exactly the size recorded on the call. Every word survives conversion. -/
private def ArgsCorrect (d : Dispatch) (args : Args) : Prop :=
  ∀ {env values}, evalArgs d env args = some values →
    values.length = args.length ∧ (values.map UInt64.ofNat).map UInt64.toNat = values ∧
    ∀ k stack, run d (lowerArgs args k) (env.map UInt64.ofNat) stack =
      run d k (env.map UInt64.ofNat) ((values.map UInt64.ofNat).reverse ++ stack)

/-- Every successful evaluation lowers to a normal return, restoring
the original slots and all operands below its result. This includes all
calls made while evaluating arguments. -/
theorem lower_correct {d : Dispatch} {env : List Nat} {e : Term} {n : Nat}
    (ok : eval d env e = some n) :
    n ≤ maxWord ∧ ∀ k stack, run d (lower e k) (env.map UInt64.ofNat) stack =
      run d k (env.map UInt64.ofNat) (UInt64.ofNat n :: stack) := by
  induction e using Term.rec (motive_2 := ArgsCorrect d) generalizing env n with
  | lit m =>
    rw [eval] at ok
    obtain ⟨rfl, hn⟩ := word_ok ok
    exact ⟨hn, fun _ _ => rfl⟩
  | var i =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, h, hx⟩ := ok
    obtain ⟨rfl, hn⟩ := word_ok hx
    refine ⟨hn, ?_⟩
    intro k stack
    simp [lower, run, List.getElem?_map, h]
  | bin op a b ha hb =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, y, hy, result⟩ := ok
    obtain ⟨wx, ia⟩ := ha hx
    obtain ⟨wy, ib⟩ := hb hy
    obtain ⟨wn, good, value⟩ := arith_ok wx wy result
    refine ⟨wn, ?_⟩
    intro k stack
    rw [lower, ia, ib, run, if_pos good, value]
  | letE a b ha hb =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, body⟩ := ok
    obtain ⟨wn, ib⟩ := hb body
    refine ⟨wn, ?_⟩
    intro k stack
    simp only [List.map_cons] at ib
    rw [lower, (ha hx).2, run, ib, run]
  | branch c a b yes no ha hb hy hn =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hx, y, hxy, arm⟩ := ok
    obtain ⟨wx, ia⟩ := ha hx
    obtain ⟨wy, ib⟩ := hb hxy
    split at arm
    · rename_i ht
      obtain ⟨wn, iy⟩ := hy arm
      refine ⟨wn, ?_⟩
      intro k stack
      rw [lower, ia, ib, run, toNat wx, toNat wy, if_pos ht, iy, run]
      rfl
    · rename_i ht
      obtain ⟨wn, ino⟩ := hn arm
      refine ⟨wn, ?_⟩
      intro k stack
      rw [lower, ia, ib, run, toNat wx, toNat wy, if_neg ht, ino, run]
      rfl
  | call i args ih =>
    simp only [eval, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨vs, hv, answer, hd, hw⟩ := ok
    obtain ⟨rfl, wn⟩ := word_ok hw
    obtain ⟨len, values, push⟩ := ih hv
    refine ⟨wn, ?_⟩
    intro k stack
    have size : (vs.map UInt64.ofNat).reverse.length = args.length := by simpa using len
    have room : ¬ args.length > ((vs.map UInt64.ofNat).reverse ++ stack).length := by
      rw [List.length_append, size]
      omega
    rw [lower, push, run, if_neg room, List.take_left' size, List.reverse_reverse, values]
    simp only [hd, List.drop_left' size, Bind.bind, Option.bind_some]
  | nil =>
    intro env vs h
    rw [evalArgs] at h
    cases h
    exact ⟨rfl, rfl, fun _ _ => rfl⟩
  | cons a args ha ih =>
    intro env vs h
    simp only [evalArgs, Bind.bind, Option.bind_eq_some_iff, pure, Option.some.injEq] at h
    obtain ⟨x, hx, xs, hxs, rfl⟩ := h
    obtain ⟨wx, push⟩ := ha hx
    obtain ⟨len, words, rest⟩ := ih hxs
    refine ⟨by rw [List.length_cons, Args.length, len], ?_, ?_⟩
    · rw [List.map_cons, List.map_cons, toNat wx, words]
    · intro k stack
      simp [lowerArgs, push, rest]

def runCode (d : Dispatch) (env : List Nat) (code : Code) : Option Nat := do
  let (_, stack) ← run d code (env.map UInt64.ofNat) []
  match stack with
  | [x] => some x.toNat
  | _ => none

theorem runCode_correct {d : Dispatch} {env : List Nat} {e : Term} {n : Nat}
    (ok : eval d env e = some n) :
    runCode d env (lower e .halt) = some n := by
  obtain ⟨wn, result⟩ := lower_correct ok
  rw [runCode, result, run]
  simp [toNat wn]

/-! Byte encoding. The compiler emits bare code. The proof also binds its
domain separately. A zero byte ends a block, including each branch arm.
Opcode 5 carries a callee id followed by its arity. As with immediates
and load indices, each operand is an eight-byte little-endian word. -/

private def putLE : Nat → Nat → List UInt8 → List UInt8
  | 0, _, tail => tail
  | n + 1, v, tail => UInt8.ofNat v :: putLE n (v / 256) tail

private def getLE : Nat → List UInt8 → Option (Nat × List UInt8)
  | 0, bs => some (0, bs)
  | _ + 1, [] => none
  | n + 1, b :: bs => do
    let (v, tail) ← getLE n bs
    some (256 * v + b.toNat, tail)

private theorem getLE_putLE {n v : Nat} (h : v < 256 ^ n) (tail : List UInt8) :
    getLE n (putLE n v tail) = some (v, tail) := by
  induction n generalizing v with
  | zero =>
    have : v = 0 := by simp at h; exact h
    rw [this]
    rfl
  | succ n ih =>
    rw [Nat.pow_succ, Nat.mul_comm] at h
    rw [putLE, getLE, ih (Nat.div_lt_of_lt_mul h)]
    simp only [Bind.bind, Option.bind_some, UInt8.toNat_ofNat']
    rw [show 2 ^ 8 = 256 from rfl, Nat.div_add_mod]

private theorem putLE_length (n v : Nat) (tail : List UInt8) :
    (putLE n v tail).length = n + tail.length := by
  induction n generalizing v with
  | zero => simp [putLE]
  | succ n ih => simp only [putLE, List.length_cons, ih]; omega

private def opTag : Op → UInt8
  | .add => 16
  | .sub => 17
  | .mul => 18
  | .div => 19
  | .rem => 20

private def cmpTag : Cmp → UInt8
  | .eq => 32
  | .ne => 33
  | .lt => 34
  | .le => 35
  | .gt => 36
  | .ge => 37

private def emit : Code → List UInt8 → List UInt8
  | .halt, tail => 0 :: tail
  | .push n k, tail => 1 :: putLE 8 n (emit k tail)
  | .load i k, tail => 2 :: putLE 8 i (emit k tail)
  | .call i n k, tail => 5 :: putLE 8 i (putLE 8 n (emit k tail))
  | .enter k, tail => 3 :: emit k tail
  | .leave k, tail => 4 :: emit k tail
  | .apply op k, tail => opTag op :: emit k tail
  | .branch c yes no k, tail => cmpTag c :: emit yes (emit no (emit k tail))

private def fitsEncoding : Code → Bool
  | .halt => true
  | .push n k | .load n k => decide (n < 256 ^ 8) && fitsEncoding k
  | .call i n k => decide (i < 256 ^ 8) && decide (n < 256 ^ 8) && fitsEncoding k
  | .enter k | .leave k | .apply _ k => fitsEncoding k
  | .branch _ yes no k => fitsEncoding yes && fitsEncoding no && fitsEncoding k

/-- The encoding has room for every operand, including in unreachable code. -/
def valid (e : Term) : Bool := fitsEncoding (lower e .halt)

def encode (e : Term) : List UInt8 := emit (lower e .halt) []

private inductive Tag where
  | halt | push | load | enter | leave | call | apply (op : Op) | branch (c : Cmp) | invalid

private def tag (b : UInt8) : Tag :=
  match b.toNat with
  | 0 => .halt
  | 1 => .push
  | 2 => .load
  | 3 => .enter
  | 4 => .leave
  | 5 => .call
  | 16 => .apply .add
  | 17 => .apply .sub
  | 18 => .apply .mul
  | 19 => .apply .div
  | 20 => .apply .rem
  | 32 => .branch .eq
  | 33 => .branch .ne
  | 34 => .branch .lt
  | 35 => .branch .le
  | 36 => .branch .gt
  | 37 => .branch .ge
  | _ => .invalid

private def parse : Nat → List UInt8 → Option (Code × List UInt8)
  | 0, _ | _ + 1, [] => none
  | fuel + 1, b :: bs => do
    match tag b with
    | .halt => some (.halt, bs)
    | .push =>
      let (n, bs) ← getLE 8 bs
      let (k, tail) ← parse fuel bs
      some (.push n k, tail)
    | .load =>
      let (i, bs) ← getLE 8 bs
      let (k, tail) ← parse fuel bs
      some (.load i k, tail)
    | .call =>
      let (i, bs) ← getLE 8 bs
      let (n, bs) ← getLE 8 bs
      let (k, tail) ← parse fuel bs
      some (.call i n k, tail)
    | .enter =>
      let (k, tail) ← parse fuel bs
      some (.enter k, tail)
    | .leave =>
      let (k, tail) ← parse fuel bs
      some (.leave k, tail)
    | .apply op =>
      let (k, tail) ← parse fuel bs
      some (.apply op k, tail)
    | .branch c =>
      let (yes, bs) ← parse fuel bs
      let (no, bs) ← parse fuel bs
      let (k, tail) ← parse fuel bs
      some (.branch c yes no k, tail)
    | .invalid => none

/-- Accept exactly one complete instruction tree. Its byte length bounds
the recursion depth since every instruction consumes at least one byte. -/
def decode (bytes : List UInt8) : Option Code := do
  let (code, []) ← parse bytes.length bytes | none
  some code

private theorem emit_grows (code : Code) (tail : List UInt8) :
    tail.length < (emit code tail).length := by
  induction code generalizing tail with
  | halt => simp [emit]
  | push n k ih | load n k ih =>
    have := ih tail
    rw [emit, List.length_cons, putLE_length]
    omega
  | call i n k ih =>
    have := ih tail
    rw [emit, List.length_cons, putLE_length, putLE_length]
    omega
  | enter k ih | leave k ih | apply _ k ih =>
    have := ih tail
    rw [emit, List.length_cons]
    omega
  | branch _ a b k ia ib ik =>
    have ha := ia (emit b (emit k tail))
    have hb := ib (emit k tail)
    have hk := ik tail
    rw [emit, List.length_cons]
    omega

private theorem parse_emit {code : Code} (ok : fitsEncoding code = true)
    (tail : List UInt8) {fuel : Nat} (room : (emit code tail).length ≤ fuel) :
    parse fuel (emit code tail) = some (code, tail) := by
  induction code generalizing tail fuel <;> cases fuel <;>
    simp only [emit, List.length_cons, putLE_length] at room <;>
    simp only [fitsEncoding, Bool.and_eq_true, decide_eq_true_eq] at ok <;> try omega
  case halt.succ => rfl
  case push.succ n k ih fuel =>
    simp only [emit, parse, show tag 1 = .push from rfl, getLE_putLE ok.1,
      Bind.bind, Option.bind_some, ih ok.2 tail (fuel := fuel) (by omega)]
  case load.succ i k ih fuel =>
    simp only [emit, parse, show tag 2 = .load from rfl, getLE_putLE ok.1,
      Bind.bind, Option.bind_some, ih ok.2 tail (fuel := fuel) (by omega)]
  case call.succ i n k ih fuel =>
    simp only [emit, parse, show tag 5 = .call from rfl, getLE_putLE ok.1.1, getLE_putLE ok.1.2,
      Bind.bind, Option.bind_some, ih ok.2 tail (fuel := fuel) (by omega)]
  case enter.succ k ih fuel =>
    simp only [emit, parse, show tag 3 = .enter from rfl, Bind.bind, Option.bind_some,
      ih ok tail (fuel := fuel) (by omega)]
  case leave.succ k ih fuel =>
    simp only [emit, parse, show tag 4 = .leave from rfl, Bind.bind, Option.bind_some,
      ih ok tail (fuel := fuel) (by omega)]
  case apply.succ op k ih fuel =>
    have ht : tag (opTag op) = .apply op := by cases op <;> rfl
    simp only [emit, parse, ht, Bind.bind, Option.bind_some, ih ok tail (fuel := fuel) (by omega)]
  case branch.succ c a b k ia ib ik fuel =>
    have ht : tag (cmpTag c) = .branch c := by cases c <;> rfl
    have ha := emit_grows a (emit b (emit k tail))
    have hb := emit_grows b (emit k tail)
    simp only [emit, parse, ht, Bind.bind, Option.bind_some,
      ia ok.1.1 (emit b (emit k tail)) (fuel := fuel) (by omega),
      ib ok.1.2 (emit k tail) (fuel := fuel) (by omega),
      ik ok.2 tail (fuel := fuel) (by omega)]

theorem decode_encode {e : Term} (ok : valid e = true) :
    decode (encode e) = some (lower e .halt) := by
  unfold decode encode
  unfold valid at ok
  rw [parse_emit ok [] (Nat.le_refl _)]
  rfl

def runBytes (d : Dispatch) (env : List Nat) (bytes : List UInt8) : Option Nat := do
  runCode d env (← decode bytes)

/-- For any successful source evaluation and exact encoded bytes, the
decoded word program returns the same result. In particular, no taken
path has a zero divisor, missing slot, missing call result or stack error. -/
theorem bytes_correct {d : Dispatch} {env : List Nat} {e : Term}
    {bytes : List UInt8} {n : Nat} (ok : RueLink.eval d env e = some n)
    (valid : Machine.valid e = true) (pin : Machine.encode e = bytes) :
    Machine.runBytes d env bytes = some n := by
  rw [← pin, runBytes, decode_encode valid]
  simp only [Bind.bind, Option.bind_some, runCode_correct ok]

end RueLink.Machine
