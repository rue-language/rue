import PhaseZero.Published
import PhaseZero.Parallel
import PhaseZero.Split
import PhaseZero.PacketTrial

/-!
Bounded native checker experiment. Worker i owns allocation i and reads a
private flag. The schedule visits every prefix before any suffix. No alias
analysis, heap simulation, device execution or scheduling is timed. These tests
do not prove a composition theorem for arbitrarily many workers.
-/
open PhaseZero

namespace Costs

structure Worker where
  before : Program
  after : Program

/-- Same actions as Flow.shared, grouped at the cut before the waits. -/
def workers (n : Nat) (bad : Bool) : List Worker :=
  (List.range n).map fun i =>
    let extra : Program := if bad && i + 1 == n then .one .stop else .skip
    ⟨.seq (.one .start) (.branch (.one .stop) .skip), .seq extra (.one .wait)⟩

@[noinline] def independent (ws : List Worker) : Bool :=
  ws.all fun w => Parallel.valid (.seq w.before w.after)

abbrev Row := List Rights

/-- Enumerate the Cartesian product explicitly. Each factor is already
deduplicated by Flow. Try the skip arm first, with the last worker varying
slowest, so a duplicate stop first fails halfway through the rows. -/
def product (ws : List Worker) : Option (List Row) :=
  ws.foldrM (fun w rows => do
    let ss ← w.before.analyze Flow.merge Flow.active Flow.transfer [entry]
    let choices := ss.reverse
    return rows.flatMap fun row => choices.map (· :: row)) [[]]

structure Report where
  rows : Nat
  visited : Nat
  exits : Nat
  accepted : Bool
  deriving BEq, Repr

/-- Suffixes are straight-line. Check one entire row, then the next.
On success merge all equal exit rows. A failed transfer aborts the check. -/
@[noinline] def joint (ws : List Worker) : Report := Id.run do
  let some rows := product ws | return ⟨0, 0, 0, false⟩
  let mut seen := 0
  let mut outs := []
  for row in rows do
    seen := seen + 1
    let some out := ws.zipWithM (fun w s => w.after.check awake rule s) row
      | return ⟨rows.length, seen, 0, false⟩
    outs := out :: outs
  let exits := outs.eraseDups
  return ⟨rows.length, seen, exits.length, exits == [List.replicate ws.length entry]⟩

def expected (n : Nat) (bad : Bool) : Report :=
  let total := 2 ^ n
  if bad && n > 0 then ⟨total, total / 2 + 1, 0, false⟩
  else ⟨total, total, 1, true⟩

def alternating (rounds : Nat) : Split.Script :=
  let cycle : Split.Script :=
    [(.left, .start), (.right, .start), (.left, .park), (.right, .stop),
     (.left, .wake), (.right, .wait), (.left, .wait), (.right, .set 1 7)]
  (List.replicate rounds cycle).flatten

def scales := [256, 4096, 16384]
def rounds := [8, 128, 1024]

def verify : IO Unit := do
  for n in [:13] do
    for bad in [false, true] do
      let ws := workers n bad
      let report := joint ws
      unless report == expected n bad && independent ws == report.accepted do
        throw (IO.userError s!"workers={n} duplicate={bad} got {repr report}")
      -- Check distinctness independently of the row count and exit test.
      let some rows := product ws | throw (IO.userError "unexpected invalid prefix")
      let flags := rows.map fun row => row.map fun s => s.access == .stopping
      unless (Std.HashSet.ofList flags).size == 2 ^ n do
        throw (IO.userError s!"missing flag combination at workers={n}")
  for n in scales do
    unless independent (workers n false) && !independent (workers n true) do
      throw (IO.userError s!"independent check failed at workers={n}")
  for r in rounds do
    let xs := alternating r
    unless Split.acceptsAt 1 3 xs && !Split.acceptsAt 1 3 (xs ++ [(.right, .set 2 7)]) do
      throw (IO.userError s!"split check failed at rounds={r}")
  IO.println "PASS  0–12 workers, all flag combinations, exit deduplication, late rejection"
  IO.println "PASS  up to 16384 independent workers and 8192 alternating split actions"

