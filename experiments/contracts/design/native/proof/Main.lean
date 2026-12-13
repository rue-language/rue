import Release
import Layout

open Kernel

def readBytes (name : String) (limit : Nat) : IO (List Nat) := do
  let raw ← IO.FS.readBinFile name
  if raw.size > limit then throw (IO.userError s!"{name}: outside checker size limit")
  return raw.data.toList.map UInt8.toNat

def check (src bin : String) (image : Option String) (midi := false) : IO UInt32 := do
  let text ← readBytes src 1048576
  let code ← readBytes bin 1048576
  let some t := parse text | throw (IO.userError "expected the canonical four-argument decision grammar")
  if text != source t then throw (IO.userError "source differs from canonical syntax")
  if !safe [] t then throw (IO.userError "subtraction could underflow")
  if !fits t then throw (IO.userError "short conditional displacement too large")
  if (validate text code).isNone then throw (IO.userError "function bytes differ from checked source")
  if let some exe := image then
    let bytes ← readBytes exe 4194304
    if !Layout.check bytes code then
      throw (IO.userError "unexpected ELF64 headers, entry or file size")
    IO.println "Matched the expected ELF64 headers and file size."
    if (checkImage text code bytes).isNone then
      throw (IO.userError "function at file offset 4096 differs from verified bytes")
    if midi then
      if text != Examples.rankText || code != Examples.rankBytes || !Call.matchesMidi bytes then
        throw (IO.userError "MIDI policy or calling sequence differs from reviewed layout")
      if !Score.matchesScore bytes then
        throw (IO.userError "MIDI score loop or preparation differs from reviewed layout")
      if !Buffer.checks bytes then
        throw (IO.userError "MIDI lookup, removal or ownership call differs from reviewed layout")
      if !Buffer.Release.checks bytes then
        throw (IO.userError "MIDI destruction, callback, unmap or release prefix differs from reviewed layout")
      IO.println "Matched energy at 12604, preparation at 13167, caller at 13270 and ranking at 4096."
      IO.println "Matched lookup at 15659, take at 15731 and removal call at 14328."
      IO.println "Matched track cleanup at 4201, buffer destruction at 15782 and unmap at 15437. Other code is unchecked."
    else
      IO.println "Matched the embedded function at offset 4096. All other code is unchecked."
  IO.println s!"Validator accepted choose ({code.length} x86-64 bytes, all four-word inputs)."
  return 0

def main (args : List String) : IO UInt32 := do
  try
    match args with
    | ["--midi", src, bin, exe] => check src bin (some exe) true
    | [src, bin] => check src bin none
    | [src, bin, exe] => check src bin (some exe)
    | _ =>
      IO.eprintln "usage: rue-validate [--midi] SOURCE.ruex FUNCTION.bin [EXECUTABLE]"
      return 2
  catch err =>
    IO.eprintln s!"rue-validate: {err}"
    return 1
