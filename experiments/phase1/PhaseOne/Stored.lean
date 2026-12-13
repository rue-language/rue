import PhaseOne.Machine
import PhaseOne.Safety

/-!
The stored pair, unrolled into SSA. One allocation, one issuance round
and a two-byte prefix in a four-byte buffer. Each reader's ticket is
linear. Metadata, conversion results and bytes are ordinary SSA values.
The producer cursor is part of the owner's authority. Reuse returns an
owner of a new generation with no grant instruction for that generation.

A callback receives one item and its own state. A successful conversion
returns metadata, and a stop leaves the input untouched. Either may
change private state or deliver rights through events. The callback does
not get the buffer or a linear slot.
-/
namespace PhaseOne.Stored

abbrev Bytes := Vector UInt8 4

inductive Right where
  | ready | atTwo | paired | atThree | closed | reused
  | lease (key : Nat)
  deriving DecidableEq, Repr

def ticket : Right → Option Nat
  | .lease k => some k
  | _ => none

def owner (r : Right) := (ticket r).isNone

/-- Start comparing bytes before issuance. Once closed, only readers
protect the prefix. -/
def protects : Right → Bool
  | .closed | .reused => false
  | _ => true

inductive Op where
  | take (key : Nat)
  | share (src dst : Nat)
  | advance | close
  | write (i : Fin 4) (v : UInt8)
  | call (key arg : Nat)
  | read (key : Nat) (i : Fin 2)
  | drop (key : Nat)
  | recycle (fresh : Bytes)
  deriving DecidableEq, Repr

/-- Local transitions on authorities. The producer advances one more
byte without issuing a third view. A closed owner survives cleanup. -/
def change (rs : List Right) : Op → Option (List Right)
  | .take k => if rs = [.ready] then some [.atTwo,.lease k] else none
  | .share a b =>
    if .atTwo ∈ rs ∧ .lease a ∈ rs then
      some (.paired :: .lease b :: rs.erase .atTwo)
    else none
  | .advance => if .paired ∈ rs then some (.atThree :: rs.erase .paired) else none
  | .close => if .atThree ∈ rs then some (.closed :: rs.erase .atThree) else none
  | .write .. => if .closed ∈ rs then some rs else none
  | .call k _ | .read k _ => if .lease k ∈ rs then some rs else none
  | .drop k => if .lease k ∈ rs then some (rs.erase (.lease k)) else none
  | .recycle _ => if rs = [.closed] then some [.reused] else none

/-- Upper bound including the owner. A ready or reused owner cannot
coexist with a view, even in an externally supplied entry world. -/
def capacity : Right → Nat
  | .ready | .reused => 1
  | .atTwo => 2
  | _ => 3

def independent (reserve : List Nat) (rs : List Right) : Prop :=
  (rs.filter owner).length = 1 ∧ (rs.filterMap ticket ++ reserve).Nodup ∧
    ∀ r ∈ rs, rs.length ≤ capacity r

instance (reserve : List Nat) (rs : List Right) : Decidable (independent reserve rs) := by
  unfold independent
  infer_instance

/-- Write footprint as an upper bound on which of the protected
bytes could change. Reuse replaces the entire allocation. -/
def apart : Op → Bool
  | .write i _ => decide (2 ≤ i.val)
  | .recycle _ => false
  | _ => true

def access (o : Op) (rs ts : List Right) : Bool :=
  !(ts.any protects) || (rs.any protects && apart o)

inductive Ty where
  | input (key : Nat)
  | reply (key : Nat)
  | byte
  deriving DecidableEq, Repr

def infer (vs : List Ty) : Op → Option (List Ty)
  | .call k i => if vs[i]? = some (.input k) then some (.reply k :: vs) else none
  | .read .. => some (.byte :: vs)
  | _ => some vs

def checkOp (reserve : List Nat) (o : Op) (s : Env Ty Right) : Option (Env Ty Right) := do
  let ts ← change s.rights o
  if independent reserve ts ∧ access o s.rights ts then
    return ⟨← infer s.values o, ts⟩
  else none

