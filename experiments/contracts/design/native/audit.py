"""Run from experiments/contracts after building design/formal and the Rust compiler.

    python3 -m design.native.audit /tmp/ruec
    python3 -m design.native.audit /tmp/ruec --with-c

The supplied compiler and all resulting binaries run on the host. Use trusted builds.
The Python driver and Lean executables are test oracles, never compilation stages.
"""

import argparse
import json
import subprocess
from hashlib import sha256
from itertools import chain
from pathlib import Path
from statistics import median
from struct import unpack_from
from tempfile import TemporaryDirectory
from time import perf_counter_ns

from .. import bridge, test_design
from ..bridge import FORMAL, require
from ..compiler import Error, Workspace, digest
from .tests.cases import Source, Trial, boundaries, earlier, negatives, tracks
from .tests.queues import queues

# Run compiler and emitted code without access to helper programs via PATH.
ENV = {"PATH": "", "LC_ALL": "C"}


def inspect_elf(image):
    require(image[:7] == b"\x7fELF\x02\x01\x01", "not a little-endian ELF64 file")
    kind, target, version, entry, phoff = unpack_from("<HHIQQ", image, 16)
    require((kind, target, version) == (2, 62, 1), "expected an x86-64 executable")
    stride, count = unpack_from("<HH", image, 54)
    require(stride == 56 and phoff + stride * count <= len(image), "bad program header table")
    code = []
    nx_stack = False
    for i in range(count):
        tag, flags, offset, addr, _, size, memory, _ = unpack_from(
            "<II6Q", image, phoff + i * stride
        )
        require(tag not in (2, 3), "unexpected dynamic section or ELF interpreter")
        if tag == 0x6474E551:  # PT_GNU_STACK
            require(flags & 1 == 0, "stack marked executable")
            nx_stack = True
        if tag == 1:
            require(size <= memory and offset + size <= len(image), "invalid load range")
            require(flags & 3 != 3, "writable executable load segment")
            if flags & 1 and addr <= entry < addr + size:
                code.append(offset + entry - addr)
    require(len(code) == 1, "entry must point inside one executable file range")
    require(nx_stack, "missing non-executable stack declaration")
    return code[0]


def compare_json(name, got, expected):
    # Keys may arrive in a different order. Preserve distinctions like 1 vs true.
    a = json.dumps(expected, sort_keys=True, indent=1)
    b = json.dumps(got, sort_keys=True, indent=1)
    if a != b:
        pos = next((i for i, (x, y) in enumerate(zip(a, b)) if x != y), min(len(a), len(b)))
        span = slice(max(0, pos - 70), pos + 100)
        raise AssertionError(f"{name} differs at {pos}. Python {a[span]!r}, Rust {b[span]!r}")


class Job:
    """A fresh, identical source snapshot for both independent frontends."""

    def __init__(self, compiler, work, source):
        self.compiler = compiler
        self.folder = work / source.label
        self.folder.mkdir()
        self.label = source.label
        self.options = [] if source.explicit else ["--implicit"]
        providers = {}
        if source.tariff:
            providers["Tariff"] = source.tariff
            self.options.extend(["--provide", f"Tariff={source.tariff}"])
        self.workspace = Workspace(explicit=source.explicit, providers=providers)
        self.paths = []
        for i, text in enumerate(source.modules):
            path = self.folder / f"source {i}.ruex"
            path.write_text(text)
            self.paths.append(path)

    def call(self, action, output=None, *, reject=False):
        args = [self.compiler, action, *self.options]
        if output is not None:
            args.extend(["-o", output])
        proc = subprocess.run(
            [*args, *self.paths],
            cwd=self.folder,
            env=ENV,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            timeout=30,
            check=False,
        )
        detail = (self.label, action, proc.returncode, proc.stderr[:500], proc.stdout[:200])
        if reject:
            require(proc.returncode == 1 and proc.stderr.strip() and not proc.stdout, detail)
            require(b"panicked" not in proc.stderr, detail)
        else:
            require(proc.returncode == 0, detail)
        return proc.stdout

    def reject(self):
        try:
            self.workspace.files(self.paths)
        except Error:
            pass
        else:
            raise AssertionError(f"Python unexpectedly accepted invalid control {self.label}")
        self.call("check", reject=True)
        out = self.folder / "invalid"
        self.call("build", out, reject=True)
        require(
            not out.exists() and not out.is_symlink(), f"published invalid code for {self.label}"
        )

    def translate(self, reference):
        python_plan, python_policy = reference
        self.call("check")
        plan = json.loads(self.call("plan"))
        policy = json.loads(self.call("policy"))
        compare_json(self.label + " plan", plan, python_plan)
        compare_json(self.label + " policy", policy, python_policy)
        return plan, policy

    def check(self):
        plan, policy = self.translate(self.workspace.files(self.paths))
        bridge.validate((plan, policy))
        if self.label in ("handoff-0", "echo", "payload"):
            name = self.label.split("-")[0]
            compare_json(
                name + " proof fixture", plan, json.loads((FORMAL / f"{name}.json").read_text())
            )
        return plan

    def build(self):
        exe = self.folder / "program"
        self.call("build", exe)
        image = exe.read_bytes()
        offset = inspect_elf(image)
        second = self.folder / "program copy"
        self.call("build", second)
        require(second.read_bytes() == image, f"non-reproducible build of {self.label}")
        # Use different contents to detect an inadvertent overwrite even
        # if the compiler exits with a diagnostic after writing the file.
        previous = b"preserve this older artifact"
        second.write_bytes(previous)
        self.call("build", second, reject=True)
        require(second.read_bytes() == previous, f"overwritten output of {self.label}")
        return exe, {
            "elf_bytes": len(image),
            "elf_sha256": sha256(image).hexdigest(),
            "entry_offset": offset,
        }

    def measure(self):
        # The two preceding builds are warm-ups. Each measured process still
        # reads source files, checks the whole program and writes a fresh ELF.
        samples = {"check": [], "build": []}
        for i in range(11):
            for action, timings in samples.items():
                path = self.folder / f"sample-{i}" if action == "build" else None
                start = perf_counter_ns()
                self.call(action, path)
                timings.append((perf_counter_ns() - start) / 1e6)
        return {k: round(median(v), 3) for k, v in samples.items()}


