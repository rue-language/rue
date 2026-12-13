import PhaseZero.Grant

/-! The first terms from the two independent borrowing tasks. The oracle
    describes the slices directly, with no request state or scheduling. -/
namespace PhaseZero.SplitTrials
open Split Grant

def author : Script :=
  [(.left, .start), (.left, .park), (.right, .half), (.right, .set 0 7),
   (.left, .wake), (.left, .stop), (.left, .wait), (.left, .set 0 0)]

def proposal : Script :=
  [(.left,.start), (.left,.park), (.right,.set 0 7), (.right,.half),
   (.left,.wake), (.left,.stop), (.left,.wait), (.left,.set 0 0)]

def repair : Script :=
  [(.left,.start), (.left,.park), (.right,.half), (.right,.set 0 7),
   (.left,.wake), (.left,.stop), (.left,.wait), (.left,.half), (.left,.set 0 0)]

def submitted (halve : Bool) : Script := if halve then repair else author

/-- Device offsets here start at ONE because both first bytes have specified
    final values independent of any incoming data. -/
def policy (halve : Bool) (d : Device) (ls rs : Bytes) : Bytes :=
  (0 :: ls.mapIdx fun i x =>
    let y := (d 0 (i + 1)).getD x
    if halve then y / 2 else y) ++ (7 :: rs.map (· / 2))

theorem accepted (halve : Bool) (l r : Nat) :
    acceptsAt (l+1) (l+1 + (r+1)) (submitted halve) = true := by
  have lt : l + 1 < l + 1 + (r + 1) := by omega
  cases halve <;> simp [acceptsAt, lt, submitted, repair, author, left, right,
    check, permit, rule, Act.protocol, entry]

theorem answers (halve : Bool) (d e : Device) (x y : UInt8) (ls rs : Bytes) :
    schedule (ls.length+1) (submitted halve) d e ((x :: ls) ++ (y :: rs)) =
      some (policy halve d ls rs) := by
  have ok : acceptsAt (ls.length+1) ((x :: ls) ++ (y :: rs)).length
      (submitted halve) = true := by
    simpa only [List.length_append, List.length_cons] using accepted halve ls.length rs.length
  rw [(recombine _ _ d e _ ok).1]
  cases halve <;>
    simp [output, submitted, repair, author, left, right, run, act, policy,
      deliver, List.mapIdx_cons]
  apply List.ext_getElem <;> simp

def silent : Device := fun _ _ => none
def late : Device := fun _ i => [6,10][i]?

theorem wrong_answer :
    acceptsAt 2 3 proposal = true ∧
    schedule 2 proposal late silent [2,8,0] = some [0,10,3] ∧
    schedule 2 repair late silent [2,8,0] = some [0,5,7] := by decide

def root : Root := ⟨⟨10,3⟩,3⟩
def other : Root := ⟨⟨11,3⟩,3⟩
def store : Store := fun i => if i = 10 then some ⟨3,[2,8,0]⟩ else some ⟨3,[4,5,6]⟩

def full (s : Script) : Job := ⟨.slice (.input 0) 0 2, .slice (.input 0) 2 1, s⟩

/-- Alternative interface which promotes any live name to a right. -/
def byName (h : Store) (r : Root) (j : Job) : Option Bytes := do
  let xs ← live h r
  schedule 2 j.actions late silent xs

example : ((invoke [root] (full repair) late silent store).bind (· 10)) =
    some ⟨3,[0,5,7]⟩ := by decide

theorem guessed :
    byName store root (full repair) = some [0,5,7] ∧
    prepare [] (full repair) = none ∧
    derive [other] (.literal root.key) = none ∧
    derive [other] (.input 1) = none := by decide

theorem revoked : (invoke [{root with key := ⟨10,2⟩}] (full repair) late silent store).isNone :=
  by decide

theorem widen :
    derive [root] (.slice (.slice (.input 0) 1 1) 0 2) = none ∧
    acceptsAt 2 3 [(.right, .set 1 42)] = false := by decide

theorem badJoins :
    prepare [root,other] {full repair with second := .slice (.input 1) 2 1} = none ∧
    prepare [root] {full repair with second := .slice (.input 0) 1 2} = none ∧
    prepare [root] {full repair with first := .slice (.input 0) 0 1} = none := by decide

theorem premature :
    acceptsAt 2 3 [(.left, .start), (.left, .stop)] = false ∧
    acceptsAt 2 3 [(.left, .start), (.left, .stop), (.left, .set 0 0), (.left, .wait)] = false ∧
    acceptsAt 2 3 [(.left, .park), (.left, .wake), (.left, .wake)] = false := by decide

end PhaseZero.SplitTrials
