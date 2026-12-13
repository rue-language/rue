//! The program as a database addressed by declaration handles: `outline`,
//! `show` and `edit` (ADR-0099 P1 to P10).
//!
//! A handle is the name syntax the other program-aware tools already take
//! (`f`, `Type::method`, `Type.field`, `Enum::Variant`, `file.rue::f`), always
//! the shortest form that is unambiguous in the program. Handles are names, so
//! they survive every edit that does not rename the declaration. Source files
//! are a projection: an edit names declarations, never paths or lines, and the
//! tool computes the text ranges from the lossless syntax tree.
//!
//! Which declaration a handle means comes from the same resolver `rename` uses
//! (`select_by_name`); where it is written comes from the parser's declaration
//! locator. Nothing here resolves a name on its own.

use super::*;
use rue_lexer::TokenKind;
use rue_parser::syntax::{SyntaxToken, TriviaKind};
use std::collections::HashSet;

/// Characters of signature text kept per row before it is cut.
const SIGNATURE_LIMIT: usize = 200;
/// Rows returned by `outline` before the result is cut with a `more` count.
const OUTLINE_LIMIT: usize = 2000;
/// Use sites listed when a delete is refused.
const REFERENCE_LIMIT: usize = 20;
/// Callees listed per declaration by `show`.
const CALLEE_LIMIT: usize = 30;

// --- The declaration catalog --------------------------------------------------

/// One declaration, field or variant of the program and where it is written.
struct Decl {
    target: ResolvedUseTarget,
    /// Short kind label: `fn`, `method`, `assoc`, `struct`, `enum`, `const`,
    /// `mod`, `field` or `variant`.
    kind: &'static str,
    syntax: SyntaxKind,
    file: u32,
    /// The declaration's logical module path.
    module: Arc<str>,
    /// The owning type's name, for methods, fields and variants.
    owner: Option<String>,
    name: String,
    /// The node's own text range (directives included, leading trivia not).
    start: u32,
    end: u32,
    /// Start of the leading comments directly attached to the declaration.
    extent: u32,
    /// The node range of the enclosing type, for members.
    parent: Option<(u32, u32)>,
    std: bool,
}

struct Catalog {
    decls: Vec<Decl>,
    by_target: HashMap<ResolvedUseTarget, usize>,
    /// How many user declarations share an (owner, name), for handle length.
    counts: HashMap<(Option<String>, String), usize>,
}

fn kind_label(kind: &str) -> Option<(&'static str, SyntaxKind)> {
    Some(match kind {
        "function" => ("fn", SyntaxKind::Function),
        "method" => ("method", SyntaxKind::Method),
        "associated-function" => ("assoc", SyntaxKind::Method),
        "struct" => ("struct", SyntaxKind::Struct),
        "enum" => ("enum", SyntaxKind::Enum),
        "const" => ("const", SyntaxKind::Const),
        "module" => ("mod", SyntaxKind::Const),
        _ => return None,
    })
}

fn ident_text<'t>(node: SyntaxNode<'t>) -> Option<&'t str> {
    direct_tokens(node).find(is_ident).map(|token| token.text())
}

/// Start of the comments directly above `node`: a run of `//` lines with no
/// blank line between them and the declaration, and not trailing the
/// previous line's code.
fn extent_start(node: SyntaxNode<'_>) -> u32 {
    let first = node.first_token();
    let mut position = first.full_range().start;
    let mut seen_newline = position == 0;
    let mut candidate = None;
    for (kind, text) in first.leading_trivia() {
        match kind {
            TriviaKind::LineComment => {
                if seen_newline && candidate.is_none() {
                    candidate = Some(position);
                }
            }
            TriviaKind::Whitespace => {
                let newlines = text.matches('\n').count();
                if newlines > 0 {
                    seen_newline = true;
                }
                if newlines >= 2 {
                    candidate = None;
                }
            }
            _ => {}
        }
        position += text.len() as u32;
    }
    candidate.unwrap_or(first.text_range().start)
}

impl Catalog {
    fn build(analysis: &Analysis) -> Self {
        let mut decls = Vec::new();
        for declaration in &analysis.resolved.declarations {
            let Some((file, start, end)) = declaration.location else {
                continue;
            };
            let Some((label, expected)) = kind_label(declaration.id.kind) else {
                continue;
            };
            let Some(info) = analysis.file(file) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            let Some((node, name_start, name_end)) = declaration_name(tree, start, end) else {
                continue;
            };
            let name = &tree.text()[name_start as usize..name_end as usize];
            if node.kind() != expected || name != &*declaration.id.name {
                continue;
            }
            let range = node.text_range();
            let parent = node
                .parent()
                .filter(|parent| {
                    matches!(
                        parent.kind(),
                        SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::Interface
                    )
                })
                .map(|parent| (parent.text_range().start, parent.text_range().end));
            let owner = declaration.id.owner.as_deref().map(str::to_owned);
            decls.push(Decl {
                target: ResolvedUseTarget::Definition(declaration.id.clone()),
                kind: label,
                syntax: expected,
                file,
                module: declaration.id.module.clone(),
                owner: owner.clone(),
                name: name.to_owned(),
                start: range.start,
                end: range.end,
                extent: extent_start(node),
                parent,
                std: info.is_std,
            });
            let (member_kind, member_label) = match declaration.id.kind {
                "struct" => (SyntaxKind::Field, "field"),
                "enum" => (SyntaxKind::Variant, "variant"),
                _ => continue,
            };
            for (index, member) in child_nodes(node)
                .filter(|child| child.kind() == member_kind)
                .enumerate()
            {
                let Some(member_name) = ident_text(member) else {
                    continue;
                };
                let target = if member_kind == SyntaxKind::Field {
                    ResolvedUseTarget::Field {
                        owner: declaration.id.clone(),
                        index: index as u32,
                    }
                } else {
                    ResolvedUseTarget::Variant {
                        owner: declaration.id.clone(),
                        index: index as u32,
                    }
                };
                let member_range = member.text_range();
                decls.push(Decl {
                    target,
                    kind: member_label,
                    syntax: member_kind,
                    file,
                    module: declaration.id.module.clone(),
                    owner: Some(declaration.id.name.to_string()),
                    name: member_name.to_owned(),
                    start: member_range.start,
                    end: member_range.end,
                    extent: extent_start(member),
                    parent: Some((range.start, range.end)),
                    std: info.is_std,
                });
            }
        }
        let by_target = decls
            .iter()
            .enumerate()
            .map(|(index, decl)| (decl.target.clone(), index))
            .collect();
        let mut counts: HashMap<(Option<String>, String), usize> = HashMap::new();
        for decl in decls.iter().filter(|decl| !decl.std) {
            *counts
                .entry((decl.owner.clone(), decl.name.clone()))
                .or_insert(0) += 1;
        }
        Self {
            decls,
            by_target,
            counts,
        }
    }

