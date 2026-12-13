import RueFlow.Eval

/-! Proofs about the same operations used by the batch interpreter. They
quantify over all operand values and loop bounds, independently of the
example programs used for differential testing. -/

namespace RueFlow

theorem checked_exact {ty : Ty} {n : Nat} {v : Scalar}
    (ok : checked ty n = .ok v) : v.ty = ty ∧ v.n = n := by
  unfold checked at ok
  split at ok
  · cases ok; exact ⟨rfl, rfl⟩
  · contradiction

theorem checked_iff (t : Ty) (n : Nat) :
    (∃ x, checked t n = .ok x) ↔ n ≤ t.cap := by
  unfold checked
  split <;> simp_all

/-- Neither implicit conversion to bool nor arithmetic on bool is needed
to state the round trip property for every source and target width. -/
theorem convert_roundtrip (t : Ty) (v : Scalar) (src : v.ty ≠ .bool) (dst : t ≠ .bool) :
    (∃ w, convert t v = .ok w ∧ convert v.ty w = .ok v) ↔ v.n ≤ t.cap := by
  constructor
  · rintro ⟨w, ok, _⟩
    apply (checked_iff t v.n).mp
    exact ⟨w, by simpa [convert, src, dst] using ok⟩
  · intro h
    refine ⟨⟨t, v.n, h⟩, ?_, ?_⟩
    · simp [convert, checked, src, dst, h]
    · simp [convert, checked, src, dst, v.fits]

theorem narrow_overflow {t : Ty} {v : Scalar} (src : v.ty ≠ .bool) (dst : t ≠ .bool)
    (tooBig : t.cap < v.n) : convert t v = .error .overflow := by
  simp [convert, checked, src, dst, Nat.not_le.mpr tooBig]

theorem add_iff (x y : Scalar) (same : x.ty = y.ty) (unsigned : x.ty ≠ .bool) :
    (∃ z, binary .add x y = .ok z ∧ z.n = x.n + y.n) ↔ x.n + y.n ≤ x.ty.cap := by
  have valid : (Op.add.result x.ty y.ty).isNone = false := by
    simp [Op.result, Op.comparison, ← same, unsigned]
  simp only [binary, valid, Bool.false_eq_true, ↓reduceIte]
  constructor
  · rintro ⟨z, ok, _⟩
    exact (checked_iff _ _).mp ⟨z, ok⟩
  · intro h
    obtain ⟨v, ok⟩ := (checked_iff _ _).mpr h
    exact ⟨v, ok, (checked_exact ok).2⟩

theorem sub_underflow (x y : Scalar) (same : x.ty = y.ty) (unsigned : x.ty ≠ .bool)
    (neg : x.n < y.n) : binary .sub x y = .error .overflow := by
  simp [binary, Op.result, Op.comparison, ← same, unsigned, Nat.not_le.mpr neg]

theorem mul_iff (x y : Scalar) (same : x.ty = y.ty) (unsigned : x.ty ≠ .bool) :
    (∃ z, binary .mul x y = .ok z) ↔ x.n * y.n ≤ x.ty.cap := by
  simpa [binary, Op.result, Op.comparison, ← same, unsigned] using
    checked_iff x.ty (x.n * y.n)

theorem div_rem (x y : Scalar) (same : x.ty = y.ty) (unsigned : x.ty ≠ .bool)
    (pos : 0 < y.n) :
    ∃ q r, binary .div x y = .ok q ∧ binary .rem x y = .ok r ∧
      x.n = r.n + y.n * q.n ∧ r.n < y.n := by
  have a := Nat.le_trans (Nat.div_le_self x.n y.n) x.fits
  have b := Nat.le_trans (Nat.mod_le x.n y.n) x.fits
  refine ⟨⟨x.ty, x.n / y.n, a⟩, ⟨x.ty, x.n % y.n, b⟩, ?_, ?_,
    (Nat.mod_add_div x.n y.n).symm, Nat.mod_lt _ pos⟩ <;>
    simp [binary, Op.result, Op.comparison, ← same, unsigned, Nat.ne_of_gt pos, checked, a, b]

theorem literal_roundtrip (xs : List UInt8) :
    (xs.map asByte).map (fun x => UInt8.ofNat x.n) = xs := by
  induction xs with
  | nil => rfl
  | cons head tail ih => simp [asByte, ih]

