import RueData.Build

/-! Shape and permission checks on the formal terms. Both arms of a branch
are checked. The executable model tests numerical preconditions, postconditions
and loop invariants dynamically. This pass does not attempt the compiler's
static interval or path reasoning. -/
namespace RueData

structure Local where
  kind : Kind
  mutable : Bool := false

structure Context where
  locals : List (String × Local) := []
  bang : Bool
  console : Bool

abbrev Check := Except String

def Context.find (c : Context) (name : String) : Check Local := do
  let some slot := c.locals.lookup name | throw s!"unbound name {name}"
  return slot

def Context.bind (c : Context) (name : String) (slot : Local) : Check Context := do
  if (c.locals.lookup name).isSome then throw s!"duplicate binding {name}"
  return {c with locals := (name, slot) :: c.locals}

def Context.sequence (c : Context) (name : String) : Check Ty := do
  match (← c.find name).kind with
  | .buffer t | .slice t => return t
  | _ => throw s!"expected collection {name}"

/-- Borrowing makes the whole root read-only. A buffer can still be
indexed, counted or lent to more readers. -/
def Local.readOnly (slot : Local) : Local :=
  match slot.kind with
  | .buffer t => ⟨.slice t, false⟩
  | k => ⟨k, false⟩

def Context.restrict (c : Context) (roots : List String) : Context :=
  {c with locals := c.locals.map fun (x, slot) =>
    (x, if roots.contains x then slot.readOnly else slot)}

def Context.shared (c : Context) (name : String) : Context := c.restrict [name]

/-- Collect all loans before checking any argument. This also protects
roots borrowed by *later* siblings while checking a nested index or call. -/
def Context.reserve (c : Context) (args : List Expr) : Context :=
  c.restrict (args.filterMap Expr.borrowRoot)

def Kind.byValue : Kind → Check Ty
  | .value t => .ok t
  | _ => .error "view or buffer escaped"

def Kind.scalar : Kind → Check RueFlow.Ty
  | .value (.scalar t) => .ok t
  | _ => .error "expected scalar"

def Kind.unsigned (k : Kind) : Check RueFlow.Ty := do
  let ty ← k.scalar
  if ty == .bool then throw "expected unsigned integer"
  return ty

def expectTy (k : Kind) (t : Ty) : Check Unit := do
  if k != .value t then throw "wrong value type"

def checkOutput (c : Context) : Check Unit := do
  if !c.bang || !c.console then throw "output requires a bang and Console"

def checkBuffer (c : Context) (name : String) : Check Ty := do
  let .buffer t := (← c.find name).kind | throw s!"write to read-only {name}"
  return t

def checkStmt (infer : Context → Expr → Check Kind) (c : Context)
    (stmt : Stmt) : Check Context := do
  match stmt with
  | .bind name init =>
    let k ← infer c init
    match init with
    | .array .. | .literal .. | .buffer .. => c.bind name ⟨k, false⟩
    | _ => c.bind name ⟨.value (← k.byValue), false⟩
  | .mutable name t b init =>
    expectTy (← infer c init) (.scalar t)
    if b.lo > b.hi || b.lo > t.cap then throw "empty mutable invariant"
    c.bind name ⟨.value (.scalar t), true⟩
  | .assign name e =>
    let slot ← c.find name
    if !slot.mutable then throw s!"assignment to immutable {name}"
    if (← infer c e) != slot.kind then throw s!"assignment changes the type of {name}"
    return c
  | .loop name first stop body =>
    expectTy (← infer c first) (.scalar .u64)
    expectTy (← infer c stop) (.scalar .u64)
    let localCtx ← c.bind name {kind := .value (.scalar .u64)}
    expectTy (← infer localCtx body) (.scalar .u64)
    return c
  | .write e | .print e =>
    checkOutput c
    let _ ← (← infer c e).unsigned
    return c
  | .bytes _ =>
    checkOutput c
    return c
  | .push name e =>
    let t ← checkBuffer c name
    expectTy (← infer (c.shared name) e) t
    return c
  | .set name idx e =>
    let t ← checkBuffer c name
    expectTy (← infer (c.shared name) idx) (.scalar .u64)
    expectTy (← infer (c.shared name) e) t
    return c

