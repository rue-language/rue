//! `change-return-type`: give functions another return type, and say once
//! what becomes of the values they return and of the calls that get them
//! (ADR-0099 named refactorings).
//!
//! `wrap` and `call` are expressions with a hole. The text around the hole
//! is put around each returned value and around each call, so a call in a
//! returned value gets both, one inside the other. What was there stays
//! where it is, and the check compares what its names mean and, unless told
//! not to, what types its expressions are of.

use super::bodies::{Facts, around, body_of, is_expression, is_function, is_return, written_type};
use super::db::uses_tabs;
use super::fields::{
    Default, Home, Items, Localised, SHOWN_SITES, Written, code, counted, file_changes, label,
    listed, parse_type, policy_argument,
};
use super::inline::{Shape, ends_early, needs_parens, shape, starts_statement};
use super::introduce::{descendants, line_ending, line_indent};
use super::paths::names_given;
use super::signature::{
    Calls, Paths, callee, functions_named, item_name, parenthesised, unresolved_because,
};
use super::*;
use crate::edits::{Expectation, Kept, Probe, Typed};
use rue_compiler::unstable::{ResolvedDeclaration, ResolvedType};

/// Functions listed in a result before the rest are counted.
const SHOWN_FUNCTIONS: usize = 10;

// --- Templates --------------------------------------------------------------------------

/// What stands for the hole while a template is parsed.
const HOLE: &str = "rue_tool_hole";

/// An expression with one hole, written as in the changed function's module.
struct Template {
    /// The argument that gives it.
    what: String,
    default: Default,
    shape: Shape,
    /// The expression itself when it has no hole: what a function that gave
    /// nothing returns. `default` then evaluates the old value before it.
    alone: Option<Default>,
}

/// Where `hole` is in `text`, but for strings and comments.
fn holes(text: &str, hole: &str) -> Vec<usize> {
    let mut found = Vec::new();
    let mut quoted = false;
    let mut at = 0;
    while let Some(next) = text[at..].chars().next() {
        let rest = &text[at..];
        at += match next {
            '\\' if quoted => 1 + rest[1..].chars().next().map_or(0, char::len_utf8),
            '"' => {
                quoted = !quoted;
                1
            }
            '/' if !quoted && rest.starts_with("//") => rest.find('\n').unwrap_or(rest.len()),
            _ if !quoted && rest.starts_with(hole) => {
                found.push(at);
                hole.len()
            }
            _ => next.len_utf8(),
        };
    }
    found
}

/// The text around a hole, and the names in it that mean something.
#[derive(Clone, PartialEq, Eq)]
struct Around {
    before: String,
    after: String,
    /// Offset in `before`, or in `after` when the flag is set, the length and
    /// what the name must mean.
    names: Vec<(bool, u32, u32, ResolvedDefinitionId)>,
}

impl Template {
    fn parse(what: &str, hole: &str, text: &str) -> Result<Self, Refusal> {
        let bad = |message: String| Refusal::new("bad-arguments", format!("{what} {message}"));
        let given = holes(text, hole);
        let alone = given.is_empty() && what == "wrap" && !text.contains(HOLE);
        if given.len() != 1 && !alone || text.contains(HOLE) {
            return Err(bad(format!(
                "must be one Rue expression with one `{hole}` in it, not {}",
                given.len()
            )));
        }
        let parse = |text: &str| {
            Written::parse(what, text).map_err(|_| {
                bad(match alone {
                    true => "must be one Rue expression".to_owned(),
                    false => format!(
                        "must be one Rue expression with a `{hole}` where an expression can be"
                    ),
                })
            })
        };
        let alone = alone.then(|| parse(text)).transpose()?.map(Default::new);
        let written = parse(&match given.as_slice() {
            [at] => format!("{}{HOLE}{}", &text[..*at], &text[at + hole.len()..]),
            _ => format!("{{ {HOLE}; {text} }}"),
        })?;
        let node = written.node().expect("parsed");
        let stands = descendants(node)
            .into_iter()
            .any(|node| node.kind() == SyntaxKind::Path && code(node) == HOLE);
        if !stands {
            return Err(bad(format!("has `{hole}` where no value can be")));
        }
        Ok(Self {
            what: what.to_owned(),
            shape: shape(node),
            default: Default::new(written).binding(vec![HOLE.to_owned()]),
            alone,
        })
    }

