import OwnershipCheck
import Rules

/-!
Recover effects from the same instruction tree as RueMachine. A query
is both a call of the linked provider and a use of the capability. An
ordinary call forwards the capabilities in its callee's signature.
-/
namespace RueDerive
open Lean (Json)
open RueMachine (Instr Fn Program)
open RuePolicy (Call Decl Graph)

namespace Authority

mutual
  /-- Structural recursion visits all instructions, including the arms of
  every match, in source order. There is no depth or fuel cutoff here. -/
  def flatten : List Instr → List Instr
    | [] => []
    | i :: rest => i :: children i ++ flatten rest

  def children : Instr → List Instr
    | .branch _ yes no => flatten yes ++ flatten no
    | .loop _ _ _ b | .scope b => flatten b
    | .dispatch _ arms => flattenArms arms
    | .lit .. | .new .. | .copy .. | .move .. | .pack .. | .variant ..
    | .project .. | .len .. | .read .. | .remove .. | .bin .. | .call ..
    | .assign .. | .push .. | .put .. | .out .. | .drop .. | .ret .. => []

  def flattenArms : List (Nat × Option String × List Instr) → List Instr
    | [] => []
    | (_, _, body) :: rest => flatten body ++ flattenArms rest
end

/-- The instruction is present in a block, whether or not execution
takes that path. In particular an empty loop still has a checked body. -/
inductive Occurs (i : Instr) : List Instr → Prop
  | here {code} (mem : i ∈ code) : Occurs i code
  | scope {code body} (mem : Instr.scope body ∈ code)
      (inside : Occurs i body) : Occurs i code
  | loop {code x lo hi body} (mem : Instr.loop x lo hi body ∈ code)
      (inside : Occurs i body) : Occurs i code
  | yes {code x yes no} (mem : Instr.branch x yes no ∈ code)
      (inside : Occurs i yes) : Occurs i code
  | no {code x yes no} (mem : Instr.branch x yes no ∈ code)
      (inside : Occurs i no) : Occurs i code
  | arm {code x arms tag binder body} (mem : Instr.dispatch x arms ∈ code)
      (arm : (tag, binder, body) ∈ arms) (inside : Occurs i body) : Occurs i code

private theorem included {i : Instr} {code} (mem : i ∈ code) :
    i :: children i ⊆ flatten code := by
  induction code with
  | nil => contradiction
  | cons j rest ih =>
    rw [flatten]
    rcases List.mem_cons.mp mem with rfl | h
    · exact List.subset_append_left _ _
    · exact List.Subset.trans (ih h) (List.subset_append_right _ _)

private theorem arm_included {tag binder body arms}
    (arm : (tag, binder, body) ∈ arms) : flatten body ⊆ flattenArms arms := by
  induction arms with
  | nil => contradiction
  | cons head tail ih =>
    rcases head with ⟨_, _, _⟩
    rw [flattenArms]
    rcases List.mem_cons.mp arm with h | h
    · cases h
      exact List.subset_append_left _ _
    · exact List.Subset.trans (ih h) (List.subset_append_right _ _)

theorem Occurs.collected {i : Instr} {code} (h : Occurs i code) :
    i ∈ flatten code := by
  induction h with
  | here mem => exact included mem (List.mem_cons_self ..)
  | scope mem _ ih | loop mem _ ih =>
    exact included mem (List.mem_cons_of_mem _ ih)
  | yes mem _ ih =>
    exact included mem (List.mem_cons_of_mem _ (List.mem_append.mpr (.inl ih)))
  | no mem _ ih =>
    exact included mem (List.mem_cons_of_mem _ (List.mem_append.mpr (.inr ih)))
  | arm mem arm _ ih =>
    exact included mem (List.mem_cons_of_mem _ (arm_included arm ih))

inductive Capability where
  | output
  | query (provider : Option String)
  deriving DecidableEq

abbrev Caps := List (String × Capability)

structure Header where
  modName : String
  exported : Bool
  grants : List String
  provider : Bool

abbrev Headers := List (String × Header)

private def capabilities (j : Json) : Except String Caps := do
  let mut caps : Caps := []
  for item in ← (← j.getObjVal? "capabilities").getArr? do
    let #[.str cap, .str kind, link] ← item.getArr? | throw "malformed capability"
    if !RueWire.typeName cap || (caps.lookup cap).isSome then
      throw s!"invalid or duplicate capability {cap}"
    let decl ← match kind, link with
      | "output", .null => pure Capability.output
      | "query", k => pure (Capability.query (← RueWire.optionalName k))
      | _, _ => throw s!"invalid capability or link {cap}"
    caps := (cap, decl) :: caps
  return caps

