import PhaseOne.Machine

/-! A second decision procedure. Project the public contracts into an
array once and give each block only that array. -/
namespace PhaseOne.Checker

variable {F K Op : Type} (c : Checker F K Op)

abbrev Table (F K : Type) := Array (Env F K)

def index (p : Region F K Op) : Table F K := (p.map Block.params).toArray

def lookup (tab : Table F K) : Destination → Env F K → Bool
  | .label i, s => tab[i]?.any (c.fits s)
  | .exit k, s => c.exits k s

def localCheck (tab : Table F K) (b : Block F K Op) : Bool :=
  (b.body.foldlM (fun s o => c.op o s) b.params).any fun s =>
    b.term.valid (c.guardOK s) (c.lookup tab) s

def indexed (p : Region F K Op) :=
  let table := index p
  !p.isEmpty && p.all (c.localCheck table)

theorem same (p : Region F K Op) (b : Block F K Op) :
    c.localCheck (index p) b = c.body p b.term b.body b.params := by
  have eq : c.lookup (index p) = c.accept p := by
    funext d e
    cases d with
    | exit => rfl
    | label i =>
      simp only [lookup,index,List.getElem?_toArray,List.getElem?_map,accept]
      cases p[i]? <;> rfl
  obtain ⟨s,os,t⟩ := b
  unfold localCheck
  rw [eq]
  induction os generalizing s with
  | nil => rfl
  | cons o os ih =>
    simp only [List.foldlM_cons,body]
    cases h : c.op o s with
    | none => rfl
    | some u => exact ih u

/-- The new decision agrees even on malformed inputs and unreachable
blocks. Neither checking cost nor proof size depends on the trip count. -/
theorem equivalent (p : Region F K Op) : c.indexed p = c.check p := by
  simp only [indexed,check,funext (c.same p)]

end PhaseOne.Checker
