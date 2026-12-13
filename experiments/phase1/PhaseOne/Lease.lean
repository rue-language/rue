import PhaseOne.Stock
import PhaseOne.Erase

/-! The two-lease join. One buffer, two distinct *runtime* keys, no key
constants in the checker. Each release leaves a receipt for recycling.
We compare a reference machine that checks the receipts with an interpreter
that erases the phase bits and omits the duplicate check. -/
namespace PhaseOne.Lease

inductive Ty where | bit | byte deriving Repr, DecidableEq
inductive Phase where | live | spent deriving Repr, DecidableEq
inductive Op where | read | release | recycle deriving Repr, DecidableEq

abbrev V := Bool ⊕ UInt8
abbrev R := Bool × Phase
abbrev Spec := Env Ty Phase

structure World where
  left : UInt8
  right : UInt8
  retired : List Bool := []
  deriving DecidableEq, Repr

def load (w : World) (k : Bool) := if k then w.left else w.right

def infer : Op → Spec → Option Spec
  | .read, ⟨vs,.live :: ks⟩ => some ⟨.byte :: vs,.live :: ks⟩
  | .release, ⟨vs,[.live,y]⟩ => some ⟨vs,[y,.spent]⟩
  | .recycle, ⟨vs,[.spent,.spent]⟩ => some ⟨vs,[]⟩
  | _, _ => none

def checker : Checker Ty Phase Op where
  op := infer
  guardOK s i := decide (s.values[i]? = some .bit)
  fits a b := decide (a = b)
  exits k s := decide (s = (if k = .success then ⟨[.byte],[]⟩ else ⟨[],[]⟩))

def test : V → Option Bool
  | .inl b => some b
  | _ => none

def exec : Op → Env V R → World → Option (Env V R × World)
  | .read, ⟨vs,(x,.live) :: rs⟩, w =>
    some (⟨.inr (load w x) :: vs,(x,.live) :: rs⟩,w)
  | .release, ⟨vs,[(x,.live),y]⟩, w => some (⟨vs,[y,(x,.spent)]⟩,w)
  | .recycle, ⟨vs,[(x,.spent),(y,.spent)]⟩, w =>
    if x = y then none else some (⟨vs,[]⟩,{w with retired := x :: y :: w.retired})
  | _, _, _ => none

def erased : Op → Env V Bool → World → Option (Env V Bool × World)
  | .read, ⟨vs,x :: rs⟩, w => some (⟨.inr (load w x) :: vs,x :: rs⟩,w)
  | .release, ⟨vs,[x,y]⟩, w => some (⟨vs,[y,x]⟩,w)
  | .recycle, ⟨vs,[x,y]⟩, w => some (⟨vs,[]⟩,{w with retired := x :: y :: w.retired})
  | _, _, _ => none

def monitor : Sem V R World Op := ⟨exec,test⟩
def fast : Sem V Bool World Op := ⟨erased,test⟩

theorem projection : Projection monitor fast Prod.fst id := by
  refine ⟨rfl,?_⟩
  intro o e w e' w' h
  change exec o e w = some _ at h
  unfold exec at h
  split at h
  · cases h; rfl
  · cases h; rfl
  · split at h
    · contradiction
    · cases h; rfl
  · contradiction

def ledger : Ledger World R Bool := ⟨World.retired, fun r => [r.1]⟩
def Good (w : World) (rs : List R) := (ledger.stock w rs).Nodup
def val : Ty → V → Prop
  | .bit,.inl _ | .byte,.inr _ => True
  | _,_ => False
def right (k : Phase) (r : R) := k = r.2

theorem accounts : Accounts ledger checker monitor val right Good := by
  intro o s t e w e' w' _ _ _ h
  change exec o e w = some _ at h
  unfold exec at h
  split at h
  · cases h; exact .refl _
  · cases h; exact (List.Perm.swap _ _ []).append_left w.retired
  · split at h
    · contradiction
    · cases h; simp [Ledger.stock,ledger]; exact List.perm_append_comm (l₁ := [_,_]) (l₂ := w.retired)
  · contradiction

private theorem pair {a b : Phase} {rs : List R} (h : Aligned right [a,b] rs) :
    ∃ x y, rs = [(x,a),(y,b)] := by
  cases h with
  | cons ha h =>
    cases h with
    | cons hb h =>
      cases h
      unfold right at *
      subst a b
      exact ⟨_,_,rfl⟩

theorem laws : Laws checker monitor val right Good := by
  refine ⟨?_,?_,?_,?_⟩
  · intro w rs rs' h perm
    exact ((perm.flatMap_right ledger.activeKeys).append_left w.retired).nodup_iff.mpr h
  · intro o s t e w ok rel g
    suffices h : ∃ e' w', monitor.op o e w = some (e',w') ∧ Env.Rel val right t e' by
      obtain ⟨e',w',eq,h⟩ := h
      exact ⟨e',w',eq,h,(accounts ok rel g eq).nodup_iff.mpr g⟩
    change infer o s = some t at ok
    obtain ⟨vs,rs⟩ := e
    obtain ⟨hv,hr⟩ := rel
    unfold infer at ok
    split at ok
    · cases ok
      cases hr with
      | cons h hs =>
        rename_i r _
        obtain ⟨x,k⟩ := r
        change Phase.live = k at h
        subst k
        exact ⟨_,_,rfl,.cons trivial hv,.cons rfl hs⟩
    · cases ok
      obtain ⟨x,y,eq⟩ := pair hr
      change rs = _ at eq
      subst rs
      exact ⟨_,_,rfl,hv,.cons rfl (.cons rfl .nil)⟩
    · cases ok
      obtain ⟨x,y,eq⟩ := pair hr
      change rs = _ at eq
      subst rs
      have ne : x ≠ y := by
        have nd := (List.nodup_append.mp g).2.1
        simpa [ledger] using nd
      exact ⟨⟨vs,[]⟩,{w with retired := x :: y :: w.retired},
        by simp [monitor,exec,ne],hv,.nil⟩
    · contradiction
  · intro s e i h ok
    obtain ⟨v,hv,t⟩ := h.1.lookup (i := i) (v := .bit) (of_decide_eq_true ok)
    cases v with
    | inl b => exact ⟨_,b,hv,rfl⟩
    | inr _ => exact False.elim t
  · intro s t e h eq
    cases (of_decide_eq_true eq : s = t)
    exact h

end PhaseOne.Lease
