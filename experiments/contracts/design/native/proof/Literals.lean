import Lean.Elab.Term

/-! Expand ASCII syntax and example files to ordinary lists of numeric
bytes for kernel reduction. Neither elaborator discharges proof goals. -/
open Lean Elab Term

elab "ascii% " s:str : term => do
  return toExpr (s.getString.toUTF8.data.toList.map UInt8.toNat)

elab "fileBytes% " s:str : term => do
  let file := (System.FilePath.mk (← getFileName)).parent.getD "." / s.getString
  let data ← IO.FS.readBinFile file
  return toExpr (data.data.toList.map UInt8.toNat)

elab "fileSize% " s:str : term => do
  let file := (System.FilePath.mk (← getFileName)).parent.getD "." / s.getString
  return toExpr (← IO.FS.readBinFile file).size
