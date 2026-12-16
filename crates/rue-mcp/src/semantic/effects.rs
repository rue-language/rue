//! What evaluating some code does, as far as it matters to where the code
//! may go: which locals it reads and writes, whether anything outside them
//! could tell that it ran, and whether it may stop the program.
//!
//! A call does what the function it calls does, and that the calls in it, so
//! `v.len()` is known to only read `v`. The compiler does not say which
//! method of a type that a function builds a call means; then it does what
//! any method of that name does. What is not known acts.

use super::bodies::{Facts, around, is_function, is_place, local_uses};
use super::fields::code;
use super::paths::local_at;
use super::*;
use rue_compiler::unstable::PlaceAccess;
use rue_lexer::TokenKind;

/// What some code does when it is evaluated.
#[derive(Clone, Debug, Default)]
pub(super) struct Effects {
    /// It may do something that shows: print, allocate, run a destructor,
    /// write through a pointer, or leave by `return`, `?` or `break`.
    pub(super) acts: bool,
    /// It may leave the code around it, as by `return` or `?`.
    pub(super) leaves: bool,
    /// It may stop the program, or never end.
    pub(super) traps: bool,
    /// It reads through a pointer.
    pub(super) memory: bool,
    /// The locals it reads and those it writes, lends `inout` or moves, by
    /// where each is bound.
    pub(super) reads: BTreeSet<u32>,
    pub(super) writes: BTreeSet<u32>,
}

/// What evaluating two things in the other order changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Swap {
    Nothing,
    /// Only which of two things that may stop the program does so first.
    Traps,
    /// Only what has happened when the program stops.
    Trap,
    Order,
}

impl Effects {
    fn add(&mut self, other: &Self) {
        self.acts |= other.acts;
        self.leaves |= other.leaves;
        self.traps |= other.traps;
        self.memory |= other.memory;
        self.reads.extend(&other.reads);
        self.writes.extend(&other.writes);
    }

    /// Whether nothing tells if, or how often, it was evaluated.
    pub(super) fn is_calm(&self) -> bool {
        !self.acts && !self.traps && !self.memory && self.writes.is_empty()
    }

    /// What evaluating this and `other` in the other order changes.
    pub(super) fn swap(&self, other: &Self) -> Swap {
        let writes = |one: &Self, two: &Self| {
            let mut written = one.writes.iter();
            written.any(|local| two.reads.contains(local) || two.writes.contains(local))
        };
        if writes(self, other)
            || writes(other, self)
            || self.acts && (other.acts || other.memory)
            || other.acts && self.memory
        {
            Swap::Order
        } else if self.acts && other.traps || other.acts && self.traps {
            Swap::Trap
        } else if self.traps && other.traps {
            Swap::Traps
        } else {
            Swap::Nothing
        }
    }
}

/// Whether `node` is a parameter or local that is written to be a float,
/// whose arithmetic never traps.
fn is_float(node: SyntaxNode<'_>) -> bool {
    let name = node.first_token();
    let local = (node.kind() == SyntaxKind::Path && node.tokens().count() == 1)
        .then(|| super::paths::local_at(node, name.text()))
        .flatten();
    let written = local.and_then(|local| {
        let holder = local.name.parent();
        match holder.kind() {
            SyntaxKind::LetPattern => super::bodies::written_type(holder.parent()?),
            SyntaxKind::Param => super::bodies::written_type(holder),
            _ => None,
        }
    });
    written.is_some_and(|ty| matches!(super::fields::code(ty), "f32" | "f64"))
}

impl Swap {
    /// What to say of code that now runs in the other order, if it may stop
    /// the program.
    pub(super) fn if_stopped(self) -> &'static str {
        match self {
            Self::Traps => "so if both would stop the program, the other one now does",
            _ => "so if one of them stops the program, the other may or may not have run",
        }
    }
}

/// Intrinsics that compute a value from their arguments and do nothing else.
const CALM: &[&str] = &[
    "align_of",
    "arg_count",
    "bitCast",
    "ceil",
    "env_count",
    "floor",
    "import",
    "int_max",
    "int_min",
    "int_to_ptr",
    "offset_of",
    "ptr_offset",
    "ptr_to_int",
    "raw",
    "require_droppable",
    "require_transferable",
    "require_trivially_droppable",
    "round",
    "size_of",
    "sqrt",
    "target_arch",
    "target_data_model",
    "target_os",
    "total_cmp",
    "trunc",
    "wrapping_add",
    "wrapping_mul",
    "wrapping_sub",
];

