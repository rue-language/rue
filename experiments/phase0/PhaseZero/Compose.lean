import PhaseZero.Split
import PhaseZero.Calls
import PhaseZero.Numbers

/-!
Compose three independently checked fragments inside an outer block.
A split job uses a nonempty packet delegated as a whole. A nested call
uses its first byte, with its own private stop handler and request stream.
Arithmetic commits a sample and advances the stream index. Observations at
this boundary are final packet contents and commit count. The call and split
monitors still reject invalid internal transitions. The smaller execution
carries neither monitors nor a dynamic range check.
-/
namespace PhaseZero.Compose
open Split

/-- Simple return summaries, computed once on a finite definition tree.
    A caller sees an upper bound independent of the argument. -/
def bound : Calls.Cmd → Nat
  | .op (.put x) => x.toNat
  | .op (.div d) => 255 / d.toNat
  | .seq _ r | .handle _ r | .call _ r => bound r
  | .ask y n => max (bound y) (bound n)
  | _ => 255

private theorem byte (x : UInt8) : x.toNat ≤ 255 := Nat.le_of_lt_succ x.toNat_lt

theorem returns (e : Env) (c : Calls.Cmd) (h : Calls.Policy) (v : Result) :
    (Calls.erased e c h v).byte.toNat ≤ bound c := by
  induction c generalizing h v with
  | op a =>
    cases a with
    | div d =>
      simp only [Calls.erased, exec, bound, UInt8.toNat_div]
      exact Nat.div_le_div_right (byte v.byte)
    | put x => exact Nat.le_refl _
    | _ => exact byte _
  | seq _ _ _ ir => exact ir h _
  | ask _ _ iy ino =>
    simp only [Calls.erased, bound]
    split
    · exact Nat.le_trans (iy h v) (Nat.le_max_left ..)
    · exact Nat.le_trans (ino h v) (Nat.le_max_right ..)
  | call _ _ ih => exact ih h v
  | handle policy _ ih => exact ih policy v
  | _ => exact byte _

inductive Stage where
  | split (cut : Nat) (actions : Script)
  | call (body : Calls.Cmd)
  | math (body : Block Numbers.Op)
  deriving Repr

structure Packet where
  bytes : Bytes
  sample : Nat := 0
  deriving Repr, DecidableEq

def Packet.head (p : Packet) : UInt8 := p.bytes.headD 0
def Packet.patch (p : Packet) (x : UInt8) (finish : Bool) : Packet :=
  ⟨p.bytes.set 0 x, p.sample + finish.toNat⟩

structure Inputs where
  leftPort : Nat → Device
  rightPort : Nat → Device
  query : Nat → Env

/-- In the baseline every stage boundary forgets every numeric fact.
    The refined checker exports one proven natural number per call. -/
def transfer (precise : Bool) (width : Nat) : Stage → Nat → Option Nat
  | .split k xs, _ => if acceptsAt k width xs then some 255 else none
  | .call c, _ =>
    if Calls.acceptsClosed c then some (if precise then bound c else 255) else none
  | .math b, s => if (Numbers.check b s).isSome then some 255 else none

def check (precise : Bool) (width : Nat) (b : Block Stage) :=
  if 0 < width then b.analyze Numbers.join (fun _ => true) (transfer precise width) 255
  else none

def cell : Storage.Ptr := ⟨0,0⟩

def watch (i : Inputs) (a : Stage) (p : Packet) : Option Packet := do
  let n := p.sample
  match a with
  | .split k xs =>
    let out ← schedule k xs (i.leftPort n) (i.rightPort n) p.bytes
    return ⟨out,n⟩
  | .call c =>
    let m ← Calls.direct cell (i.query n) c none some
      (realize cell Storage.empty entry {byte := p.head})
    let x ← Storage.read m.heap cell
    return p.patch x false
  | .math b =>
    let .ok x ← Numbers.monitor b p.head.toNat | none
    return p.patch x.toUInt8 true

