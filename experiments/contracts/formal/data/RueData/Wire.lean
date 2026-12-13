import RueData.Eval
import RueData.Typing
import Lean.Data.Json

/-! JSON transport for the executable model. The parser and any mapping from
a source language or compiler AST to this input sit outside the theorems. -/
open Lean (Json toJson)
open RueData
open RueFlow (Scalar Bounds Op checked domain)

namespace Request

abbrev Decode := Except String

def word (j : Json) : Decode Nat := do
  let n ← j.getNat?
  if n > RueFlow.Ty.u64.cap then throw "word outside u64"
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

def scalarTy : String → Decode RueFlow.Ty
  | "bool" => .ok .bool
  | "u8" => .ok .u8
  | "u16" => .ok .u16
  | "u32" => .ok .u32
  | "u64" => .ok .u64
  | other => .error s!"unknown scalar type {other}"

def ty (s : String) : Ty :=
  match scalarTy s with
  | .ok k => .scalar k
  | .error _ => .named s

def kind (s : String) : Kind :=
  match s.toList with
  | '&' :: rest => .loan (ty (String.ofList rest))
  | '[' :: rest =>
    match rest.reverse with
    | ']' :: inner => .slice (ty (String.ofList inner.reverse))
    | _ => .value (ty s)
  | _ => .value (ty s)

def member (j : Json) : Decode Member := do
  let #[.str name, raw, lo, hi] ← j.getArr? | throw "invalid member"
  let t ← match raw with
    | .null => pure none
    | .str x => pure (some (ty x))
    | _ => throw "invalid member type"
  return ⟨name, t, ← bounds (.arr #[lo,hi])⟩

def declaration (j : Json) : Decode Decl := do
  let #[.str k, .str name, .arr members] ← j.getArr? | throw "invalid type"
  if k != "enum" && k != "struct" then throw "expected enum or struct"
  return ⟨name, k == "enum", ← members.toList.mapM member⟩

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
    return .mutable name (← scalarTy t) (← bounds (.arr #[lo, hi])) (← child init)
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
    | #[.str "cast", .str t, e] => return .cast (← scalarTy t) (← child e)
    | #[.str "!", e] => return .neg (← child e)
    | #[.str "&&", a, b] => return .and (← child a) (← child b)
    | #[.str "||", a, b] => return .or (← child a) (← child b)
    | #[.str "if", c, y, n] => return .choose (← child c) (← child y) (← child n)
    | #[.str "block", .arr ss, result] =>
      return .block (← ss.toList.mapM (stmt child)) (← child result)
    | #[.str "call", .str name, .arr args, .bool bang, .bool console] =>
      return .call name (← args.toList.mapM child) bang console
    | #[.str "borrow", .str name] => return .borrow name
    | #[.str "loan", place] => return .loan (← child place)
    | #[.str "array", .str t, .arr xs] => return .array (ty t) (← xs.toList.mapM child)
    | #[.str "literal", xs] => return .literal (← byteList xs)
    | #[.str "buffer", .str t] => return .buffer (ty t)
    | #[.str "len", .str name] => return .len name
    | #[.str "index", .str name, i] => return .index name (← child i)
    | #[.str "count", .str name, .str binder, e] => return .count name binder (← child e)
    | #[.str "record", .str name, .arr fields] => return .record name (← fields.toList.mapM child)
    | #[.str "field", base, .str name] => return .field (← child base) name
    | #[.str "variant", .str name, .str tag, .null] => return .variant name tag none
    | #[.str "variant", .str name, .str tag, e] => return .variant name tag (some (← child e))
    | #[.str "match", subject, .str name, .arr arms] =>
      let branches ← arms.toList.mapM fun arm => do
        let #[.str tag, binder, body] ← arm.getArr? | throw "invalid match arm"
        let id ← match binder with
          | .null => pure none
          | .str x => pure (some x)
          | _ => throw "invalid payload binder"
        return Arm.mk tag id (← child body)
      return .cases (← child subject) name branches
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
    let k := kind t
    let b ← match limits with
      | none => pure (match k with | .value t | .loan t => t.range | _ => domain .u64)
      | some rs => bounds (rs[i]?.getD .null)
    pure (Param.mk id k b)
  let result := ty (← (← j.getObjVal? "result").getStr?)
  let post ← match j.getObjValD "ensures" with
    | .null => pure result.range
    | b => bounds b
  return ⟨name, params.toList, result, post, ← flag j "bang", ← flag j "console",
          ← expr 512 (← j.getObjVal? "body")⟩

def inputValue (schema : Schema) : Nat → Ty → Json → Decode Value
  | 0, _, _ => throw "input nesting exceeds type depth"
  | _+1, .scalar t, j => do
    let .ok x := checked t (← word j) | throw "argument outside declared scalar type"
    return .atom x
  | n+1, .named name, j => do
    let some d := getDecl schema name | throw "unknown argument type"
    match ← j.getArr? with
    | #[.str "record", .str actual, .arr xs] =>
      if actual != name || d.isEnum || xs.size != d.members.length then throw "invalid record argument"
      let fields ← (d.members.zip xs.toList).mapM fun (m,item) => do
        let some t := m.ty | throw "missing field type"
        inputValue schema n t item
      let .ok v := makeRecord schema name fields | throw "record outside declared bounds"
      return v
    | #[.str "variant", .str actual, .str tag, value] =>
      if actual != name || !d.isEnum then throw "invalid variant argument"
      let m ← memberOf d tag
      let payload ← match m.ty, value with
        | none, .null => pure none
        | some t, raw => do pure (some (← inputValue schema n t raw))
        | _, _ => throw "unexpected payload"
      let .ok v := makeVariant schema name tag payload | throw "payload outside declared bounds"
      return v
    | _ => throw "expected a record or variant argument"

def argument (schema : Schema) (p : Param) (j : Json) : Decode Datum := do
  match p.kind with
  | .value t | .loan t => return .value (← inputValue schema 33 t j)
  | .slice t =>
    let xs ← j.getArr?
    if xs.size > 1000000 then throw "input slice too large"
    return .seq t false (← xs.mapM (inputValue schema 33 t))
  | .buffer _ => throw "inout parameters unsupported"

def resultValue : Nat → Value → Decode Json
  | 0, _ => throw "invalid result depth"
  | _+1, .atom v => return toJson v.n
  | n+1, .record name fields => do
    return .arr #[.str "record", .str name, toJson (← fields.mapM (resultValue n))]
  | n+1, .variant name tag payload => do
    let v ← payload.mapM (resultValue n)
    return .arr #[.str "variant", .str name, .str tag, v.getD .null]

def program (j : Lean.Json) : Except String Program := do
  let defs ← (← j.getObjVal? "functions").getArr?
  if defs.size > 1024 then throw "too many functions"
  let extra := j.getObjVal? "types"
  let raw ← (extra.toOption.getD (.arr #[])).getArr?
  if raw.size > 1024 then throw "too many types"
  let schema ← raw.toList.mapM Request.declaration
  return ⟨schema, ← defs.toList.mapM Request.function⟩

end Request
