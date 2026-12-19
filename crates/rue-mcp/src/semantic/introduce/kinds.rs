//! Which of two kinds of value each place of a program holds.
//!
//! One field holds two kinds of value, by a tag beside it perhaps, and the
//! caller names something that holds only one of them. What the program does
//! says the rest, in three ways:
//!
//! - where a value comes from: a slot that only such values go into holds
//!   that kind ([`Split::grow`]), and one that is counted with holds the other
//!   ([`Split::origin`]);
//! - where it goes to: what is done with a value after it was read, through
//!   calls, fields and conversions ([`Split::fate`]);
//! - the tag: what was written with each, and what is known of it where the
//!   field is read ([`Split::tags`], [`Split::verdict`]).
//!
//! Anything else, above all a value that ends where it is not followed, says
//! nothing, and that is an answer of its own: the caller has to decide.

use super::super::fields::{Items, code, path_of};
use super::guards::{Fact, Values, facts, goes_with};
use super::spread::Edge;
use super::*;
use rue_lexer::TokenKind;
use std::cell::{Cell, RefCell};

/// What is known of the kinds of the values that a slot or an expression has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Kinds {
    /// The kind that gets the new field.
    pub(super) moves: bool,
    /// Any other.
    pub(super) stays: bool,
    /// Something that is not followed, such as an element of an array.
    pub(super) unsure: bool,
}

pub(super) const NONE: Kinds = Kinds {
    moves: false,
    stays: false,
    unsure: false,
};
pub(super) const MOVES: Kinds = Kinds {
    moves: true,
    ..NONE
};
pub(super) const STAYS: Kinds = Kinds {
    stays: true,
    ..NONE
};
pub(super) const BOTH: Kinds = Kinds {
    moves: true,
    ..STAYS
};
pub(super) const UNSURE: Kinds = Kinds {
    unsure: true,
    ..NONE
};

impl Kinds {
    pub(super) fn with(self, other: Self) -> Self {
        Self {
            moves: self.moves || other.moves,
            stays: self.stays || other.stays,
            unsure: self.unsure || other.unsure,
        }
    }

    pub(super) fn is_mixed(self) -> bool {
        self.moves && self.stays
    }
}

/// A value that goes into a slot: the expression and, for a shorthand
/// initializer, whose one token is a field's name too, the variable it reads.
#[derive(Clone, Copy)]
pub(super) struct Inflow<'a> {
    pub(super) info: &'a FileInfo,
    pub(super) node: SyntaxNode<'a>,
    pub(super) shorthand: Option<Slot>,
}

/// What `@intCast(x)` converts, which is the same value after it.
pub(super) fn converted(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    if node.kind() != SyntaxKind::Intrinsic {
        return None;
    }
    let mut names = node.tokens().take(2);
    if !names.any(|token| token.text().trim_start_matches('@') == "intCast") {
        return None;
    }
    let first = child_nodes(node).next()?;
    match first.kind() {
        SyntaxKind::ArgList => child_nodes(first).next(),
        _ => Some(first),
    }
}

/// The expressions that `node`'s value is one of, without the conversions
/// around them.
pub(super) fn carried<'t>(node: SyntaxNode<'t>) -> Vec<SyntaxNode<'t>> {
    let each = |value| match converted(value) {
        Some(inner) => carried(inner),
        None => vec![value],
    };
    spread::values(node).into_iter().flat_map(each).collect()
}

/// Whether `node` is what a conversion converts.
fn converts(node: SyntaxNode<'_>) -> bool {
    let user = consumer(node).map(|(parent, _)| parent);
    let around = user.filter(|parent| parent.kind() == SyntaxKind::ArgList);
    let around = around.and_then(|list| list.parent());
    around
        .or(user)
        .is_some_and(|node| converted(node).is_some())
}

/// [`consumer`], past conversions: what uses the value, and the expression of
/// it that does.
pub(super) fn user(node: SyntaxNode<'_>) -> Option<(SyntaxNode<'_>, SyntaxNode<'_>)> {
    let mut node = node;
    loop {
        let (parent, child) = consumer(node)?;
        let around = match parent.kind() {
            SyntaxKind::ArgList => parent.parent(),
            _ => Some(parent),
        };
        match around.filter(|around| converted(*around).is_some()) {
            Some(conversion) => node = conversion,
            None => return Some((parent, child)),
        }
    }
}

/// Where every value of a program goes and what reads each slot.
pub(super) struct Flows<'a> {
    pub(super) walker: &'a Walker<'a>,
    pub(super) items: &'a Items<'a>,
    pub(super) files: &'a [&'a FileInfo],
    pub(super) inflows: BTreeMap<Slot, Vec<Inflow<'a>>>,
    pub(super) reads: BTreeMap<Slot, Vec<(&'a FileInfo, SyntaxNode<'a>)>>,
    /// Where each value goes, by its place.
    goes: HashMap<(u32, u32, u32), Vec<Slot>>,
    pub(super) edges: Vec<Edge>,
    /// Slots that `+=` and the like change.
    counted: BTreeSet<Slot>,
    /// Slots that are assigned after they are declared, or a part of which
    /// is, or that are lent to be changed.
    changed: BTreeSet<Slot>,
    /// Slots that something is done with that is not one of the reads.
    loose: BTreeSet<Slot>,
    /// How many calls of each function the compiler resolved.
    called: HashMap<Slot, usize>,
}

