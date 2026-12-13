"""Compare Rue's MIDI event decoder with an independent Standard MIDI File reader."""
import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
from struct import Struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT))
from oracle import Program
from ruex import Compiler

HEADER = Struct(">4sIHHH4sI")
FRAME = Struct("<QQ")
END = bytes.fromhex("00 ff 2f 00")
ON = bytes.fromhex("00 90 3c 64")


def smf(track, division=480):
    return HEADER.pack(b"MThd", 6, 0, 1, division, b"MTrk", len(track)) + track


# Tempo 120 BPM, middle C at velocity 100, then running status releases
# that note one quarter later. Tick counts are independent of tempo.
DEMO = smf(bytes.fromhex("00ff510307a120 00903c64 83603c00") + END)
EXPECTED = (b"tick,channel,event,number,value\n0,0,ppqn,0,480\n"
            b"0,0,tempo,0,500000\n0,1,on,60,100\n480,1,off,60,0\n480,0,end,0,0\n")


def reference(data):
    if len(data) < HEADER.size:
        return 2, b""
    magic, size, fmt, count, division, track, length = HEADER.unpack_from(data)
    if ((magic, size, fmt, count, track) != (b"MThd", 6, 0, 1, b"MTrk")
            or not 1 <= division <= 32767 or length != len(data) - HEADER.size):
        return 2, b""

    # A linear stream of octets, with no indexing or explicit offset arithmetic.
    stream = iter(data[HEADER.size:])

    def octet7():
        n = next(stream)
        if n >= 128:
            raise ValueError
        return n

    def vlq():
        value = 0
        for group in range(4):
            octet = next(stream)
            if not group and octet == 0x80:
                raise ValueError
            value = (value << 7) | (octet & 127)
            if octet < 128:
                return value
        raise ValueError

    tick, running = 0, None
    rows = ["tick,channel,event,number,value", f"0,0,ppqn,0,{division}"]
    try:
        while True:
            tick += vlq()
            first = next(stream)
            number = channel = 0
            if first >= 0xf0:
                running = None
                if first == 0xff:
                    tag = octet7()
                    count = vlq()
                    if tag == 0x2f:
                        if count or next(stream, None) is not None:
                            raise ValueError
                        rows.append(f"{tick},0,end,0,0\n")
                        return 0, "\n".join(rows).encode()
                    if tag == 0x51:
                        if count != 3:
                            raise ValueError
                        event = "tempo"
                        value = int.from_bytes([next(stream), next(stream), next(stream)], "big")
                        if not value:
                            raise ValueError
                    else:
                        event, value = "meta", tag
                        for _ in range(count):
                            next(stream)
                elif first in (0xf0, 0xf7):
                    event, value = ("sysex" if first == 0xf0 else "escape"), vlq()
                    for _ in range(value):
                        next(stream)
                else:
                    raise ValueError
            else:
                if first >= 128:
                    running = first
                    first = octet7()
                if running is None:
                    raise ValueError
                opcode, low = divmod(running, 16)
                channel = low + 1
                event = ("off", "on", "pressure", "control", "program", "touch", "bend")[opcode - 8]
                if event in ("program", "touch"):
                    value = first
                elif event == "bend":
                    value = (octet7() << 7) | first
                else:
                    number, value = first, octet7()
                    if event == "on" and value == 0:
                        event = "off"
            rows.append(f"{tick},{channel},{event},{number},{value}")
    except (StopIteration, ValueError):
        return 3, b""


def vlq(n):
    groups = [n & 127]
    while n >= 128:
        n >>= 7
        groups.append(n & 127 | 128)
    return bytes(reversed(groups))


