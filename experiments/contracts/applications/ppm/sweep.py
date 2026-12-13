"""Compare the compiled Netpbm converter with an independent binary reference."""

import argparse
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
from struct import Struct
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT))
from oracle import Program
from ruex import Compiler

# One or more whitespace bytes between fields, possibly with comment lines.
# Deliberately consume exactly one separator before the binary raster.
WS = rb"[\x09-\x0d ]"
SEP = WS + rb"+(?:#[^\r\n]*[\r\n]" + WS + rb"*)*"
HEADER = re.compile(rb"P6" + (SEP + rb"([0-9]+)") * 3 + WS)
TIE = b"P6\n1 1\n255\n\x00\x00\xfa"
FRAME = Struct("<QQ")


def reference(data):
    """Return (exit status, stdout bytes) using a regex and big-endian unpacking."""
    header = HEADER.match(data[:255])
    if not header:
        return 2, b""
    width, height, limit = map(int, header.groups())
    if not all(1 <= n <= 65535 for n in (width, height, limit)):
        return 2, b""
    word = "H" if limit > 255 else "B"
    rgb, sample = Struct(">" + word * 3), Struct(">" + word)
    raster = memoryview(data)[header.end():]
    if len(raster) != rgb.size * width * height:
        return 3, b""
    converted = bytearray(b"P5" + data[2:header.end()])
    for r, g, b in rgb.iter_unpack(raster):
        if max(r, g, b) > limit:
            return 4, b""
        # Relative to green. divmod also handles negative differences.
        whole, remainder = divmod(299 * (r - g) + 114 * (b - g), 1000)
        converted.extend(sample.pack(g + whole + (remainder >= 500)))
    return 0, bytes(converted)


def cases():
    """Small corpus shared with the executable language spec and interpreter."""
    yield TIE
    pixel = b"\x00\x01\x02"
    for gap in (b" ", b"\t", b"\n", b"\v", b"\f", b"\r"):
        yield gap.join([b"P6", b"1", b"1", b"255", b""]) + gap + b"\x00\xff"
    yield b"P6\n# RGB\n2 1\n255\n#\n\r\x00\xff\xff"
    yield b"P6 #1\r#2\n01 #3\n1 00002 " + pixel
    yield b"P6\n2 2\n255\n" + bytes.fromhex("ff0000 00ff00 0000ff ffffff")
    for limit in (1, 2, 127, 254, 255, 256, 257, 1023, 32768, 65534, 65535):
        header = f"P6\n1 1\n{limit}\n".encode()
        rgb = Struct(">HHH" if limit > 255 else ">BBB")
        for color in ((limit, 0, 0), (0, limit, 0), (0, 0, limit), (limit, limit, limit)):
            yield header + rgb.pack(*color)
        if limit not in (255, 65535):
            yield header + rgb.pack(0, 0, limit + 1)
    for token in (b"0", b"-1", b"+1", b"65535", b"65536", b"18446744073709551617", b"1a"):
        for field in range(3):
            fields = [b"1", b"1", b"255"]
            fields[field] = token
            yield b"P6 " + b" ".join(fields) + b"\n" + pixel
    for header in (b"P5\n1 1\n255\n", b"P61 1 255\n", b"P6\n1#bad\n1 255\n",
                   b"P6\n1 1\n255#x\n", b"P6\n1 1\n#missing", b"P6\n65535 65535\n65535\n"):
        yield header + pixel
    wide = b"P6\n1 1\n65535\n\xff\xff\x00\x01\x80\x00"
    for k in range(len(wide) + 1):
        yield wide[:k]
    yield wide + TIE
    yield wide + b"\n"
    yield b"P6\n2 1\n10\n" + pixel + b"\x02\x0a\x0b"
    yield b"P6\n2 1\n256\n" + bytes(10) + b"\x01\x01"


