import PhaseOne.Machine

/-!
A fallible depth-first copy. The output is a packed preorder tree. Two
child bits distinguish a left-only parent from a right-only parent.
A slot is initially raw. Only successful initialization creates a live
owner. The failing initializer's effects persist. Unwind frees any raw
slot, then destroys live owners individually under the same depth limit.

The oracle recurs on subtrees, with one enclosing cleanup per scope.
The machine instead carries pending visits on an ordinary worklist and
the initialized prefix in one linear builder. Both are passed on back
edges. Neither the oracle nor a recursive visitor is an instruction.
-/
namespace PhaseOne.Tree

inductive Stop where
  | error (code : Nat)
  | cancelled
  deriving Repr, DecidableEq

structure Init where
  effects : List Nat
  result : Except Stop Nat
  deriving Repr

inductive Input where
  | empty
  | node (init : Init) (left right : Input)
  deriving Repr

def present : Input → Bool
  | .empty => false
  | .node .. => true

structure Budget where
  slots : Nat
  frames : Nat
  deriving Repr, DecidableEq

def need : Input → Budget
  | .empty => ⟨0, 0⟩
  | .node _ l r =>
    let a := need l
    let b := need r
    ⟨a.slots + b.slots + 1, max a.frames b.frames + 1⟩

structure Cell where
  slot : Nat
  depth : Nat
  payload : Nat
  left : Bool
  right : Bool
  deriving Repr, DecidableEq

inductive Cause where
  | stack
  | allocation
  | init (reason : Stop)
  deriving Repr, DecidableEq

structure Failure where
  cause : Cause
  slot : Nat
  depth : Nat
  deriving Repr, DecidableEq

inductive Event where
  | reserve (slot : Nat)
  | effect (value : Nat)
  | acquire (slot payload : Nat)
  | stop (failure : Failure)
  | freeRaw (slot : Nat)
  | release (slot : Nat)
  deriving Repr, DecidableEq

def drops (cs : List Cell) : List Event := cs.map fun c => .release c.slot

inductive Result where
  | ready (cs : List Cell)
  | stopped (failure : Failure)
  deriving Repr, DecidableEq

structure Observation where
  result : Result
  events : List Event
  deriving Repr, DecidableEq

/-- An independent recursive specification. A completed left child
must be destroyed if the right child fails. -/
def copy (b : Budget) (t : Input) (slot depth : Nat := 0) : Observation :=
  match t with
  | .empty => ⟨.ready [], []⟩
  | .node i l r =>
    if depth < b.frames then
      if slot < b.slots then
        let calls := Event.reserve slot :: i.effects.map Event.effect
        match i.result with
        | .error reason =>
          let f : Failure := ⟨.init reason, slot, depth⟩
          ⟨.stopped f, calls ++ [.stop f, .freeRaw slot]⟩
        | .ok x =>
          let root : Cell := ⟨slot, depth, x, present l, present r⟩
          let before := calls ++ [.acquire slot x]
          let left := copy b l (slot + 1) (depth + 1)
          match left.result with
          | .stopped f => ⟨.stopped f, before ++ left.events ++ [.release slot]⟩
          | .ready ls =>
            let right := copy b r (slot + 1 + ls.length) (depth + 1)
            let both := before ++ left.events ++ right.events
            match right.result with
            | .stopped f => ⟨.stopped f, both ++ drops ls.reverse ++ [.release slot]⟩
            | .ready rs => ⟨.ready (root :: (ls ++ rs)), both⟩
      else
        let f : Failure := ⟨.allocation, slot, depth⟩
        ⟨.stopped f, [.stop f]⟩
    else
      let f : Failure := ⟨.stack, slot, depth⟩
      ⟨.stopped f, [.stop f]⟩

/-! Block contracts. Each operation below has one input and output shape.
A type-correct program still has to justify the value tests. -/
inductive Ty where
  | todo | flag | failure
  deriving Repr, DecidableEq

inductive Stage where
  | building | raw | called | draining | owned
  deriving Repr, DecidableEq

inductive Op where
  | more | isNode | skip | stackOK | slotOK
  | reserve | initialize | commit | expand
  | stackFail | slotFail | initFail
  | live | release | discard | publish
  deriving Repr, DecidableEq

