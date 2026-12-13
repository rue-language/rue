//! Structural search and rewrite over the lossless syntax tree (ADR-0099 P4).
//!
//! A pattern is a Rue snippet in which `$name` holes stand for code. Matching
//! compares tokens, never text, so strings and comments never match. A match
//! must cover exactly one syntax node, every hole must capture exactly one
//! syntax node (or one token), and a hole named twice must capture the same
//! text both times. Whitespace and comments between tokens are ignored.

use crate::semantic::{Refusal, TextEdit, ToolResult, string_arg, with_program};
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
}

fn parse_pattern(pattern: &str) -> Result<Vec<PatternToken>, Refusal> {
    // `$name` is not Rue syntax; stand each hole in for a unique identifier,
    // lex the result, and map the identifiers back.
    let mut text = String::with_capacity(pattern.len());
    let mut names = Vec::new();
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
            text.push_str(&format!("__rue_hole_{}", names.len()));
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
        match spelling
            .strip_prefix("__rue_hole_")
            .and_then(|index| index.parse::<usize>().ok())
        {
            Some(index) => out.push(PatternToken::Hole(names[index].clone())),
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

fn instantiate(template: &str, holes: &[(String, String)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '$' {
            out.push(ch);
            continue;
        }
        let mut name = String::new();
        while let Some(next) = chars.peek() {
            if next.is_ascii_alphanumeric() || *next == '_' {
                name.push(*next);
                chars.next();
            } else {
                break;
            }
        }
        match holes.iter().find(|(hole, _)| *hole == name) {
            Some((_, text)) => out.push_str(text),
            None => {
                out.push('$');
                out.push_str(&name);
            }
        }
    }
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

/// Match `pattern[p..]` against `tokens[t..=last]`, binding holes.
fn match_tokens(
    pattern: &[PatternToken],
    p: usize,
    index: &FileIndex<'_>,
    t: usize,
    last: usize,
    source: &str,
    bound: &mut Vec<(String, String)>,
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
            if let Some((_, text)) = bound.iter().find(|(hole, _)| hole == name).cloned() {
                // A repeated hole must capture the same tokens again.
                for end_token in t..=last {
                    let end = index.tokens[end_token].1;
                    let captured = &source[start as usize..end as usize];
                    if same_tokens(captured, &text)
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
                bound.push((
                    name.clone(),
                    source[start as usize..end as usize].to_owned(),
                ));
                if match_tokens(pattern, p + 1, index, end_token + 1, last, source, bound) {
                    return true;
                }
                bound.pop();
            }
            false
        }
    }
}

fn same_tokens(left: &str, right: &str) -> bool {
    let squash = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
    squash(left) == squash(right)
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
                    holes: bound,
                });
            }
        }
    }
}

/// Keep the outermost of nested or overlapping matches, earlier rules first.
fn outermost(mut matches: Vec<Match>) -> (Vec<Match>, usize) {
    matches.sort_by_key(|m| (m.file, m.start, std::cmp::Reverse(m.end), m.rule));
    let mut kept: Vec<Match> = Vec::new();
    let mut dropped = 0;
    for candidate in matches {
        if kept
            .last()
            .is_some_and(|last| last.file == candidate.file && candidate.start < last.end)
        {
            dropped += 1;
            continue;
        }
        kept.push(candidate);
    }
    (kept, dropped)
}

fn path_selected(path: &str, arguments: &Map<String, Value>) -> bool {
    let list = |key: &str| {
        arguments.get(key).and_then(Value::as_array).map(|values| {
            values
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
    };
    let included = list("paths")
        .is_none_or(|paths| paths.iter().any(|wanted| path.ends_with(wanted.as_str())));
    let excluded = list("exclude").is_some_and(|paths| {
        paths
            .iter()
            .any(|unwanted| path.ends_with(unwanted.as_str()))
    });
    included && !excluded
}

fn short(text: &str) -> String {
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
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |limit| limit as usize);
    let commit = arguments
        .get("commit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let full_diff = arguments
        .get("diff")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    with_program(root, |program, analysis, timing| {
        let mut matches = Vec::new();
        for info in analysis.files.iter().filter(|info| !info.is_std) {
            if !path_selected(&info.path, arguments) {
                continue;
            }
            let Some(tree) = info.tree() else { continue };
            find_matches(&rules, info.file, tree, info.text(), &mut matches);
        }
        let (matches, nested) = outermost(matches);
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
        if nested > 0 {
            result["skippedNested"] = json!(nested);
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
        for m in &matches {
            let template = rules[m.rule]
                .template
                .as_deref()
                .expect("rewrite rules have templates");
            edits.entry(m.file).or_default().push(TextEdit {
                start: m.start,
                end: m.end,
                text: instantiate(template, &m.holes),
            });
        }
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
        let outcome = crate::edits::check_and_apply(program, analysis, changes, commit, full_diff)?;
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
}
