import Collections

/-!
Bounds in `no_panic` functions. Both traversals have a fixed trip count
measured immediately before entering the loop. Recognize this from the
instructions. A user-supplied "safe" bit on an index would be insufficient.

Assumes distinct local definitions and the ownership judgment (in
particular, borrowed aliases cannot resize an owner or survive a write
to their root on a loop back edge). Calls have no mutable borrows. A
transfer that ends the lifetime of a traversed owner cannot continue
around the loop. The checks here forbid direct changes of the length or
index operands, including in nested loops, branches and match arms.
-/
namespace RueDerive
open RueMachine

namespace Indices

/-- Remember at most the previous two instructions, in this block only.
No intervening write can stale a saved length before the loop starts. -/
inductive Header where
  | none
  | zero (z : String)
  | ready (z n x : String)

def remember (h : Header) : Instr → Header
  | .lit z 0 => .zero z
  | .len n x => match h with
    | .zero z => .ready z n x
    | _ => .none
  | _ => .none

inductive Access where
  | read
  | remove

/-- Compare the exact source and index slots. A consuming loop visits
the front of the shrinking buffer, never its increasing loop counter. -/
def access (x i z : String) : Instr → Option (Access × String)
  | .read d y k => if x == y && i == k then some (.read, d) else none
  | .remove d y k => if x == y && z == k then some (.remove, d) else none
  | _ => none

abbrev Check := Except String Unit

def writableSlot (frozen : List String) (x : String) : Check := do
  if frozen.contains x then throw s!"write to {x} invalidates no_panic traversal"

def loop (child : List String → List Instr → Check) (frozen : List String)
    (h : Header) (i lo hi : String) (body : List Instr) : Check := do
  if let .ready z n x := h then
    if lo == z && hi == n then
      if let first :: rest := body then
        if let some (kind, _) := access x i z first then
          if let .remove := kind then writableSlot frozen x
          return ← child (x :: i :: z :: n :: frozen) rest
  -- An ordinary counted loop: no access is granted by its header.
  child frozen body

def scan : Nat → List String → List Instr → Check
  | 0, _, _ => .error "index checking nesting limit"
  | depth + 1, frozen, code => do
    let mut h := Header.none
    for op in code do
      match op with
      | .scope body => scan depth frozen body
      | .branch _ yes no => scan depth frozen yes; scan depth frozen no
      | .dispatch _ arms => for (_, _, body) in arms do scan depth frozen body
      | .loop i lo hi body => loop (scan depth) frozen h i lo hi body
      | .assign x _ | .push x _ => writableSlot frozen x
      | .read _ x i | .remove _ x i | .put x i _ =>
        throw s!"unproved index {i} of {x} in no_panic"
      | .lit .. | .len .. | .new .. | .copy .. | .move .. | .pack .. | .variant ..
      | .project .. | .bin .. | .call .. | .out .. | .drop .. | .ret .. => pure ()
      h := remember h op

def indexed : Instr → Bool
  | .read .. | .remove .. | .put .. => true
  | _ => false

/-- An accepted loop with an indexed first instruction must have a
matching header and a recognized head. The checker visits every remaining
instruction with the live operands protected, and a consuming head cannot
remove from an already protected collection. -/
theorem loop_access {depth : Nat} {frozen : List String} {h : Header}
    {i lo hi : String} {op : Instr} {tail : List Instr} (head : indexed op)
    (ok : loop (scan depth) frozen h i lo hi (op :: tail) = .ok ()) :
    ∃ x kind d, h = .ready lo hi x ∧ access x i lo op = some (kind, d) ∧
      (kind = .remove → x ∉ frozen) ∧
      scan depth (x :: i :: lo :: hi :: frozen) tail = .ok () := by
  have denied : scan depth frozen (op :: tail) ≠ .ok () := by
    intro bad
    cases op <;> first | contradiction | cases depth <;> cases bad
  cases h with
  | none | zero => exact False.elim (denied ok)
  | ready z n x =>
    by_cases bounds : lo == z && hi == n
    · obtain ⟨rfl, rfl⟩ := (by simpa using bounds : lo = z ∧ hi = n)
      cases r : access x i lo op with
      | none => simp [loop, r, denied] at ok
      | some pair =>
        obtain ⟨kind, d⟩ := pair
        refine ⟨x, kind, d, rfl, r, ?_⟩
        cases kind with
        | read => exact ⟨by simp, by simpa [loop, r] using ok⟩
        | remove =>
          by_cases mem : x ∈ frozen
          · simp [loop, r, writableSlot, mem, Bind.bind, Except.bind, throw, throwThe,
              MonadExceptOf.throw] at ok
          · exact ⟨fun _ => mem, by simpa [loop, r, writableSlot, mem] using ok⟩
    · simp only [loop, bounds] at ok
      exact False.elim (denied ok)

