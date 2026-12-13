import Wire
import Lean.Data.Json.Elab

/-! Pin the emitted program in examples/echo.ruex. The JSON theorem starts
at a JSON value. A separate guard checks the serialized fixture. A source
rebuild compares the fixture against the frontend's output. -/
namespace RueEcho
open Lean.Json
open RueMachine

def encoded : Lean.Json := json% {
  "types": [{"name":"Packet", "fields":[["data","Buffer<u64>"]], "invariants":[]}],
  "ranges": [],
  "capabilities":[],
  "functions": [
    {"name":"pack","module":"Echo","public":false,"no_panic":false,"using":[],
     "params":[["value","v0","u64"]], "result":"Packet",
     "locals":{"v0":"u64","v1":"Buffer<u64>","v2":"Packet"},
     "body":[["new","v1"],["push","v1","v0"],["pack","v2",["v1"]],["ret","v2"]]},
    {"name":"probe","module":"Echo","public":false,"no_panic":false,"using":[],
     "params":[["borrow","v0","Packet"]], "result":"u64",
     "locals":{"v0":"Packet","v1":"Buffer<u64>","v2":"u64","v3":"u64"},
     "body":[["get","v1","v0","data"],["lit","v2",0],["at","v3","v1","v2"],["ret","v3"]]},
    {"name":"echo","module":"Echo","public":false,"no_panic":false,"using":[],
     "params":[["value","v0","u64"]], "result":"u64",
     "locals":{"v0":"u64","v1":"Packet","v2":"Packet","v3":"u64"},
     "body":[["call","v1","pack",["v0"]],["move","v2","v1"],["call","v3","probe",["v2"]],
             ["drop","v2"],["ret","v3"]]},
    {"name":"main","module":"Echo","public":true,"no_panic":false,"using":[],
     "params":[],"result":"u64","locals":{"v0":"u64","v1":"u64"},
     "body":[["lit","v0",42],["call","v1","echo",["v0"]],["ret","v1"]]}
  ],
  "entry":"main"
}

#guard (Lean.Json.parse (include_str "echo.json")).toOption == some encoded

def pack : Fn :=
  ⟨[⟨false, "v0"⟩], [.new "v1", .push "v1" "v0", .pack "v2" [("data", "v1")], .ret "v2"]⟩

def probe : Fn :=
  ⟨[⟨true, "v0"⟩], [.project "v1" "v0" "data", .lit "v2" 0, .read "v3" "v1" "v2", .ret "v3"]⟩

def echo : Fn :=
  ⟨[⟨false, "v0"⟩], [.call "v1" "pack" ["v0"], .move "v2" "v1",
      .call "v3" "probe" ["v2"], .drop "v2", .ret "v3"]⟩

def entry : Fn := ⟨[], [.lit "v0" 42, .call "v1" "echo" ["v0"], .ret "v1"]⟩

def program : Program := [("pack", pack), ("probe", probe), ("echo", echo), ("main", entry)]

set_option maxRecDepth 20000
set_option maxHeartbeats 2000000

theorem decoded : RueWire.program encoded = .ok (program, "main") := by rfl'

-- Sequence calls using the explicit intermediate machine states.
private theorem called {s t u : State} {f : Fn} {xs : List String} {child : Block}
    {caller : Store} {v : Value} (hin : enter f xs s = .ok caller t)
    (body : child f.body t = .ok (some v) u) :
    invoke child f xs s = .ok v {u with locals := caller} := by
  simp only [invoke, Bind.bind, EStateM.bind, hin, body]
  rfl

private theorem next {p : Program} {depth : Nat} {s t : State} {op : Instr} {tail : List Instr}
    (h : step p (eval p depth) op s = .ok none t) :
    eval p (depth+1) (op :: tail) s = eval p (depth+1) tail t := by
  rw [eval, sequence]
  simp only [Bind.bind, EStateM.bind, h]

private theorem invokeNext {p : Program} {depth : Nat} {s t : State} {f : Fn} {label d : String}
    {args : List String} {tail : List Instr} {v : Value}
    (found : p.lookup label = some f) (ok : invoke (eval p depth) f args s = .ok v t) :
    eval p (depth+1) (.call d label args :: tail) {s with fuel := s.fuel+1} =
    eval p (depth+1) tail {t with locals := (d,⟨v,false⟩) :: erase d t.locals} := by
  apply next
  simp only [step, tick, save, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, get, getThe,
    MonadStateOf.get, EStateM.get, modify, modifyGet, MonadStateOf.modifyGet, EStateM.modifyGet,
    set, MonadStateOf.set, EStateM.set, found, ok]

