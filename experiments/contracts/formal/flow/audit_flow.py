"""Differential tests of the scalar and iteration model and its two native backends."""
import argparse
from itertools import product
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[2]))
from formal.flow.check import (Compiler, HERE, LUMA, ROOT, Different, Program, build, compare,
                               definitions, digest, encode, native_main, run_lean, spec_digest)
from applications.ppm import sweep as ppm

EXAMPLES = HERE/"examples"
GRAY = ROOT/"applications/ppm/gray.ruex"


def require(ok, detail):
    if not ok:
        raise Different(detail)


def compare_file(path, name, rows, compiler=None, law=None):
    program = Program(path.read_text())
    answers = compare(program, name, rows, source=path, compiler=compiler, law=law)
    if compiler and name == "main":
        native_main(compiler, path, program, rows, answers)
    return answers


def pair_law(a, b):
    q, rem = divmod(a, b) if b else (0, a)
    return abs(a-b) | ((a+b) << 8) | ((a*b) << 17) | (q << 33) | (rem << 41) | ((q > 1) << 49)


def pair_check(compiler=None, exhaustive=True):
    values = range(256) if exhaustive else (0, 1, 2, 3, 127, 128, 254, 255)
    rows = list(product(values, repeat=2))
    path = EXAMPLES/"pairs.ruex"
    answers = compare_file(path, "pair", rows, compiler)
    expected = [pair_law(*row) for row in rows]
    for row, want, got in zip(rows, expected, answers):
        require(got == {"value": want, "output": []}, (row, want, got))
    if compiler:
        # Use the original private u64 ABI only after proving membership of
        # every argument pair in the checked function's declared domain.
        sys.path.insert(0, str(HERE.parent))
        from gold import compare_backend
        for backend in ("obj", "x64"):
            compiler.verification_backend = backend
            compare_backend(compiler, f"pairs-{backend}", path, "pair", rows, expected)
    return len(rows)


