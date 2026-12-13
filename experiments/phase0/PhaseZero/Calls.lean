import PhaseZero.Device

/-!
A finite call tree with one effect, "should I stop?". A call site sees
only the incoming and outgoing rights and whether the caller must supply
an answer. Linking checks the definition separately. The body is attached
for interpretation, so there is no recursion or dynamic symbol resolution.

The direct interpreter passes the current handler and captures the rest
of the computation in a continuation. An answer resumes once under the
same handler, even across intervening calls. Handlers can mask a request
but still need permission to poll. They cannot store, abandon or replay
the continuation. That restriction is in the interpreter, not a linearity
claim about Lean functions or arbitrary user handlers.

Both monitored and erased runs agree with expanding calls and specializing
handlers to ordinary blocks. For this effect, passing an answer policy
suffices. A caller can check against a contract, at the cost of rejecting
some code accepted after specialization. Forged summaries and handlers
that resume twice both break safety. We do not model a first-class stack,
handlers running user code, or suspension between query and answer.
-/
namespace PhaseZero.Calls
open Storage

structure Contract where
  input : Rights
  output : Rights
  asks : Bool
  deriving Repr

inductive Policy where
  | listen
  | mask
  deriving Repr

def Policy.answer : Policy → Bool → Bool
  | .listen, b => b
  | .mask, _ => false

inductive Cmd where
  | skip
  | op (a : Op)
  | seq (l r : Cmd)
  | repeat (n : Nat) (body : Cmd)
  | ask (yes no : Cmd)
  | call (spec : Contract) (body : Cmd)
  | handle (policy : Policy) (body : Cmd)
  deriving Repr

/-- The summary of a caller does not inspect any callee implementation.
    Answering a query grants no additional rights to either continuation. -/
def check : Cmd → Bool → Rights → Option Rights
  | .skip, _, s => some s
  | .op a, _, s => rule a s
  | .seq l r, h, s => (check l h s).bind (check r h)
  | .repeat _ b, h, s => if check b h s = some s then some s else none
  | .ask y n, h, s =>
    if h && awake s then
      (check y h s).bind fun t => (check n h s).bind (Block.exactJoin t)
    else none
  | .call spec _, h, s =>
    if s = spec.input ∧ (spec.asks = true → h = true) then some spec.output else none
  | .handle _ b, _, s => check b true s

def linked : Cmd → Bool
  | .skip | .op _ => true
  | .seq l r | .ask l r => linked l && linked r
  | .repeat _ b | .handle _ b => linked b
  | .call spec b =>
    linked b && decide (check b spec.asks spec.input = some spec.output)

def acceptsClosed (c : Cmd) : Bool :=
  linked c && decide (check c false entry = some entry)

/-! Direct execution. The continuation passed to a handler includes any
    outstanding caller work. The handler's scope ends in the continuation
    supplied by the enclosing computation. -/

abbrev Cont := Machine → Option Machine
abbrev Resume := Bool → Cont

def dispatch (e : Env) (h : Option Policy) (resume : Resume) (m : Machine) : Option Machine :=
  h.bind fun policy => (poll e m).bind fun b => resume (policy.answer b) m

def many (body : Cont → Cont) : Nat → Cont → Cont
  | 0, k => k
  | n+1, k => fun m => body (fun w => many body n k w) m

def direct (p : Ptr) (e : Env) : Cmd → Option Policy → Cont → Cont
  | .skip, _, k => k
  | .op a, _, k => fun m => (step p e a m).bind k
  | .seq l r, h, k => direct p e l h (direct p e r h k)
  | .repeat n b, h, k => many (direct p e b h) n k
  | .ask y n, h, k =>
    dispatch e h (fun b => if b then direct p e y h k else direct p e n h k)
  | .call _ b, h, k => direct p e b h k
  | .handle policy b, _, k => direct p e b (some policy) k

/-- Separate direct implementation. No heap, summary, permission checks,
    refusal path or captured continuations. Closed code cannot reach the
    default outer policy. -/