private def headers (j : Json) (caps : Caps) : Except String Headers := do
  let mut result : Headers := []
  for f in ← (← j.getObjVal? "functions").getArr? do
    let name ← (← f.getObjVal? "name").getStr?
    let modName ← (← f.getObjVal? "module").getStr?
    let exported ← (← f.getObjVal? "public").getBool?
    let grants ← (← (← f.getObjVal? "using").getArr?).toList.mapM Json.getStr?
    if name.isEmpty || modName.isEmpty || (result.lookup name).isSome ||
        (caps.lookup name).isSome then throw s!"invalid function declaration {name}"
    if !(decide grants.Nodup) || grants.any (fun c => (caps.lookup c).isNone) then
      throw s!"invalid grants in {name}"
    let params ← (← f.getObjVal? "params").getArr?
    let ty ← (← f.getObjVal? "result").getStr?
    let provider := match params with
      | #[.arr #[.str "value", .str _, .str "u64"]] => exported && grants.isEmpty && ty == "u64"
      | _ => false
    result := (name, ⟨modName, exported, grants, provider⟩) :: result
  return result

/-- Check even unused links. An unlinked query is allowed as a declaration,
but no instruction may send it to an arbitrary provider. -/
private def validate (j : Json) (p : Program) (entry : String) : Except String Headers := do
  let caps ← capabilities j
  let hs ← headers j caps
  if entry != "main" || !(hs.lookup entry).any Header.exported then
    throw "expected public main as entry"
  for (cap, kind) in caps do
    if let .query (some target) := kind then
      if !(hs.lookup target).any Header.provider then
        throw s!"invalid provider {target} for {cap}"
  for (name, f) in p do
    if (hs.lookup name).isNone then throw s!"missing declaration of {name}"
    for i in flatten f.body do
      match i with
      | .out _ cap =>
        if caps.lookup cap != some .output then throw s!"{name}: invalid output {cap}"
      | .call _ target _ (some cap) =>
        if caps.lookup cap != some (.query (some target)) then
          throw s!"{name}: invalid query {cap} to {target}"
      | .call _ target _ none =>
        if (hs.lookup target).isNone then throw s!"{name}: unknown callee {target}"
      | _ => pure ()
  return hs

def useOf : Instr → Option String
  | .out _ cap => some cap
  | .call _ _ _ cap => cap
  | _ => none

def callOf (hs : Headers) : Instr → Option Call
  | .call _ target _ _ =>
    some ⟨target, ((hs.lookup target).map Header.grants).getD []⟩
  | _ => none

/-- Lookup is total after validation, including for calls with no grants. -/
def project (hs : Headers) (pair : String × Fn) : Decl :=
  let h := (hs.lookup pair.1).getD ⟨"", false, [], false⟩
  let code := flatten pair.2.body
  ⟨pair.1, h.modName, h.exported, h.grants, code.filterMap (callOf hs), code.filterMap useOf⟩

end Authority

open Authority

/-- No policy or list of call sites is an input. The caller applies
`RuePolicy.accepts` to the returned graph and the numeric obligations. -/
def effectGraph (j : Json) : Except String Graph := do
  let (p, entry) ← RueWire.program j
  let hs ← validate j p entry
  return p.map (project hs)

private theorem reconstruction {j : Json} {p : Program} {entry : String}
    {g : Graph} (decoded : RueWire.program j = .ok (p, entry)) (derived : effectGraph j = .ok g) :
    ∃ hs, g = p.map (project hs) := by
  cases h : validate j p entry <;>
    simp only [effectGraph, decoded, h, Bind.bind, Except.bind, Pure.pure, Except.pure]
      at derived
  · contradiction
  · cases derived
    exact ⟨_, rfl⟩

private theorem projected {j : Json} {p : Program} {entry name : String}
    {body : Fn} {g : Graph} {d : Decl}
    (decoded : RueWire.program j = .ok (p, entry)) (derived : effectGraph j = .ok g)
    (accepted : RuePolicy.acceptsGraph g = true)
    (mem : (name, body) ∈ p) (caller : d ∈ g) (same : d.name = name) :
    ∃ hs, d = project hs (name, body) := by
  obtain ⟨hs, rfl⟩ := reconstruction decoded derived
  exact ⟨hs, RuePolicy.unique_name accepted caller (List.mem_map_of_mem mem) same⟩

