"""Run the language-design experiment from experiments/contracts with python3 -m design."""

import argparse
import json
import subprocess
import sys
import tempfile
from pathlib import Path

from . import bridge
from .compiler import Error, Workspace


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=["check", "plan", "build", "run", "verify", "explain"])
    parser.add_argument("files", type=Path, nargs="+", help="modules in dependency order")
    parser.add_argument("--provide", action="append", default=[], metavar="CAP=FUNCTION")
    parser.add_argument(
        "--implicit", action="store_true", help="run the alternative transfer syntax"
    )
    parser.add_argument(
        "--lean",
        action="store_true",
        help="also derive and check plan obligations in Lean and compare run traces",
    )
    parser.add_argument(
        "--against", type=Path, help="independent Rue stream specification for verify"
    )
    parser.add_argument("-o", type=Path, help="executable for build")
    args = parser.parse_intermixed_args()
    if (args.command == "build") != bool(args.o) or (args.command == "verify") != bool(
        args.against
    ):
        parser.error("use -o only and always with build, --against only and always with verify")
    providers = {}
    for assignment in args.provide:
        cap, _, target = assignment.partition("=")
        if not cap or not target or cap in providers:
            parser.error("provide each binding once as CAP=FUNCTION")
        providers[cap] = target
    ws = Workspace(explicit=not args.implicit, providers=providers)
    pair = ws.files(args.files)
    plan, policy = pair
    if args.command == "verify":
        answer = bridge.verify(pair, args.against)
        print(json.dumps(answer, indent=2))
        return 0 if answer["status"] == "equal" else 1
    if args.command == "explain":
        print(json.dumps(bridge.validate(pair), indent=2))
        return 0
    if args.lean:
        report = bridge.validate(pair)
    if args.command == "check":
        print(
            json.dumps(
                {
                    "interfaces": ws.interfaces,
                    "lean": args.lean,
                    "obligations": len((report if args.lean else policy)["obligations"]),
                },
                indent=2,
            )
        )
    elif args.command == "plan":
        print(json.dumps({"program": plan, "policy": policy}, indent=2))
    elif args.command == "build":
        bridge.native_build(plan, args.o)
    elif args.command == "run":
        data = (
            sys.stdin.buffer.read()
            if any(f["name"] == "main" and f["params"] for f in plan["functions"])
            else b""
        )
        with tempfile.TemporaryDirectory() as tmp:
            exe = Path(tmp) / "app"
            bridge.native_build(plan, exe)
            trace = bridge.native_run(exe, data)
        if args.lean:
            (expected,) = bridge.model(plan, [data])
            if expected != trace:
                raise Error(f"native trace {trace} differs from model {expected}")
        for n in trace.pop("output"):
            print(n)
        print(json.dumps(trace), file=sys.stderr)
        if trace["trap"]:
            return 101
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (Error, OSError, RecursionError, subprocess.SubprocessError) as exc:
        sys.exit(str(exc))
