import RueGold.Fast
import RueGold.Machine
import RueGold.Laws

/-! The certified target uses the same control flow as the checked stack
machine but operates directly on words. It has a compact binary format.
The kernel can check exact bytes against a proved source term. -/
namespace RueGold.Plan

open Machine (Code lower)

private def defined : Op → UInt64 → Bool
  | .div | .rem => fun y => decide (y.toNat ≠ 0)
  | _ => fun _ => true

private theorem defined_of_ok {op : Op} {x y : UInt64} {n : Nat}
    (h : arith op x.toNat y.toNat = .ok n) : defined op y = true := by
  cases op <;> simp [defined]
  all_goals intro hy; simp [arith, hy] at h

abbrev Words := List UInt64

/-- No arithmetic overflow checks. Division or remainder by zero is undefined
on the target, regardless of Lean's total semantics for UInt64 division.
A missing operand or slot is also undefined. -/
def run : Code → Words → Words → Option (Words × Words)
  | .halt, env, stack => some (env, stack)
  | .push n k, env, stack => run k env (UInt64.ofNat n :: stack)
  | .load i k, env, stack => do run k env ((← env[i]?) :: stack)
  | .apply op k, env, y :: x :: stack =>
    if defined op y then run k env (Fast.op op x y :: stack) else none
  | .enter k, env, n :: stack => run k (n :: env) stack
  | .leave k, _ :: env, stack => run k env stack
  | .branch c yes no k, env, y :: x :: stack => do
    let (env', stack') ← if test c x.toNat y.toNat then run yes env stack else run no env stack
    run k env' stack'
  | _, _, _ => none

/-- Each successful source computation leaves its word on the operand stack,
restores local slots, and cannot encounter undefined behavior before k. -/
theorem lower_correct {env : Words} {e : Expr} {n : Nat}
    (h : eval (env.map UInt64.toNat) e = .ok n) (k : Code) (stack : Words) :
    run (lower e k) env stack = run k env (Fast.run env e :: stack) := by
  induction e generalizing env n k stack with
  | lit n => rfl
  | var i =>
    cases hi : env[i]? <;> simp [eval, List.getElem?_map, hi, lower, run, Fast.run] at h ⊢
  | bin op a b ha hb =>
    cases l : eval (env.map UInt64.toNat) a <;>
      cases r : eval (env.map UInt64.toNat) b <;>
      simp only [eval, l, r, Bind.bind, Except.bind, reduceCtorEq] at h <;> try contradiction
    have ok : defined op (Fast.run env b) = true := by
      apply defined_of_ok (x := Fast.run env a) (n := n)
      rw [Fast.run_correct l, Fast.run_correct r]
      exact h
    rw [lower, ha l, hb r, run, if_pos ok, Fast.run]
  | letE a b ha hb =>
    cases l : eval (env.map UInt64.toNat) a <;>
      simp only [eval, l, Bind.bind, Except.bind, reduceCtorEq] at h <;> try contradiction
    have body : eval ((Fast.run env a :: env).map UInt64.toNat) b = .ok n := by
      rw [List.map_cons, Fast.run_correct l]
      exact h
    rw [lower, ha l, run, hb body, run, Fast.run]
  | branch c a b yes no ha hb hy hn =>
    cases l : eval (env.map UInt64.toNat) a <;>
      cases r : eval (env.map UInt64.toNat) b <;>
      simp only [eval, l, r, Bind.bind, Except.bind, reduceCtorEq] at h <;> try contradiction
    rw [lower, ha l, hb r, run, Fast.run, Fast.run_correct l, Fast.run_correct r]
    split at h
    · rename_i ht
      rw [if_pos ht, if_pos ht, hy h, run]
      rfl
    · rename_i ht
      rw [if_neg ht, if_neg ht, hn h, run]
      rfl

/-- A standalone function must produce exactly one result. -/
def runCode (env : List Nat) (code : Code) : Option Nat := do
  let (_, stack) ← run code (env.map UInt64.ofNat) []
  match stack with
  | [x] => some x.toNat
  | _ => none

