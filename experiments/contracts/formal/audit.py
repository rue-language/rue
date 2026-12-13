"""Run the opt-in kernel audit, law replays and differential tests."""
import argparse
from itertools import product
import json
from pathlib import Path
import re
import subprocess
import tempfile

import carry
from bridge import CMPS, HERE, OPS, Mismatch, certificate, extract, replay, run_lean
from gold import Compiler, MAX, build_lean, check, compare, inputs, spec_digest

SAMPLES = HERE.parent / "samples"
THEOREMS = (
    "transfer_sound", "narrow_sound", "infer_sound", "certify_sound", "certify_inhabited",
    "Fast.op_correct", "Fast.run_correct", "Fast.erase_checks",
    "Plan.lower_correct", "Plan.runCode_correct", "Plan.erase_checks", "Plan.decode_encode",
    "Plan.bytes_correct", "Plan.bytes_safe",
    "Machine.lower_correct", "execute_correct", "Realizes.compiled", "Law.linked",
    "Laws.advance_correct", "Laws.clockSpec_correct", "Laws.distance_correct", "Laws.saturate_correct",
)


def require(condition, message):
    if not condition:
        raise AssertionError(message)


def rejects(exception, function, *args, **kwargs):
    try:
        function(*args, **kwargs)
    except exception:
        return
    raise AssertionError(f"{function.__name__} should have rejected this input")


def audit_kernel():
    build_lean()
    subprocess.run(["lake", "env", "leanchecker", "-v", "RueGold"], cwd=HERE,
                   check=True, timeout=180)
    queries = ["RueGold." + name for name in THEOREMS]
    bundle = HERE / "examples/clock-plan"
    core, reference, _ = carry.source_view((SAMPLES / "seconds.ruex").read_bytes(), "advance", "advance")
    fixture = certificate(core, "advance", reference, carry.checked_bytes(bundle))
    require((bundle / "Proof.lean").read_bytes() == fixture.encode(), "clock certificate drift")
    queries += ["Replay." + name for name in ("agrees", "machine_safe", "can_erase_checks",
                                               "emitted", "bytecode", "exact_answer",
                                               "input_matches_export",
                                               "reference_matches_export")]
    text = fixture + "".join(f"\n#print axioms {name}" for name in queries) + "\n"
    output = subprocess.check_output(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                                     cwd=HERE, input=text, text=True, timeout=90)
    for name in queries:
        prefix = "'" + re.escape(name) + "' "
        if re.search(prefix + "does not depend on any axioms", output):
            continue
        match = re.search(prefix + r"depends on axioms: \[([^\]]*)\]", output)
        require(match and set(match[1].split(", ")) <= {"propext", "Classical.choice", "Quot.sound"},
                f"unexpected axioms for {name}\n{output}")
    return len(queries)


def audit_laws(work, native, seed):
    def run(source, name, **options):
        return check(source, name, native.frontend, seed.frontend if seed else None, **options)

    clock = SAMPLES / "seconds.ruex"
    saved = work / "Clock.lean"
    exact = run(clock, "advance", law="advance", exhaustive=True, save=saved, expect_spec=spec_digest())
    require(exact["status"] == "proved" and exact["tested"] == 86400 and exact["exhaustive"]
            and exact["embedded_spec"] == "proved equivalent", exact)
    require(saved.read_bytes() == (HERE / "examples/Clock.lean").read_bytes(), "clock fixture drift")
    rejects(ValueError, run, clock, "advance", expect_spec="0" * 64)

    counts = {"advance": exact["tested"]}
    for name in ("distance", "saturate"):
        result = run(SAMPLES / (name + ".ruex"), name, law=name)
        require(result["status"] == "proved" and result["domain_size"] == 2**128
                and not result["exhaustive"], result)
        counts[name] = result["tested"]

    for name in ("cap", "divide"):
        result = run(SAMPLES / "ratio.ruex", name)
        require(result["status"] == "proved" and result["interval_certified"], result)

    # The safety property survives an off-by-one change. The exact law must fail.
    mutant = work / "mutant.ruex"
    original = clock.read_text()
    mutant.write_text(original.replace("seconds + 60", "seconds + 59"))
    weak = run(mutant, "advance")
    require(weak["status"] == "proved" and weak["embedded_spec"] == "outside interval claim", weak)
    bad = run(mutant, "advance", law="advance")
    witness = {"input": [0], "expected": 60, "actual": 59}
    require(bad["status"] == "different" and bad["first"] == witness, bad)
    core, _ = extract(native, mutant, "advance", seed)
    rejects(Mismatch, replay, work, certificate(core, "advance"))

    # Changing only the reference is equally observable.
    mutant.write_text(original.replace("t + 60", "t + 59"))
    bad = run(mutant, "advance", law="advance")
    require(bad["status"] == "different" and bad["first"] == witness
            and "embedded" in bad["reason"], bad)

    # Even exhaustive success cannot attach an old proof to a different term.
    mutant.write_text(original.replace("seconds + 60", "60 + seconds"))
    pending = work / "must-not-exist.lean"
    same = run(mutant, "advance", law="advance", exhaustive=True, save=pending)
    require(same["status"] == "inconclusive" and same["exhaustive"] and not pending.exists(), same)
    mutant.write_text(original.replace("seconds < 86400", "seconds < 86399"))
    rejects(ValueError, run, mutant, "advance", law="advance")
    mutant.write_text("fn f(x:u64)->u64 no_panic { x" + " + 0"*60 + " }")
    deep = run(mutant, "f")
    require(deep["status"] == "proved", deep)
    return counts, witness