def bare (i : Inputs) (a : Stage) (p : Packet) : Packet :=
  let n := p.sample
  match a with
  | .split k xs => ⟨output k xs (i.leftPort n) (i.rightPort n) p.bytes,n⟩
  | .call c => p.patch (Calls.erased (i.query n) c .listen {byte := p.head}).byte false
  | .math b =>
    match Numbers.execute b p.head with
    | .ok x => p.patch x true
    | .overflow => p -- unreachable on the accepted infallible path

def Fits (n s : Nat) (w v : Packet) :=
  w = v ∧ v.bytes.length = n ∧ v.head.toNat ≤ s

def guardZero (p : Packet) : Bool := p.head == 0

private theorem patched (p : Packet) (x : UInt8) (finish : Bool)
    (pos : 0 < p.bytes.length) : (p.patch x finish).head = x := by
  obtain ⟨xs,_⟩ := p
  cases xs <;> simp_all [Packet.head, Packet.patch]

theorem stage (precise : Bool) {width : Nat} (pos : 0 < width) (i : Inputs) :
    Block.Local (fun _ => true) (transfer precise width) (Fits width)
      (watch i) (bare i) (some ∘ guardZero) guardZero := by
  constructor
  · rintro a s t p _ ok ⟨rfl,size,fit⟩
    refine ⟨bare i a p, ?_⟩
    cases a with
    | split k xs =>
      simp [transfer] at ok
      obtain ⟨valid,rfl⟩ := ok
      obtain ⟨ran,size'⟩ := recombine k xs (i.leftPort p.sample) (i.rightPort p.sample)
        p.bytes (by rw [size]; exact valid)
      exact ⟨by simp [watch, bare, ran], rfl, size'.trans size, byte _⟩
    | call c =>
      simp [transfer] at ok
      obtain ⟨valid,rfl⟩ := ok
      have ran := Calls.safeClosed _ valid cell Storage.empty rfl (i.query p.sample)
        {byte := p.head}
      refine ⟨?_, rfl, by simp [bare, Packet.patch, size], ?_⟩
      · simp only [watch, ran, bare]
        rfl
      · simp only [bare, patched _ _ _ (size.symm ▸ pos : 0 < p.bytes.length)]
        cases precise
        · exact byte _
        · exact returns ..
    | math b =>
      cases h : Numbers.check b s with
      | none => simp [transfer, h] at ok
      | some z =>
        simp [transfer, h] at ok
        subst t
        obtain ⟨x,exec,mon,_⟩ := Numbers.infallible b h fit
        refine ⟨?_, rfl, ?_, byte _⟩
        · simp [watch, bare, mon, exec, Nat.toUInt8]
        · simp [bare, exec, Packet.patch, size]
  · rintro s _ v _ ⟨rfl,_,_⟩
    rfl

theorem safe {precise : Bool} {width t : Nat} (b : Block Stage)
    (pos : 0 < width) (ok : check precise width b = some t)
    (i : Inputs) (p : Packet) (size : p.bytes.length = width) :
    b.eval (watch i) (some ∘ guardZero) p = some (b.run (bare i) guardZero p) ∧
    (b.run (bare i) guardZero p).bytes.length = width ∧
    (b.run (bare i) guardZero p).head.toNat ≤ t := by
  simp only [check, pos, ↓reduceIte] at ok
  have cover : Block.Covers (Fits width) Numbers.join := by
    intro l r m h w v rel
    simp [Numbers.join] at h
    subst m
    rcases rel with ⟨eq,len,hl⟩ | ⟨eq,len,hr⟩
    · exact ⟨eq,len,Nat.le_trans hl (Nat.le_max_left ..)⟩
    · exact ⟨eq,len,Nat.le_trans hr (Nat.le_max_right ..)⟩
  obtain ⟨w,ran,eq,len,fit⟩ := Block.sound (stage precise pos i) cover b ok
    (show Fits width 255 p p from ⟨rfl,size,byte _⟩)
  exact ⟨ran.trans (congrArg some eq),len,fit⟩

end PhaseZero.Compose
