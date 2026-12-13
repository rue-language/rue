import Std

/-!
Can a fallible owning-buffer constructor use one initialized count?

Each call has a finite sequence of visible effects, then produces one owner or
stops. Stopping may report an error or cancellation. The call has already
cleaned up its own temporaries. Effects through the stopping call persist.
The reference uses nested scopes and releases earlier owners on unwinding.
The builder reserves all slots first and publishes only a full buffer.
Reverse construction order is a policy for *partial* construction. Forward
destruction of a published buffer is a separate operation.

The count works because publication of each new slot is atomic with the
increment and filling is left to right. Out-of-order writes would need
another invariant, for example a bitmap. We assume successful reservation,
total destructors and cancellation only at call boundaries. Slots and
destructor events are logical, with no layout, allocator or machine overflow
semantics. Scripts describe realized call outcomes. They do not prove
freshness of supplied owner identities or protect a copied builder state.
-/
namespace PhaseZero.Init

inductive Stop where
  | error (code : Nat)
  | cancelled
  deriving Repr, DecidableEq

structure Built where
  effects : List Nat
  id : Nat
  deriving Repr, DecidableEq

inductive Attempt where
  | ok (item : Built)
  | halt (effects : List Nat) (reason : Stop)
  deriving Repr, DecidableEq

inductive Event where
  | effect (value : Nat)
  | acquire (id : Nat)
  | halt (reason : Stop)
  | release (id : Nat)
  | free
  deriving Repr, DecidableEq

def Built.log (item : Built) : List Event :=
  item.effects.map Event.effect ++ [.acquire item.id]

inductive Outcome where
  | ready (ids : List Nat)
  | stopped (reason : Stop)
  deriving Repr, DecidableEq

structure Observation where
  result : Outcome
  events : List Event
  deriving Repr, DecidableEq

/-- Each recursive scope owns just one element. Success moves it to the
result. Failure runs its destructor after all inner scopes have exited. -/
private def scopes : List Attempt → Observation
  | [] => ⟨.ready [], []⟩
  | .halt effects reason :: _ =>
    ⟨.stopped reason, effects.map Event.effect ++ [.halt reason]⟩
  | .ok item :: more =>
    let tail := scopes more
    match tail.result with
    | .ready ids => ⟨.ready (item.id :: ids), item.log ++ tail.events⟩
    | .stopped reason =>
      ⟨.stopped reason, item.log ++ tail.events ++ [.release item.id]⟩

/-- The outermost scope owns the reservation. -/
def direct (calls : List Attempt) : Observation :=
  let out := scopes calls
  match out.result with
  | .ready _ => out
  | .stopped _ => { out with events := out.events ++ [.free] }

/-- A refused operation returns none. Application errors remain observable
successful executions of the protocol. -/
structure Ops (σ : Type) where
  reserve : Nat → σ
  push : σ → Nat → Option σ
  finish : σ → Option (List Nat)
  abort : σ → Option (List Event)

/-- Obligations for substituting a storage primitive. The abstract contents
and remaining capacity are ghost arguments. Neither is passed to push. -/
structure Laws {σ : Type} (ops : Ops σ)
    (inv : σ → List Nat → Nat → Prop) : Prop where
  reserve : ∀ n, inv (ops.reserve n) [] n
  push : ∀ s ids n x, inv s ids (n+1) →
    ∃ t, ops.push s x = some t ∧ inv t (ids ++ [x]) n
  finish : ∀ s ids, inv s ids 0 → ops.finish s = some ids
  abort : ∀ s ids n, inv s ids n →
    ops.abort s = some (ids.reverse.map Event.release ++ [.free])

variable {σ : Type}

def loop (ops : Ops σ) (s : σ) : List Attempt → Option Observation
  | [] => do
    let ids ← ops.finish s
    return ⟨.ready ids, []⟩
  | .halt effects reason :: _ => do
    let drops ← ops.abort s
    return ⟨.stopped reason, effects.map Event.effect ++ [.halt reason] ++ drops⟩
  | .ok item :: more => do
    let next ← ops.push s item.id
    let out ← loop ops next more
    return { out with events := item.log ++ out.events }

def build (ops : Ops σ) (calls : List Attempt) : Option Observation :=
  loop ops (ops.reserve calls.length) calls

/-- Open scopes outside the current call either contribute to the returned
buffer or unwind after the inner scopes. -/
private def outer (ids : List Nat) (out : Observation) : Observation :=
  match out.result with
  | .ready tail => ⟨.ready (ids ++ tail), out.events⟩
  | .stopped reason =>
    ⟨.stopped reason, out.events ++ ids.reverse.map Event.release ++ [.free]⟩

variable {ops : Ops σ} {inv : σ → List Nat → Nat → Prop}

