//! `inline-function`: put a function's body where it is called, and remove
//! the function (ADR-0099 named refactorings).
//!
//! What a call does stays the same: its arguments are evaluated once, before
//! the body and in the order they were written, which is why one that is more
//! than a name or a constant becomes a `let`; what the body owns is dropped
//! when the body ends, which is why a body that owns anything with a
//! destructor keeps its braces; and every name in either text still means
//! what it meant.

use super::bodies::{
    Changes, Facts, LocalUse, Moved, addressed, always_runs, around, body_of, destructor,
    gives_result, holder_of, is_comptime, is_expression, is_function, is_mut, is_place, is_return,
    local_uses, receiver, root_of, written_type,
};
use super::db::{comments_before, eol_of, uses_tabs};
use super::fields::{
    Items, SHOWN_SITES, code, counted, file_changes, first_line, label, only_a_value, path_of,
    policy_argument,
};
use super::introduce::{bound_names, descendants, import_binding, item_removal, line_indent};
use super::owned::Owned;
use super::paths::{directory, handle, local_at};
use super::signature::{
    Call, Calls, Paths, argument_node, arguments_of, functions_named, unresolved_because,
};
use super::*;
use crate::edits::{Expectation, Kept, Probe};
use rue_compiler::unstable::{PlaceAccess, ResolvedDeclaration};
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Value,
    Borrow,
    Inout,
    Comptime,
}

struct Parameter<'a> {
    name: &'a str,
    bound_at: u32,
    mode: Mode,
    /// The written type; `self` has none.
    ty: Option<SyntaxNode<'a>>,
    copy: bool,
    destructor: Option<String>,
    uses: Vec<LocalUse<'a>>,
    /// Whether the body always moves the whole of it.
    moved: bool,
    /// Whether the body takes the address of it.
    addressed: bool,
}

/// The function whose calls go.
struct Callee<'a> {
    info: &'a FileInfo,
    tree: &'a SyntaxTree,
    node: SyntaxNode<'a>,
    handle: String,
    parameters: Vec<Parameter<'a>>,
    /// The body without its value, with the comments before and after it.
    statements: Vec<SyntaxNode<'a>>,
    /// The text before the value, if any: from the first thing in the body.
    lead: Option<(u32, u32)>,
    value: Option<SyntaxNode<'a>>,
    /// Comments after the value.
    trail: Option<(u32, u32)>,
    /// A `return` or `?` somewhere before the end.
    early: Option<SyntaxNode<'a>>,
    /// Uses of its locals and parameters, types included.
    uses: Vec<LocalUse<'a>>,
    result: Option<SyntaxNode<'a>>,
    /// The type it is a method of.
    owner: Option<SyntaxNode<'a>>,
    /// Why the end of its body may run a destructor, its parameters aside.
    owns: Option<String>,
}

/// How much an expression holds together beside an operator.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    Atom,
    /// A literal, which cannot stand before a `.`.
    Literal,
    /// `S { x }`, nor in a condition.
    Struct,
    /// `a * b`, which holds together beside `+` and what `Sum` does beside.
    Product,
    /// `a + b`, which holds together beside a comparison or `&&`.
    Sum,
    /// `a < b`, which does beside `&&`.
    Comparison,
    Compound,
    Block,
}

const SUMS: &[&str] = &["+", "-"];
const PRODUCTS: &[&str] = &["*", "/", "%"];
const COMPARISONS: &[&str] = &["==", "!=", "<", ">", "<=", ">="];

fn has_operator(node: SyntaxNode<'_>, operators: &[&str]) -> bool {
    node.kind() == SyntaxKind::Binary
        && direct_tokens(node).any(|token| operators.contains(&token.text()))
}

pub(super) fn shape(node: SyntaxNode<'_>) -> Shape {
    match node.kind() {
        SyntaxKind::Path
        | SyntaxKind::Call
        | SyntaxKind::MethodCall
        | SyntaxKind::FieldAccess
        | SyntaxKind::Index
        | SyntaxKind::Paren
        | SyntaxKind::Intrinsic
        | SyntaxKind::Type
        | SyntaxKind::Try => Shape::Atom,
        SyntaxKind::Literal | SyntaxKind::ArrayLit => Shape::Literal,
        SyntaxKind::StructLit => Shape::Struct,
        SyntaxKind::If
        | SyntaxKind::Match
        | SyntaxKind::Block
        | SyntaxKind::PrefixedBlock
        | SyntaxKind::While
        | SyntaxKind::For
        | SyntaxKind::Loop => Shape::Block,
        _ if has_operator(node, PRODUCTS) => Shape::Product,
        _ if has_operator(node, SUMS) => Shape::Sum,
        _ if has_operator(node, COMPARISONS) => Shape::Comparison,
        _ => Shape::Compound,
    }
}

/// Whether text of `shape` in the place of `node` needs parentheses.
pub(super) fn needs_parens(node: SyntaxNode<'_>, shape: Shape) -> bool {
    let delimited = shape == Shape::Atom || node.kind() == SyntaxKind::Type;
    let Some(parent) = node.parent().filter(|_| !delimited) else {
        return false;
    };
    let first = child_nodes(parent).next() == Some(node);
    match parent.kind() {
        SyntaxKind::ArgList
        | SyntaxKind::Paren
        | SyntaxKind::Let
        | SyntaxKind::Assign
        | SyntaxKind::ExprStatement
        | SyntaxKind::Jump
        | SyntaxKind::FieldInit
        | SyntaxKind::ArrayLit
        | SyntaxKind::Block
        | SyntaxKind::Intrinsic
        | SyntaxKind::Type
        | SyntaxKind::ArrayLength => false,
        SyntaxKind::MatchArm => first,
        SyntaxKind::Index => first,
        SyntaxKind::If | SyntaxKind::While | SyntaxKind::Match | SyntaxKind::For => {
            matches!(shape, Shape::Struct | Shape::Block)
        }
        SyntaxKind::Binary if has_operator(parent, &["&&", "||"]) => {
            matches!(shape, Shape::Compound | Shape::Block)
        }
        SyntaxKind::Binary if has_operator(parent, COMPARISONS) => !matches!(
            shape,
            Shape::Literal | Shape::Struct | Shape::Sum | Shape::Product
        ),
        // They group from the left.
        SyntaxKind::Binary if shape == Shape::Product && has_operator(parent, SUMS) => false,
        SyntaxKind::Binary if shape == Shape::Product && has_operator(parent, PRODUCTS) => !first,
        SyntaxKind::Binary if shape == Shape::Sum && has_operator(parent, SUMS) => !first,
        SyntaxKind::Binary | SyntaxKind::Unary => !matches!(shape, Shape::Literal | Shape::Struct),
        _ => true,
    }
}

/// Whether the expression `text`, of `shape`, would end early where a
/// statement starts: `{ .. } + 1` is a block and then `+ 1`.
pub(super) fn ends_early(text: &str, shape: Shape) -> bool {
    let word = text
        .split(|c: char| !c.is_alphanumeric())
        .next()
        .unwrap_or("");
    shape != Shape::Block
        && (text.starts_with('{')
            || matches!(word, "if" | "match" | "while" | "for" | "loop" | "checked"))
}

/// Whether `node` is what a statement, or the value of a block, starts with.
pub(super) fn starts_statement(node: SyntaxNode<'_>) -> bool {
    let start = node.text_range().start;
    std::iter::successors(Some(node), |node| node.parent())
        .take_while(|node| node.text_range().start == start)
        .any(|node| {
            let parent = node.parent().map(|parent| parent.kind());
            parent == Some(SyntaxKind::Block)
        })
}

pub(super) fn parenthesised(node: SyntaxNode<'_>, text: &str, shape: Shape) -> String {
    if needs_parens(node, shape) {
        format!("({text})")
    } else {
        text.to_owned()
    }
}

