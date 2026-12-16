//! `change-signature`: change the parameters of functions and the arguments
//! of every call of them (ADR-0099 named refactorings).
//!
//! One call may name many functions, by a list or a glob over handles; they
//! are changed together, from one analysis and with one check. The calls are
//! the ones the compiler resolved to a function, under whatever name they
//! reach it. A call in code the compiler did not resolve is found by
//! following its written path through the modules' own declarations, and is
//! changed only when the caller asks (`unverified`).
//!
//! Calls nest (`f(f(1))`), so each list is rendered whole from the inside
//! out, with a record of where every piece of source text it keeps went: the
//! check compares what the moved names mean before and after.

use super::db::{comments_before, extent_start};
use super::fields::{
    Default, Home, Items, Localised, SHOWN_SITES, Written, code, counted, diagnostics_of,
    file_changes, label, listed, only_a_value, parse_sites, parse_type, path_of, policy_argument,
    type_in,
};
use super::introduce::{descendants, first_on_line, shadowing_binding};
use super::list_text::{Element, List, comma_after, line_end};
use super::owned::{Owned, discarded};
use super::paths::item_glob;
use super::*;
use crate::edits::{Expectation, Introduced, Kept, Probe};
use rue_compiler::unstable::{ResolvedDeclaration, ResolvedTypeSlot};
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;
use std::collections::btree_map::Entry;

/// Functions listed in a result before the rest are counted.
const SHOWN_FUNCTIONS: usize = 10;

// --- What to change --------------------------------------------------------------

/// One entry of `changes`.
struct Change {
    names: Vec<String>,
    params: Vec<NewParam>,
    added: Vec<Added>,
    remove: BTreeSet<String>,
}

/// One entry of a new parameter list: an existing parameter kept by name, or
/// the added one at this position of [`Change::added`].
#[derive(Clone)]
enum NewParam {
    Keep(String),
    Add(usize),
}

/// A parameter to add, and what each call passes for it.
struct Added {
    name: String,
    /// `borrow`, `inout` or empty: written before the name where the
    /// parameter is declared, and before the argument at a call.
    mode: &'static str,
    ty: String,
    default: String,
    sites: Vec<(SiteSelector, Written)>,
}

impl Added {
    fn parse(what: &str, entry: &Map<String, Value>) -> Result<Self, Refusal> {
        let bad = |message: String| Refusal::new("bad-arguments", format!("{what}: {message}"));
        let text = |key: &str| entry.get(key).and_then(Value::as_str);
        let (Some(name), Some(ty), Some(default)) = (text("name"), text("type"), text("default"))
        else {
            return Err(bad(
                "an added parameter needs name, type and default".to_owned()
            ));
        };
        if !valid_identifier(name) {
            return Err(bad(format!(
                "`{name}` is not a parameter name; borrow and inout go in mode"
            )));
        }
        let mode = match text("mode") {
            None => "",
            Some("borrow") => "borrow",
            Some("inout") => "inout",
            Some(other) => {
                return Err(bad(format!(
                    "mode must be \"borrow\" or \"inout\", not `{other}`"
                )));
            }
        };
        let ty = ty.trim();
        parse_type(&format!("{what}.type"), ty)?;
        let sites = parse_sites(&format!("{what}.sites"), entry.get("sites"))?;
        let value = Written::parse(&format!("{what}.default"), default)?;
        if mode == "inout" {
            for value in sites.iter().map(|(_, value)| value).chain([&value]) {
                let place = value.node().is_some_and(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::Path | SyntaxKind::FieldAccess | SyntaxKind::Index
                    )
                });
                if !place {
                    return Err(bad(format!(
                        "an inout argument must be a variable, a field or an element, not `{}`",
                        value.text
                    )));
                }
            }
        }
        Ok(Self {
            name: name.to_owned(),
            mode,
            ty: ty.to_owned(),
            default: value.text,
            sites,
        })
    }

    /// `text` as the parameter or an argument for it is written.
    fn marked(&self, text: &str) -> String {
        match self.mode {
            "" => text.to_owned(),
            mode => format!("{mode} {text}"),
        }
    }
}

impl Change {
    fn parse(index: usize, change: &Value) -> Result<Self, Refusal> {
        let bad =
            |message: &str| Refusal::new("bad-arguments", format!("changes[{index}] {message}"));
        let names = match change.get("name") {
            Some(Value::String(name)) => vec![name.clone()],
            Some(Value::Array(names)) => names
                .iter()
                .map(|name| name.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .filter(|names| !names.is_empty())
                .ok_or_else(|| bad("name must list at least one function"))?,
            _ => return Err(bad("needs a name, or a list of names")),
        };
        for name in &names {
            item_glob(name, "name functions in them", "f")?;
        }
        let mut params = Vec::new();
        let mut added = Vec::new();
        let mut seen = BTreeSet::new();
        for (position, entry) in change
            .get("params")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("params must be an array"))?
            .iter()
            .enumerate()
        {
            let name = match entry {
                Value::String(name) => {
                    params.push(NewParam::Keep(name.clone()));
                    name
                }
                Value::Object(entry) => {
                    let what = format!("changes[{index}].params[{position}]");
                    added.push(Added::parse(&what, entry)?);
                    params.push(NewParam::Add(added.len() - 1));
                    &added[added.len() - 1].name
                }
                _ => {
                    return Err(bad(
                        "params entries are a parameter's name or {name, type, default}",
                    ));
                }
            };
            if !seen.insert(name.clone()) {
                return Err(Refusal::new(
                    "duplicate-parameter",
                    format!("`{name}` is listed twice"),
                ));
            }
        }
        let remove = change
            .get("remove")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect::<BTreeSet<_>>();
        if let Some(both) = params.iter().find_map(|entry| match entry {
            NewParam::Keep(name) if remove.contains(name) => Some(name),
            _ => None,
        }) {
            return Err(bad(&format!("both keeps and removes `{both}`")));
        }
        Ok(Self {
            names,
            params,
            added,
            remove,
        })
    }
}

/// An entry of a target's new parameter list: the old parameter at an index,
/// or the added one at an index.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Slot {
    Old(usize),
    New(usize),
}

/// A function to change.
struct Target<'a> {
    declaration: &'a ResolvedDeclaration,
    change: usize,
    handle: String,
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    /// The declared parameters, without the receiver.
    parameters: Vec<&'a str>,
    /// 1 when the parameter list starts with `self`.
    receiver: usize,
    list: (u32, u32, Vec<Element>),
    order: Vec<Slot>,
    calls: usize,
}

impl Target<'_> {
    /// Why dropping the argument for parameter `index` may run a destructor:
    /// its type has or holds one. Only of a parameter that is `lent`, or only
    /// of one the function owns.
    fn destructor(&self, items: &Items<'_>, index: usize, lent: bool) -> Option<String> {
        let parameter = child_nodes(self.node)
            .filter(|child| child.kind() == SyntaxKind::Param)
            .nth(index)?;
        let mode = direct_tokens(parameter)
            .map(|token| token.kind())
            .find(|kind| {
                matches!(
                    kind,
                    TokenKind::Borrow | TokenKind::Inout | TokenKind::Comptime
                )
            });
        let wanted = lent.then_some(TokenKind::Borrow);
        let written = child_nodes(parameter).find(|child| child.kind() == SyntaxKind::Type)?;
        (mode == wanted)
            .then(|| {
                let slot = ResolvedTypeSlot::Parameter(index as u32);
                Owned::declared(items, self.declaration, slot, written).destructor(items)
            })
            .flatten()
    }

    /// The first two parameters `which` holds for that change order.
    fn swapped(&self, which: impl Fn(usize) -> bool) -> Option<(usize, usize)> {
        let chosen = self
            .order
            .iter()
            .filter_map(|slot| match slot {
                Slot::Old(index) if which(*index) => Some(*index),
                _ => None,
            })
            .collect::<Vec<_>>();
        chosen
            .windows(2)
            .find(|pair| pair[0] > pair[1])
            .map(|pair| (pair[0], pair[1]))
    }

    /// Two parameters, for a message.
    fn pair(&self, (one, other): (usize, usize)) -> String {
        format!(
            "`{}` and `{}` of `{}`",
            self.parameters[one], self.parameters[other], self.handle
        )
    }

    fn dropped(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.parameters.len()).filter(|index| !self.order.contains(&Slot::Old(*index)))
    }
}

