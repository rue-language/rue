import PhaseOne.Stock

/-!
Control transfer by block arguments. A live obligation occurs in exactly
one slot, possibly inside the FIFO. A saved caller has no second copy.
The world contains receipts, never runnable frames. Keys in instructions
can be guessed. The right and the authenticated actor are both required.
-/
namespace PhaseOne.Jobs

abbrev Actor := Nat

structure Key where
  id : Nat
  epoch : Nat
  deriving Repr, DecidableEq

def Key.next (k : Key) : Key := ⟨k.id, k.epoch + 1⟩

structure Job where
  key : Key
  worker : Actor
  callers : List Actor := []
  deriving Repr, DecidableEq

def Job.next (j : Job) : Job := {j with key := j.key.next}

inductive Slot where
  | active (j : Job)
  | parked (j : Job) (handler : Actor)
  | queue (pending : List Job)
  | closing (j : Job) (cleaner : Actor)
  deriving Repr, DecidableEq

inductive Act where
  | call (callee : Actor)
  | ret
  | park (handler : Actor)
  | send
  | claim
  | supply (answer : Bool)
  | poll
  | cancel
  | release
  | finish
  deriving Repr, DecidableEq

structure Op where
  who : Actor
  key : Key
  act : Act
  deriving Repr, DecidableEq

structure Grants where
  claim : Actor → Bool
  read : Actor → Bool

def allowed (g : Grants) (o : Op) : Bool :=
  match o.act with
  | .claim => g.claim o.who
  | .poll => g.read o.who
  | _ => true

/-- No search for a matching job. A jump must expose the correct slots in
the correct order. Enqueue needs two, claim can only take the head.
Cancellation retires the answer right but still owes a cleanup. -/
def move (o : Op) (rs : List Slot) : Option (List Slot) :=
  match rs with
  | .active j :: tail =>
    if o.key = j.key ∧ o.who = j.worker then
      match o.act with
      | .call f => some (.active {j.next with worker := f, callers := j.worker :: j.callers} :: tail)
      | .ret => match j.callers with
        | [] => none
        | f :: fs => some (.active {j.next with worker := f, callers := fs} :: tail)
      | .park a => some (.parked j.next a :: tail)
      | .send => match tail with
        | .queue q :: rest => some (.queue (q ++ [j.next]) :: rest)
        | _ => none
      | .finish => if j.callers.isEmpty then some tail else none
      | _ => none
    else none
  | .queue (j :: q) :: tail =>
    if o.key = j.key ∧ o.act = .claim then
      some (.parked j.next o.who :: .queue q :: tail)
    else none
  | .parked j a :: tail =>
    if o.key = j.key ∧ o.who = a then
      match o.act with
      | .supply _ | .poll => some (.active j.next :: tail)
      | .cancel => some (.closing j.next a :: tail)
      | _ => none
    else none
  | .closing j a :: tail =>
    if o.key = j.key ∧ o.who = a ∧ o.act = .release then some tail else none
  | _ => none

/-- A handler may supply a bit without reading the device. Both answers
bind a new local value in slot zero. Other operations bind no values. -/
def outputs {α : Type} (o : Op) (bit : Bool → α) (sample : Nat → α) : List α :=
  match o.act with
  | .supply v => [bit v]
  | .poll => [sample o.key.id]
  | _ => []

structure Receipt where
  op : Op
  read : Option Bool
  deriving Repr, DecidableEq

abbrev Log := List Receipt
abbrev Sample := Nat → Bool

def receipt (s : Sample) (o : Op) : Receipt :=
  ⟨o, if o.act = .poll then some (s o.key.id) else none⟩

def Act.terminal : Act → Bool
  | .finish | .release => true
  | _ => false

def Receipt.discharge (e : Receipt) : Option Nat :=
  if e.op.act.terminal then some e.op.key.id else none

abbrev Facts := Env Unit Slot
abbrev Values := Env Bool Slot
abbrev Program := Region Unit Slot Op
abbrev Config := State Bool Slot Log Op

def update (g : Grants) (o : Op) (rs : List Slot) : Option (List Slot) :=
  if allowed g o then move o rs else none

