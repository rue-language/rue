//! `extract-variable` and `inline-variable`: give an expression a name, and
//! put a variable's value where its name is (ADR-0099 named refactorings).
//!
//! Either way an expression is evaluated elsewhere: earlier, at the start of
//! its statement, or later, where the variable is used. What it reads must
//! not change in between, what it does must stay in the same order, and what
//! was evaluated once is not evaluated twice, unless nothing can tell.

use super::bodies::{
    Changes, Facts, LocalUse, Moved, Naming, Part, Selection, addressed, around, body_of,
    destructor, gives_result, is_expression, is_function, is_place, local_uses, slice,
};
use super::db::{code_follows, end_of_line, eol_of, uses_tabs};
use super::effects::{Effects, Judge, Route, Swap, same_code, spelled};
use super::extract::item_named;
use super::fields::{
    Items, SHOWN_SITES, code, counted, file_changes, first_line, listed, parse_type,
};
use super::inline::{
    computes, ends_early, literal_of, needs_parens, says_type, shape, shorthand, starts_statement,
};
use super::introduce::{descendants, first_on_line, line_indent, shadowing_binding};
use super::paths::{is_use, local_at};
use super::*;
use crate::edits::{Introduced, Kept, Relocated, Typed};
use rue_compiler::unstable::{BodyType, PlaceAccess, ResolvedType};
use rue_lexer::TokenKind;

/// The function the expression or the variable is in.
struct Within<'a> {
    analysis: &'a Analysis,
    items: &'a Items<'a>,
    info: &'a FileInfo,
    tree: &'a SyntaxTree,
    function: SyntaxNode<'a>,
    facts: Facts,
    judge: Judge<'a>,
}

impl<'a> Within<'a> {
    fn find(
        program: &mut Program,
        analysis: &'a Analysis,
        items: &'a Items<'a>,
        info: &'a FileInfo,
        function: SyntaxNode<'a>,
        written: &str,
    ) -> Result<Self, Refusal> {
        let facts = Facts::of(program, analysis, info, function)?;
        if facts.is_empty() {
            return Err(Refusal::new(
                "not-analysed",
                format!(
                    "the compiler did not check `{written}`, since no root reaches it or the program has errors, so what its code does is not known; call it from main or a test first, or use edit"
                ),
            ));
        }
        let tree = info.tree().expect("has the function");
        let body = body_of(function).expect("analysed");
        let judge = Judge::new(program, analysis, info, &facts, &[body])?;
        Ok(Self {
            analysis,
            items,
            info,
            tree,
            function,
            facts,
            judge,
        })
    }

    fn of(&self, nodes: &[SyntaxNode<'a>]) -> Effects {
        self.judge.of(self.info, &self.facts, nodes)
    }

    fn site(&self, at: u32) -> Value {
        let (line, column) = self.info.line_col(at);
        json!([line, column, self.info.line_text(line, column)])
    }

    /// A type as it is written in the function, when it can be.
    fn type_name(&self, types: &[&BodyType]) -> Option<String> {
        let naming = Naming::new(self.items, self.info, self.function, &self.facts);
        naming.write(&types.iter().map(|ty| &ty.ty).collect::<Vec<_>>())
    }

    /// Whether `value`, which is of `types`, may be of another type where
    /// nothing around it says which.
    fn needs_type(&self, value: SyntaxNode<'a>, types: &[&BodyType]) -> bool {
        let named = |name: &str| {
            let is = |ty: &&BodyType| matches!(&ty.ty, ResolvedType::Builtin(of) if &**of == name);
            types.iter().all(is)
        };
        let string = value.kind() == SyntaxKind::Literal && code(value).starts_with('"');
        let says = if string {
            named("str")
        } else {
            let literal = |name| named(name) && literal_of(value, name);
            says_type(value) || literal("i32") || literal("bool")
        };
        !says
    }

    /// Whether `node` is arithmetic on literals alone that cannot trap.
    fn is_constant(&self, node: SyntaxNode<'a>) -> bool {
        let range = |name: &str| {
            let bits = name.get(1..)?.parse::<u32>().ok()?;
            match (name.as_bytes()[0], bits) {
                (b'i', 8 | 16 | 32 | 64) => Some((-(1_i128 << (bits - 1)), (1 << (bits - 1)) - 1)),
                (b'u', 8 | 16 | 32 | 64) => Some((0, (1_i128 << bits) - 1)),
                _ => None,
            }
        };
        let types = self.facts.expression(node).unwrap_or_default();
        let ranges = types.iter().map(|ty| match &ty.ty {
            ResolvedType::Builtin(name) => range(name),
            _ => None,
        });
        let ranges = ranges.collect::<Option<Vec<_>>>().unwrap_or_default();
        !ranges.is_empty()
            && ranges
                .into_iter()
                .all(|(low, high)| constant(node, low, high).is_some())
    }

    fn options(&self, arguments: &Map<String, Value>) -> crate::edits::ApplyOptions {
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.clean = true;
        let body = body_of(self.function).expect("analysed").text_range();
        options.typed = vec![Typed {
            file: self.info.file,
            body: (body.start, body.end),
            facts: self.facts.bodies.clone(),
            other: HashSet::new(),
            seams: BTreeMap::new(),
        }];
        options
    }

    /// That names in `edit`, the new text of which starts at `start`, are
    /// gone, but for the source text `pieces` says it has.
    fn moved(
        &self,
        options: &mut crate::edits::ApplyOptions,
        start: u32,
        pieces: Vec<(u32, u32, u32)>,
    ) {
        let (file, physical) = (self.info.file, &self.info.physical);
        let path = std::fs::canonicalize(physical).unwrap_or_else(|_| physical.clone());
        options.kept.push(Kept {
            file,
            from: start,
            len: 0,
            edit_start: start,
            offset: 0,
        });
        let pieces = pieces.into_iter().map(|(from, len, offset)| Relocated {
            file,
            from,
            len,
            path: path.clone(),
            edit_start: start,
            offset,
        });
        options.relocated.extend(pieces);
    }
}

/// What literals and the arithmetic on them come to, when every step is in
/// the range of the type.
fn constant(node: SyntaxNode<'_>, low: i128, high: i128) -> Option<i128> {
    let operand = |index: usize| constant(child_nodes(node).nth(index)?, low, high);
    let operator = direct_tokens(node).next().map(|token| token.text());
    let value = match node.kind() {
        SyntaxKind::Literal => code(node).replace('_', "").parse().ok()?,
        SyntaxKind::Paren => operand(0)?,
        SyntaxKind::Unary if operator == Some("-") => -operand(0)?,
        SyntaxKind::Binary => match operator? {
            "+" => operand(0)? + operand(1)?,
            "-" => operand(0)? - operand(1)?,
            "*" => operand(0)?.checked_mul(operand(1)?)?,
            "/" => operand(0)?.checked_div(operand(1)?)?,
            _ => return None,
        },
        _ => return None,
    };
    (low <= value && value <= high).then_some(value)
}

/// Check and write `edits`, and add what came of it to `result`.
fn apply(
    program: &mut Program,
    within: &Within<'_>,
    mut edits: Vec<TextEdit>,
    options: crate::edits::ApplyOptions,
    mut result: Value,
) -> ToolResult {
    edits.sort_by_key(|edit| edit.start);
    let edits = BTreeMap::from([(within.info.file, edits)]);
    let changes = file_changes(within.analysis, edits);
    let outcome = crate::edits::check_and_apply(program, within.analysis, changes, options)?;
    for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
        result[key] = value;
    }
    Ok(result)
}