private theorem roundtrip {ctx : List Interval} {env : List Nat} (fits : Fits ctx env) :
    (env.map UInt64.ofNat).map UInt64.toNat = env := by
  induction ctx generalizing env with
  | nil => cases env <;> simp_all [Fits]
  | cons r ctx ih =>
    cases env with
    | nil => contradiction
    | cons x xs =>
      obtain ⟨⟨_, _, hw⟩, tail⟩ := fits
      unfold maxWord at hw
      rw [List.map_cons, List.map_cons, ih tail, UInt64.toNat_ofNat', Nat.mod_eq_of_lt (by omega)]

theorem runCode_correct {ctx : List Interval} {post : Interval} {e : Expr} {env : List Nat}
    (safe : Safe ctx post e) (fits : Fits ctx env) :
    runCode env (lower e .halt) = some (Fast.run (env.map UInt64.ofNat) e).toNat := by
  obtain ⟨n, success, _⟩ := safe env fits
  have h : eval ((env.map UInt64.ofNat).map UInt64.toNat) e = .ok n := by
    rw [roundtrip fits, success]
  unfold runCode
  rw [lower_correct h, run]
  rfl

/-- Total projection for comparing results. The preceding theorem excludes
the default on the entire certified domain. -/
def execute (env : List Nat) (e : Expr) : Nat := (runCode env (lower e .halt)).getD 0

theorem erase_checks {ctx : List Interval} {post : Interval} {e : Expr} {env : List Nat}
    (safe : Safe ctx post e) (fits : Fits ctx env) :
    eval env e = .ok (execute env e) := by
  rw [Fast.erase_checks safe fits, execute, runCode_correct safe fits]
  rfl

/-! Byte encoding. The compiler emits bare code. The proof also binds its
domain separately. A zero byte ends a block, including each branch arm.
Both immediates and load indices are eight-byte little-endian words. -/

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
  | .enter k, tail => 3 :: emit k tail
  | .leave k, tail => 4 :: emit k tail
  | .apply op k, tail => opTag op :: emit k tail
  | .branch c yes no k, tail => cmpTag c :: emit yes (emit no (emit k tail))

private def fitsEncoding : Code → Bool
  | .halt => true
  | .push n k | .load n k => decide (n < 256 ^ 8) && fitsEncoding k
  | .enter k | .leave k | .apply _ k => fitsEncoding k
  | .branch _ yes no k => fitsEncoding yes && fitsEncoding no && fitsEncoding k

/-- The encoding has room for every operand, including in unreachable code. -/
def valid (p : Program) : Bool := fitsEncoding (lower p.body .halt)

def encode (p : Program) : List UInt8 := emit (lower p.body .halt) []

private inductive Tag where
  | halt | push | load | enter | leave | apply (op : Op) | branch (c : Cmp) | invalid

private def tag (b : UInt8) : Tag :=
  match b.toNat with
  | 0 => .halt
  | 1 => .push
  | 2 => .load
  | 3 => .enter
  | 4 => .leave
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

theorem decode_encode {p : Program} (ok : valid p = true) :
    decode (encode p) = some (lower p.body .halt) := by
  unfold decode encode
  unfold valid at ok
  rw [parse_emit ok [] (Nat.le_refl _)]
  rfl

def runBytes (env : List Nat) (bytes : List UInt8) : Option Nat := do
  runCode env (← decode bytes)

theorem bytes_correct {p : Program} {env : List Nat} {bytes : List UInt8}
    (safe : Safe p.inputs p.post p.body) (fits : Fits p.inputs env)
    (valid : Plan.valid p = true) (pin : encode p = bytes) :
    runBytes env bytes = some (execute env p.body) := by
  rw [← pin, runBytes, decode_encode valid, execute]
  simp only [Bind.bind, Option.bind_some, runCode_correct safe fits, Option.getD_some]

/-- The end-to-end statement for a particular byte stream. On every input
satisfying the contract, decoding succeeds and unchecked execution returns
the same in-range value as checked evaluation. -/
theorem bytes_safe {p : Program} {bytes : List UInt8}
    (safe : Safe p.inputs p.post p.body) (valid : Plan.valid p = true) (pin : encode p = bytes) :
    ∀ env, Fits p.inputs env → ∃ n, runBytes env bytes = some n ∧
      eval env p.body = .ok n ∧ Holds p.post n := by
  intro env fits
  obtain ⟨n, h, post⟩ := safe env fits
  have agree := erase_checks safe fits
  rw [h, Except.ok.injEq] at agree
  exact ⟨n, by rw [agree, bytes_correct safe fits valid pin], h, post⟩

end RueGold.Plan
