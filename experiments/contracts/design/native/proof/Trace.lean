import CheckRelease

/-! A comparison with live addresses in the Rust hardware probe. The
probe captures one call to take. Its trace format is intentionally fixed
so no captured count can cause an unbounded memory traversal. -/
open Kernel Kernel.Buffer Kernel.Shift Kernel.X86
namespace Trace

def frameSize := 2704

-- Each frame contains two address words, a six-word descriptor, sixteen
-- records, the output record, then nine (address,descriptor,8 records)
-- triples in child creation order. No addresses are dereferenced by Lean.
abbrev Snapshot := Array UInt8

def byte (data : Snapshot) (k : Nat) : Option (Fin 256) := data[k]?.map UInt8.toFin
def word (data : Snapshot) (offset : Nat) := load (byte data) offset

structure Region where
  address : Nat
  offset : Nat
  size : Nat

def memory (data : Snapshot) (regions : List Region) : Memory := fun p => do
  let r ← regions.find? fun r => r.address ≤ p ∧ p < r.address + r.size
  byte data (r.offset + (p - r.address))

def same (after : Snapshot) (n : Memory) (r : Region) : Bool :=
  (List.range r.size).all fun j => n (r.address+j) == byte after (r.offset+j)

def expected (i : Nat) : Score.Attack :=
  ⟨Fin.ofNat (2^64) (2^64-1-i), Fin.ofNat 128 (127-i), Fin.ofNat 128 (97*i)⟩

def dropAndCheck (image : Bytes) (m : Memory) (d : Desc) (xs : List Track)
    (out : Nat) (stderr : String) : Option Memory := do
  -- Root and nine children each own two mappings. The empty spare
  -- queue owns one descriptor outside the captured regions.
  let (n,left,es) ← Release.destroy image m d.ptr xs.length 21
  guard (left == 3 && es.length == 9)
  let saved ← Release.leaf n out
  let (done,spare) ← Pages.run image n left saved.requests
  guard (spare == 1 && saved.id == 5)
  for r in es.flatMap Release.Event.requests ++ saved.requests do
    guard ((done r.1).isNone)
  let log := Release.log (es ++ [saved]) ++ [1]
  let lines := String.join (log.map (fun id => s!"drop {id}\n"))
  guard (stderr == lines ++ "created 11\nresult 0\n")
  return n

def check (image : Bytes) (before after : Snapshot) (stderr : Option String := none) :
    Option Unit := do
  guard (before.size == frameSize && after.size == frameSize)
  guard (checks image && Score.matchesScore image && Call.matchesMidi image)
  let p ← word before 0
  let out ← word before 8
  guard (word after 0 == some p && word after 8 == some out)
  let data ← word before 48
  let root : Desc := ⟨p, 9, 16, 24, data⟩
  let mut regions : List Region := [⟨p,16,48⟩, ⟨data,64,384⟩, ⟨out,448,24⟩]
  let mut xs := []
  for i in [:9] do
    let off := 472 + i*248
    let child ← word before off
    let base ← word before (off+40)
    guard (word after off == some child)
    guard (word before (off+48) == some (2+i))
    regions := ⟨child,off+8,48⟩ :: ⟨base,off+56,192⟩ :: regions
    let t : Track := ⟨i+1,1,⟨child,1,8,24,base⟩,[expected i]⟩
    xs := xs ++ [t]
  let m := memory before regions
  -- Decidable instances of the exact predicates in the transfer theorem.
  guard (ready m root xs 3 out)
  let ids := fun a => (load m (a+40)).getD (modulus-1)
  guard (word before 56 == some 0)
  guard (Release.prepared m ids root xs out)
  let .done n ← execute image m p 3 out | none
  -- Compare every captured byte, including slack, metadata and stale tail.
  guard (regions.all (same after n))
  guard (decide (Queue n root.shorter (xs.eraseIdx 3)))
  let retired ← match stderr with
    | none => some (discard n root.shorter (xs.eraseIdx 3))
    | some log => dropAndCheck image n root.shorter (xs.eraseIdx 3) out log
  let velocity := (expected 3).velocity.val
  for score in [velocity-1,velocity,velocity+1] do
    let f : Call.Frame := fun k => Fin.ofNat (2^64) (if k == 48 then 1 else score)
    let s : State := ⟨fun _ => 0,0,false,false⟩
    let (_,g) ← rescore image retired out f (fun _ => 0) s
    guard ((g 184).val == (if score < velocity then 1 else 0))

def edits (image : Bytes) : IO Unit := do
  let mut count := 0
  for (base,size) in [(Score.atPC,22),(takePC,51),(pickPC,26)] do
    for i in [base:base+size] do
      for bit in [:8] do
        let changed := image.set i (image[i]! ^^^ (1 <<< bit))
        if checks changed then throw (IO.userError s!"accepted changed byte {i}, bit {bit}")
        count := count+1
  IO.println s!"PASS rejected all {count} one-bit changes in lookup, take and its caller"

def dropEdits (image : Bytes) : IO Unit := do
  let mut count := 0
  for (base,size) in [(Release.trackPC,18),(Release.pc,122),(Pages.pc,32),(0x3fdc,5)] do
    for i in [base:base+size] do
      for bit in [:8] do
        let changed := image.set i (image[i]! ^^^ (1 <<< bit))
        if Release.checks changed then throw (IO.userError s!"accepted changed byte {i}, bit {bit}")
        count := count+1
  IO.println s!"PASS rejected all {count} one-bit changes in the callback, drop, unmap and log prefix"

end Trace

def main (args : List String) : IO UInt32 := do
  let (exe,trace,log) ← match args with
    | [exe,trace] => pure (exe,trace,none)
    | ["--release",exe,trace,file] => do pure (exe,trace,some (← IO.FS.readFile file))
    | _ => return 2
  let image := (← IO.FS.readBinFile exe).data.toList.map UInt8.toNat
  let data := (← IO.FS.readBinFile trace).data
  let before := data.extract 0 Trace.frameSize
  let after := data.extract Trace.frameSize data.size
  if (Trace.check image before after log).isNone then
    IO.eprintln "invalid runtime image, ownership precondition or native memory transition"
    return 1
  if log.isSome then
    IO.println "PASS native drop trace matches Lean after removal, source destruction and survivor release"
    Trace.dropEdits image
    return 0
  IO.println "PASS native snapshot matches the Lean memory transition, including all 2704 output bytes"
  IO.println "PASS rescored the transferred record after invalidating the original queue and siblings"
  -- An old owner pointer, a damaged length, a stale slot, a lost output
  -- byte or a changed nested note must each invalidate the comparison.
  for offset in [0,16,64+3*24+16,64+8*24+16,448,472+3*248+56+16] do
    if (Trace.check image before (after.set! offset (after[offset]! ^^^ 1))).isSome then
      throw (IO.userError s!"accepted edited memory at {offset}")
  let p ← match Trace.word before 0 with
    | some v => pure v
    | none => return 1
  -- Reject a destination overlapping the source's descriptor even if the
  -- trace metadata gives the same destination in both frames.
  let aliased := fun a => ((List.range 8).foldl (fun (row : Trace.Snapshot) i =>
    row.set! (8+i) (p / 256^i).toUInt8) a)
  if (Trace.check image (aliased before) (aliased after)).isSome then
    throw (IO.userError "accepted aliased output")
  IO.println "PASS rejected six edited snapshots and a forged output address"
  Trace.edits image
  return 0
