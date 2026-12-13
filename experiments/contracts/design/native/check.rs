//! Check source and lower to locally numbered instructions. One pass over
//! declarations enforces definition order (including the provider chosen at a
//! service site). Each function has an independent set of live whole owners.
use crate::ast::{Decl, Expr, FnDecl, Kind, Module, Stmt, E, S};
use crate::ir::{Block, Data, Enum, Function, Local, Op, Program, Record, Ty};
use std::collections::{BTreeMap, BTreeSet};

type Checked<T> = Result<T, String>;
type Bounds = (u64, u64);

macro_rules! require {
    ($test:expr, $at:expr, $($msg:tt)+) => {
        if !($test) {
            return Err(format!("{}: {}", $at, format_args!($($msg)+)));
        }
    };
}

mod control;
mod expr;
mod facts;
mod policy;
use facts::{Facts, Guard, Rel};
use policy::{Evidence, Policy};

fn buffer(ty: &str) -> Option<&str> {
    ty.strip_prefix("Buffer<")?.strip_suffix('>')
}

fn slice(ty: &str) -> Option<&str> {
    ty.strip_prefix('[')?.strip_suffix(']')
}

fn element(ty: &str) -> Option<&str> {
    buffer(ty).or_else(|| slice(ty))
}

fn distinct<'a>(mut names: impl Iterator<Item = &'a String>) -> bool {
    let mut seen = BTreeSet::new();
    names.all(|s| seen.insert(s))
}

struct World<'a> {
    symbols: BTreeMap<&'a str, (&'a Module, &'a Decl)>,
    owners: BTreeSet<&'a str>,
    ranges: BTreeMap<&'a str, Bounds>,
    providers: &'a BTreeMap<String, String>,
    explicit: bool,
}

impl<'a> World<'a> {
    fn lookup(&self, module: &Module, name: &str, at: &str) -> Checked<&'a Decl> {
        let &(origin, decl) = self
            .symbols
            .get(name)
            .ok_or_else(|| format!("{at}: unknown name {name} (define before use)"))?;
        require!(
            module.name == origin.name || (decl.public && module.uses.contains(&origin.name)),
            at,
            "{name} is private or its module was not imported"
        );
        Ok(decl)
    }

    fn record(&self, module: &Module, ty: &str, at: &str) -> Checked<&'a Record> {
        let decl = self.lookup(module, ty, at)?;
        let Kind::Struct(record, opaque) = &decl.kind else {
            return Err(format!("{at}: expected a record, found {ty}"));
        };
        require!(
            !opaque || self.symbols[ty].0.name == module.name,
            at,
            "{ty} is opaque"
        );
        Ok(record)
    }

    fn enumeration(&self, module: &Module, ty: &str, at: &str) -> Checked<&'a Enum> {
        match &self.lookup(module, ty, at)?.kind {
            Kind::Enum(e) => Ok(e),
            _ => Err(format!("{at}: expected an enum, found {ty}")),
        }
    }

    fn provider(&self, cap: &str, at: &str) -> Checked<&'a FnDecl> {
        if let Some((_, decl)) = self
            .providers
            .get(cap)
            .and_then(|name| self.symbols.get(name.as_str()))
        {
            if let Kind::Fn(f) = &decl.kind {
                if decl.public
                    && f.result == "u64"
                    && matches!(f.params.as_slice(), [(mode,_,ty)] if mode == "value" && ty == "u64")
                {
                    return Ok(f);
                }
            }
        }
        Err(format!(
            "{at}: {cap} needs --provide {cap}=NAME with a preceding pub fn NAME(n: u64) -> u64"
        ))
    }

    fn owned(&self, ty: &str) -> bool {
        buffer(ty).is_some() || self.owners.contains(ty)
    }

    fn validate_type(
        &self,
        module: &Module,
        mut ty: &str,
        mode: &str,
        exported: bool,
        at: &str,
    ) -> Checked<()> {
        if mode != "using" {
            require!(
                mode == "borrow" || slice(ty).is_none(),
                at,
                "a slice can only be borrowed"
            );
            while let Some(t) = element(ty) {
                require!(slice(t).is_none(), at, "cannot store borrowed slices");
                ty = t;
            }
            if matches!(ty, "u64" | "bool") {
                return Ok(());
            }
        }
        let decl = self.lookup(module, ty, at)?;
        let valid = match mode {
            "using" => matches!(decl.kind, Kind::Capability(..)),
            _ => matches!(
                decl.kind,
                Kind::Range(..) | Kind::Struct(..) | Kind::Enum(_)
            ),
        };
        require!(valid, at, "invalid {mode} type {ty}");
        require!(
            !exported || decl.public,
            at,
            "private {ty} in public interface"
        );
        Ok(())
    }

    fn header(&self, module: &Module, f: &FnDecl, decl: &Decl) -> Checked<()> {
        let grants = f.params.iter().filter(|(m, _, _)| m == "using");
        require!(
            distinct(f.params.iter().map(|(_, name, _)| name))
                && distinct(grants.clone().map(|(_, _, ty)| ty)),
            decl.at,
            "duplicate parameter or grant"
        );
        require!(
            f.bang == (grants.count() != 0),
            decl.at,
            "a function with using needs ! and vice versa"
        );
        let exported = decl.public && f.name != "main";
        for (mode, _, ty) in &f.params {
            self.validate_type(module, ty, mode, exported, &decl.at)?;
        }
        self.validate_type(module, &f.result, "value", exported, &decl.at)
    }

    fn entry(&self) -> Checked<()> {
        let Some((
            _,
            Decl {
                public: true,
                kind: Kind::Fn(main),
                at,
            },
        )) = self.symbols.get("main")
        else {
            return Err("entry: expected pub fn main".into());
        };
        let args: Vec<_> = main
            .params
            .iter()
            .filter(|(m, _, _)| m != "using")
            .collect();
        require!(
            main.result == "u64"
                && (args.is_empty()
                    || matches!(args.as_slice(), [(m,_,ty)] if m == "borrow" && ty == "[u64]")),
            at,
            "main accepts optional borrow [u64] and capabilities, returns u64"
        );
        for cap in self.providers.keys() {
            require!(
                matches!(
                    self.symbols.get(cap.as_str()),
                    Some((
                        _,
                        Decl {
                            kind: Kind::Capability(_, _, false),
                            ..
                        }
                    ))
                ),
                "link",
                "unknown query capability {cap}"
            );
            self.provider(cap, "link")?;
        }
        Ok(())
    }
}

