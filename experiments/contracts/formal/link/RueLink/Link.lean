import RueLink.Checker
import RueLink.Machine
import RueLink.Simulation
import RueLink.Model

/-! Incremental linking. Source calls enforce the full callee contract at
entry. In compiled code only the public entry needs that guard. Each private
function closes over previously installed definitions, never itself. -/
namespace RueLink
open RueGold (Interval Holds Fits)

def accepts : List Interval → List Nat → Bool
  | [], [] => true
  | r :: rs, x :: xs => decide (r.lo ≤ x ∧ x ≤ r.hi ∧ x ≤ RueGold.maxWord) && accepts rs xs
  | _, _ => false

theorem accepts_iff {rs : List Interval} {xs : List Nat} :
    accepts rs xs = true ↔ Fits rs xs := by
  induction rs generalizing xs <;> cases xs <;> simp_all [accepts, Fits, Holds]

-- Resolve even syntactically dead calls. The interval checker alone may
-- ignore an impossible path, but the linker must still resolve its symbols.
mutual
def resolved (ctx : Contracts) : Term → Bool
  | .var _ | .lit _ => true
  | .bin _ a b | .letE a b => resolved ctx a && resolved ctx b
  | .branch _ a b y n => resolved ctx a && resolved ctx b && resolved ctx y && resolved ctx n
  | .call i args =>
    match ctx i with
    | none => false
    | some s => s.inputs.length == args.length && resolvedArgs ctx args

def resolvedArgs (ctx : Contracts) : Args → Bool
  | .nil => true
  | .cons a as => resolved ctx a && resolvedArgs ctx as
end

structure World where
  contracts : Contracts
  source : Dispatch
  target : Dispatch

def empty : World := ⟨fun _ => none, fun _ _ => none, fun _ _ => none⟩

def install (w : World) (f : Func) (code : List UInt8) : World :=
  ⟨fun i => if i = f.id then some f.sig else w.contracts i,
   fun i xs => if i = f.id then
      if accepts f.sig.inputs xs then eval w.source xs f.body else none
    else w.source i xs,
   fun i xs => if i = f.id then Machine.runBytes w.target xs code else w.target i xs⟩

/-- An external caller has to satisfy the entry precondition. Internal calls
in the target have no guards, including calls on deeply nested paths. -/
def invoke (w : World) (i : Nat) (xs : List Nat) : Option Nat := do
  let sig ← w.contracts i
  if accepts sig.inputs xs then w.target i xs else none

structure Sound (w : World) : Prop where
  covers : Covers w.contracts w.source
  sim : Extends w.source w.target

/-- The obligations for a function depend on earlier signatures alone. -/
structure Step (ctx : Contracts) (f : Func) (code : List UInt8) : Prop where
  fresh : ctx f.id = none
  closed : resolved ctx f.body = true
  safety : certify ctx f = true
  fits : Machine.valid f.body = true
  bytes : Machine.encode f.body = code

theorem start : Sound empty := by
  constructor
  · intro i s h; contradiction
  · intro i env n h; contradiction

theorem link {w : World} {f : Func} {code : List UInt8}
    (sound : Sound w) (step : Step w.contracts f code) : Sound (install w f code) := by
  constructor
  · intro i s found xs fits
    by_cases isNew : i = f.id
    · simp only [install, isNew, if_true, Option.some.injEq] at found
      subst s
      simpa only [install, isNew, if_true, accepts_iff.mpr fits] using
        (certify_sound sound.covers step.safety xs fits)
    · simp only [install, if_neg isNew] at found ⊢
      exact sound.covers i s found xs fits
  · intro i xs n h
    by_cases isNew : i = f.id
    · simp only [install, isNew, if_true] at h ⊢
      split at h
      · exact Machine.bytes_correct (eval_mono sound.sim h) step.fits step.bytes
      · contradiction
    · simp only [install, if_neg isNew] at h ⊢
      exact sound.sim i xs n h

/-- A separately reviewed mathematical specification for each function.
This is a stronger obligation than preserving just the result interval. -/
def Implements (m : Models) (f : Func) : Prop :=
  ∀ xs, Fits f.sig.inputs xs → mathEval m xs f.body = m f.id xs

theorem start_models (m : Models) : ModelsAgree m empty.source := by
  intro i xs n h
  contradiction

theorem link_models {m : Models} {w : World} {f : Func} {code : List UInt8}
    (prev : ModelsAgree m w.source) (localLaw : Implements m f) :
    ModelsAgree m (install w f code).source := by
  intro i xs n h
  by_cases isNew : i = f.id
  · subst i
    simp only [install, if_true] at h
    split at h
    · rename_i valid
      rw [← localLaw xs (accepts_iff.mp valid)]
      exact math_correct prev h
    · contradiction
  · simp only [install, if_neg isNew] at h
    exact prev i xs n h

/-- Full composition theorem. The target executes actual bytes for each
function. A successful evaluation also witnesses every source call guard. -/
theorem composed {w : World} {i : Nat} {s : Sig} {xs : List Nat}
    (sound : Sound w) (entry : w.contracts i = some s) (fits : Fits s.inputs xs) :
    ∃ n, w.source i xs = some n ∧ invoke w i xs = some n ∧ Holds s.post n := by
  obtain ⟨n, ok, bound⟩ := sound.covers i s entry xs fits
  refine ⟨n, ok, ?_, bound⟩
  simp only [invoke, entry, Bind.bind, Option.bind_some, accepts_iff.mpr fits, if_true]
  exact sound.sim i xs n ok

theorem exact_answer {m : Models} {w : World} {i : Nat} {s : Sig} {xs : List Nat}
    (sound : Sound w) (models : ModelsAgree m w.source)
    (entry : w.contracts i = some s) (fits : Fits s.inputs xs) :
    invoke w i xs = some (m i xs) := by
  obtain ⟨n, src, out, _⟩ := composed sound entry fits
  rw [models i xs n src, out]

end RueLink
