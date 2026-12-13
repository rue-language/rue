import PhaseOne.Substitution
import PhaseOne.Machine
import PhaseOne.Erase
import PhaseOne.Stock

/-!
A four-byte allocation, two nonoverlapping pairs, one synchronous wait
interface. The only place the program can change the partition is an
explicit split or merge. The provider below is a group of ordinary blocks.
-/
namespace PhaseOne.Packet

inductive Side where
  | left | right
  deriving DecidableEq, Repr

inductive Mode where
  | idle | running | parked | stopping
  deriving DecidableEq, Repr

inductive Grant where
  | whole
  | piece (side : Side) (mode : Mode)
  deriving DecidableEq, Repr

def footprint : Grant → List Side
  | .whole => [.left, .right]
  | .piece s _ => [s]

abbrev Pair := UInt8 × UInt8

structure World where
  left : Pair
  right : Pair
  clock : Nat := 0
  ticket : Nat := 0
  waits : List Side := []
  polls : List Nat := []
  log : List Nat := []
  deriving DecidableEq, Repr

/-- One exclusive owner per pair, regardless of order or protocol state. -/
def Good (_ : World) (rs : List Grant) :=
  (rs.flatMap footprint).Perm [.left,.right]

/-- A poll is audited even if its answer is discarded. The public log is
separate. The reply at wait may still write either byte after stop. -/
structure Host where
  rounds : Nat
  stop : Nat → Bool
  reply : Nat → Option UInt8
  late : Nat → Nat → Side → Option UInt8 × Option UInt8

structure Budget where
  poll : Bool
  log : Bool
  deriving DecidableEq, Repr

def Budget.covers (a d : Budget) := (!d.poll || a.poll) && (!d.log || a.log)

inductive Use where
  | free | root | split | merge
  | change (s : Side) (fromMode toMode : Mode)
  deriving DecidableEq, Repr

/-- Lane instructions take slot zero. Pure edges choose which lane to
present there. Recombination demands both grants in original order. -/
def adjust : Use → List Grant → Option (List Grant)
  | .free, rs => some rs
  | .root, [.whole] => some [.whole]
  | .split, [.whole] => some [.piece .left .idle, .piece .right .idle]
  | .merge, [.piece .left .idle, .piece .right .idle] => some [.whole]
  | .change s a b, .piece t u :: rs =>
    if s = t ∧ a = u then some (.piece s b :: rs) else none
  | _, _ => none

theorem conserved {k rs ts} (h : adjust k rs = some ts) :
    ts.flatMap footprint = rs.flatMap footprint := by
  unfold adjust at h
  split at h
  all_goals first | cases h; rfl | contradiction | skip
  split at h
  · rename_i eq
    cases h
    simp [footprint, eq.1]
  · contradiction

inductive Math where
  | half
  | add (k : UInt8)
  deriving DecidableEq, Repr

def Math.infer : Math → Nat → Option Nat
  | .half, u => some (u / 2)
  | .add k, u => if u + k.toNat < 256 then some (u + k.toNat) else none

def Math.eval : Math → UInt8 → UInt8
  | .half, x => x / 2
  | .add k, x => x + k

def Math.spec : Math → Nat → Nat
  | .half, x => x / 2
  | .add k, x => x + k.toNat

/-- Machine addition can run directly. The checker uses only the upper
bound. The proof excludes wraparound. -/
theorem arithmetic {m : Math} {u v : Nat} {x : UInt8}
    (ok : m.infer u = some v) (hx : x.toNat ≤ u) :
    (m.eval x).toNat = m.spec x.toNat ∧ (m.eval x).toNat ≤ v := by
  cases m with
  | half =>
    cases ok
    simp [Math.eval, Math.spec, UInt8.toNat_div, UInt8.toNat_ofNat]
    omega
  | add k =>
    simp only [Math.infer] at ok
    split at ok
    · cases ok
      simp only [Math.eval, Math.spec, UInt8.toNat_add]
      omega
    · contradiction

inductive Fact where
  | byte (upper : Nat)
  | bit
  deriving DecidableEq, Repr

inductive Val where
  | byte (x : UInt8)
  | bit (b : Bool)
  deriving DecidableEq, Repr

def Holds : Fact → Val → Prop
  | .byte n, .byte x => x.toNat ≤ n
  | .bit, .bit _ => True
  | _, _ => False

