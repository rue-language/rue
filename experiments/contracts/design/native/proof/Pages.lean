import Lifetime

/-!
.Lunmap in the reviewed MIDI executable. RDI supplies the base address
and RSI the original byte count. Assume ordinary 4 KiB Linux pages, a
separate stable counter word at 0x20000010 and a valid return stack.
The OS may refuse even a well-formed request. On success it invalidates
all pages touched, including trailing padding, before the counter check.
A successful syscall need not imply the range was previously mapped.
-/
namespace Kernel.Buffer.Pages

open Shift X86

def pc := 0x3c4d
def exhausted := 0x3fb4
def mapCount := 0x20000010

def code : Bytes :=
  [0xb8,11,0,0,0, 0x0f,0x05, 0x48,0x85,0xc0] ++  -- munmap, test RAX
  Score.rel [0x0f,0x85] (pc+10) exhausted ++     -- JNZ
  [0x48,0x83,0x2c,0x25] ++ Layout.le 4 mapCount ++ [1] ++
  Score.rel [0x0f,0x82] (pc+25) exhausted ++ [0xc3]  -- JC, RET

def checks (image : Bytes) : Bool := decide ((image.drop pc).take 32 = code)

abbrev Request := Nat × Nat

def Good (r : Request) : Prop :=
  r.1 % 4096 = 0 ∧ 0 < r.2 ∧ r.1 + r.2 < modulus

instance (r : Request) : Decidable (Good r) := by unfold Good; infer_instance

def rounded (k : Nat) := ((k + 4095) / 4096) * 4096

def covers (r : Request) (a : Nat) : Prop :=
  r.1 ≤ a ∧ a < r.1 + rounded r.2

instance (r : Request) (a : Nat) : Decidable (covers r a) := by
  unfold covers; infer_instance

def unmap (m : Memory) (r : Request) : Memory :=
  fun a => if covers r a then none else m a

inductive Outcome where
  | freed (m : Memory) (remaining : Nat)
  | resource (target : Nat) (m : Memory) (remaining : Nat)

/-- A nonzero syscall result takes JNZ before SUB. Counter underflow
takes JC after SUB, leaving the pages unmapped and the counter wrapped. -/
def step (success : Bool) (m : Memory) (count : Nat) (r : Request) : Outcome :=
  if ¬Good r ∨ !success then .resource exhausted m count
  else if count = 0 then .resource exhausted (unmap m r) (modulus-1)
  else .freed (unmap m r) (count-1)

def execute (os : Request → Bool) (m : Memory) (count : Nat) : List Request → Outcome
  | [] => .freed m count
  | r :: rs =>
    match step (os r) m count r with
    | .freed n k => execute os n k rs
    | .resource dest n k => .resource dest n k

/-- Normal-return projection, conditional on OS success. The full
`execute` function retains state on the resource termination path. -/
def run (image : Bytes) (m : Memory) (count : Nat) (rs : List Request) :
    Option (Memory × Nat) := do
  guard (checks image && decide (count < modulus))
  let .freed n k := execute (fun _ => true) m count rs | none
  return (n,k)

structure Cleared (m n : Memory) (rs : List Request) : Prop where
  gone : ∀ r ∈ rs, ∀ a, covers r a → n a = none
  frame : ∀ a, (∀ r ∈ rs, ¬covers r a) → n a = m a

theorem contained {r : Request} {a : Nat} (lo : r.1 ≤ a) (hi : a < r.1+r.2) :
    covers r a := by
  unfold covers rounded
  omega

theorem disjoint {r : Request} {q k a : Nat} (good : Good r)
    (aligned : q % 4096 = 0) (away : Apart r.1 r.2 q k)
    (lo : q ≤ a) (hi : a < q+k) : ¬covers r a := by
  unfold covers rounded
  unfold Good at good
  unfold Apart at away
  omega

theorem end_bound {r : Request} (good : Good r) :
    r.1 + rounded r.2 ≤ modulus := by
  unfold Good modulus at good
  unfold rounded modulus
  omega

/-- Requests for distinct mappings cannot both retire the same page,
even if one mapping ends partway through it. -/
theorem pairwise {rs : List Request} (good : ∀ r ∈ rs, Good r)
    (apart : rs.Pairwise (fun r s => Apart r.1 r.2 s.1 s.2)) :
    rs.Pairwise (fun r s => ∀ a, covers r a → ¬covers s a) := by
  apply List.Pairwise.imp_of_mem _ apart
  intro r s hr hs separate a
  have ar := (good r hr).1
  have as' := (good s hs).1
  unfold Apart at separate
  unfold covers rounded
  omega

