//! `extract-function`: move statements, or one expression, of a function into
//! a new one (ADR-0099 named refactorings).
//!
//! The moved text stays as it is, so what it evaluates, and in which order,
//! does not change. What it takes from around it becomes the parameters, each
//! passed as the code uses it: semantic analysis recorded for every place
//! whether it is read, moved, lent or written. What the rest of the function
//! needs of it becomes the result.

use super::bodies::{
    Changes, Facts, LocalUse, Moved, Naming, Part, Selection, addressed, always_runs, around,
    body_of, destructor, gives_result, holder_of, is_comptime, is_function, is_mut, is_place,
    is_return, local_uses, receiver, slice, written_type,
};
use super::db::{code_follows, end_of_line, eol_of, extent_start, uses_tabs};
use super::fields::{Items, SHOWN_SITES, code, counted, file_changes, first_line, parse_type};
use super::inline::{ends_early, shape};
use super::introduce::{bound_names, line_indent, shadowing_binding};
use super::signature::functions_named;
use super::*;
use crate::edits::{Expectation, Introduced, Kept, Probe, Relocated};
use rue_compiler::unstable::{BodyType, PlaceAccess, ResolvedType};
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;

// --- What the moved code takes and gives ---------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Value,
    /// By value, and assigned to or lent `inout` in the moved code.
    Mutable,
    Borrow,
    Inout,
    Comptime,
}

impl Mode {
    fn written(self) -> &'static str {
        match self {
            Self::Value | Self::Mutable => "",
            Self::Borrow => "borrow ",
            Self::Inout => "inout ",
            Self::Comptime => "comptime ",
        }
    }
}

struct Parameter<'a> {
    name: &'a str,
    bound_at: u32,
    mode: Mode,
    ty: String,
}

/// The types the caller gives for what the tool cannot name.
struct GivenTypes(BTreeMap<String, String>);

impl GivenTypes {
    fn parse(arguments: &Map<String, Value>) -> Result<Self, Refusal> {
        let bad = || {
            Refusal::new(
                "bad-arguments",
                "types must give types by the local's name, and by `result`: {\"x\": \"T\"}",
            )
        };
        let mut types = BTreeMap::new();
        match arguments.get("types") {
            None => {}
            Some(Value::Object(given)) => {
                for (name, ty) in given {
                    let ty = ty.as_str().ok_or_else(bad)?.trim();
                    parse_type(&format!("types.{name}"), ty)?;
                    types.insert(name.clone(), ty.to_owned());
                }
            }
            Some(_) => return Err(bad()),
        }
        Ok(Self(types))
    }
}

/// The result of the new function.
enum Outcome<'a> {
    /// Nothing the rest of the function uses.
    Unit,
    /// The selection's own value: of its last expression, or what it returns.
    Value,
    /// A local the selection declares.
    Local(SyntaxToken<'a>),
}

struct Extraction<'a, 'i> {
    analysis: &'a Analysis,
    selection: Selection<'a>,
    tree: &'a SyntaxTree,
    facts: Facts,
    naming: Naming<'a, 'i>,
    given: GivenTypes,
    name: &'a str,
    /// Uses of locals in the whole function, by where each is bound.
    uses: BTreeMap<u32, Vec<LocalUse<'a>>>,
    parameters: Vec<Parameter<'a>>,
    /// Compile-time locals (`let O = std.option.Option(i64);`), which the new
    /// function declares for itself.
    carried: Vec<SyntaxNode<'a>>,
    behaviour: Vec<String>,
    undecided: Vec<Value>,
    /// Where `return` and `?` leave it.
    returns: Vec<u32>,
}

/// Where a `return`, `?`, `break` or `continue` leaves the selection.
struct Exits<'a> {
    returns: Vec<SyntaxNode<'a>>,
    loops: Vec<SyntaxNode<'a>>,
}

fn exits<'a>(selection: &Selection<'a>) -> Exits<'a> {
    let mut found = Exits {
        returns: Vec::new(),
        loops: Vec::new(),
    };
    for node in selection.descendants() {
        // A function written inside has its own.
        if around(node, is_function) != Some(selection.function) {
            continue;
        }
        let word = node.first_token().text();
        match node.kind() {
            SyntaxKind::Try => found.returns.push(node),
            SyntaxKind::Jump if matches!(word, "break" | "continue") => {
                let looped = around(node, |kind| {
                    matches!(kind, SyntaxKind::While | SyntaxKind::For | SyntaxKind::Loop)
                });
                if !looped.is_some_and(|looped| selection.holds(looped.text_range().start)) {
                    found.loops.push(node);
                }
            }
            SyntaxKind::Jump => found.returns.push(node),
            _ => {}
        }
    }
    found
}

/// Whether a `let` declares one name and takes nothing apart.
fn holder_is_plain(statement: SyntaxNode<'_>) -> bool {
    child_nodes(statement)
        .next()
        .is_some_and(|pattern| !child_nodes(pattern).any(|_| true))
}

fn is_unit(types: &[&BodyType]) -> bool {
    let unit = |ty: &&BodyType| matches!(&ty.ty, ResolvedType::Builtin(name) if &**name == "()");
    types.iter().all(unit)
}