/-- Literal offsets within a pair are zero (false) or one (true). -/
inductive Source where
  | lit (x : UInt8)
  | load (s : Side) (second : Bool)
  | reply
  | more
  | poll
  deriving DecidableEq, Repr

inductive Target where
  | store (s : Side) (second : Bool)
  | commit
  deriving DecidableEq, Repr

inductive Act where
  | split | merge | tell
  | beginJob (s : Side)
  | park (s : Side)
  | wake (s : Side)
  | stop (s : Side)
  | wait (s : Side) (stopped : Bool)
  deriving DecidableEq, Repr

inductive Op where
  | fetch (src : Source)
  | calc (m : Math) (i : Nat)
  | put (dst : Target) (i : Nat)
  | act (a : Act)
  deriving DecidableEq, Repr

def Op.use : Op → Use
  | .fetch (.load s _) | .put (.store s _) _ => .change s .idle .idle
  | .fetch .reply | .put .commit _ => .root
  | .act .split => .split
  | .act .merge => .merge
  | .act (.beginJob s) => .change s .idle .running
  | .act (.park s) => .change s .running .parked
  | .act (.wake s) => .change s .parked .running
  | .act (.stop s) => .change s .running .stopping
  | .act (.wait s stopped) => .change s (if stopped then .stopping else .running) .idle
  | _ => .free

def Op.allowed (a : Budget) : Op → Bool
  | .fetch .poll => a.poll
  | .act .tell => a.log
  | _ => true