def native_cases():
    """Any single-byte substitution plus complete byte and word sweeps."""
    yield from cases()
    for good in (TIE, b"P6\n1 1\n1023\n\x00\x20\x01\x00\x03\xff"):
        for index, old in enumerate(good):
            for new in range(256):
                if new != old:
                    yield good[:index] + bytes([new]) + good[index + 1:]
    # Each test image has 32 pixels. Cover every 8-bit red/green pair,
    # then every 16-bit value in each of the three sample positions.
    rgb = Struct(">HHH")
    for base in range(0, 65536, 32):
        block = range(base, base + 32)
        yield b"P6\n32 1\n255\n" + bytes(
            b for n in block for b in (n // 256, n % 256, (n // 256) ^ (n % 256)))
        yield b"P6\n32 1\n65535\n" + b"".join(
            rgb.pack(n, 65535 - n, (n * 257) % 65536) for n in block)


def cli_cases():
    """Exercise header length limits and long inputs through the real adapter."""
    for size in (254, 255, 256):
        yield b"P6" + b" " * (size - 10) + b"1 1 255\n\xff\x00\x00"
    yield b"P6\n" + b"9" * 230 + b" 1 255\n" + bytes(3)
    data = b"P6\n512 256\n65535\n" + bytes(range(256)) * (512 * 6)
    yield data
    yield data[:-1]
    yield data + b"\0"


def check(label, data, expected, actual):
    if actual != expected:
        message = f"{label}, input {data[:60].hex()}, {len(data)} bytes"
        raise ValueError(f"{message}, expected {expected[0]} and {expected[1][:32].hex()}, "
                         f"got {actual[0]} and {actual[1][:32].hex()}")


def native(compiler, src, backend, work, inputs, expected):
    compiler.verification_backend = backend
    runner = work / backend
    compiler.link_harness(src, runner, ["-O2", "-std=c11", "-DMAX_LENGTH=255", "-DMAX_OUTPUT=255",
                                        "-DMAX_TRANSCRIPT=16777216", ROOT / "stream_sweep.c"])
    framed = b"".join(bytes([len(data)]) + data for data in inputs)
    with tempfile.TemporaryFile(dir=work) as output:
        run = subprocess.run([runner], input=framed, stdout=output, stderr=subprocess.PIPE,
                             timeout=30, check=True)
        output.seek(0)
        results = output.read()
    if len(run.stderr) != FRAME.size * len(inputs):
        raise ValueError(f"{backend} returned the wrong number of frames")
    pos = 0
    for data, want, (status, end) in zip(inputs, expected, FRAME.iter_unpack(run.stderr)):
        if not pos <= end <= len(results):
            raise ValueError(f"{backend} returned an invalid frame boundary")
        check(backend, data, want, (status, results[pos:end]))
        pos = end
    if pos != len(results):
        raise ValueError(f"{backend} produced extra bytes")
    return sha256(run.stderr + results).hexdigest()


def run_cli(binary, data):
    run = subprocess.run([binary], input=data, capture_output=True, timeout=20)
    if run.stderr:
        raise ValueError(run.stderr[:200])
    return run.returncode, run.stdout


def every_rgb8(binaries):
    """Send every 8-bit RGB triple through both native adapters, one plane per red value."""
    header = b"P6\n256 256\n255\n"
    samples = bytearray(3 * 65536)
    samples[1::3] = b"".join(bytes([g]) * 256 for g in range(256))
    samples[2::3] = bytes(range(256)) * 256
    digest = sha256()
    for r in range(256):
        samples[0::3] = bytes([r]) * 65536
        data = header + samples
        wanted = reference(data)
        if wanted[0] or len(wanted[1]) != len(header) + 65536:
            raise ValueError("expected a complete grayscale plane")
        digest.update(wanted[1])
        for backend, runner in binaries.items():
            result = run_cli(runner, data)
            if result != wanted:
                if (result[0] or len(result[1]) != len(wanted[1])
                        or not result[1].startswith(b"P5" + header[2:])):
                    raise ValueError(f"{backend} failed to convert plane {r}")
                for i, (left, right) in enumerate(zip(wanted[1][len(header):], result[1][len(header):])):
                    if left != right:
                        raise ValueError(f"{backend} at {(r, i//256, i%256)} expected {left}, got {right}")
    return {"colors": 256**3, "outputs_sha256": digest.hexdigest()}


def sweep(frontend, work, *, all_rgb8=False):
    compiler = Compiler(work, frontend)
    compiler.require_x64()
    src = work / "gray.ruex"
    src.write_bytes((HERE / "gray.ruex").read_bytes())
    signatures = compiler.interface(src)
    if not signatures or any(not f["no_panic"] for f in signatures.values()):
        raise ValueError("every function must be checked for no_panic")
    parsed = Program(src.read_text())
    small = list(cases())
    for data in small:
        out = bytearray()
        code = parsed.run("main", input_bytes=data, write=out.extend)
        check("interpreter", data, reference(data), (code, bytes(out)))
    inputs = list(native_cases())
    expected = [reference(data) for data in inputs]
    transcripts = {}
    binaries = {}
    large = list(cli_cases())
    for backend in ("obj", "x64"):
        transcripts[backend] = native(compiler, src, backend, work, inputs, expected)
        binary = work / f"cli-{backend}"
        compiler.build(src, binary, backend)
        binaries[backend] = binary
        for data in large:
            check(backend, data, reference(data), run_cli(binary, data))
    if len(set(transcripts.values())) != 1:
        raise ValueError("different native transcripts")
    changed = work / "round.ruex"
    changed.write_text(src.read_text().replace("sum + u32(500)", "sum + u32(499)"))
    mutant = work / "mutant"
    compiler.build(changed, mutant, "obj")
    wanted = reference(TIE)
    actual = run_cli(mutant, TIE)
    if wanted != (0, b"P5\n1 1\n255\n\x1d") or actual != (0, b"P5\n1 1\n255\n\x1c"):
        raise ValueError("expected one-unit rounding error on the half-way pixel")
    report = {
        "source_sha256": sha256(src.read_bytes()).hexdigest(),
        "no_panic_functions": len(signatures), "interpreter_cases": len(small),
        "framed_cases": len(inputs), "cli_cases": len(large),
        "framed_status_counts": dict(Counter(status for status, _ in expected)),
        "transcript_sha256": transcripts,
        "rounding_witness": {"rgb": [0, 0, 250], "expected": 29, "actual": 28},
    }
    if all_rgb8:
        report["all_rgb8"] = every_rgb8(binaries)
    return report


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, required=True, help="trusted self-hosted compiler")
    cli.add_argument("--all-rgb8", action="store_true", help="also compare every 8-bit RGB triple")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(prefix="rue-ppm-") as tmp:
        print(json.dumps(sweep(args.frontend, Path(tmp), all_rgb8=args.all_rgb8), indent=2))