fn one_name(arguments: &Map<String, Value>) -> Result<&str, Refusal> {
    let name = string_arg(arguments, "name")?;
    if !valid_identifier(name) {
        return Err(Refusal::new(
            "bad-arguments",
            format!("`{name}` is not a variable's name"),
        ));
    }
    Ok(name)
}

fn one_function(arguments: &Map<String, Value>) -> Result<&str, Refusal> {
    let written = string_arg(arguments, "in")?;
    if written.contains(['*', '?']) && !written.contains("test ") {
        return Err(Refusal::new(
            "bad-arguments",
            "in names one function, method or test",
        ));
    }
    Ok(written)
}

fn line_argument(arguments: &Map<String, Value>) -> Result<Option<u32>, Refusal> {
    match arguments.get("line") {
        None => Ok(None),
        Some(line) => match line.as_u64() {
            Some(line) if 0 < line && line <= u64::from(u32::MAX) => Ok(Some(line as u32)),
            _ => Err(Refusal::new(
                "bad-arguments",
                "line must be a line number of the file",
            )),
        },
    }
}

// --- extract-variable -----------------------------------------------------------------

/// Where the `let` goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Anchor<'a> {
    /// Before this statement, or the value, of a block.
    Before(SyntaxNode<'a>),
    /// Before this value of a match arm, in a block around it.
    Arm(SyntaxNode<'a>),
}

impl<'a> Anchor<'a> {
    /// The nearest to `node`.
    fn of(node: SyntaxNode<'a>) -> Option<Self> {
        let mut inner = node;
        loop {
            let outer = inner.parent()?;
            match outer.kind() {
                SyntaxKind::Block => return Some(Self::Before(inner)),
                SyntaxKind::MatchArm if child_nodes(outer).last() == Some(inner) => {
                    return Some(Self::Arm(inner));
                }
                SyntaxKind::Type | SyntaxKind::Pattern | SyntaxKind::LetPattern => return None,
                kind if is_function(kind) => return None,
                _ => inner = outer,
            }
        }
    }

    fn node(self) -> SyntaxNode<'a> {
        match self {
            Self::Before(node) | Self::Arm(node) => node,
        }
    }

    /// The one around this one.
    fn outer(self) -> Option<Self> {
        Self::of(self.node().parent()?)
    }
}

/// The text of an expression wherever it is written the same, and what is
/// wrong with each place but the first.
struct Extraction<'a> {
    within: Within<'a>,
    name: &'a str,
    /// The first occurrence.
    node: SyntaxNode<'a>,
    own: Effects,
    anchor: Anchor<'a>,
    chosen: Vec<SyntaxNode<'a>>,
    left: Vec<(SyntaxNode<'a>, String)>,
    notes: Vec<String>,
}

