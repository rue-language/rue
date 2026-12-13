import Std

/-! Structured control shared by all protocol experiments. The instruction set,
    static states and concrete worlds are parameters. A repeat count is a
    semantic input. It never controls how many times the checker visits a body. -/
namespace PhaseZero

inductive Block (A : Type) where
  | skip
  | one (op : A)
  | seq (left right : Block A)
  | branch (yes no : Block A)
  | repeat (n : Nat) (body : Block A)
  deriving Repr

namespace Block
variable {A S W V : Type}

def nodes : Block A → Nat
  | .skip | .one _ => 1
  | .seq l r | .branch l r => 1 + l.nodes + r.nodes
  | .repeat _ b => 1 + b.nodes

/-- The only implicit invariant is the state at entry. No search for
    a fixed point, path enumeration, or widening. -/
def analyze [DecidableEq S] (merge : S → S → Option S) (enabled : S → Bool)
    (δ : A → S → Option S) : Block A → S → Option S
  | .skip, s => some s
  | .one a, s => δ a s
  | .seq l r, s => (l.analyze merge enabled δ s).bind (r.analyze merge enabled δ)
  | .branch l r, s =>
    if enabled s then
      (l.analyze merge enabled δ s).bind fun t => (r.analyze merge enabled δ s).bind (merge t)
    else none
  | .repeat _ b, s => if b.analyze merge enabled δ s = some s then some s else none

def exactJoin [DecidableEq S] (s t : S) : Option S :=
  if s = t then some s else none

abbrev check [DecidableEq S] (enabled : S → Bool) (δ : A → S → Option S) (b : Block A) :=
  b.analyze exactJoin enabled δ

/-- Reference semantics. Refusal is observable even in the middle of a block. -/
def times (f : W → Option W) : Nat → W → Option W
  | 0, w => some w
  | n+1, w => (f w).bind (times f n)

def eval (step : A → W → Option W) (test : W → Option Bool) : Block A → W → Option W
  | .skip, w => some w
  | .one a, w => step a w
  | .seq l r, w => (l.eval step test w).bind (r.eval step test)
  | .branch l r, w => (test w).bind fun flag =>
    if flag then l.eval step test w else r.eval step test w
  | .repeat n b, w => times (b.eval step test) n w

/-- Executable semantics after erasing the monitors. -/
def iterate (f : W → W) : Nat → W → W
  | 0, w => w
  | n+1, w => iterate f n (f w)

def run (exec : A → W → W) (test : W → Bool) : Block A → W → W
  | .skip, w => w
  | .one a, w => exec a w
  | .seq l r, w => r.run exec test (l.run exec test w)
  | .branch l r, w => if test w then l.run exec test w else r.run exec test w
  | .repeat n b, w => iterate (b.run exec test) n w

/-- A simulation between a possibly refusing concrete world and an
    implementation with the permission checks and ghost state erased. -/
structure Local (enabled : S → Bool) (δ : A → S → Option S) (R : S → W → V → Prop)
    (step : A → W → Option W) (exec : A → V → V)
    (test : W → Option Bool) (choose : V → Bool) : Prop where
  op : ∀ a s t w v, δ a s = some t → R s w v →
    ∃ w', step a w = some w' ∧ R t w' (exec a v)
  guard : ∀ s w v, enabled s = true → R s w v → test w = some (choose v)

def Covers (R : S → W → V → Prop) (merge : S → S → Option S) : Prop :=
  ∀ l r t, merge l r = some t → ∀ w v, R l w v ∨ R r w v → R t w v

theorem exactCovers [DecidableEq S] (R : S → W → V → Prop) : Covers R exactJoin := by
  intro l r t eq w v h
  simp [exactJoin] at eq
  obtain ⟨rfl, rfl⟩ := eq
  exact h.elim id id

theorem sound [DecidableEq S] {merge : S → S → Option S} {enabled : S → Bool}
    {δ : A → S → Option S} {R : S → W → V → Prop}
    {step : A → W → Option W} {exec : A → V → V}
    {test : W → Option Bool} {choose : V → Bool}
    (law : Local enabled δ R step exec test choose) (joins : Covers R merge) (b : Block A)
    {s t : S} {w : W} {v : V} (ok : b.analyze merge enabled δ s = some t) (initial : R s w v) :
    ∃ w', b.eval step test w = some w' ∧ R t w' (b.run exec choose v) := by
  induction b generalizing s t w v with
  | skip => simp [analyze] at ok; subst t; exact ⟨w, rfl, initial⟩
  | one a => exact law.op a s t w v ok initial
  | seq l r il ir =>
    simp only [analyze, Option.bind_eq_some_iff] at ok
    obtain ⟨u, hl, hr⟩ := ok
    obtain ⟨_, el, ru⟩ := il hl initial
    simpa only [eval, run, el, Option.bind_some] using ir hr ru
  | branch l r il ir =>
    cases h : enabled s <;> simp [analyze, h, Option.bind_eq_some_iff] at ok
    obtain ⟨x, hl, y, hr, merged⟩ := ok
    simp only [eval, run, law.guard _ _ _ h initial, Option.bind_some]
    split
    · obtain ⟨w', el, rl⟩ := il hl initial
      exact ⟨w', el, joins _ _ _ merged _ _ (.inl rl)⟩
    · obtain ⟨w', er, rr⟩ := ir hr initial
      exact ⟨w', er, joins _ _ _ merged _ _ (.inr rr)⟩
  | «repeat» n b ih =>
    simp only [analyze] at ok
    split at ok
    · rename_i inv
      cases ok
      simp only [eval, run]
      induction n generalizing w v with
      | zero => exact ⟨w, rfl, initial⟩
      | succ n inner =>
        obtain ⟨_, eb, rb⟩ := ih inv initial
        simpa only [times, iterate, eb, Option.bind_some] using inner rb
    · contradiction

end Block
end PhaseZero
