import Arithmetic
import OwnershipCheck

/-! Numeric checking of the instructions interpreted by RueMachine.

Run after ownership and shape checking. OwnershipCheck establishes, among other
things, dominance, argument arity, exact element and pattern binder types,
and the absence of writes to records. This pass checks every place where an
unsigned value may cross into a narrower type. Only immutable snapshots can
carry refinements beyond an instruction. -/
namespace RueDerive

open Lean (Json toJson)
open RuePolicy
open RueMachine (Instr)
open OwnershipCheck (Check)

structure Site where
  location : String
  reason : String
  obligation : Obligation

abbrev Goals := Array Site
abbrev Derivation := StateT Goals Check

def issue (atSite reason : String) (o : Obligation) : Derivation Unit :=
  modify fun goals => goals.push ⟨atSite, reason, o⟩

def relationText : Op → String
  | .lt => "<" | .le => "<=" | .gt => ">" | .ge => ">=" | .eq => "==" | .ne => "!="

def operatorText : RueMachine.Op → String
  | .add => "+" | .sub => "-" | .mul => "*" | .div => "/" | .rem => "%"
  | .lt => "<" | .le => "<=" | .gt => ">" | .ge => ">=" | .eq => "==" | .ne => "!="

def Site.json (s : Site) : Json :=
  let row := match s.obligation with
    | .range a b => Json.arr #[.str "range", toJson a.lo, toJson a.hi, toJson b.lo, toJson b.hi]
    | .invariant rel a b known => Json.arr #[.str "relation", .str (relationText rel),
        toJson a.lo, toJson a.hi, toJson b.lo, toJson b.hi, toJson (known.map relationText)]
  Json.mkObj [("site", .str s.location), ("reason", .str s.reason), ("obligation", row)]

structure Invariant where
  left : String
  rel : Op
  right : String

def wordRange : Interval := ⟨0, maxWord⟩

structure Contracts where
  ranges : List (String × Interval) := [("u64", wordRange)]
  invariants : List (String × List Invariant) := []

def contracts (schema : RueWire.Schema) (plan : Json) : Check Contracts := do
  let mut c : Contracts := {}
  for alias in ← (← plan.getObjVal? "ranges").getArr? do
    let #[.str name, lo, hi] ← alias.getArr? | throw "invalid range"
    let i : Interval := ⟨← RueWire.word lo, ← RueWire.word hi⟩
    if !i.valid then throw s!"empty range {name}"
    c := {c with ranges := (name, i) :: c.ranges}
  for record in ← (← plan.getObjVal? "types").getArr? do
    let name ← (← record.getObjVal? "name").getStr?
    let some fields := schema.fields.lookup name | continue
    let numeric := fun f => ((fields.lookup f).bind (fun t => c.ranges.lookup t)).isSome
    let clauses ← (← (← record.getObjVal? "invariants").getArr?).toList.mapM fun clause => do
      let #[.str a, .str op, .str b] ← clause.getArr? | throw "invalid invariant"
      if !numeric a || !numeric b then throw s!"expected numeric fields of {name}"
      let some rel := comparison (← RueWire.op op) | throw "expected comparison"
      pure (Invariant.mk a rel b)
    c := {c with invariants := (name, clauses) :: c.invariants}
  return c

/-- Paths are structural, so a name with a dot cannot impersonate a field. -/
abbrev Path := List String

structure Operand where
  bounds : Interval
  path : Option Path

structure Guard where
  lhs : Operand
  rel : Op
  rhs : Operand

structure Facts where
  values : List (String × Operand) := []
  tests : List (String × Guard) := []
  bounds : List (Path × Interval) := []
  relations : List ((Path × Path) × Op) := []

def Facts.refine (s : Facts) (a : Operand) : Operand :=
  {a with bounds := (a.path.bind (fun p => s.bounds.lookup p)).getD a.bounds}

def Facts.record (s : Facts) (a : Path) (r : Op) (b : Path) : Facts :=
  {s with relations := ((a,b), r) :: ((b,a), flipRel r) :: s.relations}

def Facts.known (s : Facts) (a b : Operand) : List Op :=
  match a.path, b.path with
  | some x, some y =>
    let facts := s.relations.filterMap fun (key, rel) => if key == (x,y) then some rel else none
    (if x == y then Op.eq :: facts else facts).eraseDups
  | _, _ => []

