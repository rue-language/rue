import Std

/-!
Observation. Construct a copy of a finite binary tree. Each nonempty node
needs one frame and one fresh slot, in root-left-right order. On success
return the numbered tree, the next free slot and all allocations. On failure
report the first rejected request (zero-based depth and slot, stack checked
first), all allocations and every release in order. No releases precede
the failure. A failed construction must release its entire prefix in reverse.
A successful tree remains owned until explicitly destroyed.

Budgets count logical slots and active nonempty nodes. Empty children and
the check before entering a frame are free. The allocator supplies every
slot below its limit, monotonically, with no reuse during construction.
Destructors are total and allocation-free. Tree destruction checks the same
frame budget as construction. Trace storage, traversal of the input by the
specification and Lean's own execution resources are outside the model.
-/
namespace PhaseZero.Recursive

inductive Tree (α : Type) where
  | empty
  | node (value : α) (left right : Tree α)
  deriving Repr, DecidableEq

abbrev Input := Tree Nat
abbrev Owned := Tree (Nat × Nat) -- slot, payload

structure Budget where
  slots : Nat
  frames : Nat
  deriving Repr, DecidableEq

inductive Cause where
  | stack
  | allocation
  deriving Repr, DecidableEq

structure Failure where
  cause : Cause
  slot : Nat
  depth : Nat
  deriving Repr, DecidableEq

inductive Observation where
  | ready (tree : Owned) (next : Nat) (allocated : List Nat)
  | stopped (error : Failure) (allocated released : List Nat)
  deriving Repr, DecidableEq

/-- Right, left, parent. Refuse if cleanup itself would overflow. -/
def destroy (frames : Nat) (t : Owned) (depth : Nat := 0) : Option (List Nat) :=
  match t with
  | .empty => some []
  | .node (slot, _) l r =>
    if depth < frames then do
      let right ← destroy frames r (depth + 1)
      let left ← destroy frames l (depth + 1)
      return right ++ left ++ [slot]
    else none

/-- A checked recursive constructor. The right subtree starts at the slot
returned by the left. If it fails, the completed left tree needs a separate
destruction pass while the parent frame is still held. -/
def build (b : Budget) (t : Input) (base depth : Nat := 0) : Option Observation :=
  match t with
  | .empty => some (.ready .empty base [])
  | .node x l r =>
    if depth < b.frames then
      if base < b.slots then do
        match ← build b l (base + 1) (depth + 1) with
        | .stopped e made drops => return .stopped e (base :: made) (drops ++ [base])
        | .ready left next made =>
          match ← build b r next (depth + 1) with
          | .stopped e more drops =>
            let prior ← destroy b.frames left (depth + 1)
            return .stopped e (base :: (made ++ more)) (drops ++ prior ++ [base])
          | .ready right last more =>
            return .ready (.node (base, x) left right) last (base :: (made ++ more))
      else some (.stopped ⟨.allocation, base, depth⟩ [] [])
    else some (.stopped ⟨.stack, base, depth⟩ [] [])

/-- A compositional summary. Siblings retain their slots but reuse frames. -/
def need : Input → Budget
  | .empty => ⟨0, 0⟩
  | .node _ l r =>
    let a := need l
    let b := need r
    ⟨a.slots + b.slots + 1, max a.frames b.frames + 1⟩

def fits (b : Budget) (t : Input) (base depth : Nat := 0) : Prop :=
  base + (need t).slots ≤ b.slots ∧ depth + (need t).frames ≤ b.frames

/-- Expected output without dynamic checks or allocation. -/
def number (t : Input) (base : Nat := 0) : Owned :=
  match t with
  | .empty => .empty
  | .node x l r =>
    .node (base, x) (number l (base + 1)) (number r (base + 1 + (need l).slots))

/-- Independent specification as a flat list of (slot, depth) requests. -/
def requests (t : Input) (base depth : Nat := 0) : List (Nat × Nat) :=
  match t with
  | .empty => []
  | .node _ l r =>
    (base, depth) :: (requests l (base + 1) (depth + 1) ++
      requests r (base + 1 + (need l).slots) (depth + 1))

