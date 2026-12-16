//! `convert-to-method` and `convert-to-function`: a function whose parameter
//! is a struct becomes a method of it, and the other way round, with every
//! call.
//!
//! A method's receiver is its first argument (spec 6.4:7), so nothing else
//! about a call changes but when that argument is evaluated where it was not
//! the first one. A receiver that is lent has to be a place (6.4:27), which
//! an argument has not.

use super::bodies::{around, body_of, is_place, local_uses, receiver, slice};
use super::fields::{Items, code, counted, file_changes, label, listed, path_of, policy_argument};
use super::introduce::{
    descendants, exact_sites, item_removal, last_on_line, line_ending, line_indent,
};
use super::list_text::{List, comma_after, line_end};
use super::owned::Owned;
use super::paths::local_at;
use super::rewrite::{Rewrite, Sooner, sooner, unit_of};
use super::signature::{
    Call, Calls, Paths, argument_node, arguments_of, callee, functions_named, parenthesised,
    unresolved_because,
};
use super::*;
use crate::edits::Introduced;
use rue_compiler::unstable::{ResolvedDeclaration, ResolvedTypeSlot};
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;

/// The function that is converted, and the calls that change with it.
struct Converted<'a> {
    declaration: &'a ResolvedDeclaration,
    handle: String,
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    calls: Vec<Call<'a>>,
    /// Calls and names that may be ones, which stay as they are.
    left: Vec<(u32, u32, u32, &'static str)>,
    /// Constants that are only another name for it.
    aliases: Vec<(&'a FileInfo, SyntaxNode<'a>)>,
}

/// How a parameter takes its value.
fn mode_of(param: SyntaxNode<'_>) -> &'static str {
    let mode = direct_tokens(param).find_map(|token| match token.kind() {
        TokenKind::Borrow => Some("borrow "),
        TokenKind::Inout => Some("inout "),
        TokenKind::Comptime => Some("comptime "),
        _ => None,
    });
    mode.unwrap_or("")
}

impl<'a> Converted<'a> {
    fn find(
        analysis: &'a Analysis,
        items: &'a Items<'a>,
        written: &str,
        policy: &str,
    ) -> Result<Self, Refusal> {
        let mut found = functions_named(analysis, items, written)?.into_iter();
        let (Some(declaration), None) = (found.next(), found.next()) else {
            return Err(Refusal::new(
                "ambiguous",
                format!(
                    "`{written}` names several functions; convert them one by one, in a script if you like"
                ),
            ));
        };
        let handle = format!(
            "{}::{}",
            declaration.id.module.trim_start_matches('\0'),
            super::signature::item_name(&declaration.id)
        );
        let place = declaration.location;
        let info = place.and_then(|(file, ..)| analysis.file(file));
        let (Some(info), Some(node)) = (info, items.node(declaration)) else {
            let message = format!("the text of `{handle}` cannot be found");
            return Err(Refusal::new("no-tree", message));
        };
        let foreign = direct_tokens(node).any(|token| token.kind() == TokenKind::Extern);
        if foreign || body_of(node).is_none() {
            return Err(Refusal::new(
                "not-supported",
                format!("`{handle}` is not a plain function: it is `extern` or has no body"),
            ));
        }
        let paths = Paths {
            items,
            targets: HashMap::from([(&declaration.id, 0)]),
        };
        let calls = Calls::find(analysis, &paths, &[&handle])?;
        let mut left = calls.unknown.clone();
        if policy != "include" {
            left.extend(calls.written.iter().map(|call| {
                let (start, end) = callee(call.node).unwrap_or_default();
                let why = unresolved_because(analysis, call.info, start);
                (call.info.file, start, end, why)
            }));
            left.sort();
        }
        if policy == "refuse" && !left.is_empty() {
            let places = left.iter();
            let places =
                places.map(|(file, start, end, why)| (*file, *start, *end, (*why).to_owned()));
            let (rows, count, more) = grouped(analysis, places, 50, false);
            let mut detail = json!({"count": count, "calls": calls.written.len(), "sites": rows});
            if more > 0 {
                detail["more"] = json!(more);
            }
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "{} in code the compiler did not resolve may call `{handle}`; pass unverified: \"include\" to change the {} whose written name leads there and list the rest, or \"skip\" to leave all of them",
                    counted(count, "place"),
                    counted(calls.written.len(), "call"),
                ),
            )
            .with(detail));
        }
        let included = calls.written.iter().filter(|_| policy == "include");
        let mut seen = BTreeSet::new();
        let mut all = Vec::new();
        for call in calls.resolved.iter().chain(included) {
            let range = call.node.text_range();
            // Generic code calls it once for each type it is used with.
            if !seen.insert((call.info.file, range.start, range.end)) {
                continue;
            }
            if !matches!(call.node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
                return Err(Refusal::new(
                    "not-supported",
                    format!("`{handle}` is called in a type or an array's length"),
                )
                .with(json!({"site": label(call.info, call.node)})));
            }
            all.push(*call);
        }
        // One inside another first, which then takes its edits along.
        all.sort_by_key(|call| std::cmp::Reverse(call.node.text_range().start));
        let aliases = calls.named.iter().filter_map(|(file, start)| {
            let info = analysis.file(*file)?;
            let token = info.tree()?.token_at_offset(*start)?;
            Some((
                info,
                around(token.parent(), |kind| kind == SyntaxKind::Const)?,
            ))
        });
        let mut aliases = aliases.collect::<Vec<_>>();
        aliases.sort_by_key(|(info, node)| (info.file, node.text_range().start));
        aliases.dedup_by_key(|(info, node)| (info.file, node.text_range().start));
        Ok(Self {
            declaration,
            handle,
            info,
            node,
            calls: all,
            left,
            aliases,
        })
    }

    /// Refuse a call whose name means something else as well, in generic code
    /// that is used with several types.
    fn shared(
        &self,
        sites: &HashMap<(u32, u32), Vec<&Site>>,
        call: &Call<'a>,
    ) -> Result<(), String> {
        let name = callee(call.node).map(|(start, _)| (call.info.file, start));
        let here = name.and_then(|name| sites.get(&name));
        let other = here.into_iter().flatten().any(|site| {
            matches!(&site.target, ResolvedUseTarget::Definition(id) if *id != self.declaration.id)
        });
        if other {
            return Err("generic code calls a function of this name of other types too".to_owned());
        }
        Ok(())
    }
}

