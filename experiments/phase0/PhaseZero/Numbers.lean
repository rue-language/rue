import PhaseZero.Block

/-!
## Byte arithmetic in a mutable loop

The checker tracks one upper bound, joins branches by maximum, and checks
a loop body once against its entry bound. A programmer can weaken a bound
before a loop. Plain addition must fit statically. Fallible addition returns
an explicit, sticky overflow result. The reference interpreter works over
natural numbers and can refuse a plain addition. Execution uses byte arithmetic
and tests for carry only at fallible additions.

The smoothing loop checks for all trip counts. Even safe finite increments
from zero fail the invariant test. For the same counter, explicit checked
addition succeeds exactly until the mathematical result exceeds 255.

This models a single byte register, literal increments, halving and a parity
test. It does not infer relations to a loop counter or refine on branches.
-/
namespace PhaseZero.Numbers

inductive Op where
  | add (k : UInt8)
  | tryAdd (k : UInt8)
  | half
  | widen (bound : UInt8)
  deriving Repr

/-- A state `s` means the register, if present, is in [0, s]. -/
def transfer (fallible : Bool) : Op → Nat → Option Nat
  | .add k, s => if s + k.toNat < 256 then some (s + k.toNat) else none
  | .tryAdd k, s => if fallible then some (min 255 (s + k.toNat)) else none
  | .half, s => some (s / 2)
  | .widen k, s => if s ≤ k.toNat then some k.toNat else none

def join (s t : Nat) := some (max s t)

/-- An infallible return type rules out even explicit overflow results. -/
def check (b : Block Op) (s : Nat) (fallible := false) :=
  b.analyze join (fun _ => true) (transfer fallible) s

inductive Result (α : Type) where
  | ok (value : α)
  | overflow
  deriving Repr, DecidableEq

/-- `none` means a fault. `some .overflow` is a defined program result. -/
def step : Op → Result Nat → Option (Result Nat)
  | _, .overflow => some .overflow
  | .add k, .ok n => if n + k.toNat < 256 then some (.ok (n + k.toNat)) else none
  | .tryAdd k, .ok n => some (if n + k.toNat < 256 then .ok (n + k.toNat) else .overflow)
  | .half, .ok n => some (.ok (n / 2))
  | .widen _, .ok n => some (.ok n)

def test : Result Nat → Option Bool
  | .overflow => some false
  | .ok n => some (n % 2 == 0)

def monitor (b : Block Op) (n : Nat) := b.eval step test (.ok n)

def exec : Op → Result UInt8 → Result UInt8
  | _, .overflow => .overflow
  | .add k, .ok x => .ok (x + k)
  | .tryAdd k, .ok x => if x + k < x then .overflow else .ok (x + k)
  | .half, .ok x => .ok (x / 2)
  | .widen _, .ok x => .ok x

def choose : Result UInt8 → Bool
  | .overflow => false
  | .ok x => x.toNat % 2 == 0

def execute (b : Block Op) (x : UInt8) := b.run exec choose (.ok x)

def asNat : Result UInt8 → Result Nat
  | .ok x => .ok x.toNat
  | .overflow => .overflow

def Fits (fallible : Bool) (bound : Nat) : Result UInt8 → Prop
  | .ok x => x.toNat ≤ bound
  | .overflow => fallible = true

def Rel (fallible : Bool) (s : Nat) (w : Result Nat) (v : Result UInt8) :=
  w = asNat v ∧ Fits fallible s v

theorem carry (x k : UInt8) : x + k < x ↔ 256 ≤ x.toNat + k.toNat := by
  rw [UInt8.lt_iff_toNat_lt, UInt8.toNat_add]
  have hx := x.toNat_lt
  have hk := k.toNat_lt
  omega

theorem ops (f : Bool) : Block.Local (fun _ => true) (transfer f) (Rel f)
    step exec test choose := by
  constructor
  · rintro a s t w v ok ⟨rfl, fit⟩
    suffices step a (asNat v) = some (asNat (exec a v)) ∧ Fits f t (exec a v)
      from ⟨_, this.1, rfl, this.2⟩
    cases v with
    | overflow => exact ⟨rfl, fit⟩
    | ok x =>
      change x.toNat ≤ s at fit
      cases a with
      | add k =>
        simp [transfer] at ok
        obtain ⟨h, rfl⟩ := ok
        have safe : x.toNat + k.toNat < 256 := by omega
        simp [exec, step, asNat, Fits, safe, UInt8.toNat_add, Nat.mod_eq_of_lt safe, fit]
      | tryAdd k =>
        simp [transfer] at ok
        obtain ⟨rfl, rfl⟩ := ok
        by_cases safe : x.toNat + k.toNat < 256
        · have h : ¬ x + k < x := by rw [carry]; omega
          simp [exec, step, asNat, Fits, safe, h, UInt8.toNat_add, Nat.mod_eq_of_lt safe]
          omega
        · have h : x + k < x := by rw [carry]; omega
          simp [exec, step, asNat, Fits, safe, h]
      | half =>
        simp [transfer] at ok
        subst t
        simp [step, exec, asNat, Fits, UInt8.toNat_div]
        exact Nat.div_le_div_right fit
      | widen k =>
        simp [transfer] at ok
        obtain ⟨h, rfl⟩ := ok
        simp [step, exec, asNat, Fits, Nat.le_trans fit h]
  · rintro s w v _ ⟨rfl, _⟩
    cases v <;> rfl

