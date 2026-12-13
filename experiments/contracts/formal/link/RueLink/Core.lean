import RueGold

/-! Pure, first-order, acyclic calls. Function indices are zero-based
ordinals in the production source. Each call builds a fresh parameter
environment. Only an explicit successful return carries a word. -/
namespace RueLink
open RueGold

mutual
inductive Term where
  | lit (n : Nat)
  | var (slot : Nat)
  | bin (op : Op) (left right : Term)
  | letE (value body : Term)
  | branch (cmp : Cmp) (left right yes no : Term)
  | call (target : Nat) (args : Args)
  deriving Repr

inductive Args where
  | nil
  | cons (head : Term) (tail : Args)
  deriving Repr
end

def Args.length : Args → Nat
  | .nil => 0
  | .cons _ xs => xs.length + 1

structure Sig where
  inputs : List Interval
  post : Interval
  deriving Repr, DecidableEq

structure Func where
  id : Nat
  name : String
  sig : Sig
  body : Term
  deriving Repr

abbrev Dispatch := Nat → List Nat → Option Nat
abbrev Contracts := Nat → Option Sig

def Covers (ctx : Contracts) (d : Dispatch) : Prop :=
  ∀ i s, ctx i = some s → ∀ env, Fits s.inputs env →
    ∃ n, d i env = some n ∧ Holds s.post n

def checked (op : Op) (x y : Nat) : Option Nat :=
  (arith op x y).toOption

def word? (n : Nat) : Option Nat := if n ≤ maxWord then some n else none

mutual
def eval (d : Dispatch) (env : List Nat) : Term → Option Nat
  | .lit n => word? n
  | .var i => do word? (← env[i]?)
  | .bin op a b => do checked op (← eval d env a) (← eval d env b)
  | .letE a b => do eval d ((← eval d env a) :: env) b
  | .branch c a b y n => do
    if test c (← eval d env a) (← eval d env b) then eval d env y else eval d env n
  | .call i args => do word? (← d i (← evalArgs d env args))

def evalArgs (d : Dispatch) (env : List Nat) : Args → Option (List Nat)
  | .nil => some []
  | .cons head tail => do return (← eval d env head) :: (← evalArgs d env tail)
end

def Safe (d : Dispatch) (f : Func) : Prop :=
  ∀ env, Fits f.sig.inputs env → ∃ n, eval d env f.body = some n ∧ Holds f.sig.post n

end RueLink
