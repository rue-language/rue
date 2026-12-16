//! `add-field` and `remove-field`: change a struct's fields and every place
//! that builds or takes apart one of its values (ADR-0099 named
//! refactorings).
//!
//! The literals are the ones the compiler resolved to the struct, under
//! whatever name they reach it: plain, `module.Name`, an alias or `Self`.
//! Code the compiler did not analyse records nothing, so a literal there is
//! found by following its written path through the modules' own declarations,
//! which Rue makes exact: an import binds a module, and a module-level name
//! has one declaration. Such a site is changed only when the caller asks
//! (`unverified`).

use super::db::{Snippet, extent_start, parse_snippet};
use super::introduce::{
    block_tail, bound_names, descendants, exact_sites, import_binding, line_ending, line_indent,
    shadowing_binding,
};
use super::list_text::{Element, List};
use super::moves::import_path;
use super::owned::{Owned, discarded, is_linear};
use super::paths::directory;
use super::*;
use rue_compiler::unstable::{ResolvedDeclaration, ResolvedTypeShape, ResolvedTypeSlot};
use rue_lexer::TokenKind;

mod flatten;
mod group;
pub(crate) use flatten::inline_struct_tool;
pub(crate) use group::extract_struct_tool;

/// Rows listed for each kind of site before the rest are counted.
pub(super) const SHOWN_SITES: usize = 20;

// --- Names written in a program ------------------------------------------------

/// The module-level declarations, by module and name.
pub(super) struct Items<'a> {
    pub(super) analysis: &'a Analysis,
    by_name: HashMap<(&'a str, &'a str), &'a ResolvedDeclaration>,
}

impl<'a> Items<'a> {
    pub(super) fn new(analysis: &'a Analysis) -> Self {
        let by_name = analysis
            .resolved
            .declarations
            .iter()
            .filter(|declaration| {
                declaration.id.owner.is_none()
                    && matches!(
                        declaration.id.kind,
                        "function" | "struct" | "enum" | "const" | "module"
                    )
            })
            .map(|declaration| {
                (
                    (&*declaration.id.module, &*declaration.id.name),
                    declaration,
                )
            })
            .collect();
        Self { analysis, by_name }
    }

    pub(super) fn get(&self, module: &str, name: &str) -> Option<&'a ResolvedDeclaration> {
        self.by_name.get(&(module, name)).copied()
    }

    /// The declaration a path such as `model.Vehicle` names when written in
    /// `module`, and the rest of the path after it (`.Variant`).
    pub(super) fn path<'p>(
        &self,
        module: &str,
        path: &'p [&'p str],
    ) -> Option<(&'a ResolvedDeclaration, &'p [&'p str])> {
        let (first, rest) = path.split_first()?;
        let declaration = self.get(module, first)?;
        match &declaration.imports {
            Some(target) if !rest.is_empty() => self.path(target, rest),
            _ => Some((declaration, rest)),
        }
    }

    /// The struct `declaration` is, or is another name for.
    pub(super) fn structure(
        &self,
        declaration: &'a ResolvedDeclaration,
    ) -> Option<&'a ResolvedDefinitionId> {
        self.nominal(declaration, "struct")
    }

    /// The type of `kind`, a struct or an enum, that `declaration` is, or is
    /// another name for.
    pub(super) fn nominal(
        &self,
        declaration: &'a ResolvedDeclaration,
        kind: &str,
    ) -> Option<&'a ResolvedDefinitionId> {
        if declaration.id.kind == kind {
            return Some(&declaration.id);
        }
        declaration
            .types
            .iter()
            .find_map(|(slot, shape)| match (slot, shape) {
                (ResolvedTypeSlot::ConstValue, ResolvedTypeShape::Named(id)) if id.kind == kind => {
                    Some(id)
                }
                _ => None,
            })
    }

    /// The declaration `name` selects. An alias (`const Shape = geo.Shape;`)
    /// is another name for its type of `kind`, not a second one to tell apart.
    pub(super) fn select(&self, name: &str, kind: &str) -> Result<ResolvedUseTarget, Refusal> {
        let candidates = named_candidates(name, self.analysis);
        let mut types = candidates.iter().map(|target| match target {
            ResolvedUseTarget::Definition(id) => self.nominal(self.declaration(id)?, kind),
            _ => None,
        });
        match types.next().flatten() {
            Some(first) if types.all(|other| other == Some(first)) => {
                Ok(ResolvedUseTarget::Definition(first.clone()))
            }
            _ => select_by_name(name, self.analysis),
        }
    }

    pub(super) fn declaration(&self, id: &ResolvedDefinitionId) -> Option<&'a ResolvedDeclaration> {
        self.analysis
            .resolved
            .declarations
            .iter()
            .find(|declaration| declaration.id == *id)
    }

    pub(super) fn node(&self, declaration: &ResolvedDeclaration) -> Option<SyntaxNode<'a>> {
        let (file, start, end) = declaration.location?;
        let tree = self.analysis.file(file)?.tree()?;
        node_at(tree, start, end).or_else(|| tree.covering_node(start..end))
    }

    /// The type std declares as `name`.
    pub(super) fn std_type(&self, name: &str) -> Option<&'a ResolvedDeclaration> {
        self.by_name.iter().find_map(|((_, known), declaration)| {
            let in_std = || {
                declaration
                    .location
                    .and_then(|(file, ..)| self.analysis.file(file))
                    .is_some_and(|info| info.is_std)
            };
            (*known == name && matches!(declaration.id.kind, "struct" | "enum") && in_std())
                .then_some(*declaration)
        })
    }

    /// Whether `path`, written at `at` of `info`, names the type `id`.
    pub(super) fn spelled(
        &self,
        info: &FileInfo,
        at: u32,
        path: &[&str],
        id: &ResolvedDefinitionId,
    ) -> Spelled {
        let named = path.last() == Some(&&*id.name);
        let unknown = if named {
            Spelled::Unknown
        } else {
            Spelled::Other
        };
        // A parameter or local of that name (`let model = other;`) is in
        // front of the module's.
        let hidden = info
            .tree()
            .is_none_or(|tree| shadowing_binding(tree, at, path[0]).is_some());
        if hidden {
            return unknown;
        }
        match self.path(&info.logical, path) {
            Some((declaration, [])) => match self.nominal(declaration, id.kind) {
                Some(found) if found == id => Spelled::This,
                Some(_) => Spelled::Other,
                None => unknown,
            },
            _ => unknown,
        }
    }

    /// Whether `name` means the same thing in both modules: one declaration
    /// written twice, as `const std = @import("std");` is.
    pub(super) fn same_meaning(
        &self,
        one: &ResolvedDeclaration,
        other: &ResolvedDeclaration,
    ) -> bool {
        if one.id.kind == "module" || other.id.kind == "module" {
            return one.imports.is_some() && one.imports == other.imports;
        }
        let value = |declaration: &ResolvedDeclaration| {
            declaration
                .types
                .iter()
                .find(|(slot, _)| *slot == ResolvedTypeSlot::ConstValue)
                .map(|(_, shape)| shape.clone())
                .or_else(|| {
                    matches!(declaration.id.kind, "struct" | "enum")
                        .then(|| ResolvedTypeShape::Named(declaration.id.clone()))
                })
        };
        fn known(shape: &ResolvedTypeShape) -> bool {
            match shape {
                ResolvedTypeShape::Named(_) => true,
                ResolvedTypeShape::Generic(arguments) => arguments.iter().all(known),
                _ => false,
            }
        }
        // A generic's shape has its arguments but not which generic it is,
        // so only a directly named type can be compared.
        matches!((value(one), value(other)), (Some(one), Some(other))
            if known(&one) && matches!(one, ResolvedTypeShape::Named(_)) && one == other)
    }
}

/// A node's text without the whitespace and comments before it.
pub(super) fn code<'t>(node: SyntaxNode<'t>) -> &'t str {
    let (text, range) = (node.text(), node.text_range());
    &text[text.len() - range.len()..]
}

/// The identifiers of the path written before a literal's or pattern's
/// brace, or `None` when it is not a plain path.
fn head_path<'t>(node: SyntaxNode<'t>) -> Option<Vec<&'t str>> {
    let brace = brace(node)?.start;
    let mut path = Vec::new();
    for token in node
        .tokens()
        .take_while(|token| token.text_range().start < brace)
    {
        if is_ident(&token) {
            path.push(token.text());
        } else if token.kind() != TokenKind::Dot {
            return None;
        }
    }
    (!path.is_empty()).then_some(path)
}

fn brace(node: SyntaxNode<'_>) -> Option<std::ops::Range<u32>> {
    direct_tokens(node)
        .find(|token| token.kind() == TokenKind::LBrace)
        .map(|token| token.text_range())
}

/// The range from a literal's or pattern's start to its brace: what it is
/// called, for a listing.
fn head_range(node: SyntaxNode<'_>) -> (u32, u32) {
    let start = node.text_range().start;
    let end = brace(node).map_or(node.text_range().end, |brace| brace.start);
    let text = &code(node)[..(end - start) as usize];
    (start, start + text.trim_end().len() as u32)
}

/// The elements of `kind` directly in a braced list.
pub(super) fn list_of<'t>(
    text: &'t str,
    node: SyntaxNode<'t>,
    kind: SyntaxKind,
) -> Option<List<'t>> {
    let close = direct_tokens(node)
        .filter(|token| token.kind() == TokenKind::RBrace)
        .last()?;
    Some(List {
        text,
        open: brace(node)?.end,
        close: close.text_range().start,
        elements: child_nodes(node)
            .filter(|child| child.kind() == kind)
            .map(|child| Element {
                start: child.text_range().start,
                end: child.text_range().end,
                extent: extent_start(child),
            })
            .collect(),
    })
}

/// The name of each element of `kind` directly in a braced list.
fn element_names<'t>(node: SyntaxNode<'t>, kind: SyntaxKind) -> Vec<&'t str> {
    child_nodes(node)
        .filter(|child| child.kind() == kind)
        .map(|child| {
            child
                .tokens()
                .find(is_ident)
                .map_or("", |token| token.text())
        })
        .collect()
}

// --- Finding the sites ------------------------------------------------------------

