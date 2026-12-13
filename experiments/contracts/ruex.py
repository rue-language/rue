"""Build the experimental Rue frontend and select a backend."""
import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


class Compiler:
    def __init__(self, work, frontend=None, *, verification_backend="x64"):
        self.verification_backend = verification_backend
        self.work = Path(work)
        self.env = dict(os.environ, RUE_STD_PATH=str(ROOT / "std"))
        self.host = os.environ.get("RUE")
        if frontend is not None:
            self.frontend = Path(frontend).resolve()
            return
        self.frontend = self.work / "contracts"
        # Stage one import tree because Rue confines imports to the root
        # module's directory. The lexer stays owned by the ruelex example.
        lexer = self.work / "ruelex"
        lexer.mkdir()
        for name in ("lex", "token", "interner", "fmtutil"):
            shutil.copyfile(ROOT / "examples/ruelex" / (name + ".rue"), lexer / (name + ".rue"))
        for source in HERE.glob("*.rue"):
            shutil.copyfile(source, self.work / source.name)
        self.native(self.work / "main.rue", self.frontend)

    def native(self, source, output):
        if not self.host:
            self.host = subprocess.check_output([ROOT / "scripts" / "rue-bin"], text=True).strip()
        subprocess.run([self.host, source, "-o", output], env=self.env,
                       check=True, stdout=subprocess.DEVNULL)

    def request(self, mode, source, *args):
        result = subprocess.run([self.frontend, mode, source, *args], text=True,
                                stdout=subprocess.PIPE)
        if result.returncode:
            print(f"{source}:{result.stdout.rstrip()}", file=sys.stderr)
            raise SystemExit(result.returncode)
        return result.stdout

    def object_bytes(self, source, *export):
        self.require_x64()
        command = "export-obj" if export else "obj"
        run = subprocess.run([self.frontend, command, source, *export], capture_output=True,
                             timeout=30)
        if run.returncode or not run.stdout.startswith(b"\x7fELF"):
            reason = (run.stderr or run.stdout)[:600].decode(errors="replace").strip()
            raise SystemExit(f"{source}: {reason or 'expected an ELF object from a native frontend'}")
        return run.stdout

    def link_harness(self, source, output, options, *export):
        """Use the verification backend for either a scalar or stream sweep."""
        if self.verification_backend == "obj":
            obj = output.with_suffix(".o")
            obj.write_bytes(self.object_bytes(source, *export))
            subprocess.run(["cc", *options, obj, "-o", output], check=True)
        elif self.verification_backend == "x64":
            asm = self.request("export" if export else "asm", source, *export)
            subprocess.run(["cc", *options, "-x", "assembler", "-", "-o", output],
                           input=asm, text=True, check=True)
        else:
            raise ValueError(f"unknown verification backend: {self.verification_backend}")

    @staticmethod
    def require_x64():
        if sys.platform != "linux" or platform.machine() != "x86_64":
            raise SystemExit("x64 requires x86-64 Linux")

    def build(self, source, output, backend="host"):
        if backend == "obj":
            with tempfile.TemporaryDirectory(dir=self.work) as temp:
                obj = Path(temp) / "program.o"
                obj.write_bytes(self.object_bytes(source))
                # Discover the actual exported symbol, independent of how
                # the compiler chooses to lay out the ELF string table.
                names = subprocess.check_output(["nm", "-g", "--defined-only", "-P", obj])
                stream = any(row.split()[:1] == [b"rue_stream"] for row in names.splitlines())
                adapter = [HERE / "stream.c"] if stream else []
                subprocess.run(["cc", obj, *adapter, "-o", output], check=True)
            return
        if backend == "x64":
            self.require_x64()
            asm = self.request("asm", source)
            command = ["cc", "-x", "assembler", "-"]
            if ".globl rue_stream" in asm.splitlines():
                command += ["-x", "c", HERE / "stream.c"]
            subprocess.run([*command, "-o", output], input=asm, text=True, check=True)
            return
        if backend != "host":
            raise ValueError(f"unknown backend: {backend}")
        lowered = self.work / "lowered.rue"
        lowered.write_text(self.request("emit", source), encoding="utf-8")
        self.native(lowered, output)

    def interface(self, source):
        lines = self.request("contracts", source).splitlines()
        return {f["function"]: f for f in map(json.loads, lines)}


def contained(a, b):
    return b[0] <= a[0] and a[1] <= b[1]


def review(old, new):
    """Yield potential breaks to callers. Compare guarantees, never bodies."""
    for name, before in sorted(old.items()):
        if name not in new:
            yield f"{name}: removed function"
            continue
        after = new[name]
        if before.get("has_spec"):
            if not after.get("has_spec"):
                yield f"{name}: removed executable specification"
            elif before.get("spec_sha256") != after.get("spec_sha256"):
                yield f"{name}: changed executable specification or domain"
        if before.get("types") != after.get("types"):
            yield f"{name}: changed value types or field bounds"
        if before.get("capabilities", []) != after.get("capabilities", []):
            yield f"{name}: changed capability parameters"
        for effect in sorted(set(after.get("effects", [])) - set(before.get("effects", []))):
            yield f"{name}: added effect {effect}"
        if before.get("effects") and not after.get("effects"):
            yield f"{name}: call no longer accepts '!'"
        if before["no_panic"] and not after["no_panic"]:
            yield f"{name}: dropped no_panic"
        length_bound = before.get("result_le_length_of")
        if length_bound is not None and after.get("result_le_length_of") != length_bound:
            yield f"{name}: dropped result bound by length of argument {length_bound + 1}"
        if not contained(after["ensures"], before["ensures"]):
            yield f"{name}: weaker result guarantee"
        params, changed = before["requires"], after["requires"]
        if len(params) != len(changed):
            yield f"{name}: changed arity"
        else:
            for i, (a, b) in enumerate(zip(params, changed), start=1):
                if not contained(a, b):
                    yield f"{name}: argument {i} rejects previously allowed values"


