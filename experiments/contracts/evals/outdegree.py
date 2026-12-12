"""Compare borrowed-slice outdegree with a Python histogram on small graphs."""
from collections import Counter
from itertools import product
from pathlib import Path
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from ruex import review
from testing import compiler_for_tests
from verify import evaluate


PREDICATE = "edge.before == task"
MUTANTS = {
    "reverse_edges": "edge.after == task",
    "include_lower_task_ids": "edge.before <= task",
    "negate_match": "edge.before != task",
    "always_zero": "0 == 1",
}
WRAPPER = """
fn small_graph_outdegree(edge_count: u64, a_from: u64, a_to: u64,
                         b_from: u64, b_to: u64, task: u64) -> u64 no_panic
    requires edge_count <= 2 requires a_from <= 2 requires a_to <= 2
    requires b_from <= 2 requires b_to <= 2 requires task <= 2
{
    if edge_count == 0 {
        let edges: [Edge] = [];
        outdegree(borrow edges, task)
    } else {
        if edge_count == 1 {
            let edges: [Edge] = [Edge { before: a_from, after: a_to }];
            outdegree(borrow edges, task)
        } else {
            let edges: [Edge] = [Edge { before: a_from, after: a_to },
                                 Edge { before: b_from, after: b_to }];
            outdegree(borrow edges, task)
        }
    }
}
"""


def graph_and_task(args):
    edge_count, a_from, a_to, b_from, b_to, task = args
    return ((a_from, a_to), (b_from, b_to))[:edge_count], task


def expected_degree(args):
    edges, task = graph_and_task(args)
    counts = Counter(start for start, _ in edges)
    return counts[task]


def main():
    sample = (HERE.parent / "samples" / "outdegree.ruex").read_text(encoding="utf-8")
    if sample.count(PREDICATE) != 1:
        raise RuntimeError("the sample no longer has a unique outdegree predicate to mutate")
    domain = list(product(range(3), repeat=6))
    expected = [expected_degree(args) for args in domain]
    with tempfile.TemporaryDirectory(prefix="rue-outdegree-") as work:
        compiler = compiler_for_tests(work)
        source = Path(work) / "outdegree.ruex"
        source.write_text(sample + WRAPPER, encoding="utf-8")
        baseline = compiler.interface(source)
        entry = "small_graph_outdegree"
        if baseline[entry]["requires"] != [[0, 2]] * 6:
            raise RuntimeError("the verification domain disagrees with the Python model")

        for name, predicate in {"reference": PREDICATE, **MUTANTS}.items():
            source.write_text(sample.replace(PREDICATE, predicate) + WRAPPER, encoding="utf-8")
            interface = compiler.interface(source)
            if list(review(baseline, interface)) or interface != baseline:
                raise RuntimeError(f"{name} changed the declared interface")
            _, actual = evaluate(compiler, source, entry, baseline[entry], oracle=True)
            if len(actual) != len(expected):
                raise RuntimeError(f"{name} returned {len(actual)} values, expected {len(expected)}")
            mismatches = [i for i, (want, got) in enumerate(zip(expected, actual)) if want != got]
            print(f"{name} | clean interface diff | {len(mismatches)}/{len(expected)} histogram mismatches")
            if mismatches:
                first = mismatches[0]
                edges, task = graph_and_task(domain[first])
                print(f"  Edges {list(edges)}, task {task}. Expected {expected[first]}, got {actual[first]}.")
            if bool(mismatches) != (name in MUTANTS):
                raise RuntimeError(f"unexpected mutation-test result for {name}")

    print(f"{len(domain)} input tuples represent {len(set(map(graph_and_task, domain)))} distinct graph/task pairs.")
    print("The x64 backend and concrete interpreter agreed for all tested inputs.")
    print("The histogram checks behavior over bounded edge lists, including empty lists and repeated edges.")


if __name__ == "__main__":
    main()