private theorem loop_correct (laws : Laws ops inv) (s : σ) (ids : List Nat)
    (calls : List Attempt) (valid : inv s ids calls.length) :
    loop ops s calls = some (outer ids (scopes calls)) := by
  induction calls generalizing s ids with
  | nil =>
    simp [loop, laws.finish s ids valid, scopes, outer]
  | cons call more ih =>
    cases call with
    | halt effects reason =>
      simp [loop, laws.abort s ids _ valid, scopes, outer]
    | ok item =>
      obtain ⟨t, pushed, preserved⟩ := laws.push s ids more.length item.id valid
      cases h : (scopes more).result <;>
        simp [loop, pushed, ih t _ preserved, scopes, outer, h]

/-- Exact result, error payload and ordered trace for every finite script.
In particular no intermediate push, finish or abort can be refused. -/
theorem simulation (laws : Laws ops inv) (calls : List Attempt) :
    build ops calls = some (direct calls) := by
  rw [build, loop_correct laws _ _ _ (laws.reserve _)]
  unfold direct
  generalize scopes calls = out
  obtain ⟨result, events⟩ := out
  cases result <;> simp [outer]

/-- The first failure commits its effects and stops the iterator. Each
successful call contributes exactly one release, including when ids repeat.
For per-owner uniqueness the supplied ids must be distinct. -/
theorem unwind (laws : Laws ops inv) (items : List Built)
    (effects : List Nat) (reason : Stop) (more : List Attempt) :
    build ops (items.map Attempt.ok ++ .halt effects reason :: more) =
      some ⟨.stopped reason, items.flatMap Built.log ++ effects.map Event.effect ++
        [.halt reason] ++ (items.map Built.id).reverse.map Event.release ++ [.free]⟩ := by
  have stopped : scopes (items.map Attempt.ok ++ .halt effects reason :: more) =
      ⟨.stopped reason, items.flatMap Built.log ++ effects.map Event.effect ++
        [.halt reason] ++ (items.map Built.id).reverse.map Event.release⟩ := by
    induction items with
    | nil => simp [scopes]
    | cons x xs ih => simp [scopes, ih]
  simp [simulation laws, direct, stopped]

/-- A fully constructed buffer transfers its owners in input order with no
early releases. This includes a length-zero reservation. -/
theorem publish (laws : Laws ops inv) (items : List Built) :
    build ops (items.map Attempt.ok) =
      some ⟨.ready (items.map Built.id), items.flatMap Built.log⟩ := by
  have ready : scopes (items.map Attempt.ok) =
      ⟨.ready (items.map Built.id), items.flatMap Built.log⟩ := by
    induction items with
    | nil => rfl
    | cons x xs ih => simp [scopes, ih]
  simp [simulation laws, direct, ready]

/-- The state at a successful intermediate program point, before either
terminal operation. -/
def writes (ops : Ops σ) (s : σ) : List Nat → Option σ
  | [] => some s
  | x :: xs => (ops.push s x).bind fun next => writes ops next xs

theorem writes_preserve (laws : Laws ops inv) (s : σ) (live xs : List Nat)
    (remaining : Nat) (valid : inv s live (xs.length + remaining)) :
    ∃ t, writes ops s xs = some t ∧ inv t (live ++ xs) remaining := by
  induction xs generalizing s live with
  | nil => exact ⟨s, rfl, by simpa using valid⟩
  | cons x xs ih =>
    rw [List.length_cons, Nat.succ_add] at valid
    obtain ⟨t, pushed, preserved⟩ := laws.push s live _ x valid
    simpa [writes, pushed] using ih t _ preserved

/-- Split a running loop at any successful prefix. The returned intermediate
state satisfies the same abstraction relation with the suffix's capacity.
Resuming it once and prefixing the effects already performed gives exactly
the original run. No destructor has run at the cut. -/
theorem stage (laws : Laws ops inv) (s : σ) (live : List Nat)
    (items : List Built) (rest : List Attempt)
    (valid : inv s live (items.length + rest.length)) :
    ∃ t, writes ops s (items.map Built.id) = some t ∧
      inv t (live ++ items.map Built.id) rest.length ∧
      loop ops s (items.map Attempt.ok ++ rest) =
        (loop ops t rest).map (fun out =>
          { out with events := items.flatMap Built.log ++ out.events }) := by
  induction items generalizing s live with
  | nil => exact ⟨s, rfl, by simpa using valid, by simp⟩
  | cons x xs ih =>
    rw [List.length_cons, Nat.succ_add] at valid
    obtain ⟨next, pushed, preserved⟩ := laws.push s live _ x.id valid
    obtain ⟨t, wrote, invariant, result⟩ := ih next _ preserved
    refine ⟨t, ?_, ?_, ?_⟩
    · simp [writes, pushed, wrote]
    · simpa using invariant
    · cases h : loop ops t rest <;> simp [loop, pushed, result, h]

/-- A logical slot can be uninitialized. Reading such a slot refuses the
operation, independently of the counter. -/
structure Buffer where
  slots : List (Option Nat)
  used : Nat
  deriving Repr, DecidableEq