/// Those that only may stop the program.
const TRAPPING: &[&str] = &["assert", "assert_eq", "assert_ne", "intCast", "panic"];

/// Functions looked into before the rest is taken to act.
const LIMIT: usize = 400;

/// A function, by its file and where its name is.
type Key = (u32, u32);

/// What the functions that some code calls do.
pub(super) struct Judge<'a> {
    analysis: &'a Analysis,
    /// What each call calls, by where its name is written.
    callees: HashMap<Key, Option<Key>>,
    /// The functions and methods of each name, and the names of variants.
    named: HashMap<&'a str, Vec<Key>>,
    variants: HashSet<&'a str>,
    known: HashMap<Key, Effects>,
}

/// What a call calls.
enum Callee {
    /// One of these functions.
    Any(Vec<Key>),
    /// A variant or a type, which are only values.
    Value,
    Unknown,
}

/// What one walk over code found, the calls aside.
#[derive(Default)]
struct Walk {
    effects: Effects,
    calls: Vec<Key>,
}

impl<'a> Judge<'a> {
    /// Look into what `nodes`, of the function in `info` with `facts`, call.
    pub(super) fn new(
        program: &mut Program,
        analysis: &'a Analysis,
        info: &'a FileInfo,
        facts: &Facts,
        nodes: &[SyntaxNode<'a>],
    ) -> Result<Self, Refusal> {
        let mut callees = HashMap::new();
        for site in analysis.sites.iter().filter(|site| site.role == "call") {
            let declared = analysis.declaration_names.get(&site.target);
            let key = declared.map(|(file, start, _)| (*file, *start));
            callees.insert((site.file, site.start), key);
        }
        let mut named: HashMap<&str, Vec<Key>> = HashMap::new();
        let mut variants = HashSet::new();
        for info in &analysis.files {
            let Some(tree) = info.tree() else { continue };
            for node in super::introduce::descendants(tree.root()) {
                let name = || direct_tokens(node).find(is_ident);
                match node.kind() {
                    SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::ExternFn => {
                        if let Some(name) = name() {
                            let key = (info.file, name.text_range().start);
                            named.entry(name.text()).or_default().push(key);
                        }
                    }
                    SyntaxKind::Variant => variants.extend(name().map(|name| name.text())),
                    _ => {}
                }
            }
        }
        let mut judge = Self {
            analysis,
            callees,
            named,
            variants,
            known: HashMap::new(),
        };

        // Each function's own effects and calls, level by level.
        let mut found: BTreeMap<Key, Walk> = BTreeMap::new();
        let mut next = judge.walk(info, facts, nodes).calls;
        while !next.is_empty() {
            next.sort_unstable();
            next.dedup();
            next.retain(|key| !found.contains_key(key));
            let mut functions = Vec::new();
            for key in std::mem::take(&mut next) {
                let function = judge.function(key).filter(|_| found.len() < LIMIT);
                match function {
                    Some((info, node)) if super::bodies::body_of(node).is_some() => {
                        found.insert(key, Walk::default());
                        functions.push((key, info, node));
                    }
                    _ => {
                        let mut unknown = Walk::default();
                        unknown.effects.acts = true;
                        found.insert(key, unknown);
                    }
                }
            }
            let asked = functions.iter().map(|(_, info, node)| (*info, *node));
            let facts = Facts::several(program, analysis, &asked.collect::<Vec<_>>())?;
            for ((key, info, node), facts) in functions.into_iter().zip(facts) {
                let body = super::bodies::body_of(node).expect("has one");
                // One that was not analysed is not called by code that was,
                // unless the compiler ran it.
                if facts.is_empty() && child_nodes(body).next().is_some() {
                    found.get_mut(&key).expect("added").effects.acts = true;
                    continue;
                }
                let walk = judge.walk(info, &facts, &[body]);
                next.extend(&walk.calls);
                found.insert(key, walk);
            }
        }
        // What a function calls it does.
        loop {
            let mut changed = false;
            for key in found.keys().copied().collect::<Vec<_>>() {
                let mut effects = found[&key].effects.clone();
                for called in &found[&key].calls {
                    let called = &found[called].effects;
                    effects.acts |= called.acts;
                    effects.memory |= called.memory;
                    effects.traps |= called.traps;
                }
                let before = &found[&key].effects;
                if (before.acts, before.memory, before.traps)
                    != (effects.acts, effects.memory, effects.traps)
                {
                    changed = true;
                    found.get_mut(&key).expect("is one").effects = effects;
                }
            }
            if !changed {
                break;
            }
        }
        judge.known = found
            .into_iter()
            .map(|(key, walk)| (key, walk.effects))
            .collect();
        Ok(judge)
    }

    fn function(&self, (file, start): Key) -> Option<(&'a FileInfo, SyntaxNode<'a>)> {
        let info = self.analysis.file(file)?;
        let name = info.tree()?.token_at_offset(start)?;
        Some((info, around(name.parent(), is_function)?))
    }

    /// What evaluating `nodes`, one after the other, does.
    pub(super) fn of(
        &self,
        info: &'a FileInfo,
        facts: &Facts,
        nodes: &[SyntaxNode<'a>],
    ) -> Effects {
        let Walk { mut effects, calls } = self.walk(info, facts, nodes);
        for call in calls {
            match self.known.get(&call) {
                Some(known) => {
                    effects.acts |= known.acts;
                    effects.memory |= known.memory;
                    effects.traps |= known.traps;
                }
                None => effects.acts = true,
            }
        }
        effects
    }

    fn callee(&self, info: &FileInfo, call: SyntaxNode<'a>) -> Callee {
        let Some((start, end)) = name_before(call, is_arg_list) else {
            return Callee::Unknown;
        };
        if let Some(Some(key)) = self.callees.get(&(info.file, start)) {
            return Callee::Any(vec![*key]);
        }
        let name = &info.text()[start as usize..end as usize];
        // A `fn` parameter.
        if call.kind() == SyntaxKind::Call && local_at(call, name).is_some() {
            return Callee::Unknown;
        }
        match self.named.get(name) {
            Some(all) => {
                let analysed = all.iter().copied().filter(|key| {
                    self.function(*key).is_some_and(|(info, node)| {
                        let body = super::bodies::body_of(node);
                        body.is_some_and(|body| {
                            child_nodes(body).next().is_none()
                                || super::fields::is_analysed(
                                    self.analysis,
                                    info,
                                    child_nodes(body).next().unwrap_or(body),
                                )
                        })
                    })
                });
                let analysed = analysed.collect::<Vec<_>>();
                if analysed.is_empty() {
                    Callee::Unknown
                } else {
                    Callee::Any(analysed)
                }
            }
            None if self.variants.contains(name) || name == "len" => Callee::Value,
            None => Callee::Unknown,
        }
    }

    fn walk(&self, info: &'a FileInfo, facts: &Facts, nodes: &[SyntaxNode<'a>]) -> Walk {
        let mut found = Walk::default();
        let Some(tree) = info.tree() else {
            found.effects.acts = true;
            return found;
        };
        let does = &mut found.effects;
        let mut queue = nodes.to_vec();
        while let Some(node) = queue.pop() {
            let own = nodes.contains(&node);
            // What is made and not given on is dropped here, and so may be
            // what a call or a block takes.
            if !own && !is_place(node) && facts.drops(node) {
                does.acts = true;
            }
            match node.kind() {
                SyntaxKind::Type
                | SyntaxKind::Pattern
                | SyntaxKind::LetPattern
                | SyntaxKind::TypeLit
                | SyntaxKind::ArrayLength => continue,
                SyntaxKind::Literal
                | SyntaxKind::Paren
                | SyntaxKind::Path
                | SyntaxKind::FieldAccess
                | SyntaxKind::StructLit
                | SyntaxKind::FieldInit
                | SyntaxKind::ArrayLit
                | SyntaxKind::If
                | SyntaxKind::Match
                | SyntaxKind::MatchArm
                | SyntaxKind::Block
                | SyntaxKind::ExprStatement => {}
                SyntaxKind::ArgList => {
                    let given = |node: &SyntaxNode<'a>| {
                        previous_token(tree, node.first_token()).is_none_or(|before| {
                            !matches!(before.kind(), TokenKind::Borrow | TokenKind::Inout)
                        })
                    };
                    does.acts |= child_nodes(node).any(|one| given(&one) && facts.drops(one));
                }
                SyntaxKind::Let => does.acts |= !own && facts.drops_local(node),
                SyntaxKind::Assign => {
                    let plain = direct_tokens(node).any(|token| token.kind() == TokenKind::Eq);
                    does.traps |= !plain;
                    does.acts |= child_nodes(node)
                        .last()
                        .is_some_and(|value| facts.drops(value));
                }
                SyntaxKind::Unary => {
                    let literal = child_nodes(node)
                        .next()
                        .is_some_and(|inner| inner.kind() == SyntaxKind::Literal);
                    does.traps |= node.first_token().text() == "-"
                        && !literal
                        && !child_nodes(node).all(is_float);
                }
                SyntaxKind::Binary => {
                    does.traps |= direct_tokens(node).any(|token| {
                        matches!(token.text(), "+" | "-" | "*" | "/" | "%" | "<<" | ">>")
                    });
                }
                SyntaxKind::Index => does.traps = true,
                SyntaxKind::While | SyntaxKind::Loop | SyntaxKind::For => does.traps = true,
                SyntaxKind::Try => {
                    does.leaves = true;
                }
                SyntaxKind::Jump => {
                    does.leaves = true;
                }
                SyntaxKind::PrefixedBlock => {}
                SyntaxKind::Intrinsic => {
                    let name = node
                        .tokens()
                        .take(2)
                        .map(|token| token.text().trim_start_matches('@'))
                        .find(|text| !text.is_empty())
                        .unwrap_or("");
                    match name {
                        name if CALM.contains(&name) => {}
                        name if TRAPPING.contains(&name) => does.traps = true,
                        "ptr_read" => does.memory = true,
                        _ => does.acts = true,
                    }
                }
                SyntaxKind::Call | SyntaxKind::MethodCall => {
                    // A receiver that is given away.
                    let receiver = child_nodes(node)
                        .next()
                        .filter(|_| node.kind() == SyntaxKind::MethodCall);
                    does.acts |= receiver.is_some_and(|receiver| {
                        is_place(receiver)
                            && facts.drops(receiver)
                            && facts
                                .accesses(receiver.text_range().start)
                                .iter()
                                .any(|(access, _)| *access == PlaceAccess::Move)
                    });
                    match self.callee(info, node) {
                        Callee::Any(some) => found.calls.extend(some),
                        Callee::Value => {}
                        Callee::Unknown => does.acts = true,
                    }
                }
                _ => does.acts = true,
            }
            queue.extend(child_nodes(node));
        }
        // In a function that is called they only end it.
        let body = nodes.iter().all(|node| {
            node.kind() == SyntaxKind::Block
                && node
                    .parent()
                    .is_some_and(|parent| is_function(parent.kind()))
        });
        if body {
            does.leaves = false;
        }
        does.acts |= does.leaves;
        for used in local_uses(tree, nodes) {
            let bound_at = used.bound_at();
            if nodes
                .iter()
                .any(|node| node.text_range().contains(&bound_at))
            {
                continue;
            }
            let mut accesses = facts.accesses(used.start());
            let target = around(used.token.parent(), |kind| kind == SyntaxKind::Assign)
                .and_then(|assign| child_nodes(assign).next())
                .is_some_and(|place| place.text_range().start == used.start());
            let before = previous_token(tree, used.token);
            if target || before.is_some_and(|before| before.kind() == TokenKind::Inout) {
                accesses.insert((PlaceAccess::Write, false));
            }
            if accesses.iter().any(|(access, _)| {
                matches!(
                    access,
                    PlaceAccess::Write | PlaceAccess::Inout | PlaceAccess::Move
                )
            }) {
                does.writes.insert(bound_at);
            }
            if accesses.is_empty()
                || accesses
                    .iter()
                    .any(|(access, _)| *access != PlaceAccess::Write)
            {
                does.reads.insert(bound_at);
            }
        }
        found
    }
}

