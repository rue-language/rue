import RueFlow.Core

/-! Shape and permission checks on the formal terms. Both arms of a branch
are checked. The executable model tests numerical preconditions, postconditions
and loop invariants dynamically. This pass does not attempt the compiler's
static interval or path reasoning. -/
namespace RueFlow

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

/-- While evaluating an index, predicate or borrow's sibling arguments,
an owner can only be used through a read-only view. -/
def Context.shared (c : Context) (name : String) : Context :=
  {c with locals := c.locals.map fun (x, slot) =>
    match slot.kind with
    | .buffer t => if x == name then (x, ⟨.slice t, false⟩) else (x, slot)
    | _ => (x, slot)}

def Kind.scalar : Kind → Check Ty
  | .atom t => .ok t
  | _ => .error "expected scalar"

def Kind.unsigned (k : Kind) : Check Ty := do
  let ty ← k.scalar
  if ty == .bool then throw "expected unsigned integer"
  return ty

def expectTy (k : Kind) (t : Ty) : Check Unit := do
  if k != .atom t then throw "wrong scalar type"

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
    | _ => c.bind name ⟨.atom (← k.scalar), false⟩
  | .mutable name t b init =>
    expectTy (← infer c init) t
    if b.lo > b.hi || b.lo > t.cap then throw "empty mutable invariant"
    c.bind name ⟨.atom t, true⟩
  | .assign name e =>
    let slot ← c.find name
    if !slot.mutable then throw s!"assignment to immutable {name}"
    if (← infer c e) != slot.kind then throw s!"assignment changes the type of {name}"
    return c
  | .loop name first stop body =>
    expectTy (← infer c first) .u64
    expectTy (← infer c stop) .u64
    let localCtx ← c.bind name {kind := .atom .u64}
    expectTy (← infer localCtx body) .u64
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
    expectTy (← infer (c.shared name) idx) .u64
    expectTy (← infer (c.shared name) e) t
    return c

def checkCall (infer : Context → Expr → Check Kind) (c : Context) (p : Program)
    (name : String) (args : List Expr) (bang console : Bool) : Check Kind := do
  let some f := getFn p name | throw s!"unknown function {name}"
  if bang != f.bang || console != f.console then throw s!"effect mismatch calling {name}"
  if (bang && !c.bang) || (console && !c.console) then throw "missing Console permission"
  if args.length != f.params.length then throw s!"wrong arity calling {name}"
  let mut locked := c
  for arg in args do
    if let .borrow x := arg then locked := locked.shared x
  for param in f.params, arg in args do
    if param.kind != (← infer locked arg) then throw s!"argument type mismatch calling {name}"
    if let .slice _ := param.kind then
      let .borrow _ := arg | throw "expected explicit borrow"
  return .atom f.result

def infer (p : Program) : Nat → Context → Expr → Check Kind
  | 0, _, _ => throw "typing depth exceeded"
  | fuel + 1, c, term => do
    let child := infer p fuel
    match term with
    | .number _ => return .atom .u64
    | .boolean _ => return .atom .bool
    | .name x => return .atom (← (← c.find x).kind.scalar)
    | .cast ty x =>
      let _ ← (← child c x).unsigned
      if ty == .bool then throw "cannot convert to bool"
      return .atom ty
    | .binary op a b =>
      let some result := op.result (← (← child c a).scalar) (← (← child c b).scalar)
        | throw "incompatible binary operands"
      return .atom result
    | .neg e =>
      expectTy (← child c e) .bool
      return .atom .bool
    | .or a b | .and a b =>
      expectTy (← child c a) .bool
      expectTy (← child c b) .bool
      return .atom .bool
    | .choose cond yes no =>
      expectTy (← child c cond) .bool
      let ty ← (← child c yes).scalar
      expectTy (← child c no) ty
      return .atom ty
    | .block stmts result =>
      let final ← stmts.foldlM (checkStmt child) c
      return .atom (← (← child final result).scalar)
    | .call name args bang console => checkCall child c p name args bang console
    | .borrow name => return .slice (← c.sequence name)
    | .array t xs =>
      for x in xs do expectTy (← child c x) t
      return .slice t
    | .literal _ => return .slice .u8
    | .buffer t => return .buffer t
    | .len name =>
      let _ ← c.sequence name
      return .atom .u64
    | .index name i =>
      expectTy (← child (c.shared name) i) .u64
      return .atom (← c.sequence name)
    | .count name binder pred =>
      let t ← c.sequence name
      let inner ← (c.shared name).bind binder {kind := .atom t}
      expectTy (← child inner pred) .bool
      return .atom .u64

def checkProgram (p : Program) : Check Unit := do
  let mut seen := []
  for f in p do
    if seen.contains f.name then throw s!"duplicate function {f.name}"
    seen := f.name :: seen
    if f.bang && !f.console then throw s!"{f.name} lacks Console"
    let mut c : Context := {bang := f.bang, console := f.console}
    for x in f.params do
      if let .atom t := x.kind then
        if x.bound.lo > t.cap then throw "empty parameter domain"
      c ← c.bind x.name {kind := x.kind}
    if f.post.lo > f.result.cap then throw "empty result interval"
    expectTy (← infer p 512 c f.body) f.result

end RueFlow
