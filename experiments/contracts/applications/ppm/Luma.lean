import RueFlow

/-! Every triple of u16 samples is legal input to the checked luma helper.
    Start at all_pixels, then see tie_witness for a rounding error that
    arithmetic safety alone cannot catch. The header and raster loops have
    execution tests in sweep.py and are outside this theorem. -/
namespace PPM
open RueFlow
set_option maxHeartbeats 1200000
set_option maxRecDepth 4096

def product (name : String) (coefficient : Nat) : Expr :=
  .binary .mul (.cast .u32 (.name name)) (.cast .u32 (.number coefficient))

def sum : Expr :=
  .binary .add (.binary .add (product "r" 299) (product "g" 587)) (product "b" 114)

def finish : Expr :=
  .cast .u16 (.binary .div (.binary .add (.name "sum") (.cast .u32 (.number 500)))
              (.cast .u32 (.number 1000)))

def luma : Fn :=
  let parameter := fun k => Param.mk k (.atom .u16) (domain .u16)
  ⟨"luma", [parameter "r", parameter "g", parameter "b"], .u16, domain .u16, false, false,
    .block [.bind "sum" sum] finish⟩

def pixel (n : Nat) (h : n ≤ 65535) : Value := .atom ⟨.u16,n,h⟩

def observe : EStateM.Result Fault State Value → Option Nat
  | .ok (.atom x) _ => some x.n
  | _ => none

variable {p : Program} {d : Nat} {e a b : Expr} {s s₁ s₂ : State} {x y z : Scalar}

def more (s : State) : State := { s with fuel := s.fuel + 1 }

theorem eval_cast {t : Ty} (he : eval p d e s = .ok (.atom x) s₁) (hx : convert t x = .ok y) :
    eval p (d+1) (.cast t e) (more s) = .ok (.atom y) s₁ := by
  change EStateM.bind (eval p d e) (fun v => do
    let n ← asScalar v
    return Value.atom (← liftResult (convert t n))) s = _
  simp only [EStateM.bind, he]
  change EStateM.bind (liftResult (convert t x)) (fun v => pure (Value.atom v)) s₁ = _
  rw [hx]
  rfl

theorem eval_binary {op : Op} (ha : eval p d a s = .ok (.atom x) s₁)
    (hb : eval p d b s₁ = .ok (.atom y) s₂) (hop : binary op x y = .ok z) :
    eval p (d+1) (.binary op a b) (more s) = .ok (.atom z) s₂ := by
  change EStateM.bind (eval p d a) (fun l => do
    let lhs ← asScalar l
    let rhs ← asScalar (← eval p d b)
    return Value.atom (← liftResult (binary op lhs rhs))) s = _
  simp only [EStateM.bind, ha]
  change EStateM.bind (eval p d b) (fun r => do
    let rhs ← asScalar r
    return Value.atom (← liftResult (binary op x rhs))) s₁ = _
  simp only [EStateM.bind, hb]
  change EStateM.bind (liftResult (binary op x y)) (fun v => pure (Value.atom v)) s₂ = _
  rw [hop]
  rfl

/-- A pure expression consumes exactly this many evaluation steps. -/
def Computes (p : Program) (d : Nat) (env : Store) (ticks : Nat) (e : Expr) (x : Scalar) : Prop :=
  ∀ fuel, eval p d e ⟨env,#[],fuel + ticks⟩ = .ok (.atom x) ⟨env,#[],fuel⟩

variable {env : Store} {i j : Nat}

theorem cast_result {t : Ty} (he : Computes p d env i e x) (hx : convert t x = .ok y) :
    Computes p (d+1) env (i+1) (.cast t e) y :=
  fun fuel => eval_cast (he fuel) hx

theorem bin_result {op : Op} (ha : Computes p d env i a x)
    (hb : Computes p d env j b y) (hop : binary op x y = .ok z) :
    Computes p (d+1) env (j+i+1) (.binary op a b) z := by
  intro fuel
  rw [← Nat.add_assoc, ← Nat.add_assoc]
  exact eval_binary (ha (fuel+j)) (hb fuel) hop

abbrev w16 (n : Nat) (h : n ≤ 65535) : Scalar := ⟨.u16, n, h⟩
abbrev w32 (n : Nat) (h : n ≤ 4294967295) : Scalar := ⟨.u32, n, h⟩