def erased (e : Env) : Cmd → Policy → Result → Result
  | .skip, _, v => v
  | .op a, _, v => exec e a v
  | .seq l r, h, v => erased e r h (erased e l h v)
  | .repeat n b, h, v => Block.iterate (erased e b h) n v
  | .ask y n, h, v => if h.answer (e.stop v.round) then erased e y h v else erased e n h v
  | .call _ b, h, v => erased e b h v
  | .handle policy b, _, v => erased e b policy v

/-! Inlining is the reference for comparison. Masking leaves a silent
    poll. Dropping it would turn a forbidden parked query into success. -/

def Policy.select : Policy → Program → Program → Program
  | .listen, y, n => .branch y n
  | .mask, _, n => .seq (.branch .skip .skip) n

def expand : Cmd → Option Policy → Option Program
  | .skip, _ => some .skip
  | .op a, _ => some (.one a)
  | .seq l r, h => do return .seq (← expand l h) (← expand r h)
  | .repeat n b, h => do return .repeat n (← expand b h)
  | .ask y n, h => do return (← h).select (← expand y h) (← expand n h)
  | .call _ b, h => expand b h
  | .handle policy b, _ => expand b (some policy)

/-- If the caller's check succeeds and all the promised contracts hold,
    expanding calls gives a block with the same state transition. -/
theorem expands (c : Cmd) {allow : Bool} {h : Option Policy} {s t : Rights}
    (available : allow = true → h.isSome = true) (links : linked c = true)
    (ok : check c allow s = some t) :
    ∃ b, expand c h = some b ∧ b.check awake rule s = some t := by
  induction c generalizing allow h s t with
  | skip => exact ⟨.skip, rfl, ok⟩
  | op a => exact ⟨.one a, rfl, ok⟩
  | seq l r il ir =>
    simp only [linked, Bool.and_eq_true] at links
    simp only [check, Option.bind_eq_some_iff] at ok
    obtain ⟨u, hl, hr⟩ := ok
    obtain ⟨x, ex, cx⟩ := il available links.1 hl
    obtain ⟨y, ey, cy⟩ := ir available links.2 hr
    refine ⟨.seq x y, by simp [expand, ex, ey], ?_⟩
    unfold Block.check at cx cy ⊢
    simp [Block.analyze, cx, cy]
  | «repeat» n b ih =>
    simp only [check] at ok
    split at ok
    · rename_i inv
      cases ok
      obtain ⟨x, ex, cx⟩ := ih available links inv
      refine ⟨.repeat n x, by simp [expand, ex], ?_⟩
      unfold Block.check at cx ⊢
      simp [Block.analyze, cx]
    · contradiction
  | ask y n iy in' =>
    simp only [linked, Bool.and_eq_true] at links
    simp only [check, Bool.and_eq_true] at ok
    split at ok
    · rename_i ready
      simp only [Option.bind_eq_some_iff] at ok
      obtain ⟨u, hy, v, hn, join⟩ := ok
      simp [Block.exactJoin] at join
      obtain ⟨rfl, rfl⟩ := join
      obtain ⟨x, ex, cx⟩ := iy available links.1 hy
      obtain ⟨z, ez, cz⟩ := in' available links.2 hn
      have present := available ready.1
      cases h with
      | none => contradiction
      | some policy =>
        refine ⟨policy.select x z, by simp [expand, ex, ez], ?_⟩
        unfold Block.check at cx cz ⊢
        cases policy <;> simp [Policy.select, Block.analyze, ready.2, cx, cz, Block.exactJoin]
    · contradiction
  | call spec b ih =>
    simp [linked] at links
    simp only [check] at ok
    split at ok
    · rename_i pre
      cases ok
      rw [pre.1]
      exact ih (fun asked => available (pre.2 asked)) links.1 links.2
    · contradiction
  | handle policy b ih =>
    exact ih (allow := true) (h := some policy) (fun _ => rfl) links ok

/-- Inlining preserves even refusal, for any initial machine and return
    continuation. There is no typing or contract hypothesis. -/
