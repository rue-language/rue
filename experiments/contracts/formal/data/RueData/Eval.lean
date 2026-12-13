import RueData.Build

/-! A failing evaluation keeps the prefix of bytes already emitted. Names
identify storage locations because live bindings cannot be shadowed. Local
scopes drop bindings introduced inside the scope, preserving writes to older
cells. Calls provide fresh local environments and share only output and fuel. -/

namespace RueData
open RueFlow (Fault Scalar checked truth convert binary)

abbrev Store := List (String × Cell)

structure State where
  locals : Store := []
  output : Array UInt8 := #[]
  fuel : Nat := 200000

abbrev Run := EStateM Fault State

def liftResult {α : Type} : Except Fault α → Run α
  | .error err => throw err
  | .ok v => pure v

def tick : Run Unit := do
  let s ← get
  match s.fuel with
  | 0 => throw .budget
  | n + 1 => set { s with fuel := n }

def readCell (name : String) : Run Cell := do
  let some c := (← get).locals.lookup name | throw .type
  return c

def declare (name : String) (c : Cell) : Run Unit := do
  if ((← get).locals.lookup name).isSome then throw .type
  modify fun s => {s with locals := (name,c) :: s.locals}

def replace (name : String) (c : Cell) : Store → Store
  | [] => []
  | (n,v) :: xs => if name == n then (n,c) :: xs else (n,v) :: replace name c xs

def save (name : String) (c : Cell) : Run Unit :=
  modify fun s => {s with locals := replace name c s.locals}

def scope {α : Type} (action : Run α) : Run α := do
  let start := (← get).locals.length
  let r ← action
  modify fun s => {s with locals := s.locals.drop (s.locals.length - start)}
  return r

def Datum.atom (v : Scalar) : Datum := .value (.atom v)

def asValue : Datum → Run Value
  | .value x => pure x
  | _ => throw .type

def asScalar : Datum → Run Scalar
  | .value (.atom x) => pure x
  | _ => throw .type

def asBool (v : Datum) : Run Bool := do
  let x ← asScalar v
  if x.ty != .bool then throw .type
  return x.n == 1

def asIndex (v : Datum) : Run Nat := do
  let x ← asScalar v
  if x.ty != .u64 then throw .type
  return x.n

def sequenceAt (name : String) : Run (Ty × Array Value) := do
  let .seq ty _ xs := (← readCell name).val | throw .type
  return (ty, xs)

def updateBuffer (name : String) (index : Option Nat) (x : Value) : Run Unit := do
  let .seq ty true xs := (← readCell name).val | throw .type
  if x.ty != ty then throw .type
  let next ← match index with
    | none => pure (xs.push x)
    | some i => do
      if i ≥ xs.size then throw .index
      pure (xs.setIfInBounds i x)
  save name {val := .seq ty true next}

def asByte (b : UInt8) : Value := .atom ⟨.u8, b.toNat, Nat.le_of_lt_succ b.toBitVec.isLt⟩

def emit (bytes : Array UInt8) : Run Unit :=
  modify fun s => {s with output := s.output ++ bytes}

def emitByte (x : Scalar) : Run Unit := do
  if x.ty == .bool then throw .type
  if x.n > 255 then throw .byte
  emit #[UInt8.ofNat x.n]

/-- Run a half-open range without allocating its indices. A failed body
stops the loop. The endpoints are already values and cannot change here. -/
def iterate (body : Nat → Run Unit) (start : Nat) : Nat → Run Unit
  | 0 => pure ()
  | left + 1 => do
    body start
    iterate body (start + 1) left

def loop (body : Nat → Run Unit) (first stop : Nat) : Run Unit :=
  iterate body first (stop - first)

/-- A run action, unlike its result, can be passed before it executes.
This distinction is observable for both traps and output. -/
def logical (isOr : Bool) (a b : Run Datum) : Run Datum := do
  let p ← asBool (← a)
  if p == isOr then return .atom (truth p)
  return .atom (truth (← asBool (← b)))

def enter (params : List Param) (args : List Datum) : Run Unit := do
  if params.length != args.length then throw .type
  for param in params, arg in args do
    if arg.kind != param.kind.localKind then throw .type
    if let .value (.atom x) := arg then
      if acceptsScalar param.bound x != true then throw .precondition
    declare param.name {val := arg}

def invoke (evalBody : Expr → Run Datum) (f : Fn) (args : List Datum) : Run Datum := do
  let old := (← get).locals
  modify fun s => {s with locals := []}
  enter f.params args
  let result ← asValue (← evalBody f.body)
  if result.ty != f.result then throw .type
  if let .atom x := result then
    if acceptsScalar f.post x != true then throw .postcondition
  modify fun s => {s with locals := old}
  return .value result

