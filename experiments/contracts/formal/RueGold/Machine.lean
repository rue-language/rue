import RueGold.Core

/-! Executable reference lowering for pure checked expressions. This machine
shares the arithmetic and comparisons with the source semantics. It does
not model the native backends. -/
namespace RueGold
namespace Machine

/-- Each instruction carries the rest of its block. A branch stores its
continuation once, after both arms. -/
inductive Code where
  | halt
  | push (n : Nat) (k : Code)
  | load (slot : Nat) (k : Code)
  | apply (op : Op) (k : Code)
  | enter (k : Code)
  | leave (k : Code)
  | branch (cmp : Cmp) (yes no k : Code)
  deriving Repr

/-- Build code backwards so execution evaluates operands left to right.
Only the body of a let runs with its new slot in scope. -/
def lower : Expr → Code → Code
  | .lit n, k => .push n k
  | .var slot, k => .load slot k
  | .bin op a b, k => lower a (lower b (.apply op k))
  | .letE value body, k => lower value (.enter (lower body (.leave k)))
  | .branch c a b yes no, k =>
    lower a (lower b (.branch c (lower yes .halt) (lower no .halt) k))

/-- Slots and operands have separate stacks. The most recent operand is
the right one. A fault stops the block and skips its continuation. -/
def run : Code → List Nat → List Nat → Except Fault (List Nat × List Nat)
  | .halt, env, stack => pure (env, stack)
  | .push n k, env, stack =>
    if n ≤ maxWord then run k env (n :: stack) else .error .invalid
  | .load slot k, env, stack =>
    match env[slot]? with
    | some n => run k env (n :: stack)
    | none => .error .invalid
  | .apply op k, env, y :: x :: stack => do
    let n ← arith op x y
    run k env (n :: stack)
  | .enter k, env, n :: stack => run k (n :: env) stack
  | .leave k, _ :: env, stack => run k env stack
  | .branch c yes no k, env, y :: x :: stack => do
    let (slots, operands) ← if test c x y then run yes env stack else run no env stack
    run k slots operands
  | _, _, _ => .error .invalid

/-- For every continuation, success hands it the original slots and one
extra operand. Failure propagates the exact source fault. -/
theorem lower_correct (expr : Expr) (k : Code) (env stack : List Nat) :
    run (lower expr k) env stack = (do
      let n ← eval env expr
      run k env (n :: stack)) := by
  induction expr generalizing k env stack with
  | lit n =>
    simp only [lower, run, eval]
    split <;> rfl
  | var slot =>
    simp only [lower, run, eval]
    cases env[slot]? <;> rfl
  | bin op a b ha hb =>
    simp only [lower, ha, hb, run, eval, bind_assoc]
  | letE value body hv hb =>
    simp only [lower, hv, run, hb, eval, bind_assoc]
  | branch c a b yes no ha hb hy hn =>
    simp only [lower, ha, hb, run, hy, hn, eval, bind_assoc]
    congr 1
    funext x
    congr 1
    funext y
    split <;> simp only [pure_bind]

end Machine

/-- Execute one closed block, expecting exactly one result on the stack. -/
def execute (env : List Nat) (expr : Expr) : Result := do
  let (_, stack) ← Machine.run (Machine.lower expr .halt) env []
  match stack with
  | [n] => .ok n
  | _ => .error .invalid

theorem execute_correct (env : List Nat) (expr : Expr) : execute env expr = eval env expr := by
  unfold execute
  rw [Machine.lower_correct]
  cases eval env expr <;> rfl

end RueGold
