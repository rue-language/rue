"""Small compiler scaling probes, independent of the ADR-0071 build metric."""
import argparse
import json
from pathlib import Path
import platform
import shutil
import statistics
import subprocess
import tempfile
import time

from ruex import Compiler


def workload(n):
    return "".join(
        f"fn ratio{i}(x:u64,d:u64)->u64 no_panic requires x <= 100 "
        "ensures result <= 100 { if d == 0 { return 0; } x / d }\n"
        for i in range(n)
    )


def measure(operation):
    operation()
    samples = []
    for _ in range(11):
        start = time.perf_counter_ns()
        operation()
        samples.append((time.perf_counter_ns() - start) / 1e6)
    return summarize(samples)


def summarize(samples):
    median = statistics.median(samples)
    mad = statistics.median(abs(t - median) for t in samples)
    return f"{median:8.2f} ± {mad:5.2f}"


def generic_workload(distinct):
    # Hold source length, number of calls, and aggregate widths constant.
    # Vary only which of the declared nominal types appears at each call.
    records = "".join(f"struct R{i:02d} {{ x:u64, y:u64 }}\n" for i in range(64))
    helper = ("fn select<T>(n:u64, a:T, b:T)->T no_panic "
              "{ if n == 0 { a } else { b } }\n")
    callers = "".join(
        f"fn site{i:02d}()->u64 no_panic {{ select(1, R{i%distinct:02d} {{ x:1, y:2 }}, "
        f"R{i%distinct:02d} {{ x:42, y:7 }}).x }}\n" for i in range(64))
    return records + helper + callers + "fn main()->u64 no_panic { site63() }\n"


def generic_cost(compiler, source):
    compiler.require_x64()
    print("64 records and 64 callers, median ± MAD in ms, 11 fresh runs after one warmup")
    print("instances    bytes       check          through asm    .text B")
    obj = source.with_suffix(".o")
    for n in [1, 8, 32, 64]:
        source.write_text(generic_workload(n), encoding="utf-8")
        rows = [json.loads(s) for s in compiler.request("instances", source).splitlines()]
        if sum(row["function"] == "select" for row in rows) != n:
            raise RuntimeError("unexpected number of specializations")
        check = measure(lambda: compiler.request("check", source))
        asm = measure(lambda: compiler.request("asm", source))
        subprocess.run(["cc", "-c", "-x", "assembler", "-", "-o", obj],
                       input=compiler.request("asm", source), text=True, check=True)
        sections = subprocess.check_output(["size", "-A", obj], text=True)
        size = next(line.split()[1] for line in sections.splitlines() if line.startswith(".text "))
        print(f"{n:9d} {source.stat().st_size:8d} {check} {asm} {int(size):8d}")


def selfhost_cost(compiler, work):
    from selfhost import bootstrap, compile_source, emit

    report = bootstrap(compiler, work)
    path = work / "compiler.ruex"
    source = path.read_bytes()
    output = work / "measured"
    stage = work / "stage3"
    print(f"Compiler source {len(source)} bytes, generated C {report['c_bytes']} bytes")
    print("Fresh process, median ± MAD in ms, 11 samples after one warmup")
    print("Rue check        ", measure(lambda: compiler.request("check", path)))
    print("Rue x64 build    ", measure(lambda: compiler.build(path, output, "x64")))
    if emit(output, source) != (work / "stage2.c").read_bytes():
        raise RuntimeError("native seed produced different C during measurement")
    print("Stage 1 emit C   ", measure(lambda: emit(output, source)))
    print("Stage 3 emit C   ", measure(lambda: emit(stage, source)))
    print("Stage 3 + cc     ", measure(lambda: compile_source(stage, source, output)))
    if output.read_bytes() != stage.read_bytes():
        raise RuntimeError("measured compiler failed to reproduce itself")


