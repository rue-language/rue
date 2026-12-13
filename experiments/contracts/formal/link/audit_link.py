"""Audit linking, callee replacement, mutation resistance and the calendar law."""
import argparse
import json
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import linked_x64

from compose import (HERE, Compiler, Program, Mismatch, build_lean, closure, compose,
                     match_package, proof, replay, run_lean)
from experiment import ROOT, CALENDAR, PACKAGE, callee_experiment, require, rejects, sample_units

RATIO = ROOT / "samples/ratio.ruex"


def kernel_audit():
    subprocess.run(["lake", "env", "leanchecker", "-v", "RueLink"], cwd=HERE, check=True, timeout=240)
    names = [
        "RueLink." + t for t in ("certify_sound", "certify_inhabited", "checkArgs_sound",
                                  "eval_mono", "math_correct", "Machine.lower_correct",
                                  "Machine.decode_encode", "Machine.bytes_correct", "link",
                                  "link_models", "composed", "exact_answer", "Calendar.years_eq",
                                  "Calendar.months_eq", "Calendar.ordinal_eq", "Calendar.ordinal_le",
                                  "Calendar.ordinal_pos_iff")
    ]
    units = sample_units()
    names += ["Replay." + t for t in ("behavior", "inhabited", "reuse", "all_dates", "tight_bound")]
    names += [f"Replay.{prefix}{u['id']}" for u in units for prefix in ("export", "step", "law")]
    text = proof(units, "calendar") + "".join(f"\n#print axioms {n}" for n in names) + "\n"
    lines = subprocess.check_output(["lake", "env", "lean", "-s", "65536",
                                     "-DwarningAsError=true", "--stdin"],
                                    cwd=HERE, input=text, text=True, timeout=120)
    for name in names:
        pattern = "'" + re.escape(name) + "' "
        if re.search(pattern + "does not depend on any axioms", lines):
            continue
        match = re.search(pattern + r"depends on axioms: \[([^\]]*)\]", lines)
        require(match and set(match[1].split(", ")) <= {"propext", "Quot.sound", "Classical.choice"},
                f"unexpected axiom dependencies for {name}\n{lines}")
    return len(names)


