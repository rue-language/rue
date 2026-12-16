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

mod constants;
mod containers;
mod guards;
mod kinds;
mod newtype;
mod seeds;
mod split;
mod spread;
pub(crate) use newtype::introduce_newtype_tool;
pub(crate) use split::split_field_tool;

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
/// field), a function's result, or the elements of the list that a
/// declaration holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Slot {
    Decl(u32, u32),
    Ret(u32, u32),
    Elem(u32, u32),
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
    /// Each joined flow: the value expression's file and range, and the
    /// slot it flows into, for a caller that follows direction.
    flows: Vec<(u32, std::ops::Range<u32>, Slot)>,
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
    /// Several sites can share a token: a field read on a call result is
    /// narrowed to the call's name.
    sites: HashMap<(u32, u32), Vec<&'a Site>>,
    /// Declaration name token of each declaration, field and parameter.
    decls: HashMap<&'a ResolvedUseTarget, (u32, u32)>,
    constants: &'a [Constant],
    /// Slots the flow must not join: a value in one is a boundary.
    blocked: Option<&'a dyn Fn(Slot) -> bool>,
    /// Field reads whose name the narrowing could not isolate (on a call
    /// result, `mk().a.id`), by the whole expression's range.
    wide_fields: HashMap<(u32, u32, u32), &'a Site>,
    /// The lists whose elements are followed, if any are.
    lists: Option<&'a containers::Containers>,
}

/// Sites narrowed to their name token, by token.
pub(super) fn exact_sites(analysis: &Analysis) -> HashMap<(u32, u32), Vec<&Site>> {
    let mut sites: HashMap<(u32, u32), Vec<&Site>> = HashMap::new();
    for site in analysis.sites.iter().filter(|site| site.exact) {
        sites.entry((site.file, site.start)).or_default().push(site);
    }
    sites
}

/// Sites of field reads and calls that were not narrowed to their name
/// token.
/// A range two such reads share (`a` and `id` of `mk().a.id`) is left out:
/// which field it reads is ambiguous.
fn wide_field_sites(analysis: &Analysis) -> HashMap<(u32, u32, u32), &Site> {
    let mut sites: HashMap<(u32, u32, u32), Option<&Site>> = HashMap::new();
    for site in analysis.sites.iter().filter(|site| {
        !site.exact
            && match &site.target {
                ResolvedUseTarget::Field { .. } => true,
                ResolvedUseTarget::Definition(_) => site.role == "call",
                _ => false,
            }
    }) {
        sites
            .entry((site.file, site.start, site.end))
            .and_modify(|known| {
                if known.is_some_and(|known| known.target != site.target) {
                    *known = None;
                }
            })
            .or_insert(Some(site));
    }
    sites
        .into_iter()
        .filter_map(|(key, site)| Some((key, site?)))
        .collect()
}

impl<'a> Walker<'a> {
    fn joins(&self, slot: Slot) -> bool {
        self.blocked.is_none_or(|blocked| !blocked(slot))
    }

