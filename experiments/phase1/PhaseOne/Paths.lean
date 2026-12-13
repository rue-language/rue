import PhaseOne.Tree

/-! Repair for the builder. Annotate a block with a local rule whose
outgoing *edges* can establish different facts. This restricted checker
looks at a few instruction and terminator patterns. It admits either
budget priority. It has no reference graph, tree or execution bound. -/
namespace PhaseOne.Tree.Paths

inductive Tag where
  | work | head | tip | empty
  | node (frame slot : Bool)
  | noFrame | noSlot | initialized | failed | draining | full | drained
  deriving DecidableEq, Repr

inductive Rule where
  | more | isNode | skip
  | stack (hasSlot : Bool)
  | slots (hasFrame : Bool)
  | allocate | commit | stackFail | slotFail | initFail
  | live | release | discard | publish
  deriving DecidableEq, Repr

inductive Out where
  | fork (yes no : Tag)
  | one (target : Tag)
  | exit (k : Outcome)

def Rule.spec : Rule → Tag × List Op × Out
  | .more => (.work,[.more],.fork .head .empty)
  | .isNode => (.head,[.isNode],.fork (.node false false) .tip)
  | .skip => (.tip,[.skip],.one .work)
  | .stack s => (.node false s,[.stackOK],.fork (.node true s) .noFrame)
  | .slots f => (.node f false,[.slotOK],.fork (.node f true) .noSlot)
  | .allocate => (.node true true,[.reserve,.initialize],.fork .initialized .failed)
  | .commit => (.initialized,[.commit,.expand],.one .work)
  | .stackFail => (.noFrame,[.stackFail],.one .draining)
  | .slotFail => (.noSlot,[.slotFail],.one .draining)
  | .initFail => (.failed,[.initFail],.one .draining)
  | .live => (.draining,[.live],.fork .full .drained)
  | .release => (.full,[.release],.one .draining)
  | .discard => (.drained,[.discard],.exit .failure)
  | .publish => (.empty,[.publish],.exit .success)

structure Row where
  rule : Rule
  yes : Nat := 0
  no : Nat := 0
  deriving DecidableEq, Repr

def Row.block (r : Row) : List Op × Term :=
  (r.rule.spec.2.1, match r.rule.spec.2.2 with
    | .fork .. => branchTo r.yes r.no
    | .one _ => jump r.yes
    | .exit k => .leave k (if k = .failure then ⟨[0],[]⟩ else ⟨[],[0]⟩))

def expects (rows : List Row) (i : Nat) (t : Tag) :=
  rows[i]?.any fun r => decide (r.rule.spec.1 = t)

def links (rows : List Row) (r : Row) :=
  match r.rule.spec.2.2 with
  | .fork y n => expects rows r.yes y && expects rows r.no n
  | .one t => expects rows r.yes t
  | .exit _ => true

/-- Require the supplied proof hints to describe the actual instructions
and edge arguments. Any number of blocks can use the same rule. -/
def check (p : Region Ty Stage Op) (rows : List Row) :=
  checker.check p && decide (erase p = rows.map Row.block) &&
  expects rows 0 .work && rows.all (links rows)

/-- A false bit on a node means 'unknown'. A true bit is a justification
for this exact depth or stock. Every owned cell can still be released. -/
inductive Pre (b : Budget) : Tag → Values → Prop where
  | work {ws cs} : Fits b cs → Pre b .work (cursor ws cs)
  | head {t d ws cs} : Fits b cs → Pre b .head (cursor ((t,d)::ws) cs)
  | tip {d ws cs} : Fits b cs → Pre b .tip (cursor ((.empty,d)::ws) cs)
  | empty {cs} : Fits b cs → Pre b .empty (cursor [] cs)
  | node {i l r d ws cs} {f s : Bool} : Fits b cs → (f → d < b.frames) → (s → cs.length < b.slots) →
      Pre b (.node f s) (cursor ((.node i l r,d)::ws) cs)
  | noFrame {i l r d ws cs} : Fits b cs → ¬ d < b.frames →
      Pre b .noFrame (cursor ((.node i l r,d)::ws) cs)
  | noSlot {i l r d ws cs} : Fits b cs → ¬ cs.length < b.slots →
      Pre b .noSlot (cursor ((.node i l r,d)::ws) cs)
  | initialized {fx x l r d ws cs} : Fits b cs → d < b.frames →
      Pre b .initialized (cursor ((.node ⟨fx,.ok x⟩ l r,d)::ws) cs .called)
  | failed {fx reason l r d ws cs} : Fits b cs →
      Pre b .failed (cursor ((.node ⟨fx,.error reason⟩ l r,d)::ws) cs .called)
  | draining {f cs} : Fits b cs → Pre b .draining (unwinding f cs)
  | full {f c cs} : Fits b (c::cs) → Pre b .full (unwinding f (c::cs))
  | drained {f} : Pre b .drained (unwinding f [])

