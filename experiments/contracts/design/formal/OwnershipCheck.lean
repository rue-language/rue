import Ownership
import Wire

/-!
Ownership check for the same typed plans executed by RueMachine. A
separate judgment handles ranges and capabilities. This pass reconstructs
owner types, loan origins and consumption from instruction operands.
A borrowed argument to a call observes its root *after* all
value argument transfers, so a conflict is caught in either order.
-/
namespace OwnershipCheck

open Lean (Json toJson)
open Ownership
open RueMachine (Instr)
abbrev Check := Except String

structure Param where
  borrow : Bool
  name : String
  ty : String

structure Signature where
  params : List Param
  result : String

structure Types where
  scalars : List String := ["u64", "bool"]
  fields : List (String × List (String × String)) := []
  owners : List String := []
  functions : List (String × Signature) := []

def buffer (t : String) : Bool := t.startsWith "Buffer<"
def slice (t : String) : Bool := t.startsWith "["
def Types.owner (g : Types) (t : String) : Bool := buffer t || g.owners.contains t

def Types.known (g : Types) (t : String) : Bool :=
  g.scalars.contains t || (g.fields.lookup t).isSome ||
    g.scalars.any (fun s => t == "Buffer<" ++ s ++ ">" || t == "[" ++ s ++ "]")

/-- Compare storage modes. The independent type checker handles numeric
constraints. Only a matching buffer can stand in for a slice. -/
def Types.compatible (g : Types) (expected actual : String) : Bool :=
  expected == actual || (g.scalars.contains expected && g.scalars.contains actual) ||
    (slice expected && g.scalars.any fun s =>
      expected == "[" ++ s ++ "]" && actual == "Buffer<" ++ s ++ ">")

def declarations (program : Json) : Check Types := do
  let mut g : Types := {}
  for alias in ← (← program.getObjVal? "ranges").getArr? do
    let #[.str n, _, _] ← alias.getArr? | throw "bad range"
    if g.known n then throw s!"duplicate type {n}"
    g := {g with scalars := n :: g.scalars}
  for j in ← (← program.getObjVal? "types").getArr? do
    let name ← (← j.getObjVal? "name").getStr?
    if g.known name then throw s!"duplicate type {name}"
    let fs ← (← (← j.getObjVal? "fields").getArr?).toList.mapM fun pair => do
      let #[.str field, .str t] ← pair.getArr? | throw "bad field"
      if !g.known t || slice t then throw s!"invalid field type {t}"
      pure (field, t)
    if !(decide (fs.map Prod.fst).Nodup) then throw s!"duplicate field in {name}"
    let owns := fs.any (fun kv => g.owner kv.2)
    g := {g with fields := (name, fs) :: g.fields,
                 owners := if owns then name :: g.owners else g.owners}
  return g

def signature (g : Types) (j : Json) : Check Signature := do
  let ps ← (← (← j.getObjVal? "params").getArr?).toList.mapM fun p => do
    let #[.str mode, .str x, .str t] ← p.getArr? | throw "bad parameter"
    if mode != "borrow" && mode != "value" then throw s!"bad parameter mode {mode}"
    if !g.known t || (slice t && mode != "borrow") then throw s!"invalid parameter type {t}"
    pure (Param.mk (mode == "borrow") x t)
  let result ← (← j.getObjVal? "result").getStr?
  if !g.known result || slice result then throw s!"invalid result type {result}"
  return ⟨ps, result⟩

structure Context extends Types where
  locals : Json
  result : String

def Context.typeOf (c : Context) (x : String) : Check String := do
  let t ← (← c.locals.getObjVal? x).getStr?
  if !c.known t then throw s!"unknown local type {t}"
  return t

inductive Mode where
  | owner
  | plain
  | borrowed (root : String)
  deriving BEq

structure Slot where
  ty : String
  mode : Mode

structure Scope where
  names : List (String × Slot) := []
  stale : List String := []
  reads : List String := []

def Scope.lookup (s : Scope) (x : String) : Check Slot := do
  let some v := s.names.lookup x | throw s!"unbound {x}"
  if s.stale.contains x then throw s!"invalidated loan {x}"
  return v

def Scope.bind (s : Scope) (x ty : String) (mode : Mode) : Check Scope := do
  if (s.names.lookup x).isSome then throw s!"redefined {x}"
  return {s with names := (x, ⟨ty, mode⟩) :: s.names}

def Scope.invalidate (s : Scope) (x : String) : Scope :=
  let aliases := s.names.filterMap fun (name, slot) =>
    if slot.mode == .borrowed x then some name else none
  {s with stale := (aliases ++ s.stale).eraseDups}

