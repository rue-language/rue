import Collections
import OwnershipCheck

/-! Executable ownership rules for sums. Tags are indices in declaration
order. The order of match arms has no bearing on selection. A declaration
is affine when *any* payload can own a resource, while only the active
payload contributes allocation IDs at run time. -/
namespace RueEnums

open RueMachine
open OwnershipCheck (Arm covers branches Piece Scope)

variable {s t : State} {x d : String} {tag : Nat} {v : Value}
         {arms : List Arm} {body : List Instr}

/-- A constructor moves the owner into the sum. Tagging neither
allocates nor drops, and the old binding has disappeared. -/
theorem pack_transfer (p : Program) (child : Block) (tag : Nat)
    (found : s.locals.lookup x = some ⟨v,false⟩) (owned : v.affine = true)
    (fresh : x ≠ d) :
    let value := Value.variant tag true (some v)
    let after := moved s x d value
    step p child (.variant d tag true (some x)) {s with fuel := s.fuel+1} = .ok none after ∧
      after.locals.lookup d = some ⟨value,false⟩ ∧ after.locals.lookup x = none ∧
      value.ids = v.ids ∧ after.heap = s.heap ∧ after.drops = s.drops := by
  intro value after
  refine ⟨?_, List.lookup_cons_self, moved_no_source fresh s value, rfl, rfl, rfl⟩
  simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get,
    EStateM.get, set, MonadStateOf.set, EStateM.set, consume_affine found owned]
  rfl

/-- The selected body runs with exactly its payload, the discriminated
owner gone, and no other state change. This equation covers all body
outcomes, including early return, panic, and empty bodies. -/
theorem match_transfer (p : Program) (child : Block)
    (found : s.locals.lookup x = some ⟨.variant tag true (some v),false⟩)
    (select : arms.lookup tag = some (some d, body)) (fresh : x ≠ d) :
    step p child (.dispatch x arms) {s with fuel := s.fuel+1} =
      child body (moved s x d v) ∧
    (moved s x d v).locals.lookup d = some ⟨v,false⟩ ∧
    (moved s x d v).locals.lookup x = none := by
  refine ⟨?_, List.lookup_cons_self, moved_no_source fresh s v⟩
  simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get,
    EStateM.get, set, MonadStateOf.set, EStateM.set, consume_affine found (by rfl), select]
  rfl

/-- Even an empty tag consumes its binding if a different variant can
own a resource. It binds nothing and performs no speculative cleanup. -/
theorem match_empty (p : Program) (child : Block)
    (found : s.locals.lookup x = some ⟨.variant tag true none,false⟩)
    (select : arms.lookup tag = some (none, body)) :
    step p child (.dispatch x arms) {s with fuel := s.fuel+1} =
      child body {s with locals := erase x s.locals} := by
  simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get,
    EStateM.get, set, MonadStateOf.set, EStateM.set, consume_affine found (by rfl), select]

/-- A release schedule derived only from the active payload. -/
def schedule : Option Value → List Nat
  | none => []
  | some u => u.ids.reverse

private theorem schedule_eq (tag : Nat) (owned : Bool) (payload : Option Value) :
    (Value.variant tag owned payload).ids.reverse = schedule payload := by
  cases payload <;> rfl

/-- Exactly the active payload's resources are released, in reverse
ownership order. This includes empty variants and nested sums. -/
theorem drop_active (s : State) (tag : Nat) (owned : Bool) (payload : Option Value)
    (unique : (schedule payload).Nodup)
    (live : ∀ id ∈ schedule payload, s.heap[id]? = some true) :
    ∃ t, dropValue (.variant tag owned payload) s = .ok () t ∧
      Released s t (schedule payload) := by
  obtain ⟨t, done⟩ := releaseAll_ready unique live
  exact ⟨t, by rw [dropValue, schedule_eq]; exact done, releaseAll_effect done⟩

