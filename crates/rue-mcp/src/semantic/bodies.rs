//! What the tools that move code out of a function and into one need to know
//! of it: the part a caller names, the locals it uses and what it does with
//! each, and how the type of a value is written in some file.

use super::fields::{Items, code, first_line, path_of};
use super::introduce::{descendants, line_indent};
use super::patch::Scope;
use super::paths::{Binder, directory, local_at};
use super::*;
use rue_compiler::unstable::{
    BodyFacts, BodyType, PlaceAccess, ResolvedDeclaration, ResolvedType, ResolvedTypeShape,
    ResolvedTypeSlot,
};
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;

pub(super) fn is_function(kind: SyntaxKind) -> bool {
    matches!(
        kind,
        SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::Test | SyntaxKind::DropFn
    )
}

/// The nearest of the nodes around `node`, itself first, that `wanted` takes.
pub(super) fn around<'t>(
    node: SyntaxNode<'t>,
    wanted: impl Fn(SyntaxKind) -> bool,
) -> Option<SyntaxNode<'t>> {
    std::iter::successors(Some(node), |node| node.parent()).find(|node| wanted(node.kind()))
}

/// The body of a function, method or test.
pub(super) fn body_of(function: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    child_nodes(function)
        .filter(|child| child.kind() == SyntaxKind::Block)
        .last()
}

/// Whether `node` is an expression.
pub(super) fn is_expression(node: SyntaxNode<'_>) -> bool {
    use SyntaxKind as K;
    matches!(
        node.kind(),
        K::Literal
            | K::Paren
            | K::Unary
            | K::Binary
            | K::Path
            | K::Call
            | K::MethodCall
            | K::FieldAccess
            | K::Index
            | K::Try
            | K::StructLit
            | K::ArrayLit
            | K::Intrinsic
            | K::TypeLit
            | K::PrefixedBlock
            | K::If
            | K::While
            | K::For
            | K::Loop
            | K::Match
            | K::Block
            | K::Jump
    )
}

/// Whether `node` names a place: a variable, or a field or element of one.
pub(super) fn is_place(node: SyntaxNode<'_>) -> bool {
    match node.kind() {
        SyntaxKind::Path => true,
        SyntaxKind::FieldAccess | SyntaxKind::Index | SyntaxKind::Paren => {
            child_nodes(node).next().is_some_and(is_place)
        }
        _ => false,
    }
}

