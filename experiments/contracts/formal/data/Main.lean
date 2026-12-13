import RueData

open Lean (Json toJson)
open RueData

namespace Request

def one (program : Program) (reportLayout : Bool) (f : Fn) (row : Json) : Decode Json := do
  let inputs ← row.getArr?
  if f.params.length != inputs.size then throw "wrong input arity"
  let args ← (f.params.zip inputs.toList).mapM fun (param, arg) => argument program.schema param arg
  let output := fun (s : State) => toJson (s.output.map UInt8.toNat)
  match run program f args with
  | .ok (.value v) s =>
    let mut fields := [("value", ← resultValue 33 v), ("output", output s)]
    if reportLayout then
      let some bytes := packed program.schema v | throw "result could not be packed"
      fields := ("packed", toJson (bytes.map UInt8.toNat)) :: fields
    return Json.mkObj fields
  | .ok _ _ => throw "buffer or slice escaped"
  | .error e s => return Json.mkObj [("error", toJson e.describe), ("output", output s)]

def request (j : Json) : Decode Json := do
  if (j.getObjVal? "law").isOk then throw "this model does not accept law pins"
  let program ← Request.program j
  let schema := program.schema
  let reportLayout := (j.getObjVal? "types").isOk
  checkProgram program
  let some shape := layouts schema | throw "invalid layout or type wider than 17 words"
  let entry ← (← j.getObjVal? "entry").getStr?
  let some f := getFn program entry | throw "unknown entry"
  let rows ← (← j.getObjVal? "inputs").getArr?
  if rows.size > 100000 then throw "too many inputs"
  let fields := if reportLayout then [("layouts", toJson shape)] else []
  return Json.mkObj (("results", .arr (← rows.mapM (one program reportLayout f))) :: fields)

end Request

def main : IO UInt32 := do
  let input ← (← IO.getStdin).readToEnd
  match Json.parse input >>= Request.request with
  | .error message =>
    IO.eprintln message
    return 1
  | .ok response =>
    IO.println response.compress
    return 0