/-! The next two theorems connect the recognized instruction to a
successful machine step at *any* live visit. They assume the loop
invariants on entry to that visit. They do not prove preservation by
arbitrary intervening code, or correctness of the compiler. -/
variable {x i z d : String} {op : Instr} {s : State} {xs : Array Value}
  {n stop id : Nat}

/-- Borrowed traversal. The collection still has the original length.
`contents` covers both an input slice and a live buffer. -/
theorem read_step (h : access x i z op = some (.read, d))
    (running : n < stop) (length : xs.size = stop)
    (source : contents x s = .ok xs s) (counter : atom i s = .ok n s)
    (p : Program) (child : Block) :
    ∃ v, xs[n]? = some v ∧ step p child op {s with fuel := s.fuel+1} =
      .ok none {s with locals := (d, ⟨v, v.affine⟩) :: erase d s.locals} := by
  cases op <;> simp [access] at h
  obtain ⟨⟨rfl, rfl⟩, rfl⟩ := h
  have atIndex := Array.getElem?_eq_getElem (xs := xs) (i := n) (by omega)
  refine ⟨_, atIndex, ?_⟩
  simp only [step, tick, save, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, get,
    getThe, MonadStateOf.get, EStateM.get, set, MonadStateOf.set, EStateM.set,
    modify, modifyGet, MonadStateOf.modifyGet, EStateM.modifyGet, source, counter, atIndex]

/-- Consuming traversal. Each visit removes the front and restores
`remaining size + number visited = original size` for the next visit. -/
theorem remove_step (h : access x i z op = some (.remove, d))
    (running : n < stop) (length : xs.size + n = stop)
    (source : s.locals.lookup x = some ⟨.buffer id xs, false⟩)
    (active : s.heap[id]? = some true) (zero : atom z s = .ok 0 s)
    (p : Program) (child : Block) :
    let rest := xs.eraseIdxIfInBounds 0
    rest.size + (n+1) = stop ∧ ∃ v, xs[0]? = some v ∧
      step p child op {s with fuel := s.fuel+1} =
        .ok none ((s.bindValue x (.buffer id rest)).bindValue d v) := by
  cases op <;> simp [access] at h
  obtain ⟨⟨rfl, rfl⟩, rfl⟩ := h
  have nonempty : 0 < xs.size := by omega
  have atIndex := Array.getElem?_eq_getElem nonempty
  refine ⟨?_, _, atIndex, ?_⟩
  · rw [← Array.length_toList, Array.toList_eraseIdxIfInBounds, List.length_eraseIdx,
        Array.length_toList, if_pos nonempty]
    omega
  · simp only [step, tick, Bind.bind, EStateM.bind, Pure.pure, EStateM.pure, get, getThe,
      MonadStateOf.get, EStateM.get, set, MonadStateOf.set, EStateM.set, zero,
      remove_effect source active atIndex]

/-- One tick for the loop and one for its first instruction. The
intervening save writes the actual loop counter. -/
def staged (i : String) (n : Nat) (s : State) : State :=
  ({s with fuel := s.fuel - 2} : State).bindValue i (.atom n)

def Ready (kind : Access) (x i z : String) (n stop : Nat) (s : State) : Prop :=
  let u := staged i n s
  match kind with
  | .read => ∃ xs, xs.size = stop ∧ contents x u = .ok xs u ∧ atom i u = .ok n u
  | .remove => ∃ id xs, xs.size + n = stop ∧
      u.locals.lookup x = some ⟨.buffer id xs, false⟩ ∧
      u.heap[id]? = some true ∧ atom z u = .ok 0 u