/// The first name of the place or path `node`.
pub(super) fn root_of(node: SyntaxNode<'_>) -> Option<SyntaxToken<'_>> {
    let mut node = node;
    while node.kind() != SyntaxKind::Path {
        node = child_nodes(node).next()?;
    }
    Some(node.first_token())
}

/// Where the locals are whose address `node` takes.
pub(super) fn addressed(node: SyntaxNode<'_>) -> Vec<u32> {
    descendants(node)
        .into_iter()
        .filter(|node| {
            let text = code(*node);
            node.kind() == SyntaxKind::Intrinsic
                && (text.starts_with("@raw(") || text.starts_with("@raw_mut("))
        })
        .filter_map(|node| root_of(descendants(node).into_iter().find(|node| is_place(*node))?))
        .map(|root| root.text_range().start)
        .collect()
}

/// The source text of `range` in `info`.
pub(super) fn slice(info: &FileInfo, (start, end): (u32, u32)) -> &str {
    &info.text()[start as usize..end as usize]
}

// --- The part of a function a call names -----------------------------------------

/// How a call says which part it means.
pub(super) enum Part<'a> {
    Snippet(&'a str),
    Between(&'a str, &'a str),
    Lines(usize, usize),
}

impl<'a> Part<'a> {
    pub(super) fn parse(arguments: &'a Map<String, Value>) -> Result<Self, Refusal> {
        let bad = |message: &str| Refusal::new("bad-arguments", message.to_owned());
        let text = |key: &str| match arguments.get(key) {
            None => Ok(None),
            Some(Value::String(text)) if !text.trim().is_empty() => Ok(Some(text.as_str())),
            Some(_) => Err(bad(&format!("{key} must be some of the function's text"))),
        };
        let lines = match arguments.get("lines") {
            None => None,
            Some(lines) => {
                let numbers = lines.as_array().and_then(|lines| {
                    let lines = lines.iter().map(Value::as_u64);
                    lines.collect::<Option<Vec<_>>>()
                });
                match numbers.as_deref() {
                    Some([first, last]) if 1 <= *first && first <= last => {
                        Some((*first as usize, *last as usize))
                    }
                    _ => {
                        return Err(bad(
                            "lines must be [first, last], the file's line numbers as show gives them",
                        ));
                    }
                }
            }
        };
        match (text("snippet")?, text("from")?, text("to")?, lines) {
            (Some(snippet), None, None, None) => Ok(Self::Snippet(snippet)),
            (None, Some(from), Some(to), None) => Ok(Self::Between(from, to)),
            (None, None, None, Some((first, last))) => Ok(Self::Lines(first, last)),
            _ => Err(bad(
                "say which part with one of snippet, from with to, or lines",
            )),
        }
    }

    /// Where it is in `item`, from its first token to its last.
    fn locate(&self, info: &FileInfo, item: SyntaxNode<'_>) -> Result<(u32, u32), Refusal> {
        let range = item.text_range();
        let scope = |start: u32| Scope {
            file: info.text(),
            start: start as usize,
            end: range.end as usize,
        };
        let (start, end) = match self {
            Self::Snippet(snippet) => scope(super::db::extent_start(item)).one(snippet)?,
            Self::Between(from, to) => {
                let (start, _) = scope(super::db::extent_start(item)).one(from)?;
                let (_, end) = scope(start as u32).first(to)?;
                (start, end)
            }
            Self::Lines(first, last) => {
                let line = |number: usize| {
                    let start = info.line_starts.get(number - 1).copied();
                    start.map_or(info.text().len(), |start| start as usize)
                };
                (line(*first), line(*last + 1))
            }
        };
        let tokens = item
            .tokens()
            .map(|token| token.text_range())
            .filter(|token| start <= token.start as usize && token.end as usize <= end)
            .collect::<Vec<_>>();
        match tokens.as_slice() {
            [] => Err(Refusal::new(
                "nothing-selected",
                "there is no code of the function there",
            )),
            [one] => Ok((one.start, one.end)),
            [first, .., last] => Ok((first.start, last.end)),
        }
    }
}

/// Whole statements of one block, or one expression.
pub(super) struct Selection<'a> {
    pub(super) info: &'a FileInfo,
    /// The innermost function around it.
    pub(super) function: SyntaxNode<'a>,
    pub(super) nodes: Vec<SyntaxNode<'a>>,
    /// The block, when it is whole statements, with or without its value.
    pub(super) block: Option<SyntaxNode<'a>>,
}

impl<'a> Selection<'a> {
    /// What `part` names in `item`.
    pub(super) fn find(
        info: &'a FileInfo,
        item: SyntaxNode<'a>,
        part: &Part<'_>,
    ) -> Result<Self, Refusal> {
        let (start, end) = part.locate(info, item)?;
        Self::at(info, start, end)
    }

    /// What is from `start` to `end`.
    fn at(info: &'a FileInfo, start: u32, end: u32) -> Result<Self, Refusal> {
        let tree = info
            .tree()
            .ok_or_else(|| Refusal::new("no-tree", "the file has no syntax tree"))?;
        // A statement's `;` may be left out.
        let closed = tree
            .token_at_offset(end - 1)
            .and_then(|token| next_token(tree, token))
            .filter(|next| next.kind() == TokenKind::Semi)
            .map(|next| next.text_range().end);
        let ends = [Some(end), closed];
        let mut nearest = None;
        for end in ends.into_iter().flatten() {
            let Some(mut node) = tree.covering_node(start..end) else {
                continue;
            };
            while let Some(parent) = node
                .parent()
                .filter(|parent| parent.text_range() == node.text_range())
            {
                node = parent;
            }
            nearest.get_or_insert(node);
            // The braces of a body are not the caller's to replace.
            if node.kind() == SyntaxKind::Block
                && node.text_range() == (start..end)
                && node.parent().is_some_and(|parent| {
                    matches!(
                        parent.kind(),
                        SyntaxKind::If
                            | SyntaxKind::While
                            | SyntaxKind::For
                            | SyntaxKind::Loop
                            | SyntaxKind::PrefixedBlock
                    ) || is_function(parent.kind())
                })
            {
                let nodes = child_nodes(node).collect::<Vec<_>>();
                return Self::new(info, nodes, Some(node));
            }
            let whole = node.text_range() == (start..end);
            let block = if whole { node.parent() } else { Some(node) };
            if let Some(block) = block.filter(|block| block.kind() == SyntaxKind::Block) {
                let nodes = child_nodes(block)
                    .filter(|child| {
                        let range = child.text_range();
                        start <= range.start && range.end <= end
                    })
                    .collect::<Vec<_>>();
                if let (Some(first), Some(last)) = (nodes.first(), nodes.last())
                    && first.text_range().start == start
                    && last.text_range().end == end
                {
                    return Self::new(info, nodes, Some(block));
                }
            }
            if whole && is_expression(node) {
                return Self::new(info, vec![node], None);
            }
        }
        let mut refusal = Refusal::new(
            "not-a-whole-part",
            "that is neither whole statements of one block nor one expression; detail.nearest is the smallest that holds it",
        );
        if let Some(node) = nearest {
            let range = node.text_range();
            refusal = refusal.with(json!({
                "selected": first_line(slice(info, (start, end))),
                "nearest": first_line(code(node)),
                "lines": [info.line_col(range.start).0, info.line_col(range.end).0],
            }));
        }
        Err(refusal)
    }