impl<'a> Extraction<'a, '_> {
    fn text(&self) -> &'a str {
        self.selection.info.text()
    }

    fn shown(&self, node: SyntaxNode<'_>) -> Value {
        let (line, column) = self.selection.info.line_col(node.text_range().start);
        json!([line, column, first_line(code(node))])
    }

    /// Whether the selection runs `used` whenever it is run.
    fn always_moved(&self, used: &LocalUse<'_>) -> bool {
        always_runs(used.token.parent(), &self.selection.nodes)
            && self.returns.iter().all(|at| *at > used.start())
    }

    /// Whether some code after the selection, or before it in a loop around
    /// it, uses the local bound at `binder`.
    fn used_later(&self, bound_at: u32) -> bool {
        let (_, end) = self.selection.range();
        let looped = std::iter::successors(self.selection.nodes[0].parent(), |node| node.parent())
            .take_while(|node| !is_function(node.kind()))
            .filter(|node| {
                matches!(
                    node.kind(),
                    SyntaxKind::While | SyntaxKind::For | SyntaxKind::Loop
                )
            })
            .map(|node| node.text_range())
            .filter(|range| bound_at < range.start)
            .last();
        self.uses.get(&bound_at).into_iter().flatten().any(|used| {
            let at = used.start();
            !self.selection.holds(at)
                && (at >= end || looped.as_ref().is_some_and(|range| range.contains(&at)))
        })
    }

    /// What the selection, or with `within` false the code after it, does
    /// with the local bound at `bound_at`.
    fn accesses(&self, bound_at: u32, within: bool) -> BTreeSet<(PlaceAccess, bool)> {
        let mut found = BTreeSet::new();
        for used in self.uses.get(&bound_at).into_iter().flatten() {
            if self.selection.holds(used.start()) != within {
                continue;
            }
            found.extend(self.facts.accesses(used.start()));
            // Code that an instance leaves out is not recorded.
            let assigned = around(used.token.parent(), |kind| kind == SyntaxKind::Assign)
                .and_then(|assign| child_nodes(assign).next())
                .is_some_and(|place| place.text_range().start == used.start());
            if assigned {
                found.insert((PlaceAccess::Write, false));
            }
            let before = previous_token(self.tree, used.token);
            if before.is_some_and(|before| before.kind() == TokenKind::Inout) {
                found.insert((PlaceAccess::Inout, false));
            }
        }
        found
    }

    /// The types of the local bound at `binder`, where the compiler has any.
    fn types_of(&self, binder: SyntaxToken<'a>) -> Option<Vec<&BodyType>> {
        let uses = self.uses.get(&binder.text_range().start);
        let starts = uses.into_iter().flatten().map(LocalUse::start);
        let starts = starts.collect::<Vec<_>>();
        let declared = around(binder.parent(), |kind| kind == SyntaxKind::Let)
            .map(|statement| statement.text_range().start);
        self.facts.local(&starts, declared)
    }

    /// The type to write for `what`: the caller's, the one in `written`, or
    /// the compiler's. None, with a decision noted, when there is none.
    /// `value` is the expression it is the type of, where there is one.
    fn type_text(
        &mut self,
        what: &str,
        written: Option<SyntaxNode<'a>>,
        types: Option<Vec<ResolvedType>>,
        value: Option<SyntaxNode<'a>>,
    ) -> Option<String> {
        if let Some(given) = self.given.0.get(what) {
            return Some(given.clone());
        }
        // One that names a compile-time local cannot be in a signature.
        let local = |node: SyntaxNode<'a>| {
            local_uses(self.tree, &[node])
                .iter()
                .any(|used| holder_of(used.binder).is_none_or(|holder| !is_comptime(holder)))
        };
        if let Some(written) = written.filter(|written| !local(*written)) {
            return Some(code(written).to_owned());
        }
        let found = types
            .as_ref()
            .and_then(|types| self.naming.write(&types.iter().collect::<Vec<_>>()));
        // With one instance `T` and what it stands for look the same, but the
        // code may say which of them it is.
        let found = found.or_else(|| {
            let says = value.and_then(|value| self.says(value, 8))?;
            (!local(says)).then(|| code(says).to_owned())
        });
        if found.is_none() {
            let generic = self
                .facts
                .bodies
                .iter()
                .any(|body| !body.type_arguments.is_empty());
            let why = if generic {
                "the function is generic, and its instances do not say how this type is written"
            } else {
                "this type has no name in this file"
            };
            self.undecided.push(json!({"name": what, "reason": why}));
        }
        found
    }

    /// The type that the code around `value` writes for it.
    fn says(&self, value: SyntaxNode<'a>, steps: usize) -> Option<SyntaxNode<'a>> {
        let steps = steps.checked_sub(1)?;
        let mut inner = child_nodes(value);
        match value.kind() {
            SyntaxKind::Paren | SyntaxKind::Unary => self.says(inner.next()?, steps),
            SyntaxKind::Block => self.says(inner.last()?, steps),
            SyntaxKind::If => inner.skip(1).find_map(|branch| self.says(branch, steps)),
            // Both sides of one are of its type.
            SyntaxKind::Binary
                if direct_tokens(value).any(|token| {
                    matches!(token.text(), "+" | "-" | "*" | "/" | "%" | "&" | "|" | "^")
                }) =>
            {
                inner.find_map(|side| self.says(side, steps))
            }
            SyntaxKind::Path => {
                let used = *local_uses(self.tree, &[value]).first()?;
                let holder = holder_of(used.binder)?;
                let plain = holder.kind() == SyntaxKind::Param
                    || holder.kind() == SyntaxKind::Let && holder_is_plain(holder);
                if !plain || used.token.text() != code(value) {
                    return None;
                }
                written_type(holder).or_else(|| {
                    let given = (holder.kind() == SyntaxKind::Let)
                        .then(|| child_nodes(holder).last())
                        .flatten()?;
                    self.says(given, steps)
                })
            }
            // `self.f`: the field's own.
            SyntaxKind::FieldAccess => {
                let (of, name) = code(value).split_once('.')?;
                let owner = around(self.selection.function, |kind| {
                    matches!(kind, SyntaxKind::Struct | SyntaxKind::TypeLit)
                })
                .filter(|_| of.trim() == "self")?;
                let mut fields =
                    child_nodes(owner).filter(|child| child.kind() == SyntaxKind::Field);
                let field = fields.find(|field| {
                    let own = direct_tokens(*field).find(is_ident);
                    own.is_some_and(|own| own.text() == name.trim())
                })?;
                written_type(field)
            }
            _ => None,
        }
    }

    /// Make the parameter that the moved code's uses of `binder` need.
    fn take(&mut self, binder: SyntaxToken<'a>) -> Result<(), Refusal> {
        let bound_at = binder.text_range().start;
        let name = binder.text();
        if self
            .parameters
            .iter()
            .any(|known| known.bound_at == bound_at)
        {
            return Ok(());
        }
        let Some(holder) = holder_of(binder) else {
            return Ok(());
        };
        let outer = around(holder, is_function) != Some(self.selection.function);
        if outer {
            // A type function's parameter is in scope in all its methods.
            return Ok(());
        }
        let written = written_type(holder).filter(|_| {
            holder.kind() == SyntaxKind::Param
                || bound_names(holder).len() <= 1
                    && child_nodes(holder)
                        .next()
                        .is_some_and(|pattern| !child_nodes(pattern).any(|_| true))
        });
        if is_comptime(holder) {
            let ty = written.map_or("type", |written| code(written)).to_owned();
            self.parameters.push(Parameter {
                name,
                bound_at,
                mode: Mode::Comptime,
                ty,
            });
            if let Some(written) = written {
                self.take_names(written)?;
            }
            return Ok(());
        }
        let types = self.types_of(binder);
        let types = types.map(|types| types.into_iter().cloned().collect::<Vec<_>>());
        if types.is_none()
            && holder.kind() == SyntaxKind::Let
            && written.is_none()
            && !self.given.0.contains_key(name)
        {
            // The compiler keeps no value for it: it is a type or a module.
            if !self.carried.contains(&holder) {
                self.carried.push(holder);
                self.take_names(holder)?;
            }
            return Ok(());
        }
        let accesses = self.accesses(bound_at, true);
        let does = |wanted: PlaceAccess| accesses.iter().any(|(access, _)| *access == wanted);
        let changed = does(PlaceAccess::Write) || does(PlaceAccess::Inout);
        let moved = does(PlaceAccess::Move);
        let later = self.used_later(bound_at);
        if moved && later {
            let part = accesses.contains(&(PlaceAccess::Move, true));
            if part || changed {
                let why = if part {
                    "moves a part of it, and the rest is used afterwards"
                } else {
                    "moves it and may give it a new value, and it is used afterwards"
                };
                return Err(Refusal::new(
                    "needs-decision",
                    format!("the selection takes `{name}` from around it: it {why}, which no one parameter can say. Select more or less, or move that part out of the selection"),
                )
                .with(json!({"local": name, "uses": self.sites(bound_at)})));
            }
        }
        let scalar = types.as_ref().is_some_and(|types| {
            types
                .iter()
                .all(|ty| ty.is_copy && !matches!(ty.ty, ResolvedType::Array(..)))
        });
        let resolved = types
            .as_ref()
            .map(|types| types.iter().map(|ty| ty.ty.clone()).collect::<Vec<_>>());
        let given = (holder.kind() == SyntaxKind::Let && holder_is_plain(holder))
            .then(|| child_nodes(holder).last())
            .flatten();
        let ty = self
            .type_text(name, written, resolved, given)
            .unwrap_or_default();
        // Another instance may not be able to copy it.
        let generic = self.naming.mentions_parameter(&ty);
        let mode = match (moved, changed) {
            (true, true) => Mode::Mutable,
            (true, false) => Mode::Value,
            (false, true) => Mode::Inout,
            (false, false) if scalar && !generic => Mode::Value,
            // `let y = x;` moves it in an instance whose type has no copies.
            (false, false)
                if generic && !later && accesses.contains(&(PlaceAccess::Read, false)) =>
            {
                Mode::Value
            }
            (false, false) => Mode::Borrow,
        };
        if moved && let Some(drop) = types.as_deref().and_then(first_destructor) {
            let always = self.uses[&bound_at].iter().any(|used| {
                self.facts
                    .accesses(used.start())
                    .contains(&(PlaceAccess::Move, false))
                    && self.always_moved(used)
            });
            if !always {
                self.behaviour.push(format!(
                    "MAY CHANGE: what is left of `{name}` ({drop} has a destructor) where the selection does not move it, or not all of it, is dropped when `{}` returns, not at the end of its own block",
                    self.name
                ));
            }
        }
        self.parameters.push(Parameter {
            name,
            bound_at,
            mode,
            ty: ty.clone(),
        });
        if let Some(written) = written.filter(|written| code(*written) == ty) {
            self.take_names(written)?;
        }
        self.take_written(&ty)
    }

    /// Take the locals that `node` uses.
    fn take_names(&mut self, node: SyntaxNode<'a>) -> Result<(), Refusal> {
        for used in local_uses(self.tree, &[node]) {
            if used.token.kind() != TokenKind::SelfValue {
                self.take(used.binder)?;
            }
        }
        Ok(())
    }

    /// Take the function's comptime parameters that the type `ty` names.
    fn take_written(&mut self, ty: &str) -> Result<(), Refusal> {
        let parameters = child_nodes(self.selection.function).filter(|param| is_comptime(*param));
        let names = parameters.filter_map(|param| direct_tokens(param).find(is_ident));
        for name in names.collect::<Vec<_>>() {
            if super::bodies::has_word(ty, name.text()) {
                self.take(name)?;
            }
        }
        Ok(())
    }

    fn sites(&self, bound_at: u32) -> Vec<Value> {
        let uses = self.uses.get(&bound_at).into_iter().flatten();
        uses.filter(|used| self.selection.holds(used.start()))
            .take(SHOWN_SITES)
            .map(|used| {
                let (line, column) = self.selection.info.line_col(used.start());
                json!([line, column, self.selection.info.line_text(line, column)])
            })
            .collect()
    }

    /// The locals the selection's own statements declare.
    fn declared(&self) -> Vec<SyntaxToken<'a>> {
        self.selection
            .nodes
            .iter()
            .filter(|node| node.kind() == SyntaxKind::Let)
            .filter_map(|node| {
                child_nodes(*node).find(|child| child.kind() == SyntaxKind::LetPattern)
            })
            .flat_map(bound_names)
            .collect()
    }

    /// How `self` is passed, when the selection uses it.
    fn receiver(&self) -> Result<Option<&'static str>, Refusal> {
        let Some(declared) = receiver(self.selection.function) else {
            return Ok(None);
        };
        let bound_at = declared.text_range().start;
        let used = self.uses.get(&bound_at).into_iter().flatten();
        if !used.clone().any(|used| self.selection.holds(used.start())) {
            return Ok(None);
        }
        if self.selection.function.kind() == SyntaxKind::DropFn {
            return Err(Refusal::new(
                "not-supported",
                "the selection uses the `self` of a destructor, which only the destructor has",
            ));
        }
        let accesses = self.accesses(bound_at, true);
        let does = |wanted: PlaceAccess| accesses.iter().any(|(access, _)| *access == wanted);
        let moved = does(PlaceAccess::Move);
        let changed = does(PlaceAccess::Write) || does(PlaceAccess::Inout);
        if moved && (changed || self.used_later(bound_at)) {
            return Err(Refusal::new(
                "needs-decision",
                "the selection moves `self`, or a part of it, and it is also changed or used afterwards, which no one receiver can say. Select more or less",
            )
            .with(json!({"local": "self", "uses": self.sites(bound_at)})));
        }
        Ok(Some(match (moved, changed) {
            (true, _) => "self",
            (_, true) => "inout self",
            _ => "borrow self",
        }))
    }
}

