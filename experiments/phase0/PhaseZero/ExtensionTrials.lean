import PhaseZero.Stored
import PhaseZero.Width
import PhaseZero.Recursive
import PhaseZero.Transfer

/-!
Replay first submissions from trials/extension. Examples for the token and
interface tasks also live next to their general proofs in Views, Published
and Stored. These are tests of fixed terms, independent of participant prose.
-/
namespace PhaseZero.ExtensionTrials
namespace Trees
open Recursive

def node (l r : Input) : Input := .node 0 l r
def leaf : Input := node .empty .empty
def x := node leaf (node (node leaf leaf) leaf)
def y := node (node leaf leaf) (node (node leaf .empty) .empty)

theorem witness :
    need x = ⟨7,4⟩ ∧ need y = need x ∧
    build ⟨5,3⟩ x = some (.stopped ⟨.stack,4,3⟩ [0,1,2,3] [3,2,1,0]) ∧
    build ⟨5,3⟩ y = some (.stopped ⟨.allocation,5,2⟩ [0,1,2,3,4] [4,3,2,1,0]) ∧
    build ⟨1,1⟩ leaf = some (.ready (number leaf) 1 [0]) ∧
    destroy 1 (number leaf) 1 = none := by decide
end Trees

namespace Jobs
open Transfer Transfer.Challenge

-- W=0, A=1, B=2, X=3.
def schedule : List Request :=
  [⟨0,⟨7,0⟩,.run (.call 3)⟩, ⟨3,⟨7,1⟩,.run .send⟩, send 8,
   ⟨2,⟨8,1⟩,.claim⟩, ⟨1,⟨7,2⟩,.claim⟩, ⟨2,⟨7,2⟩,.claim⟩,
   ⟨1,⟨7,3⟩,.reply .poll⟩, ⟨1,⟨7,3⟩,.reply (.supply true)⟩,
   ⟨3,⟨7,4⟩,.run .finish⟩, ⟨3,⟨7,4⟩,.run .ret⟩, ⟨0,⟨7,5⟩,.run .finish⟩,
   ⟨2,⟨8,1⟩,.claim⟩, ⟨2,⟨8,2⟩,.reply .cancel⟩]

def decisions (s : World) : List Request → List Bool
  | [] => []
  | r :: rs =>
    let t := attempt host s r
    t.isSome :: decisions (t.getD s) rs

theorem race :
    decisions (start 0 [7,8]) schedule =
      [true,true,true,false,true,false,false,true,false,true,true,true,true] ∧
    Series.view (run host (start 0 [7,8]) schedule) =
      ([], [.finish 7 true, .cancel 8]) := by decide

def stale : Request := ⟨1,⟨7,2⟩,.reply (.supply false)⟩
def second : World :=
  run host (start 0 [7]) [send 7, claim 1, stale,
    ⟨0,⟨7,3⟩,.run .send⟩, ⟨1,⟨7,4⟩,.claim⟩]

theorem attack :
    attempt host second stale = none ∧
    (byId second stale).map World.live = some [⟨⟨7,6⟩,{worker := 0}⟩] := by decide

end Jobs

namespace Audit
open Abstract Footprint

def forget : Worker (List Nat × List Nat) Nat Nat Nat :=
  fun _ a => ⟨([a],[]),[],some (a,0)⟩

def both : Meaning (List Nat × List Nat) Nat Nat :=
  ⟨fun s => s.1 ++ s.2, fun _ => []⟩

/-- Counting keys alone would miss the switch from obligation 9 to 7. -/
theorem switched :
    Verified Challenge.policy id id (fun _ _ => True) (fun _ s a => some (forget s a)) forget ∧
    (walk forget ([],[9]) [7]).state = ([7],[]) ∧
    (walk forget ([],[9]) [7]).done = [(7,0)] ∧
    ¬ Balanced both Challenge.policy (fun _ _ => True) forget := by
  refine ⟨by simp [Verified, Challenge.policy, forget], rfl, rfl, fun bad => ?_⟩
  have same : [9].Perm [7] := bad () rfl ([], [9]) trivial 7
  have mem : 9 ∈ [7] := same.mem_iff.mp List.mem_cons_self
  contradiction

open Views

theorem unpinned :
    let p : Storage.Ptr := ⟨4,0⟩
    let l : Lease := ⟨0,⟨p,0,1⟩⟩
    let b : Book := ⟨p,1,some 1,1,[l]⟩
    let c := {b with live := []}
    check (initial p 1) [.take 1] = some b ∧
    read b [10] l 0 = some 10 ∧
    check b [.drop l, .write 0 99] = some c ∧
    read c [99] l 0 = none ∧ resolve p [99] l.span 0 = some 99 ∧
    read b [99] l 0 = some 99 := by decide

/-- Final coverage alone is insufficient. A new lease may be issued
inside the trace and have no corresponding initial read. -/
theorem baseline :
    let p : Storage.Ptr := ⟨4,0⟩
    let l : Lease := ⟨0,⟨p,0,1⟩⟩
    let b := initial p 1
    let c : Book := ⟨p,1,none,1,[l]⟩
    check b [.take 1, .close] = some c ∧ c.live = [l] ∧
    ¬ l.serial < b.next ∧ read b [10] l 0 = none ∧ read c [10] l 0 = some 10 := by
  decide

end Audit
end PhaseZero.ExtensionTrials
