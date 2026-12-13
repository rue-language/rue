"""Differential tests for the source, raw bytes, embedded function and hardware.

Run after proof/audit.sh, from experiments/contracts, with trusted local tools.
"""

import argparse
import json
import subprocess
from itertools import product
from pathlib import Path
from random import Random
from struct import pack
from tempfile import TemporaryDirectory

from .. import bridge
from ..bridge import require
from ..collection_audit import success
from ..examples.tracks import reference as midi
from .audit import ENV, Job, compare_native, inspect_elf
from .tests.cases import TRACKS, Source, changed

HERE = Path(__file__).resolve().parent
BIN = HERE / "proof/.lake/build/bin"
MASK = (1 << 64) - 1


def expected(name, a, b, c, d):
    if name == "rank":
        return int((a, b) > (c, d))
    if name == "distance":
        return abs(a - b)
    if name == "pairs":
        return 1 if sorted((a, b)) >= sorted((c, d)) else 2
    raise ValueError(name)


def hardware(folder, code, name):
    """The static driver executes only locally generated, validated bytes."""
    (folder / "verified.bin").write_bytes(code)
    obj = folder / "words.o"
    exe = folder / "words"
    subprocess.run(["as", "--64", "-o", obj, HERE / "tests/words.S"], cwd=folder, check=True)
    subprocess.run(["ld", "-z", "noexecstack", "-o", exe, obj], cwd=folder, check=True)
    extremes = [0, 1, 127, 255, 2**32, 2**63 - 1, 2**63, MASK - 1, MASK]
    rng = Random(737)
    inputs = list(product(extremes, repeat=4))
    inputs += [tuple(rng.getrandbits(64) for _ in range(4)) for _ in range(10000)]
    result = subprocess.run(
        [exe],
        input=b"".join(pack("<4Q", *args) for args in inputs),
        capture_output=True,
        env=ENV,
        check=True,
        timeout=30,
    )
    want = b"".join(pack("<Q", expected(name, *args)) for args in inputs)
    require(result.stdout == want and not result.stderr, name)
    return len(inputs)


def verify(src, raw, image=None, *, reject=False, check_call=False):
    call = [BIN / "rue-validate", *(["--midi"] if check_call else []), src, raw]
    if image is not None:
        call.append(image)
    proc = subprocess.run(call, capture_output=True, check=False, env=ENV, timeout=30)
    require(proc.returncode == (1 if reject else 0), (call, proc.stderr))


def install(job, raw, *, reject=False):
    exe = job.folder / "bound"
    old = job.options
    try:
        job.options = [*old, "--kernel", f"choose={raw}"]
        job.call("build", exe, reject=reject)
    finally:
        job.options = old
    if reject:
        require(not exe.exists(), "installed a rejected kernel")
        return None
    image = exe.read_bytes()
    code = raw.read_bytes()
    require(inspect_elf(image) == 4096 + len(code), "wrong entry point")
    require(image[4096 : 4096 + len(code)] == code, "wrong installed bytes")
    return exe


def leaf(compiler, producer, work, name):
    src = HERE / "examples" / f"{name}.ruex"
    job = Job(compiler, work, Source(name, [src.read_text()]))
    plan = job.check()
    result = subprocess.run(
        [producer], input=src.read_bytes(), check=True, capture_output=True, env=ENV, timeout=30
    )
    code = result.stdout
    raw = job.folder / "candidate.bin"
    raw.write_bytes(code)
    verify(src, raw)
    subprocess.run(
        [BIN / "rue-challenge", src, raw],
        env=ENV,
        check=True,
        timeout=60,
        stdout=subprocess.DEVNULL,
    )
    image = install(job, raw)
    verify(src, raw, image)
    # Demand canonical form even if both source compilers ignore extra whitespace.
    altered = job.folder / "different.ruex"
    altered.write_bytes(src.read_bytes() + b"\n")
    verify(altered, raw, reject=True)
    tampered = job.folder / "different.bin"
    for bad in (code[:-1], code + b"\x90", code[:3] + bytes([code[3] ^ 1]) + code[4:]):
        tampered.write_bytes(bad)
        verify(src, tampered, reject=True)
    edited = bytearray(image.read_bytes())
    edited[4099] ^= 1
    tampered.write_bytes(edited)
    verify(src, raw, tampered, reject=True)
    direct, _ = job.build()
    rows = [bytes(xs) for xs in product((0, 1, 127, 128, 255), repeat=4)]
    rows.extend(bytes(n) for n in range(4))
    traces = list(bridge.model(plan, rows))
    require(len(traces) == len(rows), f"lost {name} results")
    for data, trace in zip(rows, traces):
        want = (
            success(expected(name, *data), [])
            if len(data) == 4
            else {"created": 0, "drops": [], "result": None, "output": [], "trap": True}
        )
        require(trace == want, (data, trace, want))
        for exe in direct, image:
            compare_native(exe, data, trace)
    return {
        "bytes": len(code),
        "hex": code.hex(),
        "bit_changes": len(code) * 8,
        "word_inputs": hardware(job.folder, code, name),
        "general_inputs": len(rows),
    }


