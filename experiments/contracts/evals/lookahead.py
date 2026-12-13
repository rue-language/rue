"""Try to falsify accepted cursor proofs on small slices and extreme indices."""
import argparse
from itertools import product
from pathlib import Path
import random
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
from oracle import Execution, MAX, Program, Slice
from ruex import Compiler


def programs():
    rng = random.Random(25565)
    operators = ("<", ">", "<=", ">=", "==", "!=")
    constants = (0, 1, 2, 3, MAX - 1, MAX)
    flags = (True, False)
    for op, bound, delta, flip, negate, alias, cursor in product(
            operators, constants, constants, flags, flags, flags, ("i", "ys.len()")):
        remaining = f"xs.len() - {cursor}"
        bindings = f"let r = {remaining}; let s = r; let v = s;" if alias else ""
        room = "v" if alias else remaining
        guard = f"{bound} {op} {room}" if flip else f"{room} {op} {bound}"
        for access in ("xs", "ys", ""):
            step = f"{cursor} + {delta}" if rng.randrange(2) else f"{delta} + {cursor}"
            use = f"{access}[{step}]" if access else step
            yes, no = ("9", use) if negate else (use, "9")
            yield f"""fn f(borrow xs:[u64], borrow ys:[u64], i:u64)->u64 no_panic {{
    if {cursor} <= xs.len() {{
        {bindings}
        if {guard} {{ {yes} }} else {{ {no} }}
    }} else {{ 0 }}
}}"""


def evaluate(frontend, path):
    slices = [Slice("u64", tuple(range(n))) for n in range(5)]
    inputs = list(product(slices, slices, (0, 1, 2, 3, 4, MAX - 1, MAX)))
    checked = accepted = calls = 0
    for source in programs():
        checked += 1
        path.write_text(source, encoding="utf-8")
        result = subprocess.run([frontend, "check", path], capture_output=True, timeout=5)
        if result.returncode == 1 and (b"no_panic" in result.stdout or result.stdout.startswith(
                (b"error 400 ", b"error 401 ", b"error 403 "))):
            continue
        if result.returncode:
            raise RuntimeError((source, result.stdout, result.stderr))
        accepted += 1
        program = Program(source)
        for args in inputs:
            try:
                program.call("f", args, Execution(None, None))
            except Exception:
                print(source, args, file=sys.stderr)
                raise
            calls += 1
    if accepted == 0:
        raise RuntimeError("no accepted programs to test")
    print(f"{checked} checked, {accepted} accepted, {calls} interpreted calls without a trap")


if __name__ == "__main__":
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("--frontend", type=Path)
    args = cli.parse_args()
    with tempfile.TemporaryDirectory() as work:
        evaluate(Compiler(work, args.frontend).frontend, Path(work) / "lookahead.ruex")
