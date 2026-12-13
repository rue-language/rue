import Call
import Layout

/-!
An additional, deliberately narrow block semantics for the real energy
loop. These are instruction *sequences* with scratch registers hidden.
Each operation has both its bytes and a transition on aligned frame slots.
PC-relative fields are computed from the end of the actual instruction.

Assume valid, disjoint call frames, a clear direction flag, stable memory
and the ABI for one pointer argument and a result pointer. The reader
below can fault. Borrow.lean instantiates it with byte loads through the installed at() helper and proves the representation
invariant used here.
-/
namespace Kernel.Score
open X86 Layout

structure Attack where
  tick : Fin (2^64)
  key : Fin 128
  velocity : Fin 128

def total (xs : List Attack) : Nat := (xs.map fun x => x.velocity.val).sum

structure Reader where
  len : Nat → Option Nat
  fetch : Nat → Nat → Option Attack

structure Represents (h : Reader) (p : Nat) (xs : List Attack) : Prop where
  len : h.len p = some xs.length
  fetch : ∀ i, h.fetch p i = xs[i]?

abbrev Slots := Nat → Nat
def put (f : Slots) (d x : Nat) : Slots := fun i => if i = d then x else f i

def start := 0x313c
def site := 0x336f
def atPC := 0x3d2b
def trapPC := 0x3f8e

-- All offsets are magnitudes of negative RBP-relative displacements.
def mem (op reg d : Nat) : Bytes := [0x48,op,0x85 + 8*reg] ++ le 4 (2^32 - d)
def load := mem 0x8b
def save := mem 0x89
def addr := mem 0x8d
def rel (op : Bytes) (pc dest : Nat) : Bytes :=
  op ++ le 4 (2^32 + dest - (pc + op.length + 4))

inductive Op where
  | zero (dst : Nat)
  | copy (src dst : Nat)
  | len (src dst : Nat)
  | fetch (src idx dst : Nat)
  | add (x y dst : Nat)
  | inc (dst : Nat)

def Op.bytes (pc : Nat) : Op → Bytes
  | .zero d => [0x48,0xb8] ++ le 8 0 ++ save 0 d
  | .copy s d => load 0 s ++ save 0 d
  | .len s d => load 0 s ++ [0x48,0x8b,0] ++ save 0 d
  | .fetch s i d =>
    -- RDI = descriptor, RSI = index. Move 3 ascending words from
    -- the returned pointer to RBP-d using REP MOVSQ.
    load 7 s ++ load 6 i ++ rel [0xe8] (pc+14) atPC ++ [0x48,0x89,0xc6] ++
      addr 7 d ++ [0xb9,3,0,0,0,0xf3,0x48,0xa5]
  | .add x y d =>
    -- ADD RAX,RCX followed by a near jump on carry.
    load 0 x ++ load 1 y ++ [0x48,0x01,0xc8] ++ rel [0x0f,0x82] (pc+17) trapPC ++ save 0 d
  | .inc d => mem 0xff 0 d

def Op.exec (h : Reader) (f : Slots) : Op → Option Slots
  | .zero d => some (put f d 0)
  | .copy s d => some (put f d (f s))
  | .len s d => (h.len (f s)).map (put f d)
  | .fetch s i d => do
    let a ← h.fetch (f s) (f i)
    return put (put (put f d a.tick.val) (d-8) a.key.val) (d-16) a.velocity.val
  | .add x y d =>
    if f x + f y < 2^64 then some (put f d (f x + f y)) else none
  | .inc d => some (put f d ((f d + 1) % 2^64))

def emit (pc : Nat) : List Op → Bytes
  | [] => []
  | op :: ops => let b := op.bytes pc; b ++ emit (pc+b.length) ops

def block (h : Reader) (f : Slots) : List Op → Option Slots
  | [] => some f
  | op :: ops => (op.exec h f).bind fun g => block h g ops

-- Push RBP, establish a 112-byte frame, save RDI, load the first
-- argument address from the vector at RSI, copy one descriptor handle.
def prologue : Bytes :=
  [0x55,0x48,0x89,0xe5,0x48,0x81,0xec] ++ le 4 112 ++ save 7 8 ++
  [0x49,0x89,0xf0,0x49,0x8b,0xb0,0,0,0,0] ++ addr 7 16 ++ [0x48,0xa5]

def init : List Op :=
  [.zero 24, .copy 24 32, .zero 40, .len 16 48, .copy 48 104, .copy 40 56]