def audit_boundary(work, native, seed):
    core, _ = extract(native, SAMPLES / "seconds.ruex", "advance", seed)
    for row in ([], [0, 0], [86400], [-1], [MAX+1]):
        rejects(ValueError, run_lean, core, [row])
    for body in (["var", 1], ["lit", MAX+1], ["bin", "^", ["lit", 1], ["lit", 2]]):
        rejects(ValueError, run_lean, dict(core, body=body), [])
    rejects(ValueError, run_lean, dict(core, requires=[[1, 0]]), [])
    rejects(ValueError, inputs, [[0, MAX]], True)
    rejects(ValueError, extract, native, SAMPLES / "ratio.ruex", "percent", seed)

    # One byte in the asserted JSON changes. Keep the term and law intact.
    proof = certificate(core, "advance")
    tampered = proof.replace("function", "functi0n", 1)
    require(tampered != proof, "wire mutation missed")
    rejects(Mismatch, replay, work, tampered)

    source = work / "trap.ruex"
    source.write_text("""fn probe(x:u64)->u64 requires x<4 {
        if x == 0 { return 17; }
        if x == 1 { return (0 - 1) + 1 / 0; }
        if x == 2 { return 3 % 0; }
        1 / 0
    }""")
    core, parsed = extract(native, source, "probe", seed)
    data, _, traps = compare(source, core, parsed, inputs(core["requires"], True), native, seed)
    require(data["results"] == [17, "overflow", "remainder by zero", "division by zero"]
            and not data["certified"] and traps == 3, data)


def audit_generated(work, native, seed):
    source = work / "operators.ruex"
    total = faults = certified = 0
    for cmp, op in product(CMPS, OPS):
        source.write_text(f"""fn probe(a:u64,b:u64)->u64 requires a<=5 requires b<=5 {{
            let x = a;
            if x {cmp} b {{ x {op} b }} else {{ let y = b; y }}
        }}""")
        core, parsed = extract(native, source, "probe", seed)
        rows = inputs(core["requires"], True)
        data, _, traps = compare(source, core, parsed, rows, native, seed)
        require(len(rows) == 36 and not (traps and data["certified"]), (cmp, op, data))
        total += len(rows)
        faults += traps
        certified += data["certified"]
    require(faults > 0 and certified > 0, "operator suite missed a behavior")
    return {"programs": len(CMPS)*len(OPS), "cases": total, "traps": faults,
            "interval_certified": certified}


