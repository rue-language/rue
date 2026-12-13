import Destructor

/-! Connect take and drop. The moved result can live in the caller's frame
on any page outside the queue's mappings. Its nested buffer is protected by
the original exclusivity invariant and page alignment, even when its old
pointer is still physically present in a vacant slot. -/
namespace Kernel.Buffer.Release
open Shift X86

theorem after_take {m n ids d xs i out h} (ready : Ready m ids d xs) (fresh : Vacant m d xs out)
    (moved : Transferred m n d xs i out h) :
    Ready n ids d.shorter (xs.eraseIdx i) ∧ Header n ids xs[i].notes 0 := by
  have q := ready.queue
  have lo := (extent q.valid (i:=i) (by rw [q.len]; exact h)).1
  have high := (tail_extent q.valid (i:=i) (by rw [q.len]; exact h)).2
  have fields (k : Nat) (start : 8 ≤ k) (stop : k+8 ≤ 48) :
      load n (d.ptr+k) = load m (d.ptr+k) := by
    have od := fresh.root.descriptor
    have sep := q.valid.separate
    unfold Apart at od sep
    exact load_eq (fun _ _ => moved.bytes.frame _ (by omega) (by omega) (by omega))
  have leafInfo (x : Track) (hx : x ∈ xs) : Header n ids x.notes 0 := by
    apply (ready.leaves x hx).preserve
    intro a ha
    have ne := (q.children x hx).2.symm a ha
    unfold inside at ne
    apply moved.bytes.frame _ _ (by omega) (by omega)
    by_cases ok : a < out ∨ out + d.width ≤ a
    · exact ok
    have w := q.width
    have e := fresh.children x hx (a-out) (by omega)
    rw [show out+(a-out) = a by omega] at e
    exact (e ha).elim
  have root := ready.root
  exact ⟨⟨moved.remaining,
    ⟨(fields 24 (by decide) (by decide)).trans root.drop,
     (fields 40 (by decide) (by decide)).trans root.id,root.user,root.aligned,root.data⟩,
    fun t ht => leafInfo t ((List.eraseIdx_sublist xs i).subset ht)⟩,
    leafInfo _ (List.getElem_mem h)⟩

theorem separate_order {m ids d xs} (h : Ready m ids d xs) :
    (order d xs).Pairwise Separate := by
  refine List.pairwise_append.mpr ⟨?_,List.pairwise_singleton _ _,?_⟩
  · exact List.pairwise_map.mpr (List.pairwise_reverse.mpr
      (h.queue.exclusive.imp fun s => s.symm))
  · intro k hk e he
    obtain ⟨t,ht,rfl⟩ := List.mem_map.mp hk
    rw [List.mem_singleton.mp he]
    exact (h.queue.children t (List.mem_reverse.mp ht)).2.symm

/-- Each requested page is retired exactly once, including final partial pages. -/
theorem unique_pages {m ids d xs} (h : Ready m ids d xs) :
    (requests d xs).Pairwise (fun r s => ∀ a, Pages.covers r a → ¬Pages.covers s a) := by
  apply Pages.pairwise h.good
  apply List.pairwise_flatMap.mpr
  constructor
  · intro a ha
    have sep := (h.member ha).1.separate
    unfold ranges
    split
    · exact List.pairwise_singleton _ _
    · exact List.pairwise_pair.mpr (Or.symm sep)
  · apply List.Pairwise.imp_of_mem _ (separate_order h)
    intro a b ha hb sep r hr s hs
    exact apart sep hr hs (h.good _ (List.mem_flatMap.mpr ⟨a,ha,hr⟩))
      (h.good _ (List.mem_flatMap.mpr ⟨b,hb,hs⟩))

def StackSpace (d : Desc) (xs : List Track) (out : Nat) : Prop :=
  ∀ r ∈ requests d xs, ∀ k, k < 24 → ¬Pages.covers r (out+k)

theorem gone {m d xs e a} (member : e ∈ order d xs) (hit : inside e a) :
    Pages.erase m (requests d xs) a = none := by
  obtain ⟨r,hr,lo,hi⟩ := unrounded hit
  exact (Pages.erase_ok m _).gone r (List.mem_flatMap.mpr ⟨e,member,hr⟩) a
    (Pages.contained lo hi)