def nesting(compiler, producer, work):
    """Regression from review. Reserve room for a subtraction under 64 conditions."""
    src = (HERE / "examples/distance.ruex").read_text()
    pre = src[: src.index("    if")]
    post = src[src.index("\n}\n") :]
    for n in (64, 65):
        body = "    " * (n + 1) + "return a;"
        for level in range(n, 0, -1):
            indent = "    " * level
            body = (
                f"{indent}if c >= a {{\n{indent}    return c - a;\n"
                f"{indent}}} else {{\n{body}\n{indent}}}"
            )
        text = pre + body + post
        job = Job(compiler, work, Source(f"depth{n}", [text]))
        proc = subprocess.run(
            [producer], check=False, input=text.encode(), capture_output=True, env=ENV, timeout=30
        )
        raw = job.folder / "deep.bin"
        if n == 64:
            require(proc.returncode == 0, "producer rejected depth 64")
            raw.write_bytes(proc.stdout)
            image = install(job, raw)
            verify(job.paths[0], raw, image)
            replay = subprocess.run(
                ["sh", HERE / "proof/replay.sh", job.paths[0], raw],
                check=False,
                capture_output=True,
                timeout=30,
            )
            require(replay.returncode == 1 and b"budget exceeded" in replay.stderr, "replay budget")
        else:
            require(proc.returncode == 2 and not proc.stdout, "producer accepted depth 65")
            job.call("check", reject=True)
            # Every node is 5 bytes of branch and 7 of guarded subtraction.
            # Duplicate a node to supply the exact encoding even for depth 65.
            prev = (work / "depth64/deep.bin").read_bytes()
            raw.write_bytes(prev[:12] + prev)
            verify(job.paths[0], raw, reject=True)
    return {"accepted": 64, "rejected": 65}


def wrong_field(compiler, work, src, raw, linked):
    # Key and velocity have the same type. This edit preserves the policy,
    # its caller, the frame layout and the total executable length.
    files = changed(TRACKS, "total + note.velocity", "total + note.key")
    job = Job(compiler, work, Source("wrong-score", files))
    plan = job.check()
    candidate = install(job, raw)
    orig = linked.read_bytes()
    wrong = candidate.read_bytes()
    diff = [pos for pos, (a, b) in enumerate(zip(orig, wrong)) if a != b]
    require(len(orig) == len(wrong) and diff == [12797], diff)
    require((orig[12797], wrong[12797]) == (0xC0, 0xB8), "unexpected field offset")
    verify(src, raw, candidate)
    verify(src, raw, candidate, check_call=True, reject=True)
    (trace,) = bridge.model(plan, [midi.EXAMPLE])
    require(trace["result"] == 2 and trace["output"][2::7] == [3, 4], trace)
    compare_native(candidate, midi.EXAMPLE, trace)
    return {"changed_file_offset": diff[0], "tracks": trace["output"][2::7]}