def buffer_cost(compiler, work):
    """Separate token retention cost from delimiter matching and declaration parsing."""
    from native import sources

    compiler.require_x64()
    path = work / "outline.ruex"
    path.write_bytes(sources())
    binary = work / "outline"
    print("Fresh process, median ± MAD in ms, 11 samples after one warmup")
    print(f"Outline tool source: {path.stat().st_size} bytes")
    print("Check            ", measure(lambda: compiler.request("check", path)))
    print("Build x64        ", measure(lambda: compiler.build(path, binary, backend="x64")))

    # These two programs use exactly the same token recognizer. Counting
    # without retaining spans is the lower bound for a streaming consumer.
    count = b"""
fn count(borrow s:[u64], i:u64, n:u64)->u64 {
    match lex_token(borrow s, i) {
        Lexeme.End => { n },
        Lexeme.Skip(next) => { count(borrow s, next, n) },
        Lexeme.Emit(token) => { count(borrow s, token.end, n + 1) },
        Lexeme.InvalidByte(at) => { 0 },
        Lexeme.InvalidEscape(at) => { 0 },
        Lexeme.Unterminated(at) => { 0 }
    }
}
fn main!(borrow out:Console, borrow s:[u64])->u64 {
    out.print!(count(borrow s, 0, 0));
    0
}
"""
    retain = b"""
fn main!(borrow out:Console, borrow s:[u64])->u64 {
    let mut tokens: Buffer<Token> = [];
    let status = tokenize!(borrow s, inout tokens);
    out.print!(tokens.len());
    match status {
        Lex.Done => { 0 },
        Lex.InvalidByte(at) => { 1 },
        Lex.InvalidEscape(at) => { 1 },
        Lex.Unterminated(at) => { 1 }
    }
}
"""
    for name, driver in (("count", count), ("retain", retain)):
        source = work / (name + ".ruex")
        source.write_bytes(sources(("scan",)) + driver)
        compiler.build(source, work / name, backend="x64")
    for data in (path.read_bytes(), workload(10000).encode()):
        def run(name):
            return subprocess.check_output([work / name], input=data, timeout=15)
        tokens = int(run("count"))
        if not tokens or int(run("retain")) != tokens:
            raise RuntimeError("scanner counts disagree")
        print(f"Input {len(data)} bytes, {tokens} tokens")
        for name in ("count", "retain", "outline"):
            print(f"{name:17}", measure(lambda: run(name)))


def spec_cost(compiler, work):
    """Separate type checking and code generation from explicit enumeration."""
    from evidence import run
    from ruex import HERE

    compiler.require_x64()
    print("Check and build, median ± MAD in ms, 11 samples after one warmup")
    for example in ("seconds", "lines"):
        source = HERE / "samples" / (example + ".ruex")
        code = work / "plain.ruex"
        end = json.loads(compiler.request("specs", source))["production_end"]
        code.write_bytes(source.read_bytes()[:end])
        if compiler.request("asm", code) != compiler.request("asm", source):
            raise RuntimeError("reference affected assembly")
        print(example)
        for label, path in (("plain", code), ("annotated", source)):
            check = measure(lambda: compiler.request("check", path))
            build = measure(lambda: compiler.build(path, work / "bin", "x64"))
            print(f"{label:10} check {check}    build {build}")
        start = time.perf_counter()
        report = run(compiler, source)
        elapsed = time.perf_counter() - start
        if report["status"] != "equal":
            raise RuntimeError(report)
        print(f"One explicit verification, {report['cases']} inputs in {elapsed:.2f} s")


def native_cost(compiler, work):
    """Compare a checked native self-build and both paths on the older core."""
    import rebuild
    import selfhost
    from ruex import HERE

    out = work / "native"
    full = rebuild.build(compiler, out)
    stage = out / "stage3"
    current = Compiler(work, stage)
    path = out / "compiler.ruex"
    source = path.read_bytes()
    binary = work / "measured"
    obj = out / "adapter.o"

    def compile_native(program, adapter):
        asm = rebuild.translate(stage, program)
        rebuild.link(asm, adapter, binary)

    print("Native bootstrap, median ± MAD in ms, 11 fresh runs after a warmup")
    print(f"{len(source)} bytes, {full['functions']} functions, {full['assembly_bytes']} assembly bytes")
    print("Seed check                  ", measure(lambda: compiler.request("check", path)))
    print("Seed through assembly       ", measure(lambda: compiler.request("asm", path)))
    print("Stage 3 check               ", measure(lambda: current.request("check", path)))
    print("Stage 3 through assembly    ", measure(lambda: rebuild.translate(stage, source)))
    print("Stage 3 through linking     ", measure(lambda: compile_native(source, obj)))
    if binary.read_bytes() != stage.read_bytes():
        raise RuntimeError("measured self-build differs from stage 3")

    def fresh():
        rebuild.adapter(obj)
        compile_native(source, obj)

    print("Including rebuilding adapter", measure(fresh))
    core = work / "core"
    selfhost.bootstrap(current, core)
    small = (core / "compiler.ruex").read_bytes()
    generated = (core / "stage3.c").read_bytes()
    print(f"Same {len(small)}-byte bootstrap subset on two paths")
    print("C path through linking      ",
          measure(lambda: selfhost.compile_source(core / "stage3", small, binary)))
    if binary.read_bytes() != (core / "stage3").read_bytes():
        raise RuntimeError("measured C self-build changed")
    stream = work / "stream.o"
    subprocess.run(["cc", "-c", "-O2", HERE / "stream.c", "-o", stream], check=True)
    print("Native through linking      ", measure(lambda: compile_native(small, stream)))
    if rebuild.translate(binary, small) != generated:
        raise RuntimeError("native-built core produced different C")
    print("Native with stream.c rebuild", measure(lambda: current.build(core / "compiler.ruex", binary, "x64")))