def cases():
    """Corpus for the Lean evaluator, Python interpreter and both backends."""
    yield DEMO
    for i in range(len(DEMO)):
        yield DEMO[:i]
    yield DEMO + b"\0"
    for i in (0, 7, 9, 11, 17, 18, 21):
        yield DEMO[:i] + b"\xff" + DEMO[i + 1:]
    for division in (0, 1, 32767, 32768, 65535):
        yield smf(END, division)
    for snippet in ("", "00", "0081", "00907f", "0090ff01", "00900180", "00903c64",
                    "00ff", "00ff81", "00ff01", "00ff0181", "00ff018080",
                    "00ff2f0100", "00ff2f0000", "00ff51020000", "00ff5103000000",
                    "00f7ffffff7f", "00f08000", "00f0030102", "81", "8180", "818080"):
        yield smf(bytes.fromhex(snippet))
    for snippet in ("003c64", "8000", "8180808000", "00f1", "00fe", "00ff8100",
                    "00ff5103000000", "00ff51020101", "00ff510400000001",
                    "00ff5103000001", "00ff5103ffffff", "00f000", "00f702ffff",
                    "00ff7f030080ff", "00ef7f7f 000000 010040", "00cf01 007f 0000",
                    "00817f01 00927f7f 00a30000 00b47f7f 00c500 00d67f 00e77f7f"):
        yield smf(bytes.fromhex(snippet) + END)
    for interrupt in ("00ff0100", "00f001f7", "00f700"):
        yield smf(ON + bytes.fromhex(interrupt + " 003c00") + END)
    for delta in (0, 1, 127, 128, 16383, 16384, 2097151, 2097152, 268435455):
        yield smf(vlq(delta) + END[1:])
    yield smf(b"\0\xff\x01" + vlq(130) + bytes(range(130)) + END)
    yield smf((vlq(268435455) + ON[1:]) * 17 + END)


def native_cases():
    yield from cases()
    # Exhaustively corrupt one byte of the demo, retaining valid mutations too.
    for index, old in enumerate(DEMO):
        for new in range(256):
            if new != old:
                yield DEMO[:index] + bytes([new]) + DEMO[index + 1:]
    for status in range(0x80, 0xf0):
        args = b"\x7f" if 0xc0 <= status < 0xe0 else b"\x7f\x01"
        yield smf(bytes([0, status]) + args + b"\x01" + bytes(len(args)) + END)
    # Every 14-bit pitch wheel position, packed into groups of 32 running events.
    for base in range(0, 16384, 32):
        track = b"\0\xe0" + bytes([base & 127, base >> 7])
        yield smf(track + b"".join(bytes([1, n & 127, n >> 7])
                                   for n in range(base + 1, base + 32)) + END)


def cli_cases():
    yield DEMO
    payload = bytes(range(256)) * 256
    yield smf(b"\0\xf7" + vlq(len(payload)) + payload + END)
    track = ON + bytes.fromhex("8170 3c00 8170 3c64") * 8192
    yield smf(track + END)
    yield smf(track + END[:-1])  # Even a late error must leave stdout empty.


def check(label, data, expected, actual):
    if actual != expected:
        raise ValueError(f"{label} for {data[:80].hex()} ({len(data)} bytes) expected "
                         f"{expected[0]} {expected[1][:200]!r}, got {actual[0]} {actual[1][:200]!r}")


def native(compiler, src, backend, work, inputs, expected):
    compiler.verification_backend = backend
    runner = work / f"midi-{backend}"
    compiler.link_harness(src, runner, ["-O2", "-std=c11", "-DMAX_LENGTH=255",
                                       "-DMAX_OUTPUT=4096", "-DMAX_TRANSCRIPT=16777216",
                                       ROOT / "stream_sweep.c"])
    framed = b"".join(bytes([len(data)]) + data for data in inputs)
    with tempfile.TemporaryFile(dir=work) as output:
        run = subprocess.run([runner], input=framed, stdout=output, stderr=subprocess.PIPE,
                             timeout=30, check=True)
        output.seek(0)
        transcript = output.read()
    if len(run.stderr) != FRAME.size * len(inputs):
        raise ValueError(f"{backend} returned the wrong number of frames")
    start = 0
    for data, want, (status, end) in zip(inputs, expected, FRAME.iter_unpack(run.stderr)):
        if not start <= end <= len(transcript):
            raise ValueError(f"{backend} returned an invalid frame boundary")
        check(backend, data, want, (status, transcript[start:end]))
        start = end
    if start != len(transcript):
        raise ValueError(f"{backend} emitted extra bytes")
    return sha256(run.stderr + transcript).hexdigest()


