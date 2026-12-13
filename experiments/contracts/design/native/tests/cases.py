"""Data for native differential tests. Each example has an expected full trace."""

from collections.abc import Callable
from dataclasses import dataclass
from itertools import groupby, product
from pathlib import Path

from ...bridge import HERE, require, spec_file
from ...collection_audit import (
    DEMO,
    EXAMPLES,
    PLAYLIST,
    chosen_trace,
    filtered_trace,
    playlist_trace,
    success,
)
from ...examples.booking import reference as booking
from ...examples.nested import reference as nested
from ...examples.tracks import reference as midi

TESTS = Path(__file__).resolve().parent
TRIALS = HERE / "trials"
BOOKING = [(EXAMPLES / "booking" / name).read_text() for name in booking.MODULES]
TRACKS = [(EXAMPLES / "tracks" / name).read_text() for name in midi.MODULES]


@dataclass
class Source:
    label: str
    modules: list[str]
    explicit: bool = True
    tariff: str = ""


@dataclass
class Trial:
    source: Source
    rows: list[bytes]
    predict: Callable[[bytes], dict]


def changed(modules, old, new):
    require(sum(m.count(old) for m in modules) == 1, f"ambiguous mutation of {old!r}")
    return [m.replace(old, new) for m in modules]


def tracks():
    for index, result, drops in ((0, 60, [2, 1, 3, 0]), (1, 67, [3, 1, 2, 0])):
        text = (EXAMPLES / "handoff.ruex").read_text().replace("remove!(0)", f"remove!({index})")
        yield Trial(
            Source(f"handoff-{index}", [text]), [b""], lambda _, r=result, d=drops: success(r, d)
        )

    yield Trial(
        Source("stress", [(EXAMPLES / "nested/stress.ruex").read_text()]),
        [*nested.cases(), *nested.traps()],
        nested.want,
    )
    rows = [bytes(xs) for n in range(5) for xs in product((0, 127, 128, 255), repeat=n)]
    rows += [bytes([i]) for i in range(256)] + [DEMO, bytes(range(256)) * 4, bytes(1024)]
    rows = list(dict.fromkeys(rows))
    for mode, folder, predict in (
        ("borrow", PLAYLIST, lambda b: playlist_trace(b, "borrow")),
        ("move", PLAYLIST, lambda b: playlist_trace(b, "move")),
        ("choose", EXAMPLES, chosen_trace),
        ("filter", EXAMPLES, filtered_trace),
    ):
        yield Trial(Source(mode, [(folder / f"{mode}.ruex").read_text()]), rows, predict)
    require((EXAMPLES / "tracks/audition.mid").read_bytes() == midi.EXAMPLE, "MIDI fixture changed")
    yield Trial(
        Source("midi", TRACKS),
        list(midi.cases()),
        lambda b: success(**midi.reference(b), drops=midi.expected_drops(b)),
    )
    bad = changed(TRACKS, "b > d", "b >= d")
    # Same number of tracks, but the tie now goes to channel 3 instead of 2.
    yield Trial(
        Source("wrong-tie", bad),
        [midi.EXAMPLE],
        lambda _: success(
            2,
            [2, 0, 5, 1, 6, 4, 3, 7],
            [480, 2, 3, 1, 3, 268, 0, 60, 960, 4, 3, 2, 160, 0, 72, 240],
        ),
    )


def sensor_trace(data, explicit):
    valid = [x for x in data if 1 <= x <= 127]
    kept = [value for value, _ in groupby(valid)]
    drops = [0, 1] if explicit or len(valid) > 1 else [1, 0]
    return success(len(kept), drops, kept + [len(data) - len(kept)])


def earlier():
    yield Trial(
        Source("echo", [(EXAMPLES / "echo.ruex").read_text()]), [b""], lambda _: success(42, [0])
    )
    _, alphabet, depth = spec_file(EXAMPLES / "sensor.spec")
    sensor = [bytes(xs) for n in range(depth + 1) for xs in product(alphabet, repeat=n)]
    archive = [bytes(xs) for n in range(6) for xs in product((0, 1, 255), repeat=n)]
    archive += [bytes(range(256)) * 8, bytes(5000)]
    for mode in ("explicit", "implicit"):
        explicit = mode == "explicit"
        yield Trial(
            Source("sensor-" + mode, [(TRIALS / f"{mode}.ruex").read_text()], explicit),
            sensor,
            lambda b, e=explicit: sensor_trace(b, e),
        )
        yield Trial(
            Source("archive-" + mode, [(TRIALS / f"refactor-{mode}.ruex").read_text()], explicit),
            archive,
            lambda b: success(b.rfind(b"\0") if 0 in b else len(b), [0], [b.count(0)]),
        )
    reservations = [*booking.cases(), *booking.all_pairs()]
    for provider in booking.PROVIDERS:
        yield Trial(
            Source(provider, BOOKING, tariff=provider),
            reservations,
            lambda b, p=provider: success(**booking.reference(b, p), drops=[1, 0]),
        )
    bad = changed(BOOKING, "price(summary.busy)", "price(summary.requested)")
    yield Trial(
        Source("overcharge", bad, tariff="graduated"),
        [bytes([0, 12, 0, 12])],
        lambda _: success(60, [1, 0], [2, 0, 12, 2, 24, 60]),
    )