    fn site_where(
        &self,
        file: u32,
        start: u32,
        wanted: impl Fn(&Site) -> bool,
    ) -> Option<&'a Site> {
        self.sites
            .get(&(file, start))?
            .iter()
            .copied()
            .find(|site| wanted(site))
    }

    /// The slot whose written type gives `node`'s type, blocked or not:
    /// a local or parameter, a field, or a call's result.
    fn written_slot(&self, file: u32, node: SyntaxNode<'_>) -> Option<Slot> {
        let target = self.written_target(file, node)?;
        let (decl_file, start) = *self.decls.get(&target)?;
        Some(match target {
            ResolvedUseTarget::Definition(_) => Slot::Ret(decl_file, start),
            _ => Slot::Decl(decl_file, start),
        })
    }

    /// The struct a field's or a function result's written type names, as
    /// the compiler resolved it.
    fn resolved_struct(&self, target: &ResolvedUseTarget) -> Option<ResolvedDefinitionId> {
        use rue_compiler::unstable::{ResolvedTypeShape, ResolvedTypeSlot};
        let (owner, wanted) = match target {
            ResolvedUseTarget::Field { owner, index } => (owner, ResolvedTypeSlot::Field(*index)),
            ResolvedUseTarget::Definition(id) => (id, ResolvedTypeSlot::Result),
            _ => return None,
        };
        let declaration = self
            .analysis
            .resolved
            .declarations
            .iter()
            .find(|declaration| declaration.id == *owner)?;
        declaration
            .types
            .iter()
            .find_map(|(slot, shape)| match shape {
                ResolvedTypeShape::Named(id) if *slot == wanted && id.kind == "struct" => {
                    Some(id.clone())
                }
                _ => None,
            })
    }

    fn written_target(&self, file: u32, node: SyntaxNode<'_>) -> Option<ResolvedUseTarget> {
        Some(match node.kind() {
            SyntaxKind::Paren => return self.written_target(file, child_nodes(node).next()?),
            SyntaxKind::Path => self
                .site_where(file, last_ident(node)?.0, |site| {
                    matches!(
                        site.target,
                        ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
                    )
                })?
                .target
                .clone(),
            SyntaxKind::FieldAccess => {
                let token = direct_tokens(node).filter(is_ident).last()?;
                self.field_site(file, token.text_range().start)?
                    .target
                    .clone()
            }
            SyntaxKind::Call | SyntaxKind::MethodCall => self.callee(file, node)?.clone(),
            _ => return None,
        })
    }

    fn field_site(&self, file: u32, start: u32) -> Option<&'a Site> {
        self.site_where(file, start, |site| {
            matches!(site.target, ResolvedUseTarget::Field { .. })
        })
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
        .filter(|slot| self.joins(*slot))
    }

    /// The function a call node calls, when the compiler resolved it.
    fn callee(&self, file: u32, node: SyntaxNode<'_>) -> Option<&'a ResolvedUseTarget> {
        let name = name_before(node, is_arg_list)?;
        let range = node.text_range();
        let site = self
            .site_where(file, name.0, |site| site.role == "call")
            .or_else(|| {
                self.wide_fields
                    .get(&(file, range.start, range.end))
                    .copied()
                    .filter(|site| site.role == "call")
            })?;
        matches!(&site.target, ResolvedUseTarget::Definition(id) if matches!(id.kind, "function" | "method" | "associated-function"))
            .then_some(&site.target)
    }

    /// The slots that a call's arguments go into, in order: the parameters,
    /// or the elements of the list it is called on.
    fn parameters(&self, file: u32, node: SyntaxNode<'_>) -> Option<Vec<Option<Slot>>> {
        let list = self
            .lists
            .and_then(|lists| lists.parameters(self, file, node));
        if list.is_some() {
            return list;
        }
        let target = self.callee(file, node)?;
        if self.seed(target).is_some() {
            return None;
        }
        let params = callee_params(self.analysis, target)?;
        Some(params.into_iter().map(Some).collect())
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
        let element = self.lists.and_then(|lists| lists.read(self, file, node));
        if let Some(slot) = element {
            return match self.joins(slot) {
                true => vec![Leaf::Slot(slot)],
                false => unknown(),
            };
        }
        match node.kind() {
            SyntaxKind::Paren => child_nodes(node)
                .next()
                .map_or_else(unknown, |inner| self.leaves(file, inner)),
            SyntaxKind::Path => {
                let Some(token) = last_ident(node) else {
                    return unknown();
                };
                let local = self.site_where(file, token.0, |site| {
                    matches!(
                        site.target,
                        ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
                    )
                });
                match local.map(|site| &site.target) {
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
                // A read whose name the narrowing missed sits at the start
                // of its expression (`mk().a` at `mk`), or keeps its range.
                let site = self
                    .field_site(file, token.0)
                    .or_else(|| {
                        let name =
                            &self.analysis.file(file)?.text()[token.0 as usize..token.1 as usize];
                        self.site_where(file, range.start, |site| {
                            site.role == "read"
                                && matches!(site.target, ResolvedUseTarget::Field { .. })
                                && member_name(&site.target, self.analysis).as_deref() == Some(name)
                        })
                    })
                    .or_else(|| {
                        self.wide_fields
                            .get(&(file, range.start, range.end))
                            .copied()
                    });
                if let Some(target @ ResolvedUseTarget::Field { .. }) =
                    site.map(|site| &site.target)
                {
                    return self
                        .slot_of_target(target)
                        .map_or_else(unknown, |slot| vec![Leaf::Slot(slot)]);
                }
                // A read the compiler records no use for (on a temporary,
                // `mk().a.id`): the field of that name of the struct the
                // base's slot is written as, as the compiler resolved that
                // type; by its written name only when one struct has it.
                let name = self
                    .analysis
                    .file(file)
                    .map(|info| info.text()[token.0 as usize..token.1 as usize].to_owned())
                    .unwrap_or_default();
                let base = child_nodes(node).next();
                let resolved = base
                    .and_then(|base| self.written_target(file, base))
                    .and_then(|target| self.resolved_struct(&target))
                    .and_then(|owner| {
                        self.decls.keys().copied().find(|target| {
                            matches!(target, ResolvedUseTarget::Field { owner: id, .. } if *id == owner)
                                && member_name(target, self.analysis).as_deref() == Some(name.as_str())
                        })
                    });
                if let Some(target) = resolved {
                    return self
                        .slot_of_target(target)
                        .map_or_else(unknown, |slot| vec![Leaf::Slot(slot)]);
                }
                base.and_then(|base| self.written_slot(file, base))
                    .and_then(|slot| {
                        let (Slot::Decl(base_file, _) | Slot::Ret(base_file, _) | Slot::Elem(base_file, _)) = slot;
                        let tree = self.analysis.file(base_file)?.tree()?;
                        let written = slot_type(tree, slot)?.to_text();
                        let owner = written.trim().rsplit('.').next()?.to_owned();
                        let name = &self.analysis.file(file)?.text()
                            [token.0 as usize..token.1 as usize];
                        let mut fields = self.decls.keys().filter(|target| {
                            matches!(target, ResolvedUseTarget::Field { owner: id, .. } if *id.name == *owner)
                                && member_name(target, self.analysis).as_deref() == Some(name)
                        });
                        let target = fields.next()?;
                        // Two structs of that name: not this tool's guess.
                        fields.next().is_none().then_some(*target)
                    })
                    .and_then(|target| self.slot_of_target(target))
                    .map_or_else(unknown, |slot| vec![Leaf::Slot(slot)])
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
pub(super) fn block_tail(block: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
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
pub(super) fn import_binding(analysis: &Analysis, file: u32, target: &Path) -> Option<String> {
    let info = analysis.file(file)?;
    let directory = info.physical.parent()?;
    let wanted = std::fs::canonicalize(target).ok()?;
    let tree = info.tree()?;
    child_nodes(tree.root())
        .filter(|item| item.kind() == SyntaxKind::Const)
        .find_map(|item| {
            let text = item.to_text();
            let (_, rest) = text.split_once("@import(\"")?;
            let (path, after) = rest.split_once('"')?;
            // Only a binding of the whole module, not of an item in it
            // (`const U = @import("m.rue").U;`).
            if after.trim_start_matches(')').trim() != ";" {
                return None;
            }
            let resolved = std::fs::canonicalize(directory.join(path)).ok()?;
            (resolved == wanted)
                .then(|| first_ident(item))
                .flatten()
                .map(|(start, end)| info.text()[start as usize..end as usize].to_owned())
        })
}

/// The type node a slot's declaration writes, if it writes one.
fn slot_type<'t>(tree: &'t SyntaxTree, slot: Slot) -> Option<SyntaxNode<'t>> {
    let (Slot::Decl(_, start) | Slot::Ret(_, start) | Slot::Elem(_, start)) = slot;
    let owner = tree.token_at_offset(start)?.parent();
    match slot {
        Slot::Ret(..) => child_nodes(owner).find(|child| child.kind() == SyntaxKind::Type),
        Slot::Decl(..) | Slot::Elem(..) => {
            let holder = if owner.kind() == SyntaxKind::LetPattern {
                owner.parent()?
            } else {
                owner
            };
            child_nodes(holder).find(|child| child.kind() == SyntaxKind::Type)
        }
    }
}

/// A parameter, `let` or pattern binding named `name` in the function or
/// test around `offset`: its name token's start.
pub(super) fn shadowing_binding(
    tree: &SyntaxTree,
    offset: u32,
    name: &str,
) -> Option<(u32, String)> {
    let node = tree.token_at_offset(offset)?.parent();
    let function = enclosing_function(node).or_else(|| {
        std::iter::successors(Some(node), |node| node.parent())
            .find(|node| node.kind() == SyntaxKind::Test)
    })?;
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
            if node.kind() == SyntaxKind::Param {
                return node.tokens().filter(is_ident).take(1).collect();
            }
            bound_names(node)
        })
        .find(|token| token.text() == name)
        .map(|token| (token.text_range().start, name.to_owned()))
}

/// The names that `node`, a pattern or a `for`, binds.
pub(super) fn bound_names(node: SyntaxNode<'_>) -> Vec<rue_parser::syntax::SyntaxToken<'_>> {
    // A `for` loop binds what its own pattern does, not its body's.
    if node.kind() == SyntaxKind::For {
        return child_nodes(node)
            .find(|child| child.kind() == SyntaxKind::LetPattern)
            .map(bound_names)
            .unwrap_or_default();
    }
    // In a pattern, a path segment (`Shape.Rect`) names a variant, a name
    // before a `:` a field, and one in a type or in a type function's
    // arguments (`Result(i32, E).Ok`) a type.
    let types = descendants(node)
        .into_iter()
        .filter(|node| matches!(node.kind(), SyntaxKind::Type | SyntaxKind::ArgList))
        .map(|node| node.text_range())
        .collect::<Vec<_>>();
    let tokens = node.tokens().collect::<Vec<_>>();
    let is = |index: Option<usize>, kinds: &[rue_lexer::TokenKind]| {
        index
            .and_then(|index| tokens.get(index))
            .is_some_and(|token| kinds.contains(&token.kind()))
    };
    use rue_lexer::TokenKind::{Colon, Dot, LBrace, LParen};
    (0..tokens.len())
        .filter(|index| is_ident(&tokens[*index]))
        .filter(|index| !is(index.checked_sub(1), &[Dot]))
        .filter(|index| !is(Some(index + 1), &[Dot, Colon, LBrace, LParen]))
        .map(|index| tokens[index])
        .filter(|token| {
            let at = token.text_range().start;
            !types
                .iter()
                .any(|range| range.start <= at && at < range.end)
        })
        .collect()
}

/// Every node of a tree, parents before children.
pub(super) fn descendants(node: SyntaxNode<'_>) -> Vec<SyntaxNode<'_>> {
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

pub(super) fn line_indent(text: &str, offset: u32) -> String {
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
pub(super) fn item_removal(text: &str, (start, end): (u32, u32)) -> (u32, u32) {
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
pub(super) fn first_on_line(text: &str, offset: u32) -> bool {
    let line_start = text[..offset as usize]
        .rfind('\n')
        .map_or(0, |index| index + 1);
    text[line_start..offset as usize].trim().is_empty()
}

/// Whether only whitespace or a `//` comment follows `offset` on its line.
pub(super) fn last_on_line(text: &str, offset: u32) -> bool {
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
pub(super) fn doc_start(text: &str, start: u32) -> u32 {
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
pub(super) fn line_ending(text: &str, offset: u32) -> &'static str {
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
    let usable = |name: &str| valid_identifier(name) && !matches!(name, "Self" | "self");
    if let Some(given) = &given_variants {
        for (index, name) in given.iter().enumerate() {
            if !usable(name) || given[..index].contains(name) {
                return Err(Refusal::new(
                    "bad-name",
                    format!("variant name `{name}` is not a distinct identifier; pass variants"),
                ));
            }
        }
        if listed
            .as_ref()
            .is_some_and(|listed| listed.len() != given.len())
        {
            return Err(Refusal::new(
                "bad-arguments",
                "variants must name one variant per constant",
            ));
        }
    }
    if let Some(name) = placeholder.as_deref().filter(|name| !usable(name)) {
        return Err(Refusal::new(
            "bad-name",
            format!("placeholder `{name}` is not an identifier"),
        ));
    }
    let skip = leaves_unverified(arguments)?;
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
            if !usable(&variant)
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
        // Merging a non-constant value into an existing variant changes what
        // the program does wherever it told the two apart.
        // A placeholder naming an existing variant is an openly requested
        // behaviour change: the value is merged into that variant. The tool
        // does not try to prove the merge harmless.
        let merged_variant = placeholder.clone().filter(|_| new_variant.is_none());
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
            sites: exact_sites(analysis),
            decls: analysis
                .declaration_names
                .iter()
                .map(|(target, (file, start, _))| (target, (*file, *start)))
                .collect(),
            constants: &constants,
            blocked: None,
            wide_fields: wide_field_sites(analysis),
            lists: None,
        };
        let mut flow = Flow::new();
        let files = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .collect::<Vec<_>>();
        build_flow(&walker, &files, &mut flow, true);

        // --- Decisions ---------------------------------------------------
        let mut decisions: Vec<Decision> = Vec::new();
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut literal_matches = 0usize;
        // Inserted references: a variant path (its index) or a type.
        let mut inserted: HashMap<(u32, u32, u32), Option<usize>> = HashMap::new();
        let mut unmatched_literals = 0usize;
        // The family slot each numeric-use site reads, to find the slots
        // that explain a flood of sites.
        let mut decision_slots: Vec<((u32, u32), Slot)> = Vec::new();
        let mut merged_sites: Vec<(u32, u32, u32, String)> = Vec::new();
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
            let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) =
                *slot;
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
        let node_slots = flow
            .index
            .iter()
            .map(|(slot, node)| (*node, *slot))
            .collect::<HashMap<_, _>>();
        for (node, leaf) in inflow {
            if flow.find(node) != family {
                continue;
            }
            // A site a literal or untraced value causes goes with the slot
            // it flows into.
            let before = decisions.len();
            let into = node_slots.get(&node).copied();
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
                        None if merged_variant.is_some() => {
                            merged_sites.push((file, start, end, value.clone()));
                            merged_variant.clone()
                        }
                        None => {
                            unmatched_literals += 1;
                            decisions.push(Decision {
                                file,
                                start,
                                end,
                                reason: format!("the literal {value} flows into the family but is none of the constants' values; pass placeholder: a new variant name (keeps behaviour), or an existing variant to merge it into (a behaviour change the tool does not check)"),
                            });
                            None
                        }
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
            if decisions.len() > before
                && let (Some(slot), Some(last)) = (into, decisions.last())
            {
                decision_slots.push(((last.file, last.start), slot));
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
                            .and_then(|name| walker.field_site(file, name.0))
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
                    if let [Leaf::Slot(slot)] = leaves.as_slice() {
                        decision_slots.push(((file, range.start), *slot));
                    }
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
                (literals, 0) => format!(
                    "{literals} integer literals flow into the family but equal no constant (placeholder defaults); nothing was changed. Choose: (1) placeholder: \"<NewName>\" (none of {variants}) adds a variant and keeps behaviour; (2) placeholder: \"<ExistingVariant>\" merges the value into that variant, a behaviour change the tool does not check; (3) edit those literals to the intended constant and call again"
                ),
                (0, others) => format!(
                    "{others} sites use the constants' values as numbers or feed other values into them, and Rue has no enum-integer conversion; nothing was changed. Change those sites first"
                ),
                (literals, others) => format!(
                    "{others} sites use the constants' values as numbers or feed other values into them, and Rue has no enum-integer conversion; change those first. {literals} integer literals equal no constant: pass placeholder: \"<NewName>\", a name that is none of {variants}, for a new variant (or an existing variant to merge into, a behaviour change). Nothing was changed"
                ),
            };
            // When one shared slot explains most sites, name it instead of
            // listing the flood.
            let mixed = if count > MIXED_THRESHOLD {
                mixed_slots(
                    &walker,
                    &files,
                    &family_slots,
                    &decision_slots,
                    &flow.flows,
                    &constants,
                )
            } else {
                Vec::new()
            };
            let mixed = mixed
                .into_iter()
                .filter(|(_, explained)| explained.len() * 10 >= count)
                .take(3)
                .collect::<Vec<_>>();
            // How the constants got to each, when there is one to name.
            let reached = (!mixed.is_empty()).then(|| {
                let edges = spread::edges(&walker, &files, &flow, true);
                let origins = constants
                    .iter()
                    .filter_map(|constant| {
                        let target = ResolvedUseTarget::Definition(constant.id.clone());
                        let (file, start) = walker.decls.get(&target)?;
                        Some(Slot::Ret(*file, *start))
                    })
                    .collect::<Vec<_>>();
                let reached = spread::reach(&edges, &origins, &|_| true, None);
                (edges, reached)
            });
            let why = |slot: Slot| {
                let (edges, reached) = reached.as_ref()?;
                reached.hops(analysis, edges, slot)
            };
            // A site can pass through several slots, so the counts need
            // not add up.
            let labels = mixed
                    .iter()
                    .map(|(slot, explained)| {
                        let examples = explained
                            .iter()
                            .take(3)
                            .filter_map(|(file, start)| {
                                let info = analysis.file(*file)?;
                                let (line, column) = info.line_col(*start);
                                Some(format!("{}:{line}:{column}", info.path))
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        format!(
                            "{}: holds the constants' values and also other values; {} of the sites go through it, some perhaps also through another slot (examples: {examples}){}",
                            slot_name(analysis, *slot),
                            explained.len(),
                            why(*slot)
                                .map(|hops| format!("; the constants get there {hops}"))
                                .unwrap_or_default()
                        )
                    })
                    .collect::<Vec<_>>();
            if mixed
                .first()
                .is_some_and(|(_, explained)| explained.len() * 2 >= count)
            {
                let first = slot_name(analysis, mixed[0].0);
                let first = first.split(" (").next().unwrap_or_default().to_owned();
                let (sample, _, _) = grouped_decisions(analysis, &decisions, 5);
                return Err(Refusal::new(
                    "needs-decision",
                    format!("`{first}` mixes these constants with other values; give the constants their own field or split the slot first. {count} sites need a decision; a sample follows; nothing was changed"),
                )
                .with(json!({"mixedSlots": labels, "needsDecision": sample, "count": count, "more": count.saturating_sub(5)})));
            }
            // A flood of numeric uses of a slot that holds only the
            // constants is about the uses, not the slot: say which slot.
            if count > MIXED_THRESHOLD {
                let mut readers: BTreeMap<Slot, usize> = BTreeMap::new();
                for (_, slot) in &decision_slots {
                    *readers.entry(*slot).or_default() += 1;
                }
                if let Some((slot, reads)) = readers.into_iter().max_by_key(|(_, reads)| *reads)
                    && reads * 2 >= count
                {
                    let name = slot_name(analysis, slot);
                    let (sample, _, _) = grouped_decisions(analysis, &decisions, 5);
                    let mut detail = json!({"needsDecision": sample, "count": count, "more": count.saturating_sub(5)});
                    // A mixed slot that explains a smaller share is still
                    // worth naming.
                    if !labels.is_empty() {
                        detail["mixedSlots"] = json!(labels);
                    }
                    return Err(Refusal::new(
                        "needs-decision",
                        format!("{count} sites use the constants' values as numbers or feed other values into them, mostly through {name} ({reads} sites), and Rue has no enum-integer conversion; change those uses first. A sample follows; nothing was changed"),
                    )
                    .with(detail));
                }
            }
            return Err(Refusal::new("needs-decision", message)
                .with(json!({"needsDecision": sites, "count": count, "more": more})));
        }

        let undecided = undecided(analysis, &family_slots);
        if !skip {
            refuse_undecided(analysis, &undecided)?;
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
        let edited = edits.iter().flat_map(|(file, list)| {
            let written = |edit: &&TextEdit| !edit.text.is_empty();
            list.iter().filter(written).map(|edit| (*file, edit.start))
        });
        let unreached = unreached_changed(analysis, &edited.collect::<Vec<_>>());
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
        // First, so it cannot be missed.
        if let Some(variant) = merged_variant.as_ref().filter(|_| !merged_sites.is_empty()) {
            const NAMED: usize = 20;
            // In source order: by path, then position.
            merged_sites.sort_by_key(|(file, start, ..)| {
                (analysis.file(*file).map(|info| info.path.clone()), *start)
            });
            let values = merged_sites
                .iter()
                .filter_map(|(.., value)| value.parse::<u64>().ok())
                .collect::<BTreeSet<_>>();
            let merged = match values.len() {
                1 => format!("the value {} is", values.first().expect("one value")),
                _ => format!(
                    "the values {} are",
                    values
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            };
            let sites = match merged_sites.len() {
                1 => "1 site".to_owned(),
                count => format!("{count} sites"),
            };
            let mut named = merged_sites
                .iter()
                .take(NAMED)
                .filter_map(|(file, start, end, _)| {
                    analysis.file(*file).map(|info| {
                        let (line, column) = info.line_col(*start);
                        let written = &info.text()[*start as usize..*end as usize];
                        format!("{}:{line}:{column} (`{written}`)", info.path)
                    })
                })
                .collect::<Vec<_>>()
                .join(", ");
            if merged_sites.len() > NAMED {
                named.push_str(&format!(" and {} more", merged_sites.len() - NAMED));
            }
            behaviour.push(format!(
                "BEHAVIOUR CHANGE (requested): {merged} merged into {enum_name}.{variant} at {sites}: {named}. Code can no longer tell them apart, including comparisons and equality of values that contain it; this is the same as rewriting those literals to the constant before converting. The tool does not check that the merge is harmless"
            ));
        }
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
        if !keep_constants || visible_beyond_reachable(analysis, &family_slots) {
            behaviour.push(not_checked(analysis, &home_info.path));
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
            "behaviourChanged": !merged_sites.is_empty(),
            "matches": chains.len(),
            "constantsRemoved": !keep_constants,
        });
        if !behaviour.is_empty() {
            result["behaviour"] = json!(behaviour);
        }
        outside_the_roots(&mut result, analysis, &undecided, unreached);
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
            let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) =
                *slot;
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
            let label = match slot {
                Slot::Elem(..) => format!("elements of {label}"),
                _ => label,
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

/// Join the slots that values flow between, in every editable file: `let`,
/// assignment, argument, field initializer and return, and, with
/// `join_equality`, the two sides of `==` and `!=`.
fn build_flow(walker: &Walker<'_>, files: &[&FileInfo], flow: &mut Flow, join_equality: bool) {
    for info in files {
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
                    if walker.joins(Slot::Decl(file, start)) {
                        leaves.push(Leaf::Slot(Slot::Decl(file, start)));
                        flow.flows
                            .push((file, init.text_range(), Slot::Decl(file, start)));
                        flow.join(&leaves);
                    }
                }
                SyntaxKind::Assign if operator(node).as_deref() == Some("=") => {
                    let mut children = child_nodes(node);
                    let (Some(place), Some(value)) = (children.next(), children.next()) else {
                        continue;
                    };
                    let place = walker.leaves(file, place);
                    if let [Leaf::Slot(slot)] = place.as_slice() {
                        if walker.joins(*slot) {
                            let mut leaves = walker.leaves(file, value);
                            leaves.push(Leaf::Slot(*slot));
                            flow.flows.push((file, value.text_range(), *slot));
                            flow.join(&leaves);
                        }
                    }
                }
                SyntaxKind::FieldInit => {
                    let Some(name) = first_ident(node) else {
                        continue;
                    };
                    let Some(site) = walker.field_site(file, name.0) else {
                        continue;
                    };
                    let Some(slot) = walker.slot_of_target(&site.target) else {
                        continue;
                    };
                    let Some(value) = child_nodes(node).last() else {
                        continue;
                    };
                    if walker.joins(slot) {
                        let mut leaves = walker.leaves(file, value);
                        leaves.push(Leaf::Slot(slot));
                        flow.flows.push((file, value.text_range(), slot));
                        flow.join(&leaves);
                    }
                }
                SyntaxKind::Call | SyntaxKind::MethodCall => {
                    let Some(params) = walker.parameters(file, node) else {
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
                        if let Some(param) = param.filter(|param| walker.joins(*param)) {
                            let mut leaves = walker.leaves(file, arg);
                            leaves.push(Leaf::Slot(param));
                            flow.flows.push((file, arg.text_range(), param));
                            flow.join(&leaves);
                        }
                    }
                }
                SyntaxKind::Binary
                    if join_equality && matches!(operator(node).as_deref(), Some("==" | "!=")) =>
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
                    if walker.joins(Slot::Ret(file, start)) {
                        let mut leaves = walker.leaves(file, body);
                        leaves.push(Leaf::Slot(Slot::Ret(file, start)));
                        flow.flows
                            .push((file, body.text_range(), Slot::Ret(file, start)));
                        flow.join(&leaves);
                    }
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
                    if walker.joins(Slot::Ret(file, start)) {
                        let mut leaves = walker.leaves(file, value);
                        leaves.push(Leaf::Slot(Slot::Ret(file, start)));
                        flow.flows
                            .push((file, value.text_range(), Slot::Ret(file, start)));
                        flow.join(&leaves);
                    }
                }
                _ => {}
            }
        }
    }
}

/// Whether a retyped slot can be used by code the analysis did not follow:
/// a field, a parameter or a function result, unlike a local.
fn visible_beyond_reachable(analysis: &Analysis, slots: &BTreeSet<Slot>) -> bool {
    slots.iter().any(|slot| {
        let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = *slot;
        matches!(slot, Slot::Ret(..))
            || analysis
                .file(file)
                .and_then(FileInfo::tree)
                .and_then(|tree| tree.token_at_offset(start))
                .is_none_or(|token| token.parent().kind() != SyntaxKind::LetPattern)
    })
}

/// What an introduce tool does about the places [`undecided`] finds.
/// True to leave them: there is nothing it could change them to.
fn leaves_unverified(arguments: &Map<String, Value>) -> Result<bool, Refusal> {
    match super::fields::policy_argument(arguments)? {
        "include" => Err(Refusal::new(
            "bad-arguments",
            "what this tool can work out of unreached code it changes without being asked; pass unverified: \"skip\" to leave the rest as it is",
        )),
        policy => Ok(policy == "skip"),
    }
}

/// A place in code with no analysis that may use a retyped slot: its file and
/// range, and which slot's name it has.
type Undecided = (u32, u32, u32, String);

/// The functions with a body that `analysis` has none of, as nodes: generic
/// ones that nothing calls and ones with errors.
fn without_analysis<'a>(
    analysis: &'a Analysis,
) -> impl Iterator<Item = (&'a FileInfo, SyntaxNode<'a>)> {
    let files = analysis.files.iter().filter(|info| info.editable);
    files.flat_map(|info| {
        let bodies = analysis.resolved.bodies.iter();
        let bodies = bodies
            .filter(|body| body.file == info.file)
            .map(|body| (body.start, body.end))
            .collect::<Vec<_>>();
        let functions = info
            .tree()
            .map(|tree| descendants(tree.root()))
            .unwrap_or_default()
            .into_iter()
            .filter(|node| matches!(node.kind(), SyntaxKind::Function | SyntaxKind::Method))
            .collect::<Vec<_>>();
        let within = |(start, end): (u32, u32), node: &SyntaxNode<'_>| {
            let range = node.text_range();
            range.start <= start && end <= range.end
        };
        // A method that a type function writes has its own body in that of
        // the function: a body is of the innermost one around it.
        let analysed = bodies
            .iter()
            .filter_map(|body| {
                let around = functions.iter().filter(|node| within(*body, node));
                around
                    .map(|node| node.text_range())
                    .min_by_key(|range| range.end - range.start)
                    .map(|range| (range.start, range.end))
            })
            .collect::<BTreeSet<_>>();
        functions
            .into_iter()
            .filter(move |node| {
                let range = node.text_range();
                !analysed.contains(&(range.start, range.end))
                    && child_nodes(*node).any(|child| child.kind() == SyntaxKind::Block)
            })
            .map(move |node| (info, node))
            .collect::<Vec<_>>()
    })
}

/// The places in functions with no analysis that may use a slot of `slots`,
/// by the names and types written there, since nothing in them is resolved: a
/// call of a retyped function's name, an access or an initializer of a
/// retyped field's, unless what is written says that it is another type's.
fn undecided(analysis: &Analysis, slots: &BTreeSet<Slot>) -> Vec<Undecided> {
    use rue_lexer::TokenKind;
    let before = |node: SyntaxNode<'_>, text: &str, stop: TokenKind| {
        let stops = |child: &SyntaxElement<'_>| matches!(child, SyntaxElement::Token(token) if token.kind() == stop);
        name_before(node, stops).map(|(start, end)| text[start as usize..end as usize].to_owned())
    };
    let mut fields: HashMap<String, BTreeSet<String>> = HashMap::new();
    let mut functions = BTreeSet::new();
    for slot in slots {
        let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = *slot;
        let Some(info) = analysis.file(file) else {
            continue;
        };
        let Some(token) = info.tree().and_then(|tree| tree.token_at_offset(start)) else {
            continue;
        };
        let around = token.parent().parent();
        match (slot, token.parent().kind()) {
            (Slot::Ret(..), _) => {
                functions.insert(token.text().to_owned());
            }
            (_, SyntaxKind::Field) => {
                let owner = around.and_then(|owner| before(owner, info.text(), TokenKind::LBrace));
                let owners = fields.entry(token.text().to_owned()).or_default();
                owners.extend(owner);
            }
            (_, SyntaxKind::Param) => {
                functions.extend(
                    around.and_then(|function| before(function, info.text(), TokenKind::LParen)),
                );
            }
            _ => {}
        }
    }
    let mut found = BTreeSet::new();
    for (info, function) in without_analysis(analysis) {
        // A slot of its own, which a resolved call retypes: what it does with
        // that is not known.
        let range = function.text_range();
        let name = |start: u32| info.tree().and_then(|tree| tree.token_at_offset(start));
        found.extend(slots.iter().filter_map(|slot| {
            let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) =
                *slot;
            let name = name(start).filter(|_| file == info.file && range.contains(&start))?;
            let what = format!(
                "{} is retyped, and how it is used here is not known",
                name.text()
            );
            Some((file, start, name.text_range().end, what))
        }));
        // The last name of the type that `name` is written with here.
        let typed = |name: &str, at: SyntaxNode<'_>| {
            if name == "self" {
                let owner = std::iter::successors(Some(at), |node| node.parent())
                    .find(|node| node.kind() == SyntaxKind::Struct)?;
                return before(owner, info.text(), TokenKind::LBrace);
            }
            let binder = super::paths::local_at(at, name)?;
            let holder = std::iter::successors(Some(binder.name.parent()), |node| node.parent())
                .find(|node| matches!(node.kind(), SyntaxKind::Param | SyntaxKind::Let))?;
            let ty = child_nodes(holder).find(|child| child.kind() == SyntaxKind::Type)?;
            last_ident(ty).map(|(start, end)| info.text()[start as usize..end as usize].to_owned())
        };
        for node in descendants(function) {
            let (name, owners, owner) = match node.kind() {
                SyntaxKind::Call | SyntaxKind::MethodCall => {
                    let name = name_before(node, is_arg_list);
                    let name = name.map(|(start, end)| &info.text()[start as usize..end as usize]);
                    let Some(name) = name
                        .map(str::to_owned)
                        .filter(|name| functions.contains(name))
                    else {
                        continue;
                    };
                    (name, None, None)
                }
                // A function passed as a value.
                SyntaxKind::Path | SyntaxKind::FieldAccess
                    if node.tokens().last().is_some_and(|last| {
                        let called = info.tree().and_then(|tree| next_token(tree, last));
                        functions.contains(last.text())
                            && called.is_none_or(|next| next.kind() != TokenKind::LParen)
                            && super::paths::local_at(node, last.text()).is_none()
                    }) =>
                {
                    let name = node.tokens().last().map(|last| last.text().to_owned());
                    (name.unwrap_or_default(), None, None)
                }
                SyntaxKind::FieldAccess => {
                    let Some(name) = direct_tokens(node).filter(is_ident).last() else {
                        continue;
                    };
                    let base = child_nodes(node).next();
                    let base = base.filter(|base| base.tokens().count() == 1);
                    let owner = base.and_then(|base| typed(base.tokens().next()?.text(), base));
                    let Some(owners) = fields.get(name.text()) else {
                        continue;
                    };
                    (name.text().to_owned(), Some(owners), owner)
                }
                SyntaxKind::FieldInit => {
                    let Some((start, end)) = first_ident(node) else {
                        continue;
                    };
                    let name = info.text()[start as usize..end as usize].to_owned();
                    let literal = node.parent();
                    let owner = literal.and_then(|it| before(it, info.text(), TokenKind::LBrace));
                    let Some(owners) = fields.get(&name) else {
                        continue;
                    };
                    (name, Some(owners), owner)
                }
                _ => continue,
            };
            let elsewhere = match (&owners, &owner) {
                (Some(owners), Some(owner)) => !owners.contains(owner),
                _ => false,
            };
            if elsewhere {
                continue;
            }
            let what = match owners {
                Some(_) => format!("may use the retyped field {name}"),
                None => format!("may be the retyped function {name}"),
            };
            let range = node.text_range();
            found.insert((info.file, range.start, range.end, what));
        }
    }
    found.into_iter().collect()
}

/// [`undecided`] places as a result lists them.
fn undecided_rows(analysis: &Analysis, places: &[Undecided]) -> Value {
    const SHOWN: usize = 20;
    let rows = places
        .iter()
        .take(SHOWN)
        .filter_map(|(file, start, end, why)| {
            let info = analysis.file(*file)?;
            let (line, column) = info.line_col(*start);
            let text = &info.text()[*start as usize..*end as usize];
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let cut = text.chars().take(60).collect::<String>();
            Some(format!("{}:{line}:{column} `{cut}` ({why})", info.path))
        });
    json!({
        "count": places.len(),
        "sites": rows.collect::<Vec<_>>(),
        "more": places.len().saturating_sub(SHOWN),
    })
}

/// Add to `result` what it says of the code that no root reaches: the places
/// `left` as they are, which its `behaviour` names first, and the functions
/// changed.
fn outside_the_roots(
    result: &mut Value,
    analysis: &Analysis,
    left: &[Undecided],
    changed: Option<Value>,
) {
    if !left.is_empty() {
        result["unverified"] = undecided_rows(analysis, left);
        let first = json!(format!(
            "NOT UPDATED, as asked: {} in functions the compiler cannot analyse, listed under unverified, which may no longer compile",
            counted(left.len())
        ));
        match result["behaviour"].as_array_mut() {
            Some(behaviour) => behaviour.insert(0, first),
            None => result["behaviour"] = json!([first]),
        }
    }
    if let Some(changed) = changed {
        result["unreached"] = changed;
    }
}

fn counted(places: usize) -> String {
    match places {
        1 => "1 place".to_owned(),
        count => format!("{count} places"),
    }
}

/// Which users of `path` the check did not see.
fn not_checked(analysis: &Analysis, path: &str) -> String {
    if analysis.everywhere {
        format!(
            "Every function of this program that can be checked was, called or not; other programs and test files that import {path} and that its root does not were not."
        )
    } else {
        format!(
            "Only code reachable from this program's roots was checked; unreachable callers and other programs importing {path} were not."
        )
    }
}

/// Refuse an edit that may leave the code at `places` not compiling.
fn refuse_undecided(analysis: &Analysis, places: &[Undecided]) -> Result<(), Refusal> {
    if places.is_empty() {
        return Ok(());
    }
    Err(Refusal::new(
        "unverified-sites",
        format!(
            "{} in functions the compiler cannot analyse may use what is retyped, and would no longer compile: a generic function that nothing calls, or one that has errors. Nothing was changed. Call, fix or delete the function first, or pass unverified: \"skip\" to leave it as it is",
            counted(places.len())
        ),
    )
    .with(undecided_rows(analysis, places)))
}

/// The functions that no root reaches and that the edits at `places` change.
fn unreached_changed(analysis: &Analysis, places: &[(u32, u32)]) -> Option<Value> {
    const SHOWN: usize = 10;
    let mut changed = BTreeSet::new();
    let declarations = analysis.resolved.declarations.iter();
    for declaration in declarations.filter(|one| one.analysed && !one.reached) {
        let Some((file, start, end)) = declaration.location else {
            continue;
        };
        let within = |(of, at): &(u32, u32)| *of == file && (start..end).contains(at);
        let Some(info) = analysis.file(file).filter(|_| places.iter().any(within)) else {
            continue;
        };
        let target = ResolvedUseTarget::Definition(declaration.id.clone());
        let name = analysis.declaration_names.get(&target);
        let (line, _) = info.line_col(name.map_or(start, |(_, start, _)| *start));
        changed.insert(format!("{}:{line} {}", info.path, declaration.id.name));
    }
    (!changed.is_empty()).then(|| {
        json!({
            "count": changed.len(),
            "functions": changed.iter().take(SHOWN).collect::<Vec<_>>(),
            "note": "no root reaches these; they were changed, and type-checked, with the rest",
        })
    })
}

/// Above this many needs-decision sites, look for a shared slot that
/// explains them.
const MIXED_THRESHOLD: usize = 30;

/// Struct fields of the family ranked by how many numeric-use sites leave
/// the family when the field is cut out of the value flow: a field that
/// mixes the constants with unrelated numbers explains most of a flood.
fn mixed_slots(
    walker: &Walker<'_>,
    files: &[&FileInfo],
    family: &BTreeSet<Slot>,
    decision_slots: &[((u32, u32), Slot)],
    flows: &[(u32, std::ops::Range<u32>, Slot)],
    constants: &[Constant],
) -> Vec<(Slot, Vec<(u32, u32)>)> {
    const CANDIDATES: usize = 40;
    let analysis = walker.analysis;
    // Only a slot that something other than the constants flows into
    // mixes them with other values: a literal that is none of them, or a
    // value the flow cannot trace, directly or through other slots.
    let edges = flows
        .iter()
        .filter(|(.., target)| family.contains(target))
        .filter_map(|(file, range, target)| {
            let node = analysis
                .file(*file)
                .and_then(FileInfo::tree)
                .and_then(|tree| node_at(tree, range.start, range.end))?;
            Some((walker.leaves(*file, node), *target))
        })
        .collect::<Vec<_>>();
    let mut foreign = edges
        .iter()
        .filter(|(leaves, _)| {
            leaves.iter().any(|leaf| match leaf {
                Leaf::Literal { value, .. } => {
                    !constants.iter().any(|constant| constant.value == *value)
                }
                Leaf::Unknown { .. } => true,
                _ => false,
            })
        })
        .map(|(_, target)| *target)
        .collect::<BTreeSet<_>>();
    loop {
        let before = foreign.len();
        for (leaves, target) in &edges {
            if leaves
                .iter()
                .any(|leaf| matches!(leaf, Leaf::Slot(slot) if foreign.contains(slot)))
            {
                foreign.insert(*target);
            }
        }
        if foreign.len() == before {
            break;
        }
    }
    // Hubs first: the fields and parameters most values are written into.
    let mut writes: HashMap<Slot, usize> = HashMap::new();
    for (.., target) in flows {
        *writes.entry(*target).or_default() += 1;
    }
    let mut candidates = family
        .iter()
        .copied()
        .filter(|slot| foreign.contains(slot))
        .filter(|slot| {
            let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) =
                *slot;
            analysis
                .file(file)
                .and_then(FileInfo::tree)
                .and_then(|tree| tree.token_at_offset(start))
                .is_some_and(|token| {
                    matches!(token.parent().kind(), SyntaxKind::Field | SyntaxKind::Param)
                })
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|slot| std::cmp::Reverse(writes.get(slot).copied().unwrap_or(0)));
    let mut ranked = candidates
        .into_iter()
        .take(CANDIDATES)
        .map(|candidate| {
            let blocked = |slot: Slot| slot == candidate || !walker.joins(slot);
            let cut = Walker {
                analysis,
                sites: walker.sites.clone(),
                decls: walker.decls.clone(),
                constants: walker.constants,
                blocked: Some(&blocked),
                wide_fields: walker.wide_fields.clone(),
                lists: None,
            };
            let mut flow = Flow::new();
            build_flow(&cut, files, &mut flow, true);
            let explained = decision_slots
                .iter()
                .filter(|(_, slot)| !flow.in_family(*slot))
                .map(|(at, _)| *at)
                .collect::<Vec<_>>();
            (candidate, explained)
        })
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(_, explained)| std::cmp::Reverse(explained.len()));
    ranked
}

/// A slot's name and place: `Expr.a (path:line)`.
fn slot_name(analysis: &Analysis, slot: Slot) -> String {
    let label = retyped_slots(analysis, &BTreeSet::from([slot]));
    let label = label[0].as_str().unwrap_or_default();
    // `path:line Name.field` becomes `Name.field (path:line)`.
    match label.split_once(' ') {
        Some((place, name)) => format!("{name} ({place})"),
        None => label.to_owned(),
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
