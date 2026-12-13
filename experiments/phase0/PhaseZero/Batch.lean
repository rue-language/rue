import PhaseZero.Grant

/-! A reviewer supplied two valid context slots referencing the same
allocation. A successful lookup proves authority, not independence.
For paired jobs compare the resolved objects, never the slot numbers. -/
namespace PhaseZero.Batch
open Grant Split

def independent (ctx : Context) (a b : Job) : Bool :=
  match prepare ctx a, prepare ctx b with
  | some (l,_), some (r,_) => l.root.key.address != r.root.key.address
  | _, _ => false

private theorem commuteStore (h : Store) (p q : Storage.Ptr) (xs ys : Bytes)
    (apart : p.address ≠ q.address) :
    replace (replace h p xs) q ys = replace (replace h q ys) p xs := by
  funext i
  by_cases hit : i = p.address
  · subst i
    simp [replace, apart]
  · simp [replace, hit]

private theorem stillLive (h : Store) (p : Storage.Ptr) (xs : Bytes)
    (q : Root) (apart : q.key.address ≠ p.address) :
    live (replace h p xs) q = live h q := by
  simp [live, replace, apart]

/-- Independent endpoint pairs use separate device streams. For any live
    entry context, both orders complete and produce the very same store.
    No assumptions about distinct binding numbers or global context uniqueness. -/
theorem commute {ctx a b h} (ok : independent ctx a b = true) (ready : Ready ctx h)
    (d e f g : Device) :
    ∃ result, (invoke ctx a d e h >>= invoke ctx b f g) = some result ∧
      (invoke ctx b f g h >>= invoke ctx a d e) = some result := by
  cases aa : prepare ctx a with
  | none => simp [independent, aa] at ok
  | some av =>
    obtain ⟨l, l'⟩ := av
    cases bb : prepare ctx b with
    | none => simp [independent, aa, bb] at ok
    | some bv =>
      obtain ⟨r, r'⟩ := bv
      simp [independent, aa, bb] at ok
      obtain ⟨xs, x, ranA, _, _⟩ := sound aa ready d e
      obtain ⟨ys, y, ranB, _, _⟩ := sound bb ready f g
      have left := (recombine l.width a.actions d e xs
        (by rw [live_size x]; exact (partition aa).protocol)).1
      have right := (recombine r.width b.actions f g ys
        (by rw [live_size y]; exact (partition bb).protocol)).1
      refine ⟨replace (replace h l.root.key (output l.width a.actions d e xs))
        r.root.key (output r.width b.actions f g ys), ?_, ?_⟩
      · rw [ranA]
        simp [invoke, bb, stillLive _ _ _ _ (Ne.symm ok), y, right]
      · rw [ranB, commuteStore _ _ _ _ _ ok]
        simp [invoke, aa, stillLive _ _ _ _ ok, x, left]

namespace Challenge
def root : Root := ⟨⟨0,0⟩,2⟩
def aliasCtx : Context := [root,root]
def heap : Store := fun i => if i = 0 then some ⟨0,[0,0]⟩ else none
def silent : Device := fun _ _ => none
def job (slot : Nat) (v : UInt8) : Job :=
  ⟨.slice (.input slot) 0 1, .slice (.input slot) 1 1, [(.left,.set 0 v)]⟩

theorem ready : Ready aliasCtx heap := by
  intro i r ok
  have mem := List.mem_of_getElem? ok
  simp [aliasCtx] at mem
  subst r
  exact ⟨[0,0],rfl⟩

def run2 (x y : Job) : Option Bytes := do
  let h' ← invoke aliasCtx x silent silent heap
  let h'' ← invoke aliasCtx y silent silent h'
  live h'' root

theorem conflicting :
    (prepare aliasCtx (job 0 1)).isSome ∧ (prepare aliasCtx (job 1 2)).isSome ∧
    run2 (job 0 1) (job 1 2) = some [2,0] ∧ run2 (job 1 2) (job 0 1) = some [1,0] ∧
    independent aliasCtx (job 0 1) (job 1 2) = false := by decide

example : independent [root, ⟨⟨1,0⟩,2⟩] (job 0 1) (job 1 2) = true := by decide

end Challenge
end PhaseZero.Batch

namespace PhaseZero.Batch.Fifo
open Split

/-- The two wait orders have identical per-worker programs. A shared FIFO
    makes the environment depend on the schedule and breaks reordering. -/
def lr : Script := [(.left,.start),(.right,.start),(.left,.wait),(.right,.wait)]
def rl : Script := [(.left,.start),(.right,.start),(.right,.wait),(.left,.wait)]
def reply (v : UInt8) : Device := fun _ _ => some v

def firstWait : Script → Option Side
  | [] => none
  | (s,.wait) :: _ => some s
  | _ :: xs => firstWait xs

def shared (s : Script) : Option Bytes :=
  if firstWait s = some .left then schedule 1 s (reply 1) (reply 2) [0,0]
  else schedule 1 s (reply 2) (reply 1) [0,0]

theorem order_matters :
    acceptsAt 1 2 lr ∧ acceptsAt 1 2 rl ∧ left lr = left rl ∧ right lr = right rl ∧
    shared lr = some [1,2] ∧ shared rl = some [2,1] := by decide

end PhaseZero.Batch.Fifo
