"""Render an acyclic collection of already proved word plans for Linux x86-64.

The root checks its external inputs. Each internal call relies on the caller's
proof of the target's precondition. This renderer checks the graph and stack
shapes independently, but the machine code remains outside the proof.
"""
from pathlib import Path
import re
import sys

if __package__ and "." in __package__:
    from .. import word_x64
else:
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))
    import word_x64


# At most one chain of 64 active frames. Each stack-growing instruction
# occupies at least nine bytes, so even with 64 copied parameters and one
# return address per frame, 4096-byte bodies use less than 256 KiB in total.
MAX_UNITS = 64
MAX_OPERATIONS = 1_000_000


class _LinkedBody(word_x64._Body):
    def __init__(self, unit, root, earlier):
        self.entry = unit["id"] == root
        self.prefix = f"{unit['id']}_"
        self.arity = len(unit["requires"])
        self.earlier = earlier
        super().__init__(unit["plan"], self.arity)
        del self.earlier
        if self.cost > MAX_OPERATIONS:
            raise ValueError("linked plan exceeds operation budget")

    def frame(self, arity):
        if self.entry:
            return super().frame(arity)
        # Private integer-only convention. The caller pushes arguments
        # left to right. At entry the return address occupies height 0,
        # the last parameter is at -1 and the first is at -arity.
        return 0, tuple(range(-arity, 0))

    def call(self, pos, available):
        target = self.read(8)
        arity = self.read(8)
        callee = self.earlier.get(target)
        if callee is None:
            raise ValueError(f"target {target} must precede its caller at plan byte {pos}")
        if arity != callee.arity or arity > available:
            raise ValueError(f"wrong argument count at plan byte {pos}")
        # Charge each occurrence, including calls in both arms, without
        # expanding shared callees into copies of their instructions.
        self.cost += callee.cost
        self.sites.append({"op": "call", "offset": pos, "target": target, "arity": arity})
        self.lines.extend([f"# plan {pos}: call {target} ({arity})", f"call .Lunit_{target}"])
        if arity:
            self.lines.append(f"addq ${8*arity}, %rsp")
        self.lines.append("pushq %rax")
        return arity


def _bodies(units, root):
    if type(root) is not int or not 0 <= root <= word_x64.MAX:
        raise ValueError("expected a u64 root identifier")
    if type(units) is not list or not 1 <= len(units) <= MAX_UNITS:
        raise ValueError(f"expected 1 to {MAX_UNITS} units")
    bodies, names, targets = {}, set(), set()
    for unit in units:
        fields = {"id", "function", "requires", "ensures", "plan"}
        if type(unit) is not dict or not fields <= unit.keys():
            raise ValueError("incomplete unit")
        key, name = unit["id"], unit["function"]
        if type(key) is not int or not 0 <= key <= word_x64.MAX or key in bodies:
            raise ValueError("invalid or duplicate unit identifier")
        if type(name) is not str or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name) or name in names:
            raise ValueError("invalid or duplicate function name")
        names.add(name)
        word_x64._check_ranges(unit["requires"])
        word_x64._check_ranges([unit["ensures"]])
        body = _LinkedBody(unit, root, bodies)
        bodies[key] = body
        targets.update(site["target"] for site in body.sites if site["op"] == "call")
    if units[-1]["id"] != root:
        raise ValueError("the root must be last")
    # In dependency order, each non-root needs a caller later in the list.
    # Following those edges must end at the root.
    if targets != bodies.keys() - {root}:
        raise ValueError("unreachable unit")
    return bodies


def sites(units: list, root: int) -> dict:
    """Map each unit identifier to its static arithmetic and call sites."""
    return {key: body.sites for key, body in _bodies(units, root).items()}


def assembly(units: list, root: int) -> str:
    """Emit the public rue_checked wrapper and one local body per helper."""
    bodies = _bodies(units, root)
    entry = bodies.pop(root)
    helpers = []
    for key, body in bodies.items():
        # Helpers use only caller-saved scratch registers and keep %r8
        # (the wrapper's output pointer) live throughout nested calls.
        helpers.extend([f".Lunit_{key}:", *body.lines, "popq %rax", "ret"])
    return word_x64._wrapper(units[-1]["requires"], [f".Lunit_{root}:", *entry.lines], helpers)