    fn plain(decl: &Decl) -> String {
        match (&decl.owner, decl.kind) {
            (None, _) => decl.name.clone(),
            (Some(owner), "field") => format!("{owner}.{}", decl.name),
            (Some(owner), _) => format!("{owner}::{}", decl.name),
        }
    }

    /// The shortest name that resolves to `decl` alone.
    fn handle(&self, decl: &Decl) -> String {
        let plain = Self::plain(decl);
        let shared = self
            .counts
            .get(&(decl.owner.clone(), decl.name.clone()))
            .is_some_and(|count| *count > 1);
        if decl.std || shared {
            format!("{}::{plain}", decl.module)
        } else {
            plain
        }
    }

    /// The handle a not-yet-written declaration would have.
    fn new_handle(&self, module: &str, owner: Option<&str>, name: &str) -> String {
        let plain = match owner {
            Some(owner) => format!("{owner}::{name}"),
            None => name.to_owned(),
        };
        if self
            .counts
            .contains_key(&(owner.map(str::to_owned), name.to_owned()))
        {
            format!("{module}::{plain}")
        } else {
            plain
        }
    }

    fn resolve(&self, analysis: &Analysis, handle: &str) -> Result<&Decl, Refusal> {
        let target = select_by_name(handle, analysis)?;
        self.by_target
            .get(&target)
            .map(|index| &self.decls[*index])
            .ok_or_else(|| {
                Refusal::new(
                    "no-source",
                    format!("`{handle}` has no declaration text the tools can address"),
                )
            })
    }

    fn of_target(&self, target: &ResolvedUseTarget) -> Option<&Decl> {
        self.by_target.get(target).map(|index| &self.decls[*index])
    }

    /// The smallest declaration containing `offset`.
    fn enclosing(&self, file: u32, offset: u32) -> Option<&Decl> {
        self.decls
            .iter()
            .filter(|decl| decl.file == file && decl.start <= offset && offset < decl.end)
            .min_by_key(|decl| decl.end - decl.start)
    }
}

/// The tree node of `decl`.
fn node_of<'t>(tree: &'t SyntaxTree, decl: &Decl) -> Option<SyntaxNode<'t>> {
    let node = node_at(tree, decl.start, decl.end)?;
    (node.kind() == decl.syntax).then_some(node)
}

// --- Text helpers ---------------------------------------------------------------

fn space_wanted(previous: &str, next: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '"' || c == '\'';
    let operator = |c: char| "+-*/%=<>!&|^.:?~".contains(c);
    let (Some(a), Some(b)) = (previous.chars().last(), next.chars().next()) else {
        return false;
    };
    (word(a) && word(b)) || (operator(a) && operator(b))
}

/// Tokens rendered with each run of trivia collapsed to one space, comments
/// dropped, and no space inside brackets or before `,` and `;`.
fn collapsed<'t>(tokens: impl Iterator<Item = SyntaxToken<'t>>) -> String {
    let mut out = String::new();
    for token in tokens {
        if token.kind() == TokenKind::Eof {
            continue;
        }
        let text = token.text();
        if !out.is_empty() && token.leading_trivia().next().is_some() {
            let opens = out.ends_with(['(', '[']);
            let closes = text.starts_with([')', ']', ',', ';']);
            if !opens && !closes {
                out.push(' ');
            }
        }
        out.push_str(text);
    }
    out
}

/// The token stream re-rendered without comments: a newline after `;`, `{`
/// and `}` (a `}` that is followed by `;`, `,`, `)` or `else` stays on its
/// line), and a space only where two tokens would otherwise run together.
fn dense<'t>(tokens: impl Iterator<Item = SyntaxToken<'t>>) -> String {
    let texts = token_texts(tokens);
    let mut out = String::new();
    let mut previous: Option<&str> = None;
    for (index, text) in texts.iter().copied().enumerate() {
        if let Some(previous) = previous
            && space_wanted(previous, text)
        {
            out.push(' ');
        }
        out.push_str(text);
        let next = texts.get(index + 1).copied();
        let breaks = match text {
            ";" | "{" => true,
            "}" => !matches!(next, Some(";" | "," | ")" | "else")),
            _ => false,
        };
        if breaks {
            out.push('\n');
            previous = None;
        } else {
            previous = Some(text);
        }
    }
    out.trim_end().to_owned()
}

