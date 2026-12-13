"""Render only local, whitelisted proof templates and scalar constructors."""
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from bridge import numeral, render, wire

# Public name, arity, and reviewed production index. The mathematical
# definitions and theorems are in RueLink/{Laws,Calendar}.lean.
LAWS = {
    "calendar": {0: ("ordinal", 3), 1: ("before_year", 1), 2: ("before_month", 2),
                 3: ("since_march", 1), 4: ("days_in_month", 2), 5: ("leap", 1)},
    "percentage": {1: ("percent", 2), 2: ("divide", 2), 3: ("cap", 1)},
}


def interval(pair):
    return "⟨" + ", ".join(map(numeral, pair)) + "⟩"


def local_law(law, i, arity):
    variables = ["y", "m", "d"][:arity]
    xs = ", ".join(variables)
    cases = ["[" + ", ".join(["_"]*n) + "]" for n in range(arity)]
    cases.append("_ :: "*(arity+1) + "_")
    extras = {
        ("calendar", 0): "Calendar.ordinal_eq",
        ("calendar", 1): "Calendar.beforeYear",
        ("calendar", 2): "Calendar.beforeMonth",
        ("calendar", 4): "Calendar.daysInMonth",
        ("calendar", 5): "Calendar.leap",
        ("percentage", 1): "Nat.min_def",
        ("percentage", 3): "Nat.min_def",
    }.get((law, i))
    simp = ", ".join([f"fn{i}", "mathEval", "mathArgs", "mathOp", "RueGold.test", law]
                     + ([extras] if extras else []))
    # A shared tactic template covers different bodies. Its rewrite list
    # deliberately includes constructs a particular callee may not use.
    result = ["set_option linter.unusedSimpArgs false in", f"theorem law{i} : Implements {law} fn{i} := by",
              "  intro xs fits", "  match xs with",
              f"  | {' | '.join(cases)} => simp [fn{i}, RueGold.Fits] at fits",
              f"  | [{xs}] =>"]
    if (law, i) == ("calendar", 0):
        result.append("    have lim := month_limit y m")
    result.extend([f"    simp [{simp}]", "    all_goals repeat' first | split | omega", ""])
    return result


def require_symbols(units, law):
    if law:
        actual = {u["id"]: (u["function"], len(u["requires"])) for u in units}
        if actual != LAWS[law] or units[-1]["id"] != min(LAWS[law]):
            raise ValueError("the selected law requires its reviewed symbol table and entry")


def replacement(units, law, chosen):
    """Abstract over one implementation. Reuse the callers' actual Step proofs."""
    start = next(j for j, u in enumerate(units) if u["id"] == chosen)
    end = len(units)
    root = units[-1]["id"]
    result = ["-- A different callee can reuse all downstream proof terms.",
              f"def replaceBody (body : Term) := {{ fn{chosen} with body := body }}",
              "def relink (body : Term) (bytes : List UInt8) : World :=",
              f"  let z{start+1} := install w{start} (replaceBody body) bytes"]
    for j in range(start+1, end):
        i = units[j]["id"]
        result.append(f"  let z{j+1} := install z{j} fn{i} code{i}")
    result += [f"  z{end}", "", "theorem reuse (body : Term) (bytes : List UInt8)",
               f"    (checked : Step w{start}.contracts (replaceBody body) bytes)",
               f"    (meaning : Implements {law} (replaceBody body))",
               f"    (xs) (fits : RueGold.Fits fn{root}.sig.inputs xs) :",
               f"    invoke (relink body bytes) {root} xs = some ({law} {root} xs) := by",
               f"  let z{start+1} := install w{start} (replaceBody body) bytes",
               f"  have s{start+1} : Sound z{start+1} := link sound{start} checked",
               f"  have m{start+1} : ModelsAgree {law} z{start+1}.source := link_models exact{start} meaning"]
    for j in range(start+1, end):
        i = units[j]["id"]
        result += [f"  let z{j+1} := install z{j} fn{i} code{i}",
                   f"  have s{j+1} : Sound z{j+1} := link s{j} step{i}",
                   f"  have m{j+1} : ModelsAgree {law} z{j+1}.source := link_models m{j} law{i}"]
    return result + [f"  exact exact_answer s{end} m{end} entry fits", ""]


