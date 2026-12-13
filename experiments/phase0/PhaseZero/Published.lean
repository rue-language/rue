import PhaseZero.Abstract
import PhaseZero.Numbers

/-!
A linking experiment. The provider checks its private arithmetic body once
against a deliberately declared interface. The client receives only three
fields. The same published interface can cover implementations with
different numeric results. A poll can stop a callback and a stop can log
the identity of the unconverted item. The model counts down a total
source of successful polls. No host I/O is performed.
-/
namespace PhaseZero.Published
open Abstract

structure Promise where
  poll : Bool
  log : Bool
  bound : UInt8
  deriving Repr, DecidableEq

def permits (need supplied : Bool) := !need || supplied

def Promise.policy (d : Promise) (K : Type) : Policy Bool K :=
  ⟨permits d.poll, fun _ => d.log, d.bound.toNat⟩

structure Body where
  polls : Bool
  logsOnStop : Bool
  code : Block Numbers.Op
  deriving Repr

/-- Only this side of the boundary traverses the body. Conservative for
dead stopping paths. A stronger private bound stays private. -/
def publish (b : Body) (d : Promise) : Bool :=
  permits b.polls d.poll && permits b.logsOnStop d.log &&
    match Numbers.check b.code 255 with
    | none => false
    | some n => decide (n ≤ d.bound.toNat)

/-- A client supplies an actual permission, budget and increment. -/
def link (d : Promise) (grant logs : Bool) (k : UInt8) : Bool :=
  permits d.poll grant && permits d.log logs && decide (d.bound.toNat + k.toNat < 256)

variable {K : Type}

abbrev Item (K : Type) := K × UInt8

def stopReply (b : Body) (key : K) : Reply Nat K K :=
  ⟨0, if b.logsOnStop then [key] else [], none⟩

def converted (n : Nat) (key : K) (y : UInt8) : Reply Nat K K :=
  ⟨n, [], some (key, y)⟩

def reference (b : Body) (g : Bool) (n : Nat) (a : Item K) : Option (Reply Nat K K) :=
  if permits b.polls g then
    if b.polls && n == 0 then some (stopReply b a.1)
    else match Numbers.monitor b.code a.2.toNat with
      | some (.ok v) => some (converted (if b.polls then n-1 else n) a.1 v.toUInt8)
      | _ => none
  else none

/-- A well-checked code body cannot take the overflow arm. Leaving an
unconditional zero there makes the simulation obligation visible. -/
def worker (b : Body) (n : Nat) (a : Item K) : Reply Nat K K :=
  if b.polls && n == 0 then stopReply b a.1
  else
    let v := match Numbers.execute b.code a.2 with
      | .ok y => y
      | .overflow => 0
    converted (if b.polls then n-1 else n) a.1 v

theorem permission {a b c : Bool} (ab : permits a b) (bc : permits b c) :
    permits a c := by
  cases a <;> cases b <;> cases c <;> simp_all [permits]

theorem certified (K : Type) {b : Body} {d : Promise} (ok : publish b d) :
    Verified (d.policy K) Prod.fst id (fun _ _ => True)
      (reference b) (worker b) := by
  intro g perm n _ a
  unfold publish at ok
  cases check : Numbers.check b.code 255 with
  | none => simp [check] at ok
  | some z =>
    simp [check] at ok
    obtain ⟨⟨auth, log⟩, le⟩ := ok
    have access := permission auth perm
    have input : a.2.toNat ≤ 255 := Nat.le_of_lt_succ a.2.toNat_lt
    obtain ⟨y, exec, ref, bound⟩ := Numbers.infallible b.code check input
    by_cases stops : (b.polls && n == 0) = true
    · cases logs : b.logsOnStop <;>
        simp [logs, permits] at log <;>
        simp [reference, worker, access, stops, stopReply, logs, Promise.policy, log]
    · simp [reference, worker, access, stops, exec, ref, converted,
        Promise.policy, Nat.le_trans bound le]

/-- Link uses only the signature. This conclusion holds for *any* checked
body and every input length, including a stop at the first item. -/
theorem client {b : Body} {d : Promise} (ok : publish b d) {g logs : Bool} {k : UInt8}
    (linked : link d g logs k) (n : Nat) (xs : List (Item K)) :
    let out := walk (worker b) n xs
    monitor (reference b) g n xs = some out ∧
    Account (d.policy K) Prod.fst id xs out ∧
    (∀ e ∈ out.events, logs = true) ∧
    ∀ y ∈ out.done, (y.2 + k).toNat = y.2.toNat + k.toNat := by
  simp only [link, Bool.and_eq_true, decide_eq_true_eq] at linked
  obtain ⟨⟨auth, budget⟩, fits⟩ := linked
  obtain ⟨sim, _, acct⟩ := substitute (certified K ok) auth (s := n) trivial xs
  refine ⟨sim, acct, ?_, add_safe acct fits⟩
  intro e mem
  have called : d.log = true := acct.allowed e mem
  simpa [permits, called] using budget

namespace Example

def narrow : Body := ⟨true,false,.seq (.one .half) (.one .half)⟩
def wide : Body := ⟨true,false,.one .half⟩
def logging : Body := {wide with logsOnStop := true}
def plain : Body := ⟨false,false,.skip⟩
def api : Promise := ⟨true,false,127⟩
def logApi : Promise := {api with log := true}
def four : List (Item Nat) := [(1,255),(2,128),(3,4),(4,12)]

theorem edits :
    publish narrow api = true ∧ publish wide api = true ∧
    link api true false 128 = true ∧
    (walk (worker narrow) 2 four).done = [(1,63),(2,32)] ∧
    (walk (worker wide) 2 four).done = [(1,127),(2,64)] ∧
    (walk (worker wide) 2 four).pending = [(3,4),(4,12)] ∧
    (walk (worker wide) 2 four).events = [] ∧
    link api true false 192 = false ∧
    link {api with bound := 191} true false 128 = false ∧
    link api false false 128 = false ∧
    monitor (reference wide) false 2 four = none ∧
    publish logging api = false ∧ publish logging logApi = true ∧
    link logApi true false 128 = false ∧
    (walk (worker logging) 2 four).events = [3] := by decide

/-- If an inferred private fact escapes, the second permitted body breaks
a caller admitted with that fact. If a declaration is simply trusted, even
the first client can wrap. -/
theorem stale :
    let leaked := {api with bound := 63}
    publish narrow leaked = true ∧ link leaked true false 192 = true ∧
    publish wide leaked = false ∧
    ((walk (worker wide) 2 four).done.map fun y => y.2 + 192) = [63,0] ∧
    publish plain api = false ∧
    ((walk (worker plain) 2 four).done.map fun y => y.2 + 128) = [127,0,132,140] := by
  decide

end Example
end PhaseZero.Published
