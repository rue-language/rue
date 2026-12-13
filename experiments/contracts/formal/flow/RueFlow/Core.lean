import Std

/-! Independent executable semantics of the scalar and iteration fragment.
All mathematical results are computed over Nat before any range check.
No host-sized arithmetic or implicit scalar conversions occur here. -/

namespace RueFlow

inductive Ty where
  | bool | u8 | u16 | u32 | u64
  deriving Repr, DecidableEq

def Ty.cap : Ty → Nat
  | .bool => 1
  | .u8 => 255
  | .u16 => 65535
  | .u32 => 4294967295
  | .u64 => 18446744073709551615

structure Bounds where
  lo : Nat
  hi : Nat
  deriving Repr

def Bounds.holds (b : Bounds) (v : Nat) : Prop := b.lo ≤ v ∧ v ≤ b.hi
instance (b : Bounds) (v : Nat) : Decidable (b.holds v) :=
  inferInstanceAs (Decidable (b.lo ≤ v ∧ v ≤ b.hi))

def domain (t : Ty) : Bounds := ⟨0, t.cap⟩

inductive Fault where
  | overflow | divZero | remZero | index | byte | invariant
  | precondition | postcondition | budget | type
  deriving Repr, DecidableEq

def Fault.describe : Fault → String
  | .overflow => "overflow"
  | .divZero => "division by zero"
  | .remZero => "remainder by zero"
  | .index => "out of bounds"
  | .byte => "byte out of range"
  | .invariant => "invariant"
  | .precondition => "precondition"
  | .postcondition => "postcondition"
  | .budget => "budget"
  | .type => "type"

structure Scalar where
  ty : Ty
  n : Nat
  fits : n ≤ ty.cap
  deriving Repr

def checked (t : Ty) (n : Nat) : Except Fault Scalar :=
  if h : n ≤ t.cap then .ok ⟨t, n, h⟩ else .error .overflow

def truth (b : Bool) : Scalar := ⟨.bool, if b then 1 else 0, by cases b <;> decide⟩

def convert (t : Ty) (x : Scalar) : Except Fault Scalar :=
  if t == .bool || x.ty == .bool then .error .type else checked t x.n

inductive Op where
  | add | sub | mul | div | rem | eq | ne | lt | le | gt | ge
  deriving Repr, DecidableEq

def Op.comparison : Op → Bool
  | .eq | .ne | .lt | .le | .gt | .ge => true
  | _ => false

/-- The rules for a pair of operand types, including all dead branches. -/
def Op.result (op : Op) (a b : Ty) : Option Ty :=
  if a != b then none
  else if op == .eq || op == .ne then some .bool
  else if a == .bool then none
  else if op.comparison then some .bool else some a

def binary (op : Op) (x y : Scalar) : Except Fault Scalar :=
  if (op.result x.ty y.ty).isNone then .error .type else
  match op with
  | .add => checked x.ty (x.n + y.n)
  | .sub => if y.n ≤ x.n then checked x.ty (x.n - y.n) else .error .overflow
  | .mul => checked x.ty (x.n * y.n)
  | .div => if y.n = 0 then .error .divZero else checked x.ty (x.n / y.n)
  | .rem => if y.n = 0 then .error .remZero else checked x.ty (x.n % y.n)
  | .eq => .ok (truth (x.n == y.n))
  | .ne => .ok (truth (x.n != y.n))
  | .lt => .ok (truth (x.n < y.n))
  | .le => .ok (truth (x.n ≤ y.n))
  | .gt => .ok (truth (x.n > y.n))
  | .ge => .ok (truth (x.n ≥ y.n))

inductive Kind where
  | atom (ty : Ty)
  | slice (ty : Ty)
  | buffer (ty : Ty)
  deriving Repr, DecidableEq

inductive Value where
  | atom (x : Scalar)
  | seq (ty : Ty) (owner : Bool) (xs : Array Scalar)
  deriving Repr

def Value.kind : Value → Kind
  | .atom x => .atom x.ty
  | .seq ty own _ => if own then .buffer ty else .slice ty

/-- An update is allowed only when the slot retains both its type and
declared invariant. Other scalar bindings and slice views are immutable. -/
structure Cell where
  val : Value
  bound : Option Bounds := none
  deriving Repr

def assign (c : Cell) (x : Scalar) : Except Fault Cell :=
  match c.bound with
  | none => .error .type
  | some b =>
    if c.val.kind = .atom x.ty then
      if b.holds x.n then .ok ⟨.atom x, some b⟩ else .error .invariant
    else .error .type

mutual
inductive Expr where
  | number (n : Nat)
  | boolean (b : Bool)
  | name (x : String)
  | cast (ty : Ty) (e : Expr)
  | binary (op : Op) (a b : Expr)
  | neg (e : Expr)
  | and (a b : Expr)
  | or (a b : Expr)
  | choose (cond yes no : Expr)
  | block (stmts : List Stmt) (result : Expr)
  | call (name : String) (args : List Expr) (bang console : Bool)
  | borrow (name : String)
  | array (ty : Ty) (items : List Expr)
  | literal (bytes : List UInt8)
  | buffer (ty : Ty)
  | len (name : String)
  | index (name : String) (i : Expr)
  | count (name binder : String) (predicate : Expr)
inductive Stmt where
  | bind (name : String) (init : Expr)
  | mutable (name : String) (ty : Ty) (bound : Bounds) (init : Expr)
  | assign (name : String) (e : Expr)
  | loop (name : String) (first stop body : Expr)
  | write (e : Expr)
  | print (e : Expr)
  | bytes (xs : List UInt8)
  | push (name : String) (e : Expr)
  | set (name : String) (index e : Expr)
end

structure Param where
  name : String
  kind : Kind
  bound : Bounds

structure Fn where
  name : String
  params : List Param
  result : Ty
  post : Bounds
  bang : Bool
  console : Bool
  body : Expr

abbrev Program := List Fn

def getFn (p : Program) (name : String) : Option Fn := p.find? (·.name == name)

end RueFlow