theorem kept_alive {m n ids d xs i out h} (ready : Ready m ids d xs)
    (fresh : Vacant m d xs out) (space : StackSpace d xs out)
    (moved : Transferred m n d xs i out h) :
    let rs := requests d.shorter (xs.eraseIdx i)
    Survivor (Pages.erase n rs) d (xs.eraseIdx i) out xs[i] ∧
      Header (Pages.erase n rs) ids xs[i].notes 0 := by
  obtain ⟨rest,child⟩ := after_take ready fresh moved
  have pair := ((extract_perm h).pairwise ready.queue.exclusive (fun s => s.symm))
  have exclusive := (List.pairwise_cons.mp pair).1
  have root := (ready.queue.children _ (List.getElem_mem h)).2
  have same (a : Nat) (ha : inside xs[i].notes a) :
      Pages.erase n (requests d.shorter (xs.eraseIdx i)) a = n a := by
    apply (Pages.erase_ok n _).frame
    intro r hr
    obtain ⟨e,he,mem⟩ := List.mem_flatMap.mp hr
    obtain ⟨v,_,info⟩ := rest.member he
    have sep : Separate e xs[i].notes := by
      simp [order] at he
      rcases he with ⟨x,hx,rfl⟩ | rfl
      · exact (exclusive x hx).symm
      · exact root
    exact untouched v info moved.live.valid child sep ha r mem
  refine ⟨⟨relocate moved.extracted ?_,reborrow moved.live same,?_,?_⟩,child.preserve same⟩
  · intro k hk
    apply (Pages.erase_ok n _).frame
    intro r hr
    apply space r _ k hk
    obtain ⟨e,he,mem⟩ := List.mem_flatMap.mp hr
    simp [order] at he
    rcases he with ⟨x,hx,rfl⟩ | rfl
    · exact List.mem_flatMap.mpr ⟨x.notes,by
        simp [order]; exact .inl ⟨x,(List.eraseIdx_sublist xs i).subset hx,rfl⟩,mem⟩
    · exact List.mem_flatMap.mpr ⟨d,by simp [order],mem⟩
  · intro a ha
    exact gone (e:=d.shorter) (by simp [order]) ha
  · intro x hx a ha
    exact gone (e:=x.notes) (by simp [order]; exact .inl ⟨x,hx,rfl⟩) ha

/-- Reclaim the entire remaining queue, read the selected record from
its output place, and re-run the installed scoring code after reclamation.
The original application's next operation is push, not this stress test. -/
theorem transfer_and_drop {m ids rbp d xs i image count}
    (checked : Buffer.checks image = true) (release : checks image = true)
    (loop : Score.matchesScore image = true) (rank : Call.matchesMidi image = true)
    (stack : 272 ≤ rbp ∧ rbp < modulus) (ready : Ready m ids d xs)
    (ptr : load m (rbp-24) = some d.ptr) (pos : load m (rbp-192) = some i)
    (h : i < xs.length) (vacant : Vacant m d xs (rbp-272))
    (space : StackSpace d xs (rbp-272)) (limit : xs[i].attacks.length ≤ 8192)
    (enough : (requests d.shorter (xs.eraseIdx i)).length ≤ count) (fits : count < modulus)
    (f : Call.Frame) (scratch : Score.Slots) (s : State) :
    let rest := xs.eraseIdx i
    let rs := requests d.shorter rest
    ∃ n retired es g, pick image m rbp = some (.done n) ∧
      Transferred m n d xs i (rbp-272) h ∧
      destroy image n d.ptr rest.length count = some (retired,count-rs.length,es) ∧
      log es = ((d.ptr :: rest.map owner).map ids).reverse ∧
      Pages.Cleared n retired rs ∧
      Survivor retired d rest (rbp-272) xs[i] ∧
      rescore image retired (rbp-272) f scratch s = some (Call.midiPC + 40,g) ∧
      (g 184).val = Examples.wins xs[i].attacks.length (Score.total xs[i].attacks)
        (f 48).val (f 64).val ∧
      leaf retired (rbp-272) = some (event ids xs[i].notes) := by
  intro rest rs
  obtain ⟨n,ran,t,_⟩ := pick_ok checked stack ready.queue ptr pos h vacant
  have after := (after_take ready vacant t).1
  obtain ⟨alive,info⟩ := kept_alive ready vacant space t
  obtain ⟨g,scored,law,_⟩ := score_after_release alive (accepts checked).1 loop rank
    f scratch s limit
  exact ⟨n,_,_,g,ran,t,destroy_ok release after enough fits,log_order after,
    Pages.erase_ok n rs,alive,scored,law,leaf_ok alive.value alive.notes.valid info⟩

end Kernel.Buffer.Release