def audit_packages(work, native, seed):
    """An independently supplied source and claim must constrain the entire package."""
    clock = SAMPLES / "seconds.ruex"
    fixture = HERE / "examples/clock-plan"
    bundle = work / "candidate"
    args = dict(frontend=native.frontend, seed=seed.frontend if seed else None)
    result = carry.build(clock, "advance", bundle, law="advance", exhaustive=True, **args)
    carry.match_package(bundle, {p.name: p.read_bytes() for p in fixture.iterdir()})
    require(result["tested"] == 86400 and result["native_rejections"] == 4, result)
    require(result["arithmetic_sites"] == [
        {"offset": 37, "op": "-", "omitted_guard": "underflow"},
        {"offset": 57, "op": "+", "omitted_guard": "overflow"}], result)
    claim = dict(source=clock, name="advance", folder=bundle, law="advance")
    obj = work / "clock.o"
    verified = carry.verify(**claim, output=obj)
    require(obj.read_bytes().startswith(b"\x7fELF") and verified["embedded_equivalence"], verified)
    rejects(FileExistsError, carry.verify, **claim, output=obj)
    rejects(ValueError, carry.verify, **claim, output=bundle / "inside.o")
    rejects(Mismatch, carry.verify, **claim, expect_source="0"*64)
    rejects(Mismatch, carry.verify, **claim, expect_spec="0"*64)
    rejects(Mismatch, carry.verify, clock, "advance", bundle)  # no silent downgrade to safety
    rejects(ValueError, carry.source_view, clock.read_bytes().replace(
        b"spec advance {", b"spec advance over [3] through 5 {"), "advance", "advance")
    rejects(ValueError, carry.source_view,
            b"fn f(x:u64)->u64 requires x>=1 requires x!=1 { x }", "f", None)
    source = work / "changed.ruex"
    source.write_bytes(clock.read_bytes().replace(b"seconds + 60", b"seconds + 59"))
    rejects(Mismatch, carry.verify, source, "advance", bundle, law="advance")

    # Regenerate the proof locally from the proposed bytes. Even valid,
    # well-formed plans with the wrong opcode must fail in the kernel.
    code = carry.checked_bytes(bundle)
    wrong = bytearray(code)
    wrong[57] = 17
    core, reference, _ = carry.source_view(clock.read_bytes(), "advance", "advance")
    for mutated in (bytes(wrong), code + b"\0", code[:-1]):
        rejects(Mismatch, replay, work, certificate(core, "advance", reference, mutated))
        rejects(ValueError, run_lean, core, [], "advance", mutated)

    # No file from an untrusted package is interpreted as Lean or assembly.
    for filename in ("native.s", "Proof.lean", "claim.json", "core.json", "reference.json", "code.hex"):
        path = bundle / filename
        original = path.read_bytes()
        path.write_bytes((wrong.hex() + "\n").encode() if filename == "code.hex" else original+b" ")
        unsafe = work / "unverified.o"
        rejects(Mismatch, carry.verify, **claim, output=unsafe)
        require(not unsafe.exists(), filename)
        path.write_bytes(original)

    # Exercise both exact and interval proofs, including a scoped local and
    # a divisor that would be unsafe if the calling convention ignored its bound.
    cases = []
    source.write_text("fn f(x:u64,d:u64)->u64 no_panic requires x<8 requires d>0 requires d<5 "
                      "{ let y = x + 3; y % d }")
    for path, name, law in [(SAMPLES / "saturate.ruex", "saturate", "saturate"),
                            (SAMPLES / "distance.ruex", "distance", "distance"),
                            (SAMPLES / "ratio.ruex", "divide", None), (source, "f", None)]:
        target = work / ("package-" + name)
        built = carry.build(path, name, target, law=law, **args)
        got = carry.verify(path, name, target, law=law)
        require(got["plan_sha256"] == built["plan_sha256"], got)
        cases.append(built["tested"])
    source.write_text("fn f(x:u64)->u64 { 10 / x }")
    failed = work / "no-output"
    rejects(ValueError, carry.build, source, "f", failed, **args)
    require(not failed.exists(), "unsafe code escaped")
    return {"proved_packages": len(cases)+1, "native_inputs": sum(cases)+result["tested"],
            "tampered_files_rejected": 6}


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, required=True)
    cli.add_argument("--seed", type=Path)
    args = cli.parse_args()
    with tempfile.TemporaryDirectory(prefix="rue-gold-audit-") as tmp:
        work = Path(tmp)
        native = Compiler(work, args.frontend)
        native.require_x64()
        seed = Compiler(work, args.seed) if args.seed else None
        count = audit_kernel()
        audit_boundary(work, native, seed)
        generated = audit_generated(work, native, seed)
        laws, witness = audit_laws(work, native, seed)
        packages = audit_packages(work, native, seed)
        print(json.dumps({"spec_sha256": spec_digest(), "axiom_checks": count, "generated": generated,
                          "packages": packages, "law_cases": laws, "mutation": witness, "seed": bool(seed)}, indent=2))


if __name__ == "__main__":
    main()