// --- Where in the code something is evaluated ---------------------------------------

/// How the code of a statement gets to an expression in it.
#[derive(Default)]
pub(super) struct Route<'a> {
    /// What is evaluated before it.
    pub(super) before: Vec<SyntaxNode<'a>>,
    /// Whether an element is looked up before it.
    pub(super) looks_up: bool,
    /// Whether the statement may end without evaluating it.
    pub(super) sometimes: bool,
    /// The loops that evaluate it again.
    pub(super) loops: Vec<SyntaxNode<'a>>,
}

impl<'a> Route<'a> {
    /// The way from the start of `whole` to `node` in it.
    pub(super) fn to(
        tree: &'a SyntaxTree,
        facts: &Facts,
        whole: SyntaxNode<'a>,
        node: SyntaxNode<'a>,
    ) -> Self {
        let mut route = Self::default();
        let mut inner = node;
        while inner != whole {
            let Some(outer) = inner.parent() else { break };
            let children = child_nodes(outer).collect::<Vec<_>>();
            let index = children.iter().position(|child| *child == inner);
            let index = index.unwrap_or(0);
            match outer.kind() {
                SyntaxKind::If | SyntaxKind::Match => {
                    route.sometimes |= index > 0;
                    route.before.extend(children.first().filter(|_| index > 0));
                }
                SyntaxKind::MatchArm => route.sometimes = true,
                SyntaxKind::While => {
                    route.loops.push(outer);
                    route.sometimes |= index > 0;
                    route.before.extend(&children[..index]);
                }
                SyntaxKind::Loop => route.loops.push(outer),
                SyntaxKind::For => {
                    if index + 1 == children.len() {
                        route.loops.push(outer);
                        route.sometimes = true;
                    }
                    route.before.extend(&children[1.min(index)..index]);
                }
                SyntaxKind::Assign => {
                    let compound = !direct_tokens(outer).any(|one| one.kind() == TokenKind::Eq);
                    // `a[i] = v` evaluates `v` first, `a[i] += v` does `a[i]`.
                    if compound {
                        route.before.extend(&children[..index]);
                    } else {
                        route.before.extend(&children[index + 1..]);
                    }
                }
                kind => {
                    route.sometimes |= kind == SyntaxKind::Binary
                        && index > 0
                        && direct_tokens(outer).any(|token| {
                            matches!(token.kind(), TokenKind::AmpAmp | TokenKind::PipePipe)
                        });
                    for (at, child) in children[..index].iter().enumerate() {
                        let lent = match kind {
                            SyntaxKind::ArgList => previous_token(tree, child.first_token())
                                .is_some_and(|before| {
                                    matches!(before.kind(), TokenKind::Borrow | TokenKind::Inout)
                                }),
                            SyntaxKind::MethodCall => {
                                let accesses = facts.accesses(child.text_range().start);
                                at == 0
                                    && !accesses.is_empty()
                                    && accesses.iter().all(|(access, _)| {
                                        matches!(access, PlaceAccess::Borrow | PlaceAccess::Inout)
                                    })
                            }
                            _ => false,
                        };
                        // A place is lent to the call when the rest is there.
                        if lent && is_place(*child) {
                            for one in super::introduce::descendants(*child) {
                                if one.kind() == SyntaxKind::Index {
                                    route.looks_up = true;
                                    route.before.extend(child_nodes(one).nth(1));
                                }
                            }
                        } else {
                            route.before.push(*child);
                        }
                    }
                }
            }
            inner = outer;
        }
        route
    }