/-- Full iteration, including early return and fuel exhaustion. The
tail has to be independently safe and preserve the index invariant
if the loop continues. It need not preserve anything on early exit.
The head itself has no such assumption. -/
theorem iterate_safe {kind : Access} {count : Nat} (p : Program) (child : Block)
    (tail : List Instr) (h : access x i z op = some (kind, d))
    (safe : ∀ k a b, k < stop → Ready kind x i z k stop a →
      step p child op {staged i k a with fuel := (staged i k a).fuel + 1} = .ok none b →
        (∀ t, sequence (step p child) tail b ≠ .error .trap t) ∧
        (∀ t, sequence (step p child) tail b = .ok none t → k+1 < stop →
          Ready kind x i z (k+1) stop t))
    (trips : n + count = stop) (init : n < stop → Ready kind x i z n stop s) (t : State) :
    iterate (fun k => do
      save i (.atom k)
      sequence (step p child) (op :: tail)) n count s ≠ .error .trap t := by
  induction count generalizing n s with
  | zero => intro bad; cases bad
  | succ count ih =>
    have running : n < stop := by omega
    have ready := init running
    have first : ∃ b, step p child op
        {staged i n s with fuel := (staged i n s).fuel + 1} = .ok none b := by
      cases kind with
      | read =>
        obtain ⟨_, len, src, index⟩ := ready
        obtain ⟨_, _, run⟩ := read_step h running len src index p child
        exact ⟨_, run⟩
      | remove =>
        obtain ⟨_, _, len, src, live, zero⟩ := ready
        obtain ⟨_, _, _, run⟩ := remove_step h running len src live zero p child
        exact ⟨_, run⟩
    obtain ⟨b, run⟩ := first
    obtain ⟨noTrap, next⟩ := safe n s b running ready run
    cases s with
    | mk ls heap out drops fuel =>
      cases fuel with
      | zero => intro bad; cases bad
      | succ fuel =>
        cases fuel with
        | zero =>
          intro bad; cases bad
        | succ fuel =>
          change step p child op
            ⟨(i, ⟨.atom n, false⟩) :: erase i ls, heap, out, drops, fuel+1⟩ = .ok none b at run
          simp only [iterate, tick, save, sequence, Bind.bind, EStateM.bind,
            Pure.pure, get, getThe, MonadStateOf.get, EStateM.get, set,
            MonadStateOf.set, EStateM.set, modify, modifyGet, MonadStateOf.modifyGet,
            EStateM.modifyGet, run]
          cases e : sequence (step p child) tail b with
          | error why u =>
            cases why with
            | trap => exact False.elim (noTrap u e)
            | _ => intro bad; cases bad
          | ok result u =>
            cases result with
            | some => intro bad; cases bad
            | none => exact ih (by omega) (next u e)

end Indices

/-- Invoke on every `no_panic` body after ownership and typing. -/
def checkIndices (code : List Instr) : Except String Unit :=
  Indices.scan 256 [] code

namespace Indices
/-- Exercise only this judgment. Other passes validate the types,
declarations, ownership and cleanup of a complete function. -/
private def walk (body : List Instr) : List Instr :=
  [.lit "z" 0, .len "n" "x", .loop "i" "z" "n" body]

example : (checkIndices (walk [.read "v" "x" "i", .scope [
    .lit "q" 0, .len "m" "v", .loop "j" "q" "m" [.read "d" "v" "j"]]])).isOk := by decide

example : (checkIndices (walk [.remove "v" "x" "z"])).isOk := by decide

example : (checkIndices (walk [.remove "v" "x" "i"])).isOk = false := by decide

example : (checkIndices (walk [.read "v" "y" "i"])).isOk = false := by decide

example : (checkIndices [.lit "z" 0, .len "n" "x", .assign "n" "bad",
    .loop "i" "z" "n" [.read "v" "x" "i"]]).isOk = false := by decide

example : (checkIndices (walk [.remove "v" "x" "z",
    .branch "test" [] [.assign "z" "n"]])).isOk = false := by decide

example : (checkIndices (walk [.read "v" "x" "i", .dispatch "tag" [
    (0, none, [.lit "q" 0, .len "m" "x",
      .loop "j" "q" "m" [.remove "d" "x" "q"]])]])).isOk = false := by decide

example : (checkIndices (walk [.read "v" "x" "i", .put "x" "i" "v"])).isOk = false := by decide
end Indices

end RueDerive
