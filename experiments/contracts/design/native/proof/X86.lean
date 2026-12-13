import Source

/-!
A byte-level semantics for a register-only fragment of the Linux x86-64
calling convention. A program counter is the remaining suffix of executable
bytes. Only forward short jumps are admitted. The only branch inputs are CF
and ZF from CMP. A return observes RAX at the function boundary. The caller
supplies its return address and standard argument registers. We model no
other opcodes, signals, faults fetching code or behavior after the return.
-/
namespace Kernel.X86

abbrev Bytes := List Nat

inductive Instr where
  | mov (r : Nat)
  | imm (n : Nat)
  | sub (r : Nat)
  | cmp (left right : Nat)
  | jcc (opcode distance : Nat)
  | ret
  deriving Repr

/-- Decode using the architectural register numbers in the ModR/M byte.
Only register-direct CMP and RAX destinations for MOV and SUB are used.
The branch opcodes 72h through 77h are unsigned comparisons and equality. -/
def decode : Bytes → Option (Instr × Bytes)
  | 0x48 :: 0x39 :: m :: rest =>
    if 0xc0 ≤ m ∧ m < 256 then some (.cmp (m % 8) (m / 8 % 8), rest) else none
  | 0x48 :: 0x89 :: m :: rest =>
    if 0xc0 ≤ m ∧ m < 256 ∧ m % 8 = 0 then some (.mov (m / 8 % 8), rest) else none
  | 0x48 :: 0x29 :: m :: rest =>
    if 0xc0 ≤ m ∧ m < 256 ∧ m % 8 = 0 then some (.sub (m / 8 % 8), rest) else none
  | 0xb8 :: a :: b :: c :: d :: rest =>
    some (.imm (a + 256 * (b + 256 * (c + 256 * d))), rest)
  | 0xc3 :: rest => some (.ret, rest)
  | op :: n :: rest =>
    if 0x72 ≤ op ∧ op ≤ 0x77 ∧ n < 128 then some (.jcc op n, rest) else none
  | _ => none

structure State where
  args : Args
  rax : Nat
  cf : Bool
  zf : Bool

/-- Only these four read-only registers are operands in accepted code. -/
def read (e : Args) : Nat → Option Nat
  | 7 => some (word e .a)  -- RDI
  | 6 => some (word e .b)  -- RSI
  | 2 => some (word e .c)  -- RDX
  | 1 => some (word e .d)  -- RCX
  | _ => none

def taken (s : State) : Nat → Bool
  | 0x72 => s.cf
  | 0x73 => !s.cf
  | 0x74 => s.zf
  | 0x75 => !s.zf
  | 0x76 => s.cf || s.zf
  | 0x77 => !(s.cf || s.zf)
  | _ => false

def flags (s : State) (a b : Nat) : State :=
  {s with cf := decide (a < b), zf := decide (a = b)}

/-- One unit of fuel per instruction, including RET. Falling off the
end, malformed instructions and fuel exhaustion all fail. SUB wraps. -/
def run : Nat → Bytes → State → Option Nat
  | 0, _, _ => none
  | n+1, bytes, s => do
    let (i, rest) ← decode bytes
    match i with
    | .mov r => run n rest {s with rax := ← read s.args r}
    | .imm x => run n rest {s with rax := x}
    | .sub r =>
      let x ← read s.args r
      let s' := flags s s.rax x
      run n rest {s' with rax := (s.rax + 2^64 - x) % 2^64}
    | .cmp x y => run n rest (flags s (← read s.args x) (← read s.args y))
    | .jcc op d => run n (if taken s op then rest.drop d else rest) s
    | .ret => some s.rax

end Kernel.X86
