"""Type, ownership and permission checks. Emit a small structured plan for replay."""

import json
from copy import deepcopy
from dataclasses import dataclass, replace
from hashlib import sha256
from pathlib import Path

from .syntax import MAX, RELATION, Error, Parser


def check(ok, at, why):
    if not ok:
        raise Error(f"{at}: {why}")


def digest(x):
    return sha256(json.dumps(x, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def element(t):
    if t.startswith("Buffer<"):
        return t[7:-1]
    if t.startswith("["):
        return t[1:-1]
    return None


def signature(d):
    return {k: v for k, v in d.items() if k not in ("at", "body")}


def unique(values):
    return len(values) == len(set(values))


class Workspace:
    """In-memory separate checking. Cache by source plus public dependency signatures."""

    def __init__(self, explicit=True, providers=None):
        self.providers = dict(providers or {})
        self.explicit = explicit
        self.cache = {}

    def build(self, sources):
        self.symbols, self.interfaces, self.reused = {}, {}, []
        self.types, self.owners = {}, set()
        self.ranges = {"u64": (0, MAX)}
        plan = {"types": [], "ranges": [], "capabilities": [], "functions": [], "entry": "main"}
        policy = {"obligations": [], "functions": []}
        self.modules = {}
        for file, text in sources:
            module, uses, decls = Parser(file, text).parse()
            check(module not in self.modules, file, f"duplicate module {module}")
            check(
                unique(uses) and all(u in self.modules for u in uses),
                file,
                "provide every imported module once, before its clients",
            )
            self.modules[module] = uses
            imports = [self.interfaces[m] for m in uses]
            providers = {
                cap: signature(self.symbols[target]) if target in self.symbols else target
                for cap, target in self.providers.items()
            }
            key = digest([str(file), text, self.explicit, imports, providers])
            previous = self.cache.get(key)
            if previous is not None:
                self.reused.append(module)
            units = []
            api = []
            for d in decls:
                at, name, kind = d["at"], d["name"], d["kind"]
                check(
                    name not in self.symbols and name != "Buffer",
                    at,
                    f"duplicate or reserved {name}",
                )
                if kind == "type":
                    lo, hi = d["bounds"]
                    check(lo <= hi, at, "empty range")
                    self.ranges[name] = (lo, hi)
                    plan["ranges"].append([name, lo, hi])
                elif kind == "capability":
                    mode = "output" if d["output"] else "query"
                    plan["capabilities"].append([name, mode, self.providers.get(name)])
                elif kind == "struct":
                    fields = dict(d["fields"])
                    check(0 < len(fields) == len(d["fields"]), at, "need distinct fields")
                    for t in fields.values():
                        self.validate_type(d, t)
                        if self.owned(t):
                            self.owners.add(name)
                    for a, _, b in d["invariants"]:
                        check(
                            all(fields.get(x) in self.ranges for x in (a, b)),
                            at,
                            "invariants compare two unsigned fields",
                        )
                    self.types[name] = d
                    plan["types"].append({k: d[k] for k in ("name", "fields", "invariants")})
                elif kind == "enum":
                    variants = d["variants"]
                    check(
                        variants and unique([k for k, _ in variants]),
                        at,
                        "need at least one variant and distinct names",
                    )
                    for _, ty in variants:
                        if ty is not None:
                            self.validate_type(d, ty)
                            # Move rules apply to the type, even when the
                            # particular value has a payload-free tag.
                            if self.owned(ty):
                                self.owners.add(name)
                    self.types[name] = d
                    plan["types"].append({"name": name, "variants": variants})
                elif kind == "fn":
                    self.header(d)
                    if previous is None:
                        unit = Function(self, d).compile()
                    else:
                        unit = previous[len(units)]
                    units.append(unit)
                    body, effects, claims = unit
                    plan["functions"].append(body)
                    policy["functions"].append(effects)
                    policy["obligations"].extend(claims)
                self.symbols[name] = d
                if d["public"]:
                    api.append(signature(d))
            self.cache[key] = units
            # A public function may return an imported type whose ownership or
            # range changed even though the spelling of its signature did not.
            self.interfaces[module] = digest([api, imports])
        main = self.symbols.get("main")
        check(main and main["kind"] == "fn" and main["public"], "entry", "expected pub fn main")
        args = [(m, t) for m, _, t in main["params"] if m != "using"]
        check(
            args in ([], [("borrow", "[u64]")]) and main["result"] == "u64",
            main["at"],
            "main accepts optional borrow [u64] and capabilities, returns u64",
        )
        for cap in self.providers:
            d = self.symbols.get(cap)
            check(
                d and d["kind"] == "capability" and not d["output"],
                "link",
                f"unknown query capability {cap}",
            )
            self.provider(cap, "link")
        return deepcopy((plan, policy))

    def provider(self, cap, at):
        target = self.providers.get(cap)
        d = self.symbols.get(target)
        check(
            d
            and d["kind"] == "fn"
            and d["public"]
            and d["result"] == "u64"
            and [(m, t) for m, _, t in d["params"]] == [("value", "u64")],
            at,
            f"{cap} needs --provide {cap}=NAME with a preceding pub fn NAME(n: u64) -> u64",
        )
        return d

    def files(self, paths):
        return self.build((str(p), Path(p).read_text()) for p in paths)

    def lookup(self, module, name, kind, at):
        d = self.symbols.get(name)
        check(d and d["kind"] == kind, at, f"unknown {kind} {name} (define before use)")
        check(
            module == d["module"] or (d["public"] and d["module"] in self.modules[module]),
            at,
            f"{name} is private or its module was not imported",
        )
        return d

    def validate_type(self, d, ty, mode="value", local=False):
        at = d["at"]
        check(mode == "borrow" or not ty.startswith("["), at, "a slice can only be borrowed")
        # The outermost collection may be a borrowed slice. All stored
        # elements must be self-contained values, recursively.
        base = ty
        if mode != "using":
            while element(base):
                base = element(base)
                check(not base.startswith("["), at, "cannot store borrowed slices")
        if mode != "using" and base in ("u64", "bool"):
            return
        if mode == "using":
            kind = "capability"
        elif base in self.types:
            kind = self.types[base]["kind"]
        else:
            kind = "type" if base in self.ranges else "struct"
        t = self.lookup(d["module"], base, kind, at)
        check(
            local or not d["public"] or d["name"] == "main" or t["public"],
            at,
            f"private {base} in public interface",
        )

    def header(self, d):
        at, params = d["at"], d["params"]
        caps = [t for m, _, t in params if m == "using"]
        check(
            unique([x for _, x, _ in params]) and unique(caps), at, "duplicate parameter or grant"
        )
        check(d["bang"] == bool(caps), at, "a function with using needs ! and vice versa")
        for mode, _, ty in params:
            self.validate_type(d, ty, mode)
        self.validate_type(d, d["result"])

    def owned(self, t):
        return t.startswith("Buffer<") or t in self.owners


REVERSE = {"<": ">", "<=": ">=", ">": "<", ">=": "<=", "==": "==", "!=": "!="}
NEGATE = {"<": ">=", "<=": ">", ">": "<=", ">=": "<", "==": "!=", "!=": "=="}
WEAKER = {"<": ("<=", "!="), ">": (">=", "!="), "==": ("<=", ">=")}


@dataclass(frozen=True)
class Value:
    id: str
    ty: str
    bounds: tuple
    path: str  # immutable place, or empty for a value that can be reassigned
    mutable: bool = False
    root: str = ""  # original owner of a read-only field or loan


def separated(op, x, y):
    a, b = x
    c, d = y
    return {
        "<": b < c,
        "<=": b <= c,
        ">": a > d,
        ">=": a >= d,
        "==": a == b == c == d,
        "!=": b < c or d < a,
    }[op]


class Function:
    def __init__(self, workspace, fn):
        self.w = workspace
        self.fn = fn
        self.mod = fn["module"]
        self.locals, self.env, self.grants = {}, {}, {}
        self.live, self.held, self.facts, self.narrow = {}, set(), {}, {}
        self.claims, self.code = [], []
        self.effects = {k: fn[k] for k in ("name", "module", "public")}
        self.effects.update(no_panic=fn["safe"], using=[], calls=[], outputs=[])
        self.at = fn["at"]

    def temp(self, ty, op=None, *args, bounds=None, root="", path=None):
        label = f"v{len(self.locals)}"
        self.locals[label] = ty
        if op:
            self.code.append([op, label, *args])
        if self.w.owned(ty) and not root:
            self.live[label] = None
        return Value(
            label,
            ty,
            bounds or self.w.ranges.get(ty, (0, MAX)),
            label if path is None else path,
            root=root,
        )

    def compile(self):
        params = []
        for mode, name, ty in self.fn["params"]:
            if mode == "using":
                self.grants[name] = ty
                self.effects["using"].append(ty)
                continue
            loan = mode == "borrow" and (self.w.owned(ty) or ty.startswith("["))
            v = self.temp(ty, root="param:" + name if loan else "")
            self.env[name] = v
            params.append([mode, v.id, ty])
        check(self.block(self.fn["body"]), self.at, "missing return")
        plan = {
            "name": self.fn["name"],
            "module": self.mod,
            "public": self.fn["public"],
            "no_panic": self.fn["safe"],
            "using": self.effects["using"].copy(),
            "params": params,
            "result": self.fn["result"],
            "locals": self.locals,
            "body": self.code,
        }
        return plan, self.effects, self.claims

    def name(self, name, at):
        v = self.env.get(name)
        check(v is not None, at, f"unknown binding {name}")
        if self.w.owned(v.ty) and not v.root:
            check(v.id in self.live, at, f"use of moved owner {name}")
        return replace(v, bounds=self.narrow.get(v.path, v.bounds))

    def number(self, v):
        check(v.ty in self.w.ranges, self.at, f"expected unsigned value, found {v.ty}")
        return v

    def require(self, v, ty):
        if ty in self.w.ranges:
            lo, hi = self.w.ranges[ty]
            a, b = self.number(v).bounds
            if ty != "u64":
                self.claims.append(["range", a, b, lo, hi])
            check(lo <= a <= b <= hi, self.at, f"cannot establish {ty} ({lo}..{hi}) from {a}..{b}")
        else:
            check(v.ty == ty, self.at, f"expected {ty}, found {v.ty}")

    def consume(self, e, expected=None):
        """Use the value now, reserving any owner until the enclosing operation."""
        if e.op == "move":
            check(self.w.explicit, e.at, "implicit mode has no move keyword")
            v = self.name(e.args[0], e.at)
            check(self.w.owned(v.ty), e.at, "only owners can move")
        else:
            v = self.eval(e)
        if expected is not None:
            self.require(v, expected)
        check(not v.ty.startswith("["), e.at, "cannot store or return a slice")
        if self.w.owned(v.ty):
            check(
                not v.root and v.id in self.live,
                e.at,
                "cannot move a loan or part of an owner; use remove!(index) to take an element",
            )
            check(v.id not in self.held, e.at, "cannot transfer while borrowed by another argument")
            check(
                not self.w.explicit or e.op in ("move", "call", "pack", "variant", "remove"),
                e.at,
                f"ownership transfer requires move {e.args[0]}",
            )
            del self.live[v.id]
        return v

    def fact(self, x, op, y):
        if x and y:
            self.facts.setdefault((x, y), set()).add(op)
            self.facts.setdefault((y, x), set()).add(REVERSE[op])

    def prove(self, x, op, y):
        known = set(self.facts.get((x.path, y.path), ()))
        if x.path and x.path == y.path:
            known.add("==")
        self.claims.append(["relation", op, *x.bounds, *y.bounds, sorted(known)])
        return separated(op, x.bounds, y.bounds) or any(
            k == op or op in WEAKER.get(k, ()) for k in known
        )

    def struct(self, ty, at):
        d = self.w.lookup(self.mod, ty, "struct", at)
        check(not d["opaque"] or d["module"] == self.mod, at, f"{ty} is opaque")
        return d

    def construct(self, e):
        ty, items = e.args
        d = self.struct(ty, e.at)
        check(
            [n for n, _ in items] == [n for n, _ in d["fields"]],
            e.at,
            f"supply the fields of {ty} in declaration order",
        )
        values = {name: self.consume(expr, t) for (name, expr), (_, t) in zip(items, d["fields"])}
        for a, op, b in d["invariants"]:
            check(
                self.prove(values[a], op, values[b]),
                e.at,
                f"cannot prove {ty} invariant {a} {op} {b}",
            )
        return self.temp(ty, "pack", [v.id for v in values.values()])

    def variants(self, ty, at):
        d = self.w.lookup(self.mod, ty, "enum", at)
        return {name: (i, t) for i, (name, t) in enumerate(d["variants"])}

    def variant(self, e):
        ty, name, payload = e.args
        choices = self.variants(ty, e.at)
        check(name in choices, e.at, f"unknown variant {ty}::{name}")
        tag, t = choices[name]
        check((t is None) == (payload is None), e.at, f"wrong payload arity for {ty}::{name}")
        source = self.consume(payload, t).id if payload is not None else None
        return self.temp(ty, "variant", tag, source)

    def place_root(self, arg):
        root = arg
        while root.op in ("field", "at"):
            root = root.args[0]
        check(root.op == "name", arg.at, "borrow a named place")
        v = self.name(root.args[0], arg.at)
        return v.root or v.id

    def call(self, e):
        name, bang, args = e.args
        fn = self.w.lookup(self.mod, name, "fn", e.at)
        check(
            name != "main" and fn["bang"] == bang and len(args) == len(fn["params"]),
            e.at,
            f"check bang and argument count for {name}",
        )
        check(not self.fn["safe"] or fn["safe"], e.at, f"{name} may panic")
        prior = self.held.copy()
        # Reserve roots before *any* argument runs, including index
        # computations. Copying a projected scalar here would otherwise
        # hide that the source call also transfers its owner.
        for mode, arg in args:
            if mode == "borrow":
                self.held.add(self.place_root(arg))
        operands, grants = [], []
        for (mode, arg), (want, _, t) in zip(args, fn["params"]):
            check(mode == want, e.at, f"{name} expects {want} argument")
            if mode == "using":
                check(self.grants.get(arg) == t, e.at, f"need a grant of {t}")
                grants.append(t)
                continue
            if mode == "borrow":
                check(arg.op in ("name", "field", "at"), arg.at, "borrow a place")
                v = self.eval(arg)
                if not (t.startswith("[") and element(v.ty) == element(t)):
                    self.require(v, t)
                self.held.add(v.root or v.id)
            else:
                v = self.consume(arg, t)
            operands.append(v.id)
        self.held = prior
        self.effects["calls"].append([name, grants])
        return self.temp(fn["result"], "call", name, operands)

    def eval(self, e):
        self.at = e.at
        op, args = e.op, e.args
        if op == "name":
            return self.name(args[0], e.at)
        if op == "lit":
            n, ty = args
            return self.temp(ty, "lit", n, bounds=(n, n))
        if op == "call":
            return self.call(e)
        if op == "pack":
            return self.construct(e)
        if op == "variant":
            return self.variant(e)
        if op == "service":
            receiver, method, arg = args
            cap = self.grants.get(receiver.args[0]) if receiver.op == "name" else None
            d = self.w.symbols.get(cap)
            check(
                d and not d["output"] and d["method"] == method,
                e.at,
                f"missing capability for {method}",
            )
            provider = self.w.provider(cap, e.at)
            check(not self.fn["safe"] or provider["safe"], e.at, "provider may panic")
            value = self.number(self.eval(arg))
            self.effects["calls"].append([provider["name"], []])
            self.effects["outputs"].append(cap)
            return self.temp("u64", "call", provider["name"], [value.id], cap)
        if op == "field":
            base, name = args
            v = self.eval(base)
            d = self.struct(v.ty, e.at)
            t = dict(d["fields"]).get(name)
            check(t, e.at, f"{v.ty} has no field {name}")
            p = f"{v.path}.{name}"
            for a, rel, b in d["invariants"]:
                self.fact(f"{v.path}.{a}", rel, f"{v.path}.{b}")
            root = (v.root or v.id) if self.w.owned(t) else ""
            return self.temp(t, "get", v.id, name, path=p, root=root, bounds=self.narrow.get(p))
        if op == "remove":
            source, index = args
            check(source.op == "name", e.at, "remove! needs a named mutable buffer")
            check(not self.fn["safe"], e.at, "unchecked removal in no_panic")
            v = self.writer(source.args[0])
            self.held.add(v.id)
            i = self.number(self.eval(index))
            self.held.remove(v.id)
            return self.temp(element(v.ty), "remove", v.id, i.id)
        if op in ("at", "len"):
            v = self.eval(args[0])
            ty = element(v.ty)
            check(ty, e.at, f"expected a collection, found {v.ty}")
            if op == "len":
                return self.temp("u64", "len", v.id)
            check(not self.fn["safe"], e.at, "unchecked index in no_panic")
            prior = self.held.copy()
            self.held.add(v.root or v.id)
            index = self.number(self.eval(args[1]))
            self.held = prior
            return self.indexed(v, index)
        if op == "bin":
            rel, x, y = self.binary(e)
            if self.fn["safe"] and rel not in RELATION:
                if rel == "-":
                    ok = self.prove(x, ">=", y)
                else:
                    if rel in ("/", "%"):
                        lo, hi, v = 1, MAX, y
                    else:
                        bound = MAX - y.bounds[1] if rel == "+" else MAX // max(1, y.bounds[1])
                        lo, hi, v = 0, bound, x
                    self.claims.append(["range", *v.bounds, lo, hi])
                    ok = lo <= v.bounds[0] and v.bounds[1] <= hi
                check(ok, e.at, f"operation {rel} may panic")
            t = "bool" if rel in RELATION else "u64"
            return self.temp(t, "bin", rel, x.id, y.id)
        raise Error(f"{e.at}: {op} is not a readable value")

    def binary(self, e):
        rel, lhs, rhs = e.args
        x, y = self.eval(lhs), self.eval(rhs)
        if rel not in ("==", "!=") or x.ty != "bool" or y.ty != "bool":
            self.number(x)
            self.number(y)
        return rel, x, y

    def bind(self, name, v):
        check(name not in self.env and name not in self.grants, self.at, f"shadowed binding {name}")
        self.env[name] = v

    def indexed(self, v, index):
        ty = element(v.ty)
        root = (v.root or v.id) if self.w.owned(ty) else ""
        return self.temp(ty, "at", v.id, index.id, root=root)

    def writer(self, name):
        v = self.name(name, self.at)
        check(
            v.mutable and not v.root and v.ty.startswith("Buffer<") and v.id not in self.held,
            self.at,
            f"{name} is not an available mutable buffer",
        )
        return v

    def effect(self, name, method, args):
        if name in self.grants:
            grant = self.grants[name]
            check(
                self.w.symbols[grant]["output"]
                and self.w.symbols[grant]["method"] == method
                and len(args) == 1,
                self.at,
                f"operation not granted by {grant}",
            )
            self.code.append(["out", self.number(self.eval(args[0])).id, grant])
            self.effects["outputs"].append(grant)
            return
        v = self.writer(name)
        check(
            (method, len(args)) in (("push", 1), ("set", 2)),
            self.at,
            "expected push!(value) or set!(index,value)",
        )
        check(not self.fn["safe"] or method != "set", self.at, "unchecked update in no_panic")
        self.held.add(v.id)
        operands = []
        if method == "set":
            operands.append(self.number(self.eval(args[0])).id)
        operands.append(self.consume(args[-1], element(v.ty)).id)
        self.held.remove(v.id)
        self.code.append(["push" if method == "push" else "put", v.id, *operands])

    def let(self, name, mutable, ty, expr):
        if ty:
            self.w.validate_type(self.fn, ty, local=True)
        if expr.op == "empty":
            check(
                mutable and ty and ty.startswith("Buffer<"),
                expr.at,
                "use let mut name: Buffer<T> = []",
            )
            v = self.temp(ty, "new")
        else:
            rhs = self.consume(expr, ty)
            ty = ty or rhs.ty
            if self.w.owned(ty):
                # A fresh result has a unique temporary already. A named transfer
                # gets a new binding to make invalidation explicit to the verifier.
                if expr.op in ("call", "pack", "variant", "remove"):
                    v = rhs
                    self.live[v.id] = None
                else:
                    v = self.temp(ty, "move", rhs.id)
            else:
                bounds = None if mutable else rhs.bounds
                v = self.temp(ty, "copy", rhs.id, bounds=bounds, path=rhs.path or None)
        if mutable:
            check(
                ty in self.w.ranges or ty == "bool" or ty.startswith("Buffer<"),
                expr.at,
                "only buffers and scalars can be mutable",
            )
            v = replace(v, mutable=True, path="")
        self.bind(name, v)

    def assume(self, test, positive):
        if test is None:
            return
        rel, x, y = test
        if not positive:
            rel = NEGATE[rel]
        self.fact(x.path, rel, y.path)
        for a, op, b in ((x, rel, y), (y, REVERSE[rel], x)):
            if not a.path:
                continue
            lo, hi = a.bounds
            if op in ("<", "<=", "=="):
                hi = min(hi, b.bounds[1] - (op == "<"))
            if op in (">", ">=", "=="):
                lo = max(lo, b.bounds[0] + (op == ">"))
            if op == "!=" and b.bounds[0] == b.bounds[1]:
                if lo == b.bounds[0]:
                    lo += 1
                if hi == b.bounds[0]:
                    hi -= 1
            if lo <= hi:
                self.narrow[a.path] = (lo, hi)

    def cleanup(self, keep):
        for name in reversed(list(self.live)):
            if name not in keep:
                self.code.append(["drop", name])
                del self.live[name]

    def nested(self, body, test=None, positive=True, binding=None, keep=None):
        # Preserve the enclosing environment. Only the set of surviving
        # owners flows out of a child on fallthrough.
        saved = self.env, self.live, self.facts, self.narrow, self.code
        self.env, self.live = self.env.copy(), self.live.copy()
        self.facts = {k: v.copy() for k, v in self.facts.items()}
        self.narrow, self.code = self.narrow.copy(), []
        self.assume(test, positive)
        bound = None
        if binding:
            name, make = binding
            value = make()
            self.bind(name, value)
            bound = value.id
        keep = saved[1] if keep is None else keep
        done = self.block(body, keep)
        if not done:
            self.cleanup(keep)
        code, live = self.code, self.live
        self.env, self.live, self.facts, self.narrow, self.code = saved
        return code, None if done else live, bound

    def branch(self, cond, yes, no, keep):
        test = None
        if cond.op == "bin" and cond.args[0] in RELATION:
            test = self.binary(cond)
            op, x, y = test
            v = self.temp("bool", "bin", op, x.id, y.id)
        else:
            v = self.eval(cond)
            self.require(v, "bool")
        a, left, _ = self.nested(yes, test, True, keep=keep)
        b, right, _ = self.nested(no, test, False, keep=keep)
        self.code.append(["if", v.id, a, b])
        if left is None and right is None:
            return True
        if left is None or right is None:
            self.assume(test, left is not None)
        else:
            check(left == right, cond.at, "inconsistent ownership after if")
        self.live = right if left is None else left
        return False

    def case(self, source, arms, keep):
        value = self.consume(source)
        pending = self.variants(value.ty, source.at)
        code = []
        after = None
        for at, ty, name, binder, body in arms:
            self.at = at
            check(ty == value.ty, at, f"expected an arm of {value.ty}")
            check(name in pending, at, f"unknown or repeated arm {ty}::{name}")
            tag, t = pending.pop(name)
            check((t is None) == (binder is None), at, f"wrong payload arity for {ty}::{name}")
            # Like a loop item, the arm binding starts inside its own cleanup
            # region. No other arm can see or release this payload.
            binding = (binder, lambda t=t: self.temp(t)) if binder is not None else None
            block, live, dest = self.nested(body, binding=binding, keep=keep)
            code.append([tag, dest, block])
            if live is not None:
                check(after is None or after == live, at, "inconsistent ownership after match")
                after = live
        check(not pending, source.at, f"missing match arms for {', '.join(pending)}")
        self.code.append(["case", value.id, code])
        if after is None:
            return True
        self.live = after
        return False

    def loop(self, body, name, lo, hi, make_item):
        index = self.temp("u64")
        code, rest, _ = self.nested(body, binding=(name, lambda: make_item(index)))
        check(rest is None or rest == self.live, self.at, "loop would consume an outer owner")
        self.code.append(["for", index.id, lo.id, hi.id, code])

    def each(self, name, mode, source, body):
        # Lower both forms to a fixed trip count. Only a shared traversal
        # permits access to the source inside the loop. The hidden owner in
        # a consuming traversal cannot be named or borrowed by user code.
        prior = self.held.copy()
        if mode == "borrow":
            self.held.add(self.place_root(source))
            owner = self.eval(source)
            check(element(owner.ty), source.at, "expected a collection")
        else:
            check(source.op == "name", source.at, "consume a named buffer")
            v = self.name(source.args[0], source.at)
            check(v.ty.startswith("Buffer<") and not v.root, source.at, "need an owned buffer")
            check(v.id not in self.held, source.at, "cannot consume a borrowed collection")
            del self.live[v.id]
            outer, self.code = self.code, []
            owner = self.temp(v.ty, "move", v.id)

        zero = self.temp("u64", "lit", 0)
        length = self.temp("u64", "len", owner.id)

        def next_item(index):
            if mode == "borrow":
                return self.indexed(owner, index)
            # Stable front removal yields source order. No exposed operation
            # can change the remaining length between these removals.
            return self.temp(element(owner.ty), "remove", owner.id, zero.id)

        self.loop(body, name, zero, length, next_item)
        if mode == "move":
            self.code.append(["drop", owner.id])
            del self.live[owner.id]
            outer.append(["scope", self.code])
            self.code = outer
        self.held = prior

    def block(self, statements, keep=None):
        done = False
        for position, stmt in enumerate(statements):
            self.at = stmt.at
            check(not done, stmt.at, "statement after return")
            op, a = stmt.op, stmt.args
            if op == "let":
                self.let(*a)
            elif op == "assign":
                v = self.name(a[0], stmt.at)
                check(v.mutable and not self.w.owned(v.ty), stmt.at, "expected a mutable scalar")
                rhs = self.eval(a[1])
                self.require(rhs, v.ty)
                self.code.append(["set", v.id, rhs.id])
            elif op == "effect":
                self.effect(*a)
            elif op in ("if", "match"):
                # At a block's final conditional all arms exit this scope.
                # Clean up dying locals before joining. This lets a filter
                # transfer its item on one arm and release it on the other.
                lower = self.branch if op == "if" else self.case
                done = lower(*a, keep=keep if position + 1 == len(statements) else None)
            elif op == "for":
                name, lo, hi, body = a
                x = self.number(self.eval(lo))
                y = self.number(self.eval(hi))
                self.loop(body, name, x, y, lambda index: index)
            elif op == "each":
                self.each(*a)
            elif op == "return":
                v = self.consume(a[0], self.fn["result"])
                self.cleanup({})
                self.code.append(["ret", v.id])
                done = True
            else:
                raise Error(f"{stmt.at}: unknown statement {op}")
        return done
