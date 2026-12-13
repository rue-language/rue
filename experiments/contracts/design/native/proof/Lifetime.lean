import Transfer

/-! Reclaim the input queue and all children still reachable through
its shortened live prefix. This is an abstract invalidation, not a model
of the operating system's memory allocator or a proof of drop_buffer. -/
namespace Kernel.Buffer
open Shift X86

def discard (m : Memory) (d : Desc) (xs : List Track) : Memory :=
  fun a => if inside d a ∨ xs.any (fun t => decide (inside t.notes a)) then none else m a

theorem discarded {m d xs a} (killed : inside d a ∨ ∃ t ∈ xs, inside t.notes a) :
    discard m d xs a = none := by
  simp [discard, List.any_eq_true, killed]

theorem kept {m d xs a} (root : ¬inside d a) (rest : ∀ t ∈ xs, ¬inside t.notes a) :
    discard m d xs a = m a := by
  have unmarked : xs.any (fun t => decide (inside t.notes a)) = false :=
    List.any_eq_false.mpr (by simpa using rest)
  simp [discard,root,unmarked]

structure Survivor (m : Memory) (d : Desc) (rest : List Track) (out : Nat) (t : Track) : Prop where
  value : RecordAt m out t
  notes : Borrowed m t.notes t.attacks
  sourceGone : ∀ a, inside d a → m a = none
  siblingsGone : ∀ x ∈ rest, ∀ a, inside x.notes a → m a = none

theorem survives {m n d xs i out h} (q : Queue m d xs) (fresh : Vacant m d xs out)
    (moved : Transferred m n d xs i out h) :
    Survivor (discard n d.shorter (xs.eraseIdx i)) d (xs.eraseIdx i) out xs[i] := by
  have pair := (extract_perm h).pairwise q.exclusive (fun s => s.symm)
  have exclusive := (List.pairwise_cons.mp pair).1
  have fromRoot := (q.children _ (List.getElem_mem h)).2
  refine ⟨relocate moved.extracted ?_, reborrow moved.live ?_, ?_, ?_⟩
  · intro j hj
    apply kept
    · have hd := fresh.root.descriptor
      have hs := fresh.root.storage
      have w := q.width
      change ¬inside d (out+j)
      unfold Apart at hd hs
      unfold inside
      omega
    · intro t ht
      exact fresh.children _ ((List.eraseIdx_sublist xs i).subset ht) j hj
  · intro a ha
    exact kept (fromRoot.symm a ha) (fun t ht => exclusive t ht a ha)
  · exact fun _ ha => discarded (.inl ha)
  · exact fun x hx _ ha => discarded (.inr ⟨x,hx,ha⟩)

/-- Send a surviving child's actual descriptor word to the verified
score routine, preserving the two incumbent values. -/
def rescore (image : Bytes) (m : Memory) (out : Nat) (f : Call.Frame)
    (scratch : Score.Slots) (s : State) : Option (Nat × Call.Frame) := do
  let p ← load m (out+16)
  Score.runAt (reader image m) (Call.write f 112 p) scratch s image

theorem score_after_release {m d rest out t image}
    (alive : Survivor m d rest out t)
    (ok : Installed image) (loop : Score.matchesScore image = true)
    (rank : Call.matchesMidi image = true)
    (f : Call.Frame) (scratch : Score.Slots) (s : State)
    (limit : t.attacks.length ≤ 8192) :
    ∃ g, rescore image m out f scratch s = some (Call.midiPC + 40,g) ∧
      (g 184).val = Examples.wins t.attacks.length (Score.total t.attacks)
        (f 48).val (f 64).val ∧ g 48 = f 48 ∧ g 64 = f 64 := by
  have small : t.notes.ptr < 2^64 := by
    have e := alive.notes.valid.bound
    unfold modulus at e
    omega
  have ptr : (Call.write f 112 t.notes.ptr 112).val = t.notes.ptr := by
    simp [Call.write,Fin.ofNat,Nat.mod_eq_of_lt small]
  have e := borrowed_decision alive.notes ok.1 loop rank _ ptr scratch s limit
  simp only [rescore, alive.value.notes, Option.bind_eq_bind, Option.bind_some]
  simpa [Call.write] using e

-- The actual call to latest.remove!(pos) in audition. This ends just
-- before the push into picks, which has separate allocation behavior.
def pickPC := 0x37f8
def pickCode := Score.load 7 24 ++ Score.load 6 192 ++ Score.addr 2 272 ++
  Score.rel [0xe8] (pickPC+21) takePC

def checks (image : Bytes) : Bool :=
  decide (lookup image = some access ∧ (image.drop takePC).take 51 = takeCode ∧
    (image.drop pickPC).take 26 = pickCode)

def pick (image : Bytes) (m : Memory) (rbp : Nat) : Option Outcome := do
  if rbp < 272 ∨ rbp ≥ modulus then none
  if (image.drop pickPC).take 26 != pickCode then none
  let p ← load m (rbp-24)
  let i ← load m (rbp-192)
  execute image m p i (rbp-272)

theorem accepts {image} (checked : checks image = true) :
    Installed image ∧ (image.drop pickPC).take 26 = pickCode := by
  simp only [checks,decide_eq_true_eq] at checked
  exact ⟨⟨checked.1,checked.2.1⟩,checked.2.2⟩

theorem pick_ok {image m rbp d xs i}
    (checked : checks image = true) (stack : 272 ≤ rbp ∧ rbp < modulus)
    (q : Queue m d xs) (ptr : load m (rbp-24) = some d.ptr) (pos : load m (rbp-192) = some i)
    (h : i < xs.length) (vacant : Vacant m d xs (rbp-272)) :
    ∃ n, pick image m rbp = some (.done n) ∧
      Transferred m n d xs i (rbp-272) h ∧
      Survivor (discard n d.shorter (xs.eraseIdx i)) d (xs.eraseIdx i) (rbp-272) xs[i] := by
  obtain ⟨ok,site⟩ := accepts checked
  obtain ⟨n,run,moved⟩ := transfer q ok h vacant
  refine ⟨n,?_,moved,survives q vacant moved⟩
  simp [pick, site, ptr, pos, run, Nat.not_lt.mpr stack.1, Nat.not_le.mpr stack.2]

end Kernel.Buffer
