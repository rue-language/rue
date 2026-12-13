import PhaseZero.Recursive
import PhaseOne.Tree
import PhaseZero.PacketTrial
import PhaseOne.Packet

/-! Cross-package experiment. Neither calculus imports the other.
Compare the actual old monitored execution with the new erased machine. -/
namespace Bridge

open PhaseZero (Compose.Inputs)
open PhaseZero.Compose
open PhaseZero.PacketTrial
open PhaseOne (erase start)
open PhaseOne.Packet (World Host)

def host (i : Inputs) (endSample : Nat) : Host :=
  ⟨endSample, fun t => (i.query t).stop 0, fun t => (i.query t).reply 0,
    fun t _ _ => (i.leftPort t 0 0, i.leftPort t 0 1)⟩

def four (w : World) : Four := ⟨w.left.1,w.left.2,w.right.1,w.right.2,w.clock⟩

theorem align (i : Inputs) (extra : Bool) (limit n : Nat) (w : World) :
    four (PhaseOne.Packet.repeatPolicy extra (host i limit) n w) =
      spec extra i n (four w) := by
  induction n generalizing w with
  | zero => rfl
  | succ n ih => rw [PhaseOne.Packet.repeatPolicy,ih]; rfl

open PhaseOne.Packet (fast trial fuel)

def observe (i : Inputs) (extra : Bool) (n : Nat) (w : World) : Option Packet := do
  let h := host i (w.clock+n)
  let s ← (fast h).run (erase (trial extra)) (fuel extra h n w.clock)
    (start ⟨[],[()]⟩ w)
  guard (s.pc = .atDest (.exit .success) ∧ s.env.rights = [()])
  return pack (four s.world)

/-- Quantified over all Phase Zero streams, initial bytes, sample
positions, round counts and both policies. The former observation
includes exactly the four bytes and the ending sample position. -/
theorem packets (i : Inputs) (extra : Bool) (n : Nat) (w : World) :
    observe i extra n w =
      (program extra n).eval (watch i) (some ∘ guardZero) (pack (four w)) ∧
    (observe i extra n w).isSome := by
  rw [checked]
  unfold observe
  simp only [PhaseOne.Packet.erasedBehavior extra (host i (w.clock+n)) w n rfl,
    Bind.bind,Option.bind_some,align]
  exact ⟨rfl,rfl⟩

end Bridge

#print axioms Bridge.packets

namespace Bridge.Trees
open PhaseZero.Recursive

def translate : Input → PhaseOne.Tree.Input
  | .empty => .empty
  | .node x l r => .node ⟨[],.ok x⟩ (translate l) (translate r)

def convert (b : Budget) : PhaseOne.Tree.Budget := ⟨b.slots,b.frames⟩

def problem (e : Failure) : PhaseOne.Tree.Failure :=
  ⟨match e.cause with | .stack => .stack | .allocation => .allocation, e.slot,e.depth⟩

def hasRoot : Owned → Bool
  | .empty => false
  | .node .. => true

def flatten (d : Nat) : Owned → List PhaseOne.Tree.Cell
  | .empty => []
  | .node (slot,x) l r =>
    ⟨slot,d,x,hasRoot l,hasRoot r⟩ :: (flatten (d+1) l ++ flatten (d+1) r)

/-- On success compare both tree shape and data. On failure compare
cause, slot, depth and all acquisitions. Balanced separately relates
the actual releases to the reversed acquisition list. -/
def Agrees (b : Budget) (t : Input) (s d : Nat) (out : PhaseOne.Tree.Observation) : Prop :=
  match out.result with
  | .ready cs => ∃ tree,
      build b t s d = some (.ready tree (s + cs.length) (cs.map PhaseOne.Tree.Cell.slot)) ∧
      cs = flatten d tree ∧ PhaseOne.Tree.present (translate t) = hasRoot tree ∧
      destroy b.frames tree d = some (cs.map PhaseOne.Tree.Cell.slot).reverse
  | .stopped f =>
    let made := out.events.filterMap PhaseOne.Tree.acquired
    ∃ e, f = problem e ∧ build b t s d = some (.stopped e made made.reverse)