fn is_function(id: &ResolvedDefinitionId) -> bool {
    matches!(id.kind, "function" | "method" | "associated-function")
}

/// A function's name as a handle's last part: `f` or `T.method`.
pub(super) fn item_name(id: &ResolvedDefinitionId) -> String {
    match &id.owner {
        Some(owner) => format!("{owner}.{}", id.name),
        None => id.name.to_string(),
    }
}

/// The functions `written` names: one, or with a `*` or `?` every one whose
/// handle matches.
pub(super) fn functions_named<'a>(
    analysis: &'a Analysis,
    items: &Items<'a>,
    written: &str,
) -> Result<Vec<&'a ResolvedDeclaration>, Refusal> {
    let Some(selector) = item_glob(written, "name functions in them", "f")? else {
        let target = select_by_name(written, analysis)?;
        refuse_foreign_target(&target, analysis)?;
        return match &target {
            ResolvedUseTarget::Definition(id) if is_function(id) => {
                Ok(items.declaration(id).into_iter().collect())
            }
            ResolvedUseTarget::Definition(id) => Err(Refusal::new(
                "not-a-function",
                format!("`{written}` is a {}", id.kind),
            )),
            _ => {
                // A method may have the name of a field.
                let method = written
                    .rsplit_once('.')
                    .and_then(|(owner, name)| {
                        select_by_name(&format!("{owner}::{name}"), analysis).ok()
                    })
                    .and_then(|target| match target {
                        ResolvedUseTarget::Definition(id) if is_function(&id) => {
                            items.declaration(&id)
                        }
                        _ => None,
                    });
                method.map(|method| vec![method]).ok_or_else(|| {
                    Refusal::new(
                        "not-a-function",
                        format!("`{written}` is a field or variant"),
                    )
                })
            }
        };
    };
    let found = analysis
        .resolved
        .declarations
        .iter()
        .filter(|declaration| is_function(&declaration.id))
        .filter(|declaration| {
            declaration
                .location
                .and_then(|(file, ..)| analysis.file(file))
                .filter(|info| info.editable)
                .is_some_and(|info| selector.selects(info, &[item_name(&declaration.id)]))
        })
        .collect::<Vec<_>>();
    if found.is_empty() {
        return Err(Refusal::new(
            "no-such-function",
            format!("no function of the program matches `{written}`"),
        ));
    }
    Ok(found)
}

/// The parenthesised list directly in `node`: from after `(` to `)`, and its
/// elements, each the nodes and tokens between two commas.
pub(super) fn parenthesised(node: SyntaxNode<'_>) -> Option<(u32, u32, Vec<Element>)> {
    let open = direct_tokens(node)
        .find(|token| token.kind() == TokenKind::LParen)?
        .text_range()
        .end;
    let mut elements = Vec::new();
    let mut current: Option<Element> = None;
    for child in node.children() {
        let (range, extent) = match &child {
            SyntaxElement::Node(node) => (node.text_range(), extent_start(*node)),
            SyntaxElement::Token(token) => (token.text_range(), comments_before(*token)),
        };
        if range.start < open {
            continue;
        }
        match &child {
            SyntaxElement::Token(token) if token.kind() == TokenKind::RParen => {
                elements.extend(current);
                return Some((open, range.start, elements));
            }
            SyntaxElement::Token(token) if token.kind() == TokenKind::Comma => {
                elements.extend(current.take());
            }
            _ => {
                current = Some(Element {
                    start: current.map_or(range.start, |element| element.start),
                    end: range.end,
                    extent: current.map_or(extent, |element| element.extent),
                })
            }
        }
    }
    None
}

impl<'a> Target<'a> {
    fn find(
        analysis: &'a Analysis,
        items: &Items<'a>,
        declaration: &'a ResolvedDeclaration,
        index: usize,
        change: &Change,
    ) -> Result<Self, Refusal> {
        let handle = format!(
            "{}::{}",
            declaration.id.module.trim_start_matches('\0'),
            item_name(&declaration.id)
        );
        let gone = || Refusal::new("no-tree", format!("`{handle}` has no parameter list"));
        let node = items.node(declaration).ok_or_else(gone)?;
        let info = declaration
            .location
            .and_then(|(file, ..)| analysis.file(file))
            .ok_or_else(gone)?;
        let list = parenthesised(node).ok_or_else(gone)?;
        let receiver = usize::from(direct_tokens(node).any(|token| {
            token.kind() == TokenKind::SelfValue
                && (list.0..list.1).contains(&token.text_range().start)
        }));
        let parameters = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::Param)
            .map(|child| {
                child
                    .tokens()
                    .find(is_ident)
                    .map_or("", |token| token.text())
            })
            .collect::<Vec<_>>();
        if parameters.len() + receiver != list.2.len() {
            return Err(gone());
        }
        let order = change
            .params
            .iter()
            .map(|entry| match entry {
                NewParam::Add(added) => Ok(Slot::New(*added)),
                NewParam::Keep(name) => parameters
                    .iter()
                    .position(|parameter| parameter == name)
                    .map(Slot::Old)
                    .ok_or_else(|| {
                        Refusal::new(
                            "unknown-parameter",
                            format!("`{handle}` has no parameter `{name}`"),
                        )
                        .with(json!({"parameters": parameters}))
                    }),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let target = Self {
            declaration,
            change: index,
            handle,
            info,
            node,
            parameters,
            receiver,
            list,
            order,
            calls: 0,
        };
        // An omitted parameter is removed only when the caller says so; an
        // accidental omission is refused.
        if let Some(missing) = target
            .dropped()
            .map(|index| target.parameters[index])
            .find(|name| !change.remove.contains(*name))
        {
            return Err(Refusal::new(
                "missing-parameter",
                format!(
                    "`{missing}` of `{}` is not in params; list it, or add it to remove",
                    target.handle
                ),
            ));
        }
        Ok(target)
    }
}

// --- Finding the calls ---------------------------------------------------------------

/// A call of a target.
#[derive(Clone, Copy)]
pub(super) struct Call<'a> {
    pub(super) info: &'a FileInfo,
    pub(super) node: SyntaxNode<'a>,
    pub(super) target: usize,
}

/// The call whose callee's name is the token at `start`.
fn call_of(tree: &SyntaxTree, start: u32) -> Option<SyntaxNode<'_>> {
    let token = tree.token_at_offset(start)?;
    std::iter::successors(Some(token.parent()), |node| node.parent())
        .take_while(|node| node.kind() != SyntaxKind::Block)
        .find(|node| callee(*node).is_some_and(|(at, _)| at == token.text_range().start))
}

/// The call of `name` that starts where `range` does and is in it.
fn call_within<'t>(tree: &'t SyntaxTree, range: (u32, u32), name: &str) -> Option<SyntaxNode<'t>> {
    let token = tree.token_at_offset(range.0)?;
    std::iter::successors(Some(token.parent()), |node| node.parent())
        .take_while(|node| node.text_range().start == range.0 && node.text_range().end <= range.1)
        .filter(|node| {
            callee(*node).is_some_and(|(start, end)| {
                &code(*node)[(start - range.0) as usize..(end - range.0) as usize] == name
            })
        })
        .last()
}

/// The name a call calls, also where an array's length or a type is written as
/// one: `[i32; size(2)]`, `Pair(i32)`.
pub(super) fn callee(node: SyntaxNode<'_>) -> Option<(u32, u32)> {
    let open = |child: &SyntaxElement<'_>| matches!(child, SyntaxElement::Token(token) if token.kind() == TokenKind::LParen);
    match node.kind() {
        SyntaxKind::Call | SyntaxKind::MethodCall => callee_name(node),
        SyntaxKind::ArrayLength | SyntaxKind::Type if node.children().any(|child| open(&child)) => {
            name_before(node, open)
        }
        _ => None,
    }
}

/// A call's arguments.
pub(super) fn arguments_of(call: SyntaxNode<'_>) -> Option<(u32, u32, Vec<Element>)> {
    parenthesised(
        child_nodes(call)
            .find(|child| child.kind() == SyntaxKind::ArgList)
            .unwrap_or(call),
    )
}

