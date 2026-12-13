"""Replay the two alternate implementations of leap in the offline demo."""
import json
import re

from compose import (HERE, Program, Mismatch, checked_bytes, closure, compare_source, compile_graph,
                     expected, proof, replay, run_lean, test_rows)
from bridge import render

ROOT = HERE.parents[1]
CALENDAR = ROOT / "applications/calendar/ordinal.ruex"
PACKAGE = CALENDAR.parent / "proof"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def rejects(error, fn, *args, **kwargs):
    try:
        fn(*args, **kwargs)
    except error as exc:
        return str(exc)
    raise RuntimeError(f"{fn.__name__} accepted a negative case")


def sample_units():
    units = closure(Program(CALENDAR.read_text()), "ordinal")
    for u in units:
        u["plan"] = checked_bytes(PACKAGE, f"{u['id']}.hex")
    return units


def variants():
    source = CALENDAR.read_text()
    return {
        "bug": source.replace("if year % 400 == 0",
                              "if year == 4000 { return 0; }\n    if year % 400 == 0"),
        "rewrite": source.replace("year % 4 == 0 { 1 } else { 0 }",
                                  "year % 4 != 0 { 0 } else { 1 }"),
    }


def demo_bytes():
    page = (CALENDAR.parent / "calendar.html").read_text(encoding="utf-8")
    match = re.search(r"^const plans = (.*);$", page, re.M)
    require(match, "missing calendar bytecode")
    data = json.loads(match[1])
    require(data["original"] == [(PACKAGE/f"{i}.hex").read_text().strip() for i in range(6)],
            "offline calendar differs from the certified bytes")
    return data


def variant(work, original, key, native):
    source = variants()[key]
    parsed = Program(source)
    units = closure(parsed, "ordinal")
    code = demo_bytes()[key]
    require(re.fullmatch(r"(?:[0-9a-f]{2}){1,4096}", code), "invalid demo bytes")
    if native is not None:
        changed = work / f"{key}.ruex"
        changed.write_text(source)
        compile_graph(native, None, changed, units)
        require(units[0]["plan"].hex() == code, "changed helper differs from compiler output")
    else:
        for unit in units:
            unit["plan"] = checked_bytes(PACKAGE, f"{unit['id']}.hex")
        units[0]["plan"] = bytes.fromhex(code)
    require(units[0]["id"] == 5 and units[0]["plan"] != original[0]["plan"]
            and units[1:] == original[1:], "expected just one new helper")
    return parsed, units


def callee_experiment(work, native=None):
    """Discriminate behavior that sampled tests and interval safety both miss."""
    original = sample_units()
    parsed, units = variant(work, original, "bug", native)
    rows = test_rows(units[-1], "calendar", False)
    compare_source(parsed, "ordinal", units, rows, "calendar")
    # Reachable inputs are safe even with this wrong answer.
    witness = """
namespace Replay
theorem counterexample :
    invoke w6 0 [4000, 2, 29] = some 0 ∧ Calendar.ordinal 4000 2 29 = 1460664 := by
  constructor
  · obtain ⟨n, src, out, _⟩ := behavior [4000, 2, 29]
      (full_domain 4000 2 29 (by decide) (by decide) (by decide))
    have zero : w6.source 0 [4000, 2, 29] = some 0 := by decide +kernel
    rw [zero] at src
    exact out.trans src.symm
  · rw [Calendar.ordinal_eq]
    decide +kernel
end Replay
"""
    replay(work, proof(units, None) + witness, project=HERE)
    reason = rejects(Mismatch, replay, work, proof(units, "calendar"), project=HERE)
    require("unsolved goals" in reason or "omega" in reason, reason)
    args = (4000, 2, 29)
    wrong = run_lean(units, [args])[0]
    want = expected("calendar", args)
    require(wrong == 0 and want > 0, (wrong, want))

    # Now supply a different, correct leaf. Instantiate the original reuse
    # theorem with the new bytes and body, keeping the five other proofs.
    _, alternate = variant(work, original, "rewrite", native)
    leaf = alternate[0]
    trial = proof(original, "calendar") + f"""
namespace Replay
def replacement : Term := {render(leaf["body"])}
def replacementCode : List UInt8 := {list(leaf["plan"])}
theorem replacement_step : Step w0.contracts (replaceBody replacement) replacementCode := by
  constructor <;> decide +kernel
theorem replacement_law : Implements calendar (replaceBody replacement) := by
  intro xs h
  match xs with
  | [] | _ :: _ :: _ => simp [replaceBody, fn5, RueGold.Fits] at h
  | [y] => simp [replaceBody, fn5, replacement, mathEval, mathOp, RueGold.test, calendar, Calendar.leap]
theorem same_calendar (xs) (h : RueGold.Fits fn0.sig.inputs xs) :
    invoke (relink replacement replacementCode) 0 xs = some (calendar 0 xs) :=
  reuse replacement replacementCode replacement_step replacement_law xs h
end Replay
"""
    replay(work, trial, project=HERE)
    return {"missed_by_samples": len(rows), "witness": args, "expected": want, "actual": wrong,
            "reused_caller_and_dependency_proofs": 5}