/// Why a place to evaluate an expression at will not do, or what changes.
enum Verdict {
    Fine,
    Note(String),
    No(&'static str, String),
}

impl<'a> Extraction<'a> {
    /// Whether the first occurrence can be evaluated at `anchor`.
    fn judge(&self, anchor: Anchor<'a>) -> Verdict {
        let Within {
            tree,
            facts,
            judge,
            info,
            ..
        } = &self.within;
        let whole = anchor.node();
        let shown = first_line(code(self.node));
        let route = Route::to(tree, facts, whole, self.node);
        if route.is_skipped(judge, info, facts, &[])
            && (!self.own.is_calm() || facts.drops(self.node))
        {
            return Verdict::No(
                "not-always-evaluated",
                format!(
                    "`{shown}` is not evaluated each time its statement is, as after `&&` or in an `else if`, and evaluating it first may trap or do something that was not done; select the code from there on, or use edit"
                ),
            );
        }
        for looped in &route.loops {
            let does = judge.of(info, facts, &[*looped]);
            let changed = does.writes.intersection(&self.own.reads).next().is_some();
            if changed
                || self.own.acts
                || !self.own.writes.is_empty()
                || self.own.memory && does.acts
            {
                return Verdict::No(
                    "evaluated-again",
                    format!(
                        "`{shown}` is evaluated each time round the loop on line {}, and may not give the same each time",
                        info.line_col(looped.text_range().start).0
                    ),
                );
            }
        }
        let before = Route {
            loops: Vec::new(),
            ..route
        };
        match before.effects(judge, info, facts, &[]).swap(&self.own) {
            Swap::Nothing => Verdict::Fine,
            swap @ (Swap::Trap | Swap::Traps) => Verdict::Note(format!(
                "MAY CHANGE: `{shown}` is now evaluated before the rest of its statement, {}",
                swap.if_stopped()
            )),
            Swap::Order => {
                let first = before.before.iter().find(|one| {
                    let one = judge.of(info, facts, &[**one]);
                    one.swap(&self.own) == Swap::Order
                });
                Verdict::No(
                    "order",
                    format!(
                        "its statement evaluates `{}` before `{shown}`, and the one may change what the other does; extract that one first",
                        first.map(|one| first_line(code(*one))).unwrap_or_default()
                    ),
                )
            }
        }
    }

    /// Whether a `let` at `anchor` still has the same value at `node`.
    fn lasts(&self, anchor: Anchor<'a>, node: SyntaxNode<'a>) -> Result<(), String> {
        let Within {
            tree,
            facts,
            judge,
            info,
            ..
        } = &self.within;
        let first = anchor.node();
        let block = first.parent();
        let last = std::iter::successors(Some(node), |node| node.parent())
            .find(|node| node.parent() == block)
            .unwrap_or(first);
        let between = block
            .into_iter()
            .flat_map(child_nodes)
            .filter(|one| {
                let at = one.text_range().start;
                first.text_range().start <= at && at < last.text_range().start
            })
            .collect::<Vec<_>>();
        let route = Route::to(tree, facts, last, node);
        let does = route.effects(judge, info, facts, &between);
        let changed = does.writes.intersection(&self.own.reads).next();
        match changed {
            Some(at) => Err(format!(
                "`{}` may be another by then",
                super::bodies::slice(info, (*at, *at + 64.min(info.text().len() as u32 - *at)))
                    .split(|c: char| !c.is_alphanumeric() && c != '_')
                    .next()
                    .unwrap_or("")
            )),
            None if self.own.memory && does.acts => {
                Err("what it reads may have changed by then".to_owned())
            }
            None => Ok(()),
        }
    }

    /// Find the other places written the same that the variable can stand
    /// for, and where its `let` must be for them.
    fn gather(&mut self) {
        let wanted = spelled(self.node);
        // What each name in it that is no field is declared by, if a local.
        let bound = |node: SyntaxNode<'a>| {
            let uses = local_uses(self.within.tree, &[node]);
            // One the expression declares itself is where it is in that.
            let range = node.text_range();
            let place = |at: u32| match range.contains(&at) {
                true => (at - range.start, true),
                false => (at, false),
            };
            let uses = uses
                .iter()
                .map(|used| (used.start(), place(used.bound_at())));
            let uses = uses.collect::<HashMap<_, _>>();
            node.tokens()
                .map(|token| (token.text(), uses.get(&token.text_range().start).copied()))
                .collect::<Vec<_>>()
        };
        let mine = bound(self.node);
        let at = self.node.text_range();
        let body = body_of(self.within.function).expect("has one");
        let others = descendants(body)
            .into_iter()
            .filter(|node| node.kind() == self.node.kind() && node.text_range() != at)
            .filter(|node| same_code(*node, &wanted))
            .map(|node| (node.text_range().start, node))
            .collect::<BTreeMap<_, _>>();
        for node in others.into_values() {
            let theirs = bound(node);
            let other = mine.iter().zip(&theirs).find(|(mine, its)| mine != its);
            let joined = if node.text_range().start < at.start {
                Err("it comes before the first that was replaced".to_owned())
            } else if around(node, is_function) != Some(self.within.function) {
                Err("it is in another function".to_owned())
            } else if let Some(((name, _), _)) = other {
                Err(format!("`{name}` is another variable there"))
            } else if Anchor::of(node).is_none() {
                Err("it is part of a type or a pattern".to_owned())
            } else {
                self.join(node)
            };
            if let Err(why) = joined {
                self.left.push((node, why));
            }
        }
    }

    fn join(&mut self, node: SyntaxNode<'a>) -> Result<(), String> {
        if let Some(why) = not_a_value(&self.within.facts, node) {
            return Err(why.to_owned());
        }
        if self.own.acts {
            return Err("evaluating it once is not the same as each time".to_owned());
        }
        let facts = &self.within.facts;
        let types = facts.expression(node);
        let copied = types
            .as_ref()
            .is_none_or(|types| types.iter().all(|ty| ty.is_copy));
        if !copied {
            return Err("its value cannot be copied".to_owned());
        }
        if types
            .as_ref()
            .map(|types| types.iter().map(|ty| &ty.ty).collect::<Vec<_>>())
            != facts
                .expression(self.node)
                .map(|types| types.iter().map(|ty| &ty.ty).collect::<Vec<_>>())
        {
            return Err("it is of another type there".to_owned());
        }
        // A `let` that both are in the scope of.
        let mut anchor = self.anchor;
        let covers = |anchor: Anchor<'a>| {
            let around = match anchor {
                Anchor::Before(node) => node.parent().unwrap_or(node),
                Anchor::Arm(node) => node,
            };
            let range = around.text_range();
            range.start <= node.text_range().start && node.text_range().end <= range.end
        };
        while !covers(anchor) {
            anchor = anchor
                .outer()
                .ok_or_else(|| "no block holds both".to_owned())?;
        }
        if anchor != self.anchor {
            match self.judge(anchor) {
                Verdict::Fine => {}
                Verdict::Note(_) | Verdict::No(..) => {
                    return Err(
                        "a variable for both would be evaluated where the first may not be"
                            .to_owned(),
                    );
                }
            }
            for chosen in &self.chosen {
                self.lasts(anchor, *chosen)?;
            }
        }
        self.lasts(anchor, node)?;
        self.anchor = anchor;
        self.chosen.push(node);
        Ok(())
    }
}

