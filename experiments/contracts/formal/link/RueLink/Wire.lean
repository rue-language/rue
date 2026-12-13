import RueLink.Core

/-! Canonical UTF-8 reconstruction of a checked call-core export.
Every admitted function is marked no_panic. Function names are validated
ASCII identifiers. Callee ordinals index the production declarations. -/
namespace RueLink.Wire
open RueGold

-- A builder prepends its bytes to a suffix, avoiding repeated copies
-- of nested expressions when the kernel reduces the encoder.
private abbrev Builder := List UInt8 → List UInt8
private def emit (s : String) : Builder := (s.toUTF8.data.toList ++ ·)
private def num (n : Nat) : Builder := emit (toString n)
private def interval (r : Interval) : Builder :=
  emit "[" ∘ num r.lo ∘ emit "," ∘ num r.hi ∘ emit "]"
private def intervals : List Interval → Builder
  | [] => id
  | [x] => interval x
  | x :: xs => interval x ∘ emit "," ∘ intervals xs

mutual
private def expression : Term → Builder
  | .var k => emit "[\"var\"," ∘ num k ∘ emit "]"
  | .lit n => emit "[\"lit\"," ∘ num n ∘ emit "]"
  | .bin op a b => emit "[\"bin\",\"" ∘ emit (RueGold.Wire.operator op) ∘ emit "\"," ∘
      expression a ∘ emit "," ∘ expression b ∘ emit "]"
  | .letE a b => emit "[\"let\"," ∘ expression a ∘ emit "," ∘ expression b ∘ emit "]"
  | .branch c a b y n => emit "[\"if\",\"" ∘ emit (RueGold.Wire.relation c) ∘ emit "\"," ∘
      expression a ∘ emit "," ∘ expression b ∘ emit "," ∘
      expression y ∘ emit "," ∘ expression n ∘ emit "]"
  | .call k args => emit "[\"call\"," ∘ num k ∘ emit ",[" ∘ arguments args ∘ emit "]]"

private def arguments : Args → Builder
  | .nil => id
  | .cons x .nil => expression x
  | .cons x xs => expression x ∘ emit "," ∘ arguments xs
end

def encode (f : Func) : List UInt8 :=
  (emit "{\"function\":\"" ∘ emit f.name ∘ emit "\",\"no_panic\":" ∘
    emit "true" ∘ emit ",\"requires\":[" ∘ intervals f.sig.inputs ∘
    emit "],\"ensures\":" ∘ interval f.sig.post ∘ emit ",\"body\":" ∘
    expression f.body ∘ emit "}\n") []

end RueLink.Wire
