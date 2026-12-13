import X86

namespace Kernel
open X86

def reg : Var → Nat
  | .a => 7 | .b => 6 | .c => 2 | .d => 1

/-- The jump skips the first subtree when the source predicate is false. -/
def jump : Rel → Nat
  | .lt => 0x73 | .le => 0x77 | .gt => 0x76 | .ge => 0x72 | .eq => 0x75 | .ne => 0x74

def encode : Tree → Bytes
  | .arg x => [0x48, 0x89, 0xc0 + 8 * reg x, 0xc3]
  | .lit n => [0xb8, n.val, 0, 0, 0, 0xc3]
  | .sub x y => [0x48, 0x89, 0xc0 + 8 * reg x, 0x48, 0x29, 0xc0 + 8 * reg y, 0xc3]
  | .test x op y l r =>
      [0x48, 0x39, 0xc0 + 8 * reg y + reg x, jump op, (encode l).length] ++
        encode l ++ encode r

def fits : Tree → Bool
  | .test _ _ _ l r => decide ((encode l).length < 128) && fits l && fits r
  | _ => true

private theorem read_reg (e : Args) (x : Var) : read e (reg x) = some (word e x) := by
  cases x <;> rfl

private theorem cmp_decode (x y : Var) (rest : Bytes) :
    decode (0x48 :: 0x39 :: (0xc0 + 8 * reg y + reg x) :: rest) =
    some (.cmp (reg x) (reg y), rest) := by
  cases x <;> cases y <;> rfl

private theorem jcc_decode (op : Rel) (rest : Bytes) {n : Nat} (h : n < 128) :
    decode (jump op :: n :: rest) = some (.jcc (jump op) n, rest) := by
  cases op <;> simp [jump, decode, h]

private theorem jump_if_false (op : Rel) (s : State) (a b : Nat) :
    taken (flags s a b) (jump op) = !(op.holds a b) := by
  cases op <;> apply Bool.eq_iff_iff.mpr <;> simp [flags, jump, taken, Rel.holds] <;> omega

private theorem mov_decode (x : Var) (rest : Bytes) :
    decode (0x48 :: 0x89 :: (0xc0 + 8 * reg x) :: rest) = some (.mov (reg x), rest) := by
  cases x <;> rfl

private theorem sub_decode (x : Var) (rest : Bytes) :
    decode (0x48 :: 0x29 :: (0xc0 + 8 * reg x) :: rest) = some (.sub (reg x), rest) := by
  cases x <;> rfl

private theorem do_mov (s : State) (x : Var) (tail : Bytes) (n : Nat) :
    run (n+1) (0x48 :: 0x89 :: (0xc0 + 8 * reg x) :: tail) s =
      run n tail {s with rax := word s.args x} := by
  rw [run, mov_decode]
  simp [read_reg]

private theorem do_test (s : State) (x y : Var) (op : Rel) (l r : Bytes)
    (h : l.length < 128) (n : Nat) :
    run (n+2) (0x48 :: 0x39 :: (0xc0 + 8 * reg y + reg x) :: jump op ::
        l.length :: (l ++ r)) s =
    run n (if op.holds (word s.args x) (word s.args y) then l ++ r else r)
      (flags s (word s.args x) (word s.args y)) := by
  rw [run, cmp_decode]
  simp only [Option.bind_some, read_reg, Option.bind_eq_bind]
  rw [run, jcc_decode op _ h]
  simp [jump_if_false]
  cases op.holds (word s.args x) (word s.args y) <;> rfl

private theorem ret (s : State) (tail : Bytes) (n : Nat) :
    run (n+1) (0xc3 :: tail) s = some s.rax := by
  rw [run]
  simp [decode]

private theorem do_sub (s : State) (y : Var) (tail : Bytes) (n : Nat)
    (lo : word s.args y ≤ s.rax) (hi : s.rax < 2^64) :
    run (n+2) (0x48 :: 0x29 :: (0xc0 + 8 * reg y) :: 0xc3 :: tail) s =
    some (s.rax - word s.args y) := by
  rw [run, sub_decode]
  simp only [Option.bind_some, read_reg, Option.bind_eq_bind, ret]
  congr 1
  omega


/-- Encoding preserves all successful source evaluations, independent of
initial flags, return register, leftover code and extra fuel. In particular,
on a true branch execution returns before fetching the other subtree. -/
theorem lower {t : Tree} (size : fits t = true) (s : State) {answer : Nat}
    (ok : eval s.args t = some answer)
    (suffix : Bytes) {fuel : Nat} (enough : (encode t).length ≤ fuel) :
    run fuel (encode t ++ suffix) s = some answer := by
  induction t generalizing s fuel suffix with
  | arg x =>
    simp only [eval, Option.some.injEq] at ok
    subst answer
    simp [encode] at enough
    obtain ⟨m,rfl⟩ : ∃ m, fuel = m+2 := ⟨fuel-2, by omega⟩
    simp only [encode, List.cons_append, List.nil_append, do_mov, ret]
  | lit n =>
    simp only [eval, Option.some.injEq] at ok
    subst answer
    simp [encode] at enough
    obtain ⟨m,rfl⟩ : ∃ m, fuel = m+2 := ⟨fuel-2, by omega⟩
    simp only [encode, List.cons_append, List.nil_append]
    rw [run]
    simp [decode, ret]
  | sub x y =>
    simp only [eval] at ok
    split at ok
    · rename_i lo
      simp only [Option.some.injEq] at ok
      subst answer
      simp [encode] at enough
      obtain ⟨m,rfl⟩ : ∃ m, fuel = m+3 := ⟨fuel-3, by omega⟩
      simp only [encode, List.cons_append, List.nil_append, do_mov]
      exact do_sub _ _ _ _ lo (s.args x).isLt
    · contradiction
  | test x op y l r ihl ihr =>
    simp only [fits, Bool.and_eq_true_iff, decide_eq_true_eq] at size
    simp [encode] at enough
    obtain ⟨m,rfl⟩ : ∃ m, fuel = m+2 := ⟨fuel-2, by omega⟩
    simp only [encode, List.cons_append, List.nil_append, List.append_assoc]
    rw [do_test s x y op (encode l) (encode r ++ suffix) size.1.1]
    simp only [eval] at ok
    split
    · rename_i h
      simp only [h, if_true] at ok
      exact ihl (fuel := m) size.1.2 (flags s (word s.args x) (word s.args y)) ok (encode r ++ suffix) (by omega)
    · rename_i h
      simp only [if_neg h] at ok
      exact ihr (fuel := m) size.2 (flags s (word s.args x) (word s.args y)) ok suffix (by omega)

/-- Every accepted tree returns a checked result on all 2^256 inputs. -/
theorem executes (t : Tree) (ok : safe [] t = true) (size : fits t = true) (s : State) :
    ∃ n, eval s.args t = some n ∧ n < 2^64 ∧
      run (encode t).length (encode t) s = some n := by
  obtain ⟨n,h,b⟩ := safe_total s.args t (f := []) (by simp [TrueOf]) ok
  exact ⟨n,h,b, by simpa using lower size s h [] (Nat.le_refl _)⟩

end Kernel