/// Why a variable cannot stand for `node`, if so.
fn not_a_value(facts: &Facts, node: SyntaxNode<'_>) -> Option<&'static str> {
    let parent = node.parent()?;
    if parent.kind() == SyntaxKind::Assign && child_nodes(parent).next() == Some(node) {
        return Some("it is assigned to");
    }
    if !is_place(node) {
        return None;
    }
    let accesses = facts.accesses(node.text_range().start);
    let does = |wanted: PlaceAccess| accesses.iter().any(|(access, _)| *access == wanted);
    let copy = facts
        .expression(node)
        .is_some_and(|types| types.iter().all(|ty| ty.is_copy));
    if does(PlaceAccess::Inout) || does(PlaceAccess::Write) {
        Some("it is a place that is written to")
    } else if !copy && !accesses.is_empty() && !does(PlaceAccess::Move) {
        Some("it is a place that is only looked at, and its value cannot be copied")
    } else {
        None
    }
}

/// The expression around `node` that only adds parentheses to it.
fn with_parens(node: SyntaxNode<'_>) -> SyntaxNode<'_> {
    std::iter::successors(Some(node), |node| node.parent())
        .take_while(|one| *one == node || one.kind() == SyntaxKind::Paren)
        .last()
        .expect("itself")
}

/// Whether what `node` gives is taken over by the code around it, which then
/// drops it.
fn is_given_on(tree: &SyntaxTree, node: SyntaxNode<'_>) -> bool {
    let node = with_parens(node);
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        SyntaxKind::ArgList => previous_token(tree, node.first_token())
            .is_none_or(|before| !matches!(before.kind(), TokenKind::Borrow | TokenKind::Inout)),
        SyntaxKind::FieldInit | SyntaxKind::ArrayLit | SyntaxKind::Let | SyntaxKind::Jump => true,
        SyntaxKind::Assign => child_nodes(parent).last() == Some(node),
        _ => gives_result(node),
    }
}

pub(crate) fn extract_variable_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = one_function(arguments)?;
    let name = one_name(arguments)?;
    let snippet = string_arg(arguments, "snippet")?;
    let all = arguments.get("all") == Some(&json!(true));
    let line = line_argument(arguments)?;
    let given = match arguments.get("type") {
        None => None,
        Some(Value::String(ty)) => {
            parse_type("type", ty)?;
            Some(ty.trim())
        }
        Some(_) => return Err(Refusal::new("bad-arguments", "type must be a type")),
    };
    if snippet.trim().is_empty() {
        return Err(Refusal::new(
            "bad-arguments",
            "snippet must be an expression of the function's text",
        ));
    }
    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let (info, item) = item_named(&items, written)?;
        let selection = match Selection::find(info, item, &Part::Snippet(snippet)) {
            Err(refusal) if refusal.reason == "ambiguous" && (all || line.is_some()) => {
                Selection::first(info, item, snippet, line)?
            }
            found => found?,
        };
        let node = match (selection.block, selection.nodes.as_slice()) {
            (_, [one]) if is_expression(*one) => *one,
            // `f(x);` is an expression too.
            (_, [one]) if one.kind() == SyntaxKind::ExprStatement => {
                child_nodes(*one).next().unwrap_or(*one)
            }
            _ => {
                return Err(Refusal::new(
                    "not-an-expression",
                    "that is not one expression; extract-function takes statements",
                ));
            }
        };
        let within = Within::find(program, analysis, &items, info, selection.function, written)?;
        let shown = first_line(code(node));
        if let Some(why) = not_a_value(&within.facts, node) {
            return Err(Refusal::new(
                "not-a-value",
                format!(
                    "`{shown}` cannot be kept in a variable: {why}. Select the expression around it"
                ),
            ));
        }
        let types = within.facts.expression(node);
        let is = |name: &str| {
            let is = |ty: &&BodyType| matches!(&ty.ty, ResolvedType::Builtin(of) if &**of == name);
            types.as_ref().is_some_and(|types| types.iter().any(is))
        };
        if is("()") || is("!") || matches!(node.kind(), SyntaxKind::Jump) {
            return Err(Refusal::new(
                "not-a-value",
                format!("`{shown}` gives no value to keep"),
            ));
        }
        let anchor = Anchor::of(node).ok_or_else(|| {
            Refusal::new(
                "not-a-value",
                format!("`{shown}` is part of a type or a pattern, not a value"),
            )
        })?;
        let taken = within
            .function
            .tokens()
            .find(|token| token.text() == name && is_use(within.tree, *token))
            .map(|token| token.text_range().start)
            .or_else(|| Some(shadowing_binding(within.tree, node.text_range().start, name)?.0));
        if let Some(at) = taken {
            return Err(Refusal::new(
                "name-taken",
                format!(
                    "`{name}` already means something in the function, on line {}; choose another name",
                    info.line_col(at).0
                ),
            ));
        }
        let own = within.of(&[node]);
        let mut extraction = Extraction {
            within,
            name,
            node,
            own,
            anchor,
            chosen: vec![node],
            left: Vec::new(),
            notes: Vec::new(),
        };
        match extraction.judge(anchor) {
            Verdict::Fine => {}
            Verdict::Note(note) => extraction.notes.push(note),
            Verdict::No(reason, why) => {
                let site = extraction.within.site(node.text_range().start);
                return Err(Refusal::new(reason, why).with(json!([site])));
            }
        }
        if all {
            extraction.gather();
        }
        extraction
            .finish(program, arguments, given)
            .map(|mut result| {
                result["time"] = timing.value(analysis);
                result
            })
    })
}

