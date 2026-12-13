import PhaseOne

/-! Recompute the observations from executable code. -/
open PhaseOne

def ensure (ok : Bool) (what : String) : IO Unit := do
  unless ok do throw (IO.userError s!"Mismatch in {what}")

open Lease in
def joins : IO Unit := do
  let mut safe := 0
  let mut right := 0
  let bits := [true,false]
  for a in bits do
    for b in bits do
      for c in bits do
        for d in bits do
          let accepted := checker.indexed (program a b c d)
          let x := observe a b c d true 10 20
          let y := observe a b c d false 10 20
          ensure (accepted == (x.isSome && y.isSome)) "join safety"
          if accepted then safe := safe + 1
          if x == some 10 && y == some 20 then right := right + 1
  IO.println s!"16 wirings, {safe} safe, {right} returns the requested byte on both paths"
  ensure (safe == 4 && right == 1) "join policy"

open Stored Stored.Example in
def stored : IO Unit := do
  let some q := trial 1 22 | throw (IO.userError "stored trial refused")
  let reads := q.world.log.filterMap fun
    | .read _ _ x => some x
    | _ => none
  let some p := run liar data ⟨1,[9]⟩ 254 240 12 | throw (IO.userError "missing attack")
  let keys := p.env.rights.filterMap ticket ++ p.world.state.keys
  IO.println s!"Stopped on second callback, read {reads}, remaining rights {repr q.env.rights}"
  IO.println s!"Forged provider's real keys at first return {keys}"
  ensure (reads == [20,20] && keys == [7,8,7] && q.pc == .atDest (.exit .failure)
    && q.env.rights == [.reused]) "stored views"

open Packet in
def packet : IO Unit := do
  let some a := answer (trial false) 4 | throw (IO.userError "packet refused")
  let some b := answer (trial true) 4 | throw (IO.userError "fallback refused")
  IO.println s!"Reply 4 gives {a} under calibration and {b} under the extra halving"
  ensure (a == 66 && b == 65) "packet"

open Tree Tree.Challenges in
def budgets : IO Unit := do
  for t in [x,y] do
    let some (f,_,drops) := failureInfo t | throw (IO.userError "expected failure")
    IO.println s!"{repr f.cause} at slot {f.slot}, depth {f.depth}, releases {drops}"
  let bad := (machine ⟨0,0⟩).run (erase exchanged) 17 (initial leaf)
  let hints := Paths.stackFirst.set 7 ⟨.live,13,12⟩
  let weak := checker.check exchanged
  let strong := Paths.check exchanged hints
  IO.println s!"Swapped cleanup edges, shape check {weak}, branch check {strong}, step 17 refused {bad.isNone}"
  ensure (weak && !strong && bad.isNone && Paths.check program Paths.stackFirst
    && Paths.check slotFirst Paths.slotFirst && certify clone (List.range 14 ++ [7])) "tree"

open Jobs Jobs.Trial in
def queue : IO Unit := do
  let a := (schedule (fun _ => true) true 12).map view
  let b := (schedule (fun _ => true) false 12).map view
  ensure (a == some cancelled && b == some (success true [.read 2 7 true])) "job"
  IO.println s!"Worker 1 wins {repr (a.map (·.2.2))}"
  IO.println s!"Worker 2 wins {repr (b.map (·.2.2))}"

def main : IO Unit := do
  joins
  stored
  packet
  budgets
  queue