private def packet (n : Nat) : Value := .record [("data", .buffer 0 #[.atom n])]
def arg (n : Nat) : Store := [("v0", ⟨.atom n, false⟩)]
private def slot (n : Nat) (f : Nat) : State :=
  {locals := ("v2", ⟨packet n,false⟩) :: arg n, heap := #[true], fuel := f}

private theorem packBody (n f depth : Nat) :
    eval program (depth+1) pack.body {locals := arg n, fuel := f+4} =
      .ok (some (packet n)) {locals := arg n, heap := #[true], fuel := f} := by
  let t₁ : State := {locals := ("v1", ⟨.buffer 0 #[],false⟩) :: arg n, heap := #[true], fuel := f+3}
  let t₂ : State := {locals := ("v1", ⟨.buffer 0 #[.atom n],false⟩) :: arg n, heap := #[true], fuel := f+2}
  refine Eq.trans (next (t := t₁) ?_) ?_
  · rfl
  refine Eq.trans (next (t := t₂) ?_) ?_
  · rfl
  refine Eq.trans (next (t := slot n (f+1)) ?_) ?_
  · rfl
  rfl

private theorem packCall (n f depth : Nat) :
    invoke (eval program (depth+1)) pack ["v0"] {locals := arg n, fuel := f+4} =
      .ok (packet n) {locals := arg n, heap := #[true], fuel := f} :=
  called (caller := arg n) rfl (packBody n f depth)

private theorem probeBody (n f depth : Nat) :
    eval program (depth+1) probe.body
        {locals := [("v0",⟨packet n,true⟩)], heap := #[true], fuel := f+4} =
      .ok (some (.atom n))
        {locals := [("v3",⟨.atom n,false⟩),("v2",⟨.atom 0,false⟩),
          ("v1",⟨.buffer 0 #[.atom n],true⟩),("v0",⟨packet n,true⟩)], heap := #[true], fuel := f} := by
  let t₁ : State :=
    {locals := [("v1",⟨.buffer 0 #[.atom n],true⟩),("v0",⟨packet n,true⟩)], heap := #[true], fuel := f+3}
  let t₂ : State := {t₁ with locals := ("v2",⟨.atom 0,false⟩) :: t₁.locals, fuel := f+2}
  let t₃ : State := {t₂ with locals := ("v3",⟨.atom n,false⟩) :: t₂.locals, fuel := f+1}
  refine Eq.trans (next (t := t₁) ?_) ?_
  · rfl
  refine Eq.trans (next (t := t₂) ?_) ?_
  · rfl
  refine Eq.trans (next (t := t₃) ?_) ?_
  · rfl
  rfl

private theorem probeCall (n f depth : Nat) :
    invoke (eval program (depth+1)) probe ["v2"] (slot n (f+4)) =
      .ok (.atom n) (slot n f) :=
  called (caller := (slot n f).locals) rfl (probeBody n f depth)

private def finished (n f : Nat) : State :=
  {locals := ("v3",⟨.atom n,false⟩) :: arg n, heap := #[false], drops := #[0], fuel := f}

-- Make the kernel check each call against its lemma. Unfolding every
-- instruction through three nested calls at once is needlessly expensive.
attribute [local irreducible] eval

private theorem echoBody (n f depth : Nat) :
    eval program (depth+2) echo.body {locals := arg n, fuel := f+13} =
      .ok (some (.atom n)) (finished n f) := by
  refine Eq.trans (invokeNext (p := program) (f := pack) (label := "pack") (d := "v1") rfl
    (packCall n (f+8) depth)) ?_
  refine Eq.trans (next (t := slot n (f+7)) ?_) ?_
  · rfl
  refine Eq.trans (invokeNext (p := program) (f := probe) (label := "probe") (d := "v3") rfl
    (probeCall n (f+2) depth)) ?_
  refine Eq.trans (next (t := finished n (f+1)) ?_) ?_
  · rfl
  rw [eval]; rfl

/-- For every argument (hence all 2^64 words), the emitted call returns
the input unchanged. After transferring the record, reading through the
borrow and dropping the new owner, exactly one heap slot has been created
and released. The program finishes without output or panic. -/
theorem packed_echo (n f depth : Nat) :
    invoke (eval program (depth+2)) echo ["v0"] {locals := arg n, fuel := f+13} =
      .ok (.atom n) {locals := arg n, heap := #[false], drops := #[0], fuel := f} :=
  called (caller := arg n) rfl (echoBody n f depth)

private theorem entryBody :
    eval program 256 entry.body {} =
      .ok (some (.atom 42))
        {locals := ("v1",⟨.atom 42,false⟩) :: arg 42, heap := #[false], drops := #[0], fuel := 1999984} := by
  refine Eq.trans (next (depth := 255) (t := {locals := arg 42, fuel := 1999999}) ?_) ?_
  · rfl
  refine Eq.trans (invokeNext (p := program) (f := echo) (label := "echo") (d := "v1") rfl
    (packed_echo 42 1999985 253)) ?_
  rw [eval]; rfl

theorem entrypoint :
    run program "main" #[] {} = .ok 42 {heap := #[false], drops := #[0], fuel := 1999984} := by
  have h : invoke (eval program 256) entry [] {} =
      .ok (.atom 42) {heap := #[false], drops := #[0], fuel := 1999984} :=
    called (caller := []) rfl entryBody
  have found : program.lookup "main" = some entry := rfl
  simp only [run, found, Bind.bind, EStateM.bind, show entry.params = [] from rfl,
    Pure.pure, EStateM.pure, h]

/-- Omit precisely the cleanup between the probe and the return. -/
def missingDrop : Fn := {echo with body := echo.body.take 3 ++ echo.body.drop 4}

/-- An output-only test cannot detect the missing cleanup for *any*
argument. The heap slot and the release trace expose it immediately. -/
theorem lost_cleanup (n f depth : Nat) :
    invoke (eval program (depth+2)) missingDrop ["v0"] {locals := arg n, fuel := f+12} =
      .ok (.atom n) {locals := arg n, heap := #[true], drops := #[], fuel := f} := by
  let last := {slot n f with locals := ("v3",⟨.atom n,false⟩) :: (slot n f).locals}
  refine called (caller := arg n) (t := {locals := arg n, fuel := f+12}) (u := last) rfl ?_
  refine Eq.trans (invokeNext (p := program) (f := pack) (label := "pack") (d := "v1") rfl
    (packCall n (f+7) depth)) ?_
  refine Eq.trans (next (t := slot n (f+6)) ?_) ?_
  · rfl
  refine Eq.trans (invokeNext (p := program) (f := probe) (label := "probe") (d := "v3") rfl
    (probeCall n (f+1) depth)) ?_
  rw [eval]; rfl

end RueEcho