abbrev Shape := Env Ty Stage
def build : Shape := ⟨[.todo], [.building]⟩
def drain : Shape := ⟨[.failure], [.draining]⟩
def stopping : Shape := ⟨[.failure,.todo], [.draining]⟩
def failed : Shape := ⟨[.failure], []⟩
def owned : Shape := ⟨[], [.owned]⟩
def raw : Shape := ⟨[.todo], [.raw]⟩
def called : Shape := ⟨[.todo], [.called]⟩
def flagged (s : Shape) : Shape := ⟨.flag :: s.values, s.rights⟩

def signature : Op → Shape × Shape
  | .more | .isNode | .stackOK | .slotOK => (build, flagged build)
  | .skip | .expand => (build, ⟨[.todo,.todo], [.building]⟩)
  | .reserve => (build, raw)
  | .initialize => (raw, flagged called)
  | .commit => (called, build)
  | .stackFail | .slotFail => (build, stopping)
  | .initFail => (called, stopping)
  | .live => (drain, flagged drain)
  | .release => (drain, drain)
  | .discard => (drain, failed)
  | .publish => (build, ⟨[.todo],[.owned]⟩)

def checker : Checker Ty Stage Op where
  op o s := if (signature o).1 = s then some (signature o).2 else none
  guardOK s i := decide (s.values[i]? = some .flag)
  fits s t := decide (s = t)
  exits
    | .failure, s => decide (s = failed)
    | .success, s => decide (s = owned)

/-- A predicate prepends its flag to the old value tuple. Both edges
forward the old value and the sole linear argument. -/
def branchTo (yes no : Nat) : Term :=
  .branch 0 ⟨yes, ⟨[1],[0]⟩⟩ ⟨no, ⟨[1],[0]⟩⟩
def jump (dest : Nat) : Term := .go ⟨dest, ⟨[0],[0]⟩⟩

def program : Region Ty Stage Op :=
  [⟨build, [.more], branchTo 1 8⟩,             -- 0
   ⟨build, [.isNode], branchTo 2 3⟩,
   ⟨build, [.stackOK], branchTo 4 9⟩,
   ⟨build, [.skip], jump 0⟩,
   ⟨build, [.slotOK], branchTo 5 10⟩,
   ⟨build, [.reserve,.initialize], branchTo 6 11⟩,
   ⟨called, [.commit,.expand], jump 0⟩,
   ⟨drain, [.live], branchTo 12 13⟩,          -- 7
   ⟨build, [.publish], .leave .success ⟨[],[0]⟩⟩,
   ⟨build, [.stackFail], jump 7⟩,
   ⟨build, [.slotFail], jump 7⟩,
   ⟨called, [.initFail], jump 7⟩,
   ⟨drain, [.release], jump 7⟩,
   ⟨drain, [.discard], .leave .failure ⟨[0],[]⟩⟩]

theorem checked : checker.check program = true := by decide

abbrev Work := List (Input × Nat)

inductive Value where
  | todo (work : Work)
  | flag (test : Bool)
  | failure (details : Failure)
  deriving Repr

structure Builder where
  stage : Stage
  cells : List Cell
  deriving Repr, DecidableEq

abbrev Values := Env Value Builder
abbrev Config := State Value Builder (List Event) Op

def cursor (work : Work) (cs : List Cell) (stage : Stage := .building) : Values :=
  ⟨[.todo work], [⟨stage, cs⟩]⟩
def unwinding (f : Failure) (cs : List Cell) : Values :=
  ⟨[.failure f], [⟨.draining, cs⟩]⟩
def stoppingAt (work : Work) (f : Failure) (cs : List Cell) : Values :=
  ⟨[.failure f,.todo work], [⟨.draining, cs⟩]⟩
def bit (e : Values) (test : Bool) : Values := ⟨.flag test :: e.values, e.rights⟩
def change (e : Values) (work : Work) : Values := ⟨.todo work :: e.values, e.rights⟩

