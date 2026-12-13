import Validate

namespace Kernel.Examples
open Kernel.X86

def distance : Tree := .test .a .lt .b (.sub .b .a) (.sub .a .b)
def rank : Tree := .test .a .gt .c (.lit 1)
  (.test .a .eq .c (.test .b .gt .d (.lit 1) (.lit 0)) (.lit 0))

def comparePair (x y u v : Var) : Tree :=
  .test x .gt u (.lit 1) (.test x .lt u (.lit 2) (.test y .ge v (.lit 1) (.lit 2)))

def pairs : Tree := .test .a .le .b
  (.test .c .le .d (comparePair .a .b .c .d) (comparePair .a .b .d .c))
  (.test .c .le .d (comparePair .b .a .c .d) (comparePair .b .a .d .c))

def distanceText := fileBytes% "../examples/distance.ruex"
def rankText := fileBytes% "../examples/rank.ruex"
def pairsText := fileBytes% "../examples/pairs.ruex"

def distanceBytes : Bytes := [72,57,247,115,7,72,137,240,72,41,248,195,72,137,248,72,41,240,195]
def rankBytes : Bytes :=
  [72,57,215,118,6,184,1,0,0,0,195,72,57,215,117,17,72,57,206,118,
   6,184,1,0,0,0,195,184,0,0,0,0,195,184,0,0,0,0,195]

set_option maxRecDepth 8192
set_option maxHeartbeats 2000000

theorem checked_distance : validate distanceText distanceBytes = some distance := by rfl'
theorem checked_rank : validate rankText rankBytes = some rank := by rfl'
theorem checked_pairs : validate pairsText (encode pairs) = some pairs := by rfl'


/-- Mathematical laws do not invoke the source evaluator or encoder. -/
def gap (a b : Nat) := max a b - min a b

def wins (a b c d : Nat) : Nat :=
  if c < a ∨ (a = c ∧ d < b) then 1 else 0

def stronger (a b c d : Nat) : Nat :=
  if min c d < min a b ∨ (min a b = min c d ∧ max c d ≤ max a b) then 1 else 2

theorem distance_rule (e : Args) :
    eval e distance = some (gap (word e .a) (word e .b)) := by
  simp [eval, distance, Rel.holds, gap]
  repeat' first | rfl | omega | split | congr 1; omega

theorem ranking_rule (e : Args) :
    eval e rank = some (wins (word e .a) (word e .b) (word e .c) (word e .d)) := by
  simp [eval, rank, Rel.holds, wins]
  repeat' first | rfl | omega | split

theorem pairs_rule (e : Args) :
    eval e pairs = some (stronger (word e .a) (word e .b) (word e .c) (word e .d)) := by
  simp [eval, pairs, comparePair, Rel.holds, stronger]
  repeat' first | rfl | omega | split

/-- Combine a source law with the guarantee on a particular machine image. -/
private theorem apply_rule {text : Text} {code : Bytes} {t : Tree}
    (checked : validate text code = some t) (s : State) (tail : Bytes) {n : Nat}
    (rule : eval s.args t = some n) : run code.length (code ++ tail) s = some n := by
  obtain ⟨k, h, _, native⟩ := installed checked s tail
  exact native.trans (h.symm.trans rule)

theorem native_gap (s : State) (tail : Bytes) :
    run distanceBytes.length (distanceBytes ++ tail) s =
      some (gap (word s.args .a) (word s.args .b)) :=
  apply_rule checked_distance s tail (distance_rule _)

theorem native_ranking (s : State) (tail : Bytes) :
    run rankBytes.length (rankBytes ++ tail) s =
      some (wins (word s.args .a) (word s.args .b) (word s.args .c) (word s.args .d)) :=
  apply_rule checked_rank s tail (ranking_rule _)

theorem native_pairs (s : State) (tail : Bytes) :
    run (encode pairs).length (encode pairs ++ tail) s =
      some (stronger (word s.args .a) (word s.args .b) (word s.args .c) (word s.args .d)) :=
  apply_rule checked_pairs s tail (pairs_rule _)

/-- A non-strict tie break still compiles safely. It contradicts the
ranking law on equal inputs, including two tracks with two attacks and
a total velocity of 160 each. -/
def wrong : Tree := .test .a .gt .c (.lit 1)
  (.test .a .eq .c (.test .b .ge .d (.lit 1) (.lit 0)) (.lit 0))

def tie : State := ⟨(fun v => match v with
  | .a | .c => 2
  | .b | .d => 160), 0, false, false⟩

theorem tie_counterexample :
    safe [] wrong = true ∧
    run rankBytes.length rankBytes tie = some 0 ∧
    run (encode wrong).length (encode wrong) tie = some 1 ∧
    validate rankText (encode wrong) = none := by
  exact ⟨rfl,rfl,rfl,by rfl'⟩

end Kernel.Examples
