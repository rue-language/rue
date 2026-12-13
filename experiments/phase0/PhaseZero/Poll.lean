import PhaseZero.Calls

/-!
Handler availability and authority to poll a device are different facts.
This experiment adds a host permission to the existing closed-call checker.
It is syntactic and conservative, including dead branches. To test the
promise, replace the poll primitive itself with one that *always refuses*.
The call model still assumes authority for other I/O such as transfers.
-/
namespace PhaseZero.Poll
open Calls

def asks : Cmd → Bool
  | .ask _ _ => true
  | .op _ | .skip => false
  | .seq l r => asks l || asks r
  | .call _ b | .handle _ b | .repeat _ b => asks b

def admit (permission : Bool) (c : Cmd) : Bool :=
  acceptsClosed c && (permission || !asks c)

def noBranch : Program → Bool
  | .branch _ _ => false
  | .seq l r => noBranch l && noBranch r
  | .repeat _ b => noBranch b
  | _ => true

theorem structural {c : Cmd} {policy : Option Policy} {b : Program}
    (pureCmd : asks c = false) (lower : expand c policy = some b) :
    noBranch b = true := by
  induction c generalizing policy b with
  | skip | op => simp [expand] at lower; subst b; rfl
  | ask => contradiction
  | seq l r il ir =>
    simp [asks] at pureCmd
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at lower
    obtain ⟨_, hl, _, hr, rfl⟩ := lower
    exact Bool.and_eq_true_iff.mpr ⟨il pureCmd.1 hl, ir pureCmd.2 hr⟩
  | «repeat» n x ih =>
    simp only [expand, bind, pure, Option.bind_eq_some_iff, Option.some.injEq] at lower
    obtain ⟨_, hx, rfl⟩ := lower
    simp only [noBranch]
    exact ih pureCmd hx
  | call _ _ ih | handle _ _ ih => exact ih pureCmd lower

theorem bypass {b : Program} (free : noBranch b = true)
    (step : Op → Machine → Option Machine) (poll : Machine → Option Bool) :
    b.eval step (fun _ => none) = b.eval step poll := by
  induction b with
  | branch => contradiction
  | one | skip => rfl
  | seq l r il ir =>
    simp [noBranch] at free
    funext w
    simp only [Block.eval, il free.1, ir free.2]
  | «repeat» n x ih =>
    funext w
    simp only [Block.eval, ih free]

theorem withoutPort (c : Cmd) (ok : admit false c = true)
    (p : Storage.Ptr) (f : Storage.Heap) (apart : f p.address = none)
    (e : Env) (v : Result) :
    ∃ b, expand c none = some b ∧
      b.eval (step p e) (fun _ => none) (realize p f entry v) =
        some (realize p f entry (erased e c .listen v)) := by
  simp [admit] at ok
  obtain ⟨closed, pureCmd⟩ := ok
  have parts := Bool.and_eq_true_iff.mp closed
  obtain ⟨b, lower, _⟩ := expands c (allow := false) (h := none) (by simp)
    parts.1 (of_decide_eq_true parts.2)
  have sim := safeClosed _ closed p f apart e v
  rw [direct_expand p e c lower] at sim
  refine ⟨b, lower, ?_⟩
  rw [bypass (structural pureCmd lower) _ (poll e)]
  simpa [monitor] using sim

/-- Even the handler that discards the flag still performs a poll.
    Dead-code elimination of a silent read could otherwise conceal it. -/
def masked : Cmd := .handle .mask (.ask .skip .skip)

theorem distinction (p : Storage.Ptr) (e : Env) (v : Result) :
    acceptsClosed masked = true ∧ admit false masked = false ∧ admit true masked = true ∧
    admit false (.call ⟨entry, entry, false⟩ (.op (.div 2))) = true ∧
    ((expand masked none).bind fun b =>
      b.eval (step p e) (fun _ => none) (realize p Storage.empty entry v)) = none := by
  exact ⟨rfl,rfl,rfl,rfl,rfl⟩

end PhaseZero.Poll
