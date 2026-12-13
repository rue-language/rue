import OwnershipCheck
import Echo

/-! Run the actual ownership validator in the kernel, starting with the
same JSON that drives the executable echo theorem. Check a one-instruction
mutation and connect it to the proof that the modified program leaks. -/
namespace RueEcho
open Lean (Json)

set_option maxRecDepth 20000
set_option maxHeartbeats 4000000

theorem ownership_ok : OwnershipCheck.request encoded = .ok () := by rfl'

def omitDrop : Except String Json := do
  let functions ← (← encoded.getObjVal? "functions").getArr?
  let some f := functions[2]? | throw "missing echo"
  let body ← (← f.getObjVal? "body").getArr?
  let changed := f.setObjVal! "body" (.arr (body.eraseIdxIfInBounds 3))
  return encoded.setObjVal! "functions" (.arr (functions.setIfInBounds 2 changed))

theorem decoded_leak :
    (omitDrop >>= RueWire.program) =
      .ok ([("pack", pack), ("probe", probe), ("echo", missingDrop), ("main", entry)], "main") := by
  rfl'

theorem rejected_leak :
    (omitDrop >>= OwnershipCheck.request) =
      .error "echo: invalid ownership, missing cleanup or missing return" := by
  rfl'

end RueEcho
