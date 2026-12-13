import PhaseZero

/-! Finite executable checks for the human review guide. Outside the proofs. -/
open PhaseZero

namespace Study
open Split Compose PacketTrial

def shuffles : List Act → List Act → List Script
  | [], rs => [rs.map (.right, ·)]
  | ls, [] => [ls.map (.left, ·)]
  | a::ls, b::rs =>
    ((shuffles ls (b::rs)).map ((.left, a) :: ·)) ++
    ((shuffles (a::ls) rs).map ((.right, b) :: ·))
termination_by l r => l.length + r.length

def verifySplit : IO Unit := do
  for task in [false,true] do
    let xs := SplitTrials.submitted task
    let schedules := shuffles (left xs) (right xs)
    let goal : Bytes := if task then [0,5,7] else [0,10,7]
    unless schedules.length == (if task then 36 else 28) &&
        schedules.eraseDups.length == schedules.length do
      throw (IO.userError "incomplete shuffle set")
    for ys in schedules do
      unless acceptsAt 2 3 ys && schedule 2 ys SplitTrials.late SplitTrials.silent [2,8,0]
          == some goal do throw (IO.userError s!"unexpected split result {repr ys}")
    IO.println s!"{schedules.length} interleavings passed, output {goal}"
  IO.println s!"Shared FIFO, left first {repr (Batch.Fifo.shared Batch.Fifo.lr)}, right first {repr
    (Batch.Fifo.shared Batch.Fifo.rl)}"

def verifyPacket : IO Unit := do
  let mut count := 0
  let mixed := fun (sample : Nat) (_round : Nat) (i : Nat) =>
    if (sample + i) % 2 = 0 then some (sample + i).toUInt8 else none
  for port in [(fun _ => SplitTrials.late), (fun _ => SplitTrials.silent), mixed] do
    for stop in [false,true] do
      for reply in none :: ((List.range 256).map (fun n => some n.toUInt8)) do
        for initial in [0,1,127,255] do
          let i : Inputs := ⟨port, (fun _ => SplitTrials.silent),
            fun _ => ⟨fun _ => stop, fun _ => reply⟩⟩
          let v : Four := ⟨initial,2,3,255,0⟩
          for n in [0,1,3] do
            let expected := pack (spec false i n v)
            let direct := (requested n).eval (watch i) (some ∘ guardZero) (pack v)
            let erased := (requested n).run (bare i) guardZero (pack v)
            let old := (Review.tree n).run (bare i) guardZero (pack v)
            unless direct == some expected && erased == expected && old == expected do
              throw (IO.userError s!"packet mismatch {repr expected} {repr direct}")
            count := count + 1
  unless count == 18504 do throw (IO.userError "incomplete packet sweep")
  IO.println s!"{count} packet cases matched the policy in all three executions"
  let start : Packet := ⟨[0,0,0,0],0⟩
  IO.println s!"Reply 4, requested {((requested 1).run (bare fourReply) guardZero start).bytes}, fallback {((fallback 1).run (bare fourReply) guardZero start).bytes}"
  IO.println s!"Stale summary, accepted={repr (check true 4 Regression.stale)}, monitored={repr
    (Regression.stale.eval (watch fourReply) (some ∘ guardZero) start)}"

def verifyArithmetic : IO Unit := do
  for x in [:256] do
    for n in [0,1,2,7,127,255,256,257] do
      let actual := Numbers.execute (Numbers.tryCount n) x.toUInt8
      let expected : Numbers.Result UInt8 :=
        if x+n < 256 then .ok (x+n).toUInt8 else .overflow
      unless decide (actual = expected) do throw (IO.userError "counter mismatch")
  IO.println "2048 checked counter cases matched mathematical addition"

def verifyCleanup : IO Unit := do
  for ops in [Init.counted, Init.Challenges.short, Init.Challenges.long,
      Init.Challenges.forward] do
    let built := Handoff.trial ops Handoff.interrupted
    IO.println s!"  {repr built}"
  IO.println s!"Full handoff and one pull  {repr (Handoff.trial Init.counted Handoff.complete)}"

end Study

def main : IO Unit := do
  Study.verifySplit
  IO.println s!"Masked query, handler available={Calls.acceptsClosed Poll.masked}, admitted without port={Poll.admit false Poll.masked}"
  Study.verifyPacket
  Study.verifyArithmetic
  Study.verifyCleanup