/-- Only alias bindings can become stale. An owner observation in the
flow will also fail if the root was transferred on an earlier path. -/
def Scope.loan (s : Scope) (x : String) : Check (Scope × String × List Action) := do
  let v ← s.lookup x
  let root := match v.mode with | .borrowed r => r | _ => x
  let reads := if root == x then s.reads else s.reads.insert x
  let observes := if (← s.lookup root).mode == .owner then [Action.observe root] else []
  return ({s with reads}, root, observes)

def Scope.own (s : Scope) (x : String) : Check Unit := do
  if (← s.lookup x).mode != .owner then throw s!"requires ownership of {x}"

def Scope.scalar (s : Scope) (c : Context) (x : String) : Check Unit := do
  if !c.scalars.contains (← s.lookup x).ty then throw s!"expected scalar {x}"

def Scope.bindScalar (s : Scope) (c : Context) (x : String) : Check Scope := do
  let t ← c.typeOf x
  if !c.scalars.contains t then throw s!"cannot create owner {x} from a number"
  s.bind x t .plain

/-- No field moves. Packing, moving and returning always transfer
entire owners. Ordinary scalar and plain-record values are snapshots. -/
def Scope.consume (s : Scope) (c : Context) (x expected : String) :
    Check (Scope × List Action) := do
  let v ← s.lookup x
  if !c.compatible expected v.ty || slice expected then throw s!"incompatible value {x}"
  if !c.owner expected then return (s, [])
  s.own x
  return (s.invalidate x, [.take x])

def Scope.produce (s : Scope) (c : Context) (x expected : String) :
    Check (Scope × List Action) := do
  let ty ← c.typeOf x
  if !c.compatible ty expected || slice ty then throw s!"incompatible destination {x}"
  if c.owner ty then return (← s.bind x ty .owner, [.issue x])
  return (← s.bind x ty .plain, [])

structure Piece where
  scope : Scope
  flow : Flow
  returned : Bool := false

def actions (s : Scope) (xs : List Action := []) : Piece := {scope := s, flow := .actions xs}

def store (s : Scope) (c : Context) (d expected : String) (xs : List Action) : Check Piece := do
  let (s, result) ← s.produce c d expected
  return actions s (xs ++ result)

def view (s : Scope) (c : Context) (d x expected : String) : Check Piece := do
  let ty ← c.typeOf d
  if !c.compatible ty expected then throw s!"invalid copy into {d}"
  let (s, root, xs) ← s.loan x
  let mode := if c.owner ty || slice ty then Mode.borrowed root else Mode.plain
  return actions (← s.bind d ty mode) xs

def call (c : Context) (s : Scope) (d f : String) (args : List String) : Check Piece := do
  let some called := c.functions.lookup f | throw s!"unknown function {f}"
  if args.length != called.params.length then throw s!"wrong arity of {f}"
  let mut env := s
  let mut takes := []
  let mut reads := []
  for (p,x) in called.params.zip args do
    if p.borrow then
      if !c.compatible p.ty (← env.lookup x).ty then throw s!"incompatible borrow {x}"
      let (next, _, xs) ← env.loan x
      env := next
      reads := reads ++ xs
    else
      let (next, xs) ← env.consume c x p.ty
      env := next
      takes := takes ++ xs
  store env c d called.result (takes ++ reads)

/-- An alias is stale if invalidated on either *continuing* branch.
Returning arms do not constrain their siblings. Local aliases disappear
when leaving their block. -/
def join (s : Scope) (l r : Piece) : Scope :=
  let stale := if l.returned then r.scope.stale else if r.returned then l.scope.stale
    else (l.scope.stale ++ r.scope.stale).eraseDups
  {s with stale := stale.filter (fun x => (s.names.lookup x).isSome),
          reads := (l.scope.reads ++ r.scope.reads).eraseDups}

abbrev Child := Scope → List Instr → Check Piece

