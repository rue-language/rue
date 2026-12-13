//! Lexical lifetime and control flow. Local IDs increase in definition order,
//! so each scope can describe its own cleanup region by its first local ID.
use super::{
    buffer, element, BTreeSet, Block, Checked, Expr, Kind, Local, Lower, Op, Stmt, Value, E, S,
};
use crate::ast::Pattern;
use crate::ir::Arm;
use std::collections::BTreeMap;
use std::mem;

impl Lower<'_> {
    fn effect(&mut self, name: &str, method: &str, args: &[Expr], at: &str) -> Checked<()> {
        if let Some(cap) = self.grants.get(name).cloned() {
            require!(
                matches!(&self.world.symbols[cap.as_str()].1.kind,
                Kind::Capability(_,want,true) if want == method)
                    && args.len() == 1,
                at,
                "operation not granted by {cap}"
            );
            let id = self.number(&args[0])?;
            self.code.push(Op::Out(id, cap.clone()));
            self.evidence.outputs.push(cap);
            return Ok(());
        }
        let v = self.writer(name, at)?;
        self.held.insert(v.id);
        let ty = buffer(&v.ty).unwrap();
        let op = match (method, args) {
            ("push", [e]) => Op::Push(v.id, self.consume(e, Some(ty))?.id),
            ("set", [index, e]) => {
                require!(!self.decl.safe, at, "unchecked update in no_panic");
                Op::Put(v.id, self.number(index)?, self.consume(e, Some(ty))?.id)
            }
            _ => return Err(format!("{at}: expected push!(value) or set!(index,value)")),
        };
        self.held.remove(&v.id);
        self.code.push(op);
        Ok(())
    }

    fn init(
        &mut self,
        name: &str,
        mutable: bool,
        ty: Option<&str>,
        e: &Expr,
        at: &str,
    ) -> Checked<()> {
        if let Some(t) = ty {
            self.world
                .validate_type(self.module, t, "value", false, at)?;
        }
        let mut v = if matches!(e.kind, E::Empty) {
            let Some(t) = ty.filter(|t| mutable && buffer(t).is_some()) else {
                return Err(format!("{at}: use let mut name: Buffer<T> = []"));
            };
            self.temp(t, Op::New)
        } else {
            let rhs = self.consume(e, ty)?;
            let t = ty.unwrap_or(&rhs.ty);
            if self.world.owned(t) {
                if matches!(
                    e.kind,
                    E::Call(..) | E::Pack(..) | E::Variant(..) | E::Remove(..)
                ) {
                    // A fresh result can be bound directly to the syntax name.
                    self.flow.live.insert(rhs.id);
                    rhs
                } else {
                    self.temp(t, |d| Op::Move(d, rhs.id))
                }
            } else {
                let mut v = self.temp(t, |d| Op::Copy(d, rhs.id));
                if !mutable {
                    v.bounds = rhs.bounds;
                    if rhs.path.is_some() {
                        v.path = rhs.path;
                    }
                }
                v
            }
        };
        if mutable {
            require!(
                self.world.ranges.contains_key(v.ty.as_str())
                    || v.ty == "bool"
                    || buffer(&v.ty).is_some(),
                at,
                "only buffers and scalars can be mutable"
            );
            v.mutable = true;
            v.path = None;
        }
        self.bind(name, v, at)
    }

    fn cleanup(&mut self, first: Local) {
        let owned = self.flow.live.split_off(&first);
        self.code.extend(owned.into_iter().rev().map(Op::Drop));
    }

    // A child inherits facts and bindings. Its only data-flow result is the
    // surviving set of outer owners, or None for an unconditional return.
    fn child(
        &mut self,
        body: &[Stmt],
        first: Option<Local>,
        enter: impl FnOnce(&mut Self) -> Checked<()>,
    ) -> Checked<(Block, Option<BTreeSet<Local>>)> {
        let outer = self.flow.clone();
        let code = mem::take(&mut self.code);
        let first = first.unwrap_or(self.locals.len());
        enter(self)?;
        let returns = self.block(body, Some(first))?;
        if !returns {
            self.cleanup(first);
        }
        let inner = mem::replace(&mut self.flow, outer);
        let branch = mem::replace(&mut self.code, code);
        Ok((branch, (!returns).then_some(inner.live)))
    }

    fn branch(
        &mut self,
        cond: &Expr,
        yes: &[Stmt],
        no: &[Stmt],
        first: Option<Local>,
    ) -> Checked<bool> {
        let (v, guard) = match &cond.kind {
            E::Bin(op, x, y) => self.binary(op, x, y, &cond.at)?,
            _ => (self.eval(cond)?, None),
        };
        self.expect(&v, "bool", &cond.at)?;
        let (a, left) = self.child(yes, first, |cx| {
            cx.flow.facts.assume(guard.as_ref(), true);
            Ok(())
        })?;
        let (b, right) = self.child(no, first, |cx| {
            cx.flow.facts.assume(guard.as_ref(), false);
            Ok(())
        })?;
        self.code.push(Op::If(v.id, a, b));
        self.flow.live = match (left, right) {
            (None, None) => return Ok(true),
            (Some(l), Some(r)) => {
                require!(l == r, cond.at, "inconsistent ownership after if");
                l
            }
            (Some(l), None) => {
                self.flow.facts.assume(guard.as_ref(), true);
                l
            }
            (None, Some(r)) => {
                self.flow.facts.assume(guard.as_ref(), false);
                r
            }
        };
        Ok(false)
    }

    fn cases(&mut self, e: &Expr, patterns: &[Pattern], first: Option<Local>) -> Checked<bool> {
        let x = self.consume(e, None)?;
        let decl = self.world.enumeration(self.module, &x.ty, &e.at)?;
        let mut variants: BTreeMap<_, _> = decl
            .variants
            .iter()
            .enumerate()
            .map(|(tag, (name, ty))| (name, (tag, ty)))
            .collect();
        let mut arms = Vec::new();
        let mut after = None;
        for p in patterns {
            require!(p.ty == x.ty, p.at, "expected a pattern for {}", x.ty);
            let name = &p.variant;
            let (tag, payload) = variants
                .remove(name)
                .ok_or_else(|| format!("{}: duplicate or unknown arm {}::{name}", p.at, p.ty))?;
            let mut binder = None;
            let (body, live) = self.child(&p.body, first, |cx| match (payload, &p.binder) {
                (Some(ty), Some(variable)) => {
                    let v = cx.local(ty, None);
                    binder = Some(v.id);
                    cx.bind(variable, v, &p.at)
                }
                (None, None) => Ok(()),
                (Some(_), _) => Err(format!("{}: bind the payload of {}::{name}", p.at, p.ty)),
                (None, _) => Err(format!("{}: {}::{name} has no payload", p.at, p.ty)),
            })?;
            arms.push(Arm { tag, binder, body });
            // Returning paths have already released their own outer owners.
            // Only paths reaching the continuation must agree.
            if let Some(live) = live {
                if let Some(prior) = &after {
                    require!(prior == &live, p.at, "inconsistent ownership after match");
                } else {
                    after = Some(live);
                }
            }
        }
        if let Some(name) = variants.keys().next() {
            return Err(format!(
                "{}: non-exhaustive match, missing {}::{name}",
                e.at, x.ty
            ));
        }
        self.code.push(Op::Case(x.id, arms));
        match after {
            None => Ok(true),
            Some(live) => {
                self.flow.live = live;
                Ok(false)
            }
        }
    }

    fn counted(
        &mut self,
        name: &str,
        lo: Local,
        hi: Local,
        body: &[Stmt],
        at: &str,
        item: impl FnOnce(&mut Self, Value) -> Value,
    ) -> Checked<()> {
        let index = self.local("u64", None);
        let id = index.id;
        let (code, after) = self.child(body, None, |cx| {
            let value = item(cx, index);
            cx.bind(name, value, at)
        })?;
        if let Some(live) = after {
            require!(
                live == self.flow.live,
                at,
                "loop would consume an outer owner"
            );
        }
        self.code.push(Op::For(id, lo, hi, code));
        Ok(())
    }

    fn each(
        &mut self,
        name: &str,
        mode: &str,
        source: &Expr,
        body: &[Stmt],
        at: &str,
    ) -> Checked<()> {
        let prior = self.held.clone();
        let mut outer = vec![];
        let owner = if mode == "borrow" {
            self.held.insert(self.place_root(source)?);
            let v = self.eval(source)?;
            require!(element(&v.ty).is_some(), at, "expected a collection");
            v
        } else {
            let E::Name(n) = &source.kind else {
                return Err(format!("{}: consume a named buffer", source.at));
            };
            let v = self.read(n, at)?;
            require!(
                buffer(&v.ty).is_some() && v.loan.is_none(),
                at,
                "need an owned buffer"
            );
            require!(
                !self.held.contains(&v.id),
                at,
                "cannot consume a borrowed collection"
            );
            self.flow.live.remove(&v.id);
            outer = mem::take(&mut self.code);
            self.temp(&v.ty, |d| Op::Move(d, v.id))
        };
        let zero = self.temp("u64", |d| Op::Lit(d, 0)).id;
        let len = self.temp("u64", |d| Op::Len(d, owner.id)).id;
        self.counted(name, zero, len, body, at, |cx, i| {
            if mode == "borrow" {
                cx.indexed(&owner, i.id)
            } else {
                // A hidden owner cannot shrink except for these removals.
                cx.temp(buffer(&owner.ty).unwrap(), |d| {
                    Op::Remove(d, owner.id, zero)
                })
            }
        })?;
        if mode == "move" {
            self.code.push(Op::Drop(owner.id));
            self.flow.live.remove(&owner.id);
            let scope = mem::replace(&mut self.code, outer);
            self.code.push(Op::Scope(scope));
        }
        self.held = prior;
        Ok(())
    }

    pub(super) fn block(&mut self, body: &[Stmt], first: Option<Local>) -> Checked<bool> {
        let mut returned = false;
        for (i, stmt) in body.iter().enumerate() {
            let at = &stmt.at;
            require!(!returned, at, "statement after return");
            // A final branch exits this block on every path. Drop its locals
            // inside each arm, before comparing surviving owners.
            let region = first.filter(|_| i + 1 == body.len());
            match &stmt.kind {
                S::Let(n, m, t, e) => self.init(n, *m, t.as_deref(), e, at)?,
                S::Assign(n, e) => {
                    let dst = self.read(n, at)?;
                    require!(
                        dst.mutable && !self.world.owned(&dst.ty),
                        at,
                        "expected a mutable scalar"
                    );
                    let src = self.eval(e)?;
                    self.expect(&src, &dst.ty, &e.at)?;
                    self.code.push(Op::Set(dst.id, src.id));
                }
                S::Effect(name, method, args) => self.effect(name, method, args, at)?,
                S::Match(e, patterns) => returned = self.cases(e, patterns, region)?,
                S::If(cond, yes, no) => returned = self.branch(cond, yes, no, region)?,
                S::For(n, x, y, stmts) => {
                    let lo = self.number(x)?;
                    let hi = self.number(y)?;
                    self.counted(n, lo, hi, stmts, at, |_, idx| idx)?;
                }
                S::Each(n, mode, src, stmts) => self.each(n, mode, src, stmts, at)?,
                S::Return(e) => {
                    let v = self.consume(e, Some(&self.decl.result))?;
                    self.cleanup(0);
                    self.code.push(Op::Ret(v.id));
                    returned = true;
                }
            }
        }
        Ok(returned)
    }
}
