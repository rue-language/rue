//! `introduce-enum`: turn a family of integer constant functions into an
//! enum (ADR-0099 named refactorings).
//!
//! Which slots hold the constants' values is found by following value flow
//! through the compiler's resolved uses, never by name: a constant's call,
//! a local, parameter, field or function result whose resolved uses carry a
//! constant (by `let`, assignment, argument, field initializer, return or an
//! `==` comparison) joins the family. The syntax tree only says which
//! expression sits in which position. A family value used as a number, or a
//! value of unknown origin flowing into the family, is a `needsDecision`
//! site: Rue has no conversion between an enum and an integer, so the tool
//! refuses with the list rather than guess.

use super::*;

/// One constant of the family: a function whose body is an integer literal.
struct Constant {
    id: ResolvedDefinitionId,
    file: u32,
    /// The whole declaration's range.
    item: (u32, u32),
    value: String,
    variant: String,
}

/// Where a value can live: a declaration's name token (parameter, local or
/// field), or a function's result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Slot {
    Decl(u32, u32),
    Ret(u32, u32),
}

/// What an expression's value comes from.
#[derive(Debug, Clone)]
enum Leaf {
    Slot(Slot),
    /// A call of the family's constant `index`.
    Seed(usize),
    Literal {
        value: String,
        file: u32,
        start: u32,
        end: u32,
        /// Compared with family values rather than stored in a slot: the
        /// program tells this value apart from the constants.
        tested: bool,
    },
    Unknown {
        file: u32,
        start: u32,
        end: u32,
    },
}

/// A site the caller must decide about.
struct Decision {
    file: u32,
    start: u32,
    end: u32,
    reason: String,
}

#[derive(Default)]
struct Flow {
    parent: Vec<usize>,
    index: HashMap<Slot, usize>,
    /// Literals and untraced values that flow into a slot's group.
    inflow: Vec<(usize, Leaf)>,
}

/// The node every constant's value starts from.
const SEED_NODE: usize = 0;

impl Flow {
    fn new() -> Self {
        Self {
            parent: vec![SEED_NODE],
            ..Self::default()
        }
    }
    fn node(&mut self, slot: Slot) -> usize {
        if let Some(index) = self.index.get(&slot) {
            return *index;
        }
        let index = self.parent.len();
        self.parent.push(index);
        self.index.insert(slot, index);
        index
    }
    fn find(&mut self, node: usize) -> usize {
        let mut root = node;
        while self.parent[root] != root {
            root = self.parent[root];
        }
        let mut current = node;
        while self.parent[current] != root {
            let next = self.parent[current];
            self.parent[current] = root;
            current = next;
        }
        root
    }
    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            // Keep the seed node a root so the family is easy to name.
            if b == SEED_NODE {
                self.parent[a] = b;
            } else {
                self.parent[b] = a;
            }
        }
    }
    /// Join every slot and seed among `leaves`, and record the literals and
    /// untraced values among them against the group.
    fn join(&mut self, leaves: &[Leaf]) {
        let nodes = leaves
            .iter()
            .filter_map(|leaf| match leaf {
                Leaf::Slot(slot) => Some(self.node(*slot)),
                Leaf::Seed(_) => Some(SEED_NODE),
                _ => None,
            })
            .collect::<Vec<_>>();
        let Some(first) = nodes.first().copied() else {
            return;
        };
        for node in &nodes[1..] {
            self.union(first, *node);
        }
        for leaf in leaves {
            if matches!(leaf, Leaf::Literal { .. } | Leaf::Unknown { .. }) {
                self.inflow.push((first, leaf.clone()));
            }
        }
    }
    fn in_family(&mut self, slot: Slot) -> bool {
        match self.index.get(&slot).copied() {
            Some(node) => self.find(node) == self.find(SEED_NODE),
            None => false,
        }
    }
}

struct Walker<'a> {
    analysis: &'a Analysis,
    /// Sites by name token: (file, start).
    sites: HashMap<(u32, u32), &'a Site>,
    /// Declaration name token of each declaration, field and parameter.
    decls: HashMap<&'a ResolvedUseTarget, (u32, u32)>,
    constants: &'a [Constant],
}

impl<'a> Walker<'a> {
    fn site(&self, file: u32, token: (u32, u32)) -> Option<&'a Site> {
        self.sites.get(&(file, token.0)).copied()
    }

    fn slot_of_target(&self, target: &ResolvedUseTarget) -> Option<Slot> {
        match target {
            ResolvedUseTarget::Local { .. }
            | ResolvedUseTarget::Param { .. }
            | ResolvedUseTarget::Field { .. } => self
                .decls
                .get(target)
                .map(|(file, start)| Slot::Decl(*file, *start)),
            ResolvedUseTarget::Definition(_) => self
                .decls
                .get(target)
                .map(|(file, start)| Slot::Ret(*file, *start)),
            ResolvedUseTarget::Variant { .. } => None,
        }
    }

    /// The function a call node calls, when the compiler resolved it.
    fn callee(&self, file: u32, node: SyntaxNode<'_>) -> Option<&'a ResolvedUseTarget> {
        let name = name_before(node, is_arg_list)?;
        let site = self.site(file, name)?;
        matches!(&site.target, ResolvedUseTarget::Definition(id) if matches!(id.kind, "function" | "method" | "associated-function"))
            .then_some(&site.target)
    }

    fn seed(&self, target: &ResolvedUseTarget) -> Option<usize> {
        let ResolvedUseTarget::Definition(id) = target else {
            return None;
        };
        self.constants
            .iter()
            .position(|constant| constant.id == *id)
    }

    /// Where `node`'s value comes from.
    fn leaves(&self, file: u32, node: SyntaxNode<'_>) -> Vec<Leaf> {
        let range = node.text_range();
        let unknown = || {
            vec![Leaf::Unknown {
                file,
                start: range.start,
                end: range.end,
            }]
        };
        match node.kind() {
            SyntaxKind::Paren => child_nodes(node)
                .next()
                .map_or_else(unknown, |inner| self.leaves(file, inner)),
            SyntaxKind::Path => {
                let Some(token) = last_ident(node) else {
                    return unknown();
                };
                match self.site(file, token).map(|site| &site.target) {
                    Some(
                        target
                        @ (ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }),
                    ) => self
                        .slot_of_target(target)
                        .map_or_else(unknown, |slot| vec![Leaf::Slot(slot)]),
                    _ => unknown(),
                }
            }
            SyntaxKind::FieldAccess => {
                let Some(token) = direct_tokens(node).filter(is_ident).last() else {
                    return unknown();
                };
                let token = (token.text_range().start, token.text_range().end);
                match self.site(file, token).map(|site| &site.target) {
                    Some(target @ ResolvedUseTarget::Field { .. }) => self
                        .slot_of_target(target)
                        .map_or_else(unknown, |slot| vec![Leaf::Slot(slot)]),
                    _ => unknown(),
                }
            }
            SyntaxKind::Call | SyntaxKind::MethodCall => match self.callee(file, node) {
                Some(target) => match self.seed(target) {
                    Some(index) => vec![Leaf::Seed(index)],
                    None => self
                        .slot_of_target(target)
                        .map_or_else(unknown, |slot| vec![Leaf::Slot(slot)]),
                },
                None => unknown(),
            },
            SyntaxKind::Literal => {
                if let Some(value) = integer_value(node) {
                    vec![Leaf::Literal {
                        tested: false,
                        value: value.to_string(),
                        file,
                        start: range.start,
                        end: range.end,
                    }]
                } else {
                    unknown()
                }
            }
            SyntaxKind::Block => match block_tail(node) {
                Some(tail) => self.leaves(file, tail),
                None => Vec::new(),
            },
            SyntaxKind::If => child_nodes(node)
                .skip(1)
                .flat_map(|branch| self.leaves(file, branch))
                .collect(),
            SyntaxKind::Match => child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::MatchArm)
                .filter_map(|arm| child_nodes(arm).last())
                .flat_map(|body| self.leaves(file, body))
                .collect(),
            // `return`, `break` and `continue` produce no value.
            SyntaxKind::Jump => Vec::new(),
            _ => unknown(),
        }
    }
}

/// A block's tail expression: its last child node when that is not a
/// statement.
fn block_tail(block: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    child_nodes(block).last().filter(|node| {
        !matches!(
            node.kind(),
            SyntaxKind::Let | SyntaxKind::Assign | SyntaxKind::ExprStatement
        )
    })
}

/// `KIND_HEADLINE` with prefix `KIND_` becomes `Headline`.
fn variant_name(constant: &str, prefix: &str) -> String {
    constant
        .strip_prefix(prefix)
        .unwrap_or(constant)
        .split('_')
        .filter(|part| !part.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            let first = chars.next().map(|c| c.to_ascii_uppercase());
            first
                .into_iter()
                .chain(chars.flat_map(char::to_lowercase))
                .collect::<String>()
        })
        .collect()
}

