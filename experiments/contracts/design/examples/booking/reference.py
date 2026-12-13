"""Independent slot-by-slot oracle for the room reservation example."""

from random import Random

MODULES = ("prices.ruex", "calendar.ruex", "app.ruex")
PROVIDERS = ("free", "graduated")


def reference(data: bytes, provider: str) -> dict:
    """Count occupied cells directly, without computing boundary events."""
    if provider not in PROVIDERS:
        raise ValueError(f"unsupported tariff {provider!r}")
    cells = [0] * 240
    accepted, rejected = 0, len(data) % 2
    for start, end in zip(data[::2], data[1::2]):
        if not 0 <= start < end <= len(cells):
            rejected += 1
            continue
        accepted += 1
        for slot in range(start, end):
            cells[slot] += 1
    busy = sum(load != 0 for load in cells)
    charge = 0 if provider == "free" else 2 * busy + min(12, busy)
    return {"output": [accepted, rejected, busy, max(cells), sum(cells), charge], "result": charge}


def cases():
    """Exercise half-open boundaries, both prices, malformed records and overlaps."""
    yield b""
    yield bytes([0])
    yield bytes([0, 0, 5, 1, 241, 242, 1, 255, 0])
    yield bytes([0, 1])
    yield bytes([239, 240])
    yield bytes([0, 240])
    yield bytes([0, 11])
    yield bytes([0, 12])
    yield bytes([0, 13])
    yield bytes([0, 6, 3, 10, 10, 15, 5, 5, 239])
    yield bytes([10, 20, 0, 10, 20, 240])
    yield bytes([0, 240, 0, 240, 1, 239, 2, 238])
    yield bytes([120, 121]) * 257
    yield bytes(range(256))
    rng = Random(1979)
    for length in (2, 3, 8, 15, 16, 17, 63, 128, 249, 512, 1025):
        yield bytes(rng.randrange(256) for _ in range(length))
        yield bytes(rng.choice((0, 1, 11, 12, 13, 239, 240, 241, 255)) for _ in range(length))


def all_pairs():
    """Group the 65,536 possible byte pairs into 256 reservation files."""
    for start in range(256):
        yield b"".join(bytes((start, end)) for end in range(256))