    /// The first whole part that is written as `snippet`, on `line` if one is
    /// given.
    pub(super) fn first(
        info: &'a FileInfo,
        item: SyntaxNode<'a>,
        snippet: &str,
        line: Option<u32>,
    ) -> Result<Self, Refusal> {
        let scope = Scope {
            file: info.text(),
            start: super::db::extent_start(item) as usize,
            end: item.text_range().end as usize,
        };
        let mut refusal = None;
        for (start, end) in scope.code(snippet)? {
            if line.is_some_and(|line| info.line_col(start as u32).0 != line) {
                continue;
            }
            match Self::at(info, start as u32, end as u32) {
                Ok(found) => return Ok(found),
                Err(refused) => refusal = Some(refused),
            }
        }
        Err(refusal.unwrap_or_else(|| {
            Refusal::new(
                "no-match",
                "the snippet is not on that line of the function",
            )
        }))
    }

    fn new(
        info: &'a FileInfo,
        nodes: Vec<SyntaxNode<'a>>,
        block: Option<SyntaxNode<'a>>,
    ) -> Result<Self, Refusal> {
        let empty = || Refusal::new("nothing-selected", "there is no code of the function there");
        let first = *nodes.first().ok_or_else(empty)?;
        let function = around(first, is_function)
            .filter(|function| {
                let body = body_of(*function).map(|body| body.text_range());
                body.is_some_and(|body| body.start <= first.text_range().start)
            })
            .ok_or_else(|| {
                Refusal::new("not-in-a-body", "that is not in the body of a function")
            })?;
        Ok(Self {
            info,
            function,
            nodes,
            block,
        })
    }

    pub(super) fn range(&self) -> (u32, u32) {
        let (first, last) = (self.nodes[0], self.nodes[self.nodes.len() - 1]);
        (first.text_range().start, last.text_range().end)
    }

    pub(super) fn holds(&self, at: u32) -> bool {
        let (start, end) = self.range();
        start <= at && at < end
    }

    pub(super) fn descendants(&self) -> Vec<SyntaxNode<'a>> {
        self.nodes
            .iter()
            .flat_map(|node| descendants(*node))
            .collect()
    }
}

// --- Text that moves -----------------------------------------------------------

/// What to write in place of some text: where that ends, and the new text.
pub(super) type Changes = BTreeMap<u32, (u32, String)>;

/// Source text in a new place, and where each piece of it was.
#[derive(Default)]
pub(super) struct Moved {
    pub(super) text: String,
    /// Where it was, its length, and where it is in `text`.
    pub(super) pieces: Vec<(u32, u32, u32)>,
    /// Where the text of each change is in `text`, by where the change was.
    pub(super) changed: BTreeMap<u32, u32>,
}

impl Moved {
    /// Add `range` of `text`, its lines after the first moved from the
    /// indentation of the line it starts on to `indent`, with `changes` made.
    pub(super) fn add(
        &mut self,
        text: &str,
        (start, end): (u32, u32),
        indent: &str,
        changes: &Changes,
    ) {
        let base = line_indent(text, start).len();
        let mut at = start as usize;
        for (index, line) in text[start as usize..end as usize]
            .split_inclusive('\n')
            .enumerate()
        {
            let mut kept = line;
            if index > 0 {
                let blanks = line.len() - line.trim_start_matches([' ', '\t']).len();
                kept = &line[blanks.min(base)..];
                if kept.trim().is_empty() {
                    kept = kept.trim_start_matches([' ', '\t']);
                } else {
                    self.text.push_str(indent);
                }
            }
            let mut from = at + line.len() - kept.len();
            at += line.len();
            for (&change, (until, new)) in changes.range(from as u32..at as u32) {
                self.keep(text, from, change as usize);
                self.changed.insert(change, self.text.len() as u32);
                self.text.push_str(new);
                from = *until as usize;
            }
            self.keep(text, from, at);
        }
    }

