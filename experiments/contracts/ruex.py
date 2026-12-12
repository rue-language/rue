"""Build the experimental Rue frontend and drive the existing native backend."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]


class Compiler:
    def __init__(self, work):
        self.work = Path(work)
        self.env = dict(os.environ, RUE_STD_PATH=str(ROOT / "std"))
        self.host = os.environ.get("RUE") or subprocess.check_output(
            [ROOT / "scripts" / "rue-bin"], text=True
        ).strip()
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
        subprocess.run([self.host, source, "-o", output], env=self.env,
                       check=True, stdout=subprocess.DEVNULL)

    def request(self, mode, source):
        result = subprocess.run([self.frontend, mode, source], text=True,
                                stdout=subprocess.PIPE)
        if result.returncode:
            print(f"{source}:{result.stdout.rstrip()}", file=sys.stderr)
            raise SystemExit(result.returncode)
        return result.stdout

    def build(self, source, output):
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
        if before["no_panic"] and not after["no_panic"]:
            yield f"{name}: dropped no_panic"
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
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="mode", required=True)
    for mode in ("check", "emit", "contracts", "run", "build", "diff"):
        cmd = sub.add_parser(mode)
        cmd.add_argument("source", type=Path)
        if mode == "diff":
            cmd.add_argument("candidate", type=Path)
        if mode == "build":
            cmd.add_argument("-o", required=True, type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="ruex-") as work:
        compiler = Compiler(work)
        if args.mode == "diff":
            issues = list(review(compiler.interface(args.source),
                                 compiler.interface(args.candidate)))
            for issue in issues:
                print(issue)
            if not issues:
                print("No declared contract regressions. Behavior not compared.")
            return 3 if issues else 0
        if args.mode in ("build", "run"):
            output = args.o if args.mode == "build" else Path(work) / "program"
            if output.resolve() == args.source.resolve():
                parser.error("choose an output distinct from the input")
            compiler.build(args.source, output)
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