def object_cost(compiler, work):
    """Hold the translating compiler, input file and cached file adapter fixed."""
    import rebuild

    out = work / "native"
    full = rebuild.build(compiler, out, objects=True)
    current = Compiler(work, out / "stage3")
    path = out / "compiler.ruex"
    adapter = out / "adapter.o"
    binary = work / "measured"
    obj = work / "compiler.o"

    def assembly():
        return subprocess.check_output([current.frontend, "asm", path], timeout=30)

    def assemble():
        rebuild.link(assembly(), adapter, binary)

    def direct():
        obj.write_bytes(current.object_bytes(path))
        rebuild.link_object(obj, adapter, binary)

    def fresh():
        rebuild.adapter(adapter)
        direct()

    asm = assembly()
    reference = (out / "stage3.o").read_bytes()
    print(f"{full['source_bytes']} bytes, {full['functions']} functions, "
          f"{len(asm)} assembly bytes, {len(reference)} object bytes")
    print("Same stage 3, median ± MAD in ms, 11 runs per path after one warmup")
    print("Check only                  ", measure(lambda: current.request("check", path)))
    print("Through assembly            ", measure(assembly))
    print("Through ELF object          ", measure(lambda: current.object_bytes(path)))
    print("Assemble and link cached asm", measure(lambda: rebuild.link(asm, adapter, binary)))
    print("Link cached ELF object      ",
          measure(lambda: rebuild.link_object(out / "stage3.o", adapter, binary)))
    # Alternate the order to reduce bias from changes in system load.
    # Check output identity outside the measured interval.
    samples = {"assembly": [], "object": []}
    products = {"object": current.frontend.read_bytes()}
    order = [("assembly", assemble), ("object", direct)]
    for i in range(12):
        for kind, build in order:
            start = time.perf_counter_ns()
            build()
            elapsed = (time.perf_counter_ns() - start) / 1e6
            if i:
                samples[kind].append(elapsed)
            result = binary.read_bytes()
            if products.setdefault(kind, result) != result:
                raise RuntimeError(f"{kind} build changed between iterations")
        order.reverse()
    print("Self-build via assembly     ", summarize(samples["assembly"]))
    print("Self-build via ELF object   ", summarize(samples["object"]))
    binary.write_bytes(products["assembly"])
    if Compiler(work, binary).object_bytes(path) != reference:
        raise RuntimeError("assembly-built compiler emitted a different object")
    print("ELF with adapter rebuild    ", measure(fresh))
    if binary.read_bytes() != current.frontend.read_bytes() or obj.read_bytes() != reference:
        raise RuntimeError("measured compiler failed to reproduce itself")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--buffers", action="store_true", help="compare streaming and retained tokens")
    mode.add_argument("--specs", action="store_true", help="measure compiling and running embedded specs")
    mode.add_argument("--object", action="store_true", help="compare ELF and assembly self-builds")
    mode.add_argument("--native", action="store_true", help="time native self-hosting against the C path")
    mode.add_argument("--selfhost", action="store_true", help="time the compiler rebuilding itself")
    mode.add_argument("--generics", action="store_true",
                        help="measure generic instantiation with x64 cc and GNU size")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as temp:
        compiler = Compiler(temp, args.frontend)
        source = Path(temp) / "scale.ruex"
        if args.buffers:
            return buffer_cost(compiler, Path(temp))
        if args.specs:
            return spec_cost(compiler, Path(temp))
        if args.object:
            return object_cost(compiler, Path(temp))
        if args.native:
            return native_cost(compiler, Path(temp))
        if args.selfhost:
            return selfhost_cost(compiler, Path(temp))
        if args.generics:
            return generic_cost(compiler, source)
        binary = Path(temp) / "scale"
        x64 = platform.system() == "Linux" and platform.machine() == "x86_64" and shutil.which("cc")
        print("Fresh process, median ± MAD in ms, 11 samples after one warmup")
        print("functions  library B   check library    x64 build with main")
        for n in [1, 100, 1000]:
            library = workload(n)
            source.write_text(library, encoding="utf-8")
            check = measure(lambda: compiler.request("check", source))
            build = "unavailable"
            if x64:
                source.write_text(library + "fn main()->u64 no_panic { ratio0(84,2) }\n",
                                  encoding="utf-8")
                build = measure(lambda: compiler.build(source, binary, backend="x64"))
                if subprocess.check_output([binary], text=True) != "42\n":
                    raise RuntimeError("benchmark program returned the wrong answer")
            print(f"{n:9d} {len(library):10d} {check} {build}")


if __name__ == "__main__":
    main()
