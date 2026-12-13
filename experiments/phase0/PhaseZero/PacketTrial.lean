import PhaseZero.Compose

/-!
Blind agents were given signatures for these same two operations.
The first was offered an explicitly permitted fallback. It is easy to
confuse with the original request, so both get separate specifications.
-/
namespace PhaseZero.PacketTrial
open Compose

def collect : Split.Script :=
  [(.left,.start), (.left,.park), (.right,.half), (.right,.set 0 7),
    (.left,.wake), (.left,.stop), (.left,.wait)]

def listen := Calls.Cmd.handle .listen Calls.sample
def mask := Calls.Cmd.handle .mask Calls.sample

def fallback (n : Nat) : Block Stage :=
  .repeat n
    (.seq (.one (.split 2 collect))
      (.seq (.one (.call listen))
        (.one (.math (.seq (.one .half) (.one (.add 64)))))))

def requested (n : Nat) : Block Stage :=
  .repeat n (.seq (.one (.split 2 collect))
    (.seq (.one (.call listen)) (.one (.math (.one (.add 64))))))

theorem predicted (n : Nat) :
    check false 4 (requested n) = none ∧ check false 4 (fallback n) = some 255 ∧
    check true 4 (requested n) = some 255 ∧ bound listen = 127 := by
  exact ⟨rfl,rfl,rfl,rfl⟩

structure Four where
  a : UInt8
  b : UInt8
  c : UInt8
  d : UInt8
  sample : Nat
  deriving Repr, DecidableEq

def pack (v : Four) : Packet := ⟨[v.a,v.b,v.c,v.d], v.sample⟩

/-- A per-sample equation on four bytes without any block, rights,
    handler, call or scheduler semantics. The first device is told to
    cancel but may deliver either byte. The second may clear byte zero. -/
def next (extraHalf : Bool) (i : Inputs) (v : Four) : Four :=
  let r := i.leftPort v.sample 0
  let q := i.query v.sample
  let a := (r 0).getD v.a
  let b := (r 1).getD v.b
  let x := if q.stop 0 then 0 else (q.reply 0).getD a / 2
  ⟨(if extraHalf then x / 2 else x) + 64, b, 7, v.d / 2, v.sample + 1⟩

def spec (extraHalf : Bool) (i : Inputs) : Nat → Four → Four
  | 0, v => v
  | n+1, v => spec extraHalf i n (next extraHalf i v)

/-- The byte addition in the spec denotes the same result as natural
    addition. The stronger bound is independent of the checker's estimate. -/
theorem no_wrap (x : UInt8) (h : x.toNat ≤ 127) :
    (x + 64).toNat = x.toNat + 64 ∧ (x + 64).toNat ≤ 191 := by
  rw [UInt8.toNat_add, show (64 : UInt8).toNat = 64 by rfl]
  omega

theorem bounded (extraHalf : Bool) (i : Inputs) (v : Four) :
    (next extraHalf i v).a.toNat ≤ 191 := by
  apply (no_wrap _ _).2
  generalize (i.leftPort v.sample 0 0).getD v.a = a
  generalize ((i.query v.sample).reply 0).getD a = b
  have h := b.toNat_lt
  cases extraHalf <;> cases (i.query v.sample).stop 0 <;>
    simp [UInt8.toNat_div, UInt8.toNat_ofNat] <;> omega

def program (extraHalf : Bool) (n : Nat) :=
  if extraHalf then fallback n else requested n

private theorem once (extraHalf : Bool) (i : Inputs) (v : Four) :
    (program extraHalf 1).run (bare i) guardZero (pack v) =
      pack (next extraHalf i v) := by
  cases extraHalf <;> cases h : (i.query v.sample).stop 0 <;>
    simp [program, requested, fallback, Block.run, Block.iterate, bare,
      Split.output, collect, Split.left, Split.right, Split.run, Split.act,
      Split.deliver, List.mapIdx_cons, Packet.patch, Packet.head, next, pack, listen,
      Calls.erased, Calls.sample_result, Calls.expectedSample, Calls.Policy.answer,
      Numbers.execute, Numbers.exec, h]

