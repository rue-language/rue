import PhaseOne.Index
import PhaseOne.Packet

/-! Run with `lake env lean --run Costs.lean`. Measure the executable
checker on accepted inputs. See trials/cost.md for the counting rules. -/
open PhaseOne

namespace Costs

-- Successful checks visit every syntactic edge, including exits, once.
-- Count the slots read by gather and the list cells used to locate them.
def work {F K Op : Type} (bs : Region F K Op) (indexed := false) : String := Id.run do
  let edges := bs.flatMap fun b => match b.term with
    | .go j => [j.route]
    | .branch _ y n => [y.route, n.route]
    | .leave k a => [(.exit k, a)]
  let slots := edges.flatMap fun (_, a) => a.values ++ a.rights
  let cells := edges.map fun (d, _) => match d with
    | .label i => i + 1
    | .exit _ => 0
  let ops := (bs.map fun b => b.body.length).sum
  return s!"{bs.length},{ops},{edges.length},{slots.length},{(slots.map Nat.succ).sum},{if indexed then 0 else cells.sum}"

-- Keep construction, warm-up, counting and sorting outside the timer.
-- Read each input through an IO reference and consume each result.
def report {α : Type} (name info : String) (check : α → Bool) (x : α) (batch : Nat) :
    IO Unit := do
  let input ← IO.mkRef x
  unless check (← input.get) do throw (IO.userError s!"{name} failed warm-up")
  let mut samples := #[]
  for _ in [:7] do
    let start ← IO.monoNanosNow
    for _ in [:batch] do
      unless check (← input.get) do throw (IO.userError s!"{name} failed")
    samples := samples.push (((← IO.monoNanosNow) - start) / batch)
  IO.println s!"{name},{info},{batch},{(samples.qsort (· < ·))[3]!}"

-- Synthetic instructions introduce a fresh guard bit. Each right has a
-- distinct required key. The harness observes only the static decision.
abbrev Graph := Region Nat Nat Unit

def rules : Checker Nat Nat Unit where
  op := fun _ s => some {s with values := 0 :: s.values}
  guardOK := fun s i => decide (s.values[i]? = some 0)
  fits := fun s t => decide (s = t)
  exits := fun k _ => decide (k = .success)

-- A chain of n sources. Each can go straight to the same join, and
-- all but the last can also continue to the next source. Padding exits
-- are disconnected. Only the numeric join label depends on 'before'.
def graph (n width before after : Nat) (rev := true) : Graph :=
  let keys := List.range width
  let order := if rev then keys.reverse else keys
  let pass : Args := ⟨[], keys⟩
  let jump : Jump := ⟨n + before, ⟨[], order⟩⟩
  let sources : Graph := (List.range n).map fun i =>
    if i + 1 == n then ⟨⟨[], keys⟩, [], .go jump⟩
    else ⟨⟨[], keys⟩, [()], .branch 0 jump ⟨i + 1, pass⟩⟩
  let pad := fun m => List.replicate m (⟨⟨[], []⟩, [], .leave .success ⟨[], []⟩⟩ :
    Block Nat Nat Unit)
  sources ++ pad before ++ [⟨⟨[], order⟩, [], .leave .success pass⟩] ++ pad after

def checkFirst (p : Graph) : Bool :=
  p.head?.any fun b => rules.body p b.term b.body b.params

def controls : IO Unit := do
  let p := graph 8 2 0 0
  let bad := p ++ [⟨⟨[], []⟩, [], .leave .failure ⟨[], []⟩⟩]
  let changed := p.modify 8 fun b => {b with params := ⟨[], [0,1]⟩}
  unless checkFirst bad && !rules.check bad && !checkFirst changed do
    throw (IO.userError "unexpected dependencies of first block")

def compare (name : String) (p : Graph) : IO Unit := do
  let b :: _ := p | throw (IO.userError "missing source")
  report s!"{name}/first" (work [b]) checkFirst p 32
  report s!"{name}/all" (work p) rules.check p (max 1 (64 / p.length))
  let cached := (Checker.index p,b)
  report s!"{name}/cached" (work [b] true) (fun t => rules.localCheck t.1 t.2) cached 32
  report s!"{name}/indexed" (work p true) rules.indexed p (max 1 (64 / p.length))

open PhaseOne.Packet in
def loops : IO Unit := do
  let p := trial false
  report "packet/all" (work p) (checker pollOnly).check p 8
  -- Host rounds are absent from the input to the checker. Exercise the
  -- same erased code for each count and validate the final clock and exit.
  let code := erase p
  IO.println "rounds,execution_steps"
  for n in [0, 1, 32, 256] do
    let h : Host := ⟨n, fun _ => false, fun _ => none, fun _ _ _ => (none, none)⟩
    let steps := fuel false h n 0
    let w : World := { left := (0,0), right := (0,0) }
    let m := machine pollOnly h
    let some prev := m.run code (steps - 1) (start input w)
      | throw (IO.userError "packet refused")
    let some s := m.step code prev | throw (IO.userError "packet exit refused")
    unless s.world.clock == n && decide (prev.pc ≠ s.pc ∧ s.pc = .atDest (.exit .success)) do
      throw (IO.userError "wrong packet result")
    IO.println s!"{n},{steps}"

end Costs

open Costs in
def main : IO Unit := do
  controls
  IO.println "case,blocks,ops,edges,slots,slot_cells,label_cells,batch,median_ns"
  for n in [8, 64, 256, 1024] do
    compare s!"join-{n}" (graph n 2 0 0)
  for width in [4, 16, 64, 128] do
    compare s!"identity-{width}" (graph 1 width 0 0 false)
    compare s!"reverse-{width}" (graph 1 width 0 0)
  for extra in [256, 4096] do
    compare s!"after-{extra}" (graph 8 2 0 extra)
    compare s!"before-{extra}" (graph 8 2 extra 0)
  loops
