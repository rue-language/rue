import Validate

/-! Exhaustive one-bit changes in the emitted function for each fixture.
The theorem unique_bytes explains the result. This also exercises the
compiled validator, whose implementation is outside the kernel. -/
open Kernel

def main (args : List String) : IO UInt32 := do
  let [file, bin] := args | return 2
  let src := (← IO.FS.readBinFile file).data.toList.map UInt8.toNat
  let code := (← IO.FS.readBinFile bin).data.toList.map UInt8.toNat
  if (validate src code).isNone then return 2
  for i in [:code.length] do
    for bit in [:8] do
      let edit := code.set i (code[i]! ^^^ (1 <<< bit))
      if (validate src edit).isSome then
        IO.eprintln s!"accepted modified byte {i}, bit {bit}"
        return 1
  IO.println s!"PASS rejected all {8 * code.length} one-bit changes to {bin}"
  return 0