/// Where a tool cannot go on by itself.
#[derive(Default)]
struct Decisions(Vec<Value>);

impl Decisions {
    fn add(&mut self, info: &FileInfo, node: SyntaxNode<'_>, reason: String) {
        let (line, column) = info.line_col(node.text_range().start);
        self.0.push(
            json!({"site": label(info, node), "line": line, "column": column, "reason": reason}),
        );
    }

    fn check(mut self, what: &str) -> Result<(), Refusal> {
        let count = self.0.len();
        if count == 0 {
            return Ok(());
        }
        self.0.truncate(super::fields::SHOWN_SITES);
        Err(Refusal::new(
            "needs-decision",
            format!(
                "{what} at {}: {}; change that first; nothing was written",
                counted(count, "place"),
                super::fields::first_reason(&self.0)
            ),
        )
        .with(json!({"count": count, "sites": self.0})))
    }
}

/// Whether dropping the parameter at `index` of the converted function can
/// run a destructor: its type has or holds one, or cannot be told.
fn may_drop(
    items: &Items<'_>,
    converted: &Converted<'_>,
    index: usize,
    param: SyntaxNode<'_>,
) -> bool {
    super::bodies::written_type(param).is_none_or(|written| {
        let slot = ResolvedTypeSlot::Parameter(index as u32);
        let owned = Owned::declared(items, converted.declaration, slot, written);
        !owned.is_known() || owned.destructor(items).is_some()
    })
}

/// Whether the program says that the struct conforms to an interface, and
/// some interface asks for a method of this name. The compiler checks such a
/// promise only where something relies on it (spec 6.8:10).
fn promised(
    items: &Items<'_>,
    structure: SyntaxNode<'_>,
    id: &ResolvedDefinitionId,
    name: &str,
) -> bool {
    let is_word = |token: &SyntaxToken<'_>| token.text() == "is";
    let mut asserted = structure
        .tokens()
        .take_while(|token| token.kind() != TokenKind::LBrace)
        .any(|token| is_word(&token));
    let mut asked = false;
    for info in &items.analysis.files {
        let Some(tree) = info.tree() else { continue };
        for item in child_nodes(tree.root()) {
            match item.kind() {
                SyntaxKind::Conformance => {
                    let subject = item.tokens().take_while(|token| !is_word(token));
                    let path = subject
                        .filter(is_ident)
                        .map(|token| token.text())
                        .collect::<Vec<_>>();
                    let found = match items.path(&info.logical, &path) {
                        Some((found, [])) => items.structure(found),
                        _ => None,
                    };
                    asserted |= match found {
                        Some(found) => found == id,
                        None => path.last().is_some_and(|last| *last == &*id.name),
                    };
                }
                SyntaxKind::Interface => {
                    asked |= child_nodes(item)
                        .filter(|child| child.kind() == SyntaxKind::InterfaceRequirement)
                        .filter_map(|child| child.tokens().find(is_ident))
                        .any(|token| token.text() == name);
                }
                _ => {}
            }
        }
    }
    asserted && asked
}

/// The type parameter that the value `node` is of, where generic code calls
/// a method of whatever type it is used with.
fn generic_type<'t>(node: SyntaxNode<'t>) -> Option<&'t str> {
    if node.kind() != SyntaxKind::Path {
        return None;
    }
    let name = direct_tokens(node).find(is_ident)?;
    let param = local_at(node, name.text())?.name.parent();
    if param.kind() != SyntaxKind::Param {
        return None;
    }
    let path = path_of(super::bodies::written_type(param)?)?;
    let &[ty] = path.as_slice() else { return None };
    let function = around(param, super::bodies::is_function)?;
    child_nodes(function)
        .filter(|child| child.kind() == SyntaxKind::Param && mode_of(*child) == "comptime ")
        .filter_map(|child| direct_tokens(child).find(is_ident))
        .any(|token| token.text() == ty)
        .then_some(ty)
}

