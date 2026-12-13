"""Review experimental Rue. The default requires only Python 3.9+."""
import argparse
from datetime import date
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

from oracle import Program

ROOT = Path(__file__).resolve().parent
CLOCK = ROOT / "samples/seconds.ruex"
PACKAGE = ROOT / "formal/examples/clock-plan"
CALENDAR = ROOT / "applications/calendar"
ORDINAL = CALENDAR / "ordinal.ruex"
LINKED = CALENDAR / "proof"


def require(condition, detail):
    if not condition:
        raise RuntimeError(detail)


def examples():
    guide = (ROOT / "LANGUAGE.md").read_text(encoding="utf-8")
    blocks = re.findall(r"<!-- run: (\d+) -->\n```rue\n(.*?)\n```", guide, re.S)
    require(len(blocks) == guide.count("```rue") >= 5, "untested or missing example in LANGUAGE.md")
    return [(text, int(result)) for result, text in blocks]


def quick():
    page = (ROOT / "clock.html").read_text(encoding="utf-8")
    code = (PACKAGE / "code.hex").read_text().strip()
    require(f'const original = "{code}";' in page, "offline clock differs from the certified plan")
    answers = []
    for i, (text, expected) in enumerate(examples(), 1):
        actual = Program(text).run()
        require(expected == actual, f"example {i} expected {expected}, got {actual}")
        answers.append(actual)
    print("PASS  Guide examples gave", *answers, flush=True)

    raw = CLOCK.read_bytes()
    implementation = Program(raw.decode())
    block = next(b for b in implementation.specs if b["function"] == "advance")
    reference = Program(raw[block["start"]:block["end"]].decode())
    for t in range(86400):
        minute, second = divmod(t, 60)
        expected = ((minute + 1) % 1440) * 60 + second
        got = implementation.run("advance", t)
        model = reference.run("advance", t)
        require(got == model == expected, f"at {t}, got {got}, spec {model}, expected {expected}")
    print("PASS  Both Rue functions matched an independent clock calculation for all 86,400 seconds")
    mutant = Program(raw.decode().replace("seconds + 60", "seconds + 59"))
    bad = mutant.run("advance", 0)
    require(bad == 59 and reference.run("advance", 0) == 60, "mutation did not expose a wrong result")
    print("PASS  Intentional error caught at midnight. Expected 60, got 59, still within range.", flush=True)

    source = ORDINAL.read_text(encoding="utf-8")
    original = Program(source)
    for args in [(1, 1, 1), (1900, 2, 29), (2000, 2, 29), (4000, 2, 29), (4000, 3, 1),
                 (2025, 4, 31), (9999, 12, 31), (10000, 1, 1), (2**64-1, 1, 1)]:
        try:
            expected = date(*args).toordinal()
        except (ValueError, OverflowError):
            expected = 0
        actual = original.run("ordinal", *args)
        require(expected == actual, f"date {args} expected {expected}, got {actual}")
    mutant = Program(source.replace("if year % 400 == 0",
                                    "if year == 4000 { return 0; } if year % 400 == 0"))
    wrong = mutant.run("ordinal", 4000, 2, 29)
    want = date(4000, 2, 29).toordinal()
    require(wrong == 0 and want > 0, "year 4000 mutation missed")
    print(f"PASS  Calendar boundaries matched datetime. A bug in leap made 4000-02-29 return {wrong}"
          f" instead of {want:,}.", flush=True)


    flow = ROOT / "formal/flow/examples"
    lines = Program((flow/"lines8.ruex").read_text())
    require(lines.run() == 2 and lines.run("newlines", [10]*300) == 255, "newline count")
    scan = Program((flow/"contains_zero.ruex").read_text())
    for xs in ([], [255], [0], [42, 0, 255]):
        require(scan.run("contains_zero", xs) == (0 in xs), "zero search")
    print("PASS  Byte literals, saturating addition and a loop over a borrowed slice", flush=True)
    gray = (ROOT/"applications/ppm/gray.ruex").read_text()
    for source, answer in [(gray, 29), (gray.replace("sum + u32(500)", "sum + u32(499)"), 28)]:
        output = bytearray()
        status = Program(source).run(input_bytes=b"P6\n1 1\n255\n\0\0\xfa", write=output.extend)
        require(status == 0 and output == b"P5\n1 1\n255\n" + bytes([answer]), "half-way pixel")
    print("PASS  RGB (0, 0, 250) gives gray 29. The wrong rounding rule gives 28.", flush=True)

    from applications.midi import sweep as midi
    from formal.data import check_data as data
    source = (ROOT / "applications/midi/events.ruex").read_text()
    program = Program(source)
    layout = data.layout_table(program)["Frame"]
    require(len(layout) == 9 and sum(layout) == 26, "frame layout changed")
    changed = Program(source.replace("kind == 9 && b != u8(0)", "kind == 9"))
    for variant, want in [(program, midi.EXPECTED),
                          (changed, midi.EXPECTED.replace(b",off,", b",on,"))]:
        out = bytearray()
        code = variant.run(input_bytes=midi.DEMO, write=out.extend,
                           emit=lambda n: out.extend(f"{n}\n".encode()), fuel=200000)
        require(code == 0 and bytes(out) == want, "MIDI velocity check")
    print("PASS  A 26-byte MIDI frame. Middle C ends at tick 480. The deliberate bug turns it on again.")

    from design import audit as design
    trial = design.quick()
    print(f"PASS  {trial['submissions']} ownership and {trial['playlist_submissions']} playlist "
          f"submissions, {trial['comparisons']} checks of relational facts. "
          "Echo and both Handoff plans match their proof fixtures.")

    from applications.midi import polyphony
    readings = Program((ROOT / "formal/data/examples/observe.ruex").read_text())
    value = readings.run("observe", 65535, 1)
    require(data.encode_value(value) == ["record", "Readings", [65535, 1]], "loan snapshot")
    out = bytearray()
    status = Program(polyphony.compose()).run(input_bytes=polyphony.CHORD, write=out.extend,
                                              emit=lambda n: out.extend(f"{n}\n".encode()), fuel=200000)
    require(status == 0 and bytes(out) == polyphony.EXPECTED, "MIDI polyphony")
    print("PASS  Saved reading 65535 survived replacement by 1. Four notes overlapped at tick 60.")