private theorem noAcquisition (cs : List PhaseOne.Tree.Cell) :
    (PhaseOne.Tree.drops cs).filterMap PhaseOne.Tree.acquired = [] := by
  induction cs <;> simp_all [PhaseOne.Tree.drops,PhaseOne.Tree.acquired]

theorem alignTree (b : Budget) (t : Input) (s d : Nat) :
    Agrees b t s d (PhaseOne.Tree.copy (convert b) (translate t) s d) := by
  induction t generalizing s d with
  | empty => exact ⟨.empty,rfl,rfl,rfl,rfl⟩
  | node x l r il ir =>
    rw [translate,PhaseOne.Tree.copy]
    by_cases hd : d < b.frames
    case neg =>
      rw [if_neg (show ¬ d < (convert b).frames from hd)]
      exact ⟨⟨.stack,s,d⟩,rfl,by rw [build,if_neg hd]; rfl⟩
    rw [if_pos (show d < (convert b).frames from hd)]
    by_cases hs : s < b.slots
    case neg =>
      rw [if_neg (show ¬ s < (convert b).slots from hs)]
      exact ⟨⟨.allocation,s,d⟩,rfl,by rw [build,if_pos hd,if_neg hs]; rfl⟩
    rw [if_pos (show s < (convert b).slots from hs)]
    specialize il (s+1) (d+1)
    cases hl : PhaseOne.Tree.copy (convert b) (translate l) (s+1) (d+1) with
    | mk left ll =>
      rw [hl] at il
      cases left with
      | stopped f =>
        obtain ⟨e,ef,el⟩ := il
        refine ⟨e,ef,?_⟩
        simp [List.filterMap_cons,build,hd,hs,el,PhaseOne.Tree.acquired]
      | ready ls =>
        obtain ⟨lt,bl,fl,pl,dl⟩ := il
        specialize ir (s+1+ls.length) (d+1)
        have acq := (PhaseOne.Tree.balanced (convert b) (d+1) (translate l) (s+1))
        rw [hl] at acq
        have al : ll.filterMap PhaseOne.Tree.acquired = ls.map PhaseOne.Tree.Cell.slot := acq.1
        simp only []
        cases hr : PhaseOne.Tree.copy (convert b) (translate r) (s+1+ls.length) (d+1) with
        | mk right rl =>
          rw [hr] at ir
          cases right with
          | stopped f =>
            obtain ⟨e,ef,er⟩ := ir
            refine ⟨e,ef,?_⟩
            simp [List.filterMap_cons,build,hd,hs,bl,er,dl,PhaseOne.Tree.acquired,al,noAcquisition]
          | ready rs =>
            obtain ⟨rt,br,fr,pr,dr⟩ := ir
            refine ⟨.node (s,x) lt rt,?_,?_,rfl,?_⟩
            · simp [build,hd,hs,bl,br]; omega
            · simp [flatten,pl,pr,fl,fr]
            · simp [destroy,hd,dl,dr]

theorem trees (b : Budget) (t : Input) :
    ∃ n state out, (PhaseOne.Tree.machine (convert b)).run PhaseOne.Tree.code n (PhaseOne.Tree.initial (translate t)) = some state ∧
      PhaseOne.Tree.readExit state = some out ∧ Agrees b t 0 0 out ∧ PhaseOne.Tree.Balanced out := by
  obtain ⟨n,u,out,h,r,eq,bal⟩ := PhaseOne.Tree.contract (convert b) (translate t)
  subst out
  exact ⟨n,u,_,h,r,alignTree b t 0 0,bal⟩

end Bridge.Trees

#print axioms Bridge.Trees.trees