/-- The concrete instruction in the decoded body uses a capability.
Any graph path to that function requires the capability at its root,
including queries and outputs in unexecuted branches. -/
theorem effect_use_authorized {j : Json} {p : Program} {entry name cap : String}
    {body : Fn} {g : Graph} {root d : Decl} {i : Instr}
    (decoded : RueWire.program j = .ok (p, entry)) (derived : effectGraph j = .ok g)
    (accepted : RuePolicy.acceptsGraph g = true) (mem : (name, body) ∈ p)
    (path : RuePolicy.Reach g root d) (same : d.name = name)
    (site : Occurs i body.body) (used : useOf i = some cap) : cap ∈ root.grants := by
  obtain ⟨member, subset⟩ := RuePolicy.transitive accepted path
  apply subset
  apply (RuePolicy.declared accepted member).1
  obtain ⟨hs, eq⟩ := projected decoded derived accepted mem member same
  rw [eq]
  exact List.mem_filterMap.mpr ⟨i, site.collected, used⟩

/-- A concrete call anywhere in the decoded body extends a path to
its caller to a path to its callee. No call-site hypothesis about the
graph is required. -/
theorem effect_call_reached {j : Json} {p : Program} {entry name target dst : String}
    {args : List String} {cap : Option String} {body : Fn} {g : Graph} {root d : Decl}
    (decoded : RueWire.program j = .ok (p, entry)) (derived : effectGraph j = .ok g)
    (accepted : RuePolicy.acceptsGraph g = true) (mem : (name, body) ∈ p)
    (path : RuePolicy.Reach g root d) (same : d.name = name)
    (site : Occurs (.call dst target args cap) body.body) :
    ∃ h ∈ g, h.name = target ∧ RuePolicy.Reach g root h ∧
      (h.modName = d.modName ∨ h.exported = true) ∧ h.grants ⊆ root.grants := by
  obtain ⟨member, subset⟩ := RuePolicy.transitive accepted path
  obtain ⟨hs, eq⟩ := projected decoded derived accepted mem member same
  let call : Call := ⟨target, ((hs.lookup target).map Header.grants).getD []⟩
  have emitted : call ∈ d.calls := by
    rw [eq]
    exact List.mem_filterMap.mpr ⟨_, site.collected, rfl⟩
  obtain ⟨h, hmem, label, visible, _, granted⟩ := (RuePolicy.declared accepted member).2 call emitted
  exact ⟨h, hmem, label, .step path hmem emitted label, visible, List.Subset.trans granted subset⟩

/-- Syntactic reachability is defined entirely on the decoded program. -/
inductive Called (p : Program) (entry : String) : String → Prop
  | start : Called p entry entry
  | step {name body dst target args cap} (path : Called p entry name)
      (mem : (name, body) ∈ p) (site : Occurs (.call dst target args cap) body.body) :
      Called p entry target

private theorem called_reachable {j : Json} {p : Program} {entry name : String}
    {body : Fn} {g : Graph}
    (decoded : RueWire.program j = .ok (p, entry)) (derived : effectGraph j = .ok g)
    (accepted : RuePolicy.acceptsGraph g = true)
    (path : Called p entry name) (mem : (name, body) ∈ p) :
    ∃ root ∈ g, root.name = entry ∧ ∃ d, d.name = name ∧ RuePolicy.Reach g root d := by
  induction path generalizing body with
  | start =>
    obtain ⟨hs, rfl⟩ := reconstruction decoded derived
    have member := List.mem_map_of_mem (f := project hs) mem
    exact ⟨_, member, rfl, _, rfl, .start member⟩
  | step _ caller site ih =>
    obtain ⟨root, member, label, _, same, reach⟩ := ih caller
    obtain ⟨_, _, target, extended, _⟩ :=
      effect_call_reached decoded derived accepted caller reach same site
    exact ⟨root, member, label, _, target, extended⟩

/-- Start at the actual program entry and follow any sequence of syntactic
calls. Every query and every output in the final body requires a grant at
the entry. Neither the call path nor the effect is assumed to occur in
the authorization graph. -/
theorem effect_from_entry {j : Json} {p : Program} {entry name cap : String}
    {body : Fn} {g : Graph} {i : Instr}
    (decoded : RueWire.program j = .ok (p, entry)) (derived : effectGraph j = .ok g)
    (accepted : RuePolicy.acceptsGraph g = true)
    (path : Called p entry name) (mem : (name, body) ∈ p)
    (site : Occurs i body.body) (used : useOf i = some cap) :
    ∃ root ∈ g, root.name = entry ∧ cap ∈ root.grants := by
  obtain ⟨root, member, label, _, same, reach⟩ := called_reachable decoded derived accepted path mem
  exact ⟨root, member, label, effect_use_authorized decoded derived accepted mem reach same site used⟩

end RueDerive
