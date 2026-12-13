import Std

/-!
One obligation per job. A call lends it to the callee. A suspension puts
it in a designated handler's hands or on a shared FIFO. Claiming a job
gives the right to answer or cancel. Only the host can grant a device read.

Histories can include stale, guessed and competing requests. Each request
has an authenticated actor and executes atomically on a single world.
The audit log is ghost state in reverse chronological order.
-/
namespace PhaseZero.Transfer

abbrev Actor := Nat

structure Host where
  canClaim : Actor → Bool
  canRead : Actor → Bool
  sample : Nat → Bool

structure Key where
  id : Nat
  epoch : Nat
  deriving Repr, DecidableEq

def Key.next (k : Key) : Key := ⟨k.id, k.epoch + 1⟩

inductive Seat where
  | running
  | held (handler : Actor)
  | queued
  deriving Repr, DecidableEq

structure Body where
  worker : Actor
  callers : List Actor := []
  seat : Seat := .running
  bit : Bool := false
  deriving Repr, DecidableEq

structure Job where
  key : Key
  body : Body
  deriving Repr, DecidableEq

inductive Work where
  | call (callee : Actor)
  | ret
  | park (handler : Actor)
  | send
  | finish
  deriving Repr, DecidableEq

inductive Answer where
  | supply (bit : Bool)
  | poll
  | cancel
  deriving Repr, DecidableEq

inductive Act where
  | run (op : Work)
  | claim
  | reply (a : Answer)
  deriving Repr, DecidableEq

structure Request where
  who : Actor
  key : Key
  act : Act
  deriving Repr, DecidableEq

inductive Change where
  | move (body : Body) (read : Option Bool := none)
  | done (bit : Bool)
  | cancelled
  deriving Repr, DecidableEq

/-- Saved callers cannot act on the job until control returns. -/
def work (b : Body) : Work → Option Change
  | .call a => some (.move {b with worker := a, callers := b.worker :: b.callers})
  | .ret => match b.callers with
    | [] => none
    | a :: rest => some (.move {b with worker := a, callers := rest})
  | .park a => some (.move {b with seat := .held a})
  | .send => some (.move {b with seat := .queued})
  | .finish => if b.callers.isEmpty then some (.done b.bit) else none

def rule (h : Host) (r : Request) (b : Body) : Option Change :=
  match r.act with
  | .run op =>
    if b.seat = .running ∧ b.worker = r.who then work b op else none
  | .claim =>
    if b.seat = .queued ∧ h.canClaim r.who then
      some (.move {b with seat := .held r.who})
    else none
  | .reply a =>
    if b.seat = .held r.who then
      match a with
      | .supply v => some (.move {b with seat := .running, bit := v})
      | .poll =>
        if h.canRead r.who then
          let v := h.sample r.key.id
          some (.move {b with seat := .running, bit := v} (some v))
        else none
      | .cancel => some .cancelled
    else none

/-- This tests the two rights independently, including for cancellation
    and pure replies. The key lookup is a separate part of the protocol. -/
theorem reply_iff (h : Host) (who : Actor) (k : Key) (b : Body) (a : Answer) :
    (rule h ⟨who, k, .reply a⟩ b).isSome ↔
      b.seat = .held who ∧ (a = .poll → h.canRead who) := by
  cases a <;> by_cases hs : b.seat = .held who <;>
    simp [rule, hs] <;> cases h.canRead who <;> decide

structure Receipt where
  who : Actor
  used : Key
  change : Change
  deriving Repr, DecidableEq

def Receipt.discharge (e : Receipt) : Option Nat :=
  match e.change with
  | .done _ | .cancelled => some e.used.id
  | .move .. => none

structure World where
  live : List Job
  log : List Receipt := []
  deriving Repr, DecidableEq

def start (owner : Actor) (ids : List Nat) : World :=
  {live := ids.map fun id => ⟨⟨id, 0⟩, {worker := owner}⟩}

def queued (j : Job) : Bool := decide (j.body.seat = .queued)

/-- For a claim, select the queue head BEFORE comparing keys. All other
    requests name a particular job. The relative order of survivors is fixed. -/
def select (s : World) (r : Request) : Option Job :=
  if r.act = .claim then s.live.find? queued
  else s.live.find? fun j => decide (j.key = r.key)