/-- A bad instruction can refuse. In particular publication with work
left, destructing a raw slot or releasing beyond the frame limit refuses.
The worklist is immutable. New bindings for it are fresh. -/
def perform (b : Budget) (o : Op) (e : Values) (log : List Event) : Option (Values × List Event) :=
  match e with
  | ⟨[.todo work], [⟨.building, cs⟩]⟩ =>
    match o, work with
    | .more, _ => some (bit e (!work.isEmpty), log)
    | .publish, [] => some (⟨[.todo []], [⟨.owned, cs.reverse⟩]⟩, log)
    | .isNode, (t,_) :: _ => some (bit e (present t), log)
    | .skip, (.empty,_) :: ws => some (change e ws, log)
    | .stackOK, (_,d) :: _ => some (bit e (decide (d < b.frames)), log)
    | .slotOK, _ => some (bit e (decide (cs.length < b.slots)), log)
    | .stackFail, (_,d) :: _ =>
      let f : Failure := ⟨.stack, cs.length, d⟩
      some (stoppingAt work f cs, log ++ [.stop f])
    | .slotFail, (_,d) :: _ =>
      let f : Failure := ⟨.allocation, cs.length, d⟩
      some (stoppingAt work f cs, log ++ [.stop f])
    | .reserve, (.node ..,d) :: _ =>
      if d < b.frames ∧ cs.length < b.slots then
        some (cursor work cs .raw, log ++ [.reserve cs.length])
      else none
    | .expand, (.node _ l r,d) :: ws =>
      some (change e ((l,d+1) :: (r,d+1) :: ws), log)
    | _, _ => none
  | ⟨[.todo ((.node i l r,d) :: ws)], [⟨.raw, cs⟩]⟩ =>
    match o with
    | .initialize =>
      let next := cursor ((.node i l r,d) :: ws) cs .called
      some (bit next i.result.isOk, log ++ i.effects.map Event.effect)
    | _ => none
  | ⟨[.todo ((.node i l r,d) :: ws)], [⟨.called, cs⟩]⟩ =>
    match o, i.result with
    | .commit, .ok x =>
      let c : Cell := ⟨cs.length, d, x, present l, present r⟩
      some (cursor ((.node i l r,d) :: ws) (c :: cs), log ++ [.acquire cs.length x])
    | .initFail, .error reason =>
      let f : Failure := ⟨.init reason, cs.length, d⟩
      some (stoppingAt ((.node i l r,d) :: ws) f cs, log ++ [.stop f, .freeRaw cs.length])
    | _, _ => none
  | ⟨[.failure f], [⟨.draining, cs⟩]⟩ =>
    match o, cs with
    | .live, _ => some (bit e (!cs.isEmpty), log)
    | .discard, [] => some (⟨[.failure f], []⟩, log)
    | .release, c :: tail =>
      if c.depth < b.frames then some (unwinding f tail, log ++ [.release c.slot]) else none
    | _, _ => none
  | _ => none

def machine (b : Budget) : Sem Value Builder (List Event) Op where
  op := perform b
  test
    | .flag test => some test
    | _ => none

def code := erase program

def loop (work : Work) (cs : List Cell) (log : List Event) : Config := start (cursor work cs) log

def cleanup (f : Failure) (cs : List Cell) (log : List Event) : Config :=
  ⟨.atDest (.label 7), unwinding f cs, log⟩

def failure (f : Failure) (log : List Event) : Config :=
  ⟨.atDest (.exit .failure), ⟨[.failure f], []⟩, log⟩

def success (cs : List Cell) (log : List Event) : Config :=
  ⟨.atDest (.exit .success), ⟨[], [⟨.owned,cs⟩]⟩, log⟩

/-- Finite reachability, with the shared small-step machine. -/
def Runs (b : Budget) (s t : Config) : Prop := ∃ n, (machine b).run code n s = some t

private theorem chain {b : Budget} {s t u : Config}
    (p : Runs b s t) (q : Runs b t u) : Runs b s u := by
  obtain ⟨n,h⟩ := p
  obtain ⟨m,k⟩ := q
  refine ⟨n+m, ?_⟩
  induction n generalizing s with
  | zero => cases h; simpa
  | succ n ih =>
    rw [Nat.succ_add, Sem.run]
    rw [Sem.run] at h
    cases a : (machine b).step code s <;> rw [a] at h
    · contradiction
    · exact ih h

/-- Every pending destructor fits at its original depth. -/
def Fits (b : Budget) (cs : List Cell) : Prop := ∀ c ∈ cs, c.depth < b.frames

private theorem stepRelease (b : Budget) (f : Failure) (c : Cell) (cs : List Cell)
    (log : List Event) (room : c.depth < b.frames) :
    (machine b).run code 6 (cleanup f (c::cs) log) =
      some (cleanup f cs (log ++ [.release c.slot])) := by
  change ((perform b .release (unwinding f (c::cs)) log).map
    (fun p => (⟨.inside [] (jump 7),p.1,p.2⟩ : Config))).bind ((machine b).run code 1) = _
  have hop : perform b .release (unwinding f (c::cs)) log =
      some (unwinding f cs, log ++ [.release c.slot]) := by
    simp [perform, unwinding, room]
  rw [hop]
  rfl

