import RueFlow.Core

/-! Nominal algebraic data. Semantic values use named members and payloads.
They have no machine offsets, padding or hidden tag conventions. -/
namespace RueData
open RueFlow (Scalar Bounds Fault Op)

inductive Ty where
  | scalar (t : RueFlow.Ty)
  | named (name : String)
  deriving Repr, DecidableEq

structure Member where
  name : String
  ty : Option Ty
  bound : Bounds
  deriving Repr

structure Decl where
  name : String
  isEnum : Bool
  members : List Member
  deriving Repr

abbrev Schema := List Decl

def getDecl (schema : Schema) (name : String) : Option Decl := schema.find? (·.name == name)

def Decl.member (d : Decl) (name : String) : Option Member := d.members.find? (·.name == name)

inductive Value where
  | atom (x : Scalar)
  | record (name : String) (fields : List Value)
  | variant (name tag : String) (payload : Option Value)
  deriving Repr

def Value.ty : Value → Ty
  | .atom x => .scalar x.ty
  | .record name _ | .variant name _ _ => .named name

/-- Use the intrinsic proof of an unsigned width whenever the bound is
the entire domain. This also lets the evaluator reduce on a symbolic
scalar without deciding a comparison on its unknown value. -/
def acceptsScalar (b : Bounds) (x : Scalar) : Bool :=
  if b.lo == 0 && b.hi == x.ty.cap then true else decide (b.holds x.n)

@[simp] theorem acceptsScalar_iff (b : Bounds) (x : Scalar) :
    acceptsScalar b x = true ↔ b.holds x.n := by
  unfold acceptsScalar
  split
  · rename_i eq
    simp at eq
    simp [RueFlow.Bounds.holds, eq.1, eq.2, x.fits]
  · simp

/-- Immediate type and range check. Nested values have already passed
their own checks during construction or input decoding. -/
def Member.accepts (m : Member) : Option Value → Bool
  | none => m.ty.isNone
  | some v => m.ty == some v.ty && match v with
    | .atom x => acceptsScalar m.bound x
    | _ => true

def fieldsOk : List Member → List Value → Bool
  | [], [] => true
  | m :: ms, v :: vs => m.accepts (some v) && fieldsOk ms vs
  | _, _ => false

def getField (name : String) : List Member → List Value → Option Value
  | m :: ms, v :: vs => if name == m.name then some v else getField name ms vs
  | _, _ => none

inductive Kind where
  | value (ty : Ty)
  | loan (ty : Ty)
  | slice (ty : Ty)
  | buffer (ty : Ty)
  deriving Repr, DecidableEq

/-- A loan is an argument convention. The callee observes the immutable
contents and can freely copy them. Values contain no reference constructor. -/
def Kind.localKind : Kind → Kind
  | .loan t => .value t
  | k => k

inductive Datum where
  | value (x : Value)
  | seq (ty : Ty) (owner : Bool) (xs : Array Value)
  deriving Repr

def Datum.kind : Datum → Kind
  | .value x => .value x.ty
  | .seq ty own _ => if own then .buffer ty else .slice ty

structure Cell where
  val : Datum
  bound : Option Bounds := none
  deriving Repr

def assign (c : Cell) (x : Scalar) : Except Fault Cell :=
  match c.bound with
  | none => .error .type
  | some b =>
    if c.val.kind = .value (.scalar x.ty) then
      if b.holds x.n then .ok ⟨.value (.atom x), some b⟩ else .error .invariant
    else .error .type

mutual
inductive Expr where
  | number (n : Nat)
  | boolean (b : Bool)
  | name (x : String)
  | cast (ty : RueFlow.Ty) (e : Expr)
  | binary (op : Op) (a b : Expr)
  | neg (e : Expr)
  | and (a b : Expr)
  | or (a b : Expr)
  | choose (cond yes no : Expr)
  | block (stmts : List Stmt) (result : Expr)
  | call (name : String) (args : List Expr) (bang console : Bool)
  | borrow (name : String)
  | loan (place : Expr)
  | array (ty : Ty) (items : List Expr)
  | literal (bytes : List UInt8)
  | buffer (ty : Ty)
  | len (name : String)
  | index (name : String) (i : Expr)
  | count (name binder : String) (predicate : Expr)
  | record (name : String) (fields : List Expr)
  | field (base : Expr) (name : String)
  | variant (name tag : String) (payload : Option Expr)
  | cases (subject : Expr) (name : String) (arms : List Arm)
inductive Arm where
  | mk (tag : String) (binder : Option String) (body : Expr)
inductive Stmt where
  | bind (name : String) (init : Expr)
  | mutable (name : String) (ty : RueFlow.Ty) (bound : Bounds) (init : Expr)
  | assign (name : String) (e : Expr)
  | loop (name : String) (first stop body : Expr)
  | write (e : Expr)
  | print (e : Expr)
  | bytes (xs : List UInt8)
  | push (name : String) (e : Expr)
  | set (name : String) (index e : Expr)
end

/-- Place grammar for projections. An index is rooted in a collection
name. The index expression has no additional syntactic restrictions. -/
def Expr.placeRoot : Expr → Option String
  | .name x | .index x _ => some x
  | .field base _ => base.placeRoot
  | _ => none

/-- Bare arguments use `borrow` for values and slices alike. Projected
arguments use `loan`. A temporary never qualifies as a place. -/
def Expr.borrowRoot : Expr → Option String
  | .borrow x => some x
  | .loan (.field base _) => base.placeRoot
  | .loan (.index x _) => some x
  | _ => none

def Arm.tag : Arm → String
  | .mk t _ _ => t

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

structure Program where
  schema : Schema
  functions : List Fn

def getFn (p : Program) (name : String) : Option Fn := p.functions.find? (·.name == name)

end RueData