/// What a name the compiler recorded nothing for means.
enum Meaning<'a> {
    /// A call of the target, by its written path.
    Call(usize, SyntaxNode<'a>),
    /// `const other = m.f;`
    Named,
    Other,
    /// Perhaps the target: its receiver's type is not known, or the function
    /// is not called there.
    Unknown,
}

/// The targets, as written paths reach them.
pub(super) struct Paths<'a> {
    pub(super) items: &'a Items<'a>,
    pub(super) targets: HashMap<&'a ResolvedDefinitionId, usize>,
}

impl<'a> Paths<'a> {
    /// The target a module-level name is, or is another name for.
    fn function(&self, declaration: &'a ResolvedDeclaration) -> Option<usize> {
        let mut declaration = declaration;
        // A constant's value is written before it is used, so a chain of
        // them ends; the bound only guards a program that does not compile.
        for _ in 0..16 {
            if declaration.id.kind == "function" {
                return self.targets.get(&declaration.id).copied();
            }
            let path = self.value_path(declaration)?;
            match self.items.path(&declaration.id.module, &path)? {
                (next, []) => declaration = next,
                _ => return None,
            }
        }
        None
    }

    /// The dotted names a constant's value is, when it is nothing else.
    fn value_path(&self, declaration: &ResolvedDeclaration) -> Option<Vec<&'a str>> {
        let node = self.items.node(declaration)?;
        if declaration.id.kind != "const" || node.kind() != SyntaxKind::Const {
            return None;
        }
        let mut value = child_nodes(node)
            .filter(|child| child.kind() != SyntaxKind::Type)
            .last()?;
        while value.kind() == SyntaxKind::Paren {
            value = child_nodes(value).next()?;
        }
        path_of(value)
    }

    /// Every name a target goes by in some module.
    pub(super) fn names(&self, analysis: &'a Analysis) -> BTreeSet<&'a str> {
        let aliases = analysis
            .resolved
            .declarations
            .iter()
            .filter(|declaration| declaration.id.kind == "const")
            .filter(|declaration| self.function(declaration).is_some())
            .map(|declaration| &*declaration.id.name);
        self.targets
            .keys()
            .map(|id| &*id.name)
            .chain(aliases)
            .collect()
    }

    /// Whether some target called `name` is a method, which a value's type
    /// decides.
    fn has_method(&self, name: &str) -> bool {
        self.targets
            .keys()
            .any(|id| &*id.name == name && id.owner.is_some())
    }

    fn meaning(
        &self,
        info: &FileInfo,
        tree: &'a SyntaxTree,
        token: SyntaxToken<'a>,
    ) -> Meaning<'a> {
        let called = call_of(tree, token.text_range().start);
        let through_value = || match called {
            Some(_) if self.has_method(token.text()) => Meaning::Unknown,
            _ => Meaning::Other,
        };
        let mut path = vec![token.text()];
        let mut head = token;
        while let Some(dot) =
            previous_token(tree, head).filter(|token| token.kind() == TokenKind::Dot)
        {
            match previous_token(tree, dot).filter(is_ident) {
                Some(name) => {
                    path.insert(0, name.text());
                    head = name;
                }
                // `f().name`, `xs[0].name`
                None => return through_value(),
            }
        }
        if head.kind() == TokenKind::SelfValue {
            return through_value();
        }
        if head.kind() == TokenKind::SelfType {
            let owner = std::iter::successors(Some(token.parent()), |node| node.parent())
                .find(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::TypeLit
                    )
                })
                .and_then(|node| direct_tokens(node).find(is_ident));
            match owner {
                Some(owner) => path[0] = owner.text(),
                None => return Meaning::Unknown,
            }
        } else if shadowing_binding(tree, head.text_range().start, head.text()).is_some() {
            return Meaning::Unknown;
        }
        let target = match self.items.path(&info.logical, &path) {
            Some((declaration, [])) => self.function(declaration),
            Some((declaration, [name])) => {
                let owner = match declaration.id.kind {
                    "enum" => Some(&declaration.id),
                    _ => self.items.structure(declaration),
                };
                match owner {
                    Some(owner) => self
                        .targets
                        .iter()
                        .find(|(id, _)| {
                            id.module == owner.module
                                && id.owner.as_deref() == Some(&*owner.name)
                                && &*id.name == *name
                        })
                        .map(|(_, target)| *target),
                    // A constant's value, or a type function's struct.
                    None => return through_value(),
                }
            }
            Some(_) => return through_value(),
            // A bare name its module does not declare is not a use of one.
            None if path.len() == 1 => None,
            None => return through_value(),
        };
        match (target, called) {
            (None, _) => Meaning::Other,
            (Some(target), Some(call)) => Meaning::Call(target, call),
            // `const other = m.f;` only gives it a name, whose uses are found.
            (Some(_), None) if self.names_it(info, token) => Meaning::Named,
            (Some(_), None) => Meaning::Unknown,
        }
    }

    /// Whether `token` ends the path a module-level constant's value is.
    fn names_it(&self, info: &FileInfo, token: SyntaxToken<'_>) -> bool {
        let constant = std::iter::successors(Some(token.parent()), |node| node.parent())
            .find(|node| node.kind() == SyntaxKind::Const);
        constant
            .and_then(|node| direct_tokens(node).find(is_ident))
            .and_then(|name| self.items.get(&info.logical, name.text()))
            .is_some_and(|declaration| self.function(declaration).is_some())
    }
}

/// The calls of the targets, and what may be one.
pub(super) struct Calls<'a> {
    /// The compiler resolved these.
    pub(super) resolved: Vec<Call<'a>>,
    /// It did not resolve these, whose written path leads to a target.
    pub(super) written: Vec<Call<'a>>,
    /// Names with neither, as file, start, end and why.
    pub(super) unknown: Vec<(u32, u32, u32, &'static str)>,
    /// Where a constant gives a target another name, as file and start.
    pub(super) named: Vec<(u32, u32)>,
}

impl<'a> Calls<'a> {
    /// The calls of the targets, whose `handles` refusals name.
    pub(super) fn find(
        analysis: &'a Analysis,
        paths: &Paths<'a>,
        handles: &[&str],
    ) -> Result<Self, Refusal> {
        let mut calls = Self {
            resolved: Vec::new(),
            written: Vec::new(),
            unknown: Vec::new(),
            named: Vec::new(),
        };
        let mut known = analysis
            .declaration_names
            .values()
            .map(|(file, start, _)| (*file, *start))
            .collect::<std::collections::HashSet<_>>();
        for site in &analysis.sites {
            if site.exact {
                known.insert((site.file, site.start));
            }
            let ResolvedUseTarget::Definition(id) = &site.target else {
                continue;
            };
            let Some(&target) = paths.targets.get(id) else {
                continue;
            };
            let refuse = |reason: &'static str, message: String| {
                let row = analysis.file(site.file).map(|info| {
                    json!([
                        info.path,
                        site_row(info, site.start, site.end, site.role, true)
                    ])
                });
                Refusal::new(reason, message).with(json!(row))
            };
            let handle = handles[target];
            if site.role != "call" {
                return Err(refuse(
                    "function-reference",
                    format!(
                        "`{handle}` is used as a value, so its call sites cannot all be rewritten"
                    ),
                ));
            }
            let call = analysis.file(site.file).and_then(|info| {
                let tree = info.tree()?;
                let node = if site.exact {
                    call_of(tree, site.start)?
                } else {
                    // The site may be more than the call: `if f(x) { .. }`.
                    call_within(tree, (site.start, site.end), &id.name)?
                };
                Some((info, node))
            });
            let Some((info, node)) = call else {
                return Err(refuse(
                    "inexact-site",
                    format!(
                        "the compiler reports a call of `{handle}` whose text the tool cannot find"
                    ),
                ));
            };
            if !site.exact {
                known.extend(callee(node).map(|(start, _)| (info.file, start)));
            }
            calls.resolved.push(Call { info, node, target });
        }
        let names = paths.names(analysis);
        for info in analysis.files.iter().filter(|info| !info.is_std) {
            let Some(tree) = info.tree() else { continue };
            for token in tree.root().tokens() {
                let range = token.text_range();
                if !is_ident(&token)
                    || !names.contains(token.text())
                    || known.contains(&(info.file, range.start))
                {
                    continue;
                }
                match paths.meaning(info, tree, token) {
                    Meaning::Other => {}
                    Meaning::Named => calls.named.push((info.file, range.start)),
                    Meaning::Call(target, node) => calls.written.push(Call { info, node, target }),
                    Meaning::Unknown => calls.unknown.push((
                        info.file,
                        range.start,
                        range.end,
                        unresolved_because(analysis, info, range.start),
                    )),
                }
            }
        }
        Ok(calls)
    }
}

