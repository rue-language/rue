"""Test the semantic model, byte layout, heap representation and MIDI application."""
import argparse
import json
from pathlib import Path
from random import Random
import re
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT))
from applications.midi import polyphony, sweep as midi
from formal.data import check_data as data
from formal.data.shapes import programs
from formal.flow import check as flow
from oracle import Program, SCALARS
from ruex import Compiler

EXAMPLES = HERE / "examples"
MIDI = ROOT / "applications/midi/events.ruex"
SCAN = ROOT / "formal/flow/examples/contains_zero.ruex"
PACKETS = EXAMPLES / "packets.ruex"
SAMPLE = EXAMPLES / "sample.ruex"


def require(ok, detail):
    if not ok:
        raise data.Different(detail)


def compare(path, entry, rows, compiler=None):
    p = Program(path.read_text())
    results = data.compare(p, entry, rows, compiler=compiler, source=path)
    if entry == "main" and compiler:
        data.native_main(compiler, path, p, rows, results)
    return results


def sample_check(work, compiler):
    expected = json.loads((EXAMPLES/"sample.json").read_text())
    actual = data.definitions(Program(SAMPLE.read_text()))
    require(data.encode(actual) == data.encode(expected), "sample differs from the reviewed function")
    inputs = [["variant", "Entry", "Empty", None]]
    inputs += [["variant", "Entry", "Failed", n] for n in (0, 1, 2**32-1)]
    inputs += [["variant", "Entry", "Ready", ["record", "Sample", [a, b]]]
               for a in (0, 1, 255) for b in (0, 1, 255, 256, 65535)]
    results = compare(SAMPLE, "latest", [[v] for v in inputs], compiler)
    for v, r in zip(inputs, results):
        want = v[3][2][1] if v[2] == "Ready" else 0
        require(r["value"] == want and not r["output"], (v, r))
    changed = work/"wrong-slot.ruex"
    changed.write_text(SAMPLE.read_text().replace("match log[1]", "match log[0]"))
    require(data.encode(data.definitions(Program(changed.read_text()))) != data.encode(expected),
            "incorrect array slot passed pin")
    bad = compare(changed, "latest", [[inputs[-1]]], compiler)[0]
    require(bad["value"] == 0 and results[-1]["value"] == 65535, "wrong index went undetected")
    return len(results)


def reject_bad_terms():
    # Submit malformed terms directly. The surface parsers cannot reject
    # the input on Lean's behalf.
    base = data.definitions(Program(SAMPLE.read_text()))
    mutations = []
    for change in ("missing", "repeat", "binder", "projection", "type", "undeclared",
                   "recursive", "duplicate", "void", "range", "wide", "depth"):
        d = json.loads(data.encode(base))
        types = d["types"]
        fields = types[0][2]
        arms = d["functions"][0]["body"][2][3]
        if change == "missing":
            arms.pop()
        elif change == "repeat":
            arms[-1] = arms[1]
        elif change == "binder":
            arms[2][1] = "p"
        elif change == "projection":
            arms[0][2][2][-1] = "absent"
        elif change == "type":
            arms[0][2][2][-1] = "channel"
        elif change == "undeclared":
            fields[1][1] = "Bogus"
        elif change == "recursive":
            fields[1][1] = "Sample"
        elif change == "duplicate":
            fields[1][0] = "channel"
        elif change == "void":
            fields[1][1] = None
        elif change == "range":
            fields[1][3] = 65536
        elif change == "wide":
            types.append(["struct", "Wide", [[f"x{i}", "Entry", 0, 2**64-1] for i in range(6)]])
        else:
            for i in range(31):
                types.append(["struct", f"N{i}", [["v", types[-1][1], 0, 2**64-1]]])
        mutations.append((change, d))
    for change, bad in mutations:
        try:
            data.run_lean(bad, "latest", [[["variant", "Entry", "Empty", None]]])
        except ValueError as error:
            require("Lean declined" in str(error), (change, error))
        else:
            raise data.Different(f"accepted malformed {change} term")
    return len(mutations)