impl<'a> Flows<'a> {
    pub(super) fn find(
        walker: &'a Walker<'a>,
        items: &'a Items<'a>,
        files: &'a [&'a FileInfo],
        flow: &Flow,
    ) -> Self {
        let analysis = walker.analysis;
        let lists = walker.lists;
        let mut flows = Self {
            walker,
            items,
            files,
            inflows: BTreeMap::new(),
            reads: BTreeMap::new(),
            goes: HashMap::new(),
            edges: lists.map_or_else(Vec::new, |lists| lists.shared(walker, files, flow)),
            counted: BTreeSet::new(),
            changed: BTreeSet::new(),
            loose: BTreeSet::new(),
            called: HashMap::new(),
        };
        if let Some(lists) = lists {
            let unknown = lists.unknown(walker, files, flow, &flows.edges);
            flows.loose.extend(unknown.into_keys());
        }
        for (file, range, into) in &flow.flows {
            let Some(info) = analysis.file(*file) else {
                continue;
            };
            let node = info
                .tree()
                .and_then(|tree| node_at(tree, range.start, range.end));
            let Some(node) = node else { continue };
            flows.inflows.entry(*into).or_default().push(Inflow {
                info,
                node,
                shorthand: None,
            });
            for value in carried(node) {
                let range = value.text_range();
                let at = (*file, range.start, range.end);
                flows.goes.entry(at).or_default().push(*into);
                if let [Leaf::Slot(from)] = walker.leaves(*file, value).as_slice() {
                    flows.edges.push(edge(info, value, *from, *into, false));
                }
            }
        }
        // The names of slots that are accounted for.
        let mut named = BTreeSet::new();
        for info in files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                flows.add(info, node, &mut named);
            }
        }
        let mut calls = BTreeSet::new();
        for site in analysis.sites.iter().filter(|site| site.role != "decl") {
            let Some(slot) = walker.slot_of_target(&site.target) else {
                continue;
            };
            if site.role == "call" {
                if calls.insert((slot, site.file, site.start)) {
                    *flows.called.entry(slot).or_default() += 1;
                }
            } else if !named
                .range((slot, site.file, site.start)..)
                .next()
                .is_some_and(|(found, file, start)| {
                    (found, file) == (&slot, &site.file) && *start < site.end
                })
            {
                flows.loose.insert(slot);
            }
        }
        flows
    }

    fn add(
        &mut self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        named: &mut BTreeSet<(Slot, u32, u32)>,
    ) {
        let walker = self.walker;
        if let Some((variable, into)) = spread::shorthand(walker, info.file, node) {
            let range = node.text_range();
            for slot in [variable, into].into_iter().flatten() {
                named.insert((slot, info.file, range.start));
            }
            if let Some(into) = into {
                let at = (info.file, range.start, range.end);
                self.goes.entry(at).or_default().push(into);
                self.inflows.entry(into).or_default().push(Inflow {
                    info,
                    node,
                    shorthand: variable,
                });
                if let Some(variable) = variable {
                    self.edges.push(edge(info, node, variable, into, false));
                }
            }
            if let Some(variable) = variable {
                self.reads.entry(variable).or_default().push((info, node));
            }
            return;
        }
        match node.kind() {
            SyntaxKind::Binary if matches!(operator(node).as_deref(), Some("==" | "!=")) => {
                let sides = child_nodes(node).map(carried).collect::<Vec<_>>();
                if let [left, right] = sides.as_slice() {
                    for (left, right) in left
                        .iter()
                        .flat_map(|left| right.iter().map(move |right| (*left, *right)))
                    {
                        if let (Some(left), Some(right)) =
                            (self.read(info, left), self.read(info, right))
                        {
                            self.edges.push(edge(info, node, left, right, true));
                        }
                    }
                }
            }
            SyntaxKind::Assign => {
                let place = child_nodes(node).next();
                if operator(node).as_deref() != Some("=") {
                    self.counted
                        .extend(place.and_then(|place| self.read(info, place)));
                }
                self.change(info, place);
            }
            SyntaxKind::ArgList if node.tokens().any(|token| token.kind() == TokenKind::Inout) => {
                for argument in child_nodes(node) {
                    let before = info.tree().and_then(|tree| {
                        let first = argument.tokens().next()?;
                        previous_token(tree, first)
                    });
                    let lent = [before, argument.tokens().next()];
                    if lent
                        .iter()
                        .flatten()
                        .any(|token| token.kind() == TokenKind::Inout)
                    {
                        self.change(info, Some(argument));
                        for part in descendants(argument) {
                            self.loose.extend(
                                self.read(info, part)
                                    .filter(|_| part.kind() != SyntaxKind::Path),
                            );
                        }
                    }
                }
            }
            SyntaxKind::FieldInit => {
                if let Some((start, _)) = first_ident(node)
                    && let Some(site) = walker.field_site(info.file, start)
                    && let Some(slot) = walker.slot_of_target(&site.target)
                {
                    named.insert((slot, info.file, start));
                }
            }
            SyntaxKind::Path
            | SyntaxKind::FieldAccess
            | SyntaxKind::Call
            | SyntaxKind::MethodCall => {
                let Some(slot) = self.read(info, node) else {
                    return;
                };
                let range = node.text_range();
                let name = direct_tokens(node).filter(is_ident).last();
                let start = name.map_or(range.start, |name| name.text_range().start);
                named.insert((slot, info.file, start));
                named.insert((slot, info.file, range.start));
                let Some(parent) = node.parent() else { return };
                let first = || child_nodes(parent).next() == Some(node);
                let part = match parent.kind() {
                    SyntaxKind::FieldAccess => first(),
                    SyntaxKind::Assign => first() && operator(parent).as_deref() == Some("="),
                    _ => false,
                };
                if !part {
                    self.reads.entry(slot).or_default().push((info, node));
                }
            }
            _ => {}
        }
    }

    /// Note that what `place` names, or a part of it, changes.
    fn change(&mut self, info: &FileInfo, place: Option<SyntaxNode<'_>>) {
        let mut place = place;
        while let Some(node) = place {
            self.changed.extend(self.read(info, node));
            place = match node.kind() {
                SyntaxKind::FieldAccess | SyntaxKind::Index | SyntaxKind::Paren => {
                    child_nodes(node).next()
                }
                _ => None,
            };
        }
    }

    /// The slot that one value is read from, if it is.
    pub(super) fn read(&self, info: &FileInfo, value: SyntaxNode<'_>) -> Option<Slot> {
        match self.walker.leaves(info.file, value).as_slice() {
            [Leaf::Slot(slot)] => Some(*slot),
            _ => None,
        }
    }

    pub(super) fn into(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<&Vec<Slot>> {
        let range = node.text_range();
        self.goes.get(&(info.file, range.start, range.end))
    }

    /// The constant `node` is: its value, or an enum's variant.
    fn constant(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<(String, String)> {
        let mut node = node;
        loop {
            node = match node.kind() {
                SyntaxKind::Paren => child_nodes(node).next()?,
                _ => match converted(node) {
                    Some(inner) => inner,
                    None => break,
                },
            };
        }
        let written = || code(node).split_whitespace().collect::<String>();
        if let Some(known) = constants::known(self.items, info, node, constants::STEPS) {
            return Some((known.value, written()));
        }
        if !matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess) {
            return None;
        }
        let path = path_of(node)?;
        if super::super::paths::local_at(node, path.first()?).is_some() {
            return None;
        }
        self.variant(info, &path).map(|value| (value, written()))
    }

    /// The enum's variant that `path` names, written the same everywhere.
    fn variant(&self, info: &FileInfo, path: &[&str]) -> Option<String> {
        let (declaration, rest) = self.items.path(&info.logical, path)?;
        let [variant] = rest else { return None };
        let id = self.items.nominal(declaration, "enum")?;
        Some(format!("{}.{}.{variant}", id.module, id.name))
    }

    /// Whether a variable or a parameter has one value for as long as it
    /// exists.
    fn is_steady(&self, slot: Slot) -> bool {
        let Some((_, name)) = holder(self.walker.analysis, slot) else {
            return false;
        };
        let declared = match name.kind() {
            SyntaxKind::Param => Some(name),
            SyntaxKind::LetPattern => name.parent(),
            _ => None,
        };
        let is_fixed = |declared: SyntaxNode<'_>| {
            let end = name.text_range().end;
            !declared
                .tokens()
                .take_while(|token| token.text_range().start < end)
                .any(|token| matches!(token.text(), "mut" | "inout"))
        };
        declared.is_some_and(is_fixed) && !self.changed.contains(&slot)
    }

    /// The one value that a variable is given where it is declared.
    fn defined(&self, slot: Slot) -> Option<Inflow<'a>> {
        let (_, name) = holder(self.walker.analysis, slot)?;
        match self.inflows.get(&slot)?.as_slice() {
            [only] if name.kind() == SyntaxKind::LetPattern && self.is_steady(slot) => Some(*only),
            _ => None,
        }
    }

    /// Every call that gives the parameter `slot` a value, with its
    /// arguments, unless there may be others.
    fn calls(&self, slot: Slot) -> Option<Vec<Inflow<'a>>> {
        let (info, param) = holder(self.walker.analysis, slot)?;
        if param.kind() != SyntaxKind::Param {
            return None;
        }
        let function = enclosing_function(param)?;
        // A type's methods are also called through its interfaces.
        let owner = function
            .parent()
            .filter(|owner| owner.kind() == SyntaxKind::Struct);
        if let Some(owner) = owner {
            let name = direct_tokens(owner).find(is_ident)?;
            let conforms = |node: SyntaxNode<'_>| {
                node.kind() == SyntaxKind::Conformance
                    && node.tokens().any(|token| token.text() == name.text())
            };
            let asserted = direct_tokens(owner).any(|token| token.text() == "is")
                || descendants(owner)
                    .into_iter()
                    .any(|node| node.kind() == SyntaxKind::Conformance);
            let mut files = self.files.iter().filter_map(|info| info.tree());
            if asserted || files.any(|tree| child_nodes(tree.root()).any(conforms)) {
                return None;
            }
        }
        let name = direct_tokens(function).find(is_ident)?;
        let resolved = self
            .called
            .get(&Slot::Ret(info.file, name.text_range().start));
        let calls = self.inflows.get(&slot).map_or(&[][..], Vec::as_slice);
        let plain = calls.iter().all(|call| call.shorthand.is_none());
        (plain && resolved.copied().unwrap_or(0) == calls.len()).then(|| calls.to_vec())
    }

    /// The argument for the parameter `slot` in the call that `argument`,
    /// one for another parameter of the same function, is in.
    fn beside(&self, argument: &Inflow<'a>, slot: Slot) -> Option<SyntaxNode<'a>> {
        let list = argument.node.parent()?;
        let parameters = self.walker.parameters(argument.info.file, list.parent()?)?;
        let at = parameters.iter().position(|one| *one == Some(slot))?;
        child_nodes(list).nth(at)
    }
}

/// The token before `token` in its file.
fn previous_token<'t>(
    tree: &'t SyntaxTree,
    token: rue_parser::syntax::SyntaxToken<'t>,
) -> Option<rue_parser::syntax::SyntaxToken<'t>> {
    let start = token.text_range().start;
    let text = tree.to_text();
    let before = text[..start as usize].trim_end().len().checked_sub(1)?;
    tree.token_at_offset(before as u32)
}

fn edge(info: &FileInfo, value: SyntaxNode<'_>, from: Slot, to: Slot, compared: bool) -> Edge {
    let range = value.text_range();
    Edge {
        from,
        to,
        file: info.file,
        start: range.start,
        end: range.end,
        compared,
    }
}

/// The node that a slot's name is written in.
pub(super) fn holder(analysis: &Analysis, slot: Slot) -> Option<(&FileInfo, SyntaxNode<'_>)> {
    let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
    let info = analysis.file(file)?;
    Some((info, info.tree()?.token_at_offset(start)?.parent()))
}

fn is_parameter(analysis: &Analysis, slot: Slot) -> bool {
    matches!(slot, Slot::Decl(..))
        && holder(analysis, slot).is_some_and(|(_, node)| node.kind() == SyntaxKind::Param)
}

fn is_field(analysis: &Analysis, slot: Slot) -> bool {
    matches!(slot, Slot::Decl(..))
        && holder(analysis, slot).is_some_and(|(_, node)| node.kind() == SyntaxKind::Field)
}

/// Whether `node` asks something for how long it is.
fn is_length(node: SyntaxNode<'_>) -> bool {
    let name = name_before(node, is_arg_list);
    matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall)
        && name.is_some_and(|(start, end)| {
            let own = node
                .tokens()
                .find(|token| token.text_range().start == start);
            own.is_some_and(|token| token.text_range().end == end && token.text() == "len")
        })
}

/// Whether a value is only printed, which either kind may be.
pub(super) fn is_print(intrinsic: SyntaxNode<'_>) -> bool {
    let name = intrinsic.tokens().take(2);
    name.map(|token| token.text().trim_start_matches('@').to_owned())
        .any(|name| matches!(name.as_str(), "dbg" | "to_string"))
}

/// The caller's choice of the field for the uses in some place.
pub(super) struct Choice {
    pub(super) selector: SiteSelector,
    /// The first and the last line it is for, when it is not for all.
    pub(super) lines: Option<(u32, u32)>,
    /// Where the one use that it is for starts in that line.
    pub(super) column: Option<u32>,
    pub(super) moves: bool,
    /// Whether it decided about anything.
    pub(super) used: Cell<bool>,
}

/// What says something of a value, as a place whose text means the same
/// wherever the conditions around an expression are evaluated.
#[derive(Clone)]
enum Subject {
    Slot(Slot),
    /// The field `field` of the value that `base`, in which `root` is the
    /// variable, names.
    Member {
        base: String,
        root: Slot,
        field: Slot,
    },
}

impl Subject {
    fn root(&self) -> Slot {
        match self {
            Self::Slot(root) | Self::Member { root, .. } => *root,
        }
    }
}

/// The constants that are known to be in some slots while a value is
/// followed: `node(LET, name.value)` goes on as one with that kind.
#[derive(Clone, Default, PartialEq, Eq)]
struct Env {
    slots: BTreeMap<Slot, String>,
    /// The fields beside the one that the value is in, and how the value
    /// they are of is written.
    members: BTreeMap<Slot, String>,
    base: Option<String>,
}

/// What a value is found to be used for.
#[derive(Clone, Debug, Default)]
pub(super) struct Fate {
    /// It goes into, or is compared with, this slot, which holds the kind
    /// that moves.
    pub(super) kin: Option<(Slot, &'static str)>,
    /// It is counted with, as names of things are not.
    pub(super) number: Option<String>,
    /// Something is done with it that says nothing, where nothing else says
    /// it either.
    pub(super) open: Option<String>,
    /// It goes back into the field.
    onward: bool,
}

impl Fate {
    fn number(what: String) -> Self {
        Self {
            number: Some(what),
            ..Self::default()
        }
    }

    fn open(what: impl Into<String>) -> Self {
        Self {
            open: Some(what.into()),
            ..Self::default()
        }
    }

    fn or(self, other: Self) -> Self {
        Self {
            kin: self.kin.or(other.kin),
            number: self.number.or(other.number),
            open: self.open.or(other.open),
            onward: self.onward || other.onward,
        }
    }