/// `name` is free for a declaration of the module of `info`.
fn check_free(items: &Items<'_>, info: &FileInfo, name: &str) -> Result<(), Refusal> {
    if items.get(&info.logical, name).is_none() {
        return Ok(());
    }
    Err(Refusal::new(
        "name-taken",
        format!(
            "{} already declares `{name}`; give the function another name with newName",
            info.path
        ),
    ))
}

/// Where `node` starts and ends with the comments directly above it and the
/// one behind it on its last line.
fn with_comments(text: &str, node: SyntaxNode<'_>) -> (u32, u32) {
    let end = node.text_range().end;
    let until = if last_on_line(text, end) {
        line_end(text, end)
    } else {
        end
    };
    let behind = text[end as usize..until as usize].trim_end().len() as u32;
    (super::db::extent_start(node), end + behind)
}

/// Check and write what `out` has, and add what came of it to `result`.
fn apply(
    program: &mut Program,
    analysis: &Analysis,
    arguments: &Map<String, Value>,
    mut converted: Converted<'_>,
    mut out: Rewrite,
    mut introduced: Vec<Introduced>,
    mut result: Value,
) -> ToolResult {
    out.keeps_comments(analysis)?;
    // An import of the function under its own name goes as well.
    for (info, node) in &converted.aliases {
        let range = node.text_range();
        let (start, end) = item_removal(info.text(), (range.start, range.end));
        out.gone(info, start);
        out.push(
            info.file,
            TextEdit {
                start,
                end,
                text: String::new(),
            },
        );
    }
    let imported = out.import(analysis);
    introduced.extend(imported.into_iter().map(|(file, name)| Introduced {
        name,
        scope: vec![(file, 0, u32::MAX)],
        member: false,
    }));
    let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
    options.introduced = introduced;
    options.clean = true;
    let edits = out.finish(&mut options);
    let changes = file_changes(analysis, edits);
    let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
    result["calls"] = json!(converted.calls.len());
    if !converted.aliases.is_empty() {
        let aliases = converted.aliases.iter();
        let aliases = aliases.map(|(info, node)| {
            let (line, _) = info.line_col(node.text_range().start);
            format!("{}:{line} {}", info.path, code(*node))
        });
        result["removedNames"] = listed(aliases.collect());
    }
    let left = std::mem::take(&mut converted.left);
    if !left.is_empty() {
        let rows = left.iter().filter_map(|(file, start, _, why)| {
            let info = analysis.file(*file)?;
            let node = info.tree()?.token_at_offset(*start)?.parent();
            Some(format!("{}: {why}", label(info, node)))
        });
        let mut rows = listed(rows.collect());
        rows["note"] = json!(
            "names that may be calls, in code the compiler did not check, left as they are; they no longer compile if something comes to use them"
        );
        result["possiblyAffected"] = rows;
    }
    for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
        result[key] = value;
    }
    Ok(result)
}

// --- convert-to-method -----------------------------------------------------------

/// The parameter that becomes `self`: its position, its node and its struct.
fn receiver_parameter<'a>(
    items: &Items<'a>,
    converted: &Converted<'a>,
    wanted: Option<&str>,
) -> Result<(usize, SyntaxNode<'a>, &'a ResolvedDefinitionId), Refusal> {
    let (info, node) = (converted.info, converted.node);
    let params = child_nodes(node)
        .filter(|child| child.kind() == SyntaxKind::Param)
        .collect::<Vec<_>>();
    let name = |param: SyntaxNode<'a>| direct_tokens(param).find(is_ident).map(|name| name.text());
    let structure = |param: SyntaxNode<'a>| {
        if mode_of(param) == "comptime " {
            return None;
        }
        let written = super::bodies::written_type(param)?;
        match items.path(&info.logical, &path_of(written)?)? {
            (found, []) => items.structure(found),
            _ => None,
        }
    };
    let names =
        || json!({"parameters": params.iter().map(|param| code(*param)).collect::<Vec<_>>()});
    if let Some(wanted) = wanted {
        let index = params.iter().position(|param| name(*param) == Some(wanted));
        let index = index.ok_or_else(|| {
            Refusal::new(
                "unknown-parameter",
                format!("`{}` has no parameter `{wanted}`", converted.handle),
            )
            .with(names())
        })?;
        let id = structure(params[index]).ok_or_else(|| {
            Refusal::new(
                "not-a-struct",
                format!(
                    "`{wanted}` is not of a struct of the program, and only a struct has methods"
                ),
            )
            .with(names())
        })?;
        return Ok((index, params[index], id));
    }
    let mut found = params.iter().enumerate();
    found
        .find_map(|(index, param)| Some((index, *param, structure(*param)?)))
        .ok_or_else(|| {
            Refusal::new(
                "not-a-struct",
                format!(
                    "no parameter of `{}` is of a struct of the program",
                    converted.handle
                ),
            )
            .with(names())
        })
}

