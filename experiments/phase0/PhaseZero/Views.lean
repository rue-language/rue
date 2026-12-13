import PhaseZero.Storage

/-!
One allocation, with an optional producer and a collection of live read
dependencies. Observe each byte relative to each retained range, which
writes are permitted, and the ability to reuse the address. Closing the
producer discards only the cursor. A client storing a handle keeps a
corresponding grant in this context. Serial numbers are fresh logical
names, not secrets. The book represents one *whole* permission context.
It is supplied to the checker, never constructed by an untrusted client.

Compare two promises. A span alone may be resolved under a current owner
and can observe later writes. A lease additionally promises stable reads.
We check a straight-line trace of known ranges. Runtime data are separate.
-/
namespace PhaseZero.Views
open Storage (Ptr)

structure Span where
  origin : Ptr
  start : Nat
  width : Nat
  deriving Repr, DecidableEq

structure Lease where
  serial : Nat
  span : Span
  deriving Repr, DecidableEq

structure Book where
  origin : Ptr
  size : Nat
  cursor : Option Nat
  next : Nat
  live : List Lease
  deriving Repr, DecidableEq

def initial (p : Ptr) (size : Nat) : Book := ⟨p, size, some 0, 0, []⟩

abbrev Bytes := List UInt8

/-- A caller must supply the owner, represented by its *actual* identity
and bytes. Guessing that identity is no substitute for access to them. -/
def resolve (owner : Ptr) (data : Bytes) (s : Span) (i : Nat) : Option UInt8 :=
  if s.origin = owner ∧ s.start + s.width ≤ data.length ∧ i < s.width then
    data[s.start + i]?
  else none

def read (b : Book) (data : Bytes) (l : Lease) (i : Nat) : Option UInt8 :=
  if l ∈ b.live then resolve b.origin data l.span i else none

inductive Op where
  | take (n : Nat)
  | dup (l : Lease)
  | drop (l : Lease)
  | close
  | write (atIndex : Nat) (x : UInt8)
  | recycle (data : Bytes)
  deriving Repr

def apart (i : Nat) (l : Lease) : Bool :=
  decide (i < l.span.start ∨ l.span.start + l.span.width ≤ i)

def issue (b : Book) (s : Span) (cursor : Option Nat) : Book :=
  {b with cursor, next := b.next + 1, live := ⟨b.next, s⟩ :: b.live}

def step (b : Book) : Op → Option Book
  | .take n => do
    let k ← b.cursor
    if k + n ≤ b.size then
      some (issue b ⟨b.origin, k, n⟩ (some (k+n)))
    else none
  | .dup l => if l ∈ b.live then some (issue b l.span b.cursor) else none
  | .drop l =>
    if l ∈ b.live then some {b with live := b.live.filter (fun v => decide (v ≠ l))}
    else none
  | .close => if b.cursor.isSome then some {b with cursor := none} else none
  | .write i _ => if i < b.size ∧ b.live.all (apart i) then some b else none
  | .recycle data =>
    if b.cursor = none ∧ b.live = [] then
      some {b with origin := ⟨b.origin.address, b.origin.generation+1⟩, size := data.length}
    else none

/-- The data path of a specialized trace. No ticket, generation or scan.
List indexing and set still have Lean's ordinary bounds behavior. -/
def bare (data : Bytes) : Op → Bytes
  | .write i x => data.set i x
  | .recycle fresh => fresh
  | _ => data

def check : Book → List Op → Option Book
  | b, [] => some b
  | b, a :: as => (step b a).bind (fun c => check c as)

def run (data : Bytes) (ops : List Op) : Bytes := ops.foldl bare data

structure Valid (b : Book) (data : Bytes) : Prop where
  size : data.length = b.size
  keys : ∀ l ∈ b.live, l.serial < b.next ∧
    l.span.origin = b.origin ∧ l.span.start + l.span.width ≤ b.size
  distinct : b.live.Nodup

theorem start (p : Ptr) (data : Bytes) : Valid (initial p data.length) data :=
  ⟨rfl, by simp [initial], by simp [initial]⟩

/-- An older surviving key was present before the transition. For that
key the bytes agree. This direction also excludes resurrection. -/
structure Extends (b c : Book) (d e : Bytes) : Prop where
  valid : Valid c e
  mono : b.next ≤ c.next
  older : ∀ l ∈ c.live, l.serial < b.next →
    l ∈ b.live ∧ ∀ i < l.span.width, e[l.span.start + i]? = d[l.span.start + i]?