    fn hole(&self) -> SyntaxNode<'_> {
        let node = self.default.written.node().expect("parsed");
        descendants(node)
            .into_iter()
            .find(|node| node.kind() == SyntaxKind::Path && code(*node) == HOLE)
            .expect("checked")
    }

    /// The text to put around `node` of `info`, or why a name does not reach.
    /// `inner` is how much the node's own text holds together.
    fn around(
        &mut self,
        home: Home<'_>,
        info: &FileInfo,
        node: SyntaxNode<'_>,
        inner: Shape,
    ) -> Result<(Around, Vec<String>), String> {
        let start = node.text_range().start;
        let localised = self.default.at(home, info, start)?;
        let foreign = localised.foreign.clone();
        let within = needs_parens(self.hole(), inner);
        let outside = needs_parens(node, self.shape)
            || starts_statement(node) && ends_early(&localised.text, self.shape);
        let localised = localised.laid_out(info.text(), start);
        Ok((split(localised, within, outside), foreign))
    }

    /// What a function that gave nothing returns: the template with `()` for
    /// the value, at `offset` of `info` and laid
    /// out as what is at `beside`.
    fn of_unit(
        &mut self,
        home: Home<'_>,
        info: &FileInfo,
        (offset, beside): (u32, u32),
    ) -> Result<(Around, Vec<String>), String> {
        if let Some(alone) = &mut self.alone {
            let localised = alone.at(home, info, offset)?;
            let foreign = localised.foreign.clone();
            let written = localised.laid_out(info.text(), beside);
            let names = written.names.into_iter();
            let names = names.map(|(offset, len, id)| (false, offset as u32, len as u32, id));
            let around = Around {
                before: written.text,
                after: String::new(),
                names: names.collect(),
            };
            return Ok((around, foreign));
        }
        let localised = self.default.at(home, info, offset)?;
        let foreign = localised.foreign.clone();
        let mut found = split(localised.laid_out(info.text(), beside), false, false);
        let at = found.before.len() as u32 + 2;
        found.before.push_str("()");
        found.before.push_str(&std::mem::take(&mut found.after));
        for (after, offset, ..) in &mut found.names {
            if std::mem::take(after) {
                *offset += at;
            }
        }
        Ok((found, foreign))
    }
}

fn split(written: Localised, within: bool, outside: bool) -> Around {
    let at = written.text.find(HOLE).expect("one hole");
    let end = at + HOLE.len();
    let (inner, outer) = (
        if within { ("(", ")") } else { ("", "") },
        if outside { ("(", ")") } else { ("", "") },
    );
    let names = written.names.into_iter().map(|(offset, len, id)| {
        let after = offset >= end;
        let offset = if after {
            offset - end + inner.1.len()
        } else {
            offset + outer.0.len()
        };
        (after, offset as u32, len as u32, id)
    });
    Around {
        before: format!("{}{}{}", outer.0, &written.text[..at], inner.0),
        after: format!("{}{}{}", inner.1, &written.text[end..], outer.1),
        names: names.collect(),
    }
}

// --- Returned values ------------------------------------------------------------------------

/// What a function whose type changes returns, and where.
#[derive(Default)]
struct Returned<'a> {
    /// Expressions whose value is returned.
    values: Vec<SyntaxNode<'a>>,
    /// The `return`s of a function that returns nothing.
    bare: Vec<SyntaxNode<'a>>,
    /// Whether the end of the body is reached and returns `()`.
    falls: bool,
    /// The `?`s, which return what they find as it is.
    early: usize,
    /// What has the function's type without being such a value: a branch, or
    /// what they are branches of.
    joined: Vec<SyntaxNode<'a>>,
}

