import PhaseZero.Device

/-!
An independent reviewer suggested a client with a shared wait. The
single-state checker rejects it. Try bounded sets of possible states at
joins instead. Every later action must work from **all** possibilities.
The loop invariant is still structural equality (including list order).
-/
namespace PhaseZero.Flow

abbrev States := List Rights

def merge (l r : States) : Option States := some (l ++ r).eraseDups

def transfer (a : Op) (ss : States) : Option States :=
  (ss.mapM (rule a)).map List.eraseDups

def active (ss : States) := ss.all awake

def acceptsAll (b : Program) : Bool :=
  decide (b.analyze merge active transfer [entry] = some [entry])

def AnyMatch (p : Storage.Ptr) (f : Storage.Heap) (ss : States)
    (m : Machine) (v : Result) : Prop :=
  ∃ s ∈ ss, Matches p f s m v

theorem covers (p : Storage.Ptr) (f : Storage.Heap) :
    Block.Covers (AnyMatch p f) merge := by
  intro l r t eq m v h
  simp [merge] at eq
  subst t
  rcases h with ⟨s, hs, hm⟩ | ⟨s, hs, hm⟩ <;> exact ⟨s, by simp [hs], hm⟩

private theorem forEach {a : Op} {s : Rights} {ss ts : States}
    (ok : ss.mapM (rule a) = some ts) (mem : s ∈ ss) :
    ∃ t ∈ ts, rule a s = some t := by
  induction ss generalizing ts with
  | nil => contradiction
  | cons x xs ih =>
    simp only [List.mapM_cons, bind, Option.bind_eq_some_iff, pure,
      Option.some.injEq] at ok
    obtain ⟨y, hx, ys, hxs, rfl⟩ := ok
    rcases List.mem_cons.mp mem with rfl | hs
    · exact ⟨y, by simp, hx⟩
    · obtain ⟨t, ht, h⟩ := ih hxs hs
      exact ⟨t, List.mem_cons_of_mem _ ht, h⟩

theorem lifted (e : Env) (p : Storage.Ptr) (f : Storage.Heap) (apart : f p.address = none) :
    Block.Local active transfer (AnyMatch p f) (step p e) (exec e)
      (poll e) (fun v => e.stop v.round) := by
  constructor
  · rintro a ss ts m v ok ⟨s, hs, hm⟩
    simp only [transfer, Option.map_eq_some_iff] at ok
    obtain ⟨us, hu, rfl⟩ := ok
    obtain ⟨t, ht, h⟩ := forEach hu hs
    obtain ⟨m', ran, done⟩ := (primitive e p f apart).op _ _ _ _ _ h hm
    exact ⟨m', ran, t, List.mem_eraseDups.mpr ht, done⟩
  · rintro ss m v h ⟨s, hs, hm⟩
    exact (primitive e p f apart).guard s m v (List.all_eq_true.mp h s hs) hm

theorem safeAll (b : Program) (ok : acceptsAll b = true)
    (p : Storage.Ptr) (f : Storage.Heap) (apart : f p.address = none)
    (e : Env) (v : Result) :
    monitor p e b (realize p f entry v) =
      some (realize p f entry (execute e b v)) := by
  have checked : b.analyze merge active transfer [entry] = some [entry] := of_decide_eq_true ok
  obtain ⟨m, ran, s, hs, hm⟩ := Block.sound (lifted e p f apart) (covers p f) b checked
    (show AnyMatch p f [entry] (realize p f entry v) v from ⟨entry, by simp, rfl⟩)
  simp at hs
  subst s
  exact ran.trans (congrArg some hm)

/-- Same safety question, three answers. Discarding the distinction is
    tempting because both cases permit wait. Only one permits stop. -/
def shared (extra : Program := .skip) : Program :=
  .seq (.one .start)
    (.seq (.branch (.one .stop) .skip) (.seq extra (.one .wait)))

def forgetStop (l r : Rights) : Option Rights :=
  if l = ⟨.stopping, false⟩ ∧ r = ⟨.device, false⟩ then some r else Block.exactJoin l r

theorem distinction :
    accepts (shared .skip) = false ∧ acceptsAll (shared .skip) = true ∧
    acceptsAll (shared (.one .stop)) = false ∧
    (shared (.one .stop)).analyze forgetStop awake rule entry = some entry := by decide

theorem lost_request (p : Storage.Ptr) (m : Machine)
    (cpu : m.pending = none) (awake : m.asleep = false) :
    monitor p ⟨fun _ => true, fun _ => none⟩ (shared (.one .stop)) m = none := by
  cases m
  simp_all [monitor, poll, shared, Block.eval, step, guard, failure]

end PhaseZero.Flow
