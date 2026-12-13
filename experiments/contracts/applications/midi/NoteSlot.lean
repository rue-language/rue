import RueData.Wire
import Lean.Data.Json.Elab

/-! The counter for a borrowed Note depends only on its channel and key.
The theorem applies even when velocity and direction differ between notes. -/
namespace Polyphony
open RueData
open RueFlow (domain Scalar binary convert checked)
set_option maxHeartbeats 900000
set_option maxRecDepth 4096

def note : Decl :=
  ⟨"Note", false, [
    ⟨"key", some (.scalar .u8), ⟨0,127⟩⟩,
    ⟨"velocity", some (.scalar .u8), ⟨0,127⟩⟩,
    ⟨"down", some (.scalar .bool), ⟨0,1⟩⟩]⟩

def offset : Expr :=
  .binary .add
    (.binary .mul (.cast .u16 (.name "channel")) (.cast .u16 (.number 128)))
    (.cast .u16 (.field (.name "note") "key"))

def slot : Fn :=
  ⟨"note_slot", [⟨"channel", .value (.scalar .u8), ⟨0,15⟩⟩,
                  ⟨"note", .loan (.named "Note"), domain .u64⟩],
    .scalar .u16, ⟨0,2047⟩, false, false, .block [] offset⟩

def encodedNote : Lean.Json := json%
  ["struct","Note",[["key","u8",0,127],["velocity","u8",0,127],["down","bool",0,1]]]

def encodedSlot : Lean.Json := json% {
  "name":"note_slot", "params":[["channel","u8"],["note","&Note"]], "result":"u16",
  "requires":[[0,15],[0,18446744073709551615]], "ensures":[0,2047],
  "bang":false, "console":false,
  "body":["block",[],["+",["*",["cast","u16",["name","channel"]],
    ["cast","u16",["number",128]]],["cast","u16",["field",["name","note"],"key"]]]]
}

set_option maxRecDepth 12000 in
set_option maxHeartbeats 2000000 in
theorem pinned : Request.declaration encodedNote = .ok note ∧
    Request.function encodedSlot = .ok slot := ⟨rfl,rfl⟩

structure Input where
  channel : Fin 16
  key : Fin 128
  velocity : Fin 128
  down : Bool

def index (i : Input) : Nat := i.channel.val * 128 + i.key.val
theorem within (i : Input) : index i ≤ 2047 := by unfold index; omega

abbrev byte (n : Nat) (h : n ≤ 255) : Scalar := ⟨.u8, n, h⟩
abbrev word (n : Nat) (h : n ≤ 65535) : Scalar := ⟨.u16, n, h⟩

def channelArg (i : Input) : Datum := .atom (byte i.channel.val (by omega))

def noteArg (i : Input) : Datum :=
  .value (.record "Note" [.atom (byte i.key.val (by omega)),
    .atom (byte i.velocity.val (by omega)), .atom (RueFlow.truth i.down)])

def args (i : Input) : List Datum := [channelArg i, noteArg i]

def env (i : Input) : Store :=
  [("note", {val := noteArg i}), ("channel", {val := channelArg i})]

theorem enter_slot (i : Input) :
    enter slot.params (args i) {} = .ok () {locals := env i} := by
  have h : ¬15 < i.channel.val := by omega
  simp [enter, slot, args, env, List.forIn_cons, Std.toStream, Std.Stream.next?,
        channelArg, noteArg, Datum.atom, Datum.kind, Kind.localKind, Value.ty,
        acceptsScalar, RueFlow.Ty.cap, RueFlow.Bounds.holds, byte, h, Bind.bind, Pure.pure, EStateM.bind, EStateM.pure,
        EStateM.get, EStateM.modifyGet, declare, modify, get, modifyGet, getThe,
        MonadStateOf.get, MonadStateOf.modifyGet]
  <;> rfl

variable {p : Program} {d : Nat} {e a b : Expr} {x y z : Scalar} {s t u : State}

theorem widen {n : Nat} {h : n ≤ 255}
    (he : eval p d e s = .ok (.atom (byte n h)) t) :
    eval p (d+1) (.cast .u16 e) {s with fuel := s.fuel + 1} =
      .ok (.atom (word n (by omega))) t := by
  change EStateM.bind (eval p d e) (fun v => do
    let x ← asScalar v
    return Datum.atom (← liftResult (convert .u16 x))) s = _
  simp only [EStateM.bind, he]
  change EStateM.bind (liftResult (checked .u16 n)) (fun v => pure (Datum.atom v)) t = _
  simp [checked, RueFlow.Ty.cap, show n ≤ 65535 by omega]
  <;> rfl

