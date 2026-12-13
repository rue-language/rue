import Validate

/-! Exact ELF64 file and program headers for the experimental backend.
No general ELF parser or model of the Linux loader is needed. -/
namespace Kernel.Layout
open X86

def le (width value : Nat) : Bytes :=
  (List.range width).map fun i => value / 256^i % 256

def base := 0x400000
def globals := 0x20000000
def page := 4096

def segment (kind flags address file memory alignment : Nat) : Bytes :=
  le 4 kind ++ le 4 flags ++ le 8 0 ++ le 8 address ++ le 8 address ++
  le 8 file ++ le 8 memory ++ le 8 alignment

/-- The only accepted layout has no interpreter, no section table and
exactly three program headers. The first mapping includes the entire
file and the entry point immediately follows the validated function. -/
def header (size codeSize : Nat) : Bytes :=
  [0x7f,69,76,70,2,1,1] ++ List.replicate 9 0 ++
  le 2 2 ++ le 2 62 ++ le 4 1 ++ le 8 (base + page + codeSize) ++ le 8 64 ++
  le 8 0 ++ le 4 0 ++ le 2 64 ++ le 2 56 ++ le 2 3 ++ List.replicate 6 0 ++
  segment 1 5 base size size page ++          -- RX PT_LOAD
  segment 1 6 globals 0 page page ++          -- RW PT_LOAD, zero-filled
  segment 0x6474e551 6 0 0 0 16             -- RW PT_GNU_STACK

def matchesHeader (bytes : Bytes) (size codeSize : Nat) : Bool :=
  decide (bytes = header size codeSize ∧ page + codeSize < size ∧ base + size ≤ globals)

def check (image code : Bytes) : Bool :=
  matchesHeader (image.take 232) image.length code.length

theorem mapped {image code : Bytes} (ok : check image code = true) :
    image.take 232 = header image.length code.length ∧
    base + page + code.length < base + image.length ∧
    base + image.length ≤ globals := by
  simp only [check, matchesHeader, decide_eq_true_eq] at ok
  exact ⟨ok.1, by omega, ok.2.2⟩

end Kernel.Layout