def Facts.limit (s : Facts) (a : Operand) (r : Op) (b : Operand) : Facts :=
  match a.path with
  | none => s
  | some path => {s with bounds := (path, narrow a.bounds r b.bounds) :: s.bounds}

def Facts.assume (s : Facts) (x : String) (positive : Bool) : Facts := Id.run do
  let some g := s.tests.lookup x | return s
  let r := if positive then g.rel else negateRel g.rel
  let a := s.refine g.lhs
  let b := s.refine g.rhs
  let next := (s.limit a r b).limit b (flipRel r) a
  let (some l, some h) := (a.path, b.path) | return next
  return next.record l r h

structure Context extends OwnershipCheck.Context, Contracts where
  writes : List String
  noPanic : Bool
  safeCallees : List String

def Context.stable (c : Context) (x : String) : Bool := !c.writes.contains x

def Context.ty (c : Context) (x : String) : Derivation String :=
  liftM (c.toContext.typeOf x)

def Context.unsigned (c : Context) (x : String) : Derivation Unit := do
  if (c.ranges.lookup (← c.ty x)).isNone then throw s!"expected unsigned operand {x}"

def Context.value (c : Context) (s : Facts) (x : String) : Derivation Operand := do
  let t ← c.ty x
  let decl := (c.ranges.lookup t).getD wordRange
  if !c.stable x then return ⟨decl, none⟩
  return s.refine ((s.values.lookup x).getD ⟨decl, some [x]⟩)

/-- Mutable locals retain only their declared type, even before the first
write. A snapshot of a mutable local gets its own independent identity. -/
def Context.bind (c : Context) (s : Facts) (d : String) (v : Operand) : Facts :=
  if !c.stable d then s else
  {s with values := (d, {v with path := some (v.path.getD [d])}) :: s.values}

def Context.expect (c : Context) (loc reason : String) (v : Operand) (ty : String) :
    Derivation Unit := do
  if ty != "u64" then
    if let some target := c.ranges.lookup ty then
      issue loc s!"{reason} needs {ty}" (.range v.bounds target)

def Context.boundary (c : Context) (s : Facts) (loc x ty : String) : Derivation Unit := do
  c.expect loc x (← c.value s x) ty

def Context.pack (c : Context) (s : Facts) (loc d : String) (fields : List (String × String)) :
    Derivation Unit := do
  let name ← c.ty d
  let some types := c.fields.lookup name | throw s!"unknown record {name}"
  for (f, x) in fields do
    let some ty := types.lookup f | throw s!"unknown field {f}"
    c.boundary s loc x ty
  for inv in (c.invariants.lookup name).getD [] do
    let some x := fields.lookup inv.left | throw "missing left operand"
    let some y := fields.lookup inv.right | throw "missing right operand"
    let a ← c.value s x
    let b ← c.value s y
    issue loc s!"{name}.{inv.left} {relationText inv.rel} {name}.{inv.right}"
      (.invariant inv.rel a.bounds b.bounds (s.known a b))

def Context.project (c : Context) (s : Facts) (loc d x f : String) : Derivation Facts := do
  let name ← c.ty x
  let some fields := c.fields.lookup name | throw s!"unknown record {name}"
  let some t := fields.lookup f | throw s!"unknown field {f}"
  let some path := (← c.value s x).path | throw "mutable record"
  let mut next := s
  for inv in (c.invariants.lookup name).getD [] do
    next := next.record (inv.left :: path) inv.rel (inv.right :: path)
  let a := next.refine ⟨(c.ranges.lookup t).getD wordRange, some (f :: path)⟩
  c.expect loc s!"field {f}" a (← c.ty d)
  return c.bind next d a

def Context.binary (c : Context) (s : Facts) (loc d : String) (op : RueMachine.Op)
    (x y : String) : Derivation Facts := do
  let a ← c.value s x
  let b ← c.value s y
  let rel := comparison op
  let boolEq := rel == some .eq || rel == some .ne
  if !(boolEq && (← c.ty x) == "bool" && (← c.ty y) == "bool") then
    c.unsigned x
    c.unsigned y
  if let some r := rel then
    if (← c.ty d) != "bool" then throw s!"{loc}: comparison must produce bool"
    if !c.stable d then return s
    return {s with tests := (d, ⟨a, r, b⟩) :: s.tests}
  if (← c.ty d) != "u64" then throw s!"{loc}: arithmetic must produce u64"
  if c.noPanic then
    let some o := arithmetic op a.bounds b.bounds (s.known a b) | throw "missing arithmetic rule"
    issue loc s!"no_panic {x} {operatorText op} {y}" o
  return s