def generated_shapes(work, compiler):
    # Exercise both overlaid positions with different opposing widths.
    # Inclusion of the unit case checks zero filling at every position.
    rng = Random(839)
    kinds = ("bool", "u8", "u16", "u32", "u64")
    path = work/"generated.ruex"
    n = 0
    for a in kinds:
        for b in kinds:
            c, d = rng.choices(kinds, k=2)
            path.write_text(f"""struct A {{ x:{a}, y:{b} }} struct B {{ x:{c}, y:{d} }}
                enum S {{ P(A), Q(B), Empty }}
                struct Pair {{ head:S, tail:S }}
                fn identity(x:Pair)->Pair no_panic {{ x }}""")

            def member():
                k = rng.randrange(3)
                if k == 2:
                    return ["variant", "S", "Empty", None]
                x, y = (a, b) if k == 0 else (c, d)
                vs = [rng.randint(0, SCALARS[ty]) for ty in (x, y)]
                return ["variant", "S", "PQ"[k], ["record", "AB"[k], vs]]

            rows = [[["record", "Pair", [member(), member()]]] for _ in range(20)]
            answers = compare(path, "identity", rows, compiler)
            require(all(r["value"] == row[0] for row, r in zip(rows, answers)), path.read_text())
            n += len(rows)
    return n


def copy_check(work, compiler):
    path = work / "copy.ruex"
    strides = set()
    outputs = 0
    count = 0
    for source, stdout, result in programs():
        path.write_text(source)
        p = Program(source)
        strides.add(sum(data.layout_table(p)["T"]))
        rows = [[]]
        answers = data.compare(p, "main", rows, compiler=compiler, source=path)
        answer, = answers
        require((bytes(answer["output"]), answer["value"]) == (stdout, result),
                ("copy", count, source, answer))
        if compiler:
            data.native_main(compiler, path, p, rows, answers)
            # Keep the modeled program monomorphic. Also check that using
            # an opaque generic identity preserves its behavior natively.
            generic = source.replace("fn copy(v: T) -> T", "fn copy<V>(v: V) -> V")
            require(generic != source, "missing identity function")
            path.write_text(generic)
            data.native_main(compiler, path, Program(generic), rows, answers)
        outputs += stdout.count(b"\n") + 1
        count += 1
    return dict(programs=count, distinct_strides=len(strides), min_bytes=min(strides),
                max_bytes=max(strides), numbers=outputs)


def packet_check(work, compiler):
    # Both interpreters compute the values and bytes independently. Use
    # them as a memory oracle for the real code while it grows and drops
    # one Buffer, with a fixed array in the same frame.
    answers = compare(PACKETS, "packet", [[n] for n in range(256)], compiler)
    values = [bytes(r["packed"]) for r in answers]
    require(all(len(v) == 15 for v in values), "unexpected packet stride")
    require(values[1] == bytes([1]) + bytes(13) + bytes([254]), "inactive slot was nonzero")
    require(values[4].hex() == "0401040400000104000000fbff01fb", "wrong byte order")
    answer = compare(PACKETS, "main", [[]], compiler)[0]["value"]
    require(answer == 9780215414, ("checksum", answer))
    report = {"values": len(values), "stride": 15, "logical_bytes": 64, "checksum": answer}
    if not compiler:
        return report

    def stored(indices):
        return b"".join(values[i] for i in reversed(indices))

    # Growth first releases the full capacities 8 and 16. The last free
    # sees 13 untouched positions and 19 initialized ones after four sets.
    remaining = [2, 10, 9, 7] + list(range(4, 19))
    expected = stored(range(8)) + stored(range(16)) + b"\xa5" * (13 * 15) + stored(remaining)
    for backend in ("obj", "x64"):
        compiler.verification_backend = backend
        exe = work/f"probe-{backend}"
        compiler.link_harness(PACKETS, exe, ["-O2", "-Wl,--wrap=malloc,--wrap=free", HERE/"probe.c"])
        run = subprocess.run([exe], capture_output=True, timeout=8)
        require((run.returncode, run.stdout) == (0, f"{answer}\n".encode()),
                (backend, run.returncode, run.stdout, run.stderr[:100]))
        require(run.stderr == expected, (backend, "heap differs from reference", len(run.stderr)))
    report.update(heap_bytes=len(expected), heap_sha256=data.digest(expected))
    return report


