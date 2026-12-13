"""Run the opt-in kernel audit, law replays and differential tests."""
import argparse
from itertools import product
import json
from pathlib import Path
import re
import subprocess
import tempfile

from bridge import CMPS, HERE, OPS, Mismatch, certificate, extract, replay, run_lean
from gold import Compiler, MAX, build_lean, check, compare, inputs, spec_digest

SAMPLES = HERE.parent / "samples"
THEOREMS = (
    "transfer_sound", "narrow_sound", "infer_sound", "certify_sound", "certify_inhabited",
    "Fast.op_correct", "Fast.run_correct", "Fast.erase_checks",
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
    fixture = (HERE / "examples/Clock.lean").read_text()
    queries += ["Replay." + name for name in ("agrees", "machine_safe", "can_erase_checks",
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
        print(json.dumps({"spec_sha256": spec_digest(), "axiom_checks": count, "generated": generated,
                          "law_cases": laws, "mutation": witness, "seed": bool(seed)}, indent=2))


if __name__ == "__main__":
    main()
