"""Independent packet, ownership and error predictions for the telemetry task.

From experiments/contracts after building design/formal with lake build
    python3 -m design.native.tests.enum_trial /absolute/path/to/ruec
"""

import argparse
import json
from collections import Counter
from copy import deepcopy
from itertools import product
from pathlib import Path
from tempfile import TemporaryDirectory
from typing import NamedTuple

from ... import bridge
from ...bridge import require
from ...compiler import Workspace
from ..audit import Job, run_trial
from .cases import Source, Trial, changed


def packet(channel, value, damaged=False):
    payload = bytes([channel]) + value.to_bytes(2, "big")
    return payload + bytes([(sum(payload) + int(damaged)) % 256])


# Channel order 2, 0, 1, 3 with a damaged packet in the middle. Returning
# a checksum witness must keep its allocation alive past the prefix, the
# unread suffix, and both enclosing buffers.
DAMAGED = bytes.fromhex("04 00  02 00 32 34  00 00 0a 0a  01 00 14 16  03 00 1e 21")
REPAIRED = DAMAGED + packet(1, 20)
RETRACTED = DAMAGED + packet(1, 65535)
BAD_PREVIEW = bytes([4, 4]) + REPAIRED[2:]


class Sample(NamedTuple):
    allocation: int
    value: int
    check: int
    expected: int


def predict(data):
    # Assign IDs in arrival order. Use a sparse map of final states to
    # derive both the first unresolved channel and cleanup order directly.
    created = 0
    drops = []

    def finish(code, output):
        result = {
            "result": code,
            "output": output,
            "created": created,
            "drops": drops,
            "trap": False,
        }
        bridge.balanced(result)
        return result

    if len(data) % 4 != 2:
        return finish(1, [])
    count, preview = data[:2]
    created = 1  # Slot array
    live = {}

    def reverse_ids(channels):
        return [live[i].allocation for i in sorted(channels, reverse=True)]

    for pos in range(2, len(data), 4):
        channel = data[pos]
        if channel >= count:
            drops.extend(reverse_ids(live) + [0])
            return finish(2, [channel])
        old = live.pop(channel, None)
        if old is not None:
            drops.append(old.allocation)
        check = data[pos + 3]
        expected = sum(data[pos : pos + 3]) & 255
        value = int.from_bytes(data[pos + 1 : pos + 3], "big")
        if value != 65535 or expected != check:
            live[channel] = Sample(created, value, check, expected)
            created += 1

    ready = created
    created += 1
    accepted = {i for i, s in live.items() if s.check == s.expected}
    missing = set(range(count)) - accepted
    if missing:
        index = min(missing)
        drops.extend(reverse_ids(range(index)) + [ready])
        drops.extend(reverse_ids(i for i in live if i > index) + [0])
        if index not in live:
            return finish(3, [index])
        fault = live[index]
        drops.append(fault.allocation)
        return finish(4, [index, fault.check, fault.expected])

    drops.extend([0] + reverse_ids(live) + [ready])
    if preview >= count:
        return finish(5, [count])
    output = [count, live[preview].value]
    for channel in sorted(live):
        output.extend([channel, *live[channel].value.to_bytes(2, "big")])
    return finish(0, output)