fn first_destructor(types: &[BodyType]) -> Option<String> {
    destructor(&types.iter().collect::<Vec<_>>()).map(|name| format!("`{name}`"))
}

/// Why `node`, one expression, cannot be computed elsewhere, if so.
fn not_a_value(selection: &Selection<'_>, facts: &Facts) -> Option<&'static str> {
    let node = *selection
        .nodes
        .first()
        .filter(|_| selection.block.is_none())?;
    if !is_place(node) {
        return None;
    }
    let accesses = facts.accesses(node.text_range().start);
    let parent = node.parent()?;
    let target = parent.kind() == SyntaxKind::Assign && child_nodes(parent).next() == Some(node);
    let copy = facts
        .expression(node)
        .is_some_and(|types| types.iter().all(|ty| ty.is_copy));
    if target
        || accesses
            .iter()
            .any(|(access, _)| matches!(access, PlaceAccess::Inout | PlaceAccess::Write))
    {
        Some("it is a place that is written to")
    } else if !copy
        && !accesses
            .iter()
            .any(|(access, _)| *access == PlaceAccess::Move)
    {
        Some("it is a place that is only looked at, and its value cannot be copied")
    } else {
        None
    }
}

/// Intrinsics that need no `checked` block around them.
const PLAIN_INTRINSICS: &[&str] = &[
    "dbg",
    "intCast",
    "panic",
    "assert",
    "assert_eq",
    "assert_ne",
    "size_of",
    "align_of",
    "drop",
];

/// The `checked` around the selection, as it is written, when something in
/// the selection may need it.
fn checked_around<'a>(analysis: &Analysis, selection: &Selection<'a>) -> Option<&'a str> {
    let inside = around(selection.nodes[0].parent()?, |kind| {
        kind == SyntaxKind::PrefixedBlock || is_function(kind)
    })?;
    if inside.kind() != SyntaxKind::PrefixedBlock || inside.first_token().text() != "checked" {
        return None;
    }
    let (start, end) = selection.range();
    let items = Items::new(analysis);
    let calls_unchecked = analysis.sites.iter().any(|site| {
        site.file == selection.info.file
            && start <= site.start
            && site.start < end
            && matches!(&site.target, ResolvedUseTarget::Definition(id)
            if items.declaration(id).and_then(|one| items.node(one)).is_some_and(|node| {
                direct_tokens(node).any(|token| token.kind() == TokenKind::Unchecked)
            }))
    });
    let intrinsic = selection.descendants().into_iter().any(|node| {
        node.kind() == SyntaxKind::Intrinsic
            && !PLAIN_INTRINSICS.contains(
                &node
                    .tokens()
                    .map(|token| token.text().trim_start_matches('@'))
                    .find(|name| !name.is_empty())
                    .unwrap_or(""),
            )
    });
    if !calls_unchecked && !intrinsic {
        return None;
    }
    let block = child_nodes(inside).last()?.text_range().start;
    Some(slice(selection.info, (inside.text_range().start, block)).trim_end())
}

