import Rules
import Lean.Data.Json

/-! Newline-delimited requests for the executable refinement and call judgments. -/

open Lean (Json toJson)
open RuePolicy

namespace PolicyWire

abbrev Decode := Except String

def name (j : Json) : Decode String := do
  let s ← j.getStr?
  if s.isEmpty then throw "empty name"
  return s

def names (j : Json) : Decode (List String) := do
  (← j.getArr?).toList.mapM name

def op (j : Json) : Decode Op := do
  match ← j.getStr? with
  | "<" => return .lt
  | "<=" => return .le
  | ">" => return .gt
  | ">=" => return .ge
  | "==" => return .eq
  | "!=" => return .ne
  | other => throw s!"unknown comparison {other}"

def interval (a b : Json) : Decode Interval := do
  return ⟨← a.getNat?, ← b.getNat?⟩

def obligation (j : Json) : Decode Obligation := do
  match ← j.getArr? with
  | #[.str "range", a, b, c, d] =>
    return .range (← interval a b) (← interval c d)
  | #[.str "relation", p, a, b, c, d, .arr facts] =>
    return .invariant (← op p) (← interval a b) (← interval c d) (← facts.toList.mapM op)
  | _ => throw "malformed obligation"

def call (j : Json) : Decode Call := do
  let #[callee, caps] ← j.getArr? | throw "malformed call"
  return ⟨← name callee, ← names caps⟩

def declaration (j : Json) : Decode Decl := do
  return {
    name := ← name (← j.getObjVal? "name")
    modName := ← name (← j.getObjVal? "module")
    exported := ← (← j.getObjVal? "public").getBool?
    grants := ← names (← j.getObjVal? "using")
    calls := ← (← (← j.getObjVal? "calls").getArr?).toList.mapM call
    outputs := ← names (← j.getObjVal? "outputs") }

def request (j : Json) : Decode Unit := do
  let os ← (← (← j.getObjVal? "obligations").getArr?).toList.mapM obligation
  let g ← (← (← j.getObjVal? "functions").getArr?).toList.mapM declaration
  if accepts os g then return ()
  for (o, i) in os.zipIdx do
    if !o.check then throw s!"unproved obligation {i}"
  if !(decide (g.map Decl.name).Nodup) then throw "duplicate function"
  for f in g do
    if !acceptsDecl g f then throw s!"invalid delegation or output in {f.name}"
  throw "invalid policy"

def reply (s : String) : Json :=
  match Json.parse s >>= request with
  | .ok () => Json.mkObj [("ok", toJson true)]
  | .error e => Json.mkObj [("ok", toJson false), ("error", toJson e)]

end PolicyWire

def main : IO Unit := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    output.putStrLn (PolicyWire.reply line).compress
    output.flush