theorem widen (v : Nat) (hv : v ≤ 65535) :
    convert .u32 (w16 v hv) = .ok (w32 v (by omega)) := by
  change checked .u32 v = _
  simp [checked, Ty.cap, show v ≤ 4294967295 by omega, w32]

theorem plus {m n : Nat} {hm : m ≤ 4294967295} {hn : n ≤ 4294967295}
    (h : m+n ≤ 4294967295) :
    binary .add (w32 m hm) (w32 n hn) = .ok (w32 (m+n) h) := by
  change checked .u32 (m+n) = _
  simp [checked, Ty.cap, h, w32]

theorem times {m n : Nat} {hm : m ≤ 4294967295} {hn : n ≤ 4294967295}
    (h : m*n ≤ 4294967295) :
    binary .mul (w32 m hm) (w32 n hn) = .ok (w32 (m*n) h) := by
  change checked .u32 (m*n) = _
  simp [checked, Ty.cap, h, w32]

def envRGB {r g b : Nat} (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) : Store :=
  [("b", {val := pixel b hb}), ("g", {val := pixel g hg}), ("r", {val := pixel r hr})]

def total (r g b : Nat) := r * 299 + g * 587 + b * 114

theorem total_bound {r g b : Nat} (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) :
    total r g b ≤ 65535000 := by unfold total; omega

theorem run_sum {r g b : Nat} (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) :
    Computes p 511 (envRGB hr hg hb) 17 sum
    (w32 (total r g b) (by unfold total; omega)) := by
  let ρ := envRGB hr hg hb
  have red : Computes p 507 ρ 1 (.name "r") (w16 r hr) := fun _ => rfl
  have green : Computes p 507 ρ 1 (.name "g") (w16 g hg) := fun _ => rfl
  have blue : Computes p 508 ρ 1 (.name "b") (w16 b hb) := fun _ => rfl
  have a : Computes p 508 ρ 2 (.cast .u32 (.number 299)) (w32 299 (by decide)) := fun _ => rfl
  have c : Computes p 508 ρ 2 (.cast .u32 (.number 587)) (w32 587 (by decide)) := fun _ => rfl
  have f : Computes p 509 ρ 2 (.cast .u32 (.number 114)) (w32 114 (by decide)) := fun _ => rfl
  have rx := bin_result (cast_result red (widen r hr)) a (times (by omega))
  have gx := bin_result (cast_result green (widen g hg)) c (times (by omega))
  have bx := bin_result (cast_result blue (widen b hb)) f (times (by omega))
  have rg := bin_result rx gx (plus (by omega))
  exact bin_result rg bx (plus (by omega))

def rounded (v : Nat) := (v + 500) / 1000

theorem run_finish {v : Nat} (hv : v ≤ 65535000) :
    Computes p 511 (("sum", {val := .atom (w32 v (by omega))}) :: env) 8 finish
      (w16 (rounded v) (by unfold rounded; omega)) := by
  let ρ : Store := ("sum", {val := .atom (w32 v (by omega))}) :: env
  have getSum : Computes p 508 ρ 1 (.name "sum") (w32 v (by omega)) := fun _ => rfl
  have a : Computes p 508 ρ 2 (.cast .u32 (.number 500)) (w32 500 (by decide)) := fun _ => rfl
  have c : Computes p 509 ρ 2 (.cast .u32 (.number 1000)) (w32 1000 (by decide)) := fun _ => rfl
  have add := bin_result getSum a (plus (by omega))
  have hi : rounded v ≤ 65535 := by unfold rounded; omega
  have div : binary .div (w32 (v+500) (by omega)) (w32 1000 (by decide)) =
      .ok (w32 (rounded v) (by omega)) := by
    change checked .u32 (rounded v) = _
    simp [checked, w32, Ty.cap, show rounded v ≤ 4294967295 by omega]
  have cast : convert .u16 (w32 (rounded v) (by omega)) = .ok (w16 (rounded v) hi) := by
    change checked .u16 (rounded v) = _
    simp [checked, w16, Ty.cap, hi]
  exact cast_result (bin_result add c div) cast

theorem run_enter {r g b : Nat} (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) :
    enter luma.params [pixel r hr, pixel g hg, pixel b hb] {} = .ok () {locals := envRGB hr hg hb} := by
  simp [enter, luma, pixel, List.forIn_cons, Std.toStream, Std.Stream.next?,
        Value.kind, Bounds.holds, domain, Ty.cap, Nat.not_lt.mpr hr, Nat.not_lt.mpr hg, Nat.not_lt.mpr hb,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.pure, EStateM.get, EStateM.modifyGet,
        declare, modify, get, modifyGet, getThe, MonadStateOf.get, MonadStateOf.modifyGet]
  <;> rfl