impl<'a> Returned<'a> {
    fn find(body: SyntaxNode<'a>, unit: bool, facts: &Facts) -> Self {
        let mut found = Self::default();
        let own = |node: SyntaxNode<'a>| {
            around(node, is_function).and_then(body_of) == Some(body) && node != body
        };
        for node in descendants(body).into_iter().filter(|node| own(*node)) {
            match node.kind() {
                SyntaxKind::Jump if is_return(node) => match child_nodes(node).next() {
                    Some(value) => found.leaves(value, facts),
                    None => found.bare.push(node),
                },
                SyntaxKind::Try => found.early += 1,
                _ => {}
            }
        }
        if unit {
            found.joined.push(body);
            found.falls = child_nodes(body)
                .last()
                .is_none_or(|last| !leaves_early(last) && !never(facts, last));
        } else {
            found.leaves(body, facts);
        }
        found
    }

    /// The expressions `node` gives the value of one of.
    fn leaves(&mut self, node: SyntaxNode<'a>, facts: &Facts) {
        let parts = match node.kind() {
            SyntaxKind::Block => child_nodes(node).last().into_iter().collect(),
            SyntaxKind::If => child_nodes(node).skip(1).collect(),
            SyntaxKind::Match => {
                let arms = child_nodes(node).filter(|child| child.kind() == SyntaxKind::MatchArm);
                let arms = arms.collect::<Vec<_>>();
                // An arm's type is recorded at its pattern.
                let pattern = |arm: &SyntaxNode<'a>| child_nodes(*arm).next();
                self.joined.extend(arms.iter().filter_map(pattern));
                arms.into_iter()
                    .filter_map(|arm| child_nodes(arm).last())
                    .collect()
            }
            SyntaxKind::PrefixedBlock if node.first_token().text() == "checked" => {
                child_nodes(node).last().into_iter().collect::<Vec<_>>()
            }
            _ => {
                if is_expression(node) && node.kind() != SyntaxKind::Jump && !never(facts, node) {
                    self.values.push(node);
                }
                return;
            }
        };
        self.joined.push(node);
        for part in parts {
            self.leaves(part, facts);
        }
    }
}

/// Whether the statement `node` is a `return`, `break` or `continue`.
fn leaves_early(node: SyntaxNode<'_>) -> bool {
    match node.kind() {
        SyntaxKind::ExprStatement => child_nodes(node).next().is_some_and(leaves_early),
        SyntaxKind::Jump => true,
        _ => false,
    }
}

/// Whether evaluating `node` never ends, as the compiler found.
fn never(facts: &Facts, node: SyntaxNode<'_>) -> bool {
    let node = match node.kind() {
        SyntaxKind::ExprStatement => child_nodes(node).next().unwrap_or(node),
        _ => node,
    };
    facts.expression(node).is_some_and(|types| {
        let never = |ty: &ResolvedType| matches!(ty, ResolvedType::Builtin(name) if &**name == "!");
        types.iter().all(|ty| never(&ty.ty))
    })
}

// --- The edits ---------------------------------------------------------------------------------

/// Text to put around code, from the inside out.
#[derive(Default)]
struct Wraps {
    /// For each piece of code its file, range and, so that a call is inside
    /// the value it is, its rank.
    around: BTreeMap<(u32, u32, u32, u8), Around>,
}

/// The text inserted at one place, and what is known of it.
#[derive(Default)]
struct Inserted {
    text: String,
    names: Vec<(u32, u32, ResolvedDefinitionId)>,
    seams: Vec<u32>,
    opens: bool,
}

impl Inserted {
    fn push(&mut self, text: &str, names: impl Iterator<Item = (u32, u32, ResolvedDefinitionId)>) {
        let at = self.text.len() as u32;
        self.seams.push(at);
        self.names
            .extend(names.map(|(offset, len, id)| (offset + at, len, id)));
        self.text.push_str(text);
    }
}