impl<'a> Extraction<'a> {
    fn finish(
        mut self,
        program: &mut Program,
        arguments: &Map<String, Value>,
        given: Option<&str>,
    ) -> ToolResult {
        let Within {
            info, tree, facts, ..
        } = &self.within;
        let (node, name) = (self.node, self.name);
        let text = info.text();
        let eol = eol_of(text);
        let types = facts.expression(node);
        let ty = match (&types, given) {
            (_, Some(given)) => Some(given.to_owned()),
            (Some(types), None) if self.within.needs_type(node, types) => {
                Some(self.within.type_name(types).ok_or_else(|| {
                    Refusal::new(
                        "needs-decision",
                        format!(
                            "the type of `{}` comes from the code around it, and the tool cannot write it; give it with type",
                            first_line(code(node))
                        ),
                    )
                })?)
            }
            _ => None,
        };
        if let Some(drop) = types.as_ref().and_then(|types| destructor(types))
            && !is_given_on(tree, node)
        {
            self.notes.push(format!(
                "MAY CHANGE: `{name}` (`{drop}` has a destructor) is dropped at the end of its block, not where the expression was"
            ));
        }
        let whole = self.anchor.node();
        let at = whole.text_range();
        let own_line = first_on_line(text, at.start);
        let indent = line_indent(text, at.start);
        let step = if uses_tabs(text) { "\t" } else { "    " };
        let range = node.text_range();
        let is_arm = matches!(self.anchor, Anchor::Arm(_));
        let one_line = is_arm && !text[at.start as usize..at.end as usize].contains('\n');
        let inner = match is_arm && !one_line {
            true => format!("{indent}{step}"),
            false => indent.clone(),
        };
        let mut moved = Moved::default();
        match is_arm {
            true if one_line => moved.text.push_str("{ "),
            true => moved.text.push_str(&format!("{{{eol}{inner}")),
            false => {}
        }
        moved.text.push_str(&format!(
            "let {name}{} = ",
            ty.as_ref().map(|ty| format!(": {ty}")).unwrap_or_default()
        ));
        moved.add(text, (range.start, range.end), &inner, &Changes::new());
        moved.text.push(';');
        if one_line || !is_arm && !own_line {
            moved.text.push(' ');
        } else {
            moved.text.push_str(&format!("{eol}{inner}"));
        }

        let mut edits = Vec::new();
        let mut options = self.within.options(arguments);
        let mut pieces = Some((moved.text, moved.pieces));
        let mut rows = Vec::new();
        for chosen in &self.chosen {
            let outer = with_parens(*chosen).text_range();
            let mut new = name.to_owned();
            let mut own = Vec::new();
            // `E;` on its own only names its value.
            let only = whole.kind() == SyntaxKind::ExprStatement
                && child_nodes(whole).next() == Some(*chosen);
            if outer.start == at.start {
                let (mut lead, at) = pieces.take().expect("one starts there");
                if only {
                    lead.truncate(lead.trim_end().len() - 1);
                    new.clear();
                }
                new = format!("{lead}{new}");
                own = at;
            }
            rows.push(self.within.site(chosen.text_range().start));
            edits.push(TextEdit {
                start: outer.start,
                end: outer.end,
                text: new,
            });
            self.within.moved(&mut options, outer.start, own);
        }
        if let Some((lead, own)) = pieces {
            edits.push(TextEdit {
                start: at.start,
                end: at.start,
                text: lead,
            });
            self.within.moved(&mut options, at.start, own);
        }
        if is_arm {
            let close = match one_line {
                true => " }".to_owned(),
                false => format!("{eol}{indent}}}"),
            };
            edits.push(TextEdit {
                start: at.end,
                end: at.end,
                text: close,
            });
            // The arm's other lines go one step in.
            let within = &text[at.start as usize..at.end as usize];
            for (line, _) in within.match_indices('\n').filter(|_| !one_line) {
                let start = at.start + line as u32 + 1;
                let blank = text[start as usize..].lines().next().unwrap_or("").trim();
                let taken = edits
                    .iter()
                    .any(|edit| edit.start < start && start < edit.end);
                if !blank.is_empty() && !taken {
                    edits.push(TextEdit {
                        start,
                        end: start,
                        text: step.to_owned(),
                    });
                }
            }
        }
        options.introduced = vec![Introduced {
            name: name.to_owned(),
            scope: vec![(info.file, 0, text.len() as u32)],
            member: false,
        }];

        let mut behaviour = vec![match self.chosen.len() {
            1 => "the expression is evaluated once, before the statement it was in".to_owned(),
            many => format!(
                "the expression is evaluated once, before the first of {many} places that used it; nothing it reads changes in between"
            ),
        }];
        let may_change = !self.notes.is_empty();
        behaviour.append(&mut self.notes);
        let mut result = json!({
            "variable": name,
            "replaced": self.chosen.len(),
            "sites": rows.iter().take(SHOWN_SITES).collect::<Vec<_>>(),
            "behaviour": behaviour,
            "behaviourMayChange": may_change,
        });
        if let Some(ty) = ty {
            result["type"] = json!(ty);
        }
        if !self.left.is_empty() {
            let rows = self.left.iter().map(|(node, why)| {
                let (line, column) = info.line_col(node.text_range().start);
                format!("{line}:{column} {why}")
            });
            result["left"] = listed(rows.collect());
        }
        apply(program, &self.within, edits, options, result)
    }
}