/// A struct literal or struct pattern of the struct.
#[derive(Clone, Copy)]
pub(super) struct Place<'a> {
    pub(super) info: &'a FileInfo,
    pub(super) node: SyntaxNode<'a>,
    /// The compiler resolved it, or its code is type-checked with the rest.
    pub(super) analysed: bool,
}

impl<'a> Place<'a> {
    pub(super) fn start(&self) -> u32 {
        self.node.text_range().start
    }

    /// `path:line name`, where name is the declaration it is written in.
    fn label(&self) -> String {
        label(self.info, self.node)
    }
}

pub(super) fn label(info: &FileInfo, node: SyntaxNode<'_>) -> String {
    let (line, _) = info.line_col(node.text_range().start);
    match enclosing_items(node).pop() {
        Some(item) => format!("{}:{line} {item}", info.path),
        None => format!("{}:{line}", info.path),
    }
}

/// The struct a tool changes and everywhere its values are built or taken
/// apart.
pub(super) struct Structure<'a> {
    analysis: &'a Analysis,
    pub(super) items: Items<'a>,
    pub(super) id: ResolvedDefinitionId,
    pub(super) info: &'a FileInfo,
    pub(super) node: SyntaxNode<'a>,
    pub(super) fields: Vec<&'a str>,
    pub(super) literals: Vec<Place<'a>>,
    pub(super) patterns: Vec<Place<'a>>,
    /// Literals and patterns written with the struct's name that may mean
    /// another type: a comptime parameter, or a path the tool cannot follow.
    unknown: Vec<Place<'a>>,
}

/// What a written path names: the type a tool changes, or another.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Spelled {
    This,
    Other,
    Unknown,
}

/// Whether the compiler checks `node`: it is in an analysed body, or in a
/// module-level constant, which the check evaluates when it is used.
pub(super) fn is_analysed(analysis: &Analysis, info: &FileInfo, node: SyntaxNode<'_>) -> bool {
    let range = node.text_range();
    analysis
        .resolved
        .bodies
        .iter()
        .any(|body| body.file == info.file && body.start <= range.start && range.end <= body.end)
        || std::iter::successors(Some(node), |node| node.parent())
            .find(|node| {
                matches!(
                    node.kind(),
                    SyntaxKind::Function
                        | SyntaxKind::Method
                        | SyntaxKind::Test
                        | SyntaxKind::DropFn
                        | SyntaxKind::Const
                )
            })
            .is_some_and(|node| node.kind() == SyntaxKind::Const)
}

/// Fields of a literal that can change some of them and still be a copy.
const LONG: usize = 6;

/// A literal that copies another value field by field.
pub(super) struct Copied<'a> {
    pub(super) base: &'a str,
    /// Where it reads the fields that it copies.
    pub(super) reads: Vec<u32>,
    count: usize,
    /// Whether it is a copy beyond doubt: of every field, or of all but a few
    /// of many, and with nothing from a second value.
    clear: bool,
}

impl<'a> Structure<'a> {
    pub(super) fn find(analysis: &'a Analysis, name: &str) -> Result<Self, Refusal> {
        let items = Items::new(analysis);
        let target = items.select(name, "struct")?;
        let ResolvedUseTarget::Definition(id) = &target else {
            return Err(Refusal::new(
                "not-a-struct",
                format!("`{name}` is a field or variant; name the struct"),
            ));
        };
        if id.kind != "struct" {
            let why = match id.kind {
                "function" | "method" | "associated-function" => {
                    "; a struct that a function returns has no declaration of its own: change the function with edit"
                }
                "enum" => "; add-variant and remove-variant change an enum",
                _ => "",
            };
            return Err(Refusal::new(
                "not-a-struct",
                format!("`{name}` is a {}, not a struct{why}", id.kind),
            ));
        }
        Self::of(analysis, id.clone())
    }

    /// The struct `id`, which is the program's own.
    pub(super) fn of(analysis: &'a Analysis, id: ResolvedDefinitionId) -> Result<Self, Refusal> {
        let items = Items::new(analysis);
        refuse_foreign_target(&ResolvedUseTarget::Definition(id.clone()), analysis)?;
        let declaration = items.declaration(&id);
        let gone = || Refusal::new("no-declaration-site", format!("`{}` has no text", id.name));
        let node = declaration
            .and_then(|declaration| items.node(declaration))
            .filter(|node| node.kind() == SyntaxKind::Struct)
            .ok_or_else(gone)?;
        let info = declaration
            .and_then(|declaration| declaration.location)
            .and_then(|(file, ..)| analysis.file(file))
            .ok_or_else(gone)?;
        let mut structure = Self {
            analysis,
            items,
            id,
            info,
            node,
            fields: element_names(node, SyntaxKind::Field),
            literals: Vec::new(),
            patterns: Vec::new(),
            unknown: Vec::new(),
        };
        structure.find_places()?;
        Ok(structure)
    }

    /// The struct's name as a message shows it.
    fn name(&self) -> &str {
        &self.id.name
    }

    /// What to say of code that is not in this program.
    pub(super) fn beyond(&self) -> Option<String> {
        let public = self
            .items
            .declaration(&self.id)
            .is_some_and(|declaration| declaration.is_public);
        public.then(|| {
            format!(
                "Only this program was checked; other programs importing {} were not.",
                self.info.path
            )
        })
    }

    fn find_places(&mut self) -> Result<(), Refusal> {
        let target = ResolvedUseTarget::Definition(self.id.clone());
        let mut resolved = BTreeSet::new();
        for site in self
            .analysis
            .sites
            .iter()
            .filter(|site| site.role == "literal" && site.target == target)
        {
            let info = self.analysis.file(site.file);
            let covering = info
                .and_then(|info| info.tree())
                .and_then(|tree| tree.covering_node(site.start..site.end));
            // A use of a constant is recorded as the literal of its value;
            // the literal itself is in the constant's declaration.
            if !site.exact && covering.is_some_and(|node| path_of(node).is_some()) {
                continue;
            }
            // An exact site is the name, or part of the path, before the brace.
            let literal = std::iter::successors(covering, |node| node.parent())
                .find(|node| node.kind() == SyntaxKind::StructLit)
                .filter(|node| brace(*node).is_some_and(|brace| site.start < brace.start));
            let (Some(info), Some(node)) = (info, literal) else {
                return Err(Refusal::new(
                    "inexact-site",
                    "the compiler reports a literal of the struct whose text the tool cannot find",
                ));
            };
            let place = Place {
                info,
                node,
                analysed: true,
            };
            if resolved.insert((site.file, place.start())) {
                self.literals.push(place);
            }
        }
        // Names the compiler resolved to something else.
        let elsewhere = self
            .analysis
            .sites
            .iter()
            .filter(|site| site.exact && site.target != target)
            .map(|site| (site.file, site.start))
            .collect::<BTreeSet<_>>();
        for info in self.analysis.files.iter().filter(|info| !info.is_std) {
            let Some(tree) = info.tree() else { continue };
            for node in descendants(tree.root()) {
                if !matches!(
                    node.kind(),
                    SyntaxKind::StructLit | SyntaxKind::StructPattern
                ) || resolved.contains(&(info.file, node.text_range().start))
                    || name_before(node, is_open_brace)
                        .is_some_and(|(start, _)| elsewhere.contains(&(info.file, start)))
                {
                    continue;
                }
                let place = Place {
                    info,
                    node,
                    analysed: is_analysed(self.analysis, info, node),
                };
                match self.spelled(info, node) {
                    Spelled::Other => {}
                    Spelled::Unknown => self.unknown.push(place),
                    Spelled::This if node.kind() == SyntaxKind::StructLit => {
                        self.literals.push(place)
                    }
                    Spelled::This => self.patterns.push(place),
                }
            }
        }
        for places in [&mut self.literals, &mut self.patterns, &mut self.unknown] {
            places.sort_by(|a, b| (&a.info.path, a.start()).cmp(&(&b.info.path, b.start())));
        }
        Ok(())
    }

    /// What a result says of the program's results where a field is `unread`.
    fn unchanged(&self, unread: &str, dropped: bool, measured: usize) -> String {
        if measured > 0 {
            return format!("{unread}; {}", layout_note(measured));
        }
        format!(
            "{unread}, so {}results stay the same except where whole `{}` values are compared",
            if dropped { "other " } else { "" },
            self.id.name
        )
    }

