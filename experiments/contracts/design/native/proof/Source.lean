import Std
import Literals

/-!
A closed, canonical fragment of the ownership dialect. The checked unit
is the four-argument function. The fixed main is an adapter for running
the same sources through the general compiler.
-/
namespace Kernel

inductive Var where
  | a | b | c | d
  deriving DecidableEq, Repr

inductive Rel where
  | lt | le | gt | ge | eq | ne
  deriving DecidableEq, Repr

inductive Tree where
  | arg (x : Var)
  | lit (n : Fin 256)
  | sub (x y : Var)
  | test (x : Var) (op : Rel) (y : Var) (yes no : Tree)
  deriving Repr

abbrev Text := List Nat

def Var.text : Var → Text
  | .a => ascii% "a" | .b => ascii% "b" | .c => ascii% "c" | .d => ascii% "d"

def Rel.text : Rel → Text
  | .lt => ascii% "<" | .le => ascii% "<=" | .gt => ascii% ">"
  | .ge => ascii% ">=" | .eq => ascii% "==" | .ne => ascii% "!="

def decimal (n : Fin 256) : Text :=
  let k := n.val
  (if k ≥ 100 then [48 + k/100] else []) ++
  (if k ≥ 10 then [48 + k/10%10] else []) ++ [48 + k%10]

def pretty (indent : Text) : Tree → Text
  | .arg x => indent ++ ascii% "return " ++ x.text ++ ascii% ";\n"
  | .lit n => indent ++ ascii% "return " ++ decimal n ++ ascii% ";\n"
  | .sub x y => indent ++ ascii% "return " ++ x.text ++ ascii% " - " ++ y.text ++ ascii% ";\n"
  | .test x op y l r =>
     indent ++ ascii% "if " ++ x.text ++ [32] ++ op.text ++ [32] ++ y.text ++ ascii% " {\n" ++
     pretty (indent ++ ascii% "    ") l ++ indent ++ ascii% "} else {\n" ++
     pretty (indent ++ ascii% "    ") r ++ indent ++ ascii% "}\n"

def header : Text := ascii% "module Kernel;\n\nfn choose(a: u64, b: u64, c: u64, d: u64) -> u64 no_panic {\n"
def footer : Text := ascii% "}\n\npub fn main(borrow input: [u64]) -> u64 {\n    return choose(input[0], input[1], input[2], input[3]);\n}\n"

def source (t : Tree) : Text := header ++ pretty (ascii% "    ") t ++ footer

abbrev Args := Var → Fin (2^64)
def word (e : Args) (x : Var) := (e x).val

def Rel.holds (x y : Nat) : Rel → Bool
  | .lt => decide (x < y) | .le => decide (x ≤ y) | .gt => decide (x > y)
  | .ge => decide (x ≥ y) | .eq => decide (x = y) | .ne => decide (x ≠ y)

/-- Checked unsigned subtraction faults on underflow. -/
def eval (e : Args) : Tree → Option Nat
  | .arg x => some (word e x)
  | .lit n => some n.val
  | .sub x y => if word e y ≤ word e x then some (word e x - word e y) else none
  | .test x op y l r =>
      if op.holds (word e x) (word e y) then eval e l else eval e r

/-- Each pair in the context states that the first argument is at least
the second one. Retain facts from every enclosing comparison. -/
abbrev Facts := List (Var × Var)

def learn (x y : Var) : Rel → Bool → Facts
  | .lt, true | .le, true | .gt, false | .ge, false => [(y,x)]
  | .gt, true | .ge, true | .lt, false | .le, false => [(x,y)]
  | .eq, true | .ne, false => [(x,y),(y,x)]
  | .eq, false | .ne, true => []

def safe (facts : Facts) : Tree → Bool
  | .sub x y => decide (x = y ∨ (x,y) ∈ facts)
  | .test x op y l r => safe (learn x y op true ++ facts) l &&
                         safe (learn x y op false ++ facts) r
  | _ => true

def TrueOf (e : Args) (facts : Facts) :=
  ∀ p ∈ facts, word e p.2 ≤ word e p.1

theorem extend {e : Args} {f : Facts} (h : TrueOf e f) {x y : Var} {op : Rel} {b : Bool}
    (test : op.holds (word e x) (word e y) = b) : TrueOf e (learn x y op b ++ f) := by
  intro p hp
  rcases List.mem_append.mp hp with l | r
  · cases op <;> cases b <;> simp [learn, Rel.holds] at l test <;>
      rcases l with (rfl | rfl) <;> simp <;> omega
  · exact h p r

theorem safe_total (e : Args) (t : Tree) {f : Facts} (env : TrueOf e f) (ok : safe f t = true) :
    ∃ n, eval e t = some n ∧ n < 2^64 := by
  induction t generalizing f with
  | arg x => exact ⟨_, rfl, (e x).isLt⟩
  | lit n => exact ⟨_, rfl, Nat.lt_trans n.isLt (by decide)⟩
  | sub x y =>
    have le : word e y ≤ word e x := by
      simp only [safe, decide_eq_true_eq] at ok
      rcases ok with rfl | mem
      · exact Nat.le_refl _
      · exact env _ mem
    exact ⟨_, by simp only [eval, if_pos le], Nat.lt_of_le_of_lt (Nat.sub_le (word e x) (word e y)) (e x).isLt⟩
  | test x op y l r ihl ihr =>
    have both := Bool.and_eq_true_iff.mp ok
    cases hb : op.holds (word e x) (word e y) with
    | true => simpa [eval, hb] using ihl (extend env hb) both.1
    | false => simpa [eval, hb] using ihr (extend env hb) both.2

end Kernel
