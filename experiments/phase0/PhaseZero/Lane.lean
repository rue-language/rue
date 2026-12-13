import PhaseZero.Interface

/-!
A worker has a single lexical grant. Its operands are offsets, never raw
addresses, continuations or user-supplied replacement frames. The checker
sees the grant's width and the six-state protocol. Actual bytes, replies,
and the identity of the allocation are absent from its inputs.
-/
namespace PhaseZero.Split

inductive Act where
  | start | park | wake | stop | wait | set (index : Nat) (v : UInt8) | half
  deriving Repr, DecidableEq

abbrev Bytes := List UInt8
abbrev Reply := Nat → Option UInt8
abbrev Device := Nat → Reply

def deliver (r : Reply) (xs : Bytes) : Bytes :=
  xs.mapIdx fun i x => (r i).getD x

def Act.protocol : Act → Op
  | .start => .start
  | .park => .park
  | .wake => .wake
  | .stop => .stop
  | .wait => .wait
  | .set _ v => .put v
  | .half => .div 2

def permit (width : Nat) (a : Act) (s : Rights) : Option Rights :=
  match a with
  | .set i _ => if i < width then rule a.protocol s else none
  | _ => rule a.protocol s

def check (width : Nat) : List Act → Rights → Option Rights
  | [], s => some s
  | a :: xs, s => (permit width a s).bind (check width xs)

structure Data where
  bytes : Bytes
  round : Nat := 0
  deriving Repr, DecidableEq

structure Lane where
  data : Data
  suspended : Bool := false
  request : Option Bool := none
  deriving Repr, DecidableEq

/-- Monitored worker. The device may still deliver writes while stopping.
    The client's only completion operation is wait. -/
def step (d : Device) (a : Act) (m : Lane) : Option Lane := do
  if m.suspended then
    guard (a == .wake)
    return {m with suspended := false}
  let xs := m.data.bytes
  let n := m.data.round
  match a with
  | .wake => none
  | .park => return {m with suspended := true}
  | .start =>
    guard m.request.isNone
    return {m with request := some false}
  | .stop =>
    guard (m.request == some false)
    return {m with request := some true}
  | .wait =>
    guard m.request.isSome
    return {m with data := ⟨deliver (d n) xs, n+1⟩, request := none}
  | .set i v =>
    guard m.request.isNone
    guard (i < xs.length)
    return {m with data := ⟨xs.set i v, n⟩}
  | .half =>
    guard m.request.isNone
    return {m with data := ⟨xs.map (· / 2), n⟩}

/-- Data semantics. Request and suspension can be erased from this observation.
    An actual I/O implementation must still perform the external operations. -/
def act (d : Device) (a : Act) (v : Data) : Data :=
  match a with
  | .set i b => {v with bytes := v.bytes.set i b}
  | .half => {v with bytes := v.bytes.map (· / 2)}
  | .wait => ⟨deliver (d v.round) v.bytes, v.round + 1⟩
  | _ => v

def run (d : Device) (xs : List Act) (v : Data) := xs.foldl (fun z a => act d a z) v

def atRights (s : Rights) (v : Data) : Lane :=
  ⟨v, s.parked, match s.access with
    | .cpu => none
    | .device => some false
    | .stopping => some true⟩

theorem sameWidth (d : Device) (a : Act) (v : Data) :
    (act d a v).bytes.length = v.bytes.length := by
  cases a <;> simp [act, deliver]

theorem run_width (d : Device) (xs : List Act) (v : Data) :
    (run d xs v).bytes.length = v.bytes.length := by
  induction xs generalizing v with
  | nil => rfl
  | cons a xs ih => exact (ih (act d a v)).trans (sameWidth d a v)

theorem lawful (d : Device) (a : Act) (v : Data) {s t : Rights}
    (ok : permit v.bytes.length a s = some t) :
    step d a (atRights s v) = some (atRights t (act d a v)) := by
  obtain ⟨acc, parked⟩ := s
  cases a <;> cases acc <;> cases parked <;>
    simp [permit, Act.protocol, rule, entry] at ok
  all_goals
    try have idx := And.left ok
    try replace ok := And.right ok
    subst t
    simp_all [step, guard, atRights, act]
  all_goals rfl

end PhaseZero.Split