/// The function, method or test that `written` names.
pub(super) fn item_named<'a>(
    items: &Items<'a>,
    written: &str,
) -> Result<(&'a FileInfo, SyntaxNode<'a>), Refusal> {
    let analysis = items.analysis;
    let (module, name) = match written.rsplit_once(".rue::") {
        Some((module, name)) => (Some(format!("{module}.rue")), name),
        None => (None, written),
    };
    // `test "adds"` is as it is written.
    let name = &name.replace('"', "");
    if name.starts_with("test ") {
        let mut found = Vec::new();
        for info in analysis.files.iter().filter(|info| info.editable) {
            let named = module
                .as_ref()
                .is_none_or(|module| path_ends_with(&info.logical, module) || info.path == *module);
            let Some(tree) = info.tree().filter(|_| named) else {
                continue;
            };
            found.extend(
                child_nodes(tree.root())
                    .filter(|item| item.kind() == SyntaxKind::Test)
                    .filter(|item| enclosing_items(*item).last().is_some_and(|one| one == name))
                    .map(|item| (info, item)),
            );
        }
        return match found.as_slice() {
            [one] => Ok(*one),
            [] => Err(Refusal::new(
                "not-found",
                format!("no test is named `{name}`"),
            )),
            _ => Err(Refusal::new(
                "ambiguous",
                format!(
                    "{} tests are named `{name}`; write file.rue::{name}",
                    found.len()
                ),
            )),
        };
    }
    // `Stack.push`, where `Stack` is a function that returns a type.
    if let Some((owner, method)) = name.rsplit_once('.')
        && let Some(found) = built_method(analysis, module.as_deref(), owner, method)?
    {
        return Ok(found);
    }
    let declaration = functions_named(analysis, items, written)?[0];
    let info = declaration
        .location
        .and_then(|(file, ..)| analysis.file(file));
    info.zip(items.node(declaration))
        .ok_or_else(|| Refusal::new("no-declaration-site", format!("`{written}` has no text")))
}

/// The methods and fields called `member` of the types that the functions
/// called `owner` build.
pub(super) fn built_members<'a>(
    analysis: &'a Analysis,
    module: Option<&str>,
    owner: &str,
    member: &str,
) -> Vec<(&'a FileInfo, SyntaxNode<'a>)> {
    let named = |node: &SyntaxNode<'a>, name: &str| {
        direct_tokens(*node)
            .find(is_ident)
            .is_some_and(|token| token.text() == name)
    };
    let mut found = Vec::new();
    for info in analysis.files.iter().filter(|info| info.editable) {
        let here = module
            .is_none_or(|module| path_ends_with(&info.logical, module) || info.path == module);
        let Some(tree) = info.tree().filter(|_| here) else {
            continue;
        };
        let functions = child_nodes(tree.root())
            .filter(|node| node.kind() == SyntaxKind::Function && named(node, owner));
        let inner = functions.flat_map(super::introduce::descendants);
        found.extend(
            inner
                .filter(|node| matches!(node.kind(), SyntaxKind::Method | SyntaxKind::Field))
                .filter(|node| named(node, member))
                .map(|node| (info, node)),
        );
    }
    found
}