/-- A genuine cleanup loop. Every release has its own dynamic frame
check. The exhausted input is discharged only on the empty branch. -/
theorem unwind (b : Budget) (f : Failure) (cs : List Cell) (log : List Event) (valid : Fits b cs) :
    Runs b (cleanup f cs log) (failure f (log ++ drops cs)) := by
  induction cs generalizing log with
  | nil =>
    rw [show drops [] = [] from rfl, List.append_nil]
    exact ⟨6,rfl⟩
  | cons c cs ih =>
    apply chain ⟨6,stepRelease b f c cs log (valid c (by simp))⟩
    have res := ih (log ++ [.release c.slot]) (fun x h => valid x (by simp [h]))
    rw [List.append_assoc] at res
    exact res

private def atGuard (e : Values) (flag : Bool) (yes no : Nat) (log : List Event) : Config :=
  ⟨.inside [] (branchTo yes no), bit e flag, log⟩

private def atBlock (n : Nat) (e : Values) (log : List Event) : Config :=
  ⟨.atDest (.label n), e, log⟩

variable (b : Budget) (fx : List Nat) (l r : Input) (d : Nat) (ws : Work)
  (cs : List Cell) (log : List Event)

private theorem enter (i : Init) :
    Runs b (loop ((.node i l r,d)::ws) cs log)
      (atBlock (if d < b.frames then 4 else 9) (cursor ((.node i l r,d)::ws) cs) log) := by
  refine ⟨9,?_⟩
  change (machine b).run code 1
    (atGuard (cursor ((.node i l r,d)::ws) cs) (decide (d < b.frames)) 4 9 log) = _
  by_cases h : d < b.frames
  · rw [decide_eq_true h, if_pos h]
    rfl
  · rw [decide_eq_false h, if_neg h]
    rfl

private theorem allocate (i : Init) :
    Runs b (atBlock 4 (cursor ((.node i l r,d)::ws) cs) log)
      (atBlock (if cs.length < b.slots then 5 else 10)
        (cursor ((.node i l r,d)::ws) cs) log) := by
  refine ⟨3,?_⟩
  change (machine b).run code 1
    (atGuard (cursor ((.node i l r,d)::ws) cs) (decide (cs.length < b.slots)) 5 10 log) = _
  by_cases h : cs.length < b.slots
  · rw [decide_eq_true h, if_pos h]
    rfl
  · rw [decide_eq_false h, if_neg h]
    rfl

private theorem reserve (i : Init) (hd : d < b.frames) (hs : cs.length < b.slots) :
    Runs b (atBlock 5 (cursor ((.node i l r,d)::ws) cs) log)
      ⟨.inside [.initialize] (branchTo 6 11),
        cursor ((.node i l r,d)::ws) cs .raw, log ++ [.reserve cs.length]⟩ := by
  refine ⟨2,?_⟩
  have hop : perform b .reserve (cursor ((.node i l r,d)::ws) cs) log =
      some (cursor ((.node i l r,d)::ws) cs .raw, log ++ [.reserve cs.length]) := by
    simp [cursor, perform, hd, hs]
  change ((perform b .reserve (cursor ((.node i l r,d)::ws) cs) log).map
    (fun p => (⟨.inside [.initialize] (branchTo 6 11),p.1,p.2⟩ : Config))).bind
    ((machine b).run code 0) = _
  rw [hop]
  rfl

private theorem first (i : Init) (hd : d < b.frames) (hs : cs.length < b.slots) :
    Runs b (loop ((.node i l r,d)::ws) cs log)
      ⟨.inside [.initialize] (branchTo 6 11),
        cursor ((.node i l r,d)::ws) cs .raw, log ++ [.reserve cs.length]⟩ := by
  have e := enter b l r d ws cs log i
  have a := allocate b l r d ws cs log i
  rw [if_pos hd] at e
  rw [if_pos hs] at a
  exact chain (chain e a) (reserve b l r d ws cs log i hd hs)