/-- OwnershipCheck already requires an exact type for a loop index, length,
indexed element, removal destination and arm binder. Numeric compatibility
alone is deliberately insufficient for a copy, call, projection or store. -/
def simple (c : Context) (s : Facts) (loc : String) (op : Instr) : Derivation Facts := do
  match op with
  | .lit d n =>
    let t ← c.ty d
    if t == "bool" && n > 1 then throw s!"{loc}: invalid boolean literal"
    let a : Operand := ⟨⟨n,n⟩, some [d]⟩
    c.expect loc d a t
    return c.bind s d a
  | .copy d x =>
    let a ← c.value s x
    c.expect loc x a (← c.ty d)
    return c.bind s d a
  | .pack d fields => c.pack s loc d fields
  | .variant d tag _ src =>
    let t ← c.ty d
    let some vs := c.sums.lookup t | throw "expected enum"
    let some (label, arg) := vs[tag]? | throw "unknown variant"
    match src, arg with
    | some x, some ty => c.expect loc s!"{t}::{label}({x})" (← c.value s x) ty
    | none, none => pure ()
    | _, _ => throw "invalid payload"
  | .project d x f => return ← c.project s loc d x f
  | .bin d k x y => return ← c.binary s loc d k x y
  | .call d f args _ =>
    let some sig := c.functions.lookup f | throw s!"unknown function {f}"
    if c.noPanic && !c.safeCallees.contains f then throw s!"{loc}: {f} may panic"
    for (p,x) in sig.params.zip args do
      c.boundary s loc x p.ty
    let result : Operand := ⟨(c.ranges.lookup sig.result).getD wordRange, some [d]⟩
    c.expect loc s!"result of {f}" result (← c.ty d)
    return c.bind s d result
  | .assign x y =>
    let t ← c.ty x
    if !c.compatible t (← c.ty y) then throw s!"{loc}: incompatible assignment to {x}"
    c.boundary s loc y t
  | .push x y | .put x _ y => c.boundary s loc y (RueWire.inner (← c.ty x))
  | .out x _ => c.unsigned x
  | .ret x => c.boundary s loc x c.result
  | .new .. | .move .. | .len .. | .read .. | .remove .. | .drop .. => pure ()
  | .loop .. | .branch .. | .scope .. | .dispatch .. => throw "expected simple instruction"
  return s

abbrev Block := Facts → String → List Instr → Derivation (Facts × Bool)

/-- Both paths contribute obligations even if one is unreachable. Only a
return on the opposite path can export a guard to the continuation. No
loop iteration exports facts to a subsequent iteration. -/
def block (c : Context) : Nat → Block
  | 0 => fun _ _ _ => throw "derivation nesting limit"
  | n+1 => fun initial path code => do
    let mut s := initial
    let mut finished := false
    for op in code, index in [:code.length] do
      let loc := s!"{path}[{index}]"
      if finished then throw s!"{loc}: unreachable instruction"
      match op with
      | .scope body =>
        let (_, exits) ← block c n s (loc ++ ".scope") body
        finished := exits
      | .loop _ _ _ body => discard <| block c n s (loc ++ ".for") body
      | .branch x yes no =>
        if (← c.ty x) != "bool" then throw s!"{loc}: expected boolean guard"
        let pos := s.assume x true
        let neg := s.assume x false
        let (_, left) ← block c n pos (loc ++ ".then") yes
        let (_, right) ← block c n neg (loc ++ ".else") no
        finished := left && right
        if left then s := neg else if right then s := pos
      | .dispatch _ arms =>
        finished := true
        for (tag, _, body) in arms do
          let (_, exits) ← block c n s s!"{loc}.case[{tag}]" body
          finished := finished && exits
      | other =>
        s ← simple c s loc other
        if let .ret _ := other then finished := true
    return (s, finished)

def binders : Instr → List String
  | .lit d _ | .new d | .copy d _ | .move d _ | .pack d _
  | .variant d _ _ _ | .project d _ _ | .len d _ | .read d _ _
  | .remove d _ _ | .bin d _ _ _ | .call d _ _ _ | .loop d _ _ _ => [d]
  | .dispatch _ arms => arms.filterMap (fun a => a.2.1)
  | .assign .. | .push .. | .put .. | .out .. | .drop .. | .scope ..
  | .branch .. | .ret .. => []

def written : Instr → Option String
  | .assign x _ => some x
  | _ => none

end RueDerive