def main():
    native_platform = sys.platform == "linux" and platform.machine() == "x86_64"
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--frontend", type=Path, help="use an existing Rue experiment executable")
    sub = parser.add_subparsers(dest="mode", required=True)
    sub.add_parser("bootstrap").add_argument("-o", required=True, type=Path)
    verify = sub.add_parser("verify", help="run embedded specs or compare with a separate specification")
    verify.add_argument("source", type=Path)
    verify.add_argument("--against", type=Path)
    verify.add_argument("--function")
    verify.add_argument("--expect-spec", help="require this reviewed spec_set_sha256 for embedded specs")
    verify.add_argument("--oracle", action="store_true",
                        help="also replay both functions through the independent interpreter")
    streams = sub.add_parser("verify-stream", help="compare exit status and stdout on bounded byte strings")
    streams.set_defaults(function="main")
    streams.add_argument("source", type=Path)
    streams.add_argument("--against", type=Path, required=True)
    streams.add_argument("--alphabet-hex", type=bytes.fromhex, required=True, help="distinct bytes in hex")
    streams.add_argument("--max-length", type=int, required=True)
    for cmd in (verify, streams):
        cmd.add_argument("--backend", choices=["x64", "obj"], default="x64")
    for mode in ("obj", "flow", "data", "layout", "check", "specs", "emit", "asm", "instances", "contracts", "run", "build", "diff"):
        cmd = sub.add_parser(mode)
        cmd.add_argument("source", type=Path)
        if mode == "diff":
            cmd.add_argument("candidate", type=Path)
        if mode in ("build", "run"):
            cmd.add_argument("--backend", choices=["host", "x64", "obj"],
                             help="default on x86-64 Linux is obj, or x64 with --frontend. "
                                  "Other systems default to the host seed.")
        if mode == "build":
            cmd.add_argument("-o", required=True, type=Path)
    args = parser.parse_args()
    if args.mode in ("build", "run") and args.backend is None:
        # A user-supplied frontend may be the original seed. Both the seed
        # and the self-hosted compiler understand the assembly interface.
        args.backend = ("x64" if args.frontend else "obj") if native_platform else "host"
    if args.mode == "verify":
        if bool(args.function) != bool(args.against):
            parser.error("use --function and --against together")
        if args.against and args.expect_spec is not None:
            parser.error("--expect-spec only applies to embedded specifications")
    with tempfile.TemporaryDirectory(prefix="ruex-") as work:
        if args.mode == "bootstrap" and args.frontend:
            parser.error("bootstrap always builds from source")
        compiler = Compiler(work, args.frontend)
        backend = getattr(args, "backend", None)
        native = native_platform and args.mode not in ("bootstrap", "emit") and backend != "host"
        if not args.frontend and (native or args.mode in ("obj", "flow", "data", "layout") or backend == "obj"):
            # The original Rue seed emits assembly. Bootstrap the native
            # compiler on demand unless a previous one was supplied.
            from rebuild import build
            report = build(compiler, Path(work) / "native", objects=True)
            compiler = Compiler(work, report["compiler"])
        if args.mode == "obj":
            sys.stdout.buffer.write(compiler.object_bytes(args.source))
            return 0
        if args.mode == "bootstrap":
            shutil.copy2(compiler.frontend, args.o)
            return 0
        if args.mode in ("verify", "verify-stream"):
            compiler.verification_backend = args.backend
            from verify import compare, Inconclusive
            try:
                if args.mode == "verify-stream":
                    from verify_stream import compare_streams
                    report = compare_streams(compiler, args.source, args.against,
                                             args.alphabet_hex, args.max_length)
                elif args.against is None:
                    from evidence import run
                    report = run(compiler, args.source, args.expect_spec)
                else:
                    report = compare(compiler, args.source, args.against, args.function, oracle=args.oracle)
            except Inconclusive as error:
                report = {"function": args.function, "status": "inconclusive", "reason": str(error)}
            print(json.dumps(report))
            return {"equal": 0, "different": 3, "inconclusive": 2}[report["status"]]
        if args.mode == "diff":
            from evidence import inspect
            from verify import Inconclusive
            try:
                issues = list(review(inspect(compiler, args.source), inspect(compiler, args.candidate)))
            except (Inconclusive, OSError, ValueError) as error:
                print(error, file=sys.stderr)
                return 2
            for issue in issues:
                print(issue)
            if not issues:
                print("No declared contract regressions. Behavior not compared.")
            return 3 if issues else 0
        if args.mode in ("build", "run"):
            output = args.o if args.mode == "build" else Path(work) / "program"
            if output.resolve() == args.source.resolve():
                parser.error("choose an output distinct from the input")
            compiler.build(args.source, output, backend=args.backend)
            if args.mode == "run":
                return subprocess.run([output]).returncode
        else:
            sys.stdout.write(compiler.request(args.mode, args.source))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except subprocess.CalledProcessError as error:
        sys.exit(error.returncode)