/// The tokens of `node` before its body: everything up to the block of a
/// function or the first `{` of a type.
fn header_tokens<'t>(node: SyntaxNode<'t>) -> Vec<SyntaxToken<'t>> {
    let limit = match node.kind() {
        SyntaxKind::Function | SyntaxKind::Method => child_nodes(node)
            .find(|child| child.kind() == SyntaxKind::Block)
            .map(|block| block.text_range().start),
        SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::Interface => direct_tokens(node)
            .find(|token| token.kind() == TokenKind::LBrace)
            .map(|token| token.text_range().start),
        _ => None,
    };
    node.tokens()
        .filter(|token| limit.is_none_or(|limit| token.text_range().start < limit))
        .collect()
}

fn signature(node: SyntaxNode<'_>) -> String {
    let mut text = collapsed(header_tokens(node).into_iter());
    if text.chars().count() > SIGNATURE_LIMIT {
        text = text.chars().take(SIGNATURE_LIMIT).collect::<String>() + "...";
    }
    text
}

fn line_start(text: &str, offset: u32) -> usize {
    text[..offset as usize].rfind('\n').map_or(0, |at| at + 1)
}

/// The whitespace in front of `offset` on its line, when nothing else is.
fn indent_before(text: &str, offset: u32) -> String {
    let start = line_start(text, offset);
    let before = &text[start..offset as usize];
    if before.trim().is_empty() {
        before.to_owned()
    } else {
        // The declaration shares its line with code: indent like that line.
        before
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect()
    }
}

/// The end of the line a declaration ends on when only whitespace or a
/// comment follows it there, else the declaration's own end.
fn end_of_line(text: &str, end: u32) -> usize {
    let rest = &text[end as usize..];
    let line = rest.split('\n').next().unwrap_or("");
    let trimmed = line.trim_start();
    if trimmed.is_empty() || trimmed.starts_with("//") {
        end as usize + line.trim_end().len()
    } else {
        end as usize
    }
}

/// `text` with every line after the first moved so that its least-indented
/// line sits at `indent`: a snippet copied from `show`, dedented, or written
/// flush left all land at the right depth. The first line gets `indent` too
/// when `indent_first`.
fn reindent(text: &str, indent: &str, indent_first: bool) -> String {
    let mut lines = text.split('\n');
    let first = lines.next().unwrap_or("");
    let rest = lines.collect::<Vec<_>>();
    let width = |line: &str| line.len() - line.trim_start_matches([' ', '\t']).len();
    let least = rest
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| width(line))
        .min()
        .unwrap_or(0);
    let mut out = String::new();
    if indent_first && !first.trim().is_empty() {
        out.push_str(indent);
    }
    out.push_str(first.trim_end());
    for line in rest {
        out.push('\n');
        if !line.trim().is_empty() {
            out.push_str(indent);
            out.push_str(line[least.min(width(line))..].trim_end());
        }
    }
    out
}

fn token_texts<'t>(tokens: impl Iterator<Item = SyntaxToken<'t>>) -> Vec<&'t str> {
    tokens
        .filter(|token| token.kind() != TokenKind::Eof)
        .map(SyntaxToken::text)
        .collect()
}

// --- Parsing snippets -----------------------------------------------------------

/// A parsed fragment, held with its wrapper text. A method has no meaning
/// outside a type, so member snippets are parsed inside a synthetic struct.
struct Snippet {
    ast: rue_parser::Ast,
    member: bool,
}

fn parse_snippet(source: &str, member: bool) -> Result<Snippet, Refusal> {
    let text = if member {
        format!("struct __Snippet {{\n{source}\n}}\n")
    } else {
        format!("{source}\n")
    };
    let (tokens, interner) = rue_lexer::Lexer::new(&text)
        .tokenize()
        .map_err(|error| Refusal::new("bad-snippet", format!("does not lex: {error}")))?;
    let (ast, _, _, errors) =
        rue_parser::Parser::new(tokens, interner).parse_recovered_with_tree(&text);
    if !errors.is_empty() {
        return Err(
            Refusal::new("bad-snippet", "the snippet does not parse").with(json!(
                errors
                    .iter()
                    .take(5)
                    .map(|error| format!("{}: {error}", error.kind.code()))
                    .collect::<Vec<_>>()
            )),
        );
    }
    let Some(ast) = ast else {
        return Err(Refusal::new("bad-snippet", "the snippet does not parse"));
    };
    if ast.syntax.tree().is_none() {
        return Err(Refusal::new(
            "bad-snippet",
            "the snippet has no syntax tree",
        ));
    }
    Ok(Snippet { ast, member })
}

impl Snippet {
    fn tree(&self) -> &SyntaxTree {
        self.ast.syntax.tree().expect("checked on parse")
    }

    /// The declarations the snippet consists of, and nothing else.
    fn items(&self) -> Result<Vec<SyntaxNode<'_>>, Refusal> {
        let root = self.tree().root();
        let stray = |node: SyntaxNode<'_>, allowed: usize| {
            direct_tokens(node)
                .filter(|token| token.kind() != TokenKind::Eof)
                .count()
                != allowed
        };
        let top = child_nodes(root).collect::<Vec<_>>();
        if top.iter().any(|node| node.kind() == SyntaxKind::ErrorItem) || stray(root, 0) {
            return Err(Refusal::new(
                "bad-snippet",
                "the snippet has text that is not a declaration",
            ));
        }
        if !self.member {
            return Ok(top);
        }
        let [wrapper] = top.as_slice() else {
            return Err(Refusal::new("bad-snippet", "unbalanced braces in snippet"));
        };
        // `struct __Snippet {` and `}` are the wrapper's only tokens.
        if stray(*wrapper, 4)
            || child_nodes(*wrapper).any(|child| child.kind() != SyntaxKind::Method)
        {
            return Err(Refusal::new(
                "bad-snippet",
                "a member snippet must be methods only; fields and variants are changed by replacing the type",
            ));
        }
        Ok(child_nodes(*wrapper).collect())
    }
}

