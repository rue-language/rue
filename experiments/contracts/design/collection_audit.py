"""Independent predictions for nested ownership, plus two plausible wrong programs."""

import json
from collections import Counter
from itertools import product

from .bridge import FORMAL, HERE, executable, observation, require
from .compiler import Workspace, digest
from .examples.nested import reference as nested
from .examples.tracks import reference as midi

EXAMPLES = HERE / "examples"
PLAYLIST = HERE / "trials" / "playlist"
DEMO = bytes([3, 128, 7, 255, 1, 2])


def handoff(index):
    source = EXAMPLES / "handoff.ruex"
    text = source.read_text().replace("remove!(0)", f"remove!({index})")
    pair = Workspace().build([(source, text)])
    pinned = json.loads((FORMAL / "handoff.json").read_text())
    literal = pinned["functions"][0]["body"][10]
    require(literal == ["lit", "v8", 0], literal)
    literal[2] = index
    require(pair[0] == pinned, f"handoff({index}) differs from its proof")
    return pair


def quick():
    handoff(1)
    for mode in ("borrow", "move"):
        Workspace().files([PLAYLIST / f"{mode}.ruex"])
    require((EXAMPLES / "tracks/audition.mid").read_bytes() == midi.EXAMPLE, "MIDI file changed")
    return {"playlist_submissions": 2, "handoff": digest(handoff(0)[0])}


def success(result, drops, output=None):
    return {
        "result": result,
        "output": output or [],
        "trap": False,
        "drops": drops,
        "created": len(drops),
    }


def playlist_trace(data, mode):
    prefix, stop, _ = data.partition(b"\xff")
    output = [n for i, b in enumerate(prefix) if b < 128 for n in (i, b)]
    # The stop track is visited too. All unread elements die in reverse order.
    visited = len(prefix) + len(stop) if mode == "move" else 0
    drops = [*range(1, visited + 1), *range(len(data), visited, -1), 0]
    return success(len(output) // 2, drops, output)


def chosen_trace(data):
    n = len(data)
    for i, b in enumerate(data, 1):
        if b >= 128:
            # Owner i outlives the original list and dies in the caller.
            return success(b, [*range(1, i), *range(n, i, -1), 0, i])
    return success(0, [*range(1, n + 1), 0, n + 1])


def filtered_trace(data):
    kept = [i for i, b in enumerate(data, 1) if b < 128]
    muted = [i for i, b in enumerate(data, 1) if b >= 128]
    return success(
        len(kept), [*muted, 0, *reversed(kept), len(data) + 1], [data[i - 1] for i in kept]
    )


def traversal(run):
    small = [bytes(xs) for n in range(5) for xs in product((0, 127, 128, 255), repeat=n)]
    rows = list(
        dict.fromkeys(
            small + [bytes([i]) for i in range(256)] + [DEMO, bytes(range(256)) * 4, bytes(1024)]
        )
    )
    cases = {}
    for mode, folder, predict in (
        ("borrow", PLAYLIST, lambda b: playlist_trace(b, "borrow")),
        ("move", PLAYLIST, lambda b: playlist_trace(b, "move")),
        ("choose", EXAMPLES, chosen_trace),
        ("filter", EXAMPLES, filtered_trace),
    ):
        path = folder / f"{mode}.ruex"
        pair = Workspace().files([path])
        traces = run(pair, rows)
        for data, trace in zip(rows, traces):
            want = predict(data)
            require(trace == want, (mode, data[:16], trace, want))
        cases[mode] = {"plan": digest(pair), "example": traces[rows.index(DEMO)]}
    return dict(inputs=len(rows), example=list(DEMO), **cases)


def audition(run):
    path = EXAMPLES / "tracks"
    sources = [(path / name, (path / name).read_text()) for name in midi.MODULES]
    rows = list(midi.cases())
    traces = run(Workspace().build(sources), rows)
    for data, t in zip(rows, traces):
        expected = success(**midi.reference(data), drops=midi.expected_drops(data))
        require(t == expected, (data[:16], t, expected))
    example = traces[rows.index(midi.EXAMPLE)]
    late = traces[rows.index(midi.LATE_ERROR)]
    require(
        observation(example) == midi.EXPECTED and example["drops"] == midi.EXAMPLE_DROPS, example
    )
    require(late["drops"] == midi.LATE_DROPS and late["result"] == 3, late)

    # Both programs have impeccable ownership and return 2. Which tracks did they pick?
    altered = [(p, text.replace("volume > strength", "volume >= strength")) for p, text in sources]
    (bug,) = run(Workspace().build(altered), [midi.EXAMPLE])
    require(
        bug["result"] == example["result"]
        and not bug["trap"]
        and bug["output"][9] == 4 != example["output"][9]
        and bug["drops"] == [2, 0, 5, 1, 6, 4, 3, 7],
        bug,
    )
    return {
        "files": len(rows),
        "counts": dict(Counter(t["result"] for t in traces)),
        "example": example,
        "late_error": late,
        "wrong_tie": bug,
    }


def audit(work, flags=()):
    def run(pair, rows, wrap=True):
        return executable(pair, work, rows, wrap=wrap, flags=flags)

    selections = []
    for index, result, drops in ((0, 60, [2, 1, 3, 0]), (1, 67, [3, 1, 2, 0])):
        (trace,) = run(handoff(index), [b""])
        require(trace == success(result, drops), trace)
        selections.append(trace)
    pair = Workspace().files([EXAMPLES / "nested/stress.ruex"])
    rows, traps = list(nested.cases()), list(nested.traps())
    for group, wrap in ((rows, True), (traps, False)):
        for data, t in zip(group, run(pair, group, wrap=wrap)):
            require(t == nested.want(data) and t["trap"] != wrap, (data, t))
    return {
        "handoff": selections,
        "valid": len(rows),
        "traps": len(traps),
        "max_owners": max(nested.want(row)["created"] for row in rows),
        "traversal": traversal(run),
        "audition": audition(run),
    }


if __name__ == "__main__":
    import argparse
    import tempfile
    from pathlib import Path

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--sanitize", action="store_true", help="enable GCC ASan and UBSan on Linux"
    )
    flags = ()
    if parser.parse_args().sanitize:
        flags = (
            "-g",
            "-no-pie",
            "-fsanitize=address,undefined",
            "-fno-omit-frame-pointer",
            "-fno-sanitize-recover=all",
        )
    with tempfile.TemporaryDirectory() as directory:
        print(json.dumps(audit(Path(directory), flags=flags), indent=2))