    fn keep(&mut self, text: &str, from: usize, to: usize) {
        if from < to {
            let at = self.text.len() as u32;
            self.pieces.push((from as u32, (to - from) as u32, at));
            self.text.push_str(&text[from..to]);
        }
    }

    /// Leave the names at `starts` out of what is said to have moved: they
    /// mean something else now.
    pub(super) fn without(&mut self, names: &[(u32, u32)]) {
        for (start, end) in names {
            let mut split = Vec::new();
            for (from, len, at) in self.pieces.drain(..) {
                if *start >= from + len || *end <= from {
                    split.push((from, len, at));
                    continue;
                }
                if from < *start {
                    split.push((from, start - from, at));
                }
                if *end < from + len {
                    split.push((*end, from + len - end, at + end - from));
                }
            }
            self.pieces = split;
        }
    }
}

/// Whether what `node` gives is what its function returns.
pub(super) fn gives_result(node: SyntaxNode<'_>) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    let last = child_nodes(parent).last() == Some(node);
    match parent.kind() {
        SyntaxKind::Function | SyntaxKind::Method => last,
        SyntaxKind::Block => last && gives_result(parent),
        SyntaxKind::If => child_nodes(parent).next() != Some(node) && gives_result(parent),
        SyntaxKind::MatchArm => last && parent.parent().is_some_and(gives_result),
        SyntaxKind::PrefixedBlock => {
            parent.first_token().text() == "checked" && gives_result(parent)
        }
        _ => false,
    }
}

/// Whether `node` is a statement that returns.
pub(super) fn is_return(node: SyntaxNode<'_>) -> bool {
    match node.kind() {
        SyntaxKind::ExprStatement => child_nodes(node).next().is_some_and(is_return),
        SyntaxKind::Jump => node.first_token().text() == "return",
        _ => false,
    }
}

/// Whether `node` runs whenever the one of `whole` it is in does.
pub(super) fn always_runs(node: SyntaxNode<'_>, whole: &[SyntaxNode<'_>]) -> bool {
    let mut inner = node;
    while let Some(parent) = inner.parent() {
        if whole.contains(&inner) {
            return true;
        }
        let first = child_nodes(parent).next() == Some(inner);
        let sometimes = match parent.kind() {
            SyntaxKind::If | SyntaxKind::Match | SyntaxKind::MatchArm | SyntaxKind::For => !first,
            SyntaxKind::While | SyntaxKind::Loop => true,
            SyntaxKind::Binary => {
                !first
                    && direct_tokens(parent).any(|token| {
                        matches!(token.kind(), TokenKind::AmpAmp | TokenKind::PipePipe)
                    })
            }
            _ => false,
        };
        if sometimes {
            return false;
        }
        inner = parent;
    }
    true
}

/// The type written in `node`, a parameter, a `let` or a function.
pub(super) fn written_type(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    child_nodes(node).find(|child| child.kind() == SyntaxKind::Type)
}

// --- Locals ---------------------------------------------------------------------------

/// A name used for a local, or `self`.
#[derive(Clone, Copy)]
pub(super) struct LocalUse<'a> {
    pub(super) token: SyntaxToken<'a>,
    /// Where its binder's name is; where `self` is declared for `self`.
    pub(super) binder: SyntaxToken<'a>,
}

impl LocalUse<'_> {
    pub(super) fn start(&self) -> u32 {
        self.token.text_range().start
    }

    pub(super) fn bound_at(&self) -> u32 {
        self.binder.text_range().start
    }
}