/// The method `method` of the type that the function `owner` builds.
pub(super) fn built_method<'a>(
    analysis: &'a Analysis,
    module: Option<&str>,
    owner: &str,
    method: &str,
) -> Result<Option<(&'a FileInfo, SyntaxNode<'a>)>, Refusal> {
    let mut found = built_members(analysis, module, owner, method);
    found.retain(|(_, node)| node.kind() == SyntaxKind::Method);
    if found.len() > 1 {
        return Err(Refusal::new(
            "ambiguous",
            format!(
                "{} methods are named `{owner}.{method}`; write file.rue::{owner}.{method}, or name the function and give lines",
                found.len()
            ),
        ));
    }
    Ok(found.pop())
}

pub(crate) fn extract_function_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "in")?;
    let name = string_arg(arguments, "name")?;
    let part = Part::parse(arguments)?;
    let given = GivenTypes::parse(arguments)?;
    let public = arguments.get("pub") == Some(&json!(true));
    if !valid_identifier(name) {
        return Err(Refusal::new(
            "bad-arguments",
            format!("`{name}` is not a function name"),
        ));
    }
    if written.contains(['*', '?']) && !written.contains("test ") {
        return Err(Refusal::new(
            "bad-arguments",
            "in names one function, method or test",
        ));
    }
    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let (info, item) = item_named(&items, written)?;
        let selection = Selection::find(info, item, &part)?;
        let function = selection.function;
        let tree = info.tree().expect("selected in");
        let facts = Facts::of(program, analysis, info, function)?;
        if facts.is_empty() {
            return Err(Refusal::new(
                "not-analysed",
                format!(
                    "the compiler did not check `{written}`, since no root reaches it or the program has errors, so the types of its locals and what is moved are not known; call it from main or a test first, or use edit"
                ),
            ));
        }
        if let Some(why) = not_a_value(&selection, &facts) {
            return Err(Refusal::new(
                "not-a-value",
                format!(
                    "`{}` cannot be computed by a function: {why}. Select the expression or statement around it",
                    first_line(code(selection.nodes[0]))
                ),
            ));
        }

        let leaving = exits(&selection);
        let last = *selection.nodes.last().expect("not empty");
        let ends_block = selection
            .block
            .is_none_or(|block| child_nodes(block).last() == Some(last));
        let at_end = ends_block && gives_result(selection.block.unwrap_or(last));
        let returns = is_return(last);
        let mut uses: BTreeMap<u32, Vec<LocalUse<'_>>> = BTreeMap::new();
        let body = body_of(function).expect("has one");
        for used in local_uses(tree, &[body]) {
            uses.entry(used.bound_at()).or_default().push(used);
        }
        let naming = Naming::new(&items, info, function, &facts);
        let extraction = Extraction {
            analysis,
            selection,
            tree,
            facts,
            naming,
            given,
            name,
            uses,
            parameters: Vec::new(),
            carried: Vec::new(),
            behaviour: Vec::new(),
            undecided: Vec::new(),
            returns: leaving
                .returns
                .iter()
                .map(|node| node.text_range().start)
                .collect(),
        };
        let leaves = if !leaving.loops.is_empty() {
            Some((&leaving.loops, "`break` or `continue` of a loop outside it"))
        } else if !leaving.returns.is_empty()
            && (!(at_end || returns) || function.kind() == SyntaxKind::Test)
        {
            Some((&leaving.returns, "`return` or `?`"))
        } else {
            None
        };
        if let Some((sites, what)) = leaves {
            return Err(Refusal::new(
                "leaves-function",
                format!("the selection has {} that would leave `{name}` instead of `{written}`: a {what}. Select up to the end of the function, or leave that part out", counted(sites.len(), "place")),
            )
            .with(json!({"count": sites.len(), "sites": sites.iter().take(SHOWN_SITES).map(|node| extraction.shown(*node)).collect::<Vec<_>>()})));
        }
        extraction
            .finish(program, arguments, public, at_end, returns)
            .map(|mut result| {
                result["time"] = timing.value(analysis);
                result
            })
    })
}