// --- Descriptions of change -------------------------------------------------

/// How a declaration's tokens changed, ignoring trivia.
fn classify(before: SyntaxNode<'_>, after: SyntaxNode<'_>) -> &'static str {
    let (old, new) = (token_texts(before.tokens()), token_texts(after.tokens()));
    if old == new {
        return "layout-only";
    }
    if before.kind() != after.kind()
        || !matches!(before.kind(), SyntaxKind::Function | SyntaxKind::Method)
    {
        return "signature";
    }
    let (old_header, new_header) = (
        token_texts(header_tokens(before).into_iter()),
        token_texts(header_tokens(after).into_iter()),
    );
    if old_header == new_header {
        "body"
    } else {
        "signature"
    }
}

// --- outline ----------------------------------------------------------------------

fn module_matches(info: &FileInfo, wanted: &str) -> bool {
    info.path == wanted
        || info.path.ends_with(wanted)
        || info.logical == wanted
        || info.logical.ends_with(wanted)
}

pub(crate) fn outline_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let module = arguments.get("module").and_then(Value::as_str);
    let references = arguments
        .get("references")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_std = arguments
        .get("includeStd")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(OUTLINE_LIMIT, |limit| limit as usize);
    with_program(root, |_, analysis, timing| {
        let catalog = Catalog::build(analysis);
        let mut uses: HashMap<&ResolvedUseTarget, usize> = HashMap::new();
        if references {
            for site in analysis.sites.iter().filter(|site| site.role != "decl") {
                *uses.entry(&site.target).or_insert(0) += 1;
            }
        }
        let mut rows: Vec<(&str, u32, Value)> = Vec::new();
        for decl in &catalog.decls {
            if decl.std && !include_std {
                continue;
            }
            let Some(info) = analysis.file(decl.file) else {
                continue;
            };
            if module.is_some_and(|wanted| !module_matches(info, wanted)) {
                continue;
            }
            let Some(node) = info.tree().and_then(|tree| node_of(tree, decl)) else {
                continue;
            };
            let mut row = vec![
                json!(catalog.handle(decl)),
                json!(decl.kind),
                json!(signature(node)),
            ];
            if references {
                // Named constants are inlined, so the compiler records no
                // uses of them: a count would read as zero.
                row.push(if decl.kind == "const" {
                    Value::Null
                } else {
                    json!(uses.get(&decl.target).copied().unwrap_or(0))
                });
            }
            rows.push((&info.path, decl.start, Value::Array(row)));
        }
        rows.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let total = rows.len();
        let mut modules: BTreeMap<&str, Vec<Value>> = BTreeMap::new();
        for (path, _, row) in rows.into_iter().take(limit) {
            modules.entry(path).or_default().push(row);
        }
        let mut columns = vec!["handle", "kind", "signature"];
        if references {
            columns.push("uses");
        }
        let mut result = json!({
            "columns": columns,
            "modules": modules,
            "count": total,
        });
        if total > limit {
            result["more"] = json!(total - limit);
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

// --- show ---------------------------------------------------------------------------

pub(crate) fn show_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let handles = arguments
        .get("handles")
        .and_then(Value::as_array)
        .filter(|handles| !handles.is_empty())
        .ok_or_else(|| Refusal::new("bad-arguments", "handles must be a non-empty array"))?
        .iter()
        .map(|handle| {
            handle
                .as_str()
                .ok_or_else(|| Refusal::new("bad-arguments", "each handle must be a string"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let dense_form = match arguments.get("form").and_then(Value::as_str) {
        None | Some("source") => false,
        Some("dense") => true,
        Some(other) => {
            return Err(Refusal::new(
                "bad-arguments",
                format!("form must be source or dense, not `{other}`"),
            ));
        }
    };
    let include_std = arguments
        .get("includeStd")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    with_program(root, |_, analysis, timing| {
        let catalog = Catalog::build(analysis);
        let mut shown = Vec::new();
        for handle in handles {
            let decl = catalog.resolve(analysis, handle)?;
            if decl.std && !include_std {
                return Err(Refusal::new(
                    "standard-library",
                    "the declaration is in the standard library; pass includeStd: true to read it",
                ));
            }
            let info = analysis
                .file(decl.file)
                .ok_or_else(|| Refusal::new("no-source", "the declaration's file is gone"))?;
            let tree = info
                .tree()
                .ok_or_else(|| Refusal::new("no-source", "the file has no syntax tree"))?;
            let node = node_of(tree, decl)
                .ok_or_else(|| Refusal::new("no-source", "the declaration's text moved"))?;
            let (line, _) = info.line_col(decl.start);
            let mut entry = json!({
                "handle": catalog.handle(decl),
                "kind": decl.kind,
                "at": format!("{}:{line}", info.path),
            });
            if dense_form {
                entry["dense"] = json!(dense(node.tokens()));
            } else {
                entry["source"] = json!(&info.text()[decl.extent as usize..decl.end as usize]);
            }
            entry["uses"] = json!(
                analysis
                    .sites
                    .iter()
                    .filter(|site| site.target == decl.target && site.role != "decl")
                    .count()
            );
            if matches!(decl.kind, "fn" | "method" | "assoc") {
                let mut calls = BTreeSet::new();
                for site in &analysis.sites {
                    if site.file != decl.file
                        || site.start < decl.start
                        || site.end > decl.end
                        || !matches!(site.role, "call" | "fnref")
                        || site.target == decl.target
                    {
                        continue;
                    }
                    if let Some(callee) = catalog.of_target(&site.target)
                        && (include_std || !callee.std)
                    {
                        calls.insert(catalog.handle(callee));
                    }
                }
                if !calls.is_empty() {
                    entry["calls"] =
                        json!(calls.into_iter().take(CALLEE_LIMIT).collect::<Vec<_>>());
                }
            }
            shown.push(entry);
        }
        Ok(json!({"declarations": shown, "time": timing.value(analysis)}))
    })
}

// --- edit ---------------------------------------------------------------------------

/// One planned text change, with the receipt rows it contributes.
struct Planned {
    file: u32,
    edit: TextEdit,
    op: usize,
}

struct Plan {
    edits: Vec<Planned>,
    changes: Vec<(String, &'static str)>,
    /// Declarations the transaction deletes, by catalog index.
    deletes: Vec<usize>,
    /// Files that got an appended declaration and need a final newline.
    appended: HashSet<u32>,
}

fn string_field<'a>(
    op: &'a Map<String, Value>,
    index: usize,
    key: &str,
) -> Result<&'a str, Refusal> {
    op.get(key).and_then(Value::as_str).ok_or_else(|| {
        Refusal::new(
            "bad-arguments",
            format!("ops[{index}].{key} must be a string"),
        )
    })
}

fn require_user<'a>(decl: &'a Decl, op: &str) -> Result<&'a Decl, Refusal> {
    if decl.std {
        return Err(Refusal::new(
            "standard-library",
            format!("{op}: the declaration is in the standard library"),
        ));
    }
    Ok(decl)
}

fn file_of<'a>(analysis: &'a Analysis, decl: &Decl) -> Result<&'a FileInfo, Refusal> {
    analysis
        .file(decl.file)
        .ok_or_else(|| Refusal::new("no-source", "the declaration's file is gone"))
}

fn node_in<'a>(info: &'a FileInfo, decl: &Decl) -> Result<SyntaxNode<'a>, Refusal> {
    info.tree()
        .and_then(|tree| node_of(tree, decl))
        .ok_or_else(|| Refusal::new("no-source", "the declaration's text moved"))
}