/// Why the compiler records nothing at `offset`: it could not analyse the
/// code, or it analysed the code around it without it.
pub(super) fn unresolved_because(
    analysis: &Analysis,
    info: &FileInfo,
    offset: u32,
) -> &'static str {
    let analysed = analysis
        .resolved
        .bodies
        .iter()
        .any(|body| body.file == info.file && body.start <= offset && offset < body.end);
    if analysed { "unresolved" } else { "unanalysed" }
}

// --- Rewriting lists ---------------------------------------------------------------------

/// Text to write, where the source text it keeps was, and the names in it
/// whose meaning is to be checked.
#[derive(Clone, Default, PartialEq, Eq)]
struct Passage {
    text: String,
    /// Source text kept: its offset in the file, its length, and where it is
    /// in `text`.
    kept: Vec<(u32, u32, u32)>,
    /// Inserted names: offset, length, a label, and what it must mean.
    probes: Vec<(u32, u32, String, Option<ResolvedDefinitionId>)>,
    /// Lists whose elements changed places but not all their comments.
    loose: usize,
}

impl Passage {
    fn keep(&mut self, source: &str, from: u32, to: u32) {
        if from < to {
            let at = self.text.len() as u32;
            self.kept.push((from, to - from, at));
            self.text.push_str(&source[from as usize..to as usize]);
        }
    }

    fn push(&mut self, other: &Self) {
        let at = self.text.len() as u32;
        self.text.push_str(&other.text);
        self.take(other, at);
    }

    /// Take over the records of `other`, whose text is at `at` in this one's.
    fn take(&mut self, other: &Self, at: u32) {
        self.loose += other.loose;
        self.kept.extend(
            other
                .kept
                .iter()
                .map(|(from, len, to)| (*from, *len, to + at)),
        );
        self.probes.extend(
            other
                .probes
                .iter()
                .map(|(from, len, label, expect)| (from + at, *len, label.clone(), expect.clone())),
        );
    }
}

/// A parenthesised list as it is being changed.
struct Parens {
    /// The lines the list is on.
    text: String,
    open: u32,
    close: u32,
    elements: Vec<(Element, Passage)>,
}

impl Parens {
    fn list(&self) -> List<'_> {
        List {
            text: &self.text,
            open: self.open,
            close: self.close,
            elements: self.elements.iter().map(|(element, _)| *element).collect(),
        }
    }

    /// Apply `edits`, which touch no element that stays.
    fn apply(&mut self, edits: &[TextEdit]) -> Result<(), Refusal> {
        self.text = crate::edits::apply(&self.text, edits)?;
        let moved = |at: u32, before: &dyn Fn(&TextEdit) -> bool| {
            edits
                .iter()
                .filter(|edit| before(edit))
                .fold(at as i64, |at, edit| {
                    at + edit.text.len() as i64 - (edit.end - edit.start) as i64
                }) as u32
        };
        // Text inserted at an element's start goes before it, and at its end
        // after it.
        for (element, _) in &mut self.elements {
            let (start, end, extent) = (element.start, element.end, element.extent);
            element.start = moved(start, &|edit| edit.end <= start);
            element.end = moved(end, &|edit| edit.end <= end && edit.start < end);
            element.extent = moved(extent, &|edit| edit.end <= extent);
        }
        let close = self.close;
        self.close = moved(close, &|edit| edit.end <= close);
        Ok(())
    }

    fn replace(&mut self, index: usize, passage: Passage) -> Result<(), Refusal> {
        let (element, _) = self.elements[index];
        let start = element.start;
        let len = passage.text.len() as u32;
        self.apply(&[TextEdit {
            start,
            end: element.end,
            text: passage.text.clone(),
        }])?;
        let (element, slot) = &mut self.elements[index];
        element.start = start;
        element.end = start + len;
        element.extent = element.extent.min(start);
        *slot = passage;
        Ok(())
    }

    /// Move the comments above each element, and after it on its line, to where
    /// the element goes: `order` gives the element for each place from `first`
    /// on. False, with nothing moved, when one cannot go along: it is about a
    /// line of several elements, or has no room in its new place.
    fn move_comments(&mut self, first: usize, order: &[usize]) -> Result<bool, Refusal> {
        struct Beside<'t> {
            above: &'t str,
            /// The rest of the line.
            rest: &'t str,
            after: u32,
            trailing: bool,
        }
        let text = self.text.clone();
        let within = |from: u32, to: u32| &text[from as usize..to as usize];
        let mut places = Vec::new();
        for (index, (element, _)) in self.elements.iter().enumerate().skip(first) {
            let after = comma_after(&text, element.end).unwrap_or(element.end);
            let rest = within(after, line_end(&text, after));
            let trailing = rest.trim_start().starts_with("//");
            let shared =
                index > 0 && !within(self.elements[index - 1].0.end, element.start).contains('\n');
            if (trailing && shared) || within(element.end, after).contains("//") {
                return Ok(false);
            }
            places.push(Beside {
                above: within(element.extent, element.start),
                rest,
                after,
                trailing,
            });
        }
        let mut edits = Vec::new();
        for (slot, from) in order.iter().enumerate() {
            let (place, moved) = (&places[slot], &places[*from]);
            let start = self.elements[first + slot].0.start;
            let trailing = if moved.trailing { moved.rest } else { "" };
            if (moved.trailing && !place.trailing && !place.rest.trim().is_empty())
                || (!moved.above.is_empty() && !first_on_line(&text, start))
            {
                return Ok(false);
            }
            edits.push(TextEdit {
                start: start - place.above.len() as u32,
                end: start,
                text: moved.above.to_owned(),
            });
            if place.trailing || moved.trailing {
                edits.push(TextEdit {
                    start: place.after,
                    end: place.after + place.rest.len() as u32,
                    text: trailing.to_owned(),
                });
            }
        }
        self.apply(&edits)?;
        for (slot, from) in order.iter().enumerate() {
            let element = &mut self.elements[first + slot].0;
            element.extent = element.start - places[*from].above.len() as u32;
        }
        Ok(true)
    }

    fn remove(&mut self, index: usize) -> Result<(), Refusal> {
        let edit = self.list().remove(index);
        self.elements.remove(index);
        self.apply(&edit)?;
        self.close_up()
    }

    /// `()` rather than the line breaks of a list that has nothing left.
    fn close_up(&mut self) -> Result<(), Refusal> {
        let inner = &self.text[self.open as usize..self.close as usize];
        if self.elements.is_empty() && inner.trim().is_empty() {
            self.apply(&[TextEdit {
                start: self.open,
                end: self.close,
                text: String::new(),
            }])?;
            self.close = self.open;
        }
        Ok(())
    }

    fn insert(&mut self, index: usize, passage: Passage) -> Result<(), Refusal> {
        self.close_up()?;
        let edits = if self.open == self.close {
            vec![TextEdit {
                start: self.open,
                end: self.open,
                text: passage.text.clone(),
            }]
        } else {
            self.list().insert(index, &passage.text)
        };
        let mut shift = 0;
        let mut found = None;
        for edit in &edits {
            if let Some(at) = edit.text.find(&passage.text) {
                found = Some((edit.start as i64 + shift) as u32 + at as u32);
            }
            shift += edit.text.len() as i64 - (edit.end - edit.start) as i64;
        }
        let start = found.ok_or_else(|| Refusal::new("no-tree", "an argument was not inserted"))?;
        self.apply(&edits)?;
        let element = Element {
            start,
            end: start + passage.text.len() as u32,
            extent: start,
        };
        self.elements.insert(index, (element, passage));
        Ok(())
    }

    /// What is between the parentheses.
    fn finish(self) -> Passage {
        let mut inner = Passage {
            text: self.text[self.open as usize..self.close as usize].to_owned(),
            ..Passage::default()
        };
        for (element, passage) in &self.elements {
            inner.take(passage, element.start - self.open);
        }
        inner
    }
}