def check_examples(compiler=None):
    result = compare_file(EXAMPLES/"lines8.ruex", "main", [[]], compiler)
    require(result == [{"value": 2, "output": []}], result)
    texts = [[], [10], [65, 0, 10], [10]*254, [10]*255, [10]*256, [10]*1024]
    counts = compare_file(EXAMPLES/"lines8.ruex", "newlines", [[s] for s in texts], compiler)
    require([r["value"] for r in counts] == [min(255, s.count(10)) for s in texts], counts)
    vectors = [[], [0], [1], [0, 255], [2, 1, 0], [1, 2, 3], [255]*255 + [0]]
    rows = [[xs] for xs in vectors]
    result = compare_file(EXAMPLES/"contains_zero.ruex", "contains_zero", rows, compiler, "contains_zero")
    require([r["value"] for r in result] == [int(0 in xs) for xs in vectors], result)

    colors = list(product((0, 1, 255, 256, 65535), repeat=3)) + [(0, 0, 250)]
    values = compare_file(GRAY, "luma", colors, compiler, "luma")
    for (r,g,b), value in zip(colors, values):
        require(value == {"value": (299*r + 587*g + 114*b + 500)//1000, "output": []}, (r,g,b,value))
    cases = list(ppm.cases())
    program = Program(GRAY.read_text())
    results = compare(program, "main", [[list(case)] for case in cases], source=GRAY, compiler=compiler)
    for case, answer in zip(cases, results):
        ppm.check("Lean", case, ppm.reference(case), (answer["value"], bytes(answer["output"])))
    return {"saturating_counts": len(texts), "contains_zero": len(vectors),
            "colors": len(colors), "ppm": len(cases), "transcript_sha256": digest(encode(results))}


def mutations(work, compiler=None):
    for filename, name, before, after, args, wrong in [
        (EXAMPLES/"contains_zero.ruex", "contains_zero", "== u8(0)", "== u8(1)", [[0]], 0),
        (GRAY, "luma", "sum + u32(500)", "sum + u32(499)", [0,0,250], 28),
    ]:
        source = filename.read_text()
        require(source.count(before) == 1, before)
        changed = work/f"changed-{name}.ruex"
        changed.write_text(source.replace(before, after))
        answer = compare_file(changed, name, [args], compiler)
        require(answer == [{"value": wrong, "output": []}], answer)
        try:
            run_lean(definitions(Program(changed.read_text())), name, [args], law=name)
        except ValueError as error:
            require("entry differs" in str(error), error)
        else:
            raise Different(f"law accepted wrong {name}")
    return 2


def runtime_cases(work, compiler=None):
    # Observable effects before a fault must survive. Neither side of a
    # skipped division, nor the loop body of a reversed range, should run.
    cases = [
        ("u64(u8(255) + u8(1))", "overflow"),
        ("u64(u16(256) * u16(256))", "overflow"),
        ("u64(u32(0) - u32(1))", "overflow"),
        ("u64(u8(u32(256)))", "overflow"),
        ("u64(u16(65536))", "overflow"),
        ("u64(u32(4294967296))", "overflow"),
        ("u64(u8(1) / u8(0))", "division by zero"),
        ("u64(u32(1) % u32(0))", "remainder by zero"),
        ("out.write!(u16(256)); 0", "byte out of range"),
        ('let xs:[u8]="ab"; u64(xs[2])', "out of bounds"),
        ("let mut x:u8=u8(254); for i in 0..2 {x=x+u8(1);} u64(x)", "overflow"),
        ("if true && 1 / 0 == 0 {1} else {0}", "division by zero"),
        ("if false || 1 % 0 == 0 {1} else {0}", "remainder by zero"),
        ("if !(false && 1 / 0 == 0) && (true || 1 % 0 == 0) {7} else {0}", 7),
        ("for i in 8..3 { out.write!(300); } 6", 6),
        ("let mut end:u64=3; for i in 0..end {end=end+1;} end", 6),
        (r'let xs:[u8]="a\n\t"; let mut v:Buffer<bool> =[]; '
         'for i in 0..xs.len() {v.push!(xs[i] < u8(32));} v.count_where(|b| b)', 2),
    ]
    path = work/"runtime.ruex"
    for i, (body, expected) in enumerate(cases):
        path.write_text('fn main!(borrow out:Console)->u64 {out.write!("!"); ' + body + '}')
        got = compare_file(path, "main", [[]], compiler)
        key = "value" if isinstance(expected, int) else "error"
        require(got == [{key: expected, "output": [33]}], (i, got))
    return len(cases)


def negative_cases():
    bad = [
        (["+", ["bool", True], ["bool", False]], "incompatible"),
        (["==", ["cast", "u16", ["number", 1]], ["number", 1]], "incompatible"),
        (["if", ["bool", True], ["number", 1], ["bool", False]], "wrong scalar type"),
        (["if", ["number", 0], ["number", 1], ["number", 2]], "wrong scalar type"),
        (["block", [["let", "x", ["number", 1]], ["assign", "x", ["number", 2]]],
          ["name", "x"]], "immutable"),
        (["block", [["let", "x", ["number", 1]], ["let", "x", ["number", 2]]],
          ["name", "x"]], "duplicate"),
        (["block", [["for", "i", ["number", 0], ["number", 1],
                     ["block", [["assign", "i", ["number", 2]]], ["number", 0]]]],
          ["number", 0]], "immutable"),
        (["block", [["write", None, ["number", 1]]], ["number", 0]], "Console"),
    ]
    for body, reason in bad:
        try:
            run_lean([dict(name="f", params=[], result="u64", body=body)], "f", [[]])
        except ValueError as e:
            require(reason in str(e), e)
        else:
            raise Different(f"Lean accepted an invalid term: {body}")
    for body, fault in [
        ("let mut n:u64 <= 3 = 0; for i in 1..5 {n=i;} n", "invariant"),
        ("for i in 0..18446744073709551615 {} 0", "budget"),
    ]:
        functions = definitions(Program("fn f()->u64 {" + body + "}"))
        try:
            answer = run_lean(functions, "f", [[]])
        except ValueError as e:
            require(fault == "budget" and "evaluation stopped: budget" in str(e), e)
        else:
            require(answer == [{"error": fault, "output": []}], answer)
    return len(bad) + 2


def zero_cases():
    program = Program((EXAMPLES/"contains_zero.ruex").read_text())
    rows = [[list(xs)] for n in range(8) for xs in product((0, 1, 255), repeat=n)]
    rows += [[[1]*19999], [[0]+[255]*19998], [[255]*19998+[0]]]
    answers = run_lean(definitions(program), "contains_zero", rows, law="contains_zero")
    for (xs,), answer in zip(rows, answers):
        require(answer == {"value": int(0 in xs), "output": []}, (xs[:10], answer))
    return len(rows)


def axiom_check():
    subprocess.run(["lake", "env", "leanchecker", "-v", "RueFlow"], check=True,
                   cwd=HERE, stdout=sys.stderr, timeout=240)
    names = ["RueFlow." + m for m in re.findall(r"^theorem (\w+)",
                                               (HERE/"RueFlow/Laws.lean").read_text(), re.M)]
    names += ["RueFlow.Pins.containsZero_ok", "RueFlow.Pins.luma_ok"]
    require(len(names) >= 20, "missing laws")
    names += ["RueFlow.Zero.pinned", "RueFlow.Zero.any_length", "RueFlow.Zero.contains_zero",
              "RueFlow.Zero.progress_step", "RueFlow.Zero.run_loop"]
    names += ["PPM.all_pixels", "PPM.tie_witness", "PPM.gray_identity", "PPM.gray_bounded",
              "PPM.recognized"]
    commands = LUMA.read_text() + "\n" + "".join(f"#print axioms {n}\n" for n in names)
    result = subprocess.run(["lake", "env", "lean", "-DwarningAsError=true", "--stdin"],
                            input=commands, cwd=HERE, text=True, capture_output=True, timeout=90)
    require(result.returncode == 0, (result.stdout, result.stderr))
    for name in names:
        pattern = "'" + re.escape(name) + "' "
        if re.search(pattern + "does not depend on any axioms", result.stdout):
            continue
        match = re.search(pattern + r"depends on axioms: \[([^\]]*)\]", result.stdout)
        require(match and set(match[1].split(", ")) <= {"propext", "Quot.sound", "Classical.choice"},
                f"unexpected axioms for {name}")
    return len(names)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path, help="also compare checked Rue trees, native ELF and assembly")
    cli.add_argument("--all-rgb8", action="store_true", help="test both backends on every 8-bit color")
    args = cli.parse_args()
    if args.all_rgb8 and not args.frontend:
        cli.error("--all-rgb8 needs --frontend")
    build()
    with tempfile.TemporaryDirectory(prefix="audit-flow-") as tmp:
        work = Path(tmp)
        compiler = Compiler(work, args.frontend) if args.frontend else None
        report = dict(spec_sha256=spec_digest(), native=bool(compiler), audited_theorems=axiom_check(),
                      negative_cases=negative_cases(), zero_cases=zero_cases(),
                      examples=check_examples(compiler), mutations=mutations(work, compiler),
                      runtime_cases=runtime_cases(work, compiler), byte_pairs=pair_check(compiler))
        if compiler:
            report["native_ppm"] = ppm.sweep(compiler.frontend, work, all_rgb8=args.all_rgb8)
        print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