fn is_member_decl(decl: &Decl) -> bool {
    decl.syntax == SyntaxKind::Method
}

fn plan_replace(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    handle: &str,
    source: &str,
) -> Result<(), Refusal> {
    let decl = require_user(catalog.resolve(analysis, handle)?, "replace")?;
    if matches!(decl.kind, "field" | "variant") {
        return Err(Refusal::new(
            "unsupported",
            "a field or variant is changed by replacing its type",
        ));
    }
    let info = file_of(analysis, decl)?;
    let before = node_in(info, decl)?;
    let snippet = parse_snippet(source, is_member_decl(decl))?;
    let items = snippet.items()?;
    let [after] = items.as_slice() else {
        return Err(Refusal::new(
            "bad-snippet",
            format!("replace takes exactly one declaration, got {}", items.len()),
        ));
    };
    if after.kind() != decl.syntax {
        return Err(Refusal::new(
            "kind-mismatch",
            format!(
                "`{handle}` is a {}; the snippet is a different kind of declaration",
                decl.kind
            ),
        ));
    }
    let new_name = ident_text(*after).unwrap_or_default();
    if new_name != decl.name {
        return Err(Refusal::new(
            "use-rename",
            format!(
                "replace keeps the name `{}`; the snippet is named `{new_name}`. Use the rename tool: {{name: \"{handle}\", newName: \"{new_name}\"}}",
                decl.name
            ),
        ));
    }
    let change = classify(before, *after);
    let indent = indent_before(info.text(), decl.extent);
    plan.edits.push(Planned {
        file: decl.file,
        edit: TextEdit {
            start: decl.extent,
            end: decl.end,
            text: reindent(source.trim(), &indent, false),
        },
        op: index,
    });
    plan.changes.push((catalog.handle(decl), change));
    Ok(())
}

fn plan_replace_body(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    handle: &str,
    body: &str,
) -> Result<(), Refusal> {
    let decl = require_user(catalog.resolve(analysis, handle)?, "replace-body")?;
    if !matches!(decl.kind, "fn" | "method" | "assoc") {
        return Err(Refusal::new(
            "unsupported",
            "replace-body applies to functions and methods",
        ));
    }
    let info = file_of(analysis, decl)?;
    let node = node_in(info, decl)?;
    let block = child_nodes(node)
        .find(|child| child.kind() == SyntaxKind::Block)
        .ok_or_else(|| Refusal::new("no-body", "the declaration has no body block"))?;
    let body = body.trim();
    let prefix = "fn __snippet() ";
    let snippet = parse_snippet(&format!("{prefix}{body}"), false)?;
    let items = snippet.items()?;
    let new_block = match items.as_slice() {
        [function] if function.kind() == SyntaxKind::Function => child_nodes(*function)
            .find(|child| child.kind() == SyntaxKind::Block)
            .filter(|block| {
                let range = block.text_range();
                range.start as usize == prefix.len()
                    && range.end as usize == prefix.len() + body.len()
            }),
        _ => None,
    }
    .ok_or_else(|| {
        Refusal::new(
            "bad-snippet",
            "body must be exactly one block, braces included",
        )
    })?;
    let unchanged = token_texts(block.tokens()) == token_texts(new_block.tokens());
    let indent = indent_before(info.text(), decl.extent);
    let range = block.text_range();
    plan.edits.push(Planned {
        file: decl.file,
        edit: TextEdit {
            start: range.start,
            end: range.end,
            text: reindent(body, &indent, false),
        },
        op: index,
    });
    plan.changes.push((
        catalog.handle(decl),
        if unchanged { "layout-only" } else { "body" },
    ));
    Ok(())
}

