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

/// Characters of signature text kept per row before it is cut.
const SIGNATURE_LIMIT: usize = 200;
/// Rows returned by `outline` before the result is cut with a `more` count.
const OUTLINE_LIMIT: usize = 2000;
/// The bytes above which an outline of a whole program is summed up.
const OUTLINE_WHOLE: usize = 8 * 1024;
/// Full rows from which `outline` suggests narrowing the request.
const OUTLINE_HINT: usize = 200;
/// Bytes of declaration text one `show` returns; the rest is named.
const SHOW_LIMIT: usize = 24_000;
/// Handles `show` names when they no longer fit.
const SHOW_MORE: usize = 50;
/// Use sites listed when a delete is refused.
const REFERENCE_LIMIT: usize = 20;
/// Callees listed per declaration by `show`.
const CALLEE_LIMIT: usize = 30;

// --- The declaration catalog --------------------------------------------------

/// One declaration, field or variant of the program and where it is written.
pub(super) struct Decl {
    pub(super) target: ResolvedUseTarget,
    /// Short kind label: `fn`, `method`, `assoc`, `struct`, `enum`, `const`,
    /// `mod`, `field` or `variant`.
    pub(super) kind: &'static str,
    syntax: SyntaxKind,
    pub(super) file: u32,
    /// The declaration's logical module path.
    pub(super) module: Arc<str>,
    /// The owning type's name, for methods, fields and variants.
    pub(super) owner: Option<String>,
    pub(super) name: String,
    /// The node's own text range (directives included, leading trivia not).
    pub(super) start: u32,
    pub(super) end: u32,
    /// Start of the leading comments directly attached to the declaration.
    pub(super) extent: u32,
    /// The node range of the enclosing type, for members.
    parent: Option<(u32, u32)>,
    /// Not editable: the standard library or outside the root's directory.
    pub(super) std: bool,
    /// In the standard library itself.
    standard: bool,
}