def commit (s : World) (j : Job) (who : Actor) (c : Change) : World :=
  let rest := s.live.erase j
  let live := match c with
    | .move b _ => rest ++ [⟨j.key.next, b⟩]
    | _ => rest
  ⟨live, ⟨who, j.key, c⟩ :: s.log⟩

def attempt (h : Host) (s : World) (r : Request) : Option World := do
  let j ← select s r
  guard (j.key = r.key)
  let c ← rule h r j.body
  return commit s j r.who c

/-- Refusal leaves the world intact. Later requests still run. -/
def step (h : Host) (s : World) (r : Request) : World := (attempt h s r).getD s

def run (h : Host) (s : World) (rs : List Request) : World := rs.foldl (step h) s

def World.stock (s : World) : List Nat :=
  s.live.map (·.key.id) ++ s.log.filterMap Receipt.discharge

/-- Every job still has one custodian or one discharge, each accepted key
    is consumed once, and no spent key can be live again. -/
structure Safe (h : Host) (ids : List Nat) (s : World) : Prop where
  balance : s.stock.Perm ids
  once : (s.log.map Receipt.used).Nodup
  stale : ∀ e ∈ s.log, ∀ j ∈ s.live, e.used.id = j.key.id → e.used.epoch < j.key.epoch
  authorized : ∀ e ∈ s.log, ∀ b v, e.change = .move b (some v) →
    h.canRead e.who ∧ h.sample e.used.id = v

private theorem observed {h r b b' v} (ok : rule h r b = some (.move b' (some v))) :
    h.canRead r.who ∧ h.sample r.key.id = v := by
  grind [rule, work, cases Work]

private theorem balance_commit {s : World} {j : Job} (mem : j ∈ s.live)
    (who : Actor) (c : Change) : (commit s j who c).stock.Perm s.stock := by
  have split := ((List.perm_cons_erase mem).map (fun x => x.key.id)).append_right
    (s.log.filterMap Receipt.discharge)
  refine List.Perm.trans ?_ split.symm
  cases c <;> simp [World.stock, commit, List.filterMap_cons, Receipt.discharge, Key.next]

private theorem after {s : World} {j x : Job} {who : Actor} {c : Change}
    (live : x ∈ (commit s j who c).live) :
    x ∈ s.live.erase j ∨ x.key = j.key.next := by
  cases c <;> simp [commit] at live <;> grind

private theorem Safe.commit_ok {h ids s} (safe : Safe h ids s) (unique : ids.Nodup)
    {r : Request} {j : Job} {c : Change} (mem : j ∈ s.live) (key : j.key = r.key)
    (ok : rule h r j.body = some c) : Safe h ids (commit s j r.who c) := by
  refine ⟨(balance_commit mem _ _).trans safe.balance, ?_, ?_, ?_⟩
  · apply List.nodup_cons.mpr
    refine ⟨?_, safe.once⟩
    intro used
    obtain ⟨e, old, eq⟩ := List.mem_map.mp used
    have lt := safe.stale e old j mem (congrArg Key.id eq)
    rw [eq] at lt
    exact Nat.lt_irrefl _ lt
  · intro e used x live same
    rcases List.mem_cons.mp used with rfl | old
    · change j.key.id = x.key.id at same
      rcases after live with kept | moved
      · have split := (List.nodup_append.mp (safe.balance.symm.nodup unique)).1
        have fresh := (List.nodup_cons.mp (((List.perm_cons_erase mem).map
          (fun y => y.key.id)).nodup split)).1
        exact False.elim (fresh (List.mem_map.mpr ⟨x, kept, same.symm⟩))
      · rw [moved]
        exact Nat.lt_succ_self _
    · rcases after live with kept | moved
      · exact safe.stale e old x (List.mem_of_mem_erase kept) same
      · rw [moved] at same ⊢
        exact Nat.lt_succ_of_lt (safe.stale e old j mem same)
  · intro e used b v read
    rcases List.mem_cons.mp used with rfl | old
    · change c = _ at read
      subst c
      change h.canRead r.who ∧ h.sample j.key.id = v
      rw [key]
      exact observed ok
    · exact safe.authorized e old b v read

private theorem selected {s r j} (hit : select s r = some j) : j ∈ s.live := by
  unfold select at hit
  split at hit <;> exact List.mem_of_find?_eq_some hit