/-- Only a direct argument can have a loan kind. Projected places are
checked as ordinary reads, in the context with all call loans reserved. -/
def argumentKind (infer : Context → Expr → Check Kind) (c : Context) (arg : Expr) :
    Check Kind := do
  match arg with
  | .borrow x =>
    match (← c.find x).kind with
    | .value t => return .loan t
    | .slice t | .buffer t => return .slice t
    | .loan _ => throw "loan escaped into a local"
  | .loan place =>
    if arg.borrowRoot.isNone then throw "expected a projected place"
    return .loan (← (← infer c place).byValue)
  | _ => return .value (← (← infer c arg).byValue)

def checkCall (infer : Context → Expr → Check Kind) (c : Context) (p : Program)
    (name : String) (args : List Expr) (bang console : Bool) : Check Kind := do
  let some f := getFn p name | throw s!"unknown function {name}"
  if bang != f.bang || console != f.console then throw s!"effect mismatch calling {name}"
  if (bang && !c.bang) || (console && !c.console) then throw "missing Console permission"
  if args.length != f.params.length then throw s!"wrong arity calling {name}"
  let locked := c.reserve args
  for param in f.params, arg in args do
    if param.kind != (← argumentKind infer locked arg) then
      throw s!"argument type or borrowing mode mismatch calling {name}"
  return .value f.result

def Ty.known (schema : Schema) : Ty → Check Unit
  | .scalar _ => pure ()
  | .named t => do
    if (getDecl schema t).isNone then throw s!"unknown type {t}"

def Ty.range : Ty → RueFlow.Bounds
  | .scalar t => RueFlow.domain t
  | .named _ => RueFlow.domain .u64

def Ty.checkBounds (t : Ty) (r : RueFlow.Bounds) : Check Unit := do
  if r.lo > r.hi || r.hi > t.range.hi then throw "invalid bounds"
  match t with
  | .scalar .bool | .named _ =>
    if r.lo != 0 || r.hi != t.range.hi then throw "bound requires unsigned integer"
  | _ => pure ()

def checkSchema (schema : Schema) : Check Unit := do
  let mut earlier := []
  let mut depths : List (String × Nat) := []
  for d in schema do
    if d.name.isEmpty || ["bool", "u8", "u16", "u32", "u64"].contains d.name then
      throw s!"invalid type name {d.name}"
    if (getDecl earlier d.name).isSome then throw s!"duplicate type {d.name}"
    if d.members.length < 1 || d.members.length > 16 then throw "invalid member count"
    let mut depth := 1
    let mut seen := []
    for m in d.members do
      if m.name.isEmpty || seen.contains m.name then throw s!"invalid or duplicate member {m.name}"
      seen := m.name :: seen
      match m.ty with
      | some t =>
        t.known earlier
        t.checkBounds m.bound
        if let .named name := t then
          let some child := depths.lookup name | throw "unknown member type"
          depth := max depth (child + 1)
      | none =>
        if !d.isEnum then throw "record field without type"
        if m.bound.lo != 0 || m.bound.hi != RueFlow.Ty.u64.cap then throw "bound on unit variant"
    if depth > 32 then throw "type nesting exceeds 32"
    depths := (d.name, depth) :: depths
    earlier := d :: earlier

def resolve (schema : Schema) (name : String) (isEnum : Bool) : Check Decl := do
  let some d := getDecl schema name | throw s!"undeclared type {name}"
  if d.isEnum != isEnum then throw s!"wrong constructor kind for {name}"
  return d

def memberOf (d : Decl) (name : String) : Check Member := do
  let some m := d.member name | throw s!"unknown member {d.name}.{name}"
  return m

def exhaustive (d : Decl) (arms : List Arm) : Bool :=
  d.members.all fun m => (lookupArm arms m.name).isSome

def checkArms (infer : Context → Expr → Check Kind) (c : Context) (d : Decl)
    (arms : List Arm) : Check Ty := do
  if !exhaustive d arms then throw "non-exhaustive match"
  let mut seen := []
  let mut result := none
  for .mk tag binder body in arms do
    if seen.contains tag then throw s!"duplicate match arm {tag}"
    seen := tag :: seen
    let m ← memberOf d tag
    let shared ← match m.ty, binder with
      | none, none => pure c
      | some t, some name => c.bind name {kind := .value t}
      | _, _ => throw s!"wrong binder for {tag}"
    let ty ← (← infer shared body).byValue
    if let some prev := result then
      if ty != prev then throw "inconsistent match arm result types"
    result := some ty
  let some ty := result | throw "empty match"
  return ty

