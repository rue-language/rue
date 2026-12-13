import RueData.Wire
import Lean.Data.Json.Elab

/-! The seven-bit groups in MIDI pitch bend are sent least significant
first. Check that the actual evaluator constructs precisely that payload,
that it passes the enum refinement, and that encoding is reversible. -/
namespace MIDI
open RueData
open RueFlow (domain Scalar binary convert checked)
set_option maxHeartbeats 800000
set_option maxRecDepth 4096

def command : Decl :=
  ⟨"Command", true, [
    ⟨"Key", some (.named "Note"), domain .u64⟩,
    ⟨"Pressure", some (.named "Pair"), domain .u64⟩,
    ⟨"Control", some (.named "Pair"), domain .u64⟩,
    ⟨"Program", some (.scalar .u8), ⟨0,127⟩⟩,
    ⟨"Touch", some (.scalar .u8), ⟨0,127⟩⟩,
    ⟨"Bend", some (.scalar .u16), ⟨0,16383⟩⟩]⟩

def join : Expr :=
  .binary .add (.cast .u16 (.name "a"))
    (.binary .mul (.cast .u16 (.name "b")) (.cast .u16 (.number 128)))

def bend : Fn :=
  let arg := fun x => Param.mk x (.value (.scalar .u8)) ⟨0,127⟩
  ⟨"bend", [arg "a", arg "b"], .named "Command", domain .u64, false, false,
    .block [] (.variant "Command" "Bend" (some join))⟩

/- The sweep compares these two JSON values against the checked compiler
export. The kernel decodes them with the same parser as rue-data. -/
def encodedCommand : Lean.Json := json%
  ["enum","Command",[
    ["Key","Note",0,18446744073709551615],
    ["Pressure","Pair",0,18446744073709551615],
    ["Control","Pair",0,18446744073709551615],
    ["Program","u8",0,127],["Touch","u8",0,127],["Bend","u16",0,16383]]]

def encodedBend : Lean.Json := json% {
  "name":"bend", "params":[["a","u8"],["b","u8"]], "result":"Command",
  "requires":[[0,127],[0,127]], "ensures":[0,18446744073709551615],
  "bang":false, "console":false,
  "body":["block",[],["variant","Command","Bend",
    ["+",["cast","u16",["name","a"]],
      ["*",["cast","u16",["name","b"]],["cast","u16",["number",128]]]]]]
}

set_option maxRecDepth 12000 in
set_option maxHeartbeats 2000000 in
theorem command_pin : Request.declaration encodedCommand = .ok command := by rfl

set_option maxRecDepth 12000 in
set_option maxHeartbeats 2000000 in
theorem bend_pin : Request.function encodedBend = .ok bend := by rfl

abbrev byte (n : Nat) (h : n ≤ 127) : Scalar := ⟨.u8,n,by change n ≤ 255; omega⟩
abbrev word (n : Nat) (h : n ≤ 65535) : Scalar := ⟨.u16,n,h⟩

def payload (n : Nat) (h : n ≤ 16383) : Value := .atom (word n (by omega))
def result (n : Nat) (h : n ≤ 16383) : Datum :=
  .value (.variant "Command" "Bend" (some (payload n h)))

variable {a b : Nat} {p : Program}

def args (ha : a ≤ 127) (hb : b ≤ 127) : List Datum :=
  [.atom (byte a ha), .atom (byte b hb)]

def env (ha : a ≤ 127) (hb : b ≤ 127) : Store :=
  [("b", {val := .atom (byte b hb)}), ("a", {val := .atom (byte a ha)})]

theorem enter_bend (ha : a ≤ 127) (hb : b ≤ 127) :
    enter bend.params (args ha hb) {} = .ok () {locals := env ha hb} := by
  simp [enter, bend, args, env, List.forIn_cons, Std.toStream, Std.Stream.next?,
        Datum.atom, Datum.kind, Kind.localKind, Value.ty, acceptsScalar, RueFlow.Ty.cap,
        RueFlow.Bounds.holds, byte, Nat.not_lt.mpr ha, Nat.not_lt.mpr hb,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, EStateM.get, EStateM.modifyGet,
        declare, modify, get, modifyGet, getThe, MonadStateOf.get, MonadStateOf.modifyGet]
  <;> rfl

variable {d : Nat} {e e₁ e₂ : Expr} {x y z : Scalar} {s s₁ s₂ : State}

theorem cast {t : RueFlow.Ty}
    (he : eval p d e s = .ok (.atom x) s₁) (hx : convert t x = .ok y) :
    eval p (d+1) (.cast t e) {s with fuel := s.fuel + 1} = .ok (.atom y) s₁ := by
  change EStateM.bind (eval p d e) (fun v => do
    let n ← asScalar v
    return Datum.atom (← liftResult (convert t n))) s = _
  simp only [EStateM.bind, he]
  change EStateM.bind (liftResult (convert t x)) (fun v => pure (Datum.atom v)) s₁ = _
  rw [hx]
  rfl

theorem op {code : RueFlow.Op} (ha : eval p d e₁ s = .ok (.atom x) s₁)
    (hb : eval p d e₂ s₁ = .ok (.atom y) s₂) (hop : binary code x y = .ok z) :
    eval p (d+1) (.binary code e₁ e₂) {s with fuel := s.fuel + 1} = .ok (.atom z) s₂ := by
  change EStateM.bind (eval p d e₁) (fun l => do
    let lhs ← asScalar l
    let rhs ← asScalar (← eval p d e₂)
    return Datum.atom (← liftResult (binary code lhs rhs))) s = _
  simp only [EStateM.bind, ha]
  change EStateM.bind (eval p d e₂) (fun r => do
    let rhs ← asScalar r
    return Datum.atom (← liftResult (binary code x rhs))) s₁ = _
  simp only [EStateM.bind, hb]
  change EStateM.bind (liftResult (binary code x y)) (fun v => pure (Datum.atom v)) s₂ = _
  rw [hop]
  rfl