def erase (m : Memory) (rs : List Request) := rs.foldl unmap m

theorem erase_append (m : Memory) (rs ss : List Request) :
    erase m (rs ++ ss) = erase (erase m rs) ss :=
  List.foldl_append

theorem erase_at (m : Memory) (rs : List Request) (a : Nat) :
    erase m rs a = if rs.any (fun r => decide (covers r a)) then none else m a := by
  induction rs generalizing m with
  | nil => simp [erase]
  | cons r rs ih =>
    change erase (unmap m r) rs a = _
    rw [ih]
    by_cases h : covers r a
    · simp [h,unmap]
    · have no := decide_eq_false h
      simp only [List.any_cons,no,Bool.false_or,unmap,if_neg h]

theorem erase_ok (m : Memory) (rs : List Request) : Cleared m (erase m rs) rs := by
  constructor
  · intro r hr a ha
    have e : rs.any (fun r => decide (covers r a)) = true :=
      List.any_eq_true.mpr ⟨r,hr,decide_eq_true ha⟩
    simp [erase_at,e]
  · intro a ha
    have e : rs.any (fun r => decide (covers r a)) = false :=
      List.any_eq_false.mpr (by simpa using ha)
    simp [erase_at,e]

theorem execute_ok {os : Request → Bool} {m : Memory} {count : Nat} {rs : List Request}
    (good : ∀ r ∈ rs, Good r) (enough : rs.length ≤ count) (success : ∀ r ∈ rs, os r = true) :
    execute os m count rs = .freed (erase m rs) (count-rs.length) := by
  induction rs generalizing m count with
  | nil => rfl
  | cons r rs ih =>
    have h := good r (by simp)
    have hs := success r (by simp)
    have nz : count ≠ 0 := by simp at enough; omega
    have eq := ih (m := unmap m r) (count := count-1)
      (fun s hs => good s (by simp [hs])) (by simp at enough; omega)
      (fun s hs => success s (by simp [hs]))
    simpa [execute,step,h,hs,nz,Nat.sub_sub, Nat.add_comm,erase] using eq

theorem run_eq {image : Bytes} {m : Memory} {count : Nat} {rs : List Request}
    (ok : checks image = true) (good : ∀ r ∈ rs, Good r)
    (enough : rs.length ≤ count) (fits : count < modulus) :
    run image m count rs = some (erase m rs,count-rs.length) := by
  have eq := execute_ok (os := fun _ => true) (m := m) good enough (by simp)
  simp [run,guard,ok,fits,eq]

theorem run_ok {image : Bytes} {m : Memory} {count : Nat} {rs : List Request}
    (ok : checks image = true) (good : ∀ r ∈ rs, Good r)
    (enough : rs.length ≤ count) (fits : count < modulus) :
    ∃ n, run image m count rs = some (n,count-rs.length) ∧ Cleared m n rs :=
  ⟨_,run_eq ok good enough fits,erase_ok m rs⟩

theorem execute_prefix {os : Request → Bool} {m n : Memory} {count k : Nat}
    {rs : List Request} (done : execute os m count rs = .freed n k) (ss : List Request) :
    execute os m count (rs ++ ss) = execute os n k ss := by
  induction rs generalizing m count with
  | nil =>
    simp only [execute, Outcome.freed.injEq] at done
    simp [done.1,done.2]
  | cons r rs ih =>
    cases h : step (os r) m count r with
    | freed m' count' =>
      simp only [execute,h,List.cons_append] at done ⊢
      exact ih done
    | resource dest m' count' => simp [execute,h] at done

/-- A failed request preserves all changes of the completed calls and
prevents execution of every remaining call. Zero lengths are invalid too. -/
theorem failure {os : Request → Bool} {m n : Memory} {count k : Nat}
    {rs : List Request} {r : Request} (done : execute os m count rs = .freed n k)
    (bad : ¬Good r ∨ os r = false) (ss : List Request) :
    execute os m count (rs ++ r :: ss) = .resource exhausted n k := by
  rw [execute_prefix done]
  rcases bad with h | h <;> simp [execute,step,h]

/-- When the mapping counter is already zero, the helper takes the
resource branch only after the successful unmap, before the next call. -/
theorem underflow {os : Request → Bool} {m n : Memory} {count : Nat}
    {rs : List Request} {r : Request} (done : execute os m count rs = .freed n 0)
    (good : Good r) (success : os r = true) (ss : List Request) :
    execute os m count (rs ++ r :: ss) = .resource exhausted (unmap n r) (modulus-1) := by
  rw [execute_prefix done]
  simp [execute,step,good,success]

end Kernel.Buffer.Pages