inductive Landing (b : Budget) (rows : List Row) : Config → Prop where
  | next {i tag e log} : expects rows i tag → Pre b tag e →
      Landing b rows ⟨.atDest (.label i),e,log⟩
  | done {cells log} : Fits b cells → Landing b rows (success cells log)
  | stopped {f log} : Landing b rows (failure f log)

variable {b : Budget} {rows : List Row} {e : Values}

private theorem branch {y n ty tn} {l : List Event}
    (h : (expects rows y ty && expects rows n tn) = true)
    (flag : Bool) (good : Pre b (if flag then ty else tn) e)
    (shape : e.values.length = 1 ∧ e.rights.length = 1) :
    ∃ u, (machine b).run (rows.map Row.block) 1
      ⟨.inside [] (branchTo y n),bit e flag,l⟩ = some u ∧ Landing b rows u := by
  obtain ⟨vs,rs⟩ := e
  obtain ⟨v,hv⟩ := List.length_eq_one_iff.mp shape.1
  obtain ⟨r,hr⟩ := List.length_eq_one_iff.mp shape.2
  change vs = [v] at hv
  change rs = [r] at hr
  subst vs rs
  cases flag
  · exact ⟨_,rfl,.next (Bool.and_eq_true_iff.mp h).2 good⟩
  · exact ⟨_,rfl,.next (Bool.and_eq_true_iff.mp h).1 good⟩

private theorem freshFits {c : Cell} {cs} (h : Fits b cs) (ok : c.depth < b.frames) :
    Fits b (c::cs) := by
  intro x mem
  rcases List.mem_cons.mp mem with rfl | rest
  · exact ok
  · exact h x rest

private theorem localStep (r : Row) (ok : links rows r) (h : Pre b r.rule.spec.1 e)
    (l : List Event) :
    ∃ u, (machine b).run (rows.map Row.block) (r.block.1.length + 1)
      ⟨.inside r.block.1 r.block.2,e,l⟩ = some u ∧ Landing b rows u := by
  obtain ⟨a,y,n⟩ := r
  cases a <;> simp only [links,Rule.spec,Bool.and_eq_true] at ok <;> simp only [Rule.spec] at h
  case more =>
    cases h with
    | @work ws cs fit =>
      cases ws with
      | nil => exact ⟨_,rfl,.next ok.2 (.empty fit)⟩
      | cons p ws => exact ⟨_,rfl,.next ok.1 (.head fit)⟩
  case isNode =>
    cases h with
    | @head t d ws cs fit =>
      cases t
      · exact ⟨_,rfl,.next ok.2 (.tip fit)⟩
      · exact ⟨_,rfl,.next ok.1 (.node fit (by simp) (by simp))⟩
  case skip =>
    cases h with
    | tip fit => exact ⟨_,rfl,.next ok (.work fit)⟩
  case stack s =>
    cases h with
    | @node i left right d ws cs _ _ fit _ slot =>
      exact branch (e := cursor ((.node i left right,d)::ws) cs) (l := l)
        (Bool.and_eq_true_iff.mpr ok) (decide (d < b.frames))
        (by by_cases hd : d < b.frames
            · rw [if_pos (by simp [hd])]; exact .node fit (fun _ => hd) slot
            · rw [if_neg (by simp [hd])]; exact .noFrame fit hd) ⟨rfl,rfl⟩
  case slots f =>
    cases h with
    | @node i left right d ws cs _ _ fit depth _ =>
      exact branch (e := cursor ((.node i left right,d)::ws) cs) (l := l)
        (Bool.and_eq_true_iff.mpr ok) (decide (cs.length < b.slots))
        (by by_cases hs : cs.length < b.slots
            · rw [if_pos (by simp [hs])]; exact .node fit depth (fun _ => hs)
            · rw [if_neg (by simp [hs])]; exact .noSlot fit hs) ⟨rfl,rfl⟩
  case allocate =>
    cases h with
    | @node i left right d ws cs _ _ fit depth slot =>
      have enter : perform b .reserve (cursor ((.node i left right,d)::ws) cs) l =
          some (cursor ((.node i left right,d)::ws) cs .raw, l ++ [.reserve cs.length]) := by
        simp [cursor,perform,depth rfl,slot rfl]
      change ∃ u, ((perform b .reserve (cursor ((.node i left right,d)::ws) cs) l).map (fun p =>
        (⟨.inside [.initialize] (branchTo y n),p.1,p.2⟩ : Config))).bind
        ((machine b).run (rows.map Row.block) 2) = some u ∧ Landing b rows u
      rw [enter]
      obtain ⟨fx,res⟩ := i
      cases res with
      | ok x => exact ⟨_,rfl,.next ok.1 (.initialized fit (depth rfl))⟩
      | error reason => exact ⟨_,rfl,.next ok.2 (.failed fit)⟩
  case commit =>
    cases h with
    | initialized fit hd => exact ⟨_,rfl,.next ok (.work (freshFits fit hd))⟩
  case stackFail =>
    cases h with
    | noFrame fit _ => exact ⟨_,rfl,.next ok (.draining fit)⟩
  case slotFail =>
    cases h with
    | noSlot fit _ => exact ⟨_,rfl,.next ok (.draining fit)⟩
  case initFail =>
    cases h with
    | failed fit => exact ⟨_,rfl,.next ok (.draining fit)⟩
  case live =>
    cases h with
    | @draining f cs fit =>
      cases cs with
      | nil => exact ⟨_,rfl,.next ok.2 .drained⟩
      | cons c cs => exact ⟨_,rfl,.next ok.1 (.full fit)⟩
  case release =>
    cases h with
    | @full f c cs fit =>
      have release : perform b .release (unwinding f (c::cs)) l =
          some (unwinding f cs, l ++ [.release c.slot]) := by
        simp [perform,unwinding,fit c (by simp)]
      change ∃ u, ((perform b .release (unwinding f (c::cs)) l).map (fun p =>
        (⟨.inside [] (jump y),p.1,p.2⟩ : Config))).bind
        ((machine b).run (rows.map Row.block) 1) = some u ∧ Landing b rows u
      rw [release]
      exact ⟨_,rfl,.next ok (.draining (fun x hx => fit x (by simp [hx])))⟩
  case discard =>
    cases h
    exact ⟨_,rfl,.stopped⟩
  case publish =>
    cases h with
    | empty fit => exact ⟨_,rfl,.done (fun x hx => fit x (by simpa using hx))⟩


