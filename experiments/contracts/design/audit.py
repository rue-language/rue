"""Replay language trials and try to falsify the claims. Run python3 -m design.audit."""

import io
import json
import re
import subprocess
import sys
import tempfile
import unittest
from copy import deepcopy
from itertools import product
from pathlib import Path
from statistics import median
from time import process_time_ns

from . import (
    bridge,
    collection_audit,
    mutations,
    ownership_cases,
    test_collections,
    test_design,
)
from .bridge import FORMAL, HERE, executable, observation, request, require
from .compiler import Workspace, digest
from .examples.booking import reference as booking

EXAMPLES = HERE / "examples"
BOOKING = EXAMPLES / "booking"
TRIALS = HERE / "trials"
PROOFS = {
    "Ownership": "path_safe all_returns balanced exactly_one no_reuse",
    "RueMachine": "Value.plain_empty allocate_fresh release_twice drop_effect drop_iff move_effect return_skips "
    "remove_effect remove_order remove_transfer transfer_effect transfer_drop_iff read_effect "
    "replace_effect replace_order replace_ids replace_safe buffer_cleanup bounds_trap scope_effect",
    "OwnershipCheck": "invalidate_lookup view_loan loan_root extract_issue insert_transfer "
    "index_loan scope_stale fixed_index loop_backedge",
    "Traversal": "finish_order visited_perm schedule_perm same_heap return_owner partition_ids filter_owner",
    "RueHandoff": "decoded decoded_second ownership_ok ownership_second_ok "
    "transfer_first transfer_second entrypoint entrypoint_second request request_second",
    "RueEcho": "decoded packed_echo entrypoint lost_cleanup ownership_ok decoded_leak rejected_leak",
    "RuePolicy": "fits_sound fits_complete separated_sound separated_complete entails_sound "
    "entails_complete relation_sound obligations_sound unique_name declared "
    "delegation transitive output_authorized no_output",
    "RueEnums": "pack_transfer match_transfer match_empty exact_coverage drop_active replace_active "
    "all_arms dispatch_path",
    "RuePayload": "decoded ownership_ok count_data count_missing entrypoint rejected_leak",
    "RueDerive": "binary_coverage flipRel_sound negateRel_sound comparison_sound narrow_valid "
    "narrow_sound arithmetic_sound guard_sound binary_step Authority.Occurs.collected "
    "effect_use_authorized effect_call_reached effect_from_entry certified site_sound "
    "certified_graph certified_authority assigned_unstable",
    "RueDerive.Facts": "refine_sound record_sound limit_sound assume_sound known_sound "
    "branch_sound arithmetic_safe",
    "RueDerive.Indices": "loop_access read_step remove_step iterate_safe",
    "RueDivisor": "generated_checks verified_body decoded decoded_zero accepted rejected returns_five traps",
    "Monitor": "adjacent invariant equivalent bounded",
    "Sensor": "readings idempotent one_pass accounting report_correct",
}