    /// What the name written before `node`'s brace means.
    fn spelled(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Spelled {
        let Some(path) = head_path(node) else {
            return Spelled::Other;
        };
        if path == ["Self"] {
            let owner = std::iter::successors(node.parent(), |node| node.parent()).find(|node| {
                matches!(
                    node.kind(),
                    SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::TypeLit
                )
            });
            let here = owner.is_some_and(|owner| {
                info.file == self.info.file && owner.text_range() == self.node.text_range()
            });
            return if here { Spelled::This } else { Spelled::Other };
        }
        self.items
            .spelled(info, node.text_range().start, &path, &self.id)
    }

    /// The places to change under `policy`, and the labels of those left
    /// alone.
    pub(super) fn choose(&self, policy: &str) -> Result<(Vec<Place<'a>>, Vec<Place<'a>>), Refusal> {
        let (analysed, others): (Vec<Place<'_>>, Vec<Place<'_>>) = self
            .literals
            .iter()
            .chain(&self.patterns)
            .copied()
            .partition(|place| place.analysed);
        if policy == "include" {
            let all = analysed.into_iter().chain(others).collect();
            return Ok((all, self.unknown.clone()));
        }
        let left = others
            .into_iter()
            .chain(self.unknown.iter().copied())
            .collect::<Vec<_>>();
        if policy == "refuse" && !left.is_empty() {
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "code the compiler could not check, such as a generic function nothing calls or one with errors, builds or takes apart a `{}` at {}; pass unverified: \"include\" to change that too, or \"skip\" to leave it, where it no longer compiles",
                    self.name(),
                    counted(left.len(), "site")
                ),
            )
            .with(listed(left.iter().map(Place::label).collect())));
        }
        Ok((analysed, left))
    }

    /// Where a list of these names takes `field`: after the field declared
    /// before it when the list follows the order of declaration, otherwise
    /// last.
    fn position_in(&self, names: &[&str], at: usize) -> usize {
        let order = names
            .iter()
            .map(|name| self.fields.iter().position(|field| field == name))
            .collect::<Option<Vec<_>>>();
        match order {
            Some(order) if order.is_sorted() => order.partition_point(|index| *index < at),
            _ => names.len(),
        }
    }

    /// The other value a literal copies field by field (`id: entity.id,
    /// kind: entity.kind, ..`), when at least half of its fields do.
    pub(super) fn copied(
        &self,
        sites: &HashMap<(u32, u32), Vec<&Site>>,
        place: &Place<'a>,
    ) -> Option<Copied<'a>> {
        let of_struct = |at: u32| {
            sites.get(&(place.info.file, at)).is_some_and(|sites| {
                sites.iter().any(|site| {
                    matches!(&site.target, ResolvedUseTarget::Field { owner, .. } if *owner == self.id)
                })
            })
        };
        // The field of the struct that `node` reads, and of what.
        let reads = |node: SyntaxNode<'a>| {
            let field = direct_tokens(node).filter(is_ident).last()?;
            let base = child_nodes(node).next()?;
            (node.kind() == SyntaxKind::FieldAccess && of_struct(field.text_range().start))
                .then_some((field, base))
        };
        let mut bases: BTreeMap<&str, Vec<u32>> = BTreeMap::new();
        // Every value that a field is taken from, as it is or in a sum.
        let mut values = BTreeSet::new();
        let mut count = 0;
        for init in child_nodes(place.node).filter(|child| child.kind() == SyntaxKind::FieldInit) {
            count += 1;
            let Some(value) = child_nodes(init).last() else {
                continue;
            };
            values.extend(
                descendants(value)
                    .into_iter()
                    .filter_map(reads)
                    .map(|(_, base)| code(base)),
            );
            let whole = find_kind(value, &[SyntaxKind::FieldAccess]).and_then(reads);
            let (Some(name), Some((field, base))) = (init.tokens().find(is_ident), whole) else {
                continue;
            };
            let simple = descendants(base)
                .iter()
                .all(|node| matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess));
            if name.text() == field.text() && simple {
                bases
                    .entry(code(base))
                    .or_default()
                    .push(field.text_range().start);
            }
        }
        let (base, reads) = bases.into_iter().max_by_key(|(_, reads)| reads.len())?;
        let copied = reads.len();
        if copied != count && (copied < 2 || copied * 2 < count) {
            return None;
        }
        // One field is no pattern, and what a short literal leaves out may be
        // the point of it. A long one may change a few: a quarter of them.
        let all = copied == count && count >= 2;
        let most = count >= LONG && (count - copied) * 4 <= count + 1;
        Some(Copied {
            base,
            reads,
            count,
            clear: values.len() == 1 && (all || most),
        })
    }

    /// Functions that read every field of the struct, or all but one of four
    /// or more: an `equals`, a hash or a printer, which a new field makes
    /// incomplete. `copies` are the reads of literals that copy a value.
    fn enumerators(&self, copies: &BTreeSet<(u32, u32)>) -> Vec<String> {
        let total = self.fields.len();
        let wanted = match total {
            0 | 1 => return Vec::new(),
            2 | 3 => total,
            _ => total - 1,
        };
        let mut read: BTreeMap<(&str, u32), (Place<'_>, BTreeSet<u32>)> = BTreeMap::new();
        for site in &self.analysis.sites {
            let ResolvedUseTarget::Field { owner, index } = &site.target else {
                continue;
            };
            if *owner != self.id || site.role != "read" || copies.contains(&(site.file, site.start))
            {
                continue;
            }
            let Some(info) = self.analysis.file(site.file) else {
                continue;
            };
            let function = info
                .tree()
                .and_then(|tree| tree.token_at_offset(site.start))
                .and_then(|token| {
                    std::iter::successors(Some(token.parent()), |node| node.parent()).find(|node| {
                        matches!(
                            node.kind(),
                            SyntaxKind::Function
                                | SyntaxKind::Method
                                | SyntaxKind::Test
                                | SyntaxKind::DropFn
                        )
                    })
                });
            if let Some(node) = function {
                let place = Place {
                    info,
                    node,
                    analysed: true,
                };
                read.entry((info.path.as_str(), place.start()))
                    .or_insert_with(|| (place, BTreeSet::new()))
                    .1
                    .insert(*index);
            }
        }
        read.into_values()
            .filter(|(_, fields)| fields.len() >= wanted)
            .map(|(place, fields)| {
                format!(
                    "{}: reads {} of {total} fields",
                    place.label(),
                    fields.len()
                )
            })
            .collect()
    }

    /// `==`, `!=`, `@assert_eq` and `@assert_ne` of values the struct is, or
    /// is part of: they compare every field. An operand whose type is not
    /// written anywhere the tool looks is not found.
    pub(super) fn comparisons(&self, sites: &HashMap<(u32, u32), Vec<&Site>>) -> Vec<String> {
        let mut found = Vec::new();
        for info in self.analysis.files.iter().filter(|info| !info.is_std) {
            let Some(tree) = info.tree() else { continue };
            for node in descendants(tree.root()) {
                let sign = match node.kind() {
                    SyntaxKind::Binary => direct_tokens(node)
                        .find(|token| matches!(token.kind(), TokenKind::EqEq | TokenKind::BangEq))
                        .map(|token| token.text()),
                    SyntaxKind::Intrinsic => node
                        .tokens()
                        .take(2)
                        .map(|token| token.text().trim_start_matches('@'))
                        .find(|text| matches!(*text, "assert_eq" | "assert_ne")),
                    _ => None,
                };
                let Some(sign) = sign else { continue };
                let holder = child_nodes(node)
                    .find(|child| child.kind() == SyntaxKind::ArgList)
                    .unwrap_or(node);
                if child_nodes(holder).any(|operand| self.holds(sites, info, operand, 8)) {
                    found.push(format!(
                        "{}: `{sign}` compares every field",
                        label(info, node)
                    ));
                }
            }
        }
        found
    }

    /// Whether `value`'s type is the struct or holds it, by what is written:
    /// a literal, or the declared type of a variable, field or result.
    /// `steps` bounds following variables to their values.
    fn holds(
        &self,
        sites: &HashMap<(u32, u32), Vec<&Site>>,
        info: &FileInfo,
        value: SyntaxNode<'a>,
        steps: usize,
    ) -> bool {
        let site = |start: u32, wanted: fn(&ResolvedUseTarget) -> bool| {
            sites
                .get(&(info.file, start))?
                .iter()
                .find(|site| wanted(&site.target))
                .map(|site| &site.target)
        };
        let declared = |id: &ResolvedDefinitionId, written: Option<SyntaxNode<'a>>| {
            written.is_some_and(|written| {
                if written
                    .tokens()
                    .any(|token| token.kind() == TokenKind::SelfType)
                {
                    return id.module == self.id.module && id.owner.as_ref() == Some(&self.id.name);
                }
                Owned::of(&self.items, &id.module, written).holds(&self.id)
            })
        };
        let type_of =
            |node: SyntaxNode<'a>| child_nodes(node).find(|child| child.kind() == SyntaxKind::Type);
        match value.kind() {
            SyntaxKind::Paren | SyntaxKind::ArrayLit => child_nodes(value)
                .next()
                .is_some_and(|inner| self.holds(sites, info, inner, steps)),
            SyntaxKind::StructLit => {
                let path = head_path(value).unwrap_or_default();
                matches!(self.spelled(info, value), Spelled::This)
                    || self
                        .items
                        .path(&info.logical, &path)
                        .and_then(|(declaration, _)| self.items.structure(declaration))
                        .and_then(|id| self.items.node(self.items.declaration(id)?))
                        .is_some_and(|node| {
                            child_nodes(node)
                                .filter(|child| child.kind() == SyntaxKind::Field)
                                .filter_map(type_of)
                                .any(|written| {
                                    Owned::of(&self.items, &info.logical, written).holds(&self.id)
                                })
                        })
            }
            SyntaxKind::FieldAccess => {
                let name = direct_tokens(value).filter(is_ident).last();
                let target = name.and_then(|name| {
                    site(name.text_range().start, |target| {
                        matches!(target, ResolvedUseTarget::Field { .. })
                    })
                });
                let Some(ResolvedUseTarget::Field { owner, index }) = target else {
                    return false;
                };
                let node = self
                    .items
                    .declaration(owner)
                    .and_then(|declaration| self.items.node(declaration));
                let field = node.and_then(|node| {
                    child_nodes(node)
                        .filter(|child| child.kind() == SyntaxKind::Field)
                        .nth(*index as usize)
                });
                declared(owner, field.and_then(type_of))
            }
            SyntaxKind::Call | SyntaxKind::MethodCall => {
                let target = name_before(value, is_arg_list).and_then(|(start, _)| {
                    site(start, |target| {
                        matches!(target, ResolvedUseTarget::Definition(_))
                    })
                });
                let Some(ResolvedUseTarget::Definition(id)) = target else {
                    return false;
                };
                let node = self
                    .items
                    .declaration(id)
                    .and_then(|declaration| self.items.node(declaration));
                declared(id, node.and_then(type_of))
            }
            SyntaxKind::Path => {
                let mut tokens = value.tokens();
                let (Some(name), None) = (tokens.next(), tokens.next()) else {
                    return false;
                };
                if name.kind() == TokenKind::SelfValue {
                    return std::iter::successors(value.parent(), |node| node.parent())
                        .find(|node| node.kind() == SyntaxKind::Struct)
                        .is_some_and(|node| {
                            info.file == self.info.file
                                && node.text_range() == self.node.text_range()
                        });
                }
                let Some(&(file, start, _)) = site(name.text_range().start, |target| {
                    matches!(
                        target,
                        ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
                    )
                })
                .and_then(|target| self.analysis.declaration_names.get(target)) else {
                    return false;
                };
                let Some(home) = self.analysis.file(file) else {
                    return false;
                };
                let binding = home
                    .tree()
                    .and_then(|tree| tree.token_at_offset(start))
                    .map(|token| token.parent());
                let Some(holder) = binding.and_then(|node| match node.kind() {
                    SyntaxKind::LetPattern => node.parent(),
                    _ => Some(node),
                }) else {
                    return false;
                };
                match type_of(holder) {
                    Some(written) if written.text().trim() == "Self" => {
                        std::iter::successors(holder.parent(), |node| node.parent())
                            .any(|node| node == self.node)
                    }
                    Some(written) => Owned::of(&self.items, &home.logical, written).holds(&self.id),
                    None => {
                        steps > 0
                            && holder.kind() == SyntaxKind::Let
                            && child_nodes(holder)
                                .last()
                                .is_some_and(|value| self.holds(sites, home, value, steps - 1))
                    }
                }
            }
            _ => false,
        }
    }
}

