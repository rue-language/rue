import Machine
import Lean.Data.Json

/-! JSON transport for the typed instruction interpreter. Consume one
request per line. Execution is separate from the lifetime checker, so a
missing cleanup or a trap is visible in the returned trace. -/
namespace RueWire

open Lean (Json toJson)
open RueMachine

abbrev Decode := Except String
abbrev Schema := List (String × List String)

def word (j : Json) : Decode Nat := do
  let n ← j.getNat?
  if n > maxWord then throw "word out of range"
  return n

def byte (j : Json) : Decode Nat := do
  let n ← word j
  if n > 255 then throw "expected input byte"
  return n

def op : String → Decode Op
  | "+" => .ok .add
  | "-" => .ok .sub
  | "*" => .ok .mul
  | "/" => .ok .div
  | "%" => .ok .rem
  | "<" => .ok .lt
  | "<=" => .ok .le
  | ">" => .ok .gt
  | ">=" => .ok .ge
  | "==" => .ok .eq
  | "!=" => .ok .ne
  | other => .error s!"invalid operator {other}"

def instruction (schema : Schema) (locals : Json) (child : Json → Decode (List Instr))
    (j : Json) : Decode Instr := do
  match ← j.getArr? with
  | #[.str "lit", .str d, n] => return .lit d (← word n)
  | #[.str "new", .str d] => return .new d
  | #[.str "copy", .str d, .str x] => return .copy d x
  | #[.str "move", .str d, .str x] => return .move d x
  | #[.str "pack", .str d, .arr args] =>
    let name ← (← locals.getObjVal? d).getStr?
    let some fields := schema.lookup name | throw s!"unknown record {name}"
    if args.size != fields.length then throw s!"wrong field count for {name}"
    return .pack d (fields.zip (← args.toList.mapM Json.getStr?))
  | #[.str "get", .str d, .str x, .str f] => return .project d x f
  | #[.str "len", .str d, .str x] => return .len d x
  | #[.str "at", .str d, .str x, .str i] => return .read d x i
  | #[.str "remove", .str d, .str x, .str i] => return .remove d x i
  | #[.str "bin", .str d, .str k, .str x, .str y] => return .bin d (← op k) x y
  | #[.str "call", .str d, .str name, .arr args] =>
    return .call d name (← args.toList.mapM Json.getStr?)
  | #[.str "set", .str x, .str y] => return .assign x y
  | #[.str "push", .str x, .str y] => return .push x y
  | #[.str "put", .str x, .str i, .str y] => return .put x i y
  | #[.str "out", .str x] => return .out x
  | #[.str "drop", .str x] => return .drop x
  | #[.str "scope", body] => return .scope (← child body)
  | #[.str "if", .str x, yes, no] => return .branch x (← child yes) (← child no)
  | #[.str "for", .str i, .str lo, .str hi, body] => return .loop i lo hi (← child body)
  | #[.str "ret", .str x] => return .ret x
  | _ => throw s!"invalid instruction {j.compress.take 120}"

def block (schema : Schema) (locals : Json) : Nat → Json → Decode (List Instr)
  | 0, _ => .error "block nesting limit"
  | depth+1, j => do
    let xs ← j.getArr?
    xs.toList.mapM (instruction schema locals (block schema locals depth))

def declaration (j : Json) : Decode (String × List String) := do
  let name ← (← j.getObjVal? "name").getStr?
  let fs ← (← j.getObjVal? "fields").getArr?
  let names ← fs.toList.mapM fun pair => do
    let #[.str field, .str _] ← pair.getArr? | throw "invalid field"
    pure field
  return (name, names)

def parameter (j : Json) : Decode Param := do
  match ← j.getArr? with
  | #[.str "value", .str x, .str _] => return ⟨false, x⟩
  | #[.str "borrow", .str x, .str _] => return ⟨true, x⟩
  | _ => throw "invalid parameter"

def function (types : Schema) (j : Json) : Decode (String × Fn) := do
  let name ← (← j.getObjVal? "name").getStr?
  let params ← (← j.getObjVal? "params").getArr?
  let locals ← j.getObjVal? "locals"
  let body ← block types locals 256 (← j.getObjVal? "body")
  return (name, ⟨← params.toList.mapM parameter, body⟩)

def trace (s : State) (result : Option Nat) : Json :=
  Json.mkObj [("result", toJson result), ("trap", toJson result.isNone),
    ("output", toJson s.output), ("created", toJson s.heap.size), ("drops", toJson s.drops)]

def program (plan : Json) : Decode (Program × String) := do
  let types ← (← (← plan.getObjVal? "types").getArr?).toList.mapM declaration
  let funcs ← (← (← plan.getObjVal? "functions").getArr?).toList.mapM (function types)
  let entry ← (← plan.getObjVal? "entry").getStr?
  return (funcs, entry)

def request (j : Json) : Decode Json := do
  let (funcs, entry) ← program (← j.getObjVal? "program")
  let input ← (← (← j.getObjVal? "input").getArr?).mapM byte
  match run funcs entry input {} with
  | .ok n s => return trace s (some n)
  | .error .trap s => return trace s none
  | .error .budget _ => throw "execution budget exhausted"
  | .error (.invalid e) _ => throw e

end RueWire
