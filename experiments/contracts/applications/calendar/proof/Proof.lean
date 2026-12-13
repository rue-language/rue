import RueLink
open RueLink

namespace Replay

set_option maxRecDepth 8192
set_option maxHeartbeats 1200000

def w0 : World := empty
theorem sound0 : Sound w0 := start
theorem exact0 : ModelsAgree calendar w0.source := start_models calendar

def fn5 : Func :=
  ⟨5, "leap", ⟨[⟨1, 9999⟩], ⟨0, 1⟩⟩,
    (.branch .eq (.bin .rem (.var 0) (.lit 400)) (.lit 0) (.lit 1) (.branch .eq (.bin .rem (.var 0) (.lit 100)) (.lit 0) (.lit 0) (.branch .eq (.bin .rem (.var 0) (.lit 4)) (.lit 0) (.lit 1) (.lit 0))))⟩

theorem export5 : Wire.encode fn5 =
    (["{\"function\":\"lea",
      "p\",\"no_panic\":tr",
      "ue,\"requires\":[[",
      "1,9999]],\"ensure",
      "s\":[0,1],\"body\":",
      "[\"if\",\"==\",[\"bin",
      "\",\"%\",[\"var\",0],",
      "[\"lit\",400]],[\"l",
      "it\",0],[\"lit\",1]",
      ",[\"if\",\"==\",[\"bi",
      "n\",\"%\",[\"var\",0]",
      ",[\"lit\",100]],[\"",
      "lit\",0],[\"lit\",0",
      "],[\"if\",\"==\",[\"b",
      "in\",\"%\",[\"var\",0",
      "],[\"lit\",4]],[\"l",
      "it\",0],[\"lit\",1]",
      ",[\"lit\",0]]]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

def code5 : List UInt8 :=
  [2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 144, 1, 0, 0, 0, 0,
   0, 0, 20, 1, 0, 0, 0, 0, 0, 0, 0, 0, 32, 1, 1, 0,
   0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0,
   1, 100, 0, 0, 0, 0, 0, 0, 0, 20, 1, 0, 0, 0, 0, 0,
   0, 0, 0, 32, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0,
   0, 0, 0, 0, 0, 0, 0, 1, 4, 0, 0, 0, 0, 0, 0, 0,
   20, 1, 0, 0, 0, 0, 0, 0, 0, 0, 32, 1, 1, 0, 0, 0,
   0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
   0, 0]

theorem step5 : Step w0.contracts fn5 code5 := by
  constructor <;> decide +kernel

def w1 := install w0 fn5 code5
theorem sound1 : Sound w1 := link sound0 step5

set_option linter.unusedSimpArgs false in
theorem law5 : Implements calendar fn5 := by
  intro xs fits
  match xs with
  | [] | _ :: _ :: _ => simp [fn5, RueGold.Fits] at fits
  | [y] =>
    simp [fn5, mathEval, mathArgs, mathOp, RueGold.test, calendar, Calendar.leap]
    all_goals repeat' first | split | omega

theorem exact1 : ModelsAgree calendar w1.source :=
  link_models exact0 law5

def fn4 : Func :=
  ⟨4, "days_in_month", ⟨[⟨1, 9999⟩, ⟨1, 12⟩], ⟨28, 31⟩⟩,
    (.branch .eq (.var 1) (.lit 2) (.bin .add (.lit 28) (.call 5 (.cons (.var 0) .nil))) (.branch .eq (.var 1) (.lit 4) (.lit 30) (.branch .eq (.var 1) (.lit 6) (.lit 30) (.branch .eq (.var 1) (.lit 9) (.lit 30) (.branch .eq (.var 1) (.lit 11) (.lit 30) (.lit 31))))))⟩

theorem export4 : Wire.encode fn4 =
    (["{\"function\":\"day",
      "s_in_month\",\"no_",
      "panic\":true,\"req",
      "uires\":[[1,9999]",
      ",[1,12]],\"ensure",
      "s\":[28,31],\"body",
      "\":[\"if\",\"==\",[\"v",
      "ar\",1],[\"lit\",2]",
      ",[\"bin\",\"+\",[\"li",
      "t\",28],[\"call\",5",
      ",[[\"var\",0]]]],[",
      "\"if\",\"==\",[\"var\"",
      ",1],[\"lit\",4],[\"",
      "lit\",30],[\"if\",\"",
      "==\",[\"var\",1],[\"",
      "lit\",6],[\"lit\",3",
      "0],[\"if\",\"==\",[\"",
      "var\",1],[\"lit\",9",
      "],[\"lit\",30],[\"i",
      "f\",\"==\",[\"var\",1",
      "],[\"lit\",11],[\"l",
      "it\",30],[\"lit\",3",
      "1]]]]]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

def code4 : List UInt8 :=
  [2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, 0,
   0, 0, 32, 1, 28, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0,
   0, 0, 0, 0, 0, 5, 5, 0, 0, 0, 0, 0, 0, 0, 1, 0,
   0, 0, 0, 0, 0, 0, 16, 0, 2, 1, 0, 0, 0, 0, 0, 0,
   0, 1, 4, 0, 0, 0, 0, 0, 0, 0, 32, 1, 30, 0, 0, 0,
   0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 6,
   0, 0, 0, 0, 0, 0, 0, 32, 1, 30, 0, 0, 0, 0, 0, 0,
   0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 9, 0, 0, 0,
   0, 0, 0, 0, 32, 1, 30, 0, 0, 0, 0, 0, 0, 0, 0, 2,
   1, 0, 0, 0, 0, 0, 0, 0, 1, 11, 0, 0, 0, 0, 0, 0,
   0, 32, 1, 30, 0, 0, 0, 0, 0, 0, 0, 0, 1, 31, 0, 0,
   0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]

theorem step4 : Step w1.contracts fn4 code4 := by
  constructor <;> decide +kernel

def w2 := install w1 fn4 code4
theorem sound2 : Sound w2 := link sound1 step4

set_option linter.unusedSimpArgs false in
theorem law4 : Implements calendar fn4 := by
  intro xs fits
  match xs with
  | [] | [_] | _ :: _ :: _ :: _ => simp [fn4, RueGold.Fits] at fits
  | [y, m] =>
    simp [fn4, mathEval, mathArgs, mathOp, RueGold.test, calendar, Calendar.daysInMonth]
    all_goals repeat' first | split | omega

theorem exact2 : ModelsAgree calendar w2.source :=
  link_models exact1 law4

def fn1 : Func :=
  ⟨1, "before_year", ⟨[⟨1, 9999⟩], ⟨0, 3651800⟩⟩,
    (.branch .eq (.var 0) (.lit 1) (.lit 0) (.letE (.bin .sub (.var 0) (.lit 1)) (.bin .sub (.bin .add (.bin .add (.bin .mul (.lit 365) (.var 0)) (.bin .div (.var 0) (.lit 4))) (.bin .div (.var 0) (.lit 400))) (.bin .div (.var 0) (.lit 100)))))⟩

theorem export1 : Wire.encode fn1 =
    (["{\"function\":\"bef",
      "ore_year\",\"no_pa",
      "nic\":true,\"requi",
      "res\":[[1,9999]],",
      "\"ensures\":[0,365",
      "1800],\"body\":[\"i",
      "f\",\"==\",[\"var\",0",
      "],[\"lit\",1],[\"li",
      "t\",0],[\"let\",[\"b",
      "in\",\"-\",[\"var\",0",
      "],[\"lit\",1]],[\"b",
      "in\",\"-\",[\"bin\",\"",
      "+\",[\"bin\",\"+\",[\"",
      "bin\",\"*\",[\"lit\",",
      "365],[\"var\",0]],",
      "[\"bin\",\"/\",[\"var",
      "\",0],[\"lit\",4]]]",
      ",[\"bin\",\"/\",[\"va",
      "r\",0],[\"lit\",400",
      "]]],[\"bin\",\"/\",[",
      "\"var\",0],[\"lit\",",
      "100]]]]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

def code1 : List UInt8 :=
  [2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0,
   0, 0, 32, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0,
   0, 0, 0, 0, 0, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 17,
   3, 1, 109, 1, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0,
   0, 0, 0, 18, 2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 4, 0,
   0, 0, 0, 0, 0, 0, 19, 16, 2, 0, 0, 0, 0, 0, 0, 0,
   0, 1, 144, 1, 0, 0, 0, 0, 0, 0, 19, 16, 2, 0, 0, 0,
   0, 0, 0, 0, 0, 1, 100, 0, 0, 0, 0, 0, 0, 0, 19, 17,
   4, 0, 0]

theorem step1 : Step w2.contracts fn1 code1 := by
  constructor <;> decide +kernel

def w3 := install w2 fn1 code1
theorem sound3 : Sound w3 := link sound2 step1

set_option linter.unusedSimpArgs false in
theorem law1 : Implements calendar fn1 := by
  intro xs fits
  match xs with
  | [] | _ :: _ :: _ => simp [fn1, RueGold.Fits] at fits
  | [y] =>
    simp [fn1, mathEval, mathArgs, mathOp, RueGold.test, calendar, Calendar.beforeYear]
    all_goals repeat' first | split | omega

theorem exact3 : ModelsAgree calendar w3.source :=
  link_models exact2 law1

def fn3 : Func :=
  ⟨3, "since_march", ⟨[⟨0, 9⟩], ⟨0, 275⟩⟩,
    (.bin .div (.bin .add (.bin .mul (.lit 153) (.var 0)) (.lit 2)) (.lit 5))⟩

theorem export3 : Wire.encode fn3 =
    (["{\"function\":\"sin",
      "ce_march\",\"no_pa",
      "nic\":true,\"requi",
      "res\":[[0,9]],\"en",
      "sures\":[0,275],\"",
      "body\":[\"bin\",\"/\"",
      ",[\"bin\",\"+\",[\"bi",
      "n\",\"*\",[\"lit\",15",
      "3],[\"var\",0]],[\"",
      "lit\",2]],[\"lit\",",
      "5]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

def code3 : List UInt8 :=
  [1, 153, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0,
   0, 0, 18, 1, 2, 0, 0, 0, 0, 0, 0, 0, 16, 1, 5, 0,
   0, 0, 0, 0, 0, 0, 19, 0]

theorem step3 : Step w3.contracts fn3 code3 := by
  constructor <;> decide +kernel

def w4 := install w3 fn3 code3
theorem sound4 : Sound w4 := link sound3 step3

set_option linter.unusedSimpArgs false in
theorem law3 : Implements calendar fn3 := by
  intro xs fits
  match xs with
  | [] | _ :: _ :: _ => simp [fn3, RueGold.Fits] at fits
  | [y] =>
    simp [fn3, mathEval, mathArgs, mathOp, RueGold.test, calendar]
    all_goals repeat' first | split | omega

theorem exact4 : ModelsAgree calendar w4.source :=
  link_models exact3 law3

def fn2 : Func :=
  ⟨2, "before_month", ⟨[⟨1, 9999⟩, ⟨1, 12⟩], ⟨0, 335⟩⟩,
    (.branch .le (.var 1) (.lit 2) (.bin .mul (.bin .sub (.var 1) (.lit 1)) (.lit 31)) (.bin .add (.bin .add (.call 3 (.cons (.bin .sub (.var 1) (.lit 3)) .nil)) (.lit 59)) (.call 5 (.cons (.var 0) .nil))))⟩

theorem export2 : Wire.encode fn2 =
    (["{\"function\":\"bef",
      "ore_month\",\"no_p",
      "anic\":true,\"requ",
      "ires\":[[1,9999],",
      "[1,12]],\"ensures",
      "\":[0,335],\"body\"",
      ":[\"if\",\"<=\",[\"va",
      "r\",1],[\"lit\",2],",
      "[\"bin\",\"*\",[\"bin",
      "\",\"-\",[\"var\",1],",
      "[\"lit\",1]],[\"lit",
      "\",31]],[\"bin\",\"+",
      "\",[\"bin\",\"+\",[\"c",
      "all\",3,[[\"bin\",\"",
      "-\",[\"var\",1],[\"l",
      "it\",3]]]],[\"lit\"",
      ",59]],[\"call\",5,",
      "[[\"var\",0]]]]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

def code2 : List UInt8 :=
  [2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 2, 0, 0, 0, 0, 0,
   0, 0, 35, 2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 1, 0, 0,
   0, 0, 0, 0, 0, 17, 1, 31, 0, 0, 0, 0, 0, 0, 0, 18,
   0, 2, 1, 0, 0, 0, 0, 0, 0, 0, 1, 3, 0, 0, 0, 0,
   0, 0, 0, 17, 5, 3, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0,
   0, 0, 0, 0, 0, 1, 59, 0, 0, 0, 0, 0, 0, 0, 16, 2,
   0, 0, 0, 0, 0, 0, 0, 0, 5, 5, 0, 0, 0, 0, 0, 0,
   0, 1, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0]

theorem step2 : Step w4.contracts fn2 code2 := by
  constructor <;> decide +kernel

def w5 := install w4 fn2 code2
theorem sound5 : Sound w5 := link sound4 step2

set_option linter.unusedSimpArgs false in
theorem law2 : Implements calendar fn2 := by
  intro xs fits
  match xs with
  | [] | [_] | _ :: _ :: _ :: _ => simp [fn2, RueGold.Fits] at fits
  | [y, m] =>
    simp [fn2, mathEval, mathArgs, mathOp, RueGold.test, calendar, Calendar.beforeMonth]
    all_goals repeat' first | split | omega

theorem exact5 : ModelsAgree calendar w5.source :=
  link_models exact4 law2

def fn0 : Func :=
  ⟨0, "ordinal", ⟨[⟨0, 18446744073709551615⟩, ⟨0, 18446744073709551615⟩, ⟨0, 18446744073709551615⟩], ⟨0, 3652200⟩⟩,
    (.branch .eq (.var 0) (.lit 0) (.lit 0) (.branch .gt (.var 0) (.lit 9999) (.lit 0) (.branch .eq (.var 1) (.lit 0) (.lit 0) (.branch .gt (.var 1) (.lit 12) (.lit 0) (.branch .eq (.var 2) (.lit 0) (.lit 0) (.branch .gt (.var 2) (.lit 31) (.lit 0) (.branch .gt (.var 2) (.call 4 (.cons (.var 0) (.cons (.var 1) .nil))) (.lit 0) (.bin .add (.bin .add (.call 1 (.cons (.var 0) .nil)) (.call 2 (.cons (.var 0) (.cons (.var 1) .nil)))) (.var 2)))))))))⟩

theorem export0 : Wire.encode fn0 =
    (["{\"function\":\"ord",
      "inal\",\"no_panic\"",
      ":true,\"requires\"",
      ":[[0,18446744073",
      "709551615],[0,18",
      "4467440737095516",
      "15],[0,184467440",
      "73709551615]],\"e",
      "nsures\":[0,36522",
      "00],\"body\":[\"if\"",
      ",\"==\",[\"var\",0],",
      "[\"lit\",0],[\"lit\"",
      ",0],[\"if\",\">\",[\"",
      "var\",0],[\"lit\",9",
      "999],[\"lit\",0],[",
      "\"if\",\"==\",[\"var\"",
      ",1],[\"lit\",0],[\"",
      "lit\",0],[\"if\",\">",
      "\",[\"var\",1],[\"li",
      "t\",12],[\"lit\",0]",
      ",[\"if\",\"==\",[\"va",
      "r\",2],[\"lit\",0],",
      "[\"lit\",0],[\"if\",",
      "\">\",[\"var\",2],[\"",
      "lit\",31],[\"lit\",",
      "0],[\"if\",\">\",[\"v",
      "ar\",2],[\"call\",4",
      ",[[\"var\",0],[\"va",
      "r\",1]]],[\"lit\",0",
      "],[\"bin\",\"+\",[\"b",
      "in\",\"+\",[\"call\",",
      "1,[[\"var\",0]]],[",
      "\"call\",2,[[\"var\"",
      ",0],[\"var\",1]]]]",
      ",[\"var\",2]]]]]]]",
      "]]}\n"].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel

def code0 : List UInt8 :=
  [2, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0,
   0, 0, 32, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0,
   0, 0, 0, 0, 0, 0, 1, 15, 39, 0, 0, 0, 0, 0, 0, 36,
   1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0,
   0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 32, 1, 0, 0,
   0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0, 0,
   1, 12, 0, 0, 0, 0, 0, 0, 0, 36, 1, 0, 0, 0, 0, 0,
   0, 0, 0, 0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0,
   0, 0, 0, 0, 0, 0, 32, 1, 0, 0, 0, 0, 0, 0, 0, 0,
   0, 2, 2, 0, 0, 0, 0, 0, 0, 0, 1, 31, 0, 0, 0, 0,
   0, 0, 0, 36, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 2,
   0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0,
   2, 1, 0, 0, 0, 0, 0, 0, 0, 5, 4, 0, 0, 0, 0, 0,
   0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 36, 1, 0, 0, 0, 0,
   0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 5, 1,
   0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 2,
   0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0, 0, 0, 0, 0, 0,
   0, 5, 2, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0,
   0, 0, 16, 2, 2, 0, 0, 0, 0, 0, 0, 0, 16, 0, 0, 0,
   0, 0, 0, 0, 0]

theorem step0 : Step w5.contracts fn0 code0 := by
  constructor <;> decide +kernel

def w6 := install w5 fn0 code0
theorem sound6 : Sound w6 := link sound5 step0

set_option linter.unusedSimpArgs false in
theorem law0 : Implements calendar fn0 := by
  intro xs fits
  match xs with
  | [] | [_] | [_, _] | _ :: _ :: _ :: _ :: _ => simp [fn0, RueGold.Fits] at fits
  | [y, m, d] =>
    have lim := month_limit y m
    simp [fn0, mathEval, mathArgs, mathOp, RueGold.test, calendar, Calendar.ordinal_eq]
    all_goals repeat' first | split | omega

theorem exact6 : ModelsAgree calendar w6.source :=
  link_models exact5 law0

theorem entry : w6.contracts 0 = some fn0.sig := by decide +kernel
theorem inhabited : RueGold.Fits fn0.sig.inputs
    (fn0.sig.inputs.map RueGold.Interval.lo) := certify_inhabited step0.safety
theorem behavior (xs) (h : RueGold.Fits fn0.sig.inputs xs) :
    ∃ n, w6.source 0 xs = some n ∧ invoke w6 0 xs = some n ∧
      RueGold.Holds fn0.sig.post n :=
  composed sound6 entry h

theorem all_dates (y m d : Nat) (hy : y ≤ RueGold.maxWord)
    (hm : m ≤ RueGold.maxWord) (hd : d ≤ RueGold.maxWord) :
    invoke w6 0 [y, m, d] = some (Calendar.ordinal y m d) :=
  exact_answer sound6 exact6 entry (full_domain y m d hy hm hd)

theorem tight_bound (y m d : Nat) (hy : y ≤ RueGold.maxWord)
    (hm : m ≤ RueGold.maxWord) (hd : d ≤ RueGold.maxWord) :
    ∃ n, invoke w6 0 [y, m, d] = some n ∧ n ≤ 3652059 :=
  ⟨_, all_dates y m d hy hm hd, Calendar.ordinal_le y m d⟩

-- A different callee can reuse all downstream proof terms.
def replaceBody (body : Term) := { fn5 with body := body }
def relink (body : Term) (bytes : List UInt8) : World :=
  let z1 := install w0 (replaceBody body) bytes
  let z2 := install z1 fn4 code4
  let z3 := install z2 fn1 code1
  let z4 := install z3 fn3 code3
  let z5 := install z4 fn2 code2
  let z6 := install z5 fn0 code0
  z6

theorem reuse (body : Term) (bytes : List UInt8)
    (checked : Step w0.contracts (replaceBody body) bytes)
    (meaning : Implements calendar (replaceBody body))
    (xs) (fits : RueGold.Fits fn0.sig.inputs xs) :
    invoke (relink body bytes) 0 xs = some (calendar 0 xs) := by
  let z1 := install w0 (replaceBody body) bytes
  have s1 : Sound z1 := link sound0 checked
  have m1 : ModelsAgree calendar z1.source := link_models exact0 meaning
  let z2 := install z1 fn4 code4
  have s2 : Sound z2 := link s1 step4
  have m2 : ModelsAgree calendar z2.source := link_models m1 law4
  let z3 := install z2 fn1 code1
  have s3 : Sound z3 := link s2 step1
  have m3 : ModelsAgree calendar z3.source := link_models m2 law1
  let z4 := install z3 fn3 code3
  have s4 : Sound z4 := link s3 step3
  have m4 : ModelsAgree calendar z4.source := link_models m3 law3
  let z5 := install z4 fn2 code2
  have s5 : Sound z5 := link s4 step2
  have m5 : ModelsAgree calendar z5.source := link_models m4 law2
  let z6 := install z5 fn0 code0
  have s6 : Sound z6 := link s5 step0
  have m6 : ModelsAgree calendar z6.source := link_models m5 law0
  exact exact_answer s6 m6 entry fits

end Replay