def frame_check(work, compiler):
    """Compare raw memory from the actual MIDI application with the model and offline page."""
    source = MIDI.read_text()
    p = Program(source)
    state = ["record", "Position", [0, 22, 0]]
    frames = []
    while state[2][1] < len(midi.DEMO):
        start = state[2][1]
        result, = data.compare(p, "step", [[list(midi.DEMO), state]], compiler=compiler, source=MIDI)
        state = result["value"][2][1]
        require(start < state[2][1] <= len(midi.DEMO), "step must advance")
        frames.append(bytes(result["packed"]))
    require(len(frames) == 4 and all(len(b) == 26 for b in frames), "wrong frame count or size")
    recording = {"input": midi.DEMO.hex(), "output": midi.EXPECTED.decode().splitlines(),
                 "frames": [b.hex() for b in frames]}
    page = (MIDI.parent/"frames.html").read_text()
    match = re.search(r"^const recording = (.+);$", page, re.M)
    require(match and json.loads(match.group(1)) == recording, "stale MIDI recording")
    expected = b"\xa5" * (4*26) + b"".join(reversed(frames))
    if compiler:
        # A static input isolates the program's one allocation from the
        # usual stream reader's scratch buffer. Preserve its descending ABI.
        adapter = work/"note.c"
        adapter.write_text("""#include <stdint.h>
extern uint64_t rue_stream(const uint64_t *, uint64_t);
int main(void) {
    static const uint64_t note[] = {""" + ",".join(map(str, reversed(midi.DEMO))) + """};
    const uint64_t n = sizeof note / sizeof *note;
    return (int)rue_stream(note+n-1,n);
}
""")
        for backend in ("obj", "x64"):
            compiler.verification_backend = backend
            exe = work/f"note-{backend}"
            compiler.link_harness(MIDI, exe, ["-O2", "-Wl,--wrap=malloc,--wrap=free", adapter, HERE/"probe.c"])
            run = subprocess.run([exe], capture_output=True, timeout=5)
            require((run.returncode, run.stdout, run.stderr) == (0, midi.EXPECTED, expected),
                    ("MIDI allocation or output", backend, run.returncode, run.stderr[:80]))
    return {"frames": len(frames), "packed_sha256": data.digest(b"".join(frames))}


def midi_check(compiler):
    cases = list(midi.cases())
    rows = [[list(case)] for case in cases]
    p = Program(MIDI.read_text())
    answers = data.compare(p, "main", rows, compiler=compiler, source=MIDI)
    for case, answer in zip(cases, answers):
        midi.check("Lean", case, midi.reference(case), (answer["value"], bytes(answer["output"])))
    layout = data.layout_table(p)["Frame"]
    require(sum(layout) == 26 and len(layout) == 9, layout)
    return {"cases": len(cases), "frame": layout,
            "transcript_sha256": data.digest(data.encode(answers))}


def scan_check(work, compiler):
    # Replay the previously pinned source in its own interpreter. This
    # connects the earlier semantics to the code theorem in RueData.Scan.
    flow.build()
    raw = SCAN.read_text()
    values = [[], [0], [1, 0], [1, 2, 3], [255]*256 + [0]]
    rows = [[xs] for xs in values]
    answers = flow.compare(Program(raw), "contains_zero", rows, law="contains_zero",
                           source=SCAN, compiler=compiler)
    require([r["value"] for r in answers] == [int(0 in xs) for xs in values], answers)
    plan = bytes.fromhex((EXAMPLES/"contains_zero.hex").read_text())
    if compiler:
        for needle in (0, 1, 127, 255):
            path = work/f"scan-{needle}.ruex"
            body = raw.replace("== u8(0)", f"== u8({needle})")
            path.write_text(body)
            actual = subprocess.run([compiler.frontend, "scan-plan", path, "contains_zero"],
                                    capture_output=True, check=True, timeout=8)
            require(actual.stdout == plan[:6] + bytes([needle]) + plan[7:] and not actual.stderr,
                    f"unexpected plan for byte {needle}")
            path.write_text(body + """
                fn main()->u64 no_panic {
                    let xs:[u8]=[u8(1),u8(255),u8(0)];
                    if contains_zero(borrow xs) {1} else {0}
                }""")
            got = compare(path, "main", [[]], compiler)[0]["value"]
            require(got == int(needle in (0, 1, 255)), (needle, got))
    require(len(plan) == 11, "unexpected scan length")
    return plan


