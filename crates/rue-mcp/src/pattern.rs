//! Structural search and rewrite over the lossless syntax tree (ADR-0099 P4).
//!
//! A pattern is a Rue snippet in which `$name` holes stand for code. Matching
//! compares tokens, never text, so strings and comments never match. A match
//! must cover exactly one syntax node, every hole must capture exactly one
//! syntax node (or one token), and a hole named twice must capture the same
//! token sequence both times. Whitespace and comments between tokens are ignored.

use crate::semantic::{
    Refusal, SiteSelector, TextEdit, ToolResult, enclosing_items, string_arg, with_program,
};
use rue_parser::syntax::{SyntaxNode, SyntaxTree};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Rows returned per rule before the result is cut with a `more` count.
const DEFAULT_LIMIT: usize = 50;
/// Ancestors of an anchor token tried as a match root.
const MAX_ROOT_DEPTH: usize = 24;

#[derive(Debug, Clone)]
enum PatternToken {
    Text(String),
    Hole(String),
}

struct Rule {
    tokens: Vec<PatternToken>,
    template: Option<String>,
}

/// One match: its byte range and each hole's captured text.
struct Match {
    rule: usize,
    file: u32,
    start: u32,
    end: u32,
    holes: Vec<(String, String)>,
    /// Each hole's captured byte range, parallel to `holes`.
    ranges: Vec<(u32, u32)>,
}

fn parse_pattern(pattern: &str) -> Result<Vec<PatternToken>, Refusal> {
    // `$name` is not Rue syntax; stand each hole in for a unique identifier,
    // lex the result, and map the identifiers back.
    // A hole is recognised by the exact range its placeholder occupies, so
    // the same spelling written in the pattern itself stays ordinary text.
    let mut text = String::with_capacity(pattern.len());
    let mut names = Vec::new();
    let mut placeholders = HashMap::new();
    let mut chars = pattern.char_indices().peekable();
    while let Some((_, ch)) = chars.next() {
        if ch == '$' {
            let mut name = String::new();
            while let Some((_, next)) = chars.peek() {
                if next.is_ascii_alphanumeric() || *next == '_' {
                    name.push(*next);
                    chars.next();
                } else {
                    break;
                }
            }
            if name.is_empty() {
                return Err(Refusal::new(
                    "bad-pattern",
                    "`$` must be followed by a hole name",
                ));
            }
            let start = text.len() as u32;
            text.push_str(&format!("__rue_hole_{}", names.len()));
            placeholders.insert((start, text.len() as u32), names.len());
            names.push(name);
        } else {
            text.push(ch);
        }
    }
    let (tokens, _) = rue_lexer::Lexer::new(&text)
        .tokenize()
        .map_err(|_| Refusal::new("bad-pattern", "the pattern does not lex as Rue"))?;
    let mut out = Vec::new();
    for token in tokens {
        if token.kind == rue_lexer::TokenKind::Eof {
            continue;
        }
        let spelling = &text[token.span.start as usize..token.span.end as usize];
        match placeholders.get(&(token.span.start, token.span.end)) {
            Some(&index) => out.push(PatternToken::Hole(names[index].clone())),
            None => out.push(PatternToken::Text(spelling.to_owned())),
        }
    }
    if out.is_empty() {
        return Err(Refusal::new("bad-pattern", "the pattern is empty"));
    }
    if out
        .iter()
        .all(|token| matches!(token, PatternToken::Hole(_)))
    {
        return Err(Refusal::new(
            "bad-pattern",
            "the pattern needs at least one token besides holes",
        ));
    }
    Ok(out)
}