private theorem allowed {o : Op} {a d : Budget} (cover : a.covers d) (ok : o.allowed d) :
    o.allowed a := by
  simp only [Budget.covers, Bool.and_eq_true, Bool.or_eq_true, Bool.not_eq_true'] at cover
  unfold Op.allowed at ok ⊢
  split at ok <;> simp_all

def World.get (w : World) : Side → Pair
  | .left => w.left
  | .right => w.right

def World.put (w : World) (p : Pair) : Side → World
  | .left => {w with left := p}
  | .right => {w with right := p}

def Source.fact : Source → Fact
  | .lit x => .byte x.toNat
  | .poll | .more => .bit
  | _ => .byte 255

def Source.read (h : Host) (w : World) : Source → Val
  | .lit x => .byte x
  | .load s second => .byte (if second then (w.get s).2 else (w.get s).1)
  | .poll => .bit (h.stop w.clock)
  | .more => .bit (decide (w.clock < h.rounds))
  | .reply => .byte ((h.reply w.clock).getD w.left.1)

def Source.audit (w : World) : Source → World
  | .poll => {w with polls := w.clock :: w.polls}
  | _ => w

def Target.write (w : World) (x : UInt8) : Target → World
  | .commit => {w with left := (x,w.left.2), clock := w.clock + 1}
  | .store s second =>
    w.put (if second then ((w.get s).1,x) else (x,(w.get s).2)) s

def Act.perform (h : Host) (w : World) : Act → World
  | .wait s _ =>
    let late := h.late w.clock w.ticket s
    let p := w.get s
    let w' := w.put (late.1.getD p.1,late.2.getD p.2) s
    {w' with ticket := w.ticket + 1, waits := s :: w.waits}
  | .tell => {w with log := w.clock :: w.log}
  | _ => w

abbrev Static := Env Fact Grant
abbrev Dynamic := Env Val Grant

def infer (fs : List Fact) : Op → Option (List Fact)
  | .fetch src => some (src.fact :: fs)
  | .act _ => some fs
  | .calc m i => do
    let .byte u ← fs[i]? | none
    return .byte (← m.infer u) :: fs
  | .put _ i => do
    let .byte _ ← fs[i]? | none
    return fs

def execute (h : Host) (vs : List Val) (w : World) : Op → Option (List Val × World)
  | .fetch src => some (src.read h w :: vs, src.audit w)
  | .act a => some (vs, a.perform h w)
  | .calc m i => do
    let .byte x ← vs[i]? | none
    return (.byte (m.eval x) :: vs, w)
  | .put dst i => do
    let .byte x ← vs[i]? | none
    return (vs, dst.write w x)

def checkOp (d : Budget) (o : Op) (s : Static) : Option Static := do
  guard (o.allowed d)
  return ⟨← infer s.values o, ← adjust o.use s.rights⟩

def runOp (a : Budget) (h : Host) (o : Op) (s : Dynamic) (w : World) :
    Option (Dynamic × World) := do
  guard (o.allowed a)
  let (vs,w') ← execute h s.values w o
  return (⟨vs, ← adjust o.use s.rights⟩,w')

def impliesFact : Fact → Fact → Bool
  | .bit, .bit => true
  | .byte m, .byte n => decide (m ≤ n)
  | _, _ => false

def impliesAll : List Fact → List Fact → Bool
  | [], [] => true
  | f::fs, g::gs => impliesFact f g && impliesAll fs gs
  | _, _ => false

def entry : Static := ⟨[],[.whole]⟩

def checker (d : Budget) : Checker Fact Grant Op where
  op := checkOp d
  guardOK := fun s i => decide (s.values[i]? = some .bit)
  fits := fun s t => decide (s.rights = t.rights) && impliesAll s.values t.values
  exits := fun k s => decide (k = .success ∧ s = entry)

def machine (a : Budget) (h : Host) : Sem Val Grant World Op where
  op := runOp a h
  test := fun | .bit b => some b | _ => none

private theorem alignedEq {rs ts : List Grant} (h : Aligned Eq rs ts) : rs = ts := by
  induction h <;> simp_all

private theorem weaken {fs gs vs} (r : Aligned Holds fs vs) (ok : impliesAll fs gs) :
    Aligned Holds gs vs := by
  induction r generalizing gs with
  | nil =>
    cases gs with
    | nil => exact .nil
    | cons => contradiction
  | @cons f v fs vs hv _ ih =>
    cases gs with
    | nil => contradiction
    | cons g gs =>
      obtain ⟨le,rest⟩ := Bool.and_eq_true_iff.mp ok
      refine .cons ?_ (ih rest)
      cases f <;> cases g <;> cases v <;> simp_all [impliesFact, Holds]
      omega

private theorem calcResult {i m fs gs vs}
    (ok : infer fs (.calc m i) = some gs) (r : Aligned Holds fs vs) :
    ∃ x n, vs[i]? = some (.byte x) ∧ gs = .byte n :: fs ∧
      (m.eval x).toNat = m.spec x.toNat ∧ (m.eval x).toNat ≤ n := by
  cases hi : fs[i]? with
  | none => simp [infer,hi] at ok
  | some f =>
    obtain ⟨v,hv,holds⟩ := r.lookup hi
    cases f with
    | bit => simp [infer,hi] at ok
    | byte u =>
      cases v with
      | bit => contradiction
      | byte x =>
        cases hm : m.infer u with
        | none => simp [infer,hi,hm] at ok
        | some n =>
          simp [infer,hi,hm] at ok
          subst gs
          exact ⟨x,n,hv,rfl,arithmetic hm holds⟩

private theorem valueStep (h : Host) (w : World) {o fs gs vs}
    (ok : infer fs o = some gs) (r : Aligned Holds fs vs) :
    ∃ vs' w', execute h vs w o = some (vs',w') ∧ Aligned Holds gs vs' := by
  cases o with
  | act a => cases ok; exact ⟨_,_,rfl,r⟩
  | fetch src =>
    cases ok
    refine ⟨_,_,rfl,.cons ?_ r⟩
    cases src with
    | lit => exact Nat.le_refl _
    | more | poll => trivial
    | load | reply => exact Nat.le_of_lt_succ (UInt8.toNat_lt _)
  | «calc» m i =>
    obtain ⟨x,_,hv,rfl,_,bound⟩ := calcResult ok r
    exact ⟨.byte (m.eval x) :: vs, w, by simp [execute,hv], .cons bound r⟩
  | put dst i =>
    cases hi : fs[i]? with
    | none => simp [infer,hi] at ok
    | some f =>
      obtain ⟨v,hv,holds⟩ := r.lookup hi
      cases f with
      | bit => simp [infer,hi] at ok
      | byte =>
        cases v with
        | bit => contradiction
        | byte x =>
          simp [infer,hi] at ok
          subst gs
          exact ⟨vs,dst.write w x,by simp [execute,hv],r⟩

private theorem reflRights (rs : List Grant) : Aligned Eq rs rs := by
  induction rs with
  | nil => exact .nil
  | cons _ _ ih => exact .cons rfl ih

/-- Holds for arbitrary checked control graphs over these instructions.
The world owns exactly this allocation. External inputs are total. -/
theorem laws {a d : Budget} (cover : a.covers d) (h : Host) :
    Laws (checker d) (machine a h) Holds Eq Good where
  perm := by
    intro w rs rs' good perm
    exact (perm.flatMap_right footprint).trans good
  guard := by
    intro s e i rel ok
    have bit : s.values[i]? = some .bit := of_decide_eq_true ok
    obtain ⟨v,hv,hbit⟩ := rel.1.lookup bit
    cases v with
    | bit b => exact ⟨_,b,hv,rfl⟩
    | byte => contradiction
  fits := by
    intro s t e rel ok
    obtain ⟨hr,hf⟩ := Bool.and_eq_true_iff.mp ok
    exact ⟨weaken rel.1 hf, (of_decide_eq_true hr : s.rights = t.rights) ▸ rel.2⟩
  op := by
    intro o s t e w ok rel good
    have same := alignedEq rel.2
    change checkOp d o s = some t at ok
    cases auth : o.allowed d with
    | false => simp [checkOp, auth, guard, failure] at ok
    | true =>
      cases hi : infer s.values o with
      | none => simp [checkOp, auth, guard, hi] at ok
      | some gs =>
        cases adj : adjust o.use s.rights with
        | none => simp [checkOp, auth, guard, hi, adj] at ok
        | some rs =>
          simp [checkOp, auth, guard, hi, adj] at ok
          subst t
          obtain ⟨vs,w',exec,align⟩ := valueStep h w hi rel.1
          refine ⟨⟨vs,rs⟩,w',?_,⟨align,reflRights rs⟩,?_⟩
          · simp [machine, runOp, allowed cover auth, guard, exec, ← same, adj]
          · change (rs.flatMap footprint).Perm _
            rw [conserved adj, same]
            exact good

def ledger : Ledger World Grant Side := ⟨fun _ => [],footprint⟩

theorem accounts {a d : Budget} (cover : a.covers d) (h : Host) :
    Accounts ledger (checker d) (machine a h) Holds Eq Good := by
  intro o s t e w e' w' ok rel good step
  obtain ⟨_,_,same,_,after⟩ := (laws cover h).op ok rel good
  rw [step] at same
  cases same
  exact List.Perm.trans after (List.Perm.symm good)

/-- At every reachable arithmetic instruction the direct machine
operation agrees with unbounded arithmetic, even in an open loop. -/
theorem noWrap {d : Budget} {p : Region Fact Grant Op}
    {s : State Val Grant World Op} {i os term} {m : Math}
    (valid : Valid (checker d) Holds Eq Good p s)
    (pc : s.pc = .inside (.calc m i :: os) term) :
    ∃ x, s.env.values[i]? = some (.byte x) ∧ (m.eval x).toNat = m.spec x.toNat := by
  have atOp := valid.2
  rw [pc] at atOp
  obtain ⟨t,ok,rel⟩ := atOp
  change (checker d).body p term (.calc m i :: os) t = true at ok
  cases hi : infer t.values (.calc m i) with
  | none => simp [Checker.body,checker,checkOp,Op.allowed,guard,hi] at ok
  | some gs =>
    obtain ⟨x,_,hx,_,eq,_⟩ := calcResult hi rel.1
    exact ⟨x,hx,eq⟩

/-! ## A separately checked provider and client

Layout is fixed. Labels 0–5 are client blocks. The provider takes the
whole grant at label 6. Both of its paths pass one byte and that grant
back to label 4. The result's declared upper bound is the only numeric
fact in label 4's parameters.
-/

structure Promise where
  budget : Budget
  upper : Nat
  deriving DecidableEq, Repr

structure Client where
  increment : UInt8
  extraHalf : Bool := false
  deriving DecidableEq, Repr

inductive Query where
  | listen | mask | skip
  deriving DecidableEq, Repr

structure Provider where
  code : List Math
  query : Query := .listen
  logOnStop : Bool := false
  deriving DecidableEq, Repr

abbrev Node := Block Fact Grant Op
abbrev Program := Region Fact Grant Op

def jump (label : Nat) : Jump := ⟨label,⟨[],[0]⟩⟩

def dispatch : Node :=
  ⟨entry,[.fetch .more],.branch 0 (jump 1) (jump 5)⟩

def launch : Node :=
  ⟨entry,[.act .split, .act (.beginJob .left), .act (.park .left)],
    .go ⟨2,⟨[],[1,0]⟩⟩⟩

def work : Node :=
  ⟨⟨[],[.piece .right .idle,.piece .left .parked]⟩,
    [.fetch (.load .right false), .calc .half 0, .put (.store .right false) 0,
     .fetch (.load .right true), .calc .half 0, .put (.store .right true) 0,
     .fetch (.lit 7), .put (.store .right false) 0],
    .go ⟨3,⟨[],[1,0]⟩⟩⟩

def collect : Node :=
  ⟨⟨[],[.piece .left .parked,.piece .right .idle]⟩,
    [.act (.wake .left), .act (.stop .left), .act (.wait .left true), .act .merge],
    .go (jump 6)⟩

def calibrate (d : Promise) (c : Client) : Node :=
  ⟨⟨[.byte d.upper],[.whole]⟩,
    (if c.extraHalf then [.calc .half 0] else []) ++ [.calc (.add c.increment) 0, .put .commit 0],
    .go (jump 0)⟩

def finish : Node := ⟨entry,[],.leave .success ⟨[],[0]⟩⟩

def caller (d : Promise) (c : Client) : Program :=
  [dispatch, launch, work, collect, calibrate d c, finish]

def ask (q : Query) : Node :=
  match q with
  | .skip => ⟨entry, [], .go (jump 8)⟩
  | .mask => ⟨entry, [.fetch .poll], .go (jump 8)⟩
  | .listen => ⟨entry, [.fetch .poll], .branch 0 (jump 7) (jump 8)⟩

def returnByte : Term := .go ⟨4,⟨[0],[0]⟩⟩

def provider (b : Provider) : Program :=
  [ask b.query,
   ⟨entry, (if b.logOnStop then [.act .tell] else []) ++ [.fetch (.lit 0)], returnByte⟩,
   ⟨entry, .fetch .reply :: b.code.map (fun m => .calc m 0), returnByte⟩]

def program (d : Promise) (c : Client) (b : Provider) := caller d c ++ provider b

/-- A table of block signatures. The checker only looks up the parameters
of other blocks, so their bodies and terminators can be absent. -/
def stub (s : Static) : Node := ⟨s,[],.go (jump 0)⟩

def signatures (d : Promise) : Program :=
  [stub entry, stub entry, stub work.params, stub collect.params,
   stub ⟨[.byte d.upper],[.whole]⟩, stub entry, stub entry, stub entry, stub entry]

def checkAt (d : Promise) (p : Program) (b : Node) :=
  (checker d.budget).body p b.term b.body b.params

def publish (d : Promise) (b : Provider) := (provider b).all (checkAt d (signatures d))

def review (d : Promise) (c : Client) := (caller d c).all (checkAt d (signatures d))

theorem signaturesMatch (d : Promise) (c : Client) (b : Provider) :
    (program d c b).map Block.params = (signatures d).map Block.params := by
  obtain ⟨_,q,_⟩ := b
  cases q <;> rfl

private theorem onlyParams {p q : Program} (d : Promise)
    (same : p.map Block.params = q.map Block.params) :
    checkAt d p = checkAt d q := by
  exact funext fun _ => (checker d.budget).locality same _ _ _

/-- The combined checker gives exactly the conjunction of the two
independently executable decisions. Neither side receives the other's code. -/
theorem boundary (d : Promise) (c : Client) (b : Provider) :
    (checker d.budget).check (program d c b) = (review d c && publish d b) := by
  change (true && (program d c b).all (checkAt d (program d c b))) = _
  rw [onlyParams d (signaturesMatch d c b), Bool.true_and, program, List.all_append]
  rfl

def input : Dynamic := ⟨[],[.whole]⟩

/-- Every replacement passing the declared contract is safe for any
already admitted client, host stream, starting data and step bound.
On each return to label 4 it supplies the promised actual byte. -/
theorem substitute {d : Promise} {c : Client} {b : Provider} {a : Budget}
    (cover : a.covers d.budget) (clientOK : review d c) (verified : publish d b)
    (h : Host) (w : World) (n : Nat) :
    ∃ s, (machine a h).run (erase (program d c b)) n (start input w) = some s ∧
      Valid (checker d.budget) Holds Eq Good (program d c b) s ∧
      (s.pc = .atDest (.label 4) → ∃ x : UInt8,
        s.env = ⟨[.byte x],[.whole]⟩ ∧ x.toNat ≤ d.upper) := by
  have ok := (boundary d c b).trans (by rw [clientOK,verified])
  obtain ⟨s,ran,invariant⟩ := (laws cover h).fromEntry ok n
    (b := dispatch) (e := input) (w := w) rfl ⟨.nil,.cons rfl .nil⟩ (List.Perm.refl _)
  refine ⟨s,ran,invariant,?_⟩
  intro pc
  have atLabel := invariant.2
  rw [pc] at atLabel
  obtain ⟨block,found,rel⟩ := atLabel
  change some (calibrate d c) = some block at found
  cases found
  cases en : s.env with
  | mk v r =>
    rw [en] at rel
    obtain ⟨vs,rs⟩ := rel
    change Aligned Holds [.byte d.upper] v at vs
    have equal : [.whole] = r := alignedEq rs
    subst r
    cases vs with
    | @cons _ x _ _ hx rest =>
      cases rest
      cases x with
      | bit => contradiction
      | byte x => exact ⟨x,rfl,hx⟩

/-! ## Calibration policy, independent of the instruction interpreter -/

def pollOnly : Budget := ⟨true,false⟩
def quiet : Budget := ⟨false,false⟩
def api : Promise := ⟨pollOnly,127⟩
def opaqueByte : Promise := ⟨pollOnly,255⟩
def halve : Provider := {code := [.half]}
def quarter : Provider := {code := [.half,.half]}
def requested : Client := {increment := 64}
def fallback : Client := {increment := 64, extraHalf := true}

def policy (extra : Bool) (h : Host) (w : World) : World :=
  let late := h.late w.clock w.ticket .left
  let a := late.1.getD w.left.1
  let b := late.2.getD w.left.2
  let x := if h.stop w.clock then 0 else (h.reply w.clock).getD a / 2
  { left := ((if extra then x / 2 else x) + 64, b)
    right := (7,w.right.2 / 2)
    clock := w.clock + 1
    ticket := w.ticket + 1
    waits := .left :: w.waits
    polls := w.clock :: w.polls
    log := w.log }

def repeatPolicy (extra : Bool) (h : Host) : Nat → World → World
  | 0,w => w
  | n+1,w => repeatPolicy extra h n (policy extra h w)

def trial (extra : Bool) := program (if extra then opaqueByte else api) ⟨64,extra⟩ halve

theorem checked (extra : Bool) : (checker pollOnly).check (trial extra) := by
  cases extra <;> decide

def ticks (extra stop : Bool) : Nat :=
  (if stop then 34 else 35) + (if extra then 1 else 0)

def fuel (extra : Bool) (h : Host) : Nat → Nat → Nat
  | 0,_ => 5
  | n+1,t => ticks extra (h.stop t) + fuel extra h n (t+1)

private theorem run_more {h p s t k}
    (first : (machine pollOnly h).run p k s = some t) (n : Nat) :
    (machine pollOnly h).run p (k+n) s = (machine pollOnly h).run p n t := by
  induction k generalizing s with
  | zero => cases first; rw [Nat.zero_add]
  | succ k ih =>
    obtain ⟨_,step,rest⟩ := Option.bind_eq_some_iff.mp first
    rw [Nat.succ_add,Sem.run,step]
    exact ih rest

private theorem dispatchRun (extra : Bool) (h : Host) (w : World) :
    (machine pollOnly h).run (erase (trial extra)) 3 (start input w) =
      some ⟨.atDest (.label (if w.clock < h.rounds then 1 else 5)),input,w⟩ := by
  change (machine pollOnly h).run (erase (trial extra)) 1
    ⟨.inside [] dispatch.term,⟨[.bit (decide (w.clock < h.rounds))],[.whole]⟩,w⟩ = _
  split
  · rename_i hi
    rw [decide_eq_true hi]
    rfl
  · rename_i hi
    rw [decide_eq_false hi]
    rfl

def afterWait (h : Host) (w : World) : World :=
  let late := h.late w.clock w.ticket .left
  { w with
    left := (late.1.getD w.left.1,late.2.getD w.left.2)
    right := (7,w.right.2 / 2)
    ticket := w.ticket + 1
    waits := .left :: w.waits
    polls := w.clock :: w.polls }

private theorem oneRound (extra : Bool) (h : Host) (w : World) (more : w.clock < h.rounds) :
    (machine pollOnly h).run (erase (trial extra)) (ticks extra (h.stop w.clock))
      (start input w) = some (start input (policy extra h w)) := by
  have first := dispatchRun extra h w
  rw [if_pos more] at first
  have toQuery : (machine pollOnly h).run (erase (trial extra)) 26 (start input w) =
      some ⟨.inside [] (ask .listen).term,
        ⟨[.bit (h.stop w.clock)],[.whole]⟩, afterWait h w⟩ := by
    rw [show 26 = 3+23 from rfl, run_more first]
    rfl
  cases extra <;> cases stopped : h.stop w.clock
  all_goals
    rw [stopped] at toQuery
    simp only [policy,stopped]
  · rw [show ticks false false = 26+9 from rfl, run_more toQuery]
    rfl
  · rw [show ticks false true = 26+8 from rfl, run_more toQuery]
    rfl
  · rw [show ticks true false = 26+10 from rfl, run_more toQuery]
    rfl
  · rw [show ticks true true = 26+9 from rfl, run_more toQuery]
    rfl

/-- Exact final state, including all four bytes, sample count, wait order,
audited reads and externally visible log. Any finite number of rounds. -/
theorem behavior (extra : Bool) (h : Host) (w : World) (n : Nat)
    (length : h.rounds = w.clock + n) :
    (machine pollOnly h).run (erase (trial extra)) (fuel extra h n w.clock) (start input w) =
      some ⟨.atDest (.exit .success),input,repeatPolicy extra h n w⟩ := by
  induction n generalizing w with
  | zero =>
    have first := dispatchRun extra h w
    rw [if_neg (by omega : ¬w.clock < h.rounds)] at first
    rw [fuel, show 5 = 3+2 from rfl, run_more first]
    rfl
  | succ n ih =>
    rw [fuel, run_more (oneRound extra h w (by omega)),repeatPolicy]
    apply ih (policy extra h w)
    change h.rounds = w.clock + 1 + n
    omega

/-! ## Removing dynamic checks

The smaller machine keeps only tuple arities in place of grants. It
performs no permission, split, phase or recombination checks.
-/

def blank (_ : Grant) := ()

def shape (k : Use) (slots : List Unit) : List Unit :=
  match k with
  | .split => [(),()]
  | .merge => [()]
  | _ => slots

private theorem shaped {k rs ts} (ok : adjust k rs = some ts) :
    shape k (rs.map blank) = ts.map blank := by
  unfold adjust at ok
  split at ok
  all_goals first | cases ok; rfl | contradiction | skip
  split at ok
  · cases ok; rfl
  · contradiction

def fast (h : Host) : Sem Val Unit World Op where
  op o e w := do
    let (vs,w') ← execute h e.values w o
    return (⟨vs,shape o.use e.rights⟩,w')
  test := (machine quiet h).test

theorem projection (a : Budget) (h : Host) :
    Projection (machine a h) (fast h) blank id where
  test := rfl
  instr := by
    intro o e w e' w' ok
    change runOp a h o e w = some (e',w') at ok
    cases auth : o.allowed a with
    | false => simp [runOp,auth,guard,failure] at ok
    | true =>
      cases hi : execute h e.values w o with
      | none => simp [runOp,auth,guard,hi] at ok
      | some pair =>
        obtain ⟨vs,u⟩ := pair
        cases adj : adjust o.use e.rights with
        | none => simp [runOp,auth,guard,hi,adj] at ok
        | some rs =>
          simp [runOp,auth,guard,hi,adj] at ok
          obtain ⟨rfl,rfl⟩ := ok
          simp [fast,Env.project,hi,shaped adj]

theorem erasedBehavior (extra : Bool) (h : Host) (w : World) (n : Nat)
    (length : h.rounds = w.clock + n) :
    (fast h).run (erase (trial extra)) (fuel extra h n w.clock)
      (start ⟨[],[()]⟩ w) =
      some ⟨.atDest (.exit .success),⟨[],[()]⟩,repeatPolicy extra h n w⟩ :=
  (projection pollOnly h).run (behavior extra h w n length)

/-! ## Regressions -/

def initial : World := {left := (0,0), right := (0,0)}

def sample (x : UInt8) (stop : Bool := false) : Host :=
  ⟨1,fun _ => stop,fun _ => some x,fun _ _ _ => (none,none)⟩

/-- Observe only completed executions. Extra steps at a terminal exit
have no effect. A premature fuel cutoff cannot pass as a result. -/
def result (p : Program) (a : Budget) (h : Host) : Option World := do
  let s ← (machine a h).run (erase p) 48 (start input initial)
  guard (s.pc = .atDest (.exit .success))
  return s.world

def answer (p : Program) (x : UInt8) :=
  (result p pollOnly (sample x)).map (fun w => w.left.1)

theorem calibration :
    review opaqueByte requested = false ∧ review opaqueByte fallback = true ∧
    review api requested = true ∧ answer (trial false) 4 = some 66 ∧
    answer (trial true) 4 = some 65 := by decide

/-- Client edits against a stable declaration. Trying the weaker public
bound 191 instead forces the 128-increment client to fail review. -/
theorem edits :
    let plus : Client := {increment := 128}
    let weaker : Promise := {api with upper := 191}
    publish api quarter ∧ publish api halve ∧ review api plus ∧
    answer (program api plus quarter) 255 = some 191 ∧
    answer (program api plus halve) 255 = some 255 ∧
    publish weaker halve ∧ review weaker plus = false := by decide

/-- Forcibly executing the rejected link with a stale bound wraps 64+192. -/
theorem stale :
    let leaked : Promise := {api with upper := 63}
    let plus : Client := {increment := 192}
    publish leaked quarter ∧ publish leaked halve = false ∧
    review leaked plus ∧ review api plus = false ∧
    answer (program leaked plus halve) 128 = some 0 := by decide

theorem authority :
    let masked := {halve with query := .mask}
    let noPort : Promise := {api with budget := quiet}
    let verbose := {halve with logOnStop := true}
    let full : Budget := ⟨true,true⟩
    let logging : Promise := {api with budget := full}
    publish noPort masked = false ∧ publish api masked ∧
    quiet.covers api.budget = false ∧
    result (program api requested masked) quiet (sample 4 true) = none ∧
    (result (program api requested masked) pollOnly (sample 4 true)).map
      (fun w => (w.polls,w.log,w.left.1)) = some ([0],[],66) ∧
    publish api verbose = false ∧ publish logging verbose ∧
    pollOnly.covers logging.budget = false ∧
    (result (program logging requested verbose) full (sample 4 true)).map
      (fun w => (w.polls,w.log,w.left.1)) = some ([0],[0],64) := by decide

def beforeWait (o : Op) : Program :=
  (trial false).set 3 {collect with body :=
    [.act (.wake .left),.act (.stop .left),.fetch (.lit 0),o,
     .act (.wait .left true),.act .merge]}

/-- Neither a store nor a merge is legal after requesting stop. A write
to the left via the right slot also fails. An aliasing entry fails Good. -/
theorem premature :
    let overwrite := beforeWait (.put (.store .left false) 0)
    let merge := beforeWait (.act .merge)
    (checker pollOnly).check overwrite = false ∧
    (checker pollOnly).check merge = false ∧
    (checker pollOnly).check ((trial false).set 2 {work with body :=
      [.fetch (.lit 7),.put (.store .left false) 0]}) = false ∧
    result overwrite pollOnly (sample 4) = none ∧
    result merge pollOnly (sample 4) = none ∧
    ¬Good initial [.piece .left .idle,.piece .left .idle] := by
  unfold Good
  decide

/-- The two lanes share a FIFO. Their memory grants stay disjoint. -/
def waiting (leftFirst : Bool) : Program :=
  let first := if leftFirst then Side.left else Side.right
  let second := if leftFirst then Side.right else Side.left
  [⟨entry, [.act .split,.act (.beginJob .left)], .go ⟨1,⟨[],[1,0]⟩⟩⟩,
   ⟨⟨[],[.piece .right .idle,.piece .left .running]⟩, [.act (.beginJob .right)],
     .go ⟨2,⟨[],if leftFirst then [1,0] else [0,1]⟩⟩⟩,
   ⟨⟨[],[.piece first .running,.piece second .running]⟩, [.act (.wait first false)],
     .go ⟨3,⟨[],[1,0]⟩⟩⟩,
   ⟨⟨[],[.piece second .running,.piece first .idle]⟩, [.act (.wait second false)],
     .go ⟨4,⟨[],if leftFirst then [1,0] else [0,1]⟩⟩⟩,
   ⟨⟨[],[.piece .left .idle,.piece .right .idle]⟩, [.act .merge], finish.term⟩]

def queued (x y : UInt8) : Host :=
  {sample 0 with late := fun _ ticket _ => (some (if ticket = 0 then x else y),none)}

theorem orderMatters (x y : UInt8) :
    (checker quiet).check (waiting true) ∧ (checker quiet).check (waiting false) ∧
    result (waiting true) quiet (queued x y) =
      some {initial with left := (x,0), right := (y,0), ticket := 2, waits := [.right,.left]} ∧
    result (waiting false) quiet (queued x y) =
      some {initial with left := (y,0), right := (x,0), ticket := 2, waits := [.left,.right]} :=
  ⟨by decide, by decide, rfl, rfl⟩

end PhaseOne.Packet