def executeStmt (eval : Expr → Run Datum) (stmt : Stmt) : Run Unit := do
  tick
  match stmt with
  | .bind name init =>
    let x ← eval init
    declare name {val := x}
  | .mutable name ty b init =>
    let x ← asScalar (← eval init)
    if x.ty != ty then throw .type
    let c ← liftResult (assign ⟨.atom x, some b⟩ x)
    declare name c
  | .assign name e =>
    let x ← asScalar (← eval e)
    let old ← readCell name
    let c ← liftResult (assign old x)
    save name c
  | .loop name firstExpr stopExpr body =>
    let first ← asIndex (← eval firstExpr)
    let stop ← asIndex (← eval stopExpr)
    loop (fun i => scope do
      let index ← liftResult (checked .u64 i)
      declare name {val := .atom index}
      let _ ← eval body) first stop
  | .write e => emitByte (← asScalar (← eval e))
  | .print e =>
    let x ← asScalar (← eval e)
    if x.ty == .bool then throw .type
    emit (toString x.n ++ "\n").toUTF8.data
  | .bytes xs => emit xs.toArray
  | .push name e => updateBuffer name none (← asValue (← eval e))
  | .set name idx e =>
    let i ← asIndex (← eval idx)
    let x ← asValue (← eval e)
    updateBuffer name (some i) x

/-- The checked source excludes writes to reserved roots during a call.
Therefore a mathematical value suffices to interpret the loan. Its place is
read at this argument's turn, with all effects of the index evaluated once. -/
def evalArgument (child : Expr → Run Datum) (arg : Expr) : Run Datum := do
  match arg with
  | .borrow x =>
    tick
    match (← readCell x).val with
    | .value v => return .value v
    | .seq t _ xs => return .seq t false xs
  | .loan place =>
    tick
    if arg.borrowRoot.isNone then throw .type
    child place
  | _ => child arg

/-- Depth bounds call nesting as well as expression nesting. State.fuel
bounds the total amount of work, independently of the depth bound. -/
def eval (p : Program) : Nat → Expr → Run Datum
  | 0, _ => throw .budget
  | depth + 1, expr => do
    tick
    let child := eval p depth
    match expr with
    | .number n => return .atom (← liftResult (checked .u64 n))
    | .boolean b => return .atom (truth b)
    | .name name => return .value (← asValue (← readCell name).val)
    | .cast ty e =>
      let x ← asScalar (← child e)
      return .atom (← liftResult (convert ty x))
    | .binary op a b =>
      let left ← asScalar (← child a)
      let right ← asScalar (← child b)
      return .atom (← liftResult (binary op left right))
    | .neg e => return .atom (truth (!(← asBool (← child e))))
    | .and a b => logical false (child a) (child b)
    | .or a b => logical true (child a) (child b)
    | .choose condition yes no =>
      if ← asBool (← child condition) then child yes else child no
    | .block stmts result =>
      scope do
        for stmt in stmts do executeStmt child stmt
        child result
    | .call name args bang console =>
      let some f := getFn p name | throw .type
      if bang != f.bang || console != f.console then throw .type
      let values ← args.mapM (evalArgument child)
      invoke child f values
    | .borrow _ | .loan _ => throw .type
    | .array ty items =>
      let mut xs := #[]
      for item in items do
        let x ← asValue (← child item)
        if x.ty != ty then throw .type
        xs := xs.push x
      return .seq ty false xs
    | .literal bytes => return .seq (.scalar .u8) false (bytes.map asByte).toArray
    | .buffer ty => return .seq ty true #[]
    | .len name => return .atom (← liftResult (checked .u64 (← sequenceAt name).2.size))
    | .index name index =>
      let (_, xs) ← sequenceAt name
      let i ← asIndex (← child index)
      let some x := xs[i]? | throw .index
      return .value x
    | .count name binder predicate =>
      let (_, xs) ← sequenceAt name
      let mut n := 0
      for x in xs do
        let yes ← scope do
          declare binder {val := .value x}
          asBool (← child predicate)
        if yes then n := n + 1
      return .atom (← liftResult (checked .u64 n))
    | .record name fields =>
      let values ← fields.mapM (fun e => do asValue (← child e))
      return .value (← liftResult (makeRecord p.schema name values))
    | .field base field =>
      let record ← asValue (← child base)
      return .value (← liftResult (project p.schema record field))
    | .variant name tag payload =>
      let data ← payload.mapM (fun e => do asValue (← child e))
      return .value (← liftResult (makeVariant p.schema name tag data))
    | .cases subject name arms =>
      let .variant actual tag payload ← asValue (← child subject) | throw .type
      if actual != name then throw .type
      let some (.mk _ binder rhs) := lookupArm arms tag | throw .type
      scope do
        match binder, payload with
        | some x, some v => declare x {val := .value v}
        | none, none => pure ()
        | _, _ => throw .type
        child rhs

def run (p : Program) (entry : Fn) (args : List Datum) : EStateM.Result Fault State Datum :=
  invoke (eval p 512) entry args {}

end RueData