/// `@size_of`, `@align_of` and `@offset_of` of a type that is the type `id` or
/// holds one, so that its layout is `id`'s too. A type parameter may be such a
/// type.
pub(super) fn layout_uses(items: &Items<'_>, id: &ResolvedDefinitionId) -> Vec<String> {
    let mut rows = Vec::new();
    for info in items.analysis.files.iter().filter(|info| !info.is_std) {
        let Some(tree) = info.tree() else { continue };
        let mut nodes = descendants(tree.root());
        nodes.sort_by_key(|node| node.text_range().start);
        for node in nodes {
            let measures = node.kind() == SyntaxKind::Intrinsic
                && node.tokens().take(2).any(|token| {
                    let name = token.text().trim_start_matches('@');
                    matches!(name, "size_of" | "align_of" | "offset_of")
                });
            let Some(written) = child_nodes(node).next().filter(|_| measures) else {
                continue;
            };
            let at = node.text_range().start;
            let hidden = written
                .tokens()
                .filter(is_ident)
                .any(|token| shadowing_binding(tree, at, token.text()).is_some());
            let owned = match code(written) {
                // The type around a method.
                "Self" => std::iter::successors(Some(node), |node| node.parent())
                    .find(|node| matches!(node.kind(), SyntaxKind::Struct | SyntaxKind::Enum))
                    .and_then(|around| direct_tokens(around).find(is_ident))
                    .and_then(|name| items.get(&info.logical, name.text()))
                    .map(|declaration| Owned::declaration(items, declaration)),
                _ => (!hidden).then(|| Owned::of(items, &info.logical, written)),
            };
            let unsure = match &owned {
                Some(owned) if owned.holds(id) => "",
                Some(owned) if owned.is_known() => continue,
                _ => " may measure it",
            };
            rows.push(format!(
                "{}: `{}`{unsure}",
                label(info, node),
                first_line(code(node))
            ));
        }
    }
    rows
}

/// What a result says of the places that measure a type whose layout changes.
pub(super) fn layout_note(measured: usize) -> String {
    format!(
        "the layout can change; {} it (see review), so results that depend on one can change",
        match measured {
            1 => "1 place measures".to_owned(),
            _ => format!("{measured} places measure"),
        }
    )
}

/// The first line of `text`, or the start of a long one.
pub(super) fn first_line(text: &str) -> String {
    let line = text.split('\n').next().unwrap_or("").trim_end();
    if line.chars().count() > 80 {
        return line.chars().take(80).collect::<String>() + "..";
    }
    line.to_owned()
}

/// `1 site`, `2 sites`.
pub(super) fn counted(count: usize, what: &str) -> String {
    let plural = if count == 1 { "" } else { "s" };
    format!("{count} {what}{plural}")
}

/// Where the first of `decisions` is, and why it is one.
pub(super) fn first_reason(decisions: &[Value]) -> String {
    let text = |key: &str| {
        let first = decisions.first();
        first.and_then(|first| first[key].as_str()).unwrap_or("")
    };
    format!("{}: {}", text("site"), text("reason"))
}

/// Labels as a result shows them: the count, the first ones, how many more.
pub(super) fn listed(rows: Vec<String>) -> Value {
    let count = rows.len();
    let mut value = json!({
        "count": count,
        "sites": rows.into_iter().take(SHOWN_SITES).collect::<Vec<_>>(),
    });
    if count > SHOWN_SITES {
        value["more"] = json!(count - SHOWN_SITES);
    }
    value
}

// --- Values ------------------------------------------------------------------------

/// A Rue expression given as an argument, parsed on its own.
pub(super) struct Written {
    pub(super) text: String,
    snippet: Snippet,
}

/// What `parse_expression` puts before the expression.
const EXPRESSION_PREFIX: &str = "const value = ";

impl Written {
    pub(super) fn parse(what: &str, text: &str) -> Result<Self, Refusal> {
        let text = text.trim();
        let bad = || {
            Refusal::new(
                "bad-arguments",
                format!("{what} must be one Rue expression, not `{text}`"),
            )
        };
        let snippet = parse_snippet(&format!("{EXPRESSION_PREFIX}{text};"), false)
            .map_err(|refusal| bad().with(refusal.into_value()))?;
        let written = Self {
            text: text.to_owned(),
            snippet,
        };
        // Nothing but the expression: no second item, no comment that would
        // swallow what follows it at a site.
        let items = child_nodes(written.snippet.tree().root()).count();
        let whole = written.node().is_some_and(|node| {
            let range = node.text_range();
            range.start as usize == EXPRESSION_PREFIX.len()
                && range.len() == written.text.len()
                && code(node) == written.text
        });
        if items == 1 && whole {
            Ok(written)
        } else {
            Err(bad())
        }
    }

    pub(super) fn node(&self) -> Option<SyntaxNode<'_>> {
        child_nodes(child_nodes(self.snippet.tree().root()).next()?).last()
    }

    /// Each name the expression takes from around it, with its offset and
    /// whether a `.` follows: not a member after a `.`, a field's label, an
    /// intrinsic or a name it binds itself.
    pub(super) fn free_names(&self) -> Vec<(usize, &str, bool)> {
        let Some(node) = self.node() else {
            return Vec::new();
        };
        let tokens = node.tokens().collect::<Vec<_>>();
        let bound = descendants(node)
            .into_iter()
            .filter(|node| {
                matches!(
                    node.kind(),
                    SyntaxKind::LetPattern | SyntaxKind::PatternElement | SyntaxKind::For
                )
            })
            .flat_map(bound_names)
            .map(|token| token.text())
            .collect::<BTreeSet<_>>();
        (0..tokens.len())
            .filter_map(|index| {
                let token = &tokens[index];
                let previous = index.checked_sub(1).map(|index| tokens[index].kind());
                let next = tokens.get(index + 1).map(|token| token.kind());
                let label = matches!(
                    token.parent().kind(),
                    SyntaxKind::FieldInit | SyntaxKind::StructPatternField
                ) && next == Some(TokenKind::Colon);
                let free = matches!(token.kind(), TokenKind::Ident(_))
                    && !matches!(previous, Some(TokenKind::Dot | TokenKind::At))
                    && !label
                    && !bound.contains(token.text());
                free.then(|| {
                    (
                        token.text_range().start as usize - EXPRESSION_PREFIX.len(),
                        token.text(),
                        next == Some(TokenKind::Dot),
                    )
                })
            })
            .collect()
    }
}

/// One Rue type given as an argument, parsed on its own.
pub(super) fn parse_type(what: &str, text: &str) -> Result<Snippet, Refusal> {
    parse_snippet(&format!("struct S {{ f: {text} }}"), false)
        .ok()
        .filter(|holder| type_in(holder).is_some_and(|written| code(written) == text))
        .ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                format!("{what} must be one Rue type, not `{text}`"),
            )
        })
}

/// The type [`parse_type`] parsed.
pub(super) fn type_in(holder: &Snippet) -> Option<SyntaxNode<'_>> {
    let item = child_nodes(holder.tree().root()).next()?;
    let mut members = child_nodes(item);
    let only = members.next()?;
    if members.next().is_some() {
        return None;
    }
    child_nodes(only).find(|child| child.kind() == SyntaxKind::Type)
}

/// The values a `sites: [{in, value}]` argument gives, called `what`.
pub(super) fn parse_sites(
    what: &str,
    sites: Option<&Value>,
) -> Result<Vec<(SiteSelector, Written)>, Refusal> {
    sites
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, entry)| {
            let text = |key: &str| {
                entry.get(key).and_then(Value::as_str).ok_or_else(|| {
                    Refusal::new(
                        "bad-arguments",
                        format!("{what}[{index}].{key} must be a string"),
                    )
                })
            };
            Ok((
                SiteSelector::parse(text("in")?)?,
                Written::parse(&format!("{what}[{index}].value"), text("value")?)?,
            ))
        })
        .collect()
}

/// Whether evaluating `node`, written in `module`, only produces a value: no
/// call but of a function that returns a literal, and nothing that can panic
/// or have an effect. `places` also allows reading a variable or its fields.
pub(super) fn only_a_value(
    items: &Items<'_>,
    module: &str,
    node: SyntaxNode<'_>,
    places: bool,
) -> bool {
    descendants(node).into_iter().all(|node| match node.kind() {
        SyntaxKind::Literal
        | SyntaxKind::Paren
        | SyntaxKind::StructLit
        | SyntaxKind::FieldInit
        | SyntaxKind::ArrayLit
        | SyntaxKind::ArgList => true,
        // Negating the least integer traps, which no literal is.
        SyntaxKind::Unary => {
            let literal = |mut inner: SyntaxNode<'_>| {
                while inner.kind() == SyntaxKind::Paren
                    && let Some(within) = child_nodes(inner).next()
                {
                    inner = within;
                }
                inner.kind() == SyntaxKind::Literal
            };
            code(node).starts_with('!')
                || code(node).starts_with('-') && child_nodes(node).all(literal)
        }
        SyntaxKind::Path | SyntaxKind::FieldAccess => {
            places || path_of(node).is_some_and(|path| names_constant(items, module, &path))
        }
        SyntaxKind::Call | SyntaxKind::MethodCall => constant_call(items, module, node).is_some(),
        _ => false,
    }) && discarded(items, module, node).is_none()
}

/// The dotted names an expression is, when it is nothing else.
pub(super) fn path_of<'t>(node: SyntaxNode<'t>) -> Option<Vec<&'t str>> {
    node.tokens()
        .filter(|token| token.kind() != TokenKind::Dot)
        .map(|token| is_ident(&token).then(|| token.text()))
        .collect()
}

/// Whether `path` is, or is on the way to, a constant or an enum's variant.
fn names_constant(items: &Items<'_>, module: &str, path: &[&str]) -> bool {
    items.path(module, path).is_some_and(|(declaration, rest)| {
        matches!(
            (declaration.id.kind, rest.len()),
            ("const" | "module" | "function" | "enum" | "struct", 0) | ("enum", 1)
        )
    })
}