def ranking(compiler, work):
    src = HERE / "examples/rank.ruex"
    raw = work / "rank/candidate.bin"
    # This source comparison is independent of the plan-to-leaf comparison
    # in the Rust binder. It intentionally pins the full private definition.
    definition = src.read_text().split("\n\n")[1]
    require(TRACKS[1].count(definition) == 1, "reviewed ranking source differs from application")
    job = Job(compiler, work, Source("audition", TRACKS))
    plan = job.check()
    normal, _ = job.build()
    # A valid but unrelated function must also be rejected.
    install(job, work / "distance/candidate.bin", reject=True)
    wrong = work / "wrong.bin"
    data = bytearray(raw.read_bytes())
    data[3] ^= 1
    wrong.write_bytes(data)
    install(job, wrong, reject=True)
    for i, (original, edit) in enumerate([("b > d", "b >= d"), (" no_panic {", " {")]):
        mutated = Job(
            compiler, work, Source(f"wrong-{i}", [TRACKS[0], *changed(TRACKS[1:], original, edit)])
        )
        mutated.call("check")
        install(mutated, raw, reject=True)
    linked = install(job, raw)
    verify(src, raw, linked, check_call=True)
    bad_score = wrong_field(compiler, work, src, raw, linked)
    # None of the following edits touch a checked instruction range.
    # Verify the file header, entry, RX flags, load size, RW mapping,
    # non-executable stack and length independently of the CPU model.
    damaged = work / "corrupt-elf"
    image = linked.read_bytes()
    for pos in (0, 24, 68, 96, 124, 180):
        damaged.write_bytes(image[:pos] + bytes([image[pos] ^ 1]) + image[pos + 1 :])
        verify(src, raw, damaged, check_call=True, reject=True)
    damaged.write_bytes(image[:13310])
    verify(src, raw, damaged, check_call=True, reject=True)
    # The verified leaf alone cannot detect a caller loading the wrong
    # frame slot or jumping past the beginning of the leaf.
    corrupt = work / "corrupt-call"
    for pos in (3, 10, 17, 24, 29, 36):
        image = bytearray(linked.read_bytes())
        image[13270 + pos] ^= 8
        corrupt.write_bytes(image)
        verify(src, raw, corrupt)
        verify(src, raw, corrupt, check_call=True, reject=True)
    # Prologue, zeroing, guard, lookup, stride, addition, carry, increment,
    # backward branch, result, argument setup and the call to energy.
    faults = (
        0x3143,
        0x3163,
        0x31D0,
        0x31E4,
        0x31F3,
        0x3217,
        0x321A,
        0x3237,
        0x323C,
        0x324A,
        0x33AD,
        0x33C4,
    )
    for pos in faults:
        image = bytearray(linked.read_bytes())
        image[pos] ^= 1
        corrupt.write_bytes(image)
        verify(src, raw, corrupt, check_call=True, reject=True)
    # Ensure the --midi entry point actually invokes the buffer checks.
    # Change the trap target, stride, data pointer, removal call, length
    # decrement and the ABI's result slot without touching the ranking leaf.
    buffer_faults = (0x3D30, 0x3D37, 0x3D3F, 0x3D78, 0x3D94, 0x3809)
    # Independently perturb the callback displacement, decrement, dispatch,
    # data length, descriptor size, syscall, underflow jump and log label.
    release_faults = (0x1070, 0x3DBE, 0x3DCE, 0x3DE2, 0x3DF0, 0x3C52, 0x3C67, 0x3FDC)
    for pos in buffer_faults + release_faults:
        image = bytearray(linked.read_bytes())
        image[pos] ^= 1
        corrupt.write_bytes(image)
        verify(src, raw, corrupt)
        verify(src, raw, corrupt, check_call=True, reject=True)
    base = midi.EXAMPLE
    rows = list(midi.cases())
    count = len(rows)
    rows.extend(
        base[:i] + bytes([b ^ (1 << bit)]) + base[i + 1 :]
        for i, b in enumerate(base)
        for bit in range(8)
    )
    traces = list(bridge.model(plan, rows))
    require(len(traces) == len(rows), "lost MIDI results")
    for data, trace in zip(rows, traces):
        want = success(**midi.reference(data), drops=midi.expected_drops(data))
        require(trace == want, (data[:16], trace, want))
        for exe in normal, linked:
            compare_native(exe, data, trace)
    sample = traces[rows.index(base)]
    return {
        "rejected_caller_mutations": 6,
        "rejected_score_mutations": len(faults),
        "rejected_buffer_mutations": len(buffer_faults),
        "rejected_destructor_mutations": len(release_faults),
        "rejected_wrong_field": bad_score,
        "rejected_layout_mutations": 7,
        "corpus": count,
        "one_bit_edits": len(rows) - count,
        "sample": sample,
        "normal_bytes": normal.stat().st_size,
        "bound_bytes": linked.stat().st_size,
    }


def audit(compiler, producer):
    with TemporaryDirectory() as tmp:
        work = Path(tmp)
        report = {
            name: leaf(compiler, producer, work, name) for name in ("distance", "rank", "pairs")
        }
        report["depth"] = nesting(compiler, producer, work)
        report["midi"] = ranking(compiler, work)
        return report


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("compiler", type=Path)
    parser.add_argument("producer", type=Path)
    args = parser.parse_args()
    print(
        json.dumps(
            audit(args.compiler.resolve(strict=True), args.producer.resolve(strict=True)), indent=2
        )
    )
