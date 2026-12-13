"""Translate an already certified word plan to Linux x86-64.

Only the Lean proof justifies omitting arithmetic checks. This independent
renderer checks structure and generates a checked entry point for C callers.
The assembly and ABI are outside the proof.
"""

MAX = (1 << 64) - 1
MAX_PLAN_BYTES = 4096
MAX_BRANCH_DEPTH = 128
ARITHMETIC = {16: "+", 17: "-", 18: "*", 19: "/", 20: "%"}
FALSE_JUMP = {32: "jne", 33: "je", 34: "jae", 35: "ja", 36: "jbe", 37: "jb"}


class _Body:
    prefix = ""

    def frame(self, arity):
        # Slot zero starts at the top of the parameter snapshot.
        return arity, tuple(range(arity, 0, -1))

    def call(self, pos, available):
        # The scalar format cannot call another body.
        raise ValueError(f"invalid opcode 5 at plan byte {pos}")

    def __init__(self, plan, arity):
        if type(plan) is not bytes or not 1 <= len(plan) <= MAX_PLAN_BYTES:
            raise ValueError(f"expected 1 to {MAX_PLAN_BYTES} plan bytes")
        self.plan = plan
        self.cursor = 0
        self.lines = []
        self.sites = []
        self.cost = 0
        self.block(*self.frame(arity), 0)
        if self.cursor != len(plan):
            raise ValueError(f"trailing data at plan byte {self.cursor}")

    def read(self, width):
        end = self.cursor + width
        if end > len(self.plan):
            raise ValueError(f"truncated plan at byte {self.cursor}")
        value = int.from_bytes(self.plan[self.cursor:end], "little")
        self.cursor = end
        return value

    def block(self, base, slots, nesting):
        """A block preserves its caller's stack and puts one result above it.

        Each slot is the height when that value was pushed. Enter keeps
        the binding on the same stack and leave replaces it with the result.
        Nothing may consume a binding or an operand below this block.
        """
        if nesting > MAX_BRANCH_DEPTH:
            raise ValueError("plan exceeds branch nesting limit")
        height = base
        inherited = len(slots)
        emit = self.lines.extend
        while True:
            pos = self.cursor
            op = self.read(1)
            self.cost += 1
            available = height - (slots[0] if len(slots) > inherited else base)
            if op == 0:
                if height != base + 1 or len(slots) != inherited:
                    raise ValueError(f"unbalanced block at plan byte {pos}")
                return
            if op == 1:
                literal = self.read(8)
                emit([f"# plan {pos}: push {literal}", f"movabsq ${literal}, %rax", "pushq %rax"])
                height += 1
            elif op == 2:
                slot = self.read(8)
                if slot >= len(slots):
                    raise ValueError(f"unknown slot at plan byte {pos}")
                offset = 8 * (height - slots[slot])
                emit([f"# plan {pos}: load {slot}", f"pushq {offset}(%rsp)"])
                height += 1
            elif op == 3:
                if not available:
                    raise ValueError(f"missing initializer at plan byte {pos}")
                emit([f"# plan {pos}: enter"])
                slots = (height,) + slots
            elif op == 4:
                if len(slots) == inherited or available != 1:
                    raise ValueError(f"unbalanced leave at plan byte {pos}")
                emit([f"# plan {pos}: leave", "popq %rax", "movq %rax, (%rsp)"])
                slots = slots[1:]
                height -= 1
            elif op == 5:
                height += 1 - self.call(pos, available)
            elif op in ARITHMETIC or op in FALSE_JUMP:
                if available < 2:
                    raise ValueError(f"missing operand at plan byte {pos}")
                mnemonic = ARITHMETIC.get(op, "branch")
                emit([f"# plan {pos}: {mnemonic}", "popq %rcx", "popq %rax"])
                height -= 2
                if op in ARITHMETIC:
                    self.sites.append({"offset": pos, "op": mnemonic})
                    if op == 16:
                        emit(["addq %rcx, %rax"])
                    elif op == 17:
                        emit(["subq %rcx, %rax"])
                    elif op == 18:
                        emit(["mulq %rcx"])
                    else:
                        emit(["xorl %edx, %edx", "divq %rcx"])
                    emit(["pushq %rdx" if op == 20 else "pushq %rax"])
                else:
                    label = f"{self.prefix}{pos}"
                    emit(["cmpq %rcx, %rax", f"{FALSE_JUMP[op]} .Lno_{label}"])
                    self.block(height, slots, nesting + 1)
                    emit([f"jmp .Lend_{label}", f".Lno_{label}:"])
                    self.block(height, slots, nesting + 1)
                    emit([f".Lend_{label}:"])
                height += 1
            else:
                raise ValueError(f"invalid opcode {op} at plan byte {pos}")


def _check_ranges(ranges):
    if type(ranges) is not list or len(ranges) > 64:
        raise ValueError("expected a list of at most 64 input intervals")
    for pair in ranges:
        if (type(pair) is not list or len(pair) != 2 or any(type(n) is not int for n in pair)
                or not 0 <= pair[0] <= pair[1] <= MAX):
            raise ValueError("expected nonempty inclusive u64 intervals")


def arithmetic_sites(plan: bytes, ranges: list) -> list:
    """Report all static arithmetic sites including both branch arms."""
    _check_ranges(ranges)
    return _Body(plan, len(ranges)).sites


def assembly(plan: bytes, ranges: list) -> str:
    """Emit int rue_checked(const uint64_t *args, size_t len, uint64_t *out).

    On invalid arity, null required pointers or a failed precondition, return
    one without writing through out. The caller supplies readable inputs and
    a writable result. Result/input aliasing is allowed.
    """
    _check_ranges(ranges)
    return _wrapper(ranges, _Body(plan, len(ranges)).lines)


def _wrapper(ranges, body, helpers=()):
    arity = len(ranges)
    lines = [".text", ".globl rue_checked", ".type rue_checked, @function", "rue_checked:",
             f"cmpq ${arity}, %rsi", "jne .Lreject", "testq %rdx, %rdx", "jz .Lreject"]
    if arity:
        lines.extend(["testq %rdi, %rdi", "jz .Lreject", f"subq ${8*arity}, %rsp"])
    # Each word is read just once, checked unsigned, then reused from our
    # private copy. Save out in %r8 because mulq and divq clobber %rdx.
    for i, (lo, hi) in enumerate(ranges):
        lines.append(f"movq {8*i}(%rdi), %rax")
        if lo:
            lines.extend([f"movabsq ${lo}, %rcx", "cmpq %rcx, %rax", "jb .Ldomain"])
        if hi < MAX:
            lines.extend([f"movabsq ${hi}, %rcx", "cmpq %rcx, %rax", "ja .Ldomain"])
        lines.append(f"movq %rax, {8*i}(%rsp)")
    lines.extend(["movq %rdx, %r8", ".Lbody:", *body,
                  ".Lreturn:", "popq %rax", "movq %rax, (%r8)", "xorl %eax, %eax"])
    if arity:
        lines.append(f"addq ${8*arity}, %rsp")
    lines.append("ret")
    if any(lo or hi < MAX for lo, hi in ranges):
        lines.extend([".Ldomain:", f"addq ${8*arity}, %rsp"])
    lines.extend([".Lreject:", "movl $1, %eax", "ret", ".size rue_checked, .-rue_checked",
                  *helpers, '.section .note.GNU-stack,"",@progbits', ""])
    return "\n".join(lines)
