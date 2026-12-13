import Std

/-! Executable dynamic semantics of Rue's structured ownership experiment.

This machine starts at a typed instruction tree with explicit cleanup. Locals
are distinct within a function. A buffer pairs its logical allocation ID
with a persistent array of values. The heap tracks each ID's liveness.
Loans see snapshots of these arrays. The separate static checks invalidate
a loan before any subsequent use can observe stale contents. A trap retains
earlier output and releases and does not unwind. Resource exhaustion is a
different outcome. -/
namespace RueMachine

inductive Value where
  | atom (n : Nat)
  | buffer (id : Nat) (xs : Array Value)
  | input (xs : Array Value)
  | record (fields : List (String × Value))
  | variant (tag : Nat) (owned : Bool) (payload : Option Value)
  deriving Repr

mutual
  /-- Resources of a value in declaration order, recursively. -/
  def Value.ids : Value → List Nat
    | .atom _ | .input _ => []
    | .buffer id xs => id :: elementIds xs.toList
    | .record fs => fieldIds fs
    | .variant _ _ none => []
    | .variant _ _ (some v) => v.ids
  def fieldIds : List (String × Value) → List Nat
    | [] => []
    | (_,v) :: rest => v.ids ++ fieldIds rest
  def elementIds : List Value → List Nat
    | [] => []
    | v :: rest => v.ids ++ elementIds rest
end

/- A nullary variant can still be affine. Its declaration determines
transfer, while only its active payload contributes allocation IDs.
This propagates through records containing such values. -/
mutual
  def Value.affine : Value → Bool
    | .atom _ | .input _ => false
    | .buffer .. => true
    | .record fs => fieldsAffine fs
    | .variant _ owned none => owned
    | .variant _ owned (some v) => owned || v.affine
  def fieldsAffine : List (String × Value) → Bool
    | [] => false
    | (_,v) :: rest => v.affine || fieldsAffine rest
end

mutual
  theorem Value.plain_empty (v : Value) (plain : v.affine = false) : v.ids = [] := by
    cases v with
    | buffer => simp [Value.affine] at plain
    | record fs => exact fields_plain_empty fs plain
    | variant tag owned payload =>
      cases payload with
      | none => rfl
      | some u =>
        rw [Value.affine, Bool.or_eq_false_iff] at plain
        exact u.plain_empty plain.2
    | _ => rfl
  theorem fields_plain_empty (fs : List (String × Value)) (plain : fieldsAffine fs = false) :
      fieldIds fs = [] := by
    cases fs with
    | nil => rfl
    | cons pair rest =>
      obtain ⟨_,v⟩ := pair
      rw [fieldsAffine, Bool.or_eq_false_iff] at plain
      rw [fieldIds, v.plain_empty plain.1, fields_plain_empty rest plain.2, List.nil_append]
end

theorem Value.affine_of_ids {v : Value} (h : v.ids ≠ []) : v.affine = true := by
  cases hp : v.affine with
  | false => exact False.elim (h (v.plain_empty hp))
  | true => rfl

inductive Op where
  | add | sub | mul | div | rem | lt | le | gt | ge | eq | ne
  deriving Repr

inductive Instr where
  | lit (d : String) (n : Nat)
  | new (d : String)
  | copy (d x : String)
  | move (d x : String)
  | pack (d : String) (fields : List (String × String))
  | variant (d : String) (tag : Nat) (owned : Bool) (src : Option String)
  | dispatch (x : String) (arms : List (Nat × Option String × List Instr))
  | project (d x field : String)
  | len (d x : String)
  | read (d x i : String)
  | remove (d x i : String)
  | bin (d : String) (op : Op) (x y : String)
  | call (d f : String) (args : List String) (cap : Option String := none)
  | assign (x y : String)
  | push (x y : String)
  | put (x i y : String)
  | out (x cap : String)
  | drop (x : String)
  | scope (body : List Instr)
  | branch (x : String) (yes no : List Instr)
  | loop (i lo hi : String) (body : List Instr)
  | ret (x : String)
  deriving Repr

structure Param where
  borrow : Bool
  name : String
  deriving Repr

structure Fn where
  params : List Param
  body : List Instr
  deriving Repr

abbrev Program := List (String × Fn)

structure Cell where
  val : Value
  borrowed : Bool := false
  deriving Repr

abbrev Store := List (String × Cell)

