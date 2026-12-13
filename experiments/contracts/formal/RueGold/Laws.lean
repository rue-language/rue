import RueGold.Checker
import RueGold.Machine

/-! A law pins both a mathematical function and the precise term to which
the proof applies. These examples have no finite testing hypotheses. -/
namespace RueGold

structure Program where
  inputs : List Interval
  post : Interval
  body : Expr
  deriving Repr, DecidableEq

/-- Every valid input returns the specified answer in the declared range. -/
def Realizes (p : Program) (model : List Nat → Nat) : Prop :=
  ∀ env, Fits p.inputs env →
    eval env p.body = .ok (model env) ∧ Holds p.post (model env)

theorem Realizes.safe {p : Program} {model : List Nat → Nat} (h : Realizes p model) :
    Safe p.inputs p.post p.body :=
  fun env fits => ⟨model env, h env fits⟩

theorem Realizes.compiled {p : Program} {model : List Nat → Nat} (h : Realizes p model)
    {env : List Nat} (fits : Fits p.inputs env) :
    execute env p.body = .ok (model env) := by
  rw [execute_correct]
  exact (h env fits).1

def word : Interval := ⟨0, maxWord⟩

namespace Laws

def advance : Program :=
  ⟨[⟨0, 86399⟩], ⟨0, 86399⟩,
    .branch .ge (.var 0) (.lit 86340)
      (.bin .sub (.var 0) (.lit 86340))
      (.bin .add (.var 0) (.lit 60))⟩

def clock : List Nat → Nat
  | [s] => (s + 60) % 86400
  | _ => 0

theorem advance_correct : Realizes advance clock := by
  intro env fits
  match env with
  | [] | _ :: _ :: _ => simp [advance, Fits] at fits
  | [s] =>
    simp [advance, Fits, Holds] at fits
    simp [advance, clock, eval, test, Bind.bind, Except.bind, arith, Holds, maxWord]
    split
    · simp only [Except.ok.injEq]
      omega
    · split <;> simp <;> omega

/-- The isolated Rue spec computes the formula using checked words.
Even on the wraparound path the intermediate addition must fit. -/
def clockSpec : Program :=
  ⟨[⟨0, 86399⟩], ⟨0, 86399⟩,
    .bin .rem (.bin .add (.var 0) (.lit 60)) (.lit 86400)⟩

theorem clockSpec_correct : Realizes clockSpec clock := by
  intro env fits
  match env with
  | [] | _ :: _ :: _ => simp [clockSpec, Fits] at fits
  | [s] =>
    simp [clockSpec, Fits, Holds] at fits
    have h : s + 60 ≤ maxWord := by unfold maxWord; omega
    simp [clockSpec, clock, eval, Bind.bind, Except.bind, arith, Holds, h,
      show 60 ≤ maxWord by decide, show 86400 ≤ maxWord by decide]
    unfold maxWord
    omega

def distance : Program :=
  ⟨[word, word], word,
    .branch .lt (.var 0) (.var 1)
      (.bin .sub (.var 1) (.var 0))
      (.bin .sub (.var 0) (.var 1))⟩

def difference : List Nat → Nat
  | [x, y] => max x y - min x y
  | _ => 0

theorem distance_correct : Realizes distance difference := by
  intro env fits
  match env with
  | [] | [_] | _ :: _ :: _ :: _ => simp [distance, Fits] at fits
  | [x, y] =>
    simp [distance, word, Fits, Holds] at fits
    simp [distance, difference, word, eval, test, Bind.bind, Except.bind, arith, Holds]
    split <;> split <;> simp <;> omega

def saturate : Program :=
  ⟨[word, word], word,
    .branch .eq (.var 1) (.lit 0) (.lit 0)
      (.branch .gt (.var 0) (.bin .div (.lit maxWord) (.var 1)) (.lit maxWord)
        (.bin .mul (.var 0) (.var 1)))⟩

def cappedProduct : List Nat → Nat
  | [x, y] => min maxWord (x * y)
  | _ => 0

theorem saturate_correct : Realizes saturate cappedProduct := by
  intro env fits
  match env with
  | [] | [_] | _ :: _ :: _ :: _ => simp [saturate, Fits] at fits
  | [x, y] =>
    by_cases hy : y = 0
    · simp [saturate, word, cappedProduct, hy, eval, test, Bind.bind, Except.bind, Holds]
    · have hc := product_capacity_iff (x := x) (Nat.pos_of_ne_zero hy)
      by_cases h : x ≤ maxWord / y
      · have hmul := hc.mp h
        simp [saturate, word, cappedProduct, eval, test, Bind.bind, Except.bind, arith,
          Holds, hy, Nat.not_lt.mpr h, hmul, Nat.min_eq_right hmul]
      · have hov := Nat.lt_of_not_ge (mt hc.mpr h)
        simp [saturate, word, cappedProduct, eval, test, Bind.bind, Except.bind, arith,
          Holds, hy, Nat.lt_of_not_ge h, Nat.min_eq_left (Nat.le_of_lt hov)]

end Laws

/-- Attach the law and its proof to one precise typed term. The witness
    rules out an empty input domain. -/
structure Law where
  program : Program
  model : List Nat → Nat
  correct : Realizes program model
  inhabited : Fits program.inputs (program.inputs.map Interval.lo)

namespace Law

def advance : Law :=
  ⟨Laws.advance, Laws.clock, Laws.advance_correct, by
    simp [Laws.advance, Fits, Holds, maxWord]⟩

def clockSpec : Law :=
  ⟨Laws.clockSpec, Laws.clock, Laws.clockSpec_correct, by
    simp [Laws.clockSpec, Fits, Holds, maxWord]⟩

def distance : Law :=
  ⟨Laws.distance, Laws.difference, Laws.distance_correct, by
    simp [Laws.distance, word, Fits, Holds]⟩

def saturate : Law :=
  ⟨Laws.saturate, Laws.cappedProduct, Laws.saturate_correct, by
    simp [Laws.saturate, word, Fits, Holds]⟩

theorem linked (law : Law) {p : Program} (link : p = law.program) : Realizes p law.model :=
  link.symm ▸ law.correct

end Law
end RueGold