/// Whether the type of `node` is the same whatever is around it: an integer
/// literal and `@intCast` take theirs from there.
pub(super) fn says_type(node: SyntaxNode<'_>) -> bool {
    let children = || child_nodes(node);
    match node.kind() {
        SyntaxKind::Path
        | SyntaxKind::Call
        | SyntaxKind::MethodCall
        | SyntaxKind::FieldAccess
        | SyntaxKind::Index
        | SyntaxKind::Try
        | SyntaxKind::StructLit
        | SyntaxKind::Jump
        | SyntaxKind::While
        | SyntaxKind::For
        | SyntaxKind::Loop => true,
        SyntaxKind::Literal => {
            let first = node.first_token();
            matches!(first.text(), "true" | "false") || first.text().starts_with('"')
        }
        SyntaxKind::Unary | SyntaxKind::Paren => children().all(says_type),
        SyntaxKind::Binary => {
            let compares = has_operator(node, COMPARISONS) || has_operator(node, &["&&", "||"]);
            // The operands of a shift have types of their own.
            let shifts = direct_tokens(node).any(|token| matches!(token.text(), "<<" | ">>"));
            compares
                || if shifts {
                    children().next().is_some_and(says_type)
                } else {
                    children().any(says_type)
                }
        }
        SyntaxKind::ArrayLit => children().next().is_some_and(says_type),
        SyntaxKind::Block => children()
            .last()
            .is_none_or(|last| !is_expression(last) || says_type(last)),
        SyntaxKind::PrefixedBlock => children().last().is_some_and(says_type),
        SyntaxKind::If => {
            let mut blocks = children().skip(1).peekable();
            blocks.peek().is_none() || blocks.any(says_type)
        }
        SyntaxKind::Match => children()
            .filter(|arm| arm.kind() == SyntaxKind::MatchArm)
            .filter_map(|arm| child_nodes(arm).last())
            .any(says_type),
        _ => false,
    }
}

/// Whether `node` is a literal, or minus one, that is of the type `ty` with
/// nothing around it that says so.
pub(super) fn literal_of(node: SyntaxNode<'_>, ty: &str) -> bool {
    let inner = match node.kind() {
        SyntaxKind::Unary if code(node).starts_with('-') => child_nodes(node).next(),
        _ => Some(node),
    };
    let Some(literal) = inner.filter(|inner| inner.kind() == SyntaxKind::Literal) else {
        return false;
    };
    let text = literal.first_token().text();
    match ty {
        "i32" => text.starts_with(|c: char| c.is_ascii_digit()) && !text.contains(['.', 'e']),
        "bool" => matches!(text, "true" | "false"),
        _ => text.starts_with('"'),
    }
}

/// The names of locals and of the module that `node` uses.
fn names_in<'a>(tree: &SyntaxTree, node: SyntaxNode<'a>) -> BTreeSet<&'a str> {
    node.tokens()
        .filter(|token| token.kind() == TokenKind::SelfValue || super::paths::is_use(tree, *token))
        .map(|token| token.text())
        .collect()
}

/// Whether evaluating `node` reads values and computes, and changes nothing.
pub(super) fn computes(node: SyntaxNode<'_>) -> bool {
    descendants(node).into_iter().all(|node| {
        matches!(
            node.kind(),
            SyntaxKind::Literal
                | SyntaxKind::Paren
                | SyntaxKind::Unary
                | SyntaxKind::Binary
                | SyntaxKind::Path
                | SyntaxKind::FieldAccess
                | SyntaxKind::Index
        )
    })
}

/// Whether the body does nothing that shows before `at`.
fn first_thing(body: SyntaxNode<'_>, at: u32) -> bool {
    descendants(body)
        .into_iter()
        .filter(|node| node.text_range().end <= at)
        .all(|node| {
            matches!(
                node.kind(),
                SyntaxKind::Literal
                    | SyntaxKind::Paren
                    | SyntaxKind::Path
                    | SyntaxKind::FieldAccess
                    | SyntaxKind::Type
                    | SyntaxKind::LetPattern
            )
        })
}

impl<'a> Callee<'a> {
    fn find(
        program: &mut Program,
        items: &Items<'a>,
        written: &str,
    ) -> Result<(Self, &'a ResolvedDeclaration), Refusal> {
        let analysis = items.analysis;
        let (module, name) = match written.rsplit_once(".rue::") {
            Some((module, name)) => (Some(format!("{module}.rue")), name),
            None => (None, written),
        };
        if let Some((owner, method)) = name.rsplit_once('.')
            && super::extract::built_method(analysis, module.as_deref(), owner, method)?.is_some()
        {
            return Err(Refusal::new(
                "not-supported",
                format!(
                    "`{owner}` is a function that returns a type, and the compiler does not say which calls reach `{method}` of the types it builds"
                ),
            ));
        }
        let found = functions_named(analysis, items, written)?;
        let [declaration] = found.as_slice() else {
            return Err(Refusal::new(
                "bad-arguments",
                "name one function; inline several with a script",
            ));
        };
        let gone = || Refusal::new("no-tree", format!("`{written}` has no body"));
        let info = declaration
            .location
            .and_then(|(file, ..)| analysis.file(file))
            .ok_or_else(gone)?;
        let node = items.node(declaration).ok_or_else(gone)?;
        let tree = info.tree().ok_or_else(gone)?;
        let body = body_of(node).ok_or_else(gone)?;
        let text = info.text();
        // `-> !` gives nothing, like no type.
        let result = written_type(node).filter(|ty| code(*ty) != "!");
        if result.is_some_and(|ty| code(ty) == "type") {
            return Err(Refusal::new(
                "not-supported",
                format!("`{written}` gives a type, which has no body to put at a use"),
            ));
        }
        let facts = Facts::of(program, analysis, info, node)?;
        let called = || {
            let target = ResolvedUseTarget::Definition(declaration.id.clone());
            analysis.sites.iter().any(|site| site.target == target)
        };
        // An empty body has no facts.
        if facts.is_empty() && (child_nodes(body).next().is_some() || !called()) {
            return Err(Refusal::new(
                "not-analysed",
                format!(
                    "the compiler did not check `{written}`, since it is generic and nothing calls it, or it has errors, so what its body moves and drops is not known"
                ),
            ));
        }

        let mut statements = child_nodes(body).collect::<Vec<_>>();
        let last = statements.last().copied();
        let inner = |node: SyntaxNode<'a>| match node.kind() {
            SyntaxKind::ExprStatement => child_nodes(node).next().unwrap_or(node),
            _ => node,
        };
        let mut value = None;
        let mut end = None;
        if let Some(last) = last {
            if is_return(last) {
                value = child_nodes(inner(last)).next();
                end = Some(last);
                statements.pop();
            } else if is_expression(last) {
                value = Some(last);
                end = value;
                statements.pop();
            }
        }
        let trimmed = |start: u32, end: u32| {
            let part = &text[start as usize..end as usize];
            let from = start + (part.len() - part.trim_start().len()) as u32;
            let to = end - (part.len() - part.trim_end().len()) as u32;
            (from < to).then_some((from, to))
        };
        let (open, close) = (body.text_range().start + 1, body.text_range().end - 1);
        let (lead, trail) = match end {
            Some(end) => {
                let range = end.text_range();
                (trimmed(open, range.start), trimmed(range.end, close))
            }
            None => (trimmed(open, close), None),
        };

