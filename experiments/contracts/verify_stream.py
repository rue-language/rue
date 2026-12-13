"""Compare complete byte filters on a finite alphabet, shortest input first."""
from itertools import product
from hashlib import sha256
from pathlib import Path
from struct import Struct
import subprocess
import tempfile
from time import monotonic

from oracle import ContractViolation, EvaluationLimit, Program, SourceError, Trap
from ruex import review
from verify import Inconclusive, NATIVE_SECONDS, ORACLE_SECONDS


MAX_LENGTH = 32
MAX_CASES = 100_000
MAX_OUTPUT = 4096
MAX_TRANSCRIPT = 16 * 1024 * 1024
FRAME = Struct("<QQ")
STREAM = {"params": [{"borrowed_slice": "u64"}], "result": "u64"}


def domain(alphabet, length):
    if not alphabet or len(set(alphabet)) != len(alphabet):
        raise Inconclusive("supply a nonempty alphabet of distinct bytes")
    if not 0 <= length <= MAX_LENGTH:
        raise Inconclusive(f"maximum length must be in [0, {MAX_LENGTH}]")
    count = sum(len(alphabet) ** n for n in range(length + 1))
    if count > MAX_CASES:
        raise Inconclusive(f"{count} inputs exceed the {MAX_CASES} case budget")
    return [bytes(case) for n in range(length + 1) for case in product(sorted(alphabet), repeat=n)]


def native(compiler, source, cases):
    asm = compiler.request("asm", source)
    harness = Path(__file__).with_name("stream_sweep.c")
    binary = source.with_suffix(".bin")
    subprocess.run(["cc", "-std=c11", "-O2", f"-DMAX_LENGTH={MAX_LENGTH}",
                    f"-DMAX_OUTPUT={MAX_OUTPUT}", f"-DMAX_TRANSCRIPT={MAX_TRANSCRIPT}",
                    harness, "-x", "assembler", "-", "-o", binary],
                   input=asm, text=True, check=True)
    inputs = b"".join(bytes([len(data)]) + data for data in cases)
    with tempfile.TemporaryFile(dir=source.parent) as output:
        try:
            run = subprocess.run([binary.resolve()], input=inputs, stdout=output,
                                 stderr=subprocess.PIPE, timeout=NATIVE_SECONDS)
        except subprocess.TimeoutExpired:
            raise Inconclusive(f"{source.stem} exceeded the native execution budget") from None
        if run.returncode or len(run.stderr) != FRAME.size * len(cases):
            raise Inconclusive(f"{source.stem} failed to return all stream results "
                               f"within output limits (exit {run.returncode})")
        output.seek(0)
        transcript = output.read(MAX_TRANSCRIPT + 1)
    if len(transcript) > MAX_TRANSCRIPT:
        raise Inconclusive(f"{source.stem} exceeded the total output budget")
    return run.stderr, transcript


def observation(status, output):
    return {"exit": status, "stdout_hex": output.hex()}


def evaluate(compiler, source, snapshot, cases, baseline=None):
    source.write_bytes(snapshot)
    interface = compiler.interface(source).get("main")
    if not interface or interface.get("types") != STREAM or not interface["no_panic"]:
        raise Inconclusive(f"{source.stem} needs a no_panic main with borrowed [u64] input")
    if baseline is not None:
        changes = list(review({"main": baseline}, {"main": interface}))
        if changes:
            raise Inconclusive(", ".join(changes))
    try:
        program = Program(snapshot.decode("utf-8"))
    except (UnicodeError, SourceError) as error:
        raise Inconclusive(f"cannot interpret {source.stem}: {error}") from None
    frames, transcript = native(compiler, source, cases)
    if len(frames) != FRAME.size * len(cases):
        raise Inconclusive(f"{source.stem} returned an incomplete stream transcript")
    deadline = monotonic() + ORACLE_SECONDS
    results = []
    start = 0
    for data, (result, end) in zip(cases, FRAME.iter_unpack(frames)):
        if not start <= end <= len(transcript) or end - start > MAX_OUTPUT:
            raise Inconclusive(f"{source.stem} returned an invalid output boundary")
        actual = transcript[start:end]
        start = end
        expected = bytearray()

        def write(chunk):
            if len(expected) + len(chunk) > MAX_OUTPUT:
                raise EvaluationLimit("interpreter output budget exceeded")
            expected.extend(chunk)

        try:
            code = program.run(input_bytes=data, write=write,
                               emit=lambda number: write(f"{number}\n".encode("ascii")))
        except (ContractViolation, EvaluationLimit, SourceError, Trap) as error:
            raise Inconclusive(f"{source.stem} oracle failed on input {data.hex()!r}: {error}") from None
        if monotonic() >= deadline:
            raise Inconclusive(f"{source.stem} exceeded the oracle execution budget")
        if result != code or actual != expected:
            raise Inconclusive(f"{source.stem} x64 and oracle disagree on input {data.hex()!r}")
        # Compare raw return values to the oracle first. Across the two
        # programs, only the exit status exposed by stream.c is observable.
        results.append((result if result <= 255 else 1, actual))
    if start != len(transcript):
        raise Inconclusive(f"{source.stem} returned extra output")
    return interface, results


def digest(results):
    transcript = sha256()
    for status, data in results:
        transcript.update(FRAME.pack(status, len(data)))
        transcript.update(data)
    return transcript.hexdigest()


def compare_streams(compiler, source, spec, alphabet, length):
    compiler.require_x64()
    cases = domain(alphabet, length)
    reference = spec.read_bytes()
    candidate = source.read_bytes()
    with tempfile.TemporaryDirectory(dir=compiler.work) as work:
        base, expected = evaluate(compiler, Path(work) / "spec.ruex", reference, cases)
        _, actual = evaluate(compiler, Path(work) / "candidate.ruex", candidate, cases, base)
    report = {"function": "main", "backend": "x64", "oracle": True,
              "domain": {"alphabet_hex": bytes(sorted(alphabet)).hex(), "max_length": length},
              "cases": len(cases), "mismatches": 0, "first": None,
              "expected_sha256": digest(expected), "actual_sha256": digest(actual)}
    for data, want, got in zip(cases, expected, actual):
        if want != got:
            report["mismatches"] += 1
            if report["first"] is None:
                report["first"] = {"input_hex": data.hex(), "expected": observation(*want),
                                   "actual": observation(*got)}
    report["status"] = "different" if report["mismatches"] else "equal"
    return report
