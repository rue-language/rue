import Lean
import PhaseOne

/-! Check dependencies of the actual declarations loaded from the package.
    Lake and the Lean distribution are trusted. Run with lake env lean Audit.lean. -/
open Lean

run_cmd do
  let env ← getEnv
  for file in ← System.FilePath.readDir "PhaseOne" do
    if file.path.extension == some "lean" then
      let some stem := file.path.fileStem | throwError "missing file stem"
      let mod := Name.str `PhaseOne stem
      unless env.header.moduleNames.contains mod do throwError "module omitted from audit {mod}"
  let mut count : Nat := 0
  for (name, info) in env.constants do
    let some idx := env.getModuleIdxFor? name | continue
    let mod := env.header.moduleNames[idx.toNat]!
    unless (`PhaseOne).isPrefixOf mod do continue
    if let .axiomInfo _ := info then throwError "declared axiom {name}"
    if let .thmInfo _ := info then
      let axioms ← collectAxioms name
      for ax in axioms do
        unless [``propext, ``Quot.sound, ``Classical.choice].contains ax do
          throwError "{name} depends on {ax}"
      count := count + 1
  if count == 0 then throwError "no PhaseOne theorems loaded"
  logInfo m!"Audited {count} theorem declarations including generated lemmas"