        let uses = local_uses(tree, &[node]);
        let early = descendants(body)
            .into_iter()
            .filter(|found| around(*found, is_function) == Some(node))
            .filter(|found| end.is_none_or(|end| !is_return(end) || *found != inner(end)))
            .find(|found| {
                found.kind() == SyntaxKind::Try
                    || found.kind() == SyntaxKind::Jump
                        && matches!(found.first_token().text(), "return" | "yield")
            });
        let of = |bound_at: u32| {
            let uses = uses.iter().filter(|used| used.bound_at() == bound_at);
            uses.copied().collect::<Vec<_>>()
        };
        let moved = |uses: &[LocalUse<'a>]| {
            uses.iter().any(|used| {
                facts
                    .accesses(used.start())
                    .contains(&(PlaceAccess::Move, false))
                    && always_runs(used.token.parent(), &[body])
                    && early.is_none_or(|early| early.text_range().start > used.start())
            })
        };
        let addresses = addressed(body);
        let addressed =
            |uses: &[LocalUse<'a>]| uses.iter().any(|used| addresses.contains(&used.start()));
        let mut parameters = Vec::new();
        if let Some(own) = receiver(node) {
            let mode = match previous_token(tree, own).map(|token| token.kind()) {
                Some(TokenKind::Borrow) => Mode::Borrow,
                Some(TokenKind::Inout) => Mode::Inout,
                _ => Mode::Value,
            };
            let uses = of(own.text_range().start);
            let types = facts.local(&uses.iter().map(LocalUse::start).collect::<Vec<_>>(), None);
            parameters.push(Parameter {
                name: "self",
                bound_at: own.text_range().start,
                mode,
                ty: None,
                copy: types
                    .as_ref()
                    .is_some_and(|types| types.iter().all(|ty| ty.is_copy)),
                destructor: match &types {
                    Some(types) => destructor(types),
                    None => Some("its type".to_owned()),
                },
                moved: moved(&uses),
                addressed: addressed(&uses),
                uses,
            });
        }
        for param in child_nodes(node).filter(|child| child.kind() == SyntaxKind::Param) {
            let name = direct_tokens(param).find(is_ident).ok_or_else(gone)?;
            let has = |kind: TokenKind| direct_tokens(param).any(|token| token.kind() == kind);
            let mode = if is_comptime(param) {
                Mode::Comptime
            } else if has(TokenKind::Borrow) {
                Mode::Borrow
            } else if has(TokenKind::Inout) {
                Mode::Inout
            } else {
                Mode::Value
            };
            let ty = written_type(param);
            let uses = of(name.text_range().start);
            let types = facts.local(&uses.iter().map(LocalUse::start).collect::<Vec<_>>(), None);
            let copy = match &types {
                Some(types) => types.iter().all(|ty| ty.is_copy),
                None => ty.is_some_and(|ty| PLAIN.contains(&code(ty))),
            };
            let destructor = match &types {
                Some(types) => destructor(types),
                None => ty.and_then(|ty| Owned::of(items, &info.logical, ty).destructor(items)),
            };
            parameters.push(Parameter {
                name: name.text(),
                bound_at: name.text_range().start,
                mode,
                ty,
                copy,
                destructor,
                moved: moved(&uses),
                addressed: addressed(&uses),
                uses,
            });
        }
        // What the statements of the body itself declare.
        let owns = statements
            .iter()
            .filter(|node| node.kind() == SyntaxKind::Let)
            .find_map(|statement| {
                let pattern = child_nodes(*statement).next()?;
                let names = bound_names(pattern);
                let uses = names
                    .iter()
                    .flat_map(|name| of(name.text_range().start))
                    .collect::<Vec<_>>();
                if names.len() == 1 && moved(&uses) {
                    return None;
                }
                let starts = uses.iter().map(LocalUse::start).collect::<Vec<_>>();
                let plain = !child_nodes(pattern).any(|_| true);
                let declared = plain.then(|| statement.text_range().start);
                destructor(&facts.local(&starts, declared)?)
            });
        let owner = around(node, |kind| {
            matches!(
                kind,
                SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::TypeLit
            )
        });
        Ok((
            Self {
                info,
                tree,
                node,
                handle: match &declaration.id.owner {
                    Some(owner) => format!("{owner}.{}", declaration.id.name),
                    None => handle(items, &declaration.id),
                },
                parameters,
                statements,
                lead,
                value,
                trail,
                early,
                uses,
                result,
                owner,
                owns,
            },
            declaration,
        ))
    }

    fn body(&self) -> SyntaxNode<'a> {
        body_of(self.node).expect("found with one")
    }

    /// The names its body's own statements bind, and where.
    fn bound(&self) -> Vec<SyntaxToken<'a>> {
        let lets = self
            .statements
            .iter()
            .filter(|node| node.kind() == SyntaxKind::Let);
        lets.filter_map(|node| child_nodes(*node).next())
            .flat_map(bound_names)
            .collect()
    }
}

/// Types whose values are copied.
pub(super) const PLAIN: &[&str] = &[
    "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "isize", "usize", "f32", "f64", "bool",
    "()",
];

/// One argument of one call.
struct Argument<'a> {
    node: SyntaxNode<'a>,
    text: String,
    shape: Shape,
    /// The names it uses.
    names: BTreeSet<&'a str>,
    /// How the parameter takes it; None puts it in the parameter's places.
    bound: Option<String>,
}

/// What stands where a call was.
struct Placed {
    start: u32,
    end: u32,
    text: String,
    /// Pieces of the function's text, as (from, length, offset in `text`).
    body: Vec<(u32, u32, u32)>,
    /// And of the caller's.
    caller: Vec<(u32, u32, u32)>,
    form: &'static str,
}

struct Inlining<'a, 'i> {
    items: &'i Items<'a>,
    callee: Callee<'a>,
    /// The calls to replace, by file and where each starts.
    chosen: BTreeMap<(u32, u32), Call<'a>>,
    notes: BTreeSet<String>,
}