private theorem issued {b : Book} {d : Bytes} (h : Valid b d)
    (s : Span) (k : Option Nat) (id : s.origin = b.origin)
    (bound : s.start + s.width ≤ b.size) : Extends b (issue b s k) d d := by
  refine ⟨⟨h.size, ?_, ?_⟩, Nat.le_succ _, ?_⟩
  · intro l mem
    rcases List.mem_cons.mp mem with rfl | old
    · exact ⟨Nat.lt_succ_self _, id, bound⟩
    · obtain ⟨lt, ok⟩ := h.keys l old
      exact ⟨Nat.lt_succ_of_lt lt, ok⟩
  · refine List.nodup_cons.mpr ⟨fun mem => ?_, h.distinct⟩
    exact (Nat.lt_irrefl _) (h.keys _ mem).1
  · intro l mem lt
    rcases List.mem_cons.mp mem with rfl | old
    · exact absurd lt (Nat.lt_irrefl _)
    · exact ⟨old, fun _ _ => rfl⟩

theorem preserve {b c : Book} {d : Bytes} (h : Valid b d) (a : Op)
    (ok : step b a = some c) : Extends b c d (bare d a) := by
  cases a with
  | take n =>
    cases cur : b.cursor <;> simp [step, cur] at ok
    obtain ⟨bound, rfl⟩ := ok
    exact issued h _ _ rfl bound
  | dup l =>
    simp [step] at ok
    obtain ⟨mem, rfl⟩ := ok
    exact issued h _ _ (h.keys l mem).2.1 (h.keys l mem).2.2
  | drop l =>
    simp [step] at ok
    obtain ⟨_, rfl⟩ := ok
    exact ⟨⟨h.size, fun k mem => h.keys k (List.mem_filter.mp mem).1,
      List.Pairwise.filter _ h.distinct⟩,
      Nat.le_refl _, fun _ mem _ => ⟨(List.mem_filter.mp mem).1, fun _ _ => rfl⟩⟩
  | close =>
    simp [step] at ok
    obtain ⟨_, rfl⟩ := ok
    exact ⟨⟨h.size, h.keys, h.distinct⟩, Nat.le_refl _, fun _ mem _ => ⟨mem, fun _ _ => rfl⟩⟩
  | write j v =>
    simp [step, List.all_eq_true] at ok
    obtain ⟨⟨_, all⟩, rfl⟩ := ok
    refine ⟨⟨by simp [bare, h.size], h.keys, h.distinct⟩, Nat.le_refl _, fun l mem _ => ⟨mem, ?_⟩⟩
    intro i hi
    have disjoint := all l mem
    simp only [apart, decide_eq_true_eq] at disjoint
    exact List.getElem?_set_ne (by omega)
  | recycle fresh =>
    simp [step] at ok
    obtain ⟨⟨_, empty⟩, rfl⟩ := ok
    refine ⟨⟨rfl, ?_, h.distinct⟩, Nat.le_refl _, ?_⟩ <;> simp [empty]

theorem trace {b c : Book} {d : Bytes} (h : Valid b d) {ops : List Op}
    (ok : check b ops = some c) : Extends b c d (run d ops) := by
  induction ops generalizing b d with
  | nil =>
    cases ok
    exact ⟨h, Nat.le_refl _, fun _ mem _ => ⟨mem, fun _ _ => rfl⟩⟩
  | cons op ops ih =>
    obtain ⟨mid, left, right⟩ := Option.bind_eq_some_iff.mp ok
    have first := preserve h op left
    have rest := ih first.valid right
    refine ⟨rest.valid, Nat.le_trans first.mono rest.mono, ?_⟩
    intro l mem lt
    obtain ⟨before, eq⟩ := rest.older l mem (Nat.lt_of_lt_of_le lt first.mono)
    obtain ⟨old, same⟩ := first.older l before lt
    exact ⟨old, fun i hi => (eq i hi).trans (same i hi)⟩

