import Derive
import Authority
import IndexSafety

/-! A single plan is the entire input. An exported policy can be useful
for comparison but is not evidence for this judgment. -/
namespace RueDerive

open Lean (Json toJson)
open RuePolicy
open OwnershipCheck (Check)

structure Report where
  sites : List Site
  graph : Graph
  safe : List String

def Report.obligations (r : Report) := r.sites.map Site.obligation

def Report.json (r : Report) : Json :=
  let fs := r.graph.map fun f =>
    Json.mkObj [("name", .str f.name), ("module", .str f.modName), ("public", toJson f.exported),
      ("using", toJson f.grants), ("no_panic", toJson (r.safe.contains f.name)),
      ("calls", toJson (f.calls.map fun c => Json.arr #[.str c.name, toJson c.forwarded])),
      ("outputs", toJson f.outputs)]
  Json.mkObj [("ok", toJson true), ("functions", toJson fs),
              ("obligations", toJson (r.sites.map Site.json))]

/-- The executable decoder bounds nesting at 256. Scope and type checking
also rule out forward calls and recursion. A callee contributes a no_panic
summary only after its body has contributed all of its own obligations. -/
def numericSummary (plan : Json) : Check (List Site × List String) := do
  OwnershipCheck.request plan
  let schema ← RueWire.declarations plan
  let constraints ← contracts schema plan
  let mut g : OwnershipCheck.Types := {toSchema := schema}
  let mut safe := []
  let mut sites : Goals := #[]
  for fn in ← (← plan.getObjVal? "functions").getArr? do
    let name ← (← fn.getObjVal? "name").getStr?
    let noPanic ← (← fn.getObjVal? "no_panic").getBool?
    let sig ← OwnershipCheck.signature g fn
    let locals ← fn.getObjVal? "locals"
    let body ← RueWire.block schema locals 256 (← fn.getObjVal? "body")
    let instructions := Authority.flatten body
    let names := sig.params.map OwnershipCheck.Param.name ++ instructions.flatMap binders
    if !(decide names.Nodup) then throw s!"{name}: duplicate local definition"
    let context : Context := {
      toContext := ⟨g, locals, sig.result⟩
      toContracts := constraints
      writes := instructions.filterMap written
      noPanic, safeCallees := safe }
    if noPanic then checkIndices body
    let (_, next) ← (block context 256 {} (name ++ ".body") body).run sites
    sites := next
    if noPanic then safe := name :: safe
    g := {g with functions := (name, sig) :: g.functions}
  return (sites.toList, safe)

def derive (plan : Json) : Check Report := do
  let (sites, safe) ← numericSummary plan
  let graph ← effectGraph plan
  return ⟨sites, graph, safe⟩

def failure (r : Report) : String := Id.run do
  for site in r.sites do
    if !site.obligation.check then return s!"unproved {site.json.compress}"
  for f in r.graph do
    if !acceptsDecl r.graph f then return s!"unauthorized call or effect in {f.name}"
  return "invalid graph"

def certify (plan : Json) : Check Report := do
  let r ← derive plan
  if accepts r.obligations r.graph then return r
  throw (failure r)

theorem certified {j : Json} {r : Report} (ok : certify j = .ok r) :
    derive j = .ok r ∧ accepts r.obligations r.graph = true := by
  cases h : derive j with
  | error => simp [certify, h, Bind.bind, Except.bind] at ok
  | ok report =>
    cases a : accepts report.obligations report.graph <;>
      simp [certify, h, a, Bind.bind, Except.bind, Pure.pure, Except.pure, throw,
        throwThe, MonadExceptOf.throw] at ok
    subst report
    exact ⟨rfl, a⟩

/-- Every emitted obligation passes the numeric judgment, including ones
from arms that no test executes. Like the underlying interval lemmas, this
does not assert that abstract execution models every concrete store. -/
theorem site_sound {j : Json} {r : Report} (ok : certify j = .ok r)
    {s : Site} (mem : s ∈ r.sites) : s.obligation.sound :=
  obligations_sound (certified ok).2 (List.mem_map_of_mem mem)

theorem certified_graph {j : Json} {r : Report} (ok : certify j = .ok r) :
    effectGraph j = .ok r.graph ∧ acceptsGraph r.graph = true := by
  refine ⟨?_, (Bool.and_eq_true_iff.mp (certified ok).2).2⟩
  have h := (certified ok).1
  cases a : numericSummary j <;> cases b : effectGraph j <;>
    simp [derive, a, b, Bind.bind, Except.bind, Pure.pure, Except.pure] at h
  subst r
  rfl

theorem certified_authority {j : Json} {r : Report} {p : RueMachine.Program}
    {entry name cap : String} {body : RueMachine.Fn} {i : RueMachine.Instr}
    (ok : certify j = .ok r) (decoded : RueWire.program j = .ok (p, entry))
    (path : Called p entry name) (mem : (name, body) ∈ p)
    (site : Authority.Occurs i body.body) (used : Authority.useOf i = some cap) :
    ∃ root ∈ r.graph, root.name = entry ∧ cap ∈ root.grants :=
  effect_from_entry decoded (certified_graph ok).1 (certified_graph ok).2 path mem site used

theorem assigned_unstable {x y : String} {code : List RueMachine.Instr}
    (site : Authority.Occurs (.assign x y) code) :
    x ∈ (Authority.flatten code).filterMap written :=
  List.mem_filterMap.mpr ⟨_, site.collected, rfl⟩

def reply (line : String) : Bool × Json :=
  match Json.parse line >>= certify with
  | .ok r => (true, r.json)
  | .error e => (false, Json.mkObj [("ok", toJson false), ("error", .str e)])

end RueDerive