/-- Between labels, the invariant is reachability of a justified
landing after a finite number of remaining steps. -/
def ValidPath (b : Budget) (rows : List Row) (s : Config) : Prop :=
  ∃ n u, (machine b).run (rows.map Row.block) n s = some u ∧ Landing b rows u

theorem advance (ok : rows.all (links rows)) {s} (h : ValidPath b rows s) :
    ∃ t, (machine b).step (rows.map Row.block) s = some t ∧ ValidPath b rows t := by
  obtain ⟨n,u,ran,post⟩ := h
  cases n with
  | succ n =>
    obtain ⟨_,one,rest⟩ := Option.bind_eq_some_iff.mp ran
    exact ⟨_,one,n,u,rest,post⟩
  | zero =>
    cases ran
    cases post with
    | done fit => exact ⟨_,rfl,0,_,rfl,.done fit⟩
    | stopped => exact ⟨_,rfl,0,_,rfl,.stopped⟩
    | @next i tag e l has pre =>
      cases eq : rows[i]? with
      | none => simp [expects,eq] at has
      | some r =>
        have ht : r.rule.spec.1 = tag := by simpa [expects,eq] using has
        subst tag
        obtain ⟨t,hRun,hPost⟩ := localStep r
          (List.all_eq_true.mp ok r (List.mem_of_getElem? eq)) pre l
        exact ⟨⟨.inside r.block.1 r.block.2,e,l⟩,
          by simp [Sem.step,eq],_,t,hRun,hPost⟩

theorem safe {p : Region Ty Stage Op} (ok : check p rows)
    (b : Budget) (t : Input) (fuel : Nat) :
    ∃ u, (machine b).run (erase p) fuel (initial t) = some u ∧ ValidPath b rows u := by
  simp only [check,Bool.and_eq_true,decide_eq_true_eq] at ok
  rw [ok.1.1.2]
  have inv : ValidPath b rows (initial t) :=
    ⟨0,_,rfl,.next ok.1.2 (.work (by simp [Fits]))⟩
  generalize initial t = startState at *
  induction fuel generalizing startState with
  | zero => exact ⟨_,rfl,inv⟩
  | succ n ih =>
    obtain ⟨_,one,h⟩ := advance ok.2 inv
    obtain ⟨_,rest,endInv⟩ := ih _ h
    exact ⟨_,by rw [Sem.run,one]; exact rest,endInv⟩

def stackFirst : List Row :=
  [⟨.more,1,8⟩, ⟨.isNode,2,3⟩, ⟨.stack false,4,9⟩, ⟨.skip,0,0⟩,
   ⟨.slots true,5,10⟩, ⟨.allocate,6,11⟩, ⟨.commit,0,0⟩, ⟨.live,12,13⟩,
   ⟨.publish,0,0⟩, ⟨.stackFail,7,0⟩, ⟨.slotFail,7,0⟩, ⟨.initFail,7,0⟩,
   ⟨.release,7,0⟩, ⟨.discard,0,0⟩]

def slotFirst : List Row :=
  (stackFirst.set 2 ⟨.slots false,4,10⟩).set 4 ⟨.stack true,5,9⟩

/-- This deliberately accepts a different policy from the safety
oracle. It is legal to choose a different *real* failure first. -/
theorem priorities :
    check program stackFirst = true ∧ check Challenges.slotFirst slotFirst = true := by decide

/-- No alternative hints can recover a graph with a refusal. -/
theorem rejects (hints : List Row) : check Challenges.exchanged hints = false := by
  cases h : check Challenges.exchanged hints with
  | false => rfl
  | true =>
    obtain ⟨_,ok,_⟩ := safe h ⟨0,0⟩ Challenges.leaf 17
    have bad := Challenges.bad_guard.2.2.1
    rw [ok] at bad
    contradiction

end PhaseOne.Tree.Paths
