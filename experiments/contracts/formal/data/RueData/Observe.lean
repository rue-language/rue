import RueData.Wire
import Lean.Data.Json.Elab

/-! A complete caller, element loan, field reborrow, replacement and
second call. Compare this term with examples/observe.ruex. -/
namespace RueData.Observe
open RueFlow (Scalar domain)

def types : Schema := [
  ⟨"Sample", false, [
    ⟨"channel", some (.scalar .u8), domain .u8⟩,
    ⟨"reading", some (.scalar .u16), domain .u16⟩]⟩,
  ⟨"Readings", false, [
    ⟨"before", some (.scalar .u16), domain .u16⟩,
    ⟨"after", some (.scalar .u16), domain .u16⟩]⟩]

def read : Fn :=
  ⟨"read", [⟨"n", .loan (.scalar .u16), domain .u16⟩], .scalar .u16, domain .u16,
    false, false, .block [] (.name "n")⟩

def inspect : Fn :=
  ⟨"inspect", [⟨"s", .loan (.named "Sample"), domain .u64⟩], .scalar .u16, domain .u16,
    false, false, .block [] (.call "read" [.loan (.field (.name "s") "reading")] false false)⟩

def sample (name : String) : Expr :=
  .record "Sample" [.cast .u8 (.number 7), .name name]

def inspectFirst : Expr :=
  .call "inspect" [.loan (.index "log" (.number 0))] false false

def observe : Fn :=
  let param := fun x => Param.mk x (.value (.scalar .u16)) (domain .u16)
  ⟨"observe", [param "a", param "b"], .named "Readings", domain .u64, false, false,
    .block [
      .bind "log" (.buffer (.named "Sample")),
      .push "log" (sample "a"),
      .bind "saved" inspectFirst,
      .set "log" (.number 0) (sample "b")]
      (.record "Readings" [.name "saved", inspectFirst])⟩

def program : Program := ⟨types, [read, inspect, observe]⟩

set_option maxRecDepth 18000
set_option maxHeartbeats 1200000

theorem well_typed : checkProgram program = .ok () := by rfl

def word (n : Nat) (ok : n ≤ 65535) : Scalar := ⟨.u16, n, ok⟩

abbrev num (n : Nat) (ok : n ≤ 65535) : Value := .atom (word n ok)
abbrev item (n : Nat) (ok : n ≤ 65535) : Value :=
  .record "Sample" [.atom ⟨.u8, 7, by decide⟩, num n ok]

variable {a b : Nat}

def initial (ha : a ≤ 65535) (hb : b ≤ 65535) : Store :=
  [("b", {val := .value (num b hb)}), ("a", {val := .value (num a ha)})]

def buf (vals : Array Value) : String × Cell :=
  ("log", {val := .seq (.named "Sample") true vals})

def saved (ha : a ≤ 65535) : String × Cell := ("saved", {val := .value (num a ha)})

def st (locals : Store) (fuel : Nat) : State := {locals, fuel}

