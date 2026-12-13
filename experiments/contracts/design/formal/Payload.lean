import Enums
import Lean.Data.Json.Elab

/-! Pin the plan of payload.ruex. The match puts Missing before Data,
although Data has tag zero. Check the actual arm bodies for arbitrary
buffer contents, allocation IDs and surrounding heaps. -/
namespace RuePayload

open RueMachine Lean.Json

def encoded (cleanup : Bool) : Lean.Json :=
  let data := if cleanup then json% [["len","v3","v2"],["drop","v2"],["ret","v3"]]
              else json% [["len","v3","v2"],["ret","v3"]]
  json% {
    "types":[{"name":"Chunk","variants":[["Data","Buffer<u64>"],["Missing",null]]}],
    "ranges":[],
    "capabilities":[],
    "functions":[
      {"name":"count","module":"Payload","public":false,"no_panic":true,"using":[],
       "params":[["value","v0","Chunk"]],"result":"u64",
       "locals":{"v0":"Chunk","v1":"u64","v2":"Buffer<u64>","v3":"u64"},
       "body":[["case","v0",[[1,null,[["lit","v1",0],["ret","v1"]]],[0,"v2",$(data)]]]]},
      {"name":"main","module":"Payload","public":true,"no_panic":false,"using":[],
       "params":[],"result":"u64",
       "locals":{"v0":"Buffer<u64>","v1":"u64","v2":"Chunk","v3":"u64","v4":"u64",
                 "v5":"Chunk","v6":"u64","v7":"u64"},
       "body":[["new","v0"],["lit","v1",42],["push","v0","v1"],["variant","v2",1,null],
               ["call","v3","count",["v2"]],["copy","v4","v3"],["variant","v5",0,"v0"],
               ["call","v6","count",["v5"]],["bin","v7","+","v4","v6"],["ret","v7"]]}
    ],
    "entry":"main"
  }

#guard (Lean.Json.parse (include_str "payload.json")).toOption == some (encoded true)

def count : Fn :=
  ⟨[⟨false,"v0"⟩], [.dispatch "v0" [
    (1, none, [.lit "v1" 0, .ret "v1"]),
    (0, some "v2", [.len "v3" "v2", .drop "v2", .ret "v3"])]]⟩

def entry : Fn :=
  ⟨[], [.new "v0", .lit "v1" 42, .push "v0" "v1", .variant "v2" 1 true none,
    .call "v3" "count" ["v2"], .copy "v4" "v3", .variant "v5" 0 true (some "v0"),
    .call "v6" "count" ["v5"], .bin "v7" .add "v4" "v6", .ret "v7"]⟩

def program : Program := [("count", count), ("main", entry)]

set_option maxRecDepth 16000
set_option maxHeartbeats 2000000

theorem decoded : RueWire.program (encoded true) = .ok (program, "main") := by rfl'
theorem ownership_ok : OwnershipCheck.request (encoded true) = .ok () := by rfl'

theorem rejected_leak : OwnershipCheck.request (encoded false) =
    .error "count: invalid ownership, missing cleanup or missing return" := by rfl'

private theorem noChildren (ns : List Nat) : elementIds (ns.map Value.atom) = [] := by
  induction ns with
  | nil => rfl
  | cons _ _ ih => simp [elementIds, Value.ids, ih]

private def slot (x : String) (v : Value) : Store := [(x, ⟨v,false⟩)]

private theorem next {depth : Nat} {s t : State} {op : Instr} {tail : List Instr}
    (h : step program (eval program depth) op s = .ok none t) :
    eval program (depth+1) (op :: tail) s = eval program (depth+1) tail t := by
  rw [eval, sequence]
  simp only [Bind.bind, EStateM.bind, h]

private theorem selected {depth : Nat} {s t : State} {op : Instr} {v : Value}
    (h : step program (eval program depth) op s = .ok (some v) t) :
    eval program (depth+1) [op] s = .ok (some v) t := by
  rw [eval, sequence]
  simp only [Bind.bind, EStateM.bind, h, Pure.pure, EStateM.pure]

/-- On any live data buffer, the compiled count body returns its length,
releases its one allocation and emits nothing, even for an empty buffer. -/
theorem count_data (s : State) (id depth : Nat) (xs : Array Nat)
    (active : s.heap[id]? = some true) :
    let data := Value.buffer id (xs.map Value.atom)
    eval program (depth+2) count.body
      {s with locals := slot "v0" (.variant 0 true (some data)), fuel := s.fuel+4} =
      .ok (some (.atom xs.size)) {freed s id with locals := slot "v3" (.atom xs.size)} := by
  intro data
  let initial := {s with locals := slot "v2" data, fuel := s.fuel+3}
  let counted := {s with locals := slot "v3" (.atom xs.size) ++ slot "v2" data, fuel := s.fuel+2}
  let released := {freed s id with locals := slot "v3" (.atom xs.size), fuel := s.fuel+1}
  apply selected
  change eval program (depth+1) [.len "v3" "v2", .drop "v2", .ret "v3"] initial = _
  refine Eq.trans (next (t := counted) ?_) ?_
  · simp only [initial, slot, data, counted, step, tick, contents, lookup, live,
      Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get, EStateM.get,
      set, MonadStateOf.set, EStateM.set, active, List.lookup_cons_self,
      Pure.pure, EStateM.pure, Array.size_map]
    rfl
  refine Eq.trans (next (t := released) ?_) ?_
  · let before := {s with locals := slot "v3" (.atom xs.size)}
    have consumed : consume "v2" {counted with fuel := s.fuel+1} =
        .ok data {before with fuel := s.fuel+1} := rfl
    have dropped : dropValue data {before with fuel := s.fuel+1} = .ok () released := by
      have ready : {before with fuel := s.fuel+1 : State}.heap[id]? = some true := active
      simp only [dropValue, data, Value.ids, Array.toList_map, noChildren, List.reverse_singleton,
        releaseAll, Bind.bind, EStateM.bind, release_ready ready]
      rfl
    simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get, EStateM.get,
      set, MonadStateOf.set, EStateM.set, counted] at consumed dropped ⊢
    simp only [consumed, dropped, Pure.pure, EStateM.pure]
  rfl

