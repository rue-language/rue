import RueData.Typing
import RueData.Eval

/-! The term in examples/sample.ruex. Branch order intentionally differs from
tag order. The array contains a decoy value at index zero. -/
namespace RueData.Sample
open RueFlow (Scalar domain)

def schema : Schema := [
  ⟨"Sample", false, [
    ⟨"channel", some (.scalar .u8), domain .u8⟩,
    ⟨"reading", some (.scalar .u16), domain .u16⟩]⟩,
  ⟨"Entry", true, [
    ⟨"Empty", none, domain .u64⟩,
    ⟨"Ready", some (.named "Sample"), domain .u64⟩,
    ⟨"Failed", some (.scalar .u32), domain .u32⟩]⟩]

def latest : Fn :=
  { name := "latest", params := [⟨"item", .value (.named "Entry"), domain .u64⟩],
    result := .scalar .u16, post := domain .u16, bang := false, console := false
    body := .block [
        .bind "log" (.array (.named "Entry") [.variant "Entry" "Empty" none, .name "item"])]
      (.cases (.index "log" (.number 1)) "Entry" [
        .mk "Ready" (some "s") (.block [] (.field (.name "s") "reading")),
        .mk "Failed" (some "code") (.block [] (.cast .u16 (.number 0))),
        .mk "Empty" none (.block [] (.cast .u16 (.number 0)))]) }

def program : Program := ⟨schema, [latest]⟩

set_option maxRecDepth 4096
set_option maxHeartbeats 2000000

theorem well_typed : checkProgram program = .ok () := by rfl

def ready (x y : Scalar) : Datum :=
  .value (.variant "Entry" "Ready" (some (.record "Sample" [.atom x, .atom y])))

theorem latest_ready (channel reading : Nat)
    (hc : channel ≤ RueFlow.Ty.u8.cap) (hr : reading ≤ RueFlow.Ty.u16.cap) :
    let value : Scalar := ⟨.u16, reading, hr⟩
    run program latest [ready ⟨.u8, channel, hc⟩ value] =
      .ok (.atom value) {fuel := 199989} := by
  rfl

theorem latest_empty :
    run program latest [.value (.variant "Entry" "Empty" none)] =
      .ok (.atom ⟨.u16, 0, by decide⟩) {fuel := 199989} := by rfl

theorem latest_failed (code : Nat) (h : code ≤ RueFlow.Ty.u32.cap) :
    run program latest [.value (.variant "Entry" "Failed" (some (.atom ⟨.u32, code, h⟩)))] =
      .ok (.atom ⟨.u16, 0, by decide⟩) {fuel := 199989} := by rfl

end RueData.Sample