def checker (g : Grants) : Checker Unit Slot Op where
  op o f := (update g o f.rights).map fun rs =>
    ⟨outputs o (fun _ => ()) (fun _ => ()) ++ f.values, rs⟩
  guardOK f i := f.values[i]?.isSome
  fits f t := decide (f = t)
  exits k f := decide (f.rights = [.queue []] ∧
    f.values = match k with | .success => [()] | .failure => [])

def sem (g : Grants) (s : Sample) : Sem Bool Slot Log Op where
  op o e log := (update g o e.rights).map fun rs =>
    (⟨outputs o id s ++ e.values, rs⟩, receipt s o :: log)
  test := some

def Slot.keys : Slot → List Key
  | .active j | .parked j _ | .closing j _ => [j.key]
  | .queue q => q.map Job.key

def live (rs : List Slot) := rs.flatMap Slot.keys

def Slot.isQueue : Slot → Bool
  | .queue _ => true
  | _ => false

def stock (rs : List Slot) (log : Log) :=
  (live rs).map Key.id ++ log.filterMap Receipt.discharge

/-- The queue handle is a separate obligation, returned empty on both
exits. All receipts are inert. Queued and closing jobs count as live. -/
structure Good (g : Grants) (s : Sample) (roots : List Nat) (log : Log) (rs : List Slot) : Prop where
  unique : roots.Nodup
  handle : rs.countP Slot.isQueue = 1
  balance : (stock rs log).Perm roots
  once : (log.map (·.op.key)).Nodup
  past : ∀ e ∈ log, ∀ k ∈ live rs, e.op.key.id = k.id → e.op.key.epoch < k.epoch
  authority : ∀ e ∈ log, allowed g e.op ∧ e = receipt s e.op