/// A parameter or argument list to change.
#[derive(PartialEq, Eq)]
struct Plan {
    close: u32,
    elements: Vec<(u32, u32, u32)>,
    receiver: usize,
    order: Vec<Slot>,
    added: Vec<Passage>,
}

/// The lists to change in one file, by where they open.
type Plans = BTreeMap<u32, Plan>;

/// The source text `from..to`, which starts with no list, with the lists in it
/// changed.
fn rendered(source: &str, plans: &Plans, from: u32, to: u32) -> Result<Passage, Refusal> {
    let mut out = Passage::default();
    let mut cursor = from;
    while let Some((&open, plan)) = plans.range(cursor + 1..to).next() {
        out.keep(source, cursor, open);
        out.push(&plan.render(source, plans, open)?);
        cursor = plan.close;
    }
    out.keep(source, cursor, to);
    Ok(out)
}

impl Plan {
    fn render(&self, source: &str, plans: &Plans, open: u32) -> Result<Passage, Refusal> {
        // The whole lines the list is on, which its layout is read from.
        let from = source[..open as usize].rfind('\n').map_or(0, |at| at + 1) as u32;
        let to = source[self.close as usize..]
            .find('\n')
            .map_or(source.len(), |at| self.close as usize + at + 1);
        let mut parens = Parens {
            text: source[from as usize..to].to_owned(),
            open: open - from,
            close: self.close - from,
            elements: self
                .elements
                .iter()
                .map(|(start, end, extent)| {
                    let element = Element {
                        start: start - from,
                        end: end - from,
                        extent: extent - from,
                    };
                    (element, Passage::default())
                })
                .collect(),
        };
        let olds = self.elements.len() - self.receiver;
        let kept = self
            .order
            .iter()
            .filter_map(|slot| match slot {
                Slot::Old(index) => Some(*index),
                Slot::New(_) => None,
            })
            .collect::<Vec<_>>();
        for index in (0..olds).rev().filter(|index| !kept.contains(index)) {
            parens.remove(self.receiver + index)?;
        }
        // Where each kept element is among those left.
        let ranks = kept
            .iter()
            .map(|index| kept.iter().filter(|other| *other < index).count())
            .collect::<Vec<_>>();
        let loose = !ranks.is_sorted() && !parens.move_comments(self.receiver, &ranks)?;
        let receiver = (0..self.receiver).chain(kept.iter().map(|index| self.receiver + index));
        for (slot, element) in receiver.enumerate() {
            let (start, end, _) = self.elements[element];
            parens.replace(slot, rendered(source, plans, start, end)?)?;
        }
        for (position, slot) in self.order.iter().enumerate() {
            if let Slot::New(index) = slot {
                parens.insert(self.receiver + position, self.added[*index].clone())?;
            }
        }
        let mut passage = parens.finish();
        passage.loose += usize::from(loose);
        Ok(passage)
    }
}

// --- The tool --------------------------------------------------------------------------------

/// A literal, a name or a field path, with an optional `borrow` or `inout`:
/// moving it cannot change what is evaluated first.
fn simple_argument(text: &str) -> bool {
    let text = text
        .trim()
        .trim_start_matches("borrow ")
        .trim_start_matches("inout ")
        .trim();
    !text.is_empty()
        && (text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            || (text.len() >= 2
                && text.starts_with('"')
                && text.ends_with('"')
                && !text[1..text.len() - 1].contains('"')))
}

/// A destructor a call runs for a value one of its arguments builds, beside
/// those the function runs for what it owns.
struct Built {
    why: String,
    /// The value is lent, so it is dropped after the call; otherwise only a
    /// field of it is passed, and it is dropped before.
    lent: bool,
}

/// What the arguments of the changed calls build and the calls drop, by
/// target and parameter.
#[derive(Default)]
struct BuiltChanges {
    added: BTreeMap<(usize, usize), String>,
    removed: BTreeMap<(usize, usize), String>,
    swapped: BTreeMap<usize, (usize, usize)>,
}

/// What `node`, written in `module`, builds for a parameter; `lent` says why
/// dropping what is lent to it may run a destructor.
fn built(
    items: &Items<'_>,
    module: &str,
    node: SyntaxNode<'_>,
    info: Option<&FileInfo>,
    lent: Option<&str>,
) -> Option<Built> {
    if let Some(why) = lent.filter(|_| is_temporary(items, info, node)) {
        return Some(Built {
            why: why.to_owned(),
            lent: true,
        });
    }
    discarded(items, module, node).map(|why| Built { why, lent: false })
}

/// Whether lending `node` makes a value that is dropped after the call: it is
/// not a literal and names nothing that outlives the call. `info` is the file
/// it is in, when the compiler has seen it.
pub(super) fn is_temporary(
    items: &Items<'_>,
    info: Option<&FileInfo>,
    node: SyntaxNode<'_>,
) -> bool {
    match node.kind() {
        SyntaxKind::Path | SyntaxKind::Literal => false,
        SyntaxKind::Paren | SyntaxKind::Unary | SyntaxKind::FieldAccess | SyntaxKind::Index => {
            child_nodes(node)
                .next()
                .is_some_and(|inner| is_temporary(items, info, inner))
        }
        SyntaxKind::Call | SyntaxKind::MethodCall => !gives_place(items, info, node),
        _ => true,
    }
}

/// Whether what `call` calls is an accessor (`-> borrow T`), which gives a
/// place. Where the compiler did not say what that is, every method of the
/// name must be one.
fn gives_place(items: &Items<'_>, info: Option<&FileInfo>, call: SyntaxNode<'_>) -> bool {
    let Some((start, end)) = callee(call) else {
        return false;
    };
    let accessor = |node: SyntaxNode<'_>| {
        direct_tokens(node)
            .skip_while(|token| token.kind() != TokenKind::RParen)
            .any(|token| matches!(token.kind(), TokenKind::Borrow | TokenKind::Inout))
    };
    let resolved = info.and_then(|info| {
        items
            .analysis
            .sites
            .iter()
            .find_map(|site| match &site.target {
                ResolvedUseTarget::Definition(id)
                    if site.exact && (site.file, site.start) == (info.file, start) =>
                {
                    items.node(items.declaration(id)?)
                }
                _ => None,
            })
    });
    if let Some(node) = resolved {
        return accessor(node);
    }
    let from = call.text_range().start;
    let name = &code(call)[(start - from) as usize..(end - from) as usize];
    let mut methods = items
        .analysis
        .files
        .iter()
        .filter_map(|info| info.tree())
        .flat_map(|tree| descendants(tree.root()))
        .filter(|node| node.kind() == SyntaxKind::Method)
        .filter(|node| {
            direct_tokens(*node)
                .find(is_ident)
                .is_some_and(|token| token.text() == name)
        })
        .peekable();
    methods.peek().is_some() && methods.all(accessor)
}

/// The expression of the argument `element` of `call`, without its mode.
pub(super) fn argument_node<'t>(call: SyntaxNode<'t>, element: &Element) -> Option<SyntaxNode<'t>> {
    let list = child_nodes(call)
        .find(|child| child.kind() == SyntaxKind::ArgList)
        .unwrap_or(call);
    child_nodes(list).find(|node| {
        let range = node.text_range();
        element.start <= range.start && range.end == element.end
    })
}

/// What the arguments for the added parameters are, call by call.
struct Values<'a> {
    changes: &'a [Change],
    paths: &'a Paths<'a>,
    /// The names being added to each changed function, by where it starts.
    adding: HashMap<(u32, u32), Vec<&'a str>>,
    defaults: HashMap<(usize, usize, u32), Default>,
    /// Calls each `sites` entry chose, by change and parameter.
    matched: BTreeMap<(usize, usize, usize), usize>,
    selected: usize,
    /// Values that do more than read a variable or a constant, and at how
    /// many calls each is.
    evaluated: BTreeMap<String, usize>,
    /// Names the callers give meaning to.
    foreign: BTreeSet<String>,
    decisions: Vec<Value>,
    /// Why dropping what is lent to an added parameter may run a destructor,
    /// by target and parameter.
    lent: HashMap<(usize, usize), Option<String>>,
    built: BuiltChanges,
}