/// The (name, kind) of each declaration a snippet consists of.
fn item_names(items: &[SyntaxNode<'_>]) -> Vec<String> {
    items
        .iter()
        .map(|item| ident_text(*item).unwrap_or("(unnamed)").to_owned())
        .collect()
}

fn plan_insert(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    op: &Map<String, Value>,
) -> Result<(), Refusal> {
    let source = string_field(op, index, "source")?;
    match (op.get("after"), op.get("module")) {
        (Some(after), None) => {
            let handle = after.as_str().ok_or_else(|| {
                Refusal::new(
                    "bad-arguments",
                    format!("ops[{index}].after must be a string"),
                )
            })?;
            let anchor = require_user(catalog.resolve(analysis, handle)?, "insert")?;
            if matches!(anchor.kind, "field" | "variant") {
                return Err(Refusal::new(
                    "unsupported",
                    "insert goes after a function, method, type or constant; fields and variants are changed by replacing the type",
                ));
            }
            let info = file_of(analysis, anchor)?;
            let snippet = parse_snippet(source, is_member_decl(anchor))?;
            let items = snippet.items()?;
            if items.is_empty() {
                return Err(Refusal::new("bad-snippet", "the snippet declares nothing"));
            }
            let indent = indent_before(info.text(), anchor.extent);
            let at = end_of_line(info.text(), anchor.end) as u32;
            plan.edits.push(Planned {
                file: anchor.file,
                edit: TextEdit {
                    start: at,
                    end: at,
                    text: format!("\n\n{}", reindent(source.trim(), &indent, true)),
                },
                op: index,
            });
            for name in item_names(&items) {
                plan.changes.push((
                    catalog.new_handle(&anchor.module, anchor.owner.as_deref(), &name),
                    "added",
                ));
            }
            Ok(())
        }
        (None, Some(module)) => {
            let wanted = module.as_str().ok_or_else(|| {
                Refusal::new(
                    "bad-arguments",
                    format!("ops[{index}].module must be a string"),
                )
            })?;
            let user = || analysis.files.iter().filter(|info| !info.is_std);
            let exact = user()
                .filter(|info| info.path == wanted || info.logical == wanted)
                .collect::<Vec<_>>();
            let matched = if exact.is_empty() {
                user().filter(|info| module_matches(info, wanted)).collect()
            } else {
                exact
            };
            let [info] = matched.as_slice() else {
                return Err(Refusal::new(
                    if matched.is_empty() {
                        "not-found"
                    } else {
                        "ambiguous"
                    },
                    format!("`{wanted}` names {} modules", matched.len()),
                )
                .with(json!(
                    user()
                        .take(20)
                        .map(|info| info.path.clone())
                        .collect::<Vec<_>>()
                )));
            };
            let snippet = parse_snippet(source, false)?;
            let items = snippet.items()?;
            if items.is_empty() {
                return Err(Refusal::new("bad-snippet", "the snippet declares nothing"));
            }
            let text = info.text();
            let at = text.trim_end().len() as u32;
            let lead = if at == 0 { "" } else { "\n\n" };
            plan.edits.push(Planned {
                file: info.file,
                edit: TextEdit {
                    start: at,
                    end: at,
                    text: format!("{lead}{}", source.trim()),
                },
                op: index,
            });
            plan.appended.insert(info.file);
            for name in item_names(&items) {
                plan.changes
                    .push((catalog.new_handle(&info.logical, None, &name), "added"));
            }
            Ok(())
        }
        _ => Err(Refusal::new(
            "bad-arguments",
            format!("ops[{index}]: insert takes exactly one of after or module"),
        )),
    }
}

fn plan_delete(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    handle: &str,
) -> Result<(), Refusal> {
    let decl = require_user(catalog.resolve(analysis, handle)?, "delete")?;
    if matches!(decl.kind, "field" | "variant") {
        return Err(Refusal::new(
            "unsupported",
            "a field or variant is removed by replacing its type",
        ));
    }
    let info = file_of(analysis, decl)?;
    let text = info.text();
    let mut start = decl.extent as usize;
    let at_line_start = text[line_start(text, decl.extent)..start].trim().is_empty();
    if at_line_start {
        start = line_start(text, decl.extent);
    }
    let mut end = end_of_line(text, decl.end);
    if at_line_start {
        if text[end..].starts_with("\r\n") {
            end += 2;
        } else if text[end..].starts_with('\n') {
            end += 1;
        }
        // One adjacent blank line goes too: the one after, else the one before.
        let next = text[end..].split('\n').next().unwrap_or("");
        if text[end..].contains('\n') && next.trim().is_empty() {
            end += next.len() + 1;
        } else if start > 0 {
            let newline = start - 1;
            let previous = text[..newline].rfind('\n').map_or(0, |at| at + 1);
            if text[previous..newline].trim().is_empty() {
                start = previous;
            }
        }
    }
    plan.edits.push(Planned {
        file: decl.file,
        edit: TextEdit {
            start: start as u32,
            end: end as u32,
            text: String::new(),
        },
        op: index,
    });
    plan.changes.push((catalog.handle(decl), "removed"));
    plan.deletes.push(catalog.by_target[&decl.target]);
    Ok(())
}

/// Refuse a delete while the compiler records uses of what it removes from
/// declarations the transaction keeps.
fn check_deletes(catalog: &Catalog, analysis: &Analysis, plan: &Plan) -> Result<(), Refusal> {
    if plan.deletes.is_empty() {
        return Ok(());
    }
    let deleted = plan
        .deletes
        .iter()
        .map(|index| &catalog.decls[*index])
        .collect::<Vec<_>>();
    // A use inside text the transaction deletes or rewrites is going away
    // with it. Rewritten text is checked by the compile that follows, so a
    // replacement that still uses the declaration fails there.
    let inside = |file: u32, offset: u32| {
        plan.edits.iter().any(|planned| {
            planned.file == file
                && planned.edit.start < planned.edit.end
                && planned.edit.start <= offset
                && offset < planned.edit.end
        })
    };
    // What a deleted declaration takes with it: itself, its fields, variants
    // and methods.
    let doomed = catalog
        .decls
        .iter()
        .filter(|decl| {
            deleted.iter().any(|gone| {
                decl.target == gone.target
                    || (decl.file == gone.file && decl.parent == Some((gone.start, gone.end)))
            })
        })
        .collect::<Vec<_>>();
    let mut rows = Vec::new();
    let mut total = 0;
    for site in analysis.sites.iter().filter(|site| site.role != "decl") {
        let Some(target) = doomed.iter().find(|decl| decl.target == site.target) else {
            continue;
        };
        if inside(site.file, site.start) {
            continue;
        }
        total += 1;
        if rows.len() >= REFERENCE_LIMIT {
            continue;
        }
        let Some(info) = analysis.file(site.file) else {
            continue;
        };
        let (line, _) = info.line_col(site.start);
        rows.push(json!({
            "in": catalog
                .enclosing(site.file, site.start)
                .map_or_else(|| "(top level)".to_owned(), |decl| catalog.handle(decl)),
            "at": format!("{}:{line}", info.path),
            "uses": catalog.handle(target),
        }));
    }
    if total == 0 {
        return Ok(());
    }
    let mut detail = json!({"sites": rows});
    if total > rows.len() {
        detail["more"] = json!(total - rows.len());
    }
    Err(Refusal::new(
        "still-referenced",
        format!("{total} uses remain outside the declarations being deleted; delete or change them in the same transaction"),
    )
    .with(detail))
}

fn check_overlaps(plan: &Plan) -> Result<(), Refusal> {
    let mut sorted = plan.edits.iter().collect::<Vec<_>>();
    sorted.sort_by_key(|planned| (planned.file, planned.edit.start, planned.edit.end));
    for pair in sorted.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        if a.file == b.file && b.edit.start < a.edit.end {
            return Err(Refusal::new(
                "overlap",
                format!(
                    "ops[{}] and ops[{}] change overlapping text; combine them into one op",
                    a.op, b.op
                ),
            ));
        }
    }
    Ok(())
}