// --- inline-variable ------------------------------------------------------------------

struct Variable<'a> {
    within: Within<'a>,
    name: &'a str,
    statement: SyntaxNode<'a>,
    value: SyntaxNode<'a>,
    uses: Vec<LocalUse<'a>>,
    own: Effects,
    notes: BTreeSet<String>,
}

impl<'a> Variable<'a> {
    fn refuse(&self, reason: &'static str, at: u32, why: String) -> Refusal {
        Refusal::new(reason, format!("`{}` cannot be inlined: {why}", self.name))
            .with(json!([self.within.site(at)]))
    }

    /// Check that the value is the same, and does the same, at `used`.
    fn check(&mut self, used: &LocalUse<'a>) -> Result<(), Refusal> {
        let Within {
            tree,
            facts,
            judge,
            info,
            ..
        } = &self.within;
        let node = used.token.parent();
        let at = used.start();
        let shown = first_line(code(self.value));
        let (line, _) = info.line_col(at);

        // Every name in the value means the same there.
        for token in self.value.tokens() {
            if token.kind() != TokenKind::SelfValue && !is_use(tree, token) {
                continue;
            }
            let bound = |node: SyntaxNode<'a>| {
                local_at(node, token.text()).map(|binder| binder.name.text_range().start)
            };
            let own = bound(token.parent());
            // One the value declares for itself goes with it.
            if own.is_some_and(|own| self.value.text_range().contains(&own)) {
                continue;
            }
            if token.kind() != TokenKind::SelfValue && bound(node) != own {
                return Err(self.refuse(
                    "capture",
                    at,
                    format!(
                        "`{}` in its value means something else on line {line}",
                        token.text()
                    ),
                ));
            }
        }

        let block = self.statement.parent();
        let last = std::iter::successors(Some(node), |node| node.parent())
            .find(|node| node.parent() == block)
            .unwrap_or(node);
        let between = block
            .into_iter()
            .flat_map(child_nodes)
            .filter(|one| {
                let at = one.text_range().start;
                self.statement.text_range().start < at && at < last.text_range().start
            })
            .collect::<Vec<_>>();
        let route = Route::to(tree, facts, last, node);
        let skipped = route.is_skipped(judge, info, facts, &between);
        let drops = facts.drops(self.value) || facts.drops_local(self.statement);
        let once = self.own.acts || !self.own.writes.is_empty() || drops;
        if once && !route.loops.is_empty() {
            return Err(self.refuse(
                "evaluated-again",
                at,
                format!(
                    "`{shown}` would be evaluated each time round the loop on line {}, not once",
                    info.line_col(route.loops[0].text_range().start).0
                ),
            ));
        }
        if self.own.acts && skipped {
            return Err(self.refuse(
                "not-always-evaluated",
                at,
                format!("the code on line {line} does not always run, and `{shown}` may do something that then is not done"),
            ));
        }
        let before = route.effects(judge, info, facts, &between);
        let mut trap = self.own.traps && skipped;
        match self.own.swap(&before) {
            Swap::Nothing => {}
            Swap::Trap => trap = true,
            // Where it is used again it has been evaluated, and did not trap.
            Swap::Traps => {
                let first = self.uses.first().is_none_or(|first| first.start() == at);
                trap |= first && !self.within.is_constant(self.value);
            }
            Swap::Order => {
                let nodes = between.iter().chain(&route.before).chain(&route.loops);
                let first = nodes.copied().find(|one| {
                    let one = judge.of(info, facts, &[*one]);
                    self.own.swap(&one) == Swap::Order
                });
                return Err(self.refuse(
                    "order",
                    first.map_or(at, |one| one.text_range().start),
                    format!("between its `let` and its use on line {line}, `{}` may change what `{shown}` gives or does", first.map(|one| first_line(code(one))).unwrap_or_default()),
                ));
            }
        }
        if trap {
            self.notes.insert(format!(
                "MAY CHANGE: if `{shown}` stops the program, it now does so where the value is used, after what comes before that, and not at all when the code does not get there"
            ));
        }
        if drops {
            let moved = facts.accesses(at).contains(&(PlaceAccess::Move, false));
            if !moved || skipped {
                let types = facts.expression(self.value);
                let drop = types.and_then(|types| destructor(&types));
                let drop = drop.unwrap_or_else(|| "its type".to_owned());
                let when = if is_place(self.value) {
                    format!("stays in `{shown}` and is dropped with that")
                } else {
                    "is dropped where it is used".to_owned()
                };
                self.notes.insert(format!(
                    "MAY CHANGE: the value of `{}` (`{drop}` has a destructor) {when}, not at the end of the block it was declared in",
                    self.name
                ));
            }
        }
        Ok(())
    }
}

