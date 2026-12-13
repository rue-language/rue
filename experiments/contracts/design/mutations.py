"""Falsify no_panic with single operand edits of the monitor plan.

Run python3 -m design.mutations after building design/formal. No altered
program is compiled or run on the host. The Lean interpreter is the oracle.
"""

import json
from copy import deepcopy
from itertools import product

from .bridge import HERE, request, require
from .compiler import Workspace

# Positions of scalar inputs, excluding destinations and declared names.
OPERANDS = {
    "copy": (2,),
    "bin": (3, 4),
    "set": (2,),
    "if": (1,),
    "for": (2, 3),
    "at": (3,),
    "remove": (3,),
    "ret": (1,),
}


def sites(code):
    for row in code:
        op = row[0]
        for pos in OPERANDS.get(op, ()):
            yield row, pos
        if op in ("pack", "call"):
            for pos in range(len(row[-1])):
                yield row[-1], pos
        if op == "if":
            yield from sites(row[2])
            yield from sites(row[3])
        elif op == "case":
            for arm in row[2]:
                yield from sites(arm[2])
        elif op in ("for", "scope"):
            yield from sites(row[-1])


def edits(plan):
    # Many candidate slots do not dominate the use, or cannot be copied.
    # The separate ownership-only verdict filters those edits.
    for f in plan["functions"]:
        for row, pos in sites(f["body"]):
            original = row[pos]
            for label in f["locals"]:
                if label != original:
                    row[pos] = label
                    yield deepcopy(plan)
            row[pos] = original


def audit():
    plan, _ = Workspace().files([HERE / "examples" / "monitor.ruex"])
    candidates = list(edits(plan))
    ownership = list(request("ownership", candidates))
    require(len(ownership) == len(candidates), "missing ownership replies")
    typed = [p for p, result in zip(candidates, ownership) if result["ok"]]
    verdicts = list(request("check", typed))
    require(len(verdicts) == len(typed), "missing certification replies")
    # Cover both orders, out-of-domain readings, the first iteration
    # and the first loop back edge without using the compiler's facts.
    rows = [list(xs) for n in range(3) for xs in product([0, 1, 2, 100, 101], repeat=n)]
    queries = ({"program": p, "input": row} for p in [plan, *typed] for row in rows)
    results = request("run", queries)
    baseline = [next(results) for _ in rows]
    require(all(t.get("trap") is False for t in baseline), baseline)
    trapped = accepted = different = unsafe = 0
    for changed, verdict in zip(typed, verdicts):
        traces = [next(results) for _ in rows]
        for row, trace in zip(rows, traces):
            require("error" not in trace, (row, trace, changed))
        witness = next((row for row, t in zip(rows, traces) if t["trap"]), None)
        trapped += witness is not None
        unsafe += verdict["ok"] and witness is not None
        require(not unsafe, ("unsound no_panic", witness, changed))
        accepted += verdict["ok"]
        different += verdict["ok"] and traces != baseline
    require(trapped and different, "expected both traps and safe behavioral changes")
    return {
        "operand_edits": len(candidates),
        "ownership_accepted": len(typed),
        "certified": accepted,
        "certified_but_changed_behavior": different,
        "inputs_per_plan": len(rows),
        "trapping_plans": trapped,
        "certified_trapping_plans": unsafe,
    }


if __name__ == "__main__":
    print(json.dumps(audit(), indent=2))
