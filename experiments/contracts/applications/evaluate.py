"""Compare a csvjson executable with Python's CSV, UTF-8 and JSON libraries."""
import argparse
from collections import Counter
import csv
from io import StringIO
import json
from pathlib import Path
from random import Random
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "csvjson.ruex"
if __name__ == "__main__":
    sys.path.insert(0, str(HERE.parent))
from ruex import Compiler


def success(data):
    """Reference for inputs known to follow our quoting and table rules."""
    text = data.decode("utf-8-sig")
    records = csv.reader(StringIO(text, newline=""), strict=True)
    keys = next(records)
    if not keys or "" in keys or len(set(keys)) != len(keys):
        raise ValueError("invalid generated header")
    result = bytearray()
    for row in records:
        # An empty physical record is one empty field in this dialect.
        row = row or [""]
        if len(row) != len(keys):
            raise ValueError("invalid generated row width")
        obj = dict(zip(keys, row))
        line = json.dumps(obj, ensure_ascii=False, separators=(",", ":"))
        result.extend(line.encode("utf-8") + b"\n")
    return data, 0, result


def error(data, status, reason, offset):
    return data, status, f"{reason} at byte {offset}\n".encode("ascii")


def examples():
    for data in (
        b"only a header",
        b"key\n\n",
        b"a,b\r\n1,\r\n,2\r\n,",
        b'a,b\r"one\ntwo","three\r\nfour"\r',
        b'"say ""hi""","a,b"\n"""","cd\x00e"\n',
        b'"\r","\n","\t","\x00","\\"\n1,2,3,4,5',
        b'\xef\xbb\xbf"label"\r\n\xef\xbb\xbf\n',
        b"k\n" + bytes(range(16)).replace(b"\n", b"").replace(b"\r", b""),
        b"k\n" + bytes(range(16, 32)),
        b"x,y\n 01 ,true\nnull,1e12",
        b"d,k,o\n1,2,3",  # all three keys hash to the same slot
        'é,e\u0301,漢字\n🙂,𐀀,\U0010ffff'.encode(),
        "k\n\u007f\u0080\u07ff\u0800\ud7ff\ue000\uffff\U00010000\U0010ffff".encode(),
    ):
        yield success(data)

    # Hand-specified syntax and table errors. Python accepts a quote
    # inside a plain field, and has no policy for repeated header names.
    for case in (
        (b"", 3, "empty header", 0),
        (b"\xef\xbb\xbf", 3, "empty header", 3),
        (b"\n", 3, "empty header", 0),
        (b",y", 3, "empty header", 0),
        (b"x,", 3, "empty header", 2),
        (b'x,"",z', 3, "empty header", 2),
        (b'x,"x"', 3, "duplicate header", 2),
        (b'"a""b","a""b"', 3, "duplicate header", 7),
        (b"c,i,o,i", 3, "duplicate header", 6),
        (b'k"ey', 2, "quote inside plain field", 1),
        (b'"k', 2, "unterminated quote", 2),
        (b'k\n"a""', 2, "unterminated quote", 6),
        (b'"k" ,b', 2, "text after closing quote", 3),
        (b'k\na\nb\n"c"x', 2, "text after closing quote", 9),
        ('k\nα"β'.encode(), 2, "quote inside plain field", 4),
        (b"k\n1,", 4, "extra field", 4),
        (b"a,b\r\n1,2\r\n3,4,5", 4, "extra field", 14),
        (b'a,b\n"x"\r\n', 4, "missing field", 7),
        (b"a,b\n1", 4, "missing field", 5),
        (b"a,b\n\n", 4, "missing field", 4),
        (b"\xff", 5, "invalid UTF-8", 0),
        (b'a,"a"\n\x80', 5, "invalid UTF-8", 6),
        (b"a\n\xf0\x9f\x98", 5, "invalid UTF-8", 2),
        (b"a\n\xef\xbb", 5, "invalid UTF-8", 2),
    ):
        yield error(*case)


def utf8_cases():
    # Sweep all byte values at the start of a value, at each restricted
    # second byte, and as the last byte of a three- or four-byte sequence.
    for before, after in (
        (b"", b""), (b"\xc2", b""), (b"\xe0", b"\x80"), (b"\xed", b"\xbf"),
        (b"\xf0", b"\x80\x80"), (b"\xf4", b"\xbf\xbf"),
        (b"\xe2\x80", b""), (b"\xf0\x90\x80", b""),
    ):
        for b in range(256):
            value = (before + bytes([b]) + after).replace(b'"', b'""')
            data = b'key\nvalid\n"' + value + b'"'
            try:
                data.decode("utf-8")
            except UnicodeDecodeError as exc:
                yield error(data, 5, "invalid UTF-8", exc.start)
            else:
                yield success(data)