def run_cli(binary, data):
    run = subprocess.run([binary], input=data, capture_output=True, timeout=20)
    if run.stderr:
        raise ValueError(run.stderr[:200])
    return run.returncode, run.stdout


def proof(frontend=None):
    """Replay the kernel proof and compare the two pins with the selected parser's output."""
    lean = HERE / "Bend.lean"
    src = HERE / "events.ruex"
    if frontend is None:
        from formal.data.check_data import definitions
        tree = definitions(Program(src.read_text()), lower=True)
    else:
        with tempfile.TemporaryDirectory(prefix="rue-bend-") as tmp:
            compiler = Compiler(Path(tmp), frontend)
            tree = json.loads(compiler.request("data", src))
    command, = [d for d in tree["types"] if d[1] == "Command"]
    bend, = [f for f in tree["functions"] if f["name"] == "bend"]
    run = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--run", lean],
                         cwd=ROOT / "formal/data", capture_output=True, timeout=90)
    if run.returncode:
        raise ValueError((run.stdout + run.stderr)[:1600].decode(errors="replace"))
    pin = json.loads(run.stdout)
    if json.dumps(pin, sort_keys=True) != json.dumps([command, bend], sort_keys=True):
        raise ValueError("compiler export disagrees with the proven MIDI command or function")
    return {"theorem": "MIDI.round_trip", "positions": 16384,
            "lean_sha256": sha256(lean.read_bytes()).hexdigest(), "compiler_export": frontend is not None}


def sweep(frontend, work):
    compiler = Compiler(work, frontend)
    compiler.require_x64()
    src = work / "events.ruex"
    src.write_bytes((HERE / "events.ruex").read_bytes())
    signatures = compiler.interface(src)
    if not signatures or any(not f["no_panic"] for f in signatures.values()):
        raise ValueError("every function must be checked for no_panic")
    check("reference", DEMO, (0, EXPECTED), reference(DEMO))
    parsed = Program(src.read_text())
    small = list(cases())
    for data in small:
        out = bytearray()
        code = parsed.run("main", input_bytes=data, write=out.extend,
                          emit=lambda n: out.extend(f"{n}\n".encode()), fuel=200_000)
        check("interpreter", data, reference(data), (code, bytes(out)))
    inputs = list(native_cases())
    expected = [reference(data) for data in inputs]
    large = list(cli_cases())
    transcripts = {}
    for backend in ("obj", "x64"):
        transcripts[backend] = native(compiler, src, backend, work, inputs, expected)
        binary = work / f"midi-cli-{backend}"
        compiler.build(src, binary, backend)
        for data in large:
            check(backend, data, reference(data), run_cli(binary, data))
    if len(set(transcripts.values())) != 1:
        raise ValueError("different native transcripts")
    changed = work / "velocity.ruex"
    changed.write_text(src.read_text().replace("kind == 9 && b != u8(0)", "kind == 9"))
    mutant = work / "midi-mutant"
    compiler.build(changed, mutant, "obj")
    check("velocity mutant", DEMO, (0, EXPECTED.replace(b",off,", b",on,")), run_cli(mutant, DEMO))
    return {
        "source_sha256": sha256(src.read_bytes()).hexdigest(),
        "no_panic_functions": len(signatures), "interpreter_cases": len(small),
        "framed_cases": len(inputs), "cli_cases": len(large),
        "framed_status_counts": dict(Counter(status for status, _ in expected)),
        "transcript_sha256": transcripts, "pitch_bend_values": 16384,
        "velocity_witness": {"tick": 480, "velocity": 0, "expected": "off", "actual": "on"},
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, required=True, help="trusted self-hosted compiler")
    cli.add_argument("--proof", action="store_true", help="also replay the pitch-bend theorem")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(prefix="rue-midi-") as tmp:
        report = sweep(args.frontend, Path(tmp))
        if args.proof:
            report["proof"] = proof(args.frontend)
        print(json.dumps(report, indent=2))
