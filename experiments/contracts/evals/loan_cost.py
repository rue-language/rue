"""Measure the private x86-64 argument ABI and two field projections on packed data."""
import argparse
import json
from pathlib import Path
import random
import re
import resource
from statistics import median
import subprocess
import tempfile

ROWS = 32761
PASSES = 64
READING = """struct Reading {
    sequence:u64, sensor:u16, version:u8, channel:u8, battery:u16, temperature:u16,
    humidity:u16, pressure:u32, timestamp:u64, latitude:u32, longitude:u32,
    wind:u16, rain:u16, samples:u32, flags:u8, energy:u32
}"""
INITIALIZER = """Reading {
            sequence:i, sensor:u16((i * 727 + 31) % 65536), version:u8(2),
            channel:u8(i % 3), battery:u16(3456), temperature:u16(2198),
            humidity:u16(40), pressure:u32(101325), timestamp:10000000 + i,
            latitude:u32(453002), longitude:u32(367201), wind:u16(5),
            rain:u16(12), samples:u32(i), flags:u8(3), energy:u32(i * 73437 + 23)
        }"""


def program(kind, mode):
    def projection(x):
        if kind == "u8":
            return f"u64({x})"
        return f"u64({x}.sensor) + u64({x}.energy)"

    record = READING if kind == "Reading" else ""
    element = INITIALIZER if record else "u8((i * 137 + 43) % 256)"
    access = "borrow " if mode == "loan" else ""
    helper = f"fn score({access}r:{kind})->u64 {{ {projection('r')} }}"
    call = f"score({access}xs[i])"
    if mode == "direct":
        helper, call = "", f"({projection('xs[i]')})"
    return f"""{record}
{helper}
fn total(borrow xs:[{kind}])->u64 {{
    let mut sum:u64 = 0;
    for i in 0..xs.len() {{
        sum = sum + {call};
    }}
    sum
}}
fn main!(borrow out:Console)->u64 {{
    let mut xs:Buffer<{kind}> = [];
    for i in 0..{ROWS} {{
        xs.push!({element});
    }}
    let mut answer:u64 = 0;
    out.write!(1);
    for pass in 0..{PASSES} {{
        answer = answer + total(borrow xs);
    }}
    out.write!(2);
    answer
}}
"""


def checksum(kind):
    if kind == "u8":
        return PASSES * sum((137 * i + 43) & 255 for i in range(ROWS))
    sensors = sum((727 * i + 31) & 65535 for i in range(ROWS))
    energy = ROWS * 23 + 73437 * ROWS * (ROWS - 1) // 2
    return PASSES * (sensors + energy)


# GNU ld redirects only the two marker bytes. The final answer still goes to stdout.
TIMER = r"""
#define _POSIX_C_SOURCE 200809L
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>

int __wrap_fputc(int ch, FILE *file) {
    static int phase;
    static int64_t start;
    struct timespec time;
    if (file != stdout || ch != ++phase || phase > 2 ||
        clock_gettime(CLOCK_PROCESS_CPUTIME_ID, &time)) abort();
    int64_t now = time.tv_sec * 1000000000LL + time.tv_nsec;
    if (phase == 1) start = now;
    else fprintf(stderr, "%lld\n", (long long)(now - start));
    return ch;
}
"""


def command(*args, stdin=None):
    proc = subprocess.run(args, input=stdin, capture_output=True, timeout=30)
    if proc.returncode:
        raise RuntimeError((args, proc.returncode, proc.stdout[:300], proc.stderr[:300]))
    return proc


