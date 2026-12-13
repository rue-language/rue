/-!
A per-function model of whole-owner lifetimes. The bridge in OwnershipCheck.lean
turns a *typed* program into these actions. An issue creates a live owner
binding (including a parameter, move or removal destination). A take ends
it by drop, return, pack, move, insertion, replacement or a consuming call.
An observation needs the binding to be live. One binding can represent
several owned allocations.

The checker makes no assumptions about comparisons or loop bounds. The
path theorem quantifies over either choice of each branch and any finite
number of iterations, including early returns. Panics abort the process,
so there is no normal-return obligation for a trap.
-/
namespace Ownership

abbrev Live := List String

inductive Action where
  | issue (x : String)
  | take (x : String)
  | observe (x : String)
  deriving DecidableEq, Repr

def step (s : Live) : Action → Option Live
  | .issue x => if x ∈ s then none else some (x :: s)
  | .take x => if x ∈ s then some (s.erase x) else none
  | .observe x => if x ∈ s then some s else none

def replay (s : Live) : List Action → Option Live
  | [] => some s
  | a :: rest => (step s a).bind fun t => replay t rest

inductive Flow where
  | actions (xs : List Action)
  | ret
  | seq (a b : Flow)
  | fork (a b : Flow)
  | loop (body : Flow)
  deriving Repr

/-- The outer none means a bad plan. An inner none means every path
returned. At a join, all paths continuing must have identical owners. -/
def merge : Option Live → Option Live → Option (Option Live)
  | none, t | t, none => some t
  | some l, some r => if l = r then some (some l) else none

def verify : Flow → Live → Option (Option Live)
  | .actions xs, s => some <$> replay s xs
  | .ret, s => if s = [] then some none else none
  | .seq a b, s => do
      match ← verify a s with
      | none => return none
      | some t => verify b t
  | .fork a b, s => do
      let l ← verify a s
      let r ← verify b s
      merge l r
  | .loop b, s => do
      merge (some s) (← verify b s)

/-- A syntactic path need not be feasible, or even ownership-safe.
The final Boolean says whether this path has already returned. -/
inductive Path : Flow → List Action → Bool → Prop where
  | actions (xs) : Path (.actions xs) xs false
  | ret : Path .ret [] true
  | early : Path a xs true → Path (.seq a b) xs true
  | next : Path a xs false → Path b ys r → Path (.seq a b) (xs ++ ys) r
  | left : Path a xs r → Path (.fork a b) xs r
  | right : Path b xs r → Path (.fork a b) xs r
  | zero : Path (.loop b) [] false
  | exit : Path b xs true → Path (.loop b) xs true
  | again : Path b xs false → Path (.loop b) ys r → Path (.loop b) (xs ++ ys) r

theorem replay_append (s : Live) (xs ys : List Action) :
    replay s (xs ++ ys) = (replay s xs).bind (fun t => replay t ys) := by
  induction xs generalizing s with
  | nil => rfl
  | cons a rest ih =>
    simp only [List.cons_append, replay]
    cases step s a with
    | none => rfl
    | some t => exact ih t

def Post (s : Live) (xs : List Action) (r : Bool) (out : Option Live) : Prop :=
  if r then replay s xs = some [] else ∃ t, replay s xs = some t ∧ out = some t

theorem merge_post {l r out : Option Live} (h : merge l r = some out)
    {s xs b} (one : Post s xs b l ∨ Post s xs b r) : Post s xs b out := by
  cases l <;> cases r <;> cases b <;> simp [merge, Post] at *
  all_goals grind

theorem path_safe {f : Flow} {xs : List Action} {r : Bool} (p : Path f xs r)
    {s : Live} {out : Option Live} (ok : verify f s = some out) : Post s xs r out := by
  induction p generalizing s out with
  | actions xs =>
    simp only [verify, Functor.map, Option.map_eq_some_iff] at ok
    obtain ⟨t, ht, rfl⟩ := ok
    exact ⟨t, ht, rfl⟩
  | ret =>
    simp [verify] at ok
    exact congrArg some ok.1
  | early _ ih =>
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, h, _⟩ := ok
    have earlier := ih h
    exact earlier
  | next _ _ ih₁ ih₂ =>
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, first, rest⟩ := ok
    obtain ⟨t, h, rfl⟩ := ih₁ first
    unfold Post
    rw [replay_append, h, Option.bind_some]
    exact ih₂ rest
  | left _ ih =>
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, h, _, _, hm⟩ := ok
    exact merge_post hm (.inl (ih h))
  | right _ ih =>
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, _, _, h, hm⟩ := ok
    exact merge_post hm (.inr (ih h))
  | zero =>
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, _, hm⟩ := ok
    exact merge_post hm (.inl ⟨s, rfl, rfl⟩)
  | exit _ ih =>
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, h, _⟩ := ok
    have earlier := ih h
    exact earlier
  | again _ _ ih₁ ih₂ =>
    have loop := ih₂ ok
    simp only [verify, Bind.bind, Option.bind_eq_some_iff] at ok
    obtain ⟨_, h, hm⟩ := ok
    obtain ⟨t, ht, rfl⟩ := ih₁ h
    simp only [merge] at hm
    split at hm
    · rename_i same
      unfold Post
      rw [replay_append, ht, ← same, Option.bind_some]
      exact loop
    · contradiction