/-- Read the prebuilt input through an IO reference *on every iteration*
and consume each result. Include the read, comparison and loop overhead. -/
def median {α β : Type} [BEq β] (f : α → β) (x : α) (want : β) (batch : Nat) :
    IO Nat := do
  let input ← IO.mkRef x
  let mut samples := #[]
  for _ in [:7] do
    let start ← IO.monoNanosNow
    for _ in [:batch] do
      unless f (← input.get) == want do
        throw (IO.userError "unexpected checker result during timing")
    let elapsed := (← IO.monoNanosNow) - start
    samples := samples.push (elapsed / batch)
  return (samples.qsort (· < ·))[3]!

private def column {α : Type} [ToString α] (width : Nat) (x : α) : String :=
  let s := toString x
  String.ofList (List.replicate (width - s.length) ' ') ++ s

def benchmark : IO Unit := do
  IO.println "Native checker, median ns per whole workload over 7 batches"
  IO.println "workers    case  independent_ns  batch     rows  visited  exits    joint_ns  batch"
  for n in [4, 8, 12, 16] ++ scales do
    for bad in [false, true] do
      let ws := workers n bad
      let label := if bad then "reject" else "accept"
      let batch := max 1 (4096 / n)
      let localNs ← median independent ws (!bad) batch
      let localResult := s!"{column 7 n}  {label}  {column 14 localNs}  {column 5 batch}"
      if n ≤ 16 then
        let want := expected n bad
        let count := max 1 (4096 / want.rows)
        let jointNs ← median joint ws want count
        let counts := s!"{column 7 want.rows}  {column 7 want.visited}  {column 5 want.exits}"
        IO.println s!"{localResult}  {counts}  {column 10 jointNs}  {column 5 count}"
      else
        IO.println s!"{localResult}  (independent only)"
  IO.println "actions  Split.acceptsAt_ns  batch"
  for r in rounds do
    let xs := alternating r
    let batch := 16384 / xs.length
    let ns ← median (Split.acceptsAt 1 3) xs true batch
    IO.println s!"{column 7 xs.length}  {column 18 ns}  {column 5 batch}"

open PhaseZero.PacketTrial in
def feedback : IO Unit := do
  IO.println "Prepared packet trees, ns per check, 7 batches"
  for (label, precision, b, expectedCheck) in
      [("direct, no bound", false, requested 1, none),
       ("fallback", false, fallback 1, some 255),
       ("direct with bound", true, requested 1, some 255),
       ("direct with bound, million iterations", true, requested 1000000, some 255),
       ("parity tree", false, Review.tree 1, some 255)] do
    let ns ← median (Compose.check precision 4) b expectedCheck 1024
    IO.println s!"  {label}  {ns}"

namespace Boundary
open Published

def branches : Nat → Block Numbers.Op
  | 0 => .one .half
  | n+1 => let x := branches n; .branch x x

structure Batch where
  body : Body
  api : Promise
  clients : List UInt8

def input (depth : Nat) : Batch :=
  ⟨{Example.wide with code := branches depth}, Example.api,
    (List.range 128).map (fun i => (i+1).toUInt8)⟩

@[noinline] def recheck (b : Body) (d : Promise) (k : UInt8) : Bool :=
  publish b d && link d true false k

def attached (x : Batch) := x.clients.all (recheck x.body x.api)
def links (x : Promise × List UInt8) := x.2.all (link x.1 true false)
def once (x : Batch) := publish x.body x.api && links (x.api, x.clients)

def compare (timed : Bool) : IO Unit := do
  if timed then IO.println "128 clients, body nodes, per-client revalidation total ns, verify once + link ns, link only ns"
  for depth in [0,5,9] do
    let x := input depth
    let rejected := {x with clients := x.clients ++ [129]}
    let lies := {x with body := Example.plain}
    unless attached x && once x && !attached rejected && !once rejected &&
        !attached lies && !once lies && links (lies.api, lies.clients) do
      throw (IO.userError "inconsistent linking check")
    if timed then
      let old ← median attached x true (max 1 (4096 / x.body.code.nodes))
      let cached ← median once x true 256
      let linked ← median links (x.api,x.clients) true 1024
      IO.println s!"  {x.body.code.nodes}  {old}  {cached}  {linked}"
  unless timed do IO.println "PASS  declared vs attached checks, oversized client and lying body"

end Boundary

end Costs

def main (args : List String) : IO Unit := do
  unless args.isEmpty || args == ["--check"] do
    throw (IO.userError "usage: lake exe costs [--check]")
  Costs.verify
  Costs.Boundary.compare args.isEmpty
  if args.isEmpty then
    Costs.benchmark
    Costs.feedback