    /// What happens before it is evaluated, with the `statements` before.
    pub(super) fn effects(
        &self,
        judge: &Judge<'a>,
        info: &'a FileInfo,
        facts: &Facts,
        statements: &[SyntaxNode<'a>],
    ) -> Effects {
        let nodes = statements.iter().chain(&self.before).copied();
        // Each on its own: a local one of them binds is not the others'.
        let mut all = Effects::default();
        for node in nodes.chain(self.loops.iter().copied()) {
            all.add(&judge.of(info, facts, &[node]));
        }
        all.traps |= self.looks_up;
        all
    }

    /// Whether what comes before may leave without evaluating it.
    pub(super) fn is_skipped(
        &self,
        judge: &Judge<'a>,
        info: &'a FileInfo,
        facts: &Facts,
        statements: &[SyntaxNode<'a>],
    ) -> bool {
        let mut nodes = statements.iter().chain(&self.before);
        self.sometimes || nodes.any(|node| judge.of(info, facts, &[*node]).leaves)
    }
}

/// The text of `node` without what is between its tokens, to compare code by.
pub(super) fn spelled<'t>(node: SyntaxNode<'t>) -> Vec<&'t str> {
    node.tokens().map(|token| token.text()).collect()
}

/// Whether `node` is written as `code` is.
pub(super) fn same_code(node: SyntaxNode<'_>, wanted: &[&str]) -> bool {
    code(node).len() >= wanted.len()
        && node
            .tokens()
            .map(|token| token.text())
            .eq(wanted.iter().copied())
}