    /// Whether it says one thing only.
    fn is_sure(&self) -> bool {
        self.kin.is_some() != self.number.is_some() && self.open.is_none()
    }
}

/// A value of the split struct's `tag` field and what its other field holds.
struct Case {
    tags: Values,
    /// Whether the new field has what was written.
    new: bool,
    old: bool,
    /// A constant, which says nothing of the tag's kind.
    constant: bool,
    /// One that the new field's filler is written for.
    filler: bool,
}

/// An expression that makes a value of a field, and what is beside it.
struct Made<'a> {
    tags: Values,
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    /// The slot it still reads, when that is not followed back.
    slot: Option<Slot>,
    /// What is written in the field, and the arguments it came by.
    by: Vec<Inflow<'a>>,
}

/// The initializer that a value is written in.
fn initializer<'a>(inflow: &Inflow<'a>) -> Option<SyntaxNode<'a>> {
    match inflow.shorthand {
        Some(_) => Some(inflow.node),
        None => inflow
            .node
            .parent()
            .filter(|parent| parent.kind() == SyntaxKind::FieldInit),
    }
}

/// What is written beside each value of a field that may tell the kinds
/// apart.
pub(super) struct Tag {
    field: Slot,
    pub(super) name: String,
    /// How the program writes each of its constants.
    names: BTreeMap<String, String>,
    cases: Vec<Case>,
}

/// What a tag is at a write.
#[derive(Clone)]
enum Beside<'a> {
    Known(Values),
    Node(&'a FileInfo, SyntaxNode<'a>),
    Slot(Slot),
}

/// What becomes of a value that is put into the field, or into a parameter
/// that is split.
pub(super) enum Outcome<'a> {
    Moves,
    Stays,
    /// All of it is read from this slot, which holds both.
    Both(SyntaxNode<'a>, Slot),
    Refused(String),
}

/// How many calls back a condition is looked for.
const CALLS: usize = 3;
/// How many variables and parameters a value is followed through.
const DEEP: usize = 12;
/// How many places are looked at to follow one value.
const PLACES: usize = 20_000;

/// The two fields and which slots hold which kind.
pub(super) struct Split<'a> {
    pub(super) flows: &'a Flows<'a>,
    pub(super) field: Slot,
    /// The slots the caller says hold the other kind.
    kept: &'a BTreeSet<Slot>,
    /// The results of functions that stand for a constant.
    pub(super) neutral: &'a dyn Fn(Slot) -> bool,
    /// The field's type.
    pub(super) ty: &'a str,
    /// The values that the fields get where they have none.
    pub(super) default: Option<String>,
    pub(super) rest: Option<String>,
    /// The slots that hold only the kind that moves.
    pub(super) kin: BTreeSet<Slot>,
    /// The slots whose values only go to the field, and what comes into each.
    pub(super) through: BTreeSet<Slot>,
    pub(super) kinds: BTreeMap<Slot, Kinds>,
    pub(super) choices: Vec<Choice>,
    pub(super) tags: Vec<Tag>,
    /// The constants that only go where a value that moves does, and that the
    /// old field gets anyway: each is written as the new field's filler.
    pub(super) fillers: BTreeMap<(u32, u32, u32), (&'a FileInfo, SyntaxNode<'a>)>,
    seeds: &'a [Slot],
    /// The reads of the field that a tag or the caller decides about.
    pub(super) decided: BTreeMap<(u32, u32), bool>,
    /// What [`Split::beside`] found, which is the same whatever is known.
    written_beside: RefCell<HashMap<(Slot, Slot), std::rc::Rc<Vec<Made<'a>>>>>,
    /// The places looked at for the value that is followed.
    steps: Cell<usize>,
    /// How many reads of tagged fields are being looked into.
    nested: Cell<usize>,
}

/// What a [`Split`] is given.
pub(super) struct Given<'a> {
    pub(super) field: Slot,
    pub(super) seeds: &'a [Slot],
    pub(super) kept: &'a BTreeSet<Slot>,
    pub(super) neutral: &'a dyn Fn(Slot) -> bool,
    pub(super) ty: &'a str,
    /// The new field's filler and the old one's, when they are known.
    pub(super) fillers: [Option<String>; 2],
    pub(super) through: BTreeSet<Slot>,
    pub(super) choices: Vec<Choice>,
}

impl<'a> Split<'a> {
    pub(super) fn solved(flows: &'a Flows<'a>, given: Given<'a>) -> Self {
        let [default, rest] = given.fillers;
        let mut split = Self {
            flows,
            field: given.field,
            kept: given.kept,
            neutral: given.neutral,
            ty: given.ty,
            default,
            rest,
            kin: given.seeds.iter().copied().collect(),
            through: given.through,
            kinds: BTreeMap::new(),
            choices: given.choices,
            tags: Vec::new(),
            fillers: BTreeMap::new(),
            seeds: given.seeds,
            decided: BTreeMap::new(),
            written_beside: RefCell::default(),
            steps: Cell::default(),
            nested: Cell::default(),
        };
        split.solve();
        split
    }