/-- The actual verifier checks complete functions from no live bindings,
counting the synthetic issues on entry and the transfer on return. -/
def accepted (f : Flow) : Prop := verify f [] = some none

theorem all_returns {f xs r} (ok : accepted f) (p : Path f xs r) :
    r = true ∧ replay [] xs = some [] := by
  have h := path_safe p ok
  cases r <;> simp_all [Post]

theorem step_balance (x : String) {s a t} (h : step s a = some t) :
    s.count x + [a].count (.issue x) = t.count x + [a].count (.take x) := by
  cases a with
  | issue y =>
    simp [step] at h
    rw [← h.2]
    simp [List.count_cons, Nat.add_comm]
  | take y =>
    simp [step] at h
    rw [← h.2]
    have hp := List.count_pos_iff.mpr h.1
    by_cases eq : y = x
    · subst y
      simp [List.count_erase_self]
      omega
    · simp [List.count_erase, eq]
  | observe y =>
    simp [step] at h
    rw [← h.2]
    simp

theorem replay_balance (x : String) {s xs t} (h : replay s xs = some t) :
    s.count x + xs.count (.issue x) = t.count x + xs.count (.take x) := by
  induction xs generalizing s with
  | nil => simp [replay] at h; simp [h]
  | cons a rest ih =>
    rw [replay, Option.bind_eq_some_iff] at h
    obtain ⟨u, step_ok, rest_ok⟩ := h
    have first := step_balance x step_ok
    have more := ih rest_ok
    rw [show a :: rest = [a] ++ rest from rfl, List.count_append, List.count_append]
    omega

/-- Every issued binding is consumed on every returning path, even when
the same instruction can be executed many times. -/
theorem balanced {f xs r} (x : String) (ok : accepted f) (p : Path f xs r) :
    xs.count (.issue x) = xs.count (.take x) := by
  simpa using replay_balance x (all_returns ok p).2

theorem preserves_unique {s xs t} (unique : s.Nodup) (h : replay s xs = some t) :
    t.Nodup := by
  induction xs generalizing s with
  | nil => simp [replay] at h; exact h ▸ unique
  | cons a rest ih =>
    rw [replay, Option.bind_eq_some_iff] at h
    obtain ⟨u, step_ok, rest_ok⟩ := h
    apply ih _ rest_ok
    cases a <;> simp [step] at step_ok <;> rw [← step_ok.2]
    · exact List.nodup_cons.mpr ⟨step_ok.1, unique⟩
    · exact unique.erase _
    · exact unique

/-- Count equality alone would allow use before creation or double
release. Immediately before every read or transfer, *exactly one*
binding with that name is live. -/
theorem exactly_one {f r} (x : String) (before after : List Action)
    (a : Action) (use : a = .take x ∨ a = .observe x) (ok : accepted f)
    (p : Path f (before ++ a :: after) r) :
    ∃ s, replay [] before = some s ∧ s.count x = 1 := by
  have safe := (all_returns ok p).2
  rw [replay_append, Option.bind_eq_some_iff] at safe
  obtain ⟨s, valid, tail⟩ := safe
  have unique := preserves_unique (by simp) valid
  rw [replay, Option.bind_eq_some_iff] at tail
  obtain ⟨_, event, _⟩ := tail
  have mem : x ∈ s := by
    rcases use with h | h <;> rw [h] at event <;> simp [step] at event <;> exact event.1
  have h := List.count_eq_zero.mpr (unique.not_mem_erase (a := x))
  rw [List.count_erase_self] at h
  have pos := List.count_pos_iff.mpr mem
  exact ⟨s, valid, by omega⟩

/-- No observation or second transfer can follow a take unless this
binding has been issued anew. In particular, projecting a call as all
takes followed by all observations rejects taking a borrowed root,
regardless of the source order of its arguments. -/
theorem no_reuse {f r} (x : String) (before between after : List Action)
    (a : Action) (use : a = .take x ∨ a = .observe x) (ok : accepted f)
    (p : Path f (before ++ .take x :: (between ++ a :: after)) r) :
    .issue x ∈ between := by
  obtain ⟨s, hs, count₁⟩ := exactly_one x before _ _ (.inl rfl) ok p
  have regroup : Path f ((before ++ .take x :: between) ++ a :: after) r := by
    simpa using p
  obtain ⟨t, ht, count₂⟩ := exactly_one x _ _ _ use ok regroup
  rw [replay_append, hs, Option.bind_some] at ht
  have h := replay_balance x ht
  simp [count₁, count₂] at h
  apply List.count_pos_iff.mp
  omega

end Ownership