def instruction (c : Context) (child : Child) (s : Scope) : Instr → Check Piece
  | .lit d _ => do return actions (← s.bindScalar c d)
  | .new d => do
    let t ← c.typeOf d
    if !buffer t then throw s!"expected new buffer {d}"
    store s c d t []
  | .copy d x => do view s c d x (← s.lookup x).ty
  | .move d x => do
    s.own x
    let t := (← s.lookup x).ty
    let (s, take) ← s.consume c x t
    store s c d t take
  | .pack d fields => do
    let ty ← c.typeOf d
    let some decl := c.fields.lookup ty | throw s!"unknown record {ty}"
    if fields.map Prod.fst != decl.map Prod.fst then throw s!"fields of {ty}"
    let mut env := s
    let mut takes := []
    for ((_, x), (_, t)) in fields.zip decl do
      let (next, xs) ← env.consume c x t
      env := next
      takes := takes ++ xs
    store env c d ty takes
  | .project d x name => do
    let some fs := c.fields.lookup (← s.lookup x).ty | throw s!"expected record {x}"
    let some t := fs.lookup name | throw s!"unknown field {name}"
    view s c d x t
  | .len d x | .read d x _ => do
    let t := (← s.lookup x).ty
    if !buffer t && !slice t then throw s!"expected buffer {x}"
    let (s, _, xs) ← s.loan x
    return actions (← s.bindScalar c d) xs
  | .bin d _ x y => do
    s.scalar c x
    s.scalar c y
    return actions (← s.bindScalar c d)
  | .call d f args => call c s d f args
  | .assign x y => do
    s.scalar c x
    s.scalar c y
    if (← s.lookup x).mode != .plain then throw s!"write to borrowed {x}"
    return actions s
  | .push x y | .put x _ y => do
    s.own x
    s.scalar c y
    if !buffer (← s.lookup x).ty then throw s!"expected buffer {x}"
    return actions (s.invalidate x) [.observe x]
  | .out x => do
    s.scalar c x
    return actions s
  | .drop x => do
    s.own x
    return actions (s.invalidate x) [.take x]
  | .branch x yes no => do
    s.scalar c x
    let left ← child s yes
    let right ← child s no
    return ⟨join s left right, .fork left.flow right.flow, left.returned && right.returned⟩
  | .loop i lo hi body => do
    s.scalar c lo
    s.scalar c hi
    let inner ← child (← {s with reads := []}.bindScalar c i) body
    let after := join s (actions s) inner
    -- The same code may execute again. An outer alias used anywhere
    -- in the body must still be safe on every back edge.
    for x in inner.scope.reads do
      if after.stale.contains x then throw s!"loop reuses invalidated loan {x}"
    return {scope := after, flow := .loop inner.flow}
  | .ret x => do
    let (s, xs) ← s.consume c x c.result
    return ⟨s, .seq (.actions xs) .ret, true⟩

def dropName : Instr → Option String
  | .drop x => some x
  | _ => none

/-- Cleanup is the suffix immediately before a return or a block's end.
The surviving cleanup actions must be a subsequence of the most-recent-
first bindings. A returning path may release enclosing owners too. -/
def cleanup (before after : Scope) (body : List Instr) : Check Unit := do
  let names := after.names.map Prod.fst
  let (region, candidates) := match body.reverse with
    | .ret _ :: rest => (rest, names)
    | rest => (rest, names.take (names.length - before.names.length))
  let drops := body.filterMap dropName
  let count := (region.takeWhile fun op => (dropName op).isSome).length
  if count != drops.length then throw "cleanup before the end of scope"
  if !drops.isSublist candidates then throw "cleanup outside scope or out of order"

def block (c : Context) : Nat → Child
  | 0 => fun _ _ => .error "block nesting limit"
  | n+1 => fun s code => do
    let mut current := actions s
    for i in code do
      if current.returned then throw "instruction after return"
      match i with
      | .read _ _ idx | .put _ idx _ => current.scope.scalar c idx
      | _ => pure ()
      let next ← instruction c (block c n) current.scope i
      current := {next with flow := .seq current.flow next.flow}
    cleanup s current.scope code
    return current

def project (g : Types) (j : Json) (sig : Signature) : Check Flow := do
  let locals ← j.getObjVal? "locals"
  let c : Context := ⟨g, locals, sig.result⟩
  let mut s : Scope := {}
  let mut issues := []
  for p in sig.params do
    if (← c.typeOf p.name) != p.ty then throw s!"inconsistent parameter {p.name}"
    if p.borrow then
      s ← s.bind p.name p.ty (.borrowed p.name)
    else
      let (next, xs) ← s.produce c p.name p.ty
      s := next
      issues := issues ++ xs
  let schema := g.fields.map fun (name, fs) => (name, fs.map Prod.fst)
  let code ← RueWire.block schema locals 256 (← j.getObjVal? "body")
  let piece ← block c 256 s code
  return .seq (.actions issues) piece.flow

def request (j : Json) : Check Unit := do
  let mut g ← declarations j
  for f in ← (← j.getObjVal? "functions").getArr? do
    let name ← (← f.getObjVal? "name").getStr?
    if (g.functions.lookup name).isSome then throw s!"duplicate function {name}"
    let sig ← signature g f
    let flow ← project g f sig
    if verify flow [] ≠ some none then
      throw s!"{name}: invalid ownership, missing cleanup or missing return"
    g := {g with functions := (name, sig) :: g.functions}
  let entry ← (← j.getObjVal? "entry").getStr?
  let some f := g.functions.lookup entry | throw "unknown entry"
  if f.result != "u64" then throw "invalid entry result"
  match f.params with
  | [] | [⟨true, _, "[u64]"⟩] => return ()
  | _ => throw "invalid entry parameters"

def reply (s : String) : Json :=
  match Json.parse s >>= request with
  | .ok _ => Json.mkObj [("ok", toJson true)]
  | .error e => Json.mkObj [("ok", toJson false), ("error", .str e)]

end OwnershipCheck