impl<'a> Inlining<'a, '_> {
    fn refuse(&self, code: &'static str, call: Call<'a>, why: String) -> Refusal {
        let (line, column) = call.info.line_col(call.node.text_range().start);
        Refusal::new(
            code,
            format!(
                "`{}` cannot be inlined at {}: {why}; choose the other calls with sites, or change this one first",
                self.callee.handle,
                label(call.info, call.node)
            ),
        )
        .with(json!([call.info.path, [line, column, call.info.line_text(line, column)]]))
    }

    /// The text of `node`, with the chosen calls in it replaced.
    fn source(&mut self, info: &'a FileInfo, node: SyntaxNode<'a>) -> Result<String, Refusal> {
        let range = node.text_range();
        let inside = self
            .chosen
            .range((info.file, range.start)..(info.file, range.end))
            .map(|(_, call)| *call)
            .collect::<Vec<_>>();
        let mut text = String::new();
        let mut cursor = range.start;
        for call in inside {
            let at = call.node.text_range();
            if at.start < cursor || at.end > range.end {
                continue;
            }
            let placed = self.expression(call)?;
            text.push_str(&info.text()[cursor as usize..at.start as usize]);
            text.push_str(&placed.text);
            cursor = at.end;
        }
        text.push_str(&info.text()[cursor as usize..range.end as usize]);
        Ok(text)
    }

    /// The call's arguments, the receiver first, each with what takes it.
    fn arguments(&mut self, call: Call<'a>) -> Result<Vec<Argument<'a>>, Refusal> {
        let info = call.info;
        let tree = info.tree().expect("holds the call");
        let (.., elements) = arguments_of(call.node).ok_or_else(|| {
            self.refuse(
                "inexact-site",
                call,
                "its arguments have no text".to_owned(),
            )
        })?;
        let mut nodes = elements
            .iter()
            .filter_map(|element| argument_node(call.node, element))
            .collect::<Vec<_>>();
        if self
            .callee
            .parameters
            .first()
            .is_some_and(|one| one.name == "self")
        {
            nodes.splice(0..0, child_nodes(call.node).next());
        }
        if nodes.len() != self.callee.parameters.len() {
            return Err(self.refuse(
                "arity-mismatch",
                call,
                format!(
                    "it passes {} for {}",
                    counted(nodes.len(), "argument"),
                    counted(self.callee.parameters.len(), "parameter")
                ),
            ));
        }
        let mut arguments = Vec::new();
        for node in nodes {
            arguments.push(Argument {
                node,
                text: self.source(info, node)?,
                shape: shape(node),
                names: names_in(tree, node),
                bound: None,
            });
        }

        // What each is.
        let local = |node: SyntaxNode<'a>| {
            root_of(node).filter(|root| {
                root.kind() == TokenKind::SelfValue || local_at(node, root.text()).is_some()
            })
        };
        // A variable or a field of one, or a constant.
        let named = |node: SyntaxNode<'a>| {
            (node.kind() == SyntaxKind::Path || node.kind() == SyntaxKind::FieldAccess)
                && (path_of(node).is_some()
                    || node.tokens().all(|token| {
                        matches!(token.kind(), TokenKind::SelfValue | TokenKind::Dot)
                            || is_ident(&token)
                    }))
        };
        let module = &info.logical;
        let constant = |node: SyntaxNode<'a>| {
            local(node).is_none() && only_a_value(self.items, module, node, false)
        };
        let lent = |index: usize| self.callee.parameters[index].mode == Mode::Inout;
        let changed = (0..arguments.len())
            .filter(|index| lent(*index))
            .filter_map(|index| root_of(arguments[index].node))
            .map(|root| root.text())
            .collect::<BTreeSet<_>>();
        let others = (0..arguments.len())
            .filter(|index| {
                let argument = &arguments[*index];
                let parameter = &self.callee.parameters[*index];
                match parameter.mode {
                    Mode::Comptime => false,
                    Mode::Borrow | Mode::Inout if is_place(argument.node) => false,
                    _ => !named(argument.node) && !constant(argument.node),
                }
            })
            .collect::<Vec<_>>();
        let body = self.callee.body();
        let mut take = Vec::new();
        for (index, argument) in arguments.iter().enumerate() {
            let parameter = &self.callee.parameters[index];
            let node = argument.node;
            let ty = parameter.ty.map_or("", |ty| code(ty));
            let mentioned = |one: &usize| {
                *one != index
                    && !computes(arguments[*one].node)
                    && root_of(node).is_some_and(|root| arguments[*one].names.contains(root.text()))
            };
            // A method's receiver, and what a field is taken of, must be a place.
            let as_place = || {
                parameter.uses.iter().any(|used| {
                    let outer = used.token.parent().parent();
                    outer.is_some_and(|outer| {
                        matches!(
                            outer.kind(),
                            SyntaxKind::MethodCall | SyntaxKind::FieldAccess | SyntaxKind::Index
                        ) && child_nodes(outer).next() == Some(used.token.parent())
                    })
                })
            };
            let direct = match parameter.mode {
                Mode::Comptime => true,
                Mode::Borrow | Mode::Inout if is_place(node) => {
                    let indexes = descendants(node)
                        .into_iter()
                        .filter(|node| node.kind() == SyntaxKind::Index)
                        .filter_map(|node| child_nodes(node).nth(1))
                        .collect::<Vec<_>>();
                    for index in &indexes {
                        let steady = index.kind() == SyntaxKind::Literal
                            || constant(*index)
                            || named(*index)
                                && root_of(*index)
                                    .is_some_and(|root| !changed.contains(root.text()));
                        let moved = root_of(*index).is_some_and(|root| {
                            others
                                .iter()
                                .any(|one| arguments[*one].names.contains(root.text()))
                        });
                        if !steady || moved {
                            return Err(self.refuse(
                                "not-supported",
                                call,
                                format!("the index in `{}` is computed once for the call, and the body may use the place several times or change it; give the index a variable of its own first", first_line(code(node))),
                            ));
                        }
                    }
                    let first = parameter
                        .uses
                        .iter()
                        .find(|used| body.text_range().start < used.start());
                    let at_once = first.is_some_and(|used| {
                        always_runs(used.token.parent(), &[body]) && first_thing(body, used.start())
                    }) && others.is_empty();
                    if !indexes.is_empty() && !at_once {
                        self.notes.insert(format!("MAY CHANGE: an index out of bounds in an argument such as `{}` no longer traps before the body runs: it traps where the body first uses it, and not at all when the body does not get there", first_line(code(node))));
                    }
                    if others.iter().any(mentioned) {
                        return Err(self.refuse(
                            "not-supported",
                            call,
                            format!(
                                "another argument may change `{}`, which this one lends",
                                first_line(code(node))
                            ),
                        ));
                    }
                    true
                }
                // What an accessor lends has no name to give it.
                Mode::Borrow if !parameter.copy && self.lends(node).is_some() => {
                    let (receiver, list) = (child_nodes(node).next(), child_nodes(node).last());
                    let steady = |node: SyntaxNode<'a>| {
                        constant(node)
                            || named(node)
                                && root_of(node).is_some_and(|root| !changed.contains(root.text()))
                    };
                    let again = self.lends(node) == Some(true)
                        && receiver.is_some_and(steady)
                        && list.is_some_and(|list| child_nodes(list).all(steady))
                        && !others.iter().any(|one| *one != index && mentioned(one));
                    if !again {
                        return Err(self.refuse(
                            "not-supported",
                            call,
                            format!("`{}` is lent by an accessor for this call only, so it cannot be kept in a variable, and evaluating it again for each use may not give the same", first_line(code(node))),
                        ));
                    }
                    let first = parameter
                        .uses
                        .iter()
                        .find(|used| body.text_range().start < used.start());
                    if !first.is_some_and(|used| {
                        always_runs(used.token.parent(), &[body]) && first_thing(body, used.start())
                    }) {
                        self.notes.insert(format!("MAY CHANGE: `{}` is looked up where the body uses it, so an index out of bounds no longer traps before the body runs: it traps there, and not at all when the body does not get there", first_line(code(node))));
                    }
                    true
                }
                // Its address is that of a copy.
                _ if parameter.addressed => false,
                _ if constant(node) && as_place() => false,
                _ if constant(node) => {
                    says_type(node) && (parameter.copy || parameter.destructor.is_none())
                        || literal_of(node, ty)
                }
                _ if named(node) => {
                    let root = root_of(node).map_or("", |root| root.text());
                    let steady = !changed.contains(root) && !others.iter().any(mentioned);
                    let owned = parameter.copy || parameter.destructor.is_none() || parameter.moved;
                    steady && owned
                }
                // Anything else is evaluated once and where it was: it can
                // only be where the body starts by using it.
                _ => {
                    let alone = others.len() == 1;
                    let apart = computes(node)
                        || (0..arguments.len()).all(|one| {
                            one == index
                                || root_of(arguments[one].node)
                                    .is_none_or(|root| !argument.names.contains(root.text()))
                        });
                    let used = match parameter.uses.as_slice() {
                        [used] if body.text_range().start < used.start() => Some(used),
                        _ => None,
                    };
                    alone
                        && !as_place()
                        && apart
                        && says_type(node)
                        && (parameter.destructor.is_none() || parameter.moved)
                        && used.is_some_and(|used| {
                            always_runs(used.token.parent(), &[body])
                                && first_thing(body, used.start())
                        })
                }
            };
            take.push(direct);
        }
        for (index, direct) in take.into_iter().enumerate() {
            let parameter = &self.callee.parameters[index];
            if !direct {
                let used = parameter
                    .uses
                    .iter()
                    .any(|used| body.text_range().start < used.start());
                let name = match parameter.name {
                    "self" => "this".to_owned(),
                    name if used || name.starts_with('_') => name.to_owned(),
                    name => format!("_{name}"),
                };
                arguments[index].bound = Some(name);
            }
        }
        Ok(arguments)
    }

    /// Whether `node` calls an accessor (`-> borrow T`), as far as its name
    /// says, and whether only std's, which does nothing else, has that name.
    fn lends(&self, node: SyntaxNode<'a>) -> Option<bool> {
        if !matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
            return None;
        }
        let list = child_nodes(node)
            .last()
            .filter(|list| list.kind() == SyntaxKind::ArgList)?;
        let until = list.text_range().start;
        let name = node
            .tokens()
            .take_while(|token| token.text_range().start < until)
            .filter(is_ident)
            .last()?;
        let mut std_only = None;
        for info in &self.items.analysis.files {
            let Some(tree) = info.tree() else { continue };
            for (one, two) in tree.root().tokens().zip(tree.root().tokens().skip(1)) {
                if one.kind() != TokenKind::Fn || two.text() != name.text() {
                    continue;
                }
                let accessor = written_type(two.parent()).is_some_and(|ty| {
                    previous_token(tree, ty.first_token()).is_some_and(|token| {
                        matches!(token.kind(), TokenKind::Borrow | TokenKind::Inout)
                    })
                });
                if accessor {
                    std_only = Some(std_only.unwrap_or(true) && info.is_std);
                }
            }
        }
        std_only
    }

    /// A name like `name` that nothing around the call or in the body has.
    fn fresh(&self, call: Call<'a>, name: &str) -> String {
        let caller = around(call.node, is_function).unwrap_or(call.node);
        let used = |name: &str| {
            let nodes = [caller, self.callee.node];
            nodes
                .iter()
                .any(|node| node.tokens().any(|token| token.text() == name))
                || self.items.get(&call.info.logical, name).is_some()
        };
        std::iter::once(name.to_owned())
            .chain((2..).map(|index| format!("{name}_{index}")))
            .find(|name| !used(name))
            .expect("some name is free")
    }

    /// What to write for the names in the body at this call, and which names
    /// the arguments are bound to.
    fn changes(
        &mut self,
        call: Call<'a>,
        arguments: &mut [Argument<'a>],
    ) -> Result<Changes, Refusal> {
        let info = call.info;
        let callee = &self.callee;
        let mut changes = Changes::new();
        let whole = callee.node.text_range();

        // Names of the function's module, as this file reaches them.
        let mut heads: Vec<(SyntaxToken<'a>, String)> = Vec::new();
        for token in callee.node.tokens() {
            let at = token.text_range().start;
            if !super::paths::is_use(callee.tree, token)
                || local_at(token.parent(), token.text()).is_some()
            {
                continue;
            }
            let Some(there) = self.items.get(&callee.info.logical, token.text()) else {
                continue;
            };
            let same = info.file == callee.info.file
                || self
                    .items
                    .get(&info.logical, token.text())
                    .is_some_and(|here| self.items.same_meaning(there, here));
            let head = if same {
                token.text().to_owned()
            } else {
                let refuse = |why: String| self.refuse("needs-import", call, why);
                let binding = import_binding(self.items.analysis, info.file, &callee.info.physical)
                    .ok_or_else(|| {
                        refuse(format!(
                            "its body uses `{}` of {}, which this file does not import",
                            token.text(),
                            callee.info.path
                        ))
                    })?;
                if !there.is_public && directory(info) != directory(callee.info) {
                    return Err(refuse(format!(
                        "its body uses `{}`, which is private to the directory of {}",
                        token.text(),
                        callee.info.path
                    )));
                }
                if shorthand(callee.tree, token) {
                    changes.insert(at, (at, format!("{}: {binding}.", token.text())));
                } else {
                    changes.insert(at, (at, format!("{binding}.")));
                }
                binding
            };
            if let Some(local) = local_at(call.node, &head) {
                let (line, _) = info.line_col(local.name.text_range().start);
                return Err(self.refuse(
                    "capture",
                    call,
                    format!(
                        "its body uses `{head}`, which is the local declared on line {line} here"
                    ),
                ));
            }
            heads.push((token, head));
        }
        // `Self`, outside the type.
        let inside = callee.owner.is_some_and(|owner| {
            let range = owner.text_range();
            info.file == callee.info.file && range.contains(&call.node.text_range().start)
        });
        for token in callee
            .node
            .tokens()
            .filter(|token| token.kind() == TokenKind::SelfType)
        {
            if inside {
                break;
            }
            let name = callee
                .owner
                .and_then(|owner| direct_tokens(owner).find(is_ident));
            let name = name.map_or("", |name| name.text());
            let text =
                if self.items.get(&info.logical, name).is_some() || info.file == callee.info.file {
                    name.to_owned()
                } else {
                    import_binding(self.items.analysis, info.file, &callee.info.physical)
                        .map(|binding| format!("{binding}.{name}"))
                        .ok_or_else(|| {
                            self.refuse(
                                "needs-import",
                                call,
                                format!(
                                    "its body uses `Self`, and this file does not import {}",
                                    callee.info.path
                                ),
                            )
                        })?
                };
            let range = token.text_range();
            changes.insert(range.start, (range.end, text));
        }

        // A name put into the body, that the body gives to something else.
        let mut renamed: BTreeMap<u32, SyntaxToken<'a>> = BTreeMap::new();
        let mut rebound = BTreeSet::new();
        let mut meets = |node: SyntaxNode<'a>, name: &str| {
            let Some(binder) = local_at(node, name) else {
                return;
            };
            let at = binder.name.text_range().start;
            match callee.parameters.iter().position(|one| one.bound_at == at) {
                Some(index) => {
                    rebound.insert(index);
                }
                None => {
                    renamed.insert(at, binder.name);
                }
            }
        };
        for (parameter, argument) in callee.parameters.iter().zip(arguments.iter()) {
            for used in parameter.uses.iter().filter(|_| argument.bound.is_none()) {
                for name in &argument.names {
                    meets(used.token.parent(), name);
                }
            }
        }
        for (token, head) in heads.iter().filter(|(token, head)| token.text() != head) {
            meets(token.parent(), head);
        }
        for index in 0..arguments.len() {
            for later in &arguments[index + 1..] {
                let bound = arguments[index].bound.as_deref();
                if later.bound.is_some() && bound.is_some_and(|name| later.names.contains(name)) {
                    rebound.insert(index);
                }
            }
        }
        for index in rebound {
            if let Some(name) = arguments[index].bound.take() {
                arguments[index].bound = Some(self.fresh(call, &name));
            }
        }
        for (at, binder) in renamed {
            let name = self.fresh(call, binder.text());
            let uses = callee.uses.iter().filter(|used| used.bound_at() == at);
            for token in std::iter::once(binder).chain(uses.map(|used| used.token)) {
                let range = token.text_range();
                let labelled = shorthand(callee.tree, token)
                    || token.parent().kind() == SyntaxKind::StructPatternField
                        && next_token(callee.tree, token)
                            .is_none_or(|next| next.kind() != TokenKind::Colon);
                let label = if labelled {
                    format!("{}: ", token.text())
                } else {
                    String::new()
                };
                changes.insert(range.start, (range.end, format!("{label}{name}")));
            }
        }
        // The parameters.
        for (parameter, argument) in callee.parameters.iter().zip(arguments.iter()) {
            for used in &parameter.uses {
                let range = used.token.text_range();
                let node = used.token.parent();
                let text = match &argument.bound {
                    Some(name) if name == parameter.name => continue,
                    Some(name) => name.clone(),
                    None if shorthand(callee.tree, used.token) => argument.text.clone(),
                    None => parenthesised(node, &argument.text, argument.shape),
                };
                if text == parameter.name {
                    continue;
                }
                let text = if shorthand(callee.tree, used.token) {
                    format!("{}: {text}", parameter.name)
                } else {
                    text
                };
                if whole.contains(&range.start) {
                    changes.insert(range.start, (range.end, text));
                }
            }
        }
        Ok(changes)
    }

    /// The call replaced by an expression.
    fn expression(&mut self, call: Call<'a>) -> Result<Placed, Refusal> {
        self.placed(call, false)
    }

    /// What replaces the call, or with `whole` the statement that it is.
    fn placed(&mut self, call: Call<'a>, whole: bool) -> Result<Placed, Refusal> {
        let info = call.info;
        let text = info.text();
        let mut arguments = self.arguments(call)?;
        let changes = self.changes(call, &mut arguments)?;
        let callee = &self.callee;
        let eol = eol_of(text);
        let range = call.node.text_range();

        // The statement the call is all of.
        let parent = call.node.parent();
        let statement = parent
            .filter(|_| whole)
            .and_then(|parent| match parent.kind() {
                SyntaxKind::Block => Some(call.node),
                SyntaxKind::ExprStatement | SyntaxKind::Let => Some(parent),
                SyntaxKind::Assign => {
                    let place = child_nodes(parent).next()?;
                    let names = place.tokens().all(|token| {
                        !matches!(token.kind(), TokenKind::LBracket | TokenKind::LParen)
                    });
                    (names && place != call.node).then_some(parent)
                }
                SyntaxKind::Jump if parent.first_token().text() == "return" => parent
                    .parent()
                    .filter(|outer| matches!(outer.kind(), SyntaxKind::ExprStatement)),
                _ => None,
            });
        let statement = statement.filter(|statement| {
            statement
                .parent()
                .is_some_and(|parent| parent.kind() == SyntaxKind::Block)
        });
        let returned = statement.is_some_and(is_return);
        let caller = around(call.node, is_function);
        let ends = returned
            || gives_result(call.node)
                && caller.is_some_and(|caller| caller.kind() != SyntaxKind::Test);
        if let Some(early) = callee.early.filter(|_| !ends) {
            let (line, _) = callee.info.line_col(early.text_range().start);
            return Err(self.refuse(
                "leaves-function",
                call,
                format!(
                    "its `{}` on line {line} would leave the caller",
                    first_line(code(early))
                ),
            ));
        }
        let accessor = callee.result.is_some_and(|ty| {
            previous_token(callee.tree, ty.first_token())
                .is_some_and(|token| matches!(token.kind(), TokenKind::Borrow | TokenKind::Inout))
        });

        // The `let`s of the arguments.
        let mut lets = Vec::new();
        for (parameter, argument) in callee.parameters.iter().zip(&arguments) {
            let Some(name) = &argument.bound else {
                continue;
            };
            let ty = parameter.ty.filter(|_| !says_type(argument.node));
            let ty = ty.map(|ty| {
                let mut moved = Moved::default();
                let range = ty.text_range();
                moved.add(callee.info.text(), (range.start, range.end), "", &changes);
                format!(": {}", moved.text)
            });
            lets.push(format!(
                "let {name}{} = {};",
                ty.unwrap_or_default(),
                argument.text
            ));
        }
        let owned = callee.owns.is_some()
            || callee
                .parameters
                .iter()
                .zip(&arguments)
                .any(|(parameter, argument)| {
                    argument.bound.is_some() && parameter.destructor.is_some() && !parameter.moved
                });

        // `let x = value; x` is the value.
        let source = callee.info.text();
        let mut lead = callee.lead;
        let mut value = callee.value;
        let local = value
            .filter(|value| value.kind() == SyntaxKind::Path)
            .and_then(|value| {
                let used = callee
                    .uses
                    .iter()
                    .find(|used| used.start() == value.text_range().start)?;
                let holder = holder_of(used.binder)?;
                let declared =
                    callee.statements.contains(&holder) && holder.kind() == SyntaxKind::Let;
                declared.then_some((used.binder, holder))
            });
        if let Some((binder, holder)) = local
            && callee.statements.last() == Some(&holder)
            && let Some(given) = child_nodes(holder).last()
            && (written_type(holder).is_none() || says_type(given))
            && holder.first_token().text() == "let"
            && callee
                .uses
                .iter()
                .filter(|used| used.bound_at() == binder.text_range().start)
                .count()
                == 1
            && source[given.text_range().end as usize
                ..value.map_or(0, |value| value.text_range().start) as usize]
                .trim()
                == ";"
            && let Some((from, _)) = lead
        {
            let to = holder.text_range().start;
            let kept = source[from as usize..to as usize].trim_end().len() as u32;
            lead = (kept > 0).then_some((from, from + kept));
            value = Some(given);
        }
        let given_shape = value.map_or(Shape::Atom, |value| {
            let used = callee.uses.iter().find(|used| {
                value.kind() == SyntaxKind::Path && used.start() == value.text_range().start
            });
            let argument = used.and_then(|used| {
                let index = callee
                    .parameters
                    .iter()
                    .position(|one| one.bound_at == used.bound_at())?;
                arguments[index]
                    .bound
                    .is_none()
                    .then(|| arguments[index].shape)
            });
            argument.unwrap_or_else(|| shape(value))
        });
        // A literal's type is what the function declares.
        let result = callee.result.map(|ty| {
            let mut moved = Moved::default();
            let range = ty.text_range();
            moved.add(source, (range.start, range.end), "", &changes);
            moved.text
        });
        let untyped = value.filter(|value| {
            let argument =
                callee
                    .parameters
                    .iter()
                    .zip(&arguments)
                    .find(|(parameter, argument)| {
                        argument.bound.is_none()
                            && parameter
                                .uses
                                .iter()
                                .any(|used| used.start() == value.text_range().start)
                            && value.kind() == SyntaxKind::Path
                    });
            let node = argument.map_or(*value, |(_, argument)| argument.node);
            let ty = result.as_deref().unwrap_or("()");
            callee.result.is_some() && !says_type(node) && !literal_of(node, ty)
        });
        let untyped = untyped.is_some()
            && !typed_around(call.node, &|call| {
                self.chosen.values().any(|chosen| chosen.node == call)
            });
        let callee = &self.callee;

        let simple = lets.is_empty() && lead.is_none() && callee.trail.is_none();
        if accessor && !simple {
            return Err(self.refuse(
                "not-supported",
                call,
                "it gives a place (`-> borrow T`), and its body is more than that place".to_owned(),
            ));
        }
        let mut out = Writer {
            text: String::new(),
            body: Vec::new(),
            caller: Vec::new(),
            source,
            changes: &changes,
        };
        // In place of the statement, when its names and what it drops do not
        // reach what follows.
        if let Some(statement) = statement
            && (!simple || untyped)
        {
            let range = statement.text_range();
            let last = statement
                .parent()
                .and_then(|block| child_nodes(block).last())
                == Some(statement);
            let mut names = callee
                .bound()
                .iter()
                .map(|name| {
                    let change = changes.get(&name.text_range().start);
                    change.map_or_else(
                        || name.text().to_owned(),
                        |(_, new)| new.rsplit(": ").next().unwrap_or(new).to_owned(),
                    )
                })
                .chain(
                    arguments
                        .iter()
                        .filter_map(|argument| argument.bound.clone()),
                )
                .collect::<BTreeSet<_>>();
            // `let r = f();` with a body that ends in its own `r`.
            let pattern = child_nodes(statement)
                .next()
                .filter(|_| statement.kind() == SyntaxKind::Let);
            let same = local.filter(|(binder, _)| {
                pattern.is_some_and(|pattern| {
                    let bound = bound_names(pattern);
                    !child_nodes(pattern).any(|_| true)
                        && value.is_some_and(|value| value.kind() == SyntaxKind::Path)
                        && bound.iter().map(|one| one.text()).eq([binder.text()])
                        && !changes.contains_key(&binder.text_range().start)
                        && written_type(statement).is_none()
                        && (is_mut(callee.tree, *binder)
                            || !bound
                                .iter()
                                .any(|one| is_mut(info.tree().expect("it has one"), *one)))
                })
            });
            if let Some((binder, _)) = same {
                names.remove(binder.text());
            }
            let block = statement.parent().expect("in one").text_range();
            let after = around(call.node, is_function)
                .unwrap_or(call.node)
                .tokens()
                .any(|token| {
                    let at = token.text_range().start;
                    block.contains(&at)
                        && at >= range.start
                        && !call.node.text_range().contains(&at)
                        && names.contains(token.text())
                        && !pattern.is_some_and(|pattern| pattern.text_range().contains(&at))
                });
            let unit = value.is_none()
                && !matches!(statement.kind(), SyntaxKind::ExprStatement)
                && statement != call.node;
            let retyped =
                untyped && pattern.is_none_or(|pattern| child_nodes(pattern).any(|_| true));
            if !after && (!owned || last || returned) && !unit && !retyped {
                let indent = line_indent(text, range.start);
                let sole = [&callee.lead, &callee.trail]
                    .into_iter()
                    .flatten()
                    .all(|(from, to)| !source[*from as usize..*to as usize].contains(['\n', '/']))
                    && !super::introduce::first_on_line(text, range.start);
                let joint = if sole {
                    " ".to_owned()
                } else {
                    format!("{eol}{indent}")
                };
                for one in &lets {
                    out.text.push_str(one);
                    out.text.push_str(&joint);
                }
                if let Some(lead) = lead {
                    out.body(lead, &indent);
                    out.text.push_str(&joint);
                }
                // A comment on the last line stays on it.
                let rest = text[range.end as usize..].split('\n').next();
                let beside = callee.trail.filter(|(from, to)| {
                    let before = source[..*from as usize].trim_end_matches([' ', '\t']);
                    rest.is_none_or(|rest| rest.trim().is_empty())
                        && !before.ends_with('\n')
                        && !source[*from as usize..*to as usize].contains('\n')
                        && same.is_none()
                        && (value.is_some() || returned)
                });
                if let Some(trail) = callee.trail.filter(|_| beside.is_none()) {
                    out.body(trail, &indent);
                    out.text.push_str(&joint);
                }
                match value {
                    _ if same.is_some() => {}
                    None if returned => out.text.push_str("return;"),
                    None => {}
                    Some(value) => {
                        let value_range = value.text_range();
                        let call_range = call.node.text_range();
                        let alone =
                            matches!(statement.kind(), SyntaxKind::ExprStatement) && !returned;
                        out.caller(text, range.start, call_range.start);
                        if untyped && let Some(pattern) = pattern {
                            let at = pattern.text_range().end - range.start;
                            let rest = out.text.split_off(
                                out.text.len() - (call_range.start - range.start - at) as usize,
                            );
                            out.text.push_str(&format!(
                                ": {}{rest}",
                                result.as_deref().unwrap_or("()")
                            ));
                            out.caller.clear();
                        }
                        let block_like =
                            alone && given_shape == Shape::Block && callee.result.is_none();
                        out.body((value_range.start, value_range.end), &indent);
                        if !block_like {
                            out.caller(text, call_range.end, range.end);
                        }
                    }
                }
                let kept = out.text.trim_end().len();
                out.text.truncate(kept);
                if let Some(trail) = beside {
                    let before = &source[..trail.0 as usize];
                    let spaces = before.trim_end_matches(' ').len();
                    out.text.push_str(&before[spaces..]);
                    out.body(trail, &indent);
                }
                return Ok(out.placed(range.start, range.end, "statements"));
            }
        }
        // `f();` as a block needs no `;`.
        let alone = statement.filter(|statement| {
            statement.kind() == SyntaxKind::ExprStatement && !returned && callee.result.is_none()
        });
        let (start, end) = alone.map_or((range.start, range.end), |statement| {
            (statement.text_range().start, statement.text_range().end)
        });
        if simple
            && !untyped
            && let Some(value) = value
        {
            let alone = alone.is_some() && given_shape == Shape::Block;
            let (start, end) = if alone {
                (start, end)
            } else {
                (range.start, range.end)
            };
            let value_range = value.text_range();
            let mut given = Moved::default();
            given.add(source, (value_range.start, value_range.end), "", &changes);
            let parens = needs_parens(call.node, given_shape)
                || ends_early(&given.text, given_shape) && starts_statement(call.node);
            if parens {
                out.text.push('(');
            }
            out.body(
                (value_range.start, value_range.end),
                &line_indent(text, range.start),
            );
            if parens {
                out.text.push(')');
            }
            return Ok(out.placed(start, end, "expression"));
        }
        if simple && value.is_none() {
            // An empty body: a statement goes with its line.
            let rest = text[end as usize..].split('\n').next().unwrap_or("");
            if alone.is_some()
                && super::introduce::first_on_line(text, start)
                && rest.trim().is_empty()
            {
                let start = start - line_indent(text, start).len() as u32;
                let end = (end as usize + rest.len() + 1).min(text.len()) as u32;
                return Ok(out.placed(start, end, "nothing"));
            }
            out.text.push_str(if alone.is_some() { "{}" } else { "()" });
            return Ok(out.placed(start, end, "expression"));
        }
        // The compiler fails on one that branches there.
        let asserted = std::iter::successors(call.node.parent(), |node| node.parent())
            .take_while(|node| node.kind() != SyntaxKind::Block)
            .take_while(|node| !matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall))
            .any(|node| node.kind() == SyntaxKind::Intrinsic && code(node).starts_with("@assert"));
        let branches = descendants(callee.body()).into_iter().any(|node| {
            shape(node) == Shape::Block && node.kind() != SyntaxKind::Block && node != callee.body()
        });
        if asserted && branches {
            return Err(self.refuse("not-supported", call, "the compiler cannot build a block that branches as an argument of @assert; give the call a variable of its own first".to_owned()));
        }
        let indent = line_indent(text, range.start);
        let step = if uses_tabs(text) { "\t" } else { "    " };
        let short = |range: Option<(u32, u32)>| {
            range.is_none_or(|(from, to)| {
                !source[from as usize..to as usize].contains(['\n', '/']) && to - from < 50
            })
        };
        let value_range = value.map(|value| (value.text_range().start, value.text_range().end));
        let one_line = short(lead)
            && short(callee.trail)
            && short(value_range)
            && lets.iter().all(|one| !one.contains('\n'))
            && lets.iter().map(String::len).sum::<usize>() < 60;
        let inner = format!("{indent}{step}");
        let joint = if one_line {
            " ".to_owned()
        } else {
            format!("{eol}{inner}")
        };
        let parens = needs_parens(call.node, Shape::Block);
        out.text.push_str(if parens { "({" } else { "{" });
        for one in &lets {
            out.text.push_str(&joint);
            out.text.push_str(one);
        }
        for part in [lead, callee.trail].into_iter().flatten() {
            out.text.push_str(&joint);
            out.body(part, &inner);
        }
        if let Some(value) = value_range {
            out.text.push_str(&joint);
            if untyped {
                let name = self.fresh(call, "result");
                out.text.push_str(&format!(
                    "let {name}: {} = ",
                    result.as_deref().unwrap_or("()")
                ));
                out.body(value, &inner);
                out.text.push_str(&format!(";{joint}{name}"));
            } else {
                out.body(value, &inner);
            }
        }
        if one_line {
            out.text.push(' ');
        } else {
            out.text.push_str(&format!("{eol}{indent}"));
        }
        out.text.push_str(if parens { "})" } else { "}" });
        Ok(out.placed(start, end, "block"))
    }
}