    fn analysis(&self) -> &'a Analysis {
        self.flows.walker.analysis
    }

    pub(super) fn chosen(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<bool> {
        if self.choices.is_empty() {
            return None;
        }
        let items = enclosing_items(node);
        let range = node.text_range();
        let (first, column) = info.line_col(range.start);
        let last = info.line_col(range.end).0;
        let mut found = None;
        for choice in &self.choices {
            let here = choice
                .lines
                .is_none_or(|(from, to)| from <= last && first <= to);
            let here = here && choice.column.is_none_or(|own| own == column);
            if here && choice.selector.selects(info, &items) {
                choice.used.set(true);
                found = Some(choice.moves);
            }
        }
        found
    }

    fn constant(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<String> {
        self.flows.constant(info, node).map(|(value, _)| value)
    }

    // --- Where a value comes from ------------------------------------------

    /// The kinds of what is in `slot`.
    pub(super) fn of_slot(&self, slot: Slot) -> Kinds {
        let found = self.origin(slot, &mut BTreeSet::new());
        if !found.unsure || found.moves {
            return found;
        }
        // What the field gives, undecided, holds both kinds: that the value
        // is counted afterwards does not make it a number.
        if self.takes_open_read(slot, &mut BTreeSet::new()) {
            return found;
        }
        self.steps.set(0);
        let used = self.slot_fate(slot, &Env::default(), &mut Vec::new());
        match used.number.is_some() && used.is_sure() {
            true => STAYS,
            false => found,
        }
    }

    /// Whether a read of the field that is not decided reaches `slot`, through
    /// variables and parameters that are not split.
    fn takes_open_read(&self, slot: Slot, seen: &mut BTreeSet<Slot>) -> bool {
        if slot == self.field
            || self.kin.contains(&slot)
            || self.kept.contains(&slot)
            || self.through.contains(&slot)
            || !seen.insert(slot)
        {
            return false;
        }
        let inflows = self.flows.inflows.get(&slot).into_iter().flatten();
        let open =
            |info: &FileInfo, node: SyntaxNode<'_>, read: Slot, seen: &mut BTreeSet<Slot>| {
                match read == self.field {
                    true => !self.decided.contains_key(&at(info, node)),
                    false => self.takes_open_read(read, seen),
                }
            };
        for inflow in inflows {
            let found = match inflow.shorthand {
                Some(read) => open(inflow.info, inflow.node, read, seen),
                None => carried(inflow.node).into_iter().any(|value| {
                    self.flows
                        .read(inflow.info, value)
                        .is_some_and(|read| open(inflow.info, value, read, seen))
                }),
            };
            if found {
                return true;
            }
        }
        false
    }

    /// What goes into `slot` says of it.
    fn origin(&self, slot: Slot, seen: &mut BTreeSet<Slot>) -> Kinds {
        if slot == self.field {
            return BOTH;
        }
        if self.kin.contains(&slot) {
            return MOVES;
        }
        if self.kept.contains(&slot) {
            return STAYS;
        }
        if self.through.contains(&slot) {
            return self.kinds.get(&slot).copied().unwrap_or_default();
        }
        if !seen.insert(slot) {
            return NONE;
        }
        let Some(inflows) = self.flows.inflows.get(&slot) else {
            return match self.is_plain_result(slot) {
                true => STAYS,
                false => UNSURE,
            };
        };
        let mut found = match self.flows.counted.contains(&slot) {
            true => STAYS,
            false => NONE,
        };
        // A slot that holds nothing but constants holds no names of things,
        // unless they are those that stand for none.
        let mut telling = false;
        for inflow in inflows {
            let Some(value) = inflow.shorthand else {
                for value in carried(inflow.node) {
                    match self.constant(inflow.info, value) {
                        Some(constant) => telling |= !self.says_none(&constant),
                        None => found = found.with(self.of_value(inflow.info, value, seen)),
                    }
                }
                continue;
            };
            found = found.with(self.origin_of_read(inflow.info, inflow.node, value, seen));
        }
        match found == NONE && telling {
            true => STAYS,
            false => found,
        }
    }

    fn origin_of_read(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        slot: Slot,
        seen: &mut BTreeSet<Slot>,
    ) -> Kinds {
        if slot != self.field {
            let own = self.kin.contains(&slot)
                || self.kept.contains(&slot)
                || self.through.contains(&slot);
            let tagged = match own {
                true => None,
                false => self.of_tagged(info, node, slot, seen),
            };
            return tagged.unwrap_or_else(|| self.origin(slot, seen));
        }
        match self.decided.get(&(info.file, node.text_range().start)) {
            Some(true) => MOVES,
            Some(false) => STAYS,
            None => UNSURE,
        }
    }

    fn of_value(
        &self,
        info: &'a FileInfo,
        value: SyntaxNode<'a>,
        seen: &mut BTreeSet<Slot>,
    ) -> Kinds {
        match self.flows.read(info, value) {
            Some(slot) => self.origin_of_read(info, value, slot, seen),
            None => self.of_other(value),
        }
    }

    /// Whether a value that is not followed, and so may be anything, goes into
    /// `slot`.
    fn is_foreign(&self, slot: Slot, seen: &mut BTreeSet<Slot>) -> bool {
        if slot == self.field || !seen.insert(slot) {
            return false;
        }
        let Some(inflows) = self.flows.inflows.get(&slot) else {
            // A parameter of a function that nothing calls gets nothing.
            return self.flows.calls(slot).is_none_or(|calls| !calls.is_empty());
        };
        inflows.iter().any(|inflow| match inflow.shorthand {
            Some(slot) => self.is_foreign(slot, seen),
            None => carried(inflow.node).into_iter().any(|value| {
                self.constant(inflow.info, value).is_none()
                    && match self.flows.read(inflow.info, value) {
                        Some(slot) => self.is_foreign(slot, seen),
                        None => self.of_other(value) == UNSURE,
                    }
            }),
        })
    }

    /// The kinds of a value that is read from no slot.
    fn of_other(&self, value: SyntaxNode<'_>) -> Kinds {
        match value.kind() {
            // A call that is not followed, or what it returns a part of.
            SyntaxKind::Call
            | SyntaxKind::MethodCall
            | SyntaxKind::FieldAccess
            | SyntaxKind::Index
            | SyntaxKind::Try
            | SyntaxKind::PrefixedBlock
            | SyntaxKind::Path => UNSURE,
            _ => STAYS,
        }
    }

    /// Whether `slot` is the result of a function outside the program that is
    /// declared to return a number, whatever it is given: a length, say.
    fn is_plain_result(&self, slot: Slot) -> bool {
        let Slot::Ret(file, _) = slot else {
            return false;
        };
        let info = self.analysis().file(file).filter(|info| !info.editable);
        let written = info
            .and_then(FileInfo::tree)
            .and_then(|tree| slot_type(tree, slot));
        written.is_some_and(|ty| {
            let digits = code(ty).strip_prefix(['u', 'i']);
            digits.is_some_and(|digits| matches!(digits, "8" | "16" | "32" | "64" | "128" | "size"))
        })
    }

    fn says_none(&self, constant: &str) -> bool {
        constant == "0" || constants::stands_for_none(self.ty, constant)
    }

    /// The kinds of one value. A constant says nothing: either kind may have
    /// one.
    pub(super) fn of_one(&self, info: &FileInfo, value: SyntaxNode<'_>) -> Kinds {
        if self.constant(info, value).is_some() {
            return NONE;
        }
        match self.flows.read(info, value) {
            Some(slot) => self.of_slot(slot),
            None => self.of_other(value),
        }
    }

    pub(super) fn of_inflow(&self, inflow: &Inflow<'_>) -> Kinds {
        match inflow.shorthand {
            Some(slot) => self.of_slot(slot),
            None => carried(inflow.node)
                .into_iter()
                .map(|value| self.of_one(inflow.info, value))
                .fold(NONE, Kinds::with),
        }
    }

    /// Work out what the slots that only lead to the field hold. Each only
    /// ever gains a kind, so this ends.
    fn settle(&mut self) {
        self.kinds.clear();
        loop {
            let mut changed = false;
            for slot in self.through.clone() {
                let known = self.kinds.get(&slot).copied().unwrap_or_default();
                let choice = |inflow: &Inflow<'_>| {
                    let chosen = is_parameter(self.analysis(), slot)
                        .then(|| self.chosen(inflow.info, inflow.node));
                    match chosen.flatten() {
                        Some(true) => MOVES,
                        Some(false) => STAYS,
                        None => self.of_inflow(inflow),
                    }
                };
                let inflows = self.flows.inflows.get(&slot).into_iter().flatten();
                let mut found = inflows.map(choice).fold(known, Kinds::with);
                if self.flows.counted.contains(&slot) {
                    found = found.with(STAYS);
                }
                if found != known {
                    self.kinds.insert(slot, found);
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    /// What becomes of a value put into the field or a split parameter.
    pub(super) fn outcome(&self, inflow: &Inflow<'a>) -> Outcome<'a> {
        match self.chosen(inflow.info, inflow.node) {
            Some(true) => return Outcome::Moves,
            Some(false) => return Outcome::Stays,
            None => {}
        }
        match self.of_inflow(inflow) {
            MOVES => return Outcome::Moves,
            NONE | STAYS => return Outcome::Stays,
            kinds if kinds.unsure => {
                return Outcome::Refused(
                    "nothing says which kind of value this is; say which field it is for with sites"
                        .to_owned(),
                );
            }
            _ => {}
        }
        let whole = match inflow.shorthand {
            Some(slot) => Some((inflow.node, slot)),
            None => match spread::values(inflow.node).as_slice() {
                [value] => self
                    .flows
                    .read(inflow.info, *value)
                    .map(|slot| (*value, slot)),
                _ => None,
            },
        };
        if let Some((value, slot)) = whole {
            return Outcome::Both(value, slot);
        }
        let values = carried(inflow.node);
        let one = |wanted: fn(Kinds) -> bool| {
            let found = values
                .iter()
                .find(|value| wanted(self.of_one(inflow.info, **value)));
            found.map_or_else(String::new, |value| short(code(*value)))
        };
        Outcome::Refused(format!(
            "this is of either kind, `{}` or `{}`; write each in its own branch",
            one(|kinds| kinds.moves),
            one(|kinds| kinds.stays),
        ))
    }

    /// [`Self::fillers`]: `0` in `let id = if is_name { pool.intern(s) } else
    /// { 0 }`, where `id` is only written in the field.
    fn find_fillers(&self) -> BTreeMap<(u32, u32, u32), (&'a FileInfo, SyntaxNode<'a>)> {
        let mut found = BTreeMap::new();
        if self.rest.is_none() || self.rest == self.default {
            return found;
        }
        let split = self.through.iter().copied();
        let split = split.filter(|slot| self.of_slot(*slot).is_mixed());
        let mut left = split
            .chain([self.field])
            .flat_map(|slot| self.flows.inflows.get(&slot).into_iter().flatten())
            .filter(|inflow| matches!(self.outcome(inflow), Outcome::Moves))
            .copied()
            .collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        while let Some(inflow) = left.pop() {
            // The caller said where this one goes, whatever it is.
            if self.chosen(inflow.info, inflow.node).is_some() {
                continue;
            }
            let mut from = inflow.shorthand.into_iter().collect::<Vec<_>>();
            let values = match inflow.shorthand {
                Some(_) => Vec::new(),
                None => spread::values(inflow.node),
            };
            for value in values {
                // What is converted may not hold the filler.
                if converted(value).is_some() {
                    continue;
                }
                if let Some(constant) = self.constant(inflow.info, value) {
                    if Some(&constant) == self.rest.as_ref() {
                        let range = value.text_range();
                        let at = (inflow.info.file, range.start, range.end);
                        found.insert(at, (inflow.info, value));
                    }
                    continue;
                }
                from.extend(self.flows.read(inflow.info, value));
            }
            for slot in from {
                if seen.insert(slot) && self.only_moves(slot, &mut Vec::new()) {
                    let inflows = self.flows.inflows.get(&slot).into_iter().flatten();
                    left.extend(inflows.copied());
                }
            }
        }
        found
    }

    /// Whether what is in `slot` goes to the new field and nowhere else, not
    /// into a comparison either.
    fn only_moves(&self, slot: Slot, trail: &mut Vec<Slot>) -> bool {
        if trail.contains(&slot) {
            return true;
        }
        if matches!(slot, Slot::Elem(..))
            || self.seeds.contains(&slot)
            || self.kept.contains(&slot)
            || self.flows.counted.contains(&slot)
            || self.flows.loose.contains(&slot)
        {
            return false;
        }
        trail.push(slot);
        let reads = self.flows.reads.get(&slot).into_iter().flatten();
        let fits = reads.into_iter().all(|(info, node)| {
            let into = self.flows.into(info, *node).map_or(&[][..], Vec::as_slice);
            !into.is_empty()
                && into.iter().all(|into| {
                    if *into != self.field && !self.of_slot(*into).is_mixed() {
                        return !converts(*node) && self.only_moves(*into, trail);
                    }
                    let inflows = self.flows.inflows.get(into).into_iter().flatten();
                    let mut own = inflows.filter(|inflow| {
                        inflow.info.file == info.file
                            && (inflow.node == *node || spread::values(inflow.node).contains(node))
                    });
                    own.next()
                        .is_some_and(|inflow| matches!(self.outcome(inflow), Outcome::Moves))
                })
        });
        trail.pop();
        fits
    }

    // --- Where a value goes to ---------------------------------------------

    /// What becomes of the value that `node` reads from the field.
    pub(super) fn fate_of(&self, info: &'a FileInfo, node: SyntaxNode<'a>) -> Fate {
        self.steps.set(0);
        self.fate(info, node, &Env::default(), &mut Vec::new())
    }

    fn fate(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        env: &Env,
        trail: &mut Vec<Slot>,
    ) -> Fate {
        if self.steps.replace(self.steps.get() + 1) > PLACES || trail.len() > DEEP {
            return Fate::open("is passed on too often to follow");
        }
        if let Some(into) = self.flows.into(info, node) {
            let each = into.iter().map(|slot| {
                let slot = *slot;
                if slot == self.field || self.through.contains(&slot) {
                    return Fate {
                        onward: true,
                        ..Fate::default()
                    };
                }
                if self.kin.contains(&slot) {
                    return Fate {
                        kin: Some((slot, "into")),
                        ..Fate::default()
                    };
                }
                if self.kept.contains(&slot) {
                    return Fate::number(format!("into {}, which is kept", self.name(slot)));
                }
                let env = self.entering(info, node, slot, env);
                let mut found = self.slot_fate(slot, &env, trail);
                if found.number.is_some() && found.is_sure() && self.takes_any(info, node, slot) {
                    return Fate::open(format!(
                        "goes into {}, which takes other values too",
                        self.name(slot)
                    ));
                }
                found.number = found.number.map(|what| match what.starts_with("into ") {
                    true => what,
                    false => format!("into {}, {what}", self.name(slot)),
                });
                found
            });
            return each.fold(Fate::default(), Fate::or);
        }
        let Some((parent, child)) = user(node) else {
            return Fate::open("is not used");
        };
        let in_call = match parent.kind() {
            SyntaxKind::ArgList => parent.parent(),
            _ => None,
        };
        match parent.kind() {
            SyntaxKind::Binary if matches!(operator(parent).as_deref(), Some("==" | "!=")) => {
                let other = child_nodes(parent).find(|side| *side != child);
                other.map_or_else(Fate::default, |other| {
                    carried(other)
                        .into_iter()
                        .map(|other| self.compared(info, other, trail))
                        .fold(Fate::default(), Fate::or)
                })
            }
            // `id < names.len()` is asked of an index of either kind.
            SyntaxKind::Binary
                if matches!(operator(parent).as_deref(), Some("<" | "<=" | ">" | ">="))
                    && child_nodes(parent).any(|side| side != child && is_length(side)) =>
            {
                Fate::default()
            }
            SyntaxKind::Binary | SyntaxKind::Unary | SyntaxKind::Match => {
                Fate::number(numeric_use(parent, child).unwrap_or_default())
            }
            SyntaxKind::Assign if operator(parent).as_deref() != Some("=") => {
                Fate::number(numeric_use(parent, child).unwrap_or_default())
            }
            SyntaxKind::Index if child_nodes(parent).next() != Some(child) => {
                Fate::number(numeric_use(parent, child).unwrap_or_default())
            }
            SyntaxKind::Intrinsic if is_print(parent) => Fate::open("is printed"),
            SyntaxKind::ArgList
                if in_call
                    .is_some_and(|call| call.kind() == SyntaxKind::Intrinsic && is_print(call)) =>
            {
                Fate::open("is printed")
            }
            // Names of things and numbers both say which element is meant.
            SyntaxKind::ArgList
                if in_call
                    .zip(self.flows.walker.lists)
                    .is_some_and(|(call, lists)| {
                        lists.is_index(self.flows.walker, info.file, call, child)
                    }) =>
            {
                Fate::default()
            }
            SyntaxKind::ArgList | SyntaxKind::Intrinsic => {
                let call = in_call.unwrap_or(parent);
                let called = short(code(call).split('(').next().unwrap_or_default());
                Fate::open(format!("goes into `{called}`, which is not followed"))
            }
            SyntaxKind::ExprStatement => Fate::open("is not used"),
            _ => Fate::open("goes where it is not followed"),
        }
    }

    /// Whether `slot` may be for a value of either kind, so that counting with
    /// what it holds says nothing of the one that `node` puts there: something
    /// of the kind that moves goes in too, or it is of another type, as the
    /// operand of an instruction is, and not for this value alone.
    fn takes_any(&self, info: &FileInfo, node: SyntaxNode<'_>, slot: Slot) -> bool {
        let analysis = self.analysis();
        if !is_parameter(analysis, slot) && !is_field(analysis, slot) {
            return false;
        }
        let range = node.text_range();
        let others = self.flows.inflows.get(&slot).into_iter().flatten();
        let mut others = others
            .filter(|other| {
                let own = other.node.text_range();
                other.info.file != info.file || own.start > range.start || own.end < range.end
            })
            .flat_map(|other| match other.shorthand {
                Some(slot) => vec![self.origin(slot, &mut BTreeSet::new())],
                None => carried(other.node)
                    .into_iter()
                    .filter(|value| self.constant(other.info, *value).is_none())
                    .map(|value| self.of_value(other.info, value, &mut BTreeSet::new()))
                    .collect(),
            })
            .peekable();
        let written = holder(analysis, slot)
            .and_then(|(_, declared)| {
                child_nodes(declared).find(|child| child.kind() == SyntaxKind::Type)
            })
            .map(code);
        match written == Some(self.ty) {
            true => others.any(|kinds| kinds.moves),
            false => others.peek().is_some(),
        }
    }

    /// What comparing a value with `other` says of it.
    fn compared(&self, info: &'a FileInfo, other: SyntaxNode<'a>, trail: &mut Vec<Slot>) -> Fate {
        if let Some(constant) = self.constant(info, other) {
            let what = format!("compared with `{}`", short(code(other)));
            return match self.says_none(&constant) {
                true => Fate::open(format!("is {what}")),
                false => Fate::number(what),
            };
        }
        let Some(slot) = self.flows.read(info, other) else {
            return match self.of_other(other) {
                STAYS => Fate::number(format!("compared with `{}`", short(code(other)))),
                _ => Fate::open(format!(
                    "is compared with `{}`, which is not followed",
                    short(code(other))
                )),
            };
        };
        if slot == self.field {
            return Fate::open("compares the field of two values, of either kind");
        }
        match self.origin(slot, &mut BTreeSet::new()) {
            MOVES => {
                return Fate {
                    kin: Some((slot, "compared with")),
                    ..Fate::default()
                };
            }
            STAYS => return Fate::number(format!("compared with {}", self.name(slot))),
            _ => {}
        }
        if trail.contains(&slot) {
            return Fate::default();
        }
        let found = self.slot_fate(slot, &Env::default(), trail);
        let silent = found.kin.is_none() && found.number.is_none() && found.open.is_none();
        if silent && !self.is_foreign(slot, &mut BTreeSet::new()) {
            return found;
        }
        match (found.is_sure(), found.kin) {
            (true, Some((kin, _))) => Fate {
                kin: Some((kin, "compared with what goes into")),
                ..Fate::default()
            },
            (true, None) => Fate::number(format!("compared with {}", self.name(slot))),
            _ => Fate::open(format!(
                "is compared with {}, and nothing says what that holds",
                self.name(slot)
            )),
        }
    }

    fn name(&self, slot: Slot) -> String {
        spread::name(self.analysis(), slot)
    }

    /// What everything that reads `slot` does with the value, but for the
    /// reads that `env` rules out.
    fn slot_fate(&self, slot: Slot, env: &Env, trail: &mut Vec<Slot>) -> Fate {
        if trail.contains(&slot) {
            return Fate::default();
        }
        if self.flows.loose.contains(&slot) {
            return Fate::open(format!(
                "goes into {}, which is not followed everywhere",
                self.name(slot)
            ));
        }
        if self.flows.counted.contains(&slot) {
            return Fate::number("counted with".to_owned());
        }
        trail.push(slot);
        let of_field = is_field(self.analysis(), slot);
        let reads = self.flows.reads.get(&slot).into_iter().flatten();
        let mut found = Vec::new();
        for (info, node) in reads {
            let mut env = env.clone();
            if of_field {
                env = Env {
                    members: env.members,
                    ..Env::default()
                };
                match self.base(info, *node) {
                    Some((base, root)) => {
                        let elsewhere = env.members.iter().any(|(field, value)| {
                            let subject = Subject::Member {
                                base: base.clone(),
                                root,
                                field: *field,
                            };
                            !self.values_at(info, *node, &subject, CALLS).contains(value)
                        });
                        if elsewhere {
                            continue;
                        }
                        env.base = Some(base);
                    }
                    None => env = Env::default(),
                }
            }
            let elsewhere = env.slots.iter().any(|(slot, value)| {
                self.flows.is_steady(*slot)
                    && !self
                        .values_at(info, *node, &Subject::Slot(*slot), 0)
                        .contains(value)
            });
            if elsewhere {
                continue;
            }
            found.push((*info, *node, self.fate(info, *node, &env, trail)));
        }
        trail.pop();
        let mut all = Fate::default();
        for (info, node, fate) in &found {
            let mut fate = fate.clone();
            if fate.onward && fate.open.is_none() {
                fate.open = Some("goes back into the field".to_owned());
            }
            let backed = || {
                found.iter().any(|(other, sure, says)| {
                    other.file == info.file && says.is_sure() && goes_with(*node, *sure)
                })
            };
            if fate.open.is_some() && backed() {
                fate.open = None;
            }
            fate.onward = false;
            all = all.or(fate);
        }
        all
    }

    /// What `base` of `base.field` is written as and its variable, when it
    /// means the same wherever it is written in its function.
    fn base(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<(String, Slot)> {
        if node.kind() != SyntaxKind::FieldAccess {
            return None;
        }
        let base = child_nodes(node).next()?;
        let mut root = base;
        while matches!(root.kind(), SyntaxKind::FieldAccess | SyntaxKind::Paren) {
            root = child_nodes(root).next()?;
        }
        if root.kind() != SyntaxKind::Path {
            return None;
        }
        let root = self.flows.read(info, root)?;
        (self.flows.is_steady(root)).then(|| (code(base).to_owned(), root))
    }

    /// The constants that are known once the value that `node` reads is in
    /// `into`.
    fn entering(&self, info: &'a FileInfo, node: SyntaxNode<'a>, into: Slot, env: &Env) -> Env {
        let place = match node.kind() {
            SyntaxKind::FieldInit => node.parent().map(|literal| (literal, node)),
            _ => user(node),
        };
        let Some((parent, _)) = place else {
            return Env::default();
        };
        match parent.kind() {
            SyntaxKind::ArgList => {
                let call = parent.parent();
                let parameters =
                    call.and_then(|call| self.flows.walker.parameters(info.file, call));
                let slots = parameters
                    .into_iter()
                    .flatten()
                    .zip(child_nodes(parent))
                    .filter_map(|(slot, argument)| {
                        let slot = slot.filter(|slot| *slot != into)?;
                        Some((slot, self.known_in(info, argument, env, DEEP)?))
                    })
                    .collect();
                Env {
                    slots,
                    ..Env::default()
                }
            }
            SyntaxKind::FieldInit | SyntaxKind::StructLit => {
                let literal = match parent.kind() {
                    SyntaxKind::FieldInit => parent.parent(),
                    _ => Some(parent),
                };
                let members = literal
                    .into_iter()
                    .flat_map(child_nodes)
                    .filter_map(|init| {
                        let (slot, value) = self.initialized(info, init)?;
                        let value = match value {
                            Beside::Node(info, node) => self.known_in(info, node, env, DEEP),
                            Beside::Slot(variable) => env.slots.get(&variable).cloned(),
                            Beside::Known(_) => None,
                        };
                        Some((slot, value.filter(|_| slot != into)?))
                    })
                    .collect();
                Env {
                    members,
                    ..Env::default()
                }
            }
            SyntaxKind::Let | SyntaxKind::Assign if !is_field(self.analysis(), into) => env.clone(),
            _ => Env::default(),
        }
    }

    /// The field that `init` of a struct literal is for, and the value.
    fn initialized(&self, info: &'a FileInfo, init: SyntaxNode<'a>) -> Option<(Slot, Beside<'a>)> {
        if init.kind() != SyntaxKind::FieldInit {
            return None;
        }
        let walker = self.flows.walker;
        if let Some((variable, field)) = spread::shorthand(walker, info.file, init) {
            return Some((field?, Beside::Slot(variable?)));
        }
        let site = walker.field_site(info.file, first_ident(init)?.0)?;
        let value = child_nodes(init).last()?;
        Some((
            walker.slot_of_target(&site.target)?,
            Beside::Node(info, value),
        ))
    }

    /// The constant that `node` is, given `env`.
    fn known_in(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        env: &Env,
        steps: usize,
    ) -> Option<String> {
        if let Some(constant) = self.constant(info, node) {
            return Some(constant);
        }
        let [value] = carried(node)[..] else {
            return None;
        };
        let slot = self.flows.read(info, value)?;
        if let Some(known) = env.slots.get(&slot) {
            return self.flows.is_steady(slot).then(|| known.clone());
        }
        if let Some(known) = env.members.get(&slot) {
            let base = self.base(info, value).map(|(base, _)| base);
            return (base.is_some() && base == env.base).then(|| known.clone());
        }
        let defined = self
            .flows
            .defined(slot)
            .filter(|only| only.shorthand.is_none())?;
        self.known_in(defined.info, defined.node, env, steps.checked_sub(1)?)
    }

    // --- What the conditions say -------------------------------------------

    /// The values that `subject` may have where `node` is evaluated, looking
    /// at the callers too, `calls` deep.
    fn values_at(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        subject: &Subject,
        calls: usize,
    ) -> Values {
        let mut values = Values::any();
        for fact in facts(node) {
            values = values.and(match fact {
                Fact::Is(condition, holds) => self.says(info, condition, holds, subject, DEEP),
                Fact::Taken(matched, arm) => self.taken(info, matched, arm, subject),
            });
        }
        let Some(calls) = calls.checked_sub(1) else {
            return values;
        };
        let root = subject.root();
        if let Some(tag) = self.declared_with(subject) {
            return values.and(self.tag_values(&tag, calls));
        }
        let callers = is_parameter(self.analysis(), root).then(|| self.flows.calls(root));
        let Some(callers) = callers.flatten() else {
            return values;
        };
        let from = |call: &Inflow<'a>| match subject {
            Subject::Slot(_) => self.tag_values(&Beside::Node(call.info, call.node), calls),
            Subject::Member { base, field, .. } => {
                // `node.kind` of a parameter `node`, not `node.head.kind`.
                let argument = spread::values(call.node);
                let [argument] = argument.as_slice() else {
                    return Values::any();
                };
                let variable = matches!(argument.kind(), SyntaxKind::Path)
                    .then(|| self.flows.read(call.info, *argument))
                    .flatten()
                    .filter(|slot| self.flows.is_steady(*slot));
                match variable.filter(|_| *base == self.own_name(root)) {
                    Some(variable) => self.values_at(
                        call.info,
                        *argument,
                        &Subject::Member {
                            base: code(*argument).to_owned(),
                            root: variable,
                            field: *field,
                        },
                        calls,
                    ),
                    None => Values::any(),
                }
            }
        };
        let all = callers.iter().map(from).fold(Values::none(), Values::or);
        values.and(all)
    }

    /// What the variable `root` is declared with, when `base` is all of it.
    fn declaration(&self, base: &str, root: Slot) -> Option<(&'a FileInfo, SyntaxNode<'a>)> {
        let (info, name) = holder(self.analysis(), root)?;
        if name.kind() != SyntaxKind::LetPattern || *base != self.own_name(root) {
            return None;
        }
        Some((info, child_nodes(name.parent()?).last()?))
    }

    /// What the variable of `subject` is declared with in the field, when that
    /// is a struct literal.
    fn declared_with(&self, subject: &Subject) -> Option<Beside<'a>> {
        let Subject::Member { base, root, field } = subject else {
            return None;
        };
        let (info, literal) = self.declaration(base, *root)?;
        if literal.kind() != SyntaxKind::StructLit {
            return None;
        }
        child_nodes(literal)
            .filter_map(|init| self.initialized(info, init))
            .find_map(|(slot, value)| (slot == *field).then_some(value))
    }

    /// A variable's own name, as it is read.
    fn own_name(&self, slot: Slot) -> String {
        let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
        let info = self.analysis().file(file);
        let token = info
            .and_then(FileInfo::tree)
            .and_then(|tree| tree.token_at_offset(start));
        token.map_or_else(String::new, |token| token.text().to_owned())
    }

    /// Whether `node` reads `subject`, itself or by a name given to it.
    fn is_subject(&self, info: &FileInfo, node: SyntaxNode<'_>, subject: &Subject) -> bool {
        let mut node = node;
        while let (SyntaxKind::Paren, Some(inner)) = (node.kind(), child_nodes(node).next()) {
            node = inner;
        }
        let Some(slot) = self.flows.read(info, node) else {
            return false;
        };
        match subject {
            Subject::Slot(wanted) => slot == *wanted,
            Subject::Member { base, root, field } => {
                if slot == *field {
                    return self
                        .base(info, node)
                        .is_some_and(|(written, of)| written == *base && of == *root);
                }
                // `let kind = t.kind;`
                let named = self.flows.defined(slot);
                named.is_some_and(|named| {
                    named.shorthand.is_none()
                        && named.node.kind() == SyntaxKind::FieldAccess
                        && self.is_subject(named.info, named.node, subject)
                })
            }
        }
    }

    /// What `condition` says of `subject` where it holds, or where it does
    /// not.
    fn says(
        &self,
        info: &'a FileInfo,
        condition: SyntaxNode<'a>,
        holds: bool,
        subject: &Subject,
        steps: usize,
    ) -> Values {
        let Some(steps) = steps.checked_sub(1) else {
            return Values::any();
        };
        let mut parts = child_nodes(condition);
        let mut each = |holds: bool| {
            let part = parts.next();
            part.map_or_else(Values::any, |part| {
                self.says(info, part, holds, subject, steps)
            })
        };
        let operator = operator(condition);
        match (condition.kind(), operator.as_deref()) {
            (SyntaxKind::Paren, _) => each(holds),
            (SyntaxKind::Unary, Some("!")) => each(!holds),
            (SyntaxKind::Binary, Some("&&")) if holds => each(true).and(each(true)),
            (SyntaxKind::Binary, Some("&&")) => each(false).or(each(false)),
            (SyntaxKind::Binary, Some("||")) if holds => each(true).or(each(true)),
            (SyntaxKind::Binary, Some("||")) => each(false).and(each(false)),
            (SyntaxKind::Binary, Some(op @ ("==" | "!="))) => {
                let sides = child_nodes(condition).collect::<Vec<_>>();
                let [left, right] = sides.as_slice() else {
                    return Values::any();
                };
                let value = [(left, right), (right, left)]
                    .into_iter()
                    .filter(|(one, _)| self.is_subject(info, **one, subject))
                    .find_map(|(_, other)| self.constant(info, *other));
                match value.map(Values::one) {
                    Some(value) if (op == "==") == holds => value,
                    Some(value) => value.not(),
                    None => Values::any(),
                }
            }
            (SyntaxKind::Path, _) => {
                // `let is_name = t.kind == IDENT;`
                let slot = self.flows.read(info, condition);
                let named = slot.and_then(|slot| self.flows.defined(slot));
                match named.filter(|named| named.shorthand.is_none()) {
                    Some(named) => self.says(named.info, named.node, holds, subject, steps),
                    None => Values::any(),
                }
            }
            _ => Values::any(),
        }
    }

    /// What it says of `subject` that `arm` took the value of `matched`.
    fn taken(
        &self,
        info: &'a FileInfo,
        matched: SyntaxNode<'a>,
        arm: SyntaxNode<'a>,
        subject: &Subject,
    ) -> Values {
        if !self.is_subject(info, matched, subject) {
            return Values::any();
        }
        // The one value that an arm takes; nothing for one that takes any.
        let pattern = |arm: SyntaxNode<'_>| {
            let pattern = child_nodes(arm).next()?;
            let range = pattern.text_range();
            let text = &info.text()[range.start as usize..range.end as usize];
            constants::written_value(text).or_else(|| {
                let path = text.split('.').map(str::trim).collect::<Vec<_>>();
                self.flows.variant(info, &path)
            })
        };
        let guarded = |arm: SyntaxNode<'_>| direct_tokens(arm).any(|token| token.text() == "if");
        match pattern(arm) {
            Some(value) => Values::one(value),
            None => {
                let before = arm.parent().into_iter().flat_map(child_nodes);
                let before = before
                    .take_while(|before| *before != arm)
                    .filter(|before| before.kind() == SyntaxKind::MatchArm && !guarded(*before))
                    .filter_map(pattern);
                Values::AllBut(before.collect())
            }
        }
    }

    /// The values that a tag may have at a write.
    fn tag_values(&self, tag: &Beside<'a>, steps: usize) -> Values {
        let slot = match tag {
            Beside::Known(values) => return values.clone(),
            Beside::Slot(slot) => Some(*slot),
            Beside::Node(info, node) => {
                if let Some(constant) = self.constant(info, *node) {
                    return Values::one(constant);
                }
                let values = carried(*node);
                let [value] = values.as_slice() else {
                    let each = values
                        .iter()
                        .map(|value| self.tag_values(&Beside::Node(info, *value), steps));
                    return each.fold(Values::none(), Values::or);
                };
                let slot = self.flows.read(info, *value);
                if let Some(slot) = slot
                    && is_field(self.analysis(), slot)
                    && let Some((base, root)) = self.base(info, *value)
                {
                    let subject = Subject::Member {
                        base,
                        root,
                        field: slot,
                    };
                    return self.values_at(info, *value, &subject, 0);
                }
                slot
            }
        };
        let (Some(slot), Some(steps)) = (slot, steps.checked_sub(1)) else {
            return Values::any();
        };
        let inflows = match holder(self.analysis(), slot).map(|(_, node)| node.kind()) {
            Some(SyntaxKind::Param) => match self.flows.calls(slot) {
                Some(calls) if self.flows.is_steady(slot) => calls,
                _ => return Values::any(),
            },
            Some(SyntaxKind::LetPattern | SyntaxKind::Function | SyntaxKind::Method)
                if !self.flows.counted.contains(&slot) && !self.flows.loose.contains(&slot) =>
            {
                self.flows.inflows.get(&slot).cloned().unwrap_or_default()
            }
            _ => return Values::any(),
        };
        if inflows.is_empty() {
            return Values::any();
        }
        let each = inflows.iter().map(|inflow| match inflow.shorthand {
            Some(slot) => self.tag_values(&Beside::Slot(slot), steps),
            None => self.tag_values(&Beside::Node(inflow.info, inflow.node), steps),
        });
        each.fold(Values::none(), Values::or)
    }

    // --- The tag -----------------------------------------------------------

    /// The fields beside `field` that only change with it: those of its struct
    /// that are set where one is made and nowhere else.
    fn siblings(&self, field: Slot) -> BTreeSet<Slot> {
        let inflows = self.flows.inflows.get(&field).into_iter().flatten();
        inflows
            .filter_map(|inflow| Some((inflow.info, initializer(inflow)?.parent()?)))
            .flat_map(|(info, literal)| child_nodes(literal).map(move |init| (info, init)))
            .filter_map(|(info, init)| Some(self.initialized(info, init)?.0))
            .filter(|slot| {
                *slot != field
                    && !self.flows.changed.contains(slot)
                    && !self.flows.loose.contains(slot)
            })
            .collect()
    }

    /// Everything that is written in `field`, each with the values that `tag`
    /// beside it may have there. A copy of both from one value is left out: it
    /// is what was written there.
    fn beside(&self, field: Slot, tag: Slot) -> std::rc::Rc<Vec<Made<'a>>> {
        if let Some(known) = self.written_beside.borrow().get(&(field, tag)) {
            return known.clone();
        }
        let mut found = Vec::new();
        for inflow in self.flows.inflows.get(&field).into_iter().flatten() {
            let literal = initializer(inflow).and_then(|init| init.parent());
            let with = literal.into_iter().flat_map(child_nodes).find_map(|init| {
                let (slot, with) = self.initialized(inflow.info, init)?;
                (slot == tag).then_some(with)
            });
            // An assignment leaves the tag as it was, which may be any.
            let with = with.unwrap_or_else(|| Beside::Known(Values::any()));
            self.make(inflow, &with, (field, tag), &[], DEEP, &mut found);
        }
        let found = std::rc::Rc::new(found);
        let mut known = self.written_beside.borrow_mut();
        known.insert((field, tag), found.clone());
        found
    }

    /// Add what makes `value`, which is written beside `tag`, followed back
    /// through variables and, with the tag, through the calls that gave it.
    fn make(
        &self,
        value: &Inflow<'a>,
        tag: &Beside<'a>,
        fields: (Slot, Slot),
        by: &[Inflow<'a>],
        steps: usize,
        made: &mut Vec<Made<'a>>,
    ) {
        // The variable that the tag is in: what is known of that where the
        // value is made is known of the tag.
        let read = match tag {
            Beside::Slot(slot) => Some(*slot),
            Beside::Node(info, node) => match carried(*node).as_slice() {
                [node] => self.flows.read(info, *node),
                _ => None,
            },
            Beside::Known(_) => None,
        };
        let variable = read.filter(|slot| self.flows.is_steady(*slot));
        let mut by = by.to_vec();
        by.push(*value);
        let leaves = match value.shorthand {
            Some(slot) => self.made(value.info, value.node, Some(slot), steps),
            None => carried(value.node)
                .into_iter()
                .flat_map(|node| {
                    let slot = self.flows.read(value.info, node);
                    self.made(value.info, node, slot, steps)
                })
                .collect(),
        };
        for (info, node, slot) in leaves {
            if slot == Some(fields.0)
                && read == Some(fields.1)
                && let Beside::Node(beside, tag) = tag
                && let Some(base) = self.base(info, node)
                && self.base(beside, *tag) == Some(base)
            {
                continue;
            }
            let here = match variable {
                Some(variable) => self.values_at(info, node, &Subject::Slot(variable), 0),
                None => Values::any(),
            };
            let calls = slot
                .filter(|_| steps > 0)
                .and_then(|slot| self.flows.calls(slot));
            let Some(calls) = calls else {
                made.push(Made {
                    tags: self.tag_values(tag, steps).and(here),
                    info,
                    node,
                    slot,
                    by: by.clone(),
                });
                continue;
            };
            let joint = variable.filter(|slot| is_parameter(self.analysis(), *slot));
            let whole = match joint {
                Some(_) => None,
                None => Some(self.tag_values(tag, steps)),
            };
            for call in calls {
                let with = match (joint, &whole) {
                    (Some(joint), _) => self
                        .flows
                        .beside(&call, joint)
                        .map(|with| Beside::Node(call.info, with)),
                    (None, whole) => whole.clone().map(Beside::Known),
                };
                let with = with.unwrap_or_else(|| Beside::Known(Values::any()));
                let from = made.len();
                self.make(&call, &with, fields, &by, steps - 1, made);
                for made in &mut made[from..] {
                    made.tags = made.tags.clone().and(here.clone());
                }
            }
        }
    }

    /// What each field beside the split one says of the kind, by what the
    /// program writes in both.
    fn find_tags(&self) -> Vec<Tag> {
        let mut outcomes = HashMap::new();
        let tags = self.siblings(self.field).into_iter().map(|field| {
            let made = self.beside(self.field, field);
            let mut cases = made
                .iter()
                .map(|made| self.case(made, &mut outcomes))
                .collect::<Vec<_>>();
            if self.flows.counted.contains(&self.field) {
                cases.push(Case::unknown(Values::any()));
            }
            Tag {
                field,
                name: self.own_name(field),
                names: self.names_of(field),
                cases,
            }
        });
        tags.filter(|tag| tag.cases.iter().any(Case::tells))
            .collect()
    }

    /// The names that the constants a tag is compared with go by.
    fn names_of(&self, tag: Slot) -> BTreeMap<String, String> {
        let reads = self.flows.reads.get(&tag).into_iter().flatten();
        let compared = reads.filter_map(|(info, node)| {
            let (parent, child) = user(*node)?;
            let other = child_nodes(parent).find(|side| *side != child)?;
            (parent.kind() == SyntaxKind::Binary).then_some((*info, other))
        });
        let mut names = BTreeMap::new();
        for (info, other) in compared {
            self.named_by(info, other, CALLS, &mut names);
        }
        names
    }

    /// Add the constant that `node` is, or those that calls give for the
    /// parameter it reads, as in `check(token.INT)`.
    fn named_by(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        calls: usize,
        names: &mut BTreeMap<String, String>,
    ) {
        if let Some((value, name)) = self.flows.constant(info, node) {
            names.insert(value, name);
            return;
        }
        let parameter = self.flows.read(info, node);
        let given = parameter.filter(|slot| is_parameter(self.analysis(), *slot));
        let inflows = given.and_then(|slot| self.flows.inflows.get(&slot));
        let Some(steps) = calls.checked_sub(1) else {
            return;
        };
        for inflow in inflows.into_iter().flatten() {
            if inflow.shorthand.is_none() {
                self.named_by(inflow.info, inflow.node, steps, names);
            }
        }
    }

    fn case(
        &self,
        made: &Made<'a>,
        outcomes: &mut HashMap<(u32, u32, u32), Option<Option<bool>>>,
    ) -> Case {
        // The first of them that is of one kind decides; one that is a
        // parameter that holds both is decided about where it is called.
        let mut decided = None;
        for inflow in &made.by {
            let range = inflow.node.text_range();
            let at = (inflow.info.file, range.start, range.end);
            let outcome = outcomes
                .entry(at)
                .or_insert_with(|| match self.outcome(inflow) {
                    Outcome::Moves => Some(Some(true)),
                    Outcome::Stays => Some(Some(false)),
                    Outcome::Both(_, slot) if is_parameter(self.analysis(), slot) => Some(None),
                    Outcome::Both(..) | Outcome::Refused(_) => None,
                });
            decided = match outcome {
                Some(Some(moves)) => Some(*moves),
                Some(None) => continue,
                None => None,
            };
            break;
        }
        let Some(moves) = decided else {
            return Case::unknown(made.tags.clone());
        };
        let constant = match made.slot {
            None => self.constant(made.info, made.node),
            Some(_) => None,
        };
        let filler = if moves { &self.rest } else { &self.default };
        let same = constant.is_some() && constant == *filler;
        let range = made.node.text_range();
        let at = (made.info.file, range.start, range.end);
        let filler = self.fillers.contains_key(&at);
        Case {
            tags: made.tags.clone(),
            new: (moves || same) && !filler,
            old: !moves || same,
            constant: constant.is_some(),
            filler,
        }
    }

    /// The kinds that a read of a field that is not the split one gets, when
    /// what is known of a field beside it leaves some of the writes out.
    fn of_tagged(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        field: Slot,
        seen: &mut BTreeSet<Slot>,
    ) -> Option<Kinds> {
        const NESTED: usize = 12;
        if !is_field(self.analysis(), field)
            || self.flows.counted.contains(&field)
            || self.flows.loose.contains(&field)
            || self.nested.get() > NESTED
        {
            return None;
        }
        let (base, root) = self.base(info, node)?;
        let (tag, values) = self.siblings(field).into_iter().find_map(|tag| {
            let subject = Subject::Member {
                base: base.clone(),
                root,
                field: tag,
            };
            let values = self.values_at(info, node, &subject, CALLS);
            (!values.is_any()).then_some((tag, values))
        })?;
        self.nested.set(self.nested.get() + 1);
        let mut found = NONE;
        let mut telling = false;
        let all = self.beside(field, tag);
        for made in all.iter().filter(|made| made.tags.meets(&values)) {
            let constant = match made.slot {
                None => self.constant(made.info, made.node),
                Some(_) => None,
            };
            match constant {
                Some(constant) => telling |= !self.says_none(&constant),
                None => {
                    found = found.with(match made.slot {
                        Some(slot) => self.origin_of_read(made.info, made.node, slot, seen),
                        None => self.of_other(made.node),
                    });
                }
            }
        }
        self.nested.set(self.nested.get() - 1);
        Some(match found == NONE && telling {
            true => STAYS,
            false => found,
        })
    }

    /// The expressions that make the value that `node` is, through variables,
    /// and the slot that each still reads.
    fn made(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        slot: Option<Slot>,
        steps: usize,
    ) -> Vec<(&'a FileInfo, SyntaxNode<'a>, Option<Slot>)> {
        let itself = vec![(info, node, slot)];
        let (Some(variable), Some(steps)) = (slot, steps.checked_sub(1)) else {
            return itself;
        };
        let is_variable = holder(self.analysis(), variable)
            .is_some_and(|(_, node)| node.kind() == SyntaxKind::LetPattern);
        let Some(inflows) = self.flows.inflows.get(&variable).filter(|_| {
            is_variable
                && !self.flows.counted.contains(&variable)
                && !self.flows.loose.contains(&variable)
        }) else {
            return itself;
        };
        inflows
            .iter()
            .flat_map(|inflow| {
                carried(inflow.node)
                    .into_iter()
                    .map(|node| (inflow.info, node))
            })
            .flat_map(|(info, node)| {
                let slot = self.flows.read(info, node);
                // `value = value * 10 + digit` is made of itself.
                match slot == Some(variable) {
                    true => vec![(info, node, slot)],
                    false => self.made(info, node, slot, steps),
                }
            })
            .collect()
    }

    /// What the tags say of the read `node` of the field, and that tag.
    pub(super) fn verdict(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
    ) -> Option<(bool, String)> {
        let (base, root) = self.base(info, node)?;
        self.tags.iter().find_map(|tag| {
            let subject = Subject::Member {
                base: base.clone(),
                root,
                field: tag.field,
            };
            let values = self.values_at(info, node, &subject, CALLS);
            if values.is_any() {
                return None;
            }
            let moves = tag.verdict(&values)?;
            Some((moves, format!("{} is {}", tag.name, tag.written(&values))))
        })
    }

    /// What the tag says that the value which the read `node` is of was asked
    /// for with: `self.expect(token.INT).value`. That is no proof, since
    /// another may have come.
    pub(super) fn asked(&self, info: &'a FileInfo, node: SyntaxNode<'a>) -> Option<(bool, String)> {
        let (info, call) = match self.base(info, node) {
            Some((base, root)) => self.declaration(&base, root)?,
            None => (info, child_nodes(node).next()?),
        };
        if !matches!(call.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
            return None;
        }
        let arguments = child_nodes(call).find(|child| child.kind() == SyntaxKind::ArgList)?;
        let named = |node: &SyntaxNode<'_>| {
            matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess)
        };
        let constants = child_nodes(arguments)
            .filter(named)
            .filter_map(|node| self.flows.constant(info, node))
            .collect::<Vec<_>>();
        let last = |name: &str| name.rsplit('.').next().map(str::to_owned);
        self.tags.iter().find_map(|tag| {
            // Only what the program compares with this tag is one of its.
            let mut own = constants.iter().filter(|(value, name)| {
                let known = tag.names.get(value);
                known.is_some_and(|known| last(known) == last(name))
            });
            let (Some((value, _)), None) = (own.next(), own.next()) else {
                return None;
            };
            let asked = Values::one(value.clone());
            let moves = tag.verdict(&asked)?;
            Some((
                moves,
                format!("{} is asked for as {}", tag.name, tag.written(&asked)),
            ))
        })
    }

    /// The tag that says that the field that a read takes has what was
    /// written, whatever wrote it.
    pub(super) fn proof(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        moves: bool,
    ) -> Option<&Tag> {
        let base = self.base(info, node);
        self.tags.iter().find(|tag| {
            let values = match &base {
                Some((base, root)) => {
                    let subject = Subject::Member {
                        base: base.clone(),
                        root: *root,
                        field: tag.field,
                    };
                    self.values_at(info, node, &subject, CALLS)
                }
                None => Values::any(),
            };
            let mut met = tag.cases.iter().filter(|case| case.tags.meets(&values));
            met.all(|case| if moves { case.new } else { case.old })
        })
    }

    /// What says, against a read decided as `moves` by how it is used alone,
    /// that a value written with the other field reaches it: a tag that may be,
    /// around the read, one written only with that field.
    pub(super) fn conflict(
        &self,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
        moves: bool,
    ) -> Option<String> {
        let (base, root) = self.base(info, node)?;
        // What the variable is declared with says it best.
        let declared = Subject::Member {
            base: base.clone(),
            root,
            field: self.field,
        };
        if let Some(beside) = self.declared_with(&declared) {
            let kinds = match beside {
                Beside::Known(_) => NONE,
                Beside::Node(info, value) => self.of_one(info, value),
                Beside::Slot(slot) => self.of_slot(slot),
            };
            let other = match moves {
                true => kinds.stays && !kinds.moves,
                false => kinds.moves,
            };
            return other.then(|| {
                format!("`{base}` is declared with a value of the kind that the other field holds")
            });
        }
        self.tags.iter().find_map(|tag| {
            let subject = Subject::Member {
                base: base.clone(),
                root,
                field: tag.field,
            };
            let values = self.values_at(info, node, &subject, CALLS);
            if values.is_any() {
                return None;
            }
            let met = tag.cases.iter().filter(|case| case.tags.meets(&values));
            let mut met = met.collect::<Vec<_>>();
            if met.iter().any(|case| !case.filler) {
                met.retain(|case| !case.filler);
            }
            let other = met.into_iter().find(|case| match moves {
                true => case.old && !case.new,
                false => case.new && !case.old,
            })?;
            Some(format!(
                "{} may be {} here, which is written with the other field",
                tag.name,
                tag.written(&other.tags)
            ))
        })
    }

    /// Which values of each tag the new field and the old one are for.
    pub(super) fn tag_table(&self, old: &str, new: &str) -> Value {
        let mut table = Map::new();
        for tag in &self.tags {
            let values = tag
                .cases
                .iter()
                .filter_map(|case| match &case.tags {
                    Values::Only(values) if !case.constant => Some(values.iter()),
                    _ => None,
                })
                .flatten()
                .collect::<BTreeSet<_>>();
            let mut fields: BTreeMap<&str, Vec<String>> = BTreeMap::new();
            for value in values {
                let one = Values::one(value.clone());
                let field = match tag.verdict(&one) {
                    Some(true) => new,
                    Some(false) => old,
                    None => "either",
                };
                fields.entry(field).or_default().push(tag.written(&one));
            }
            if fields.contains_key(new) || fields.contains_key(old) {
                table.insert(tag.name.clone(), json!(fields));
            }
        }
        Value::Object(table)
    }

    // --- All of it ---------------------------------------------------------

    /// Find the slots that hold only the kind that moves: those that nothing
    /// else goes into, and those that are used for nothing else.
    fn grow(&mut self) {
        loop {
            let size = self.kin.len();
            for slot in self.near() {
                let origin = self.origin(slot, &mut BTreeSet::new());
                // One that something else goes into is not of one kind,
                // whatever is done with it.
                if origin.stays {
                    continue;
                }
                let fits = origin == MOVES || {
                    self.steps.set(0);
                    let fate = self.slot_fate(slot, &Env::default(), &mut Vec::new());
                    let silent = fate.number.is_none() && fate.open.is_none();
                    // That one of the kind goes in does for the rest when
                    // nothing that is done with them says otherwise.
                    let given = origin.moves && !self.is_foreign(slot, &mut BTreeSet::new());
                    silent && (fate.kin.is_some() || given)
                };
                if fits {
                    self.kin.insert(slot);
                }
            }
            if self.kin.len() == size {
                return;
            }
        }
    }

    /// The slots that may be of the kind for what they have to do with those
    /// that are: they come after them, or are compared with them, or lead to
    /// them.
    fn near(&self) -> BTreeSet<Slot> {
        let moved = self.flows.reads.get(&self.field).into_iter().flatten();
        let mut origins = moved
            .filter(|(info, node)| self.decided.get(&at(info, *node)) == Some(&true))
            .filter_map(|(info, node)| self.flows.into(info, *node))
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        origins.extend(&self.kin);
        let after = spread::reach(&self.flows.edges, &origins, &|edge| edge.compared, None);
        let mut near = after.order.into_iter().collect::<BTreeSet<_>>();
        let before = self.flows.edges.iter();
        let before = before.filter(|edge| self.kin.contains(&edge.to));
        near.extend(before.map(|edge| edge.from));
        near.retain(|slot| {
            *slot != self.field
                && !self.kin.contains(slot)
                && !self.through.contains(slot)
                && !self.kept.contains(slot)
                && !(self.neutral)(*slot)
        });
        near
    }

    /// Work out every slot and every read that something is known of. Each
    /// tells more of the others, so it goes on until nothing new is found.
    fn solve(&mut self) {
        const ROUNDS: usize = 12;
        for _ in 0..ROUNDS {
            let before = (self.kin.len(), self.decided.clone());
            self.grow();
            self.settle();
            self.fillers = self.find_fillers();
            self.tags = self.find_tags();
            let reads = self.flows.reads.get(&self.field).into_iter().flatten();
            self.decided = reads
                .filter_map(|(info, node)| {
                    let moves = self
                        .chosen(info, *node)
                        .or_else(|| self.verdict(info, *node).map(|(moves, _)| moves))
                        .or_else(|| self.asked(info, *node).map(|(moves, _)| moves))?;
                    Some((at(info, *node), moves))
                })
                .collect();
            if before == (self.kin.len(), self.decided.clone()) {
                return;
            }
        }
    }
}

