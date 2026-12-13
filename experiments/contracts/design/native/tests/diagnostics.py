"""Typed MIDI errors, the compiled enum fixture and a stale policy witness.

Run from experiments/contracts after building design/formal.
    python3 -m design.native.tests.diagnostics /absolute/path/to/ruec
"""

import argparse
import json
from collections import Counter
from copy import deepcopy
from pathlib import Path
from struct import unpack_from
from tempfile import TemporaryDirectory

from ... import bridge
from ...bridge import FORMAL, HERE, require
from ...collection_audit import success
from ...examples.monitor import inputs, peak
from ...examples.tracks import reference as midi
from ..audit import Job, compare_json, run_trial
from .cases import Source, Trial, changed


def predict(data):
    """Use the earlier independent decoder to locate the first failed operation."""
    owners = []

    def report(status, *values):
        return success(status, list(reversed(range(len(owners)))), list(values))

    if len(data) > 8192:
        return report(5, len(data))
    if len(data) < 14:
        return report(2, len(data))
    # Decode framing separately from the event parser so we distinguish
    # a truncated file from a malformed event within a complete chunk.
    magic, size, fmt, count, ppqn = unpack_from(">4sIHHH", data)
    if (magic, size, fmt) != (b"MThd", 6, 1) or not (1 <= count <= 128 and 1 <= ppqn < 32768):
        return report(1)
    owners.append(None)
    offset = 14
    for i in range(1, count + 1):
        if len(data) - offset < 8:
            return report(2, len(data))
        tag, length = unpack_from(">4sI", data, offset)
        if tag != b"MTrk":
            return report(3, i)
        start = offset + 8
        offset = start + length
        if offset > len(data):
            return report(2, len(data))
        owners.append(None)
        try:
            notes = midi.parse(data[start:offset])
        except ValueError:
            return report(3, i)
        channels = {n[1] for n in notes}
        if len(channels) > 1:
            return report(3, i)
        owners[i] = [i, next(iter(channels), 0), len(notes), sum(n[3] for n in notes)]
    if offset < len(data):
        return report(4, offset)
    return report(0, ppqn, count, *(v for track in owners[1:] for v in track))


def binding(compiler, work):
    """A policy can be internally consistent and stale for a different plan."""
    text = (FORMAL / "divisor.ruex").read_text()
    correct = Source("nonzero", [text])
    baseline = run_trial(
        compiler, work, Trial(correct, [b""], lambda _: success(5, [])), with_c=True
    )
    invalid = changed([text], "Value(2)", "Value(0)")
    Job(compiler, work, Source("zero", invalid)).reject()

    job = Job(compiler, work, Source("range-proof", [text]))
    plan, policy = job.translate(job.workspace.files(job.paths))
    compare_json("divisor proof fixture", plan, json.loads((FORMAL / "divisor.json").read_text()))
    good = bridge.derive(plan)
    require(len(good) == 2, good)
    altered = deepcopy(plan)
    first = altered["functions"][0]["body"][0]
    require(first[0] == "lit" and first[2] == 2, "expected the constructor operand")
    first[2] = 0
    # The ownership checker and numeric policy checker answer different
    # questions. Never pass an altered plan to a native code generator.
    (ownership,) = bridge.request("ownership", [altered])
    (numeric,) = bridge.request("policy", [policy])
    require(ownership["ok"] and numeric["ok"], "failed to reproduce the independent checks")
    (derived,) = bridge.request("check", [altered])
    require(not derived["ok"] and "Nonzero" in derived["error"], derived)
    for claims in (policy, dict(policy, obligations=[])):
        try:
            bridge.validate((altered, claims))
        except bridge.Error as error:
            require("Nonzero" in str(error), error)
        else:
            raise AssertionError("stale evidence rescued an invalid plan")
    (result,) = bridge.model(altered, [b""])
    require(result["trap"], "the zero divisor must trap")
    try:
        compare_json("source plan", altered, plan)
    except AssertionError:
        return {
            "compiled": baseline,
            "invalid_source_rejected": True,
            "edited_plan_ownership_accepted": ownership["ok"],
            "edited_plan_trap": True,
            "derived": good,
            "edited_plan_rejection": derived["error"],
            "source_comparison_rejected": True,
        }
    raise AssertionError("edited plan was accepted as the original")


def monitor(compiler, work):
    """Compare the agent-written monitor with a direct definition of a rise."""
    source = Source("monitor", [(HERE / "examples" / "monitor.ruex").read_text()])
    trial = Trial(source, inputs(), lambda data: success(peak(data), [0]))
    return run_trial(compiler, work, trial, with_c=True)


def audit(compiler):
    folder = HERE / "examples" / "diagnostic"
    source = Source(
        "diagnostics",
        [(folder / name).read_text() for name in ("midi.ruex", "report.ruex")],
    )
    rows = list(midi.cases())
    base = midi.EXAMPLE
    rows.extend(
        base[:i] + bytes([n ^ (1 << bit)]) + base[i + 1 :]
        for i, n in enumerate(base)
        for bit in range(8)
    )
    results = Counter(predict(row)["result"] for row in rows)
    require(set(results) == set(range(6)), "not all decoder variants were covered")
    short, broken = base[:-1], midi.LATE_ERROR
    require(len(short) == len(broken) == 161, "expected equal length inputs")
    require(predict(short) == success(2, [4, 3, 2, 1, 0], [161]), "bad file truncation")
    require(predict(broken) == success(3, [5, 4, 3, 2, 1, 0], [5]), "bad track truncation")
    with TemporaryDirectory() as tmp:
        work = Path(tmp)
        payload = Source("payload", [(FORMAL / "payload.ruex").read_text()])
        return {
            "payload": run_trial(
                compiler,
                work,
                Trial(payload, [b""], lambda _: success(1, [0])),
                with_c=True,
            ),
            "binding": binding(compiler, work),
            "monitor": monitor(compiler, work),
            "diagnostics": run_trial(compiler, work, Trial(source, rows, predict), with_c=True),
            "results": dict(sorted(results.items())),
            "shortened": predict(short),
            "malformed": predict(broken),
        }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("compiler", type=Path)
    print(json.dumps(audit(parser.parse_args().compiler.resolve(strict=True)), indent=2))
