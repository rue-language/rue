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

open RueWire (buffer slice inner)

structure Types extends RueWire.Schema where
  functions : List (String × Signature) := []

/-- Compare storage modes. The independent type checker handles numeric
constraints. Only a matching buffer can stand in for a slice. -/
def Types.compatible (g : Types) (expected actual : String) : Bool :=
  expected == actual ||
    (g.scalars.contains expected && g.scalars.contains actual && expected != "bool" && actual != "bool") ||
    (slice expected && buffer actual && inner expected == inner actual)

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
  | iterator
  | fixed
  | payload
  | borrowed (root : String)
  deriving BEq

def Mode.isOwner : Mode → Bool
  | .owner | .payload => true
  | _ => false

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
  let observes := if (← s.lookup root).mode.isOwner then [Action.observe root] else []
  return ({s with reads}, root, observes)

def Scope.own (s : Scope) (x : String) : Check Unit := do
  if !(← s.lookup x).mode.isOwner then throw s!"requires ownership of {x}"

def Scope.scalar (s : Scope) (c : Context) (x : String) : Check Unit := do
  if !c.scalars.contains (← s.lookup x).ty then throw s!"expected scalar {x}"

def Scope.index (s : Scope) (c : Context) (x : String) : Check Unit := do
  s.scalar c x
  if (← s.lookup x).ty == "bool" then throw s!"expected unsigned index {x}"

def Scope.element (s : Scope) (x : String) (write := false) : Check String := do
  let slot ← s.lookup x
  let t := slot.ty
  if write && slot.mode != .owner then throw s!"expected writable owner {x}"
  if !buffer t && (write || !slice t) then throw s!"expected buffer {x}"
  return inner t

def Scope.bindScalar (s : Scope) (c : Context) (x : String) : Check Scope := do
  let t ← c.typeOf x
  if !c.scalars.contains t then throw s!"cannot create owner {x} from a number"
  s.bind x t .plain

/-- The loop binder is a read-only counter. Native code may reuse it
for loop control, so accepting writes could change the trip count. -/
def Scope.bindIndex (s : Scope) (c : Context) (i : String) : Check Scope := do
  if (← c.typeOf i) != "u64" then throw s!"invalid loop counter {i}"
  s.bind i "u64" .iterator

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

/-- The owner now covers the stored element. Runtime replacement
destroys the previous occupant without issuing a new binding. -/
def insertElement (c : Context) (s : Scope) (x y : String) : Check Piece := do
  let elem ← s.element x true
  let (s, takes) ← s.consume c y elem
  return actions (s.invalidate x) (takes ++ [.observe x])

abbrev Child := Scope → List Instr → Check Piece

/-- Exhaustiveness checks tags, independently of arm order. -/
abbrev Arm := Nat × Option String × List Instr

def covers (n : Nat) (arms : List Arm) : Bool :=
  decide ((arms.map Prod.fst).Perm (List.range n))

def fork (s : Scope) (l r : Piece) : Piece :=
  ⟨join s l r, .fork l.flow r.flow, l.returned && r.returned⟩

/-- A single-arm enum still creates a lexical scope. Every continuing
arm must agree about live owners, as for a binary conditional. -/
def branches (s : Scope) (first : Piece) : List Piece → Piece
  | [] => {first with scope := join s first first}
  | next :: rest => fork s first (branches s next rest)

/-- Only the selected payload gets a fresh binding. An owned payload can
move again or drop, but its binder gives no direct mutation permission. -/
def arm (c : Context) (child : Child) (s : Scope)
    (variants : List (String × Option String)) (a : Arm) : Check Piece := do
  let (tag, binder, body) := a
  let some (_, ty) := variants[tag]? | throw "unknown arm tag"
  match binder, ty with
  | none, none => child s body
  | some d, some t =>
    if (← c.typeOf d) != t then throw s!"invalid binder type {d}"
    let owned := c.owner t
    let env ← s.bind d t (if owned then .payload else .fixed)
    let piece ← child env body
    let issue := if owned then [Action.issue d] else []
    return {piece with flow := .seq (.actions issue) piece.flow}
  | _, _ => throw "wrong arm binder"