theorem behavior (extraHalf : Bool) (i : Inputs) (n : Nat) (v : Four) :
    (program extraHalf n).run (bare i) guardZero (pack v) =
      pack (spec extraHalf i n v) := by
  induction n generalizing v with
  | zero => cases extraHalf <;> rfl
  | succ n ih =>
    have first : (program extraHalf (n+1)).run (bare i) guardZero (pack v) =
        (program extraHalf n).run (bare i) guardZero
          ((program extraHalf 1).run (bare i) guardZero (pack v)) := by
      cases extraHalf <;> rfl
    rw [first, once, ih, spec]

theorem checked (extraHalf : Bool) (i : Inputs) (n : Nat) (v : Four) :
    (program extraHalf n).eval (watch i) (some ∘ guardZero) (pack v) =
      some (pack (spec extraHalf i n v)) := by
  have ok : check (!extraHalf) 4 (program extraHalf n) = some 255 := by
    cases extraHalf <;> rfl
  rw [(Compose.safe _ (by decide) ok i (pack v) rfl).1, behavior]

def fourReply : Inputs :=
  ⟨fun _ _ _ => none, fun _ _ _ => none, fun _ => ⟨fun _ => false, fun _ => some 4⟩⟩

theorem different :
    let v := pack ⟨0,0,0,0,0⟩
    (requested 1).run (bare fourReply) guardZero v = ⟨[66,0,7,0],1⟩ ∧
    (fallback 1).run (bare fourReply) guardZero v = ⟨[65,0,7,0],1⟩ := by decide

end PhaseZero.PacketTrial

namespace PhaseZero.PacketTrial.Review
open Compose

/-- A reviewer used a primitive the prompt did not describe. The inner
    arithmetic branch examines parity. Each path preserves the discarded
    low bits in its choice of leaf. No range is supplied by the callee. -/
def lookupByte : Nat → Nat → Nat → Block Numbers.Op
  | 0, _, acc => .one (.add (acc+64).toUInt8)
  | n+1, step, acc => .branch
    (.seq (.one .half) (lookupByte n (2*step) acc))
    (.seq (.one .half) (lookupByte n (2*step) (acc+step)))

def tree (n : Nat) : Block Stage :=
  .repeat n (.seq (.one (.split 2 collect))
    (.seq (.one (.call listen)) (.one (.math (lookupByte 7 1 0)))))

theorem accepted (n : Nat) : check false 4 (tree n) = some 255 := by rfl

set_option maxHeartbeats 4000000 in
theorem exactLookup : ∀ v : Fin 128,
    Numbers.execute (lookupByte 7 1 0) v.val.toUInt8 = .ok (v.val.toUInt8+64) := by
  decide +kernel

theorem nodes : (lookupByte 7 1 0).nodes = 763 := by decide

/-- Connect the finite truth table to all call inputs and loop counts. -/
theorem same (n : Nat) (i : Inputs) (p : Packet) :
    (tree n).run (bare i) guardZero p = (requested n).run (bare i) guardZero p := by
  let pre (z : Packet) := bare i (.split 2 collect) z
  let post (z : Packet) := bare i (.call listen) (pre z)
  have one (z : Packet) :
      bare i (.math (lookupByte 7 1 0)) (post z) =
        bare i (.math (.one (.add 64))) (post z) := by
    have small : (post z).head.toNat < 128 := by
      have cap := returns (i.query (pre z).sample) listen .listen {byte := (pre z).head}
      change _ ≤ 127 at cap
      cases h : (pre z).bytes with
      | nil => simp [post, bare, Packet.patch, Packet.head, h]
      | cons x xs =>
        simp only [post, bare, Packet.patch, Packet.head, h, List.set_cons_zero,
          List.headD_cons] at cap ⊢
        exact Nat.lt_succ_of_le cap
    have answer := exactLookup ⟨_,small⟩
    simp only [Nat.toUInt8, UInt8.ofNat_toNat] at answer
    simp only [bare, answer]
    rfl
  induction n generalizing p with
  | zero => rfl
  | succ n ih =>
    change (tree n).run (bare i) guardZero (bare i (.math (lookupByte 7 1 0)) (post p)) =
      (requested n).run (bare i) guardZero (bare i (.math (.one (.add 64))) (post p))
    rw [one, ih]

example : check true 0 (.one (.call listen)) = none := by rfl

end PhaseZero.PacketTrial.Review