def loan_check(work, compiler):
    path = EXAMPLES/"observe.ruex"
    pinned = json.loads((EXAMPLES/"observe.json").read_text())
    require(data.encode(data.definitions(Program(path.read_text()))) == data.encode(pinned),
            "observe differs from its proven body")
    values = (0, 1, 255, 256, 32768, 65535)
    rows = [[a, b] for a in values for b in values]
    results = compare(path, "observe", rows, compiler)
    for row, answer in zip(rows, results):
        require(answer["value"] == ["record", "Readings", row] and not answer["output"],
                ("wrong snapshot", row, answer))
    # Both reads are legal after the set, but then the old reading is lost.
    wrong = work/"late.ruex"
    wrong.write_text(path.read_text().replace("before: saved", "before: inspect(borrow log[0])"))
    require(data.encode(data.definitions(Program(wrong.read_text()))) != data.encode(pinned),
            "late read still matched the pin")
    late, = compare(wrong, "observe", [[65535, 1]], compiler)
    require(late["value"] == ["record", "Readings", [1, 1]], "snapshot mutation")

    order = EXAMPLES/"order.ruex"
    good, = compare(order, "main", [[]], compiler)
    require(good["value"] == 131070 and bytes(good["output"]) == b"1\n2\n3\n", "index order")
    fail = work/"trap.ruex"
    fail.write_text(order.read_text().replace("index!(borrow out, 1)", "index!(borrow out, 1) + 1"))
    bad, = compare(fail, "main", [[]], compiler)
    require(bad == {"error": "out of bounds", "output": list(b"1\n")}, "index trap order")
    return {"pairs": len(rows), "mutation": {"expected": [65535, 1], "actual": late["value"][2]},
            "index_output": good["output"], "trap_prefix": bad["output"]}


def loan_terms():
    """Handwritten terms exercise permissions without either source parser."""
    n = ["number", 0]
    ref = ["loan", ["index", "xs", n]]
    def call(*args):
        return ["call", "f", list(args), False, False]

    def block(*stmts):
        return ["block", list(stmts), n]

    def trial(expr, ok, *, reverse=False):
        params = [["x", "&u64"], ["y", "u64"]]
        if reverse:
            params.reverse()
        src = dict(types=[], functions=[
            dict(name="f", params=params, result="u64", body=["name", "x"]),
            dict(name="test", params=[], result="u64", body=["block", [
                ["let", "xs", ["buffer", "u64"]], ["push", "xs", [None, n]],
                ["let", "ys", ["buffer", "u64"]], ["mut", "z", "u64", 0, 2**64-1, n]], expr])])
        try:
            r = data.run_lean(src, "test", [[]])
        except ValueError as error:
            require(not ok and "Lean declined" in str(error), (error, expr))
            return
        require(ok and r["results"][0].get("value") == 0, ("wrong acceptance", expr, r))

    invalid = [call(n, n), call(["loan", n], n), call(["borrow", "xs"], n),
               call(["loan", ["name", "z"]], n), call(["block", [], ref], n),
               call(ref, ["if", ["bool", False], ref, n]), ref,
               block(["let", "escaped", ref]), block(["push", "xs", [None, ref]]),
               call(["borrow", "z"], block(["assign", "z", n]))]
    for expr in invalid:
        trial(expr, False)
    count = len(invalid)
    for mutation in (["set", "xs", [n, n]], ["push", "xs", [None, n]]):
        for body in (block(mutation), ["if", ["bool", False], block(mutation), n],
                     call(["borrow", "z"], block(mutation))):
            trial(call(ref, body), False)
            trial(call(body, ref), False, reverse=True)
            trial(call(["loan", ["index", "xs", body]], n), False)
            count += 3
    trial(call(ref, block(["push", "ys", [None, n]])), True)
    trial(call(ref, call(ref, n)), True)
    entry = dict(types=[], functions=[dict(name="main", params=[["x", "&u64"]],
                                            result="u64", body=["name", "x"])])
    try:
        data.run_lean(entry, "main", [[7]])
    except ValueError as error:
        require("invalid entry parameters" in str(error), error)
    else:
        raise data.Different("loan escaped through entry ABI")
    return {"rejected": count + 1, "accepted": 2}