theorem arithmetic {code : RueFlow.Op} (ha : eval p d a s = .ok (.atom x) t)
    (hb : eval p d b t = .ok (.atom y) u) (hop : binary code x y = .ok z) :
    eval p (d+1) (.binary code a b) {s with fuel := s.fuel + 1} = .ok (.atom z) u := by
  change EStateM.bind (eval p d a) (fun l => do
    let lhs ← asScalar l
    let rhs ← asScalar (← eval p d b)
    return Datum.atom (← liftResult (binary code lhs rhs))) s = _
  simp only [EStateM.bind, ha]
  change EStateM.bind (eval p d b) (fun r => do
    let rhs ← asScalar r
    return Datum.atom (← liftResult (binary code x rhs))) t = _
  simp only [EStateM.bind, hb]
  change EStateM.bind (liftResult (binary code x y)) (fun v => pure (Datum.atom v)) u = _
  rw [hop]
  rfl

def result (i : Input) : Datum := .atom (word (index i) (by have := within i; omega))

theorem evaluated (schema : getDecl p.schema "Note" = some note) (i : Input) :
    eval p 511 offset {locals := env i, fuel := 199999} =
      .ok (result i) {locals := env i, fuel := 199990} := by
  let σ : Nat → State := fun n => {locals := env i, fuel := n}
  have channel : eval p 508 (.name "channel") (σ 199996) =
      .ok (.atom (byte i.channel.val (by omega))) (σ 199995) := rfl
  have stride : eval p 509 (.cast .u16 (.number 128)) (σ 199995) =
      .ok (.atom (word 128 (by decide))) (σ 199993) := rfl
  have key : eval p 509 (.field (.name "note") "key") (σ 199992) =
      .ok (.atom (byte i.key.val (by omega))) (σ 199990) := by
    change EStateM.bind (liftResult (project p.schema
      (.record "Note" [.atom (byte i.key.val (by omega)),
        .atom (byte i.velocity.val (by omega)), .atom (RueFlow.truth i.down)]) "key"))
      (fun v => pure (Datum.value v)) (σ 199990) = _
    simp only [project, schema]
    rfl
  have mul : binary .mul (word i.channel.val (by omega)) (word 128 (by decide)) =
      .ok (word (i.channel.val*128) (by omega)) := by
    change checked .u16 (i.channel.val*128) = _
    simp [checked, RueFlow.Ty.cap, word, show i.channel.val*128 ≤ 65535 by omega]
  have add : binary .add (word (i.channel.val*128) (by omega)) (word i.key.val (by omega)) =
      .ok (word (index i) (by unfold index; omega)) := by
    change checked .u16 (index i) = _
    simp [checked, RueFlow.Ty.cap, word, show index i ≤ 65535 by unfold index; omega]
  exact arithmetic (arithmetic (widen channel) stride mul) (widen key) add

theorem body (schema : getDecl p.schema "Note" = some note) (i : Input) :
    eval p 512 slot.body {locals := env i} =
      .ok (result i) {locals := env i, fuel := 199990} := by
  have hv := evaluated schema i
  change eval p (511+1) (.block [] offset) _ = _
  rw [eval]
  simp [tick, scope, modify, get, modifyGet, getThe, MonadStateOf.get, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, EStateM.get, EStateM.modifyGet,
        set, MonadStateOf.set, EStateM.set, hv]
  <;> rfl

/-- A valid input returns the exact slot in the declared interval without
any fault or output, leaving the caller's local store unchanged. -/
theorem checked_slot (schema : getDecl p.schema "Note" = some note) (i : Input) :
    run p slot (args i) = .ok (result i) {fuel := 199990} := by
  have he := enter_slot i
  have h := body schema i
  simp [run, invoke, get, getThe, MonadStateOf.get, modify, modifyGet, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.get, EStateM.modifyGet, he, h]
  simp [asValue, result, Datum.atom, word, slot, acceptsScalar, RueFlow.Ty.cap, RueFlow.Bounds.holds,
        Nat.not_lt.mpr (within i), Pure.pure, EStateM.pure]
  <;> rfl

def observe (p : Program) (i : Input) : Option Nat :=
  match run p slot (args i) with
  | .ok (.value (.atom x)) _ => some x.n
  | _ => none

/-- Two runs address the same counter exactly when both channel and key
match, independently of velocity and whether this is an attack or release. -/
theorem same_counter (schema : getDecl p.schema "Note" = some note) (i j : Input) :
    observe p i = observe p j ↔ i.channel = j.channel ∧ i.key = j.key := by
  simp [observe, checked_slot schema, result, Datum.atom, word, index]
  omega

/-- Every allocated slot is reachable. Divide the slot number into its
channel and key, then run the actual helper on that pair. -/
theorem all_slots (schema : getDecl p.schema "Note" = some note) (n : Fin 2048) :
    ∃ i : Input, observe p i = some n.val := by
  let i : Input := ⟨⟨n.val / 128, by omega⟩, ⟨n.val % 128, by omega⟩, ⟨1, by decide⟩, true⟩
  refine ⟨i, ?_⟩
  simp [observe, checked_slot schema, result, Datum.atom, word, index, i]
  omega

end Polyphony

def main : IO Unit :=
  IO.println (Lean.Json.arr #[Polyphony.encodedNote, Polyphony.encodedSlot]).compress