def firstFailure (b : Budget) (t : Input) (base depth : Nat := 0) : Option Failure :=
  (requests t base depth).findSome? fun (slot, d) =>
    if b.frames ≤ d then some ⟨.stack, slot, d⟩
    else if b.slots ≤ slot then some ⟨.allocation, slot, d⟩
    else none

private theorem first_node (b : Budget) (x : Nat) (l r : Input) (base depth : Nat) :
    firstFailure b (.node x l r) base depth =
      if depth < b.frames then
        if base < b.slots then
          (firstFailure b l (base + 1) (depth + 1)).or
            (firstFailure b r (base + 1 + (need l).slots) (depth + 1))
        else some ⟨.allocation, base, depth⟩
      else some ⟨.stack, base, depth⟩ := by
  simp only [firstFailure, requests, List.findSome?_cons, List.findSome?_append]
  by_cases d : b.frames ≤ depth <;> by_cases s : b.slots ≤ base <;>
    simp [← Nat.not_le, d, s]

/-- The flat requests really are consecutive, including across siblings. -/
theorem consecutive (t : Input) (base depth : Nat) :
    (requests t base depth).map Prod.fst = List.range' base (need t).slots := by
  induction t generalizing base depth with
  | empty => rfl
  | node x l r il ir =>
    simp only [requests, List.map_cons, List.map_append, il, ir, List.range'_append_1, need]
    rfl

/-- Splitting an allocation prefix at the end of the left subtree. -/
private theorem cut (base n stop : Nat) (le : base + 1 + n ≤ stop) :
    List.range' base (stop - base) = base ::
      (List.range' (base + 1) n ++ List.range' (base + 1 + n) (stop - (base + 1 + n))) := by
  rw [List.range'_append_1, show stop - base = n + (stop - (base + 1 + n)) + 1 by omega]
  rfl

def Failure.exhausted (e : Failure) (b : Budget) : Prop :=
  e.slot ≤ b.slots ∧ e.depth ≤ b.frames ∧
    match e.cause with
    | .stack => e.depth = b.frames
    | .allocation => e.slot = b.slots ∧ e.depth < b.frames

/-- Any valid starting offsets, including inside a call. Every execution
returns an observation. Neither failure cleanup nor later destruction of a
successful result can run out of frames. -/
theorem contract (b : Budget) (t : Input) (base depth : Nat)
    (slots : base ≤ b.slots) (frames : depth ≤ b.frames) :
    match firstFailure b t base depth with
    | none =>
      fits b t base depth ∧
      build b t base depth =
        some (.ready (number t base) (base + (need t).slots) (List.range' base (need t).slots)) ∧
      destroy b.frames (number t base) depth = some (List.range' base (need t).slots).reverse
    | some e =>
      ¬ fits b t base depth ∧ base ≤ e.slot ∧ e.slot < base + (need t).slots ∧
      e.exhausted b ∧
      build b t base depth =
        some (.stopped e (List.range' base (e.slot - base))
          (List.range' base (e.slot - base)).reverse) := by
  induction t generalizing base depth with
  | empty => exact ⟨⟨slots, frames⟩, rfl, rfl⟩
  | node x l r il ir =>
    rw [first_node, build]
    by_cases d : depth < b.frames
    · by_cases s : base < b.slots
      · simp only [if_pos d, if_pos s]
        specialize il (base + 1) (depth + 1) s d
        cases hl : firstFailure b l (base + 1) (depth + 1) <;> rw [hl] at il
        · obtain ⟨⟨ls, lf⟩, left, drop⟩ := il
          specialize ir (base + 1 + (need l).slots) (depth + 1) ls d
          cases hr : firstFailure b r (base + 1 + (need l).slots) (depth + 1) <;> rw [hr] at ir
          · obtain ⟨⟨rs, rf⟩, right, drop'⟩ := ir
            have ids : List.range' base ((need l).slots + (need r).slots + 1) =
                base :: (List.range' (base + 1) (need l).slots ++
                  List.range' (base + 1 + (need l).slots) (need r).slots) := by
              rw [List.range'_append_1, List.range'_succ]
            simp [-List.range'_append_1, ids, left, right, number, need, fits,
              destroy, d, drop, drop']
            omega
          · obtain ⟨bad, le, lt, full, right⟩ := ir
            unfold fits at bad
            simp [-List.range'_append_1, left, right, drop, need, fits, cut _ _ _ le, full]
            omega
        · obtain ⟨bad, le, lt, full, left⟩ := il
          unfold fits at bad
          simp [left, need, fits, cut base 0 _ le, full]
          omega
      · simp [s, d, fits, need, Failure.exhausted] <;> omega
    · simp [d, fits, need, Failure.exhausted] <;> omega

/-- Two numbers decide success exactly, without simulating allocation. -/
theorem summary (b : Budget) (t : Input) :
    (need t).slots ≤ b.slots ∧ (need t).frames ≤ b.frames ↔
      ∃ tree next made, build b t = some (.ready tree next made) := by
  have result := contract b t 0 0 (Nat.zero_le _) (Nat.zero_le _)
  cases h : firstFailure b t <;> rw [h] at result
  · obtain ⟨ok, ran, _⟩ := result
    simpa [fits, ran] using ok
  · obtain ⟨bad, _, _, _, ran⟩ := result
    simpa [fits, ran] using bad

/-- Publishing a tree also transfers a future stack requirement. For a
later call site the original height bound is both necessary and sufficient. -/
theorem cleanup (t : Input) (base depth frames : Nat) (valid : depth ≤ frames) :
    (destroy frames (number t base) depth).isSome = true ↔ depth + (need t).frames ≤ frames := by
  induction t generalizing base depth with
  | empty => simpa [destroy, number, need] using valid
  | node x l r il ir =>
    by_cases d : depth < frames
    · simp [number, destroy, d, need, Option.isSome_bind, Option.any_eq_true_iff_get,
        il _ _ d, ir _ _ d]
      omega
    · simp [number, destroy, d, need]
      omega

namespace Challenges

def small : Input := .node 20 (.node 21 .empty .empty) .empty
def tall : Input := .node 30 .empty (.node 31 .empty (.node 32 .empty .empty))
def leftDeep : Input := .node 10 tall small
def rightDeep : Input := .node 10 small tall

/-- Swapping siblings preserves both bounds. In one order the fourth
request exceeds the stack. In the other order the fifth request exceeds
the heap after the entire left tree and the right root have been acquired.
Cleanup drops the right root, left child, left root and finally parent. -/
theorem different_failures :
    need leftDeep = ⟨6, 4⟩ ∧ need rightDeep = ⟨6, 4⟩ ∧
    build ⟨4, 3⟩ leftDeep =
      some (.stopped ⟨.stack, 3, 3⟩ [0, 1, 2] [2, 1, 0]) ∧
    build ⟨4, 3⟩ rightDeep =
      some (.stopped ⟨.allocation, 4, 2⟩ [0, 1, 2, 3] [3, 2, 1, 0]) := by decide

/-- Even a perfect success test cannot replace the traversal on the
failure path if the caller observes which resource ran out first. -/
theorem cannot_predict (predict : Budget → Budget → Option Cause) :
    ¬ ∀ b t, predict b (need t) = (firstFailure b t).map Failure.cause := by
  intro h
  have stack : predict ⟨4, 3⟩ ⟨6, 4⟩ = some .stack := h ⟨4, 3⟩ leftDeep
  have alloc : predict ⟨4, 3⟩ ⟨6, 4⟩ = some .allocation := h ⟨4, 3⟩ rightDeep
  rw [stack] at alloc
  contradiction

example : build ⟨0, 0⟩ .empty = some (.ready .empty 0 []) := by decide

/-- Simultaneous exhaustion. The stack check precedes allocation. -/
example : build ⟨5, 3⟩ rightDeep =
    some (.stopped ⟨.stack, 5, 3⟩ [0, 1, 2, 3, 4] [4, 3, 2, 1, 0]) := by decide

/-- No spare frame required for cleanup. A caller that later reduces
the available depth by one can no longer safely destroy this tree. -/
theorem exact_fit :
    build ⟨6, 4⟩ rightDeep = some (.ready (number rightDeep) 6 [0, 1, 2, 3, 4, 5]) ∧
    destroy 4 (number rightDeep) = some [5, 4, 3, 2, 1, 0] ∧
    destroy 3 (number rightDeep) = none := by decide

end Challenges
end PhaseZero.Recursive