pub(crate) fn inline_variable_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = one_function(arguments)?;
    let name = one_name(arguments)?;
    let line = line_argument(arguments)?;
    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let (info, item) = item_named(&items, written)?;
        let tree = info
            .tree()
            .ok_or_else(|| Refusal::new("no-tree", "the file has no syntax tree"))?;
        // The `let`s that bind it.
        let mut found = descendants(item)
            .into_iter()
            .filter(|node| node.kind() == SyntaxKind::Let)
            .filter_map(|statement| {
                let pattern = child_nodes(statement).next()?;
                let names = super::introduce::bound_names(pattern);
                let binder = names.into_iter().find(|one| one.text() == name)?;
                Some((statement, pattern, binder))
            })
            .collect::<Vec<_>>();
        found.sort_by_key(|(statement, ..)| statement.text_range().start);
        let lines = found.iter().map(|(.., binder)| {
            let (line, column) = info.line_col(binder.text_range().start);
            json!([line, column, info.line_text(line, column)])
        });
        let lines = lines.collect::<Vec<_>>();
        if let Some(line) = line {
            found.retain(|(.., binder)| info.line_col(binder.text_range().start).0 == line);
        }
        let (statement, pattern, binder) = match found.as_slice() {
            [one] => *one,
            [] if lines.is_empty() => {
                return Err(Refusal::new(
                    "not-found",
                    format!(
                        "no `let` in `{written}` declares `{name}`; a parameter, or a name of a `for` or a match arm, has no value to put in its place"
                    ),
                ));
            }
            [] => {
                return Err(Refusal::new(
                    "not-found",
                    format!(
                        "no `let` on line {} of {} declares `{name}`; `{written}` declares it on {}",
                        line.unwrap_or_default(),
                        info.path,
                        match lines.as_slice() {
                            [one] => format!("line {}", one[0]),
                            many => format!(
                                "lines {}",
                                many.iter().take(SHOWN_SITES).map(|one| one[0].to_string()).collect::<Vec<_>>().join(", ")
                            ),
                        }
                    ),
                )
                .with(json!({"count": lines.len(), "lines": lines.iter().take(SHOWN_SITES).collect::<Vec<_>>()})));
            }
            _ => {
                return Err(Refusal::new(
                    "ambiguous",
                    format!(
                        "{} in `{written}` declare `{name}`; say which with line",
                        counted(lines.len(), "`let`")
                    ),
                )
                .with(json!({"count": lines.len(), "lines": lines.iter().take(SHOWN_SITES).collect::<Vec<_>>()})));
            }
        };
        let value = child_nodes(statement)
            .last()
            .filter(|value| child_nodes(pattern).next().is_none() && is_expression(*value))
            .ok_or_else(|| {
                Refusal::new(
                    "not-supported",
                    format!("the `let` of `{name}` takes a value apart, so `{name}` is only a part of it"),
                )
            })?;
        let function = around(statement, is_function)
            .ok_or_else(|| Refusal::new("not-in-a-body", "that is not in a function"))?;
        let within = Within::find(program, analysis, &items, info, function, written)?;
        let bound_at = binder.text_range().start;
        let body = body_of(function).expect("analysed");
        let mut uses = local_uses(tree, &[body]);
        uses.retain(|used| used.bound_at() == bound_at);
        let own = within.of(&[value]);
        let mut variable = Variable {
            within,
            name,
            statement,
            value,
            uses,
            own,
            notes: BTreeSet::new(),
        };
        variable.validate(body)?;
        variable.finish(program, arguments).map(|mut result| {
            result["time"] = timing.value(analysis);
            result
        })
    })
}

impl<'a> Variable<'a> {
    /// Check everything but the types, which the check of the edit does.
    fn validate(&mut self, body: SyntaxNode<'a>) -> Result<(), Refusal> {
        let facts = &self.within.facts;
        let pointed = addressed(body);
        for used in &self.uses {
            let at = used.start();
            let accesses = facts.accesses(at);
            let assigned = around(used.token.parent(), |kind| kind == SyntaxKind::Assign)
                .and_then(|assign| child_nodes(assign).next())
                .is_some_and(|place| place.text_range().start == at);
            if assigned
                || accesses
                    .iter()
                    .any(|(access, _)| matches!(access, PlaceAccess::Write | PlaceAccess::Inout))
            {
                return Err(self.refuse(
                    "assigned",
                    at,
                    "it gets another value, or is lent inout".to_owned(),
                ));
            }
            if pointed.contains(&at) {
                return Err(self.refuse("not-supported", at, "its address is taken".to_owned()));
            }
        }
        let shown = first_line(code(self.value));
        let drops = facts.drops(self.value) || facts.drops_local(self.statement);
        if let [_, second, ..] = self.uses.as_slice()
            && (self.own.acts || drops || !self.own.writes.is_empty())
        {
            let why = if self.own.acts {
                "does something, which would be done for each"
            } else if drops {
                "makes a value with a destructor, and would make one for each"
            } else {
                "moves what it reads, which can be done once"
            };
            return Err(self.refuse(
                "used-again",
                second.start(),
                format!(
                    "it is used in {} places, and `{shown}` {why}",
                    self.uses.len()
                ),
            ));
        }
        for used in self.uses.clone() {
            self.check(&used)?;
        }
        Ok(())
    }

