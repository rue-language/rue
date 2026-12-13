import Monitor

def main : IO Unit := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    match Monitor.reply line with
    | .ok n => output.putStrLn n.compress
    | .error msg => throw (IO.userError msg)
    output.flush