def infer (p : Program) : Nat → Context → Expr → Check Kind
  | 0, _, _ => throw "typing depth exceeded"
  | fuel + 1, c, term => do
    let child := infer p fuel
    match term with
    | .number _ => return .value (.scalar .u64)
    | .boolean _ => return .value (.scalar .bool)
    | .name x => return .value (← (← c.find x).kind.byValue)
    | .cast ty x =>
      let _ ← (← child c x).unsigned
      if ty == .bool then throw "cannot convert to bool"
      return .value (.scalar ty)
    | .binary op a b =>
      let some result := op.result (← (← child c a).scalar) (← (← child c b).scalar)
        | throw "incompatible binary operands"
      return .value (.scalar result)
    | .neg e =>
      expectTy (← child c e) (.scalar .bool)
      return .value (.scalar .bool)
    | .or a b | .and a b =>
      expectTy (← child c a) (.scalar .bool)
      expectTy (← child c b) (.scalar .bool)
      return .value (.scalar .bool)
    | .choose cond yes no =>
      expectTy (← child c cond) (.scalar .bool)
      let ty ← (← child c yes).byValue
      expectTy (← child c no) ty
      return .value ty
    | .block stmts result =>
      let final ← stmts.foldlM (checkStmt child) c
      return .value (← (← child final result).byValue)
    | .call name args bang console => checkCall child c p name args bang console
    | .borrow _ | .loan _ => throw "borrow outside a direct argument"
    | .array t xs =>
      t.known p.schema
      for x in xs do expectTy (← child c x) t
      return .slice t
    | .literal _ => return .slice (.scalar .u8)
    | .buffer t =>
      t.known p.schema
      return .buffer t
    | .len name =>
      let _ ← c.sequence name
      return .value (.scalar .u64)
    | .index name i =>
      expectTy (← child (c.shared name) i) (.scalar .u64)
      return .value (← c.sequence name)
    | .count name binder pred =>
      let t ← c.sequence name
      let inner ← (c.shared name).bind binder {kind := .value t}
      expectTy (← child inner pred) (.scalar .bool)
      return .value (.scalar .u64)
    | .record name fields =>
      let d ← resolve p.schema name false
      if d.members.length != fields.length then throw "wrong field count"
      for m in d.members, field in fields do
        let some t := m.ty | throw "missing field type"
        expectTy (← child c field) t
      return .value (.named name)
    | .field base field =>
      let .named t ← (← child c base).byValue | throw "expected record"
      let m ← memberOf (← resolve p.schema t false) field
      let some ty := m.ty | throw "missing field type"
      return .value ty
    | .variant name tag payload =>
      let m ← memberOf (← resolve p.schema name true) tag
      match m.ty, payload with
      | none, none => pure ()
      | some t, some e => expectTy (← child c e) t
      | _, _ => throw s!"wrong payload for {tag}"
      return .value (.named name)
    | .cases subject name arms =>
      let d ← resolve p.schema name true
      expectTy (← child c subject) (.named name)
      return .value (← checkArms child c d arms)

def checkProgram (p : Program) : Check Unit := do
  checkSchema p.schema
  let mut seen := p.schema.map (·.name)
  for f in p.functions do
    if f.name.isEmpty || seen.contains f.name then throw s!"invalid or duplicate function {f.name}"
    seen := f.name :: seen
    -- A program entry receives only the optional borrowed stdin slice.
    -- In particular, an ordinary scalar argument cannot masquerade as a loan.
    if f.name == "main" then
      if f.result != .scalar .u64 then throw "main must return u64"
      match f.params with
      | [] | [⟨_, .slice (.scalar .u64), _⟩] => pure ()
      | _ => throw "invalid entry parameters"
    if f.bang && !f.console then throw s!"{f.name} lacks Console"
    let mut c : Context := {bang := f.bang, console := f.console}
    for x in f.params do
      match x.kind with
      | .value t | .loan t =>
        t.known p.schema
        t.checkBounds x.bound
      | .slice t =>
        t.known p.schema
        if x.bound.lo != 0 || x.bound.hi != RueFlow.Ty.u64.cap then throw "bound on slice"
      | .buffer _ => throw "inout outside this model"
      c ← c.bind x.name {kind := x.kind.localKind}
    f.result.known p.schema
    f.result.checkBounds f.post
    expectTy (← infer p 512 c f.body) f.result

end RueData