/-- The mutable local is initially checked with this same operation. -/
theorem assign_preserves {old new : Cell} {x : Scalar} {b : Bounds}
    (known : old.bound = some b) (ok : assign old x = .ok new) :
    new.bound = some b ∧ new.val.kind = old.val.kind ∧ new.val = .atom x ∧ b.holds x.n := by
  simp only [assign, known] at ok
  split at ok
  · rename_i ty
    split at ok
    · rename_i inside
      cases ok
      exact ⟨rfl, ty.symm, rfl, inside⟩
    · contradiction
  · contradiction

theorem replace_same {name : String} {env : Store} {old : Cell} (c : Cell)
    (known : env.lookup name = some old) : (replace name c env).lookup name = some c := by
  induction env with
  | nil => contradiction
  | cons pair rest ih =>
    rcases pair with ⟨key, val⟩
    by_cases eq : name = key
    · simp [replace, eq]
    · have ne : (name == key) = false := by simp [eq]
      simp [List.lookup_cons, ne] at known
      simp [replace, List.lookup_cons, ne, ih known]

theorem replace_other {name key : String} (different : name ≠ key) (env : Store) (c : Cell) :
    (replace name c env).lookup key = env.lookup key := by
  induction env with
  | nil => rfl
  | cons pair rest ih =>
    rcases pair with ⟨k, v⟩
    by_cases eq : name = k
    · subst k
      have ne : (key == name) = false := by simp [different.symm]
      simp [replace, List.lookup_cons, ne]
    · simp [replace, List.lookup_cons, eq, ih]

theorem short_or (rhs : Run Value) :
    logical true (pure (.atom (truth true))) rhs = pure (.atom (truth true)) := by
  rfl

theorem short_and (rhs : Run Value) :
    logical false (pure (.atom (truth false))) rhs = pure (.atom (truth false)) := by
  rfl

theorem iterate_eq (body : Nat → Run Unit) (start count : Nat) :
    iterate body start count = forM (List.range' start count) body := by
  induction count generalizing start with
  | zero => rfl
  | succ n ih =>
    rw [iterate, List.range'_succ, List.forM_cons, ih]

/-- A loop has exactly the effects of an ordered traversal of the
mathematical range. For a reversed range the traversal is empty. -/
theorem loop_eq (body : Nat → Run Unit) (first stop : Nat) :
    loop body first stop = forM (List.range' first (stop - first)) body :=
  iterate_eq body first (stop - first)

theorem loop_index {first stop i : Nat} :
    i ∈ List.range' first (stop - first) ↔ first ≤ i ∧ i < stop := by
  rw [List.mem_range'_1]
  omega

theorem loop_read {xs : Array Scalar} {first i : Nat}
    (small : xs.size ≤ Ty.u64.cap) (visited : i ∈ List.range' first (xs.size - first)) :
    (∃ x, xs[i]? = some x) ∧ ∃ idx, checked .u64 i = .ok idx := by
  have lt := (loop_index.mp visited).2
  exact ⟨⟨_, Array.getElem?_eq_getElem lt⟩,
         (checked_iff _ i).mpr (Nat.le_trans (Nat.le_of_lt lt) small)⟩

private theorem iterate_total (body : Nat → Run Unit) (inv : Nat → State → Prop) (n start : Nat)
    (s : State) (init : inv start s)
    (step : ∀ i st, start ≤ i → i < start + n → inv i st →
      ∃ next, body i st = .ok () next ∧ inv (i+1) next) :
    ∃ final, iterate body start n s = .ok () final ∧ inv (start + n) final := by
  induction n generalizing start s with
  | zero => exact ⟨s, rfl, init⟩
  | succ n ih =>
    obtain ⟨s', acted, good⟩ := step start s (by omega) (by omega) init
    obtain ⟨final, ran, done⟩ := ih (start+1) s' good
      (fun i st lo hi => step i st (by omega) (by omega))
    refine ⟨final, ?_, by rw [show start + (n+1) = start + 1 + n by omega]; exact done⟩
    rw [iterate]
    change EStateM.bind (body start) (fun _ => iterate body (start+1) n) s = _
    simp only [EStateM.bind, acted]
    exact ran

/-- A total-correctness rule for loops. The invariant can mention mutable
cells, remaining fuel and output. It relates a state to the next index. -/
theorem loop_total (body : Nat → Run Unit) (inv : Nat → State → Prop) (first stop : Nat)
    (s : State) (init : inv first s)
    (step : ∀ i st, first ≤ i → i < stop → inv i st →
      ∃ next, body i st = .ok () next ∧ inv (i+1) next) :
    ∃ final, loop body first stop s = .ok () final ∧ inv (max first stop) final := by
  rw [show max first stop = first + (stop - first) by omega]
  exact iterate_total body inv _ _ _ init (fun i st lo hi => step i st lo (by omega))

end RueFlow