def isReply : Ty → Bool
  | .reply _ => true
  | _ => false

def checker (reserve : List Nat) : Checker Ty Right Op where
  op := checkOp reserve
  guardOK s i := s.values[i]?.any isReply
  fits s t := decide (s = t)
  exits _ s := decide (s.rights = [.reused])

variable {A B S E : Type}

inductive Value (A B : Type) where
  | input (key : Nat) (payload : A)
  | reply (key : Nat) (result : Option B)
  | byte (v : UInt8)
  deriving DecidableEq, Repr

def typeOf : Value A B → Ty
  | .input k _ => .input k
  | .reply k _ => .reply k
  | .byte _ => .byte

def hasType (t : Ty) (x : Value A B) := typeOf x = t

structure Reply (B S E : Type) where
  state : S
  result : Option B
  events : List E
  deriving DecidableEq, Repr

structure Provider (A B S E : Type) where
  work : S → Nat → A → Reply B S E
  inv : S → Prop
  captured : S → List Nat
  delivered : E → List Nat

/-- This is the proof required of a provider, including on a stop.
Its input key is a name. Control of the actual right stays in the caller. -/
def Verified (p : Provider A B S E) : Prop :=
  ∀ s, p.inv s → ∀ k x,
    let r := p.work s k x
    p.inv r.state ∧
    (p.captured s).Perm (r.events.flatMap p.delivered ++ p.captured r.state)

inductive Event (E : Type) where
  | wrote (i : Nat) (v : UInt8)
  | called (key : Nat) (converted : Bool) (effects : List E)
  | read (key i : Nat) (v : UInt8)
  | dropped (key : Nat)
  | recycled
  deriving DecidableEq, Repr

def grants (p : Provider A B S E) : Event E → List Nat
  | .called _ _ es => es.flatMap p.delivered
  | _ => []

structure World (S E : Type) where
  data : Bytes
  state : S
  log : List (Event E)
  deriving DecidableEq, Repr

def offset (i : Fin 2) : Nat := i.val

theorem inBounds (i : Fin 2) : offset i < 4 := by unfold offset; omega

/-- The comparison buffer is a proof index, never present in the code
or in a lease. The resource supply includes already delivered claims. -/
structure Good (p : Provider A B S E) (reserve : List Nat) (initial : Bytes)
    (w : World S E) (rs : List Right) : Prop where
  shape : independent reserve rs
  valid : p.inv w.state
  stock : reserve.Perm (w.log.flatMap (grants p) ++ p.captured w.state)
  stable : rs.any protects → ∀ i : Fin 2,
    w.data[offset i]'(inBounds i) = initial[offset i]'(inBounds i)

variable {p : Provider A B S E} {reserve : List Nat} {initial : Bytes}
  {w : World S E} {rs ts : List Right}

/-- Joint separation of the visible, delivered and hidden obligations. -/
theorem Good.separated (h : Good p reserve initial w rs) :
    (rs.filterMap ticket ++ (w.log.flatMap (grants p) ++ p.captured w.state)).Nodup :=
  (h.stock.append_left _).nodup h.shape.2.1

theorem Good.perm (h : Good p reserve initial w rs) (order : ts.Perm rs) :
    Good p reserve initial w ts :=
  ⟨⟨(order.filter owner).length_eq.trans h.shape.1,
      ((order.symm.filterMap ticket).append_right reserve).nodup h.shape.2.1,
      fun r mem => order.length_eq.symm ▸ h.shape.2.2 r (order.mem_iff.mp mem)⟩,
    h.valid, h.stock, fun active => h.stable (order.any_eq ▸ active)⟩