private theorem descend (x : Nat) (hd : d < b.frames) (hs : cs.length < b.slots) :
    Runs b (loop ((.node ⟨fx,.ok x⟩ l r,d)::ws) cs log)
      (loop ((l,d+1)::(r,d+1)::ws) (⟨cs.length,d,x,present l,present r⟩::cs)
        (log ++ (.reserve cs.length :: fx.map Event.effect ++ [.acquire cs.length x]))) := by
  apply chain (first b l r d ws cs log _ hd hs)
  have eq : log ++ (Event.reserve cs.length :: fx.map Event.effect ++ [.acquire cs.length x]) =
      log ++ [.reserve cs.length] ++ fx.map Event.effect ++ [.acquire cs.length x] := by
    simp
  rw [eq]
  exact ⟨6,rfl⟩

private theorem stopped (reason : Stop) (hd : d < b.frames) (hs : cs.length < b.slots) :
    let f : Failure := ⟨.init reason,cs.length,d⟩
    Runs b (loop ((.node ⟨fx,.error reason⟩ l r,d)::ws) cs log)
      (cleanup f cs (log ++ (.reserve cs.length :: fx.map Event.effect ++
        [.stop f, .freeRaw cs.length]))) := by
  intro f
  apply chain (first b l r d ws cs log _ hd hs)
  have eq : log ++ (Event.reserve cs.length :: fx.map Event.effect ++
      [.stop f,.freeRaw cs.length]) = log ++ [.reserve cs.length] ++ fx.map Event.effect ++
      [.stop f,.freeRaw cs.length] := by
    simp
  rw [eq]
  exact ⟨5,rfl⟩

private def Conforms (b : Budget) (s : Config) (ws : Work) (cs : List Cell)
    (log : List Event) (out : Observation) : Prop :=
  match out.result with
  | .ready cells =>
    Fits b (cells.reverse ++ cs) ∧
    Runs b s (loop ws (cells.reverse ++ cs) (log ++ out.events))
  | .stopped f => Runs b s (failure f (log ++ out.events ++ drops cs))

/-- The induction is open in the saved work, previous effects and live
owners. On success control returns to the worklist. On failure all of
the saved owners are also discharged and no further work is started. -/
private theorem visit (t : Input) (valid : Fits b cs) :
    Conforms b (loop ((t,d)::ws) cs log) ws cs log (copy b t cs.length d) := by
  induction t generalizing d ws cs log with
  | empty =>
    simp only [copy,Conforms,List.reverse_nil,List.nil_append,List.append_nil]
    exact ⟨valid,9,rfl⟩
  | node i l r il ir =>
    rw [copy]
    by_cases hd : d < b.frames
    case neg =>
      rw [if_neg hd]
      have e := enter b l r d ws cs log i
      rw [if_neg hd] at e
      exact chain (chain e ⟨3,rfl⟩)
        (unwind b ⟨.stack,cs.length,d⟩ cs (log ++ [Event.stop ⟨.stack,cs.length,d⟩]) valid)
    rw [if_pos hd]
    by_cases hs : cs.length < b.slots
    case neg =>
      rw [if_neg hs]
      have e := enter b l r d ws cs log i
      have a := allocate b l r d ws cs log i
      rw [if_pos hd] at e
      rw [if_neg hs] at a
      exact chain (chain (chain e a) ⟨3,rfl⟩)
        (unwind b ⟨.allocation,cs.length,d⟩ cs
          (log ++ [Event.stop ⟨.allocation,cs.length,d⟩]) valid)
    rw [if_pos hs]
    obtain ⟨effects, result⟩ := i
    cases result with
    | error reason =>
      exact chain (stopped b effects l r d ws cs log reason hd hs)
        (unwind b _ cs _ valid)
    | ok x =>
      let c : Cell := ⟨cs.length,d,x,present l,present r⟩
      let before := Event.reserve cs.length :: effects.map Event.effect ++ [.acquire cs.length x]
      have fits : Fits b (c::cs) := by
        intro cell member
        rcases List.mem_cons.mp member with rfl | member
        · exact hd
        · exact valid cell member
      have startLeft := descend b effects l r d ws cs log x hd hs
      specialize il (d+1) ((r,d+1)::ws) (c::cs) (log ++ before) fits
      rw [List.length_cons] at il
      cases hl : copy b l (cs.length+1) (d+1) with
      | mk left leftLog =>
        cases left with
        | stopped f =>
          simp only [Conforms, hl] at il ⊢
          simpa [before,c,drops] using chain startLeft il
        | ready ls =>
          simp only [Conforms, hl] at il
          have startRight := chain startLeft il.2
          specialize ir (d+1) ws (ls.reverse ++ c::cs) (log ++ before ++ leftLog) il.1
          rw [show (ls.reverse ++ c::cs).length = cs.length + 1 + ls.length by
            simp [Nat.add_comm]] at ir
          cases hr : copy b r (cs.length+1+ls.length) (d+1) with
          | mk right rightLog =>
            cases right with
            | stopped f =>
              simp only [Conforms, hr] at ir ⊢
              simpa [before,c,drops] using chain startRight ir
            | ready rs =>
              simp only [Conforms, hr] at ir ⊢
              simpa [before,c] using And.intro ir.1 (chain startRight ir.2)