theorem checked_join (ha : a ≤ 127) (hb : b ≤ 127) :
    eval p 510 join {locals := env ha hb, fuel := 199998} =
    .ok (.value (payload (a + b*128) (by omega))) {locals := env ha hb, fuel := 199990} := by
  have castA : convert .u16 (byte a ha) = .ok (word a (by omega)) := by
    change checked .u16 a = _
    simp [checked, RueFlow.Ty.cap, word, show a ≤ 65535 by omega]
  have castB : convert .u16 (byte b hb) = .ok (word b (by omega)) := by
    change checked .u16 b = _
    simp [checked, RueFlow.Ty.cap, word, show b ≤ 65535 by omega]
  have mul : binary .mul (word b (by omega)) (word 128 (by decide)) =
      .ok (word (b*128) (by omega)) := by
    change checked .u16 (b*128) = _
    simp [checked, RueFlow.Ty.cap, word, show b*128 ≤ 65535 by omega]
  have add : binary .add (word a (by omega)) (word (b*128) (by omega)) =
      .ok (word (a + b*128) (by omega)) := by
    change checked .u16 (a + b*128) = _
    simp [checked, RueFlow.Ty.cap, word, show a + b*128 ≤ 65535 by omega]
  let s : Nat → State := fun n => {locals := env ha hb, fuel := n}
  have readA : eval p 508 (.name "a") (s 199996) = .ok (.atom (byte a ha)) (s 199995) := rfl
  have readB : eval p 507 (.name "b") (s 199993) = .ok (.atom (byte b hb)) (s 199992) := rfl
  have k : eval p 508 (.cast .u16 (.number 128)) (s 199992) =
      .ok (.atom (word 128 (by decide))) (s 199990) := rfl
  exact op (cast readA castA) (op (cast readB castB) k mul) add

theorem valid (hc : getDecl p.schema "Command" = some command) {n : Nat} (h : n ≤ 16383) :
    makeVariant p.schema "Command" "Bend" (some (payload n h)) =
      .ok (.variant "Command" "Bend" (some (payload n h))) := by
  have mt : command.member "Bend" = some ⟨"Bend", some (.scalar .u16), ⟨0,16383⟩⟩ := rfl
  have ok : (Member.mk "Bend" (some (.scalar .u16)) ⟨0,16383⟩).accepts
      (some (payload n h)) = true := by
    change (true && decide (0 ≤ n ∧ n ≤ 16383)) = true
    simp [h]
  unfold makeVariant
  rw [hc]
  simp only [mt, ok]
  rfl

theorem body (hc : getDecl p.schema "Command" = some command) (ha : a ≤ 127) (hb : b ≤ 127) :
    eval p 512 bend.body {locals := env ha hb} =
    .ok (result (a+b*128) (by omega)) {locals := env ha hb, fuel := 199990} := by
  have hv : eval p 511 (.variant "Command" "Bend" (some join))
      {locals := env ha hb, fuel := 199999} =
      .ok (result (a+b*128) (by omega)) {locals := env ha hb, fuel := 199990} := by
    change EStateM.bind (Option.mapM (fun e => do asValue (← eval p 510 e)) (some join))
      (fun data => do return Datum.value (← liftResult (makeVariant p.schema "Command" "Bend" data)))
      {locals := env ha hb, fuel := 199998} = _
    simp only [Option.mapM, Functor.map, EStateM.map, Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, checked_join ha hb]
    change EStateM.bind (liftResult (makeVariant p.schema "Command" "Bend"
      (some (payload (a+b*128) (by omega))))) (fun y => pure (Datum.value y))
      {locals := env ha hb, fuel := 199990} = _
    rw [valid hc]
    rfl
  change eval p (511+1) (.block [] (.variant "Command" "Bend" (some join))) _ = _
  rw [eval]
  simp [tick, scope, modify, get, modifyGet, getThe, MonadStateOf.get, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, EStateM.get, EStateM.modifyGet,
        set, MonadStateOf.set, EStateM.set, hv]
  <;> rfl

/-- Every legal pair of data bytes constructs a checked Command.Bend
without a trap, console effect or change to the caller's locals. -/
theorem all_bytes (hc : getDecl p.schema "Command" = some command)
    (ha : a ≤ 127) (hb : b ≤ 127) :
    run p bend (args ha hb) = .ok (result (a+b*128) (by omega)) {fuel := 199990} := by
  have he := enter_bend ha hb
  have h := body hc ha hb
  simp [run, invoke, get, getThe, MonadStateOf.get, modify, modifyGet, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.get, EStateM.modifyGet, he, h]
  <;> rfl

/-- All 14-bit wheel positions round-trip, including the midpoint 8192. -/
theorem round_trip (hc : getDecl p.schema "Command" = some command) (n : Nat) (h : n ≤ 16383) :
    run p bend (args (a := n % 128) (b := n / 128) (by omega) (by omega)) =
      .ok (result n h) {fuel := 199990} := by
  rw [all_bytes hc]
  have same : n % 128 + n / 128 * 128 = n := by omega
  simp [result, payload, word, same]

end MIDI

/-- Emit the exact pinned JSON values for comparison with the compiler. -/
def main : IO Unit :=
  IO.println (Lean.Json.arr #[MIDI.encodedCommand, MIDI.encodedBend]).compress