/// Whether what is around `node` says which type it has. An argument of a
/// call that `goes` may end up anywhere.
pub(super) fn typed_around<'a>(
    node: SyntaxNode<'a>,
    goes: &dyn Fn(SyntaxNode<'a>) -> bool,
) -> bool {
    let Some(parent) = node.parent() else {
        return false;
    };
    match parent.kind() {
        SyntaxKind::Assign | SyntaxKind::FieldInit | SyntaxKind::Jump => true,
        SyntaxKind::Let => written_type(parent).is_some(),
        SyntaxKind::Paren => typed_around(parent, goes),
        SyntaxKind::ArgList => parent.parent().is_some_and(|call| {
            matches!(call.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) && !goes(call)
        }),
        SyntaxKind::Binary => {
            let shift = direct_tokens(parent).any(|token| matches!(token.text(), "<<" | ">>"));
            let stays = |other| descendants(other).into_iter().all(|one| !goes(one));
            !shift
                && child_nodes(parent)
                    .any(|other| other != node && says_type(other) && stays(other))
        }
        _ => gives_result(node),
    }
}

/// Whether `token` is a field's name and its value in one: `S { x }`.
pub(super) fn shorthand(tree: &SyntaxTree, token: SyntaxToken<'_>) -> bool {
    token.parent().kind() == SyntaxKind::FieldInit
        && next_token(tree, token).is_none_or(|next| next.kind() != TokenKind::Colon)
        && previous_token(tree, token)
            .is_some_and(|before| matches!(before.kind(), TokenKind::LBrace | TokenKind::Comma))
}