def step := executeStmt (eval program 511)
-- Break the interpreter run at each statement. Reducing all 39 steps
-- in one kernel conversion would repeatedly evaluate the same prefixes.
theorem first (ha : a ≤ 65535) (hb : b ≤ 65535) :
    step (.push "log" (sample "a")) (st (buf #[] :: initial ha hb) 199997) =
      .ok () (st (buf #[item a ha] :: initial ha hb) 199992) := by rfl

theorem reading (ha : a ≤ 65535) (hb : b ≤ 65535) :
    step (.bind "saved" inspectFirst) (st (buf #[item a ha] :: initial ha hb) 199992) =
      .ok () (st (saved ha :: buf #[item a ha] :: initial ha hb) 199980) := by rfl

theorem changeEntry (ha : a ≤ 65535) (hb : b ≤ 65535) :
    step (.set "log" (.number 0) (sample "b")) (st (saved ha :: buf #[item a ha] :: initial ha hb) 199980) =
      .ok () (st (saved ha :: buf #[item b hb] :: initial ha hb) 199974) := by rfl

theorem result (ha : a ≤ 65535) (hb : b ≤ 65535) :
    eval program 511 (.record "Readings" [.name "saved", inspectFirst])
      (st (saved ha :: buf #[item b hb] :: initial ha hb) 199974) =
      .ok (.value (.record "Readings" [num a ha, num b hb]))
        (st (saved ha :: buf #[item b hb] :: initial ha hb) 199961) := by rfl
def stmts (xs : List Stmt) : Run Unit := do
  for x in xs do step x

theorem stmts_cons (stmt : Stmt) (xs : List Stmt) (s t : State)
    (h : step stmt s = .ok () t) : stmts (stmt :: xs) s = stmts xs t := by
  simp [stmts, List.forIn_cons, Bind.bind, EStateM.bind, h, Pure.pure, EStateM.pure]

theorem all_stmts (ha : a ≤ 65535) (hb : b ≤ 65535) :
    stmts [.bind "log" (.buffer (.named "Sample")),
      .push "log" (sample "a"), .bind "saved" inspectFirst,
      .set "log" (.number 0) (sample "b")] (st (initial ha hb) 199999) =
      .ok () (st (saved ha :: buf #[item b hb] :: initial ha hb) 199974) := by
  have init : step (.bind "log" (.buffer (.named "Sample"))) (st (initial ha hb) 199999) =
      .ok () (st (buf #[] :: initial ha hb) 199997) := rfl
  rw [stmts_cons _ _ _ _ init, stmts_cons _ _ _ _ (first ha hb),
      stmts_cons _ _ _ _ (reading ha hb), stmts_cons _ _ _ _ (changeEntry ha hb)]
  rfl

theorem block_eval {ss : List Stmt} {e : Expr} {s t u : State} {v : Datum}
    (hs : stmts ss s = .ok () t) (hr : eval program 511 e t = .ok v u) :
    eval program 512 (.block ss e) {s with fuel := s.fuel + 1} =
      .ok v {u with locals := u.locals.drop (u.locals.length - s.locals.length)} := by
  rw [eval]
  simp only [stmts, step, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure] at hs
  simp only [tick, scope, get, getThe, MonadStateOf.get, modify, modifyGet, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.get, EStateM.modifyGet, set, MonadStateOf.set,
        EStateM.set, EStateM.pure]
  split at hs
  · rename_i h
    cases hs
    rw [h]
    simp only [hr]
  · contradiction

theorem body (ha : a ≤ 65535) (hb : b ≤ 65535) :
    eval program 512 observe.body (st (initial ha hb) 200000) =
      .ok (.value (.record "Readings" [num a ha, num b hb])) (st (initial ha hb) 199961) := by
  have h := block_eval (all_stmts ha hb) (result ha hb)
  simpa only [observe, st, initial, List.length_cons, List.length_nil, List.drop_succ_cons,
    List.drop_zero, Nat.reduceAdd, Nat.reduceSub] using h

/-- For all 2^32 pairs of readings, the first call saves the old value
and a second call after replacement sees the new one. Both calls borrow
a packed element and reborrow the last field. -/
theorem snapshot (a b : Nat) (ha : a ≤ 65535) (hb : b ≤ 65535) :
    run program observe [.atom (word a ha), .atom (word b hb)] =
      .ok (.value (.record "Readings" [num a ha, num b hb])) {fuel := 199961} := by
  have he : enter observe.params [.atom (word a ha), .atom (word b hb)] {} =
      .ok () (st (initial ha hb) 200000) := rfl
  simp [run, invoke, get, getThe, MonadStateOf.get, modify, modifyGet, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.get, EStateM.modifyGet, he, body ha hb]
  <;> rfl

def encoded : Lean.Json := json% {
  "types": [
    ["struct","Sample",[["channel","u8",0,255],["reading","u16",0,65535]]],
    ["struct","Readings",[["before","u16",0,65535],["after","u16",0,65535]]]
  ],
  "functions": [
    {"name":"read","params":[["n","&u16"]],"result":"u16",
     "requires":[[0,65535]],"ensures":[0,65535],"bang":false,"console":false,
     "body":["block",[],["name","n"]]},
    {"name":"inspect","params":[["s","&Sample"]],"result":"u16",
     "requires":[[0,18446744073709551615]],"ensures":[0,65535],"bang":false,"console":false,
     "body":["block",[],["call","read",[["loan",["field",["name","s"],"reading"]]],false,false]]},
    {"name":"observe","params":[["a","u16"],["b","u16"]],"result":"Readings",
     "requires":[[0,65535],[0,65535]],"ensures":[0,18446744073709551615],
     "bang":false,"console":false,
     "body":["block",[
       ["let","log",["buffer","Sample"]],
       ["push","log",[null,["record","Sample",[["cast","u8",["number",7]],["name","a"]]]]],
       ["let","saved",["call","inspect",[["loan",["index","log",["number",0]]]],false,false]],
       ["set","log",[["number",0],["record","Sample",[["cast","u8",["number",7]],["name","b"]]]]]
     ],["record","Readings",[["name","saved"],
        ["call","inspect",[["loan",["index","log",["number",0]]]],false,false]]]]}
  ]
}

theorem decoded : Request.program encoded = .ok program := by rfl
#guard (Lean.Json.parse (include_str "../examples/observe.json")).toOption == some encoded

end RueData.Observe
