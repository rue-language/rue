"""Predict stress.ruex traces from permutations of the track creation indices."""

from random import Random


def cases():
    # Straddle growth boundaries. Stop on the first or last iteration,
    # or transfer everything. The largest workloads use the full traversal.
    rows = []
    for n in (2, 3, 4, 7, 8, 9, 16, 17, 29, 32, 33, 60, 64, 65, 128, 129, 255):
        for pos in (0, n // 2, n - 1):
            for replace in (0, n // 2 - 1, n - 2):
                for limit in (0, n - 2, 255) if n < 100 else (255,):
                    rows.append(bytes((n, pos, replace, limit)))
    rng = Random(7011)
    for _ in range(80):
        n = rng.randrange(2, 55)
        rows.append(bytes((n, rng.randrange(n), rng.randrange(n - 1), rng.randrange(n + 2))))
    yield from dict.fromkeys(rows)


def traps():
    for n in (0, 1, 2, 3, 9, 23):
        for pos in (n, 255):
            yield bytes((n, pos, 0, 0))
        if n > 0:
            for pos in sorted({0, n - 1}):
                for replace in (n - 1, 255):
                    yield bytes((n, pos, replace, 0))


def want(data: bytes) -> dict:
    def trap(created):
        # A trap terminates without unwinding.
        return {
            "output": [],
            "result": None,
            "created": created,
            "drops": [],
            "trap": True,
        }

    if len(data) < 4:
        return trap(0)
    n, pos, replace, limit = data[:4]
    if pos >= n:
        return trap(2 + 5 * n)
    # The new track exists before the replacement bounds check.
    created = 2 + 5 * (n + 1)
    if replace >= n - 1:
        return trap(created)

    # IDs 0 and 1 belong to src and dest. Track i owns the next block of
    # five IDs in the order buckets, right, left, samples, history.
    # Follow reverse field and slot order, independent of allocation order.
    def release(i):
        base = 2 + 5 * i
        return (base + 4, base + 1, base + 2, base, base + 3)

    def observe(indices):
        for i in indices:
            x = 256 if i == n else i
            if x % 2 == 0:
                yield x + 3000
            yield x
            yield x + 1000
            yield x + 2000

    rest = [i for i in range(n) if i != pos]
    overwritten = rest[replace]
    rest[replace] = n
    output = list(observe([*rest, pos]))
    drops = list(release(overwritten))
    dest = [pos, *rest[:limit]]
    if limit < len(rest):
        # The loop variable dies before the remaining suffix, then src.
        result = limit
        drops.extend(release(rest[limit]))
        for i in reversed(rest[limit + 1 :]):
            drops.extend(release(i))
    else:
        result = n
        output.extend(observe(dest))
    drops.append(0)
    for i in reversed(dest):
        drops.extend(release(i))
    drops.append(1)
    return {
        "output": output,
        "result": result,
        "created": created,
        "drops": drops,
        "trap": False,
    }