theorem run_body {r g b : Nat} (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) :
    eval p 512 luma.body {locals := envRGB hr hg hb} =
      .ok (pixel (rounded (total r g b)) (by unfold rounded; have := total_bound hr hg hb; omega))
          {locals := envRGB hr hg hb, fuel := 199973} := by
  have hs := run_sum (p:=p) hr hg hb 199981
  have hf := run_finish (p:=p) (env:=envRGB hr hg hb) (total_bound hr hg hb) 199973
  simp only [Nat.reduceAdd] at hs hf
  have fresh : (envRGB hr hg hb).lookup "sum" = none := rfl
  change eval p (511+1) (.block [.bind "sum" sum] finish) _ = _
  rw [eval]
  simp [tick, scope, List.forIn_cons, executeStmt, declare, modify, get, modifyGet, getThe,
        MonadStateOf.get, MonadStateOf.modifyGet, Bind.bind, Pure.pure, EStateM.bind, EStateM.pure,
        EStateM.get, EStateM.modifyGet, set, MonadStateOf.set, EStateM.set, hs, hf, fresh]
  <;> rfl

/-- End-to-end result in the executable semantics with no output or traps.
    The 27 steps cover the block and binding (2), the weighted sum (17)
    and the rounding and casts (8). -/
theorem run_luma {r g b : Nat} (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) :
    run p luma [pixel r hr, pixel g hg, pixel b hb] =
    .ok (pixel (rounded (total r g b)) (by unfold rounded; have := total_bound hr hg hb; omega))
        {fuel := 199973} := by
  have he := run_enter hr hg hb
  have h := run_body (p:=p) hr hg hb
  simp [run, invoke, get, getThe, MonadStateOf.get, modify, modifyGet, MonadStateOf.modifyGet,
        Bind.bind, Pure.pure, EStateM.bind, EStateM.get, EStateM.modifyGet, he, h]
  have hi : rounded (total r g b) ≤ 65535 := by unfold rounded; have := total_bound hr hg hb; omega
  simp [asScalar, pixel, luma, domain, Bounds.holds, Ty.cap, Pure.pure, EStateM.pure, hi]
  <;> rfl

/-- The independent rule uses quotient and remainder. Break ties upward. -/
def gray (r g b : Nat) : Nat :=
  let v := total r g b
  v / 1000 + if v % 1000 ≥ 500 then 1 else 0

theorem gray_eq (r g b : Nat) : gray r g b = rounded (total r g b) := by
  simp only [gray, rounded]
  split <;> omega

theorem gray_bounded {r g b limit : Nat} (hr : r ≤ limit) (hg : g ≤ limit) (hb : b ≤ limit) :
    gray r g b ≤ limit := by
  rw [gray_eq]
  unfold rounded total
  omega

theorem gray_identity (n : Nat) : gray n n n = n := by
  rw [gray_eq]
  unfold rounded total
  omega

theorem recognized : Pins.isLuma luma = true := by decide +kernel

/-- Applies to any program whose chosen definition matches the complete
    reviewed function, including its signature and the local binding. -/
theorem all_pixels (p : Program) (f : Fn) (pin : Pins.isLuma f = true)
    (r g b : Nat) (hr : r ≤ 65535) (hg : g ≤ 65535) (hb : b ≤ 65535) :
    run p f [pixel r hr, pixel g hg, pixel b hb] =
    .ok (pixel (gray r g b) (gray_bounded hr hg hb)) {fuel := 199973} := by
  have same : f = luma := Pins.luma_ok f pin
  subst f
  rw [run_luma]
  simp [pixel, gray_eq]

/-- A one-unit change in rounding still fits in every word. The altered
    helper returns 28 where the tie rule requires 29. -/
def changed : Fn :=
  let newBody := Expr.block [.bind "sum" sum]
    (.cast .u16 (.binary .div (.binary .add (.name "sum") (.cast .u32 (.number 499)))
          (.cast .u32 (.number 1000))))
  {luma with body := newBody}

theorem tie_witness :
    observe (run [changed] changed
      [pixel 0 (by decide), pixel 0 (by decide), pixel 250 (by decide)]) = some 28 ∧
    gray 0 0 250 = 29 ∧ Pins.isLuma changed = false := by
  decide +kernel

end PPM
