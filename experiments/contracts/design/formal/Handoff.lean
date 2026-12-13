import OwnershipCheck
import Lean.Data.Json.Elab

/-! A two-track queue built by examples/handoff.ruex. The source audit
compares the emitted plans against both variants. The proofs cover JSON
decoding, ownership checks, execution in RueMachine and JSON traces. The
frontend and native backend remain outside the proof. -/
namespace RueHandoff
open RueMachine

def encoded (i : Nat) : Lean.Json := json% {
  "types":[{"name":"Track","fields":[["events","Buffer<u64>"]],"invariants":[]}],
  "ranges":[],
  "capabilities":[],
  "functions":[
    {"name":"handoff","module":"Handoff","public":false,"no_panic":false,"using":[],
     "params":[["value","v0","u64"],["value","v1","u64"]],"result":"u64",
     "locals":{"v0":"u64","v1":"u64","v2":"Buffer<Track>","v3":"Buffer<Track>",
               "v4":"Buffer<u64>","v5":"Track","v6":"Buffer<u64>","v7":"Track",
               "v8":"u64","v9":"Track","v10":"u64","v11":"Track","v12":"Buffer<u64>",
               "v13":"u64","v14":"u64"},
     "body":[["new","v2"],["new","v3"],["new","v4"],["push","v4","v0"],
             ["pack","v5",["v4"]],["push","v2","v5"],["new","v6"],["push","v6","v1"],
             ["pack","v7",["v6"]],["push","v2","v7"],
             ["lit","v8",$(i)],["remove","v9","v2","v8"],["push","v3","v9"],
             ["lit","v10",0],["at","v11","v3","v10"],["get","v12","v11","events"],
             ["lit","v13",0],["at","v14","v12","v13"],["drop","v3"],["drop","v2"],["ret","v14"]]},
    {"name":"main","module":"Handoff","public":true,"no_panic":false,"using":[],
     "params":[],"result":"u64","locals":{"v0":"u64","v1":"u64","v2":"u64"},
     "body":[["lit","v0",60],["lit","v1",67],["call","v2","handoff",["v0","v1"]],["ret","v2"]]}
  ],
  "entry":"main"
}

#guard (Lean.Json.parse (include_str "handoff.json")).toOption == some (encoded 0)

def handoff (i : Nat) : Fn :=
  ⟨[⟨false, "v0"⟩, ⟨false, "v1"⟩],
   [.new "v2", .new "v3", .new "v4", .push "v4" "v0",
    .pack "v5" [("events","v4")], .push "v2" "v5", .new "v6", .push "v6" "v1",
    .pack "v7" [("events","v6")], .push "v2" "v7",
    .lit "v8" i, .remove "v9" "v2" "v8", .push "v3" "v9",
    .lit "v10" 0, .read "v11" "v3" "v10", .project "v12" "v11" "events",
    .lit "v13" 0, .read "v14" "v12" "v13", .drop "v3", .drop "v2", .ret "v14"]⟩

def entry : Fn :=
  ⟨[], [.lit "v0" 60, .lit "v1" 67, .call "v2" "handoff" ["v0","v1"], .ret "v2"]⟩

def program (i : Nat) : Program := [("handoff", handoff i), ("main", entry)]

set_option maxRecDepth 20000
set_option maxHeartbeats 4000000

theorem decoded : RueWire.program (encoded 0) = .ok (program 0, "main") := by rfl'
theorem decoded_second : RueWire.program (encoded 1) = .ok (program 1, "main") := by rfl'
theorem ownership_ok : OwnershipCheck.request (encoded 0) = .ok () := by rfl'
theorem ownership_second_ok : OwnershipCheck.request (encoded 1) = .ok () := by rfl'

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