/// The text that replaces a call, as it is put together.
struct Writer<'t> {
    text: String,
    body: Vec<(u32, u32, u32)>,
    caller: Vec<(u32, u32, u32)>,
    source: &'t str,
    changes: &'t Changes,
}

impl Writer<'_> {
    /// Add `range` of the function's text.
    fn body(&mut self, range: (u32, u32), indent: &str) {
        let mut moved = Moved::default();
        moved.add(self.source, range, indent, self.changes);
        let at = self.text.len() as u32;
        let pieces = moved.pieces.into_iter();
        self.body
            .extend(pieces.map(|(from, len, to)| (from, len, at + to)));
        self.text.push_str(&moved.text);
    }

    /// Add what is from `start` to `end` in the caller's `text`.
    fn caller(&mut self, text: &str, start: u32, end: u32) {
        if start < end {
            self.caller
                .push((start, end - start, self.text.len() as u32));
            self.text.push_str(&text[start as usize..end as usize]);
        }
    }

    fn placed(self, start: u32, end: u32, form: &'static str) -> Placed {
        Placed {
            start,
            end,
            text: self.text,
            body: self.body,
            caller: self.caller,
            form,
        }
    }
}

/// The selectors `sites` gives.
fn selectors(arguments: &Map<String, Value>) -> Result<Vec<SiteSelector>, Refusal> {
    let bad = || {
        Refusal::new(
            "bad-arguments",
            "sites must name what the calls are in: f, T.method, test NAME, file.rue, a glob, or a list",
        )
    };
    let written = match arguments.get("sites") {
        None => return Ok(Vec::new()),
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(many)) if !many.is_empty() => {
            let many = many.iter().map(Value::as_str);
            many.collect::<Option<Vec<_>>>().ok_or_else(bad)?
        }
        Some(_) => return Err(bad()),
    };
    written.into_iter().map(SiteSelector::parse).collect()
}