def graph_checks(work):
    # A cycle or unresolved edge is illegal even under a dead branch.
    for source in ("fn f()->u64 no_panic { f() }",
                   "fn f()->u64 no_panic { g() } fn g()->u64 no_panic { f() }",
                   "fn f()->u64 no_panic { if 1 == 2 { f() } else { 0 } }",
                   "fn f()->u64 no_panic { missing() }",
                   "fn f()->u64 no_panic { g() } fn g(x:u64)->u64 no_panic { x }",
                   "fn f()->u64 no_panic { g() } fn g()->u64 { 1 }"):
        rejects(ValueError, closure, Program(source), "f")

    units = sample_units()
    require(run_lean(units, [[1, 1, 1], [1900, 2, 29], [2000, 2, 29], [9999, 12, 31]]) ==
            [1, 0, 730179, 3652059], "wrong date boundary")
    rejects(ValueError, run_lean, units, [[2000, 2]])
    rejects(ValueError, run_lean, units[::-1], [])
    rejects(ValueError, run_lean, [units[0], *units], [])
    rejects(ValueError, run_lean, units[1:], [])
    stricter = dict(units[0], requires=[[2,9999]])
    # The callee's proof still holds. The caller can pass 1 and now fails.
    require(run_lean([stricter], [[2]]) == [0], "stricter helper invalid")
    rejects(ValueError, run_lean, [stricter, *units[1:]], [])
    rejects(Mismatch, replay, work, proof([stricter, *units[1:]], None), project=HERE)

    # Redirect before_year(year) to leap(year), preserving arity and types.
    root = units[-1]
    data = bytearray(root["plan"])
    site = data.index(b"\x05" + (1).to_bytes(8, "little")*2)
    data[site+1] = 5
    rewired = [*units[:-1], dict(root, plan=bytes(data))]
    rejects(Mismatch, replay, work, proof(rewired, "calendar"), project=HERE)
    rejects(ValueError, run_lean, rewired, [])
    rejects(ValueError, run_lean, [*units[:-1], dict(root, plan=root["plan"]+b"\0")], [])
    altered = work / "tamper"
    shutil.copytree(PACKAGE, altered)
    (altered/"0.hex").write_text(data.hex()+"\n")
    output = work / "must-not-exist.o"
    rejects(Mismatch, compose, CALENDAR, "ordinal", altered, law="calendar", output=output)
    require(not output.exists(), "unverified object escaped")
    rejects(Mismatch, compose, CALENDAR, "ordinal", PACKAGE)
    rejects(Mismatch, compose, CALENDAR, "ordinal", PACKAGE, expect_spec="0"*64)
    rejects(Mismatch, compose, CALENDAR, "ordinal", PACKAGE, expect_source="0"*64)

    # Stronger mutation. Swap the two binary calls in ordinal. The reachable
    # set, arities, argument ranges, frame layouts and code lengths survive.
    data = bytearray(root["plan"])
    sites = linked_x64.sites(units, 0)
    left, right = [s["offset"] + 1 for s in sites[0] if s["op"] == "call" and s["arity"] == 2]
    require((data[left], data[right]) == (4, 2), "review binary call sites")
    data[left], data[right] = data[right], data[left]
    swapped = [*units[:-1], dict(root, plan=bytes(data))]
    require(linked_x64.sites(swapped, 0).keys() == sites.keys(), "expected a well-formed graph")
    rejects(Mismatch, replay, work, proof(swapped, "calendar"), project=HERE)
    rejects(ValueError, run_lean, swapped, [])
    (altered/"0.hex").write_text(data.hex()+"\n")
    (altered/"Proof.lean").write_text(proof(swapped, "calendar"))
    reason = rejects(ValueError, compose, CALENDAR, "ordinal", altered, law="calendar", output=output)
    require("could not establish" in reason and not output.exists(), reason)

    mixed = work / "embedded.ruex"
    mixed.write_text(RATIO.read_text() + """
spec percent {
    fn percent(p:u64, t:u64)->u64 no_panic
        requires p <= 184467440737095516 ensures result <= 100 { 99 }
}""")
    reason = rejects(ValueError, compose, mixed, "percent", PACKAGE, law="percentage")
    require("embedded" in reason, reason)
    return site


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, required=True)
    cli.add_argument("--seed", type=Path)
    args = cli.parse_args()
    build_lean()
    with tempfile.TemporaryDirectory(prefix="audit-link-") as tmp:
        work = Path(tmp)
        axioms = kernel_audit()
        site = graph_checks(work)
        experiment = callee_experiment(work, Compiler(work, args.frontend))
        for source, name, law in [(CALENDAR, "ordinal", "calendar"), (RATIO, "percent", "percentage")]:
            directory = work / name
            result = compose(source, name, directory, frontend=args.frontend, seed=args.seed, law=law)
            verified = compose(source, name, directory, law=law)
            require(verified["package_sha256"] == result["package_sha256"], result)
            if source == CALENDAR:
                match_package(directory, {p.name: p.read_bytes() for p in PACKAGE.iterdir()})

        # Same answer on the entire domain, but the available proof tactic
        # need not discover the division identity. Never claim a counterexample.
        rewrite = work / "division.ruex"
        rewrite.write_text(RATIO.read_text().replace("n / d", "if n == d { return 1; } n / d"))
        try:
            compose(rewrite, "percent", work/"rewrite", frontend=args.frontend, law="percentage")
        except ValueError as error:
            require("could not establish" in str(error), error)
        small = work / "nested.ruex"
        small.write_text("""fn query(x:u64)->u64 no_panic requires x < 8 { 40 + join(seven(), inc(x)) }
fn join(a:u64,b:u64)->u64 no_panic requires a < 10 requires b < 10 ensures result < 100 { a * 10 + b }
fn inc(x:u64)->u64 no_panic requires x < 8 ensures result < 9 { x + 1 }
fn seven()->u64 no_panic ensures result == 7 { 7 }""")
        nested = compose(small, "query", work/"nested", frontend=args.frontend, exhaustive=True)
        require(nested["tested"] == 8, nested)
        compose(small, "query", work/"nested")
        print(json.dumps({"axiom_checks": axioms, "redirected_call_rejected_at": site,
                          "replacement": experiment, "nested_calls": nested["call_sites"]}, indent=2))


if __name__ == "__main__":
    main()