impl<'a> Extraction<'a, '_> {
    /// What the rest of the function uses of the selection.
    fn outcome(&self, at_end: bool, returns: bool) -> Result<Outcome<'a>, Refusal> {
        let last = *self.selection.nodes.last().expect("not empty");
        let mut later = self.declared();
        later.retain(|binder| {
            let uses = self.uses.get(&binder.text_range().start);
            uses.into_iter()
                .flatten()
                .any(|used| !self.selection.holds(used.start()))
        });
        match later.as_slice() {
            [] => {}
            [one] => return Ok(Outcome::Local(*one)),
            several => {
                let names = several.iter().map(|name| name.text()).collect::<Vec<_>>();
                return Err(Refusal::new(
                    "several-results",
                    format!("the code after the selection uses {} locals it declares: {}. A function gives one value: select fewer statements, or declare one of them outside the selection", names.len(), names.iter().take(SHOWN_SITES).map(|name| format!("`{name}`")).collect::<Vec<_>>().join(", ")),
                )
                .with(json!({"locals": names.iter().take(SHOWN_SITES).collect::<Vec<_>>()})));
            }
        }
        let statement = matches!(
            last.kind(),
            SyntaxKind::Let | SyntaxKind::Assign | SyntaxKind::ExprStatement
        );
        let whole = self
            .selection
            .block
            .is_none_or(|block| child_nodes(block).last() == Some(last));
        Ok(
            if returns || (at_end && !statement) || (whole && !statement) {
                Outcome::Value
            } else {
                Outcome::Unit
            },
        )
    }

    /// Say which locals of the selection are dropped earlier.
    fn note_drops(&mut self, result: Option<SyntaxToken<'a>>) {
        let last = *self.selection.nodes.last().expect("not empty");
        let Some(block) = self.selection.block else {
            return;
        };
        if child_nodes(block).last() == Some(last) {
            return;
        }
        let mut dropped = Vec::new();
        for binder in self.declared() {
            let bound_at = binder.text_range().start;
            if result.is_some_and(|result| result.text_range().start == bound_at) {
                continue;
            }
            let Some(drop) = self.types_of(binder).and_then(|types| destructor(&types)) else {
                continue;
            };
            let moved = self.uses.get(&bound_at).into_iter().flatten().any(|used| {
                self.facts
                    .accesses(used.start())
                    .contains(&(PlaceAccess::Move, false))
                    && self.always_moved(used)
            });
            if !moved {
                dropped.push(format!("`{}` (`{drop}`)", binder.text()));
            }
        }
        if !dropped.is_empty() {
            let count = dropped.len();
            dropped.truncate(SHOWN_SITES);
            self.behaviour.push(format!(
                "MAY CHANGE: {} with a destructor, {}, {} dropped when `{}` returns, not at the end of the block {} declared in",
                counted(count, "local"),
                dropped.join(", "),
                if count == 1 { "is" } else { "are" },
                self.name,
                if count == 1 { "it was" } else { "they were" },
            ));
        }
    }

    fn finish(
        mut self,
        program: &mut Program,
        arguments: &Map<String, Value>,
        public: bool,
        at_end: bool,
        returns: bool,
    ) -> ToolResult {
        let (name, info, function) = (self.name, self.selection.info, self.selection.function);
        let text = self.text();
        let last = *self.selection.nodes.last().expect("not empty");
        let outcome = self.outcome(at_end, returns)?;
        let receiver = self.receiver()?;
        for node in &self.selection.nodes {
            for at in addressed(*node) {
                let own = self.uses.iter().any(|(bound_at, uses)| {
                    self.selection.holds(*bound_at) && uses.iter().any(|used| used.start() == at)
                });
                // A pointer to what is gone when the function returns.
                if !own || !matches!(outcome, Outcome::Unit) {
                    let (line, column) = info.line_col(at);
                    return Err(Refusal::new(
                        "not-supported",
                        format!("the selection takes the address of a local, which would be another one's in `{name}` or gone when it returns; leave that out of the selection"),
                    )
                    .with(json!([[line, column, info.line_text(line, column)]])));
                }
            }
        }

        // What it takes.
        for used in local_uses(self.tree, &self.selection.nodes) {
            if used.token.kind() != TokenKind::SelfValue && !self.selection.holds(used.bound_at()) {
                self.take(used.binder)?;
            }
        }
        // What it gives.
        let declared_result = written_type(function);
        let (result, types) = match &outcome {
            Outcome::Unit => (None, None),
            Outcome::Value if at_end || returns => {
                let accessor = declared_result.is_some_and(|ty| {
                    previous_token(self.tree, ty.first_token()).is_some_and(|token| {
                        matches!(token.kind(), TokenKind::Borrow | TokenKind::Inout)
                    })
                });
                if accessor {
                    return Err(Refusal::new(
                        "not-supported",
                        "the selection gives the place that an accessor (`-> borrow T`) gives, which only the accessor can",
                    ));
                }
                (declared_result, declared_result.and(self.facts.result()))
            }
            Outcome::Value => (None, self.facts.expression(last)),
            Outcome::Local(binder) => {
                let statement = around(binder.parent(), |kind| kind == SyntaxKind::Let);
                let plain = statement.filter(|node| {
                    child_nodes(*node)
                        .next()
                        .is_some_and(|pattern| !child_nodes(pattern).any(|_| true))
                });
                let types = self.types_of(*binder);
                if types.is_none() && !self.given.0.contains_key("result") {
                    return Err(Refusal::new(
                        "not-supported",
                        format!(
                            "the code after the selection uses `{}`, a type or module that the selection declares and no function can give; leave its `let` out of the selection",
                            binder.text()
                        ),
                    ));
                }
                (plain.and_then(written_type), types)
            }
        };
        let unit = matches!(outcome, Outcome::Unit)
            || types.as_ref().is_some_and(|types| is_unit(types))
            || (matches!(outcome, Outcome::Value)
                && (at_end || returns)
                && declared_result.is_none());
        let types = types.map(|types| types.iter().map(|ty| ty.ty.clone()).collect());
        let result = if unit {
            None
        } else {
            let value = match &outcome {
                Outcome::Local(binder) => around(binder.parent(), |kind| kind == SyntaxKind::Let)
                    .filter(|statement| holder_is_plain(*statement))
                    .and_then(|statement| child_nodes(statement).last()),
                _ => Some(last),
            };
            self.type_text("result", result, types, value)
        };
        if let Some(result) = result.clone() {
            if let Some(declared) = declared_result.filter(|declared| code(*declared) == result) {
                self.take_names(declared)?;
            }
            self.take_written(&result)?;
        }
        if !self.undecided.is_empty() {
            let count = self.undecided.len();
            let names = self.undecided.iter().filter_map(|one| one["name"].as_str());
            let example = names
                .take(3)
                .map(|name| format!("\"{name}\": \"<type>\""))
                .collect::<Vec<_>>()
                .join(", ");
            self.undecided.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!("{} cannot be written by the tool; give {} with types: {{{example}}}; nothing was written", counted(count, "type"), if count == 1 { "it" } else { "them" }),
            )
            .with(json!({"count": count, "types": self.undecided})));
        }
        self.note_drops(match &outcome {
            Outcome::Local(binder) => Some(*binder),
            _ => None,
        });

        // Where it goes: beside the method whose `self`, `Self` or type
        // parameters it uses, else after the whole declaration.
        let says_self = |node: &SyntaxNode<'_>| {
            node.tokens()
                .any(|token| token.kind() == TokenKind::SelfType)
        };
        let outer = |node: &SyntaxNode<'a>| {
            local_uses(self.tree, &[*node]).iter().any(|used| {
                let holder = holder_of(used.binder);
                holder.is_some_and(|holder| {
                    is_comptime(holder) && around(holder, is_function) != Some(function)
                })
            })
        };
        let self_type = self
            .selection
            .nodes
            .iter()
            .chain(&self.carried)
            .any(|node| says_self(node) || outer(node))
            || self
                .parameters
                .iter()
                .map(|one| &one.ty)
                .chain(&result)
                .any(|ty| {
                    super::bodies::has_word(ty, "Self") || self.naming.mentions_outer(ty, function)
                });
        let sibling = function.kind() == SyntaxKind::Method && (receiver.is_some() || self_type);
        let owner = around(function, |kind| {
            matches!(
                kind,
                SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::TypeLit
            )
        })
        .filter(|_| sibling);
        if self_type && !sibling {
            return Err(Refusal::new(
                "not-supported",
                "the selection names `Self` outside a method",
            ));
        }
        let item = if sibling {
            function
        } else {
            std::iter::successors(Some(function), |node| node.parent())
                .take_while(|node| node.kind() != SyntaxKind::Root)
                .last()
                .expect("itself")
        };
        self.check_name(owner)?;
        if sibling && public {
            return Err(Refusal::new(
                "bad-arguments",
                format!(
                    "`{name}` becomes a method, since the selection uses `self`, `Self` or the type's parameters, and a method has no visibility of its own; leave pub out"
                ),
            ));
        }

        // The new function.
        let eol = eol_of(text);
        let indent = line_indent(text, item.text_range().start);
        let step = if uses_tabs(text) { "\t" } else { "    " };
        self.parameters
            .sort_by_key(|one| (one.mode != Mode::Comptime, one.bound_at));
        let parameters = receiver
            .map(str::to_owned)
            .into_iter()
            .chain(
                self.parameters
                    .iter()
                    .map(|one| format!("{}{}: {}", one.mode.written(), one.name, one.ty)),
            )
            .collect::<Vec<_>>()
            .join(", ");
        let arguments_text = self
            .parameters
            .iter()
            .map(|one| match one.mode {
                Mode::Borrow | Mode::Inout => format!("{}{}", one.mode.written(), one.name),
                _ => one.name.to_owned(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        let signature = format!(
            "{}fn {name}({parameters}){}",
            if public { "pub " } else { "" },
            result
                .as_ref()
                .map(|ty| format!(" -> {ty}"))
                .unwrap_or_default(),
        );
        let at = if code_follows(text, item.text_range().end) {
            item.text_range().end
        } else {
            end_of_line(text, item.text_range().end) as u32
        };
        let mut moved = Moved {
            text: format!("{eol}{eol}{indent}{signature} {{{eol}"),
            ..Moved::default()
        };
        let mut inner = format!("{indent}{step}");
        for one in self
            .parameters
            .iter()
            .filter(|one| one.mode == Mode::Mutable)
        {
            moved
                .text
                .push_str(&format!("{inner}let mut {0} = {0};{eol}", one.name));
        }
        let checked = checked_around(self.analysis, &self.selection);
        if let Some(checked) = checked {
            moved.text.push_str(&format!("{inner}{checked} {{{eol}"));
            inner.push_str(step);
        }
        let mut carried = self.carried.clone();
        carried.sort_by_key(|node| node.text_range().start);
        for node in &carried {
            let range = node.text_range();
            let mut copy = Moved::default();
            copy.add(text, (range.start, range.end), &inner, &Changes::new());
            moved.text.push_str(&format!("{inner}{}{eol}", copy.text));
        }
        moved.text.push_str(&inner);
        let (replaced, tail) = self.replaced(&outcome);
        match tail {
            // `let x = value;` gives the value itself.
            Some((before, value)) => {
                if let Some(before) = before {
                    moved.add(text, before, &inner, &Changes::new());
                    moved.text.push_str(&format!("{eol}{inner}"));
                }
                let whole = (last.kind() == SyntaxKind::Let)
                    .then(|| child_nodes(last).last())
                    .flatten()
                    .unwrap_or(last);
                let parens = ends_early(slice(info, value), shape(whole));
                moved.text.push_str(if parens { "(" } else { "" });
                moved.add(text, value, &inner, &Changes::new());
                moved.text.push_str(if parens { ")" } else { "" });
            }
            None => {
                let parens = self.selection.block.is_none()
                    && ends_early(slice(info, replaced), shape(last));
                moved.text.push_str(if parens { "(" } else { "" });
                moved.add(text, replaced, &inner, &Changes::new());
                moved.text.push_str(if parens { ")" } else { "" });
                if let Outcome::Local(binder) = &outcome {
                    moved
                        .text
                        .push_str(&format!("{eol}{inner}{}", binder.text()));
                }
            }
        }
        if checked.is_some() {
            moved.text.push_str(&format!("{eol}{indent}{step}}}"));
        }
        moved.text.push_str(&format!("{eol}{indent}}}"));
        if at == text.len() as u32 || code_follows(text, at) {
            moved.text.push_str(eol);
        }

        // The call.
        let callee = match (&receiver, sibling) {
            (Some(_), _) => format!("self.{name}"),
            (None, true) => format!("Self.{name}"),
            (None, false) => name.to_owned(),
        };
        let call = format!("{callee}({arguments_text})");
        let value = !matches!(
            last.kind(),
            SyntaxKind::Let | SyntaxKind::Assign | SyntaxKind::ExprStatement
        );
        let ends = self
            .selection
            .block
            .is_none_or(|block| child_nodes(block).last() == Some(last));
        let new = match &outcome {
            Outcome::Local(binder) => {
                let after = self.accesses(binder.text_range().start, false);
                let mutable = is_mut(self.tree, *binder)
                    && after.iter().any(|(access, _)| {
                        matches!(access, PlaceAccess::Write | PlaceAccess::Inout)
                    });
                format!(
                    "let {}{} = {call};",
                    if mutable { "mut " } else { "" },
                    binder.text()
                )
            }
            _ if returns && !at_end => format!("return {call};"),
            _ if value && ends => call.clone(),
            _ if returns && result.is_some() => call.clone(),
            _ => format!("{call};"),
        };

        // Names that now mean a parameter or the new `let`.
        let mut others = self
            .uses
            .iter()
            .filter(|(bound_at, _)| {
                !self.selection.holds(**bound_at)
                    || matches!(&outcome, Outcome::Local(binder) if binder.text_range().start == **bound_at)
            })
            .flat_map(|(_, uses)| uses)
            .map(|used| (used.start(), used.token.text_range().end))
            .collect::<Vec<_>>();
        if let Outcome::Local(binder) = &outcome {
            others.push((binder.text_range().start, binder.text_range().end));
        }
        moved.without(&others);

        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let file = info.file;
        let path = std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone());
        edits.entry(file).or_default().extend([
            TextEdit {
                start: replaced.0,
                end: replaced.1,
                text: new.clone(),
            },
            TextEdit {
                start: at,
                end: at,
                text: moved.text,
            },
        ]);
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.clean = true;
        options.kept = vec![Kept {
            file,
            from: replaced.0,
            len: 0,
            edit_start: replaced.0,
            offset: 0,
        }];
        options.relocated = moved
            .pieces
            .into_iter()
            .map(|(from, len, offset)| Relocated {
                file,
                from,
                len,
                path: path.clone(),
                edit_start: at,
                offset,
            })
            .collect();
        options.introduced = vec![Introduced {
            name: name.to_owned(),
            scope: vec![(file, 0, text.len() as u32)],
            member: sibling,
        }];
        let literal = owner.filter(|owner| owner.kind() == SyntaxKind::TypeLit);
        let type_name = owner
            .filter(|_| literal.is_none())
            .and_then(|owner| direct_tokens(owner).find(is_ident))
            .map(|name| name.text());
        let handle = match type_name {
            Some(owner) => format!("{owner}.{name}"),
            None => name.to_owned(),
        };
        // What a type function builds has no declarations of its own.
        if literal.is_none() {
            let module: Arc<str> = Arc::from(info.logical.as_str());
            options.touched.push((
                module.clone(),
                type_name.map(str::to_owned),
                name.to_owned(),
                handle.clone(),
            ));
            let kind = match (sibling, receiver) {
                (false, _) => "function",
                (true, Some(_)) => "method",
                (true, None) => "associated-function",
            };
            let found = new.find(&call).unwrap_or(0) + callee.len() - name.len();
            options.probes.push(Probe {
                file,
                edit_start: replaced.0,
                offset: found as u32,
                len: name.len() as u32,
                label: name.to_owned(),
                expect: Some(Expectation {
                    target: ResolvedUseTarget::Definition(ResolvedDefinitionId {
                        module,
                        kind,
                        owner: type_name.map(Arc::from),
                        name: Arc::from(name),
                    }),
                    required: false,
                }),
            });
        }
        let changes = file_changes(self.analysis, edits);
        let outcome = crate::edits::check_and_apply(program, self.analysis, changes, options)?;
        let may_change = !self.behaviour.is_empty();
        self.behaviour.insert(
            0,
            "the same code runs in the same order, in the new function".to_owned(),
        );
        let mut result = json!({
            "function": handle,
            "signature": first_line_of(&signature),
            "call": first_line_of(&new),
            "behaviour": self.behaviour,
            "behaviourMayChange": may_change,
        });
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        Ok(result)
    }

    /// The text the call replaces, comments of the statements included, and
    /// for a selection that ends in `let x = value;` for the result what is
    /// before that statement and the value.
    #[allow(clippy::type_complexity)]
    fn replaced(
        &self,
        outcome: &Outcome<'a>,
    ) -> ((u32, u32), Option<(Option<(u32, u32)>, (u32, u32))>) {
        let text = self.text();
        let (mut start, mut end) = self.selection.range();
        if self.selection.block.is_none() {
            return ((start, end), None);
        }
        let first = self.selection.nodes[0];
        start = extent_start(first).min(start);
        if !code_follows(text, end) {
            end = end_of_line(text, end) as u32;
        }
        let last = *self.selection.nodes.last().expect("not empty");
        let Outcome::Local(binder) = outcome else {
            return ((start, end), None);
        };
        let value = child_nodes(last).last().filter(|value| {
            // With nothing but the name and perhaps its type in front, and
            // no comment to lose.
            let range = value.text_range();
            let statement = last.text_range();
            last.kind() == SyntaxKind::Let
                && around(binder.parent(), |kind| kind == SyntaxKind::Let) == Some(last)
                && child_nodes(last)
                    .next()
                    .is_some_and(|pattern| !child_nodes(pattern).any(|_| true))
                && !text[statement.start as usize..range.start as usize].contains("//")
                && !text[range.end as usize..end as usize].contains("//")
                && extent_start(last) == statement.start
        });
        let tail = value.map(|value| {
            let range = value.text_range();
            let nodes = &self.selection.nodes;
            let before = nodes.len().checked_sub(2).map(|index| {
                let to = last.text_range().start;
                let kept = text[start as usize..to as usize].trim_end().len() as u32;
                let _ = index;
                (start, start + kept)
            });
            (before, (range.start, range.end))
        });
        ((start, end), tail)
    }

    /// Refuse a name that something else has where the function goes or where
    /// it is called.
    fn check_name(&self, owner: Option<SyntaxNode<'a>>) -> Result<(), Refusal> {
        let name = self.name;
        let info = self.selection.info;
        let taken = |what: String| {
            Err(Refusal::new(
                "name-taken",
                format!("{what}; choose another name"),
            ))
        };
        if let Some(owner) = owner {
            let member = child_nodes(owner)
                .filter(|child| {
                    matches!(
                        child.kind(),
                        SyntaxKind::Method | SyntaxKind::Field | SyntaxKind::Variant
                    )
                })
                .find(|child| {
                    direct_tokens(*child)
                        .find(is_ident)
                        .is_some_and(|token| token.text() == name)
                });
            return match member {
                Some(member) => taken(format!(
                    "the type already has `{name}`, on line {}",
                    info.line_col(member.text_range().start).0
                )),
                None => Ok(()),
            };
        }
        if let Some(declared) = self.naming.items.get(&info.logical, name) {
            let line = declared
                .location
                .map(|(_, start, _)| info.line_col(start).0);
            return taken(format!(
                "{} already declares `{name}`, on line {}",
                info.path,
                line.unwrap_or_default()
            ));
        }
        let (start, _) = self.selection.range();
        if let Some((at, _)) = shadowing_binding(self.tree, start, name) {
            return taken(format!(
                "`{name}` is a local of the function, declared on line {}",
                info.line_col(at).0
            ));
        }
        Ok(())
    }
}

/// `text` with at most 300 characters.
fn first_line_of(text: &str) -> String {
    if text.chars().count() <= 300 {
        return text.to_owned();
    }
    text.chars().take(300).collect::<String>() + ".."
}
