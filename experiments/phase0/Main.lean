import PhaseZero

/-! Executable exploration only. Theorems do not depend on this test driver. -/
open PhaseZero PhaseZero.Flow PhaseZero.Trials

namespace Test

def steps : List Program :=
  [.one .start, .one .stop, .one .wait, .one .park, .one .wake,
   .one (.put 0), .one (.div 0), .one (.div 2)]

def choices := Block.skip :: steps

def tails := choices ++ steps.flatMap (fun a => steps.map (.seq a ·))

def cell : Storage.Ptr := ⟨1, 4⟩
def other : Storage.Ptr := ⟨2, 4⟩

def agrees (b : Program) (flag : Bool) : Bool :=
  let e : Env := ⟨fun _ => flag, fun i => if i % 2 = 0 then some 255 else none⟩
  let v : Result := {byte := 12}
  match monitor cell e b (realize cell (Storage.singleton other 7) entry v) with
  | none => false
  | some m =>
    let out := execute e b v
    m.pending.isNone && !m.asleep && m.round == out.round && m.past == out.past &&
      Storage.read m.heap cell == some out.byte && Storage.read m.heap other == some 7

structure Totals where
  tested : Nat := 0
  valid : Nat := 0
  strict : Nat := 0
  precise : Nat := 0
  unsound : Nat := 0
  spurious : Nat := 0
  deriving Repr, DecidableEq

/-- There is one branch and no loops in this corpus. Exercise both arms. -/
def sweep : IO Totals := do
  let mut r : Totals := {}
  for pre in choices do
    for l in choices do
      for right in choices do
        for post in tails do
          let b := Block.seq pre (.seq (.branch l right) post)
          let ok := agrees b true && agrees b false
          let strict := accepts b
          let precise := acceptsAll b
          let wrong := decide (b.analyze forgetStop awake rule entry = some entry)
          if (strict && !precise) || (precise && !ok) then
            throw (IO.userError s!"unexpected acceptance in {repr b}")
          r := ⟨r.tested + 1, r.valid + ok.toNat, r.strict + strict.toNat,
            r.precise + precise.toNat, r.unsound + wrong.toNat,
            r.spurious + (wrong && !ok).toNat⟩
  return r

def showTrials : IO Unit := do
  let v : Result := {byte := 2}
  IO.println "Polling one byte, initial 2, no stop, absent reply"
  for clear in [false, true] do
    let b := submitted clear 1
    let out := execute absent b v
    let label := if clear then "repair" else "authors"
    IO.println s!"  {label}  accepted={accepts b}  byte={out.byte}  {repr out.past.reverse}"
    unless accepts b && out == expected clear absent 1 v do
      throw (IO.userError "policy failure")
  IO.println "Stop request, then write without waiting"
  IO.println s!"  accepted={accepts Challenges.premature}  unsafe shortcut accepts={decide
    (Challenges.premature.check awake Challenges.impatient entry = some entry)}"
  IO.println s!"  monitored refusal={(monitor cell Challenges.race Challenges.premature
    (realize cell Storage.empty entry v)).isNone}"
  IO.println "Request stop on one branch, then wait after the join"
  IO.println s!"  exact={accepts (shared .skip)}  alternatives={acceptsAll (shared .skip)}"
  IO.println "Suspended frame, two elements, stale ticket attempted between pulls"
  IO.println s!"  {repr Challenges.replayTest}"

/-- Balanced tree with independent branches. Build the tree outside
    each timed interval. There are 2^k syntactic paths for k forks. -/
def workload (unequal : Bool) : Nat → Nat → Program
  | 0, i =>
    let arm : Program := .one (.put i.toUInt8)
    if unequal then
      .seq (.one .start) (.seq (.branch (.one .stop) .skip) (.one .wait))
    else
      .seq (.branch arm (.one (.div 2))) (.seq (.one .start) (.one .wait))
  | depth+1, i => .seq (workload unequal depth (2*i)) (workload unequal depth (2*i+1))

@[noinline] def batch (f : Program → Bool) (b : Program) (count : Nat) : Nat := Id.run do
  let mut n := 0
  for i in [:count] do
    if f (.repeat i b) then n := n + 1
  return n

def benchmark : IO Unit := do
  IO.println "Check only, median of 7 batches, ns/program. No parsing, I/O or execution."
  for depth in [4, 7, 10] do
    let count := 2 ^ (13-depth)
    for unequal in [false, true] do
      let b := workload unequal depth 1
      let tests := if unequal then [("fallback", Parallel.valid)] else
        [("exact", accepts), ("alternatives", acceptsAll), ("hybrid", Parallel.valid)]
      for (label, f) in tests do
        let mut samples := #[]
        -- IO references keep the optimizer from moving a pure batch outside the timer.
        let input ← IO.mkRef b
        let output ← IO.mkRef 0
        for _ in [:7] do
          let start ← IO.monoNanosNow
          output.set (batch f (← input.get) count)
          let elapsed := (← IO.monoNanosNow) - start
          unless (← output.get) == count do throw (IO.userError "unexpected rejection")
          samples := samples.push (elapsed / count)
        IO.println s!"  {label}  nodes={b.nodes + 1}  batch={count}  ns={(samples.qsort (· < ·))[3]!}"

end Test

def main (args : List String) : IO Unit := do
  if args == ["bench"] then Test.benchmark
  else
    Test.showTrials
    let r ← Test.sweep
    IO.println "Single-branch sweep"
    IO.println (repr r)
    unless decide (r = ⟨53217, 287, 281, 287, 285, 1⟩) do
      throw (IO.userError "sweep regression")
