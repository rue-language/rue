import Wire

def main : IO Unit := do
  let stdin ← IO.getStdin
  let stdout ← IO.getStdout
  repeat
    let line ← stdin.getLine
    if line.isEmpty then break
    let answer := match Lean.Json.parse line >>= RueWire.request with
      | .ok j => j
      | .error e => Lean.Json.mkObj [("error", .str e)]
    stdout.putStrLn answer.compress
    stdout.flush