private theorem movement {o rs rs'} (h : move o rs = some rs') :
    rs'.countP Slot.isQueue = rs.countP Slot.isQueue ∧
    ∃ rest, (live rs).Perm (o.key :: rest) ∧
      (live rs').Perm (if o.act.terminal then rest else o.key.next :: rest) := by
  unfold move at h
  split at h <;> try contradiction
  · rename_i j tail
    split at h <;> try contradiction
    rename_i auth
    refine ⟨?_, (live tail), by simp [live, Slot.keys, auth.1], ?_⟩ <;>
      split at h <;> try contradiction
    all_goals
      try split at h <;> try contradiction
      cases h
      simp_all [live, Slot.keys, List.countP_cons, Slot.isQueue, Act.terminal, Job.next, List.perm_middle]
  · rename_i j q tail
    split at h <;> try contradiction
    rename_i auth
    cases h
    refine ⟨by simp [List.countP_cons, Slot.isQueue], live (.queue q :: tail), ?_, ?_⟩ <;>
      simp [live, Slot.keys, auth.1, auth.2, Act.terminal, Job.next]
  · rename_i j a tail
    split at h <;> try contradiction
    rename_i auth
    refine ⟨?_, live tail, by simp [live, Slot.keys, auth.1], ?_⟩ <;>
      split at h <;> try contradiction
    all_goals cases h <;>
      simp_all [live, Slot.keys, Slot.isQueue, Act.terminal, Job.next]
  · rename_i j a tail
    split at h <;> try contradiction
    rename_i auth
    cases h
    refine ⟨by simp [Slot.isQueue], live rs', ?_, ?_⟩ <;>
      simp [live, Slot.keys, Act.terminal, auth.1, auth.2.2]

variable {g : Grants} {s : Sample} {roots : List Nat} {log : Log} {rs rs' : List Slot}

/-- Exact origin coverage, with no assumptions about which jobs have
been claimed, suspended or cancelled. On either permitted exit the
discharges account for all origins. -/
theorem Good.custody (ok : Good g s roots log rs) :
    (stock rs log).Nodup ∧ (rs = [.queue []] →
      (log.filterMap Receipt.discharge).Perm roots) := by
  refine ⟨ok.balance.symm.nodup ok.unique, ?_⟩
  intro empty
  simpa [stock, empty, live, Slot.keys] using ok.balance

/-- A guess matching any previously exercised key fails, even for the
right actor. No clock test or search through the log is needed at runtime. -/
theorem Good.spent (ok : Good g s roots log rs) {e : Receipt} (used : e ∈ log)
    (who : Actor) (act : Act) : move ⟨who,e.op.key,act⟩ rs = none := by
  cases h : move ⟨who,e.op.key,act⟩ rs with
  | none => rfl
  | some rs' =>
    obtain ⟨_, _, before, _⟩ := movement h
    exact False.elim (Nat.lt_irrefl _ (ok.past e used e.op.key
      (before.mem_iff.mpr List.mem_cons_self) rfl))

theorem Good.preserve (ok : Good g s roots log rs) {o : Op}
    (taken : update g o rs = some rs') : Good g s roots (receipt s o :: log) rs' := by
  unfold update at taken
  split at taken <;> try contradiction
  rename_i auth
  obtain ⟨count, rest, before, after⟩ := movement taken
  have incoming := (before.map Key.id).append_right (log.filterMap Receipt.discharge)
  change (stock rs log).Perm (o.key.id :: (rest.map Key.id ++ log.filterMap Receipt.discharge)) at incoming
  have fresh := (List.nodup_cons.mp (incoming.nodup ok.custody.1)).1
  have present : o.key ∈ live rs := before.mem_iff.mpr List.mem_cons_self
  refine ⟨ok.unique, count.trans ok.handle, ?_, List.nodup_cons.mpr ⟨?_, ok.once⟩, ?_, ?_⟩
  · refine List.Perm.trans ?_ (incoming.symm.trans ok.balance)
    refine List.Perm.trans ((after.map Key.id).append_right _) ?_
    cases terminal : o.act.terminal <;>
      simp [Receipt.discharge, receipt, terminal, Key.next, List.perm_middle]
  · intro reused
    obtain ⟨e, old, eq⟩ := List.mem_map.mp reused
    change e.op.key = o.key at eq
    have impossible := ok.past e old _ present (congrArg Key.id eq)
    rw [eq] at impossible
    exact Nat.lt_irrefl _ impossible
  · intro e spent k current same
    have next : k ∈ rest ∨ k = o.key.next := by
      have inside := after.mem_iff.mp current
      split at inside
      · exact .inl inside
      · exact Or.symm (List.mem_cons.mp inside)
    rcases List.mem_cons.mp spent with rfl | old
    · change o.key.id = k.id at same
      rcases next with kept | rfl
      · exact False.elim (fresh (List.mem_append_left _ (List.mem_map.mpr ⟨k,kept,same.symm⟩)))
      · exact Nat.lt_succ_self _
    · rcases next with kept | rfl
      · exact ok.past e old k (before.mem_iff.mpr (List.mem_cons_of_mem _ kept)) same
      · exact Nat.lt_succ_of_lt (ok.past e old _ present same)
  · intro e mem
    rcases List.mem_cons.mp mem with rfl | old
    · exact ⟨auth, rfl⟩
    · exact ok.authority e old

private theorem aligned_eq {xs ys : List Slot} (h : Aligned Eq xs ys) : xs = ys := by
  induction h <;> simp_all

/-- Static facts record a bit's presence, never its value. Job slots
carry exact keys, worker stacks, handlers and FIFO order in this trial. -/
theorem laws (g : Grants) (s : Sample) (roots : List Nat) :
    Laws (checker g) (sem g s) (fun _ _ => True) Eq (Good g s roots) where
  perm := by
    intro log rs rs' ok p
    have flat : (live rs').Perm (live rs) := p.flatMap_right Slot.keys
    exact { ok with
      handle := (p.countP_eq Slot.isQueue).trans ok.handle
      balance := ((flat.map Key.id).append_right _).trans ok.balance
      past := fun e h k m => ok.past e h k (flat.mem_iff.mp m) }
  op := by
    intro o f t e log accepted rel ok
    obtain ⟨values, rights⟩ := rel
    have eq := aligned_eq rights
    simp only [checker, eq, Option.map_eq_some_iff] at accepted
    obtain ⟨ys, done, rfl⟩ := accepted
    refine ⟨⟨outputs o id s ++ e.values, ys⟩, receipt s o :: log, by simp [sem, done],
      ⟨?_, ?_⟩, ok.preserve done⟩
    · cases a : o.act <;> simp [outputs, a] <;>
        first | exact values | exact Aligned.cons trivial values
    · clear done
      induction ys with
      | nil => exact .nil
      | cons _ _ ih => exact .cons rfl ih
  guard := by
    intro f e i rel yes
    obtain ⟨u, hit⟩ := Option.isSome_iff_exists.mp (show f.values[i]?.isSome from yes)
    obtain ⟨b, got, _⟩ := rel.1.lookup hit
    exact ⟨b,b,got,rfl⟩
  fits := by
    intro f t e rel hit
    exact (of_decide_eq_true (show decide (f = t) from hit)) ▸ rel

def ledger : Ledger Log Slot Nat where
  privateKeys w := w.filterMap Receipt.discharge
  activeKeys r := r.keys.map Key.id

theorem Good.accounted (ok : Good g s roots log rs) :
    (ledger.stock log rs).Perm roots := by
  apply List.Perm.trans _ ok.balance
  simp [Ledger.stock, ledger, stock, live, List.map_flatMap, List.perm_append_comm]

theorem accounts (g : Grants) (s : Sample) (roots : List Nat) :
    Accounts ledger (checker g) (sem g s) (fun _ _ => True) Eq (Good g s roots) := by
  intro o f t e w e' w' checked rel good step
  obtain ⟨u, log, exec, _, next⟩ := (laws g s roots).op checked rel good
  rw [step] at exec
  cases exec
  exact next.accounted.trans good.accounted.symm

/-- Any finite machine prefix, including the middle of cleanup. The
contract of an exit forbids leaving live jobs in a slot or in the FIFO.
Combine with Good.spent to exclude replay at any such prefix. -/
theorem history {p : Program} {b : Block Unit Slot Op} {e : Values}
    (checked : (checker g).check p) (first : p[0]? = some b)
    (fits : Env.Rel (fun _ _ => True) Eq b.params e)
    (ok : Good g s roots log e.rights) (n : Nat) :
    ∃ u, (sem g s).run (erase p) n (start e log) = some u ∧
      Good g s roots u.world u.env.rights ∧
      (∀ k, u.pc = .atDest (.exit k) →
        u.env.rights = [.queue []] ∧ (u.world.filterMap Receipt.discharge).Perm roots) := by
  obtain ⟨u, run, good, control⟩ := (laws g s roots).fromEntry checked n first fits ok
  refine ⟨u, run, good, ?_⟩
  intro k exit
  rw [exit] at control
  obtain ⟨f, post, matchEnv⟩ := control
  simp only [checker, decide_eq_true_eq] at post
  have empty := (aligned_eq matchEnv.2).symm.trans post.1
  exact ⟨empty, good.custody.2 empty⟩

theorem fifo (a : Actor) (k : Key) (q : List Job) (tail : List Slot) :
    update g ⟨a,k,.claim⟩ (.queue q :: tail) = some rs' ↔
      g.claim a ∧ ∃ j rest, q = j :: rest ∧ k = j.key ∧
        rs' = .parked j.next a :: .queue rest :: tail := by
  cases q <;> simp [update, allowed, move] <;> grind

theorem poll_iff (a handler : Actor) (k : Key) (j : Job) (tail : List Slot) :
    (update g ⟨a,k,.poll⟩ (.parked j handler :: tail)).isSome ↔
      k = j.key ∧ a = handler ∧ g.read a := by
  simp [update, allowed, move] <;> grind

theorem cancel (handler : Actor) (j : Job) (tail : List Slot) :
    update g ⟨handler,j.key,.cancel⟩ (.parked j handler :: tail) =
      some (.closing j.next handler :: tail) ∧
    update g ⟨handler,j.key.next,.release⟩ (.closing j.next handler :: tail) =
      some tail ∧
    update g ⟨handler,j.key.next,.poll⟩ (.closing j.next handler :: tail) = none := by
  simp [update, allowed, move, Job.next]

/-- If a finite run has no device reads, changing the sampling function
cannot change *any* part of its resulting state. This includes all control
decisions. Equality of returned bits alone cannot establish Quiet. -/
def Quiet (log : Log) := ∀ r ∈ log, r.read = none

private theorem quiet_step {p : Code Op} {u v : Config}
    (take : (sem g s).step p u = some v) (quiet : Quiet v.world) (other : Sample) :
    Quiet u.world ∧ (sem g other).step p u = some v := by
  obtain ⟨pc,e,w⟩ := u
  cases pc with
  | atDest d =>
    cases d with
    | exit k => cases take; exact ⟨quiet,rfl⟩
    | label i =>
      simp only [Sem.step, Option.map_eq_some_iff] at take
      obtain ⟨b, hit, rfl⟩ := take
      exact ⟨quiet, by simp [Sem.step, hit]⟩
  | inside ops term =>
    cases ops with
    | nil =>
      simp only [Sem.step, Option.map_eq_some_iff] at take
      obtain ⟨b, hit, rfl⟩ := take
      exact ⟨quiet, by simp [Sem.step, hit, sem] at *⟩
    | cons o ops =>
      simp only [Sem.step, sem, Option.map_eq_some_iff] at take
      obtain ⟨_, ⟨_, hit, rfl⟩, rfl⟩ := take
      change Quiet (receipt s o :: w) at quiet
      have noPoll : o.act ≠ .poll := by
        intro poll
        simpa [receipt,poll] using quiet _ List.mem_cons_self
      refine ⟨fun r h => quiet r (List.mem_cons_of_mem _ h), ?_⟩
      cases a : o.act <;> simp_all [Sem.step, sem, receipt, outputs]

theorem no_read {p : Code Op} {u v : Config} {n : Nat}
    (run : (sem g s).run p n u = some v) (quiet : Quiet v.world) (other : Sample) :
    Quiet u.world ∧ (sem g other).run p n u = some v := by
  induction n generalizing u with
  | zero => cases run; exact ⟨quiet,rfl⟩
  | succ n ih =>
    rw [Sem.run, Option.bind_eq_some_iff] at run
    obtain ⟨w, take, rest⟩ := run
    obtain ⟨prior, same⟩ := ih rest
    obtain ⟨before, step⟩ := quiet_step take prior other
    exact ⟨before, by rw [Sem.run, step]; exact same⟩

namespace Trial

def grants : Grants where
  claim who := who == 1 || who == 2
  read who := who == 2

def origin (epoch : Nat) : Job := ⟨⟨7,epoch⟩,0,[]⟩
def called (epoch : Nat) : Job := ⟨⟨7,epoch⟩,9,[0]⟩
def paired (r : Slot) := [r, .queue []]
def entry := paired (.active (origin 0))

theorem initial : Good grants s [7] [] entry := by
  constructor <;> simp [entry, paired, origin, stock, live, Slot.keys, List.countP_cons, Slot.isQueue]

def jump (i : Nat) (vs : List Nat := []) (rs : List Nat := [0,1]) : Jump :=
  ⟨i,vs,rs⟩

inductive Answer where
  | supply (v : Bool)
  | poll
  | mask
  deriving Repr, DecidableEq

def Answer.op : Answer → Act
  | .supply v => .supply v
  | .poll | .mask => .poll

/-- A call from 0 to 9. The callee suspends and delegates to a handler,
either directly or via the FIFO. There are three input bits in order,
readiness, cancellation and a fallback. A masked answer forwards only
the fallback. The caller must still account for the device operation. -/
def script (via : Bool) (handler : Actor) (a : Answer) : Program :=
  let epoch := if via then 3 else 2
  let waiting := if via then [Slot.queue [called 2]] else paired (.parked (called 2) handler)
  let held := paired (.parked (called epoch) handler)
  [ -- 0. A blocked worker retains the active obligation.
    ⟨⟨[(),(),()],entry⟩, [],
      .branch 0 (jump 1 [1,2]) (jump 0 [0,1,2])⟩,
    -- 1–3. Call, handoff, optional claim.
    ⟨⟨[(),()],entry⟩, [⟨0,⟨7,0⟩,.call 9⟩], .go (jump 2 [0,1])⟩,
    ⟨⟨[(),()],paired (.active (called 1))⟩,
      [⟨9,⟨7,1⟩,if via then .send else .park handler⟩],
      .go (jump 3 [0,1] (if via then [0] else [0,1]))⟩,
    ⟨⟨[(),()],waiting⟩, if via then [⟨handler,⟨7,2⟩,.claim⟩] else [],
      .go (jump 4 [0,1])⟩,
    -- 4–6. The handler chooses one exit. Cancellation enters cleanup.
    ⟨⟨[(),()],held⟩, [], .branch 0 (jump 5) (jump 7 [1])⟩,
    ⟨⟨[],held⟩, [⟨handler,⟨7,epoch⟩,.cancel⟩], .go (jump 6)⟩,
    ⟨⟨[],paired (.closing (called (epoch+1)) handler)⟩,
      [⟨handler,⟨7,epoch+1⟩,.release⟩], .leave .failure ⟨[],[0]⟩⟩,
    -- 7–9. Resume, restore caller, finish.
    ⟨⟨[()],held⟩, [⟨handler,⟨7,epoch⟩,a.op⟩],
      .go (jump 8 [if a = .mask then 1 else 0])⟩,
    ⟨⟨[()],paired (.active (called (epoch+1)))⟩, [⟨9,⟨7,epoch+1⟩,.ret⟩],
      .go (jump 9 [0])⟩,
    ⟨⟨[()],paired (.active (origin (epoch+2)))⟩, [⟨0,⟨7,epoch+2⟩,.finish⟩],
      .leave .success ⟨[0],[0]⟩⟩ ]

def beginJob (ready cancel fallback : Bool) : Config :=
  start ⟨[ready,cancel,fallback],entry⟩ []

theorem checked (via : Bool) (a : Answer) : (checker grants).check (script via 2 a) := by
  cases via <;> cases a <;> rfl

/-- The whole graph satisfies the prefix theorem from concrete inputs.
This includes a prefix with a pending cancellation and the blocked loop. -/
theorem safe (via ready stop fallback : Bool) (a : Answer) (n : Nat) (s : Sample) :
    ∃ u, (sem grants s).run (erase (script via 2 a)) n (beginJob ready stop fallback) = some u ∧
      Good grants s [7] u.world u.env.rights ∧
      (∀ k, u.pc = .atDest (.exit k) → u.env.rights = [.queue []] ∧
        (u.world.filterMap Receipt.discharge).Perm [7]) :=
  history (e := ⟨[ready,stop,fallback],entry⟩) (checked via a) (first := rfl)
    ⟨.cons trivial (.cons trivial (.cons trivial .nil)), .cons rfl (.cons rfl .nil)⟩ initial n

/-- A blocked request stutters every two machine steps. There is no host
wake in this fixed-input experiment. No claim, transfer or release occurs. -/
theorem blocked (s : Sample) (via stop fallback : Bool) (a : Answer) (n : Nat) :
    (sem grants s).run (erase (script via 2 a)) (2*n) (beginJob false stop fallback) =
      some (beginJob false stop fallback) := by
  induction n with
  | zero => rfl
  | succ n ih =>
    rw [Nat.mul_succ]
    exact ih

/-- In contrast to blocking, these prefixes have delegated custody. -/
theorem suspended (s : Sample) (stop f : Bool) (a : Answer) :
    let run := fun via => (sem grants s).run (erase (script via 2 a)) 8 (beginJob true stop f)
    (run false).map (fun u => (u.pc,u.env.rights)) =
      some (.atDest (.label 3),paired (.parked (called 2) 2)) ∧
    (run true).map (fun u => (u.pc,u.env.rights)) =
      some (.atDest (.label 3),[.queue [called 2]]) ∧
    update grants ⟨9,⟨7,2⟩,.ret⟩ (paired (.parked (called 2) 2)) = none := by
  exact ⟨rfl,rfl,rfl⟩

inductive Event where
  | read (who : Actor) (job : Nat) (bit : Bool)
  | cancel (job : Nat)
  | release (job : Nat)
  | finish (job : Nat)
  deriving Repr, DecidableEq

def visible (r : Receipt) : Option Event :=
  match r.op.act with
  | .cancel => some (.cancel r.op.key.id)
  | .release => some (.release r.op.key.id)
  | .finish => some (.finish r.op.key.id)
  | _ => r.read.map (.read r.op.who r.op.key.id)

def view (u : Config) := (u.pc, u.env, (u.world.filterMap visible).reverse)

def success (v : Bool) (events : List Event) :=
  (Control.atDest (Op := Op) (.exit .success), (⟨[v],[Slot.queue []]⟩ : Values), events ++ [.finish 7])
def cancelled := (Control.atDest (Op := Op) (.exit .failure),
  (⟨[],[Slot.queue []]⟩ : Values), [Event.cancel 7, .release 7])

/-- A direct specification omitting keys, stack and dispatch. -/
def direct (s : Sample) (stop fallback : Bool) (a : Answer) :=
  if stop then cancelled else
    match a with
    | .supply v => success v []
    | .poll => success (s 7) [.read 2 7 (s 7)]
    | .mask => success fallback [.read 2 7 (s 7)]

/-- Either isolated route refines the same direct specification. Both
end with the empty FIFO, including cancellation while inside the call. -/
theorem isolated (s : Sample) (via stop fallback : Bool) (a : Answer) :
    ((sem grants s).run (erase (script via 2 a)) 22 (beginJob true stop fallback)).map view =
      some (direct s stop fallback a) := by
  cases via <;> cases stop <;> cases a <;> rfl

/-- Actor 1 may claim and supply an answer but cannot poll, even if the
answer is discarded. Actor 2 has a read grant but cannot use actor 1's
continuation. A denied read is a refusal, distinct from cancellation. -/
theorem masked (s : Sample) :
    (checker grants).check (script true 1 (.supply false)) = true ∧
    (checker grants).check (script true 1 .mask) = false ∧
    (sem grants s).run (erase (script true 1 .mask)) 22 (beginJob true false false) = none ∧
    update grants ⟨2,⟨7,3⟩,.poll⟩ (paired (.parked (called 3) 1)) = none ∧
    ((sem grants s).run (erase (script true 2 .mask)) 22 (beginJob true false false)).map view =
      some (success false [.read 2 7 (s 7)]) ∧
    ((sem grants s).run (erase (script true 2 (.supply false))) 22
      (beginJob true false false)).map view = some (success false []) := by
  exact ⟨rfl,rfl,rfl,rfl,rfl,rfl⟩

/-- Same job and queue on both edges. Only the order chosen by
the scheduler varies. Each handler has its own fixed policy. -/
def race : Program :=
  let pending : Facts := ⟨[],[.queue [origin 1]]⟩
  [ ⟨⟨[()],entry⟩, [⟨0,⟨7,0⟩,.send⟩], .branch 0 (jump 1 [] [0]) (jump 2 [] [0])⟩,
    ⟨pending, [⟨1,⟨7,1⟩,.claim⟩], .go (jump 3)⟩,
    ⟨pending, [⟨2,⟨7,1⟩,.claim⟩], .go (jump 4)⟩,
    ⟨⟨[],paired (.parked (origin 2) 1)⟩, [⟨1,⟨7,2⟩,.cancel⟩], .go (jump 5)⟩,
    ⟨⟨[],paired (.parked (origin 2) 2)⟩, [⟨2,⟨7,2⟩,.poll⟩], .go (jump 6 [0])⟩,
    ⟨⟨[],paired (.closing (origin 3) 1)⟩, [⟨1,⟨7,3⟩,.release⟩], .leave .failure ⟨[],[0]⟩⟩,
    ⟨⟨[()],paired (.active (origin 3))⟩, [⟨0,⟨7,3⟩,.finish⟩], .leave .success ⟨[0],[0]⟩⟩ ]

def schedule (s : Sample) (oneFirst : Bool) (n : Nat) :=
  (sem grants s).run (erase race) n (start ⟨[oneFirst],entry⟩ [])

/-- Probe the competing request on the actual post-claim state. A host
may discard a refused request and leave that state intact. A refusal
*inside* a region would instead cause the entire run to return none. -/
def challenge (s : Sample) (oneFirst : Bool) (loser : Actor) :=
  (schedule s oneFirst 6).map fun u =>
    (sem grants s).op ⟨loser,⟨7,1⟩,.claim⟩ u.env u.world

theorem contention (s : Sample) :
    (checker grants).check race = true ∧
    challenge s true 2 = some none ∧ challenge s false 1 = some none ∧
    (schedule s true 12).map view = some cancelled ∧
    (schedule s false 12).map view = some (success (s 7) [.read 2 7 (s 7)]) := by
  exact ⟨rfl,rfl,rfl,rfl,rfl⟩

/-- Same actor, role, job and worker as before. Resolving only by id
would let a stale request kill the second suspension. -/
def repeated : Program :=
  [ ⟨⟨[],entry⟩, [⟨0,⟨7,0⟩,.park 1⟩], .go (jump 1)⟩,
    ⟨⟨[],paired (.parked (origin 1) 1)⟩, [⟨1,⟨7,1⟩,.supply true⟩], .go (jump 2)⟩,
    ⟨⟨[],paired (.active (origin 2))⟩, [⟨0,⟨7,2⟩,.park 1⟩], .go (jump 3)⟩,
    ⟨⟨[],paired (.parked (origin 3) 1)⟩, [⟨1,⟨7,3⟩,.cancel⟩], .go (jump 4)⟩,
    ⟨⟨[],paired (.closing (origin 4) 1)⟩, [⟨1,⟨7,4⟩,.release⟩], .leave .failure ⟨[],[0]⟩⟩ ]

def byId (o : Op) (rs : List Slot) : Option (List Slot) := do
  let k ← (live rs).find? (·.id == o.key.id)
  update grants {o with key := k} rs

theorem replay (s : Sample) :
    let stale : Op := ⟨1,⟨7,1⟩,.cancel⟩
    let again := (sem grants s).run (erase repeated) 9 (start ⟨[],entry⟩ [])
    (checker grants).check repeated = true ∧
    again.map (fun u => update grants stale u.env.rights) = some none ∧
    again.map (fun u => byId stale u.env.rights) =
      some (some (paired (.closing (origin 4) 1))) ∧
    (checker grants).check (repeated.modify 3 fun b => {b with body := [stale]}) = false := by
  exact ⟨rfl,rfl,rfl,rfl⟩

theorem cleanup (s : Sample) :
    let pending := (sem grants s).run (erase repeated) 12 (start ⟨[],entry⟩ [])
    pending.map view = some (.atDest (.label 4),
      ⟨[],paired (.closing (origin 4) 1)⟩, [.cancel 7]) ∧
    (checker grants).check (repeated.modify 4 fun b =>
      {b with body := [], term := .leave .failure ⟨[],[0,1]⟩}) = false ∧
    (checker grants).check (repeated.modify 4 fun b => {b with body := b.body ++ b.body}) = false ∧
    ((sem grants s).run (erase repeated) 15 (start ⟨[],entry⟩ [])).map view = some cancelled := by
  exact ⟨rfl,rfl,rfl,rfl⟩

theorem boundaries :
    let other : Job := ⟨⟨8,1⟩,0,[]⟩
    let q := [Slot.queue [origin 1,other]]
    update grants ⟨2,⟨8,1⟩,.claim⟩ q = none ∧
    update grants ⟨3,⟨7,1⟩,.claim⟩ q = none ∧
    update grants ⟨2,⟨7,1⟩,.claim⟩ q =
      some [.parked (origin 2) 2, .queue [other]] ∧
    update grants ⟨9,⟨7,1⟩,.finish⟩ (paired (.active (called 1))) = none ∧
    update grants ⟨0,⟨7,1⟩,.finish⟩ (paired (.active (called 1))) = none := by
  exact ⟨rfl,rfl,rfl,rfl,rfl⟩

/-- Counting only top-level slots would miss a hidden duplicate. -/
theorem forged : ¬Good g s roots [] [.active (origin 0), .queue [origin 1]] := by
  intro h
  simpa [stock, live, Slot.keys, origin] using h.custody.1

end Trial
end PhaseOne.Jobs