def instruction (c : Context) (child : Child) (s : Scope) : Instr → Check Piece
  | .lit d _ => do return actions (← s.bindScalar c d)
  | .new d => do
    let t ← c.typeOf d
    if !buffer t then throw s!"expected new buffer {d}"
    store s c d t []
  | .copy d x => do
    if c.owner (← c.typeOf d) then throw s!"cannot copy owner {x}"
    view s c d x (← s.lookup x).ty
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
  | .variant d tag owned src => do
    let ty ← c.typeOf d
    let some vs := c.sums.lookup ty | throw s!"unknown enum {ty}"
    if c.owner ty != owned then throw s!"incorrect ownership for {ty}"
    let some (_, payload) := vs[tag]? | throw "unknown variant tag"
    match src, payload with
    | none, none => store s c d ty []
    | some x, some t =>
      let (env, takes) ← s.consume c x t
      store env c d ty takes
    | _, _ => throw "wrong constructor arity"
  | .dispatch x arms => do
    let ty := (← s.lookup x).ty
    let some vs := c.sums.lookup ty | throw s!"expected enum {x}"
    if !covers vs.length arms then throw s!"missing or repeated arm for {ty}"
    let (env, takes) ← s.consume c x ty
    let first :: rest ← arms.mapM (arm c child env vs) | throw "empty match"
    let piece := branches env first rest
    return {piece with flow := .seq (.actions takes) piece.flow}
  | .project d x name => do
    let some fs := c.fields.lookup (← s.lookup x).ty | throw s!"expected record {x}"
    let some t := fs.lookup name | throw s!"unknown field {name}"
    view s c d x t
  | .len d x => do
    let _ ← s.element x
    let (s, _, xs) ← s.loan x
    if (← c.typeOf d) != "u64" then throw s!"invalid length destination {d}"
    return actions (← s.bindScalar c d) xs
  | .read d x i => do
    s.index c i
    let elem ← s.element x
    if (← c.typeOf d) != elem then throw s!"invalid indexed type {d}"
    view s c d x elem
  | .remove d x i => do
    s.index c i
    let elem ← s.element x true
    if (← c.typeOf d) != elem then throw s!"invalid removal type {d}"
    -- Extraction transfers responsibility from the container to d.
    store (s.invalidate x) c d elem [.observe x]
  | .bin d _ x y => do
    s.scalar c x
    s.scalar c y
    return actions (← s.bindScalar c d)
  | .call d f args _ => call c s d f args
  | .assign x y => do
    s.scalar c x
    s.scalar c y
    if (← s.lookup x).mode != .plain then throw s!"write to read-only {x}"
    return actions s
  | .push x y => insertElement c s x y
  | .put x i y => do
    s.index c i
    insertElement c s x y
  | .out x _ => do
    s.scalar c x
    return actions s
  | .drop x => do
    s.own x
    return actions (s.invalidate x) [.take x]
  | .scope body => do
    let inner ← child s body
    return {inner with scope := join s inner inner}
  | .branch x yes no => do
    s.scalar c x
    let left ← child s yes
    let right ← child s no
    return fork s left right
  | .loop i lo hi body => do
    s.index c lo
    s.index c hi
    let inner ← child (← {s with reads := []}.bindIndex c i) body
    let after := join s (actions s) inner
    -- The same code may execute again. An outer alias used anywhere
    -- in the body must still be safe on every back edge.
    match inner.scope.reads.find? after.stale.contains with
    | some x => throw s!"loop reuses invalidated loan {x}"
    | none => return {scope := after, flow := .loop inner.flow}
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