/// The function a call without arguments calls, when its body is a literal.
fn constant_call<'a>(
    items: &Items<'a>,
    module: &str,
    node: SyntaxNode<'_>,
) -> Option<&'a ResolvedDeclaration> {
    let arguments = child_nodes(node).find(|child| child.kind() == SyntaxKind::ArgList)?;
    if child_nodes(arguments).next().is_some() {
        return None;
    }
    let end = arguments.text_range().start;
    let path = node
        .tokens()
        .take_while(|token| token.text_range().start < end)
        .filter(|token| token.kind() != TokenKind::Dot)
        .map(|token| is_ident(&token).then(|| token.text()))
        .collect::<Option<Vec<_>>>()?;
    let (declaration, rest) = items.path(module, &path)?;
    let body = child_nodes(items.node(declaration)?)
        .find(|child| child.kind() == SyntaxKind::Block)
        .filter(|block| child_nodes(*block).count() == 1)?;
    (declaration.id.kind == "function"
        && rest.is_empty()
        && block_tail(body)?.kind() == SyntaxKind::Literal)
        .then_some(declaration)
}

// --- add-field ------------------------------------------------------------------------

/// Where a site's value came from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Default,
    Selected,
    Carried,
}

pub(super) fn policy_argument(arguments: &Map<String, Value>) -> Result<&str, Refusal> {
    match arguments.get("unverified") {
        None => Ok("refuse"),
        Some(value) => value
            .as_str()
            .filter(|value| matches!(*value, "refuse" | "include" | "skip"))
            .ok_or_else(|| {
                Refusal::new(
                    "bad-arguments",
                    "unverified must be \"refuse\", \"include\" or \"skip\"",
                )
            }),
    }
}

/// Refuse `after` with `before`.
pub(super) fn one_anchor(arguments: &Map<String, Value>) -> Result<(), Refusal> {
    if arguments.contains_key("after") && arguments.contains_key("before") {
        return Err(Refusal::new(
            "bad-arguments",
            "give after or before, not both",
        ));
    }
    Ok(())
}

/// Where the new field goes among the declared ones.
fn declared_position(
    arguments: &Map<String, Value>,
    structure: &Structure<'_>,
) -> Result<usize, Refusal> {
    let anchor = |key: &str| {
        let Some(name) = arguments.get(key).and_then(Value::as_str) else {
            return Ok(None);
        };
        let found = structure.fields.iter().position(|field| *field == name);
        found.map(Some).ok_or_else(|| {
            Refusal::new(
                "unknown-field",
                format!("{key}: `{}` has no field `{name}`", structure.name()),
            )
            .with(json!({"fields": structure.fields}))
        })
    };
    match (anchor("after")?, anchor("before")?) {
        (Some(after), _) => Ok(after + 1),
        (None, Some(before)) => Ok(before),
        (None, None) => Ok(structure.fields.len()),
    }
}

pub(super) fn is_copy(node: SyntaxNode<'_>) -> bool {
    child_nodes(node)
        .filter(|child| child.kind() == SyntaxKind::Directive)
        .any(|directive| code(directive).trim_start_matches('@').trim() == "copy")
}

/// The module a default is written in: the struct's, or the function's.
#[derive(Clone, Copy)]
pub(super) struct Home<'a> {
    pub(super) items: &'a Items<'a>,
    pub(super) info: &'a FileInfo,
    /// Whether a name the module does not declare is the caller's to give
    /// meaning to, rather than a mistake.
    pub(super) open: bool,
}

/// A default as each file writes it. The default is written as in its home
/// module; elsewhere, a name of that module is reached through the file's
/// import of it.
pub(super) struct Default {
    pub(super) written: Written,
    /// Names each site itself binds, such as a pattern's: they stay as they
    /// are.
    bound: Vec<String>,
    /// The text for each file, with where its names are, or why a name does
    /// not reach.
    by_file: HashMap<u32, Result<Localised, String>>,
}

#[derive(Clone)]
pub(super) struct Localised {
    pub(super) text: String,
    /// Each name of the home module in `text`, and what it must mean.
    pub(super) names: Vec<(usize, usize, ResolvedDefinitionId)>,
    /// Names at the front of a path, which no local may hide.
    pub(super) heads: Vec<String>,
    /// Names the home module does not declare.
    pub(super) foreign: Vec<String>,
}

impl Default {
    pub(super) fn new(written: Written) -> Self {
        Self {
            written,
            bound: Vec::new(),
            by_file: HashMap::new(),
        }
    }

    pub(super) fn binding(mut self, names: Vec<String>) -> Self {
        self.bound = names;
        self
    }

    fn localise(&self, home: Home<'_>, info: &FileInfo) -> Result<Localised, String> {
        let mut text = String::new();
        let mut cursor = 0;
        let mut names = Vec::new();
        let mut heads = Vec::new();
        let mut foreign = Vec::new();
        for (offset, name, _) in self.written.free_names() {
            if self.bound.iter().any(|bound| bound == name) {
                continue;
            }
            text.push_str(&self.written.text[cursor..offset]);
            cursor = offset + name.len();
            let there = home.items.get(&home.info.logical, name);
            let here = home.items.get(&info.logical, name);
            let prefix = match (there, here) {
                (None, _) if home.open => {
                    foreign.push(name.to_owned());
                    text.push_str(name);
                    continue;
                }
                _ if info.file == home.info.file => None,
                (Some(there), Some(here)) if home.items.same_meaning(there, here) => None,
                (Some(there), _) => {
                    let binding =
                        import_binding(home.items.analysis, info.file, &home.info.physical)
                            .ok_or_else(|| {
                                format!(
                                    "`{name}` is declared in {}, which this file does not import",
                                    home.info.path
                                )
                            })?;
                    // Private is per directory (spec 10.3:2).
                    if !there.is_public && directory(info) != directory(home.info) {
                        return Err(format!(
                            "`{name}` is private to the directory of {}",
                            home.info.path
                        ));
                    }
                    Some(binding)
                }
                (None, Some(_)) => {
                    return Err(format!(
                        "`{name}` is declared in this file, not in {}",
                        home.info.path
                    ));
                }
                (None, None) => None,
            };
            heads.push(prefix.clone().unwrap_or_else(|| name.to_owned()));
            if let Some(prefix) = prefix {
                text.push_str(&prefix);
                text.push('.');
            }
            if let Some(there) = there {
                names.push((text.len(), name.len(), there.id.clone()));
            }
            text.push_str(name);
        }
        text.push_str(&self.written.text[cursor..]);
        Ok(Localised {
            text,
            names,
            heads,
            foreign,
        })
    }

    /// The default as it is written at `offset` of `info`.
    pub(super) fn at(
        &mut self,
        home: Home<'_>,
        info: &FileInfo,
        offset: u32,
    ) -> Result<Localised, String> {
        if !self.by_file.contains_key(&info.file) {
            let localised = self.localise(home, info);
            self.by_file.insert(info.file, localised);
        }
        let localised = self.by_file[&info.file].clone()?;
        let tree = info.tree().ok_or("no syntax tree")?;
        for head in &localised.heads {
            if let Some((start, _)) = shadowing_binding(tree, offset, head) {
                let (line, _) = info.line_col(start);
                return Err(format!(
                    "`{head}` is the local declared on line {line} here"
                ));
            }
        }
        Ok(localised)
    }
}

impl Localised {
    /// A value written as it is at its site.
    pub(super) fn verbatim(text: &str) -> Self {
        Self {
            text: text.to_owned(),
            names: Vec::new(),
            heads: Vec::new(),
            foreign: Vec::new(),
        }
    }

    /// With its lines after the first indented as `offset`'s in `text`, and
    /// ended as they are there.
    pub(super) fn laid_out(mut self, text: &str, offset: u32) -> Self {
        let end = format!("{}{}", line_ending(text, offset), line_indent(text, offset));
        let tabs = super::db::uses_tabs(text);
        let mut at = 0;
        while let Some(found) = self.text[at..].find('\n') {
            let start = at + found;
            let from = start - usize::from(self.text[..start].ends_with('\r'));
            self.text.replace_range(from..start + 1, &end);
            for (name, ..) in &mut self.names {
                if *name > start {
                    *name = *name + end.len() - (start + 1 - from);
                }
            }
            at = from + end.len();
            // The value's own depth, four spaces to a tab.
            let spaces = self.text[at..].len() - self.text[at..].trim_start_matches(' ').len();
            if tabs && spaces >= 4 {
                let depth = format!("{}{}", "\t".repeat(spaces / 4), " ".repeat(spaces % 4));
                self.text.replace_range(at..at + spaces, &depth);
                for (name, ..) in &mut self.names {
                    if *name >= at + spaces {
                        *name -= spaces - depth.len();
                    }
                }
            }
        }
        self
    }
}

/// A default written as it is from outside its home module, `model.NONE()`,
/// without the import's name.
pub(super) fn without_own_module(home: Home<'_>, written: Written) -> Result<Written, Refusal> {
    let module = &home.info.logical;
    let own = |name: &str| {
        home.items.get(module, name).is_none()
            && home.items.by_name.iter().any(|((_, known), item)| {
                *known == name && item.imports.as_deref() == Some(module.as_str())
            })
    };
    let mut text = String::new();
    let mut cursor = 0;
    for (offset, name, dotted) in written.free_names() {
        if dotted && own(name) {
            text.push_str(&written.text[cursor..offset]);
            let rest = &written.text[offset + name.len()..];
            // To after the `.`.
            cursor = offset + name.len() + rest.find('.').map_or(0, |dot| dot + 1);
        }
    }
    if cursor == 0 {
        return Ok(written);
    }
    text.push_str(&written.text[cursor..]);
    Written::parse("default", &text)
}

/// Diagnostics an outcome or a refused commit reports.
pub(super) fn diagnostics_of(outcome: &Result<Vec<(&'static str, Value)>, Refusal>) -> Vec<String> {
    let value = match outcome {
        Ok(outcome) => outcome
            .iter()
            .find(|(key, _)| *key == "newDiagnostics")
            .map(|(_, value)| value),
        Err(refusal) => refusal.detail.get("newDiagnostics"),
    };
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|diagnostic| diagnostic.as_str().map(str::to_owned))
        .collect()
}

/// Which literals that copy another value copy the new field too.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Copying {
    /// Those that are clearly copies, if the type can be copied out of any
    /// value.
    Clear,
    /// Every one that copies at least half.
    Any,
    Never,
}