fn common_prefix(names: &[&str]) -> String {
    let Some(first) = names.first() else {
        return String::new();
    };
    let mut prefix = first.to_string();
    for name in &names[1..] {
        while !name.starts_with(&prefix) {
            prefix.pop();
        }
    }
    // Cut back to a word boundary so `MODE_COST`/`MODE_CLOCK` keep `C`.
    match prefix.rfind('_') {
        Some(index) => prefix[..=index].to_owned(),
        None => String::new(),
    }
}

/// The value of an integer literal, as the lexer parsed it: any base,
/// underscores and leading zeros give the same number for the same value.
fn integer_value(node: SyntaxNode<'_>) -> Option<u64> {
    if node.kind() != SyntaxKind::Literal {
        return None;
    }
    let mut tokens = node.tokens();
    match (tokens.next().map(|token| token.kind()), tokens.next()) {
        (Some(rue_lexer::TokenKind::Int(value)), None) => Some(value),
        _ => None,
    }
}

fn integer_body(node: SyntaxNode<'_>) -> Option<String> {
    let block = child_nodes(node).find(|child| child.kind() == SyntaxKind::Block)?;
    if child_nodes(block).count() != 1 {
        return None;
    }
    integer_value(block_tail(block)?).map(|value| value.to_string())
}

/// The binding through which `file` names the module in `target`, read from
/// its `const name = @import("path");` items.
fn import_binding(analysis: &Analysis, file: u32, target: &Path) -> Option<String> {
    let info = analysis.file(file)?;
    let directory = info.physical.parent()?;
    let wanted = std::fs::canonicalize(target).ok()?;
    let tree = info.tree()?;
    child_nodes(tree.root())
        .filter(|item| item.kind() == SyntaxKind::Const)
        .find_map(|item| {
            let text = item.to_text();
            let (_, rest) = text.split_once("@import(\"")?;
            let (path, _) = rest.split_once('"')?;
            let resolved = std::fs::canonicalize(directory.join(path)).ok()?;
            (resolved == wanted)
                .then(|| first_ident(item))
                .flatten()
                .map(|(start, end)| info.text()[start as usize..end as usize].to_owned())
        })
}

/// The type node a slot's declaration writes, if it writes one.
fn slot_type<'t>(tree: &'t SyntaxTree, slot: Slot) -> Option<SyntaxNode<'t>> {
    let (Slot::Decl(_, start) | Slot::Ret(_, start)) = slot;
    let owner = tree.token_at_offset(start)?.parent();
    match slot {
        Slot::Ret(..) => child_nodes(owner).find(|child| child.kind() == SyntaxKind::Type),
        Slot::Decl(..) => {
            let holder = if owner.kind() == SyntaxKind::LetPattern {
                owner.parent()?
            } else {
                owner
            };
            child_nodes(holder).find(|child| child.kind() == SyntaxKind::Type)
        }
    }
}

/// A parameter, `let` or pattern binding named `name` in the function
/// around `offset`: its name token's start.
fn shadowing_binding(tree: &SyntaxTree, offset: u32, name: &str) -> Option<(u32, String)> {
    let function = enclosing_function(tree.token_at_offset(offset)?.parent())?;
    // The parameters of every enclosing function are in scope too, such as
    // the comptime parameter of a type function around a method.
    let mut outer = enclosing_function(function);
    while let Some(candidate) = outer {
        let found = child_nodes(candidate)
            .filter(|child| child.kind() == SyntaxKind::Param)
            .filter_map(|param| param.tokens().find(is_ident))
            .find(|token| token.text() == name);
        if let Some(token) = found {
            return Some((token.text_range().start, name.to_owned()));
        }
        outer = enclosing_function(candidate);
    }
    descendants(function)
        .into_iter()
        .filter(|node| {
            matches!(
                node.kind(),
                SyntaxKind::Param
                    | SyntaxKind::LetPattern
                    | SyntaxKind::Pattern
                    | SyntaxKind::PatternElement
                    | SyntaxKind::For
            )
        })
        .flat_map(|node| {
            let tokens = node.tokens().collect::<Vec<_>>();
            // A `for` loop binds the name after `for`, written directly in it.
            if node.kind() == SyntaxKind::For {
                return direct_tokens(node)
                    .filter(is_ident)
                    .take(1)
                    .collect::<Vec<_>>();
            }
            if node.kind() == SyntaxKind::Param {
                return tokens
                    .into_iter()
                    .filter(is_ident)
                    .take(1)
                    .collect::<Vec<_>>();
            }
            // In a pattern, a path segment (`Shape.Rect`) names a variant;
            // only a name with no `.` beside it binds.
            let dot = |index: Option<usize>| {
                index
                    .and_then(|index| tokens.get(index))
                    .is_some_and(|token| token.kind() == rue_lexer::TokenKind::Dot)
            };
            (0..tokens.len())
                .filter(|index| is_ident(&tokens[*index]))
                .filter(|index| !dot(index.checked_sub(1)) && !dot(Some(index + 1)))
                .map(|index| tokens[index])
                .collect()
        })
        .find(|token| token.text() == name)
        .map(|token| (token.text_range().start, name.to_owned()))
}

