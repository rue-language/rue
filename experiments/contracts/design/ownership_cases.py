"""Bypass the Rue frontend and try to fool the Lean ownership checker.

Run after building design/formal's rue-ownership target. Each case is an
instruction plan, including plans the frontend cannot produce. The small
branch matrix computes the expected verdict by enumerating actual paths.
Use --matrix for a larger independent alias and loop stress test.
"""

import argparse
import json
import subprocess
from itertools import product
from pathlib import Path

BUFFER = "Buffer<u64>"
PACKET = "Packet"
PACKETS = "Buffer<Packet>"
FIELDS = [{"name": PACKET, "fields": [["data", BUFFER]], "invariants": []}]
NAMES = {
    "x": BUFFER,
    "y": BUFFER,
    "z": BUFFER,
    "view": BUFFER,
    "slice": "[u64]",
    "p": PACKET,
    "a": PACKETS,
    "b": PACKETS,
    "slot": PACKET,
    "removed": PACKET,
    "extra": PACKET,
    "borrowed": "[Packet]",
    "rows": "Buffer<Buffer<u64>>",
    "bits": "Buffer<bool>",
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


def nested_cases():
    # An alias through both an index and a field must follow the original
    # owner through joins. Reinsert the removed value to balance each arm.
    seed = [["new", "a"], NEW, PACK, ["push", "a", "p"]]
    look = [["at", "slot", "a", "zero"], ["get", "view", "slot", "data"]]
    see = ["len", "n", "view"]
    end = ["drop", "a"]
    supply = [["new", "y"], ["pack", "extra", ["y"]]]
    remove = ["remove", "removed", "a", "zero"]
    release = ["drop", "removed"]
    edits = {
        "grow": [*supply, ["push", "a", "extra"]],
        "replace": [*supply, ["put", "a", "zero", "extra"]],
        "remove": [remove, ["push", "a", "removed"]],
    }
    for kind, edit in edits.items():
        start = [*seed, *look]
        scoped = ["scope", edit]
        yield f"{kind} after last use", True, plan(*start, see, *edit, end)
        yield f"{kind} stale", False, plan(*start, *edit, see, end)
        yield f"{kind} in branch", False, plan(*start, branch(edit), see, end)
        yield f"{kind} in scope", False, plan(*start, scoped, see, end)
        yield f"{kind} in loop", False, plan(*start, loop(*edit), see, end)
        yield f"{kind} on back edge", False, plan(*start, loop(see, *edit), end)
        yield (
            f"{kind} on back edge across scopes",
            False,
            plan(*start, loop(["scope", [see]], branch([scoped])), end),
        )
        yield (
            f"{kind} stale read on later exit",
            False,
            plan(*start, loop(branch([see, end, RETURN], [scoped])), end),
        )
        yield (
            f"{kind} only when exiting",
            True,
            plan(*start, loop(branch([scoped, end, RETURN], [see])), end),
        )
        yield f"{kind} fresh each time", True, plan(*seed, loop(*look, see, *edit), end)
        yield (
            f"{kind} only on returning arm",
            True,
            plan(*start, branch([*edit, end, RETURN]), see, end),
        )

    yield (
        "alias of shifted sibling invalidated",
        False,
        plan(*seed, *edits["grow"], ["at", "slot", "a", "one"], remove, look[1], see, release, end),
    )
    yield (
        "removal alone invalidates next iteration",
        False,
        plan(*seed, *edits["grow"], *look, loop(see, ["scope", [remove, release]]), end),
    )
    yield "leak extracted owner", False, plan(*seed, remove, end)
    yield "release extracted owner", True, plan(*seed, remove, release, end)
    yield "release extracted twice", False, plan(*seed, remove, release, release, end)
    yield "release extracted late", False, plan(*seed, remove, end, release)
    yield (
        "transfer extracted",
        True,
        plan(*seed, remove, ["new", "b"], ["push", "b", "removed"], ["drop", "b"], end),
    )
    yield (
        "remove borrowed",
        False,
        plan(
            *seed,
            ["copy", "borrowed", "a"],
            ["remove", "removed", "borrowed", "zero"],
            release,
            end,
        ),
    )
    yield "same slot twice", False, plan(*seed, ["put", "a", "zero", "p"], end)
    yield "copy owned slot", False, plan(*seed, *look, ["copy", "removed", "slot"], end)
    yield "take owned slot", False, plan(*seed, *look, ["move", "removed", "slot"], release, end)
    yield "store owned slot", False, plan(*seed, *look, ["push", "a", "slot"], end)
    yield "mutate borrowed field", False, plan(*seed, *look, ["push", "view", "zero"], end)
    yield (
        "transfer invalidates element view",
        False,
        plan(["new", "a"], NEW, PACK, PROJECT, ["push", "a", "p"], see, end),
    )
    yield "read wrong type", False, plan(*seed, ["at", "n", "a", "zero"], end)
    yield "extract wrong type", False, plan(*seed, ["remove", "n", "a", "zero"], end)
    yield "insert wrong record", False, plan(["new", "a"], NEW, ["push", "a", "x"], end)
    yield "replace wrong record", False, plan(*seed, ["put", "a", "zero", "one"], end)
    yield "boolean index", False, plan(*seed, ["remove", "removed", "a", "cond"], release, end)
    yield "boolean update index", False, plan(NEW, PUSH, ["put", "x", "cond", "one"], DROP)
    yield (
        "extract owner from scalar",
        False,
        plan(NEW, PUSH, ["remove", "y", "x", "zero"], ["drop", "y"], DROP),
    )

    # Transfer the outer owner and borrow either the slot or its data in
    # the same call. A take conflicts with either loan in either order.
    for (name, ty), first, alias in product(
        [("slot", PACKET), ("view", BUFFER)], (True, False), (True, False)
    ):
        params = [["value", "b", PACKETS], ["borrow", name, ty]]
        args = ["a" if alias else "b", name]
        if not first:
            params.reverse()
            args.reverse()
        helper = function("take", params, [ZERO, ["drop", "b"], RETURN])
        call = ["call", "result", "take", args]
        yield (
            f"take and borrow {name} consume first={first} same owner={alias}",
            not alias,
            plan(
                *seed, *look, ["new", "b"], call, ["drop", "b"] if alias else end, helpers=[helper]
            ),
        )
    share = function(
        "share", [["borrow", "slot", PACKET], ["borrow", "slice", "[u64]"]], [ZERO, RETURN]
    )
    shared = ["call", "result", "share", ["slot", "view"]]
    yield (
        "two shared arguments",
        True,
        plan(*seed, *look, shared, *edits["grow"], end, helpers=[share]),
    )
    yield (
        "stale shared arguments",
        False,
        plan(*seed, *look, *edits["grow"], shared, end, helpers=[share]),
    )

    read_slice = function(
        "read",
        [["borrow", "borrowed", "[Packet]"]],
        [ZERO, ["at", "slot", "borrowed", "zero"], look[1], see, RETURN],
    )
    yield (
        "read through borrowed slice of records",
        True,
        plan(*seed, ["call", "result", "read", ["a"]], end, helpers=[read_slice]),
    )
    yield (
        "borrow the wrong slice type",
        False,
        plan(NEW, ["call", "result", "read", ["x"]], DROP, helpers=[read_slice]),
    )

    # A consuming loop's hidden remainder must be released on both exits.
    for early, normal in product((True, False), repeat=2):
        finish = [["drop", "b"]] if normal else []
        ret = [["drop", "b"]] if early else []
        each = loop(["remove", "removed", "b", "zero"], branch([release, *ret, RETURN]), release)
        body = [["move", "b", "a"], each, *finish]
        yield (
            f"cleanup hidden remainder early={early} normal={normal}",
            early and normal,
            plan(*seed, *edits["grow"], ["scope", body]),
        )

    # A final if may clean the current iteration in its arms. A common
    # continuation, a loop edge or a scope must not widen that permission.
    take = ["push", "b", "removed"]
    drop_b = ["drop", "b"]
    finish_item = branch([take], [release])
    fresh = ["new", "z"]
    close = ["drop", "z"]
    more = ["out", "one"]

    def select(*body):
        return plan(*seed, *edits["grow"], ["new", "b"], loop(remove, *body), drop_b, end)

    yield "terminal if filters", True, select(finish_item)
    yield "nested terminal if", True, select(branch([finish_item], [release]))
    yield "nonterminal if", False, select(finish_item, more)
    yield "nested nonterminal if", False, select(branch([finish_item, more], [release]))
    yield "terminal if leaks", False, select(branch([take]))
    yield "terminal if local first", True, select(branch([take], [fresh, close, release]))
    yield "terminal if out of order", False, select(branch([take], [fresh, release, close]))
    yield "terminal if exits", True, select(branch([take], [release, drop_b, end, RETURN]))
    yield "terminal if crosses scope", False, select(["scope", [finish_item]])
    yield "terminal if crosses loop", False, select(branch([take], [release, drop_b]))
    yield "cleanup before terminal if", False, select(release, branch([more]))

    nested = [["new", "rows"], NEW, ["push", "rows", "x"]]
    drop = ["drop", "rows"]
    yield "borrow inner", True, plan(*nested, ["at", "view", "rows", "zero"], see, drop)
    yield (
        "mutate inner",
        False,
        plan(*nested, ["at", "view", "rows", "zero"], ["push", "view", "one"], drop),
    )
    yield (
        "extract inner",
        True,
        plan(*nested, ["remove", "y", "rows", "zero"], ["push", "y", "one"], ["drop", "y"], drop),
    )
    # Plain records copy out. Overwriting the slot must leave the copy usable.
    snapshot = plan(
        ["new", "points"],
        ["pack", "point", ["one"]],
        ["push", "points", "point"],
        ["at", "snap", "points", "zero"],
        ["put", "points", "zero", "point"],
        ["get", "n", "snap", "x"],
        ["drop", "points"],
    )
    snapshot["types"] = [*FIELDS, {"name": "Point", "fields": [["x", "u64"]], "invariants": []}]
    snapshot["functions"][0]["locals"] = dict(
        NAMES, points="Buffer<Point>", point="Point", snap="Point"
    )
    yield "snapshot of non-owning record", True, snapshot
    yield "push bool", True, plan(["new", "bits"], ["push", "bits", "cond"], ["drop", "bits"])
    yield "push bool into u64", False, plan(NEW, ["push", "x", "cond"], DROP)
    for ty in ("Buffer<[u64]>", "Buffer<Buffer<Missing>>"):
        bad = plan(NEW, DROP)
        bad["functions"][0]["locals"] = dict(NAMES, x=ty)
        yield f"unknown or borrowed element {ty}", False, bad
    bad = plan(NEW, DROP)
    bad["ranges"] = [[BUFFER, 0, 1]]
    yield "range masquerading as buffer", False, bad


def cases():
    yield from nested_cases()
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
    yield "read loop counter", True, plan(loop(["set", "one", "i"]))
    yield "overwrite loop counter", False, plan(loop(["set", "i", "two"]))
    yield "overwrite counter in child", False, plan(loop(["scope", [["set", "i", "two"]]]))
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


def loan_matrix():
    """Two scoped conditionals, twice. Each arm can read, mutate or do
    nothing, then continue or return. A read after mutation on *any*
    structural path must fail, irrespective of the actual branch guard.
    """
    seed = [["new", "a"], NEW, PACK, ["push", "a", "p"], ["at", "slot", "a", "zero"]]
    end = ["drop", "a"]
    read = [["get", "view", "slot", "data"], ["len", "n", "view"]]
    supply = [["new", "y"], ["pack", "extra", ["y"]]]
    edits = {
        "grow": [*supply, ["push", "a", "extra"]],
        "replace": [*supply, ["put", "a", "zero", "extra"]],
        "remove": [["scope", [["remove", "removed", "a", "zero"], ["drop", "removed"]]]],
    }

    def safe(first, second):
        for path in product(first, second, first, second):
            stale = False
            for action, exits in path:
                if action == "read" and stale:
                    return False
                if exits:
                    break
                if action == "edit":
                    stale = True
        return True

    def arm(choice, edit):
        action, exits = choice
        ops = {"keep": [], "read": read, "edit": edit}[action]
        return ops + ([end, RETURN] if exits else [])

    choices = list(product(("keep", "read", "edit"), (False, True)))
    for kind, edit in edits.items():
        for a, b, c, d in product(choices, repeat=4):
            if a[1] and b[1]:
                continue  # The second conditional would be unreachable.
            first, second = (a, b), (c, d)
            body = [
                ["scope", [branch(arm(left, edit), arm(right, edit))]]
                for left, right in (first, second)
            ]
            yield f"{kind} {first} {second}", safe(first, second), plan(*seed, loop(*body), end)


def replay(tests=None):
    checker = Path(__file__).parent / "formal/.lake/build/bin/rue-ownership"
    tests = list(cases() if tests is None else tests)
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
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--matrix", action="store_true", help="run the nested loan matrix")
    print(json.dumps(replay(loan_matrix() if parser.parse_args().matrix else cases())))