pub(crate) fn convert_to_method_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "name")?;
    let policy = policy_argument(arguments)?;
    let wanted = arguments.get("self").and_then(Value::as_str);
    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let converted = Converted::find(analysis, &items, written, policy)?;
        let (info, node) = (converted.info, converted.node);
        let name = converted.declaration.id.name.to_string();
        let is_root = std::fs::canonicalize(program.root_path()).ok()
            == std::fs::canonicalize(&info.physical).ok();
        if converted.declaration.id.owner.is_some() || node.kind() != SyntaxKind::Function {
            return Err(Refusal::new(
                "not-a-function",
                format!("`{}` is a member of a type already", converted.handle),
            ));
        }
        if name == "main" && is_root {
            return Err(Refusal::new(
                "not-supported",
                "`main` is where the program starts, and has to stay a function",
            ));
        }
        // The compiler checks a method with a type parameter of its own and
        // then cannot build it (RUE-2706); this refusal can go with that.
        let generic = child_nodes(node).find(|child| {
            super::bodies::is_comptime(*child)
                && super::bodies::written_type(*child)
                    .is_none_or(|ty| !super::inline::PLAIN.contains(&code(ty)))
        });
        if let Some(generic) = generic {
            return Err(Refusal::new(
                "comptime-parameter",
                format!(
                    "`{}` takes `{}`, and the compiler cannot build a method with a type parameter of its own yet",
                    converted.handle,
                    code(generic)
                ),
            ));
        }
        let (index, param, id) = receiver_parameter(&items, &converted, wanted)?;
        let owner = id.name.to_string();
        refuse_foreign_target(&ResolvedUseTarget::Definition(id.clone()), analysis)?;
        let home = items.declaration(id);
        let structure = home
            .and_then(|home| items.node(home))
            .filter(|node| node.kind() == SyntaxKind::Struct)
            .ok_or_else(|| Refusal::new("no-declaration-site", "the struct has no text"))?;
        let home = home.expect("has a node");
        if home.id.module != converted.declaration.id.module {
            let to = home.id.module.trim_start_matches('\0');
            return Err(Refusal::new(
                "other-module",
                format!("`{owner}` is declared in {to}, and what the function names is found from its own module; move it there first (both can be steps of one script)"),
            )
            .with(json!({"first": {"tool": "move", "name": converted.handle, "to": to}})));
        }
        let taken = child_nodes(structure).any(|member| {
            member.kind() == SyntaxKind::Method
                && direct_tokens(member)
                    .find(is_ident)
                    .is_some_and(|token| token.text() == name)
        });
        if taken {
            return Err(Refusal::new(
                "name-taken",
                format!("`{owner}` already has a method `{name}`; rename one of them first"),
            ));
        }
        let mode = mode_of(param);
        let sites = exact_sites(analysis);
        let mut out = Rewrite::default();
        let mut decisions = Decisions::default();
        let mut notes = BTreeSet::new();

        // A function drops its parameters last to first, and `self` is the
        // first now.
        let params = child_nodes(node).filter(|child| child.kind() == SyntaxKind::Param);
        let passed = params.enumerate().filter(|(at, param)| {
            *at < index && mode_of(*param).is_empty() && may_drop(&items, &converted, *at, *param)
        });
        let passed = passed.map(|(_, param)| format!("`{}`", code(param)));
        let passed = passed.collect::<Vec<_>>();
        if mode.is_empty() && !passed.is_empty() && may_drop(&items, &converted, index, param) {
            notes.insert(format!(
                "MAY CHANGE: a function drops its parameters last to first, so `{}` is now dropped after {}, and both can have destructors",
                code(param),
                passed.join(", ")
            ));
        }

        // The parameter is `self` now, in the calls that the function makes too,
        // which take these edits along.
        let text = info.text();
        let tree = info
            .tree()
            .ok_or_else(|| Refusal::new("no-tree", "the file has no syntax tree"))?;
        let body = body_of(node).expect("has one");
        let binder = direct_tokens(param)
            .find(is_ident)
            .ok_or_else(|| Refusal::new("no-tree", "the parameter has no name"))?;
        for used in local_uses(tree, &[body]) {
            if used.bound_at() != binder.text_range().start {
                continue;
            }
            let range = used.token.text_range();
            let label = used.token.parent().kind() == SyntaxKind::FieldInit;
            out.push(
                info.file,
                TextEdit {
                    start: range.start,
                    end: range.end,
                    text: if label {
                        format!("{}: self", used.token.text())
                    } else {
                        "self".to_owned()
                    },
                },
            );
        }

        // `f(a, borrow x)` is `x.f(a)`.
        for call in &converted.calls {
            let text = call.info.text();
            let whole = call.node.text_range();
            let (Some((open, close, elements)), Some((start, end))) =
                (arguments_of(call.node), callee(call.node))
            else {
                return Err(Refusal::new("no-tree", "a call has no argument list"));
            };
            let argument = elements
                .get(index)
                .and_then(|element| argument_node(call.node, element));
            let Some(argument) = argument else {
                return Err(
                    Refusal::new("no-tree", "a call does not give the parameter a value")
                        .with(json!({"site": label(call.info, call.node)})),
                );
            };
            if let Err(reason) = converted.shared(&sites, call) {
                decisions.add(call.info, call.node, reason);
                continue;
            }
            let lent = !mode.is_empty();
            let gives_place = is_place(argument)
                || !super::signature::is_temporary(&items, Some(call.info), argument)
                    && argument.kind() != SyntaxKind::Literal;
            if lent && !gives_place {
                decisions.add(
                    call.info,
                    call.node,
                    format!(
                        "a method that takes `{mode}self` is called on a place, and `{}` is none; give it a `let` first",
                        super::fields::first_line(code(argument))
                    ),
                );
                continue;
            }
            let passed = elements[..index]
                .iter()
                .filter_map(|element| argument_node(call.node, element))
                .collect::<Vec<_>>();
            // Given away first, it cannot be read for another argument.
            if !lent
                && is_place(argument)
                && !super::fields::is_copy(structure)
                && let Some(root) = super::bodies::root_of(argument)
                && let Some(other) = passed
                    .iter()
                    .find(|node| node.tokens().any(|token| token.text() == root.text()))
            {
                decisions.add(
                    call.info,
                    call.node,
                    format!(
                        "`{}` would be evaluated before `{}`, and given away, so `{}` could not be used there; give that argument a `let` first",
                        super::fields::first_line(code(argument)),
                        super::fields::first_line(code(*other)),
                        root.text()
                    ),
                );
                continue;
            }
            // What is lent is the place itself (spec 4.10), and to name one
            // evaluates nothing; only an assignment in a block may come first.
            let assigns = |node: &SyntaxNode<'_>| {
                descendants(*node)
                    .iter()
                    .any(|inner| inner.kind() == SyntaxKind::Assign)
            };
            let named = descendants(argument).iter().all(|node| {
                matches!(
                    node.kind(),
                    SyntaxKind::Path | SyntaxKind::FieldAccess | SyntaxKind::Paren
                )
            });
            let moved: &[_] = if lent && named && !passed.iter().any(assigns) {
                &[]
            } else {
                &[argument]
            };
            match sooner(program, &items, call.info, moved, &passed)? {
                Sooner::Nothing => {}
                Sooner::Trap(traps) => notes.extend(traps),
                Sooner::Order(reason) => {
                    decisions.add(call.info, call.node, reason);
                    continue;
                }
            }
            let plain = matches!(
                argument.kind(),
                SyntaxKind::Path
                    | SyntaxKind::FieldAccess
                    | SyntaxKind::Index
                    | SyntaxKind::Call
                    | SyntaxKind::MethodCall
                    | SyntaxKind::Paren
            );
            let indent = line_indent(text, whole.start);
            let range = argument.text_range();
            let moved = out.take(call.info, (range.start, range.end), &indent);
            let mut new = String::from(if plain { "" } else { "(" });
            out.moved(call.info, whole.start, new.len(), &moved.pieces);
            new.push_str(&moved.text);
            new.push_str(if plain { "." } else { ")." });
            // The name is the function's here only if no constant renames it.
            if slice(call.info, (start, end)) == name {
                let named = [(start, end - start, 0)];
                out.moved(call.info, whole.start, new.len(), &named);
            }
            new.push_str(&name);
            new.push('(');
            out.gone(call.info, whole.start);
            out.push(
                call.info.file,
                TextEdit {
                    start: whole.start,
                    end: open,
                    text: new,
                },
            );
            let list = List {
                text,
                open,
                close,
                elements,
            };
            for edit in list.remove(index) {
                out.push(call.info.file, edit);
            }
        }
        decisions.check("the call cannot become a method's")?;

        // The function itself.
        let (open, close, elements) = parenthesised(node)
            .ok_or_else(|| Refusal::new("no-tree", "the function has no parameter list"))?;
        let own = elements[index];
        let list = List {
            text,
            open,
            close,
            elements,
        };
        if index == 0 {
            out.push(
                info.file,
                TextEdit {
                    start: own.start,
                    end: own.end,
                    text: format!("{mode}self"),
                },
            );
        } else {
            for edit in list.remove(index) {
                out.push(info.file, edit);
            }
            for edit in list.insert(0, &format!("{mode}self")) {
                out.push(info.file, edit);
            }
        }
        // A method has no `pub` of its own.
        if let Some(public) = direct_tokens(node).find(|token| token.kind() == TokenKind::Pub) {
            let range = public.text_range();
            let after = &text[range.end as usize..];
            let space = after.len() - after.trim_start().len();
            out.push(
                info.file,
                TextEdit {
                    start: range.start,
                    end: range.end + space as u32,
                    text: String::new(),
                },
            );
        }
        let range = node.text_range();
        let (from, until) = with_comments(text, node);
        let eol = line_ending(text, structure.text_range().start);
        let base = line_indent(text, structure.text_range().start);
        let indent = format!("{base}{}", unit_of(text));
        let moved = out.take(info, (from, until), &indent);
        let close = direct_tokens(structure)
            .filter(|token| token.kind() == TokenKind::RBrace)
            .last()
            .ok_or_else(|| Refusal::new("no-tree", "the struct has no braces"))?
            .text_range()
            .start;
        let inner = text[..close as usize].trim_end().len() as u32;
        let last = child_nodes(structure)
            .filter(|child| {
                matches!(
                    child.kind(),
                    SyntaxKind::Field | SyntaxKind::Method | SyntaxKind::AssocType
                )
            })
            .last();
        let mut at_end = String::new();
        if let Some(last) = last {
            let end = last.text_range().end;
            if last.kind() == SyntaxKind::Field && comma_after(text, end).is_none() {
                if inner == end {
                    at_end.push(',');
                } else {
                    out.insert(info.file, end, ",".to_owned());
                }
            }
            at_end.push_str(eol);
        }
        at_end.push_str(eol);
        at_end.push_str(&indent);
        out.moved(info, inner, at_end.len(), &moved.pieces);
        at_end.push_str(&moved.text);
        at_end.push_str(eol);
        at_end.push_str(&base);
        out.gone(info, inner);
        out.push(
            info.file,
            TextEdit {
                start: inner,
                end: close,
                text: at_end,
            },
        );
        let (start, end) = item_removal(text, (from, range.end));
        out.push(
            info.file,
            TextEdit {
                start,
                end,
                text: String::new(),
            },
        );

        let mut behaviour = notes.into_iter().collect::<Vec<_>>();
        let may_change = !behaviour.is_empty();
        if home.is_public && !converted.declaration.is_public {
            behaviour.push(format!(
                "`{name}` was private to its directory; a method has no visibility of its own, and can be called wherever there is a `{owner}`"
            ));
        }
        if converted.declaration.is_public {
            behaviour.push(format!(
                "Only this program was checked; other programs that call `{name}` of {} were not.",
                info.path
            ));
        }
        let everywhere = analysis.files.iter().filter(|info| info.editable);
        let introduced = vec![Introduced {
            name: name.clone(),
            scope: everywhere.map(|info| (info.file, 0, u32::MAX)).collect(),
            member: true,
        }];
        let result = json!({
            "from": converted.handle,
            "to": format!("{owner}.{name}"),
            "receiver": format!("{mode}self"),
            "behaviour": behaviour,
            "behaviourChanged": false,
            "behaviourMayChange": may_change,
        });
        let mut result = apply(
            program, analysis, arguments, converted, out, introduced, result,
        )?;
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

