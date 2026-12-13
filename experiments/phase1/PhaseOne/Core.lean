import PhaseOne.Fresh

/-! The conditions for calling an instruction set a resource-aware SSA
instance. The component theorems intentionally assume only what they
need. In particular an instruction may be type-safe and still overwrite
an SSA binding. -/
namespace PhaseOne

variable {F K V R W Op Key : Type}

structure SSA (c : Checker F K Op) (m : Sem V R W Op)
    (fv : F → V → Prop) (fr : K → R → Prop) (good : W → List R → Prop) : Prop
    extends Laws c m fv fr good where
  static : c.Fresh
  dynamic : m.Fresh

theorem Lease.ssa : SSA checker monitor val right Good :=
  ⟨laws,freshChecker,freshMonitor⟩

theorem Packet.ssa {a d : Budget} (cover : a.covers d) (h : Host) :
    SSA (checker d) (machine a h) Holds Eq Good :=
  ⟨laws cover h,freshChecker _,freshMachine _ _⟩

theorem Jobs.ssa (g : Grants) (s : Sample) (roots : List Nat) :
    SSA (checker g) (sem g s) (fun _ _ => True) Eq (Good g s roots) :=
  ⟨laws _ _ _,freshChecker _,freshSem _ _⟩

theorem Stored.ssa {A B S E : Type} {p : Provider A B S E} (proof : Verified p)
    (reserve : List Nat) (initial : Bytes) :
    SSA (checker reserve) (machine p) hasType Eq (Good p reserve initial) :=
  ⟨laws proof _ _,freshChecker _,freshMachine _⟩

/-- Local reasoning for disjoint resources. Frame keys may be nested
arbitrarily inside an opaque piece of state. None is available locally.
The extended execution has the same observable active state and the
entire initial frame, still disjoint. The frame is inert. -/
theorem SSA.frame {c : Checker F K Op} {m : Sem V R W Op}
    {fv : F → V → Prop} {fr : K → R → Prop} {good : W → List R → Prop}
    {p : Region F K Op} {l : Ledger W R Key} {s : State V R W Op}
    (inst : SSA c m fv fr good) (acc : Accounts l c m fv fr good)
    (ok : c.check p) (valid : Valid c fv fr good p s)
    {A : Type} (frame : A) (keys : A → List Key)
    (apart : (l.counts s ++ keys frame).Nodup) (n : Nat) :
    ∃ u, m.run (erase p) n s = some u ∧ Valid c fv fr good p u ∧
      (m.framed A).run (erase p) n (s.project id (·,frame)) = some (u.project id (·,frame)) ∧
      (l.counts u ++ keys frame).Nodup := by
  obtain ⟨u,h,v⟩ := inst.safe ok n valid
  obtain ⟨_,eq,stock⟩ := inst.conserve acc ok n valid
  rw [h] at eq
  cases eq
  exact ⟨u,h,v,m.frame frame h,(stock.append_right _).nodup_iff.mpr apart⟩

end PhaseOne