def data_review(work, native):
    from formal.data import audit_data
    cases = work / "data-cases"
    cases.mkdir()
    r = audit_data.audit(cases, native.frontend if native else None)
    print(f"PASS  {r['audited_theorems']} theorem dependency checks. Lean checked the 11-byte scan,"
          " rejected an edited back edge and proved all 16,384 pitch bend positions.", flush=True)
    print(f"PASS  {r['generated']} generated values, {r['malformed']} malformed programs,"
          f" {r['midi']['cases']} MIDI files and all 256 packet inputs.")
    copies = r["copies"]
    print(f"PASS  {copies['programs']} copy programs over {copies['distinct_strides']} distinct"
          f" strides matched {copies['numbers']:,} expected numbers.")
    print(f"PASS  Lean proved the two readings for every u16 pair. Rejected {r['loans']['rejected']}"
          " invalid loan programs. All 2,048 MIDI counters have distinct channel/key pairs.")
    stats = r["polyphony"]
    print(f"PASS  {stats['model_cases']} note analysis inputs matched the model.")
    if native:
        print(f"PASS  Both guard-page probes and {stats['framed_cases'] + stats['cli_cases']:,}"
              " note analysis cases per backend. Removing the channel changed busy ticks from 120 to 90.")
        m = r["native_midi"]
        print(f"PASS  Each backend matched {r['packets']['heap_bytes']} raw heap bytes across growth"
              f" and replacement, plus {m['framed_cases']+m['cli_cases']:,} MIDI cases.")
    print("The proofs cover selected modeled functions, layouts and bytecode. Native execution is tested.")


