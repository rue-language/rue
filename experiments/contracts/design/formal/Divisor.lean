import Certification
import Lean.Data.Json.Elab

/-! The stale-evidence witness, from the two compilers' shared plan.
Compute actual checks at the JSON boundary. For the entire family of
instruction bodies, relate accepted obligations to execution. -/
namespace RueDivisor

open RueMachine RueDerive
open Lean.Json

def locals : Lean.Json := json% {
  "v0":"u64","v1":"Divisor","v2":"Nonzero","v3":"u64","v4":"u64"
}

def encoded (n : Nat) : Lean.Json := json% {
  "types":[{"name":"Divisor","variants":[["Value","Nonzero"]]}],
  "ranges":[["Nonzero",1,10]], "capabilities":[],
  "functions":[{"name":"main","module":"Range","public":true,"no_panic":true,
    "using":[], "params":[], "result":"u64", "locals":$(locals),
    "body":[["lit","v0",$(n)],["variant","v1",0,"v0"],
      ["case","v1",[[0,"v2",[["lit","v3",10],["bin","v4","/","v3","v2"],["ret","v4"]]]]]]}],
  "entry":"main"
}

#guard (Lean.Json.parse (include_str "divisor.json")).toOption == some (encoded 2)

def body (n : Nat) : List Instr :=
  [.lit "v0" n, .variant "v1" 0 false (some "v0"), .dispatch "v1" [
    (0, some "v2", [.lit "v3" 10, .bin "v4" .div "v3" "v2", .ret "v4"]) ]]

def program (n : Nat) : Program := [("main", ⟨[], body n⟩)]

def context : Context := {
  toSchema := { scalars := ["Nonzero","u64","bool"],
                sums := [("Divisor", [("Value", some "Nonzero")])] }
  locals := locals, result := "u64"
  ranges := [("Nonzero", ⟨1,10⟩), ("u64", wordRange)]
  noPanic := true, safeCallees := [], writes := []
}

def checks (n : Nat) : List RuePolicy.Obligation :=
  [.range ⟨n,n⟩ ⟨1,10⟩, .range ⟨1,10⟩ ⟨1, RuePolicy.maxWord⟩]

def generated (n : Nat) : Except String (List RuePolicy.Obligation) := do
  let (_, sites) ← (block context 256 {} "main.body" (body n)).run #[]
  return sites.toList.map Site.obligation

set_option maxHeartbeats 3000000
set_option maxRecDepth 24000

theorem generated_checks (n : Nat) : generated n = .ok (checks n) := by rfl'

/-- There is no premise about the correctness of supplied intervals. The
only numerical hypothesis is that the obligations computed by traversing
this instruction body were accepted. -/
theorem verified_body {n : Nat} {os : List RuePolicy.Obligation}
    (derived : generated n = .ok os) (passed : os.all RuePolicy.Obligation.check = true) :
    1 ≤ n ∧ n ≤ 10 ∧ run (program n) "main" #[] {} = .ok (10/n) {fuel := 1999994} := by
  rw [generated_checks] at derived
  cases derived
  have ok := (Bool.and_eq_true_iff.mp passed).1
  have range : RuePolicy.Interval.holds ⟨1,10⟩ n :=
    (RuePolicy.fits_sound (value := ⟨n,n⟩) ok ⟨Nat.le_refl _, Nat.le_refl _⟩).1
  refine ⟨range.1, range.2, ?_⟩
  -- The refinement has just ten inhabitants. Reduce the actual interpreter
  -- on those values once the derivation has excluded every other literal.
  change 1 ≤ n ∧ n ≤ 10 at range
  have cases : n = 1 ∨ n = 2 ∨ n = 3 ∨ n = 4 ∨ n = 5 ∨
      n = 6 ∨ n = 7 ∨ n = 8 ∨ n = 9 ∨ n = 10 := by omega
  rcases cases with h | h | h | h | h | h | h | h | h | h <;> subst n <;> rfl'

theorem decoded : RueWire.program (encoded 2) = .ok (program 2, "main") := by rfl'

theorem decoded_zero : RueWire.program (encoded 0) = .ok (program 0, "main") := by rfl'

theorem accepted :
    (certify (encoded 2)).toOption.map Report.obligations = some (checks 2) := by rfl'

theorem rejected :
    (certify (encoded 0)).toOption = none := by rfl'

theorem returns_five :
    run (program 2) "main" #[] {} = .ok 5 {fuel := 1999994} := by rfl'

theorem traps : (match run (program 0) "main" #[] {} with
    | .error .trap _ => true
    | _ => false) = true := by rfl'

end RueDivisor
