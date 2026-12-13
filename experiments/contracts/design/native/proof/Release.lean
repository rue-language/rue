import Pages

/-! Block semantics of drop_buffer for the installed Track and Attack types.
The register stack, MAP_COUNT word, and the output sink are separate from
the heap. Normal returns require successful syscalls. A release records its
actual munmap arguments and the ID sent to the decimal writer. Each callback
sees the memory left by previous decrements and page removals. -/
namespace Kernel.Buffer.Release
open Shift X86

def pc := 0x3da6
def trackPC := 0x1069
def callback := Layout.base + trackPC
def trackCode : Bytes :=
  [0x53,0x48,0x89,0xfb,0x48,0x8d,0xbb,16,0,0,0] ++
  Score.rel [0xe8] (trackPC+11) pc ++ [0x5b,0xc3]

def code : Bytes :=
  [0x53,0x41,0x54,0x48,0x83,0xec,8,0x48,0x8b,0x1f, -- RBX = [RDI]
   0x48,0x83,0x7b,24,0,0x74,26,                     -- no callback
   0x48,0x83,0x3b,0,0x74,20,0x48,0xff,0x0b,         -- zero length or DEC
   0x48,0x8b,0x3b,0x48,0x0f,0xaf,0x7b,16,
   0x48,0x03,0x7b,32,0xff,0x53,24,0xeb,0xe6,       -- CALL last live slot, repeat
   0x4c,0x8b,0x63,40,0x48,0x8b,0x73,8,              -- save ID and load CAP
   0x48,0x85,0xf6,0x74,14,0x48,0x0f,0xaf,0x73,16,
   0x48,0x8b,0x7b,32] ++
  Score.rel [0xe8] 0x3de7 Pages.pc ++
  [0x48,0x89,0xdf,0xbe,48,0,0,0] ++ Score.rel [0xe8] 0x3df4 Pages.pc ++
  [0x49,0x83,0xfc,0xff,0x74,25,                     -- host sentinel skips logging
   0xbf,2,0,0,0,0x4c,0x89,0xe6] ++
  Score.rel [0x48,0x8d,0x15] 0x3e07 0x3fdc ++
  [0xb9,5,0,0,0] ++ Score.rel [0xe8] 0x3e13 0x3ef5 ++
  [0x48,0x83,0xc4,8,0x41,0x5c,0x5b,0xc3]

def checks (image : Bytes) : Bool :=
  Pages.checks image && decide ((image.drop pc).take 122 = code ∧
    (image.drop trackPC).take 18 = trackCode ∧
    (image.drop 0x3fdc).take 5 = [100,114,111,112,32])

structure Event where
  requests : List Pages.Request
  id : Nat
  deriving Repr, DecidableEq

def log (es : List Event) : List Nat :=
  (es.filter (fun e => e.id != modulus-1)).map Event.id

def storage (m : Memory) (p : Nat) : Option Event := do
  let id ← load m (p+40)
  let cap ← load m (p+8)
  if cap = 0 then return ⟨[(p,48)], id⟩
  let width ← load m (p+16)
  let base ← load m (p+32)
  return ⟨[(base, (cap * width) % modulus), (p,48)], id⟩

def leaf (m : Memory) (slot : Nat) : Option Event := do
  let p ← load m (slot+16)
  if (← load m (p+24)) != 0 then none else storage m p

def last (m : Memory) (p len : Nat) : Option (Memory × Event) := do
  let n := store m p (len-1)
  let i ← load n p
  let stride ← load n (p+16)
  let base ← load n (p+32)
  if (← load n (p+24)) != callback then none else
    let e ← leaf n ((base + (i * stride) % modulus) % modulus)
    return (e.requests.foldl Pages.unmap n,e)

/-- Fuel bounds the number of callback invocations. A nonempty buffer
with no destructor jumps straight to storage in the leaf routine. -/
def children (m : Memory) (p : Nat) : Nat → Option (List Event)
  | 0 => do
    if (← load m p) != 0 then none else return [← storage m p]
  | fuel+1 => do
    let len ← load m p
    if len = 0 then return [← storage m p]
    let (n,e) ← last m p len
    return e :: (← children n p fuel)

/-- Argument slot in a separate caller frame, after MOV RBX,[RDI].
Restrict dispatch to the generated Track callback at this concrete address. -/
def walk (image : Bytes) (m : Memory) (p fuel : Nat) : Option (List Event) := do
  guard (checks image)
  if (← load m (p+24)) != callback then none else children m p fuel

