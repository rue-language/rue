import Certification

/-- The default is a JSON-lines service. Use --require for a single
(possibly pretty-printed) plan and a nonzero process exit on rejection. -/
def main (args : List String) : IO UInt32 := do
  let input ← IO.getStdin
  let output ← IO.getStdout
  if args == ["--require"] then
    let (ok, result) := RueDerive.reply (← input.readToEnd)
    output.putStrLn result.compress
    return if ok then 0 else 1
  if !args.isEmpty then
    (← IO.getStderr).putStrLn "usage: rue-check [--require]"
    return 2
  repeat
    let line ← input.getLine
    if line.isEmpty then break
    output.putStrLn (RueDerive.reply line).2.compress
    output.flush
  return 0
