import RueGold.Laws

/-! Emit the checked scalar interchange format. Replaying a certificate
checks the bytes as well as the term. The only source spelling retained
is an ASCII function identifier, supplied after validation. -/
namespace RueGold.Wire

def operator : Op → String
  | .add => "+"
  | .sub => "-"
  | .mul => "*"
  | .div => "/"
  | .rem => "%"

def relation : Cmp → String
  | .lt => "<"
  | .le => "<="
  | .gt => ">"
  | .ge => ">="
  | .eq => "=="
  | .ne => "!="

-- Offset the cost of kernel reduction by constructing a single list of
-- UTF-8 bytes. A node extends its suffix without copying its children.
private abbrev Builder := List UInt8 → List UInt8
private def emit (s : String) : Builder := (s.toUTF8.data.toList ++ ·)
private def num (n : Nat) : Builder := emit (toString n)
private def interval (r : Interval) : Builder :=
  emit "[" ∘ num r.lo ∘ emit "," ∘ num r.hi ∘ emit "]"
private def intervals : List Interval → Builder
  | [] => id
  | [x] => interval x
  | x :: xs => interval x ∘ emit "," ∘ intervals xs

private def expression : Expr → Builder
  | .var k => emit "[\"var\"," ∘ num k ∘ emit "]"
  | .lit n => emit "[\"lit\"," ∘ num n ∘ emit "]"
  | .bin op a b => emit "[\"bin\",\"" ∘ emit (operator op) ∘ emit "\"," ∘
      expression a ∘ emit "," ∘ expression b ∘ emit "]"
  | .letE a b => emit "[\"let\"," ∘ expression a ∘ emit "," ∘ expression b ∘ emit "]"
  | .branch c a b y n => emit "[\"if\",\"" ∘ emit (relation c) ∘ emit "\"," ∘
      expression a ∘ emit "," ∘ expression b ∘ emit "," ∘
      expression y ∘ emit "," ∘ expression n ∘ emit "]"

def encode (name : String) (marked : Bool) (p : Program) : List UInt8 :=
  (emit "{\"function\":\"" ∘ emit name ∘ emit "\",\"no_panic\":" ∘
    emit (toString marked) ∘ emit ",\"requires\":[" ∘ intervals p.inputs ∘
    emit "],\"ensures\":" ∘ interval p.post ∘ emit ",\"body\":" ∘
    expression p.body ∘ emit "}\n") []

end RueGold.Wire