/// Whether the type that `written`, in `module`, writes is known to be copied,
/// not moved: a plain one, a pointer, a `@copy` struct or an enum that holds
/// only those. `depth` bounds an enum that holds itself.
pub(super) fn copies_freely(
    items: &Items<'_>,
    module: &str,
    written: SyntaxNode<'_>,
    depth: u32,
) -> bool {
    let text = code(written);
    if super::inline::PLAIN.contains(&text) || text.starts_with("ptr ") {
        return true;
    }
    let path = text.split('.').map(str::trim).collect::<Vec<_>>();
    let Some((found, [])) = items.path(module, &path) else {
        return false;
    };
    items.node(found).is_some_and(|node| match found.id.kind {
        "struct" => is_copy(node),
        "enum" => {
            depth > 0
                && child_nodes(node)
                    .filter(|child| child.kind() == SyntaxKind::Variant)
                    .flat_map(child_nodes)
                    .all(|held| copies_freely(items, &found.id.module, held, depth - 1))
        }
        _ => false,
    })
}

pub(crate) fn add_field_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let type_name = string_arg(arguments, "type")?;
    let field = string_arg(arguments, "field")?;
    let field_type = string_arg(arguments, "fieldType")?.trim();
    let policy = policy_argument(arguments)?;
    let copying = match arguments.get("copies").and_then(Value::as_str) {
        None => Copying::Clear,
        Some("default") => Copying::Never,
        Some("carry") => Copying::Any,
        Some(other) => {
            return Err(Refusal::new(
                "bad-arguments",
                format!("copies must be \"default\" or \"carry\", not `{other}`"),
            ));
        }
    };
    if !valid_identifier(field) {
        return Err(Refusal::new(
            "bad-arguments",
            format!("`{field}` is not a field name"),
        ));
    }
    let default = Written::parse("default", string_arg(arguments, "default")?)?;
    let holder = parse_type("fieldType", field_type)?;
    let written_type = type_in(&holder)
        .ok_or_else(|| Refusal::new("bad-arguments", "fieldType must be one Rue type"))?;
    let selected = parse_sites("sites", arguments.get("sites"))?;
    one_anchor(arguments)?;

    with_program(root, |program, analysis, timing| {
        let structure = Structure::find(analysis, type_name)?;
        let name = structure.name().to_owned();
        if structure.fields.contains(&field) {
            return Err(Refusal::new(
                "name-taken",
                format!("`{name}` already has a field `{field}`"),
            ));
        }
        let at = declared_position(arguments, &structure)?;
        let home = Home {
            items: &structure.items,
            info: structure.info,
            open: false,
        };
        let mut localised = Default::new(without_own_module(home, default)?);
        let (places, left) = structure.choose(policy)?;
        let exact = exact_sites(analysis);

        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let declared = list_of(structure.info.text(), structure.node, SyntaxKind::Field)
            .ok_or_else(|| Refusal::new("no-tree", "the struct's fields have no braces"))?;
        edits
            .entry(structure.info.file)
            .or_default()
            .extend(declared.insert(at, &format!("{field}: {field_type}")));

        let mut decisions = Vec::new();
        let mut probes = Vec::new();
        let mut review = Vec::new();
        let mut copies = BTreeSet::new();
        let mut reset = 0usize;
        let mut matched = vec![0usize; selected.len()];
        let mut counts = [0usize; 3];
        let mut patterns = 0usize;
        let mut values = BTreeSet::new();
        let mut evaluated = BTreeMap::new();
        let mut given = Vec::new();
        let owned = Owned::of(&structure.items, &structure.info.logical, written_type);
        let linear = owned.linear(&structure.items);
        let freely = copies_freely(&structure.items, &structure.info.logical, written_type, 8);
        let mut carried = Vec::new();
        let mut maybe = Vec::new();
        for place in &places {
            let pattern = place.node.kind() == SyntaxKind::StructPattern;
            let kind = if pattern {
                SyntaxKind::StructPatternField
            } else {
                SyntaxKind::FieldInit
            };
            let list = list_of(place.info.text(), place.node, kind)
                .ok_or_else(|| Refusal::new("no-tree", "a site has no braces"))?;
            let position = structure.position_in(&element_names(place.node, kind), at);
            let decide = |reason: String| {
                let (start, _) = head_range(place.node);
                let (line, column) = place.info.line_col(start);
                json!({"site": place.label(), "line": line, "column": column, "reason": reason})
            };
            if pattern {
                // A pattern names every field, and has no form for the rest.
                if let Some(linear) = &linear {
                    decisions.push(decide(format!(
                        "this pattern must bind and consume the new field, since `{linear}` is linear"
                    )));
                    continue;
                }
                patterns += 1;
                edits
                    .entry(place.info.file)
                    .or_default()
                    .extend(list.insert(position, &format!("{field}: _")));
                continue;
            }
            let items = enclosing_items(place.node);
            let mut chosen = None;
            for (index, (selector, value)) in selected.iter().enumerate() {
                if selector.selects(place.info, &items) {
                    matched[index] += 1;
                    chosen = Some(value);
                }
            }
            let copied = structure.copied(&exact, place);
            if let Some(copied) = &copied {
                copies.extend(copied.reads.iter().map(|start| (place.info.file, *start)));
            }
            let (value, source) = match (chosen, &copied) {
                (Some(value), _) => {
                    given.push((place, value.text.as_str()));
                    let module = &place.info.logical;
                    let plain = value
                        .node()
                        .is_some_and(|node| only_a_value(&structure.items, module, node, false));
                    if !plain {
                        *evaluated.entry(value.text.clone()).or_insert(0) += 1;
                    }
                    (Localised::verbatim(&value.text), Source::Selected)
                }
                (None, Some(Copied { base, clear, .. }))
                    if copying == Copying::Any || copying == Copying::Clear && *clear && freely =>
                {
                    carried.push(format!("{}: {base}.{field}", place.label()));
                    (
                        Localised::verbatim(&format!("{base}.{field}")),
                        Source::Carried,
                    )
                }
                _ => match localised.at(home, place.info, place.start()) {
                    Ok(value) => {
                        values.insert(localised.written.text.clone());
                        (value, Source::Default)
                    }
                    Err(reason) => {
                        decisions.push(decide(reason));
                        continue;
                    }
                },
            };
            if source == Source::Selected {
                values.insert(value.text.clone());
            }
            counts[source as usize] += 1;
            if let Some(Copied {
                base, reads, count, ..
            }) = &copied
                && source != Source::Carried
            {
                let row = format!(
                    "{}: copies {} of {} of `{base}`, and takes `{field}` from `{}`",
                    place.label(),
                    reads.len(),
                    counted(*count, "field"),
                    value.text
                );
                if copying == Copying::Clear && source == Source::Default {
                    maybe.push(row);
                } else {
                    reset += usize::from(source == Source::Default);
                    review.push(row);
                }
            }
            let beside = list
                .elements
                .first()
                .map_or(place.start(), |element| element.start);
            let value = value.laid_out(place.info.text(), beside);
            let new = format!("{field}: {}", value.text);
            let inserted = list.insert(position, &new);
            for edit in &inserted {
                let Some(found) = edit.text.find(&new) else {
                    continue;
                };
                for (offset, len, id) in &value.names {
                    // A module binding or a named constant leaves nothing to
                    // compare; a use of anything else must be recorded as it.
                    if matches!(id.kind, "function" | "struct") {
                        probes.push(crate::edits::Probe {
                            file: place.info.file,
                            edit_start: edit.start,
                            offset: (found + field.len() + 2 + offset) as u32,
                            len: *len as u32,
                            label: id.name.to_string(),
                            expect: Some(crate::edits::Expectation {
                                target: ResolvedUseTarget::Definition(id.clone()),
                                required: false,
                            }),
                        });
                    }
                }
            }
            edits.entry(place.info.file).or_default().extend(inserted);
        }
        if let Some(index) = matched.iter().position(|count| *count == 0) {
            let known = places
                .iter()
                .filter(|place| place.node.kind() == SyntaxKind::StructLit)
                .map(Place::label)
                .collect();
            return Err(Refusal::new(
                "no-such-site",
                format!(
                    "sites[{index}]: no literal of `{name}` is written in `{}`",
                    selected[index].0.written()
                ),
            )
            .with(json!({"literals": listed(known)})));
        }
        let default = &localised.written;
        if !decisions.is_empty() {
            let count = decisions.len();
            decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "`{}` cannot be written at {}; give each a value with sites: [{{in, value}}], written as it is at that site; nothing was written",
                    default.text,
                    counted(count, "site")
                ),
            )
            .with(json!({"count": count, "sites": decisions})));
        }

        let plain = default.node().is_some_and(|node| {
            only_a_value(&structure.items, &structure.info.logical, node, false)
        });
        if !plain && counts[Source::Default as usize] > 0 {
            evaluated.insert(default.text.clone(), counts[Source::Default as usize]);
        }
        let enumerating = structure.enumerators(&copies);
        let enumerators = enumerating.len();
        review.extend(enumerating);
        // One that is carried over is some literal's value already.
        let varies = values.len() > 1 || !evaluated.is_empty();
        let comparing = structure.comparisons(&exact);
        let comparisons = comparing.len();
        if varies {
            review.extend(comparing);
        }
        let measuring = layout_uses(&structure.items, &structure.id);
        let measured = measuring.len();
        review.extend(measuring);

        let mut behaviour = Vec::new();
        let destructor = owned.destructor(&structure.items);
        if let Some(why) = &destructor {
            behaviour.push(format!(
                "BEHAVIOUR CHANGE (requested): {why}, so dropping a `{name}` now also drops its `{field}`, and a value moved into `{field}` is dropped with the `{name}` instead of where it was"
            ));
        }
        if !carried.is_empty() {
            let others = counts[Source::Default as usize];
            behaviour.push(format!(
                "`{field}` is carried over by {} that {} a `{name}` from another one, as their other fields are (sites.carriedAt); {} `{}`{}",
                counted(carried.len(), "literal"),
                if carried.len() == 1 { "builds" } else { "build" },
                match others {
                    0 => "none gets".to_owned(),
                    1 => "the other 1 gets".to_owned(),
                    _ => format!("the other {others} get"),
                },
                default.text,
                if copying == Copying::Any {
                    ""
                } else {
                    "; copies: \"default\" gives it to them as well"
                },
            ));
        }
        let unread = format!("no existing code reads `{field}`");
        behaviour.push(structure.unchanged(&unread, destructor.is_some(), measured));
        if enumerators > 0 {
            behaviour.push(format!(
                "{} reading all or nearly all of the fields one by one, like an equality or a printer, may need `{field}` (see review)",
                counted(enumerators, "function")
            ));
        }
        if reset > 0 {
            behaviour.push(format!(
                "`{field}` is not carried over by {} building a `{name}` from another one (see review); copies: \"carry\" copies it as well",
                counted(reset, "literal")
            ));
        }
        if !maybe.is_empty() {
            behaviour.push(format!(
                "{} may be {} of another `{name}`, and {} `{}` (see sites.maybeCopies)",
                counted(maybe.len(), "literal"),
                if maybe.len() == 1 { "a copy" } else { "copies" },
                if maybe.len() == 1 { "gets" } else { "get" },
                default.text
            ));
        }
        for (text, count) in &evaluated {
            behaviour.push(format!(
                "`{text}` is evaluated at each literal it fills ({count}), every time one runs, so its cost and any effect repeat"
            ));
        }
        if varies {
            behaviour.push(format!(
                "`==` on `{name}` compares `{field}` too, and its values can differ between literals{}",
                match comparisons {
                    0 => String::new(),
                    _ => format!("; {} to check (see review)", counted(comparisons, "comparison")),
                }
            ));
        }
        if let Some(linear) = linear
            && !is_linear(structure.node)
        {
            behaviour.push(format!(
                "`{linear}` is linear, so a `{name}` is now linear too: every owner must consume it, not drop it"
            ));
        }
        behaviour.extend(structure.beyond());

        let member = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .map(|info| (info.file, 0, info.text().len() as u32))
            .collect();
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.introduced = vec![crate::edits::Introduced {
            name: field.to_owned(),
            scope: member,
            member: true,
        }];
        options.probes = probes;
        let copy = is_copy(structure.node);
        let changes = file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options);
        let diagnostics = diagnostics_of(&outcome);
        let has = |codes: &[&str]| {
            diagnostics
                .iter()
                .any(|diagnostic| codes.iter().any(|code| diagnostic.contains(code)))
        };
        if copy && has(&["E0403"]) {
            return Err(Refusal::new(
                "not-copy",
                format!(
                    "`{name}` is @copy, and `{field_type}` cannot be copied; nothing was written. Use a Copy type, or remove @copy first, after which each use of a `{name}` moves it"
                ),
            )
            .with(json!({"newDiagnostics": diagnostics})));
        }
        let undeclared = undeclared(analysis, &diagnostics);
        let home = directory(structure.info);
        let first = DeclareFirst {
            analysis,
            home: structure.info,
            default: string_arg(arguments, "default")?,
            apart: places.iter().any(|place| directory(place.info) != home),
        };
        if let Some((missing, _)) = undeclared.first()
            && let Some(add) = first.operations(&undeclared, &given)
        {
            return Err(Refusal::new(
                "needs-decision",
                format!("nothing is named `{missing}` where its value is put; nothing was written. If you have still to add it, do that and add the field in one `script`, whose steps see what the ones before them wrote: detail.script is that call, for you to fill in. If it has another name there, pass that"),
            )
            .with(json!({"script": in_one_script("add-field", arguments, add), "newDiagnostics": diagnostics})));
        }
        if has(&["E0201", "E0202", "E0706", "E0707"]) {
            return Err(Refusal::new(
                "needs-decision",
                "a name in a value does not resolve where it was put; write default as in the struct's own module, or give those sites a value with sites: [{in, value}]; nothing was written",
            )
            .with(json!({"newDiagnostics": diagnostics})));
        }
        let outcome = outcome?;
        let mut sites = json!({
            "literals": counts.iter().sum::<usize>(),
            "patterns": patterns,
            "review": review.len(),
        });
        // Nobody asked for what was carried without `copies`.
        let by_default = copying == Copying::Clear && !carried.is_empty();
        if !carried.is_empty() {
            sites["default"] = json!(counts[Source::Default as usize]);
            carried.truncate(SHOWN_SITES);
            sites["carriedAt"] = json!(carried);
        }
        if !maybe.is_empty() {
            sites["maybeCopies"] = listed(maybe);
            sites["maybeCopies"]["hint"] =
                json!("pass copies: \"carry\", or sites, to carry the field at these");
        }
        for (key, source) in [("selected", Source::Selected), ("carried", Source::Carried)] {
            if counts[source as usize] > 0 {
                sites[key] = json!(counts[source as usize]);
            }
        }
        let mut result = json!({
            "field": format!("{name}.{field}"),
            "behaviour": behaviour,
            "behaviourChanged": destructor.is_some(),
            "behaviourMayChange": by_default || (varies && comparisons > 0) || measured > 0,
            "sites": sites,
        });
        finish(&mut result, review, &left, &structure, outcome);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