theorem joins (fallible : Bool) : Block.Covers (Rel fallible) join := by
  intro l r t h w v hw
  cases h
  rcases hw with ⟨rfl, f⟩ | ⟨rfl, f⟩ <;> refine ⟨rfl, ?_⟩ <;>
    cases v <;> simp [Fits] at * <;> omega

/-- For every input covered by the entry bound, the reference interpreter
succeeds, agrees with the byte implementation and respects the exit bound. -/
theorem sound (b : Block Op) {s t : Nat} {x : UInt8} {f : Bool}
    (ok : check b s f = some t) (input : x.toNat ≤ s) :
    monitor b x.toNat = some (asNat (execute b x)) ∧ Fits f t (execute b x) := by
  obtain ⟨w, h, rfl, fit⟩ := Block.sound (ops f) (joins f) b ok
    (show Rel f s (.ok x.toNat) (.ok x) from ⟨rfl, input⟩)
  exact ⟨h, fit⟩

theorem infallible (b : Block Op) {s t : Nat} {x : UInt8}
    (ok : check b s = some t) (input : x.toNat ≤ s) :
    ∃ y, execute b x = .ok y ∧ monitor b x.toNat = some (.ok y.toNat) ∧ y.toNat ≤ t := by
  have h := sound b ok input
  cases e : execute b x <;> simp [e, asNat, Fits] at h ⊢
  exact h

/-- Update a running value with a parity-dependent input and halve it.
The branch join is max(254, 192), so halving recovers the declared bound. -/
def smooth (n : Nat) : Block Op :=
  .seq (.one (.widen 127)) (.repeat n
    (.seq (.branch (.one (.add 127)) (.one (.add 65))) (.one .half)))

theorem smooth_ok (n : Nat) : check (smooth n) 0 = some 127 := by rfl

def count (n : Nat) : Block Op := .repeat n (.one (.add 1))

def tryCount (n : Nat) : Block Op :=
  .seq (.one (.widen 255)) (.repeat n (.one (.tryAdd 1)))

theorem tryCount_ok (n : Nat) : check (tryCount n) 0 true = some 255 := by rfl

theorem tryCount_needs_status (n : Nat) : check (tryCount n) 0 = none := by rfl

private theorem sticky (n : Nat) :
    Block.times (step (.tryAdd 1)) n .overflow = some .overflow := by
  induction n with
  | zero => rfl
  | succ n ih => exact ih

private theorem counter (f : Bool) (n x : Nat) (hx : x < 256) :
    monitor (.repeat n (.one (if f then .tryAdd 1 else .add 1))) x =
      if x + n < 256 then some (.ok (x + n)) else if f then some .overflow else none := by
  induction n generalizing x with
  | zero => simp [monitor, Block.eval, Block.times, hx]
  | succ n ih =>
    by_cases h : x + 1 < 256
    · have hi := ih (x + 1) h
      have e : x + 1 + n = x + (n + 1) := by omega
      cases f <;> simpa [monitor, Block.eval, Block.times, step,
        show (1 : UInt8).toNat = 1 by rfl, h, e] using hi
    · have late : ¬ x + (n + 1) < 256 := by omega
      cases f <;> simp [monitor, Block.eval, Block.times, step,
        show (1 : UInt8).toNat = 1 by rfl, h, late]
      exact sticky n

/-- Every count up to 255 from zero is safe, but the loop invariant cannot
express how much room is left as a function of the iteration count. -/
theorem missed (n : Nat) (h : n < 256) :
    check (count n) 0 = none ∧ monitor (count n) 0 = some (.ok n) := by
  refine ⟨rfl, ?_⟩
  simpa [count, h] using counter false n 0 (by decide)

/-- The fallible counter computes the precise result for any byte and trip count. -/
theorem tryCount_result (n : Nat) (x : UInt8) :
    asNat (execute (tryCount n) x) =
      if x.toNat + n < 256 then .ok (x.toNat + n) else .overflow := by
  have ok : check (tryCount n) 255 true = some 255 := by rfl
  have hx : x.toNat < 256 := x.toNat_lt
  have h := (sound (tryCount n) ok (x := x) (by omega)).1
  have ref := counter true n x.toNat hx
  change monitor (tryCount n) x.toNat = _ at ref
  rw [h] at ref
  split <;> rename_i cond <;> simpa [cond] using ref

/-- Accepting a loop when just its first iteration fits is unsound.
Starting at 254 the second increment faults, and the erased version wraps. -/
def firstOnly : Block Op → Nat → Option Nat
  | .repeat _ body, s => check body s
  | b, s => check b s

theorem unsafe_relaxation :
    firstOnly (count 2) 254 = some 255 ∧
    check (count 2) 254 = none ∧ monitor (count 2) 254 = none ∧
    execute (count 2) 254 = .ok 0 := by decide

theorem handled :
    check (tryCount 2) 254 true = some 255 ∧
    monitor (tryCount 2) 254 = some .overflow ∧ execute (tryCount 2) 254 = .overflow := by decide

end PhaseZero.Numbers