impl Wraps {
    fn inserted(&self) -> BTreeMap<(u32, u32), Inserted> {
        let mut all: BTreeMap<(u32, u32), Inserted> = BTreeMap::new();
        let named = |wrap: &Around, wanted: bool| {
            let names = wrap.names.clone().into_iter();
            names
                .filter(move |(after, ..)| *after == wanted)
                .map(|(_, offset, len, id)| (offset, len, id))
        };
        // What ends somewhere is closed from the inside out, then what starts
        // there is opened from the outside in.
        let mut closing = self.around.iter().collect::<Vec<_>>();
        closing.sort_by_key(|((file, start, end, rank), _)| {
            (*file, *end, std::cmp::Reverse(*start), *rank)
        });
        for ((file, _, end, _), wrap) in closing {
            let here = all.entry((*file, *end)).or_default();
            here.push(&wrap.after, named(wrap, true));
        }
        let mut opening = self.around.iter().collect::<Vec<_>>();
        opening.sort_by_key(|((file, start, end, rank), _)| {
            let outer = std::cmp::Reverse((*end, *rank));
            (*file, *start, outer)
        });
        for ((file, start, ..), wrap) in opening {
            let here = all.entry((*file, *start)).or_default();
            here.opens = true;
            here.push(&wrap.before, named(wrap, false));
        }
        all
    }
}

const CALL: u8 = 0;
const VALUE: u8 = 1;

/// A function whose type changes.
struct Target<'a> {
    declaration: &'a ResolvedDeclaration,
    handle: String,
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    values: usize,
    calls: usize,
}

fn site(info: &FileInfo, node: SyntaxNode<'_>) -> (Value, Value) {
    let (line, column) = info.line_col(node.text_range().start);
    (
        json!({"site": label(info, node), "line": line, "column": column}),
        json!([[info.path, [line, column, info.line_text(line, column)]]]),
    )
}