def words(data):
    top = 2**64 - 1
    values = [0, 1, 2, 2**32 - 1, 2**32, 2**63 - 1, 2**63, 2**63 + 1, top]
    x, y, op = data
    a, b = values[x], values[y]
    out = [a, b, *map(int, (a == b, a != b, a < b, a <= b, a > b, a >= b))]
    value = [a + b, a - b, a * b, a // b if b else -1, a % b if b else -1, a if b == 0 else -1][op]
    if 0 <= value <= top:
        return success(value, [1, 0], out)
    # A trap preserves completed releases and output, without unwinding.
    return {"output": out, "result": None, "created": 2, "drops": [1], "trap": True}


def wide(data):
    out = []
    for i, b in enumerate(data):
        row = list(range(b, b + 8))
        out.extend(row + [i] + row[::-1])
    return success(4 * sum(data) + 14 * len(data), [*range(1, len(data) + 1), 0], out)


def boundaries():
    yield Trial(
        Source("words", [(TESTS / "words.ruex").read_text()]),
        [bytes(xs) for xs in product(range(9), range(9), range(6))],
        words,
    )
    yield Trial(
        Source("wide", [(TESTS / "wide.ruex").read_text()]),
        [bytes(range(n)) for n in (0, 1, 2, 7, 8, 9, 16, 17, 64, 65, 256)],
        wide,
    )


def negatives():
    # Include controls where an error might be masked by dead code, a borrowed
    # projection of a sibling, a different argument order, or a nested block.
    for label, old, new in (
        ("opaque", "let summary", "let n = day.accepted; let summary"),
        ("double-move", "return quote!", "let x = tally(move day); return quote!"),
        ("invariant", "lo < hi {", "lo <= hi {"),
        ("unsafe-window", "w.hi - w.lo", "w.lo - w.hi"),
        ("grant", "using rate, using out", "using out, using rate"),
        ("private", "let summary", "let y = duration(0); let summary"),
        ("import", "use Calendar;", ""),
    ):
        yield Source(label, changed(BOOKING, old, new), tariff="graduated")
    yield Source("missing-provider", BOOKING)
    yield Source("unknown-provider", BOOKING, tariff="absent")

    source = """module Test;
        struct Track { data: Buffer<u64> }
        fn a(borrow x:Track,y:Track)->u64 {return x.data.len();}
        fn b(x:Track,borrow y:Track)->u64 {return y.data.len();}
        pub fn main()->u64 {
            let mut xs:Buffer<Track>=[];
            let mut ys:Buffer<Track>=[];
            let mut v:Buffer<u64>=[];
            xs.push!(Track{data:move v});
            BODY
            return 0;
        }"""
    for label, expr in (
        ("index-move", "ys.push!(xs[0]);"),
        ("loan", "let y=xs[0].data;"),
        ("implicit-transfer", "let t=xs.remove!(0); ys.push!(t);"),
        ("duplicate", "let t=xs.remove!(0); ys.push!(move t); ys.push!(move t);"),
        ("loan-left", "let r=a(borrow xs[0], xs.remove!(1));"),
        ("loan-right", "let r=b(xs.remove!(1), borrow xs[0]);"),
        ("index-edit", "let n=xs[xs.remove!(0).data.len()].data.len();"),
        ("index-set", "xs.set!(xs.remove!(0).data.len(),ys.remove!(0));"),
        ("iter-grow", "for x in borrow xs {xs.push!(ys.remove!(0));}"),
        ("iter-edit", "for n in borrow xs[0].data {let x=xs.remove!(0);}"),
        ("iter-move", "for x in borrow xs {ys.push!(move x);}"),
        ("iter-consumed", "for t in move ys {} let n=ys.len();"),
        ("partial", "for t in move xs {if true {ys.push!(move t);} let n=1;}"),
        ("index-write", "for i in 0..2 { i=2; }"),
        ("store-view", "let mut b:Buffer<Buffer<[u64]>>=[];"),
        ("move-scalar", "let n=1; let m=move n;"),
        ("wrong-element", "xs.push!(true);"),
    ):
        yield Source(label, [source.replace("BODY", expr)])
    for label, expr in (
        ("add", "18446744073709551615+1"),
        ("sub", "0-1"),
        ("mul", "9223372036854775808*2"),
        ("div", "1/0"),
        ("rem", "1%0"),
        ("index", "v[0]"),
        ("remove", "v.remove!(0)"),
        ("mutable-copy", "x-y"),
    ):
        yield Source(
            "unsafe-" + label,
            [
                """module Test; pub fn main()->u64 no_panic {
            let mut v: Buffer<u64>=[];
            let mut x=1; let y=x; x=0;
            return EXPR;
        }""".replace("EXPR", expr)
            ],
        )
    for label, expr in (
        ("overflow", "return 18446744073709551616;"),
        ("parse", "return 1"),
        ("after-return", "return 1; return 2;"),
        ("bad-guard", "if 1 {return 0;} return 1;"),
        ("unbound", "return missing;"),
        ("empty", ""),
    ):
        yield Source(label, ["module Test; pub fn main()->u64 { BODY }".replace("BODY", expr)])