def filled (s : Buffer) (ids : List Nat) (left : Nat) : Prop :=
  s.used = ids.length ∧
  s.slots = ids.map some ++ List.replicate left none

def discard (s : Buffer) : Option (List Event) := do
  let ids ← (s.slots.take s.used).mapM id
  return ids.reverse.map Event.release ++ [.free]

def counted : Ops Buffer where
  reserve n := ⟨List.replicate n none, 0⟩
  push s x :=
    if s.used < s.slots.length then
      some ⟨s.slots.set s.used (some x), s.used + 1⟩
    else none
  finish s := s.slots.mapM id
  abort := discard

private theorem read_live (ids : List Nat) :
    (ids.map some).mapM id = some ids := by
  induction ids with
  | nil => rfl
  | cons x xs ih => simp [ih]

theorem counted_laws : Laws counted filled where
  reserve _ := ⟨rfl, rfl⟩
  push s ids n x valid := by
    obtain ⟨used, slots⟩ := valid
    refine ⟨⟨(ids ++ [x]).map some ++ List.replicate n none, ids.length + 1⟩, ?_,
      by simp [filled]⟩
    simp only [counted, used, slots]
    rw [List.set_append_right _ _ (by simp)]
    simp [List.replicate_succ]
  finish s ids valid := by
    simpa [counted, valid.2] using read_live ids
  abort s ids n valid := by
    obtain ⟨used, slots⟩ := valid
    simp only [counted, discard, slots, used]
    rw [List.take_left' (by simp), read_live]
    rfl

/-- At every cut the buffer holds precisely the written prefix followed by
the remaining uninitialized slots. No successful writes are hidden. -/
theorem initialized_prefix (ids : List Nat) (left : Nat) :
    writes counted (counted.reserve (ids.length + left)) ids =
      some ⟨ids.map some ++ List.replicate left none, ids.length⟩ := by
  obtain ⟨⟨slots, used⟩, run, length, layout⟩ :=
    writes_preserve counted_laws _ [] ids left (counted_laws.reserve _)
  simp at length layout
  simpa [length, layout] using run

/-- The concrete monitor also refuses an early publication, even though
the correct loop never tries one. -/
theorem incomplete {s : Buffer} {ids : List Nat} {left : Nat}
    (valid : filled s ids (left+1)) : counted.finish s = none := by
  simp only [counted, valid.2, List.replicate_succ, List.mapM_append, read_live]
  rfl

theorem correct (calls : List Attempt) :
    build counted calls = some (direct calls) :=
  simulation counted_laws calls

namespace Challenges

/-- Mistaking a count for the index of the last initialized element. -/
def short : Ops Buffer :=
  { counted with abort := fun s => discard { s with used := s.used - 1 } }

def long : Ops Buffer :=
  { counted with abort := fun s => discard { s with used := s.used + 1 } }

/-- Left-to-right cleanup releases all owners but changes visible behavior. -/
def forward : Ops Buffer :=
  { counted with abort := fun s => do
      let ids ← (s.slots.take s.used).mapM id
      return ids.map Event.release ++ [.free] }

def failed : List Attempt :=
  [.ok ⟨[3], 10⟩, .ok ⟨[], 20⟩, .halt [4, 5] (.error 7), .ok ⟨[6], 30⟩]

private def beforeCleanup : List Event :=
  [.effect 3, .acquire 10, .acquire 20, .effect 4, .effect 5, .halt (.error 7)]

/-- All three mutations would escape a test checking only the successful
construction path. Two also report the expected application error. -/
theorem off_by_one :
    build counted failed =
      some ⟨.stopped (.error 7), beforeCleanup ++ [.release 20, .release 10, .free]⟩ ∧
    build short failed =
      some ⟨.stopped (.error 7), beforeCleanup ++ [.release 10, .free]⟩ ∧
    build long failed = none := by decide

theorem wrong_order :
    build forward failed =
      some ⟨.stopped (.error 7), beforeCleanup ++ [.release 10, .release 20, .free]⟩ ∧
    build forward failed ≠ some (direct failed) := by decide

/-- No choice of private invariant can certify any of these implementations. -/
theorem cannot_certify (inv : Buffer → List Nat → Nat → Prop) :
    ¬ Laws short inv ∧ ¬ Laws long inv ∧ ¬ Laws forward inv := by
  have leak : build short failed ≠ some (direct failed) := by decide
  have invalid : build long failed ≠ some (direct failed) := by decide
  exact ⟨fun h => leak (simulation h failed), fun h => invalid (simulation h failed),
    fun h => wrong_order.2 (simulation h failed)⟩

example : build counted [.halt [9] .cancelled, .ok ⟨[], 1⟩] =
    some ⟨.stopped .cancelled, [.effect 9, .halt .cancelled, .free]⟩ := by decide

end Challenges
end PhaseZero.Init
