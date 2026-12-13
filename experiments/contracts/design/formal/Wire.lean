import Machine
import Lean.Data.Json

/-! JSON transport for the typed instruction interpreter. Consume one
request per line. Execution is separate from the lifetime checker, so a
missing cleanup or a trap is visible in the returned trace. -/
namespace RueWire

open Lean (Json toJson)
open RueMachine

abbrev Decode := Except String

/-- Static shape shared by the transport and ownership projection. Constructor
instructions carry the declaration's ownership bit, never one supplied by a plan. -/
structure Schema where
  scalars : List String := ["u64", "bool"]
  fields : List (String × List (String × String)) := []
  owners : List String := []
  sums : List (String × List (String × Option String)) := []

def buffer (t : String) : Bool := t.startsWith "Buffer<" && t.endsWith ">"
def slice (t : String) : Bool := t.startsWith "[" && t.endsWith "]"

def inner (t : String) : String :=
  ((t.drop (if buffer t then 7 else 1)).dropEnd 1).toString

def Schema.owner (g : Schema) (t : String) : Bool := buffer t || g.owners.contains t

/-- Peel just the buffer constructors. Only the outermost type of a
borrow can be a slice, and every named element must already be declared.
The size of the input spelling bounds the number of constructors. -/
def Schema.valueType (g : Schema) : Nat → String → Bool
  | 0, _ => false
  | fuel+1, t =>
    if buffer t then g.valueType fuel (inner t)
    else g.scalars.contains t || (g.fields.lookup t).isSome || (g.sums.lookup t).isSome

def Schema.known (g : Schema) (t : String) : Bool :=
  g.valueType (t.length + 1) (if slice t then inner t else t)

def typeName (n : String) : Bool :=
  !n.isEmpty && n != "Buffer" && n.toList.all fun c => c.isAlphanum || c == '_'

def optionalName : Json → Decode (Option String)
  | .null => return none
  | .str x => if x.isEmpty then throw "empty name" else return some x
  | _ => throw "expected a name or null"

def declarations (program : Json) : Decode Schema := do
  let mut g : Schema := {}
  for alias in ← (← program.getObjVal? "ranges").getArr? do
    let #[.str n, _, _] ← alias.getArr? | throw "bad range"
    if !typeName n || g.known n then throw s!"invalid or duplicate type {n}"
    g := {g with scalars := n :: g.scalars}
  for j in ← (← program.getObjVal? "types").getArr? do
    let name ← (← j.getObjVal? "name").getStr?
    if !typeName name || g.known name then throw s!"invalid or duplicate type {name}"
    if let .ok variants := j.getObjVal? "variants" then
      if (j.getObjVal? "fields").isOk then throw s!"mixed declaration {name}"
      let vs ← (← variants.getArr?).toList.mapM fun pair => do
        let #[.str label, payload] ← pair.getArr? | throw "bad variant"
        if label.isEmpty then throw "empty variant name"
        let t ← optionalName payload
        if let some ty := t then
          if !g.known ty || slice ty then throw s!"invalid payload type {ty}"
        pure (label, t)
      if vs.isEmpty || !(decide (vs.map Prod.fst).Nodup) then
        throw s!"empty enum or duplicate variant in {name}"
      let owns := vs.any fun kv => kv.2.any g.owner
      g := {g with sums := (name, vs) :: g.sums,
                   owners := if owns then name :: g.owners else g.owners}
      continue
    let fs ← (← (← j.getObjVal? "fields").getArr?).toList.mapM fun pair => do
      let #[.str field, .str t] ← pair.getArr? | throw "bad field"
      if !g.known t || slice t then throw s!"invalid field type {t}"
      pure (field, t)
    if !(decide (fs.map Prod.fst).Nodup) then throw s!"duplicate field in {name}"
    let owns := fs.any (fun kv => g.owner kv.2)
    g := {g with fields := (name, fs) :: g.fields,
                 owners := if owns then name :: g.owners else g.owners}
  return g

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
    let some fields := schema.fields.lookup name | throw s!"unknown record {name}"
    if args.size != fields.length then throw s!"wrong field count for {name}"
    return .pack d ((fields.map Prod.fst).zip (← args.toList.mapM Json.getStr?))
  | #[.str "variant", .str d, index, src] =>
    let name ← (← locals.getObjVal? d).getStr?
    let some vs := schema.sums.lookup name | throw s!"unknown enum {name}"
    let tag ← word index
    let some (_, ty) := vs[tag]? | throw "invalid constructor tag"
    let payload ← optionalName src
    if ty.isSome != payload.isSome then throw "wrong constructor arity"
    return .variant d tag (schema.owner name) payload
  | #[.str "case", .str x, .arr arms] =>
    let cases ← arms.toList.mapM fun arm => do
      let #[tag, binder, body] ← arm.getArr? | throw "invalid arm"
      pure (← word tag, ← optionalName binder, ← child body)
    return .dispatch x cases
  | #[.str "get", .str d, .str x, .str f] => return .project d x f
  | #[.str "len", .str d, .str x] => return .len d x
  | #[.str "at", .str d, .str x, .str i] => return .read d x i
  | #[.str "remove", .str d, .str x, .str i] => return .remove d x i
  | #[.str "bin", .str d, .str k, .str x, .str y] => return .bin d (← op k) x y
  | #[.str "call", .str d, .str name, .arr args] =>
    return .call d name (← args.toList.mapM Json.getStr?)
  | #[.str "call", .str d, .str name, .arr args, .str cap] =>
    return .call d name (← args.toList.mapM Json.getStr?) (some cap)
  | #[.str "set", .str x, .str y] => return .assign x y
  | #[.str "push", .str x, .str y] => return .push x y
  | #[.str "put", .str x, .str i, .str y] => return .put x i y
  | #[.str "out", .str x, .str cap] => return .out x cap
  | #[.str "out", .str x] => return .out x ""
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
  let types ← declarations plan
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