/// The names that `diagnostics` call undefined and that no declaration of
/// the program has, and whether each is called.
fn undeclared(analysis: &Analysis, diagnostics: &[String]) -> Vec<(String, bool)> {
    let mut names = Vec::new();
    for diagnostic in diagnostics {
        for (message, called) in [
            ("E0201: undefined variable '", false),
            ("E0202: undefined function '", true),
        ] {
            let name = diagnostic
                .split_once(message)
                .and_then(|(_, rest)| rest.split_once('\''))
                .map(|(name, _)| name.to_owned());
            names.extend(name.map(|name| (name, called)));
        }
    }
    let mut seen = BTreeSet::new();
    names.retain(|(name, _)| seen.insert(name.clone()));
    let declared = |name: &str| {
        let mut declarations = analysis.resolved.declarations.iter();
        declarations.any(|declaration| &*declaration.id.name == name)
    };
    // One that is declared elsewhere has to be reached, not added.
    if names.iter().any(|(name, _)| declared(name)) {
        return Vec::new();
    }
    names
}

/// What is to be declared before the field is added, for the names its values
/// use.
struct DeclareFirst<'a> {
    analysis: &'a Analysis,
    home: &'a FileInfo,
    default: &'a str,
    /// Whether some literal is in another directory than `home`.
    apart: bool,
}

/// Whether `text` has the word `name`, and whether with a `.` after it.
fn word_in(text: &str, name: &str) -> (bool, bool) {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut found = (false, false);
    for (at, _) in text.match_indices(name) {
        let after = &text[at + name.len()..];
        if !text[..at].ends_with(word) && !after.starts_with(word) {
            found = (true, found.1 || after.trim_start().starts_with('.'));
        }
    }
    found
}