/-- Replacing a variant can change the payload type and owner count.
Even if the incoming variant has no payload, its binding is consumed.
Only the displaced payload's children are released. -/
theorem replace_active {a i tag' : Nat} {xs : Array Value} {old new : Option Value}
    (src : s.locals.lookup x = some ⟨.buffer a xs,false⟩)
    (active : s.heap[a]? = some true)
    (atIndex : xs[i]? = some (.variant tag true old))
    (incoming : s.locals.lookup d = some ⟨.variant tag' true new,false⟩)
    (unique : (schedule old).Nodup)
    (live : ∀ id ∈ schedule old, s.heap[id]? = some true) :
    let taken := {s with locals := erase d s.locals}
    let updated := Value.buffer a (xs.setIfInBounds i (.variant tag' true new))
    ∃ t, replaceElement x i d s = .ok () (t.bindValue x updated) ∧
      Released taken t (schedule old) := by
  intro taken updated
  obtain ⟨t, dropped, effects⟩ := drop_active taken tag true old unique live
  have received := consume_affine incoming (by cases new <;> rfl)
  exact ⟨t, (replace_effect src active atIndex received dropped).1, effects⟩

/-- A successful coverage check excludes duplicates, rejects unknown
tags, and guarantees that every legal tag has an executable branch. -/
theorem exact_coverage {n : Nat} (h : covers n arms = true) :
    (arms.map Prod.fst).Nodup ∧ ∀ k, (arms.lookup k).isSome = true ↔ k < n := by
  have perm := of_decide_eq_true h
  refine ⟨perm.nodup_iff.mpr List.nodup_range, ?_⟩
  intro k
  rw [List.lookup_isSome_iff, ← List.mem_range, ← perm.mem_iff, List.mem_map]
  constructor
  · rintro ⟨pair, mem, eq⟩
    exact ⟨pair, mem, (eq_of_beq eq).symm⟩
  · rintro ⟨pair, mem, eq⟩
    exact ⟨pair, mem, beq_iff_eq.mpr eq.symm⟩

private theorem path_in_branches {first part : Piece} {rest : List Piece}
    {xs : List Ownership.Action} {r : Bool}
    (s : Scope) (mem : part ∈ first :: rest) (path : Ownership.Path part.flow xs r) :
    Ownership.Path (branches s first rest).flow xs r := by
  induction rest generalizing first with
  | nil =>
    simp only [List.mem_singleton] at mem
    subst first
    exact path
  | cons next rest ih =>
    rw [branches]
    rcases List.mem_cons.mp mem with rfl | later
    · exact .left path
    · exact .right (ih later)

/-- The ownership checker explores *every* arm, even when the input
was syntactically constructed with a known tag. Any path in any arm
respects exactly the live-owner set computed at the join, or it has
already returned with no remaining owners. -/
theorem all_arms {s : Scope} {first part : Piece} {rest : List Piece}
    {xs : List Ownership.Action} {r : Bool} {before : Ownership.Live}
    {after : Option Ownership.Live}
    (ok : Ownership.verify (branches s first rest).flow before = some after)
    (mem : part ∈ first :: rest) (path : Ownership.Path part.flow xs r) :
    Ownership.Post before xs r after :=
  Ownership.path_safe (path_in_branches s mem path) ok

private theorem checked_mem {f : Arm → OwnershipCheck.Check Piece} {ps : List Piece} {a : Arm}
    (ok : arms.mapM f = .ok ps) (mem : a ∈ arms) :
    ∃ part ∈ ps, f a = .ok part := by
  induction arms generalizing ps with
  | nil => contradiction
  | cons first rest ih =>
    cases head : f first <;> cases tail : rest.mapM f <;>
      simp only [List.mapM_cons, Bind.bind, Except.bind, head, tail,
        Pure.pure, Except.pure] at ok <;> try contradiction
    cases ok
    rcases List.mem_cons.mp mem with rfl | later
    · exact ⟨_, List.mem_cons_self .., head⟩
    · obtain ⟨part, there, run⟩ := ih tail later
      exact ⟨part, List.mem_cons_of_mem _ there, run⟩

/-- A checked consuming match has a checked arm for *every* legal tag.
On every corresponding path the original binding is taken before the
selected arm's actions, including for nullary or scalar payloads. -/
theorem dispatch_path {c : OwnershipCheck.Context} {check : OwnershipCheck.Child}
    {env : Scope} {slot : OwnershipCheck.Slot} {vs : List (String × Option String)} {piece : Piece}
    (found : env.lookup x = .ok slot) (decl : c.sums.lookup slot.ty = some vs)
    (owned : c.owner slot.ty = true)
    (ok : OwnershipCheck.instruction c check env (.dispatch x arms) = .ok piece)
    (index : tag < vs.length) :
    ∃ binder body part, arms.lookup tag = some (binder, body) ∧
      OwnershipCheck.arm c check (env.invalidate x) vs (tag, binder, body) = .ok part ∧
      ∀ xs r, Ownership.Path part.flow xs r →
        Ownership.Path piece.flow (.take x :: xs) r := by
  cases valid : covers vs.length arms <;>
    simp only [OwnershipCheck.instruction, Bind.bind, Except.bind, found, decl, valid,
      Bool.not_true, Bool.not_false, if_true, Bool.false_eq_true, if_false,
      throw, throwThe, MonadExceptOf.throw] at ok
  · contradiction
  have has := ((exact_coverage valid).2 tag).mpr index
  obtain ⟨⟨binder, body⟩, hit⟩ := Option.isSome_iff_exists.mp has
  have mem : (tag, binder, body) ∈ arms := by
    obtain ⟨_, _, parts, _⟩ := List.lookup_eq_some_iff.mp hit
    simp [parts]
  cases taken : env.consume c x slot.ty with
  | error => simp [taken] at ok
  | ok result =>
    obtain ⟨next, takes⟩ := result
    obtain ⟨rfl, rfl⟩ := OwnershipCheck.consume_owner owned taken
    cases tested : arms.mapM (OwnershipCheck.arm c check (env.invalidate x) vs) with
    | error => simp [taken, tested] at ok
    | ok pieces =>
      obtain ⟨part, inside, run⟩ := checked_mem tested mem
      cases pieces with
      | nil => contradiction
      | cons first rest =>
        simp only [taken, tested, Pure.pure, Except.pure] at ok
        cases ok
        refine ⟨binder, body, part, hit, run, ?_⟩
        intro xs r path
        exact .next (.actions [.take x]) (path_in_branches (env.invalidate x) inside path)

end RueEnums