pub(crate) fn change_return_type_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let names = names_given(arguments, "name")?;
    let ty = string_arg(arguments, "type")?.trim();
    let policy = policy_argument(arguments)?;
    parse_type("type", ty)?;
    let flag = |name: &str| arguments.get(name) == Some(&json!(true));
    let text = |name: &str| arguments.get(name).and_then(Value::as_str);
    let template = |what: &str, hole: &str, text: Option<&str>| {
        text.map(|text| Template::parse(what, hole, text))
            .transpose()
    };
    template("wrap", "$value", text("wrap"))?;
    template("call", "$call", text("call"))?;
    let sites = arguments.get("sites").and_then(Value::as_array);
    let mut sites = sites
        .into_iter()
        .flatten()
        .enumerate()
        .map(|(index, entry)| {
            let text = |key: &str| {
                entry.get(key).and_then(Value::as_str).ok_or_else(|| {
                    let message = format!("sites[{index}].{key} must be a string");
                    Refusal::new("bad-arguments", message)
                })
            };
            let what = format!("sites[{index}].value");
            Ok((
                SiteSelector::parse(text("in")?)?,
                Template::parse(&what, "$call", text("value")?)?,
                0usize,
            ))
        })
        .collect::<Result<Vec<_>, Refusal>>()?;

    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let mut targets: Vec<Target<'_>> = Vec::new();
        let mut matched = Vec::new();
        let mut paths = Paths {
            items: &items,
            targets: HashMap::new(),
        };
        for name in &names {
            let found = functions_named(analysis, &items, name)?;
            if name.contains(['*', '?']) {
                matched.push(json!({"name": name, "functions": found.len()}));
            }
            for declaration in found {
                if paths.targets.contains_key(&declaration.id) {
                    continue;
                }
                let handle = format!(
                    "{}::{}",
                    declaration.id.module.trim_start_matches('\0'),
                    item_name(&declaration.id)
                );
                let place = declaration.location;
                let info = place.and_then(|(file, ..)| analysis.file(file));
                let (Some(info), Some(node)) = (info, items.node(declaration)) else {
                    let message = format!("the text of `{handle}` cannot be found");
                    return Err(Refusal::new("no-tree", message));
                };
                paths.targets.insert(&declaration.id, targets.len());
                targets.push(Target {
                    declaration,
                    handle,
                    info,
                    node,
                    values: 0,
                    calls: 0,
                });
            }
        }

        // The calls.
        let handles = targets.iter().map(|target| target.handle.as_str());
        let calls = Calls::find(analysis, &paths, &handles.collect::<Vec<_>>())?;
        let mut left = calls.unknown.clone();
        if policy != "include" {
            left.extend(calls.written.iter().map(|call| {
                let (start, end) = callee(call.node).unwrap_or_default();
                let why = unresolved_because(analysis, call.info, start);
                (call.info.file, start, end, why)
            }));
            left.sort();
        }
        let rewrites_calls = text("call").is_some() || !sites.is_empty();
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
                    "{} in code the compiler did not resolve may call a function whose type changes; pass unverified: \"include\" to change the {} whose written name leads there and list the rest, or \"skip\" to leave all of them",
                    counted(count, "place"),
                    counted(calls.written.len(), "call"),
                ),
            )
            .with(detail));
        }
        let included = calls.written.iter().filter(|_| policy == "include");
        let mut called = BTreeMap::new();
        for call in calls.resolved.iter().chain(included) {
            if !matches!(call.node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
                return Err(Refusal::new(
                    "not-supported",
                    format!(
                        "`{}` is called in a type or an array's length",
                        targets[call.target].handle
                    ),
                )
                .with(site(call.info, call.node).1));
            }
            let range = call.node.text_range();
            let key = (call.info.file, range.start, range.end);
            // A generic's body calls a different function for each type it is
            // used with, from one piece of text.
            let each = called
                .entry(key)
                .or_insert((call.info, call.node, BTreeSet::new()));
            each.2.insert(call.target);
        }

        // The compiler's facts about every function something changes in.
        let mut functions = BTreeMap::new();
        for target in &targets {
            let start = target.node.text_range().start;
            functions.insert((target.info.file, start), (target.info, target.node));
        }
        for (info, node, _) in called.values() {
            if let Some(function) = around(*node, is_function) {
                let start = function.text_range().start;
                functions.insert((info.file, start), (*info, function));
            }
        }
        functions.retain(|_, (_, function)| body_of(*function).is_some());
        let places = functions.values().copied().collect::<Vec<_>>();
        let facts = Facts::several(program, analysis, &places)?;
        let facts = functions.keys().copied().zip(facts);
        let facts = facts.collect::<BTreeMap<_, _>>();

        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        let mut wraps = Wraps::default();
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut inserted: BTreeMap<(u32, u32), Inserted> = BTreeMap::new();
        let mut other: BTreeMap<u32, HashSet<(u32, u32)>> = BTreeMap::new();
        let mut decisions = Vec::new();
        let mut foreign: BTreeSet<(String, String)> = BTreeSet::new();
        let mut early = Vec::new();
        let mut templates: HashMap<u32, (Option<Template>, Option<Template>)> = HashMap::new();
        let home = |info| Home {
            items: &items,
            info,
            open: true,
        };
        let undecided = |what: &str, info: &FileInfo, node: SyntaxNode<'_>, reason: String| {
            let mut row = site(info, node).0;
            row["argument"] = json!(what);
            row["reason"] = json!(reason);
            row
        };
        let unchanged = |target: &Target<'_>| {
            let written = written_type(target.node).map_or("()", code);
            written == ty
        };
        if text("wrap").is_none() && !rewrites_calls && targets.iter().all(unchanged) {
            return Ok(json!({
                "functions": targets.len(),
                "note": "nothing to change: every function already returns that type",
            }));
        }
        for target in &mut targets {
            let info = target.info;
            let range = target.node.text_range();
            let Some(body) = body_of(target.node) else {
                return Err(Refusal::new(
                    "not-supported",
                    format!("`{}` has no body", target.handle),
                ));
            };
            let written = written_type(target.node);
            let accessor = written.is_some_and(|written| {
                previous_token(info.tree().expect("parsed"), written.first_token())
                    .is_some_and(|token| matches!(token.text(), "borrow" | "inout"))
            });
            if accessor {
                return Err(Refusal::new(
                    "not-supported",
                    format!("`{}` lends a place and returns no value", target.handle),
                )
                .with(site(info, target.node).1));
            }
            let edit = match written {
                Some(written) => {
                    let range = written.text_range();
                    Some(TextEdit {
                        start: range.start,
                        end: range.end,
                        text: ty.to_owned(),
                    })
                }
                None if ty == "()" => None,
                None => {
                    let (_, close, _) = parenthesised(target.node).ok_or_else(|| {
                        let message = format!("`{}` has no parameter list", target.handle);
                        Refusal::new("no-tree", message)
                    })?;
                    Some(TextEdit {
                        start: close + 1,
                        end: close + 1,
                        text: format!(" -> {ty}"),
                    })
                }
            };
            // The old type's names are gone, and none became another.
            options.kept.extend(edit.iter().map(|edit| Kept {
                file: info.file,
                from: edit.end,
                len: 0,
                edit_start: edit.start,
                offset: 0,
            }));
            let differs =
                |edit: &TextEdit| info.text()[edit.start as usize..edit.end as usize] != edit.text;
            edits
                .entry(info.file)
                .or_default()
                .extend(edit.filter(differs));

            let unit = written.is_none_or(|written| code(written) == "()");
            let facts = &facts[&(info.file, range.start)];
            let returned = Returned::find(body, unit, facts);
            let other = other.entry(info.file).or_default();
            other.extend(returned.joined.iter().map(|node| {
                let range = node.text_range();
                (range.start, range.end)
            }));
            let per_home = templates.entry(info.file);
            let (wrap, call) = match per_home {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => entry.insert((
                    template("wrap", "$value", text("wrap"))?,
                    template("call", "$call", text("call"))?,
                )),
            };
            target.values =
                returned.values.len() + returned.bare.len() + usize::from(returned.falls);
            let Some(wrap) = wrap else { continue };
            if wrap.alone.is_some() && !unit {
                return Err(Refusal::new(
                    "bad-arguments",
                    format!(
                        "wrap has no `$value`, and what `{}` returns now would be lost; to lose it, write `{{ let _old = $value; .. }}`",
                        target.handle
                    ),
                ));
            }
            if returned.early > 0 {
                early.push((target.handle.clone(), returned.early));
            }
            for value in &returned.values {
                let range = value.text_range();
                // A call that is returned gets the text around it first.
                let own = match called.contains_key(&(info.file, range.start, range.end)) {
                    true if !sites.is_empty() => Shape::Compound,
                    true => call.as_ref().map_or(Shape::Atom, |call| call.shape),
                    false => shape(*value),
                };
                match wrap.around(home(info), info, *value, own) {
                    Ok((text, names)) => {
                        foreign.extend(names.into_iter().map(|name| (wrap.what.clone(), name)));
                        let key = (info.file, range.start, range.end, VALUE);
                        wraps.around.insert(key, text);
                    }
                    Err(reason) => decisions.push(undecided("wrap", info, *value, reason)),
                }
            }
            for node in &returned.bare {
                let at = node.text_range().end;
                match wrap.of_unit(home(info), info, (at, at)) {
                    Ok((text, names)) => {
                        foreign.extend(names.into_iter().map(|name| (wrap.what.clone(), name)));
                        let here = inserted.entry((info.file, at)).or_default();
                        here.push(" ", std::iter::empty());
                        let names = text.names.into_iter();
                        here.push(&text.before, names.map(|(_, at, len, id)| (at, len, id)));
                    }
                    Err(reason) => decisions.push(undecided("wrap", info, *node, reason)),
                }
            }
            if returned.falls {
                let last = child_nodes(body).last();
                let close = body.last_token().text_range().start;
                let beside = last.map_or(close, |last| last.text_range().start);
                let at = last.map_or(body.text_range().start + 1, |last| last.text_range().end);
                match wrap.of_unit(home(info), info, (close, beside)) {
                    Ok((mut text, names)) => {
                        foreign.extend(names.into_iter().map(|name| (wrap.what.clone(), name)));
                        // A value without a `;` is now a statement.
                        let ends = last
                            .is_some_and(|last| is_expression(last) && shape(last) != Shape::Block);
                        let source = info.text();
                        let open = body.text_range().start;
                        let one_line = !source[open as usize..close as usize].contains('\n');
                        let lead = if one_line {
                            " ".to_owned()
                        } else {
                            let own = last.map(|last| line_indent(source, last.text_range().start));
                            let deeper = if uses_tabs(source) { "\t" } else { "    " };
                            let indent = own.unwrap_or_else(|| {
                                format!("{}{deeper}", line_indent(source, open))
                            });
                            format!("{}{indent}", line_ending(source, open))
                        };
                        let here = inserted.entry((info.file, at)).or_default();
                        here.push(if ends { ";" } else { "" }, std::iter::empty());
                        here.push(&lead, std::iter::empty());
                        // `{}` and `{ f(); }` alike end in a space.
                        if one_line && at == close {
                            text.before.push(' ');
                        }
                        let names = text.names.into_iter();
                        here.push(&text.before, names.map(|(_, at, len, id)| (at, len, id)));
                    }
                    Err(reason) => decisions.push(undecided("wrap", info, target.node, reason)),
                }
            }
        }

        let mut rewritten = 0;
        for ((file, start, end), (info, node, of)) in &called {
            for target in of {
                targets[*target].calls += 1;
            }
            other.entry(*file).or_default().insert((*start, *end));
            let enclosing = enclosing_items(*node);
            let mut chosen = None;
            for (index, (selector, _, used)) in sites.iter_mut().enumerate() {
                if selector.selects(info, &enclosing) {
                    *used += 1;
                    chosen = Some(index);
                }
            }
            let mut texts = Vec::new();
            for target in of {
                let target = &targets[*target];
                let result = match chosen {
                    // Written as it is at the call.
                    Some(index) => sites[index].1.around(home(info), info, *node, Shape::Atom),
                    None => {
                        let (_, call) = templates.get_mut(&target.info.file).expect("parsed");
                        let Some(call) = call else { continue };
                        call.around(home(target.info), info, *node, Shape::Atom)
                    }
                };
                match result {
                    Ok((text, names)) => {
                        let what = match chosen {
                            Some(index) => sites[index].1.what.clone(),
                            None => "call".to_owned(),
                        };
                        foreign.extend(names.into_iter().map(|name| (what.clone(), name)));
                        if !texts.contains(&text) {
                            texts.push(text);
                        }
                    }
                    Err(reason) => {
                        decisions.push(undecided("call", info, *node, reason));
                        break;
                    }
                }
            }
            if texts.len() > 1 {
                return Err(Refusal::new(
                    "conflicting-calls",
                    "one call reaches several of the functions, and `call` is written differently for them",
                )
                .with(site(info, *node).1));
            }
            if let Some(text) = texts.pop() {
                rewritten += 1;
                wraps.around.insert((*file, *start, *end, CALL), text);
            }
        }
        if let Some((selector, template, _)) = sites.iter().find(|(.., used)| *used == 0) {
            let known = called.values().map(|(info, node, _)| label(info, *node));
            return Err(Refusal::new(
                "no-such-site",
                format!(
                    "{}: no call it applies to is written in `{}`",
                    template.what,
                    selector.written()
                ),
            )
            .with(json!({"calls": listed(known.collect())})));
        }
        if !decisions.is_empty() {
            let count = decisions.len();
            decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "a name in wrap or call does not reach {}; write it so that it does, or give a call its own text with sites: [{{in, value}}]; nothing was written",
                    counted(count, "place")
                ),
            )
            .with(json!({"count": count, "sites": decisions})));
        }

        for (place, text) in wraps.inserted() {
            // Nothing else is put where a value or a call starts or ends but
            // what follows the last statement.
            let here = inserted.entry(place).or_default();
            let after = std::mem::replace(here, text);
            let names = after.names;
            let (at, seams) = (here.text.len() as u32, after.seams);
            here.text.push_str(&after.text);
            here.seams.extend(seams.into_iter().map(|seam| seam + at));
            here.names.extend(
                names
                    .into_iter()
                    .map(|(offset, len, id)| (offset + at, len, id)),
            );
        }
        let mut seams: BTreeMap<u32, BTreeMap<u32, Vec<u32>>> = BTreeMap::new();
        for ((file, at), here) in inserted {
            if here.text.is_empty() {
                continue;
            }
            for (offset, len, id) in here.names {
                // A module's own name leaves nothing to compare.
                if matches!(id.kind, "function" | "struct") {
                    options.probes.push(Probe {
                        file,
                        edit_start: at,
                        offset,
                        len,
                        label: id.name.to_string(),
                        expect: Some(Expectation {
                            target: ResolvedUseTarget::Definition(id),
                            required: false,
                        }),
                    });
                }
            }
            if here.opens {
                options.kept.push(Kept {
                    file,
                    from: at,
                    len: 1,
                    edit_start: at,
                    offset: here.text.len() as u32,
                });
            }
            let mut inner = here.seams;
            inner.push(here.text.len() as u32);
            inner.dedup();
            seams.entry(file).or_default().insert(at, inner);
            edits.entry(file).or_default().push(TextEdit {
                start: at,
                end: at,
                text: here.text,
            });
        }
        for edits in edits.values_mut() {
            edits.sort_by_key(|edit| (edit.start, edit.end));
        }
        let retyped = flag("allowTypeChange");
        if !retyped {
            for ((file, start), facts) in &facts {
                let (_, function) = functions[&(*file, *start)];
                let body = body_of(function).expect("kept").text_range();
                options.typed.push(Typed {
                    file: *file,
                    body: (body.start, body.end),
                    facts: facts.bodies.clone(),
                    other: other.get(file).cloned().unwrap_or_default(),
                    seams: seams.get(file).cloned().unwrap_or_default(),
                });
            }
        }
        let outcome = crate::edits::check_and_apply(
            program,
            analysis,
            file_changes(analysis, edits),
            options,
        );
        let outcome = outcome.map_err(|mut refusal| {
            if refusal.reason == "type-change" {
                refusal.message.push_str(
                    ", keep the old type with wrap or call, or pass allowTypeChange: true if it is meant",
                );
            }
            refusal
        })?;

        let mut behaviour = Vec::new();
        if retyped {
            behaviour.push("the types of the code around the values and the calls were not compared (allowTypeChange): arithmetic there may now be of another type".to_owned());
        }
        if !early.is_empty() {
            let count = early.iter().map(|(_, count)| count).sum::<usize>();
            let functions = early
                .iter()
                .take(3)
                .map(|(handle, _)| format!("`{handle}`"));
            behaviour.push(format!(
                "{} in {} still returns what it finds as it is, without wrap: check that this is what the new type should say",
                counted(count, "`?`"),
                functions.collect::<Vec<_>>().join(", "),
            ));
        }
        for (what, name) in foreign.iter().take(SHOWN_SITES) {
            behaviour.push(format!(
                "`{name}` in {what} is not declared in the function's module, so it means what is called so at each place"
            ));
        }
        if policy == "include" && !calls.written.is_empty() {
            behaviour.push(format!(
                "{} changed in code the compiler could not check, such as a generic function nothing calls, so the new text there is not type-checked",
                counted(calls.written.len(), "call")
            ));
        }
        let unreached = targets.iter().filter(|target| {
            let id = &target.declaration.id;
            !analysis.analysed_declaration(&id.module, id.owner.as_deref(), &id.name)
        });
        let unreached = unreached.count();
        if unreached > 0 {
            behaviour.push(format!(
                "the compiler recorded no check of the bodies of {unreached} of the changed functions: they are generic and nothing calls them, they have errors, or they run only at compile time"
            ));
        }
        let rows = targets.iter().take(SHOWN_FUNCTIONS).map(
            |target| json!({"name": target.handle, "values": target.values, "calls": target.calls}),
        );
        let mut result = json!({
            "functions": targets.len(),
            "calls": called.len(),
            "rewrittenCalls": rewritten,
            "changed": rows.collect::<Vec<_>>(),
        });
        if !matched.is_empty() {
            result["matched"] = json!(matched);
        }
        if targets.len() > SHOWN_FUNCTIONS {
            result["moreChanged"] = json!(targets.len() - SHOWN_FUNCTIONS);
        }
        if !behaviour.is_empty() {
            result["behaviour"] = json!(behaviour);
        }
        if !left.is_empty() {
            let labels = left.iter().filter_map(|(file, start, ..)| {
                let info = analysis.file(*file)?;
                let token = info.tree()?.token_at_offset(*start)?;
                let (line, column) = info.line_col(*start);
                let within = enclosing_items(token.parent()).pop();
                Some(format!(
                    "{}:{line}:{column} {}",
                    info.path,
                    within.unwrap_or_default()
                ))
            });
            let mut affected = listed(labels.collect());
            affected["note"] = json!(
                "places in code the compiler did not resolve that may call a changed function, left as they are"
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