-- Runtime returns a pointer to an Attack. Its third word is at -80+16.
def body : List Op :=
  [.fetch 16 56 80, .copy 64 88, .add 32 88 96, .copy 96 32, .inc 56]

def headPC := start + prologue.length + (emit (start+prologue.length) init).length
def stepPC := headPC + 23
def backPC := stepPC + (emit stepPC body).length
def exitPC := backPC + 5

-- The only branch out of the loop is JAE after CMP RAX,RCX (or a trap).
def guardCode (x y : Nat) :=
  load 0 x ++ load 1 y ++ [0x48,0x39,0xc8] ++ rel [0x0f,0x83] (headPC+17) exitPC

-- Copy the word to the result pointer, LEAVE, RET.
def finish (src : Nat) := load 7 8 ++ addr 6 src ++ [0x48,0xa5,0xc9,0xc3]
def testIndex := 56
def testLimit := 104
def resultSlot := 32
def code : Bytes :=
  prologue ++ emit (start+prologue.length) init ++ guardCode testIndex testLimit ++
  emit stepPC body ++ rel [0xe9] backPC headPC ++ finish resultSlot

set_option maxRecDepth 16384
set_option maxHeartbeats 2000000

theorem offsets : headPC = 0x31be ∧ stepPC = 0x31d5 ∧ backPC = 0x323b ∧
    exitPC = 0x3240 ∧ start + code.length = 0x3252 := by decide

def loop (h : Reader) : Nat → Slots → Option Nat
  | 0, _ => none
  | fuel+1, f =>
    if f testIndex ≥ f testLimit then some (f resultSlot)
    else (block h f body).bind fun g => loop h fuel g

def energy (h : Reader) (p : Nat) (scratch : Slots) : Option Nat := do
  let f ← block h (put scratch 16 p) init
  loop h (f 104+1) f

theorem reduce_body (h : Reader) (f : Slots) (a : Attack)
    (read : h.fetch (f 16) (f 56) = some a)
    (safe : f 32 + a.velocity.val < 2^64) (next : f 56 + 1 < 2^64) :
    ∃ g, block h f body = some g ∧ g 16 = f 16 ∧ g 104 = f 104 ∧
      g 56 = f 56 + 1 ∧ g 32 = f 32 + a.velocity.val := by
  simp [body, block, Op.exec, read, put, safe, Nat.mod_eq_of_lt next, Option.bind_eq_bind]

theorem sum_loop (h : Reader) (f : Slots) (rest : List Attack)
    (xs : List Attack) (obs : Represents h (f 16) xs) (length : xs.length = f 104) (fits : f 104 < 2^64)
    (index : f 56 ≤ f 104)
    (suffix : xs.drop (f 56) = rest)
    (bound : f 32 + total rest < 2^64) :
    loop h (rest.length+1) f = some (f 32 + total rest) := by
  induction rest generalizing f with
  | nil =>
    have e := congrArg List.length suffix
    simp [length] at e
    simp [loop, testIndex, testLimit, resultSlot, total, show f 56 ≥ f 104 by omega]
  | cons a more ih =>
    have e := congrArg List.length suffix
    simp [length] at e
    have r : xs[f 56]? = some a := by
      have z := congrArg (fun ys => ys[0]?) suffix
      simpa using z
    have tail : xs.drop (f 56 + 1) = more := by
      rw [← List.drop_drop, suffix]
      rfl
    have eq : total (a::more) = a.velocity.val + total more := by simp [total]
    rw [eq] at bound ⊢
    obtain ⟨g,op,hp,hn,hi,hs⟩ := reduce_body h f a ((obs.fetch _).trans r) (by omega) (by omega)
    rw [loop, if_neg (by unfold testIndex testLimit; omega), op, Option.bind_some]
    have proof := ih g (by rw [hp]; exact obs) (by rw [hn, length]) (by omega) (by omega)
      (by rw [hi, tail]) (by omega)
    simpa only [List.length_cons, hs, Nat.add_assoc] using proof

theorem energy_sum (h : Reader) (p : Nat) (scratch : Slots)
    {xs : List Attack} (obs : Represents h p xs) (len : xs.length < 2^64) (sum : total xs < 2^64) :
    energy h p scratch = some (total xs) := by
  let f := put (put (put (put (put (put (put scratch 16 p) 24 0) 32 0) 40 0)
    48 xs.length) 104 xs.length) 56 0
  have i : block h (put scratch 16 p) init = some f := by
    simp [init, block, Op.exec, put, obs.len, f]
  have result := sum_loop h f xs xs (by change Represents h p xs; exact obs) rfl len
    (Nat.zero_le _) rfl (by simpa [f,put] using sum)
  simpa [energy, i, show f 32 = 0 by rfl, show f 104 = xs.length by rfl] using result