/-- Replay all successful unmaps against the initial heap to expose its
final page map and the global counter. The intervening LEN writes are
inside the descriptor that is unmapped last. -/
def destroy (image : Bytes) (m : Memory) (p fuel maps : Nat) :
    Option (Memory × Nat × List Event) := do
  let es ← walk image m p fuel
  let (n,count) ← Pages.run image m maps (es.flatMap Event.requests)
  return (n,count,es)

def ranges (d : Desc) : List Pages.Request :=
  if d.cap = 0 then [(d.ptr,48)] else [(d.data,d.size),(d.ptr,48)]

def event (ids : Nat → Nat) (d : Desc) : Event := ⟨ranges d,ids d.ptr⟩
def order (d : Desc) (xs : List Track) := (xs.reverse.map Track.notes) ++ [d]
def events (ids : Nat → Nat) (d : Desc) (xs : List Track) := (order d xs).map (event ids)
def requests (d : Desc) (xs : List Track) := (order d xs).flatMap ranges

structure Header (m : Memory) (ids : Nat → Nat) (d : Desc) (fn : Nat) : Prop where
  drop : load m (d.ptr+24) = some fn
  id : load m (d.ptr+40) = some (ids d.ptr)
  user : ids d.ptr ≠ modulus-1
  aligned : d.ptr % 4096 = 0
  data : d.cap ≠ 0 → d.data % 4096 = 0

structure Ready (m : Memory) (ids : Nat → Nat) (d : Desc) (xs : List Track) : Prop where
  queue : Queue m d xs
  root : Header m ids d callback
  leaves : ∀ t ∈ xs, Header m ids t.notes 0

theorem storage_ok {m ids d fn} (v : Valid m d) (h : Header m ids d fn) :
    storage m d.ptr = some (event ids d) := by
  have size : d.cap*d.width < modulus := Nat.lt_of_le_of_lt (Nat.le_add_left _ _) v.room
  by_cases zero : d.cap = 0
  · simp [storage,h.id,v.cap,zero,event,ranges]
  · simp [storage,h.id,v.cap,zero,v.width,v.data,Nat.mod_eq_of_lt size,event,ranges,Desc.size]

theorem good {m ids d fn} (v : Valid m d) (h : Header m ids d fn) :
    ∀ r ∈ ranges d, Pages.Good r := by
  have p : Pages.Good (d.ptr,48) := ⟨h.aligned,by simp,v.bound⟩
  by_cases zero : d.cap = 0
  · simpa [ranges,zero]
  · have b : Pages.Good (d.data,d.size) :=
      ⟨h.data zero,Nat.mul_pos (Nat.pos_of_ne_zero zero) v.positive,v.room⟩
    simp [ranges,zero,p,b]

theorem part {r : Pages.Request} {d : Desc} (h : r ∈ ranges d)
    (a : Nat) (lo : r.1 ≤ a) (hi : a < r.1+r.2) : inside d a := by
  unfold ranges at h
  split at h
  · simp only [List.mem_singleton] at h; subst r; exact .inl ⟨lo,hi⟩
  · simp at h
    rcases h with rfl | rfl
    · exact .inr ⟨lo,hi⟩
    · exact .inl ⟨lo,hi⟩

theorem unrounded {d : Desc} {a : Nat} (h : inside d a) :
    ∃ r ∈ ranges d, r.1 ≤ a ∧ a < r.1 + r.2 := by
  rcases h with h | h
  · exact ⟨(d.ptr,48),by unfold ranges; split <;> simp,h⟩
  · have cap : d.cap ≠ 0 := by
      intro z
      simp [Desc.size,z] at h
      omega
    exact ⟨(d.data,d.size),by simp [ranges,cap],h⟩

theorem apart {d e : Desc} (sep : Separate d e) {r s : Pages.Request}
    (hr : r ∈ ranges d) (hs : s ∈ ranges e) (gr : Pages.Good r) (gs : Pages.Good s) :
    Apart r.1 r.2 s.1 s.2 := by
  have x := gr.2.1
  have y := gs.2.1
  unfold Apart
  by_cases dis : r.1+r.2 ≤ s.1 ∨ s.1+s.2 ≤ r.1
  · exact dis
  exact (sep (max r.1 s.1) (part hr _ (by omega) (by omega)) (part hs _ (by omega) (by omega))).elim

theorem untouched {m ids d e fn other a}
    (v : Valid m d) (h : Header m ids d fn) (w : Valid m e) (g : Header m ids e other)
    (sep : Separate d e) (live : inside e a) :
    ∀ r ∈ ranges d, ¬Pages.covers r a := by
  obtain ⟨s,hs,lo,hi⟩ := unrounded live
  intro r hr
  have gr := good v h r hr
  have gs := good w g s hs
  exact Pages.disjoint gr gs.1 (apart sep hr hs gr gs) lo hi

end Kernel.Buffer.Release