/-- Missing costs no allocation or release. -/
theorem count_missing (s : State) (depth : Nat) :
    eval program (depth+2) count.body
      {s with locals := slot "v0" (.variant 1 true none), fuel := s.fuel+3} =
      .ok (some (.atom 0)) {s with locals := slot "v1" (.atom 0)} := by rfl

private theorem call_count {depth : Nat} {s t u : State} {arg dst : String}
    {caller : Store} {v : Value} {tail : List Instr}
    (hin : enter count [arg] s = .ok caller t)
    (body : eval program depth count.body t = .ok (some v) u) :
    eval program (depth+1) (.call dst "count" [arg] :: tail) {s with fuel := s.fuel+1} =
      eval program (depth+1) tail {u with locals := (dst,⟨v,false⟩) :: erase dst caller} := by
  have found : program.lookup "count" = some count := rfl
  have invoked : invoke (eval program depth) count [arg] s =
      .ok v {u with locals := caller} := by
    simp only [invoke, Bind.bind, EStateM.bind, hin, body]
    rfl
  apply next
  simp only [step, tick, Bind.bind, EStateM.bind, get, getThe, MonadStateOf.get,
    EStateM.get, set, MonadStateOf.set, EStateM.set, found, invoked]
  rfl

-- Use the two count lemmas, so the kernel checks each argument handoff
-- without reducing both nested calls through the interpreter again.
attribute [local irreducible] eval

private theorem main_body :
    eval program 256 entry.body {} =
      .ok (some (.atom 1)) {
        locals := [("v7",⟨.atom 1,false⟩), ("v6",⟨.atom 1,false⟩),
          ("v4",⟨.atom 0,false⟩), ("v3",⟨.atom 0,false⟩), ("v1",⟨.atom 42,false⟩)],
        heap := #[false], drops := #[0], fuel := 1999983} := by
  let ns := slot "v1" (.atom 42)
  let data := Value.buffer 0 #[.atom 42]
  let start : State := {locals := slot "v0" (.buffer 0 #[]), heap := #[true], fuel := 1999999}
  let args := slot "v0" data ++ ns
  let caller := slot "v4" (.atom 0) ++ slot "v3" (.atom 0) ++ ns
  let first := {start with locals := slot "v2" (.variant 1 true none) ++ args, fuel := 1999995}
  let second := {start with locals := slot "v5" (.variant 0 true (some data)) ++ caller, fuel := 1999989}
  refine Eq.trans (next (depth := 255) (t := start) (by rfl)) ?_
  refine Eq.trans (next (depth := 255) (t := {start with
    locals := ns ++ start.locals,
    fuel := 1999998}) (by rfl)) ?_
  refine Eq.trans (next (depth := 255) (t := {start with locals := args, fuel := 1999997}) (by rfl)) ?_
  refine Eq.trans (next (depth := 255) (t := {first with fuel := 1999996}) (by rfl)) ?_
  refine Eq.trans (call_count (depth := 255) (s := first) (caller := args)
    (arg := "v2") (dst := "v3") (by rfl)
    (count_missing {start with fuel := 1999992} 253)) ?_
  refine Eq.trans (next (depth := 255) (t := {start with
    locals := slot "v4" (.atom 0) ++ slot "v3" (.atom 0) ++ args, fuel := 1999991}) (by rfl)) ?_
  refine Eq.trans (next (depth := 255) (t := {second with fuel := 1999990}) (by rfl)) ?_
  have mapped : (#[42] : Array Nat).map Value.atom = #[Value.atom 42] := by
    apply Array.toList_inj.mp
    simp
  have counted := count_data {start with fuel := 1999985} 0 253 #[42] (by rfl)
  simp only [mapped] at counted
  refine Eq.trans (call_count (depth := 255) (s := second) (caller := caller)
    (arg := "v5") (dst := "v6") (by rfl) counted) ?_
  rw [eval]
  rfl

/-- Both calls execute. The Missing path frees nothing. The Data path
frees exactly allocation zero. Both preserve the caller's other values. -/
theorem entrypoint : run program "main" #[] {} =
    .ok 1 {heap := #[false], drops := #[0], fuel := 1999983} := by
  have found : program.lookup "main" = some entry := rfl
  have entered : enter entry [] {} = .ok [] {} := rfl
  simp only [run, found, Bind.bind, EStateM.bind, show entry.params = [] from rfl,
    Pure.pure, EStateM.pure, invoke, entered, main_body]
  rfl

end RuePayload
