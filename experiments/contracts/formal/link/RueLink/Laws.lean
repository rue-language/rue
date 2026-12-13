import RueLink.Link
import RueLink.Calendar

/-! Local obligations, independent of how the bodies are compiled. Each
caller may appeal only to the mathematical meanings of its direct callees. -/
namespace RueLink

def calendar : Models
  | 0, [y, m, d] => Calendar.ordinal y m d
  | 1, [y] => Calendar.beforeYear y
  | 2, [y, m] => Calendar.beforeMonth y m
  | 3, [offset] => (153 * offset + 2) / 5
  | 4, [y, m] => Calendar.daysInMonth y m
  | 5, [y] => Calendar.leap y
  | _, _ => 0

def percentage : Models
  | 1, [part, total] => if total = 0 then 0 else min 100 (part * 100 / total)
  | 2, [n, d] => n / d
  | 3, [n] => min 100 n
  | _, _ => 0

theorem month_limit (y m : Nat) : Calendar.daysInMonth y m ≤ 31 := by
  unfold Calendar.daysInMonth Calendar.leap
  repeat' first | split | omega

/-- The public entry accepts all words, including coordinates that
are impossible dates. -/
theorem full_domain (y m d : Nat) (hy : y ≤ RueGold.maxWord)
    (hm : m ≤ RueGold.maxWord) (hd : d ≤ RueGold.maxWord) :
    RueGold.Fits [RueGold.word, RueGold.word, RueGold.word] [y, m, d] :=
  ⟨⟨Nat.zero_le _, hy, hy⟩, ⟨Nat.zero_le _, hm, hm⟩, ⟨Nat.zero_le _, hd, hd⟩, trivial⟩

end RueLink
