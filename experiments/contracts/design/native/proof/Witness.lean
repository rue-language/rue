import CheckRelease

/-! Non-vacuity. An actual queue, its two-word frame input, a detached
result place, and an overlapping left shift. Index zero owns one note.
Both siblings have equal payloads but distinct empty buffers. -/
namespace Kernel.Buffer.Witness
open Shift

def rbp := 0x70000
def root : Desc := ⟨0x10000, 3, 3, 24, 0x20000⟩
def picked : Track := ⟨7,3,⟨0x30000, 1, 1, 24, 0x40000⟩,[⟨17,71,99⟩]⟩
def next : Track := ⟨8,4,⟨0x50000, 0, 0, 24, 0⟩,[]⟩
def last : Track := ⟨8,4,⟨0x60000, 0, 0, 24, 0⟩,[]⟩
def tracks := [picked,next,last]

def word : Nat → Nat
  | 0x10000 | 0x10008 => 3
  | 0x30000 | 0x30008 => 1
  | 0x10010 | 0x30010 | 0x50010 | 0x60010 => 24
  | 0x10018 => Release.callback
  | 0x30028 => 1
  | 0x50028 => 2
  | 0x60028 => 3
  | 0x10020 => 0x20000
  | 0x30020 => 0x40000
  | 0x20000 => 7
  | 0x20008 => 3
  | 0x20010 => 0x30000
  | 0x20018 | 0x20030 => 8
  | 0x20020 | 0x20038 => 4
  | 0x20028 => 0x50000
  | 0x20040 => 0x60000
  | 0x40000 => 17
  | 0x40008 => 71
  | 0x40010 => 99
  | 0x6ffe8 => 0x10000
  | _ => 0

def mem : Memory := fun a => some (Fin.ofNat 256 (word (a-a%8) / 256^(a%8)))

set_option maxRecDepth 4096
set_option maxHeartbeats 1500000

theorem prepared : ready mem root tracks 0 (rbp-272) = true := by decide

-- The same tree cannot be used as its own output storage.
theorem alias_rejected : ready mem root tracks 0 0x40000 = false := by decide

theorem overlap {image} (ok : checks image = true) :
    ∃ n, pick image mem rbp = some (.done n) ∧
      Transferred mem n root tracks 0 (rbp-272) (by decide) ∧
      Survivor (discard n root.shorter [next,last]) root [next,last] (rbp-272) picked := by
  obtain ⟨h,q,v⟩ := of_decide_eq_true prepared
  exact pick_ok (rbp:=rbp) (i:=0) ok (by decide) q (by rfl) (by rfl) h v

def ids (p : Nat) := if p = 0x60000 then 3 else if p = 0x50000 then 2 else if p = 0x30000 then 1 else 0

theorem release_ready : Release.Ready mem ids root tracks := by
  obtain ⟨_,q,_⟩ := of_decide_eq_true prepared
  refine ⟨q,by decide,?_⟩
  simp only [tracks,List.mem_cons,List.not_mem_nil,or_false]
  rintro t (rfl | rfl | rfl) <;> decide

theorem stack_safe : Release.StackSpace root tracks (rbp-272) := by
  intro r member k hk
  change r ∈ [(0x60000,48),(0x50000,48),(0x40000,24),(0x30000,48),
    (0x20000,72),(0x10000,48)] at member
  simp only [List.mem_cons,List.not_mem_nil,or_false] at member
  rcases member with rfl | rfl | rfl | rfl | rfl | rfl <;>
    simp [Pages.covers,Pages.rounded,rbp] <;> omega

-- Byte-level separation alone is insufficient. This place is clear of
-- every object but shares the descriptor page that munmap must retire.
theorem padding : Vacant mem root tracks 0x10080 ∧ ¬Release.StackSpace root tracks 0x10080 := by
  refine ⟨by decide,fun space => ?_⟩
  exact space (root.ptr,48) (by decide) 0 (by decide) (by decide)

theorem concrete_drop {image} (ok : Release.checks image = true) :
    ∃ n es, Release.destroy image mem root.ptr 3 6 = some (n,0,es) ∧
      Release.log es = [3,2,1,0] ∧ (Release.log es).Nodup ∧
      ∀ k, k < 24 → n (rbp-272+k) = mem (rbp-272+k) := by
  have ran := Release.destroy_ok (count:=6) ok release_ready (by decide) (by decide)
  have order := Release.log_order release_ready
  change Release.log (Release.events ids root tracks) = [3,2,1,0] at order
  refine ⟨Pages.erase mem (Release.requests root tracks),Release.events ids root tracks,
    ran,order,?_,?_⟩
  · rw [order]; decide
  · exact fun k hk => (Pages.erase_ok _ _).frame _ (fun r hr => stack_safe r hr k hk)

end Kernel.Buffer.Witness