def compare_native(exe, data, trace):
    # Exact decimal bytes on both channels, including final newlines and
    # history preceding an abort. No parser can mask duplicated diagnostics.
    stdout = "".join(f"{n}\n" for n in trace["output"]).encode()
    stderr = "".join(f"drop {i}\n" for i in trace["drops"])
    stderr += f"created {trace['created']}\n"
    stderr += "trap\n" if trace["trap"] else f"result {trace['result']}\n"
    proc = subprocess.run(
        [exe], input=data, cwd=exe.parent, env=ENV, capture_output=True, timeout=15, check=False
    )
    want = (101 if trace["trap"] else 0, stdout, stderr.encode())
    got = (proc.returncode, proc.stdout, proc.stderr)
    for name, predicted, actual in zip(("exit", "stdout", "stderr"), want, got):
        if predicted == actual:
            continue
        detail = (exe, data[:25], name)
        if name == "exit":
            raise AssertionError((*detail, predicted, actual, proc.stderr[:120]))
        index = next(
            (i for i, (x, y) in enumerate(zip(predicted, actual)) if x != y),
            min(len(predicted), len(actual)),
        )
        window = slice(max(0, index - 50), index + 50)
        raise AssertionError((*detail, index, predicted[window], actual[window]))


def guard_matrix(compiler, work):
    """Compare both frontends against all orders of two values and a mutation."""
    accepted = []
    rejected = 0

    def check_guard(body, decl):
        nonlocal rejected
        text = f"module Test; {decl} pub fn main(borrow input: [u64]) -> u64 {{ {body} }}"
        case = Source(f"guard-{len(accepted) + rejected}", [text])
        job = Job(compiler, work, case)
        try:
            reference = job.workspace.files(job.paths)
        except Error:
            job.call("check", reject=True)
            rejected += 1
            raise
        accepted.append(job.translate(reference))

    count = test_design.relations(check_guard)
    require(count == len(accepted) + rejected, "incomplete comparison of relation checks")
    # Batch plans and policy evidence to amortize Lean process startup.
    for tool, rows in zip(("check", "policy"), zip(*accepted)):
        replies = list(bridge.request(tool, rows))
        require(len(replies) == len(accepted), tool)
        for i, reply in enumerate(replies):
            require(reply.get("ok") is True, (tool, i, reply))
    return {"accepted": len(accepted), "rejected": rejected}


def run_trial(compiler: Path, work: Path, trial: Trial, *, quick=False, with_c=False):
    """Compile and run one labeled example. Supply a fresh directory per suite."""
    job = Job(compiler, work, trial.source)
    plan = job.check()
    exe, info = job.build()
    programs = [exe]
    if with_c:
        control = job.folder / "control"
        bridge.native_build(plan, control)
        programs.append(control)
    rows = trial.rows
    if quick and len(rows) > 6:
        rows = [rows[i] for i in (0, 1, 2, len(rows) // 2, -2, -1)]
    traces = list(bridge.model(plan, rows))
    require(len(traces) == len(rows) > 0, job.label)
    for data, trace in zip(rows, traces):
        expected = trial.predict(data)
        require(trace == expected, (job.label, data[:20], trace, expected))
        for program in programs:
            compare_native(program, data, trace)
    info.update(
        inputs=len(rows),
        traps=sum(t["trap"] for t in traces),
        plan_sha256=digest(plan),
        source_bytes=sum(p.stat().st_size for p in job.paths),
    )
    if not quick and job.label in ("handoff-0", "midi", "graduated"):
        info["median_process_ms"] = job.measure()
    return info


def audit(compiler, work, *, quick=False, with_c=False):
    reports = {}
    rejected = []
    for source in negatives():
        Job(compiler, work, source).reject()
        rejected.append(source.label)
    for trial in chain(boundaries(), tracks(), earlier()):
        reports[trial.source.label] = run_trial(compiler, work, trial, quick=quick, with_c=with_c)
    generated = (
        [] if quick else [run_trial(compiler, work, trial, with_c=with_c) for trial in queues()]
    )
    return {
        "generated_programs": len(generated),
        "generated_inputs": sum(r["inputs"] for r in generated),
        "compiler_sha256": sha256(compiler.read_bytes()).hexdigest(),
        "quick": quick,
        "with_c": with_c,
        "rejected": rejected,
        "guard_matrix": guard_matrix(compiler, work),
        "programs": len(reports),
        "inputs": sum(r["inputs"] for r in reports.values()),
        "traps": sum(r["traps"] for r in reports.values()),
        "cases": reports,
    }


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("compiler", type=Path)
    cli.add_argument("--quick", action="store_true", help="sample input rows and skip timings")
    cli.add_argument(
        "--with-c", action="store_true", help="also run the legacy C control on every input"
    )
    args = cli.parse_args()
    with TemporaryDirectory() as folder:
        result = audit(
            args.compiler.resolve(strict=True), Path(folder), quick=args.quick, with_c=args.with_c
        )
    print(json.dumps(result, indent=2))