def proofs():
    bridge.build_lean()
    modules = [
        "Machine",
        "Collections",
        "Traversal",
        "Handoff",
        "Enums",
        "Payload",
        "Wire",
        "Ownership",
        "OwnershipCheck",
        "Rules",
        "Arithmetic",
        "Authority",
        "IndexSafety",
        "Derive",
        "Facts",
        "Certification",
        "Divisor",
        "Echo",
        "EchoCheck",
        "Sensor",
        "Monitor",
    ]
    subprocess.run(
        ["lake", "env", "leanchecker", "-v", *modules],
        cwd=FORMAL,
        check=True,
        timeout=180,
        stdout=sys.stderr,
    )
    # Force a fresh read of the JSON even if a prebuilt .olean is present.
    for fixture in ("Echo", "Handoff", "Payload", "Divisor"):
        subprocess.run(
            ["lake", "env", "lean", "-DwarningAsError=true", f"./{fixture}.lean"],
            check=True,
            cwd=FORMAL,
            timeout=120,
        )
    names = [f"{ns}.{name}" for ns, items in PROOFS.items() for name in items.split()]
    script = "".join(f"import {m}\n" for m in modules)
    script += "".join(f"#print axioms {name}\n" for name in names)
    output = subprocess.check_output(
        ["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
        input=script,
        cwd=FORMAL,
        text=True,
        timeout=120,
    )
    for name in names:
        prefix = "'" + re.escape(name) + "' "
        if re.search(prefix + "does not depend on any axioms", output):
            continue
        m = re.search(prefix + r"depends on axioms: \[([^\]]*)\]", output)
        require(
            m and set(m[1].split(", ")) <= {"propext", "Classical.choice", "Quot.sound"},
            f"unverified dependencies for {name}",
        )
    return len(names)


def booking_sources():
    return [(BOOKING / f, (BOOKING / f).read_text()) for f in booking.MODULES]


def quick():
    suite = unittest.TestSuite(
        unittest.defaultTestLoader.loadTestsFromModule(m) for m in (test_design, test_collections)
    )
    log = io.StringIO()
    result = unittest.TextTestRunner(stream=log).run(suite)
    require(result.wasSuccessful(), log.getvalue())
    echo, _ = Workspace().files([EXAMPLES / "echo.ruex"])
    require(echo == json.loads((FORMAL / "echo.json").read_text()), "echo differs from its proof")
    trials = 0
    for style in ("explicit", "implicit"):
        for stem in ("", "refactor-"):
            path = TRIALS / (stem + style + ".ruex")
            pair = Workspace(explicit=style == "explicit").files([path])
            if style == "explicit":
                # Erasure should change neither obligations nor runtime operations.
                raw = path.read_text().replace("move ", "")
                require(
                    Workspace(explicit=False).build([(path, raw)]) == pair, "erasure changed plan"
                )
            trials += 1
    for name in booking.PROVIDERS:
        Workspace(providers={"Tariff": name}).build(booking_sources())
    return {
        "source_tests": result.testsRun,
        "submissions": trials,
        "comparisons": test_design.relations(),
        "pinned": digest(echo),
        **collection_audit.quick(),
    }


def echo_check(work):
    pair = Workspace().files([EXAMPLES / "echo.ruex"])
    (trace,) = executable(pair, work, [b""])
    require(trace["drops"] == [0] and trace["result"] == 42, trace)
    leaky = deepcopy(pair[0])
    del leaky["functions"][2]["body"][3]
    (reply,) = request("check", [leaky])
    (leak,) = request("run", [{"program": leaky, "input": []}])
    require(
        not reply["ok"] and observation(trace) == observation(leak) and leak["drops"] == [],
        (reply, leak),
    )
    return {"correct": trace, "leaked": leak, "rejected": reply["error"]}


def trials(work):
    # The same 1,555 files for each sensor. A second task stresses ownership
    # changes in an existing API. Its test domain is independent of the first.
    reference, alphabet, depth = bridge.spec_file(EXAMPLES / "sensor.spec")
    sensor = [bytes(xs) for n in range(depth + 1) for xs in product(alphabet, repeat=n)]
    oracle = list(request("sensor", map(list, sensor)))
    traces = executable(reference, None, sensor)
    require([observation(t) for t in traces] == oracle, "self-check of independent spec failed")
    archive = [bytes(xs) for n in range(6) for xs in product((0, 1, 255), repeat=n)]
    archive.extend([bytes(range(256)) * 8, bytes(5000)])
    expected = [
        {"output": [b.count(0)], "result": b.rfind(b"\0") if 0 in b else len(b)} for b in archive
    ]
    results = {}
    for style in ("explicit", "implicit"):
        for prefix, rows, want in (("", sensor, oracle), ("refactor-", archive, expected)):
            path = TRIALS / (prefix + style + ".ruex")
            pair = Workspace(explicit=style == "explicit").files([path])
            got = executable(pair, work, rows)
            require(all(not t["trap"] for t in got), path)
            require([observation(t) for t in got] == want, f"wrong result in {path}")
            results[path.name] = {
                "inputs": len(rows),
                "plan": digest(pair),
                "empty_drops": got[0]["drops"],
                "markers": path.read_text().count("move "),
            }
    # The first draft of the independent reference omitted the final output.
    text = (EXAMPLES / "sensor.spec").read_text().split("module Reference;")[1]
    mutant = "module Reference;" + text.replace("out.emit!(discarded);", "")
    bad = bridge.verify(Workspace().build([("mutant", mutant)]), EXAMPLES / "sensor.spec")
    require(bad["status"] == "different" and bad["input"] == [], bad)
    return results


def policy_mutants(policy):
    probes = []
    for mutation in ("private", "forged", "reversed", "missing"):
        p = deepcopy(policy)
        graph = {f["name"]: f for f in p["functions"]}
        if mutation == "private":
            graph["tally"]["public"] = False
        if mutation == "forged":
            graph["quote"]["outputs"].append("Admin")
        if mutation == "reversed":
            graph["main"]["calls"][-1][1].reverse()
        if mutation == "missing":
            graph["main"]["using"].remove("Report")
        probes.append(p)
    for obligation in (
        ["range", 0, 241, 0, 240],
        ["relation", "<", 0, 240, 0, 240, ["<="]],
        ["range", 0, 2**64, 0, 2**64],
        ["range", 7, 6, 1, 9],
    ):
        p = deepcopy(policy)
        p["obligations"].append(obligation)
        probes.append(p)
    for reply in request("policy", probes):
        require(reply["ok"] is False, reply)
    return len(probes)


def appointments(work):
    rows = list(booking.cases()) + list(booking.all_pairs())
    for provider in booking.PROVIDERS:
        w = Workspace(providers={"Tariff": provider})
        pair = w.build(booking_sources())
        traces = executable(pair, work, rows)
        for data, t in zip(rows, traces):
            require(
                observation(t) == booking.reference(data, provider) and t["drops"] == [1, 0],
                (data[:16], t),
            )
    rejected = policy_mutants(pair[1])
    spec = BOOKING / "graduated.spec"
    require(provider == "graduated", "expected graduated tariff for specification")
    proof = bridge.verify(pair, spec)
    require(proof["status"] == "equal", proof)
    broken = [
        (p, s.replace("price(summary.busy)", "price(summary.requested)"))
        for p, s in booking_sources()
    ]
    altered = w.build(broken)
    require(w.reused == ["Prices", "Calendar"], w.reused)
    failed = bridge.verify(altered, spec)
    require(failed["status"] == "different" and failed["input"] == [0, 12, 0, 12], failed)
    sample = bytes(failed["input"])
    for version, price in ((pair, 36), (altered, 60)):
        (actual,) = executable(version, work, [sample])
        require(actual["result"] == price, actual)
    return {
        "files_per_provider": len(rows),
        "pairs": 65536,
        "policies_rejected": rejected,
        "checked": proof["checked"],
        "overcharge": failed,
    }


def faults(work):
    # Do not link the allocator-balance probe in aborting programs. They do not unwind.
    words = ("18446744073709551615+1", "0-1", "18446744073709551615*2", "1/0", "1%0", "b[1]")
    template = """module Abort;
        capability Log { fn tell!(v:u64) }
        pub fn main!(using log:Log)->u64 {
           let mut b:Buffer<u64>=[]; b.push!(1);
           if true { let mut t:Buffer<u64>=[]; t.push!(2); }
           log.tell!(7);
           return EXPR;
        }"""
    for expr in words:
        pair = Workspace().build([("fault", template.replace("EXPR", expr))])
        (trace,) = executable(pair, work, [b""], wrap=False)
        require(
            trace == {"trap": True, "result": None, "drops": [1], "created": 2, "output": [7]},
            trace,
        )
    return len(words)


def compile_cost():
    def elapsed(fn):
        before = process_time_ns()
        fn()
        return process_time_ns() - before

    data = booking_sources()
    warm = Workspace(providers={"Tariff": "graduated"})
    warm.build(data)

    def cold():
        return Workspace(providers={"Tariff": "graduated"}).build(data)

    def reuse():
        return warm.build(data)

    result = {}
    for name, fn in [("fresh", cold), ("cached", reuse)]:
        result[name] = round(median(elapsed(fn) for _ in range(31)) / 1e6, 3)
    return result


def audit(native=True):
    summary = quick()
    summary.update(
        native=native,
        theorems=proofs(),
        mutations=mutations.audit(),
        plans=ownership_cases.replay(),
        loan_matrix=ownership_cases.replay(ownership_cases.loan_matrix()),
    )
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory) if native else None
        summary.update(
            collections=collection_audit.audit(work),
            echo=echo_check(work),
            trials=trials(work),
            faults=faults(work),
            booking=appointments(work),
            median_check_ms=compile_cost(),
        )
    return summary


if __name__ == "__main__":
    import argparse

    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--lean-only", action="store_true", help="skip cc and native execution")
    print(json.dumps(audit(not args.parse_args().lean_only), indent=2))
