import RueFlow
import Lean.Data.Json

/-! JSON transport for the executable model. The parser and any mapping from
a source language or compiler AST to this input sit outside the theorems. -/
open Lean (Json toJson)
open RueFlow

namespace Request

abbrev Decode := Except String

def word (j : Json) : Decode Nat := do
  let n ← j.getNat?
  if n > Ty.u64.cap then throw "word outside u64"
  return n

def byteList (j : Json) : Decode (List UInt8) := do
  let xs ← j.getArr?
  if xs.size > 65536 then throw "too many literal bytes"
  let bytes ← xs.mapM fun x => do
    let n ← word x
    if n > 255 then throw "invalid byte"
    return UInt8.ofNat n
  return bytes.toList

def bounds (j : Json) : Decode Bounds := do
  let #[lo, hi] ← j.getArr? | throw "expected a closed interval"
  let lower ← word lo
  let upper ← word hi
  if upper < lower then throw "empty interval"
  return ⟨lower, upper⟩

def ty : String → Decode Ty
  | "bool" => .ok .bool
  | "u8" => .ok .u8
  | "u16" => .ok .u16
  | "u32" => .ok .u32
  | "u64" => .ok .u64
  | other => .error s!"unknown scalar type {other}"

def kind (s : String) : Decode Kind := do
  if s.startsWith "[" && s.endsWith "]" then
    return .slice (← ty ((s.drop 1).dropEnd 1).toString)
  return .atom (← ty s)

def op : String → Decode Op
  | "+" => .ok .add
  | "-" => .ok .sub
  | "*" => .ok .mul
  | "/" => .ok .div
  | "%" => .ok .rem
  | "==" => .ok .eq
  | "!=" => .ok .ne
  | "<" => .ok .lt
  | "<=" => .ok .le
  | ">" => .ok .gt
  | ">=" => .ok .ge
  | other => .error s!"unknown operator {other}"

