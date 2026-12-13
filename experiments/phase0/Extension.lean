import PhaseZero.ExtensionTrials

/-! Reproducible observations and bounded cross-checks. The proofs do not
depend on this executable or any timing. -/
open PhaseZero

namespace ProbeExtension
open Views Views.Example

def views : IO Unit := do
  IO.println s!"Leased byte after close and disjoint write = {repr (observe hold b)}"
  IO.println s!"Read after reuse = {repr (observe (hold ++ free) b)}"
  let mut total := 0
  for size in [:9] do
    for start in [:size+1] do
      for width in [:size-start+1] do
        let l : Lease := ⟨1,⟨p,start,width⟩⟩
        let other : Lease := ⟨2,l.span⟩
        -- Issue in cursor order and remove the first range and one sharer.
        let setup : List Op := [.take start, .take width, .dup l, .close,
          .drop ⟨0,⟨p,0,start⟩⟩, .drop l]
        let some c := check (initial p size) setup | throw (IO.userError "bad setup")
        for j in [:size+1] do
          let may := j < size && !((List.range' start width).contains j)
          let write := Op.write j 255
          unless (step c write).isSome == may do throw (IO.userError "write disagreement")
          let bytes := (List.range size).map Nat.toUInt8
          if may then
            for i in [:width] do
              unless read c (bare bytes write) other i == some (start+i).toUInt8 do
                throw (IO.userError "changed view")
          total := total + 1
  IO.println s!"{total} interval/write cases matched explicit index sets"

def callbacks : IO Unit := do
  let mut total := 0
  for x in [:256] do
    for remaining in [:4] do
      for bdy in [Published.Example.narrow, Published.Example.wide, Published.Example.logging] do
        let xs := [(1,x.toUInt8), (2,255), (3,128)]
        let o := Abstract.walk (Published.worker bdy) remaining xs
        let obs := Abstract.monitor (Published.reference bdy) true remaining xs
        unless decide (obs = some o) && o.pending == xs.drop remaining &&
            o.done.map Prod.fst == [1,2,3].take remaining &&
            o.events == (if bdy.logsOnStop && remaining < 3 then [remaining+1] else []) do
          throw (IO.userError "callback disagreement")
        total := total + 1
  IO.println s!"{total} callback cases matched returned owners, ordered logs and stop position"
  let old := Abstract.walk (Published.worker Published.Example.narrow) 2 Published.Example.four
  let new := Abstract.walk (Published.worker Published.Example.wide) 2 Published.Example.four
  IO.println s!"Same public bound, after +128: {old.done.map (·.2 + 128)} vs {new.done.map (·.2 + 128)}"

open Recursive

/-- Enumerate each ordered binary shape with n nonempty nodes once. -/
def shapes : Nat → List Input
  | 0 => [.empty]
  | n+1 => (List.range (n+1)).attach.flatMap fun i =>
    (shapes i.val).flatMap fun l => (shapes (n-i.val)).map (fun r => .node 0 l r)
termination_by n => n
decreasing_by
  all_goals have h := List.mem_range.mp i.property; omega

def trees : IO Unit := do
  let mut total := 0
  let mut kinds := 0
  for n in [:7] do
    let ts := shapes n
    unless ts.length == ts.eraseDups.length do throw (IO.userError "duplicate tree")
    kinds := kinds + ts.length
    for t in ts do
      for slots in [:7] do
        for frames in [:7] do
          let budget : Budget := ⟨slots,frames⟩
          let expect := n ≤ slots && (need t).frames ≤ frames
          let ok := match build budget t, firstFailure budget t with
            | some (.ready tr last made), none =>
              expect && last == n && made == List.range n &&
                destroy frames tr == some made.reverse
            | some (.stopped e made released), some reason =>
              !expect && decide (e = reason) && made == List.range e.slot &&
                released == made.reverse
            | _, _ => false
          unless ok do throw (IO.userError "tree disagreement")
          total := total + 1
  unless kinds == 197 do throw (IO.userError "incomplete shapes")
  IO.println s!"{total} tree/budget cases matched across {kinds} ordered shapes"
  for t in [ExtensionTrials.Trees.x,ExtensionTrials.Trees.y] do
    IO.println s!"  {repr (build ⟨5,3⟩ t)}"

open Transfer

def schedules : IO Unit := do
  let h := Challenge.host
  IO.println s!"A first {repr (Series.view (Challenge.race 1 2)).2}"
  IO.println s!"B first {repr (Series.view (Challenge.race 2 1)).2}"
  let mut scripts : List (List Answer) := [[]]
  let mut total := 0
  for _ in [:6] do
    for answers in scripts do
      for queued in [false,true] do
        let p : Series.Route := ⟨0,3,2,queued⟩
        let sched := Series.plan p ⟨7,0⟩ answers
        let obs := (Series.strict h (Transfer.start 0 [7]) sched).map Series.view
        unless decide (obs = some ([], Series.direct h 2 7 false answers)) do
          throw (IO.userError "isolated route disagreement")
        total := total + 1
    scripts := scripts.flatMap fun rest =>
      [.cancel, .supply true, .supply false, Answer.poll].map (· :: rest)
  IO.println s!"{total} isolated route/script pairs matched direct execution"

end ProbeExtension

def main : IO Unit := do
  ProbeExtension.views
  ProbeExtension.callbacks
  ProbeExtension.trees
  ProbeExtension.schedules
