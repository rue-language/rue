"""Bypass the Rue frontend and try to fool the Lean ownership checker.

Run after building design/formal's rue-check target. Each case is an
instruction plan, including plans the frontend cannot produce. The small
branch matrix computes the expected verdict by enumerating actual paths.
"""

import json
import subprocess
from itertools import product
from pathlib import Path

BUFFER = "Buffer<u64>"
PACKET = "Packet"
FIELDS = [{"name": PACKET, "fields": [["data", BUFFER]], "invariants": []}]
NAMES = {
    "x": BUFFER,
    "y": BUFFER,
    "z": BUFFER,
    "view": BUFFER,
    "slice": "[u64]",
    "p": PACKET,
    "zero": "u64",
    "one": "u64",
    "i": "u64",
    "n": "u64",
    "two": "u64",
    "result": "u64",
    "cond": "bool",
}
ZERO = ["lit", "zero", 0]
ONE = ["lit", "one", 1]
RETURN = ["ret", "zero"]
NEW = ["new", "x"]
DROP = ["drop", "x"]
MOVE = ["move", "y", "x"]
READ = ["len", "n", "x"]
PROJECT = ["get", "view", "p", "data"]
PACK = ["pack", "p", ["x"]]
ALIAS = ["copy", "slice", "x"]
OBSERVE = ["len", "n", "slice"]
PUSH = ["push", "x", "one"]


def function(name, params, body, result="u64"):
    return {"name": name, "params": params, "result": result, "locals": NAMES, "body": body}


def plan(*body, helpers=()):
    main = function("main", [], [ZERO, ONE, ["lit", "two", 2], ["lit", "cond", 0], *body, RETURN])
    return {"types": FIELDS, "ranges": [], "functions": [*helpers, main], "entry": "main"}


def loop(*body):
    return ["for", "i", "zero", "two", list(body)]


def branch(yes, no=()):
    return ["if", "cond", list(yes), list(no)]


def cases():
    yield "return without release", False, plan(NEW)
    yield "use after movement", False, plan(NEW, MOVE, READ, ["drop", "y"])
    yield "drop moved source", False, plan(NEW, MOVE, ["drop", "y"], DROP)
    yield "drop twice", False, plan(NEW, DROP, DROP)
    yield "read after release", False, plan(NEW, DROP, READ)
    yield "drop order", False, plan(NEW, ["new", "y"], DROP, ["drop", "y"])
    yield "reverse order", True, plan(NEW, ["new", "y"], ["drop", "y"], DROP)
    yield "borrowed projection", True, plan(NEW, PACK, PROJECT, ["len", "n", "view"], ["drop", "p"])
    yield (
        "ownership forged by projection",
        False,
        plan(NEW, PACK, PROJECT, ["drop", "view"], ["drop", "p"]),
    )
    yield (
        "partial move",
        False,
        plan(NEW, PACK, PROJECT, ["move", "y", "view"], ["drop", "y"], ["drop", "p"]),
    )
    yield "copy cannot duplicate", False, plan(NEW, ["copy", "y", "x"], ["drop", "y"], DROP)
    yield "move invalidates view", False, plan(NEW, ALIAS, MOVE, OBSERVE, ["drop", "y"])
    yield "push after last view", True, plan(NEW, ALIAS, OBSERVE, PUSH, DROP)
    yield "stale view", False, plan(NEW, ALIAS, PUSH, OBSERVE, DROP)
    yield "conditional growth", False, plan(NEW, ALIAS, branch([PUSH]), OBSERVE, DROP)
    yield (
        "growth on returning arm",
        True,
        plan(NEW, ALIAS, branch([PUSH, DROP, RETURN]), OBSERVE, DROP),
    )
    yield "loop-carried stale view", False, plan(NEW, ALIAS, loop(OBSERVE, PUSH), DROP)
    yield "view recreated in loop", True, plan(NEW, loop(ALIAS, OBSERVE, PUSH), DROP)
    yield (
        "nested loop-carried stale view",
        False,
        plan(NEW, ALIAS, loop(branch([OBSERVE]), PUSH), DROP),
    )
    yield "loop-local leak", False, plan(loop(NEW))
    yield "loop-local cleanup", True, plan(loop(NEW, DROP))
    yield "consume outer in loop", False, plan(NEW, loop(MOVE, ["drop", "y"]), DROP)
    yield "early loop return", True, plan(NEW, loop(DROP, RETURN), DROP)
    yield "early loop return leaks", False, plan(NEW, loop(RETURN), DROP)
    yield (
        "borrow escape",
        False,
        plan(
            helpers=[
                function("leak", [["borrow", "p", PACKET]], [PROJECT, ["ret", "view"]], BUFFER)
            ]
        ),
    )
    yield (
        "mutable parameter loan",
        False,
        plan(
            helpers=[
                function("bad", [["borrow", "x", BUFFER]], [ZERO, ["push", "x", "zero"], RETURN])
            ]
        ),
    )
    yield (
        "copy through loan",
        True,
        plan(helpers=[function("copy", [["borrow", "zero", "u64"]], [RETURN])]),
    )

    # Consume the packet while borrowing one of its fields. Check both
    # parameter orders, then vary the owner's identity without changing types.
    for first in (True, False):
        params = [["value", "p", PACKET], ["borrow", "slice", "[u64]"]]
        if not first:
            params.reverse()
        helper = function("take", params, [ZERO, ["drop", "p"], RETURN])
        for alias in (True, False):
            args = ["p", "view" if alias else "y"]
            if not first:
                args.reverse()
            call = ["call", "result", "take", args]
            yield (
                f"call consume first={first} same owner={alias}",
                not alias,
                plan(NEW, PACK, PROJECT, ["new", "y"], call, ["drop", "y"], helpers=[helper]),
            )

    # Model a single resource with four possible fates on each branch.
    # A returning arm must clean up, all other arms must fit the same suffix.
    choices = {
        "keep": [],
        "release": [DROP, RETURN],
        "leak": [RETURN],
        "transfer": [MOVE, ["drop", "y"]],
    }
    for left, right, suffix in product(choices, choices, (False, True)):
        if left in ("leak", "release") and right in ("leak", "release"):
            continue  # No continuation, so appending one would be unreachable.
        expected = all(
            fate == "release" or (fate == "keep" and suffix) or (fate == "transfer" and not suffix)
            for fate in (left, right)
        )
        rhs = [["move", "z", "x"], ["drop", "z"]] if right == "transfer" else choices[right]
        test = branch(choices[left], rhs)
        yield (
            f"arms {left}/{right} suffix={suffix}",
            expected,
            plan(NEW, test, *([DROP] if suffix else [])),
        )


def replay():
    checker = Path(__file__).parent / "formal/.lake/build/bin/rue-check"
    tests = list(cases())
    data = "".join(json.dumps(program) + "\n" for _, _, program in tests)
    output = subprocess.run(
        [checker], input=data, capture_output=True, text=True, timeout=30, check=True
    ).stdout.splitlines()
    if len(output) != len(tests):
        raise AssertionError(f"expected {len(tests)} verdicts, got {len(output)}")
    for (name, expected, _), line in zip(tests, output):
        if json.loads(line)["ok"] is not expected:
            raise AssertionError(f"{name}: expected {expected}, got {line}")
    accepts = sum(expected for _, expected, _ in tests)
    return {"accepted": accepts, "rejected": len(tests) - accepts}


if __name__ == "__main__":
    print(json.dumps(replay()))