def lean_proofs(plan):
    subprocess.run(["lake", "env", "leanchecker", "-v", "RueData"], check=True,
                   cwd=HERE, stdout=sys.stderr, timeout=240)
    # Recheck both serialized fixtures even after a cached build.
    for module in ("Pin", "Observe"):
        subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", f"RueData/{module}.lean"],
                       check=True, cwd=HERE, stdout=sys.stderr, timeout=90)
    names = ["RueData.record_projection", "RueData.variant_selection", "MIDI.round_trip", "MIDI.all_bytes",
             "Polyphony.pinned", "Polyphony.checked_slot", "Polyphony.same_counter", "Polyphony.all_slots"]
    names.extend("RueData." + name for name in (
        "acceptsScalar_iff restrict_lookup reserve_shared reserve_other reserve_nested "
        "reserve_rejects_writes loan_once loan_direct_only").split())
    for prefix, theorems in {
            "Handle": "fits round_trip subloan compose bytes_read stack_read wrong_offset",
            "Observe": "well_typed decoded snapshot",
            "Sample": "well_typed decoded latest_ready latest_empty latest_failed",
            "Layout": "overlay_length overlay_slot payload_minimal slot_in_stride pack_length "
                      "read_pack pack_variant pack_append disjoint_elements load_pack packed_reads",
            "Scan": "accepted exact contains_zero check_edit check_immediate reject_jump wrong_jump "
                    "reject_immediate wrong_immediate"}.items():
        names.extend(f"RueData.{prefix}.{name}" for name in theorems.split())
    changed = list(plan)
    changed[9] = 10
    # Only integer byte lists derived locally enter the Lean command.
    # The two independent pins each have a CLI named main. Include only
    # the note proof namespace in the combined dependency inspection.
    note = (MIDI.parent/"NoteSlot.lean").read_text()
    note = note[note.index("namespace Polyphony"):note.index("end Polyphony") + len("end Polyphony")]
    source = f"""import RueData
{(MIDI.parent/"Bend.lean").read_text()}
{note}
open RueData.Scan
example : accepts 0 {list(plan)} = true := by decide +kernel
example : accepts 0 {changed} = false := by decide +kernel
example : run {changed} #[1,0] 14 = some false := by decide +kernel
example : run {list(plan)} #[1,0] 14 = some true := by decide +kernel
"""
    source += "".join(f"#print axioms {name}\n" for name in names)
    result = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                            cwd=HERE, input=source, text=True, capture_output=True, timeout=120)
    require(not result.returncode, (result.stdout[:1000], result.stderr[:500]))
    for name in names:
        pattern = "'" + re.escape(name) + "' "
        if re.search(pattern + "does not depend on any axioms", result.stdout):
            continue
        match = re.search(pattern + r"depends on axioms: \[([^\]]*)\]", result.stdout)
        require(match and set(match[1].split(", ")) <= {"propext", "Quot.sound", "Classical.choice"},
                f"unexpected axioms for {name}")
    return len(names)


def audit(work, frontend=None):
    data.build()
    compiler = Compiler(work, frontend) if frontend else None
    plan = scan_check(work, compiler)
    report = dict(spec_sha256=data.spec_digest(), native=bool(compiler), scan_plan=plan.hex(),
                  audited_theorems=lean_proofs(plan), samples=sample_check(work, compiler),
                  malformed=reject_bad_terms(), generated=generated_shapes(work, compiler),
                  copies=copy_check(work, compiler),
                  observations=loan_check(work, compiler), loans=loan_terms(),
                  polyphony=polyphony.sweep(frontend, work), counters=polyphony.proof(frontend),
                  packets=packet_check(work, compiler), midi=midi_check(compiler),
                  recording=frame_check(work, compiler), bend=midi.proof(frontend))
    if compiler:
        report["native_midi"] = midi.sweep(compiler.frontend, work)
        probe = subprocess.run([sys.executable, ROOT/"evals/loan_guard.py", "--frontend",
                                compiler.frontend], text=True, capture_output=True, timeout=60, check=True)
        report["guard_pages"] = probe.stdout.splitlines()
        require(len(report["guard_pages"]) == 2, "missing a native loan probe")
    return report


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, help="also compare native exports, heap and execution")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(prefix="rue-data-") as tmp:
        print(json.dumps(audit(Path(tmp), args.frontend), indent=2))


if __name__ == "__main__":
    main()
