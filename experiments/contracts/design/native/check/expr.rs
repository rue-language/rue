//! Evaluate operands left to right. A call reserves all explicitly borrowed
//! roots first so that argument order cannot hide an overlapping transfer.
use super::{element, slice, Checked, Expr, Guard, Kind, Local, Lower, Op, Rel, Value, E};

impl Lower<'_> {
    pub(super) fn place_root(&self, mut e: &Expr) -> Checked<Local> {
        while let E::Field(base, _) | E::At(base, _) = &e.kind {
            e = base;
        }
        let E::Name(name) = &e.kind else {
            return Err(format!("{}: borrow a named place", e.at));
        };
        Ok(self.read(name, &e.at)?.root())
    }

    pub(super) fn consume(&mut self, e: &Expr, ty: Option<&str>) -> Checked<Value> {
        let at = &e.at;
        let v = if let E::Move(name) = &e.kind {
            require!(self.world.explicit, at, "implicit mode has no move keyword");
            let v = self.read(name, at)?;
            require!(self.world.owned(&v.ty), at, "only owners can move");
            v
        } else {
            self.eval(e)?
        };
        if let Some(t) = ty {
            self.expect(&v, t, at)?;
        }
        require!(slice(&v.ty).is_none(), at, "cannot store or return a slice");
        if self.world.owned(&v.ty) {
            require!(
                v.loan.is_none() && self.flow.live.contains(&v.id),
                at,
                "cannot move a loan or part of an owner, use remove!(index) to take an element"
            );
            require!(
                !self.held.contains(&v.id),
                at,
                "cannot transfer while borrowed by another argument"
            );
            if self.world.explicit {
                match &e.kind {
                    E::Move(_) | E::Call(..) | E::Pack(..) | E::Variant(..) | E::Remove(..) => {}
                    E::Name(name) => {
                        return Err(format!("{at}: ownership transfer requires move {name}"))
                    }
                    _ => return Err(format!("{at}: expected an owning value")),
                }
            }
            self.flow.live.remove(&v.id);
        }
        Ok(v)
    }

    fn construct(&mut self, name: &str, items: &[(String, Expr)], at: &str) -> Checked<Value> {
        let r = self.world.record(self.module, name, at)?;
        require!(
            items
                .iter()
                .map(|(n, _)| n)
                .eq(r.fields.iter().map(|(n, _)| n)),
            at,
            "supply the fields of {name} in declaration order"
        );
        let mut values = vec![];
        for ((_, e), (_, t)) in items.iter().zip(&r.fields) {
            values.push(self.consume(e, Some(t))?);
        }
        for (a, op, b) in &r.invariants {
            // Declarations already checked the field names and comparison.
            let field = |n: &str| &values[r.fields.iter().position(|(f, _)| f == n).unwrap()];
            require!(
                self.prove(field(a), Rel::parse(op).unwrap(), field(b)),
                at,
                "cannot prove {name} invariant {a} {op} {b}"
            );
        }
        Ok(self.temp(name, |d| Op::Pack(d, values.iter().map(|v| v.id).collect())))
    }

    fn variant(
        &mut self,
        name: &str,
        variant: &str,
        arg: Option<&Expr>,
        at: &str,
    ) -> Checked<Value> {
        let declaration = self.world.enumeration(self.module, name, at)?;
        let (tag, (_, payload)) = declaration
            .variants
            .iter()
            .enumerate()
            .find(|(_, (v, _))| v == variant)
            .ok_or_else(|| format!("{at}: unknown variant {name}::{variant}"))?;
        let src = match (payload, arg) {
            (Some(ty), Some(e)) => Some(self.consume(e, Some(ty))?.id),
            (None, None) => None,
            (Some(ty), _) => {
                return Err(format!("{at}: {name}::{variant} requires a {ty} payload"))
            }
            (None, _) => return Err(format!("{at}: {name}::{variant} has no payload")),
        };
        Ok(self.temp(name, |d| Op::Variant(d, tag, src)))
    }

    fn call(
        &mut self,
        name: &str,
        bang: bool,
        args: &[(String, Expr)],
        at: &str,
    ) -> Checked<Value> {
        let Kind::Fn(callee) = &self.world.lookup(self.module, name, at)?.kind else {
            return Err(format!("{at}: expected a function {name}"));
        };
        require!(
            name != "main" && callee.bang == bang && callee.params.len() == args.len(),
            at,
            "check bang and argument count for {name}"
        );
        require!(!self.decl.safe || callee.safe, at, "{name} may panic");

        let prior = self.held.clone();
        for (mode, e) in args {
            if mode == "borrow" {
                self.held.insert(self.place_root(e)?);
            }
        }
        let mut operands = vec![];
        let mut grants = vec![];
        for ((mode, e), (want, _, t)) in args.iter().zip(&callee.params) {
            require!(mode == want, e.at, "{name} expects {want} argument");
            match mode.as_str() {
                "using" => {
                    require!(
                        matches!(&e.kind, E::Name(n) if self.grants.get(n) == Some(t)),
                        e.at,
                        "need a grant of {t}"
                    );
                    grants.push(t.clone());
                }
                "borrow" => {
                    let v = self.eval(e)?;
                    if slice(t).is_none() || slice(t) != element(&v.ty) {
                        self.expect(&v, t, &e.at)?;
                    }
                    self.held.insert(v.root());
                    operands.push(v.id);
                }
                "value" => operands.push(self.consume(e, Some(t))?.id),
                _ => return Err(format!("{}: invalid argument mode {mode}", e.at)),
            }
        }
        self.held = prior;
        self.evidence.calls.push((name.to_owned(), grants));
        Ok(self.temp(&callee.result, |d| Op::Call(d, name.into(), operands, None)))
    }

    fn service(&mut self, receiver: &Expr, method: &str, arg: &Expr, at: &str) -> Checked<Value> {
        let missing = || format!("{at}: missing capability for {method}");
        let E::Name(name) = &receiver.kind else {
            return Err(missing());
        };
        let cap = self.grants.get(name).ok_or_else(missing)?.clone();
        require!(
            matches!(&self.world.symbols[cap.as_str()].1.kind,
            Kind::Capability(_,want,false) if want == method),
            at,
            "missing capability for {method}"
        );
        let target = self.world.provider(&cap, at)?;
        require!(!self.decl.safe || target.safe, at, "provider may panic");
        let id = self.number(arg)?;
        self.evidence.calls.push((target.name.clone(), vec![]));
        self.evidence.outputs.push(cap.clone());
        Ok(self.temp("u64", |d| {
            Op::Call(d, target.name.clone(), vec![id], Some(cap))
        }))
    }

    fn field(&mut self, source: &Expr, name: &str, at: &str) -> Checked<Value> {
        let base = self.eval(source)?;
        let r = self.world.record(self.module, &base.ty, at)?;
        let (_, ty) = r
            .fields
            .iter()
            .find(|(n, _)| n == name)
            .ok_or_else(|| format!("{at}: {} has no field {name}", base.ty))?;
        let root = self.world.owned(ty).then_some(base.root());
        let mut v = self.local(ty, root);
        if let Some(path) = base.path {
            for (a, op, b) in &r.invariants {
                self.flow.facts.record(
                    &format!("{path}.{a}"),
                    Rel::parse(op).unwrap(),
                    &format!("{path}.{b}"),
                );
            }
            v.path = Some(format!("{path}.{name}"));
            self.flow.facts.refine(&mut v);
        }
        self.code.push(Op::Get(v.id, base.id, name.to_owned()));
        Ok(v)
    }

    pub(super) fn indexed(&mut self, base: &Value, index: Local) -> Value {
        let ty = element(&base.ty).expect("collection type checked");
        let root = self.world.owned(ty).then_some(base.root());
        let v = self.local(ty, root);
        self.code.push(Op::At(v.id, base.id, index));
        v
    }

    pub(super) fn number(&mut self, e: &Expr) -> Checked<Local> {
        let v = self.eval(e)?;
        self.unsigned(&v, &e.at)?;
        Ok(v.id)
    }

    pub(super) fn binary(
        &mut self,
        op: &str,
        left: &Expr,
        right: &Expr,
        at: &str,
    ) -> Checked<(Value, Option<Guard>)> {
        let a = self.eval(left)?;
        let b = self.eval(right)?;
        if !(matches!(op, "==" | "!=") && a.ty == "bool" && b.ty == "bool") {
            self.unsigned(&a, &left.at)?;
            self.unsigned(&b, &right.at)?;
        }
        let relation = Rel::parse(op);
        let ty = if relation.is_some() {
            "bool"
        } else {
            require!(
                matches!(op, "+" | "-" | "*" | "/" | "%"),
                at,
                "unknown operator {op}"
            );
            require!(
                !self.decl.safe || self.safe_binary(&a, op, &b),
                at,
                "operation {op} may panic"
            );
            "u64"
        };
        let v = self.temp(ty, |d| Op::Bin(d, op.to_owned(), a.id, b.id));
        Ok((v, relation.map(|rel| Guard(rel, a, b))))
    }

    pub(super) fn eval(&mut self, e: &Expr) -> Checked<Value> {
        let at = &e.at;
        match &e.kind {
            E::Name(name) => self.read(name, at),
            E::Lit(n, ty) => {
                let mut v = self.temp(ty, |d| Op::Lit(d, *n));
                v.bounds = (*n, *n);
                Ok(v)
            }
            E::Pack(ty, items) => self.construct(ty, items, at),
            E::Variant(ty, name, payload) => self.variant(ty, name, payload.as_deref(), at),
            E::Call(name, bang, args) => self.call(name, *bang, args, at),
            E::Service(receiver, method, arg) => self.service(receiver, method, arg, at),
            E::Field(base, name) => self.field(base, name, at),
            E::Len(source) => {
                let base = self.eval(source)?;
                require!(element(&base.ty).is_some(), at, "expected a collection");
                Ok(self.temp("u64", |d| Op::Len(d, base.id)))
            }
            E::At(source, index) => {
                let base = self.eval(source)?;
                require!(element(&base.ty).is_some(), at, "expected a collection");
                require!(!self.decl.safe, at, "unchecked index in no_panic");
                let fresh = self.held.insert(base.root());
                let i = self.number(index)?;
                if fresh {
                    self.held.remove(&base.root());
                }
                Ok(self.indexed(&base, i))
            }
            E::Remove(source, index) => {
                let E::Name(name) = &source.kind else {
                    return Err(format!("{at}: remove! needs a named mutable buffer"));
                };
                require!(!self.decl.safe, at, "unchecked removal in no_panic");
                let base = self.writer(name, at)?;
                self.held.insert(base.id);
                let i = self.number(index)?;
                self.held.remove(&base.id);
                Ok(self.temp(element(&base.ty).unwrap(), |d| Op::Remove(d, base.id, i)))
            }
            E::Bin(op, a, b) => Ok(self.binary(op, a, b, at)?.0),
            E::Move(_) => Err(format!("{at}: move only transfers an owner")),
            E::Empty => Err(format!("{at}: use let mut name: Buffer<T> = []")),
        }
    }
}