impl DeclareFirst<'_> {
    /// The import that gives `info` the module `name`, if the program has one
    /// file of that name.
    fn import(&self, name: &str, info: &FileInfo) -> Option<String> {
        let mut paths = self
            .analysis
            .files
            .iter()
            .filter(|file| file.editable)
            .filter(|file| {
                let stem = file.physical.file_stem().and_then(|stem| stem.to_str());
                stem.is_some_and(|stem| stem == name || stem.strip_prefix('_') == Some(name))
            });
        let (found, None) = (paths.next()?, paths.next()) else {
            return None;
        };
        let path = std::fs::canonicalize(&found.physical).ok()?;
        let path = import_path(&directory(info)?, &path)?;
        Some(format!("const {name} = @import(\"{path}\");"))
    }

    /// The `edit` operations that declare `names` for the caller to complete: a
    /// variable in front of the statement that the value naming it is put in, and
    /// the rest in `home`, or an import where a name is a module of the program.
    /// None when there is no text to put a variable by.
    fn operations(
        &self,
        names: &[(String, bool)],
        given: &[(&Place<'_>, &str)],
    ) -> Option<Vec<Value>> {
        let mut ops = Vec::new();
        for (name, called) in names {
            let uses = |text: &str| word_in(text, name).0;
            let mut files = BTreeSet::new();
            let path = |info: &FileInfo, text: &str| {
                word_in(text, name)
                    .1
                    .then(|| self.import(name, info))
                    .flatten()
            };
            for (info, text) in given
                .iter()
                .map(|(place, text)| (place.info, *text))
                .chain([(self.home, self.default)])
            {
                if let Some(source) = path(info, text)
                    && files.insert(info.file)
                {
                    let public = if info.file == self.home.file && self.apart {
                        "pub "
                    } else {
                        ""
                    };
                    ops.push(json!({"op": "insert", "module": info.path, "source": format!("{public}{source}")}));
                }
            }
            if !files.is_empty() {
                continue;
            }
            let mut at = given.iter().filter(|(_, value)| uses(value)).peekable();
            if *called || at.peek().is_none() {
                let module = at.peek().map_or(self.home, |(place, _)| place.info);
                let public = if at.peek().is_none() && self.apart {
                    "pub "
                } else {
                    ""
                };
                let in_default = at.peek().is_none() && word_in(self.default, name).1;
                if in_default && name.starts_with(char::is_lowercase) {
                    // A module, and none that the program has.
                    return None;
                }
                let source = if *called {
                    format!("{public}fn {name}(<parameters>) -> <type> {{ <body> }}")
                } else {
                    format!("{public}const {name}: <type> = <value>;")
                };
                ops.push(json!({"op": "insert", "module": module.path, "source": source}));
            }
            for (place, _) in at.filter(|_| !*called) {
                let item = enclosing_items(place.node).pop()?;
                let function =
                    std::iter::successors(Some(place.node), |node| node.parent()).find(|node| {
                        matches!(node.kind(), SyntaxKind::Function | SyntaxKind::Method)
                    })?;
                let statement = std::iter::successors(Some(place.node), |node| node.parent())
                    .find(|node| {
                        let block = node.parent();
                        block.is_some_and(|block| block.kind() == SyntaxKind::Block)
                    })?
                    .text_range();
                let text = |range: std::ops::Range<u32>| {
                    &place.info.text()[range.start as usize..range.end as usize]
                };
                let whole = text(statement);
                let line = whole.lines().next()?.trim_end();
                let once = text(function.text_range()).matches(line).count() == 1;
                ops.push(json!({
                    "op": "patch",
                    "handle": format!("{}::{item}", place.info.path),
                    "before": if once { line } else { whole },
                    "new": format!("let {name} = <value>;"),
                }));
            }
        }
        Some(ops)
    }
}

/// The arguments of a `script` that makes the edits `ops` and then the call
/// of `tool` with `arguments`.
fn in_one_script(tool: &str, arguments: &Map<String, Value>, ops: Vec<Value>) -> Value {
    let mut step = arguments.clone();
    step.insert("tool".to_owned(), json!(tool));
    let mut script = Map::new();
    for key in ["root", "commit"] {
        script.extend(step.remove(key).map(|value| (key.to_owned(), value)));
    }
    // What the first step adds may not be reached before the second.
    let edit = json!({"tool": "edit", "ops": ops, "allowUnreached": true});
    script.insert("steps".to_owned(), json!([edit, step]));
    Value::Object(script)
}

pub(super) fn file_changes(
    analysis: &Analysis,
    edits: BTreeMap<u32, Vec<TextEdit>>,
) -> Vec<crate::edits::FileChange> {
    edits
        .into_iter()
        .map(|(file, list)| {
            let info = analysis.file(file).expect("file of an edit");
            (
                info.physical.clone(),
                info.path.clone(),
                info.text().to_owned(),
                list,
            )
        })
        .collect()
}

/// The parts of a result both tools share.
fn finish(
    result: &mut Value,
    review: Vec<String>,
    left: &[Place<'_>],
    structure: &Structure<'_>,
    outcome: Vec<(&'static str, Value)>,
) {
    if !review.is_empty() {
        result["review"] = listed(review);
    }
    if !left.is_empty() {
        let mut affected = listed(left.iter().map(Place::label).collect());
        affected["note"] = json!(
            "literals or patterns in code the compiler did not check, left as they are; they no longer compile if something comes to use them"
        );
        // Those that may build another type, such as `m.T` where `m` is a
        // local, are left whatever `unverified` says.
        if !structure.unknown.is_empty() {
            affected["ambiguous"] = json!(structure.unknown.len());
        }
        result["possiblyAffected"] = affected;
    }
    for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
        result[key] = value;
    }
}

// --- remove-field ------------------------------------------------------------------

pub(crate) fn remove_field_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "field")?;
    let policy = policy_argument(arguments)?;
    let allowed = arguments.get("allowDropChange") == Some(&json!(true));
    with_program(root, |program, analysis, timing| {
        let target = select_by_name(written, analysis)?;
        let ResolvedUseTarget::Field { owner, index } = &target else {
            return Err(Refusal::new(
                "not-a-field",
                format!("`{written}` is not a field; write T.field"),
            ));
        };
        // Named by its module, so a struct of the same name elsewhere is not
        // meant.
        let structure = Structure::find(
            analysis,
            &format!("{}::{}", owner.module.trim_start_matches('\0'), owner.name),
        )?;
        let name = structure.name().to_owned();
        let at = *index as usize;
        let field = *structure
            .fields
            .get(at)
            .ok_or_else(|| Refusal::new("no-declaration-site", "the field has no text"))?;
        let (places, left) = structure.choose(policy)?;
        let references = collect_references(analysis, target.clone());

        // Where the field is named as one of a literal's or pattern's own.
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut own = BTreeSet::new();
        // What goes with it: `f: x.f`, which copies it to itself, reads it.
        let mut gone = Vec::new();
        let mut decisions = Vec::new();
        let mut counts = (0usize, 0usize);
        for place in structure.literals.iter().chain(&structure.patterns) {
            let pattern = place.node.kind() == SyntaxKind::StructPattern;
            let kind = if pattern {
                SyntaxKind::StructPatternField
            } else {
                SyntaxKind::FieldInit
            };
            let Some((position, element)) = child_nodes(place.node)
                .filter(|child| child.kind() == kind)
                .enumerate()
                .find(|(_, child)| {
                    child
                        .tokens()
                        .find(is_ident)
                        .is_some_and(|token| token.text() == field)
                })
            else {
                continue;
            };
            own.extend(
                element
                    .tokens()
                    .find(is_ident)
                    .map(|token| (place.info.file, token.text_range().start)),
            );
            if !places.iter().any(|chosen| {
                chosen.info.file == place.info.file && chosen.start() == place.start()
            }) {
                continue;
            }
            let reason = if pattern {
                let discards = element
                    .tokens()
                    .any(|token| token.kind() == TokenKind::Underscore);
                (!discards).then(|| "this pattern binds the field".to_owned())
            } else {
                // `f` alone, as in `T { f }`, reads a variable.
                let value = child_nodes(element).last();
                value
                    .filter(|value| {
                        !only_a_value(&structure.items, &place.info.logical, *value, true)
                    })
                    .map(|value| {
                        let mut text = code(value).split('\n').next().unwrap_or("").to_owned();
                        if text.chars().count() > 80 {
                            text = text.chars().take(80).collect::<String>() + "..";
                        }
                        format!("`{text}` would no longer be evaluated, and may do more than give a value")
                    })
            };
            if let Some(reason) = reason {
                let (line, column) = place.info.line_col(element.text_range().start);
                decisions.push(
                    json!({"site": place.label(), "line": line, "column": column, "reason": reason}),
                );
                continue;
            }
            if pattern {
                counts.1 += 1;
            } else {
                counts.0 += 1;
            }
            gone.push((place.info.file, element.text_range()));
            let list = list_of(place.info.text(), place.node, kind)
                .ok_or_else(|| Refusal::new("no-tree", "a site has no braces"))?;
            edits
                .entry(place.info.file)
                .or_default()
                .extend(list.remove(position));
        }

        let rows = |sites: Vec<(u32, u32, u32, &'static str)>| {
            let labels = sites
                .iter()
                .filter_map(|(file, start, _, role)| {
                    let info = analysis.file(*file)?;
                    let node = info.tree()?.token_at_offset(*start)?.parent();
                    let (line, _) = info.line_col(*start);
                    let item = enclosing_items(node).pop().unwrap_or_default();
                    Some(format!("{}:{line} {item}: {role}", info.path))
                })
                .collect();
            listed(labels)
        };
        let used = references
            .sites
            .iter()
            .chain(&references.aliased)
            .filter(|site| matches!(site.role, "read" | "write"))
            .filter(|site| {
                !gone.iter().any(|(file, range)| {
                    *file == site.file && range.start <= site.start && site.end <= range.end
                })
            })
            .map(|site| (site.file, site.start, site.end, site.role))
            .collect::<Vec<_>>();
        if !used.is_empty() {
            return Err(Refusal::new(
                "still-read",
                format!(
                    "`{name}.{field}` is still used in {}; change that first",
                    counted(used.len(), "place")
                ),
            )
            .with(rows(used)));
        }
        let unverified = references
            .unverified
            .iter()
            .filter(|(file, start, ..)| !own.contains(&(*file, *start)))
            .copied()
            .collect::<Vec<_>>();
        if !unverified.is_empty() && policy != "skip" {
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "the name `{field}` has {} in code the compiler does not check, which may read this field; pass unverified: \"skip\" to remove it anyway",
                    counted(unverified.len(), "other use")
                ),
            )
            .with(rows(unverified)));
        }
        if !decisions.is_empty() {
            let count = decisions.len();
            decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "removing `{field}` would lose more than a value at {}; change that first, for example by giving the value a `let` of its own; nothing was written",
                    counted(count, "site")
                ),
            )
            .with(json!({"count": count, "sites": decisions})));
        }
        let declared = list_of(structure.info.text(), structure.node, SyntaxKind::Field)
            .ok_or_else(|| Refusal::new("no-tree", "the struct's fields have no braces"))?;
        edits
            .entry(structure.info.file)
            .or_default()
            .extend(declared.remove(at));

        let owned = child_nodes(structure.node)
            .filter(|child| child.kind() == SyntaxKind::Field)
            .nth(at)
            .and_then(|field| child_nodes(field).find(|child| child.kind() == SyntaxKind::Type))
            .zip(structure.items.declaration(&structure.id))
            .map(|(written, declaration)| {
                let slot = ResolvedTypeSlot::Field(at as u32);
                Owned::declared(&structure.items, declaration, slot, written)
            })
            .unwrap_or_default();
        let mut behaviour = Vec::new();
        let destructor = owned.destructor(&structure.items);
        if let Some(why) = &destructor {
            if !allowed {
                let literals = structure
                    .literals
                    .iter()
                    .map(Place::label)
                    .collect::<Vec<_>>();
                return Err(Refusal::new(
                    "needs-decision",
                    format!(
                        "{why}, so removing `{field}` can change whether or when one runs: a value built for the field is no longer built or dropped, and one moved into it is dropped where it was; pass allowDropChange: true to remove it anyway; nothing was written"
                    ),
                )
                .with(json!({"literals": listed(literals)})));
            }
            behaviour.push(format!(
                "BEHAVIOUR CHANGE (requested): {why}; a value built for `{field}` is no longer built or dropped, and one that was moved into it is dropped where it was instead of with the `{name}`"
            ));
        }
        let mut review = structure.comparisons(&exact_sites(analysis));
        let comparisons = review.len();
        let measuring = layout_uses(&structure.items, &structure.id);
        let measured = measuring.len();
        review.extend(measuring);
        let unread = format!("nothing reads `{field}`");
        behaviour.push(structure.unchanged(&unread, destructor.is_some(), measured));
        if comparisons > 0 {
            behaviour.push(format!(
                "{} of whole values no longer see `{field}` (see review): two `{name}` values that differ only in it become equal",
                counted(comparisons, "comparison")
            ));
        }
        if let Some(linear) = owned.linear(&structure.items)
            && !is_linear(structure.node)
        {
            behaviour.push(format!(
                "`{linear}` is linear, so without `{field}` a `{name}` may be dropped instead of consumed, unless another field is linear"
            ));
        }
        behaviour.extend(structure.beyond());
        let options = crate::edits::ApplyOptions::from_arguments(arguments, false);
        let changes = file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let mut result = json!({
            "field": format!("{name}.{field}"),
            "behaviour": behaviour,
            "behaviourChanged": destructor.is_some(),
            "behaviourMayChange": comparisons > 0 || measured > 0,
            "sites": {"literals": counts.0, "patterns": counts.1, "review": review.len()},
        });
        if !unverified.is_empty() {
            result["unverified"] = rows(unverified);
        }
        finish(&mut result, review, &left, &structure, outcome);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
