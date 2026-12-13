import RueGold
import Lean.Data.Json

/-! Execute one JSON request. Reading and validation are outside the
proof kernel. The replay tool also reconstructs the term in a Lean file. -/
open Lean RueGold

namespace Wire

abbrev Decode := Except String

def word? (j : Json) : Decode Nat := do
  let n ← j.getNat?
  if n > maxWord then throw "not a u64"
  return n

def interval? (j : Json) : Decode Interval := do
  let #[l, h] ← j.getArr? | throw "expected two interval endpoints"
  let r : Interval := ⟨← word? l, ← word? h⟩
  if !validRange r then throw "empty interval"
  return r

def op? : String → Decode Op
  | "+" => .ok .add
  | "-" => .ok .sub
  | "*" => .ok .mul
  | "/" => .ok .div
  | "%" => .ok .rem
  | _ => .error "unsupported arithmetic"

def cmp? : String → Decode Cmp
  | "<" => .ok .lt
  | "<=" => .ok .le
  | ">" => .ok .gt
  | ">=" => .ok .ge
  | "==" => .ok .eq
  | "!=" => .ok .ne
  | _ => .error "unsupported comparison"

def expr? : Nat → Nat → Json → Decode RueGold.Expr
  | 0, _, _ => .error "expression nesting limit"
  | fuel + 1, arity, j => do
    let child := expr? fuel arity
    match ← j.getArr? with
    | #[.str "lit", n] => return .lit (← word? n)
    | #[.str "var", i] =>
      let k ← i.getNat?
      if k >= arity then throw "unbound variable"
      return .var k
    | #[.str "bin", .str op, a, b] =>
      return .bin (← op? op) (← child a) (← child b)
    | #[.str "let", value, body] =>
      return .letE (← child value) (← expr? fuel (arity + 1) body)
    | #[.str "if", .str c, lhs, rhs, yes, no] =>
      return .branch (← cmp? c) (← child lhs) (← child rhs) (← child yes) (← child no)
    | _ => throw "invalid expression"

def formatResult : Result → Json
  | .ok n => toJson n
  | .error .overflow => .str "overflow"
  | .error .divZero => .str "division by zero"
  | .error .remZero => .str "remainder by zero"
  | .error .invalid => .str "invalid"

def input? (ranges : Array Interval) (row : Json) : Decode (List Nat) := do
  let xs ← row.getArr?
  if ranges.size != xs.size then throw "wrong arity"
  let mut args := #[]
  for r in ranges, j in xs do
    let x ← word? j
    if x < r.lo || x > r.hi then throw "precondition violation"
    args := args.push x
  return args.toList

def requestedLaw (j : Json) : Decode (Option Law) := do
  match j.getObjVal? "law" with
  | .error _ => return none
  | .ok (.str "advance") => return some Law.advance
  | .ok (.str "clockSpec") => return some Law.clockSpec
  | .ok (.str "distance") => return some Law.distance
  | .ok (.str "saturate") => return some Law.saturate
  | _ => throw "unknown law"

def requestedPlan (j : Json) (program : Program) : Decode (Option Machine.Code) := do
  let .ok data := j.getObjVal? "plan" | return none
  let xs ← data.getArr?
  if xs.size > 4096 then throw "word plan too large"
  let bytes ← xs.mapM fun x => do
    let n ← x.getNat?
    if n > 255 then throw "invalid byte"
    return UInt8.ofNat n
  if !Plan.valid program || Plan.encode program != bytes.toList then
    throw "compiler bytes differ from Lean lowering"
  let some code := Plan.decode bytes.toList | throw "invalid word plan"
  return some code

def request (j : Json) : Decode Json := do
  let name ← (← j.getObjVal? "function").getStr?
  let marked ← (← j.getObjVal? "no_panic").getBool?
  let ranges ← (← (← j.getObjVal? "requires").getArr?).mapM interval?
  let post ← interval? (← j.getObjVal? "ensures")
  let e ← expr? 512 ranges.size (← j.getObjVal? "body")
  let law ← requestedLaw j
  let program : Program := ⟨ranges.toList, post, e⟩
  let plan ← requestedPlan j program
  if let some l := law then
    if !marked || program.inputs != l.program.inputs || post != l.program.post then
      throw "law requires the reviewed domain, result bounds and no_panic"
  let rows ← match j.getObjVal? "inputs" with
    | .ok xs => xs.getArr?
    | .error _ => pure #[]
  let mut results := #[]
  let mut counterexample := Json.null
  let mut wordChecks := 0
  let mut byteChecks := 0
  for row in rows do
    let args ← input? ranges row
    let checked := eval args e
    if let .ok n := checked then
      if (Fast.run (args.map UInt64.ofNat) e).toNat != n then throw "word arithmetic disagreement"
      wordChecks := wordChecks + 1
      if let some code := plan then
        if Plan.runCode args code != some n then throw "unchecked word plan disagreement"
        byteChecks := byteChecks + 1
    let outcome := formatResult checked
    if formatResult (execute args e) != outcome then throw "stack machine disagreement"
    if let some l := law then
      let expected := toJson (l.model args)
      if expected != outcome && counterexample == Json.null then
        counterexample := Json.mkObj [("input", toJson args), ("actual", outcome), ("expected", expected)]
    results := results.push outcome
  let inferred := match infer ranges.toList e with
    | none => Json.null
    | some r => toJson [r.lo, r.hi]
  let linked := law.any (fun l => decide (program = l.program))
  return Json.mkObj [("linked", toJson linked), ("counterexample", counterexample),
    ("function", .str name), ("declared_no_panic", toJson marked),
    ("word_checks", toJson wordChecks), ("byte_checks", toJson byteChecks),
    ("certified", toJson (certify ranges.toList post e)), ("inferred", inferred),
    ("results", .arr results)]

end Wire

def main : IO UInt32 := do
  let input ← (← IO.getStdin).readToEnd
  match Json.parse input >>= Wire.request with
  | .error message =>
    IO.eprintln message
    return 1
  | .ok response =>
    IO.println response.compress
    return 0