pub(super) struct Catalog {
    pub(super) decls: Vec<Decl>,
    by_target: HashMap<ResolvedUseTarget, usize>,
    /// How many user declarations share an (owner, name), for handle length.
    counts: HashMap<(Option<String>, String, bool), usize>,
    /// Every (owner, name) that a field or variant has, standard library
    /// included, so a method sharing it is spelled with `::`.
    dotted: HashSet<(String, String)>,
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
pub(super) fn extent_start(node: SyntaxNode<'_>) -> u32 {
    comments_before(node.first_token())
}

/// [`extent_start`] of what begins with `first`.
pub(super) fn comments_before(first: SyntaxToken<'_>) -> u32 {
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
    pub(super) fn build(analysis: &Analysis) -> Self {
        let declarations = analysis.resolved.declarations.iter();
        Self::of(declarations.filter_map(|declaration| {
            let (file, start, end) = declaration.location?;
            Some((analysis.file(file)?, &declaration.id, (start, end)))
        }))
    }

    /// The declarations `declared`, each with its file and source range.
    fn of<'a>(
        declared: impl Iterator<Item = (&'a FileInfo, &'a ResolvedDefinitionId, (u32, u32))>,
    ) -> Self {
        let mut decls = Vec::new();
        for (info, id, (start, end)) in declared {
            let Some((label, expected)) = kind_label(id.kind) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            let Some((node, name_start, name_end)) =
                declaration_name(tree, start, end.min(tree.text().len() as u32))
            else {
                continue;
            };
            let name = &tree.text()[name_start as usize..name_end as usize];
            if node.kind() != expected || name != &*id.name {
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
            let owner = id.owner.as_deref().map(str::to_owned);
            decls.push(Decl {
                target: ResolvedUseTarget::Definition(id.clone()),
                kind: label,
                syntax: expected,
                file: info.file,
                module: id.module.clone(),
                owner: owner.clone(),
                name: name.to_owned(),
                start: range.start,
                end: range.end,
                extent: extent_start(node),
                parent,
                std: !info.editable,
                standard: info.is_std,
            });
            let (member_kind, member_label) = match id.kind {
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
                        owner: id.clone(),
                        index: index as u32,
                    }
                } else {
                    ResolvedUseTarget::Variant {
                        owner: id.clone(),
                        index: index as u32,
                    }
                };
                let member_range = member.text_range();
                decls.push(Decl {
                    target,
                    kind: member_label,
                    syntax: member_kind,
                    file: info.file,
                    module: id.module.clone(),
                    owner: Some(id.name.to_string()),
                    name: member_name.to_owned(),
                    start: member_range.start,
                    end: member_range.end,
                    extent: extent_start(member),
                    parent: Some((range.start, range.end)),
                    std: !info.editable,
                    standard: info.is_std,
                });
            }
        }
        let by_target = decls
            .iter()
            .enumerate()
            .map(|(index, decl)| (decl.target.clone(), index))
            .collect();
        let mut counts: HashMap<(Option<String>, String, bool), usize> = HashMap::new();
        for decl in decls.iter().filter(|decl| !decl.std) {
            *counts
                .entry((
                    decl.owner.clone(),
                    decl.name.clone(),
                    matches!(decl.kind, "field" | "variant"),
                ))
                .or_insert(0) += 1;
        }
        let dotted = decls
            .iter()
            .filter(|decl| matches!(decl.kind, "field" | "variant"))
            .filter_map(|decl| Some((decl.owner.clone()?, decl.name.clone())))
            .collect();
        Self {
            decls,
            by_target,
            counts,
            dotted,
        }
    }

    /// `Owner.name`, the form the listed schemas document, unless a field or
    /// variant shares a method's name: `Owner.name` then names that one, and
    /// the method is `Owner::name`.
    fn spelled(&self, owner: &str, name: &str, method: bool) -> String {
        let shadowed = method && self.dotted.contains(&(owner.to_owned(), name.to_owned()));
        let separator = if shadowed { "::" } else { "." };
        format!("{owner}{separator}{name}")
    }

    fn plain(&self, decl: &Decl) -> String {
        match &decl.owner {
            None => decl.name.clone(),
            Some(owner) => {
                self.spelled(owner, &decl.name, !matches!(decl.kind, "field" | "variant"))
            }
        }
    }

    /// The shortest name that resolves to `decl` alone.
    pub(super) fn handle(&self, decl: &Decl) -> String {
        let plain = self.plain(decl);
        let shared = self
            .counts
            .get(&(
                decl.owner.clone(),
                decl.name.clone(),
                matches!(decl.kind, "field" | "variant"),
            ))
            .is_some_and(|count| *count > 1);
        if decl.std || shared {
            // The standard library's logical paths start with a NUL byte;
            // the name resolver matches the clean spelling too.
            format!("{}::{plain}", decl.module.trim_start_matches('\0'))
        } else {
            plain
        }
    }

    /// The handle a not-yet-written declaration would have.
    fn new_handle(&self, module: &str, owner: Option<&str>, name: &str) -> String {
        let plain = match owner {
            Some(owner) => self.spelled(owner, name, true),
            None => name.to_owned(),
        };
        if self
            .counts
            .contains_key(&(owner.map(str::to_owned), name.to_owned(), false))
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
                    "no-declaration-site",
                    format!("`{handle}` has no declaration text the tools can address"),
                )
            })
    }

    pub(super) fn of_target(&self, target: &ResolvedUseTarget) -> Option<&Decl> {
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

pub(super) fn space_wanted(previous: &str, next: &str) -> bool {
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

fn is_break(c: char) -> bool {
    c == '\n' || c == '\r'
}

/// Start of the line `offset` is on. `\r\n`, `\n` and a bare `\r` all end a line.
pub(super) fn line_start(text: &str, offset: u32) -> usize {
    text[..offset as usize]
        .rfind(is_break)
        .map_or(0, |at| at + 1)
}

/// Length of the line break at `at`, or 0.
pub(super) fn break_len(text: &str, at: usize) -> usize {
    let rest = &text[at..];
    if rest.starts_with("\r\n") {
        2
    } else if rest.starts_with(['\n', '\r']) {
        1
    } else {
        0
    }
}

/// The file's own line ending: the first one it uses.
pub(super) fn eol_of(text: &str) -> &'static str {
    match text.find(is_break) {
        Some(at) if text[at..].starts_with("\r\n") => "\r\n",
        Some(at) if text[at..].starts_with('\r') => "\r",
        _ => "\n",
    }
}

pub(super) fn uses_tabs(text: &str) -> bool {
    text.split(is_break).any(|line| line.starts_with('\t'))
}

/// Snippet text with every line ending as `\n`.
pub(super) fn normalised(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// The whitespace in front of `offset` on its line, when nothing else is.
fn indent_before(text: &str, offset: u32) -> String {
    let start = line_start(text, offset);
    let before = &text[start..offset as usize];
    // The shape of the line's indentation either way.
    before
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// Whether anything but whitespace or a comment follows `end` on its line.
pub(super) fn code_follows(text: &str, end: u32) -> bool {
    let line = text[end as usize..].split(is_break).next().unwrap_or("");
    let trimmed = line.trim_start();
    !(trimmed.is_empty() || trimmed.starts_with("//"))
}

/// The end of the line a declaration ends on when only whitespace or a
/// comment follows it there, else the declaration's own end.
pub(super) fn end_of_line(text: &str, end: u32) -> usize {
    if code_follows(text, end) {
        return end as usize;
    }
    let line = text[end as usize..].split(is_break).next().unwrap_or("");
    end as usize + line.trim_end().len()
}

/// Spaces and tabs at `at`.
pub(super) fn blanks_at(text: &str, at: usize) -> usize {
    text[at..].len() - text[at..].trim_start_matches([' ', '\t']).len()
}

/// A spliced-in text that ends in a line comment would swallow code that
/// follows it on the same line. Returns the text, broken onto a new line when
/// that could happen, and how many bytes of the following blanks to consume.
fn guard_tail(text: &str, end: usize, new_text: String, indent: &str) -> (String, usize) {
    let last = new_text.rsplit('\n').next().unwrap_or("");
    if code_follows(text, end as u32) && last.contains("//") {
        (format!("{new_text}\n{indent}"), blanks_at(text, end))
    } else {
        (new_text, 0)
    }
}

/// `text` with every line after the first moved so that its least-indented
/// line sits at `indent`: a snippet copied from `show`, dedented, or written
/// flush left all land at the right depth. The first line gets `indent` too
/// when `indent_first`. With `tabs`, leading runs of four spaces inside the
/// snippet become tabs.
fn reindent(text: &str, indent: &str, indent_first: bool, tabs: bool) -> String {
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
            let relative = &line[least.min(width(line))..];
            let spaces = relative.len() - relative.trim_start_matches(' ').len();
            if tabs && spaces >= 4 {
                out.push_str(&"\t".repeat(spaces / 4));
                out.push_str(&" ".repeat(spaces % 4));
                out.push_str(relative[spaces..].trim_end());
            } else {
                out.push_str(relative.trim_end());
            }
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
pub(super) struct Snippet {
    ast: rue_parser::Ast,
    member: bool,
}

pub(super) fn parse_snippet(source: &str, member: bool) -> Result<Snippet, Refusal> {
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
    pub(super) fn tree(&self) -> &SyntaxTree {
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
    if before.kind() != after.kind() {
        return "signature";
    }
    if matches!(before.kind(), SyntaxKind::Struct | SyntaxKind::Enum) {
        // Only the methods changed: the type's own shape is the same.
        fn own<'t>(node: SyntaxNode<'t>) -> Vec<&'t str> {
            let methods = child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::Method)
                .map(|method| method.text_range())
                .collect::<Vec<_>>();
            token_texts(node.tokens().filter(|token| {
                !methods.iter().any(|range| {
                    range.start <= token.text_range().start && token.text_range().end <= range.end
                })
            }))
        }
        return if own(before) == own(after) {
            "body"
        } else {
            "signature"
        };
    }
    if !matches!(before.kind(), SyntaxKind::Function | SyntaxKind::Method) {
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
    path_ends_with(&info.path, wanted) || path_ends_with(&info.logical, wanted)
}

/// Whether an outline `kind` selects rows labelled `kind`: `fn` covers
/// methods and associated functions, `type` structs and enums.
fn kind_selects(wanted: &str, kind: &str) -> bool {
    match wanted {
        "fn" => matches!(kind, "fn" | "method" | "assoc"),
        "type" => matches!(kind, "struct" | "enum"),
        _ => wanted == kind,
    }
}

/// Whether `name` contains `wanted`, or matches it whole when `wanted` has
/// `*` (any text) or `?` (one character). Case is ignored.
pub(super) fn name_matches(wanted: &str, name: &str) -> bool {
    let (wanted, name) = (wanted.to_lowercase(), name.to_lowercase());
    if wanted.contains(['*', '?']) {
        glob(&wanted, &name)
    } else {
        name.contains(&wanted)
    }
}

/// Whether an outline `name` selects `decl`. One with a module in front,
/// `pool.rue::Pool.*`, selects in the modules whose path ends so.
fn selects_name(catalog: &Catalog, info: &FileInfo, decl: &Decl, wanted: &str) -> bool {
    let plain = catalog.plain(decl);
    if let Some((module, name)) = wanted.rsplit_once(".rue::") {
        let module = format!("{module}.rue").to_lowercase();
        return [&info.path, &info.logical]
            .iter()
            .any(|path| module_selects(&module, &path.to_lowercase()))
            && name_matches(name, &plain);
    }
    // `Type::method` is another spelling of `Type.method`.
    name_matches(&wanted.replace("::", "."), &plain)
        || (wanted.contains("::") && name_matches(wanted, &catalog.handle(decl)))
}

/// Whether `path` ends with `wanted`, by whole components, which may have
/// `*` and `?`.
pub(super) fn module_selects(wanted: &str, path: &str) -> bool {
    if !wanted.contains(['*', '?']) {
        return path_ends_with(path, wanted);
    }
    let components = path.split('/').collect::<Vec<_>>();
    let depth = wanted.split('/').count();
    components.len() >= depth && glob(wanted, &components[components.len() - depth..].join("/"))
}

/// Whether `name` is `wanted`, in which `*` stands for any text, `?` for one
/// character, and a backslash before either, or before another, for itself.
pub(super) fn glob(wanted: &str, name: &str) -> bool {
    #[derive(PartialEq)]
    enum Part {
        Text,
        One,
        Exactly(char),
    }
    let mut parts = Vec::new();
    let mut written = wanted.chars().peekable();
    while let Some(c) = written.next() {
        parts.push(match c {
            '*' => Part::Text,
            '?' => Part::One,
            '\\' => Part::Exactly(
                written
                    .next_if(|next| matches!(next, '*' | '?' | '\\'))
                    .unwrap_or(c),
            ),
            c => Part::Exactly(c),
        });
    }
    let (wanted, name) = (parts, name.chars().collect::<Vec<_>>());
    let (mut w, mut n) = (0, 0);
    // The last `*`, and where in `name` its text ends so far.
    let mut star = None;
    while n < name.len() {
        match wanted.get(w) {
            Some(Part::Text) => {
                star = Some((w, n));
                w += 1;
            }
            Some(part) if *part == Part::One || *part == Part::Exactly(name[n]) => {
                (w, n) = (w + 1, n + 1);
            }
            _ => match star {
                Some((at, taken)) => {
                    star = Some((at, taken + 1));
                    (w, n) = (at + 1, taken + 1);
                }
                None => return false,
            },
        }
    }
    wanted[w..].iter().all(|part| *part == Part::Text)
}

/// A whole program by name and line, for an outline of `size` bytes: as many
/// kinds as fit, or else how many of each a module has.
fn summed_up(rows: &[(&str, &str, String)], size: usize) -> Value {
    /// The kinds to leave out, one step after another.
    const LEFT_OUT: &[&[&str]] = &[
        &["field", "variant", "mod"],
        &["field", "variant", "mod", "const"],
        &["field", "variant", "mod", "const", "method", "assoc"],
    ];
    let hint = format!(
        "{} KB whole, so only names with their lines: pass name, kind or module for signatures, or terse: false for all that fit in 24 KB",
        size / 1024
    );
    let mut result = json!({"count": rows.len(), "terse": true, "hint": hint});
    for left_out in LEFT_OUT {
        let mut modules: BTreeMap<&str, BTreeMap<&str, String>> = BTreeMap::new();
        let mut omitted: BTreeMap<&str, usize> = BTreeMap::new();
        for (path, kind, name) in rows {
            if left_out.contains(kind) {
                *omitted.entry(kind).or_default() += 1;
                continue;
            }
            let names = modules.entry(path).or_default().entry(kind).or_default();
            if !names.is_empty() {
                names.push(' ');
            }
            names.push_str(name);
        }
        result["modules"] = json!(modules);
        result["omitted"] = json!(omitted);
        if result.to_string().len() <= OUTLINE_WHOLE {
            return result;
        }
    }
    let mut modules: BTreeMap<&str, BTreeMap<&str, usize>> = BTreeMap::new();
    for (path, kind, _) in rows {
        let kinds = modules.entry(path).or_default();
        *kinds.entry(kind).or_default() += 1;
    }
    result["hint"] = json!(format!(
        "{} KB whole, so only how many of each kind: pass module, name or kind for more, or terse: false for all that fit in 24 KB",
        size / 1024
    ));
    let mut room = OUTLINE_WHOLE.saturating_sub(result["hint"].to_string().len() + 100);
    let mut more = modules.len();
    let shown = modules.into_iter().map_while(|(path, kinds)| {
        let kinds = kinds.iter().map(|(kind, count)| format!("{count} {kind}"));
        let kinds = kinds.collect::<Vec<_>>().join(", ");
        room = room.checked_sub(path.len() + kinds.len() + 8)?;
        more -= 1;
        Some((path, kinds))
    });
    result["modules"] = json!(shown.collect::<BTreeMap<_, _>>());
    if more > 0 {
        result["moreModules"] = json!(more);
    }
    if let Some(result) = result.as_object_mut() {
        result.remove("omitted");
    }
    result
}

pub(crate) fn outline_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let module = arguments.get("module").and_then(Value::as_str);
    if module.is_some_and(str::is_empty) {
        return Err(Refusal::new(
            "bad-arguments",
            "module must be a non-empty path",
        ));
    }
    let name = arguments.get("name").and_then(Value::as_str);
    if name.is_some_and(str::is_empty) {
        return Err(Refusal::new("bad-arguments", "name must not be empty"));
    }
    let kind = arguments.get("kind").and_then(Value::as_str);
    let flag = |key: &str| arguments.get(key).and_then(Value::as_bool).unwrap_or(false);
    let (references, terse) = (flag("references"), flag("terse"));
    // Nothing says how much is wanted.
    let defaults = ["terse", "references", "limit", "offset"]
        .iter()
        .all(|key| !arguments.contains_key(*key));
    if references && terse {
        return Err(Refusal::new(
            "bad-arguments",
            "a terse outline has no use counts; leave out terse or references",
        ));
    }
    let include_std = arguments
        .get("includeStd")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(OUTLINE_LIMIT, |limit| limit as usize);
    let offset = arguments
        .get("offset")
        .and_then(Value::as_u64)
        .map_or(0, |offset| usize::try_from(offset).unwrap_or(usize::MAX));
    let outline = |files: &[FileInfo], catalog: &Catalog, sites: &[Site]| -> ToolResult {
        // A module that selects no file is a mistake, not an empty outline.
        if let Some(wanted) = module
            && !files
                .iter()
                .any(|info| (include_std || info.editable) && module_matches(info, wanted))
        {
            return Err(Refusal::new(
                "no-such-path",
                format!("module `{wanted}` matches no file of the program"),
            ));
        }
        let mut uses: HashMap<&ResolvedUseTarget, usize> = HashMap::new();
        if references {
            for site in sites.iter().filter(|site| site.role != "decl") {
                *uses.entry(&site.target).or_insert(0) += 1;
            }
        }
        let by_file = files
            .iter()
            .map(|info| (info.file, info))
            .collect::<HashMap<_, _>>();
        let mut rows: Vec<(&str, u32, &str, Value)> = Vec::new();
        let mut omitted: BTreeMap<&str, usize> = BTreeMap::new();
        for decl in &catalog.decls {
            if decl.std && !include_std {
                continue;
            }
            let Some(info) = by_file.get(&decl.file) else {
                continue;
            };
            if module.is_some_and(|wanted| !module_matches(info, wanted)) {
                continue;
            }
            let handle = catalog.handle(decl);
            if kind.is_some_and(|wanted| !kind_selects(wanted, decl.kind))
                || name.is_some_and(|wanted| !selects_name(catalog, info, decl, wanted))
            {
                continue;
            }
            if terse {
                // A bare terse outline is for finding functions and types.
                if name.is_none()
                    && kind.is_none()
                    && matches!(decl.kind, "field" | "variant" | "mod")
                {
                    *omitted.entry(decl.kind).or_insert(0) += 1;
                } else {
                    rows.push((&info.path, decl.start, decl.kind, json!(handle)));
                }
                continue;
            }
            let Some(node) = info.tree().and_then(|tree| node_of(tree, decl)) else {
                continue;
            };
            let mut row = vec![json!(handle), json!(decl.kind), json!(signature(node))];
            if references {
                // Named constants are inlined, so the compiler records no
                // uses of them: a count would read as zero.
                row.push(if decl.kind == "const" {
                    Value::Null
                } else {
                    json!(uses.get(&decl.target).copied().unwrap_or(0))
                });
            }
            rows.push((&info.path, decl.start, decl.kind, Value::Array(row)));
        }
        rows.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
        let total = rows.len();
        // What a summary needs of each, should the rows be too many.
        let all = rows
            .iter()
            .filter(|_| defaults)
            .filter_map(|(path, start, kind, row)| {
                let line = files.iter().find(|info| info.path == *path)?;
                let handle = row[0].as_str()?;
                let name = handle.rsplit("::").next().unwrap_or(handle);
                Some((*path, *kind, format!("{name}:{}", line.line_col(*start).0)))
            })
            .collect::<Vec<_>>();
        let columns = match references {
            true => vec!["handle", "kind", "signature", "uses"],
            false => vec!["handle", "kind", "signature"],
        };
        let make = |count: usize| {
            let shown = rows.iter().skip(offset).take(count);
            if terse {
                let mut modules: BTreeMap<&str, BTreeMap<&str, Vec<&Value>>> = BTreeMap::new();
                for (path, _, kind, handle) in shown {
                    let kinds = modules.entry(path).or_default();
                    kinds.entry(kind).or_default().push(handle);
                }
                json!({"modules": modules, "count": total})
            } else {
                let mut modules: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
                for (path, _, _, row) in shown {
                    modules.entry(path).or_default().push(row);
                }
                json!({"columns": columns, "modules": modules, "count": total})
            }
        };
        let mut shown = total.saturating_sub(offset).min(limit);
        let mut result = make(shown);
        let whole = module.is_none() && name.is_none() && kind.is_none();
        if whole && defaults && result.to_string().len() > OUTLINE_WHOLE {
            return Ok(summed_up(&all, result.to_string().len()));
        }
        // Bounded, as every result is: the most rows that fit, in order.
        let room = crate::batch::RESULT_BYTES - 512;
        if result.to_string().len() > room {
            let (mut low, mut high) = (0, shown);
            while low < high {
                let middle = (low + high).div_ceil(2);
                match make(middle).to_string().len() <= room {
                    true => low = middle,
                    false => high = middle - 1,
                }
            }
            shown = low.max(shown.min(1));
            result = make(shown);
            result["cut"] = json!(format!(
                "at {} KB: offset {} for the rest, or narrow it",
                crate::batch::RESULT_BYTES / 1024,
                offset.saturating_add(shown)
            ));
        }
        if !omitted.is_empty() {
            result["omitted"] = json!(omitted);
        }
        if !terse && shown > OUTLINE_HINT {
            result["hint"] =
                json!("large: narrow it with name, kind or module, or pass terse: true");
        }
        let rest = total.saturating_sub(offset).saturating_sub(shown);
        if rest > 0 {
            result["more"] = json!(rest);
        }
        Ok(result)
    };
    // Only use counts, and the standard library's files, need an analysis.
    if !references && !include_std {
        return with_sources(root, |sources, timing| {
            let catalog = Catalog::of(sources.declarations());
            let mut result = outline(&sources.files, &catalog, &[])?;
            result["time"] = timing.unanalysed();
            Ok(result)
        });
    }
    with_program(root, |_, analysis, timing| {
        let catalog = Catalog::build(analysis);
        let mut result = outline(&analysis.files, &catalog, &analysis.sites)?;
        if !analysis.rejected.is_empty() {
            result["warning"] = json!(format!(
                "the program has compile errors ({}); declarations in bodies the compiler could not analyse and the use counts are incomplete",
                analysis
                    .rejected
                    .iter()
                    .map(|(roots, errors)| format!("{roots}: {} errors", errors.len()))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

// --- show ---------------------------------------------------------------------------

/// How many bytes of `text` fit in `room`: whole lines, so 0 when the first
/// line alone does not.
pub(super) fn whole_lines(text: &str, room: usize) -> usize {
    if text.len() <= room {
        return text.len();
    }
    let cut = floor_boundary(text, room);
    // A `\r\n` cut in half ends no line.
    let cut = if text[cut..].starts_with('\n') && text[..cut].ends_with('\r') {
        cut.saturating_sub(1)
    } else {
        cut
    };
    text[..cut].rfind(is_break).map_or(0, |at| at + 1)
}

/// The last character boundary at or before `at`.
fn floor_boundary(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Put a declaration's source in `entry`: the file lines `lines` names, or
/// all of it, as far as `room` goes, exactly as written, so that successive
/// pages join to the whole. `first` is the line it starts on. Whatever is
/// left out is named by line. False when not even its first line fits in what
/// earlier declarations left.
fn show_source(
    entry: &mut Value,
    source: &str,
    path: &str,
    first: usize,
    lines: Option<(usize, usize)>,
    room: &mut usize,
) -> Result<bool, Refusal> {
    let mut starts = vec![0];
    let mut at = 0;
    while let Some(found) = source[at..].find(is_break) {
        at += found + break_len(source, at + found);
        starts.push(at);
    }
    let last = first + starts.len() - 1;
    let (from, to) = match lines {
        None => (first, last),
        Some((from, to)) if from > last || to < first => {
            return Err(Refusal::new(
                "bad-arguments",
                format!(
                    "the declaration is lines {first} to {last} of its file, not {from} to {to}"
                ),
            ));
        }
        Some((from, to)) => (from.max(first), to.min(last)),
    };
    let start = starts[from - first];
    let end = starts.get(to - first + 1).copied().unwrap_or(source.len());
    let wanted = &source[start..end];
    let mut kept = whole_lines(wanted, *room);
    if kept == 0 && !wanted.is_empty() && *room < SHOW_LIMIT {
        return Ok(false);
    }
    if lines.is_some() {
        entry["lines"] = json!([from, to]);
    }
    if kept == wanted.len() {
        *room -= kept;
    } else if kept > 0 {
        let next = first + starts.partition_point(|line| *line <= start + kept) - 1;
        entry["truncated"] = json!(format!(
            "lines {from} to {} of {from} to {to}; for more pass lines: [{next}, {to}]",
            next - 1
        ));
        *room = 0;
    } else {
        // One line is more than a call returns.
        kept = floor_boundary(wanted, *room);
        let length = starts
            .get(from - first + 1)
            .copied()
            .unwrap_or(source.len())
            - start;
        let after = if from < to {
            format!("; for the lines after it pass lines: [{}, {to}]", from + 1)
        } else {
            String::new()
        };
        entry["truncated"] = json!(format!(
            "the first {kept} of the {length} bytes of line {from}; read the rest of that line in {path}{after}"
        ));
        *room = 0;
    }
    entry["source"] = json!(&wanted[..kept]);
    Ok(true)
}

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
    let form = match arguments.get("form").and_then(Value::as_str) {
        None => "source",
        Some(form @ ("source" | "dense" | "signature")) => form,
        Some(other) => {
            return Err(Refusal::new(
                "bad-arguments",
                format!("form must be source, dense or signature, not `{other}`"),
            ));
        }
    };
    let lines = match arguments.get("lines").and_then(Value::as_array) {
        None => None,
        Some(lines) => {
            let numbers = lines.iter().filter_map(Value::as_u64).collect::<Vec<_>>();
            match numbers.as_slice() {
                [from, to] if lines.len() == 2 && 0 < *from && from <= to => {
                    Some((*from as usize, *to as usize))
                }
                _ => {
                    return Err(Refusal::new(
                        "bad-arguments",
                        "lines must be [first, last], file line numbers",
                    ));
                }
            }
        }
    };
    if lines.is_some() && (handles.len() != 1 || form != "source") {
        return Err(Refusal::new(
            "bad-arguments",
            "lines selects from the source of exactly one handle",
        ));
    }
    let include_std = arguments
        .get("includeStd")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    with_program(root, |_, analysis, timing| {
        let catalog = Catalog::build(analysis);
        let mut shown = Vec::new();
        let mut room = SHOW_LIMIT;
        let mut more = Vec::new();
        for handle in handles {
            let decl = catalog.resolve(analysis, handle)?;
            if decl.std && !include_std {
                return Err(if decl.standard {
                    Refusal::new(
                        "standard-library",
                        "the declaration is in the standard library; pass includeStd: true to read it",
                    )
                } else {
                    Refusal::new(
                        "outside-project",
                        "the declaration is in a file outside the root's directory; pass includeStd: true to read it",
                    )
                });
            }
            let info = analysis.file(decl.file).ok_or_else(|| {
                Refusal::new("no-declaration-site", "the declaration's file is gone")
            })?;
            let tree = info.tree().ok_or_else(|| {
                Refusal::new("no-declaration-site", "the file has no syntax tree")
            })?;
            let node = node_of(tree, decl).ok_or_else(|| {
                Refusal::new("no-declaration-site", "the declaration's text moved")
            })?;
            if room == 0 {
                more.push(catalog.handle(decl));
                continue;
            }
            let (line, _) = info.line_col(decl.start);
            let mut entry = json!({
                "handle": catalog.handle(decl),
                "kind": decl.kind,
                "at": format!("{}:{line}", info.path),
            });
            if form == "source" {
                let source = &info.text()[decl.extent as usize..decl.end as usize];
                let first = info.line_col(decl.extent).0 as usize;
                if !show_source(&mut entry, source, &info.path, first, lines, &mut room)? {
                    room = 0;
                    more.push(catalog.handle(decl));
                    continue;
                }
            } else {
                let text = if form == "dense" {
                    dense(node.tokens())
                } else {
                    signature(node)
                };
                let mut kept = whole_lines(&text, room);
                if kept == 0 && !text.is_empty() {
                    if room < SHOW_LIMIT {
                        room = 0;
                        more.push(catalog.handle(decl));
                        continue;
                    }
                    kept = floor_boundary(&text, room);
                }
                if kept < text.len() {
                    entry["truncated"] = json!(format!(
                        "{kept} of {} bytes; read the rest with form source and lines",
                        text.len()
                    ));
                }
                entry[form] = json!(&text[..kept]);
                room = if kept < text.len() { 0 } else { room - kept };
            }
            if form == "signature" {
                shown.push(entry);
                continue;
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
        let mut result = json!({"declarations": shown, "time": timing.value(analysis)});
        if !more.is_empty() {
            result["more"] = json!({
                "count": more.len(),
                "handles": more.iter().take(SHOW_MORE).collect::<Vec<_>>(),
            });
        }
        Ok(result)
    })
}

// --- edit ---------------------------------------------------------------------------

/// One planned text change, with the receipt rows it contributes.
struct Planned {
    file: u32,
    edit: TextEdit,
    op: usize,
    /// Takes a whole declaration out.
    delete: bool,
}

/// A function the transaction writes: its module, owner, name and handle.
type Touched = crate::edits::Touched;

struct Plan {
    edits: Vec<Planned>,
    changes: Vec<(String, &'static str)>,
    /// Declarations the transaction deletes, by catalog index.
    deletes: Vec<usize>,
    /// Texts appended to a module's end, merged into one edit per file.
    appends: Vec<(u32, String, usize)>,
    /// Functions and methods the transaction writes, for the unchecked report.
    touched: Vec<Touched>,
    /// Patched declarations: catalog index, the ops that patch them, and the
    /// handle the first gives.
    patched: Vec<(usize, Vec<usize>, String)>,
    /// How many matches were code, strings and comments, for each patch that
    /// changed more than one of them.
    mixed: Vec<Value>,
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
        return Err(if decl.standard {
            Refusal::new(
                "standard-library",
                format!("{op}: the declaration is in the standard library"),
            )
        } else {
            Refusal::new(
                "outside-project",
                format!("{op}: the declaration is in a file outside the root's directory"),
            )
        });
    }
    Ok(decl)
}

fn file_of<'a>(analysis: &'a Analysis, decl: &Decl) -> Result<&'a FileInfo, Refusal> {
    analysis
        .file(decl.file)
        .ok_or_else(|| Refusal::new("no-declaration-site", "the declaration's file is gone"))
}

fn node_in<'a>(info: &'a FileInfo, decl: &Decl) -> Result<SyntaxNode<'a>, Refusal> {
    info.tree()
        .and_then(|tree| node_of(tree, decl))
        .ok_or_else(|| Refusal::new("no-declaration-site", "the declaration's text moved"))
}

fn is_member_decl(decl: &Decl) -> bool {
    decl.syntax == SyntaxKind::Method
}

/// A snippet that cannot replace what it names is a bad rewrite, the code the
/// other writing tools use for a replacement that does not re-parse.
fn as_rewrite(mut refusal: Refusal) -> Refusal {
    if refusal.reason == "bad-snippet" {
        refusal.reason = "bad-rewrite";
    }
    refusal
}

/// Check that `source` is one declaration of `decl`'s kind and name, and say
/// how it differs.
fn check_replacement(
    decl: &Decl,
    before: SyntaxNode<'_>,
    op: &str,
    handle: &str,
    source: &str,
) -> Result<&'static str, Refusal> {
    let snippet = parse_snippet(source, is_member_decl(decl)).map_err(as_rewrite)?;
    let items = snippet.items().map_err(as_rewrite)?;
    let [after] = items.as_slice() else {
        return Err(Refusal::new(
            "bad-rewrite",
            format!(
                "{op} must leave exactly one declaration, got {}",
                items.len()
            ),
        ));
    };
    if after.kind() != decl.syntax {
        return Err(Refusal::new(
            "bad-rewrite",
            format!(
                "`{handle}` is a {}; {op} would make it a different kind of declaration",
                decl.kind
            ),
        ));
    }
    let new_name = ident_text(*after).unwrap_or_default();
    if new_name != decl.name {
        return Err(Refusal::new(
            "use-rename",
            format!(
                "{op} keeps the name `{}`; the new text is named `{new_name}`. Use the rename tool: {{name: \"{handle}\", newName: \"{new_name}\"}}",
                decl.name
            ),
        ));
    }
    Ok(classify(before, *after))
}

/// Record a rewritten declaration: its receipt row and, for a function, that
/// the check must reach it.
fn record_rewritten(catalog: &Catalog, plan: &mut Plan, decl: &Decl, change: &'static str) {
    // A type whose only change is inside its methods has no row of its own:
    // the method rows carry the change.
    if !(matches!(decl.syntax, SyntaxKind::Struct | SyntaxKind::Enum) && change == "body") {
        plan.changes.push((catalog.handle(decl), change));
    }
    if matches!(decl.kind, "fn" | "method" | "assoc") {
        plan.touched.push((
            decl.module.clone(),
            decl.owner.clone(),
            decl.name.clone(),
            catalog.handle(decl),
        ));
    }
}

fn plan_replace(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    handle: &str,
    source: &str,
) -> Result<(), Refusal> {
    let source = normalised(source);
    let source = source.as_str();
    let decl = require_user(catalog.resolve(analysis, handle)?, "replace")?;
    if matches!(decl.kind, "field" | "variant") {
        return Err(Refusal::new(
            "unsupported",
            "a field or variant is changed by replacing its type",
        ));
    }
    let info = file_of(analysis, decl)?;
    let before = node_in(info, decl)?;
    let change = check_replacement(decl, before, "replace", handle, source)?;
    let text = info.text();
    let indent = indent_before(text, decl.extent);
    let body = reindent(source.trim(), &indent, false, uses_tabs(text));
    let (body, consumed) = guard_tail(text, decl.end as usize, body, &indent);
    plan.edits.push(Planned {
        file: decl.file,
        edit: TextEdit {
            start: decl.extent,
            end: decl.end + consumed as u32,
            text: body.replace('\n', eol_of(text)),
        },
        op: index,
        delete: false,
    });
    record_rewritten(catalog, plan, decl, change);
    Ok(())
}

/// What [`parse_body`] puts before the block.
const BODY_PREFIX: &str = "fn __snippet() ";

/// The block `body` is, parsed as a function's, and nothing else.
fn parse_body(body: &str) -> Result<Snippet, Refusal> {
    let snippet = parse_snippet(&format!("{BODY_PREFIX}{body}"), false).map_err(as_rewrite)?;
    snippet.items().map_err(as_rewrite)?;
    if body_block(&snippet, body).is_none() {
        return Err(Refusal::new(
            "bad-rewrite",
            "body must be exactly one block, braces included",
        ));
    }
    Ok(snippet)
}

fn body_block<'t>(snippet: &'t Snippet, body: &str) -> Option<SyntaxNode<'t>> {
    let items = snippet.items().ok()?;
    let [function] = items.as_slice() else {
        return None;
    };
    (function.kind() == SyntaxKind::Function).then_some(())?;
    child_nodes(*function)
        .find(|child| child.kind() == SyntaxKind::Block)
        .filter(|block| {
            let range = block.text_range();
            range.start as usize == BODY_PREFIX.len()
                && range.end as usize == BODY_PREFIX.len() + body.len()
        })
}

fn plan_replace_body(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    handle: &str,
    body: &str,
) -> Result<(), Refusal> {
    let body = normalised(body);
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
    let snippet = parse_body(body)?;
    let new_block = body_block(&snippet, body).expect("checked on parse");
    let unchanged = token_texts(block.tokens()) == token_texts(new_block.tokens());
    let text = info.text();
    let indent = indent_before(text, decl.extent);
    let range = block.text_range();
    let new_text = reindent(body, &indent, false, uses_tabs(text));
    let (new_text, consumed) = guard_tail(text, range.end as usize, new_text, &indent);
    plan.edits.push(Planned {
        file: decl.file,
        edit: TextEdit {
            start: range.start,
            end: range.end + consumed as u32,
            text: new_text.replace('\n', eol_of(text)),
        },
        op: index,
        delete: false,
    });
    plan.changes.push((
        catalog.handle(decl),
        if unchanged { "layout-only" } else { "body" },
    ));
    plan.touched.push((
        decl.module.clone(),
        decl.owner.clone(),
        decl.name.clone(),
        catalog.handle(decl),
    ));
    Ok(())
}

/// What a patch op asks for.
struct Patch<'a> {
    handle: &'a str,
    snippet: &'a str,
    new: &'a str,
    place: super::patch::Place,
    count: Option<usize>,
}

fn patch_arguments(index: usize, op: &Map<String, Value>) -> Result<Patch<'_>, Refusal> {
    use super::patch::Place;
    let bad = |message: String| Refusal::new("bad-arguments", format!("ops[{index}]{message}"));
    let handle = string_field(op, index, "handle")?;
    let new = string_field(op, index, "new")?;
    let places = [
        ("old", Place::Replace),
        ("after", Place::After),
        ("before", Place::Before),
    ];
    let given = places
        .iter()
        .filter(|(key, _)| op.contains_key(*key))
        .collect::<Vec<_>>();
    let [(key, place)] = given.as_slice() else {
        return Err(bad(
            ": patch takes exactly one of old, after or before".to_owned()
        ));
    };
    let snippet = string_field(op, index, key)?;
    if snippet.trim().is_empty() {
        return Err(bad(format!(".{key} must not be blank")));
    }
    if *place == Place::Replace && snippet == new {
        return Err(bad(": old and new are the same".to_owned()));
    }
    if *place != Place::Replace && new.trim().is_empty() {
        return Err(bad(".new must not be blank".to_owned()));
    }
    let count = match op.get("count") {
        None => None,
        Some(count) => Some(
            count
                .as_u64()
                .filter(|count| *count > 0)
                .ok_or_else(|| bad(".count must be a positive integer".to_owned()))?
                as usize,
        ),
    };
    Ok(Patch {
        handle,
        snippet,
        new,
        place: *place,
        count,
    })
}

/// Replace a snippet inside one declaration, or put text after or before it.
fn plan_patch(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    op: &Map<String, Value>,
) -> Result<(), Refusal> {
    let Patch {
        handle,
        snippet,
        new,
        place,
        count,
    } = patch_arguments(index, op)?;
    let decl = require_user(catalog.resolve(analysis, handle)?, "patch")?;
    if matches!(decl.kind, "field" | "variant") {
        return Err(Refusal::new(
            "unsupported",
            "a field or variant is changed by patching its type",
        ));
    }
    let info = file_of(analysis, decl)?;
    let scope = super::patch::Scope {
        file: info.text(),
        start: decl.extent as usize,
        end: decl.end as usize,
    };
    let (splices, matched) = scope
        .patch(snippet, new, place, count)
        .map_err(|mut refusal| {
            refusal.message = format!("ops[{index}] (`{handle}`): {}", refusal.message);
            refusal
        })?;
    if matched.code > 0 && matched.strings + matched.comments > 0 {
        plan.mixed.push(json!({
            "op": index,
            "code": matched.code,
            "strings": matched.strings,
            "comments": matched.comments,
        }));
    }
    for (start, end, text) in splices {
        plan.edits.push(Planned {
            file: decl.file,
            edit: TextEdit {
                start: start as u32,
                end: end as u32,
                text,
            },
            op: index,
            delete: false,
        });
    }
    let known = catalog.by_target[&decl.target];
    match plan.patched.iter_mut().find(|(decl, _, _)| *decl == known) {
        Some((_, ops, _)) => ops.push(index),
        None => plan.patched.push((known, vec![index], handle.to_owned())),
    }
    Ok(())
}

/// Check each patched declaration as the whole transaction leaves it, so two
/// patches may each be half of one change.
fn check_patches(catalog: &Catalog, analysis: &Analysis, plan: &mut Plan) -> Result<(), Refusal> {
    for (known, ops, handle) in std::mem::take(&mut plan.patched) {
        let decl = &catalog.decls[known];
        let info = file_of(analysis, decl)?;
        // Its own patches, and what other ops change inside it. An op that
        // puts a declaration right behind this one is not inside.
        let mut inside = plan
            .edits
            .iter()
            .filter(|planned| {
                planned.file == decl.file
                    && (ops.contains(&planned.op)
                        || (decl.extent <= planned.edit.start && planned.edit.start < decl.end))
            })
            .map(|planned| TextEdit {
                start: planned.edit.start.clamp(decl.extent, decl.end) - decl.extent,
                end: planned.edit.end.clamp(decl.extent, decl.end) - decl.extent,
                text: planned.edit.text.clone(),
            })
            .collect::<Vec<_>>();
        inside.sort_by_key(|edit| (edit.start, edit.end));
        let before = &info.text()[decl.extent as usize..decl.end as usize];
        let after = normalised(&crate::edits::apply(before, &inside)?);
        let change = check_replacement(decl, node_in(info, decl)?, "patch", &handle, &after)
            .map_err(|mut refusal| {
                refusal.message = format!("ops[{}]: {}", ops[0], refusal.message);
                refusal
            })?;
        // A type whose methods change too still has a row for a patch of its
        // own comments or layout.
        let own = plan.edits.iter().any(|planned| {
            ops.contains(&planned.op)
                && !catalog.decls.iter().any(|member| {
                    member.syntax == SyntaxKind::Method
                        && member.file == decl.file
                        && member.parent == Some((decl.start, decl.end))
                        && member.extent <= planned.edit.start
                        && planned.edit.end <= member.end
                })
        });
        if change == "body" && own && matches!(decl.syntax, SyntaxKind::Struct | SyntaxKind::Enum) {
            plan.changes.push((catalog.handle(decl), "layout-only"));
        }
        record_rewritten(catalog, plan, decl, change);
    }
    Ok(())
}

/// The name and kind of each declaration a snippet consists of.
fn item_names(items: &[SyntaxNode<'_>]) -> Vec<(String, SyntaxKind)> {
    items
        .iter()
        .map(|item| {
            (
                ident_text(*item).unwrap_or("(unnamed)").to_owned(),
                item.kind(),
            )
        })
        .collect()
}

fn plan_insert(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    op: &Map<String, Value>,
) -> Result<(), Refusal> {
    let source = normalised(string_field(op, index, "source")?);
    let source = source.as_str();
    match (op.get("after"), op.get("module")) {
        (Some(after), None) => {
            let handle = after.as_str().expect("checked");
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
            let text = info.text();
            let indent = indent_before(text, anchor.extent);
            let at = end_of_line(text, anchor.end);
            let new_text = format!(
                "\n\n{}",
                reindent(source.trim(), &indent, true, uses_tabs(text))
            );
            let (mut new_text, consumed) = guard_tail(text, at, new_text, &indent);
            if at == text.len() && !text.is_empty() {
                // Inserting after the very last byte: the file ends in a newline.
                new_text.push('\n');
            }
            plan.edits.push(Planned {
                file: anchor.file,
                edit: TextEdit {
                    start: at as u32,
                    end: (at + consumed) as u32,
                    text: new_text.replace('\n', eol_of(text)),
                },
                op: index,
                delete: false,
            });
            for (name, kind) in item_names(&items) {
                let handle = catalog.new_handle(&anchor.module, anchor.owner.as_deref(), &name);
                if matches!(kind, SyntaxKind::Function | SyntaxKind::Method) {
                    plan.touched.push((
                        anchor.module.clone(),
                        anchor.owner.clone(),
                        name,
                        handle.clone(),
                    ));
                }
                plan.changes.push((handle, "added"));
            }
            Ok(())
        }
        (None, Some(module)) => {
            let wanted = module.as_str().expect("checked");
            let user = || analysis.files.iter().filter(|info| info.editable);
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
                        "no-such-path"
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
            let tabs = uses_tabs(info.text());
            plan.appends
                .push((info.file, reindent(source.trim(), "", false, tabs), index));
            for (name, kind) in item_names(&items) {
                let handle = catalog.new_handle(&info.logical, None, &name);
                if matches!(kind, SyntaxKind::Function) {
                    plan.touched.push((
                        Arc::from(info.logical.as_str()),
                        None,
                        name,
                        handle.clone(),
                    ));
                }
                plan.changes.push((handle, "added"));
            }
            Ok(())
        }
        _ => unreachable!("checked by check_ops"),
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
    // A leading byte-order mark is not part of the first line.
    let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
    let mut start = decl.extent as usize;
    let line = line_start(text, decl.extent).max(bom);
    let at_line_start = text[line.min(start)..start].trim().is_empty();
    if at_line_start {
        start = line.min(start);
    }
    let follows = code_follows(text, decl.end);
    let mut end = end_of_line(text, decl.end);
    if follows {
        // Another declaration shares the line: it moves up to this one's place.
        end += blanks_at(text, end);
    } else if !at_line_start {
        // This one trailed code: take the blanks that separated them.
        while start > 0 && matches!(text.as_bytes()[start - 1], b' ' | b'\t') {
            start -= 1;
        }
    }
    if at_line_start && !follows {
        end += break_len(text, end);
        // One adjacent blank line goes too: the one after, else the one before.
        let next = text[end..].split(is_break).next().unwrap_or("");
        let after_next = end + next.len();
        if break_len(text, after_next) > 0 && next.trim().is_empty() {
            end = after_next + break_len(text, after_next);
        } else if start > bom {
            let newline = if text[..start].ends_with("\r\n") {
                start - 2
            } else {
                start - 1
            };
            let previous = line_start(text, newline as u32).max(bom);
            if previous <= newline && text[previous..newline].trim().is_empty() {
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
        delete: true,
    });
    plan.changes.push((catalog.handle(decl), "removed"));
    plan.deletes.push(catalog.by_target[&decl.target]);
    Ok(())
}

/// Refuse a delete while the compiler records uses of what it removes from
/// declarations the transaction keeps, and (unless `unverified` is `skip`)
/// while same-named tokens in places the compiler does not resolve remain.
fn check_deletes(
    catalog: &Catalog,
    analysis: &Analysis,
    plan: &Plan,
    unverified: &str,
) -> Result<(), Refusal> {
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
    let row = |file: u32, offset: u32, target: &Decl| {
        let info = analysis.file(file)?;
        let (line, _) = info.line_col(offset);
        Some(json!({
            "in": catalog
                .enclosing(file, offset)
                .map_or_else(|| "(top level)".to_owned(), |decl| catalog.handle(decl)),
            "at": format!("{}:{line}", info.path),
            "uses": catalog.handle(target),
        }))
    };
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
        if rows.len() < REFERENCE_LIMIT
            && let Some(row) = row(site.file, site.start, target)
        {
            rows.push(row);
        }
    }
    // Same-named tokens the compiler does not resolve: type names in casts,
    // named constants, bodies that could not be analysed.
    let mut unresolved = 0;
    let mut unresolved_rows = Vec::new();
    if unverified != "skip" {
        for decl in &doomed {
            for (file, start, _, _) in collect_references(analysis, decl.target.clone()).unverified
            {
                if inside(file, start) {
                    continue;
                }
                unresolved += 1;
                if unresolved_rows.len() < REFERENCE_LIMIT
                    && let Some(row) = row(file, start, decl)
                {
                    unresolved_rows.push(row);
                }
            }
        }
    }
    if total == 0 && unresolved == 0 {
        return Ok(());
    }
    if unverified == "include" {
        total += unresolved;
        rows.extend(unresolved_rows.clone());
        rows.truncate(REFERENCE_LIMIT);
    } else if total == 0 {
        return Err(Refusal::new(
            "unverified-sites",
            format!("{unresolved} same-named tokens are in places the compiler does not resolve; pass unverified: \"include\" to count them as uses or \"skip\" to delete anyway"),
        )
        .with(json!({"count": unresolved, "sites": unresolved_rows})));
    }
    let mut detail = json!({"sites": rows});
    if total > rows.len() {
        detail["more"] = json!(total - rows.len());
    }
    if unverified == "refuse" && unresolved > 0 {
        detail["unverified"] = json!({"count": unresolved, "sites": unresolved_rows});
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

/// One declaration of a file, summarised by its tokens.
struct ItemSummary {
    owner: Option<String>,
    name: String,
    kind: SyntaxKind,
    tokens: Vec<String>,
    header: Vec<String>,
}

fn owned_tokens<'t>(tokens: impl Iterator<Item = SyntaxToken<'t>>) -> Vec<String> {
    token_texts(tokens).into_iter().map(str::to_owned).collect()
}

/// Every top-level declaration of a tree and the methods inside its types. A
/// type's own tokens leave its methods out, so a changed method is reported
/// as the method.
fn summarise(tree: &SyntaxTree) -> Vec<ItemSummary> {
    let mut items = Vec::new();
    for (index, node) in child_nodes(tree.root()).enumerate() {
        let name = ident_text(node).map_or_else(|| format!("(unnamed {index})"), str::to_owned);
        let methods = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::Method)
            .collect::<Vec<_>>();
        let inside = |token: &SyntaxToken<'_>| {
            methods.iter().any(|method| {
                let range = method.text_range();
                range.start <= token.text_range().start && token.text_range().end <= range.end
            })
        };
        items.push(ItemSummary {
            owner: None,
            name: name.clone(),
            kind: node.kind(),
            tokens: owned_tokens(node.tokens().filter(|token| !inside(token))),
            header: owned_tokens(header_tokens(node).into_iter().filter(|t| !inside(t))),
        });
        for method in methods {
            items.push(ItemSummary {
                owner: Some(name.clone()),
                name: ident_text(method).unwrap_or("(unnamed)").to_owned(),
                kind: SyntaxKind::Method,
                tokens: owned_tokens(method.tokens()),
                header: owned_tokens(header_tokens(method).into_iter()),
            });
        }
    }
    items
}

/// What changed between two versions of a file, by declaration, judged on
/// tokens alone: `(owner, name, kind, change)`.
fn diff_items(
    before: &[ItemSummary],
    after: &[ItemSummary],
) -> Vec<(Option<String>, String, SyntaxKind, &'static str)> {
    let key = |item: &ItemSummary| (item.owner.clone(), item.name.clone(), item.kind);
    let mut out = Vec::new();
    let mut remaining = after.iter().collect::<Vec<_>>();
    for old in before {
        match remaining.iter().position(|new| key(new) == key(old)) {
            Some(at) => {
                let new = remaining.remove(at);
                if new.tokens != old.tokens {
                    let change = if matches!(old.kind, SyntaxKind::Function | SyntaxKind::Method)
                        && new.header == old.header
                    {
                        "body"
                    } else {
                        "signature"
                    };
                    out.push((old.owner.clone(), old.name.clone(), old.kind, change));
                }
            }
            None => out.push((old.owner.clone(), old.name.clone(), old.kind, "removed")),
        }
    }
    for new in remaining {
        out.push((new.owner.clone(), new.name.clone(), new.kind, "added"));
    }
    out
}

/// Two deletes that are neighbours both claim the blank line between them.
/// Merge deletes whose ranges meet into one, and when the merged range leaves
/// no following blank line, take the blank line before it as a single delete
/// would.
fn merge_deletes(plan: &mut Plan, analysis: &Analysis) {
    let mut merged: Vec<(Planned, bool)> = Vec::new();
    let (mut deletes, others): (Vec<_>, Vec<_>) = std::mem::take(&mut plan.edits)
        .into_iter()
        .partition(|planned| planned.delete);
    deletes.sort_by_key(|planned| (planned.file, planned.edit.start));
    for delete in deletes {
        match merged.last_mut() {
            Some((last, joined))
                if last.file == delete.file && delete.edit.start < last.edit.end =>
            {
                last.edit.end = last.edit.end.max(delete.edit.end);
                *joined = true;
            }
            _ => merged.push((delete, false)),
        }
    }
    for (delete, joined) in &mut merged {
        if !*joined {
            continue;
        }
        let Some(info) = analysis.file(delete.file) else {
            continue;
        };
        let text = info.text();
        let (start, end) = (delete.edit.start as usize, delete.edit.end as usize);
        let bom = if text.starts_with('\u{feff}') { 3 } else { 0 };
        // Did the range already take a blank line after its last declaration?
        let whole = &text[..end];
        let trimmed = whole
            .strip_suffix("\r\n")
            .or_else(|| whole.strip_suffix(['\n', '\r']))
            .unwrap_or(whole);
        let last_line = &trimmed[line_start(trimmed, trimmed.len() as u32)..];
        let took_blank = end > start && last_line.trim().is_empty();
        let at_line_start = start == bom || break_len(text, start.saturating_sub(1)) > 0;
        if !took_blank && at_line_start && start > bom {
            let newline = if text[..start].ends_with("\r\n") {
                start - 2
            } else {
                start - 1
            };
            let previous = line_start(text, newline as u32).max(bom);
            if previous <= newline && text[previous..newline].trim().is_empty() {
                delete.edit.start = previous as u32;
            }
        }
    }
    plan.edits = others;
    plan.edits
        .extend(merged.into_iter().map(|(delete, _)| delete));
}

/// Merge appended declarations into one tail edit per file. A delete that
/// reaches the end of the content is absorbed into it, so appending after
/// deleting the last declaration neither overlaps nor leaves blank lines.
fn resolve_appends(plan: &mut Plan, analysis: &Analysis) {
    let mut files = plan
        .appends
        .iter()
        .map(|(file, _, _)| *file)
        .collect::<Vec<_>>();
    files.dedup();
    files.sort_unstable();
    files.dedup();
    for file in files {
        let Some(info) = analysis.file(file) else {
            continue;
        };
        let text = info.text();
        let mut boundary = text.trim_end().len();
        while let Some(delete) = plan.edits.iter().find(|planned| {
            planned.file == file
                && planned.delete
                && (planned.edit.start as usize) < boundary
                && planned.edit.end as usize >= boundary
        }) {
            boundary = text[..delete.edit.start as usize].trim_end().len();
        }
        plan.edits.retain(|planned| {
            !(planned.file == file && planned.delete && planned.edit.start as usize >= boundary)
        });
        let mut tail = String::new();
        let mut first_op = usize::MAX;
        for (_, snippet, op) in plan.appends.iter().filter(|(f, _, _)| *f == file) {
            first_op = first_op.min(*op);
            if !(boundary == 0 && tail.is_empty()) {
                tail.push_str("\n\n");
            }
            tail.push_str(snippet);
        }
        tail.push('\n');
        plan.edits.push(Planned {
            file,
            edit: TextEdit {
                start: boundary as u32,
                end: text.len() as u32,
                text: tail.replace('\n', eol_of(text)),
            },
            op: first_op,
            delete: false,
        });
    }
    plan.appends.clear();
}

/// Check what can be checked of the ops without the program: their shape,
/// and that their snippets parse.
fn check_ops(ops: &[Value]) -> Result<(), Refusal> {
    for (index, op) in ops.iter().enumerate() {
        let op = op.as_object().ok_or_else(|| {
            Refusal::new("bad-arguments", format!("ops[{index}] must be an object"))
        })?;
        let name = string_field(op, index, "op")?;
        let allowed: &[&str] = match name {
            "replace" => &["op", "handle", "source"],
            "replace-body" => &["op", "handle", "body"],
            "patch" => &["op", "handle", "old", "after", "before", "new", "count"],
            "insert" => &["op", "source", "after", "module"],
            "delete" => &["op", "handle"],
            "splice" => &["op", "path", "start", "end", "old", "new"],
            other => {
                return Err(Refusal::new(
                    "bad-arguments",
                    format!(
                        "ops[{index}].op must be patch, replace, replace-body, insert, delete or splice, not `{other}`"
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
        let place = |mut refusal: Refusal| {
            refusal.message = format!("ops[{index}]: {}", refusal.message);
            refusal
        };
        match name {
            "replace" => {
                let handle = string_field(op, index, "handle")?;
                let count = declarations_in(string_field(op, index, "source")?, handle)
                    .map_err(|refusal| place(as_rewrite(refusal)))?;
                if count != 1 {
                    return Err(Refusal::new(
                        "bad-rewrite",
                        format!(
                            "ops[{index}]: replace must leave exactly one declaration, got {count}"
                        ),
                    ));
                }
            }
            "replace-body" => {
                string_field(op, index, "handle")?;
                parse_body(normalised(string_field(op, index, "body")?).trim()).map_err(place)?;
            }
            "patch" => {
                patch_arguments(index, op)?;
            }
            "splice" => {
                string_field(op, index, "path")?;
                string_field(op, index, "old")?;
                string_field(op, index, "new")?;
                let (start, end) = (
                    offset_field(op, index, "start")?,
                    offset_field(op, index, "end")?,
                );
                if end < start {
                    return Err(Refusal::new(
                        "bad-arguments",
                        format!("ops[{index}]: splice end {end} is before start {start}"),
                    ));
                }
            }
            "insert" => {
                let source = string_field(op, index, "source")?;
                let handle = match (op.get("after"), op.get("module")) {
                    (Some(_), None) => string_field(op, index, "after")?,
                    (None, Some(_)) => string_field(op, index, "module").map(|_| "")?,
                    _ => {
                        return Err(Refusal::new(
                            "bad-arguments",
                            format!("ops[{index}]: insert takes exactly one of after or module"),
                        ));
                    }
                };
                if declarations_in(source, handle).map_err(place)? == 0 {
                    return Err(Refusal::new(
                        "bad-snippet",
                        format!("ops[{index}]: the snippet declares nothing"),
                    ));
                }
            }
            _ => {
                string_field(op, index, "handle")?;
            }
        }
    }
    Ok(())
}

/// How many declarations `source` consists of, read as items or, where it is
/// none, as a type's methods. What is wrong with it is said of the reading
/// `handle`, what it replaces or follows, suggests.
fn declarations_in(source: &str, handle: &str) -> Result<usize, Refusal> {
    let source = normalised(source);
    let read = |member| Ok(parse_snippet(&source, member)?.items()?.len());
    let item = handle.rsplit("::").next().unwrap_or(handle);
    let method = item.contains('.') || (handle.contains("::") && !handle.contains(".rue::"));
    read(method).or_else(|refusal| read(!method).map_err(|_: Refusal| refusal))
}

fn offset_field(op: &Map<String, Value>, index: usize, key: &str) -> Result<u32, Refusal> {
    op.get(key)
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())
        .ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                format!("ops[{index}].{key} must be a byte offset"),
            )
        })
}

/// A splice: bytes `start..end` of a program file, which must still read
/// `old`, become `new`. The edit a program computes from the offsets
/// `references` and `find` report, so a stale offset is refused rather than
/// applied to the wrong text.
fn plan_splice(
    analysis: &Analysis,
    plan: &mut Plan,
    index: usize,
    op: &Map<String, Value>,
) -> Result<(), Refusal> {
    let path = string_field(op, index, "path")?;
    let old = string_field(op, index, "old")?;
    let new = string_field(op, index, "new")?;
    let (start, end) = (
        offset_field(op, index, "start")?,
        offset_field(op, index, "end")?,
    );
    let canonical = std::fs::canonicalize(path).ok();
    let info = analysis
        .files
        .iter()
        .find(|info| {
            info.path == path
                || canonical.as_ref().is_some_and(|canonical| {
                    std::fs::canonicalize(&info.physical).ok().as_ref() == Some(canonical)
                })
        })
        .ok_or_else(|| {
            Refusal::new(
                "no-such-path",
                format!("ops[{index}]: `{path}` is not a file of the program"),
            )
        })?;
    if !info.editable {
        return Err(Refusal::new(
            "outside-project",
            format!(
                "ops[{index}]: `{path}` is in the standard library or outside the root's directory"
            ),
        ));
    }
    let text = info.text();
    let found = text.get(start as usize..end as usize);
    if found != Some(old) {
        return Err(Refusal::new(
            "stale-splice",
            format!(
                "ops[{index}]: {path} bytes {start}..{end} do not read `{old}`; read the offsets again"
            ),
        )
        .with(json!({"found": found})));
    }
    plan.edits.push(Planned {
        file: info.file,
        edit: TextEdit {
            start,
            end,
            text: new.to_owned(),
        },
        op: index,
        delete: false,
    });
    Ok(())
}

pub(crate) fn edit_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let unverified = match arguments.get("unverified").and_then(Value::as_str) {
        None | Some("refuse") => "refuse",
        Some("include") => "include",
        Some("skip") => "skip",
        Some(other) => {
            return Err(Refusal::new(
                "bad-arguments",
                format!("unverified must be refuse, include or skip, not `{other}`"),
            ));
        }
    };
    let ops = arguments
        .get("ops")
        .and_then(Value::as_array)
        .filter(|ops| !ops.is_empty())
        .ok_or_else(|| Refusal::new("bad-arguments", "ops must be a non-empty array"))?;
    check_ops(ops)?;
    with_program(root, |program, analysis, timing| {
        let catalog = Catalog::build(analysis);
        let mut plan = Plan {
            edits: Vec::new(),
            changes: Vec::new(),
            deletes: Vec::new(),
            appends: Vec::new(),
            touched: Vec::new(),
            patched: Vec::new(),
            mixed: Vec::new(),
        };
        for (index, op) in ops.iter().enumerate() {
            let op = op.as_object().expect("checked");
            match string_field(op, index, "op")? {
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
                "patch" => plan_patch(&catalog, analysis, &mut plan, index, op)?,
                "insert" => plan_insert(&catalog, analysis, &mut plan, index, op)?,
                "splice" => plan_splice(analysis, &mut plan, index, op)?,
                _ => plan_delete(
                    &catalog,
                    analysis,
                    &mut plan,
                    index,
                    string_field(op, index, "handle")?,
                )?,
            }
        }
        merge_deletes(&mut plan, analysis);
        check_overlaps(&plan)?;
        check_patches(&catalog, analysis, &mut plan)?;
        check_deletes(&catalog, analysis, &plan, unverified)?;
        resolve_appends(&mut plan, analysis);
        let mut by_file: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        for planned in plan.edits {
            by_file.entry(planned.file).or_default().push(planned.edit);
        }
        // Judge the change on the files themselves: the declarations of each
        // touched file before and after, so a token lost or merged anywhere
        // (a neighbour swallowed by a comment, say) cannot pass as layout.
        let mut changes = plan.changes;
        let mixed = plan.mixed;
        let mut touched = plan.touched;
        let mut tokens_equal = true;
        let mut file_changes = Vec::new();
        for (file, mut list) in by_file {
            list.sort_by_key(|edit| (edit.start, edit.end));
            let info = analysis.file(file).expect("file of an edit");
            let new_text = crate::edits::apply(info.text(), &list)?;
            let after = parse_snippet(&new_text, false).ok();
            match (info.tree(), after.as_ref()) {
                (Some(old_tree), Some(new_tree)) => {
                    let before_items = summarise(old_tree);
                    let after_items = summarise(new_tree.tree());
                    if token_texts(old_tree.root().tokens())
                        != token_texts(new_tree.tree().root().tokens())
                    {
                        tokens_equal = false;
                    }
                    for (owner, name, kind, change) in diff_items(&before_items, &after_items) {
                        let handle = catalog
                            .decls
                            .iter()
                            .find(|decl| {
                                decl.file == file
                                    && decl.owner == owner
                                    && decl.name == name
                                    && decl.syntax == kind
                            })
                            .map_or_else(
                                || catalog.new_handle(&info.logical, owner.as_deref(), &name),
                                |decl| catalog.handle(decl),
                            );
                        // Every function or method the file diff says was written
                        // is a function the check should have reached, including
                        // methods inside a replaced or inserted type.
                        if matches!(kind, SyntaxKind::Function | SyntaxKind::Method)
                            && change != "removed"
                            && !touched.iter().any(|(_, _, _, known)| *known == handle)
                        {
                            touched.push((
                                Arc::from(info.logical.as_str()),
                                owner.clone(),
                                name.clone(),
                                handle.clone(),
                            ));
                        }
                        match changes.iter_mut().find(|(known, _)| *known == handle) {
                            Some(known) if known.1 == "layout-only" => known.1 = change,
                            Some(_) => {}
                            None => changes.push((handle, change)),
                        }
                    }
                }
                _ => tokens_equal = false,
            }
            file_changes.push((
                info.physical.clone(),
                info.path.clone(),
                info.text().to_owned(),
                list,
            ));
        }
        let behaviour = if tokens_equal {
            "unchanged"
        } else {
            "may-change"
        };
        let receipt = changes
            .iter()
            .map(|(handle, change)| json!({"handle": handle, "change": change}))
            .collect::<Vec<_>>();
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, false);
        options.touched = touched;
        let outcome = match crate::edits::check_and_apply(program, analysis, file_changes, options)
        {
            Ok(outcome) => outcome,
            Err(mut refusal) => {
                // A refused commit still says what the change would have done.
                if refusal.detail.is_null() {
                    refusal.detail = json!({});
                }
                if let Value::Object(detail) = &mut refusal.detail {
                    detail.insert("behaviour".to_owned(), json!(behaviour));
                    detail.insert("changes".to_owned(), json!(receipt));
                }
                return Err(refusal);
            }
        };
        // `behaviour` and `changes` sort first among the result's keys.
        let mut result = json!({"behaviour": behaviour, "changes": receipt});
        if !mixed.is_empty() {
            result["matched"] = json!(mixed);
        }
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
        assert_eq!(reindent(from_show, "    ", false, false), from_show);
        let flush_left = "fn f() {\n    x\n}";
        assert_eq!(
            reindent(flush_left, "    ", true, false),
            "    fn f() {\n        x\n    }"
        );
        assert_eq!(reindent("fn f() {}", "", true, false), "fn f() {}");
        assert_eq!(reindent("a\n\n  b  ", "  ", false, false), "a\n\n  b");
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

#[cfg(test)]
mod line_tests {
    use super::*;

    #[test]
    fn every_line_ending_ends_a_line() {
        let text = "a\rb\r\nc\nd";
        assert_eq!(line_start(text, 2), 2);
        assert_eq!(line_start(text, 5), 5);
        assert_eq!(break_len(text, 1), 1);
        assert_eq!(break_len(text, 3), 2);
        assert_eq!(eol_of("a\r\nb"), "\r\n");
        assert_eq!(eol_of("a\rb"), "\r");
        assert_eq!(eol_of("ab"), "\n");
        assert_eq!(end_of_line("fn a() {} // c\rnext", 9), 14);
        assert!(uses_tabs("a\n\tb"));
    }

    #[test]
    fn a_trailing_comment_is_broken_off_from_following_code() {
        let text = "const A: i32 = 1; const B: i32 = 2;\n";
        let (guarded, consumed) = guard_tail(text, 17, "const A: i32 = 1; // a".to_owned(), "");
        assert_eq!(guarded, "const A: i32 = 1; // a\n");
        assert_eq!(consumed, 1);
        let (plain, consumed) = guard_tail(text, 17, "const A: i32 = 1;".to_owned(), "");
        assert_eq!((plain.as_str(), consumed), ("const A: i32 = 1;", 0));
    }

    #[test]
    fn module_paths_match_whole_components() {
        assert!(path_ends_with("sub/data.rue", "data.rue"));
        assert!(path_ends_with("data.rue", "data.rue"));
        assert!(!path_ends_with("data.rue", "a.rue"));
        assert!(path_ends_with("\0rue-std/_std.rue", "rue-std/_std.rue"));
    }

    #[test]
    fn tabs_replace_leading_space_runs() {
        assert_eq!(
            reindent("fn f() {\n    x\n}", "\t", true, true),
            "\tfn f() {\n\t\tx\n\t}"
        );
    }
}
