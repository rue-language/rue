import RueData.Core

namespace RueData
open RueFlow (Fault)

/-- Both the decoder and expression evaluator use these constructors.
A shape error and a failed refinement are distinguished. -/
def makeRecord (schema : Schema) (name : String) (fields : List Value) : Except Fault Value := do
  let some d := getDecl schema name | throw .type
  if d.isEnum || d.members.length != fields.length then throw .type
  if !fieldsOk d.members fields then throw .invariant
  return .record name fields

def makeVariant (schema : Schema) (name tag : String) (payload : Option Value) :
    Except Fault Value := do
  let some d := getDecl schema name | throw .type
  if !d.isEnum then throw .type
  let some m := d.member tag | throw .type
  if !m.accepts payload then throw .invariant
  return .variant name tag payload

def project (schema : Schema) (base : Value) (field : String) : Except Fault Value := do
  let .record name xs := base | throw .type
  let some d := getDecl schema name | throw .type
  if d.isEnum then throw .type
  let some item := getField field d.members xs | throw .type
  return item

def lookupArm (arms : List Arm) (tag : String) : Option Arm :=
  arms.find? (·.tag == tag)

end RueData