def finish (out : Observation) : Config :=
  match out.result with
  | .ready cells => success cells out.events
  | .stopped f => failure f out.events

def initial (t : Input) := loop [(t,0)] [] []

/-- All budgets and finite trees, including a failed initializer with
arbitrary preceding effects. The actual machine reaches the specified
exit with the full trace, payloads and exact residual rights. -/
theorem simulation (t : Input) : Runs b (initial t) (finish (copy b t)) := by
  have v := visit b 0 [] [] [] t (by simp [Fits])
  cases h : copy b t with
  | mk out events =>
    rw [List.length_nil, h] at v
    cases out with
    | stopped f => simpa [initial, Conforms, finish, drops] using v
    | ready cells =>
      simp only [Conforms,List.append_nil,List.nil_append] at v
      apply chain v.2
      have eq : Runs b (loop [] cells.reverse events)
          (success cells.reverse.reverse events) := ⟨6,rfl⟩
      simpa [finish] using eq

def acquired : Event → Option Nat
  | .acquire slot _ => some slot
  | _ => none

def released : Event → Option Nat
  | .release slot => some slot
  | _ => none

def Balanced (out : Observation) : Prop :=
  match out.result with
  | .ready cells =>
    out.events.filterMap acquired = cells.map Cell.slot ∧ out.events.filterMap released = []
  | .stopped _ => out.events.filterMap released = (out.events.filterMap acquired).reverse

private theorem effects (fx : List Nat) :
    (fx.map Event.effect).filterMap acquired = [] ∧
    (fx.map Event.effect).filterMap released = [] := by
  induction fx <;> simp_all [acquired, released]

private theorem dropped (cs : List Cell) :
    (drops cs).filterMap acquired = [] ∧
    (drops cs).filterMap released = cs.map Cell.slot := by
  induction cs with
  | nil => exact ⟨rfl,rfl⟩
  | cons c cs ih =>
    rw [show drops (c :: cs) = .release c.slot :: drops cs from rfl]
    simp [List.filterMap_cons, -List.filterMap_eq_nil_iff, acquired,released,ih]

/-- A separate check on the oracle, projected onto actual owner
identities. Raw reservations never count as acquired owners. -/
theorem balanced (t : Input) (slot : Nat) : Balanced (copy b t slot d) := by
  induction t generalizing slot d with
  | empty => exact ⟨rfl,rfl⟩
  | node i l r il ir =>
    rw [copy]
    by_cases hd : d < b.frames
    case neg => rw [if_neg hd]; rfl
    rw [if_pos hd]
    by_cases hs : slot < b.slots
    case neg => rw [if_neg hs]; rfl
    rw [if_pos hs]
    obtain ⟨fx,result⟩ := i
    cases result with
    | error reason =>
      simp [List.filterMap_cons, -List.filterMap_map, -List.filterMap_eq_nil_iff,
        Balanced, acquired, released, effects]
    | ok x =>
      specialize il (d+1) (slot+1)
      cases hl : copy b l (slot+1) (d+1) with
      | mk left leftLog =>
        cases left with
        | stopped f =>
          simp only [hl,Balanced] at il
          simp [List.filterMap_cons, -List.filterMap_map, -List.filterMap_eq_nil_iff,
            Balanced, acquired, released, effects, il]
        | ready ls =>
          simp only [hl,Balanced] at il
          specialize ir (d+1) (slot+1+ls.length)
          cases hr : copy b r (slot+1+ls.length) (d+1) with
          | mk right rightLog =>
            cases right <;> simp only [hr,Balanced] at ir <;>
              simp [List.filterMap_cons, -List.filterMap_map, -List.filterMap_eq_nil_iff,
                Balanced, acquired, released, effects, dropped, hr, il, ir]

