import RueData.Wire
import RueData.Sample
import Lean.Data.Json.Elab

/-! A correspondence check at the model's JSON boundary. The kernel proves
that decoding this JSON *value* produces the very program in Sample.lean.
Parsing text is separate. A build-time test checks the serialized fixture. -/
namespace RueData.Sample
open Lean.Json

def encoded : Lean.Json := json% {
  "types": [
    ["struct","Sample",[["channel","u8",0,255],["reading","u16",0,65535]]],
    ["enum","Entry",[["Empty",null,0,18446744073709551615],
                     ["Ready","Sample",0,18446744073709551615],
                     ["Failed","u32",0,4294967295]]]],
  "functions": [{
    "name":"latest", "params":[["item","Entry"]], "result":"u16",
    "requires":[[0,18446744073709551615]], "ensures":[0,65535],
    "bang":false, "console":false,
    "body":["block",[
      ["let","log",["array","Entry",[["variant","Entry","Empty",null],["name","item"]]]]],
      ["match",["index","log",["number",1]],"Entry",[
        ["Ready","s",["block",[],["field",["name","s"],"reading"]]],
        ["Failed","code",["block",[],["cast","u16",["number",0]]]],
        ["Empty",null,["block",[],["cast","u16",["number",0]]]]]]]
  }]
}

set_option maxRecDepth 12000 in
set_option maxHeartbeats 2000000 in
theorem decoded : Request.program encoded = .ok program := by rfl

#guard (Lean.Json.parse (include_str "../examples/sample.json")).toOption == some encoded

end RueData.Sample