def flow_review(work, native=None):
    from formal.flow import audit_flow as audit
    audit.build()
    count = audit.axiom_check()
    print(f"PASS  Lean replayed the loop and pixel proofs. Audited {count} theorem dependencies.")
    cases = work / "flow-cases"
    cases.mkdir()
    examples = audit.check_examples(native)
    n = audit.negative_cases()
    scans = audit.zero_cases()
    faults = audit.runtime_cases(cases, native)
    changed = audit.mutations(cases, native)
    print(f"PASS  {scans:,} slice searches, {examples['ppm']} image files, {n} negative checks,"
          f" {faults} runtime cases and {changed} deliberate errors.", flush=True)
    pairs = audit.pair_check(native, exhaustive=native is not None)
    print(f"PASS  Results agreed for {pairs:,} byte pairs.", flush=True)
    if native:
        report = audit.ppm.sweep(native.frontend, cases, all_rgb8=True)
        files = report["framed_cases"] + report["cli_cases"]
        print(f"PASS  ELF and assembly matched the reference on {files:,} file cases and"
              f" all {report['all_rgb8']['colors']:,} 8-bit RGB colors.", flush=True)
    data_review(work, native)
    from design import audit as design
    report = design.audit(native=native is not None)
    print(f"PASS  {report['theorems']} design theorem dependency checks. "
          f"Rejected {report['plans']['rejected']} invalid ownership plans, "
          "including a leak with the right return value.")
    matrix = report["loan_matrix"]
    c = report["collections"]
    print(f"PASS  {sum(matrix.values()):,} loan checks agreed with path enumeration. "
          f"{c['valid']} nested cases and {c['traps']} bounds traps matched their traces.")
    print(f"PASS  {c['traversal']['inputs']} inputs per playlist, selection and filter. "
          f"{c['audition']['files']} MIDI files matched. "
          "The tie-break mutation picked track 4 instead of 5.")
    n = sum(trial["inputs"] for trial in report["trials"].values())
    print(f"PASS  {n:,} trial runs and {report['booking']['files_per_provider']} booking files "
          f"per provider. The {report['booking']['checked']}-input specification caught "
          "a charge of 60 instead of 36.")
    if native:
        print("PASS  C output, results, traps and cleanup traces matched the design model.")


def proof(work, build_object):
    import carry
    carry.build_lean()
    good = carry.verify(CLOCK, "advance", PACKAGE, law="advance")
    print(f"PASS  Lean verified {good['plan_bytes']} bytes for every valid input.",
          "The compiler was not invoked.")
    changed = work / "tampered"
    shutil.copytree(PACKAGE, changed)
    code = bytearray(carry.checked_bytes(changed))
    require(code[49] == 60, "review the layout of the clock plan before updating this test")
    code[49] = 59
    (changed / "code.hex").write_text(code.hex() + "\n")
    try:
        carry.verify(CLOCK, "advance", changed, law="advance")
    except carry.Mismatch as error:
        require("kernel rejected replay" in str(error), f"unexpected rejection: {error}")
    else:
        raise RuntimeError("accepted corrupted word code")
    print("PASS  Lean rejected the one-byte change from 60 to 59 in a temporary copy.", flush=True)

    import compose
    compose.build_lean()
    checked = compose.compose(ORDINAL, "ordinal", LINKED, law="calendar",
                              output=work/"ordinal.o" if build_object else None)
    print(f"PASS  Lean checked {checked['functions']} calendar functions, {checked['call_sites']} calls"
          f" and {checked['code_bytes']} bytes for every triple of u64 inputs.", flush=True)
    # Both targets accept a single year and return a word. The typed
    # caller must still invoke the definition named in the source.
    redirected = work / "redirected"
    shutil.copytree(LINKED, redirected)
    code = bytearray(carry.checked_bytes(redirected, "0.hex"))
    call = code.index(b"\x05" + (1).to_bytes(8, "little") * 2)
    code[call+1] = 5
    (redirected / "0.hex").write_text(code.hex() + "\n")
    try:
        compose.compose(ORDINAL, "ordinal", redirected, law="calendar")
    except carry.Mismatch as error:
        require("unreachable unit" in str(error), f"unexpected rejection: {error}")
    else:
        raise RuntimeError("accepted a redirected call")
    print("PASS  Rejected a call redirected from before_year to leap.", flush=True)
    from experiment import callee_experiment
    result = callee_experiment(work)
    print(f"PASS  The faulty helper passed safety and {result['missed_by_samples']:,} sampled inputs."
          " Lean proved the 4000-02-29 counterexample.")
    print("PASS  The equivalent rewrite of leap reused the five other functions’ proofs.", flush=True)