/-- A retained grant supplies total in-range access and needs only a
relative data lookup. This promises an actual byte, not equality of failures. -/
theorem erase {b : Book} {d : Bytes} (h : Valid b d) {l : Lease}
    (mem : l ∈ b.live) {i : Nat} (hi : i < l.span.width) :
    ∃ x, read b d l i = some x ∧ d[l.span.start + i]? = some x := by
  obtain ⟨_, id, bound⟩ := h.keys l mem
  rw [← h.size] at bound
  have inRange : l.span.start + i < d.length := by omega
  refine ⟨d[l.span.start + i], ?_, List.getElem?_eq_getElem inRange⟩
  simp [read, mem, resolve, id, bound, hi, inRange]

theorem stable {b c : Book} {d : Bytes} (h : Valid b d) {ops : List Op}
    (ok : check b ops = some c) {l : Lease} (before : l ∈ b.live)
    (after : l ∈ c.live) {i : Nat} (hi : i < l.span.width) :
    ∃ x, read b d l i = some x ∧ read c (run d ops) l i = some x := by
  have t := trace h ok
  obtain ⟨x, r, e⟩ := erase h before hi
  obtain ⟨y, r', e'⟩ := erase t.valid after hi
  rw [(t.older l after (h.keys l before).1).2 i hi, e] at e'
  cases e'
  exact ⟨_, r, r'⟩

theorem retired {b c : Book} {d : Bytes} (h : Valid b d) {ops : List Op}
    (ok : check b ops = some c) {l : Lease} (old : l.serial < b.next)
    (absent : l ∉ b.live) : l ∉ c.live :=
  fun mem => absent ((trace h ok).older l mem old).1

end PhaseZero.Views

namespace PhaseZero.Views

/-- Different authorities on exactly the same memory can end separately. -/
theorem independent {b : Book} {l : Lease} (h : l ∈ b.live) (fresh : l.serial < b.next) :
    ∃ c, check b [.dup l, .drop l] = some c ∧
      l ∉ c.live ∧ (⟨b.next, l.span⟩ : Lease) ∈ c.live := by
  have ne : (⟨b.next, l.span⟩ : Lease) ≠ l :=
    fun e => (Nat.ne_of_lt fresh) (congrArg Lease.serial e.symm)
  simp [check, step, h, issue, ne, Ne.symm ne]

/-- The same allocation identity and valid bounds are insufficient for
stability under a write. The owner still has a well-formed, revocable span. -/
theorem changed (p : Storage.Ptr) (x y : UInt8) (tail : Bytes) :
    let s : Span := ⟨p,0,1⟩
    resolve p (x :: tail) s 0 = some x ∧
    resolve p (bare (x :: tail) (.write 0 y)) s 0 = some y ∧
    resolve ⟨p.address, p.generation + 1⟩ (y :: tail) s 0 = none := by
  cases p
  simp [resolve, bare]

namespace Example
def p : Storage.Ptr := ⟨4,0⟩
def data : Bytes := [10,20,30,40]
def a : Lease := ⟨0,⟨p,0,2⟩⟩
def b : Lease := ⟨1,a.span⟩
def t : Lease := ⟨2,⟨p,2,1⟩⟩
def hold : List Op := [.take 2, .dup a, .take 1, .close, .drop t, .drop a, .write 2 99]
def free : List Op := [.drop b, .write 1 55, .recycle [7,8,9,10]]
def book := initial p data.length
def observe (ops : List Op) (l : Lease) :=
  (check book ops).bind (fun c => read c (run data ops) l 1)

theorem client :
    observe hold b = some 20 ∧ observe hold a = none ∧
    run data hold = [10,20,99,40] ∧
    check book (hold ++ [.write 1 55]) = none ∧
    check book (hold ++ [.recycle []]) = none ∧
    (check book (hold ++ free)).isSome = true ∧ observe (hold ++ free) b = none ∧
    resolve ⟨4,1⟩ (run data (hold ++ free)) b.span 1 = none ∧
    (run data (hold ++ free))[1]? = some 8 := by decide

theorem invalid :
    check book [.take 5] = none ∧
    check book [.take 2, .drop a, .dup a] = none ∧
    check book [.take 2, .drop a, .drop a] = none ∧
    check book [.take 2, .write 0 99] = none ∧
    check book [.close, .take 0] = none ∧
    read book data a 0 = none ∧
    resolve p data a.span 0 = some 10 ∧
    resolve p (bare data (.write 0 99)) a.span 0 = some 99 := by decide

end Example
end PhaseZero.Views