private def own (x : String) (v : Value) : String × Cell := (x, ⟨v,false⟩)
private def track (id n : Nat) : Value := .record [("events", .buffer id #[.atom n])]
def args (a b : Nat) : Store := [own "v1" (.atom b), own "v0" (.atom a)]
private def params (a b : Nat) : Store := [own "v0" (.atom a), own "v1" (.atom b)]
private def loaded (a b f : Nat) : State :=
  {locals := own "v2" (.buffer 0 #[track 2 a, track 3 b]) ::
      own "v3" (.buffer 1 #[]) :: params a b,
   heap := #[true,true,true,true], fuel := f}

/-- Pending owns both event buffers. Ready is empty. -/
private theorem load (i a b f depth : Nat) :
    eval (program i) (depth+1) (handoff i).body {locals := params a b, fuel := f+10} =
    eval (program i) (depth+1) ((handoff i).body.drop 10) (loaded a b f) := by
  let t₁ : State := {locals := own "v2" (.buffer 0 #[]) :: params a b, heap := #[true], fuel := f+9}
  let t₂ : State := {locals := own "v3" (.buffer 1 #[]) :: t₁.locals,
                      heap := #[true,true], fuel := f+8}
  let t₃ : State := {locals := own "v4" (.buffer 2 #[]) :: t₂.locals,
                      heap := #[true,true,true], fuel := f+7}
  let t₄ := {t₃ with locals := own "v4" (.buffer 2 #[.atom a]) :: t₂.locals, fuel := f+6}
  let t₅ := {t₃ with locals := own "v5" (track 2 a) :: t₂.locals, fuel := f+5}
  let t₆ := {t₃ with locals := own "v2" (.buffer 0 #[track 2 a]) ::
                   own "v3" (.buffer 1 #[]) :: params a b, fuel := f+4}
  let t₇ : State := {locals := own "v6" (.buffer 3 #[]) :: t₆.locals,
                      heap := #[true,true,true,true], fuel := f+3}
  let t₈ := {t₇ with locals := own "v6" (.buffer 3 #[.atom b]) :: t₆.locals, fuel := f+2}
  let t₉ := {t₇ with locals := own "v7" (track 3 b) :: t₆.locals, fuel := f+1}
  refine Eq.trans (next (t := t₁) (by rfl)) ?_
  refine Eq.trans (next (t := t₂) (by rfl)) ?_
  refine Eq.trans (next (t := t₃) (by rfl)) ?_
  refine Eq.trans (next (t := t₄) (by rfl)) ?_
  refine Eq.trans (next (t := t₅) (by rfl)) ?_
  refine Eq.trans (next (t := t₆) (by rfl)) ?_
  refine Eq.trans (next (t := t₇) (by rfl)) ?_
  refine Eq.trans (next (t := t₈) (by rfl)) ?_
  refine Eq.trans (next (t := t₉) (by rfl)) ?_
  refine Eq.trans (next (t := loaded a b f) (by rfl)) ?_
  rfl

private def selected (second : Bool) (a b : Nat) := if second then b else a
private def chosen (second : Bool) (a b : Nat) :=
  track (selected second 2 3) (selected second a b)
private def pending (second : Bool) (a b : Nat) :=
  own "v2" (.buffer 0 #[chosen (!second) a b])
private def index (second : Bool) (a b : Nat) :=
  own "v8" (.atom second.toNat) :: params a b
private def routed (second : Bool) (a b f : Nat) : State :=
  {locals := own "v3" (.buffer 1 #[chosen second a b]) ::
              pending second a b :: index second a b,
   heap := #[true,true,true,true], fuel := f}

/-- Removal transfers precisely one track without releasing either event buffer. -/
private theorem route (second : Bool) (a b f depth : Nat) :
    eval (program second.toNat) (depth+1)
      ((handoff second.toNat).body.drop 10) (loaded a b (f+3)) =
    eval (program second.toNat) (depth+1)
      ((handoff second.toNat).body.drop 13) (routed second a b f) := by
  let t₁ := {loaded a b (f+2) with
    locals := own "v8" (.atom second.toNat) :: (loaded a b f).locals}
  let rest := #[track 2 a, track 3 b].eraseIdxIfInBounds second.toNat
  have keeps : rest = #[chosen (!second) a b] := by
    apply Array.toList_inj.mp
    cases second <;> simp [rest, chosen, selected]
  let t₂ := {loaded a b (f+1) with
    locals := own "v9" (chosen second a b) :: own "v2" (.buffer 0 rest) ::
      own "v8" (.atom second.toNat) :: own "v3" (.buffer 1 #[]) :: params a b}
  refine Eq.trans (next (t := t₁) ?_) ?_
  · cases second <;> rfl
  refine Eq.trans (next (t := t₂) ?_) ?_
  · cases second <;> rfl
  unfold t₂
  rw [keeps]
  refine Eq.trans (next (t := routed second a b f) (by rfl)) ?_
  rfl

private def readLocals (second : Bool) (a b : Nat) : Store :=
  [own "v14" (.atom (selected second a b)), own "v13" (.atom 0),
   ("v12", ⟨.buffer (selected second 2 3) #[.atom (selected second a b)], true⟩),
   ("v11", ⟨chosen second a b, true⟩), own "v10" (.atom 0)]

private def done (second : Bool) (f : Nat) : State :=
  {heap := #[false,false,false,false],
   drops := #[selected second 2 3, 1, selected second 3 2, 0], fuel := f}

private theorem finish (second : Bool) (a b f depth : Nat) :
    eval (program second.toNat) (depth+1)
      ((handoff second.toNat).body.drop 13) (routed second a b (f+8)) =
    .ok (some (.atom (selected second a b)))
      {done second f with locals := readLocals second a b ++ index second a b} := by
  let start := routed second a b f
  let ls := readLocals second a b
  let t₁ := {start with locals := ls.drop 4 ++ start.locals, fuel := f+7}
  let t₂ := {start with locals := ls.drop 3 ++ start.locals, fuel := f+6}
  let t₃ := {start with locals := ls.drop 2 ++ start.locals, fuel := f+5}
  let t₄ := {start with locals := ls.drop 1 ++ start.locals, fuel := f+4}
  let t₅ := {start with locals := ls ++ start.locals, fuel := f+3}
  let t₆ : State := {locals := ls ++ pending second a b :: index second a b,
                     heap := #[true,false,second,!second],
                     drops := #[selected second 2 3,1], fuel := f+2}
  let t₇ := {done second (f+1) with locals := ls ++ index second a b}
  refine Eq.trans (next (t := t₁) (by rfl)) ?_
  refine Eq.trans (next (t := t₂) (by rfl)) ?_
  refine Eq.trans (next (t := t₃) (by rfl)) ?_
  refine Eq.trans (next (t := t₄) (by rfl)) ?_
  refine Eq.trans (next (t := t₅) ?_) ?_
  · cases second <;> rfl
  refine Eq.trans (next (t := t₆) ?_) ?_
  · cases second <;> rfl
  refine Eq.trans (next (t := t₇) ?_) ?_
  · cases second <;> rfl
  rfl

attribute [local irreducible] eval

private theorem transfer (second : Bool) (a b f depth : Nat) :
    invoke (eval (program second.toNat) (depth+1)) (handoff second.toNat) ["v0","v1"]
      {locals := args a b, fuel := f+21} =
    .ok (.atom (selected second a b)) {done second f with locals := args a b} :=
  called (caller := args a b)
    (u := {done second f with locals := readLocals second a b ++ index second a b}) rfl
    ((load second.toNat a b (f+11) depth).trans
      ((route second a b (f+8) depth).trans (finish second a b f depth)))

/-- For all machine scalars (including every u64 pair), handoff returns
the first payload. The trace and empty live set witness release of
first.events, ready, second.events and pending in that order. -/
theorem transfer_first (a b f depth : Nat) :
    invoke (eval (program 0) (depth+1)) (handoff 0) ["v0","v1"]
      {locals := args a b, fuel := f+21} =
    .ok (.atom a) {locals := args a b, heap := #[false,false,false,false],
                   drops := #[2,1,3,0], fuel := f} :=
  transfer false a b f depth

/-- Changing only the removal index passes the same ownership checks.
Even when a = b, the trace distinguishes which track changed queues. -/
theorem transfer_second (a b f depth : Nat) :
    invoke (eval (program 1) (depth+1)) (handoff 1) ["v0","v1"]
      {locals := args a b, fuel := f+21} =
    .ok (.atom b) {locals := args a b, heap := #[false,false,false,false],
                   drops := #[3,1,2,0], fuel := f} :=
  transfer true a b f depth

private theorem entryBody (second : Bool) :
    eval (program second.toNat) 256 entry.body {} =
      .ok (some (.atom (selected second 60 67)))
        {done second 1999975 with
          locals := own "v2" (.atom (selected second 60 67)) :: args 60 67} := by
  refine Eq.trans (next (depth := 255)
    (t := {locals := [own "v0" (.atom 60)], fuel := 1999999}) ?_) ?_
  · rfl
  refine Eq.trans (next (depth := 255)
    (t := {locals := args 60 67, fuel := 1999998}) ?_) ?_
  · rfl
  refine Eq.trans (invokeNext (p := program second.toNat) (f := handoff second.toNat)
    (label := "handoff") (d := "v2") rfl (transfer second 60 67 1999976 254)) ?_
  rw [eval]
  rfl

private theorem mainRun (second : Bool) :
    run (program second.toNat) "main" #[] {} =
      .ok (selected second 60 67) (done second 1999975) := by
  have h : invoke (eval (program second.toNat) 256) entry [] {} =
      .ok (.atom (selected second 60 67)) (done second 1999975) :=
    called (caller := []) rfl (entryBody second)
  have found : (program second.toNat).lookup "main" = some entry := rfl
  simp only [run, found, Bind.bind, EStateM.bind, show entry.params = [] from rfl,
    Pure.pure, EStateM.pure, h]

theorem entrypoint :
    run (program 0) "main" #[] {} =
      .ok 60 {heap := #[false,false,false,false], drops := #[2,1,3,0], fuel := 1999975} :=
  mainRun false

theorem entrypoint_second :
    run (program 1) "main" #[] {} =
      .ok 67 {heap := #[false,false,false,false], drops := #[3,1,2,0], fuel := 1999975} :=
  mainRun true

private theorem request_of_run {i n r p fuel : Nat}
    (plan : RueWire.program (encoded i) = .ok (program i, "main"))
    (result : run (program i) "main" #[] {} = .ok n
      {heap := #[false,false,false,false], drops := #[r,1,p,0], fuel := fuel}) :
    RueWire.request (json% {"program": $(encoded i), "input":[]}) =
      .ok (json% {"result":$(n), "trap":false, "output":[], "created":4, "drops":[$(r),1,$(p),0]}) := by
  have readPlan :
      (json% {"program": $(encoded i), "input":[]}).getObjVal? "program" = .ok (encoded i) := rfl
  have readBytes :
      (json% {"program": $(encoded i), "input":[]}).getObjVal? "input" = .ok (.arr #[]) := rfl
  have empty : Array.mapM RueWire.byte #[] = .ok #[] := by
    simp
    rfl
  simp only [RueWire.request, Bind.bind, Except.bind, readPlan, readBytes, plan,
    show (Lean.Json.arr #[]).getArr? = .ok #[] from rfl, empty, result]
  unfold RueWire.trace
  change Except.ok _ = _
  congr 2
  simp [Lean.toJson, Lean.Array.toJson]
  repeat constructor

/-- The request handler returns the exact traces checked by the source audit. -/
theorem request :
    RueWire.request (json% {"program": $(encoded 0), "input":[]}) =
      .ok (json% {"result":60, "trap":false, "output":[], "created":4, "drops":[2,1,3,0]}) :=
  request_of_run decoded entrypoint

theorem request_second :
    RueWire.request (json% {"program": $(encoded 1), "input":[]}) =
      .ok (json% {"result":67, "trap":false, "output":[], "created":4, "drops":[3,1,2,0]}) :=
  request_of_run decoded_second entrypoint_second

end RueHandoff