pub fn lower_with_policy(
    modules: &[Module],
    providers: &BTreeMap<String, String>,
    explicit: bool,
) -> Checked<(Program, String)> {
    let mut world = World {
        symbols: BTreeMap::new(),
        owners: BTreeSet::new(),
        ranges: BTreeMap::from([("u64", (0, u64::MAX))]),
        providers,
        explicit,
    };
    let mut seen = BTreeSet::new();
    let mut program = Program::default();
    let mut policy = Policy::default();
    for m in modules {
        require!(
            distinct(m.uses.iter()) && m.uses.iter().all(|s| seen.contains(s)),
            m.name,
            "provide each imported module once before its clients"
        );
        require!(seen.insert(&m.name), m.name, "duplicate module");
        for d in &m.decls {
            let at = &d.at;
            let name = match &d.kind {
                Kind::Range(n, ..) | Kind::Capability(n, ..) => n,
                Kind::Struct(r, _) => &r.name,
                Kind::Enum(e) => &e.name,
                Kind::Fn(f) => &f.name,
            };
            require!(
                !matches!(name.as_str(), "Buffer" | "u64" | "bool")
                    && !world.symbols.contains_key(name.as_str()),
                at,
                "duplicate or reserved {name}"
            );
            match &d.kind {
                Kind::Range(_, lo, hi) => {
                    require!(lo <= hi, at, "empty range");
                    world.ranges.insert(name, (*lo, *hi));
                    program.ranges.push((name.clone(), *lo, *hi));
                }
                Kind::Struct(r, _) => {
                    require!(
                        !r.fields.is_empty() && distinct(r.fields.iter().map(|(n, _)| n)),
                        at,
                        "need distinct fields"
                    );
                    for (_, ty) in &r.fields {
                        world.validate_type(m, ty, "value", d.public && name != "main", at)?;
                    }
                    if r.fields.iter().any(|(_, t)| world.owned(t)) {
                        world.owners.insert(name);
                    }
                    for (a, rel, b) in &r.invariants {
                        require!(
                            Rel::parse(rel).is_some()
                                && [a, b].iter().all(|field| r
                                    .fields
                                    .iter()
                                    .any(|(n, t)| n == *field
                                        && world.ranges.contains_key(t.as_str()))),
                            at,
                            "invariants compare two unsigned fields"
                        );
                    }
                    program.types.push(Data::Record(r.clone()));
                }
                Kind::Enum(e) => {
                    require!(
                        !e.variants.is_empty(),
                        at,
                        "enum {name} must have a variant"
                    );
                    require!(
                        distinct(e.variants.iter().map(|(n, _)| n)),
                        at,
                        "duplicate variant in {name}"
                    );
                    // Ownership is a static property of the whole enum, including
                    // its empty variants. The runtime only drops active payloads.
                    for (_, ty) in &e.variants {
                        if let Some(ty) = ty {
                            world.validate_type(m, ty, "value", d.public, at)?;
                            if world.owned(ty) {
                                world.owners.insert(name);
                            }
                        }
                    }
                    program.types.push(Data::Enum(e.clone()));
                }
                Kind::Fn(f) => {
                    world.header(m, f, d)?;
                    let (function, evidence) = Lower::compile(&world, m, f, d.public, at)?;
                    policy.add(&function, evidence);
                    program.functions.push(function);
                }
                Kind::Capability(_, _, output) => {
                    use crate::ir::Capability;
                    program.capabilities.push(if *output {
                        Capability::Output(name.clone())
                    } else {
                        Capability::Query(name.clone(), providers.get(name).cloned())
                    });
                }
            }
            world.symbols.insert(name, (m, d));
        }
    }
    world.entry()?;
    Ok((program, policy.json()))
}