/-- Separate a finite prefix and a refused transition from either
explicit exit. Include all rights and the whole trace in the comparison. -/
def readExit : Config → Option Observation
  | ⟨.atDest (.exit .success), ⟨[], [⟨.owned, cells⟩]⟩, events⟩ =>
    some ⟨.ready cells, events⟩
  | ⟨.atDest (.exit .failure), ⟨[.failure f], []⟩, events⟩ =>
    some ⟨.stopped f, events⟩
  | _ => none

/-- Finite execution through the shared machine, with observable
reverse cleanup or publication of every initialized owner. -/
theorem contract (t : Input) :
    ∃ n state out, (machine b).run code n (initial t) = some state ∧
      readExit state = some out ∧ out = copy b t ∧ Balanced out := by
  obtain ⟨n, ran⟩ := simulation b t
  refine ⟨n, _, _, ran, ?_, rfl, balanced b 0 t 0⟩
  cases copy b t with
  | mk result events => cases result <;> rfl

def allReady : Input → Prop
  | .empty => True
  | .node i l r => i.result.isOk = true ∧ allReady l ∧ allReady r

def enough (b : Budget) (t : Input) (slot d : Nat) : Prop :=
  slot + (need t).slots ≤ b.slots ∧ d + (need t).frames ≤ b.frames ∧ allReady t