def inspect(obj, kind, mode):
    """Guard the current machine code, independently of either emitter's layout helpers."""
    def check(condition, what):
        if not condition:
            raise RuntimeError(f"unexpected {what} in {obj.name}")

    dump = command("objdump", "-hd", "--no-show-raw-insn", "-Mintel", obj).stdout.decode()
    text_size = int(re.search(r"\s+\.text\s+([0-9a-f]+)", dump)[1], 16)
    rows = re.findall(r"^\s*([0-9a-f]+):\s+(.+)$", dump, re.M)
    addr = [int(a, 16) for a, _ in rows]
    ins = [" ".join(op.split()) for _, op in rows]

    # The entry stub calls main and returns. Before main the compiler emits
    # score (when present) and total in declaration order, with no padding.
    start = ins.index("ret") + 1
    end = addr.index(int(ins[0].split()[1], 16))
    loop = start if mode == "direct" else ins.index("ret", start) + 1
    check(ins[end - 1] == "ret" and start <= loop < end, "function boundaries")
    helper, body = ins[start:loop], ins[loop:end]
    calls = [i for i, op in enumerate(body) if op.startswith("call ")]
    check(len(calls) == (0 if mode == "direct" else 1), "score call count")
    stride = 1 if kind == "u8" else 51
    mul = f"imul rax,rax,{stride:#x}"
    projected = [1] if kind == "u8" else [2, 4]
    whole = [1] if kind == "u8" else [8, 2, 1, 1, 2, 2, 2, 4, 8, 4, 4, 2, 2, 4, 1, 4]
    check(body.count(mul) == (len(projected) if mode == "direct" else 1), "element stride")

    # Only actual memory operands count. LEA computes a pointer without reading.
    def loads(code):
        sizes = {"BYTE": 1, "WORD": 2, "DWORD": 4, "QWORD": 8}
        return [sizes[w] for op in code for w in re.findall(r"(\w+) PTR \[rcx", op)]

    caller_loads = {"value": whole, "loan": [], "direct": projected}[mode]
    packed = loads(body)
    check(packed == caller_loads, "slice loads in total")
    transfer = 0
    if calls:
        call, = calls
        check(int(body[call].split()[1], 16) == addr[start], "score target")
        staged = body[body.index("sub rcx,rax") + 1:call]
        words = len(whole) if mode == "value" else 1
        transfer = words * 8
        check(sum(op.startswith("push ") for op in staged) == words, "argument pushes")
        check(body[call + 1] == f"add rsp,{transfer:#x}", "argument cleanup")
        if mode == "loan":
            check(staged == [f"lea rcx,[rcx{8 - stride:+#x}]", "push rcx"], "pointer transfer")
            # Each projection has two paths, a packed load here and a word
            # load for loans originating in ordinary stack slots.
            helper_loads = loads(helper)
            check(helper_loads == [w for field in projected for w in (field, 8)],
                  "loan projections in score")
            packed = helper_loads[::2]
            check(not any(op.startswith("call ") for op in helper), "helper call")
    return dict(stride_bytes=stride, argument_bytes=transfer, text_bytes=text_size,
                packed_bytes_read=sum(packed),
                total_bytes=addr[end] - addr[loop], score_bytes=addr[loop] - addr[start])


def cpu_us():
    # The Python driver and reaped children, excluding time off CPU.
    usage = [resource.getrusage(who) for who in (resource.RUSAGE_SELF, resource.RUSAGE_CHILDREN)]
    return 1e6 * sum(u.ru_utime + u.ru_stime for u in usage)


def compile_once(frontend, base, backend):
    src, obj = base.with_suffix(".ruex"), base.with_suffix(".o")
    before = cpu_us()
    data = command(frontend, "asm" if backend == "x64" else "obj", src).stdout
    emitted = cpu_us()
    if backend == "x64":
        command("cc", "-c", "-x", "assembler", "-", "-o", obj, stdin=data)
    else:
        obj.write_bytes(data)
    return emitted - before, cpu_us() - before


def evaluate(work, args):
    (work / "timer.c").write_text(TIMER)
    command("cc", "-O2", "-c", work / "timer.c", "-o", work / "timer.o")
    cases = {}
    for kind in ("Reading", "u8"):
        expected = checksum(kind)
        for backend in ("obj", "x64"):
            for mode in ("value", "loan", "direct"):
                base = work / f"{backend}-{kind}-{mode}"
                base.with_suffix(".ruex").write_text(program(kind, mode))
                cases[base] = dict(backend=backend, kind=kind, mode=mode, checksum=expected)

    # Interleave variants, first warming each up once. Link just once, outside both timers.
    rng = random.Random(1701)
    order = list(cases)
    builds = {base: [] for base in order}
    runs = {base: [] for base in order}
    for _ in range(args.samples + 1):
        rng.shuffle(order)
        for base in order:
            builds[base].append(compile_once(args.frontend, base, cases[base]["backend"]))
    for base, case in cases.items():
        obj = base.with_suffix(".o")
        case.update(inspect(obj, case["kind"], case["mode"]))
        command("cc", obj, work / "timer.o", "-Wl,--wrap=fputc", "-o", base)
    for _ in range(args.samples + 1):
        rng.shuffle(order)
        for base in order:
            result = command(base)
            expected = cases[base]["checksum"]
            if (result.stdout != f"{expected}\n".encode() or
                    not re.fullmatch(rb"[1-9]\d*\n", result.stderr)):
                raise RuntimeError((base.name, expected, result.stdout, result.stderr))
            runs[base].append(int(result.stderr) / (PASSES * ROWS))
    for base, case in cases.items():
        emit, to_object = zip(*builds[base][1:])
        case.update(emit_us=round(median(emit), 1), to_object_us=round(median(to_object), 1),
                    ns_per_row=round(median(runs[base][1:]), 3))
        print(json.dumps(case))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path, required=True)
    parser.add_argument("--samples", type=int, default=5, help="measured runs after warmup")
    parser.add_argument("--keep", type=Path, help="new directory for sources, objects and executables")
    args = parser.parse_args()
    if args.samples < 1:
        parser.error("--samples must be positive")
    args.frontend = args.frontend.resolve()
    if args.keep:
        args.keep.mkdir()
        evaluate(args.keep, args)
    else:
        with tempfile.TemporaryDirectory() as work:
            evaluate(Path(work), args)