structure State where
  locals : Store := []
  -- Allocating always appends. A released slot cannot alias a later buffer.
  heap : Array Bool := #[]
  output : Array Nat := #[]
  drops : Array Nat := #[]
  fuel : Nat := 2000000
  deriving Repr

inductive Fault where
  | trap
  | budget
  | invalid (reason : String)
  deriving Repr

abbrev Run := EStateM Fault State
abbrev Block := List Instr → Run (Option Value)

def tick : Run Unit := do
  let s ← get
  match s.fuel with
  | 0 => throw .budget
  | n+1 => set {s with fuel := n}

def lookup (x : String) : Run Cell := do
  let some c := (← get).locals.lookup x | throw (.invalid s!"dead or unbound local {x}")
  return c

def erase (x : String) (ls : Store) : Store := ls.filter (fun kv => kv.1 != x)

def save (d : String) (v : Value) (borrowed := false) : Run Unit :=
  modify fun s => {s with locals := (d, ⟨v, borrowed⟩) :: erase d s.locals}

def atom (x : String) : Run Nat := do
  let .atom n := (← lookup x).val | throw (.invalid "expected scalar")
  return n

/-- Value contexts transfer affine values and snapshot plain values.
Borrowing a scalar permits returning a copy of it. -/
def consume (x : String) : Run Value := do
  let c ← lookup x
  if c.val.affine then
    if c.borrowed then throw (.invalid s!"consumed loan {x}")
    modify fun s => {s with locals := erase x s.locals}
  return c.val