/-- A final conditional can finish its containing block's cleanup in
each arm, including through a chain of final conditionals. An earlier
conditional has a common continuation, and a loop or explicit scope
always starts its own cleanup region. Returning arms may release all
enclosing owners, as usual. -/
def blockWith (c : Context) : Nat → Option Scope → Child
  | 0 => fun _ _ _ => .error "block nesting limit"
  | n+1 => fun outer s code => do
    let boundary := outer.getD s
    let count := code.length
    let mut current := actions s
    for i in code, pos in [:count] do
      if current.returned then throw "instruction after return"
      let inherited := match i with
        | .branch .. => if pos + 1 == count then some boundary else none
        -- Start cleanup *before* the payload binder, even for a non-final match.
        | .dispatch .. => some (if pos + 1 == count then boundary else current.scope)
        | _ => none
      let next ← instruction c (blockWith c n inherited) current.scope i
      current := {next with flow := .seq current.flow next.flow}
    cleanup boundary current.scope code
    return current

def block (c : Context) (depth : Nat) : Child := blockWith c depth none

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
  let code ← RueWire.block g.toSchema locals 256 (← j.getObjVal? "body")
  let piece ← block c 256 s code
  return .seq (.actions issues) piece.flow

def request (j : Json) : Check Unit := do
  let mut g : Types := {toSchema := ← RueWire.declarations j}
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