// --- convert-to-function ---------------------------------------------------------

/// `HttpRequest` as a variable is called: `http_request`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    let mut before = None::<char>;
    for c in name.chars() {
        if c.is_ascii_uppercase() && before.is_some_and(|before| before.is_ascii_lowercase()) {
            out.push('_');
        }
        out.push(c.to_ascii_lowercase());
        before = Some(c);
    }
    out
}

pub(crate) fn convert_to_function_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "name")?;
    let policy = policy_argument(arguments)?;
    let text_of = |key: &str| {
        let given = arguments.get(key).and_then(Value::as_str);
        match given {
            Some(name) if !valid_identifier(name) => Err(Refusal::new(
                "bad-name",
                format!("{key}: `{name}` is not an identifier"),
            )),
            _ => Ok(given),
        }
    };
    let (wanted, new_name) = (text_of("self")?, text_of("newName")?);
    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let converted = Converted::find(analysis, &items, written, policy)?;
        let (info, node) = (converted.info, converted.node);
        let old = converted.declaration.id.name.to_string();
        let name = new_name.unwrap_or(&old).to_owned();
        let structure = node
            .parent()
            .filter(|parent| parent.kind() == SyntaxKind::Struct);
        let own = receiver(node).filter(|_| node.kind() == SyntaxKind::Method);
        let (Some(structure), Some(own)) = (structure, own) else {
            return Err(Refusal::new(
                "not-a-method",
                format!(
                    "`{}` is not a method of a declared struct that takes `self`",
                    converted.handle
                ),
            ));
        };
        let owner = direct_tokens(structure)
            .find(is_ident)
            .and_then(|name| items.get(&info.logical, name.text()))
            .ok_or_else(|| Refusal::new("no-declaration-site", "the struct has no text"))?;
        let type_name = owner.id.name.to_string();
        check_free(&items, info, &name)?;
        if promised(&items, structure, &owner.id, &old) {
            return Err(Refusal::new(
                "conformance",
                format!(
                    "`{type_name}` is said to conform to an interface, and an interface asks for a method `{old}`; take the conformance or the requirement away first"
                ),
            ));
        }
        let text = info.text();
        let tree = info
            .tree()
            .ok_or_else(|| Refusal::new("no-tree", "the file has no syntax tree"))?;
        let body = body_of(node).expect("has one");

        // A name for `self` that nothing in the method has.
        let used = node
            .tokens()
            .filter(is_ident)
            .filter(|token| {
                previous_token(tree, *token).is_none_or(|before| before.kind() != TokenKind::Dot)
            })
            .map(|token| token.text())
            .chain([name.as_str()])
            .collect::<HashSet<_>>();
        let parameter = match wanted {
            Some(wanted) if used.contains(wanted) => {
                return Err(Refusal::new(
                    "name-taken",
                    format!(
                        "self: `{}` already uses the name `{wanted}`",
                        converted.handle
                    ),
                ));
            }
            Some(wanted) if items.get(&info.logical, wanted).is_some() => {
                return Err(Refusal::new(
                    "name-taken",
                    format!(
                        "self: {} declares `{wanted}`, which a parameter would hide",
                        info.path
                    ),
                ));
            }
            Some(wanted) => wanted.to_owned(),
            None => {
                let base = snake(&type_name);
                let names = std::iter::once(base.clone())
                    .chain((2..).map(|number| format!("{base}_{number}")));
                let mut names =
                    names.filter(|name| valid_identifier(name) && !used.contains(name.as_str()));
                names.next().expect("there is always another number")
            }
        };
        let before = previous_token(tree, own).map(|token| token.kind());
        let (mode, mutable) = match before {
            Some(TokenKind::Borrow) => ("borrow ", false),
            Some(TokenKind::Inout) => ("inout ", false),
            Some(TokenKind::Mut) => ("", true),
            _ => ("", false),
        };
        let sites = exact_sites(analysis);
        let mut out = Rewrite::default();
        let mut decisions = Decisions::default();

        // `self` and `Self` in the method, and in the calls it makes, which take
        // these edits along.
        for token in node.tokens() {
            let range = token.text_range();
            let new = match token.kind() {
                TokenKind::SelfType => {
                    // Not the struct that one written inside is.
                    let inner = around(token.parent(), |kind| {
                        matches!(
                            kind,
                            SyntaxKind::Struct | SyntaxKind::TypeLit | SyntaxKind::Enum
                        )
                    });
                    if inner.is_some_and(|inner| inner.text_range() != structure.text_range()) {
                        continue;
                    }
                    type_name.clone()
                }
                TokenKind::SelfValue if range.start == own.text_range().start => continue,
                TokenKind::SelfValue => {
                    // Not that of a struct written inside.
                    let method = around(token.parent(), super::bodies::is_function);
                    if method.and_then(receiver) != Some(own) {
                        continue;
                    }
                    parameter.clone()
                }
                _ => continue,
            };
            out.push(
                info.file,
                TextEdit {
                    start: range.start,
                    end: range.end,
                    text: new,
                },
            );
        }

        // `x.m(a)` is `m(borrow x, a)`.
        let public = owner.is_public;
        for call in &converted.calls {
            let source = call.info.text();
            let whole = call.node.text_range();
            let receiver = child_nodes(call.node)
                .next()
                .filter(|node| node.kind() != SyntaxKind::ArgList);
            let (Some((open, _, elements)), Some((start, end)), Some(receiver)) =
                (arguments_of(call.node), callee(call.node), receiver)
            else {
                return Err(Refusal::new("no-tree", "a call has no receiver")
                    .with(json!({"site": label(call.info, call.node)})));
            };
            if let Err(reason) = converted.shared(&sites, call) {
                decisions.add(call.info, call.node, reason);
                continue;
            }
            if let Some(ty) = generic_type(receiver) {
                let reason = format!(
                    "this is generic code, which calls `{old}` of any type `{ty}`; a function takes a `{type_name}` only"
                );
                decisions.add(call.info, call.node, reason);
                continue;
            }
            let reached = out.reach(&items, info, (&name, public), call.info, call.node);
            let path = match reached {
                Ok(path) => path,
                Err(reason) => {
                    decisions.add(call.info, call.node, reason);
                    continue;
                }
            };
            let range = receiver.text_range();
            let indent = line_indent(source, whole.start);
            let moved = out.take(call.info, (range.start, range.end), &indent);
            let mut new = path;
            if name == old {
                let at = new.len() - name.len();
                let named = [(start, end - start, 0)];
                out.moved(call.info, whole.start, at, &named);
            }
            new.push('(');
            new.push_str(mode);
            out.moved(call.info, whole.start, new.len(), &moved.pieces);
            new.push_str(&moved.text);
            if !elements.is_empty() {
                let blank = source[open as usize..].starts_with(char::is_whitespace);
                new.push_str(if blank { "," } else { ", " });
            }
            out.gone(call.info, whole.start);
            out.push(
                call.info.file,
                TextEdit {
                    start: whole.start,
                    end: open,
                    text: new,
                },
            );
        }
        decisions.check("the function cannot be called")?;

        // The method itself.
        let (_, _, elements) = parenthesised(node)
            .ok_or_else(|| Refusal::new("no-tree", "the method has no parameter list"))?;
        let first = elements[0];
        out.push(
            info.file,
            TextEdit {
                start: first.start,
                end: first.end,
                text: format!("{mode}{parameter}: {type_name}"),
            },
        );
        if mutable {
            let open = body.text_range().start + 1;
            let first = child_nodes(body).next();
            let lines = first
                .filter(|first| super::introduce::first_on_line(text, first.text_range().start));
            let front = match lines {
                Some(first) => format!(
                    "{}{}",
                    line_ending(text, open),
                    line_indent(text, first.text_range().start)
                ),
                None => " ".to_owned(),
            };
            out.insert(
                info.file,
                open,
                format!("{front}let mut {parameter} = {parameter};"),
            );
        }
        let keyword = direct_tokens(node)
            .find(|token| token.kind() == TokenKind::Fn)
            .ok_or_else(|| Refusal::new("no-tree", "the method has no `fn`"))?;
        if public {
            out.insert(info.file, keyword.text_range().start, "pub ".to_owned());
        }
        if name != old {
            let written = direct_tokens(node)
                .find(is_ident)
                .ok_or_else(|| Refusal::new("no-tree", "the method has no name"))?
                .text_range();
            out.push(
                info.file,
                TextEdit {
                    start: written.start,
                    end: written.end,
                    text: name.clone(),
                },
            );
        }
        let range = node.text_range();
        let (from, until) = with_comments(text, node);
        let outer = structure.text_range();
        let eol = line_ending(text, outer.start);
        let base = line_indent(text, outer.start);
        let moved = out.take(info, (from, until), &base);
        // After the struct, and what is left of its last line.
        let at = if last_on_line(text, outer.end) {
            line_end(text, outer.end)
        } else {
            outer.end
        };
        let mut new = format!("{eol}{eol}{base}");
        out.moved(info, at, new.len(), &moved.pieces);
        new.push_str(&moved.text);
        if at == outer.end && !last_on_line(text, outer.end) {
            new.push_str(eol);
        }
        out.insert(info.file, at, new);
        let (mut start, end) = item_removal(text, (from, range.end));
        // No blank line is left in front of the closing brace, or of comments
        // that stand there.
        let mut left = text[end as usize..].trim_start();
        while left.starts_with("//") {
            left = left
                .split_once('\n')
                .map_or("", |(_, rest)| rest.trim_start());
        }
        if left.starts_with('}') && text[..start as usize].ends_with('\n') {
            let kept = text[..start as usize].trim_end().len();
            let line = text[kept..].find('\n').map_or(0, |index| index + 1);
            start = start.min((kept + line) as u32);
        }
        // Nor a comma, on one line, behind what is the last field now.
        let mut text_left = String::new();
        let behind = text[..start as usize].trim_end();
        let rest = &text[end as usize..];
        if behind.ends_with(',')
            && rest.trim_start_matches(' ').starts_with('}')
            && !text[behind.len()..start as usize].contains('\n')
        {
            start = behind.len() as u32 - 1;
            if !rest.starts_with(' ') {
                text_left.push(' ');
            }
        }
        // With nothing but fields left, and those on the line of the opening
        // brace, the closing one joins them.
        let before = text[..start as usize].trim_end();
        let opened = &text[outer.start as usize..before.len()];
        let mut end = end;
        if left.len() == rest.trim_start().len()
            && left.starts_with('}')
            && before.len() < start as usize
            && opened.ends_with(',')
            && opened
                .rsplit('\n')
                .next()
                .is_some_and(|line| line.contains('{'))
        {
            start = before.len() as u32 - 1;
            end += (rest.len() - left.len()) as u32;
            text_left = " ".to_owned();
        }
        out.push(
            info.file,
            TextEdit {
                start,
                end,
                text: text_left,
            },
        );

        let mut behaviour = Vec::new();
        let mut may_change = false;
        if mutable {
            // It is dropped with the locals now, not with the parameters.
            let drops = |ty: &Owned<'_>| !ty.is_known() || ty.destructor(&items).is_some();
            let others = child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::Param && mode_of(*child).is_empty())
                .any(|param| {
                    super::bodies::written_type(param)
                        .is_none_or(|written| drops(&Owned::of(&items, &info.logical, written)))
                });
            if others && drops(&Owned::declaration(&items, owner)) {
                may_change = true;
                behaviour.push(format!(
                    "MAY CHANGE: `{parameter}` is a local of the function, so it is dropped before the parameters, which have destructors too"
                ));
            }
        }
        if public {
            behaviour.push(format!(
                "Only this program was checked; other programs that call `{type_name}.{old}` were not."
            ));
        }
        let introduced = vec![Introduced {
            name: name.clone(),
            scope: vec![(info.file, 0, u32::MAX)],
            member: false,
        }];
        let result = json!({
            "from": converted.handle,
            "to": format!(
                "{}::{name}",
                converted.declaration.id.module.trim_start_matches('\0')
            ),
            "parameter": format!("{mode}{parameter}: {type_name}"),
            "behaviour": behaviour,
            "behaviourChanged": false,
            "behaviourMayChange": may_change,
        });
        let mut result = apply(
            program, analysis, arguments, converted, out, introduced, result,
        )?;
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
