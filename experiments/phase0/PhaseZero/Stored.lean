import PhaseZero.Views
import PhaseZero.Published
import PhaseZero.Footprint

/-!
One client of three interfaces. Store the leases with independent metadata.
The producer may advance and close. At the new boundary convert metadata
with an arbitrary verified callback, including an early stop. Can the caller
still read the old bytes and reclaim the whole allocation? This case gives
the routine all live leases. The traversal passes no mutable book or
storage argument. Separation of authority relies on the interpretation
of inputs, private state and events.
-/
namespace PhaseZero.Stored
open Views Abstract Footprint

def drain (ls : List Lease) (fresh : Bytes) := ls.map Op.drop ++ [.recycle fresh]

def replaced (b : Book) (fresh : Bytes) : Book :=
  ⟨⟨b.origin.address, b.origin.generation + 1⟩, fresh.length, none, b.next, []⟩

/-- Even a permutation of the ledger works. A copied name would leave
the second drop without permission. -/
theorem release {b : Book} (closed : b.cursor = none) (unique : b.live.Nodup)
    {ls : List Lease} (exactly : b.live.Perm ls) (fresh : Bytes) :
    check b (drain ls fresh) = some (replaced b fresh) := by
  induction ls generalizing b with
  | nil =>
    have empty := exactly.eq_nil
    simp [check, drain, step, closed, empty, replaced]
  | cons l ls ih =>
    have mem : l ∈ b.live := exactly.mem_iff.mpr List.mem_cons_self
    have absent := (List.nodup_cons.mp (exactly.nodup unique)).1
    let keep := fun k : Lease => decide (k ≠ l)
    have tail : ls.filter keep = ls := by
      apply List.filter_eq_self.mpr
      intro k hk
      exact decide_eq_true (fun h => absent (h ▸ hk))
    have fewer : (b.live.filter keep).Perm ls := by
      have same := exactly.filter keep
      simpa [List.filter_cons_of_neg (show ¬ keep l = true by simp [keep]), tail] using same
    have result := ih (b := {b with live := b.live.filter keep})
      closed (List.Pairwise.filter _ unique) fewer
    change check b (.drop l :: drain ls fresh) = _
    rw [check, show step b (.drop l) = some {b with live := b.live.filter keep} by
      simp [step, mem, keep]]
    exact result

variable {S A B E G : Type}

def returned (pre : A → Lease) (post : B → Lease) (o : Output S A B E) :=
  o.done.map (fun y => post y.1) ++ o.pending.map pre

/-- No reference to a callback definition. Check the surrounding trace
once. On either outcome every returned lease keeps its original reads.
The client can then release them once each, in result order, and reuse
the address. Authorities retained or sent by the callback are disjoint
from these claims under the supplied interpretation. -/
theorem pipeline {b c : Book} {data : Bytes} {ops : List Op}
    (valid : Valid b data) (changes : check b ops = some c) (closed : c.cursor = none)
    {p : Policy G E} {pre : A → Lease} {post : B → Lease} {inv : G → S → Prop}
    {mon : Monitor G S A B E} {work : Worker S A B E} {m : Meaning S E Lease}
    (law : Verified p pre post inv mon work) (bal : Balanced m p inv work)
    {g : G} (auth : p.access g) {s : S} (good : inv g s) {xs : List A}
    (old : ∀ l ∈ xs.map pre, l.serial < b.next)
    (held : c.live.Perm (xs.map pre))
    (apart : (xs.map pre ++ m.privateKeys s).Nodup) (fresh : Bytes) :
    let o := walk work s xs
    let ls := returned pre post o
    monitor mon g s xs = some o ∧
    (ls ++ (o.events.flatMap m.delivered ++ m.privateKeys o.state)).Nodup ∧
    (∀ l ∈ ls, ∀ i < l.span.width,
      ∃ x, read b data l i = some x ∧ read c (run data ops) l i = some x) ∧
    check c (drain ls fresh) = some (replaced c fresh) := by
  obtain ⟨sim, _, acct⟩ := substitute law auth good xs
  have unique := (conserve law bal auth good xs [] (by simpa using apart)).2
  dsimp only [returned]
  refine ⟨sim, by simpa using unique, ?_, ?_⟩
  · rw [acct.debts]
    intro l mem i hi
    have after := held.mem_iff.mpr mem
    have before := ((trace valid changes).older l after (old l mem)).1
    exact stable valid changes before after hi
  · rw [acct.debts]
    exact release closed (trace valid changes).valid.distinct held fresh

/-- The concrete grant is a polling bit. Its counter and its log of
names carry no lease rights. -/
def inert : Meaning Nat Lease Lease := ⟨fun _ => [], fun _ => []⟩

theorem inert_ok (w : Worker Nat A Lease Lease) (p : Policy Bool Lease) :
    Balanced inert p (fun _ _ => True) w := by
  intro g auth s good a
  simp [inert]

namespace Example
open Published
open Views.Example

def leases : List (Item Lease) := [(a,254), (b,240)]
def prior : Book := ⟨p,4,some 2,2,[b,a]⟩
def later : Book := ⟨p,4,none,3,[b,a]⟩
def edits : List Op := [.take 1, .close, .drop t, .write 2 99]
def result := walk (worker Published.Example.wide) 1 leases

theorem retained :
    check book [.take 2, .dup a] = some prior ∧
    check prior edits = some later ∧
    result.done = [(a,127)] ∧ result.pending = [(b,240)] ∧
    read later (run data edits) b 1 = some 20 ∧
    check later (drain (returned Prod.fst id result) [8]) = some (replaced later [8]) ∧
    check later (drain [a] [8]) = none ∧ check later (drain [a,a] [8]) = none := by
  decide

/-- Instantiate all premises with a concrete stored pair and *any*
provider passing the public test. No inspection of that provider here. -/
theorem reusable {body : Body} (ok : publish body Published.Example.api) (n : Nat)
    (fresh : Bytes) :
    let o := walk (worker body) n leases
    Abstract.monitor (reference body) true n leases = some o ∧
    check later (drain (returned Prod.fst id o) fresh) = some (replaced later fresh) := by
  have valid : Valid prior data :=
    (trace (start p data) (ops := [.take 2, .dup a]) retained.1).valid
  have full := pipeline valid retained.2.1 rfl (certified Lease ok)
    (inert_ok _ _) (g := true) rfl (s := n) trivial (xs := leases)
    (by simp [leases, a, b, prior]) (List.Perm.swap a b [])
    (by simp [leases, inert, a, b]) fresh
  exact ⟨full.1, full.2.2.2⟩

end Example
end PhaseZero.Stored
