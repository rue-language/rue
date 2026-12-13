import Std

/-!
A generic, stopping traversal. We observe the exact output and ordered
effect trace of the monitored vs erased execution. Across *different*
providers we promise only a bound, permitted effects, a reusable callback
state, and the ordered sequence of outstanding ownership obligations.

The input item stays with the caller on a stop. Thus representation changes
may range over arbitrary A and B, state S, key K, grants G and events E.
The private invariant may mention the grant. No traversal premise can
inspect how a callback is implemented.
-/
namespace PhaseZero.Abstract

structure Policy (G E : Type) where
  access : G → Bool
  allows : E → Bool
  limit : Nat

structure Reply (S B E : Type) where
  state : S
  events : List E
  converted : Option (B × UInt8)
  deriving Repr, DecidableEq

structure Output (S A B E : Type) where
  state : S
  events : List E
  done : List (B × UInt8)
  pending : List A
  deriving Repr, DecidableEq

variable {S A B E G K : Type}
abbrev Monitor (G S A B E : Type) := G → S → A → Option (Reply S B E)
abbrev Worker (S A B E : Type) := S → A → Reply S B E

/-- A separate body obligation. Refusal and explicit stop have different
meanings. The latter may change state and emit effects. -/
def Verified (p : Policy G E) (pre : A → K) (post : B → K) (inv : G → S → Prop)
    (mon : Monitor G S A B E) (work : Worker S A B E) : Prop :=
  ∀ g, p.access g → ∀ s, inv g s → ∀ a,
    let r := work s a
    mon g s a = some r ∧ inv g r.state ∧
    (∀ e ∈ r.events, p.allows e = true) ∧
    ∀ y, r.converted = some y → post y.1 = pre a ∧ y.2.toNat ≤ p.limit

def prepend (es : List E) (y : B × UInt8) (o : Output S A B E) : Output S A B E :=
  { o with events := es ++ o.events, done := y :: o.done }

def monitor (op : Monitor G S A B E) (g : G) (s : S) :
    List A → Option (Output S A B E)
  | [] => some ⟨s, [], [], []⟩
  | a :: rest => do
    let r ← op g s a
    match r.converted with
    | none => return ⟨r.state, r.events, [], a :: rest⟩
    | some y => return prepend r.events y (← monitor op g r.state rest)

def walk (op : Worker S A B E) (s : S) : List A → Output S A B E
  | [] => ⟨s, [], [], []⟩
  | a :: rest =>
    let r := op s a
    match r.converted with
    | none => ⟨r.state, r.events, [], a :: rest⟩
    | some y => prepend r.events y (walk op r.state rest)

structure Account (p : Policy G E) (pre : A → K) (post : B → K)
    (xs : List A) (o : Output S A B E) : Prop where
  debts : o.done.map (fun y => post y.1) ++ o.pending.map pre = xs.map pre
  unvisited : o.pending = xs.drop o.done.length
  bounded : ∀ y ∈ o.done, y.2.toNat ≤ p.limit
  allowed : ∀ e ∈ o.events, p.allows e = true

variable {p : Policy G E} {pre : A → K} {post : B → K} {inv : G → S → Prop}
  {mon : Monitor G S A B E} {work : Worker S A B E}

/-- One proof for every input length, grant, state representation and
callback satisfying the public policy. No equality of the outputs of two
different providers follows. -/
theorem substitute (law : Verified p pre post inv mon work) {g : G}
    (auth : p.access g) {s : S} (good : inv g s) (xs : List A) :
    let o := walk work s xs
    monitor mon g s xs = some o ∧ inv g o.state ∧ Account p pre post xs o := by
  induction xs generalizing s with
  | nil =>
    exact ⟨rfl, good, rfl, rfl, by simp [walk], by simp [walk]⟩
  | cons a xs ih =>
    obtain ⟨eq, next, allowed, item⟩ := law g auth s good a
    simp only [walk, monitor, eq, bind, pure, Option.bind_some]
    cases hy : (work s a).converted with
    | none => exact ⟨rfl, next, rfl, rfl, by simp, allowed⟩
    | some y =>
      obtain ⟨key, limit⟩ := item y hy
      obtain ⟨sim, valid, acct⟩ := ih next
      simp only [sim, Option.bind_some]
      refine ⟨trivial, valid, ?_, ?_, ?_, ?_⟩
      · simp [prepend, key, acct.debts]
      · simpa [prepend] using acct.unvisited
      · intro z mem
        rcases List.mem_cons.mp mem with rfl | hm
        · exact limit
        · exact acct.bounded z hm
      · intro e mem
        exact (List.mem_append.mp mem).elim (allowed e) (acct.allowed e)

/-- An unchanged client has only a public upper bound to discharge
its arithmetic precondition. No knowledge of the provider enters. -/
theorem add_safe {xs : List A} {o : Output S A B E}
    (a : Account p pre post xs o) {k : UInt8} (fits : p.limit + k.toNat < 256) :
    ∀ y ∈ o.done, (y.2 + k).toNat = y.2.toNat + k.toNat := by
  intro y mem
  have bound := a.bounded y mem
  rw [UInt8.toNat_add, Nat.mod_eq_of_lt (by omega)]

end PhaseZero.Abstract