impl<'a> Values<'a> {
    /// The argument a call passes for the parameter `index` adds to `target`.
    fn at(
        &mut self,
        target: &Target<'a>,
        index: usize,
        call: Call<'a>,
        enclosing: &[String],
    ) -> Result<Option<Passage>, Refusal> {
        let changes = self.changes;
        let added = &changes[target.change].added[index];
        let items = self.paths.items;
        let start = call.node.text_range().start;
        let mut chosen = None;
        for (entry, (selector, value)) in added.sites.iter().enumerate() {
            if selector.selects(call.info, enclosing) {
                *self
                    .matched
                    .entry((target.change, index, entry))
                    .or_insert(0) += 1;
                chosen = Some(value);
            }
        }
        let (value, (node, module)) = if let Some(value) = chosen {
            self.selected += 1;
            self.foreign.extend(
                value
                    .free_names()
                    .into_iter()
                    .map(|(_, name, _)| name.to_owned()),
            );
            (
                Localised::verbatim(&value.text),
                (value.node(), &call.info.logical),
            )
        } else {
            let home = Home {
                items,
                info: target.info,
                open: true,
            };
            let key = (target.change, index, target.info.file);
            let default = match self.defaults.entry(key) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let written = Written::parse("default", &added.default)?;
                    entry.insert(Default::new(super::fields::without_own_module(
                        home, written,
                    )?))
                }
            };
            let value = default.at(home, call.info, start).and_then(|value| {
                // A recursive call is where the new parameter is in scope.
                let function = std::iter::successors(Some(call.node), |node| node.parent())
                    .filter(|node| matches!(node.kind(), SyntaxKind::Function | SyntaxKind::Method))
                    .filter_map(|node| self.adding.get(&(call.info.file, node.text_range().start)));
                match value
                    .heads
                    .iter()
                    .find(|head| function.clone().flatten().any(|name| name == head))
                {
                    Some(head) => Err(format!("`{head}` is a parameter being added here")),
                    None => Ok(value),
                }
            });
            match value {
                Ok(value) => {
                    self.foreign.extend(value.foreign.iter().cloned());
                    (value, (default.written.node(), &target.info.logical))
                }
                Err(reason) => {
                    let (line, column) = call.info.line_col(start);
                    self.decisions.push(json!({
                        "site": label(call.info, call.node),
                        "line": line,
                        "column": column,
                        "parameter": added.name,
                        "reason": reason,
                    }));
                    return Ok(None);
                }
            }
        };
        let key = (call.target, index);
        if let std::collections::hash_map::Entry::Vacant(entry) = self.lent.entry(key) {
            let written = parse_type("type", &added.ty)?;
            entry.insert(
                type_in(&written)
                    .filter(|_| added.mode == "borrow")
                    .and_then(|ty| Owned::of(items, &target.info.logical, ty).destructor(items)),
            );
        }
        if let Some(built) = node
            .filter(|_| !self.built.added.contains_key(&key))
            .and_then(|node| built(items, module, node, None, self.lent[&key].as_deref()))
        {
            self.built.added.insert(key, built.why);
        }
        if !node.is_some_and(|node| only_a_value(items, module, node, true)) {
            *self.evaluated.entry(value.text.clone()).or_insert(0) += 1;
        }
        // Lines of its own follow the line the arguments are on.
        let beside = arguments_of(call.node)
            .and_then(|(_, _, elements)| Some(elements.first()?.start))
            .unwrap_or(start);
        let value = value.laid_out(call.info.text(), beside);
        let text = added.marked(&value.text);
        let before = (text.len() - value.text.len()) as u32;
        let mut probes = value
            .names
            .iter()
            // A module binding or a named constant leaves nothing to compare;
            // a use of anything else must be recorded as it.
            .filter(|(_, _, id)| matches!(id.kind, "function" | "struct"))
            .map(|(offset, len, id)| {
                (
                    before + *offset as u32,
                    *len as u32,
                    id.name.to_string(),
                    Some(id.clone()),
                )
            })
            .collect::<Vec<_>>();
        if !value.foreign.is_empty() {
            probes.push((
                before,
                value.text.len() as u32,
                caller_label(target.change, index),
                None,
            ));
        }
        Ok(Some(Passage {
            text,
            probes,
            ..Passage::default()
        }))
    }
}

/// The probes' label for a default whose names each caller gives meaning to.
fn caller_label(change: usize, index: usize) -> String {
    format!("changes[{change}] added[{index}]")
}

/// How many arguments a list moves past another, or drops, when one of them
/// may have an effect.
fn effects(target: &Target<'_>, arguments: &[&str]) -> (bool, bool) {
    let kept = target
        .order
        .iter()
        .filter_map(|slot| match slot {
            Slot::Old(index) => Some(*index),
            Slot::New(_) => None,
        })
        .collect::<Vec<_>>();
    let moved = kept.iter().enumerate().any(|(position, one)| {
        kept[position + 1..].iter().any(|other| {
            other < one && !(simple_argument(arguments[*one]) && simple_argument(arguments[*other]))
        })
    });
    let dropped = target
        .dropped()
        .any(|index| !simple_argument(arguments[index]));
    (moved, dropped)
}