    fn finish(mut self, program: &mut Program, arguments: &Map<String, Value>) -> ToolResult {
        let Within { info, tree, .. } = &self.within;
        let text = info.text();
        let range = self.value.text_range();
        let given = shape(self.value);
        let mut options = self.within.options(arguments);
        let mut edits = Vec::new();
        let mut rows = Vec::new();
        for (index, used) in self.uses.iter().enumerate() {
            let token = used.token.text_range();
            let node = used.token.parent();
            let mut moved = Moved::default();
            if shorthand(tree, used.token) {
                moved.text.push_str(&format!("{}: ", self.name));
            }
            let early = ends_early(slice(info, (range.start, range.end)), given);
            let parens = !shorthand(tree, used.token)
                && node.kind() == SyntaxKind::Path
                && (needs_parens(node, given) || early && starts_statement(node));
            // `{n}` alone keeps `{ S { x } }` apart from a block.
            moved.text.push_str(if parens { "(" } else { "" });
            let indent = line_indent(text, token.start);
            moved.add(text, (range.start, range.end), &indent, &Changes::new());
            moved.text.push_str(if parens { ")" } else { "" });
            let pieces = if index == 0 { moved.pieces } else { Vec::new() };
            edits.push(TextEdit {
                start: token.start,
                end: token.end,
                text: moved.text,
            });
            self.within.moved(&mut options, token.start, pieces);
            rows.push(self.within.site(token.start));
        }

        // The `let`, with its line when nothing else is on it.
        let whole = self.statement.text_range();
        let mut behaviour = Vec::new();
        let drops = self.within.facts.drops(self.value);
        let shown = first_line(code(self.value));
        // Arithmetic that nothing uses goes, also when it might have trapped;
        // a call that may trap is there to check something.
        let calm = computes(self.value);
        let unused = self.uses.is_empty();
        let kept =
            unused && (self.own.acts || self.own.traps && !calm || drops && !is_place(self.value));
        if unused && !kept {
            if self.own.traps && !self.within.is_constant(self.value) {
                self.notes.insert(format!(
                    "MAY CHANGE: if `{shown}` stopped the program, as by an overflow or an index out of bounds, it no longer does"
                ));
            }
            if drops {
                self.notes.insert(format!(
                    "MAY CHANGE: the value has a destructor; it stays in `{shown}` and is dropped with that, not at the end of the block"
                ));
            }
        }
        if kept {
            edits.push(TextEdit {
                start: whole.start,
                end: range.start,
                text: String::new(),
            });
            behaviour.push(
                "nothing uses the variable, and its value does something, so that is still done"
                    .to_owned(),
            );
            if drops {
                self.notes.insert(
                    "MAY CHANGE: the value has a destructor, which now runs at once, not at the end of the block".to_owned(),
                );
            }
        } else {
            let (mut start, mut end) = (whole.start, whole.end);
            let line = end_of_line(text, end) as u32;
            let first = first_on_line(text, start);
            if !code_follows(text, end) && text[end as usize..line as usize].trim().is_empty() {
                end = line;
                if first {
                    start -= line_indent(text, start).len() as u32;
                    let rest = &text[end as usize..];
                    end += if rest.starts_with("\r\n") {
                        2
                    } else {
                        u32::from(rest.starts_with('\n'))
                    };
                } else {
                    start = text[..start as usize].trim_end_matches([' ', '\t']).len() as u32;
                }
            } else {
                let rest = &text[end as usize..];
                end += (rest.len() - rest.trim_start_matches([' ', '\t']).len()) as u32;
            }
            edits.push(TextEdit {
                start,
                end,
                text: String::new(),
            });
            behaviour.push(match self.uses.len() {
                0 => "nothing used the variable".to_owned(),
                1 => "the value is evaluated where the variable was used".to_owned(),
                _ => {
                    "the value is evaluated at each use, which gives the same each time".to_owned()
                }
            });
        }
        let may_change = !self.notes.is_empty();
        behaviour.extend(self.notes.iter().cloned());
        let result = json!({
            "variable": self.name,
            "inlined": self.uses.len(),
            "sites": rows.iter().take(SHOWN_SITES).collect::<Vec<_>>(),
            "behaviour": behaviour,
            "behaviourMayChange": may_change,
        });
        apply(program, &self.within, edits, options, result).map_err(|refusal| {
            match refusal.reason {
                "new-diagnostics" => self.rejected(refusal),
                _ => refusal,
            }
        })
    }

    /// Say why the compiler does not take the value where the variable was.
    fn rejected(&self, refusal: Refusal) -> Refusal {
        let Within { facts, info, .. } = &self.within;
        let shown = first_line(code(self.value));
        let line = |used: &LocalUse<'_>| info.line_col(used.start()).0;
        let lent = self.uses.iter().find(|used| {
            let accesses = facts.accesses(used.start());
            let is = |access: &PlaceAccess| *access == PlaceAccess::Borrow;
            let receiver = with_parens(used.token.parent())
                .parent()
                .is_some_and(|outer| outer.kind() == SyntaxKind::MethodCall);
            receiver && accesses.iter().any(|(access, _)| is(access))
        });
        let untyped = facts
            .expression(self.value)
            .is_some_and(|types| self.within.needs_type(self.value, &types));
        let says = child_nodes(self.statement).any(|node| node.kind() == SyntaxKind::Type);
        let (reason, why) = match (lent, self.uses.first()) {
            (Some(used), _) if !is_place(self.value) => (
                "not-a-place",
                format!(
                    "line {} calls a method that borrows it, and only a variable, a field or an element can be borrowed there, not `{shown}`",
                    line(used)
                ),
            ),
            (_, Some(_)) if untyped && says => (
                "needs-type",
                format!(
                    "its `let` says which type `{shown}` is of, and nothing does where it is used"
                ),
            ),
            (_, Some(used)) => (
                "new-diagnostics",
                format!(
                    "the compiler does not take `{shown}` where it is used, first on line {}",
                    line(used)
                ),
            ),
            (_, None) => return refusal,
        };
        Refusal::new(reason, format!("`{}` cannot be inlined: {why}", self.name))
            .with(refusal.detail)
    }
}