def full(work, seed):
    import carry
    import compose
    from experiment import sample_units, variant
    import rebuild
    from ruex import Compiler
    bootstrap = Compiler(work, seed)
    report = rebuild.build(bootstrap, work / "compiler", objects=True)
    frontend = Path(report["compiler"])
    native = Compiler(work, frontend)
    print("PASS  Rebuilt compiler reached a byte-identical fixed point", report["binary_sha256"])
    for text, expected in examples():
        source = work / "example.ruex"
        source.write_text(text)
        for compiler, backend in [(native, "obj"), (native, "x64"), (bootstrap, "x64")]:
            program = work / "example"
            compiler.build(source, program, backend)
            run = subprocess.run([program], capture_output=True, timeout=5, check=True)
            require(run.stdout == f"{expected}\n".encode() and not run.stderr,
                    f"{backend} example output mismatch")
    print("PASS  All guide examples matched seed assembly, native assembly and ELF", flush=True)
    fresh = work / "clock-plan"
    built = carry.build(CLOCK, "advance", fresh, frontend, law="advance",
                        exhaustive=True, seed=bootstrap.frontend)
    carry.match_package(fresh, {p.name: p.read_bytes() for p in PACKAGE.iterdir()})
    print(f"PASS  Reproduced every file in the clock package. Compared {built['tested']:,} inputs",
          f"across {len(built['engines'])} execution paths.")
    fresh = work / "calendar"
    built = compose.compose(ORDINAL, "ordinal", fresh, law="calendar", frontend=frontend,
                            seed=bootstrap.frontend)
    carry.match_package(fresh, {p.name: p.read_bytes() for p in LINKED.iterdir()})
    for key in ("rewrite", "bug"):
        variant(work, sample_units(), key, native)
    print(f"PASS  Reproduced the calendar package and checked {built['tested']:,} sample inputs.",
          flush=True)
    run = subprocess.run([sys.executable, CALENDAR / "sweep.py", "--frontend", frontend,
                          "--seed", bootstrap.frontend, "--object", work / "ordinal.o"],
                         stdout=subprocess.PIPE, timeout=240)
    result = json.loads(run.stdout)
    require(not run.returncode and result["status"] == "equal" and not result["skipped"], result)
    print(f"PASS  Four native paths matched datetime on {result['cases']:,} inputs,"
          f" including all {result['valid_dates']:,} valid dates.")
    flow_review(work, native)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    modes = cli.add_mutually_exclusive_group()
    modes.add_argument("--lean", action="store_true", help="also replay and tamper-test the proof")
    modes.add_argument("--full", action="store_true", help="also rebuild and run the native compiler")
    cli.add_argument("--seed", type=Path, help="reuse an existing seed compiler for --full")
    args = cli.parse_args()
    if args.seed and not args.full:
        cli.error("--seed requires --full")
    quick()
    if not (args.lean or args.full):
        print("This was an interpreter check. Run with --lean for a kernel proof or --full to rebuild.")
        return
    if not shutil.which("lake"):
        raise RuntimeError("install Lean 4.33.1 with Lake or elan for proof replay")
    with tempfile.TemporaryDirectory(prefix="rue-review-") as temp:
        work = Path(temp)
        sys.path.insert(0, str(ROOT / "formal"))
        sys.path.insert(0, str(ROOT / "formal/link"))
        from bridge import Mismatch
        from formal.flow.check import Different
        try:
            proof(work, args.full)
            if args.full:
                full(work, args.seed)
            else:
                flow_review(work)
        except (Mismatch, Different) as error:
            raise SystemExit(f"DIFFERENT  {error}") from error


if __name__ == "__main__":
    try:
        main()
    except (ValueError, RuntimeError, OSError, ArithmeticError, subprocess.SubprocessError) as error:
        raise SystemExit(f"INCOMPLETE  {error}")