impl Case {
    /// Whether it says which kind some value of the tag goes with.
    fn tells(&self) -> bool {
        !self.constant && self.new != self.old && matches!(self.tags, Values::Only(_))
    }

    fn unknown(tags: Values) -> Self {
        Self {
            tags,
            new: false,
            old: false,
            constant: false,
            filler: false,
        }
    }
}

impl Tag {
    fn written(&self, values: &Values) -> String {
        const SHOWN: usize = 4;
        let (values, not) = match values {
            Values::Only(values) => (values, ""),
            Values::AllBut(values) => (values, "not "),
        };
        let name = |value: &String| {
            let name = self.names.get(value).unwrap_or(value);
            name.rsplit('.').next().unwrap_or(name).to_owned()
        };
        let names = values.iter().take(SHOWN).map(name).collect::<Vec<_>>();
        let more = match values.len().saturating_sub(SHOWN) {
            0 => String::new(),
            more => format!(" or {more} more"),
        };
        format!("{not}{}{more}", names.join(" or "))
    }

    /// The field for a read that is made with these values, when everything
    /// that is written with them went there.
    fn verdict(&self, values: &Values) -> Option<bool> {
        let met = self.cases.iter().filter(|case| case.tags.meets(values));
        let mut met = met.collect::<Vec<_>>();
        // A filler goes where there is nothing to write.
        if met.iter().any(|case| !case.filler) {
            met.retain(|case| !case.filler);
        }
        if met.is_empty() {
            return None;
        }
        match (
            met.iter().all(|case| case.new),
            met.iter().all(|case| case.old),
        ) {
            (true, false) => Some(true),
            (_, true) => Some(false),
            (false, false) => None,
        }
    }
}

fn at(info: &FileInfo, node: SyntaxNode<'_>) -> (u32, u32) {
    (info.file, node.text_range().start)
}

pub(super) fn short(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 40 {
        return text.chars().take(40).collect::<String>() + "…";
    }
    text
}