/-- Exact success condition at any valid starting offset. Stack is
reused across siblings. Allocations survive into the next subtree. -/
theorem requirement (t : Input) (slot : Nat) (hd : d ≤ b.frames) (hs : slot ≤ b.slots) :
    match (copy b t slot d).result with
    | .ready cells => cells.length = (need t).slots ∧ enough b t slot d
    | .stopped _ => ¬enough b t slot d := by
  induction t generalizing slot d with
  | empty => exact ⟨rfl, hs, hd, trivial⟩
  | node i l r il ir =>
    rw [copy]
    by_cases okD : d < b.frames
    case neg =>
      simp [okD,enough,need]
      omega
    rw [if_pos okD]
    by_cases okS : slot < b.slots
    case neg =>
      simp [okS,enough,need]
      omega
    rw [if_pos okS]
    obtain ⟨fx,result⟩ := i
    cases result with
    | error reason => simp [enough,allReady,Except.isOk, Except.toBool]
    | ok x =>
      specialize il (d+1) (slot+1) okD okS
      cases hl : (copy b l (slot+1) (d+1)).result with
      | stopped f =>
        rw [hl] at il
        simp [hl, enough, need, allReady, Except.isOk, Except.toBool] at il ⊢
        intro h k readyLeft
        exact (il (by omega) (by omega) readyLeft).elim
      | ready ls =>
        rw [hl] at il
        obtain ⟨n,sl,fl,ready⟩ := il
        specialize ir (d+1) (slot+1+ls.length) okD (by omega)
        cases hr : (copy b r (slot+1+ls.length) (d+1)).result with
        | stopped f =>
          rw [hr] at ir
          simp [hl, hr, enough, need, allReady, ready, Except.isOk, Except.toBool] at ir ⊢
          intro h k
          exact ir (by omega) (by omega)
        | ready rs =>
          rw [hr] at ir
          obtain ⟨m,sr,fr,ready'⟩ := ir
          simp [hl, hr, enough, need, allReady, ready, ready', Except.isOk, Except.toBool]
          omega

namespace Challenges

def node (l r : Input) : Input := .node ⟨[],.ok 0⟩ l r
def leaf := node .empty .empty
def x := node leaf (node (node leaf leaf) leaf)
def y := node (node leaf leaf) (node (node leaf .empty) .empty)

def failureInfo (t : Input) : Option (Failure × List Nat × List Nat) := do
  let state ← (machine ⟨5,3⟩).run code 200 (initial t)
  let out ← readExit state
  let .stopped f := out.result | none
  return (f, out.events.filterMap acquired, out.events.filterMap released)

/-- Same shape summaries, different first exhausted resource. The
machine has actually executed both back edges on these failure paths. -/
theorem different_failures :
    need x = ⟨7,4⟩ ∧ need y = need x ∧
    failureInfo x = some (⟨.stack,4,3⟩, [0,1,2,3], [3,2,1,0]) ∧
    failureInfo y = some (⟨.allocation,5,2⟩, [0,1,2,3,4], [4,3,2,1,0]) := by decide

theorem cannot_predict (predict : Budget → Option Cause) :
    ¬ ∀ t, predict (need t) = (failureInfo t).map (fun v => v.1.cause) := by
  intro h
  obtain ⟨_, same, hx, hy⟩ := different_failures
  have a := h x
  have b := h y
  rw [hx] at a
  rw [hy, same, a] at b
  contradiction

def interrupted (reason : Stop) : Input :=
  .node ⟨[3],.ok 10⟩ (.node ⟨[],.ok 20⟩ .empty .empty)
    (.node ⟨[4,5],.error reason⟩ (.node ⟨[6],.ok 30⟩ .empty .empty) .empty)

def stoppedAt (reason : Stop) : Observation :=
  let f : Failure := ⟨.init reason,2,1⟩
  ⟨.stopped f, [.reserve 0,.effect 3,.acquire 0 10,.reserve 1,.acquire 1 20,
    .reserve 2,.effect 4,.effect 5,.stop f,.freeRaw 2,.release 1,.release 0]⟩

/-- The raw slot incurs a different obligation. Owner 2 was never
acquired. Effect 6 belongs to an unstarted initializer. -/
theorem partial_init (reason : Stop) :
    Runs ⟨4,3⟩ (initial (interrupted reason)) (finish (stoppedAt reason)) := by
  have h : copy ⟨4,3⟩ (interrupted reason) = stoppedAt reason := rfl
  rw [← h]
  exact simulation _ _

theorem publish :
    Runs ⟨2,2⟩ (initial (node .empty leaf))
      (success [⟨0,0,0,false,true⟩, ⟨1,1,0,false,false⟩]
        [.reserve 0,.acquire 0 0,.reserve 1,.acquire 1 0]) :=
  simulation ⟨2,2⟩ (node .empty leaf)

/-- Dropping the builder on the release back edge or passing a raw
builder to release is rejected using just the block contracts. -/
theorem rejected :
    checker.check (program.set 12 ⟨drain, [.release], .go ⟨7,⟨[0],[]⟩⟩⟩) = false ∧
    checker.check (program.set 5 ⟨build, [.reserve,.release], jump 0⟩) = false := by
  decide

/-- Reusing a saved cleanup state after reducing the frame budget
invalidates the precondition of unwind. -/
theorem lost_frame :
    let f : Failure := ⟨.stack,1,1⟩
    let saved := cleanup f [⟨0,0,7,true,false⟩] [.reserve 0,.acquire 0 7,.stop f]
    ((machine ⟨2,1⟩).run code 12 saved).bind readExit =
      some ⟨.stopped f,[.reserve 0,.acquire 0 7,.stop f,.release 0]⟩ ∧
    ((machine ⟨2,0⟩).run code 5 saved).isNone = true := by decide

def exchanged := program.set 7 ⟨drain, [.live], branchTo 13 12⟩

/-- Swapping the loop edges makes an empty builder try to release
a nonexistent cell. The shape checker has no fact linking the guard
to the list. The original termination proof does not transport. -/
theorem bad_guard :
    checker.check exchanged = true ∧
    ((machine ⟨0,0⟩).run (erase exchanged) 16 (initial leaf)).isSome = true ∧
    ((machine ⟨0,0⟩).run (erase exchanged) 17 (initial leaf)).isNone = true ∧
    ((machine ⟨0,0⟩).run code 18 (initial leaf)).bind readExit =
      some ⟨.stopped ⟨.stack,0,0⟩,[.stop ⟨.stack,0,0⟩]⟩ := by decide

def slotFirst :=
  (program.set 2 ⟨build,[.slotOK],branchTo 4 10⟩).set 4
    ⟨build,[.stackOK],branchTo 5 9⟩

/-- The same input can also receive a well-formed but wrong failure. -/
theorem changed_priority :
    checker.check slotFirst = true ∧
    ((machine ⟨0,0⟩).run (erase slotFirst) 18 (initial leaf)).bind readExit =
      some ⟨.stopped ⟨.allocation,0,0⟩,[.stop ⟨.allocation,0,0⟩]⟩ := by decide

end Challenges
end PhaseOne.Tree