theorem direct_expand (p : Ptr) (e : Env) (c : Cmd) {h : Option Policy} {b : Program}
    (eq : expand c h = some b) (k : Cont) (m : Machine) :
    direct p e c h k m = (monitor p e b m).bind k := by
  induction c generalizing h b k m with
  | skip | op => simp [expand] at eq; subst b; rfl
  | seq l r il ir =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at eq
    obtain ⟨x, ex, y, ey, rfl⟩ := eq
    simp only [direct, il ex, monitor, Block.eval, Option.bind_assoc]
    cases x.eval (step p e) (poll e) m with
    | none => rfl
    | some w => exact ir ey k w
  | «repeat» n body ih =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at eq
    obtain ⟨x, ex, rfl⟩ := eq
    simp only [direct, monitor, Block.eval]
    induction n generalizing m with
    | zero => rfl
    | succ n inner =>
      simp only [many, ih ex, Block.times, Option.bind_assoc]
      unfold monitor
      cases x.eval (step p e) (poll e) m with
      | none => rfl
      | some w => exact inner w
  | ask y n iy in' =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at eq
    obtain ⟨policy, rfl, x, ex, z, ez, rfl⟩ := eq
    specialize iy ex k m
    specialize in' ez k m
    unfold monitor at iy in'
    cases policy <;> cases answered : poll e m with
    | none => simp [direct, dispatch, monitor, Policy.select, Block.eval, answered]
    | some flag =>
      cases flag <;>
        simp [direct, dispatch, monitor, Policy.select, Block.eval, Policy.answer, answered, iy, in']
  | call _ _ ih | handle _ _ ih => exact ih eq k m

/-- Correspondence of both erased executions, again without assuming the
    declared contracts or that the resulting code passes the checker. -/
theorem erased_expand (e : Env) (c : Cmd) {h : Option Policy} {b : Program}
    (eq : expand c h = some b) (v : Result) (fallback : Policy := .listen) :
    erased e c (h.getD fallback) v = execute e b v := by
  induction c generalizing h b v with
  | skip | op => simp [expand] at eq; subst b; rfl
  | seq l r il ir =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at eq
    obtain ⟨x, ex, y, ey, rfl⟩ := eq
    rw [erased, il ex, ir ey]
    rfl
  | «repeat» n body ih =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at eq
    obtain ⟨x, ex, rfl⟩ := eq
    rw [erased, funext (ih ex)]
    rfl
  | ask y n iy in' =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at eq
    obtain ⟨policy, rfl, x, ex, z, ez, rfl⟩ := eq
    rw [erased, iy ex, in' ez]
    cases policy <;> cases flag : e.stop v.round <;>
      simp [execute, Block.run, Policy.select, Policy.answer, flag]
  | call _ _ ih | handle _ _ ih => exact ih eq v

/-- Every checked, linked fragment, including an open callee, works in
    an arbitrary caller continuation. The observable result is the same as
    passing the final machine to k once, with the surrounding heap intact. -/
theorem safeCall (c : Cmd) {allow : Bool} {h : Option Policy} {s t : Rights}
    (available : allow = true → h.isSome = true) (links : linked c = true)
    (ok : check c allow s = some t)
    (p : Ptr) (f : Heap) (apart : f p.address = none)
    (e : Env) (v : Result) (k : Cont) :
    direct p e c h k (realize p f s v) =
      k (realize p f t (erased e c (h.getD .listen) v)) := by
  obtain ⟨b, ex, checked⟩ := expands c available links ok
  obtain ⟨_, ran, rfl⟩ :=
    Block.sound (primitive e p f apart) (Block.exactCovers _) b checked
      (show Matches p f s (realize p f s v) v from rfl)
  rw [direct_expand p e c ex, erased_expand e c ex v, monitor, ran]
  rfl

/-- A closed program's behavior is independent of the erased interpreter's
    arbitrary initial answer policy. -/
theorem closed (c : Cmd) (ok : acceptsClosed c = true) (e : Env) (v : Result)
    (h h' : Policy) : erased e c h v = erased e c h' v := by
  simp [acceptsClosed] at ok
  obtain ⟨_, ex, _⟩ := expands c (allow := false) (h := none) (by simp) ok.1 ok.2
  exact (erased_expand e c ex v h).trans (erased_expand e c ex v h').symm

theorem safeClosed (c : Cmd) (ok : acceptsClosed c = true)
    (p : Ptr) (f : Heap) (apart : f p.address = none) (e : Env) (v : Result) :
    direct p e c none some (realize p f entry v) =
      some (realize p f entry (erased e c .listen v)) := by
  simp [acceptsClosed] at ok
  exact safeCall c (allow := false) (h := none) (by simp) ok.1 ok.2 p f apart e v some

/-! Example. Collect pairs of samples. The first transfer in each pair must
    finish. The second can be cancelled, in which case clear even a late
    reply. In either case return half the current byte. The caller parks
    with a pending request, delegates wake and completion through two calls,
    and uses the returned CPU authority to divide. -/

def pending : Rights := ⟨.device, false⟩
def sleeping : Rights := ⟨.device, true⟩

def complete : Bool → Cmd
  | true => .seq (.op .stop) (.seq (.op .wait) (.op (.put 0)))
  | false => .op .wait

def finish : Cmd := .call ⟨pending, entry, true⟩ (.ask (complete true) (complete false))

def collect : Cmd :=
  .call ⟨sleeping, entry, true⟩ (.seq (.op .wake) finish)

def sample : Cmd :=
  .seq (.op .start) (.seq (.op .park) (.seq collect (.op (.div 2))))

def pairs (n : Nat) : Cmd :=
  .handle .listen (.repeat n (.seq (.handle .mask sample) sample))

theorem accepted (n : Nat) : acceptsClosed (pairs n) = true := by rfl

/-- Specification on external inputs with events written in forward order.
    Missing replies leave the previous value in the device buffer. -/
def expectedSample (e : Env) (v : Result) (stop : Bool) : Result :=
  let x := if stop then 0 else (e.reply v.round).getD v.byte / 2
  let endOps : List Op := if stop then [.stop, .wait, .put 0] else [.wait]
  let events := [.start, .park, .wake] ++ endOps ++ [.div 2]
  ⟨x, v.round + 1, events.reverse ++ v.past⟩

def expected (e : Env) : Nat → Result → Result
  | 0, v => v
  | n+1, v =>
    let first := expectedSample e v false
    expected e n (expectedSample e first (e.stop (v.round + 1)))

theorem sample_result (h : Policy) (e : Env) (v : Result) :
    erased e sample h v = expectedSample e v (h.answer (e.stop v.round)) := by
  cases h <;> cases flag : e.stop v.round <;>
    simp [sample, collect, finish, complete, erased, exec, Policy.answer, flag, expectedSample]

theorem pairs_result (e : Env) (n : Nat) (v : Result) :
    erased e (pairs n) .listen v = expected e n v := by
  induction n generalizing v with
  | zero => rfl
  | succ n ih =>
    change erased e (pairs n) .listen
      (erased e sample .listen (erased e sample .mask v)) = _
    rw [ih, sample_result, sample_result, expected]
    rfl

theorem endToEnd (n : Nat) (p : Ptr) (f : Heap) (apart : f p.address = none)
    (e : Env) (v : Result) :
    direct p e (pairs n) none some (realize p f entry v) =
      some (realize p f entry (expected e n v)) := by
  rw [safeClosed _ (accepted n) p f apart e v, pairs_result]

def late : Env := ⟨fun _ => true, fun _ => some 254⟩

/-- A late write survives under masking. After the handler returns, the
    next request sees the outer policy and clears the cancelled result. -/
theorem restored :
    (erased late sample .mask ⟨0, 0, []⟩).byte = 127 ∧
    erased late (pairs 1) .listen ⟨0, 0, []⟩ =
      ⟨0, 2, [.div 2, .put 0, .wait, .stop, .wake, .park, .start,
              .div 2, .wait, .wake, .park, .start]⟩ := by decide

/-- The masked answer selects a continuation which itself calls a querying
    procedure. A shallow handler would leave the second query unhandled. -/
def nested : Cmd :=
  .handle .mask (.seq (.op .start)
    (.call ⟨pending, entry, true⟩ (.ask (.op .wait) finish)))

theorem deep (p : Ptr) (f : Heap) (apart : f p.address = none) (e : Env) (v : Result) :
    direct p e nested none some (realize p f entry v) =
      some (realize p f entry
        ⟨(e.reply v.round).getD v.byte, v.round + 1, .wait :: .start :: v.past⟩) := by
  rw [safeClosed _ (by decide) p f apart e v]
  rfl

/-! Falsifiers and the price of a modular contract. -/

/-- Trusting an unverified summary lets the caller write during a transfer. -/
def lie : Cmd :=
  .seq (.call ⟨entry, entry, false⟩ (.op .start)) (.op (.put 9))

theorem false_contract (p : Ptr) (f : Heap) (e : Env) (v : Result) :
    check lie false entry = some entry ∧ linked lie = false ∧
    direct p e lie none some (realize p f entry v) = none := by
  exact ⟨rfl, rfl, rfl⟩

/-- The caller must supply both the required state and an enclosing handler.
    Installing a mask still does not permit a poll while asleep. -/
theorem missing_authority (p : Ptr) (f : Heap) (e : Env) (v : Result) :
    linked sample = true ∧ acceptsClosed sample = false ∧
    direct p e sample none some (realize p f entry v) = none ∧
    check finish true sleeping = none ∧
    direct p e finish (some .mask) some (realize p f sleeping v) = none := by
  exact ⟨rfl, rfl, rfl, rfl, rfl⟩

/-- The affirmative branch cannot run here. Checking the body for arbitrary
    answers loses this precision. Inlining can exploit the constant mask. -/
def alwaysMasked : Cmd :=
  .handle .mask (.call ⟨entry, entry, true⟩ (.ask (.op .wait) .skip))

theorem specialization (p : Ptr) (f : Heap) (e : Env) (v : Result) :
    acceptsClosed alwaysMasked = false ∧
    (expand alwaysMasked none).map accepts = some true ∧
    direct p e alwaysMasked none some (realize p f entry v) =
      some (realize p f entry v) := by
  exact ⟨rfl, rfl, rfl⟩

/-- A query with the obligation to wait in its caller. -/
def query : Cmd := .call ⟨pending, pending, true⟩ (.ask .skip .skip)

def client : Cmd := .seq query (.op .wait)

/-- A proposed handler that reuses the continuation on the same, evolving
    machine. Even a read-only query can capture a non-repeatable operation. -/
def twice (e : Env) (resume : Resume) (m : Machine) : Option Machine :=
  (poll e m).bind fun b => (resume b m).bind (resume b)

theorem replay (p : Ptr) (f : Heap) (apart : f p.address = none)
    (e : Env) (v : Result) :
    let m := realize p f pending v
    let captured : Resume := fun _ => direct p e (.op .wait) (some .listen) some
    acceptsClosed (.handle .listen (.seq (.op .start) client)) = true ∧
    direct p e client (some .listen) some m = dispatch e (some .listen) captured m ∧
    dispatch e (some .listen) captured m = some (realize p f entry (exec e .wait v)) ∧
    twice e captured m = none := by
  have once := safeCall (.op .wait) (s := pending) (t := entry) (allow := true)
    (h := some .listen) (by simp) rfl rfl p f apart e v some
  dsimp only
  refine ⟨rfl, ?_, ?_, ?_⟩
  · simp [client, query, direct, dispatch]
  · exact once
  · change (direct p e (.op .wait) (some .listen) some (realize p f pending v)).bind
      (direct p e (.op .wait) (some .listen) some) = none
    rw [once]
    rfl

/-- A stronger attacker copies both the continuation and the machine.
    Each answer now succeeds in isolation. The two purported owners of
    the same cell disagree about its byte. Raw snapshots must stay outside
    the handler interface. -/
def clone (resume : Resume) (m : Machine) : Option (Machine × Machine) := do
  return (← resume false m, ← resume true m)

theorem conflicting_copies (p : Ptr) (f : Heap) (apart : f p.address = none) (v : Result) :
    let m := realize p f pending v
    let captured : Resume := fun b => direct p late (complete b) (some .listen) some
    direct p late finish (some .listen) some m = dispatch late (some .listen) captured m ∧
    clone captured m = some
      (realize p f entry ⟨254, v.round + 1, .wait :: v.past⟩,
       realize p f entry ⟨0, v.round + 1, .put 0 :: .wait :: .stop :: v.past⟩) := by
  have run (b : Bool) := safeCall (complete b) (s := pending) (t := entry)
    (allow := true) (h := some .listen) (by simp) (by cases b <;> rfl)
    (by cases b <;> rfl) p f apart late v some
  refine ⟨rfl, ?_⟩
  simp only [clone, run]
  rfl

end PhaseZero.Calls
