"""Construct small SMF format 1 files and independently rank takes by channel."""

from io import BytesIO
from pathlib import Path
from random import Random
from struct import pack, unpack

MODULES = ("midi.ruex", "audition.ruex")
END = b"\x00\xff\x2f\x00"
TEMPO = b"\x00\xff\x51\x03\x07\xa1\x20" + END


def file(*chunks, ppqn=480):
    header = pack(">4sIHHH", b"MThd", 6, 1, len(chunks), ppqn)
    return header + b"".join(pack(">4sI", b"MTrk", len(c)) + c for c in chunks)


def vlq(n):
    buf = [n & 127]
    n >>= 7
    while n:
        buf.append(128 | (n & 127))
        n >>= 7
    return bytes(reversed(buf))


def part(channel, keys, velocity, duration=240):
    """Use running status for note-ons and the zero-velocity releases."""
    body = bytearray()
    for i, (key, strength) in enumerate(zip(keys, velocity)):
        body.append(0)
        if i == 0:
            body.append(0x90 | (channel - 1))
        body.extend((key, strength))
        body.extend(vlq(duration))
        body.extend((key, 0))
    return bytes(body) + END


# Track 5 replaces track 2 even though it has fewer notes. Tracks 3 and 5
# win. The exact tie between 5 and 4 goes to the earlier channel slot.
PARTS = (
    TEMPO,
    part(2, (43, 45, 47, 48), (100, 100, 100, 100)),
    part(1, (60, 64, 67), (90, 82, 96), 480),
    part(3, (72, 76), (80, 80)),
    part(2, (48, 55), (70, 90)),
)
EXAMPLE = file(*PARTS)
EXPECTED = {"output": [480, 2, 3, 1, 3, 268, 0, 60, 960, 5, 2, 2, 160, 0, 48, 240], "result": 2}
# Logical IDs: 0 decoded list; 1..5 notes from those tracks; 6 latest; 7 picks.
EXAMPLE_DROPS = [2, 0, 4, 1, 6, 5, 3, 7]
# Truncated event after two attacks. Recompute the outer length to reach it.
LATE_ERROR = file(*PARTS[:-1], PARTS[-1][:-4] + b"\x00\x90\x3c")
LATE_DROPS = [5, 4, 3, 2, 1, 0, 6]


def take(stream, n):
    payload = stream.read(n)
    if len(payload) != n:
        raise ValueError("short field")
    return payload


def number(stream):
    groups = []
    for _ in range(4):
        b = take(stream, 1)[0]
        groups.append(b & 127)
        if b < 128:
            if len(groups) > 1 and not groups[0]:
                raise ValueError("noncanonical VLQ")
            return sum(g << (7 * i) for i, g in enumerate(reversed(groups)))
    raise ValueError("VLQ too long")


def parse(payload):
    s = BytesIO(payload)
    tick = 0
    status = None
    notes = []
    while True:
        tick += number(s)
        first = take(s, 1)[0]
        if first == 255:
            status = None
            kind = take(s, 1)[0]
            if kind >= 128:
                raise ValueError("meta type")
            meta = take(s, number(s))
            if kind == 47:
                if meta or s.read(1):
                    raise ValueError("bad end marker")
                return notes
        else:
            if first & 128:
                if first >= 240:
                    raise ValueError("unsupported status")
                status = first
            else:
                if status is None:
                    raise ValueError("missing status")
                s.seek(-1, 1)
            event = status & 0xF0
            args = take(s, 1 if event in (0xC0, 0xD0) else 2)
            if max(args) >= 128:
                raise ValueError("invalid channel data")
            if event == 0x90 and args[1]:
                notes.append((tick, 1 + (status & 15), args[0], args[1]))


def decode(data, owners):
    """Record enough information to identify a partial track on a parse error."""
    if len(data) > 8192:
        raise ValueError("file size")
    stream = BytesIO(data)
    magic, size, fmt, count, ppqn = unpack(">4sIHHH", take(stream, 14))
    if (magic, size, fmt) != (b"MThd", 6, 1) or not (1 <= count <= 128 and 1 <= ppqn < 32768):
        raise ValueError("header")
    owners.append(None)  # outer buffer, ID 0
    for track in range(1, count + 1):
        tag, n = unpack(">4sI", take(stream, 8))
        if tag != b"MTrk":
            raise ValueError("track tag")
        payload = take(stream, n)
        owners.append(None)  # attack buffer, ID equal to the track number
        notes = parse(payload)
        if not notes:
            continue
        channels = {note[1] for note in notes}
        if len(channels) != 1:
            raise ValueError("mixed channels")
        channel = channels.pop()
        owners[track] = [
            track,
            channel,
            len(notes),
            sum(note[3] for note in notes),
            notes[0][0],
            notes[0][2],
            notes[-1][0],
        ]
    if stream.read(1):
        raise ValueError("extra bytes")
    return ppqn