/// References to immutable scalar places can carry facts. A mutable binding
/// never has such a path. The root of a loan, on the other hand, is always
/// the original storage, even after many field selections or nested reads.
#[derive(Clone)]
struct Value {
    id: Local,
    ty: Ty,
    bounds: Bounds,
    path: Option<String>,
    mutable: bool,
    loan: Option<Local>,
}

impl Value {
    fn root(&self) -> Local {
        self.loan.unwrap_or(self.id)
    }
}

#[derive(Clone, Default)]
struct Flow {
    env: BTreeMap<String, Value>,
    live: BTreeSet<Local>,
    facts: Facts,
}

struct Lower<'a> {
    world: &'a World<'a>,
    module: &'a Module,
    decl: &'a FnDecl,
    grants: BTreeMap<String, Ty>,
    held: BTreeSet<Local>,
    locals: Vec<Ty>,
    evidence: Evidence,
    flow: Flow,
    code: Block,
}

impl<'a> Lower<'a> {
    fn compile(
        world: &'a World<'a>,
        module: &'a Module,
        decl: &'a FnDecl,
        public: bool,
        at: &str,
    ) -> Checked<(Function, Evidence)> {
        let mut cx = Self {
            world,
            module,
            decl,
            grants: BTreeMap::new(),
            held: BTreeSet::new(),
            evidence: Evidence::default(),
            locals: vec![],
            flow: Flow::default(),
            code: vec![],
        };
        let mut params = vec![];
        let mut grants = vec![];
        for (mode, name, ty) in &decl.params {
            if mode == "using" {
                grants.push(ty.clone());
                cx.grants.insert(name.clone(), ty.clone());
                continue;
            }
            let borrowed = mode == "borrow" && (world.owned(ty) || slice(ty).is_some());
            let p = cx.local(ty, borrowed.then_some(cx.locals.len()));
            params.push((mode.clone(), p.id, ty.clone()));
            cx.flow.env.insert(name.clone(), p);
        }
        require!(cx.block(&decl.body, None)?, at, "missing return");
        Ok((
            Function {
                name: decl.name.clone(),
                module: module.name.clone(),
                public,
                no_panic: decl.safe,
                grants,
                params,
                result: decl.result.clone(),
                locals: cx.locals,
                body: cx.code,
            },
            cx.evidence,
        ))
    }

    fn local(&mut self, ty: &str, loan: Option<Local>) -> Value {
        let id = self.locals.len();
        self.locals.push(ty.to_owned());
        if self.world.owned(ty) && loan.is_none() {
            self.flow.live.insert(id);
        }
        Value {
            id,
            ty: ty.to_owned(),
            mutable: false,
            loan,
            bounds: self.world.ranges.get(ty).copied().unwrap_or((0, u64::MAX)),
            path: Some(format!("v{id}")),
        }
    }

    fn temp(&mut self, ty: &str, make: impl FnOnce(Local) -> Op) -> Value {
        let v = self.local(ty, None);
        self.code.push(make(v.id));
        v
    }

    fn bind(&mut self, name: &str, v: Value, at: &str) -> Checked<()> {
        require!(
            !self.grants.contains_key(name) && !self.flow.env.contains_key(name),
            at,
            "shadowed binding {name}"
        );
        self.flow.env.insert(name.into(), v);
        Ok(())
    }

    fn read(&self, name: &str, at: &str) -> Checked<Value> {
        let mut v = self
            .flow
            .env
            .get(name)
            .cloned()
            .ok_or_else(|| format!("{at}: unknown binding {name}"))?;
        if self.world.owned(&v.ty) && v.loan.is_none() {
            require!(
                self.flow.live.contains(&v.id),
                at,
                "use of moved owner {name}"
            );
        }
        self.flow.facts.refine(&mut v);
        Ok(v)
    }

    fn writer(&self, name: &str, at: &str) -> Checked<Value> {
        let v = self.read(name, at)?;
        require!(
            v.mutable && v.loan.is_none() && buffer(&v.ty).is_some() && !self.held.contains(&v.id),
            at,
            "{name} is not an available mutable buffer"
        );
        Ok(v)
    }
}

#[cfg(test)]
mod tests;
