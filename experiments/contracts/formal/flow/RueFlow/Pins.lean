import RueFlow.Core

/-! Closed, call-free example bodies. The recognition lemmas tie the parsed
formal input to the exact function used by each proof. -/
namespace RueFlow.Pins

def containsZero : Fn :=
  ⟨"contains_zero", [⟨"xs", .slice .u8, domain .u64⟩], .bool, domain .bool, false, false,
    .block [
      .mutable "found" .bool (domain .bool) (.boolean false),
      .loop "i" (.number 0) (.len "xs")
        (.block [.assign "found" (.or (.name "found") (.binary .eq
          (.index "xs" (.name "i")) (.cast .u8 (.number 0))))] (.number 0))
    ] (.name "found")⟩

def isContainsZero : Fn → Bool
  | ⟨"contains_zero", [⟨"xs", .slice .u8, ⟨0, 18446744073709551615⟩⟩],
     .bool, ⟨0,1⟩, false, false,
     .block [
       .mutable "found" .bool ⟨0,1⟩ (.boolean false),
       .loop "i" (.number 0) (.len "xs")
         (.block [.assign "found" (.or (.name "found") (.binary .eq
           (.index "xs" (.name "i")) (.cast .u8 (.number 0))))] (.number 0))
     ] (.name "found")⟩ => true
  | _ => false

theorem containsZero_ok (f : Fn) (h : isContainsZero f = true) : f = containsZero := by
  unfold isContainsZero at h
  split at h
  · rfl
  · contradiction

def luma : Fn :=
  let parameter := fun k => Param.mk k (.atom .u16) (domain .u16)
  let term := fun name weight => Expr.binary .mul (.cast .u32 (.name name)) (.cast .u32 (.number weight))
  let sum := Expr.binary .add (.binary .add (term "r" 299) (term "g" 587)) (term "b" 114)
  ⟨"luma", [parameter "r", parameter "g", parameter "b"], .u16, domain .u16, false, false,
    .block [.bind "sum" sum]
      (.cast .u16 (.binary .div (.binary .add (.name "sum") (.cast .u32 (.number 500)))
            (.cast .u32 (.number 1000))))⟩

def isLuma : Fn → Bool
  | ⟨"luma", [⟨"r", .atom .u16, ⟨0,65535⟩⟩, ⟨"g", .atom .u16, ⟨0,65535⟩⟩,
              ⟨"b", .atom .u16, ⟨0,65535⟩⟩], .u16, ⟨0,65535⟩, false, false,
     .block [.bind "sum" (.binary .add (.binary .add
       (.binary .mul (.cast .u32 (.name "r")) (.cast .u32 (.number 299)))
       (.binary .mul (.cast .u32 (.name "g")) (.cast .u32 (.number 587))))
       (.binary .mul (.cast .u32 (.name "b")) (.cast .u32 (.number 114)))) ]
        (.cast .u16 (.binary .div (.binary .add (.name "sum") (.cast .u32 (.number 500)))
          (.cast .u32 (.number 1000))))⟩ => true
  | _ => false

theorem luma_ok (f : Fn) (h : isLuma f = true) : f = luma := by
  unfold isLuma at h
  split at h
  · rfl
  · contradiction

end RueFlow.Pins