fn parse_rules(arguments: &Map<String, Value>, need_template: bool) -> Result<Vec<Rule>, Refusal> {
    let rules = arguments
        .get("rules")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                "rules must be an array of {pattern, template}",
            )
        })?;
    if rules.is_empty() {
        return Err(Refusal::new("bad-arguments", "rules is empty"));
    }
    rules
        .iter()
        .map(|rule| {
            let pattern = rule
                .get("pattern")
                .and_then(Value::as_str)
                .ok_or_else(|| Refusal::new("bad-arguments", "each rule needs a pattern"))?;
            let template = rule
                .get("template")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if need_template && template.is_none() {
                return Err(Refusal::new(
                    "bad-arguments",
                    "each rewrite rule needs a template",
                ));
            }
            let tokens = parse_pattern(pattern)?;
            if let Some(template) = &template {
                let holes = tokens
                    .iter()
                    .filter_map(|token| match token {
                        PatternToken::Hole(name) => Some(name.as_str()),
                        PatternToken::Text(_) => None,
                    })
                    .collect::<HashSet<_>>();
                for name in template_holes(template) {
                    if !holes.contains(name.as_str()) {
                        return Err(Refusal::new(
                            "bad-template",
                            format!("the template uses ${name}, which the pattern does not bind"),
                        ));
                    }
                }
            }
            Ok(Rule { tokens, template })
        })
        .collect()
}

fn template_holes(template: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '$' {
            let mut name = String::new();
            while let Some(next) = chars.peek() {
                if next.is_ascii_alphanumeric() || *next == '_' {
                    name.push(*next);
                    chars.next();
                } else {
                    break;
                }
            }
            if !name.is_empty() {
                names.push(name);
            }
        }
    }
    names
}

/// Whether `text` can stand wherever an operand can without parentheses: at
/// bracket depth zero it holds only names, literals, paths, field accesses,
/// builtins and bracketed groups (calls, indexing, literals).
fn is_atomic(text: &str) -> bool {
    use rue_lexer::TokenKind;
    let Ok((tokens, _)) = rue_lexer::Lexer::new(text).tokenize() else {
        return false;
    };
    // A block or block-like expression at the start reads as a statement
    // when it begins one, so it is never atomic.
    if tokens.first().is_some_and(|token| {
        matches!(
            token.kind,
            TokenKind::LBrace
                | TokenKind::If
                | TokenKind::Match
                | TokenKind::Loop
                | TokenKind::While
                | TokenKind::Comptime
                | TokenKind::Checked
                | TokenKind::Unchecked
        )
    }) {
        return false;
    }
    let mut depth = 0usize;
    for token in tokens {
        match token.kind {
            TokenKind::Eof => {}
            TokenKind::LParen | TokenKind::LBracket | TokenKind::LBrace => depth += 1,
            TokenKind::RParen | TokenKind::RBracket | TokenKind::RBrace => {
                depth = depth.saturating_sub(1)
            }
            _ if depth > 0 => {}
            TokenKind::Ident(_)
            | TokenKind::Int(_)
            | TokenKind::Float(_)
            | TokenKind::String(_)
            | TokenKind::True
            | TokenKind::False
            | TokenKind::SelfValue
            | TokenKind::SelfType
            | TokenKind::Underscore
            | TokenKind::Dot
            | TokenKind::ColonColon
            | TokenKind::At => {}
            _ => return false,
        }
    }
    true
}

/// Whether a token right before inserted text could bind into it: a binary
/// or prefix operator.
fn binds_from_left(kind: &rue_lexer::TokenKind) -> bool {
    use rue_lexer::TokenKind as K;
    matches!(
        kind,
        K::Plus
            | K::Minus
            | K::Star
            | K::Slash
            | K::Percent
            | K::EqEq
            | K::BangEq
            | K::Lt
            | K::Gt
            | K::LtEq
            | K::GtEq
            | K::AmpAmp
            | K::PipePipe
            | K::Amp
            | K::Pipe
            | K::Caret
            | K::LtLt
            | K::GtGt
            | K::Bang
            | K::Tilde
    )
}

/// Whether a token right after inserted text could bind into it: a binary
/// operator or a postfix (`.`, `[`, `(`, `?`).
fn binds_from_right(kind: &rue_lexer::TokenKind) -> bool {
    use rue_lexer::TokenKind as K;
    (binds_from_left(kind) && !matches!(kind, K::Bang | K::Tilde))
        || matches!(kind, K::Dot | K::LBracket | K::LParen | K::Question)
}

