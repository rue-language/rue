import PhaseZero.Lane

/-!
A split binds two worker slots and consumes the original allocation for
the scope. A script is a schedule of their actions. Worker code has no
way to name its sibling. The caller never supplies the halves at join.
-/
namespace PhaseZero.Split

inductive Side where | left | right
  deriving Repr, DecidableEq

abbrev Script := List (Side × Act)
abbrev Pair := Lane × Lane

def left : Script → List Act
  | [] => []
  | (.left, a) :: xs => a :: left xs
  | (.right, _) :: xs => left xs

def right : Script → List Act
  | [] => []
  | (.right, a) :: xs => a :: right xs
  | (.left, _) :: xs => right xs

def interleave (d e : Device) : Script → Pair → Option Pair
  | [], p => some p
  | (.left, a) :: xs, (m,n) => (step d a m).bind fun m' => interleave d e xs (m',n)
  | (.right, a) :: xs, (m,n) => (step e a n).bind fun n' => interleave d e xs (m,n')

/-- Any interleaving, including a suspended left while the right is
    modified. Each side was checked in isolation. No joint states were
    enumerated. Inputs from the two environments are private. -/
theorem shuffle (d e : Device) (xs : Script) (v w : Data) {s t u z : Rights}
    (l : check v.bytes.length (left xs) s = some t)
    (r : check w.bytes.length (right xs) u = some z) :
    interleave d e xs (atRights s v, atRights u w) =
      some (atRights t (run d (left xs) v), atRights z (run e (right xs) w)) := by
  induction xs generalizing s u v w with
  | nil =>
    simp [left, right, check] at l r
    subst s u
    rfl
  | cons a xs ih =>
    obtain ⟨side, op⟩ := a
    cases side with
    | left =>
      simp only [left, check, Option.bind_eq_some_iff] at l
      obtain ⟨mid, perm, rest⟩ := l
      rw [interleave, lawful d op v perm]
      exact ih (act d op v) w (s := mid) (u := u) (by rw [sameWidth]; exact rest) r
    | right =>
      simp only [right, check, Option.bind_eq_some_iff] at r
      obtain ⟨mid, perm, rest⟩ := r
      rw [interleave, lawful e op w perm]
      exact ih v (act e op w) (s := s) (u := mid) l (by rw [sameWidth]; exact rest)

def acceptsAt (k n : Nat) (xs : Script) : Bool :=
  decide (0 < k ∧ k < n ∧ check k (left xs) entry = some entry ∧
    check (n-k) (right xs) entry = some entry)

/-- Runtime monitor. The two workers must both return fully awake,
    with no device still able to write. -/
def schedule (k : Nat) (xs : Script) (d e : Device) (input : Bytes) : Option Bytes := do
  guard (0 < k ∧ k < input.length)
  let (l,r) ← interleave d e xs
    (⟨⟨input.take k, 0⟩, false, none⟩, ⟨⟨input.drop k, 0⟩, false, none⟩)
  guard (!l.suspended && !r.suspended && l.request.isNone && r.request.isNone)
  return l.data.bytes ++ r.data.bytes

def output (k : Nat) (xs : Script) (d e : Device) (input : Bytes) : Bytes :=
  (run d (left xs) {bytes := input.take k}).bytes ++
  (run e (right xs) {bytes := input.drop k}).bytes

theorem recombine (k : Nat) (xs : Script) (d e : Device) (input : Bytes)
    (ok : acceptsAt k input.length xs = true) :
    schedule k xs d e input = some (output k xs d e input) ∧
    (output k xs d e input).length = input.length := by
  obtain ⟨pos, lt, l, r⟩ := of_decide_eq_true ok
  have both := shuffle d e xs {bytes := input.take k} {bytes := input.drop k}
    (s := entry) (t := entry) (u := entry) (z := entry)
    (by simpa [Nat.min_eq_left (Nat.le_of_lt lt)] using l) (by simpa using r)
  simp only [atRights, entry] at both
  constructor
  · simp [schedule, pos, lt, guard, both, output]
  · simp [output, run_width, Nat.min_eq_left (Nat.le_of_lt lt), Nat.add_sub_of_le (Nat.le_of_lt lt)]

/-- The compiler can split an approved schedule into independently
    executable projections, in either order. No cross-region byte appears
    in the right projection's inputs, even in the proof statement. -/
theorem right_independent (xs ys : Script) (d d' e : Device) (a b c : Bytes)
    (same : right xs = right ys) :
    (output a.length xs d e (a ++ c)).drop a.length =
    (output b.length ys d' e (b ++ c)).drop b.length := by
  have drop_run (v : Bytes) (s : Script) (w : Device) :
      (output v.length s w e (v ++ c)).drop v.length =
      (run e (right s) {bytes := c}).bytes := by
    simp only [output, List.take_left, List.drop_left]
    exact List.drop_left' (run_width w (left s) {bytes := v})
  rw [drop_run, drop_run, same]

end PhaseZero.Split
