import Init

/-! Pure checked expressions in experimental Rue. Work in mathematical naturals
so an out-of-range intermediate cannot silently wrap. -/
namespace RueGold

def maxWord : Nat := 18446744073709551615

inductive Op where
  | add | sub | mul | div | rem
  deriving Repr, DecidableEq

inductive Cmp where
  | lt | le | gt | ge | eq | ne
  deriving Repr, DecidableEq

def test (c : Cmp) (x y : Nat) : Bool :=
  match c with
  | .lt => decide (x < y)
  | .le => decide (x ≤ y)
  | .gt => decide (x > y)
  | .ge => decide (x ≥ y)
  | .eq => decide (x = y)
  | .ne => decide (x ≠ y)

inductive Fault where
  | overflow | divZero | remZero | invalid
  deriving Repr, DecidableEq

abbrev Result := Except Fault Nat

def arith (op : Op) (x y : Nat) : Result :=
  match op with
  | .add => if x + y ≤ maxWord then .ok (x + y) else .error .overflow
  | .sub => if y ≤ x then .ok (x - y) else .error .overflow
  | .mul => if x * y ≤ maxWord then .ok (x * y) else .error .overflow
  | .div => if y = 0 then .error .divZero else .ok (x / y)
  | .rem => if y = 0 then .error .remZero else .ok (x % y)

structure Interval where
  lo : Nat
  hi : Nat
  deriving Repr, DecidableEq

def Holds (r : Interval) (n : Nat) : Prop := r.lo ≤ n ∧ n ≤ r.hi ∧ n ≤ maxWord

/-- Parameters occupy slots in declaration order. A let prepends a new slot. -/
inductive Expr where
  | lit (n : Nat)
  | var (slot : Nat)
  | bin (op : Op) (left right : Expr)
  | letE (value body : Expr)
  | branch (cmp : Cmp) (left right yes no : Expr)
  deriving Repr, DecidableEq

def eval (env : List Nat) : Expr → Result
  | .lit n => if n ≤ maxWord then .ok n else .error .invalid
  | .var slot => match env[slot]? with | some n => .ok n | none => .error .invalid
  | .bin op a b => do arith op (← eval env a) (← eval env b)
  | .letE a b => do eval ((← eval env a) :: env) b
  | .branch c a b yes no => do
    if test c (← eval env a) (← eval env b) then eval env yes else eval env no

/-- Each slot has a word in its assigned interval. Check arity too. -/
def Fits : List Interval → List Nat → Prop
  | [], [] => True
  | r :: rs, x :: xs => Holds r x ∧ Fits rs xs
  | _, _ => False

end RueGold