/// The last token of `before` and the first of `after`, lexed, so comments
/// and layout never count. `$` hole markers lex as names.
fn neighbours(
    before: &str,
    after: &str,
) -> (Option<rue_lexer::TokenKind>, Option<rue_lexer::TokenKind>) {
    let lex = |text: &str| {
        rue_lexer::Lexer::new(&text.replace('$', "_"))
            .tokenize()
            .map(|(tokens, _)| {
                tokens
                    .into_iter()
                    .map(|token| token.kind)
                    .filter(|kind| *kind != rue_lexer::TokenKind::Eof)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    (lex(before).pop(), lex(after).into_iter().next())
}

/// `text` as it must be written between tokens `previous` and `next` so
/// that it keeps its meaning: parenthesised only when it is not atomic and
/// an operator or postfix on either side could bind into it. A statement or
/// item never has one next to it, so it is never wrapped.
fn grouped(
    text: &str,
    previous: Option<&rue_lexer::TokenKind>,
    next: Option<&rue_lexer::TokenKind>,
) -> String {
    let binds = previous.is_some_and(binds_from_left) || next.is_some_and(binds_from_right);
    if binds && !is_atomic(text) {
        format!("({text})")
    } else {
        text.to_owned()
    }
}

fn instantiate(template: &str, holes: &[(String, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(dollar) = rest.find('$') {
        out.push_str(&rest[..dollar]);
        let after_dollar = &rest[dollar + 1..];
        let length = after_dollar
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap_or(after_dollar.len());
        let name = &after_dollar[..length];
        rest = &after_dollar[length..];
        match holes.iter().find(|(hole, _)| hole == name) {
            Some((_, text)) => {
                let (previous, next) = neighbours(&out, rest);
                let text = grouped(text, previous.as_ref(), next.as_ref());
                out.push_str(&text);
            }
            None => {
                out.push('$');
                out.push_str(name);
            }
        }
    }
    out.push_str(rest);
    out
}

/// A file's tokens (start, end, text) and the set of ranges that are a
/// syntax node or a single token.
struct FileIndex<'t> {
    tokens: Vec<(u32, u32, &'t str)>,
    starts: HashMap<u32, usize>,
    units: HashSet<(u32, u32)>,
}

fn index_file(tree: &SyntaxTree) -> FileIndex<'_> {
    let mut tokens = Vec::new();
    let mut units = HashSet::new();
    for token in tree.root().tokens() {
        if token.kind() == rue_lexer::TokenKind::Eof {
            continue;
        }
        let range = token.text_range();
        tokens.push((range.start, range.end, token.text()));
        units.insert((range.start, range.end));
    }
    let mut stack = vec![tree.root()];
    while let Some(node) = stack.pop() {
        let range = node.text_range();
        units.insert((range.start, range.end));
        for child in node.children() {
            if let rue_parser::syntax::SyntaxElement::Node(child) = child {
                stack.push(child);
            }
        }
    }
    let starts = tokens
        .iter()
        .enumerate()
        .map(|(index, (start, _, _))| (*start, index))
        .collect();
    FileIndex {
        tokens,
        starts,
        units,
    }
}

/// A hole bound during matching.
struct Bound {
    name: String,
    text: String,
    range: (u32, u32),
    /// First and last token index of the capture.
    tokens: (usize, usize),
}

/// Match `pattern[p..]` against `tokens[t..=last]`, binding holes.
fn match_tokens(
    pattern: &[PatternToken],
    p: usize,
    index: &FileIndex<'_>,
    t: usize,
    last: usize,
    source: &str,
    bound: &mut Vec<Bound>,
) -> bool {
    if p == pattern.len() {
        return t == last + 1;
    }
    if t > last {
        return false;
    }
    match &pattern[p] {
        PatternToken::Text(text) => {
            index.tokens[t].2 == text
                && match_tokens(pattern, p + 1, index, t + 1, last, source, bound)
        }
        PatternToken::Hole(name) => {
            let start = index.tokens[t].0;
            if let Some(earlier) = bound.iter().find(|bound| bound.name == *name) {
                // A repeated hole must capture the same token sequence again;
                // layout and comments between the tokens do not matter.
                let earlier = &index.tokens[earlier.tokens.0..=earlier.tokens.1];
                let end_token = t + earlier.len() - 1;
                if end_token <= last {
                    let end = index.tokens[end_token].1;
                    let same = index.tokens[t..=end_token]
                        .iter()
                        .zip(earlier)
                        .all(|(this, that)| this.2 == that.2);
                    if same
                        && index.units.contains(&(start, end))
                        && match_tokens(pattern, p + 1, index, end_token + 1, last, source, bound)
                    {
                        return true;
                    }
                }
                return false;
            }
            for end_token in t..=last {
                let end = index.tokens[end_token].1;
                if !index.units.contains(&(start, end)) {
                    continue;
                }
                bound.push(Bound {
                    name: name.clone(),
                    text: source[start as usize..end as usize].to_owned(),
                    range: (start, end),
                    tokens: (t, end_token),
                });
                if match_tokens(pattern, p + 1, index, end_token + 1, last, source, bound) {
                    return true;
                }
                bound.pop();
            }
            false
        }
    }
}

fn find_matches(rules: &[Rule], file: u32, tree: &SyntaxTree, source: &str, out: &mut Vec<Match>) {
    let index = index_file(tree);
    for (rule_index, rule) in rules.iter().enumerate() {
        // Anchor on the pattern's longest literal token: candidate roots are
        // that token's ancestors.
        let anchor = rule
            .tokens
            .iter()
            .filter_map(|token| match token {
                PatternToken::Text(text) => Some(text.as_str()),
                PatternToken::Hole(_) => None,
            })
            .max_by_key(|text| text.len())
            .expect("a pattern has a literal token");
        let mut roots = HashSet::new();
        for (start, _, text) in &index.tokens {
            if *text != anchor {
                continue;
            }
            let Some(token) = tree.token_at_offset(*start) else {
                continue;
            };
            let mut node: Option<SyntaxNode<'_>> = Some(token.parent());
            for _ in 0..MAX_ROOT_DEPTH {
                let Some(current) = node else { break };
                let range = current.text_range();
                roots.insert((range.start, range.end));
                node = current.parent();
            }
        }
        let mut roots = roots.into_iter().collect::<Vec<_>>();
        roots.sort();
        for (start, end) in roots {
            let Some(&first) = index.starts.get(&start) else {
                continue;
            };
            let Some(last) = index
                .tokens
                .iter()
                .position(|(_, token_end, _)| *token_end == end)
            else {
                continue;
            };
            let mut bound = Vec::new();
            if match_tokens(&rule.tokens, 0, &index, first, last, source, &mut bound) {
                out.push(Match {
                    rule: rule_index,
                    file,
                    start,
                    end,
                    holes: bound
                        .iter()
                        .map(|bound| (bound.name.clone(), bound.text.clone()))
                        .collect(),
                    ranges: bound.iter().map(|bound| bound.range).collect(),
                });
            }
        }
    }
}

/// Matches arranged for a bottom-up rewrite: a match that sits inside a hole
/// capture of another is its child, and its rewrite is applied inside that
/// capture. A match that overlaps another without sitting in one of its
/// holes cannot be rewritten consistently and is counted as skipped.
struct Nesting {
    /// Indices of matches that are not inside another.
    roots: Vec<usize>,
    /// For each match, its children by hole index.
    children: Vec<Vec<(usize, usize)>>,
    skipped: usize,
}

fn nest(matches: &mut Vec<Match>) -> Nesting {
    matches.sort_by_key(|m| (m.file, m.start, std::cmp::Reverse(m.end), m.rule));
    // Two rules matching the same range: the earlier rule wins.
    matches.dedup_by(|later, earlier| {
        later.file == earlier.file && later.start == earlier.start && later.end == earlier.end
    });
    let mut nesting = Nesting {
        roots: Vec::new(),
        children: vec![Vec::new(); matches.len()],
        skipped: 0,
    };
    // Open matches, outermost first; each still has unclaimed room after
    // `cursor` in the hole it is filling.
    let mut stack: Vec<usize> = Vec::new();
    let mut claimed_end: Vec<u32> = vec![0; matches.len()];
    for index in 0..matches.len() {
        let m = &matches[index];
        while let Some(&open) = stack.last() {
            if matches[open].file == m.file && m.start < matches[open].end {
                break;
            }
            stack.pop();
        }
        let Some(&parent) = stack.last() else {
            nesting.roots.push(index);
            stack.push(index);
            continue;
        };
        let hole = matches[parent]
            .ranges
            .iter()
            .position(|(start, end)| *start <= m.start && m.end <= *end);
        match hole {
            Some(hole) if m.start >= claimed_end[parent] => {
                claimed_end[parent] = m.end;
                nesting.children[parent].push((hole, index));
                stack.push(index);
            }
            _ => nesting.skipped += 1,
        }
    }
    nesting
}

/// The replacement text of match `index`, with its children's rewrites
/// applied inside the hole captures they sit in.
fn render(
    index: usize,
    matches: &[Match],
    nesting: &Nesting,
    rules: &[Rule],
    source: &str,
) -> String {
    let m = &matches[index];
    let holes = m
        .holes
        .iter()
        .zip(&m.ranges)
        .enumerate()
        .map(|(hole, ((name, _), (start, end)))| {
            let mut text = String::new();
            let mut cursor = *start;
            for &(child_hole, child) in &nesting.children[index] {
                if child_hole != hole {
                    continue;
                }
                let inner = &matches[child];
                text.push_str(&source[cursor as usize..inner.start as usize]);
                let replacement = render(child, matches, nesting, rules, source);
                let after = &source[inner.end as usize..*end as usize];
                let (previous, next) = neighbours(&text, after);
                text.push_str(&grouped(&replacement, previous.as_ref(), next.as_ref()));
                cursor = inner.end;
            }
            text.push_str(&source[cursor as usize..*end as usize]);
            (name.clone(), text)
        })
        .collect::<Vec<_>>();
    let template = rules[m.rule]
        .template
        .as_deref()
        .expect("rewrite rules have templates");
    instantiate(template, &holes)
}

/// How a `start..end` unit sits in its tree: the kind of the node that
/// contains it, and the kind of the outermost node spanning exactly that
/// range (`None` for a lone token). `None` when the range is not one unit.
fn unit_shape(
    tree: &SyntaxTree,
    start: u32,
    end: u32,
) -> Option<(
    rue_parser::syntax::SyntaxKind,
    Option<rue_parser::syntax::SyntaxKind>,
)> {
    let mut node = tree.covering_node(start..end)?;
    if node.text_range() != (start..end) {
        let token = tree.token_at_offset(start)?;
        return (token.text_range() == (start..end)).then(|| (token.parent().kind(), None));
    }
    while let Some(parent) = node.parent() {
        if parent.text_range() != (start..end) {
            return Some((parent.kind(), Some(node.kind())));
        }
        node = parent;
    }
    None
}

/// A statement, as opposed to a block's tail expression or any other code.
fn is_statement(kind: Option<rue_parser::syntax::SyntaxKind>) -> bool {
    use rue_parser::syntax::SyntaxKind as K;
    matches!(kind, Some(K::Let | K::Assign | K::ExprStatement))
}

/// Code that can be deleted outright: a whole statement or item.
fn is_removable(kind: Option<rue_parser::syntax::SyntaxKind>) -> bool {
    use rue_parser::syntax::SyntaxKind as K;
    is_statement(kind)
        || matches!(
            kind,
            Some(
                K::Function
                    | K::ExternBlock
                    | K::ExternFn
                    | K::Struct
                    | K::Enum
                    | K::Interface
                    | K::Conformance
                    | K::DropFn
                    | K::Const
                    | K::Test
                    | K::Method
            )
        )
}

/// Re-parse each rewritten file and require every replacement to be one
/// syntax unit in the same kind of enclosing node, and in the same role
/// (statement or not), as the code it replaced, so a rewrite can never
/// change how the surrounding code parses (a block that starts a statement
/// splitting `{ 5 } - q` in two, or `$x;` turning a block's value into a
/// statement). An empty replacement may only delete a whole statement or
/// item.
fn check_rewritten_structure(
    analysis: &crate::semantic::Analysis,
    edits: &BTreeMap<u32, Vec<TextEdit>>,
) -> Result<(), Refusal> {
    for (&file, list) in edits {
        let info = analysis.file(file).expect("file of an edit");
        let Some(old_tree) = info.tree() else {
            continue;
        };
        let mut list = list.clone();
        list.sort_by_key(|edit| edit.start);
        let refuse = |edit: &TextEdit, why: &str| {
            let (line, column) = info.line_col(edit.start);
            Refusal::new(
                "bad-rewrite",
                format!("{why}; nothing was written"),
            )
            .with(json!({"path": info.path, "line": line, "column": column, "replacement": short(&edit.text)}))
        };
        for edit in list.iter().filter(|edit| edit.text.trim().is_empty()) {
            let before = unit_shape(old_tree, edit.start, edit.end);
            if !before.is_some_and(|(_, kind)| is_removable(kind)) {
                return Err(refuse(
                    edit,
                    "an empty replacement may only delete a whole statement or item",
                ));
            }
        }
        let text = crate::edits::apply(info.text(), &list)?;
        let Ok((tokens, interner)) = rue_lexer::Lexer::new(&text).tokenize() else {
            continue;
        };
        let (ast, _, _, errors) =
            rue_parser::Parser::new(tokens, interner).parse_recovered_with_tree(&text);
        // An unparseable result is reported by the check's diagnostics.
        let Some(new_tree) = ast
            .as_ref()
            .filter(|_| errors.is_empty())
            .and_then(|ast| ast.syntax.tree())
        else {
            continue;
        };
        let mut delta: i64 = 0;
        for edit in &list {
            let start = (edit.start as i64 + delta) as u32;
            let end = start + edit.text.len() as u32;
            delta += edit.text.len() as i64 - (edit.end - edit.start) as i64;
            if edit.text.trim().is_empty() {
                continue;
            }
            let before = unit_shape(old_tree, edit.start, edit.end);
            let after = unit_shape(new_tree, start, end);
            let same = match (before, after) {
                (Some((old_parent, old_kind)), Some((new_parent, new_kind))) => {
                    old_parent == new_parent && is_statement(old_kind) == is_statement(new_kind)
                }
                _ => false,
            };
            if !same {
                return Err(refuse(
                    edit,
                    "a replacement would not parse as one piece of code in the place of what it replaces",
                ));
            }
        }
    }
    Ok(())
}

/// Whether a `paths`/`exclude` entry names this file: a suffix of whole path
/// components (`model.rue` selects `src/model.rue`, never `src/bigmodel.rue`)
/// of its displayed, physical or canonical path, so a relative or an
/// absolute entry works.
fn entry_selects(info: &crate::semantic::FileInfo, entry: &str) -> bool {
    let entry = std::path::Path::new(entry);
    std::path::Path::new(&info.path).ends_with(entry)
        || info.physical.ends_with(entry)
        || std::fs::canonicalize(&info.physical).is_ok_and(|canonical| {
            canonical.ends_with(entry)
                || std::fs::canonicalize(entry).is_ok_and(|wanted| wanted == canonical)
        })
}

fn path_selected(info: &crate::semantic::FileInfo, arguments: &Map<String, Value>) -> bool {
    let list = |key: &str| {
        arguments.get(key).and_then(Value::as_array).map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
    };
    let ends_with = |entry: &String| entry_selects(info, entry);
    let included = list("paths").is_none_or(|paths| paths.iter().any(ends_with));
    let excluded = list("exclude").is_some_and(|paths| paths.iter().any(ends_with));
    included && !excluded
}

/// The `in` argument: one handle or glob, or a list of them.
fn scopes(arguments: &Map<String, Value>) -> Result<Vec<SiteSelector>, Refusal> {
    let bad = || {
        Refusal::new(
            "bad-arguments",
            "in must be a handle or a glob over handles, or a list of them",
        )
    };
    match arguments.get("in") {
        None => Ok(Vec::new()),
        Some(Value::String(written)) => Ok(vec![SiteSelector::parse(written)?]),
        Some(Value::Array(list)) if !list.is_empty() => list
            .iter()
            .map(|written| SiteSelector::parse(written.as_str().ok_or_else(bad)?))
            .collect(),
        Some(_) => Err(bad()),
    }
}

/// Keep the matches written inside what one of `scopes` names. A scope that
/// names nothing in the program is a mistake, not an empty filter.
fn keep_in_scope(
    analysis: &crate::semantic::Analysis,
    scopes: &[SiteSelector],
    matches: &mut Vec<Match>,
) -> Result<(), Refusal> {
    let mut used = vec![false; scopes.len()];
    matches.retain(|m| {
        let Some(info) = analysis.file(m.file) else {
            return false;
        };
        let items = info
            .tree()
            .and_then(|tree| tree.covering_node(m.start..m.end))
            .map(enclosing_items)
            .unwrap_or_default();
        let mut inside = false;
        for (index, scope) in scopes.iter().enumerate() {
            if scope.selects(info, &items) {
                used[index] = true;
                inside = true;
            }
        }
        inside
    });
    for (scope, _) in scopes.iter().zip(&used).filter(|(_, used)| !**used) {
        if !scope.names_something(analysis) {
            return Err(Refusal::new(
                "no-such-scope",
                format!("in: nothing in the program is called `{}`", scope.written()),
            ));
        }
    }
    Ok(())
}

/// Set while a Rue codemod runs: `find` gives each hole's whole text, which
/// a program reads, rather than the short form a person or a model skims.
static FULL_HOLES: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub(crate) fn full_holes(on: bool) {
    FULL_HOLES.store(on, std::sync::atomic::Ordering::SeqCst);
}

fn short(text: &str) -> String {
    if FULL_HOLES.load(std::sync::atomic::Ordering::SeqCst) {
        return text.to_owned();
    }
    let squashed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if squashed.chars().count() > 60 {
        format!("{}…", squashed.chars().take(57).collect::<String>())
    } else {
        squashed
    }
}

fn run(arguments: &Map<String, Value>, rewrite: bool) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let rules = parse_rules(arguments, rewrite)?;
    let scopes = scopes(arguments)?;
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |limit| limit as usize);
    if arguments
        .get("paths")
        .and_then(Value::as_array)
        .is_some_and(Vec::is_empty)
    {
        return Err(Refusal::new(
            "bad-arguments",
            "paths is empty, which would select no file; omit it to search every file",
        ));
    }
    for key in ["paths", "exclude"] {
        let entries = arguments
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten();
        if entries
            .clone()
            .any(|entry| entry.as_str().is_none_or(str::is_empty))
        {
            return Err(Refusal::new(
                "bad-arguments",
                format!("{key} entries must be non-empty paths"),
            ));
        }
    }
    with_program(root, |program, analysis, timing| {
        // An entry that selects no file is a mistake, not an empty filter.
        for key in ["paths", "exclude"] {
            for entry in arguments
                .get(key)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !analysis
                    .files
                    .iter()
                    .any(|info| info.editable && entry_selects(info, entry))
                {
                    return Err(Refusal::new(
                        "no-such-path",
                        format!("{key} entry `{entry}` matches no file of the program"),
                    ));
                }
            }
        }
        let mut matches: Vec<Match> = Vec::new();
        for info in analysis.files.iter().filter(|info| info.editable) {
            if !path_selected(info, arguments) {
                continue;
            }
            let Some(tree) = info.tree() else { continue };
            find_matches(&rules, info.file, tree, info.text(), &mut matches);
        }
        if !scopes.is_empty() {
            keep_in_scope(analysis, &scopes, &mut matches)?;
        }
        let nesting = nest(&mut matches);
        let mut per_rule = vec![0usize; rules.len()];
        for m in &matches {
            per_rule[m.rule] += 1;
        }
        let files = matches.iter().map(|m| m.file).collect::<HashSet<_>>().len();
        let mut result = json!({
            "count": matches.len(),
            "files": files,
            "perRule": per_rule,
        });
        if nesting.skipped > 0 {
            result["skippedOverlapping"] = json!(nesting.skipped);
        }
        if !rewrite {
            let mut rows: BTreeMap<String, Vec<Value>> = BTreeMap::new();
            for m in matches.iter().take(limit) {
                let info = analysis.file(m.file).expect("file of a match");
                let (line, column) = info.line_col(m.start);
                let holes = m
                    .holes
                    .iter()
                    .map(|(name, text)| (name.clone(), json!(short(text))))
                    .collect::<Map<_, _>>();
                let mut row = vec![json!(line), json!(column), json!(m.start), json!(m.end)];
                if rules.len() > 1 {
                    row.push(json!(m.rule));
                }
                row.push(Value::Object(holes));
                rows.entry(info.path.clone())
                    .or_default()
                    .push(Value::Array(row));
            }
            result["matches"] = json!(rows);
            if matches.len() > limit {
                result["more"] = json!(matches.len() - limit);
            }
            result["time"] = timing.value(analysis);
            return Ok(result);
        }
        if matches.is_empty() {
            return Err(Refusal::new("no-matches", "no code matches the patterns"));
        }
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        for &root in &nesting.roots {
            let m = &matches[root];
            let info = analysis.file(m.file).expect("file of a match");
            let source = info.text();
            // The match's neighbours come from the syntax tree, so a comment
            // next to the match is never mistaken for code. Trivia before the
            // match belongs to its first token, so the previous token ends
            // before that token's full range.
            let (previous, next) = info
                .tree()
                .map(|tree| {
                    let previous = tree
                        .token_at_offset(m.start)
                        .and_then(|first| first.full_range().start.checked_sub(1))
                        .and_then(|offset| tree.token_at_offset(offset))
                        .filter(|token| token.text_range().end <= m.start)
                        .map(|token| token.kind());
                    let next = tree
                        .token_at_offset(m.end)
                        .filter(|token| token.text_range().start >= m.end)
                        .map(|token| token.kind());
                    (previous, next)
                })
                .unwrap_or_default();
            edits.entry(m.file).or_default().push(TextEdit {
                start: m.start,
                end: m.end,
                text: grouped(
                    &render(root, &matches, &nesting, &rules, source),
                    previous.as_ref(),
                    next.as_ref(),
                ),
            });
        }
        check_rewritten_structure(analysis, &edits)?;
        let changes = edits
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
            .collect::<Vec<_>>();
        let outcome = crate::edits::check_and_apply(
            program,
            analysis,
            changes,
            crate::edits::ApplyOptions::from_arguments(arguments, false),
        )?;
        for (key, value) in outcome {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

pub(crate) fn find_tool(arguments: &Map<String, Value>) -> ToolResult {
    run(arguments, false)
}

pub(crate) fn rewrite_tool(arguments: &Map<String, Value>) -> ToolResult {
    run(arguments, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holes_parse_and_templates_instantiate() {
        let tokens = parse_pattern("$s.locations.get_or($i, model.empty_location())").unwrap();
        assert!(matches!(&tokens[0], PatternToken::Hole(name) if name == "s"));
        assert!(matches!(&tokens[1], PatternToken::Text(text) if text == "."));
        let holes = vec![
            ("s".to_owned(), "scenario".to_owned()),
            ("i".to_owned(), "i + 1".to_owned()),
        ];
        assert_eq!(
            instantiate("model.location_at(borrow $s, $i)", &holes),
            "model.location_at(borrow scenario, i + 1)"
        );
        assert!(parse_pattern("$a").is_err());
        assert!(parse_pattern("$").is_err());
    }

    #[test]
    fn captures_are_grouped_only_where_an_operator_binds() {
        for atomic in [
            "x",
            "s.items[i]",
            "f(a + b)",
            "model.empty()",
            "@min(a, b)",
            "Point { x: 1 }",
        ] {
            assert!(is_atomic(atomic), "{atomic}");
        }
        for compound in ["a + b", "-x", "!done", "a == b", "if c { a } else { b }"] {
            assert!(!is_atomic(compound), "{compound}");
        }
        let group = |before: &str, after: &str| {
            let (previous, next) = neighbours(before, after);
            grouped("a + b", previous.as_ref(), next.as_ref())
        };
        assert_eq!(group("f(", ")"), "a + b");
        assert_eq!(group("g(x, ", ", y)"), "a + b");
        assert_eq!(group("let v = ", ";"), "a + b");
        assert_eq!(group("", " * 2"), "(a + b)");
        assert_eq!(group("v == ", ";"), "(a + b)");
        assert_eq!(group("x <= ", ";"), "(a + b)");
        assert_eq!(group("", ".len()"), "(a + b)");
        // A comment is not code, whatever it ends with.
        assert_eq!(group("2 * // scale it;\n", ";"), "(a + b)");
        assert_eq!(group("let v = // and (\n", ";"), "a + b");
        assert_eq!(
            instantiate("$x * 2 + f($x)", &[("x".to_owned(), "a + b".to_owned())]),
            "(a + b) * 2 + f(a + b)"
        );
    }
}