def allocate (d : String) : Run Unit := do
  let s ← get
  let id := s.heap.size
  set {s with heap := s.heap.push true}
  save d (.buffer id #[])

def live (id : Nat) : Run Unit := do
  let some true := (← get).heap[id]? | throw (.invalid "buffer is not live")

def release (id : Nat) : Run Unit := do
  let _ ← live id
  modify fun s => {s with heap := s.heap.setIfInBounds id false, drops := s.drops.push id}

def releaseAll : List Nat → Run Unit
  | [] => pure ()
  | id :: rest => do
    release id
    releaseAll rest

def dropValue (v : Value) : Run Unit := releaseAll v.ids.reverse

def contents (x : String) : Run (Array Value) := do
  match (← lookup x).val with
  | .input xs => return xs
  | .buffer id xs => live id; return xs
  | _ => throw (.invalid "expected collection")

def writable (x : String) : Run (Nat × Array Value) := do
  let ⟨.buffer id xs, false⟩ ← lookup x | throw (.invalid "expected mutable buffer")
  live id
  return (id, xs)

/-- Equivalent to saving the updated buffer in one step. Erase the old
binding first so Lean can reuse an unshared array during execution. -/
def updateBuffer (x : String) (id : Nat) (xs : Array Value)
    (f : Array Value → Array Value) : Run Unit := do
  modify fun s => {s with locals := erase x s.locals}
  modify fun s => {s with locals := (x, ⟨.buffer id (f xs), false⟩) :: s.locals}

def appendElement (x y : String) : Run Unit := do
  let (id, xs) ← writable x
  let v ← consume y
  updateBuffer x id xs (·.push v)

/-- Only an in-bounds replacement destroys the old subtree. -/
def replaceElement (x : String) (i : Nat) (y : String) : Run Unit := do
  let (id, xs) ← writable x
  let some old := xs[i]? | throw .trap
  let v ← consume y
  dropValue old
  updateBuffer x id xs (·.setIfInBounds i v)

/-- Extraction transfers the selected element and preserves sibling order.
The selected element is now owned by the destination, even if it contains
its own buffers. Nothing is released at this point. -/
def removeElement (d x : String) (i : Nat) : Run Unit := do
  let (id, xs) ← writable x
  let some old := xs[i]? | throw .trap
  updateBuffer x id xs (·.eraseIdxIfInBounds i)
  save d old

def maxWord := 18446744073709551615

def checked (n : Nat) : Run Nat := if n ≤ maxWord then pure n else throw .trap

def bit (b : Bool) : Run Nat := pure (if b then 1 else 0)

def binary (op : Op) (a b : Nat) : Run Nat :=
  match op with
  | .add => checked (a+b)
  | .sub => if b ≤ a then pure (a-b) else throw .trap
  | .mul => checked (a*b)
  | .div => if b = 0 then throw .trap else pure (a/b)
  | .rem => if b = 0 then throw .trap else pure (a%b)
  | .lt => bit (a < b)
  | .le => bit (a ≤ b)
  | .gt => bit (a > b)
  | .ge => bit (a ≥ b)
  | .eq => bit (a == b)
  | .ne => bit (a != b)

/-- The loop bounds are values before the first iteration. Every iteration
costs fuel even if its body is empty. A return exits every enclosing block. -/
def iterate (body : Nat → Run (Option Value)) (start : Nat) : Nat → Run (Option Value)
  | 0 => pure none
  | count + 1 => do
    tick
    if let some v ← body start then return some v
    iterate body (start + 1) count

def enter (f : Fn) (args : List String) : Run Store := do
  if f.params.length != args.length then throw (.invalid "arity mismatch")
  let cells ← (f.params.zip args).mapM fun (param, x) => do
    let v ← if param.borrow then do pure (← lookup x).val else consume x
    pure (param.name, Cell.mk v param.borrow)
  -- Save the caller only after the argument transfers.
  let old := (← get).locals
  modify fun s => {s with locals := cells}
  return old

def invoke (child : Block) (f : Fn) (args : List String) : Run Value := do
  let old ← enter f args
  let some result ← child f.body | throw (.invalid "missing return")
  modify fun s => {s with locals := old}
  return result

def step (p : Program) (child : Block) (op : Instr) : Run (Option Value) := do
  tick
  match op with
  | .lit d n => save d (.atom (← checked n))
  | .new d => allocate d
  | .copy d x =>
    let v := (← lookup x).val
    save d v v.affine
  | .move d x => save d (← consume x)
  | .pack d fs =>
    let values ← fs.mapM fun (field, x) => do pure (field, ← consume x)
    save d (.record values)
  | .variant d tag owned src =>
    match src with
    | some x => save d (.variant tag owned (some (← consume x)))
    | none => save d (.variant tag owned none)
  | .dispatch x arms =>
    let .variant tag _ payload ← consume x | throw (.invalid "expected enum")
    let some (binder, body) := arms.lookup tag | throw (.invalid "uncovered tag")
    match payload, binder with
    | some v, some d => save d v
    | none, none => pure ()
    | _, _ => throw (.invalid "wrong binder for payload")
    return ← child body
  | .project d x field =>
    let .record fs := (← lookup x).val | throw (.invalid "expected record")
    let some v := fs.lookup field | throw (.invalid "unknown field")
    save d v v.affine
  | .len d x => save d (.atom (← contents x).size)
  | .read d x i =>
    let some v := (← contents x)[← atom i]? | throw .trap
    save d v v.affine
  | .remove d x i => removeElement d x (← atom i)
  | .bin d k x y => save d (.atom (← binary k (← atom x) (← atom y)))
  | .call d name args _ =>
    let some f := p.lookup name | throw (.invalid "unknown function")
    save d (← invoke child f args)
  | .assign x y => save x (.atom (← atom y))
  | .push x y => appendElement x y
  | .put x i y => replaceElement x (← atom i) y
  | .out x _ =>
    let n ← atom x
    modify fun s => {s with output := s.output.push n}
  | .drop x => dropValue (← consume x)
  | .scope body => return ← child body
  | .branch x yes no => return ← child (if (← atom x) == 0 then no else yes)
  | .loop i lo hi body =>
    let start ← atom lo
    let stop ← atom hi
    return ← iterate (fun n => do save i (.atom n); child body) start (stop-start)
  | .ret x => return some (← consume x)
  return none

def sequence (one : Instr → Run (Option Value)) : Block
  | [] => pure none
  | op :: rest => do
    if let some v ← one op then return some v
    sequence one rest

def eval (p : Program) : Nat → Block
  | 0 => fun _ => throw .budget
  | n+1 => sequence (step p (eval p n))

def run (p : Program) (entry : String) (input : Array Nat) : Run Nat := do
  let some f := p.lookup entry | throw (.invalid "unknown entry")
  let args ← match f.params with
    | [] => pure []
    | [⟨true,x⟩] => do save x (.input (input.map Value.atom)) true; pure [x]
    | _ => throw (.invalid "bad entry parameters")
  let .atom n ← invoke (eval p 256) f args | throw (.invalid "expected scalar result")
  return n

def freed (s : State) (id : Nat) : State :=
  {s with heap := s.heap.setIfInBounds id false, drops := s.drops.push id}

theorem release_result {s t : State} {id : Nat}
    (ok : release id s = .ok () t) :
    s.heap[id]? = some true ∧ t = freed s id := by
  simp only [release, live, Bind.bind, EStateM.bind, Pure.pure,
    get, getThe, MonadStateOf.get, EStateM.get, modify, modifyGet, MonadStateOf.modifyGet,
    EStateM.modifyGet, throw, throwThe, MonadExceptOf.throw] at ok
  cases e : s.heap[id]? with
  | none => simp [e, EStateM.throw] at ok
  | some v =>
    cases v with
    | false => simp [e, EStateM.throw] at ok
    | true =>
      simp [e, EStateM.pure] at ok
      exact ⟨rfl, ok.symm⟩

theorem freed_at {s : State} {id : Nat}
    (h : s.heap[id]? = some true) : (freed s id).heap[id]? = some false := by
  have hi := (Array.getElem?_eq_some_iff.mp h).choose
  simp [freed, hi]

/-- An already released identity cannot be released again. -/
theorem release_twice {s t : State} {id : Nat} (h : release id s = .ok () t) :
    release id t = .error (.invalid "buffer is not live") t := by
  obtain ⟨liveAt, rfl⟩ := release_result h
  simp [release, live, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get,
    EStateM.get, throw, throwThe, MonadExceptOf.throw, EStateM.throw, freed_at liveAt]

/-- The release trace is exact. All children of the aggregate were distinct
and live, all other slots are untouched, and cleanup itself emits no I/O. -/
structure Released (s t : State) (ids : List Nat) : Prop where
  distinct : ids.Nodup
  existed : ∀ id ∈ ids, s.heap[id]? = some true
  heap : ∀ i, t.heap[i]? = if i ∈ ids then some false else s.heap[i]?
  trace : t.drops.toList = s.drops.toList ++ ids
  output : t.output = s.output
  locals : t.locals = s.locals

theorem releaseAll_effect {s t : State} {ids : List Nat}
    (ok : releaseAll ids s = .ok () t) : Released s t ids := by
  induction ids generalizing s with
  | nil =>
    change EStateM.Result.ok () s = _ at ok
    cases ok
    constructor <;> simp
  | cons id ids ih =>
    simp only [releaseAll, Bind.bind, EStateM.bind] at ok
    cases h : release id s with
    | error => simp [h] at ok
    | ok u a =>
      simp only [h] at ok
      obtain ⟨liveAt, rfl⟩ := release_result h
      have tail := ih ok
      have fresh : id ∉ ids := by
        intro bad
        have hnone := tail.existed id bad
        rw [freed_at liveAt] at hnone
        cases hnone
      refine ⟨List.nodup_cons.mpr ⟨fresh, tail.distinct⟩, ?_, ?_, ?_, tail.output, tail.locals⟩
      · intro i hi
        rcases List.mem_cons.mp hi with rfl | hmem
        · exact liveAt
        · have hne : id ≠ i := fun e => fresh (e ▸ hmem)
          simpa [freed, Array.getElem?_setIfInBounds_ne hne] using tail.existed i hmem
      · intro i
        rw [tail.heap]
        by_cases hmem : i ∈ ids
        · simp [hmem]
        by_cases e : id = i
        · subst i
          simp [fresh, freed_at liveAt]
        · simp [hmem, Ne.symm e, freed, Array.getElem?_setIfInBounds_ne e]
      · simp [tail.trace, freed]

/-- Applies to arbitrarily nested aggregates in the interpreter. This
postcondition is conditional on success. It does not prove that the
compiler inserted every necessary cleanup or that every program returns. -/
theorem drop_effect {s t : State} {v : Value}
    (ok : dropValue v s = .ok () t) : Released s t v.ids.reverse :=
  releaseAll_effect ok

/-- Every successful allocation creates a new identity, even when the
heap contains previously released slots. All prior slots are preserved. -/
theorem allocate_fresh (s : State) (d : String) :
    ∃ t, allocate d s = .ok () t ∧ t.locals.lookup d = some ⟨.buffer s.heap.size #[],false⟩ ∧
      t.heap.size = s.heap.size + 1 ∧ t.heap[s.heap.size]? = some true ∧
      (∀ i, i < s.heap.size → t.heap[i]? = s.heap[i]?) ∧ t.drops = s.drops := by
  refine ⟨{s with
    heap := s.heap.push true
    locals := (d, ⟨.buffer s.heap.size #[],false⟩) :: erase d s.locals},
    rfl, List.lookup_cons_self, by simp, by simp, ?_, rfl⟩
  intro i hi
  simp [Array.getElem?_push, hi, Nat.ne_of_lt hi]

theorem release_ready {s : State} {id : Nat}
    (h : s.heap[id]? = some true) : release id s = .ok () (freed s id) := by
  simp only [release, live, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure,
    get, getThe, MonadStateOf.get, EStateM.get, h]
  rfl

theorem releaseAll_ready {s : State} {ids : List Nat} (unique : ids.Nodup)
    (ready : ∀ id ∈ ids, s.heap[id]? = some true) :
    ∃ t, releaseAll ids s = .ok () t := by
  induction ids generalizing s with
  | nil => exact ⟨s, rfl⟩
  | cons id ids ih =>
    obtain ⟨fresh, uniq⟩ := List.nodup_cons.mp unique
    have first := ready id (by simp)
    have others : ∀ i ∈ ids, (freed s id).heap[i]? = some true := by
      intro i hi
      have hne : id ≠ i := fun e => fresh (e ▸ hi)
      simpa [freed, Array.getElem?_setIfInBounds_ne hne] using ready i (List.mem_cons_of_mem _ hi)
    obtain ⟨t, ht⟩ := ih uniq others
    exact ⟨t, by simp only [releaseAll, Bind.bind, EStateM.bind, release_ready first, ht]⟩

/-- Dropping a value succeeds exactly when it contains a distinct set of
live resources. This ranges over all heap states and arbitrary nesting of records and buffers. -/
theorem drop_iff (s : State) (v : Value) :
    (∃ t, dropValue v s = .ok () t) ↔
      v.ids.Nodup ∧ (∀ id ∈ v.ids, s.heap[id]? = some true) := by
  constructor
  · rintro ⟨_, h⟩
    have result := drop_effect h
    exact ⟨(List.reverse_perm _).nodup_iff.mp result.distinct, by simpa using result.existed⟩
  · rintro ⟨unique, ready⟩
    exact releaseAll_ready ((List.reverse_perm _).nodup_iff.mpr unique) (by simpa using ready)

theorem lookup_erased (x : String) (locals : Store) : (erase x locals).lookup x = none := by
  simp [erase]
  grind

def moved (s : State) (x d : String) (v : Value) : State :=
  {s with locals := (d, ⟨v,false⟩) :: erase d (erase x s.locals)}

theorem consume_affine {s : State} {x : String} {v : Value}
    (found : s.locals.lookup x = some ⟨v,false⟩) (owned : v.affine = true) :
    consume x s = .ok v {s with locals := erase x s.locals} := by
  simp [consume, lookup, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, get, getThe,
    MonadStateOf.get, EStateM.get, modify, modifyGet, MonadStateOf.modifyGet,
    EStateM.modifyGet, found, owned]

theorem moved_no_source {x d : String} (fresh : x ≠ d) (s : State) (v : Value) :
    (moved s x d v).locals.lookup x = none := by
  have h : erase d (erase x s.locals) = erase x (erase d s.locals) := by
    simp [erase, List.filter_filter, Bool.and_comm]
  simp [moved, List.lookup_cons, beq_eq_false_iff_ne.mpr fresh, h, lookup_erased]

/-- A successful whole-value transfer preserves every heap identity,
updates the destination and makes the source inaccessible. -/
theorem move_effect (p : Program) (child : Block) (s : State) (x d : String) (v : Value)
    (found : s.locals.lookup x = some ⟨v, false⟩) (owner : v.ids ≠ [])
    (fresh : x ≠ d) :
    step p child (.move d x) {s with fuel := s.fuel + 1} = .ok none (moved s x d v) ∧
    (moved s x d v).locals.lookup d = some ⟨v,false⟩ ∧
    (moved s x d v).locals.lookup x = none := by
  refine ⟨?_, List.lookup_cons_self, moved_no_source fresh s v⟩
  simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get,
    EStateM.get, set, MonadStateOf.set, EStateM.set,
    consume_affine found (Value.affine_of_ids owner)]
  rfl

/-- A return in a branch or a loop body skips the remaining instructions
of the block. In particular they cannot emit output or run cleanup twice. -/
theorem return_skips {one : Instr → Run (Option Value)} {op : Instr} {s t : State}
    {v : Value} (suffix : List Instr) (exit : one op s = .ok (some v) t) :
    sequence one (op :: suffix) s = .ok (some v) t := by
  simp [sequence, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, exit]

end RueMachine