pub(crate) fn inline_function_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "name")?;
    let policy = policy_argument(arguments)?;
    let selectors = selectors(arguments)?;
    let keep = arguments.get("keep").and_then(Value::as_bool);
    if written.contains(['*', '?']) {
        return Err(Refusal::new(
            "bad-arguments",
            "name one function; inline several with a script",
        ));
    }
    with_program(root, |program, analysis, timing| {
        let items = Items::new(analysis);
        let (callee, declaration) = Callee::find(program, &items, written)?;
        let shown = callee.handle.clone();
        let mut paths = Paths {
            items: &items,
            targets: HashMap::new(),
        };
        paths.targets.insert(&declaration.id, 0);
        let calls = Calls::find(analysis, &paths, &[&shown])?;
        let row = |info: &FileInfo, at: u32| {
            let (line, column) = info.line_col(at);
            json!([info.path, [line, column, info.line_text(line, column)]])
        };

        // A generic's body calls from one text for each of its instances.
        let mut all: BTreeMap<(u32, u32), (Call<'_>, bool)> = BTreeMap::new();
        for (call, seen) in calls
            .resolved
            .iter()
            .map(|call| (*call, true))
            .chain(calls.written.iter().map(|call| (*call, false)))
        {
            let key = (call.info.file, call.node.text_range().start);
            all.entry(key).or_insert((call, seen)).1 |= seen;
        }
        let own = callee.node.text_range();
        let recursive = all.values().find(|(call, _)| {
            call.info.file == callee.info.file && own.contains(&call.node.text_range().start)
        });
        if let Some((call, _)) = recursive {
            return Err(Refusal::new(
                "recursive",
                format!("`{shown}` calls itself, so its body cannot replace its calls"),
            )
            .with(row(call.info, call.node.text_range().start)));
        }
        let unverified = all.values().filter(|(_, seen)| !seen).count() + calls.unknown.len();
        if policy == "refuse" && unverified > 0 && selectors.is_empty() {
            let written = all.values().filter(|(_, seen)| !seen).map(|(call, _)| {
                let at = call.node.text_range();
                (
                    call.info.file,
                    at.start,
                    at.end,
                    unresolved_because(analysis, call.info, at.start),
                )
            });
            let left = written
                .chain(calls.unknown.iter().copied())
                .collect::<Vec<_>>();
            let (rows, count, more) = grouped(
                analysis,
                left.iter()
                    .map(|(f, s, e, r)| (*f, *s, *e, (*r).to_owned())),
                50,
                false,
            );
            let mut detail = json!({"count": count, "sites": rows});
            if more > 0 {
                detail["more"] = json!(more);
            }
            return Err(Refusal::new(
                "unverified-sites",
                format!("{} in code the compiler did not resolve may call `{shown}`; pass unverified: \"include\" to inline those whose written name leads there too, or \"skip\" to leave all of them and keep the function", counted(count, "place")),
            )
            .with(detail));
        }
        let mut matched = vec![0usize; selectors.len()];
        let mut chosen = BTreeMap::new();
        for (key, (call, seen)) in &all {
            let enclosing = enclosing_items(call.node);
            let mut selected = selectors.is_empty();
            for (index, selector) in selectors.iter().enumerate() {
                if selector.selects(call.info, &enclosing) {
                    matched[index] += 1;
                    selected = true;
                }
            }
            if selected && (*seen || policy == "include") {
                chosen.insert(*key, *call);
            }
        }
        if let Some(index) = matched.iter().position(|count| *count == 0) {
            let known = all.values().map(|(call, _)| label(call.info, call.node));
            return Err(Refusal::new(
                "no-such-site",
                format!(
                    "no call of `{shown}` is written in `{}`",
                    selectors[index].written()
                ),
            )
            .with(json!({"calls": super::fields::listed(known.collect())})));
        }
        if chosen.is_empty() {
            return Err(Refusal::new(
                "no-calls",
                format!(
                    "nothing that the tool may change calls `{shown}`; to remove it, use edit with op delete"
                ),
            ));
        }
        let named = !calls.named.is_empty();
        if named && keep == Some(false) {
            let (rows, count, _) = grouped(
                analysis,
                calls.named.iter().map(|(file, start)| {
                    let end = start + declaration.id.name.len() as u32;
                    (*file, *start, end, "another name".to_owned())
                }),
                50,
                false,
            );
            return Err(Refusal::new(
                "function-reference",
                format!("a constant is another name for `{shown}`, so it cannot be removed; leave keep out to inline its calls and keep it"),
            )
            .with(json!({"count": count, "sites": rows})));
        }
        let left = all.len() - chosen.len() + calls.unknown.len();
        let kept_because = if keep == Some(true) {
            None
        } else if named {
            Some("a constant is another name for it")
        } else if left > 0 {
            Some("calls of it are left")
        } else if declaration.is_public && keep.is_none() {
            Some("it is pub, so another program may call it; keep: false removes it")
        } else {
            None
        };
        let removed = keep != Some(true) && kept_because.is_none();

        let included = chosen
            .keys()
            .filter(|key| all.get(key).is_some_and(|(_, seen)| !seen))
            .count();
        let mut inlining = Inlining {
            items: &items,
            callee,
            chosen: chosen.clone(),
            notes: BTreeSet::new(),
        };
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut kept = Vec::new();
        let mut probes = Vec::new();
        let mut rows = Vec::new();
        let mut done: (u32, u32) = (u32::MAX, 0);
        for ((file, start), call) in &chosen {
            // In the arguments of the call before, which has its text.
            if done.0 == *file && *start < done.1 {
                continue;
            }
            if !matches!(call.node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall)
                || around(call.node, is_function).is_none()
            {
                return Err(inlining.refuse(
                    "not-supported",
                    *call,
                    "the call is not in the body of a function".to_owned(),
                ));
            }
            done = (*file, call.node.text_range().end);
            let placed = inlining.placed(*call, true)?;
            if rows.len() < SHOWN_SITES {
                rows.push(json!([label(call.info, call.node), placed.form]));
            }
            kept.push(Kept {
                file: *file,
                from: placed.start,
                len: 0,
                edit_start: placed.start,
                offset: 0,
            });
            for (pieces, from) in [
                (&placed.body, inlining.callee.info.file),
                (&placed.caller, *file),
            ] {
                for (at, len, offset) in pieces {
                    let mut found = analysis
                        .sites
                        .iter()
                        .filter(|site| site.exact && site.named && site.file == from)
                        .filter(|site| {
                            !matches!(
                                site.target,
                                ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
                            )
                        })
                        // Each file has a binding of its own for a module.
                        .filter(|site| {
                            !matches!(&site.target, ResolvedUseTarget::Definition(id) if id.kind == "module")
                        })
                        .filter(|site| *at <= site.start && site.end <= at + len)
                        .map(|site| ((site.start, site.end), &site.target))
                        .collect::<Vec<_>>();
                    found.dedup();
                    let one = |range: (u32, u32)| {
                        found.iter().filter(|(other, _)| *other == range).count() == 1
                    };
                    for (range, target) in found.iter().filter(|(range, _)| one(*range)) {
                        probes.push(Probe {
                            file: *file,
                            edit_start: placed.start,
                            offset: offset + range.0 - at,
                            len: range.1 - range.0,
                            label: "body".to_owned(),
                            expect: Some(Expectation {
                                target: (*target).clone(),
                                required: false,
                            }),
                        });
                    }
                }
            }
            edits.entry(*file).or_default().push(TextEdit {
                start: placed.start,
                end: placed.end,
                text: placed.text,
            });
        }
        let callee = &inlining.callee;
        if removed {
            let text = callee.info.text();
            let first = comments_before(callee.node.first_token());
            let (start, end) = item_removal(text, (first.min(own.start), own.end));
            edits.entry(callee.info.file).or_default().push(TextEdit {
                start,
                end,
                text: String::new(),
            });
        }
        for edits in edits.values_mut() {
            edits.sort_by_key(|edit| edit.start);
        }
        let mut behaviour = vec![
            "each call's arguments are evaluated once, then the body runs in its place".to_owned(),
        ];
        let may_change = !inlining.notes.is_empty();
        behaviour.extend(inlining.notes.iter().take(SHOWN_SITES).cloned());
        if removed && declaration.is_public {
            behaviour.push(format!(
                "`{shown}` was pub: a program outside this root that calls it no longer compiles"
            ));
        }
        if included > 0 {
            behaviour.push(format!("{} inlined in code the compiler could not check, such as a generic function nothing calls, so the new text there is not type-checked", counted(included, "call")));
        }
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.kept = kept;
        options.probes = probes;
        options.clean = true;
        let changes = file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let mut result = json!({
            "function": shown,
            "inlined": chosen.len(),
            "removed": removed,
            "sites": rows,
            "behaviour": behaviour,
            "behaviourMayChange": may_change,
        });
        if left > 0 {
            result["left"] = json!(left);
        }
        if let Some(why) = kept_because {
            result["keptBecause"] = json!(why);
        }
        if included > 0 {
            result["includedUnverified"] = json!(included);
        }
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