theorem accepted {h s r t} (ok : attempt h s r = some t) :
    ∃ j c, select s r = some j ∧ j.key = r.key ∧ rule h r j.body = some c ∧
      t = commit s j r.who c := by
  simp only [attempt, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at ok
  obtain ⟨j, hit, _, guardOk, c, result, rfl⟩ := ok
  exact ⟨j, c, hit, by simpa [guard, failure] using guardOk, result, rfl⟩

theorem Safe.step_ok {h ids s} (safe : Safe h ids s) (unique : ids.Nodup) (r : Request) :
    Safe h ids (step h s r) := by
  unfold step
  cases result : attempt h s r with
  | none => exact safe
  | some t =>
    obtain ⟨j, c, hit, key, ok, rfl⟩ := accepted result
    exact safe.commit_ok unique (selected hit) key ok

theorem Safe.run_ok {h ids s} (safe : Safe h ids s) (unique : ids.Nodup) (rs : List Request) :
    Safe h ids (run h s rs) := by
  induction rs generalizing s with
  | nil => exact safe
  | cons r rs ih => exact ih (safe.step_ok unique r)

/-- Quantifies over all finite prefixes. No assumption that requests
    succeed, that workers agree, or that any work eventually finishes. -/
theorem history (h : Host) (owner : Actor) {ids : List Nat} (unique : ids.Nodup)
    (rs : List Request) : Safe h ids (run h (start owner ids) rs) := by
  apply Safe.run_ok _ unique
  constructor <;> simp [start, World.stock, Function.comp_def]

/-- No duplicates across or within the live and terminal observations.
    If the live set is empty there is exactly one discharge per initial job. -/
theorem Safe.custody {h ids s} (safe : Safe h ids s) (unique : ids.Nodup) :
    (s.live.map (·.key.id) ++ s.log.filterMap Receipt.discharge).Nodup ∧
    (s.live = [] → (s.log.filterMap Receipt.discharge).Perm ids) := by
  refine ⟨safe.balance.symm.nodup unique, ?_⟩
  intro empty
  simpa [World.stock, empty] using safe.balance

theorem Safe.refuse_spent {h ids s} (safe : Safe h ids s) {e : Receipt}
    (spent : e ∈ s.log) (who : Actor) (act : Act) :
    attempt h s ⟨who, e.used, act⟩ = none := by
  cases result : attempt h s ⟨who, e.used, act⟩ with
  | none => rfl
  | some t =>
    obtain ⟨j, _, hit, key, _⟩ := accepted result
    have lt := safe.stale e spent j (selected hit) (congrArg Key.id key.symm)
    rw [key] at lt
    exact False.elim (Nat.lt_irrefl _ lt)

private theorem retained (h : Host) {s : World} {e : Receipt} (mem : e ∈ s.log)
    (rs : List Request) : e ∈ (run h s rs).log := by
  induction rs generalizing s with
  | nil => exact mem
  | cons r rs ih =>
    apply ih (s := step h s r)
    unfold step
    cases result : attempt h s r with
    | none => exact mem
    | some t =>
      obtain ⟨_, _, _, _, _, rfl⟩ := accepted result
      exact List.mem_cons_of_mem _ mem

theorem Safe.no_replay {h ids s r t} (safe : Safe h ids s) (unique : ids.Nodup)
    (ok : attempt h s r = some t) (more : List Request) (who : Actor) (act : Act) :
    attempt h (run h t more) ⟨who, r.key, act⟩ = none := by
  obtain ⟨j, c, hit, key, allowed, rfl⟩ := accepted ok
  have next := safe.commit_ok unique (selected hit) key allowed
  rw [← key]
  apply (next.run_ok unique more).refuse_spent (e := ⟨r.who, j.key, c⟩)
  exact retained h (s := commit s j r.who c) List.mem_cons_self more

def Quiet (s : World) : Prop :=
  ∀ e ∈ s.log, ∀ b v, e.change ≠ .move b (some v)

private theorem quiet_step {h s r} (quiet : Quiet (step h s r)) (other : Nat → Bool) :
    Quiet s ∧ step {h with sample := other} s r = step h s r := by
  unfold step attempt at *
  cases hit : select s r with
  | none => simpa [hit] using quiet
  | some j =>
    by_cases key : j.key = r.key
    · simp [hit, key, guard] at quiet ⊢
      have same : rule {h with sample := other} r j.body = rule h r j.body := by
        unfold rule at *
        repeat' first | rfl | split
        simp_all [Quiet, commit]
      rw [same]
      cases result : rule h r j.body <;> simp [result, Quiet, commit] at quiet ⊢
      · exact quiet
      · exact quiet.2
    · simpa [hit, key, guard, failure] using quiet

/-- Absence of read events entails independence from the whole sample
    function, including when a permitted actor tried to poll a stale job. -/
theorem no_read {h s rs} (quiet : Quiet (run h s rs)) (other : Nat → Bool) :
    Quiet s ∧ run {h with sample := other} s rs = run h s rs := by
  induction rs generalizing s with
  | nil => exact ⟨quiet, rfl⟩
  | cons r rs ih =>
    obtain ⟨prior, same⟩ := ih (s := step h s r) quiet
    obtain ⟨first, erased⟩ := quiet_step prior other
    refine ⟨first, ?_⟩
    change run _ (step _ _ _) _ = run h (step h s r) rs
    rw [erased, same]

/-- Claiming consumes the first queued job and leaves the rest in order. -/
theorem fifo {h s who k t} (ok : attempt h s ⟨who, k, .claim⟩ = some t) :
    h.canClaim who ∧ ∃ b,
      s.live.filter queued = ⟨k, b⟩ :: t.live.filter queued ∧
      ⟨k.next, {b with seat := .held who}⟩ ∈ t.live := by
  obtain ⟨⟨key,b⟩, c, hit, eq, allowed, rfl⟩ := accepted ok
  change key = k at eq
  subst key
  simp [rule] at allowed
  obtain ⟨⟨seat, claim⟩, rfl⟩ := allowed
  refine ⟨claim, b, ?_, by simp [commit]⟩
  simp [select] at hit
  obtain ⟨yes, a, tail, split, prior⟩ := List.find?_eq_some_iff_append.mp hit
  have absent : (⟨k,b⟩ : Job) ∉ a := by
    intro mem
    simpa [yes] using prior _ mem
  have none : a.filter queued = [] := List.filter_eq_nil_iff.mpr (by simpa using prior)
  simp [commit, split, List.erase_append_right _ absent, none, queued, seat]

/-! A restricted translation. A caller repeatedly invokes a callee that
    suspends for one answer. Compare a local handler and a round trip
    through an otherwise idle queue to a direct fold with no jobs or keys. -/
namespace Series

inductive Event where
  | read (who : Actor) (id : Nat) (value : Bool)
  | finish (id : Nat) (value : Bool)
  | cancel (id : Nat)
  deriving Repr, DecidableEq

def visible (e : Receipt) : Option Event :=
  match e.change with
  | .move _ (some v) => some (.read e.who e.used.id v)
  | .move _ none => none
  | .done v => some (.finish e.used.id v)
  | .cancelled => some (.cancel e.used.id)

def view (s : World) := (s.live, (s.log.filterMap visible).reverse)

def direct (h : Host) (handler : Actor) (id : Nat) : Bool → List Answer → List Event
  | v, [] => [.finish id v]
  | _, .cancel :: _ => [.cancel id]
  | _, .supply v :: rest => direct h handler id v rest
  | _, .poll :: rest =>
    .read handler id (h.sample id) :: direct h handler id (h.sample id) rest

structure Route where
  caller : Actor
  callee : Actor
  handler : Actor
  viaQueue : Bool

def plan (p : Route) (k : Key) : List Answer → List Request
  | [] => [⟨p.caller, k, .run .finish⟩]
  | a :: rest =>
    let handoff := if p.viaQueue then
        [⟨p.callee, k.next, .run .send⟩, ⟨p.handler, k.next.next, .claim⟩]
      else [⟨p.callee, k.next, .run (.park p.handler)⟩]
    let q := if p.viaQueue then k.next.next.next else k.next.next
    ⟨p.caller, k, .run (.call p.callee)⟩ :: handoff ++
      [⟨p.handler, q, .reply a⟩] ++
      if a = .cancel then [] else
        ⟨p.callee, q.next, .run .ret⟩ :: plan p q.next.next rest

/-- Require success at every step for this comparison. -/
def strict (h : Host) (s : World) : List Request → Option World
  | [] => some s
  | r :: rs => (attempt h s r).bind fun t => strict h t rs

theorem erase (h : Host) (p : Route) (k : Key) (v : Bool) (log : List Receipt)
    (answers : List Answer) (access : p.viaQueue → h.canClaim p.handler)
    (grant : .poll ∈ answers → h.canRead p.handler) :
    let s : World := ⟨[⟨k, {worker := p.caller, bit := v}⟩], log⟩
    (strict h s (plan p k answers)).map view =
      some ([], (log.filterMap visible).reverse ++ direct h p.handler k.id v answers) := by
  induction answers generalizing k v log with
  | nil => simp [plan, strict, attempt, select, rule, work, guard, commit, view,
      visible, direct]
  | cons a rest ih =>
    have tail := ih (grant := fun mem => grant (List.mem_cons_of_mem _ mem))
    cases route : p.viaQueue <;> cases a <;>
      simp [route] at access grant <;>
      simp [plan, route, strict, attempt, select, queued, rule, work, guard, commit,
        access, grant, tail, direct, List.filterMap_cons, visible, Key.next] <;>
      simp [view, List.filterMap_cons, visible]

end Series

namespace Challenge
open Series

def host : Host := ⟨fun w => w == 1 || w == 2, (· == 2), (· == 7)⟩
def send (id : Nat) : Request := ⟨0, ⟨id,0⟩, .run .send⟩
def claim (who : Actor) : Request := ⟨who, ⟨7,1⟩, .claim⟩
def poll (who : Actor) : Request := ⟨who, ⟨7,2⟩, .reply .poll⟩
def cancel (who : Actor) : Request := ⟨who, ⟨7,2⟩, .reply .cancel⟩
def pending : World := step host (start 0 [7]) (send 7)
def held : World := step host pending (claim 1)

/-- Neither a reader with no continuation nor a handler with no read
    permission can poll. Treating queue access as read access leaks a bit. -/
theorem independent :
    attempt host held (poll 2) = none ∧
    attempt host held (poll 1) = none ∧
    (attempt host held (cancel 1)).map view = some ([], [.cancel 7]) ∧
    (view (step {host with canRead := host.canClaim} held (poll 1))).2 =
      [.read 1 7 true] := by decide

def finish : Request := ⟨0, ⟨7,3⟩, .run .finish⟩
def race (first second : Actor) : World :=
  run host pending [claim first, claim second, cancel 1, poll 2, finish]

/-- Only the order of competing claims differs. Both histories discharge
    exactly once. Erasing this queue as in the isolated translation is invalid. -/
theorem contention :
    view (race 1 2) = ([], [.cancel 7]) ∧
    view (race 2 1) = ([], [.read 2 7 true, .finish 7 true]) ∧
    attempt host (run host (start 0 [7,8]) [send 7, send 8]) ⟨2, ⟨8,1⟩, .claim⟩ = none := by
  decide

/-- A tempting implementation resolves the current key from the id. -/
def byId (s : World) (r : Request) : Option World := do
  let j ← s.live.find? (·.key.id == r.key.id)
  attempt host s {r with key := j.key}

def again : World := run host (start 0 [7])
  [⟨0, ⟨7,0⟩, .run (.park 1)⟩, ⟨1, ⟨7,1⟩, .reply (.supply true)⟩,
   ⟨0, ⟨7,2⟩, .run (.park 1)⟩]

/-- Even the same handler cannot reuse its old right on a new suspension. -/
theorem replay :
    let stale : Request := ⟨1, ⟨7,1⟩, .reply .cancel⟩
    attempt host again stale = none ∧
    (byId again stale).map view = some ([], [.cancel 7]) := by decide

theorem boundaries :
    let called := step host (start 0 [7]) ⟨0, ⟨7,0⟩, .run (.call 1)⟩
    let close : Request := ⟨0, ⟨7,0⟩, .run .finish⟩
    attempt host called ⟨0, ⟨7,1⟩, .run .finish⟩ = none ∧
    attempt host called ⟨1, ⟨7,1⟩, .run .finish⟩ = none ∧
    view (run host (start 0 [7,7]) [close,close]) =
      ([], [.finish 7 false, .finish 7 false]) := by decide

end Challenge
end PhaseZero.Transfer