/-- Actual execution uses a direct indexed read. Access conflicts and
separation from private rights are checked only in the static pass. -/
def perform (p : Provider A B S E) (vs : List (Value A B)) (w : World S E) :
    Op → Option (List (Value A B) × World S E)
  | .write i x =>
    some (vs, {w with data := w.data.set i.val x i.isLt, log := w.log ++ [.wrote i x]})
  | .read k i =>
    let x := w.data[offset i]'(inBounds i)
    some (.byte x :: vs, {w with log := w.log ++ [.read k i x]})
  | .call k i => do
    let .input _ x ← vs[i]? | none
    let r := p.work w.state k x
    return (.reply k r.result :: vs,
      {w with state := r.state, log := w.log ++ [.called k r.result.isSome r.events]})
  | .drop k => some (vs, {w with log := w.log ++ [.dropped k]})
  | .recycle fresh => some (vs, {w with data := fresh, log := w.log ++ [.recycled]})
  | _ => some (vs,w)

def machine (p : Provider A B S E) : Sem (Value A B) Right (World S E) Op where
  op o e w := do
    let ts ← change e.rights o
    let (vs, w') ← perform p e.values w o
    return (⟨vs,ts⟩,w')
  test
    | .reply _ r => some r.isSome
    | _ => none

private theorem Good.keep {o : Op}
    (h : Good p reserve initial w rs)
    (safe : access o rs ts) :
    ts.any protects → ∀ i : Fin 2,
      w.data[offset i]'(inBounds i) = initial[offset i]'(inBounds i) := by
  intro active
  simp [access, active] at safe
  exact h.stable (List.any_eq_true.mpr safe.1)

/-- Whenever a read is authorized, its direct data access returns
the byte from before issuance, for either index and any live reader. -/
theorem original {k : Nat} (h : Good p reserve initial w rs)
    (live : .lease k ∈ rs) (i : Fin 2) :
    w.data[offset i]'(inBounds i) = initial[offset i]'(inBounds i) :=
  h.stable (List.any_eq_true.mpr ⟨_,live,rfl⟩) i

private theorem execute {o : Op} {us vs : List Ty} {xs : List (Value A B)}
    (proof : Verified p) (h : Good p reserve initial w rs)
    (shape : independent reserve ts) (safe : access o rs ts)
    (ok : infer us o = some vs) (rel : Aligned hasType us xs) :
    ∃ ys w', perform p xs w o = some (ys,w') ∧
      Aligned hasType vs ys ∧ Good p reserve initial w' ts := by
  have stable := h.keep safe
  cases o with
  | call k i =>
    simp [infer] at ok
    obtain ⟨slot,rfl⟩ := ok
    obtain ⟨x,lookup,ty⟩ := rel.lookup slot
    cases x <;> simp [hasType,typeOf] at ty
    rename_i name val
    subst name
    let r := p.work w.state k val
    obtain ⟨valid,stock⟩ := proof _ h.valid k val
    refine ⟨.reply k r.result :: xs,
      {w with state := r.state, log := w.log ++ [.called k r.result.isSome r.events]},
      by simp [perform,lookup,r], .cons rfl rel, shape,valid,?_,stable⟩
    simpa [grants, r] using h.stock.trans (stock.append_left _)
  | read k i =>
    cases ok
    refine ⟨_,_,rfl,.cons rfl rel,shape,h.valid,?_,stable⟩
    simpa [grants] using h.stock
  | drop k =>
    cases ok
    refine ⟨_,_,rfl,rel,shape,h.valid,?_,stable⟩
    simpa [grants] using h.stock
  | write j x =>
    cases ok
    refine ⟨_,_,rfl,rel,shape,h.valid,?_,?_⟩
    · simpa [grants] using h.stock
    intro active i
    simp [access,active,apart] at safe
    dsimp only
    rw [Vector.getElem_set_ne _ _ (by unfold offset; omega)]
    exact stable active i
  | recycle fresh =>
    cases ok
    refine ⟨_,_,rfl,rel,shape,h.valid,?_,?_⟩
    · simpa [grants] using h.stock
    intro active
    simp [access,active,apart] at safe
  | take _ | share _ _ | advance | close =>
    cases ok
    exact ⟨_,_,rfl,rel,shape,h.valid,h.stock,stable⟩

private theorem equalRights (rel : Aligned Eq rs ts) : rs = ts := by
  induction rel <;> simp_all

private theorem reflexiveRights (rs : List Right) : Aligned Eq rs rs := by
  induction rs with
  | nil => exact .nil
  | cons _ _ ih => exact .cons rfl ih

/-- One instruction-set proof for every region and every verified
provider. Only metadata types and reserve identities reach the checker. -/
theorem laws (proof : Verified p) (reserve : List Nat) (initial : Bytes) :
    Laws (checker reserve) (machine p) hasType Eq (Good p reserve initial) where
  perm h order := h.perm order
  op := by
    intro o s t e w ok rel h
    obtain ⟨values,rights⟩ := rel
    have same := equalRights rights
    simp only [checker,checkOp,Bind.bind,Pure.pure,Option.bind_eq_some_iff,same] at ok
    obtain ⟨ts,step,ok⟩ := ok
    split at ok
    · rename_i valid
      simp only [Option.bind_eq_some_iff,Option.some.injEq] at ok
      obtain ⟨vs,types,eq⟩ := ok
      cases eq
      obtain ⟨ys,w',run,aligned,next⟩ := execute proof h valid.1 valid.2 types values
      refine ⟨⟨ys,ts⟩,w',by simp [machine, step, run],⟨aligned,?_⟩,next⟩
      exact reflexiveRights _
    · contradiction
  guard := by
    intro s e i rel ok
    cases slot : s.values[i]? <;> simp [checker,slot] at ok
    rename_i t
    obtain ⟨x,found,ty⟩ := rel.1.lookup slot
    unfold hasType at ty
    subst t
    cases x <;> simp [typeOf,isReply] at ok
    exact ⟨_,_,found,rfl⟩
  fits := by
    intro s t e rel ok
    simp [checker] at ok
    exact ok ▸ rel

/-! ## The client

Each call pushes a reply. Its option tag selects the edge. The current
item stays in the environment on a stop. The cleanup blocks copy out
two bytes and the metadata history in input order. -/

def inputs : List Ty := [.input 7, .input 8]
def held : List Right := [.lease 7, .lease 8, .closed]
def afterFirst : List Ty := .reply 7 :: inputs
def afterBoth : List Ty := .reply 8 :: afterFirst

def fresh : Bytes := #v[7,8,9,10]

def produce : Block Ty Right Op :=
  ⟨⟨inputs,[.ready]⟩, [.take 7, .share 7 8, .advance, .close],
    .go ⟨1, ⟨[0,1],[2,1,0]⟩⟩⟩

def edit (i : Fin 4) : Block Ty Right Op :=
  ⟨⟨inputs,held⟩, [.write i 99], .go ⟨2, ⟨[0,1],[0,1,2]⟩⟩⟩

def first : Block Ty Right Op :=
  ⟨⟨inputs,held⟩, [.call 7 0],
    .branch 0 ⟨3,⟨[0,1,2],[0,1,2]⟩⟩ ⟨4,⟨[0,1,2],[0,1,2]⟩⟩⟩

def second : Block Ty Right Op :=
  ⟨⟨afterFirst,held⟩, [.call 8 2],
    .branch 0 ⟨5,⟨[0,1,2,3],[0,1,2]⟩⟩ ⟨6,⟨[0,1,2,3],[0,1,2]⟩⟩⟩

def cleanup : List Op := [.read 7 1, .drop 7, .read 8 1, .drop 8, .recycle fresh]

def stoppedFirst : Block Ty Right Op :=
  ⟨⟨afterFirst,held⟩, cleanup, .leave .failure ⟨[1,0,2,3,4],[0]⟩⟩

def finish (out : Outcome) (ops : List Op) : Block Ty Right Op :=
  ⟨⟨afterBoth,held⟩, ops, .leave out ⟨[1,0,3,2,4,5],[0]⟩⟩

def program (i : Fin 4) (onStop : List Op) : Region Ty Right Op :=
  [produce, edit i, first, second, stoppedFirst,
    finish .success cleanup, finish .failure onStop]

def pair := program 2 cleanup

/-- Every edge is checked before selecting a provider. The contract
reserves key 9 for private state or delivery to another party. -/
theorem checked : (checker [9]).check pair = true := by decide

def entry (x y : A) : Env (Value A B) Right := ⟨[.input 7 x,.input 8 y],[.ready]⟩

def begin (data : Bytes) (s : S) : World S E := ⟨data,s,[]⟩

def run (p : Provider A B S E) (data : Bytes) (s : S) (x y : A) (fuel : Nat) :=
  (machine p).run (erase pair) fuel (start (entry x y) (begin data s))

/-- Prefix safety by the shared machine theorem. In particular a stop
after converting item 7 can always proceed through the cleanup for 8. -/
theorem progress (proof : Verified p) (data : Bytes) {s : S} (valid : p.inv s)
    (account : p.captured s = [9]) (x y : A) (fuel : Nat) :
    ∃ q, run p data s x y fuel = some q ∧
      Valid (checker [9]) hasType Eq (Good p [9] data) pair q := by
  have good : Good p [9] data (begin data s) [.ready] := by
    refine ⟨by decide, valid, ?_, fun _ _ => rfl⟩
    simp [begin,account]
  exact (laws proof [9] data).fromEntry checked fuel (b := produce) rfl
    (e := entry x y) ⟨.cons rfl (.cons rfl .nil), .cons rfl .nil⟩ good

/-- Specification of the entire observable return. The byte source is
the initial buffer. The second read occurs after returning the first
lease. Both names become stale even at this same physical address. -/
def returned (data : Bytes) (x y : A) (s : S) (calls : List (Event E))
    (replies : List (Value A B)) (outcome : Outcome) :
    State (Value A B) Right (World S E) Op :=
  ⟨.atDest (.exit outcome),
    ⟨[.byte data[1],.byte data[1]] ++ replies ++ [.input 7 x,.input 8 y],[.reused]⟩,
    ⟨fresh,s,[.wrote 2 99] ++ calls ++
      [.read 7 1 data[1], .dropped 7, .read 8 1 data[1], .dropped 8, .recycled]⟩⟩

def called (k : Nat) (r : Reply B S E) : Event E :=
  .called k r.result.isSome r.events

def expected (p : Provider A B S E) (data : Bytes) (s : S) (x y : A) :
    State (Value A B) Right (World S E) Op :=
  let a := p.work s 7 x
  if a.result.isSome then
    let b := p.work a.state 8 y
    returned data x y b.state [called 7 a, called 8 b]
      [.reply 7 a.result, .reply 8 b.result] (if b.result.isSome then .success else .failure)
  else
    returned data x y a.state [called 7 a] [.reply 7 a.result] .failure

/-- Reaching the second callback depends only on the first result.
This equation does not require the provider invariant. -/
theorem reaches (p : Provider A B S E) (data : Bytes) (s : S) (x y : A) :
    run p data s x y 22 = some (expected p data s x y) := by
  let a := p.work s 7 x
  let b := p.work a.state 8 y
  have unchanged : (data.set 2 99)[1] = data[1] :=
    Vector.getElem_set_ne _ _ (by decide)
  change (machine p).run (erase pair) 11
    ⟨.inside [] first.term,
      ⟨[.reply 7 a.result,.input 7 x,.input 8 y],held⟩,
      ⟨data.set 2 99,a.state,[.wrote 2 99, called 7 a]⟩⟩ = _
  simp only [expected, ← show a = p.work s 7 x from rfl, ← show b = p.work a.state 8 y from rfl]
  cases ha : a.result <;> simp only [Option.isSome_none,Option.isSome_some,
    Bool.false_eq_true,↓reduceIte]
  · simp only [returned, ← unchanged]
    rfl
  · rename_i z
    change (machine p).run (erase pair) 8
      ⟨.inside [] second.term,
        ⟨[.reply 8 b.result,.reply 7 (some z),.input 7 x,.input 8 y],held⟩,
        ⟨data.set 2 99,b.state,[.wrote 2 99, called 7 a, called 8 b]⟩⟩ = _
    cases hb : b.result <;> simp only [returned, ← unchanged] <;> rfl

/-- Compose the exact observation with the provider proof. The same
client works with any private representation meeting the entry contract. -/
theorem pipeline (proof : Verified p) (data : Bytes) {s : S} (valid : p.inv s)
    (account : p.captured s = [9]) (x y : A) :
    let q := expected p data s x y
    run p data s x y 22 = some q ∧
    p.inv q.world.state ∧
    [9].Perm (q.world.log.flatMap (grants p) ++ p.captured q.world.state) := by
  obtain ⟨q,eq,h⟩ := progress proof data valid account x y 22
  rw [reaches] at eq
  cases eq
  exact ⟨reaches _ _ _ _ _, h.1.valid, h.1.stock⟩

/-- A name from the old generation cannot be read, even if the
new buffer happens to have the same bytes. -/
theorem retired (h : Good p reserve initial w rs) (done : .reused ∈ rs)
    (k : Nat) (i : Fin 2) (vs : List (Value A B)) :
    (machine p).op (.read k i) ⟨vs,rs⟩ w = none := by
  have small : rs.length ≤ 1 := h.shape.2.2 _ done
  match rs with
  | [] => contradiction
  | [_] => simp at done; subst_vars; rfl
  | _ :: _ :: _ => simp at small

namespace Example

structure Private where
  remaining : Nat
  keys : List Nat
  deriving DecidableEq, Repr

/-- Halve until the budget runs out. On stop transfer the private
supply to an external receiver. These events carry real rights. -/
def half : Provider UInt8 UInt8 Private Nat where
  work
    | ⟨0,ks⟩, _, _ => ⟨⟨0,[]⟩,none,ks⟩
    | ⟨n+1,ks⟩, _, x => ⟨⟨n,ks⟩,some (x/2),[]⟩
  inv := fun _ => True
  captured := Private.keys
  delivered := fun k => [k]

theorem verified : Verified half := by
  rintro ⟨n,ks⟩ _ k x
  cases n <;> simp [half]

def data : Bytes := #v[10,20,30,40]

def trial (n fuel : Nat) := run half data ⟨n,[9]⟩ 254 240 fuel

theorem edited : trial 1 9 =
    some ⟨.atDest (.label 2), ⟨[.input 7 254,.input 8 240],held⟩,
      ⟨#v[10,20,99,40],⟨1,[9]⟩,[.wrote 2 99]⟩⟩ := by decide

/-- Completed item 7 and still pending item 8 both reach cleanup. -/
theorem stopped : trial 1 22 =
    some ⟨.atDest (.exit .failure),
      ⟨[.byte 20,.byte 20,.reply 7 (some 127),.reply 8 none,.input 7 254,.input 8 240],
        [.reused]⟩,
      ⟨fresh,⟨0,[]⟩,[.wrote 2 99,.called 7 true [],.called 8 false [9],
        .read 7 1 20,.dropped 7,.read 8 1 20,.dropped 8,.recycled]⟩⟩ := by
  rw [trial,reaches]
  rfl

theorem otherExits :
    trial 0 22 =
      some (returned data 254 240 ⟨0,[]⟩ [.called 7 false [9]] [.reply 7 none] .failure) ∧
    trial 2 22 =
      some (returned data 254 240 ⟨0,[9]⟩ [.called 7 true [],.called 8 true []]
        [.reply 7 (some 127),.reply 8 (some 120)] .success) := by
  unfold trial
  rw [reaches,reaches]
  exact ⟨rfl,rfl⟩

/-! ## Substitution attack

The checker sees the very same graph. An implementation must also
establish the linking obligation for its interpreted private rights.
The attack below cannot satisfy even the more general machine laws.
-/

def steal : Provider UInt8 UInt8 Private Nat :=
  {half with work := fun s k x =>
    let r := half.work s k x
    {r with state := {r.state with keys := [k]}}}

def boundary (hidden : Nat) : State (Value UInt8 UInt8) Right (World Private Nat) Op :=
  ⟨.atDest (.label 3),
    ⟨[.reply 7 (some 127),.input 7 254,.input 8 240],held⟩,
    ⟨#v[10,20,99,40],⟨0,[hidden]⟩,[.wrote 2 99,.called 7 true []]⟩⟩

def observe (q : State (Value UInt8 UInt8) Right (World Private Nat) Op) :=
  (q.pc,q.env,q.world.data,q.world.log,q.world.state.remaining,q.world.state.keys.length)

theorem sameCount :
    trial 1 12 = some (boundary 9) ∧
    run steal data ⟨1,[9]⟩ 254 240 12 = some (boundary 7) ∧
    observe (boundary 9) = observe (boundary 7) ∧
    (held.filterMap ticket ++ (boundary 7).world.state.keys) = [7,8,7] := by
  exact ⟨rfl,rfl,rfl,rfl⟩

/-- An attempted proof for the untrusted implementation would give
a valid state at label 3 with two claims to 7. -/
theorem cannotLink :
    ¬ Laws (checker [9]) (machine steal) hasType Eq (Good steal [9] data) := by
  intro law
  have good : Good steal [9] data (begin data ⟨1,[9]⟩) [.ready] :=
    ⟨by decide, trivial, .refl _, fun _ _ => rfl⟩
  obtain ⟨q,eq,h⟩ := law.fromEntry checked 12 (b := produce) rfl
    (e := entry 254 240) ⟨.cons rfl (.cons rfl .nil), .cons rfl .nil⟩ good
  change run steal data ⟨1,[9]⟩ 254 240 12 = some q at eq
  rw [sameCount.2.1] at eq
  cases eq
  exact absurd h.1.separated (by decide)

theorem uncertified : ¬ Verified steal := fun proof => cannotLink (laws proof _ _)

/-- Check mutations to only the second-stop path. Even with a provider
that always succeeds, the checker must consider this branch. -/
def admits (ops : List Op) := (checker [9]).check (program 2 ops)

theorem rejected :
    (checker [7]).check pair = false ∧
    (checker [9]).check (program 1 cleanup) = false ∧
    admits [.read 7 1,.drop 7,.read 8 1,.recycle fresh] = false ∧
    admits [.read 7 1,.drop 7,.read 8 1,.drop 7,.recycle fresh] = false ∧
    admits [.read 7 1,.drop 7,.write 1 55,.read 8 1,.drop 8,.recycle fresh] = false ∧
    admits [.read 7 1,.drop 7,.read 7 1,.drop 8,.recycle fresh] = false ∧
    admits (cleanup ++ [.read 8 1]) = false ∧
    admits [.read 7 1,.drop 7,.read 8 1,.drop 8,.write 1 55,.recycle fresh] = true := by
  repeat' constructor <;> decide

/-- Bypassing the checker lets the very same machine read the changed
byte twice. The dynamic semantics performs no overlap test. -/
theorem unchecked :
    (machine half).run (erase (program 1 cleanup)) 22
      (start (entry 254 240) (begin data ⟨1,[9]⟩)) =
    some ⟨.atDest (.exit .failure),
      ⟨[.byte 99,.byte 99,.reply 7 (some 127),.reply 8 none,.input 7 254,.input 8 240],
        [.reused]⟩,
      ⟨fresh,⟨0,[]⟩,[.wrote 1 99,.called 7 true [],.called 8 false [9],
        .read 7 1 99,.dropped 7,.read 8 1 99,.dropped 8,.recycled]⟩⟩ := by
  rfl

end Example
end PhaseOne.Stored