/-- Invalidation applies to each loan of the root. Alias creation flattens
nested projections to the same root, including through records and indices. -/
theorem invalidate_lookup {s : Scope} {x t root : String}
    (h : s.names.lookup x = some ⟨t, .borrowed root⟩) :
    (s.invalidate root).lookup x = .error s!"invalidated loan {x}" := by
  have mem : (x, Slot.mk t (.borrowed root)) ∈ s.names := by
    obtain ⟨_, _, h', _⟩ := List.lookup_eq_some_iff.mp h
    simp [h']
  have stale : (s.invalidate root).stale.contains x = true := by
    apply List.contains_iff_mem.mpr
    simp only [Scope.invalidate, List.mem_eraseDups, List.mem_append]
    exact Or.inl (List.mem_filterMap.mpr ⟨_, mem, by
      change (if root == root then some x else none) = some x
      simp⟩)
  have bound : (s.invalidate root).names.lookup x = some ⟨t, .borrowed root⟩ := h
  simp only [Scope.lookup, bound, stale, if_true, Bind.bind, Except.bind]
  rfl

theorem view_loan {s t : Scope} {c : Context} {d x elem root : String}
    {events : List Action} {piece : Piece}
    (ty : c.typeOf d = .ok elem) (owns : c.owner elem = true)
    (loan : s.loan x = .ok (t, root, events)) (ok : view s c d x elem = .ok piece) :
    piece.scope.names.lookup d = some ⟨elem, .borrowed root⟩ ∧
    piece.flow = .actions events := by
  have same : c.compatible elem elem = true := by simp [Types.compatible]
  simp only [view, ty, owns, same, loan, Scope.bind, Bind.bind, Except.bind,
    Bool.true_or, Bool.not_true, Bool.false_eq_true, if_false, if_true] at ok
  cases h : t.names.lookup d <;>
    simp [h, Pure.pure, Except.pure, throw, throwThe, MonadExceptOf.throw] at ok
  subst piece
  simp [actions]

/-- Reborrowing through a field or another index has the same root. -/
theorem loan_root {s t : Scope} {d elem root nextRoot : String} {events : List Action}
    (decl : s.names.lookup d = some ⟨elem, .borrowed root⟩)
    (ok : s.loan d = .ok (t, nextRoot, events)) : nextRoot = root := by
  have read : s.lookup d = .ok ⟨elem, .borrowed root⟩ := by
    by_cases bad : d ∈ s.stale
    · have h : s.lookup d = .error s!"invalidated loan {d}" := by
        simp only [Scope.lookup, decl, List.contains_iff_mem, bad, if_true, Bind.bind, Except.bind]
        rfl
      simp only [Scope.loan, h, Bind.bind, Except.bind] at ok
      contradiction
    · simp only [Scope.lookup, decl, List.contains_iff_mem, bad, if_false, Bind.bind, Except.bind]
      rfl
  cases h : s.lookup root <;>
    simp [Scope.loan, read, Bind.bind, Except.bind, Pure.pure, Except.pure, h] at ok
  exact ok.2.1.symm

/-- An insertion or replacement that takes an owning element ends its
binding and all loans of the moved value. -/
theorem consume_owner {s t : Scope} {c : Context} {x elem : String}
    {events : List Action} (owned : c.owner elem = true)
    (ok : s.consume c x elem = .ok (t, events)) :
    t = s.invalidate x ∧ events = [.take x] := by
  cases h : s.lookup x with
  | error => simp [Scope.consume, h, Bind.bind, Except.bind] at ok
  | ok slot =>
    cases h' : s.own x <;>
      cases h'' : (!c.compatible elem slot.ty || slice elem) <;>
        simp only [Scope.consume, owned, Bool.not_true, Bool.false_eq_true, if_false,
          if_true, Bind.bind, Except.bind, h, h', h'', throw, throwThe, MonadExceptOf.throw,
          Pure.pure, Except.pure] at ok <;> try contradiction
    cases ok
    exact ⟨rfl,rfl⟩

/-- Extraction hands off the container's obligation for this element to
a fresh destination, without consuming the container. -/
private theorem issue_new {s : Scope} {c : Context} {d x elem : String}
    {piece : Piece} (ty : c.typeOf d = .ok elem) (owns : c.owner elem = true)
    (ok : store s c d elem [.observe x] = .ok piece) :
    piece.flow = .actions [.observe x, .issue d] ∧ piece.scope.stale = s.stale := by
  have same : c.compatible elem elem = true := by simp [Types.compatible]
  cases h : slice elem <;> cases h' : s.names.lookup d <;>
    simp only [store, Scope.produce, ty, owns, same, h, h', Scope.bind, Bind.bind, Except.bind,
      Bool.not_true, Bool.false_eq_true, if_false, if_true, throw, throwThe,
      MonadExceptOf.throw, Bool.false_or, Pure.pure, Except.pure, Option.isSome] at ok <;> try contradiction
  cases ok
  exact ⟨rfl, rfl⟩

theorem extract_issue {s : Scope} {c : Context} {d x i elem : String}
    {piece : Piece} {child : Child}
    (dest : c.typeOf d = .ok elem) (owns : c.owner elem = true)
    (ok : instruction c child s (.remove d x i) = .ok piece) :
    piece.flow = .actions [.observe x, .issue d] ∧
    piece.scope.stale = (s.invalidate x).stale := by
  cases hi : s.index c i <;> cases hx : s.element x true <;>
    simp only [instruction, Bind.bind, Except.bind, hi, hx, dest] at ok <;> try contradiction
  split at ok
  · simp [throw, throwThe, MonadExceptOf.throw] at ok
  · rename_i el equal
    have same : elem = el := by simpa using equal
    subst el
    exact issue_new dest owns ok

theorem insert_transfer {s : Scope} {c : Context} {x y elem : String}
    {piece : Piece} {child : Child} {op : Instr}
    (write : op = .push x y ∨ ∃ i, op = .put x i y)
    (target : s.element x true = .ok elem) (owns : c.owner elem = true)
    (ok : instruction c child s op = .ok piece) :
    piece.scope = (s.invalidate y).invalidate x ∧
    piece.flow = .actions [.take y, .observe x] := by
  have checked : insertElement c s x y = .ok piece := by
    rcases write with rfl | ⟨i, rfl⟩
    · exact ok
    · cases h : s.index c i <;> simp [instruction, h, Bind.bind, Except.bind] at ok
      exact ok
  cases h : s.consume c y elem with
  | error => simp [insertElement, target, h, Bind.bind, Except.bind] at checked
  | ok value =>
    obtain ⟨after, events⟩ := value
    obtain ⟨rfl, rfl⟩ := consume_owner owns h
    simp [insertElement, target, h, Bind.bind, Except.bind, Pure.pure, Except.pure] at checked
    subst piece
    exact ⟨rfl, rfl⟩

/-- Indexing an owned element makes a loan of the original root,
with no issue for a new owner. Invalidating the root disables this loan. -/
theorem index_loan {s t : Scope} {c : Context} {d x i elem root : String}
    {piece : Piece} {child : Child} {events : List Action}
    (dest : c.typeOf d = .ok elem) (owns : c.owner elem = true)
    (loan : s.loan x = .ok (t,root,events))
    (ok : instruction c child s (.read d x i) = .ok piece) :
    piece.scope.names.lookup d = some ⟨elem, .borrowed root⟩ ∧
    (piece.scope.invalidate root).lookup d = .error s!"invalidated loan {d}" ∧
    piece.flow = .actions events := by
  cases hi : s.index c i <;> cases hx : s.element x <;>
    simp only [instruction, Bind.bind, Except.bind, hi, hx, dest] at ok <;> try contradiction
  split at ok
  · simp [throw, throwThe, MonadExceptOf.throw] at ok
  · rename_i el equal
    have same : elem = el := by simpa using equal
    subst el
    obtain ⟨found,flow⟩ := view_loan dest owns loan ok
    exact ⟨found, invalidate_lookup found, flow⟩

/-- Closing a lexical scope preserves both invalidations of outer
aliases and reads that an enclosing loop must check on its back edge. -/
theorem scope_stale {s : Scope} {c : Context} {child : Child}
    {body : List Instr} {inner piece : Piece}
    (run : child s body = .ok inner)
    (ok : instruction c child s (.scope body) = .ok piece) :
    (∀ x, (s.names.lookup x).isSome → x ∈ inner.scope.stale → x ∈ piece.scope.stale) ∧
    (∀ x, x ∈ inner.scope.reads → x ∈ piece.scope.reads) := by
  simp [instruction, run, Bind.bind, Except.bind, Pure.pure, Except.pure] at ok
  subst piece
  constructor
  · intro x visible stale
    cases done : inner.returned <;> simp [join, done, visible, stale]
  · intro x seen
    simp [join, seen]

/-- Even a forged plan cannot assign to a loop's counter. -/
theorem fixed_index {s : Scope} {c : Context} {i v : String} {child : Child}
    (decl : s.lookup i = .ok ⟨"u64", .iterator⟩) :
    ∀ piece, instruction c child s (.assign i v) ≠ .ok piece := by
  intro piece h
  cases hi : s.scalar c i <;> cases hv : s.scalar c v <;>
    simp only [instruction, hi, hv, decl, Bind.bind, Except.bind] at h <;> contradiction

/-- Every alias read by the loop, including in a nested lexical scope,
is live with respect to invalidation on each continuing back edge. -/
theorem loop_backedge {s start : Scope} {c : Context} {i lo hi x : String}
    {child : Child} {body : List Instr} {inner piece : Piece}
    (bound : {s with reads := []}.bindIndex c i = .ok start)
    (run : child start body = .ok inner)
    (seen : x ∈ inner.scope.reads)
    (ok : instruction c child s (.loop i lo hi body) = .ok piece) :
    x ∉ piece.scope.stale := by
  cases hl : s.index c lo <;> cases hh : s.index c hi <;>
    simp only [instruction, Bind.bind, Except.bind, hl, hh, bound, run] at ok <;> try contradiction
  split at ok
  · simp [throw, throwThe, MonadExceptOf.throw] at ok
  · rename_i clear
    cases ok
    exact fun stale => List.find?_eq_none.mp clear x seen (List.contains_iff_mem.mpr stale)

end OwnershipCheck