/// Every node of a tree, parents before children.
fn descendants(node: SyntaxNode<'_>) -> Vec<SyntaxNode<'_>> {
    let mut out = vec![node];
    let mut index = 0;
    while index < out.len() {
        let current = out[index];
        out.extend(child_nodes(current));
        index += 1;
    }
    out
}

fn operator(node: SyntaxNode<'_>) -> Option<String> {
    direct_tokens(node)
        .find(|token| !is_ident(token))
        .map(|token| token.text().to_owned())
}

/// The enclosing function or method of a node.
fn enclosing_function(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let mut current = node.parent();
    while let Some(candidate) = current {
        if matches!(candidate.kind(), SyntaxKind::Function | SyntaxKind::Method) {
            return Some(candidate);
        }
        current = candidate.parent();
    }
    None
}

/// The context that consumes `node`'s value: climbing through parentheses
/// and the tails and branches of blocks, `if` and `match`.
fn consumer(node: SyntaxNode<'_>) -> Option<(SyntaxNode<'_>, SyntaxNode<'_>)> {
    let mut child = node;
    loop {
        let parent = child.parent()?;
        let passes = match parent.kind() {
            SyntaxKind::Paren => true,
            SyntaxKind::Block => block_tail(parent) == Some(child),
            SyntaxKind::If => child_nodes(parent).next() != Some(child),
            SyntaxKind::MatchArm => child_nodes(parent).last() == Some(child),
            SyntaxKind::Match => child_nodes(parent).next() != Some(child),
            _ => false,
        };
        if !passes {
            return Some((parent, child));
        }
        child = parent;
    }
}

/// Why a family value in this position would need to be a number, or
/// `None` when an enum value works there.
fn numeric_use(parent: SyntaxNode<'_>, child: SyntaxNode<'_>) -> Option<String> {
    match parent.kind() {
        SyntaxKind::Let
        | SyntaxKind::FieldInit
        | SyntaxKind::ArgList
        | SyntaxKind::ExprStatement
        | SyntaxKind::Jump
        | SyntaxKind::Function
        | SyntaxKind::Method => None,
        SyntaxKind::Assign => match operator(parent).as_deref() {
            Some("=") => None,
            other => Some(format!("updated with `{}`", other.unwrap_or("?"))),
        },
        SyntaxKind::Binary => match operator(parent).as_deref() {
            Some("==" | "!=") => None,
            Some(op @ ("<" | "<=" | ">" | ">=")) => Some(format!("ordered with `{op}`")),
            Some(op) => Some(format!("arithmetic with `{op}`")),
            None => Some("operand of an operator".to_owned()),
        },
        SyntaxKind::Match => Some("the scrutinee of a match over integers".to_owned()),
        SyntaxKind::Index => Some("used as an index".to_owned()),
        SyntaxKind::Unary => Some("operand of a unary operator".to_owned()),
        SyntaxKind::Intrinsic => Some("passed to an intrinsic".to_owned()),
        SyntaxKind::MethodCall if child_nodes(parent).next() == Some(child) => {
            Some("receiver of a method call".to_owned())
        }
        SyntaxKind::FieldAccess => Some("base of a field access".to_owned()),
        SyntaxKind::ArrayLit => Some("an array element".to_owned()),
        other => Some(format!("used in a {other:?}")),
    }
}

/// One `if`/`else if` chain that tests one side-effect-free place against
/// the constants.
struct Chain {
    file: u32,
    start: u32,
    end: u32,
    scrutinee: (u32, u32),
    arms: Vec<(usize, (u32, u32))>,
    otherwise: Option<(u32, u32)>,
}

fn chain_at(walker: &Walker<'_>, file: u32, node: SyntaxNode<'_>) -> Option<Chain> {
    let text = walker.analysis.file(file)?.text();
    let mut arms = Vec::new();
    let mut scrutinee: Option<(u32, u32)> = None;
    let mut current = node;
    let otherwise = loop {
        let mut children = child_nodes(current);
        let condition = children.next()?;
        let block = children.next()?;
        if condition.kind() != SyntaxKind::Binary || operator(condition).as_deref() != Some("==") {
            return None;
        }
        let mut sides = child_nodes(condition);
        let (left, right) = (sides.next()?, sides.next()?);
        let (place, constant) = match (
            walker.leaves(file, left).as_slice(),
            walker.leaves(file, right).as_slice(),
        ) {
            (_, [Leaf::Seed(index)]) => (left, *index),
            ([Leaf::Seed(index)], _) => (right, *index),
            _ => return None,
        };
        if !matches!(place.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess)
            || place
                .tokens()
                .any(|token| token.kind() == rue_lexer::TokenKind::LParen)
        {
            return None;
        }
        let range = place.text_range();
        let spelled = &text[range.start as usize..range.end as usize];
        match scrutinee {
            Some((start, end)) if &text[start as usize..end as usize] != spelled => return None,
            _ => scrutinee = Some((range.start, range.end)),
        }
        if arms.iter().any(|(index, _)| *index == constant) {
            return None;
        }
        let block_range = block.text_range();
        arms.push((constant, (block_range.start, block_range.end)));
        match children.next() {
            None => break None,
            Some(next) if next.kind() == SyntaxKind::If => current = next,
            Some(next) => {
                let range = next.text_range();
                break Some((range.start, range.end));
            }
        }
    };
    (arms.len() >= 2).then(|| {
        let range = node.text_range();
        Chain {
            file,
            start: range.start,
            end: range.end,
            scrutinee: scrutinee.expect("an arm"),
            arms,
            otherwise,
        }
    })
}

/// `text[start..end]` with the edits inside the range applied.
fn rewritten(text: &str, start: u32, end: u32, edits: &[TextEdit]) -> String {
    let mut inner = edits
        .iter()
        .filter(|edit| edit.start >= start && edit.end <= end)
        .collect::<Vec<_>>();
    inner.sort_by_key(|edit| edit.start);
    let mut out = String::new();
    let mut at = start;
    for edit in inner {
        if edit.start < at {
            continue;
        }
        out.push_str(&text[at as usize..edit.start as usize]);
        out.push_str(&edit.text);
        at = edit.end;
    }
    out.push_str(&text[at as usize..end as usize]);
    out
}

fn line_indent(text: &str, offset: u32) -> String {
    let line_start = text[..offset as usize]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    text[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// The range of an item to delete: its text and the line break after it,
/// and the indentation before it.
fn item_removal(text: &str, (start, end): (u32, u32)) -> (u32, u32) {
    let (start, end) = (start as usize, end as usize);
    let line_end = text[end..]
        .find('\n')
        .map_or(text.len(), |index| end + index);
    let first = first_on_line(text, start as u32);
    let last = last_on_line(text, end as u32);
    // Spaces before the item, unless it starts its line.
    let spaced = text[..start].trim_end_matches([' ', '\t']).len();
    let (before, mut after) = match (first, last) {
        // The item has its line (and its doc lines) to itself.
        (true, true) => {
            let from = doc_start(text, start as u32) as usize;
            let line_start = text[..from].rfind('\n').map_or(0, |index| index + 1);
            (line_start, (line_end + 1).min(text.len()))
        }
        // Another item follows on the line: it moves to the line's start.
        (true, false) => {
            let from = doc_start(text, start as u32) as usize;
            let rest = text[end..].len() - text[end..].trim_start_matches([' ', '\t']).len();
            (from, end + rest)
        }
        // Another item precedes it: the line keeps its line break.
        (false, true) => (spaced, text[..line_end].trim_end_matches('\r').len()),
        (false, false) => (spaced, end),
    };
    if first && last {
        // Leave at most one blank line where the item was, none at the end.
        let blank_before =
            before == 0 || text[..before].ends_with("\n\n") || text[..before].ends_with("\n\r\n");
        if blank_before || text[after..].trim().is_empty() {
            while let Some(next) = text[after..].find('\n') {
                if !text[after..after + next].trim().is_empty() {
                    break;
                }
                after += next + 1;
            }
            if text[after..].trim().is_empty() {
                after = text.len();
            }
        }
    }
    // At the end of the file, keep one line break after what remains.
    let mut before = before;
    if after == text.len() && before > 0 {
        let kept = text[..before].trim_end().len();
        let rest = &text[kept..];
        before = kept
            + if rest.starts_with("\r\n") {
                2
            } else {
                usize::from(rest.starts_with('\n'))
            };
    }
    (before as u32, after as u32)
}

/// Whether only whitespace precedes `offset` on its line.
fn first_on_line(text: &str, offset: u32) -> bool {
    let line_start = text[..offset as usize]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    text[line_start..offset as usize].trim().is_empty()
}

/// Whether only whitespace or a `//` comment follows `offset` on its line.
fn last_on_line(text: &str, offset: u32) -> bool {
    let line_end = text[offset as usize..]
        .find('\n')
        .map_or(text.len(), |index| offset as usize + index);
    let tail = text[offset as usize..line_end].trim();
    tail.is_empty() || tail.starts_with("//")
}

/// A comment after the item at the end of its line, which removal takes
/// with it.
fn trailing_comment(text: &str, end: u32) -> bool {
    let line_end = text[end as usize..]
        .find('\n')
        .map_or(text.len(), |index| end as usize + index);
    text[end as usize..line_end].trim().starts_with("//")
}

/// `///` doc lines and attribute lines inside an item's own span.
fn inner_docs(text: &str, (start, end): (u32, u32)) -> (usize, bool) {
    let span = &text[start as usize..end as usize];
    let docs = span
        .lines()
        .filter(|line| line.trim_start().starts_with("///"))
        .count();
    (docs, span.trim_start().starts_with('@'))
}

/// Where the `///` doc lines directly above an item start (the item's own
/// start when there are none), so the item goes with its doc comment while
/// plain `//` comments above it stay.
fn doc_start(text: &str, start: u32) -> u32 {
    // Doc lines above belong to the first item on a line only.
    if !first_on_line(text, start) {
        return start;
    }
    let mut at = start as usize;
    loop {
        let line_start = text[..at].rfind('\n').map_or(0, |index| index + 1);
        if line_start == 0 {
            return at as u32;
        }
        let previous_start = text[..line_start - 1]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let previous = &text[previous_start..line_start - 1];
        let trimmed = previous.trim_start();
        if !trimmed.starts_with("///") || trimmed.starts_with("////") {
            return at as u32;
        }
        at = previous_start + (previous.len() - trimmed.len());
    }
}

/// The line ending of the line at `offset`, which inserted lines follow.
fn line_ending(text: &str, offset: u32) -> &'static str {
    let rest = &text[offset as usize..];
    match rest.find('\n') {
        Some(index) if rest[..index].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

pub(crate) fn introduce_enum_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let enum_name = string_arg(arguments, "name")?.to_owned();
    if !valid_identifier(&enum_name) || matches!(enum_name.as_str(), "Self" | "self") {
        return Err(Refusal::new(
            "bad-name",
            format!("`{enum_name}` is not an identifier"),
        ));
    }
    let listed = arguments
        .get("constants")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let prefix = arguments
        .get("prefix")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match (&listed, &prefix) {
        (Some(_), Some(_)) => {
            return Err(Refusal::new(
                "bad-arguments",
                "give the constants as constants (a list of names) or as prefix, not both",
            ));
        }
        (None, None) => {
            return Err(Refusal::new(
                "bad-arguments",
                "name the constants: constants (a list of names) or prefix (e.g. \"MODE_\")",
            ));
        }
        _ => {}
    }
    let given_variants = arguments
        .get("variants")
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let placeholder = arguments
        .get("placeholder")
        .and_then(Value::as_str)
        .map(str::to_owned);
    with_program(root, |program, analysis, timing| {
        // --- The constants -----------------------------------------------
        let ids: Vec<ResolvedDefinitionId> = match (&listed, &prefix) {
            (Some(names), _) => {
                let mut ids = Vec::new();
                for name in names {
                    let mut selector = Map::new();
                    selector.insert("name".to_owned(), json!(name));
                    match select_target(&selector, analysis)? {
                        ResolvedUseTarget::Definition(id) if id.kind == "function" => ids.push(id),
                        _ => {
                            return Err(Refusal::new(
                                "not-a-constant",
                                format!(
                                    "`{name}` is not a function; constants are written as functions returning a literal (named constants are inlined by analysis and have no recorded uses)"
                                ),
                            ));
                        }
                    }
                }
                ids
            }
            (None, Some(prefix)) => analysis
                .resolved
                .declarations
                .iter()
                .filter(|declaration| {
                    declaration.id.kind == "function"
                        && declaration.id.name.starts_with(prefix.as_str())
                        && declaration
                            .location
                            .and_then(|(file, ..)| analysis.file(file))
                            .is_some_and(|info| info.editable)
                })
                // In declaration order, which becomes the variants' order.
                .map(|declaration| (declaration.location, declaration.id.clone()))
                .collect::<BTreeMap<_, _>>()
                .into_values()
                .collect(),
            _ => unreachable!("checked above"),
        };
        if ids.len() < 2 {
            let hint = if prefix.is_some() {
                "; only functions in editable files count (not std, and not a file outside the root's directory, which a symlinked module resolves to)"
            } else {
                ""
            };
            return Err(Refusal::new(
                "not-a-family",
                format!(
                    "an enum needs at least two constants; found {}{hint}",
                    ids.len()
                ),
            ));
        }
        let names = ids.iter().map(|id| id.name.as_ref()).collect::<Vec<_>>();
        let derived_prefix = prefix.clone().unwrap_or_else(|| common_prefix(&names));
        let mut constants = Vec::new();
        let mut return_type: Option<String> = None;
        for (index, id) in ids.iter().enumerate() {
            let target = ResolvedUseTarget::Definition(id.clone());
            refuse_foreign_target(&target, analysis)?;
            let declaration = analysis
                .resolved
                .declarations
                .iter()
                .find(|declaration| declaration.id == *id)
                .and_then(|declaration| declaration.location);
            let Some((file, start, end)) = declaration else {
                return Err(Refusal::new(
                    "not-found",
                    format!("`{}` has no declaration site", id.name),
                ));
            };
            let info = analysis.file(file).expect("file of a declaration");
            let tree = info
                .tree()
                .ok_or_else(|| Refusal::new("parse", "the file has no syntax tree"))?;
            let node = node_at(tree, start, end)
                .or_else(|| tree.covering_node(start..end))
                .and_then(|node| find_kind(node, &[SyntaxKind::Function]))
                .ok_or_else(|| {
                    Refusal::new("not-a-constant", format!("`{}` is not a function", id.name))
                })?;
            let has_params = child_nodes(node).any(|child| child.kind() == SyntaxKind::Param);
            let value = integer_body(node).filter(|_| !has_params).ok_or_else(|| {
                Refusal::new(
                    "not-a-constant",
                    format!(
                        "`{}` takes parameters or its body is not one integer literal",
                        id.name
                    ),
                )
            })?;
            let ty = slot_type(
                tree,
                Slot::Ret(
                    file,
                    analysis
                        .declaration_names
                        .get(&target)
                        .map_or(0, |(_, s, _)| *s),
                ),
            )
            .map(|ty| ty.to_text().trim().to_owned())
            .unwrap_or_default();
            match &return_type {
                Some(existing) if *existing != ty => {
                    return Err(Refusal::new(
                        "not-a-family",
                        format!("`{}` returns {ty}, the others {existing}", id.name),
                    ));
                }
                _ => return_type = Some(ty),
            }
            if constants
                .first()
                .is_some_and(|first: &Constant| first.file != file)
            {
                return Err(Refusal::new(
                    "not-a-family",
                    "the constants are declared in more than one module",
                ));
            }
            if constants
                .iter()
                .any(|other: &Constant| other.value == value)
            {
                return Err(Refusal::new(
                    "not-a-family",
                    format!(
                        "`{}` has the same value, {value}, as another constant",
                        id.name
                    ),
                ));
            }
            let variant = match &given_variants {
                Some(given) => given.get(index).cloned().ok_or_else(|| {
                    Refusal::new(
                        "bad-arguments",
                        "variants must name one variant per constant",
                    )
                })?,
                None => variant_name(&id.name, &derived_prefix),
            };
            if !valid_identifier(&variant)
                || matches!(variant.as_str(), "Self" | "self")
                || constants
                    .iter()
                    .any(|other: &Constant| other.variant == variant)
            {
                return Err(Refusal::new(
                    "bad-name",
                    format!("variant name `{variant}` is not a distinct identifier; pass variants"),
                ));
            }
            constants.push(Constant {
                id: id.clone(),
                file,
                item: (start, end),
                value,
                variant,
            });
        }
        if given_variants
            .as_ref()
            .is_some_and(|given| given.len() != constants.len())
        {
            return Err(Refusal::new(
                "bad-arguments",
                "variants must name one variant per constant",
            ));
        }
        // A placeholder that names no variant adds one: the non-constant
        // value becomes a variant of its own, so nothing changes meaning.
        let new_variant = placeholder
            .clone()
            .filter(|name| !constants.iter().any(|constant| constant.variant == *name));
        if let Some(name) = &new_variant
            && (!valid_identifier(name) || matches!(name.as_str(), "Self" | "self"))
        {
            return Err(Refusal::new(
                "bad-name",
                format!("placeholder `{name}` is not an identifier"),
            ));
        }
        let placeholder_variant = placeholder.clone().filter(|_| new_variant.is_none());
        let home = constants[0].file;
        let home_info = analysis.file(home).expect("file of a constant");
        let home_module = analysis
            .resolved
            .declarations
            .iter()
            .find(|declaration| declaration.id == constants[0].id)
            .map(|declaration| declaration.id.module.clone())
            .expect("declared");
        if analysis.resolved.declarations.iter().any(|declaration| {
            declaration.id.module == home_module
                && declaration.id.owner.is_none()
                && *declaration.id.name == *enum_name
        }) {
            return Err(Refusal::new(
                "name-taken",
                format!("`{enum_name}` is already declared in {}", home_info.path),
            ));
        }
        // A constant used other than by a call, or in code the compiler did
        // not analyse, keeps its function.
        let mut unanalysed = Vec::new();
        for constant in &constants {
            let references =
                collect_references(analysis, ResolvedUseTarget::Definition(constant.id.clone()));
            if let Some(site) = references.sites.iter().find(|site| site.role != "call") {
                let info = analysis.file(site.file).expect("file of a site");
                let (line, column) = info.line_col(site.start);
                return Err(Refusal::new(
                    "not-a-call",
                    format!(
                        "`{}` is used other than by a call at {}:{line}:{column}",
                        constant.id.name, info.path
                    ),
                ));
            }
            unanalysed.extend(
                references
                    .unverified
                    .iter()
                    .map(|(file, start, end, _)| (*file, *start, *end)),
            );
        }

        // --- Value flow --------------------------------------------------
        let walker = Walker {
            analysis,
            sites: analysis
                .sites
                .iter()
                .filter(|site| site.exact)
                .map(|site| ((site.file, site.start), site))
                .collect(),
            decls: analysis
                .declaration_names
                .iter()
                .map(|(target, (file, start, _))| (target, (*file, *start)))
                .collect(),
            constants: &constants,
        };
        let mut flow = Flow::new();
        // Every `==`/`!=`, with the sources of each side.
        let mut comparisons: Vec<(u32, u32, u32, Vec<Leaf>, Vec<Leaf>)> = Vec::new();
        // Every equality (`==`, `!=`, `@assert_eq`, `@assert_ne`) and the
        // ranges of its operands.
        let mut equalities: Vec<(u32, std::ops::Range<u32>, Vec<std::ops::Range<u32>>)> =
            Vec::new();
        let files = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .collect::<Vec<_>>();
        for info in &files {
            let Some(tree) = info.tree() else { continue };
            let file = info.file;
            for node in descendants(tree.root()) {
                match node.kind() {
                    SyntaxKind::Let => {
                        let Some(pattern) =
                            child_nodes(node).find(|child| child.kind() == SyntaxKind::LetPattern)
                        else {
                            continue;
                        };
                        let Some((start, _)) = first_ident(pattern) else {
                            continue;
                        };
                        let Some(init) = child_nodes(node)
                            .filter(|child| {
                                !matches!(child.kind(), SyntaxKind::LetPattern | SyntaxKind::Type)
                            })
                            .last()
                        else {
                            continue;
                        };
                        let mut leaves = walker.leaves(file, init);
                        leaves.push(Leaf::Slot(Slot::Decl(file, start)));
                        flow.join(&leaves);
                    }
                    SyntaxKind::Assign if operator(node).as_deref() == Some("=") => {
                        let mut children = child_nodes(node);
                        let (Some(place), Some(value)) = (children.next(), children.next()) else {
                            continue;
                        };
                        let place = walker.leaves(file, place);
                        if let [Leaf::Slot(slot)] = place.as_slice() {
                            let mut leaves = walker.leaves(file, value);
                            leaves.push(Leaf::Slot(*slot));
                            flow.join(&leaves);
                        }
                    }
                    SyntaxKind::FieldInit => {
                        let Some(name) = first_ident(node) else {
                            continue;
                        };
                        let Some(site) = walker.site(file, name) else {
                            continue;
                        };
                        let Some(slot) = walker.slot_of_target(&site.target) else {
                            continue;
                        };
                        let Some(value) = child_nodes(node).last() else {
                            continue;
                        };
                        let mut leaves = walker.leaves(file, value);
                        leaves.push(Leaf::Slot(slot));
                        flow.join(&leaves);
                    }
                    SyntaxKind::Call | SyntaxKind::MethodCall => {
                        let Some(target) = walker.callee(file, node) else {
                            continue;
                        };
                        if walker.seed(target).is_some() {
                            continue;
                        }
                        let Some(params) = callee_params(analysis, target) else {
                            continue;
                        };
                        let Some(args) =
                            child_nodes(node).find(|child| child.kind() == SyntaxKind::ArgList)
                        else {
                            continue;
                        };
                        let args = child_nodes(args).collect::<Vec<_>>();
                        if args.len() != params.len() {
                            continue;
                        }
                        for (arg, param) in args.into_iter().zip(params) {
                            let mut leaves = walker.leaves(file, arg);
                            leaves.push(Leaf::Slot(param));
                            flow.join(&leaves);
                        }
                    }
                    SyntaxKind::Binary
                        if matches!(operator(node).as_deref(), Some("==" | "!=")) =>
                    {
                        let leaves = child_nodes(node)
                            .flat_map(|side| walker.leaves(file, side))
                            .map(|leaf| match leaf {
                                Leaf::Literal {
                                    value,
                                    file,
                                    start,
                                    end,
                                    ..
                                } => Leaf::Literal {
                                    value,
                                    file,
                                    start,
                                    end,
                                    tested: true,
                                },
                                other => other,
                            })
                            .collect::<Vec<_>>();
                        flow.join(&leaves);
                        let mut sides = child_nodes(node).map(|side| walker.leaves(file, side));
                        if let (Some(left), Some(right)) = (sides.next(), sides.next()) {
                            let range = node.text_range();
                            comparisons.push((file, range.start, range.end, left, right));
                        }
                        equalities.push((
                            file,
                            node.text_range(),
                            child_nodes(node).map(|side| side.text_range()).collect(),
                        ));
                    }
                    // Any intrinsic may compare its operands as `==` does
                    // (`@assert_eq`, `@assert_ne`, and any added later), so
                    // each one counts as an equality of its arguments.
                    SyntaxKind::Intrinsic => {
                        let args = match child_nodes(node)
                            .find(|child| child.kind() == SyntaxKind::ArgList)
                        {
                            Some(list) => child_nodes(list).collect::<Vec<_>>(),
                            None => child_nodes(node).collect(),
                        };
                        if !args.is_empty() {
                            equalities.push((
                                file,
                                node.text_range(),
                                args.iter().map(|arg| arg.text_range()).collect(),
                            ));
                        }
                    }
                    SyntaxKind::Function | SyntaxKind::Method => {
                        let Some((start, _)) = name_before(
                            node,
                            |child| matches!(child, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::LParen),
                        ) else {
                            continue;
                        };
                        let Some(body) =
                            child_nodes(node).find(|child| child.kind() == SyntaxKind::Block)
                        else {
                            continue;
                        };
                        let mut leaves = walker.leaves(file, body);
                        leaves.push(Leaf::Slot(Slot::Ret(file, start)));
                        flow.join(&leaves);
                    }
                    SyntaxKind::Jump => {
                        let Some(value) = child_nodes(node).next() else {
                            continue;
                        };
                        let Some(function) = enclosing_function(node) else {
                            continue;
                        };
                        let Some((start, _)) = name_before(
                            function,
                            |child| matches!(child, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::LParen),
                        ) else {
                            continue;
                        };
                        let mut leaves = walker.leaves(file, value);
                        leaves.push(Leaf::Slot(Slot::Ret(file, start)));
                        flow.join(&leaves);
                    }
                    _ => {}
                }
            }
        }

        // --- Decisions ---------------------------------------------------
        let mut decisions: Vec<Decision> = Vec::new();
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut literal_matches = 0usize;
        let mut placeholder_sites = Vec::new();
        // Inserted references: a variant path (its index) or a type.
        let mut inserted: HashMap<(u32, u32, u32), Option<usize>> = HashMap::new();
        let mut unmatched_literals = 0usize;
        let family_slots = flow
            .index
            .keys()
            .copied()
            .collect::<Vec<_>>()
            .into_iter()
            .filter(|slot| flow.in_family(*slot))
            .collect::<BTreeSet<_>>();
        // The spelling of the enum's type in each file that needs it.
        let home_physical = home_info.physical.clone();
        let mut spellings: HashMap<u32, Option<String>> = HashMap::new();
        let mut spelling =
            |file: u32, decisions: &mut Vec<Decision>, at: (u32, u32)| -> Option<String> {
                let spelled = spellings
                    .entry(file)
                    .or_insert_with(|| {
                        if file == home {
                            Some(enum_name.clone())
                        } else {
                            import_binding(analysis, file, &home_physical)
                                .map(|binding| format!("{binding}.{enum_name}"))
                        }
                    })
                    .clone();
                if spelled.is_none() {
                    decisions.push(Decision {
                        file,
                        start: at.0,
                        end: at.1,
                        reason: format!(
                            "this file does not import {}, where the enum is declared",
                            home_info.path
                        ),
                    });
                }
                spelled
            };
        let primitive = return_type.clone().unwrap_or_default();
        for slot in &family_slots {
            let (Slot::Decl(file, start) | Slot::Ret(file, start)) = *slot;
            let Some(info) = analysis.file(file) else {
                continue;
            };
            let end = start
                + info.text()[start as usize..]
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .count() as u32;
            if !info.editable {
                decisions.push(Decision {
                    file,
                    start,
                    end,
                    reason: format!(
                        "a family value flows into `{}` in {}, which cannot be edited",
                        &info.text()[start as usize..end as usize],
                        info.path
                    ),
                });
                continue;
            }
            let Some(tree) = info.tree() else { continue };
            match slot_type(tree, *slot) {
                Some(ty) if ty.to_text().trim() == primitive => {
                    if let Some(spelled) = spelling(file, &mut decisions, (start, end)) {
                        let range = ty.text_range();
                        inserted.insert((file, range.start, range.end), None);
                        edits.entry(file).or_default().push(TextEdit {
                            start: range.start,
                            end: range.end,
                            text: spelled,
                        });
                    }
                }
                Some(ty) => decisions.push(Decision {
                    file,
                    start,
                    end,
                    reason: format!("declared as `{}`, not `{primitive}`", ty.to_text().trim()),
                }),
                // An unannotated local takes its type from its initializer.
                None => {}
            }
        }
        let family = flow.find(SEED_NODE);
        let inflow = std::mem::take(&mut flow.inflow);
        // The values of the family's literals that are none of the constants.
        let mut extra_values = BTreeSet::new();
        for (node, leaf) in &inflow {
            if let Leaf::Literal { value, .. } = leaf
                && flow.find(*node) == family
                && !constants.iter().any(|constant| constant.value == *value)
            {
                extra_values.insert(value.clone());
            }
        }
        // Refused below, after any site that explains why no literal reached
        // the family (an array or payload the flow cannot follow).
        let unused_new_variant = new_variant.clone().filter(|_| extra_values.is_empty());
        let extra_value = match (&new_variant, extra_values.len()) {
            (Some(_), 1) => extra_values.iter().next().cloned(),
            _ => None,
        };
        let mut new_variant_sites = 0usize;
        for (node, leaf) in inflow {
            if flow.find(node) != family {
                continue;
            }
            match leaf {
                Leaf::Literal {
                    value,
                    file,
                    start,
                    end,
                    tested,
                } => {
                    let variant = match constants.iter().find(|constant| constant.value == value) {
                        Some(constant) => {
                            literal_matches += 1;
                            Some(constant.variant.clone())
                        }
                        None if new_variant.is_some() && extra_value.is_some() => {
                            new_variant_sites += 1;
                            new_variant.clone()
                        }
                        None if new_variant.is_some() => {
                            decisions.push(Decision {
                                file,
                                start,
                                end,
                                reason: format!("the family holds several values that are none of the constants ({}); one new variant cannot stand for them all, so add a constant function for each first", extra_values.iter().cloned().collect::<Vec<_>>().join(", ")),
                            });
                            None
                        }
                        // A value the program tests for is one it tells
                        // apart from every constant: no variant stands for it.
                        None if tested => {
                            decisions.push(Decision {
                                file,
                                start,
                                end,
                                reason: format!("the program compares family values with {value}, which is none of the constants' values, so it tells that value apart from every variant; name a new variant for it (placeholder: \"Unset\") or add a constant function returning {value} first"),
                            });
                            None
                        }
                        None => match &placeholder_variant {
                            Some(variant) => {
                                placeholder_sites.push((file, start, end, value.clone()));
                                Some(variant.clone())
                            }
                            None => {
                                unmatched_literals += 1;
                                decisions.push(Decision {
                                    file,
                                    start,
                                    end,
                                    reason: format!("the literal {value} flows into the family but is none of the constants' values; pass placeholder: a new variant name (safe) or an existing variant"),
                                });
                                None
                            }
                        },
                    };
                    if let Some(variant) = variant
                        && let Some(spelled) = spelling(file, &mut decisions, (start, end))
                    {
                        let index = constants
                            .iter()
                            .position(|constant| constant.variant == variant)
                            .or(new_variant.as_ref().map(|_| constants.len()));
                        inserted.insert((file, start, end), index);
                        edits.entry(file).or_default().push(TextEdit {
                            start,
                            end,
                            text: format!("{spelled}.{variant}"),
                        });
                    }
                }
                Leaf::Unknown { file, start, end } => {
                    let info = analysis.file(file).expect("file of a leaf");
                    decisions.push(Decision {
                        file,
                        start,
                        end,
                        reason: format!(
                            "`{}` flows into the family; the tool cannot trace where it comes from",
                            &info.text()[start as usize..end as usize]
                        ),
                    });
                }
                _ => {}
            }
        }
        // Every family value must be used where an enum value works, and
        // every constant call becomes its variant.
        let mut chains = Vec::new();
        for info in &files {
            let Some(tree) = info.tree() else { continue };
            let file = info.file;
            for node in descendants(tree.root()) {
                if !matches!(
                    node.kind(),
                    SyntaxKind::Path
                        | SyntaxKind::FieldAccess
                        | SyntaxKind::Call
                        | SyntaxKind::MethodCall
                ) {
                    continue;
                }
                let leaves = walker.leaves(file, node);
                let family_value = match leaves.as_slice() {
                    [Leaf::Seed(_)] => true,
                    [Leaf::Slot(slot)] => family_slots.contains(slot),
                    _ => false,
                };
                if !family_value {
                    continue;
                }
                // A place's base is not its value: `a.b` is checked as a whole.
                if let Some(parent) = node.parent()
                    && parent.kind() == SyntaxKind::FieldAccess
                    && child_nodes(parent).next() == Some(node)
                    && matches!(walker.leaves(file, parent).as_slice(), [Leaf::Slot(slot)] if family_slots.contains(slot))
                {
                    continue;
                }
                if let [Leaf::Seed(index)] = leaves.as_slice() {
                    let range = node.text_range();
                    let name = name_before(node, is_arg_list).expect("a callee");
                    let qualifier = &info.text()[range.start as usize..name.0 as usize];
                    let text = format!("{qualifier}{enum_name}.{}", constants[*index].variant);
                    inserted.insert((file, range.start, range.end), Some(*index));
                    edits.entry(file).or_default().push(TextEdit {
                        start: range.start,
                        end: range.end,
                        text,
                    });
                }
                // An argument must fill a parameter the flow followed.
                let followed = |parent: SyntaxNode<'_>, child: SyntaxNode<'_>| {
                    let call = parent.parent()?;
                    let params = callee_params(analysis, walker.callee(file, call)?)?;
                    let position = child_nodes(parent).position(|arg| arg == child)?;
                    params
                        .get(position)
                        .filter(|param| family_slots.contains(param))
                        .map(|_| ())
                };
                // A stored value must land in a slot the flow followed.
                let stored_in_family = |place: SyntaxNode<'_>| matches!(walker.leaves(file, place).as_slice(), [Leaf::Slot(slot)] if family_slots.contains(slot));
                let returned_from_main = |function: Option<SyntaxNode<'_>>| {
                    function
                        .filter(|function| function.kind() == SyntaxKind::Function)
                        .and_then(|function| name_before(function, |child| matches!(child, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::LParen)))
                        .is_some_and(|(start, end)| &info.text()[start as usize..end as usize] == "main")
                };
                let unfollowed = consumer(node).and_then(|(parent, child)| match parent.kind() {
                    SyntaxKind::ArgList if followed(parent, child).is_none() => {
                        Some("passed to a call the tool cannot follow".to_owned())
                    }
                    SyntaxKind::Assign
                        if child_nodes(parent).next() != Some(child)
                            && !child_nodes(parent).next().is_some_and(stored_in_family) =>
                    {
                        Some("stored into a place the tool cannot retype (an array element, or a field it cannot follow)".to_owned())
                    }
                    SyntaxKind::FieldInit => {
                        let field = first_ident(parent)
                            .and_then(|name| walker.site(file, name))
                            .and_then(|site| walker.slot_of_target(&site.target));
                        (!field.is_some_and(|slot| family_slots.contains(&slot))).then(|| {
                            "initializes a field the tool cannot follow (for example of a struct built by a type function)".to_owned()
                        })
                    }
                    SyntaxKind::Function if returned_from_main(Some(parent)) => {
                        Some("returned from main as the exit code".to_owned())
                    }
                    SyntaxKind::Jump if returned_from_main(enclosing_function(parent)) => {
                        Some("returned from main as the exit code".to_owned())
                    }
                    _ => None,
                });
                if let Some(reason) = unfollowed.or_else(|| {
                    consumer(node).and_then(|(parent, child)| numeric_use(parent, child))
                }) {
                    let range = node.text_range();
                    decisions.push(Decision {
                        file,
                        start: range.start,
                        end: range.end,
                        reason,
                    });
                }
            }
            for node in descendants(tree.root()) {
                if node.kind() == SyntaxKind::If
                    && node
                        .parent()
                        .is_none_or(|parent| parent.kind() != SyntaxKind::If)
                    && let Some(chain) = chain_at(&walker, file, node)
                {
                    chains.push(chain);
                }
            }
        }
        // Mapping a non-constant value to an existing variant is sound only
        // if nothing compares two family values that could hold it.
        let before_soundness = decisions.len();
        if !placeholder_sites.is_empty() {
            let constant_side = |leaves: &[Leaf]| match leaves {
                [Leaf::Seed(_)] => true,
                [Leaf::Literal { value, .. }] => {
                    constants.iter().any(|constant| constant.value == *value)
                }
                _ => false,
            };
            let family_side = |leaves: &[Leaf]| {
                leaves
                    .iter()
                    .any(|leaf| matches!(leaf, Leaf::Slot(slot) if family_slots.contains(slot)))
            };
            for (file, start, end, left, right) in &comparisons {
                if (family_side(left) || family_side(right))
                    && !constant_side(left)
                    && !constant_side(right)
                    && !matches!(left.as_slice(), [Leaf::Literal { .. }])
                    && !matches!(right.as_slice(), [Leaf::Literal { .. }])
                {
                    decisions.push(Decision {
                        file: *file,
                        start: *start,
                        end: *end,
                        reason: format!("compares two family values neither of which is a constant; either may hold a placeholder literal, so mapping it to the existing variant {} could change which branch runs; name a new variant instead (placeholder: \"Unset\")", placeholder_variant.clone().unwrap_or_default()),
                    });
                }
            }
            // A struct holding a family field compares field by field, so an
            // equality of values whose type may contain such a struct (at
            // any depth, or through a generic) could also tell them apart.
            let fields = family_slots
                .iter()
                .filter(|slot| slot_holder_kind(analysis, **slot) == Some(SyntaxKind::Field))
                .count();
            if fields > 0 {
                for (file, range, operands) in &equalities {
                    let Some(tree) = analysis.file(*file).and_then(FileInfo::tree) else {
                        continue;
                    };
                    let aggregate = operands.iter().any(|operand| {
                        node_at(tree, operand.start, operand.end)
                            .is_none_or(|node| may_be_aggregate(&walker, analysis, *file, node))
                    });
                    if aggregate {
                        decisions.push(Decision {
                            file: *file,
                            start: range.start,
                            end: range.end,
                            reason: format!("compares values whose type may contain a struct with a family field ({fields} family fields), field by field; a placeholder literal mapped into {} would compare equal to it there; name a new variant instead (placeholder: \"Unset\")", placeholder_variant.clone().unwrap_or_default()),
                        });
                    }
                }
            }
        }
        let unsound = decisions.len() - before_soundness;
        if decisions.is_empty()
            && let Some(name) = &unused_new_variant
        {
            return Err(Refusal::new(
                "bad-arguments",
                format!(
                    "placeholder `{name}` is not one of the variants, and no literal outside the constants' values flows into the family to need a new one"
                ),
            ));
        }
        if !decisions.is_empty() {
            decisions.sort_by_key(|decision| (decision.file, decision.start));
            decisions.dedup_by_key(|decision| (decision.file, decision.start, decision.end));
            let count = decisions.len();
            let (sites, _, more) = grouped_decisions(analysis, &decisions, 20);
            let variants = constants
                .iter()
                .map(|constant| constant.variant.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            let others = count - unmatched_literals;
            // Say exactly what the next call needs.
            let message = match (unmatched_literals, others) {
                (_, others) if unsound == others && unsound > 0 => format!(
                    "mapping the placeholder literals onto the existing variant {} would merge their value into it, and {unsound} comparisons could tell the two apart; nothing was changed. Name a new variant instead (placeholder: \"Unset\"), which keeps behaviour",
                    placeholder_variant.clone().unwrap_or_default()
                ),
                (literals, 0) => format!(
                    "{literals} integer literals flow into the family but equal no constant (placeholder defaults); nothing was changed. Call again with placeholder: \"<NewName>\" to add a variant for that value (keeps behaviour), or with one of {variants} to map them to it (refused if two family values are compared)"
                ),
                (0, others) => format!(
                    "{others} sites use the constants' values as numbers or feed other values into them, and Rue has no enum-integer conversion; nothing was changed. Change those sites first"
                ),
                (literals, others) => format!(
                    "{others} sites use the constants' values as numbers or feed other values into them, and Rue has no enum-integer conversion; change those first. {literals} integer literals equal no constant: pass placeholder: \"<NewName>\" for a new variant, or one of {variants}. Nothing was changed"
                ),
            };
            return Err(Refusal::new("needs-decision", message)
                .with(json!({"needsDecision": sites, "count": count, "more": more})));
        }

        // --- Matches -----------------------------------------------------
        // A new variant is never tested by a chain, so a final else stays.
        let all =
            (0..constants.len() + usize::from(new_variant.is_some())).collect::<BTreeSet<_>>();
        let mut fallbacks = 0usize;
        let mut dropped_fallbacks = 0usize;
        let mut open_chains = 0usize;
        chains.sort_by_key(|chain| chain.end - chain.start);
        for chain in &chains {
            let info = analysis.file(chain.file).expect("file of a chain");
            let text = info.text();
            let list = edits.entry(chain.file).or_default();
            let indent = line_indent(text, chain.start);
            let nl = line_ending(text, chain.start);
            let inner = format!("{indent}    ");
            let Some(spelled) = spelling(chain.file, &mut decisions, (chain.start, chain.end))
            else {
                continue;
            };
            let mut out = format!(
                "match {} {{{nl}",
                rewritten(text, chain.scrutinee.0, chain.scrutinee.1, list)
            );
            for (index, (start, end)) in &chain.arms {
                out.push_str(&format!(
                    "{inner}{spelled}.{} => {},{nl}",
                    constants[*index].variant,
                    rewritten(text, *start, *end, list)
                ));
            }
            let covered = chain
                .arms
                .iter()
                .map(|(index, _)| *index)
                .collect::<BTreeSet<_>>();
            match chain.otherwise {
                Some((start, end)) if covered != all => {
                    fallbacks += 1;
                    out.push_str(&format!(
                        "{inner}_ => {},{nl}",
                        rewritten(text, start, end, list)
                    ));
                }
                Some(_) => dropped_fallbacks += 1,
                None if covered != all => {
                    open_chains += 1;
                    out.push_str(&format!("{inner}_ => {{}},{nl}"));
                }
                None => {}
            }
            out.push_str(&format!("{indent}}}"));
            list.retain(|edit| edit.start < chain.start || edit.end > chain.end);
            list.push(TextEdit {
                start: chain.start,
                end: chain.end,
                text: out,
            });
        }

        // --- The declaration ---------------------------------------------
        let public = constants.iter().any(|constant| {
            analysis
                .resolved
                .declarations
                .iter()
                .any(|declaration| declaration.id == constant.id && declaration.is_public)
        });
        let declaration = format!(
            "{}enum {enum_name} {{ {} }}",
            if public { "pub " } else { "" },
            constants
                .iter()
                .map(|constant| constant.variant.as_str())
                .chain(new_variant.as_deref().filter(|_| extra_value.is_some()))
                .collect::<Vec<_>>()
                .join(", ")
        );
        let home_text = home_info.text();
        let list = edits.entry(home).or_default();
        let keep_constants = !unanalysed.is_empty();
        let mut dropped_docs = 0usize;
        let mut dropped_trailing = 0usize;
        let mut dropped_attributes = 0usize;
        let first = constants
            .iter()
            .map(|constant| constant.item)
            .min()
            .expect("constants");
        if keep_constants {
            let indent = line_indent(home_text, first.0);
            list.push(TextEdit {
                start: first.0,
                end: first.0,
                text: format!(
                    "{declaration}{nl}{nl}{indent}",
                    nl = line_ending(home_text, first.0)
                ),
            });
        } else {
            for constant in &constants {
                if doc_start(home_text, constant.item.0) != constant.item.0 {
                    dropped_docs += 1;
                }
                let (docs, attribute) = inner_docs(home_text, constant.item);
                dropped_docs += docs;
                dropped_attributes += usize::from(attribute);
                if last_on_line(home_text, constant.item.1)
                    && trailing_comment(home_text, constant.item.1)
                {
                    dropped_trailing += 1;
                }
                if constant.item == first {
                    list.push(TextEdit {
                        // Spaces after an item before it on the line go too.
                        start: if first_on_line(home_text, first.0) {
                            doc_start(home_text, first.0)
                        } else {
                            home_text[..first.0 as usize]
                                .trim_end_matches([' ', '\t'])
                                .len() as u32
                        },
                        end: if last_on_line(home_text, first.1)
                            && trailing_comment(home_text, first.1)
                        {
                            home_text[first.1 as usize..]
                                .find(['\r', '\n'])
                                .map_or(home_text.len() as u32, |index| first.1 + index as u32)
                        } else {
                            first.1
                        },
                        // After another item on the line, the enum starts its own.
                        text: if first_on_line(home_text, first.0) {
                            declaration.clone()
                        } else {
                            format!("{}{declaration}", line_ending(home_text, first.0))
                        },
                    });
                } else {
                    let (start, end) = item_removal(home_text, constant.item);
                    list.push(TextEdit {
                        start,
                        end,
                        text: String::new(),
                    });
                }
            }
        }

        // Every inserted reference must name the new enum. A same-named
        // binding in the enclosing function would capture it: refuse such a
        // site up front, and have the check confirm each inserted reference
        // resolves to the enum in the edited program.
        let mut shadowed = Vec::new();
        for (file, list) in &edits {
            let Some(info) = analysis.file(*file) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            for edit in list {
                if edit.text.is_empty() || !edit.text.contains(enum_name.as_str()) {
                    continue;
                }
                // The name the inserted path starts with: the enum's own in
                // its module, else the module binding.
                let head = if *file == home {
                    enum_name.clone()
                } else {
                    match import_binding(analysis, *file, &home_info.physical) {
                        Some(binding) => binding,
                        None => continue,
                    }
                };
                if let Some((start, name)) = shadowing_binding(tree, edit.start, &head) {
                    let (line, column) = info.line_col(start);
                    shadowed.push(
                        json!({"path": info.path, "line": line, "column": column, "binding": name}),
                    );
                }
            }
        }
        // Test-only, debug builds only: lets the protocol test reach the
        // resolution check behind this one. That check does not see paths
        // inside rebuilt matches, so for bindings around a converted chain
        // this up-front check is the only defence.
        let skip_binding_check =
            cfg!(debug_assertions) && std::env::var_os("RUE_MCP_TEST_SKIP_BINDING_CHECK").is_some();
        if !shadowed.is_empty() && !skip_binding_check {
            shadowed.sort_by_key(|site| site.to_string());
            shadowed.dedup();
            return Err(Refusal::new(
                "name-taken",
                format!("a local, parameter or binding named like the inserted `{enum_name}` path is in scope where the tool would write it, and would capture it; rename it first or choose another name"),
            )
            .with(json!({"count": shadowed.len(), "sites": shadowed.into_iter().take(20).collect::<Vec<_>>()})));
        }
        let enum_id = ResolvedDefinitionId {
            module: home_module.clone(),
            kind: "enum",
            owner: None,
            name: Arc::from(enum_name.as_str()),
        };
        let mut probes = Vec::new();
        for (file, list) in &edits {
            for edit in list {
                let Some(expected) = inserted.get(&(*file, edit.start, edit.end)) else {
                    continue;
                };
                let (target, required) = match expected {
                    Some(index) => (
                        ResolvedUseTarget::Variant {
                            owner: enum_id.clone(),
                            index: *index as u32,
                        },
                        true,
                    ),
                    // A written type's resolution is recorded only for
                    // analysed declarations.
                    None => (ResolvedUseTarget::Definition(enum_id.clone()), false),
                };
                probes.push(crate::edits::Probe {
                    file: *file,
                    edit_start: edit.start,
                    offset: 0,
                    len: edit.text.len() as u32,
                    label: edit.text.clone(),
                    expect: Some(crate::edits::Expectation { target, required }),
                });
            }
        }
        let changes = edits
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(file, list)| {
                let info = analysis.file(file).expect("file of an edit");
                (
                    info.physical.clone(),
                    info.path.clone(),
                    info.text().to_owned(),
                    list,
                )
            })
            .collect::<Vec<_>>();
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, false);
        options.probes = probes;
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;

        let mut behaviour = Vec::new();
        if literal_matches > 0 {
            behaviour.push(format!(
                "{literal_matches} integer literals that equal a constant's value became that variant"
            ));
        }
        if let (Some(name), Some(value)) = (&new_variant, &extra_value) {
            behaviour.push(format!(
                "added the variant {name} for the value {value}, which {new_variant_sites} literals held and no constant has; it stays distinct from every other variant, so comparisons and else branches behave as before"
            ));
        }
        // The one change of meaning the tool makes: name every site.
        if !placeholder_sites.is_empty() {
            const NAMED: usize = 20;
            let variant = placeholder_variant.clone().unwrap_or_default();
            let mut named = placeholder_sites
                .iter()
                .take(NAMED)
                .filter_map(|(file, start, end, _)| {
                    analysis.file(*file).map(|info| {
                        let (line, column) = info.line_col(*start);
                        let written = &info.text()[*start as usize..*end as usize];
                        format!("{}:{line}:{column} (was {written})", info.path)
                    })
                })
                .collect::<Vec<_>>()
                .join(", ");
            if placeholder_sites.len() > NAMED {
                named.push_str(&format!(" and {} more", placeholder_sites.len() - NAMED));
            }
            behaviour.push(format!(
                "placeholder: {} stored or passed literals that equal no constant became {variant}: {named}. This merges their old value into {variant}, a change of behaviour by request: anything that told the two apart now treats them as the same",
                placeholder_sites.len()
            ));
        }
        if fallbacks > 0 {
            behaviour.push(format!(
                "{fallbacks} if-chains became matches whose `_` arm is the old final else, covering the variants the chain did not test"
            ));
        }
        if dropped_fallbacks > 0 {
            behaviour.push(format!(
                "{dropped_fallbacks} if-chains tested every constant, so their final else, reachable only by a value that was none of them, was dropped"
            ));
        }
        if open_chains > 0 {
            behaviour.push(format!(
                "{open_chains} if-chains without an else became matches with an empty `_` arm"
            ));
        }
        if dropped_docs > 0 {
            behaviour.push(format!(
                "{dropped_docs} doc comments of the removed constants were removed with them; the enum and its variants have none"
            ));
        }
        if dropped_attributes > 0 {
            behaviour.push(format!(
                "{dropped_attributes} attribute lines on the removed constants (such as @allow) were removed with them"
            ));
        }
        if dropped_trailing > 0 {
            behaviour.push(format!(
                "{dropped_trailing} comments at the end of a removed constant's line were removed with it"
            ));
        }
        let files_retyped = family_slots
            .iter()
            .map(|(Slot::Decl(file, _) | Slot::Ret(file, _))| *file)
            .collect::<BTreeSet<_>>();
        if !keep_constants || files_retyped.len() > 1 {
            behaviour.push(format!(
                "Only code reachable from this program's roots was checked; unreachable callers and other programs importing {} were not.",
                home_info.path
            ));
        }
        if keep_constants {
            behaviour.push(format!(
                "the constant functions were kept: {} of their uses are in code the compiler did not analyse, listed under unanalysed",
                unanalysed.len()
            ));
        }
        let mut result = json!({
            "enum": {
                "name": enum_name,
                "module": home_info.path,
                "variants": constants
                    .iter()
                    .map(|constant| json!({"name": constant.variant, "from": constant.id.name.as_ref(), "value": constant.value}))
                    .chain(new_variant.iter().zip(&extra_value).map(|(name, value)| json!({"name": name, "from": null, "value": value})))
                    .collect::<Vec<_>>(),
            },
            "retyped": family_slots.len(),
            "retypedSlots": retyped_slots(analysis, &family_slots),
            "matches": chains.len(),
            "constantsRemoved": !keep_constants,
        });
        if !behaviour.is_empty() {
            result["behaviour"] = json!(behaviour);
        }
        if !unanalysed.is_empty() {
            let (sites, count, _) = grouped(
                analysis,
                unanalysed
                    .iter()
                    .map(|(file, start, end)| (*file, *start, *end, "unanalysed".to_owned())),
                20,
                false,
            );
            result["unanalysed"] = json!({"count": count, "sites": sites});
        }
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

/// The family's slots by name, so a caller sees what the flow pulled in:
/// `path:line name`, the first thirty, then a count.
fn retyped_slots(analysis: &Analysis, slots: &BTreeSet<Slot>) -> Value {
    const SHOWN: usize = 30;
    let owner_name = |node: SyntaxNode<'_>, text: &str| {
        name_before(node, |child| {
            matches!(child, SyntaxElement::Token(token) if matches!(token.kind(), rue_lexer::TokenKind::LParen | rue_lexer::TokenKind::LBrace))
        })
        .map(|(start, end)| text[start as usize..end as usize].to_owned())
        .unwrap_or_default()
    };
    let mut labels = slots
        .iter()
        .filter_map(|slot| {
            let (Slot::Decl(file, start) | Slot::Ret(file, start)) = *slot;
            let info = analysis.file(file)?;
            let tree = info.tree()?;
            let token = tree.token_at_offset(start)?;
            let name = token.text();
            let holder = token.parent();
            let text = info.text();
            let label = match (slot, holder.kind()) {
                (Slot::Ret(..), _) => format!("{name}() result"),
                (_, SyntaxKind::Param) => {
                    let function = holder
                        .parent()
                        .map(|f| owner_name(f, text))
                        .unwrap_or_default();
                    format!("{function}({name})")
                }
                (_, SyntaxKind::Field) => {
                    let owner = holder
                        .parent()
                        .map(|f| owner_name(f, text))
                        .unwrap_or_default();
                    format!("{owner}.{name}")
                }
                _ => format!("let {name}"),
            };
            let (line, _) = info.line_col(start);
            Some((info.path.clone(), line, label))
        })
        .collect::<Vec<_>>();
    labels.sort();
    let mut labels = labels
        .into_iter()
        .map(|(path, line, label)| format!("{path}:{line} {label}"))
        .collect::<Vec<_>>();
    let more = labels.len().saturating_sub(SHOWN);
    labels.truncate(SHOWN);
    if more > 0 {
        labels.push(format!("and {more} more"));
    }
    json!(labels)
}

/// The kind of node a slot's name token sits in.
fn slot_holder_kind(analysis: &Analysis, slot: Slot) -> Option<SyntaxKind> {
    let (Slot::Decl(file, start) | Slot::Ret(file, start)) = slot;
    let tree = analysis.file(file)?.tree()?;
    Some(tree.token_at_offset(start)?.parent().kind())
}

const PRIMITIVES: &[&str] = &[
    "u8", "u16", "u32", "u64", "usize", "i8", "i16", "i32", "i64", "isize", "bool", "f32", "f64",
    "str",
];

/// Whether an operand's value may be an aggregate (a struct, enum, array or
/// a generic type). Unknown counts as may.
fn may_be_aggregate(
    walker: &Walker<'_>,
    analysis: &Analysis,
    file: u32,
    node: SyntaxNode<'_>,
) -> bool {
    match node.kind() {
        SyntaxKind::Literal | SyntaxKind::Binary | SyntaxKind::Unary => false,
        SyntaxKind::Paren => child_nodes(node)
            .next()
            .is_none_or(|inner| may_be_aggregate(walker, analysis, file, inner)),
        SyntaxKind::Path
        | SyntaxKind::FieldAccess
        | SyntaxKind::Call
        | SyntaxKind::MethodCall
        | SyntaxKind::If
        | SyntaxKind::Match
        | SyntaxKind::Block => {
            let leaves = walker.leaves(file, node);
            leaves.is_empty()
                || leaves.iter().any(|leaf| match leaf {
                    Leaf::Seed(_) | Leaf::Literal { .. } => false,
                    Leaf::Slot(slot) => slot_may_hold_aggregate(analysis, *slot),
                    Leaf::Unknown { .. } => true,
                })
        }
        _ => true,
    }
}

/// Whether a slot's type may be an aggregate: its written type is not a
/// primitive, or, unwritten, the compiler resolved the local to a named type.
fn slot_may_hold_aggregate(analysis: &Analysis, slot: Slot) -> bool {
    let (Slot::Decl(file, start) | Slot::Ret(file, start)) = slot;
    let Some(tree) = analysis.file(file).and_then(FileInfo::tree) else {
        return true;
    };
    match slot_type(tree, slot) {
        Some(ty) => !PRIMITIVES.contains(&ty.to_text().trim()),
        // A function without a written result returns unit.
        None if matches!(slot, Slot::Ret(..)) => false,
        None => analysis
            .resolved
            .local_types
            .iter()
            .any(|(local_file, from, to, _)| *local_file == file && *from <= start && start < *to),
    }
}

/// The parameter slots a call fills, in order, excluding `self`.
fn callee_params(analysis: &Analysis, target: &ResolvedUseTarget) -> Option<Vec<Slot>> {
    let ResolvedUseTarget::Definition(id) = target else {
        return None;
    };
    let (file, start, end) = analysis
        .resolved
        .declarations
        .iter()
        .find(|declaration| declaration.id == *id)?
        .location?;
    let tree = analysis.file(file)?.tree()?;
    let node = node_at(tree, start, end).or_else(|| tree.covering_node(start..end))?;
    let node = find_kind(node, &[SyntaxKind::Function, SyntaxKind::Method])?;
    child_nodes(node)
        .filter(|child| child.kind() == SyntaxKind::Param)
        .map(|param| first_ident(param).map(|(start, _)| Slot::Decl(file, start)))
        .collect()
}

fn grouped_decisions(
    analysis: &Analysis,
    decisions: &[Decision],
    limit: usize,
) -> (Value, usize, usize) {
    let mut files: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for decision in decisions.iter().take(limit) {
        let Some(info) = analysis.file(decision.file) else {
            continue;
        };
        let (line, column) = info.line_col(decision.start);
        files.entry(info.path.clone()).or_default().push(json!([
            line,
            column,
            &info.text()[decision.start as usize..decision.end as usize],
            decision.reason
        ]));
    }
    (
        json!(files),
        decisions.len(),
        decisions.len().saturating_sub(limit),
    )
}
