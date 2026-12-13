import RueLink.Link
import Lean.Data.Json

/-! Execute one linked request. Validate every step before installing its
dispatch entries. The JSON adapter is outside the kernel. A proof replay
checks the same terms, domain and byte streams independently. -/
open Lean (Json toJson)
open RueLink
open RueGold (Interval maxWord validRange Op Cmp)

namespace Request

abbrev Decode := Except String

def word (j : Json) : Decode Nat := do
  let n ← j.getNat?
  if n > maxWord then throw "expected a u64"
  return n

def interval (j : Json) : Decode Interval := do
  let #[lo, hi] ← j.getArr? | throw "expected two interval endpoints"
  let r : Interval := ⟨← word lo, ← word hi⟩
  if !validRange r then throw "empty interval"
  return r

def op : String → Decode Op
  | "+" => .ok .add
  | "-" => .ok .sub
  | "*" => .ok .mul
  | "/" => .ok .div
  | "%" => .ok .rem
  | _ => throw "unsupported arithmetic"

def cmp : String → Decode Cmp
  | "<" => .ok .lt
  | "<=" => .ok .le
  | ">" => .ok .gt
  | ">=" => .ok .ge
  | "==" => .ok .eq
  | "!=" => .ok .ne
  | _ => throw "unsupported comparison"

def term : Nat → Nat → Json → Decode Term
  | 0, _, _ => throw "expression nesting limit"
  | fuel + 1, arity, j => do
    let child := term fuel arity
    match ← j.getArr? with
    | #[.str "lit", n] => return .lit (← word n)
    | #[.str "var", i] =>
      let k ← i.getNat?
      if k >= arity then throw "unbound variable"
      return .var k
    | #[.str "bin", .str o, a, b] => return .bin (← op o) (← child a) (← child b)
    | #[.str "let", a, b] => return .letE (← child a) (← term fuel (arity + 1) b)
    | #[.str "if", .str c, a, b, y, n] =>
      return .branch (← cmp c) (← child a) (← child b) (← child y) (← child n)
    | #[.str "call", target, args] =>
      let xs ← args.getArr?
      if xs.size > 64 then throw "too many call arguments"
      let values ← xs.mapM child
      return .call (← word target) (values.toList.foldr Args.cons .nil)
    | _ => throw "invalid expression"

def function (j : Json) : Decode Func := do
  let id ← word (← j.getObjVal? "id")
  let name ← (← j.getObjVal? "function").getStr?
  let first :: rest := name.toList | throw "empty function name"
  if !(first.isAlpha || first == '_') || !rest.all (fun c => c.isAlphanum || c == '_') then
    throw "invalid function name"
  if !(← (← j.getObjVal? "no_panic").getBool?) then throw s!"{name} requires no_panic"
  let ranges ← (← j.getObjVal? "requires").getArr?
  if ranges.size > 64 then throw "too many parameters"
  let inputs ← ranges.mapM interval
  let post ← interval (← j.getObjVal? "ensures")
  let body ← term 512 inputs.size (← j.getObjVal? "body")
  return ⟨id, name, ⟨inputs.toList, post⟩, body⟩

def plan (j : Json) : Decode (List UInt8) := do
  let xs ← (← j.getObjVal? "plan").getArr?
  if xs.isEmpty || xs.size > 4096 then throw "invalid plan size"
  let bytes ← xs.mapM fun x => do
    let n ← x.getNat?
    if n > 255 then throw "invalid byte"
    return UInt8.ofNat n
  return bytes.toList

/-- Account for every call occurrence without expanding the dependency
graph. Count both branch arms, as in the native renderer. -/
private def survey (cost : Nat → Nat) : Machine.Code → Nat × List Nat
  | .halt => (1, [])
  | .push _ k | .load _ k | .enter k | .leave k | .apply _ k =>
    let (n, calls) := survey cost k
    (1 + n, calls)
  | .call i _ k =>
    let (n, calls) := survey cost k
    (1 + cost i + n, i :: calls)
  | .branch _ yes no k =>
    let (a, ca) := survey cost yes
    let (b, cb) := survey cost no
    let (n, calls) := survey cost k
    (1 + a + b + n, ca ++ cb ++ calls)

def build (units : Array Json) (root : Nat) : Decode World := do
  if units.isEmpty || units.size > 64 then throw "expected 1 to 64 units"
  let mut w := empty
  let mut ids := #[]
  let mut names := #[]
  let mut used := []
  let mut costs := fun (_ : Nat) => 0
  for j in units do
    let f ← function j
    let bytes ← plan j
    if (w.contracts f.id).isSome then throw s!"duplicate function id {f.id}"
    if names.contains f.name then throw s!"duplicate function name {f.name}"
    if !resolved w.contracts f.body then throw s!"unresolved call or wrong arity in {f.name}"
    if !certify w.contracts f then throw s!"uncertified contract for {f.name}"
    if !Machine.valid f.body || Machine.encode f.body != bytes then
      throw s!"compiler bytes differ from Lean lowering for {f.name}"
    let some code := Machine.decode bytes | throw s!"invalid plan for {f.name}"
    let (n, calls) := survey costs code
    if n > 1000000 then throw "linked plan exceeds operation budget"
    costs := fun i => if i == f.id then n else costs i
    used := calls ++ used
    names := names.push f.name
    ids := ids.push f.id
    w := install w f bytes
  if ids.back? != some root then throw "expected the root last"
  -- In dependency order, every non-root must have a later caller.
  if ids.any (fun i => i != root && !used.contains i) then throw "unreachable unit"
  return w

def request (j : Json) : Decode Json := do
  let root ← word (← j.getObjVal? "root")
  let w ← build (← (← j.getObjVal? "units").getArr?) root
  let some sig := w.contracts root | throw "missing root"
  let rows ← (← j.getObjVal? "inputs").getArr?
  if rows.size > 100000 then throw "too many inputs"
  let mut results := #[]
  for row in rows do
    let xs ← row.getArr?
    if xs.size != sig.inputs.length then throw "wrong input arity"
    let args := (← xs.mapM word).toList
    if !accepts sig.inputs args then throw "precondition violation"
    let some n := w.source root args | throw "checked source failed"
    if invoke w root args != some n then throw "linked machine disagreement"
    if !accepts [sig.post] [n] then throw "result outside postcondition"
    results := results.push n
  return Json.mkObj [("root", toJson root), ("results", toJson results)]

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