def stmt (child : Json → Decode Expr) (j : Json) : Decode Stmt := do
  match ← j.getArr? with
  | #[.str "let", .str name, init] => return .bind name (← child init)
  | #[.str "mut", .str name, .str t, lo, hi, init] =>
    return .mutable name (← ty t) (← bounds (.arr #[lo, hi])) (← child init)
  | #[.str "assign", .str name, e] => return .assign name (← child e)
  | #[.str "for", .str name, a, b, body] =>
    return .loop name (← child a) (← child b) (← child body)
  | #[.str "push", .str name, .arr #[.null, e]] => return .push name (← child e)
  | #[.str "set", .str name, .arr #[i, e]] => return .set name (← child i) (← child e)
  | #[.str "write", .null, .arr #[.str "bytes", xs]] => return .bytes (← byteList xs)
  | #[.str "write", .null, e] => return .write (← child e)
  | #[.str "print", .null, e] => return .print (← child e)
  | _ => throw "invalid statement"

def expr : Nat → Json → Decode Expr
  | 0, _ => throw "expression nesting limit"
  | fuel + 1, j => do
    let child := expr fuel
    match ← j.getArr? with
    | #[.str "number", n] => return .number (← word n)
    | #[.str "bool", .bool b] => return .boolean b
    | #[.str "name", .str name] => return .name name
    | #[.str "cast", .str t, e] => return .cast (← ty t) (← child e)
    | #[.str "!", e] => return .neg (← child e)
    | #[.str "&&", a, b] => return .and (← child a) (← child b)
    | #[.str "||", a, b] => return .or (← child a) (← child b)
    | #[.str "if", c, y, n] => return .choose (← child c) (← child y) (← child n)
    | #[.str "block", .arr ss, result] =>
      return .block (← ss.toList.mapM (stmt child)) (← child result)
    | #[.str "call", .str name, .arr args, .bool bang, .bool console] =>
      return .call name (← args.toList.mapM child) bang console
    | #[.str "borrow", .str name] => return .borrow name
    | #[.str "array", .str t, .arr xs] => return .array (← ty t) (← xs.toList.mapM child)
    | #[.str "literal", xs] => return .literal (← byteList xs)
    | #[.str "buffer", .str t] => return .buffer (← ty t)
    | #[.str "len", .str name] => return .len name
    | #[.str "index", .str name, i] => return .index name (← child i)
    | #[.str "count", .str name, .str binder, e] => return .count name binder (← child e)
    | #[.str o, a, b] => return .binary (← op o) (← child a) (← child b)
    | _ => throw "invalid expression"

def flag (j : Json) (key : String) : Decode Bool :=
  match j.getObjValD key with
  | .null => .ok false
  | b => b.getBool?

def function (j : Json) : Decode Fn := do
  let name ← (← j.getObjVal? "name").getStr?
  let args ← (← j.getObjVal? "params").getArr?
  let limits ← match j.getObjValD "requires" with
    | .null => pure none
    | x => do
      let rs ← x.getArr?
      if rs.size != args.size then throw "wrong number of preconditions"
      pure (some rs)
  let params ← args.mapFinIdxM fun i arg _ => do
    let #[.str id, .str t] ← arg.getArr? | throw "expected a parameter name and type"
    let k ← kind t
    let b ← match limits with
      | none => pure (domain .u64)
      | some rs => bounds (rs[i]?.getD .null)
    pure (Param.mk id k b)
  let result ← ty (← (← j.getObjVal? "result").getStr?)
  let post ← match j.getObjValD "ensures" with
    | .null => pure (domain result)
    | b => bounds b
  return ⟨name, params.toList, result, post, ← flag j "bang", ← flag j "console",
          ← expr 512 (← j.getObjVal? "body")⟩

def scalar (t : Ty) (j : Json) : Decode Scalar := do
  let n ← word j
  match checked t n with
  | .ok x => return x
  | .error _ => throw "argument outside declared scalar type"

def argument (p : Param) (j : Json) : Decode Value := do
  match p.kind with
  | .atom t => return .atom (← scalar t j)
  | .slice t =>
    let xs ← j.getArr?
    if xs.size > 1000000 then throw "input slice too large"
    return .seq t false (← xs.mapM (scalar t))
  | .buffer _ => throw "inout parameters unsupported"

def one (program : Program) (f : Fn) (row : Json) : Decode Json := do
  let inputs ← row.getArr?
  if f.params.length != inputs.size then throw "wrong input arity"
  let args ← (f.params.zip inputs.toList).mapM fun (param, arg) => argument param arg
  let output := fun (s : State) => toJson (s.output.map UInt8.toNat)
  match run program f args with
  | .ok (.atom v) s => return Json.mkObj [("value", toJson v.n), ("output", output s)]
  | .ok _ _ => throw "non-scalar result"
  | .error e s => return Json.mkObj [("error", toJson e.describe), ("output", output s)]

/-- A pin checks only the entry definition. Both pinned examples have
no callees, so unrelated definitions cannot change their results. -/
def checkPin (f : Fn) (rows : Array Json) (law : String) : Decode Unit := do
  match law with
  | "contains_zero" =>
    if !Pins.isContainsZero f then throw "entry differs from the proved contains_zero function"
    for row in rows do
      let #[.arr bytes] ← row.getArr? | throw "expected one byte slice"
      if bytes.size > 19999 then throw "contains_zero proof covers slices up to 19999 bytes"
  | "luma" =>
    if !Pins.isLuma f then throw "entry differs from the proved luma function"
  | _ => throw "unknown law"

def request (j : Json) : Decode Json := do
  let defs ← (← j.getObjVal? "functions").getArr?
  if defs.size > 1024 then throw "too many functions"
  let program ← defs.toList.mapM function
  checkProgram program
  let entry ← (← j.getObjVal? "entry").getStr?
  let some f := getFn program entry | throw "unknown entry"
  let rows ← (← j.getObjVal? "inputs").getArr?
  if rows.size > 100000 then throw "too many inputs"
  let fields ← match j.getObjValD "law" with
    | .null => pure []
    | .str law => do
      checkPin f rows law
      pure [("law", toJson law)]
    | _ => throw "invalid law"
  return Json.mkObj (("results", .arr (← rows.mapM (one program f))) :: fields)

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