/// What the changes do to the destructors the functions run for their
/// parameters and the calls for what their arguments build, one line for each
/// kind of change. Functions own what is passed to them by value. Removing a
/// parameter with either needs `allowed`.
fn destructor_changes(
    items: &Items<'_>,
    changes: &[Change],
    targets: &[Target<'_>],
    built: &BuiltChanges,
    allowed: bool,
) -> Result<Vec<String>, Refusal> {
    let mut lines = Vec::new();
    let mut say = |found: Vec<String>, what: &str| {
        if let Some(first) = found.first() {
            let more = match found.len() - 1 {
                0 => String::new(),
                more => format!(" (and {more} more)"),
            };
            lines.push(format!(
                "BEHAVIOUR CHANGE (requested): {first}{more}; {what}"
            ));
        }
    };
    let removed = targets
        .iter()
        .enumerate()
        .flat_map(|(at, target)| target.dropped().map(move |index| (at, target, index)))
        .filter_map(|(at, target, index)| {
            let why = target
                .destructor(items, index, false)
                .or_else(|| built.removed.get(&(at, index)).cloned())?;
            Some(format!(
                "`{}` of `{}`: {why}",
                target.parameters[index], target.handle
            ))
        })
        .collect::<Vec<_>>();
    if !removed.is_empty() && !allowed {
        return Err(Refusal::new(
            "needs-decision",
            format!(
                "removing {} can change whether or when a destructor runs: a value built for the argument is no longer built or dropped, and one moved into it is dropped by the caller; pass allowDropChange: true to remove it anyway; nothing was written",
                counted(removed.len(), "parameter")
            ),
        )
        .with(listed(removed)));
    }
    say(
        removed,
        "a value built for it is no longer built or dropped, and one that was moved into it is dropped by the caller",
    );
    let swapped = targets
        .iter()
        .filter_map(|target| {
            let owned = |index| target.destructor(items, index, false).is_some();
            Some(target.pair(target.swapped(owned)?))
        })
        .collect();
    say(
        swapped,
        "both have or hold a destructor, and a function drops its parameters last to first, so they now run in another order",
    );
    say(
        built
            .swapped
            .iter()
            .map(|(target, pair)| targets[*target].pair(*pair))
            .collect(),
        "calls build and drop a value with a destructor for each, so those now run in another order",
    );
    let mut added = Vec::new();
    for target in targets {
        for parameter in &changes[target.change].added {
            let written = parse_type("type", &parameter.ty)?;
            let why = type_in(&written)
                .filter(|_| parameter.mode.is_empty())
                .and_then(|node| Owned::of(items, &target.info.logical, node).destructor(items));
            added.extend(
                why.map(|why| format!("`{}` of `{}`: {why}", parameter.name, target.handle)),
            );
        }
    }
    say(
        added,
        "each call now also drops that value, and one moved into it is no longer dropped by the caller",
    );
    say(
        built
            .added
            .iter()
            .map(|((target, index), why)| {
                let target = &targets[*target];
                let name = &changes[target.change].added[*index].name;
                format!("`{name}` of `{}`: {why}", target.handle)
            })
            .collect(),
        "calls now also build such a value for it and drop it",
    );
    Ok(lines)
}

pub(crate) fn change_signature_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let policy = policy_argument(arguments)?;
    let changes = arguments
        .get("changes")
        .and_then(Value::as_array)
        .filter(|changes| !changes.is_empty())
        .ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                "changes must be a list of at least one {name, params}",
            )
        })?
        .iter()
        .enumerate()
        .map(|(index, change)| Change::parse(index, change))
        .collect::<Result<Vec<_>, _>>()?;

    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let mut targets: Vec<Target<'_>> = Vec::new();
        let mut matched_names = Vec::new();
        let mut paths = Paths {
            items: &items,
            targets: HashMap::new(),
        };
        for (index, change) in changes.iter().enumerate() {
            for name in &change.names {
                let found = functions_named(analysis, &items, name)?;
                if name.contains(['*', '?']) {
                    matched_names.push(json!({"name": name, "functions": found.len()}));
                }
                for declaration in found {
                    match paths.targets.get(&declaration.id) {
                        // Named twice in one list.
                        Some(known) if targets[*known].change == index => continue,
                        Some(known) => {
                            return Err(Refusal::new(
                                "duplicate-change",
                                format!(
                                    "`{}` is named by changes[{}] and changes[{index}]; put what it needs in one",
                                    targets[*known].handle, targets[*known].change
                                ),
                            ));
                        }
                        None => {}
                    }
                    paths.targets.insert(&declaration.id, targets.len());
                    targets.push(Target::find(analysis, &items, declaration, index, change)?);
                }
            }
        }

        for (index, change) in changes.iter().enumerate() {
            let has = |name: &str| {
                targets
                    .iter()
                    .filter(|target| target.change == index)
                    .any(|target| target.parameters.contains(&name))
            };
            if let Some(name) = change.remove.iter().find(|name| !has(name)) {
                return Err(Refusal::new(
                    "unknown-parameter",
                    format!("changes[{index}] removes `{name}`, which no function it names has"),
                ));
            }
        }

        let handles = targets.iter().map(|target| target.handle.as_str());
        let calls = Calls::find(analysis, &paths, &handles.collect::<Vec<_>>())?;
        let mut left = calls.unknown.clone();
        let token = |call: &Call<'_>| {
            let (start, end) = callee(call.node).unwrap_or_default();
            let why = unresolved_because(analysis, call.info, start);
            (call.info.file, start, end, why)
        };
        if policy != "include" {
            left.extend(calls.written.iter().map(token));
            left.sort();
        }
        if policy == "refuse" && !left.is_empty() {
            let (rows, count, more) = grouped(
                analysis,
                left.iter()
                    .map(|(f, s, e, r)| (*f, *s, *e, (*r).to_owned())),
                50,
                false,
            );
            let mut detail = json!({"count": count, "calls": calls.written.len(), "sites": rows});
            if more > 0 {
                detail["more"] = json!(more);
            }
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "{} in code the compiler did not resolve may call {}; pass unverified: \"include\" to change the {} whose written name leads there and list the rest, or \"skip\" to leave all of them, where they no longer compile",
                    counted(count, "place"),
                    match &targets[..] {
                        [target] => format!("`{}`", target.handle),
                        targets => format!("one of these {} functions", targets.len()),
                    },
                    counted(calls.written.len(), "call"),
                ),
            )
            .with(detail));
        }

        let mut plans: BTreeMap<u32, Plans> = BTreeMap::new();
        let mut introduced = Vec::new();
        let mut adding = HashMap::new();
        for target in &targets {
            let added = &changes[target.change].added;
            let range = target.node.text_range();
            adding.insert(
                (target.info.file, range.start),
                added.iter().map(|added| added.name.as_str()).collect(),
            );
            // An added parameter is a new binding in the function's body.
            introduced.extend(added.iter().map(|added| Introduced {
                name: added.name.clone(),
                scope: vec![(target.info.file, range.start, range.end)],
                member: false,
            }));
            let (open, close, elements) = &target.list;
            plans.entry(target.info.file).or_default().insert(
                *open,
                Plan {
                    close: *close,
                    elements: elements
                        .iter()
                        .map(|element| (element.start, element.end, element.extent))
                        .collect(),
                    receiver: target.receiver,
                    order: target.order.clone(),
                    added: added
                        .iter()
                        .map(|added| Passage {
                            text: added.marked(&format!("{}: {}", added.name, added.ty)),
                            ..Passage::default()
                        })
                        .collect(),
                },
            );
        }

        let mut values = Values {
            changes: &changes,
            paths: &paths,
            adding,
            defaults: HashMap::new(),
            matched: BTreeMap::new(),
            selected: 0,
            evaluated: BTreeMap::new(),
            foreign: BTreeSet::new(),
            decisions: Vec::new(),
            lent: HashMap::new(),
            built: BuiltChanges::default(),
        };
        let mut sites = Vec::new();
        let mut lent = HashMap::new();
        let (mut reordered, mut dropped) = (0usize, 0usize);
        let included = calls.written.iter().filter(|_| policy == "include");
        for call in calls.resolved.iter().chain(included).copied() {
            let info = call.info;
            let target = &targets[call.target];
            let (line, column) = info.line_col(call.node.text_range().start);
            let here = || json!([info.path, [line, column, info.line_text(line, column)]]);
            let (open, close, elements) = arguments_of(call.node).ok_or_else(|| {
                Refusal::new("inexact-site", "a call site has no argument list").with(here())
            })?;
            if elements.len() != target.parameters.len() {
                return Err(Refusal::new(
                    "arity-mismatch",
                    format!(
                        "a call to `{}` passes {} for {}",
                        target.handle,
                        counted(elements.len(), "argument"),
                        counted(target.parameters.len(), "parameter"),
                    ),
                )
                .with(here()));
            }
            let seen = plans
                .get(&info.file)
                .is_some_and(|plans| plans.contains_key(&open));
            let enclosing = enclosing_items(call.node);
            let added = (0..changes[target.change].added.len())
                .map(|index| values.at(target, index, call, &enclosing))
                .collect::<Result<Option<Vec<_>>, _>>()?;
            let Some(added) = added else { continue };
            let lent = lent.entry(call.target).or_insert_with(|| {
                (0..elements.len())
                    .map(|index| target.destructor(&items, index, true))
                    .collect::<Vec<_>>()
            });
            let built = elements
                .iter()
                .zip(lent)
                .map(|(element, lent)| {
                    let node = argument_node(call.node, element)?;
                    built(&items, &info.logical, node, Some(info), lent.as_deref())
                })
                .collect::<Vec<_>>();
            for index in target.dropped() {
                if let Some(built) = &built[index] {
                    let removed = &mut values.built.removed;
                    removed.insert((call.target, index), built.why.clone());
                }
            }
            for lent in [true, false] {
                let alike = |index: usize| {
                    built[index]
                        .as_ref()
                        .is_some_and(|built| built.lent == lent)
                };
                if let Some(pair) = target.swapped(alike) {
                    values.built.swapped.insert(call.target, pair);
                }
            }
            let plan = Plan {
                close,
                elements: elements
                    .iter()
                    .map(|element| (element.start, element.end, element.extent))
                    .collect(),
                receiver: 0,
                order: target.order.clone(),
                added,
            };
            match plans.entry(info.file).or_default().entry(open) {
                // A generic's body calls a different function for each type it
                // is used with, from one piece of text.
                Entry::Occupied(known) => {
                    if *known.get() != plan {
                        return Err(Refusal::new(
                            "conflicting-calls",
                            format!("one call reaches `{}` and another changed function, and the changes rewrite it differently", target.handle),
                        )
                        .with(here()));
                    }
                }
                Entry::Vacant(entry) => {
                    entry.insert(plan);
                }
            }
            targets[call.target].calls += 1;
            if seen {
                continue;
            }
            sites.push((info, call.node));
            let texts = elements
                .iter()
                .map(|element| &info.text()[element.start as usize..element.end as usize])
                .collect::<Vec<_>>();
            let (moves, drops) = effects(&targets[call.target], &texts);
            reordered += usize::from(moves);
            dropped += usize::from(drops);
        }
        for (change_index, change) in changes.iter().enumerate() {
            for (index, added) in change.added.iter().enumerate() {
                for (entry, (selector, _)) in added.sites.iter().enumerate() {
                    if values.matched.contains_key(&(change_index, index, entry)) {
                        continue;
                    }
                    let known = sites
                        .iter()
                        .map(|(info, node)| label(info, *node))
                        .collect::<Vec<_>>();
                    return Err(Refusal::new(
                        "no-such-site",
                        format!(
                            "sites[{entry}] of `{}`: no call it applies to is written in `{}`",
                            added.name,
                            selector.written()
                        ),
                    )
                    .with(json!({"calls": listed(known)})));
                }
            }
        }
        if !values.decisions.is_empty() {
            let count = values.decisions.len();
            values.decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "the default cannot be written at {}; give each a value with sites: [{{in, value}}] on the added parameter, written as it is at that call; nothing was written",
                    counted(count, "call")
                ),
            )
            .with(json!({"count": count, "sites": values.decisions})));
        }

        let allowed = arguments.get("allowDropChange") == Some(&json!(true));
        let destructors = destructor_changes(&items, &changes, &targets, &values.built, allowed)?;

        let mut loose = 0;
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut kept = Vec::new();
        let mut probes = Vec::new();
        for (&file, plans) in &plans {
            let source = analysis.file(file).expect("file of a list").text();
            let mut cursor = 0;
            while let Some((&open, plan)) = plans.range(cursor..).next() {
                cursor = plan.close + 1;
                let passage = plan.render(source, plans, open)?;
                if passage.text == source[open as usize..plan.close as usize] {
                    continue;
                }
                loose += passage.loose;
                kept.extend(passage.kept.iter().map(|&(from, len, at)| Kept {
                    file,
                    from,
                    len,
                    edit_start: open,
                    offset: at,
                }));
                probes.extend(
                    passage
                        .probes
                        .into_iter()
                        .map(|(offset, len, label, id)| Probe {
                            file,
                            edit_start: open,
                            offset,
                            len,
                            label,
                            expect: id.map(|id| Expectation {
                                target: ResolvedUseTarget::Definition(id),
                                required: false,
                            }),
                        }),
                );
                edits.entry(file).or_default().push(TextEdit {
                    start: open,
                    end: plan.close,
                    text: passage.text,
                });
            }
        }

        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        let unchanged = edits.is_empty();
        options.introduced = introduced;
        options.probes = probes;
        options.kept = kept;
        let outcome = crate::edits::check_and_apply(
            program,
            analysis,
            file_changes(analysis, edits),
            options,
        );
        let unresolved = diagnostics_of(&outcome)
            .into_iter()
            .filter(|diagnostic| {
                ["E0201", "E0202", "E0706", "E0707"]
                    .iter()
                    .any(|code| diagnostic.contains(code))
                    && values
                        .foreign
                        .iter()
                        .any(|name| diagnostic.contains(&format!("'{name}'")))
            })
            .collect::<Vec<_>>();
        if !unresolved.is_empty() {
            return Err(Refusal::new(
                "needs-decision",
                "a name in an added argument does not resolve where it was put; write default as in the function's own module, or give those calls a value with sites: [{in, value}]; nothing was written",
            )
            .with(json!({"newDiagnostics": unresolved.iter().take(SHOWN_SITES).collect::<Vec<_>>()})));
        }
        let outcome = outcome?;

        let changed = !destructors.is_empty();
        let mut behaviour = destructors;
        if reordered > 0 {
            behaviour.push(format!(
                "{reordered} call sites move an argument that is not a literal, name or field path past another; its evaluation order changes"
            ));
        }
        if dropped > 0 {
            behaviour.push(format!(
                "{dropped} call sites drop an argument that is not a literal, name or field path; it is no longer evaluated"
            ));
        }
        if loose > 0 {
            behaviour.push(format!(
                "in {} a comment stayed where it was while the elements beside it changed places; check that it still fits",
                counted(loose, "list")
            ));
        }
        for (text, count) in values.evaluated.iter().take(SHOWN_SITES) {
            behaviour.push(format!(
                "`{text}` is evaluated at each call it is passed at ({count}), every time one runs, so its cost and any effect repeat"
            ));
        }
        let probed = outcome
            .iter()
            .find(|(key, _)| *key == "probed")
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Null);
        for (change_index, change) in changes.iter().enumerate() {
            for (index, added) in change.added.iter().enumerate() {
                let counts = &probed[caller_label(change_index, index)];
                let Some(sites) = counts["sites"].as_u64() else {
                    continue;
                };
                let differ = counts["differ"].as_u64().unwrap_or(0);
                let unrecorded = counts["unrecorded"].as_u64().unwrap_or(0);
                if differ == 0 && unrecorded == 0 {
                    continue;
                }
                behaviour.push(format!(
                    "the default `{}` for `{}` uses a name the function's module does not declare, so it means what each caller means by it: of {sites} calls, {differ} resolve it to a different declaration than the first and {unrecorded} to nothing recorded (a named constant or an unresolved name)",
                    added.default, added.name
                ));
            }
        }

        let rows = targets
            .iter()
            .take(SHOWN_FUNCTIONS)
            .map(|target| {
                let mut row = json!({"name": target.handle, "calls": target.calls});
                let dropped = target
                    .dropped()
                    .map(|index| target.parameters[index])
                    .collect::<Vec<_>>();
                if !dropped.is_empty() {
                    row["dropped"] = json!(dropped);
                }
                row
            })
            .collect::<Vec<_>>();
        let mut result = json!({"functions": targets.len(), "calls": sites.len()});
        if unchanged {
            result["note"] =
                json!("nothing to change: every function already has these parameters");
        }
        if !matched_names.is_empty() {
            result["matched"] = json!(matched_names);
        }
        result["changed"] = json!(rows);
        if targets.len() > SHOWN_FUNCTIONS {
            result["moreChanged"] = json!(targets.len() - SHOWN_FUNCTIONS);
        }
        if values.selected > 0 {
            result["selected"] = json!(values.selected);
        }
        if policy == "include" && !calls.written.is_empty() {
            result["includedUnverified"] = json!(calls.written.len());
            behaviour.push(format!(
                "{} changed in code the compiler could not check, such as a generic function nothing calls, so the new arguments there are not type-checked",
                counted(calls.written.len(), "call")
            ));
        }
        let unreached = targets
            .iter()
            .filter(|target| {
                let id = &target.declaration.id;
                !analysis.analysed_declaration(&id.module, id.owner.as_deref(), &id.name)
            })
            .map(|target| target.handle.clone())
            .collect::<Vec<_>>();
        if !unreached.is_empty() {
            behaviour.push(format!(
                "the compiler recorded no check of the bodies of {} of the changed functions: they are generic and nothing calls them, they have errors, or they run only at compile time",
                unreached.len()
            ));
        }
        if !behaviour.is_empty() {
            result["behaviour"] = json!(behaviour);
        }
        if changed {
            result["behaviourChanged"] = json!(true);
        }
        if !left.is_empty() {
            let labels = left
                .iter()
                .filter_map(|(file, start, ..)| {
                    let info = analysis.file(*file)?;
                    let token = info.tree()?.token_at_offset(*start)?;
                    let (line, column) = info.line_col(*start);
                    let within = enclosing_items(token.parent()).pop();
                    Some(format!(
                        "{}:{line}:{column} {}",
                        info.path,
                        within.unwrap_or_default()
                    ))
                })
                .collect();
            let mut affected = listed(labels);
            affected["note"] = json!(
                "places in code the compiler did not resolve that may call a changed function, left as they are; a call there no longer compiles, or passes its arguments in the old order"
            );
            result["possiblyAffected"] = affected;
        }
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