def cases():
    yield from [DAMAGED, REPAIRED, RETRACTED, BAD_PREVIEW]
    # Every prefix and one-bit edit, including the count and preview.
    for i in range(len(REPAIRED)):
        yield REPAIRED[:i]
        for bit in range(8):
            yield REPAIRED[:i] + bytes([REPAIRED[i] ^ (1 << bit)]) + REPAIRED[i + 1 :]
    # All final states of three channels. A damaged retraction remains
    # damaged. An absent channel and an explicit retraction both mean a gap.
    for states in product(range(5), repeat=3):
        row = bytearray([3, 2])
        for channel in [2, 1, 0]:
            state = states[channel]
            if state:
                value = 65535 if state >= 3 else 65000 + channel
                row.extend(packet(channel, value, state in (2, 4)))
        yield bytes(row)
    # All ordered tag transitions for replacement, with live neighbors.
    for before, after in product([packet(1, 65535), packet(1, 0, True), packet(1, 7)], repeat=2):
        yield bytes([3, 1]) + before + packet(0, 123) + packet(2, 456) + after
    # Fail at the beginning, middle and end on both sides of a resize.
    for size in [1, 7, 8, 9, 15, 16, 17, 33, 255]:
        good = bytes([size, size - 1]) + b"".join(packet(i, 257 * i) for i in reversed(range(size)))
        yield good
        yield good + packet(size, 0)
        for channel in sorted({0, size // 2, size - 1}):
            yield good + packet(channel, 65535)
            yield good + packet(channel, 65535, True)


def reject_sources(compiler, work, source):
    invalid = {
        "implicit": ("match move next", "match next"),
        "borrow": ("match move next", "match slots[0]"),
        "missing": ("Slot::Missing => { return Batch::Missing(index); }", ""),
        "duplicate": ("Slot::Missing =>", "Slot::Missing => {} Slot::Missing =>"),
        "foreign": ("Slot::Missing =>", "Batch::Missing =>"),
        "bad-payload": (
            "return Slot::Damaged(move fault);",
            "return Slot::Damaged(1);",
        ),
        "bad-binding": ("Slot::Missing =>", "Slot::Missing(extra) =>"),
        "used-twice": (
            "ready.push!(move item);",
            "ready.push!(move item); ready.push!(move item);",
        ),
        "empty-twice": (
            "slots.push!(Slot::Missing);",
            "let x = Slot::Missing; slots.push!(move x); slots.push!(move x);",
        ),
        "already-matched": (
            "ready.push!(move item);",
            "ready.push!(move item); slots.push!(move next);",
        ),
    }
    for label, (old, new) in invalid.items():
        Job(compiler, work, Source(label, changed([source], old, new))).reject()
    return list(invalid)


def reject_plans(source):
    # Bypass both frontends to exercise the independent ownership judgment.
    plan, _ = Workspace().build([("telemetry.ruex", source)])
    broken = {}
    for label in [
        "missing-arm",
        "duplicate-tag",
        "unknown-tag",
        "lost-binder",
        "wrong-type",
        "leak",
        "wrong-constructor",
        "missing-payload",
        "drop-after-pack",
        "match-source-reuse",
        "empty-twice",
        "write-scalar",
        "write-owner",
    ]:
        bad = deepcopy(plan)
        _, decode, main = bad["functions"]
        _, matched, arms = next(op for op in main["body"] if op[0] == "case")
        complete, _, damaged, bad_channel, truncated = sorted(arms)
        build = next(op for op in decode["body"] if op[0] == "variant")
        if label == "missing-arm":
            arms.remove(complete)
        elif label == "duplicate-tag":
            complete[0] = 1
        elif label == "unknown-tag":
            complete[0] = 7
        elif label == "lost-binder":
            complete[1] = None
        elif label == "wrong-type":
            main["locals"][complete[1]] = "u64"
        elif label == "leak":
            complete[2].remove(["drop", complete[1]])
        elif label == "wrong-constructor":
            build[2] = 2  # Both variants carry buffers, of different elements.
        elif label == "missing-payload":
            build[3] = None
        elif label == "drop-after-pack":
            decode["body"].insert(-1, ["drop", build[3]])
        elif label == "match-source-reuse":
            truncated[2].insert(0, ["drop", matched])
        elif label == "empty-twice":
            fill = next(op[-1] for op in decode["body"] if op[0] == "for")
            fill.append(next(op for op in fill if op[0] == "push"))
        elif label == "write-scalar":
            bad_channel[2].insert(0, ["set", bad_channel[1], bad_channel[1]])
        elif label == "write-owner":
            zero = next(op[1] for op in damaged[2] if op[0] == "lit" and op[2] == 0)
            damaged[2].insert(-2, ["push", damaged[1], zero])
        broken[label] = bad
    replies = list(bridge.request("check", broken.values()))
    require(len(replies) == len(broken), "incomplete Lean check")
    for label, reply in zip(broken, replies):
        require(reply.get("ok") is False, f"Lean accepted {label}")
    return list(broken)


def audit(compiler):
    source = Path(__file__).with_name("telemetry.ruex").read_text()
    rows = list(dict.fromkeys(cases()))
    results = Counter(predict(data)["result"] for data in rows)
    require(set(results) == set(range(6)), "missing batch outcome")
    witness = {
        "result": 4,
        "output": [1, 22, 21],
        "created": 6,
        "drops": [2, 5, 4, 1, 0, 3],
        "trap": False,
    }
    require(predict(DAMAGED) == witness, "lost transfer witness")
    require(predict(REPAIRED)["drops"] == [3, 0, 4, 1, 5, 2, 6], "repair order")
    require(predict(RETRACTED)["drops"] == [3, 2, 5, 4, 1, 0], "retraction order")

    with TemporaryDirectory() as tmp:
        work = Path(tmp)
        job = Trial(Source("telemetry", [source]), rows, predict)
        report = run_trial(compiler, work, job, with_c=True)
        rejected = reject_sources(compiler, work, source)
        bad_plans = reject_plans(source)

        # A needless clone reports precisely the same failure. The fresh ID
        # and early release distinguish it from moving the original evidence.
        clone = changed(
            [source],
            "return Batch::BadChecksum(move fault);",
            "let mut copy: Buffer<u64> = []; for n in borrow fault { copy.push!(n); } "
            "return Batch::BadChecksum(move copy);",
        )
        copied = {**witness, "created": 7, "drops": [3, 2, 5, 4, 1, 0, 6]}
        clone_job = Trial(Source("copy-fault", clone), [DAMAGED], lambda _: copied)
        run_trial(compiler, work, clone_job, with_c=True)

        # Omit the consumer's bounds check. Its abort preserves exactly
        # the released replacement, the empty slot array and the first emit.
        unsafe = changed([source], "if preview >= rows.len() { return 5; }", "")
        trap = {
            "result": None,
            "output": [4],
            "created": 7,
            "drops": [3, 0],
            "trap": True,
        }
        crash = Trial(Source("unguarded", unsafe), [BAD_PREVIEW], lambda _: trap)
        run_trial(compiler, work, crash, with_c=True)
    return {
        "telemetry": report,
        "results": dict(sorted(results.items())),
        "rejected_sources": rejected,
        "rejected_plans": bad_plans,
        "checksum": {"moved": witness, "cloned": copied},
        "preview": {"checked": predict(BAD_PREVIEW), "unchecked": trap},
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("compiler", type=Path)
    print(json.dumps(audit(parser.parse_args().compiler.resolve(strict=True)), indent=2))