def generated():
    rng = Random(87102)
    alphabet = 'a0 é雪🙂\u0301"\\,\n\r\t\x00\x01\x7f'

    def field():
        return "".join(rng.choices(alphabet, k=rng.randrange(24)))

    for i in range(256):
        width = rng.randint(1, 12)
        quote = rng.choice([csv.QUOTE_MINIMAL, csv.QUOTE_ALL])
        ending = "\r\n" if quote == csv.QUOTE_MINIMAL else rng.choice(["\r\n", "\n", "\r"])
        stream = StringIO(newline="")
        writer = csv.writer(stream, quoting=quote, lineterminator=ending)
        writer.writerow([f"{column}.{field()}" for column in range(width)])
        for _ in range(rng.randint(1, 9)):
            writer.writerow([field() for _ in range(width)])
        raw = stream.getvalue().encode("utf-8")
        if i % 2:
            raw = raw[:-len(ending)]
        if i % 3 == 0:
            raw = b"\xef\xbb\xbf" + raw
        yield success(raw)
        # No prefix of JSON may leak when the final record is broken.
        prefix = raw + ending.encode("ascii") if i % 2 else raw
        broken = prefix + b'"unclosed'
        yield error(broken, 2, "unterminated quote", len(broken))


def large_cases():
    yield success(b"k\n" + b"v\n" * 50000)
    yield success(b"k\n" + b"v" * 1048576)
    keys = b",".join(f"key{i}".encode() for i in range(16384))
    yield success(keys + b"\n" + b"," * 16383)
    yield error(keys + b',"key27"', 3, "duplicate header", len(keys) + 1)


def check(binary, case):
    data, status, expected = case
    run = subprocess.run([binary], input=data, capture_output=True, timeout=15)
    if run.returncode != status or run.stdout != expected or run.stderr:
        raise RuntimeError(
            f"input ({len(data)} bytes) {data[:128]!r}, expected exit {status} "
            f"and {len(expected)} bytes {bytes(expected[:128])!r}, got exit {run.returncode} "
            f"and {len(run.stdout)} bytes {run.stdout[:128]!r}, stderr {run.stderr[:128]!r}"
        )


def check_limit(binary):
    # Each output line has 65,536 bytes including punctuation and LF.
    prefix = b"x" * 65528 + b"\n"
    at_limit = prefix + b"\n" * 1024
    expected = bytes(success(prefix + b"\n")[2])
    with tempfile.TemporaryFile() as output:
        run = subprocess.run([binary], input=at_limit, stdout=output, stderr=subprocess.PIPE,
                             timeout=60)
        output.seek(0)
        if run.returncode or run.stderr or any(output.read(65536) != expected for _ in range(1024)):
            raise RuntimeError("incorrect output at the 64 MiB limit")
        if output.read(1):
            raise RuntimeError("extra bytes at the 64 MiB limit")
    over = at_limit[:-1] + b"v"
    check(binary, error(over, 6, "output exceeds 64 MiB", len(over) - 1))


def evaluate(binary, stress=False):
    counts = Counter()
    for suite in (examples, utf8_cases, generated):
        for case in suite():
            check(binary, case)
            counts[case[1]] += 1
    if stress:
        previous = csv.field_size_limit(16 * 1024 * 1024)
        try:
            for case in large_cases():
                check(binary, case)
                counts[case[1]] += 1
        finally:
            csv.field_size_limit(previous)
        check_limit(binary)
        counts[0] += 1
        counts[6] += 1
    return counts


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    compiler = cli.add_mutually_exclusive_group()
    compiler.add_argument("--frontend", type=Path, help="build with this frontend and --backend x64")
    compiler.add_argument("--binary", type=Path, help="test an already built csvjson executable")
    cli.add_argument("--stress", action="store_true", help="include large tables and the 64 MiB boundary")
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(prefix="csvjson-") as work:
        if args.binary:
            binary = args.binary.resolve()
        else:
            driver = Compiler(work, args.frontend)
            interface = driver.interface(SOURCE)
            if "main" not in interface or not all(f["no_panic"] for f in interface.values()):
                raise RuntimeError("all functions must declare no_panic")
            binary = Path(work) / "csvjson"
            driver.build(SOURCE, binary, backend="x64")
        counts = evaluate(binary, args.stress)
    print(json.dumps({"cases": sum(counts.values()), "by_exit": dict(sorted(counts.items())),
                      "status": "equal"}))


if __name__ == "__main__":
    main()