def proof(units, law):
    require_symbols(units, law)
    lines = ["import RueLink", "open RueLink", "", "namespace Replay", "",
             "set_option maxRecDepth 8192", "set_option maxHeartbeats 1200000", "",
             "def w0 : World := empty", "theorem sound0 : Sound w0 := start"]
    if law:
        lines.append(f"theorem exact0 : ModelsAgree {law} w0.source := start_models {law}")
    for pos, u in enumerate(units):
        i = numeral(u["id"])
        idx = int(i)
        # The canonical encoder validates the identifier and includes the newline.
        raw = wire({k: u[k] for k in ("function", "no_panic", "requires", "ensures", "body")})
        chunks = ",\n      ".join(json.dumps(raw[k:k+16]) for k in range(0, len(raw), 16))
        sig = f"⟨[{', '.join(map(interval, u['requires']))}], {interval(u['ensures'])}⟩"
        code = list(u["plan"])
        chunks_code = ",\n   ".join(", ".join(map(str, code[k:k+16])) for k in range(0, len(code), 16))
        lines.extend(["", f"def fn{i} : Func :=",
                      f"  ⟨{i}, {json.dumps(u['function'])}, {sig},",
                      f"    {render(u['body'])}⟩", "",
                      f"theorem export{i} : Wire.encode fn{i} =",
                      f"    ([{chunks}].flatMap fun s => s.toUTF8.data.toList) := by decide +kernel",
                      "", f"def code{i} : List UInt8 :=", f"  [{chunks_code}]", "",
                      f"theorem step{i} : Step w{pos}.contracts fn{i} code{i} := by",
                      "  constructor <;> decide +kernel", "",
                      f"def w{pos+1} := install w{pos} fn{i} code{i}",
                      f"theorem sound{pos+1} : Sound w{pos+1} := link sound{pos} step{i}", ""])
        if law:
            lines.extend(local_law(law, idx, len(u["requires"])))
            lines.append(f"theorem exact{pos+1} : ModelsAgree {law} w{pos+1}.source :=")
            lines.append(f"  link_models exact{pos} law{i}")
    end = len(units)
    root = units[-1]["id"]
    lines.extend(["", f"theorem entry : w{end}.contracts {root} = some fn{root}.sig := by decide +kernel",
                  f"theorem inhabited : RueGold.Fits fn{root}.sig.inputs",
                  f"    (fn{root}.sig.inputs.map RueGold.Interval.lo) := certify_inhabited step{root}.safety",
                  f"theorem behavior (xs) (h : RueGold.Fits fn{root}.sig.inputs xs) :",
                  f"    ∃ n, w{end}.source {root} xs = some n ∧ invoke w{end} {root} xs = some n ∧",
                  f"      RueGold.Holds fn{root}.sig.post n :=",
                  f"  composed sound{end} entry h", ""])
    if law == "calendar":
        lines += [f"theorem all_dates (y m d : Nat) (hy : y ≤ RueGold.maxWord)",
                  "    (hm : m ≤ RueGold.maxWord) (hd : d ≤ RueGold.maxWord) :",
                  f"    invoke w{end} 0 [y, m, d] = some (Calendar.ordinal y m d) :=",
                  f"  exact_answer sound{end} exact{end} entry (full_domain y m d hy hm hd)", "",
                  "theorem tight_bound (y m d : Nat) (hy : y ≤ RueGold.maxWord)",
                  "    (hm : m ≤ RueGold.maxWord) (hd : d ≤ RueGold.maxWord) :",
                  f"    ∃ n, invoke w{end} 0 [y, m, d] = some n ∧ n ≤ 3652059 :=",
                  "  ⟨_, all_dates y m d hy hm hd, Calendar.ordinal_le y m d⟩", ""]
    elif law == "percentage":
        lines += ["theorem percent (p t : Nat) (hp : p ≤ 184467440737095516) (ht : t ≤ RueGold.maxWord) :",
                  f"    invoke w{end} 1 [p, t] = some (if t = 0 then 0 else min 100 (p * 100 / t)) := by",
                  "  have fits : RueGold.Fits fn1.sig.inputs [p, t] := by",
                  "    simp [fn1, RueGold.Fits, RueGold.Holds, RueGold.maxWord] at *",
                  "    omega",
                  f"  exact exact_answer sound{end} exact{end} entry fits", ""]
    if law:
        lines.extend(replacement(units, law, 5 if law == "calendar" else 2))
    return "\n".join([*lines, "end Replay", ""])
