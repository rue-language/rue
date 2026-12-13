"""Compare dispatch, cancellation and rerouting in a single command stream.

From experiments/contracts after (cd design/formal && lake build), run
python3 -m design.native.tests.ownership_trial /absolute/path/to/ruec
"""

import argparse
import json
from pathlib import Path
from random import Random
from tempfile import TemporaryDirectory

from ...bridge import require
from ..audit import run_trial
from .cases import Source, Trial, changed

# Dispatch the middle shipment, reuse the vacated tail, cancel the first,
# replace the dispatch, then reuse and remove again. One shipment is still
# waiting when the caller takes responsibility for the returned queue.
EXAMPLE = bytes([0, 10, 0, 20, 0, 30, 1, 1, 0, 40, 2, 0, 3, 0, 0, 50, 1, 0])
ORDER = bytes([0, 10, 0, 20, 0, 30, 1, 1, 1, 0])
EXPECTED = {
    "created": 12,
    "drops": [2, 3, 4, 5, 10, 11, 0, 8, 9, 6, 7, 1],
    "output": [2, 30, 2, 1002, 4, 40, 4, 1004],
    "result": 2,
    "trap": False,
}


def predict(data):
    # A ticket identifies the enqueue event, even when all payloads coincide.
    # Each ticket owns a route and a contents ID, allocated in that order.
    live = {}
    waiting = []
    delivered = []
    drops = []
    count = 2

    def release(ticket):
        first = live.pop(ticket)
        drops.extend((first, first + 1))

    commands = zip(data[::2], data[1::2])
    for ticket, (cmd, arg) in enumerate(commands):
        if cmd == 0:
            live[ticket] = count
            count += 2
            waiting.append(ticket)
        elif cmd in (1, 2, 3):
            pos = 0 if cmd == 3 else arg
            if pos >= len(waiting) or (cmd == 3 and arg >= len(delivered)):
                # Prior releases remain visible. A trap does not unwind.
                return {
                    "output": [],
                    "result": None,
                    "trap": True,
                    "drops": drops,
                    "created": count,
                }
            selected = waiting.pop(pos)
            if cmd == 1:
                delivered.append(selected)
            elif cmd == 2:
                release(selected)
            else:
                release(delivered[arg])
                delivered[arg] = selected

    for ticket in reversed(waiting):
        release(ticket)
    drops.append(0)
    output = []
    for ticket in delivered:
        output.extend([ticket, data[2 * ticket + 1], ticket, ticket + 1000])
    for ticket in reversed(delivered):
        release(ticket)
    drops.append(1)
    require(not live and len(drops) == count, "oracle lost a shipment")
    return {
        "result": len(delivered),
        "output": output,
        "trap": False,
        "drops": drops,
        "created": count,
    }


def cases():
    yield b""
    yield EXAMPLE
    yield ORDER
    yield bytes([255, 1]) + ORDER
    yield EXAMPLE + b"\x01"  # incomplete command
    for cmd in (1, 2, 3):
        yield bytes([cmd, 0])
        yield EXAMPLE + bytes([cmd, 255])  # fail after releasing two parcels
    # Cover every removal index on either side of the first few resizes.
    for n in (1, 2, 3, 4, 7, 8, 9, 15, 16, 17, 33, 256):
        pending = bytes([0, 42]) * n
        for pos in range(n) if n <= 17 else (0, n // 2, n - 1):
            # Overwrite the old tail, then collect every survivor, alternating
            # between the last and first slots. Grow the destination as well.
            drain = bytes(b for k in range(n, 0, -1) for b in (1, k - 1 if k % 2 else 0))
            yield pending + bytes([1, pos, 0, 255]) + drain
    # Reroute each possible destination, including both ends.
    for i in range(17):
        yield bytes([0, 1, 1, 0]) * 17 + bytes([0, 2, 3, i, 0, 3, 3, i])
    rng = Random(1951)
    for _ in range(48):
        row = bytearray()
        size = sent = 0
        for _ in range(rng.randrange(10, 65)):
            choices = [0, 0, 0, 1, 2, 3] if sent else [0, 0, 1, 2]
            cmd = rng.choice(choices) if size else 0
            if cmd == 0:
                arg = rng.randrange(256)
                size += 1
            else:
                arg = rng.randrange(sent if cmd == 3 else size)
                size -= 1
                sent += int(cmd == 1)
            row.extend([cmd, arg])
        yield bytes(row)


def audit(compiler):
    require(predict(EXAMPLE) == EXPECTED, "dispatch oracle changed")
    text = Path(__file__).with_name("ownership.ruex").read_text()
    rows = list(cases())
    with TemporaryDirectory() as tmp:
        work = Path(tmp)
        trial = Trial(Source("dispatch", [text]), rows, predict)
        result = run_trial(compiler, work, trial, with_c=True)

        # With rerouting, FIFO gives identical results and output. Only the
        # release log exposes which parcel was cancelled. Without rerouting
        # the payloads are also visibly swapped, even though both return 2.
        wrong = changed(
            [text], "sent.push!(waiting.remove!(arg))", "sent.push!(waiting.remove!(0))"
        )
        fifo = {
            EXAMPLE: {**EXPECTED, "drops": [4, 5, 2, 3, 10, 11, 0, 8, 9, 6, 7, 1]},
            ORDER: {
                "created": 8,
                "drops": [6, 7, 0, 4, 5, 2, 3, 1],
                "output": [0, 10, 0, 1000, 1, 20, 1, 1001],
                "result": 2,
                "trap": False,
            },
        }
        require(predict(ORDER)["output"] != fifo[ORDER]["output"], "weak order witness")
        mutant = Trial(Source("fifo", wrong), [EXAMPLE, ORDER], fifo.__getitem__)
        run_trial(compiler, work, mutant, with_c=True)
        return {
            "dispatch": result,
            "reroute": {"expected": EXPECTED, "fifo": fifo[EXAMPLE]},
            "order": {"expected": predict(ORDER), "fifo": fifo[ORDER]},
        }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("compiler", type=Path)
    print(json.dumps(audit(cli.parse_args().compiler.resolve(strict=True)), indent=2))