def winners(owners):
    """A dict retains insertion order and Python's sort is stable on equal keys."""
    latest = {row[1]: row for row in owners if row}
    return sorted(latest.values(), key=lambda row: row[2:4], reverse=True)[:2]


def rank(data):
    owners = []
    ppqn = decode(data, owners)
    top = winners(owners)
    return {"output": [ppqn, len(top), *(n for row in top for n in row)], "result": len(top)}


def reference(data: bytes):
    try:
        return rank(data)
    except ValueError:
        return {"output": [], "result": 3}


def expected_drops(data: bytes):
    """Predict every release independently of the lowerings and the execution trace."""
    owners = []
    try:
        decode(data, owners)
    except ValueError:
        # Partial track (if present), earlier tracks in reverse, decoded
        # list (if present), and finally the empty error result in main.
        return [*reversed(range(len(owners))), len(owners)]

    latest = {}
    drops = []
    for track, row in enumerate(owners[1:], 1):
        channel = row[1] if row else 0
        if channel in latest:
            drops.append(latest[channel])
        latest[channel] = track
    picks = [row[0] for row in winners(owners)]
    remaining = [t for t in latest.values() if t not in picks]
    # Empty source, remaining tracks and their owner, selected tracks and theirs.
    return [*drops, 0, *reversed(remaining), len(owners), *reversed(picks), len(owners) + 1]


def _files():
    yield EXAMPLE
    yield LATE_ERROR
    yield file(TEMPO)
    yield file(END, END)
    yield file(PARTS[1])
    yield file(*PARTS, PARTS[4], END)
    yield file(*reversed(PARTS))
    for i in range(len(EXAMPLE)):
        yield EXAMPLE[:i]
    yield EXAMPLE + b"\0"
    # Keep the file length correct while damaging a header or event byte.
    for i in range(0, len(EXAMPLE), 3):
        yield EXAMPLE[:i] + bytes([EXAMPLE[i] ^ 255]) + EXAMPLE[i + 1 :]
    yield file()
    yield file(*([END] * 128))
    yield file(*([END] * 129))
    for ppqn in (0, 1, 32767, 32768, 65535):
        yield file(TEMPO, PARTS[4], ppqn=ppqn)

    # Exercise the size boundary using opaque metadata.
    for size in (8191, 8192, 8193):
        n = size - 14 - 8 - 3 - 2 - len(END)
        yield file(b"\x00\xff\x01" + vlq(n) + bytes(n) + END)
    for wait in (0, 127, 128, 16383, 16384, 2097151, 2097152, 268435455):
        yield file(vlq(wait) + b"\x9f\x00\x7f" + END)
    # Non-note traffic and running status across all supported channel events.
    for status in range(128, 240, 16):
        args = b"\x03" if status in (192, 208) else b"\x03\x04"
        yield file(bytes([0, status]) + args + b"\0" + args + END)

    for bad in (
        b"",
        b"\0",
        b"\x81\x81\x81\x81\0",
        b"\x80\0\x90\x05\x07",
        b"\0\x90",
        b"\0\x90\x3c",
        b"\0\x90\x80\x07",
        b"\0\x90\x07\x80",
        b"\0\xff",
        b"\0\xff\x80\0",
        b"\0\xff\x2f\x01X",
        END + END,
        b"\0\xf0\0",
        b"\0\xff\x01\x7f",
        b"\0\x3c\x7f",
        b"\0\x90\x3c\x7f\0\xff\x01\0\0\x3d\x7e" + END,
        b"\0\x90\x3c\x7f\0\x91\x3d\x7e" + END,
    ):
        yield file(*PARTS, bad)
    # Growth of both outer and inner buffers, with deterministic score ties.
    yield file(*[part(c, range(64), [64] * 64) for c in range(1, 17)])
    yield file(*[part(c, [48], [70]) for c in (1, 2, 3, 4)], part(3, [61], [100]))
    rng = Random(1771)
    for n in (1, 2, 3, 5, 8, 9, 16, 17, 24):
        tracks = [TEMPO]
        for _ in range(n):
            k = rng.randint(1, 21)
            keys = rng.choices(range(128), k=k)
            velocity = rng.choices(range(128), k=k)
            tracks.append(part(rng.randint(1, 16), keys, velocity, rng.choice((1, 120, 960))))
        yield file(*tracks)


def cases():
    yield from dict.fromkeys(_files())


if __name__ == "__main__":
    assert reference(EXAMPLE) == EXPECTED
    Path(__file__).with_name("audition.mid").write_bytes(EXAMPLE)