/// The `self` a method declares.
pub(super) fn receiver(function: SyntaxNode<'_>) -> Option<SyntaxToken<'_>> {
    let body = body_of(function)?.text_range().start;
    direct_tokens(function)
        .take_while(|token| token.text_range().start < body)
        .find(|token| token.kind() == TokenKind::SelfValue)
}

/// Every use of a local, a parameter or `self` in `nodes`.
pub(super) fn local_uses<'a>(tree: &'a SyntaxTree, nodes: &[SyntaxNode<'a>]) -> Vec<LocalUse<'a>> {
    let mut uses = Vec::new();
    for token in nodes.iter().flat_map(|node| node.tokens()) {
        if token.kind() == TokenKind::SelfValue {
            let method = around(token.parent(), is_function);
            let binder = method.and_then(receiver);
            uses.extend(binder.map(|binder| LocalUse { token, binder }));
        } else if super::paths::is_use(tree, token)
            && let Some(Binder { name: binder, .. }) = local_at(token.parent(), token.text())
        {
            uses.push(LocalUse { token, binder });
        }
    }
    uses
}

/// What declares the local whose name is at `binder`: a parameter, a `let`,
/// a match arm or a `for`.
pub(super) fn holder_of(binder: SyntaxToken<'_>) -> Option<SyntaxNode<'_>> {
    around(binder.parent(), |kind| {
        matches!(
            kind,
            SyntaxKind::Param | SyntaxKind::Let | SyntaxKind::MatchArm | SyntaxKind::For
        )
    })
}

/// Whether a parameter is `comptime`.
pub(super) fn is_comptime(param: SyntaxNode<'_>) -> bool {
    param.kind() == SyntaxKind::Param
        && direct_tokens(param).any(|token| token.kind() == TokenKind::Comptime)
}

/// Whether the name of a `let` at `binder` is declared `mut`.
pub(super) fn is_mut(tree: &SyntaxTree, binder: SyntaxToken<'_>) -> bool {
    previous_token(tree, binder).is_some_and(|before| before.kind() == TokenKind::Mut)
}

/// What the compiler found in the analysed instances of one function.
pub(super) struct Facts {
    pub(super) bodies: Vec<BodyFacts>,
    /// The expressions and the locals whose type has a destructor.
    dropped: HashSet<(u32, u32)>,
    dropped_locals: HashSet<(u32, u32)>,
}

impl Facts {
    /// The facts of `function`, in `info`, asked of the compiler.
    pub(super) fn of(
        program: &mut Program,
        analysis: &Analysis,
        info: &FileInfo,
        function: SyntaxNode<'_>,
    ) -> Result<Self, Refusal> {
        if body_of(function).is_none() {
            return Err(Refusal::new("no-tree", "the function has no body"));
        }
        let mut found = Self::several(program, analysis, &[(info, function)])?;
        Ok(found.pop().expect("one for each"))
    }

    /// The facts of each of `functions`.
    pub(super) fn several(
        program: &mut Program,
        analysis: &Analysis,
        functions: &[(&FileInfo, SyntaxNode<'_>)],
    ) -> Result<Vec<Self>, Refusal> {
        let ranges = functions.iter().map(|(info, function)| {
            let body = body_of(*function).map(|body| body.text_range());
            (info.file, body.unwrap_or(function.text_range()))
        });
        let ranges = ranges.collect::<Vec<_>>();
        // A body is recorded from its block or, without statements, from its
        // value.
        let inner = functions
            .iter()
            .zip(&ranges)
            .map(|((info, function), (_, body))| {
                let mut starts = function.tokens().map(|token| token.text_range().start);
                let inner = starts.find(|start| *start > body.start);
                (info.file, inner.unwrap_or(body.start))
            });
        let inner = inner.collect::<Vec<_>>();
        let found = if inner.is_empty() {
            Vec::new()
        } else {
            program.body_facts(analysis, &inner)?
        };
        let each = ranges.iter().map(|(file, body)| {
            // Not of a function around it, nor of one written inside.
            let own = found.iter().filter(|facts| {
                facts.file == *file && body.start <= facts.start && facts.end <= body.end
            });
            Self::new(own.cloned().collect())
        });
        Ok(each.collect())
    }

    fn new(bodies: Vec<BodyFacts>) -> Self {
        let has = |body: &BodyFacts, ty: u32| body.types[ty as usize].destructor.is_some();
        let of = |pick: fn(&BodyFacts) -> &Vec<(u32, u32, u32)>| {
            let all = bodies.iter().flat_map(|body| {
                let dropped = pick(body).iter().filter(move |(.., ty)| has(body, *ty));
                dropped.map(|(start, end, _)| (*start, *end))
            });
            all.collect::<HashSet<_>>()
        };
        Self {
            dropped: of(|body| &body.expressions),
            dropped_locals: of(|body| &body.locals),
            bodies,
        }
    }

    /// Whether a value that `node` gives has a destructor.
    pub(super) fn drops(&self, node: SyntaxNode<'_>) -> bool {
        let range = node.text_range();
        self.dropped.contains(&(range.start, range.end))
    }

    /// Whether the local that the `let` at `node` declares has one.
    pub(super) fn drops_local(&self, node: SyntaxNode<'_>) -> bool {
        let start = node.text_range().start;
        self.dropped_locals.iter().any(|(at, _)| *at == start)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.bodies.is_empty()
    }

    /// What is done with the place whose name is at `start`.
    pub(super) fn accesses(&self, start: u32) -> BTreeSet<(PlaceAccess, bool)> {
        let bodies = self.bodies.iter();
        bodies
            .flat_map(|body| {
                let uses = body.places.iter().filter(move |used| used.start == start);
                uses.map(|used| (used.access, used.is_part))
            })
            .collect()
    }

    /// The type of the local used at one of `starts`, or declared by the
    /// statement that starts at `declared`, in each instance.
    pub(super) fn local(&self, starts: &[u32], declared: Option<u32>) -> Option<Vec<&BodyType>> {
        self.each(|body| {
            let by_use = body.places.iter().find(|used| starts.contains(&used.start));
            let by_let = || {
                let mut locals = body.locals.iter();
                locals.find(|(start, ..)| Some(*start) == declared)
            };
            by_use
                .map(|used| used.of)
                .or_else(|| by_let().map(|(.., ty)| *ty))
        })
    }

    /// The type of the expression `node` in each instance.
    pub(super) fn expression(&self, node: SyntaxNode<'_>) -> Option<Vec<&BodyType>> {
        let mut node = node;
        loop {
            let range = node.text_range();
            let found = self.each(|body| {
                let mut all = body.expressions.iter().rev();
                all.find(|(start, end, _)| (*start, *end) == (range.start, range.end))
                    .map(|(.., ty)| *ty)
            });
            // Parentheses, and a block that is only its value, are not
            // recorded.
            let inner = matches!(node.kind(), SyntaxKind::Paren | SyntaxKind::Block)
                .then(|| child_nodes(node).last())
                .flatten();
            match (found, inner) {
                (Some(found), _) => return Some(found),
                (None, Some(inner)) => node = inner,
                (None, None) => return None,
            }
        }
    }

    pub(super) fn result(&self) -> Option<Vec<&BodyType>> {
        self.each(|body| Some(body.result))
    }

    fn each(&self, find: impl Fn(&BodyFacts) -> Option<u32>) -> Option<Vec<&BodyType>> {
        let bodies = self.bodies.iter();
        let found = bodies.map(|body| Some(&body.types[find(body)? as usize]));
        let found = found.collect::<Option<Vec<_>>>()?;
        (!found.is_empty()).then_some(found)
    }
}

/// Why dropping a value of one of `types` may run a destructor.
pub(super) fn destructor(types: &[&BodyType]) -> Option<String> {
    let id = types.iter().find_map(|ty| ty.destructor.as_ref())?;
    Some(id.name.to_string())
}

/// Whether `name` is a word of `text`.
pub(super) fn has_word(text: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    text.match_indices(name)
        .any(|(at, _)| !text[..at].ends_with(word) && !text[at + name.len()..].starts_with(word))
}

// --- Writing types ---------------------------------------------------------------------

/// How a type is written in one function's file.
pub(super) struct Naming<'a, 'i> {
    pub(super) items: &'i Items<'a>,
    pub(super) info: &'a FileInfo,
    /// Each comptime type parameter in scope, with what it stands for in each
    /// instance of the function.
    parameters: Vec<(&'a str, Vec<ResolvedType>)>,
    /// The type function around the code, whose type is `Self` there.
    within: Option<&'a ResolvedDeclaration>,
    modules: HashMap<&'a str, Vec<&'a ResolvedDeclaration>>,
}

/// How far from a file a type's module is looked for: `std.a.b.T`.
const REACH: usize = 3;

impl<'a, 'i> Naming<'a, 'i> {
    pub(super) fn new(
        items: &'i Items<'a>,
        info: &'a FileInfo,
        function: SyntaxNode<'a>,
        facts: &Facts,
    ) -> Self {
        let functions = std::iter::successors(Some(function), |node| node.parent())
            .filter(|node| matches!(node.kind(), SyntaxKind::Function | SyntaxKind::Method));
        let names = functions
            .flat_map(child_nodes)
            .filter(|param| is_comptime(*param))
            .filter(|param| child_nodes(*param).any(|ty| code(ty) == "type"))
            .filter_map(|param| direct_tokens(param).find(is_ident))
            .map(|name| name.text())
            .collect::<Vec<_>>();
        let parameters = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let known = facts.bodies.iter().map(|body| {
                    let all = body.type_arguments.len() == names.len();
                    let known = all.then(|| body.type_arguments[index].clone());
                    known.unwrap_or(ResolvedType::Unnamed)
                });
                (*name, known.collect())
            })
            .collect();
        let within = function
            .parent()
            .and_then(|node| around(node, |kind| kind == SyntaxKind::Function))
            .and_then(|node| direct_tokens(node).find(is_ident))
            .and_then(|name| items.get(&info.logical, name.text()));
        let mut modules: HashMap<&str, Vec<_>> = HashMap::new();
        for declaration in &items.analysis.resolved.declarations {
            if declaration.id.owner.is_none() {
                let module = modules.entry(&*declaration.id.module).or_default();
                module.push(declaration);
            }
        }
        Self {
            items,
            info,
            parameters,
            within,
            modules,
        }
    }

    /// The type that is `types` in the function's instances, as it is written
    /// there, or None when it has no name there or its instances do not say
    /// which name it goes by.
    pub(super) fn write(&self, types: &[&ResolvedType]) -> Option<String> {
        let first = *types.first()?;
        for (name, known) in &self.parameters {
            if known.len() == types.len() && known.iter().zip(types).all(|(a, b)| a == *b) {
                let differ = known.iter().any(|one| *one != known[0]);
                // With one instance nothing tells `T` from what it stands for.
                return differ.then(|| (*name).to_owned());
            }
            if known.contains(&ResolvedType::Unnamed) {
                return None;
            }
        }
        let each = |part: &dyn Fn(&ResolvedType) -> Option<ResolvedType>| {
            let parts = types.iter().map(|ty| part(ty));
            let parts = parts.collect::<Option<Vec<_>>>()?;
            self.write(&parts.iter().collect::<Vec<_>>())
        };
        let same = types.iter().all(|ty| *ty == first);
        match first {
            ResolvedType::Builtin(name) if same => Some(name.to_string()),
            ResolvedType::Named(id) if same => self.reach(id).or_else(|| self.alias(first)),
            ResolvedType::Array(_, length) => {
                let part = each(&|ty| match ty {
                    ResolvedType::Array(element, other) if other == length => {
                        Some((**element).clone())
                    }
                    _ => None,
                })?;
                Some(format!("[{part}; {length}]"))
            }
            ResolvedType::Pointer { mutable, .. } => {
                let part = each(&|ty| match ty {
                    ResolvedType::Pointer { mutable: other, to } if other == mutable => {
                        Some((**to).clone())
                    }
                    _ => None,
                })?;
                let kind = if *mutable { "mut" } else { "const" };
                Some(format!("ptr {kind} {part}"))
            }
            ResolvedType::Slice(_) => {
                let part = each(&|ty| match ty {
                    ResolvedType::Slice(element) => Some((**element).clone()),
                    _ => None,
                })?;
                Some(format!("[{part}]"))
            }
            ResolvedType::Built {
                by,
                types: arguments,
                values,
            } => {
                if self.within.is_some_and(|within| within.id == *by) {
                    return Some("Self".to_owned());
                }
                if let Some(alias) = self.alias(first).filter(|_| same) {
                    return Some(alias);
                }
                // Which comes first, a type or a value, is not recorded.
                if !values.is_empty() && !arguments.is_empty() {
                    return None;
                }
                let mut written = Vec::new();
                for index in 0..arguments.len() {
                    written.push(each(&|ty| match ty {
                        ResolvedType::Built {
                            by: other, types, ..
                        } if other == by => types.get(index).cloned(),
                        _ => None,
                    })?);
                }
                let values_same = types.iter().all(
                    |ty| matches!(ty, ResolvedType::Built { values: other, .. } if other == values),
                );
                written.extend(values.iter().filter(|_| values_same).map(|v| v.to_string()));
                let arguments = written.join(", ");
                Some(format!("{}({arguments})", self.reach(by)?))
            }
            _ => None,
        }
    }

    /// Whether `ty` names a comptime parameter in scope.
    pub(super) fn mentions_parameter(&self, ty: &str) -> bool {
        self.parameters.iter().any(|(name, _)| has_word(ty, name))
    }

    /// Whether `ty` names a comptime parameter of a function around
    /// `function`.
    pub(super) fn mentions_outer(&self, ty: &str, function: SyntaxNode<'_>) -> bool {
        let own = child_nodes(function)
            .filter(|param| is_comptime(*param))
            .filter_map(|param| direct_tokens(param).find(is_ident))
            .map(|name| name.text())
            .collect::<Vec<_>>();
        let mut outer = self
            .parameters
            .iter()
            .filter(|(name, _)| !own.contains(name));
        outer.any(|(name, _)| has_word(ty, name))
    }

    /// Visit the modules that can be named from the file, the file's own
    /// first, each with the path to it.
    fn visit<T>(
        &self,
        mut look: impl FnMut(&str, &[&'a ResolvedDeclaration], bool) -> Option<T>,
    ) -> Option<T> {
        let home = directory(self.info);
        let mut queue = vec![(self.info.logical.as_str(), String::new())];
        let mut seen = HashSet::from([self.info.logical.as_str()]);
        let mut next = 0;
        while next < queue.len() {
            let (module, prefix) = queue[next].clone();
            next += 1;
            let Some(declarations) = self.modules.get(module) else {
                continue;
            };
            // Private is per directory (spec 10.3:2).
            let file = declarations.iter().find_map(|one| one.location);
            let file = file.and_then(|(file, ..)| self.items.analysis.file(file));
            let near = file.is_some_and(|file| directory(file) == home);
            if let Some(found) = look(&prefix, declarations, near) {
                return Some(found);
            }
            if prefix.matches('.').count() >= REACH {
                continue;
            }
            for binding in declarations {
                if let Some(target) = binding.imports.as_deref()
                    && (near || binding.is_public)
                    && seen.insert(target)
                {
                    queue.push((target, format!("{prefix}{}.", binding.id.name)));
                }
            }
        }
        None
    }

    /// The path to the declaration `id`.
    fn reach(&self, id: &ResolvedDefinitionId) -> Option<String> {
        self.visit(|prefix, declarations, near| {
            let found = declarations
                .iter()
                .find(|one| one.id == *id && (near || one.is_public))?;
            Some(format!("{prefix}{}", found.id.name))
        })
    }

    /// The path to a constant that is another name for `ty`.
    fn alias(&self, ty: &ResolvedType) -> Option<String> {
        self.visit(|prefix, declarations, near| {
            let found = declarations.iter().find(|one| {
                one.id.kind == "const"
                    && (near || one.is_public)
                    && self.value(one, 8).as_ref() == Some(ty)
            })?;
            Some(format!("{prefix}{}", found.id.name))
        })
    }

    /// The type the constant `declaration` is.
    fn value(&self, declaration: &ResolvedDeclaration, steps: usize) -> Option<ResolvedType> {
        let named = declaration
            .types
            .iter()
            .find_map(|(slot, shape)| match (slot, shape) {
                (ResolvedTypeSlot::ConstValue, ResolvedTypeShape::Named(id)) => {
                    Some(ResolvedType::Named(id.clone()))
                }
                _ => None,
            });
        if named.is_some() || steps == 0 {
            return named;
        }
        let node = self.items.node(declaration)?;
        let value = child_nodes(node).last().filter(|value| {
            matches!(
                value.kind(),
                SyntaxKind::Call
                    | SyntaxKind::MethodCall
                    | SyntaxKind::Path
                    | SyntaxKind::FieldAccess
            )
        })?;
        self.read(&declaration.id.module, value, steps - 1)
    }

    /// The type that `node` writes in `module`.
    pub(super) fn read(
        &self,
        module: &str,
        node: SyntaxNode<'_>,
        steps: usize,
    ) -> Option<ResolvedType> {
        if matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
            let list = child_nodes(node).find(|child| child.kind() == SyntaxKind::ArgList)?;
            let until = list.text_range().start;
            let path = node
                .tokens()
                .take_while(|token| token.text_range().start < until)
                .filter(|token| token.kind() != TokenKind::Dot)
                .map(|token| is_ident(&token).then(|| token.text()))
                .collect::<Option<Vec<_>>>()?;
            let (by, rest) = self.items.path(module, &path)?;
            if by.id.kind != "function" || !rest.is_empty() {
                return None;
            }
            let (mut types, mut values) = (Vec::new(), Vec::new());
            for argument in child_nodes(list) {
                if argument.kind() == SyntaxKind::Literal {
                    values.push(Arc::from(code(argument)));
                } else {
                    types.push(self.read(module, argument, steps)?);
                }
            }
            return Some(ResolvedType::Built {
                by: by.id.clone(),
                types,
                values,
            });
        }
        let path = path_of(node)?;
        match self.items.path(module, &path) {
            Some((found, [])) => match found.id.kind {
                "struct" | "enum" => Some(ResolvedType::Named(found.id.clone())),
                "const" => self.value(found, steps),
                _ => None,
            },
            Some(_) => None,
            None => match path.as_slice() {
                [name] => Some(ResolvedType::Builtin(Arc::from(*name))),
                _ => None,
            },
        }
    }
}