pub(crate) fn edit_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let commit = arguments
        .get("commit")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let full_diff = arguments
        .get("diff")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let ops = arguments
        .get("ops")
        .and_then(Value::as_array)
        .filter(|ops| !ops.is_empty())
        .ok_or_else(|| Refusal::new("bad-arguments", "ops must be a non-empty array"))?;
    with_program(root, |program, analysis, timing| {
        let catalog = Catalog::build(analysis);
        let mut plan = Plan {
            edits: Vec::new(),
            changes: Vec::new(),
            deletes: Vec::new(),
            appended: HashSet::new(),
        };
        for (index, op) in ops.iter().enumerate() {
            let op = op.as_object().ok_or_else(|| {
                Refusal::new("bad-arguments", format!("ops[{index}] must be an object"))
            })?;
            let name = string_field(op, index, "op")?;
            let allowed: &[&str] = match name {
                "replace" => &["op", "handle", "source"],
                "replace-body" => &["op", "handle", "body"],
                "insert" => &["op", "source", "after", "module"],
                "delete" => &["op", "handle"],
                other => {
                    return Err(Refusal::new(
                        "bad-arguments",
                        format!(
                            "ops[{index}].op must be replace, replace-body, insert or delete, not `{other}`"
                        ),
                    ));
                }
            };
            if let Some(unknown) = op.keys().find(|key| !allowed.contains(&key.as_str())) {
                return Err(Refusal::new(
                    "bad-arguments",
                    format!("ops[{index}] ({name}) takes {allowed:?}, not `{unknown}`"),
                ));
            }
            match name {
                "replace" => plan_replace(
                    &catalog,
                    analysis,
                    &mut plan,
                    index,
                    string_field(op, index, "handle")?,
                    string_field(op, index, "source")?,
                )?,
                "replace-body" => plan_replace_body(
                    &catalog,
                    analysis,
                    &mut plan,
                    index,
                    string_field(op, index, "handle")?,
                    string_field(op, index, "body")?,
                )?,
                "insert" => plan_insert(&catalog, analysis, &mut plan, index, op)?,
                _ => plan_delete(
                    &catalog,
                    analysis,
                    &mut plan,
                    index,
                    string_field(op, index, "handle")?,
                )?,
            }
        }
        check_overlaps(&plan)?;
        check_deletes(&catalog, analysis, &plan)?;
        // An appended declaration ends the file with a newline.
        for file in &plan.appended {
            let info = analysis.file(*file).expect("planned file");
            if !info.text().ends_with('\n') {
                let end = info.text().len() as u32;
                plan.edits.push(Planned {
                    file: *file,
                    edit: TextEdit {
                        start: end,
                        end,
                        text: "\n".to_owned(),
                    },
                    op: usize::MAX,
                });
            }
        }
        let mut by_file: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        for planned in plan.edits {
            by_file.entry(planned.file).or_default().push(planned.edit);
        }
        let changes = by_file
            .into_iter()
            .map(|(file, mut list)| {
                list.sort_by_key(|edit| (edit.start, edit.end));
                let info = analysis.file(file).expect("file of an edit");
                (
                    info.physical.clone(),
                    info.path.clone(),
                    info.text().to_owned(),
                    list,
                )
            })
            .collect::<Vec<_>>();
        let behaviour = if plan
            .changes
            .iter()
            .all(|(_, change)| *change == "layout-only")
        {
            "unchanged"
        } else {
            "may-change"
        };
        let receipt = plan
            .changes
            .iter()
            .map(|(handle, change)| json!({"handle": handle, "change": change}))
            .collect::<Vec<_>>();
        let outcome =
            match crate::edits::check_and_apply(program, analysis, changes, commit, full_diff) {
                Ok(outcome) => outcome,
                Err(mut refusal) => {
                    // A refused commit still says what the change would have done.
                    if let Value::Object(detail) = &mut refusal.detail {
                        detail.insert("behaviour".to_owned(), json!(behaviour));
                        detail.insert("changes".to_owned(), json!(receipt));
                    }
                    return Err(refusal);
                }
            };
        // `behaviour` and `changes` sort first among the result's keys.
        let mut result = json!({"behaviour": behaviour, "changes": receipt});
        for (key, value) in outcome {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_item(snippet: &Snippet) -> SyntaxNode<'_> {
        snippet.items().unwrap().remove(0)
    }

    #[test]
    fn reindent_rebases_later_lines_onto_the_target() {
        let from_show = "fn f() {\n        x\n    }";
        assert_eq!(reindent(from_show, "    ", false), from_show);
        let flush_left = "fn f() {\n    x\n}";
        assert_eq!(
            reindent(flush_left, "    ", true),
            "    fn f() {\n        x\n    }"
        );
        assert_eq!(reindent("fn f() {}", "", true), "fn f() {}");
        assert_eq!(reindent("a\n\n  b  ", "  ", false), "a\n\n  b");
    }

    #[test]
    fn dense_and_collapsed_drop_comments_and_layout() {
        let snippet = parse_snippet(
            "// note\nfn f(\n    a: i32,\n) -> i32 {\n    let b = a + -1; // c\n    b\n}",
            false,
        )
        .unwrap();
        let node = first_item(&snippet);
        assert_eq!(signature(node), "fn f(a: i32,) -> i32");
        assert_eq!(dense(node.tokens()), "fn f(a:i32,)->i32{\nlet b=a+ -1;\nb}");
    }

    #[test]
    fn extent_includes_attached_comments_only() {
        let source = "fn a() {}\n// detached\n\n// attached\n// two\n@copy\nstruct S {}\nfn b() {} // trailing\nfn c() {}\n";
        let snippet = parse_snippet(source, false).unwrap();
        let items = snippet.items().unwrap();
        let starts = items
            .iter()
            .map(|node| &source[extent_start(*node) as usize..][..4])
            .collect::<Vec<_>>();
        assert_eq!(starts, ["fn a", "// a", "fn b", "fn c"]);
    }

    #[test]
    fn snippets_must_be_declarations() {
        assert!(
            parse_snippet("fn f() {}\nfn g() {}", false)
                .unwrap()
                .items()
                .unwrap()
                .len()
                == 2
        );
        assert!(parse_snippet("fn f( {", false).is_err());
        assert!(parse_snippet("let x = 1;", false).is_err());
        let methods = parse_snippet("fn m(borrow self) {}\nfn n(borrow self) {}", true).unwrap();
        assert_eq!(methods.items().unwrap().len(), 2);
        // Fields are not methods.
        let fields = parse_snippet("x: i32,", true).unwrap();
        assert!(fields.items().is_err());
        // A closing brace cannot escape the wrapper.
        let escaped = parse_snippet("fn m(borrow self) {}\n}\nstruct T {", true).unwrap();
        assert!(escaped.items().is_err());
    }

    #[test]
    fn changes_are_classified_by_tokens() {
        let classify_pair = |before: &str, after: &str| {
            let (before, after) = (
                parse_snippet(before, false).unwrap(),
                parse_snippet(after, false).unwrap(),
            );
            classify(first_item(&before), first_item(&after))
        };
        assert_eq!(
            classify_pair("fn f() -> i32 { 1 }", "// c\nfn f() -> i32 {\n    1\n}"),
            "layout-only"
        );
        assert_eq!(
            classify_pair("fn f() -> i32 { 1 }", "fn f() -> i32 { 2 }"),
            "body"
        );
        assert_eq!(
            classify_pair("fn f() -> i32 { 1 }", "fn f() -> i64 { 1 }"),
            "signature"
        );
        assert_eq!(
            classify_pair("struct S { x: i32 }", "struct S { y: i32 }"),
            "signature"
        );
        assert_eq!(
            classify_pair("const K: i32 = 1;", "const K: i32 = 1; // k"),
            "layout-only"
        );
    }

    #[test]
    fn line_helpers_find_declaration_edges() {
        let text = "fn a() {} // c\nfn b() {} fn c() {}\n";
        assert_eq!(&text[..end_of_line(text, 9)], "fn a() {} // c");
        assert_eq!(end_of_line(text, 25), 25);
        assert_eq!(indent_before("  fn a() {}", 2), "  ");
        assert_eq!(line_start("ab\ncd", 4), 3);
    }
}
