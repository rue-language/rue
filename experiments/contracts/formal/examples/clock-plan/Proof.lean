import RueGold
open RueGold

namespace Replay

-- Checked export SHA-256 ac58b558a06a3ac9a57036cd2df5d8396050644ceed200b8fbff9b9113b775b4
def input : Program :=
  ⟨[⟨0, 86399⟩], ⟨0, 86399⟩,
    (.branch .ge (.var 0) (.lit 86340) (.bin .sub (.var 0) (.lit 86340)) (.bin .add (.var 0) (.lit 60)))⟩

set_option maxRecDepth 8192 in
theorem input_matches_export : Wire.encode "advance" true input =
    (["{\"function\":\"adv",
      "ance\",\"no_panic\"",
      ":true,\"requires\"",
      ":[[0,86399]],\"en",
      "sures\":[0,86399]",
      ",\"body\":[\"if\",\">",
      "=\",[\"var\",0],[\"l",
      "it\",86340],[\"bin",
      "\",\"-\",[\"var\",0],",
      "[\"lit\",86340]],[",
      "\"bin\",\"+\",[\"var\"",
      ",0],[\"lit\",60]]]",
      "}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

theorem input_binding : input = Law.advance.program := rfl
theorem input_behavior : Realizes input Law.advance.model :=
  Law.advance.linked input_binding

theorem safe : Safe input.inputs input.post input.body := input_behavior.safe
theorem inhabited : Fits input.inputs (input.inputs.map Interval.lo) :=
  Law.advance.inhabited

theorem machine_safe (env) (h : Fits input.inputs env) :
    ∃ n, execute env input.body = .ok n ∧ Holds input.post n := by
  rw [execute_correct]
  exact safe env h

theorem can_erase_checks (env) (h : Fits input.inputs env) :
    eval env input.body = .ok (Fast.run (env.map UInt64.ofNat) input.body).toNat :=
  Fast.erase_checks safe h

-- Checked export SHA-256 615547f0a2a9a1d96e6fb74b4a2b7fdc8b9922a9744f0bd3ef95cf9ea82a3566
def reference : Program :=
  ⟨[⟨0, 86399⟩], ⟨0, 86399⟩,
    (.bin .rem (.bin .add (.var 0) (.lit 60)) (.lit 86400))⟩

set_option maxRecDepth 8192 in
theorem reference_matches_export : Wire.encode "advance" true reference =
    (["{\"function\":\"adv",
      "ance\",\"no_panic\"",
      ":true,\"requires\"",
      ":[[0,86399]],\"en",
      "sures\":[0,86399]",
      ",\"body\":[\"bin\",\"",
      "%\",[\"bin\",\"+\",[\"",
      "var\",0],[\"lit\",6",
      "0]],[\"lit\",86400",
      "]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

theorem reference_binding : reference = Law.clockSpec.program := rfl
theorem reference_behavior : Realizes reference Law.clockSpec.model :=
  Law.clockSpec.linked reference_binding

theorem agrees (env) (h : Fits input.inputs env) :
    eval env input.body = eval env reference.body ∧
    execute env input.body = execute env reference.body := by
  rw [execute_correct, execute_correct, (input_behavior env h).1,
      (reference_behavior env h).1]
  exact ⟨rfl, rfl⟩

def code : List UInt8 :=
  [2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 68, 81, 1, 0, 0, 0,
   0, 0, 37, 2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 68, 81, 1,
   0, 0, 0, 0, 0, 17, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0,
   1, 60, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0]

theorem encodable : Plan.valid input = true := by decide +kernel
set_option maxRecDepth 8192 in
theorem emitted : Plan.encode input = code := by decide +kernel

theorem bytecode (env) (h : Fits input.inputs env) :
    ∃ n, Plan.runBytes env code = some n ∧
      eval env input.body = .ok n ∧ Holds input.post n :=
  Plan.bytes_safe safe encodable emitted env h

theorem exact_answer (env) (h : Fits input.inputs env) :
    Plan.runBytes env code = some (Law.advance.model env) := by
  obtain ⟨n, ran, returned, _⟩ := bytecode env h
  rw [(input_behavior env h).1, Except.ok.injEq] at returned
  rw [returned, ran]

end Replay