/-- Any decoded track with at most 8192 attacks trivially fits. This
does not rely on proving the decoder respects the file size limit. -/
theorem sum_bound (xs : List Attack) : total xs ≤ 127 * xs.length := by
  induction xs with
  | nil => exact Nat.le_refl _
  | cons a xs ih =>
    have eq : total (a::xs) = a.velocity.val + total xs := by simp [total]
    rw [eq, List.length_cons]
    have := a.velocity.isLt
    omega

-- In the enclosing loop the descriptor is the last field of Track.
-- Pass its address via the outgoing argument vector on the stack.
def before : List Op := [.copy 112 136, .len 136 144, .copy 144 152, .copy 112 160]
def after : List Op := [.copy 168 176]
def argument := 160
def destination := 168
def prepare := emit site before
def setup := addr 0 argument ++ [0x48,0x89,0x84,0x24,0,0,0,0,0x48,0x89,0xe6] ++ addr 7 destination
def callPC := site + prepare.length + setup.length
def caller := prepare ++ setup ++ rel [0xe8] callPC start ++ emit (callPC+5) after

theorem linked : callPC = 0x33c3 ∧ site + caller.length = Call.midiPC := by decide

def matchesScore (image : Bytes) : Bool :=
  decide ((image.drop start).take code.length = code ∧
    (image.drop site).take caller.length = caller)

def prep (h : Reader) (f scratch : Slots) : Option Slots := do
  let args ← block h f before
  let n ← energy h (args argument) scratch
  block h (put args destination n) after

def frame (f : Slots) : Call.Frame := fun i => Fin.ofNat (2^64) (f i)

def runAt (h : Reader) (f : Call.Frame) (scratch : Slots) (s : State)
    (image : Bytes) : Option (Nat × Call.Frame) := do
  if !matchesScore image then none
  let g ← prep h (fun i => (f i).val) scratch
  Call.invoke Call.midiPC ((image.drop Call.midiPC).take 40) image
    (frame g) Examples.rankBytes.length s

theorem prepares (h : Reader) (f scratch : Slots) {xs : List Attack}
    (obs : Represents h (f 112) xs) (limit : xs.length ≤ 8192) :
    ∃ g, prep h f scratch = some g ∧ g 152 = xs.length ∧
      g 176 = total xs ∧ g 48 = f 48 ∧ g 64 = f 64 := by
  have n := sum_bound xs
  have e := energy_sum h (f 112) scratch obs (by omega) (by omega)
  simp [prep, before, after, block, Op.exec, put, argument, destination, obs.len, e]

/-- Start with a descriptor at RBP-112 and two incumbent words.
The sequence loads the length, sums the third field of every record,
and stores the strict lexicographic comparison in the caller's frame. -/
theorem decision {image : Bytes} (ok : matchesScore image = true)
    (rank : Call.matchesMidi image = true) (h : Reader) (f : Call.Frame)
    (scratch : Slots) (s : State) {xs : List Attack} (obs : Represents h (f 112).val xs)
    (limit : xs.length ≤ 8192) :
    ∃ out, runAt h f scratch s image = some (Call.midiPC + 40, out) ∧
      (out 184).val = Examples.wins xs.length
        (total xs) (f 48).val (f 64).val ∧
      out 48 = f 48 ∧ out 64 = f 64 := by
  obtain ⟨g, prepared, a,b,c,d⟩ := prepares h (fun i => (f i).val) scratch obs limit
  have t := sum_bound xs
  have small : total xs < 2^64 := by omega
  have short : xs.length < 2^64 := by omega
  have same48 : frame g 48 = f 48 := by simp [frame,c]
  have same64 : frame g 64 = f 64 := by simp [frame,d]
  have cnt : (frame g 152).val = xs.length := by
    simp [frame,a,Fin.ofNat,Nat.mod_eq_of_lt short]
  have sum : (frame g 176).val = total xs := by
    simp [frame,b,Fin.ofNat,Nat.mod_eq_of_lt small]
  simp only [runAt, ok, Bool.not_true, Bool.false_eq_true, ↓reduceIte,
    prepared, Option.bind_eq_bind, Option.bind_some, Call.audition rank, cnt, sum, same48, same64]
  simp [Call.write, same48, same64, Fin.ofNat, Examples.wins]
  split <;> decide

end Kernel.Score
