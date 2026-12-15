//! Program-aware tools: definition, references, rename (ADR-0099 P1 to P5).
//! The handle-addressed `outline`, `show` and `edit` tools live in `db`.
//!
//! These tools hold one retained compiler host per root, so a call after the
//! first re-observes the files and reuses the session's memoized work instead
//! of compiling from scratch. Every fact comes from the compiler:
//!
//! - which declaration a use resolves to comes from
//!   `rue_compiler::unstable::resolved_uses`, a projection of the analysed
//!   bodies of the executable and test roots;
//! - where a declaration is written comes from the parser's declaration
//!   locator, in the same projection;
//! - the lossless syntax tree only narrows a use's expression range to its
//!   name token and finds a declaration's name inside its known range.
//!
//! Nothing here resolves a name. Uses the compiler does not record (type
//! names, named constants, module bindings, match patterns, unanalysed
//! bodies) are reported separately as unverified textual matches of the
//! name's identifier tokens, never as references.

mod db;
pub(crate) use db::{edit_tool, outline_tool, show_tool};

use rue_compiler::unstable::{
    ResolvedDefinitionId, ResolvedUseRole, ResolvedUseTarget, ResolvedUses, syntax_tree,
};
use rue_compiler::{CompileErrors, CompileOptions, CompilerSessionConfig, RootSelection};
use rue_driver::{FilesystemCompilerHost, HostOpenRequest, HostPathContext};
use rue_parser::syntax::{SyntaxElement, SyntaxKind, SyntaxNode, SyntaxTree};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

mod fields;
mod introduce;
mod list_text;
mod owned;
mod patch;
mod selector;
pub(crate) use fields::{add_field_tool, remove_field_tool};
pub(crate) use introduce::{introduce_enum_tool, introduce_newtype_tool};

/// Sites returned per call before the result is cut with a `more` count.
const DEFAULT_LIMIT: usize = 200;

/// Retained programs, one per root path. A request holds the lock for its
/// whole run: the compiler session is not shareable between threads.
fn programs() -> &'static Mutex<HashMap<PathBuf, Program>> {
    static PROGRAMS: OnceLock<Mutex<HashMap<PathBuf, Program>>> = OnceLock::new();
    PROGRAMS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) struct Program {
    pub(crate) host: FilesystemCompilerHost,
    analysis: Option<Arc<Analysis>>,
    /// The last edit set checked in an overlay and the new diagnostics it
    /// found, so a commit of the same edits to unchanged files need not
    /// check them again.
    pub(crate) last_check: Option<(u64, Vec<String>, Value)>,
}

/// Structured refusal: a stable reason code and a human message.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    reason: &'static str,
    message: String,
    detail: Value,
}

impl Refusal {
    pub(crate) fn new(reason: &'static str, message: impl Into<String>) -> Self {
        Self {
            reason,
            message: message.into(),
            detail: Value::Null,
        }
    }
    pub(crate) fn with(mut self, detail: Value) -> Self {
        self.detail = detail;
        self
    }
    pub(crate) fn into_value(self) -> Value {
        let mut value = json!({"refused": self.reason, "message": self.message});
        if !self.detail.is_null() {
            value["detail"] = self.detail;
        }
        value
    }
}

pub(crate) type ToolResult = Result<Value, Refusal>;

// --- Analysis --------------------------------------------------------------

pub(crate) struct FileInfo {
    pub(crate) file: u32,
    /// Path as the caller should write it: relative to the working
    /// directory when the file is under it.
    pub(crate) path: String,
    pub(crate) physical: PathBuf,
    pub(crate) is_std: bool,
    /// Whether tools may match in and write to the file: it is under the
    /// root's directory and is not part of the standard library. Files
    /// whose location cannot be established are never editable.
    pub(crate) editable: bool,
    /// The module's logical path, as declarations name it.
    logical: String,
    module: rue_compiler::SyntaxModuleView,
    line_starts: Vec<u32>,
}

impl Analysis {
    /// Whether some analysed body belongs to the declaration `owner::name`
    /// of `module`: the compiler type-checked it.
    pub(crate) fn analysed_declaration(
        &self,
        module: &str,
        owner: Option<&str>,
        name: &str,
    ) -> bool {
        self.resolved.declarations.iter().any(|declaration| {
            declaration.analysed
                && &*declaration.id.module == module
                && declaration.id.owner.as_deref() == owner
                && &*declaration.id.name == name
        })
    }

    /// The source revision this analysis was computed from.
    pub(crate) fn source_revision(&self) -> Option<&rue_compiler::SourceRevision> {
        self.revision.as_ref()
    }
}

impl FileInfo {
    pub(crate) fn tree(&self) -> Option<&SyntaxTree> {
        syntax_tree(&self.module)
    }
    pub(crate) fn text(&self) -> &str {
        self.module.source()
    }
    pub(crate) fn line_col(&self, offset: u32) -> (u32, u32) {
        let line = self.line_starts.partition_point(|start| *start <= offset);
        let start = self.line_starts[line - 1];
        let column = self.text()[start as usize..offset as usize].chars().count() as u32;
        (line as u32, column + 1)
    }
    fn offset_of(&self, line: u32, column: u32) -> Option<u32> {
        let start = *self.line_starts.get(line.checked_sub(1)? as usize)?;
        let rest = &self.text()[start as usize..];
        let mut offset = start;
        for (index, ch) in rest.chars().enumerate() {
            if index as u32 + 1 == column {
                return Some(offset);
            }
            if ch == '\n' {
                break;
            }
            offset += ch.len_utf8() as u32;
        }
        (column as usize == rest.lines().next().unwrap_or("").chars().count() + 1).then_some(offset)
    }
    /// A line as a result quotes it: see [`quoted`].
    pub(crate) fn line_text(&self, line: u32, column: u32) -> String {
        let start = self.line_starts[line as usize - 1] as usize;
        quoted(
            self.text()[start..].lines().next().unwrap_or(""),
            column as usize,
        )
    }
}

/// Characters of a source line a result quotes.
const QUOTED: usize = 200;

/// `line` without the space around it, and where it is long only what is
/// around `column` (from 1), so that one line cannot fill a result.
pub(crate) fn quoted(line: &str, column: usize) -> String {
    let trimmed = line.trim();
    let length = trimmed.chars().count();
    if length <= QUOTED {
        return trimmed.to_owned();
    }
    let indent = line.chars().take_while(|ch| ch.is_whitespace()).count();
    let at = column.saturating_sub(1 + indent).min(length);
    let start = at.saturating_sub(QUOTED / 2).min(length - QUOTED);
    let part = trimmed.chars().skip(start).take(QUOTED).collect::<String>();
    let before = if start > 0 { ".." } else { "" };
    let after = if start + QUOTED < length { ".." } else { "" };
    format!("{before}{part}{after}")
}

/// One use narrowed to its name token.
#[derive(Debug, Clone)]
pub(crate) struct Site {
    pub(crate) file: u32,
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) target: ResolvedUseTarget,
    role: &'static str,
    /// False when the name token could not be located inside the use's
    /// expression; `start..end` is then the whole expression.
    pub(crate) exact: bool,
    /// For a shorthand field initializer (`P { x }`), the one token is both
    /// the field's name and a read of the local.
    shorthand: bool,
    /// False when the token reaches the declaration under another name: a
    /// call through an alias (`const choose = util.pick`) or a named
    /// constant inlined at its use. Such a token is not a use to list or
    /// rename, though its resolution is still checked.
    pub(crate) named: bool,
}

pub(crate) struct Analysis {
    pub(crate) resolved: ResolvedUses,
    /// Rejections of a root selection, with the selection's name. A rejected
    /// selection contributes no uses.
    pub(crate) rejected: Vec<(&'static str, Vec<String>)>,
    pub(crate) files: Vec<FileInfo>,
    file_index: HashMap<u32, usize>,
    pub(crate) sites: Vec<Site>,
    /// Name token of each declaration, field and variant.
    pub(crate) declaration_names: BTreeMap<ResolvedUseTarget, (u32, u32, u32)>,
    analysed_ms: u128,
    revision: Option<rue_compiler::SourceRevision>,
}

impl Analysis {
    pub(crate) fn file(&self, file: u32) -> Option<&FileInfo> {
        self.file_index.get(&file).map(|index| &self.files[*index])
    }
    fn file_by_path(&self, path: &str) -> Option<&FileInfo> {
        let wanted = std::fs::canonicalize(path).ok();
        self.files.iter().find(|info| {
            info.path == path
                || wanted.as_ref().is_some_and(|wanted| {
                    std::fs::canonicalize(&info.physical).ok().as_ref() == Some(wanted)
                })
        })
    }
}

pub(crate) fn display_path(physical: &Path) -> String {
    let cwd = std::env::current_dir().ok();
    cwd.as_ref()
        .and_then(|cwd| physical.strip_prefix(cwd).ok())
        .unwrap_or(physical)
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn open_host(root: &str) -> Result<FilesystemCompilerHost, Refusal> {
    let path_context = HostPathContext::capture().map_err(|error| Refusal::new("io", error))?;
    let std_root = std::env::var_os("RUE_STD_PATH").map(PathBuf::from);
    FilesystemCompilerHost::open(HostOpenRequest {
        root_source: root,
        source_manifest_path: None,
        std_root: std_root.as_deref(),
        compiler_config: CompilerSessionConfig::default(),
        path_context: &path_context,
    })
    .map_err(load_refusal)
}

/// A load failure as a short structured refusal: the compiler's own
/// diagnostics when the sources do not parse, never a debug dump.
pub(crate) fn load_refusal(error: rue_driver::SourceLoadError) -> Refusal {
    match error {
        rue_driver::SourceLoadError::Message(message) => Refusal::new("load-failed", message),
        rue_driver::SourceLoadError::Compiler { errors, .. } => Refusal::new(
            "does-not-parse",
            "the program's sources have syntax or import errors",
        )
        .with(json!(
            errors
                .iter()
                .take(10)
                .map(|error| format!("{}: {error}", error.kind.code()))
                .collect::<Vec<_>>()
        )),
        other => {
            let mut text = format!("{other:?}");
            text.truncate(300);
            Refusal::new("load-failed", text)
        }
    }
}

/// Errors rendered per rejected root selection; results list fewer.
const RENDERED_ERRORS: usize = 200;

pub(crate) fn render_errors(errors: &CompileErrors, files: &[FileInfo]) -> Vec<String> {
    errors
        .iter()
        .take(RENDERED_ERRORS)
        .map(|error| {
            let location = error
                .span()
                .and_then(|span| {
                    let info = files.iter().find(|info| info.file == span.file_id.0)?;
                    let (line, column) = info.line_col(span.start.min(info.text().len() as u32));
                    Some(format!("{}:{line}:{column}: ", info.path))
                })
                .unwrap_or_default();
            format!("{location}{}: {error}", error.kind.code())
        })
        .collect()
}

/// Run (or reuse) the analysis of `host`'s current revision.
pub(crate) fn analyse(host: &mut FilesystemCompilerHost) -> Result<Analysis, Refusal> {
    let started = Instant::now();
    if let Some(errors) = host.discovery_refusal() {
        return Err(Refusal::new(
            "imports-unresolved",
            "the program's @import graph did not close",
        )
        .with(json!(
            errors
                .iter()
                .take(10)
                .map(|e| e.to_string())
                .collect::<Vec<_>>()
        )));
    }
    let root_dir = host
        .root_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let options = CompileOptions::default();
    let mut resolved = ResolvedUses::default();
    let mut failures = Vec::new();
    for (name, selection) in [
        ("executable", RootSelection::Executable),
        ("tests", RootSelection::Tests),
    ] {
        match host.unstable_resolved_uses(&options, &[selection]) {
            Ok(uses) => merge(&mut resolved, uses),
            Err(errors) => failures.push((name, errors)),
        }
    }
    // Read the published syntax only after analysing: analysis acquires the
    // standard-library modules the program reaches, and they must be listed
    // (and classified) on the first call too.
    let syntax = host
        .syntax()
        .ok_or_else(|| Refusal::new("not-parsed", "no published syntax for the program"))?;
    let mut files = Vec::new();
    for module in syntax.modules() {
        let physical = PathBuf::from(module.path());
        let mut line_starts = vec![0u32];
        for (index, byte) in module.source().bytes().enumerate() {
            if byte == b'\n' {
                line_starts.push(index as u32 + 1);
            }
        }
        files.push(FileInfo {
            file: module.file_id().0,
            path: display_path(&physical),
            physical,
            is_std: false,
            editable: false,
            logical: String::new(),
            module,
            line_starts,
        });
    }
    let rejected = failures
        .into_iter()
        .map(|(name, errors)| (name, render_errors(&errors, &files)))
        .collect::<Vec<_>>();
    for module in &resolved.modules {
        if let Some(info) = files.iter_mut().find(|info| info.file == module.file) {
            let physical = PathBuf::from(&*module.physical_path);
            info.physical = if physical.is_absolute() {
                physical
            } else {
                // Module paths are relative to the root's directory.
                let beside_root = root_dir.join(&physical);
                if beside_root.exists() {
                    beside_root
                } else {
                    host.resolve_path(&physical)
                }
            };
            info.path = display_path(&info.physical);
            info.logical = module.logical_path.to_string();
        }
    }
    let std_files = resolved
        .modules
        .iter()
        .filter(|module| module.is_standard_library)
        .map(|module| module.file)
        .collect::<BTreeSet<_>>();
    // The projection only lists modules when a root analyses, so the std
    // and project boundaries are also drawn from the paths themselves.
    let canonical_dir = |path: &Path| std::fs::canonicalize(path).ok();
    let std_root = std::env::var_os("RUE_STD_PATH")
        .map(PathBuf::from)
        .and_then(|path| canonical_dir(&path));
    let project_root = canonical_dir(&root_dir);
    for info in &mut files {
        // Standard-library modules the toolchain provides have virtual paths.
        if !info.physical.is_absolute() && !info.physical.starts_with("\0") {
            let beside_root = root_dir.join(&info.physical);
            info.physical = if beside_root.exists() {
                beside_root
            } else {
                host.resolve_path(&info.physical)
            };
            info.path = display_path(&info.physical);
        }
        let canonical = std::fs::canonicalize(&info.physical).ok();
        let under = |base: &Option<PathBuf>| matches!((&canonical, base), (Some(path), Some(base)) if path.starts_with(base));
        info.is_std = std_files.contains(&info.file) || canonical.is_none() || under(&std_root);
        info.editable = !info.is_std && under(&project_root);
    }
    let file_index = files
        .iter()
        .enumerate()
        .map(|(index, info)| (info.file, index))
        .collect::<HashMap<_, _>>();
    let mut analysis = Analysis {
        resolved,
        rejected,
        files,
        file_index,
        sites: Vec::new(),
        declaration_names: BTreeMap::new(),
        analysed_ms: 0,
        revision: None,
    };
    narrow_sites(&mut analysis);
    locate_declaration_names(&mut analysis);
    check_site_names(&mut analysis);
    check_pattern_sites(&mut analysis);
    add_type_sites(&mut analysis);
    add_module_qualifier_sites(&mut analysis);
    add_variant_qualifier_sites(&mut analysis);
    analysis.analysed_ms = started.elapsed().as_millis();
    Ok(analysis)
}

/// Merge a second selection's uses. Body indices are re-based.
fn merge(into: &mut ResolvedUses, from: ResolvedUses) {
    for module in from.modules {
        if !into.modules.iter().any(|known| known.file == module.file) {
            into.modules.push(module);
        }
    }
    for declaration in from.declarations {
        match into
            .declarations
            .iter_mut()
            .find(|known| known.id == declaration.id)
        {
            Some(known) => known.analysed |= declaration.analysed,
            None => into.declarations.push(declaration),
        }
    }
    let mut remap = Vec::with_capacity(from.bodies.len());
    for body in from.bodies {
        let index = match into.bodies.iter().position(|known| *known == body) {
            Some(index) => index,
            None => {
                into.bodies.push(body);
                into.bodies.len() - 1
            }
        };
        remap.push(index as u32);
    }
    let mut uses = into.uses.iter().cloned().collect::<BTreeSet<_>>();
    for mut resolved in from.uses {
        match &mut resolved.target {
            ResolvedUseTarget::Local { body, .. } | ResolvedUseTarget::Param { body, .. } => {
                *body = remap[*body as usize];
            }
            _ => {}
        }
        uses.insert(resolved);
    }
    into.uses = uses.into_iter().collect();
    for local in from.local_types {
        if !into.local_types.contains(&local) {
            into.local_types.push(local);
        }
    }
}

// --- Narrowing a use to its name token -------------------------------------

pub(crate) fn is_ident(token: &rue_parser::syntax::SyntaxToken<'_>) -> bool {
    matches!(token.kind(), rue_lexer::TokenKind::Ident(_))
        || matches!(
            token.kind(),
            rue_lexer::TokenKind::SelfValue | rue_lexer::TokenKind::SelfType
        )
}

/// The node whose text range is exactly `start..end`, preferring the outermost.
fn node_at<'t>(tree: &'t SyntaxTree, start: u32, end: u32) -> Option<SyntaxNode<'t>> {
    let mut node = tree.covering_node(start..end)?;
    if node.text_range() != (start..end) {
        return None;
    }
    while let Some(parent) = node.parent() {
        if parent.text_range() != (start..end) {
            break;
        }
        node = parent;
    }
    Some(node)
}

fn child_nodes<'t>(node: SyntaxNode<'t>) -> impl Iterator<Item = SyntaxNode<'t>> {
    node.children().filter_map(|child| match child {
        SyntaxElement::Node(node) => Some(node),
        SyntaxElement::Token(_) => None,
    })
}

fn direct_tokens<'t>(
    node: SyntaxNode<'t>,
) -> impl Iterator<Item = rue_parser::syntax::SyntaxToken<'t>> {
    node.children().filter_map(|child| match child {
        SyntaxElement::Token(token) => Some(token),
        SyntaxElement::Node(_) => None,
    })
}

fn last_ident(node: SyntaxNode<'_>) -> Option<(u32, u32)> {
    node.tokens()
        .filter(is_ident)
        .last()
        .map(|token| (token.text_range().start, token.text_range().end))
}

fn first_ident(node: SyntaxNode<'_>) -> Option<(u32, u32)> {
    node.tokens()
        .find(is_ident)
        .map(|token| (token.text_range().start, token.text_range().end))
}

/// Descend through wrappers that share the range (an expression statement
/// around a call, a parenthesised operand) to the node of `kinds`.
fn find_kind<'t>(node: SyntaxNode<'t>, kinds: &[SyntaxKind]) -> Option<SyntaxNode<'t>> {
    let mut current = node;
    loop {
        if kinds.contains(&current.kind()) {
            return Some(current);
        }
        let range = current.text_range();
        current = child_nodes(current).find(|child| child.text_range() == range)?;
    }
}

/// The last identifier before the first direct child that `stop` accepts:
/// the name in `path::to::name(` or `module.Name {`.
fn name_before(
    node: SyntaxNode<'_>,
    stop: impl Fn(&SyntaxElement<'_>) -> bool,
) -> Option<(u32, u32)> {
    let mut name = None;
    for child in node.children() {
        if stop(&child) {
            break;
        }
        match child {
            SyntaxElement::Token(token) if is_ident(&token) => {
                name = Some((token.text_range().start, token.text_range().end))
            }
            SyntaxElement::Node(child) => {
                if let Some(found) = last_ident(child) {
                    name = Some(found);
                }
            }
            _ => {}
        }
    }
    name
}

fn is_arg_list(element: &SyntaxElement<'_>) -> bool {
    matches!(element, SyntaxElement::Node(node) if node.kind() == SyntaxKind::ArgList)
}

fn is_open_brace(element: &SyntaxElement<'_>) -> bool {
    matches!(element, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::LBrace)
}

/// The callee name of a call: the last identifier of its path, or the method
/// name after the final `.`.
fn callee_name(node: SyntaxNode<'_>) -> Option<(u32, u32)> {
    let node = find_kind(
        node,
        &[SyntaxKind::Call, SyntaxKind::MethodCall, SyntaxKind::Path],
    )?;
    match node.kind() {
        SyntaxKind::Path => last_ident(node),
        SyntaxKind::Call | SyntaxKind::MethodCall => name_before(node, is_arg_list),
        _ => None,
    }
}

/// The field names of a place expression, innermost first: `a.b[i].c` gives
/// `b`, `c`.
fn field_names(node: SyntaxNode<'_>) -> Vec<(u32, u32)> {
    let mut names = Vec::new();
    let mut current = find_kind(node, &[SyntaxKind::FieldAccess, SyntaxKind::Index]);
    while let Some(node) = current {
        match node.kind() {
            SyntaxKind::FieldAccess => {
                if let Some(token) = direct_tokens(node).filter(is_ident).last() {
                    names.push((token.text_range().start, token.text_range().end));
                }
            }
            SyntaxKind::Index => {}
            _ => break,
        }
        current = child_nodes(node)
            .next()
            .and_then(|base| find_kind(base, &[SyntaxKind::FieldAccess, SyntaxKind::Index]))
            .filter(|_| true);
        if current.is_none() {
            break;
        }
    }
    names.reverse();
    names
}

/// The place an assignment starting at `start` writes: its first child.
fn assignment_place(tree: &SyntaxTree, start: u32, end: u32) -> Option<SyntaxNode<'_>> {
    let mut node = tree.covering_node(start..end)?;
    loop {
        if node.kind() == SyntaxKind::Assign && node.text_range().start == start {
            return child_nodes(node).next();
        }
        node = node.parent()?;
    }
}

fn narrow(
    tree: &SyntaxTree,
    start: u32,
    end: u32,
    role: ResolvedUseRole,
) -> Option<(u32, u32, bool)> {
    // A field write is reported with the whole assignment's range, which
    // need not be a node of its own (the statement owns the `;`).
    if let ResolvedUseRole::FieldWrite { position } = role
        && let Some(place) = assignment_place(tree, start, end)
    {
        return field_names(place)
            .get(position as usize)
            .map(|r| (r.0, r.1, false));
    }
    let node = node_at(tree, start, end)?;
    match role {
        ResolvedUseRole::Call | ResolvedUseRole::FunctionReference => {
            callee_name(node).map(|r| (r.0, r.1, false))
        }
        ResolvedUseRole::VariantConstruction => {
            let node = find_kind(
                node,
                &[
                    SyntaxKind::Call,
                    SyntaxKind::MethodCall,
                    SyntaxKind::Path,
                    SyntaxKind::FieldAccess,
                    SyntaxKind::StructLit,
                ],
            )?;
            match node.kind() {
                SyntaxKind::Call | SyntaxKind::MethodCall => name_before(node, is_arg_list),
                SyntaxKind::StructLit => name_before(node, is_open_brace),
                _ => last_ident(node),
            }
            .map(|r| (r.0, r.1, false))
        }
        ResolvedUseRole::VariantPattern { arm } => {
            let node = find_kind(node, &[SyntaxKind::Match])?;
            let arm = child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::MatchArm)
                .nth(arm as usize)?;
            let pattern = child_nodes(arm).next()?;
            name_before(pattern, |child| {
                matches!(child, SyntaxElement::Token(token)
                    if matches!(token.kind(), rue_lexer::TokenKind::LParen | rue_lexer::TokenKind::LBrace))
            })
            .map(|r| (r.0, r.1, false))
        }
        ResolvedUseRole::StructLiteral => {
            let node = find_kind(node, &[SyntaxKind::StructLit])?;
            name_before(node, is_open_brace).map(|r| (r.0, r.1, false))
        }
        ResolvedUseRole::FieldInit { position } => {
            let node = find_kind(node, &[SyntaxKind::StructLit])?;
            let init = child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::FieldInit)
                .nth(position as usize)?;
            let shorthand = init.tokens().count() == 1;
            first_ident(init).map(|r| (r.0, r.1, shorthand))
        }
        ResolvedUseRole::FieldRead { position } | ResolvedUseRole::FieldWrite { position } => {
            field_names(node)
                .get(position as usize)
                .map(|r| (r.0, r.1, false))
        }
        ResolvedUseRole::LocalDeclaration => {
            let node = find_kind(
                node,
                &[SyntaxKind::Let, SyntaxKind::LetPattern, SyntaxKind::For],
            )?;
            let pattern = if node.kind() == SyntaxKind::LetPattern {
                node
            } else {
                child_nodes(node).find(|child| child.kind() == SyntaxKind::LetPattern)?
            };
            let idents = pattern.tokens().filter(is_ident).collect::<Vec<_>>();
            (idents.len() == 1).then(|| {
                let range = idents[0].text_range();
                (range.start, range.end, false)
            })
        }
        ResolvedUseRole::Read | ResolvedUseRole::Write => {
            // A shorthand field initializer `P { x }` reads the local `x`.
            if node.kind() == SyntaxKind::FieldInit && node.tokens().count() == 1 {
                return first_ident(node).map(|r| (r.0, r.1, true));
            }
            // A bare name, or the target of an assignment.
            let node = match node.kind() {
                SyntaxKind::Assign | SyntaxKind::ExprStatement => child_nodes(node).next()?,
                _ => node,
            };
            let node = find_kind(
                node,
                &[
                    SyntaxKind::Path,
                    SyntaxKind::FieldAccess,
                    SyntaxKind::Index,
                    SyntaxKind::MethodCall,
                    SyntaxKind::Call,
                ],
            )?;
            // The base of a place: its first identifier.
            first_ident(node).map(|r| (r.0, r.1, false))
        }
    }
}

fn role_name(role: ResolvedUseRole) -> &'static str {
    match role {
        ResolvedUseRole::Call => "call",
        ResolvedUseRole::FunctionReference => "fnref",
        ResolvedUseRole::StructLiteral => "literal",
        ResolvedUseRole::FieldRead { .. } => "read",
        ResolvedUseRole::FieldWrite { .. } => "write",
        ResolvedUseRole::FieldInit { .. } => "init",
        ResolvedUseRole::VariantConstruction => "construct",
        ResolvedUseRole::VariantPattern { .. } => "pattern",
        ResolvedUseRole::LocalDeclaration => "decl",
        ResolvedUseRole::Read => "read",
        ResolvedUseRole::Write => "write",
    }
}

fn narrow_sites(analysis: &mut Analysis) {
    let mut sites = Vec::with_capacity(analysis.resolved.uses.len());
    let mut seen = BTreeSet::new();
    for resolved in &analysis.resolved.uses {
        let Some(info) = analysis.file(resolved.file) else {
            continue;
        };
        let narrowed = info
            .tree()
            .and_then(|tree| narrow(tree, resolved.start, resolved.end, resolved.role));
        let (start, end, exact, shorthand) = match narrowed {
            Some((start, end, shorthand)) => (start, end, true, shorthand),
            None => (resolved.start, resolved.end, false, false),
        };
        if seen.insert((resolved.file, start, end, resolved.target.clone())) {
            sites.push(Site {
                file: resolved.file,
                start,
                end,
                target: resolved.target.clone(),
                role: role_name(resolved.role),
                exact,
                shorthand,
                named: true,
            });
        }
    }
    analysis.sites = sites;
}

/// A site whose token does not spell the declaration's own name reaches it
/// under another name (an alias, an inlined named constant); it is not a
/// use to list or rename.
fn check_site_names(analysis: &mut Analysis) {
    let spelled = |file: u32, start: u32, end: u32| {
        analysis
            .file(file)
            .map(|info| info.text()[start as usize..end as usize].to_owned())
    };
    let names = analysis
        .declaration_names
        .iter()
        .filter_map(|(target, (file, start, end))| {
            Some((target.clone(), spelled(*file, *start, *end)?))
        })
        .collect::<HashMap<_, _>>();
    let misnamed = analysis
        .sites
        .iter()
        .enumerate()
        .filter(|(_, site)| {
            site.exact
                && names.get(&site.target).is_some_and(|name| {
                    spelled(site.file, site.start, site.end).as_deref() != Some(name.as_str())
                })
        })
        .map(|(index, _)| index)
        .collect::<Vec<_>>();
    for index in misnamed {
        analysis.sites[index].named = false;
    }
}

/// The declaration's own name: the first identifier directly under its node,
/// skipping directives.
fn declaration_name(tree: &SyntaxTree, start: u32, end: u32) -> Option<(SyntaxNode<'_>, u32, u32)> {
    let node = node_at(tree, start, end).or_else(|| tree.covering_node(start..end))?;
    let token = direct_tokens(node).find(is_ident)?;
    Some((node, token.text_range().start, token.text_range().end))
}

fn locate_declaration_names(analysis: &mut Analysis) {
    let mut names = BTreeMap::new();
    for declaration in &analysis.resolved.declarations {
        let Some((file, start, end)) = declaration.location else {
            continue;
        };
        let Some(info) = analysis.file(file) else {
            continue;
        };
        let Some(tree) = info.tree() else { continue };
        let Some((node, name_start, name_end)) = declaration_name(tree, start, end) else {
            continue;
        };
        names.insert(
            ResolvedUseTarget::Definition(declaration.id.clone()),
            (file, name_start, name_end),
        );
        let member_kind = match declaration.id.kind {
            "struct" => Some(SyntaxKind::Field),
            "enum" => Some(SyntaxKind::Variant),
            _ => None,
        };
        if let Some(member_kind) = member_kind {
            for (index, member) in child_nodes(node)
                .filter(|child| child.kind() == member_kind)
                .enumerate()
            {
                if let Some((member_start, member_end)) = first_ident(member) {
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
                    names.insert(target, (file, member_start, member_end));
                }
            }
        }
    }
    // Locals are declared by their own `decl` site; parameters by the
    // signature parameter of the analysed body's function with the same name.
    for site in &analysis.sites {
        if site.role == "decl" && site.exact {
            names.insert(site.target.clone(), (site.file, site.start, site.end));
        }
    }
    let mut params = Vec::new();
    for site in &analysis.sites {
        let ResolvedUseTarget::Param { body, .. } = &site.target else {
            continue;
        };
        if names.contains_key(&site.target) || !site.exact {
            continue;
        }
        let Some(info) = analysis.file(site.file) else {
            continue;
        };
        let name = &info.text()[site.start as usize..site.end as usize];
        let Some(body) = analysis.resolved.bodies.get(*body as usize) else {
            continue;
        };
        let Some(owner) = &body.owner else { continue };
        let Some((file, start, end)) = analysis
            .resolved
            .declarations
            .iter()
            .find(|declaration| declaration.id == *owner)
            .and_then(|declaration| declaration.location)
        else {
            continue;
        };
        let Some(tree) = analysis.file(file).and_then(FileInfo::tree) else {
            continue;
        };
        let Some(node) = node_at(tree, start, end).or_else(|| tree.covering_node(start..end))
        else {
            continue;
        };
        let found = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::Param)
            .filter_map(first_ident)
            .find(|(s, e)| &tree.text()[*s as usize..*e as usize] == name)
            .or_else(|| {
                (name == "self").then(|| {
                    node.tokens()
                        .find(|token| token.kind() == rue_lexer::TokenKind::SelfValue)
                        .map(|token| (token.text_range().start, token.text_range().end))
                })?
            });
        if let Some((start, end)) = found {
            params.push((site.target.clone(), (file, start, end)));
        }
    }
    names.extend(params);
    analysis.declaration_names = names;
}

/// A match arm's variant is mapped to its arm by position; keep it only when
/// the written name is the variant's own name.
fn check_pattern_sites(analysis: &mut Analysis) {
    let names = &analysis.declaration_names;
    let files = &analysis.files;
    let index = &analysis.file_index;
    analysis.sites.retain(|site| {
        if site.role != "pattern" || !site.exact {
            return site.role != "pattern";
        }
        let Some((file, start, end)) = names.get(&site.target) else {
            return false;
        };
        let text = |file: &u32, start: u32, end: u32| {
            index
                .get(file)
                .map(|i| files[*i].text()[start as usize..end as usize].to_owned())
        };
        text(file, *start, *end) == text(&site.file, site.start, site.end)
    });
}

/// Type-name uses in signatures, fields, payloads, constants and annotated
/// locals. The compiler records the resolved type of each such slot; this
/// walks the written type in step with it, so `m.T`, `[T; 4]`, `ptr const T`
/// and `fn(T) -> U` name `T`'s declaration. A named slot counts only when the
/// written name is the declaration's own name, so an alias is left to the
/// unverified list rather than guessed.
fn add_type_sites(analysis: &mut Analysis) {
    use rue_compiler::unstable::{ResolvedTypeShape, ResolvedTypeSlot};
    fn map_type(
        tree: &SyntaxTree,
        node: SyntaxNode<'_>,
        shape: &ResolvedTypeShape,
        file: u32,
        out: &mut Vec<Site>,
    ) {
        match shape {
            ResolvedTypeShape::Named(id) => {
                let name = name_before(node, |child| {
                    matches!(child, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::LParen)
                        || matches!(child, SyntaxElement::Node(_))
                });
                if let Some((start, end)) = name
                    && &tree.text()[start as usize..end as usize] == id.name.as_ref()
                {
                    out.push(Site {
                        file,
                        start,
                        end,
                        target: ResolvedUseTarget::Definition(id.clone()),
                        role: "type",
                        exact: true,
                        shorthand: false,
                        named: true,
                    });
                }
            }
            ResolvedTypeShape::Array(inner)
            | ResolvedTypeShape::Pointer(inner)
            | ResolvedTypeShape::Slice(inner) => {
                if let Some(child) =
                    child_nodes(node).find(|child| child.kind() == SyntaxKind::Type)
                {
                    map_type(tree, child, inner, file, out);
                }
            }
            ResolvedTypeShape::Function(params, result) => {
                let children = child_nodes(node)
                    .filter(|child| child.kind() == SyntaxKind::Type)
                    .collect::<Vec<_>>();
                if children.len() == params.len() + 1 {
                    for (child, param) in children.iter().zip(params) {
                        map_type(tree, *child, param, file, out);
                    }
                    map_type(tree, children[params.len()], result, file, out);
                }
            }
            ResolvedTypeShape::Generic(arguments) => {
                let children = child_nodes(node)
                    .filter(|child| child.kind() == SyntaxKind::Type)
                    .collect::<Vec<_>>();
                if children.len() == arguments.len() {
                    for (child, argument) in children.iter().zip(arguments) {
                        map_type(tree, *child, argument, file, out);
                    }
                }
            }
            ResolvedTypeShape::Other => {}
        }
    }
    /// A type written in expression position, as in `const Ids =
    /// ArrayBuf(Id);`: a path names a declaration, a call applies a generic.
    fn map_expression(
        tree: &SyntaxTree,
        node: SyntaxNode<'_>,
        shape: &ResolvedTypeShape,
        file: u32,
        out: &mut Vec<Site>,
    ) {
        match shape {
            ResolvedTypeShape::Named(id) => {
                if let Some((start, end)) = last_ident(node)
                    && matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess)
                    && &tree.text()[start as usize..end as usize] == id.name.as_ref()
                {
                    out.push(Site {
                        file,
                        start,
                        end,
                        target: ResolvedUseTarget::Definition(id.clone()),
                        role: "type",
                        exact: true,
                        shorthand: false,
                        named: true,
                    });
                }
            }
            ResolvedTypeShape::Generic(arguments) => {
                let Some(call) = find_kind(node, &[SyntaxKind::Call, SyntaxKind::MethodCall])
                else {
                    return;
                };
                let Some(list) =
                    child_nodes(call).find(|child| child.kind() == SyntaxKind::ArgList)
                else {
                    return;
                };
                let children = child_nodes(list).collect::<Vec<_>>();
                if children.len() == arguments.len() {
                    for (child, argument) in children.iter().zip(arguments) {
                        map_expression(tree, *child, argument, file, out);
                    }
                }
            }
            _ => {}
        }
    }
    fn type_child(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
        child_nodes(node).find(|child| child.kind() == SyntaxKind::Type)
    }
    let mut sites = Vec::new();
    for declaration in &analysis.resolved.declarations {
        let Some((file, start, end)) = declaration.location else {
            continue;
        };
        if declaration.types.is_empty() {
            continue;
        }
        let Some(info) = analysis.file(file) else {
            continue;
        };
        let Some(tree) = info.tree() else { continue };
        let Some(node) = node_at(tree, start, end).or_else(|| tree.covering_node(start..end))
        else {
            continue;
        };
        let of_kind = |kind| child_nodes(node).filter(move |child| child.kind() == kind);
        for (slot, shape) in &declaration.types {
            if matches!(slot, ResolvedTypeSlot::ConstValue) {
                if let Some(value) = child_nodes(node)
                    .filter(|child| child.kind() != SyntaxKind::Type)
                    .last()
                {
                    map_expression(tree, value, shape, file, &mut sites);
                }
                continue;
            }
            let written = match slot {
                ResolvedTypeSlot::Parameter(index) => of_kind(SyntaxKind::Param)
                    .nth(*index as usize)
                    .and_then(type_child),
                ResolvedTypeSlot::Result | ResolvedTypeSlot::Const => type_child(node),
                ResolvedTypeSlot::ConstValue => None,
                ResolvedTypeSlot::Field(index) => of_kind(SyntaxKind::Field)
                    .nth(*index as usize)
                    .and_then(type_child),
                ResolvedTypeSlot::VariantPayload { variant, position } => {
                    of_kind(SyntaxKind::Variant)
                        .nth(*variant as usize)
                        .and_then(|variant| {
                            child_nodes(variant)
                                .filter(|child| child.kind() == SyntaxKind::Type)
                                .nth(*position as usize)
                        })
                }
            };
            if let Some(written) = written {
                map_type(tree, written, shape, file, &mut sites);
            }
        }
    }
    for (file, start, end, shape) in &analysis.resolved.local_types {
        let Some(info) = analysis.file(*file) else {
            continue;
        };
        let Some(tree) = info.tree() else { continue };
        let Some(node) = node_at(tree, *start, *end) else {
            continue;
        };
        let Some(statement) = find_kind(node, &[SyntaxKind::Let]) else {
            continue;
        };
        if let Some(written) = type_child(statement) {
            map_type(tree, written, shape, *file, &mut sites);
        }
    }
    let known = analysis
        .sites
        .iter()
        .map(|site| (site.file, site.start))
        .collect::<BTreeSet<_>>();
    sites.retain(|site| !known.contains(&(site.file, site.start)));
    sites.sort_by_key(|site| (site.file, site.start));
    sites.dedup_by_key(|site| (site.file, site.start));
    analysis.sites.extend(sites);
}

/// The token just before `token`'s leading trivia.
fn previous_token<'t>(
    tree: &'t SyntaxTree,
    token: rue_parser::syntax::SyntaxToken<'t>,
) -> Option<rue_parser::syntax::SyntaxToken<'t>> {
    let start = token.full_range().start;
    tree.token_at_offset(start.checked_sub(1)?)
}

/// The token just after `token`.
fn next_token<'t>(
    tree: &'t SyntaxTree,
    token: rue_parser::syntax::SyntaxToken<'t>,
) -> Option<rue_parser::syntax::SyntaxToken<'t>> {
    tree.token_at_offset(token.text_range().end)
        .filter(|next| next.text_range().start >= token.text_range().end)
}

/// Enum-name uses: the qualifier `Shape` in `Shape.Circle(..)` or a match arm
/// `Shape.Circle => ..`. Sema resolved the variant, and so its enum; when the
/// token before the variant's `.` spells that enum's name, it names the enum.
fn add_variant_qualifier_sites(analysis: &mut Analysis) {
    let mut added = Vec::new();
    for site in analysis.sites.iter().filter(|site| site.exact) {
        let ResolvedUseTarget::Variant { owner, .. } = &site.target else {
            continue;
        };
        let Some(tree) = analysis.file(site.file).and_then(FileInfo::tree) else {
            continue;
        };
        let qualifier = tree
            .token_at_offset(site.start)
            .and_then(|variant| previous_token(tree, variant))
            .filter(|dot| dot.kind() == rue_lexer::TokenKind::Dot)
            .and_then(|dot| previous_token(tree, dot))
            .filter(|name| is_ident(name) && name.text() == &*owner.name);
        if let Some(name) = qualifier {
            // Unqualified outside the enum's own module, the name can only
            // come from an alias (`const Shape = geo.Shape;`): a use under
            // another name, reported but never edited.
            let module_qualified = previous_token(tree, name)
                .is_some_and(|dot| dot.kind() == rue_lexer::TokenKind::Dot);
            let own_module = analysis
                .file(site.file)
                .is_some_and(|info| info.logical == *owner.module);
            let named = module_qualified || own_module;
            let range = name.text_range();
            added.push(Site {
                file: site.file,
                start: range.start,
                end: range.end,
                target: ResolvedUseTarget::Definition(owner.clone()),
                role: "type",
                exact: true,
                shorthand: false,
                named,
            });
        }
    }
    let mut seen = analysis
        .sites
        .iter()
        .map(|site| (site.file, site.start, site.target.clone()))
        .collect::<BTreeSet<_>>();
    for site in added {
        if seen.insert((site.file, site.start, site.target.clone())) {
            analysis.sites.push(site);
        }
    }
}

/// Module-binding uses: the qualifier `m` in `m.f(..)`, `m.T { .. }` or
/// `m.E::V`. Sema records no instruction for the qualifier, but it resolved
/// the qualified name into a declaration of module `M`; when the file
/// declares a module binding `m` whose import target is `M`, that qualifier
/// is a use of the binding. Method calls are skipped: their receiver is a
/// value, not a module.
fn add_module_qualifier_sites(analysis: &mut Analysis) {
    let bindings = analysis
        .resolved
        .declarations
        .iter()
        .filter_map(|declaration| {
            let imports = declaration.imports.as_ref()?;
            Some((
                (
                    declaration.id.module.to_string(),
                    declaration.id.name.to_string(),
                ),
                (declaration.id.clone(), imports.to_string()),
            ))
        })
        .collect::<HashMap<_, _>>();
    if bindings.is_empty() {
        return;
    }
    let mut added = Vec::new();
    for site in analysis.sites.iter().filter(|site| site.exact) {
        let module = match &site.target {
            ResolvedUseTarget::Definition(id)
                if matches!(id.kind, "function" | "struct" | "enum" | "const") =>
            {
                &id.module
            }
            ResolvedUseTarget::Variant { owner, .. } => &owner.module,
            _ => continue,
        };
        let Some(info) = analysis.file(site.file) else {
            continue;
        };
        let Some(tree) = info.tree() else { continue };
        let Some(mut token) = tree.token_at_offset(site.start) else {
            continue;
        };
        // Step back over `E::` in `m.E::V`.
        while let Some(previous) = previous_token(tree, token) {
            if previous.kind() != rue_lexer::TokenKind::ColonColon {
                break;
            }
            match previous_token(tree, previous) {
                Some(owner) if is_ident(&owner) => token = owner,
                _ => break,
            }
        }
        let Some(dot) = previous_token(tree, token) else {
            continue;
        };
        if dot.kind() != rue_lexer::TokenKind::Dot {
            continue;
        }
        let Some(qualifier) = previous_token(tree, dot) else {
            continue;
        };
        if !is_ident(&qualifier)
            || previous_token(tree, qualifier)
                .is_some_and(|before| before.kind() == rue_lexer::TokenKind::Dot)
        {
            continue;
        }
        let key = (info.logical.clone(), qualifier.text().to_owned());
        let Some((binding, imports)) = bindings.get(&key) else {
            continue;
        };
        if imports.as_str() != module.as_ref() {
            continue;
        }
        let range = qualifier.text_range();
        added.push(Site {
            file: site.file,
            start: range.start,
            end: range.end,
            target: ResolvedUseTarget::Definition(binding.clone()),
            role: "qualifier",
            exact: true,
            shorthand: false,
            named: true,
        });
    }
    added.sort_by_key(|site| (site.file, site.start));
    added.dedup_by_key(|site| (site.file, site.start));
    analysis.sites.extend(added);
}

// --- Target selection ------------------------------------------------------

fn target_label(target: &ResolvedUseTarget, analysis: &Analysis) -> Value {
    match target {
        ResolvedUseTarget::Definition(id) => definition_label(id),
        ResolvedUseTarget::Field { owner, index } => {
            json!({"kind": "field", "owner": &*owner.name, "index": index, "module": &*owner.module, "name": member_name(target, analysis)})
        }
        ResolvedUseTarget::Variant { owner, index } => {
            json!({"kind": "variant", "owner": &*owner.name, "index": index, "module": &*owner.module, "name": member_name(target, analysis)})
        }
        ResolvedUseTarget::Local { .. } => {
            json!({"kind": "local", "name": member_name(target, analysis)})
        }
        ResolvedUseTarget::Param { .. } => {
            json!({"kind": "param", "name": member_name(target, analysis)})
        }
    }
}

fn definition_label(id: &ResolvedDefinitionId) -> Value {
    let mut value = json!({"kind": id.kind, "name": &*id.name, "module": &*id.module});
    if let Some(owner) = &id.owner {
        value["owner"] = json!(&**owner);
    }
    value
}

fn target_name(target: &ResolvedUseTarget, analysis: &Analysis) -> Option<String> {
    match target {
        ResolvedUseTarget::Definition(id) => Some(id.name.to_string()),
        _ => member_name(target, analysis),
    }
}

fn member_name(target: &ResolvedUseTarget, analysis: &Analysis) -> Option<String> {
    if let Some((file, start, end)) = analysis.declaration_names.get(target) {
        let info = analysis.file(*file)?;
        return Some(info.text()[*start as usize..*end as usize].to_owned());
    }
    let site = analysis
        .sites
        .iter()
        .find(|site| site.target == *target && site.exact)?;
    let info = analysis.file(site.file)?;
    Some(info.text()[site.start as usize..site.end as usize].to_owned())
}

/// Resolve the tool's position or name arguments to one target.
fn select_target(
    arguments: &Map<String, Value>,
    analysis: &Analysis,
) -> Result<ResolvedUseTarget, Refusal> {
    if let Some(path) = arguments.get("path").and_then(Value::as_str) {
        let info = analysis.file_by_path(path).ok_or_else(|| {
            Refusal::new(
                "not-in-program",
                format!("{path} is not a module reached from the root"),
            )
            .with(json!(
                analysis
                    .files
                    .iter()
                    .filter(|info| info.editable)
                    .take(20)
                    .map(|info| info.path.clone())
                    .collect::<Vec<_>>()
            ))
        })?;
        let offset = if let Some(offset) = arguments.get("offset").and_then(Value::as_u64) {
            offset as u32
        } else {
            let line = arguments.get("line").and_then(Value::as_u64);
            let column = arguments.get("column").and_then(Value::as_u64).unwrap_or(1);
            let Some(line) = line else {
                return Err(Refusal::new(
                    "bad-arguments",
                    "give offset, or line (and column)",
                ));
            };
            info.offset_of(line as u32, column as u32)
                .ok_or_else(|| Refusal::new("bad-position", "line/column is outside the file"))?
        };
        // A cursor touching a name, on either edge, selects it.
        let hit = |start: u32, end: u32| start <= offset && offset <= end;
        if let Some(site) = analysis
            .sites
            .iter()
            .find(|site| site.file == info.file && site.exact && hit(site.start, site.end))
        {
            return Ok(site.target.clone());
        }
        if let Some((target, _)) = analysis
            .declaration_names
            .iter()
            .find(|(_, (file, start, end))| *file == info.file && hit(*start, *end))
        {
            return Ok(target.clone());
        }
        let token = info
            .tree()
            .and_then(|tree| tree.token_at_offset(offset))
            .map(|token| token.text().to_owned())
            .unwrap_or_default();
        return Err(Refusal::new(
            "no-resolved-name",
            format!("the compiler records no resolved name at {path}:{offset} (token `{token}`)"),
        )
        .with(json!({"hint": "named constants (inlined by analysis) and members of structs built by type functions are not resolved by these tools, and bodies no root reaches (not called from main or a test) have no resolution"})));
    }
    let name = arguments
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                "give path with offset or line/column, or name",
            )
        })?;
    select_by_name(name, analysis)
}

/// Resolve a declaration name (a handle) to one target: `Owner::member`,
/// `Type.field`, or a plain name; `module.rue::name` narrows the module.
pub(crate) fn select_by_name(
    name: &str,
    analysis: &Analysis,
) -> Result<ResolvedUseTarget, Refusal> {
    select_name(name, analysis, true)
}

/// `suggest` probes the other spelling once; the probe itself must not
/// suggest, or `a.b` and `a::b` would retry each other forever.
fn select_name(
    name: &str,
    analysis: &Analysis,
    suggest: bool,
) -> Result<ResolvedUseTarget, Refusal> {
    let (module, rest) = match name.rsplit_once(".rue::") {
        Some((module, rest)) => (Some(format!("{module}.rue")), rest),
        None => (None, name),
    };
    // `Owner::member` selects methods and variants; `Owner.member` selects
    // fields and variants, and a method when it names no field or variant
    // (the form the listed schemas document: `T.method`). A field and a
    // method may share a name, so `::` is how the method is named then.
    let (owner, member, colons) = match rest.rsplit_once("::") {
        Some((owner, member)) => (Some(owner), member, true),
        None => match rest.rsplit_once('.') {
            Some((owner, member)) => (Some(owner), member, false),
            None => (None, rest, true),
        },
    };
    // A module written exactly as a logical path wins over modules that
    // merely end with it (`main.rue` against `sub/main.rue`).
    let exact_module = module.as_deref().is_some_and(|module| {
        analysis
            .resolved
            .declarations
            .iter()
            .any(|declaration| &*declaration.id.module == module)
    });
    let mut candidates = Vec::new();
    // `Owner.name` that no field or variant answers tries the methods.
    for with_methods in [colons || owner.is_none(), true] {
        if !candidates.is_empty() {
            break;
        }
        for declaration in &analysis.resolved.declarations {
            let id = &declaration.id;
            // Tests are named by strings, not addressed like declarations: a test
            // called `h` must not make function `h` ambiguous.
            if id.kind == "test" {
                continue;
            }
            if module.as_deref().is_some_and(|module| {
                if exact_module {
                    &*id.module != module
                } else {
                    !path_ends_with(&id.module, module)
                }
            }) {
                continue;
            }
            if id.name.as_ref() == member && id.owner.as_deref() == owner && with_methods {
                candidates.push(ResolvedUseTarget::Definition(id.clone()));
            }
            if let Some(owner) = owner
                && id.name.as_ref() == owner
                && matches!(id.kind, "struct" | "enum")
            {
                for (target, _) in analysis.declaration_names.range(
                    ResolvedUseTarget::Field {
                        owner: id.clone(),
                        index: 0,
                    }..,
                ) {
                    let (ResolvedUseTarget::Field { owner: o, .. }
                    | ResolvedUseTarget::Variant { owner: o, .. }) = target
                    else {
                        continue;
                    };
                    let wanted_kind =
                        !colons || matches!(target, ResolvedUseTarget::Variant { .. });
                    if o == id
                        && wanted_kind
                        && member_name(target, analysis).as_deref() == Some(member)
                    {
                        candidates.push(target.clone());
                    }
                }
            }
        }
    }
    candidates.sort();
    candidates.dedup();
    let user = candidates
        .iter()
        .filter(|target| !target_is_foreign(target, analysis))
        .cloned()
        .collect::<Vec<_>>();
    let candidates = if user.is_empty() { candidates } else { user };
    match candidates.len() {
        0 => {
            // `Type::field` and `Type.method` are near misses: name the
            // spelling that does resolve.
            let other = match (owner, colons) {
                (Some(_), true) => name
                    .rsplit_once("::")
                    .map(|(head, tail)| format!("{head}.{tail}")),
                (Some(_), false) => name
                    .rsplit_once('.')
                    .map(|(head, tail)| format!("{head}::{tail}")),
                (None, _) => None,
            };
            let mut refusal = Refusal::new("not-found", format!("no declaration named `{name}`"));
            if suggest
                && let Some(other) = other
                && select_name(&other, analysis, false).is_ok()
            {
                refusal = refusal.with(json!({
                    "didYouMean": other,
                    "hint": "`Type.member` names fields, variants and methods no field shares a name with; `Type::member` names methods and variants",
                }));
            }
            Err(refusal)
        }
        1 => Ok(candidates.into_iter().next().unwrap()),
        _ => Err(Refusal::new(
            "ambiguous",
            format!(
                "`{name}` names {} declarations; qualify it",
                candidates.len()
            ),
        )
        .with(json!(
            candidates
                .iter()
                .map(|c| target_label(c, analysis))
                .collect::<Vec<_>>()
        ))),
    }
}

/// Whether `path` is `wanted` or ends with it at a path-component boundary
/// (`sub/data.rue` ends with `data.rue`; `data.rue` does not end with `a.rue`).
pub(crate) fn path_ends_with(path: &str, wanted: &str) -> bool {
    // The standard library's logical paths start with a NUL byte.
    Path::new(path.trim_start_matches('\0')).ends_with(wanted.trim_start_matches('\0'))
}

/// Whether the declaration is in a file the tools do not edit: the standard
/// library, or outside the root's directory. A name prefers the program's own.
fn target_is_foreign(target: &ResolvedUseTarget, analysis: &Analysis) -> bool {
    analysis
        .declaration_names
        .get(target)
        .and_then(|(file, ..)| analysis.file(*file))
        .is_some_and(|info| !info.editable)
}

/// Refuse to edit a declaration that lives in the standard library or
/// outside the root's directory.
fn refuse_foreign_target(target: &ResolvedUseTarget, analysis: &Analysis) -> Result<(), Refusal> {
    let Some((file, ..)) = analysis.declaration_names.get(target) else {
        return Ok(());
    };
    // A declaration in a file the program does not list is not editable.
    let Some(info) = analysis.file(*file) else {
        return Err(Refusal::new(
            "outside-project",
            "the declaration is not in a file of the program",
        ));
    };
    if info.is_std {
        Err(Refusal::new(
            "standard-library",
            "the declaration is in the standard library",
        ))
    } else if !info.editable {
        Err(Refusal::new(
            "outside-project",
            "the declaration is outside the root's directory",
        )
        .with(json!({"path": info.path})))
    } else {
        Ok(())
    }
}

// --- Reference collection ----------------------------------------------------

struct References<'a> {
    target: ResolvedUseTarget,
    definition: Option<(u32, u32, u32)>,
    sites: Vec<&'a Site>,
    /// Resolved uses that reach the target under another name.
    aliased: Vec<&'a Site>,
    unverified: Vec<(u32, u32, u32, &'static str)>,
    not_covered: Vec<&'static str>,
    /// Same-named identifier tokens that are neither uses nor unverified:
    /// other declarations, uses the compiler resolved elsewhere, and names in
    /// positions this kind of target cannot occupy.
    others: usize,
}

fn not_covered(target: &ResolvedUseTarget) -> Vec<&'static str> {
    match target {
        ResolvedUseTarget::Definition(id) => match id.kind {
            "struct" | "enum" => {
                vec![
                    "type names in casts, generic arguments written inside bodies, positions with no written type, and members of structs built by type functions",
                ]
            }
            "const" => vec!["every use: named constants are inlined by analysis"],
            "module" => {
                vec!["qualifiers outside analysed bodies, of constants, and in type positions"]
            }
            _ => vec![],
        },
        ResolvedUseTarget::Variant { .. } => vec![],
        ResolvedUseTarget::Field { .. } => vec!["struct patterns"],
        _ => vec![],
    }
}

fn collect_references<'a>(analysis: &'a Analysis, target: ResolvedUseTarget) -> References<'a> {
    let (sites, aliased): (Vec<_>, Vec<_>) = analysis
        .sites
        .iter()
        .filter(|site| site.target == target && site.role != "decl")
        .partition(|site| site.named);
    let definition = analysis.declaration_names.get(&target).copied();
    let not_covered = not_covered(&target);
    let mut unverified = Vec::new();
    let mut same_named = 0usize;
    let name = target_name(&target, analysis);
    if let Some(name) = name {
        let declared = analysis
            .declaration_names
            .values()
            .map(|(file, start, _)| (*file, *start))
            .collect::<BTreeSet<_>>();
        // Uses under another name are accounted for too: they are reported
        // as such, never as unverified.
        let confirmed = sites
            .iter()
            .chain(&aliased)
            .map(|site| (site.file, site.start))
            .chain(definition.map(|(file, start, _)| (file, start)))
            .collect::<BTreeSet<_>>();
        // Tokens the compiler resolved to some other target.
        let resolved_elsewhere = analysis
            .sites
            .iter()
            .filter(|site| site.exact && site.target != target)
            .map(|site| (site.file, site.start))
            .collect::<BTreeSet<_>>();
        let scope = match &target {
            ResolvedUseTarget::Local { body, .. } | ResolvedUseTarget::Param { body, .. } => {
                analysis
                    .resolved
                    .bodies
                    .get(*body as usize)
                    .map(|body| (body.file, body.start, body.end))
            }
            _ => None,
        };
        for info in analysis.files.iter().filter(|info| info.editable) {
            let Some(tree) = info.tree() else { continue };
            let bodies = analysis
                .resolved
                .bodies
                .iter()
                .filter(|body| body.file == info.file)
                .map(|body| (body.start, body.end))
                .collect::<Vec<_>>();
            for token in tree.root().tokens() {
                if !is_ident(&token) || token.text() != name {
                    continue;
                }
                let range = token.text_range();
                same_named += 1;
                // Another declaration's own name is never a use of this one.
                if confirmed.contains(&(info.file, range.start)) {
                    continue;
                }
                if declared.contains(&(info.file, range.start))
                    || resolved_elsewhere.contains(&(info.file, range.start))
                {
                    continue;
                }
                let after_dot = previous_token(tree, token)
                    .is_some_and(|previous| previous.kind() == rue_lexer::TokenKind::Dot);
                let next_kind = next_token(tree, token).map(|next| next.kind());
                let parent_kind = token.parent().kind();
                // Only positions where a use of this kind of target could be
                // written count; anything else is a different name.
                let possible = match &target {
                    ResolvedUseTarget::Field { .. } => {
                        (after_dot && next_kind != Some(rue_lexer::TokenKind::LParen))
                            || matches!(
                                parent_kind,
                                SyntaxKind::FieldInit
                                    | SyntaxKind::StructPattern
                                    | SyntaxKind::StructPatternField
                            )
                    }
                    ResolvedUseTarget::Definition(id) if id.kind == "module" => {
                        !after_dot && next_kind == Some(rue_lexer::TokenKind::Dot)
                    }
                    ResolvedUseTarget::Definition(id) if id.kind == "method" => {
                        after_dot && next_kind == Some(rue_lexer::TokenKind::LParen)
                    }
                    _ => true,
                };
                if !possible {
                    continue;
                }
                if let Some((file, start, end)) = scope {
                    if file != info.file || range.start < start || range.end > end {
                        continue;
                    }
                }
                let in_analysed = bodies
                    .iter()
                    .any(|(start, end)| *start <= range.start && range.end <= *end);
                let parent = token.parent().kind();
                // Tokens the compiler resolved (to this target or another)
                // were handled above. An analysed body can still hold names
                // analysis never resolved: branches a comptime condition
                // pruned, `comptime` blocks, array lengths and type
                // positions. Those are unverified, never assumed unrelated.
                let reason = match &target {
                    ResolvedUseTarget::Field { .. }
                        if in_analysed
                            && matches!(
                                parent,
                                SyntaxKind::StructPattern | SyntaxKind::StructPatternField
                            ) =>
                    {
                        "pattern"
                    }
                    ResolvedUseTarget::Variant { .. }
                        if in_analysed
                            && matches!(
                                parent,
                                SyntaxKind::Pattern
                                    | SyntaxKind::PatternElement
                                    | SyntaxKind::MatchArm
                            ) =>
                    {
                        "pattern"
                    }
                    ResolvedUseTarget::Definition(id)
                        if !matches!(id.kind, "function" | "method" | "associated-function") =>
                    {
                        if in_analysed {
                            "not-recorded"
                        } else {
                            "unanalysed-or-signature"
                        }
                    }
                    _ if in_analysed => "unresolved",
                    _ => "unanalysed",
                };
                unverified.push((info.file, range.start, range.end, reason));
            }
        }
    }
    let confirmed_in_user_files = sites
        .iter()
        .map(|site| site.file)
        .chain(definition.map(|(file, ..)| file))
        .filter(|file| analysis.file(*file).is_some_and(|info| info.editable))
        .count();
    let others = same_named
        .saturating_sub(confirmed_in_user_files)
        .saturating_sub(unverified.len());
    References {
        target,
        definition,
        sites,
        aliased,
        unverified,
        not_covered,
        others,
    }
}

fn site_row(info: &FileInfo, start: u32, end: u32, role: &str, verbose: bool) -> Value {
    let (line, column) = info.line_col(start);
    if verbose {
        json!([line, column, start, end, role, info.line_text(line, column)])
    } else {
        json!([line, column, start, end, role])
    }
}

pub(crate) fn grouped(
    analysis: &Analysis,
    rows: impl Iterator<Item = (u32, u32, u32, String)>,
    limit: usize,
    verbose: bool,
) -> (Value, usize, usize) {
    let mut files: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut total = 0;
    let mut shown = 0;
    for (file, start, end, role) in rows {
        total += 1;
        if shown >= limit {
            continue;
        }
        let Some(info) = analysis.file(file) else {
            continue;
        };
        files
            .entry(info.path.clone())
            .or_default()
            .push(site_row(info, start, end, &role, verbose));
        shown += 1;
    }
    (json!(files), total, total - shown)
}

fn location(analysis: &Analysis, (file, start, end): (u32, u32, u32)) -> Value {
    let Some(info) = analysis.file(file) else {
        return Value::Null;
    };
    let (line, column) = info.line_col(start);
    json!({"path": info.path, "line": line, "column": column, "start": start, "end": end, "text": info.line_text(line, column)})
}

fn coverage(analysis: &Analysis, references: &References<'_>) -> Value {
    let unanalysed = analysis
        .resolved
        .declarations
        .iter()
        .filter(|declaration| {
            !declaration.analysed
                && matches!(
                    declaration.id.kind,
                    "function" | "method" | "associated-function" | "test"
                )
                && declaration
                    .location
                    .and_then(|(file, ..)| analysis.file(file))
                    .is_some_and(|info| info.editable)
        })
        .count();
    let mut value = json!({"unanalysedFunctions": unanalysed});
    if !references.not_covered.is_empty() {
        value["notCovered"] = json!(references.not_covered);
    }
    if !references.aliased.is_empty() {
        // Uses under another name are neither listed nor renamed.
        value["throughOtherNames"] = json!(
            references
                .aliased
                .iter()
                .take(10)
                .filter_map(|site| {
                    let info = analysis.file(site.file)?;
                    Some(json!([
                        info.path,
                        site_row(info, site.start, site.end, site.role, true)
                    ]))
                })
                .collect::<Vec<_>>()
        );
    }
    if references.sites.iter().any(|site| !site.exact) {
        // Sites whose name token could not be located are reported with the
        // whole expression range, so a caller can still see them.
        value["inexact"] = json!(
            references
                .sites
                .iter()
                .filter(|site| !site.exact)
                .take(10)
                .filter_map(|site| {
                    let info = analysis.file(site.file)?;
                    Some(json!([
                        info.path,
                        site_row(info, site.start, site.end, site.role, true)
                    ]))
                })
                .collect::<Vec<_>>()
        );
    }
    if !analysis.rejected.is_empty() {
        value["rejected"] = json!(
            analysis
                .rejected
                .iter()
                .map(|(name, errors)| json!({"roots": name, "errors": errors}))
                .collect::<Vec<_>>()
        );
    }
    value
}

// --- Program access ----------------------------------------------------------

/// Run `work` against the retained program for `root`, re-observing its files
/// first and re-analysing only when they changed.
pub(crate) fn with_program<T>(
    root: &str,
    work: impl FnOnce(&mut Program, &Arc<Analysis>, Timing) -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    let started = Instant::now();
    let key = std::fs::canonicalize(root)
        .map_err(|error| Refusal::new("io", format!("{root}: {error}")))?;
    let mut programs = programs()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut cold = false;
    if !programs.contains_key(&key) {
        let host = open_host(root)?;
        programs.insert(
            key.clone(),
            Program {
                host,
                analysis: None,
                last_check: None,
            },
        );
        cold = true;
    } else {
        let program = programs.get_mut(&key).expect("present");
        program.host.reobserve().map_err(load_refusal)?;
    }
    let program = programs.get_mut(&key).expect("present");
    let revision = program
        .host
        .syntax()
        .map(|syntax| syntax.source_revision().clone());
    let reuse = revision.is_some()
        && program
            .analysis
            .as_ref()
            .is_some_and(|analysis| analysis.revision == revision);
    if !reuse {
        let mut analysis = analyse(&mut program.host)?;
        analysis.revision = revision;
        program.analysis = Some(Arc::new(analysis));
    }
    let analysis = program.analysis.clone().expect("analysed");
    let timing = Timing {
        started,
        cold,
        reused: reuse,
    };
    work(program, &analysis, timing)
}

/// Re-observe `program`'s files and analyse them as they are now, keeping
/// the result as its current analysis (a script's in-place check).
pub(crate) fn reanalyse(program: &mut Program) -> Result<Arc<Analysis>, Refusal> {
    program.host.reobserve().map_err(load_refusal)?;
    let revision = program
        .host
        .syntax()
        .map(|syntax| syntax.source_revision().clone());
    let mut analysis = analyse(&mut program.host)?;
    analysis.revision = revision;
    let analysis = Arc::new(analysis);
    program.analysis = Some(analysis.clone());
    Ok(analysis)
}

/// The files the program at `root` reads, the root included, as absolute
/// paths: found by loading its sources, without analysing them. The
/// standard library is acquired only by analysis, so it is not listed. A
/// source reached through a symbolic link is refused: a copy of the program
/// laid out by real paths would not reach it.
pub(crate) fn program_sources(root: &str) -> Result<Vec<PathBuf>, Refusal> {
    let host = open_host(root)?;
    let linked = |path: &Path| {
        path.symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
    };
    let refuse = |path: &Path| {
        Refusal::new(
            "symlinked-source",
            format!(
                "{} is reached through a symbolic link, which a script's copy of the program cannot reproduce",
                display_path(path)
            ),
        )
    };
    if linked(Path::new(root)) || linked(host.root_path()) {
        return Err(refuse(Path::new(root)));
    }
    let root_path = std::fs::canonicalize(host.root_path())
        .map_err(|error| Refusal::new("io", format!("{root}: {error}")))?;
    let root_dir = root_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let syntax = host
        .syntax()
        .ok_or_else(|| Refusal::new("not-parsed", "no published syntax for the program"))?;
    let mut sources = vec![root_path];
    for module in syntax.modules() {
        let physical = PathBuf::from(module.path());
        let physical = if physical.is_absolute() {
            physical
        } else if root_dir.join(&physical).exists() {
            root_dir.join(&physical)
        } else {
            host.resolve_path(&physical)
        };
        let Ok(canonical) = std::fs::canonicalize(&physical) else {
            continue;
        };
        // A link anywhere between the root's directory and the file.
        if linked(&physical)
            || physical
                .ancestors()
                .skip(1)
                .take_while(|ancestor| ancestor.starts_with(&root_dir) && *ancestor != root_dir)
                .any(linked)
        {
            return Err(refuse(&physical));
        }
        if !sources.contains(&canonical) {
            sources.push(canonical);
        }
    }
    Ok(sources)
}

#[derive(Clone, Copy)]
pub(crate) struct Timing {
    started: Instant,
    cold: bool,
    reused: bool,
}

impl Timing {
    pub(crate) fn value(&self, analysis: &Analysis) -> Value {
        json!({"ms": self.started.elapsed().as_millis(), "analysisMs": if self.reused { 0 } else { analysis.analysed_ms }, "cold": self.cold, "reusedAnalysis": self.reused})
    }
}

pub(crate) fn string_arg<'a>(
    arguments: &'a Map<String, Value>,
    key: &str,
) -> Result<&'a str, Refusal> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| Refusal::new("bad-arguments", format!("{key} must be a string")))
}

// --- Tools -------------------------------------------------------------------

pub(crate) fn definition_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    with_program(root, |_, analysis, timing| {
        let target = select_target(arguments, analysis)?;
        let definition = analysis.declaration_names.get(&target).copied();
        Ok(json!({
            "target": target_label(&target, analysis),
            "definition": definition.map(|location_| location(analysis, location_)),
            "time": timing.value(analysis),
        }))
    })
}

pub(crate) fn references_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |limit| limit as usize);
    let verbose = arguments
        .get("verbose")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    with_program(root, |_, analysis, timing| {
        let target = select_target(arguments, analysis)?;
        let references = collect_references(analysis, target);
        let (sites, count, more) = grouped(
            analysis,
            references
                .sites
                .iter()
                .map(|site| (site.file, site.start, site.end, site.role.to_owned())),
            limit,
            verbose,
        );
        let mut result = json!({
            "target": target_label(&references.target, analysis),
            "definition": references.definition.map(|location_| location(analysis, location_)),
            "count": count,
            "sites": sites,
        });
        let files = references
            .sites
            .iter()
            .map(|site| site.file)
            .collect::<BTreeSet<_>>()
            .len();
        let mut summary = format!("{count} uses in {files} files");
        if references.others > 0 {
            summary.push_str(&format!(
                "; {} other same-named tokens are not uses",
                references.others
            ));
        }
        if !references.unverified.is_empty() {
            summary.push_str(&format!(
                "; {} could not be checked (see unverified)",
                references.unverified.len()
            ));
        }
        result["summary"] = json!(summary);
        if more > 0 {
            result["more"] = json!(more);
        }
        if !references.unverified.is_empty() {
            let (rows, count, more) = grouped(
                analysis,
                references
                    .unverified
                    .iter()
                    .map(|(file, start, end, reason)| (*file, *start, *end, (*reason).to_owned())),
                limit,
                verbose,
            );
            result["unverified"] = json!({"count": count, "sites": rows});
            if more > 0 {
                result["unverified"]["more"] = json!(more);
            }
        }
        result["coverage"] = coverage(analysis, &references);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

/// One text replacement in a file.
#[derive(Debug, Clone)]
pub(crate) struct TextEdit {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) text: String,
}

fn valid_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !rue_lexer::is_keyword(name)
        // `_` is the wildcard, not a name.
        && name != "_"
}

pub(crate) fn rename_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let new_name = string_arg(arguments, "newName")?;
    // How to treat same-named tokens the compiler does not resolve: refuse
    // (default), rename them too, or leave them. Either choice is the
    // caller's claim; the check still compiles the result.
    let unverified_policy = match arguments.get("unverified").and_then(Value::as_str) {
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
    if !valid_identifier(new_name) {
        return Err(Refusal::new(
            "bad-name",
            format!("`{new_name}` is not an identifier"),
        ));
    }
    with_program(root, |program, analysis, timing| {
        let target = select_target(arguments, analysis)?;
        refuse_foreign_target(&target, analysis)?;
        // A local without a declaration site (a match payload binding, a
        // destructuring pattern) cannot be renamed consistently.
        if matches!(
            target,
            ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
        ) && !analysis.declaration_names.contains_key(&target)
        {
            return Err(Refusal::new(
                "no-declaration-site",
                "this binding's declaration is not resolved (a pattern binding); rename it by hand",
            ));
        }
        let references = collect_references(analysis, target.clone());
        if !references.not_covered.is_empty()
            && matches!(&target, ResolvedUseTarget::Definition(id) if id.kind == "const")
        {
            return Err(Refusal::new(
                "not-covered",
                "the compiler records no uses of this kind of declaration yet",
            )
            .with(json!(references.not_covered)));
        }
        if !references.unverified.is_empty() && unverified_policy == "refuse" {
            let (rows, count, _) = grouped(
                analysis,
                references
                    .unverified
                    .iter()
                    .map(|(f, s, e, r)| (*f, *s, *e, (*r).to_owned())),
                50,
                false,
            );
            return Err(Refusal::new(
                "unverified-sites",
                format!("{count} same-named tokens are in places the compiler does not resolve; pass unverified: \"include\" to rename them too or \"skip\" to leave them"),
            )
            .with(json!({"count": count, "sites": rows, "notCovered": references.not_covered})));
        }
        if let Some(inexact) = references.sites.iter().find(|site| !site.exact) {
            let info = analysis.file(inexact.file);
            return Err(
                Refusal::new("inexact-site", "a use's name token could not be located").with(
                    info.map(|info| site_row(info, inexact.start, inexact.end, inexact.role, true))
                        .unwrap_or(Value::Null),
                ),
            );
        }
        let old_name = target_name(&target, analysis).unwrap_or_default();
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        if let Some((file, start, end)) = references.definition {
            edits.entry(file).or_default().push(TextEdit {
                start,
                end,
                text: new_name.to_owned(),
            });
        }
        if unverified_policy == "include" {
            for (file, start, end, _) in &references.unverified {
                edits.entry(*file).or_default().push(TextEdit {
                    start: *start,
                    end: *end,
                    text: new_name.to_owned(),
                });
            }
        }
        for site in &references.sites {
            let text = if site.shorthand {
                // `P { x }`: the token names both the field and the local.
                match &site.target {
                    ResolvedUseTarget::Field { .. } => format!("{new_name}: {old_name}"),
                    _ => format!("{old_name}: {new_name}"),
                }
            } else {
                new_name.to_owned()
            };
            edits.entry(site.file).or_default().push(TextEdit {
                start: site.start,
                end: site.end,
                text,
            });
        }
        // A shorthand initializer is also a local read at the same token.
        for site in analysis.sites.iter().filter(|site| site.shorthand) {
            if matches!(
                &target,
                ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
            ) {
                let reads = references
                    .sites
                    .iter()
                    .any(|s| s.file == site.file && s.start == site.start);
                if reads {
                    if let Some(list) = edits.get_mut(&site.file) {
                        for edit in list.iter_mut().filter(|e| e.start == site.start) {
                            edit.text = format!(
                                "{}: {new_name}",
                                &analysis
                                    .file(site.file)
                                    .map(|i| i.text()[site.start as usize..site.end as usize]
                                        .to_owned())
                                    .unwrap_or_default()
                            );
                        }
                    }
                }
            }
        }
        let changes = edits
            .into_iter()
            .map(|(file, mut list)| {
                list.sort_by_key(|edit| edit.start);
                list.dedup_by_key(|edit| edit.start);
                let info = analysis.file(file).expect("file of a site");
                (
                    info.physical.clone(),
                    info.path.clone(),
                    info.text().to_owned(),
                    list,
                )
            })
            .collect::<Vec<_>>();
        // The new name is a binding in the target's scope: its body for a
        // local or parameter, otherwise any module of the program.
        let scope = match &target {
            ResolvedUseTarget::Local { body, .. } => analysis
                .resolved
                .bodies
                .get(*body as usize)
                .map(|body| vec![(body.file, body.start, body.end)])
                .unwrap_or_default(),
            // A parameter is visible from its parameter list on: later
            // parameters' types and the return type can name it too, so its
            // scope is the whole declaration, as for an added parameter.
            ResolvedUseTarget::Param { body, .. } => {
                let body = analysis.resolved.bodies.get(*body as usize);
                let declaration = body.and_then(|body| {
                    let owner = body.owner.as_ref()?;
                    analysis
                        .resolved
                        .declarations
                        .iter()
                        .find(|declaration| declaration.id == *owner)?
                        .location
                });
                match (declaration, body) {
                    (Some(location), _) => vec![location],
                    (None, Some(body)) => vec![(body.file, body.start, body.end)],
                    (None, None) => Vec::new(),
                }
            }
            _ => analysis
                .files
                .iter()
                .filter(|info| info.editable)
                .map(|info| (info.file, 0, u32::MAX))
                .collect(),
        };
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.introduced = vec![crate::edits::Introduced {
            name: new_name.to_owned(),
            scope,
            member: match &target {
                ResolvedUseTarget::Field { .. } | ResolvedUseTarget::Variant { .. } => true,
                ResolvedUseTarget::Definition(id) => {
                    matches!(id.kind, "method" | "associated-function")
                }
                _ => false,
            },
        }];
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let mut result = json!({
            "target": target_label(&target, analysis),
            "from": old_name,
            "to": new_name,
        });
        for (key, value) in outcome {
            result[key] = value;
        }
        if let Some(count) = result["possibleCaptures"]["count"].as_u64() {
            let owner = match &target {
                ResolvedUseTarget::Field { owner, .. }
                | ResolvedUseTarget::Variant { owner, .. } => Some(owner.name.to_string()),
                ResolvedUseTarget::Definition(id) => id.owner.as_deref().map(str::to_owned),
                _ => None,
            }
            .unwrap_or_else(|| "the renamed member's type".to_owned());
            let (tokens, have, were) = if count == 1 {
                ("token", "has", "was")
            } else {
                ("tokens", "have", "were")
            };
            result["behaviour"] = json!([format!(
                "{count} {tokens} spelled `{new_name}` in member position (after `.` or as a field label) {have} no resolution the compiler records and {were} not checked; any whose receiver is `{owner}` now names the renamed member"
            )]);
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

// --- change-signature ----------------------------------------------------

/// One entry of a new parameter list: an existing parameter kept by name, or
/// an added one with the expression every call site passes for it.
enum NewParam {
    Keep(String),
    Add {
        name: String,
        text: String,
        default: String,
    },
}

/// Split the elements of a parenthesised list into their text ranges and
/// the separators between them: the direct children of `list` between
/// `open` and `close`, cut at direct commas. Returns the element ranges, the
/// separator texts, and the text between the last element and `close`.
fn list_elements(
    source: &str,
    list: SyntaxNode<'_>,
    open_end: u32,
    close_start: u32,
    is_element: impl Fn(&SyntaxElement<'_>) -> bool,
) -> (Vec<(u32, u32)>, Vec<String>, String) {
    let mut elements: Vec<(u32, u32)> = Vec::new();
    let mut current: Option<(u32, u32)> = None;
    for child in list.children() {
        let range = match &child {
            SyntaxElement::Node(node) => node.text_range(),
            SyntaxElement::Token(token) => token.text_range(),
        };
        if range.start < open_end || range.end > close_start {
            continue;
        }
        let is_comma = matches!(&child, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::Comma);
        if is_comma {
            if let Some(element) = current.take() {
                elements.push(element);
            }
            continue;
        }
        if !is_element(&child) {
            continue;
        }
        current = Some(match current {
            Some((start, _)) => (start, range.end),
            None => (range.start, range.end),
        });
    }
    if let Some(element) = current {
        elements.push(element);
    }
    let separators = elements
        .windows(2)
        .map(|pair| source[pair[0].1 as usize..pair[1].0 as usize].to_owned())
        .collect::<Vec<_>>();
    let trailing = elements
        .last()
        .map(|last| source[last.1 as usize..close_start as usize].to_owned())
        .unwrap_or_default();
    (elements, separators, trailing)
}

/// Whether `text` names something: it holds an identifier, not only
/// literals and operators.
fn names_something(text: &str) -> bool {
    rue_lexer::Lexer::new(text)
        .tokenize()
        .is_ok_and(|(tokens, _)| {
            tokens
                .iter()
                .any(|token| matches!(token.kind, rue_lexer::TokenKind::Ident(_)))
        })
}

/// [`join_with`], also returning where each item starts in the result.
fn join_with_offsets(items: &[String], separators: &[String]) -> (String, Vec<u32>) {
    let mut out = String::new();
    let mut offsets = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            let separator = separators
                .get(index - 1)
                .or(separators.last())
                .map(String::as_str)
                .unwrap_or(", ");
            out.push_str(separator);
        }
        offsets.push(out.len() as u32);
        out.push_str(item);
    }
    (out, offsets)
}

/// Join `items` reusing the original separators by position; a list that
/// grows reuses the last separator (or `", "`).
fn join_with(items: &[String], separators: &[String]) -> String {
    let mut out = String::new();
    for (index, item) in items.iter().enumerate() {
        if index > 0 {
            let separator = separators
                .get(index - 1)
                .or(separators.last())
                .map(String::as_str)
                .unwrap_or(", ");
            out.push_str(separator);
        }
        out.push_str(item);
    }
    out
}

fn token_range_of_kind(
    node: SyntaxNode<'_>,
    kind: rue_lexer::TokenKind,
    last: bool,
) -> Option<(u32, u32)> {
    let mut found = direct_tokens(node).filter(|token| token.kind() == kind);
    let token = if last { found.last() } else { found.next() }?;
    let range = token.text_range();
    Some((range.start, range.end))
}

fn parse_new_params(value: &Value) -> Result<Vec<NewParam>, Refusal> {
    let list = value
        .as_array()
        .ok_or_else(|| Refusal::new("bad-arguments", "params must be an array"))?;
    list.iter()
        .map(|entry| match entry {
            Value::String(name) => Ok(NewParam::Keep(name.clone())),
            Value::Object(object) => {
                let name = object.get("name").and_then(Value::as_str);
                let ty = object.get("type").and_then(Value::as_str);
                let default = object.get("default").and_then(Value::as_str);
                match (name, ty, default) {
                    (Some(name), Some(ty), Some(default)) if valid_identifier(name) => {
                        Ok(NewParam::Add {
                            name: name.to_owned(),
                            text: format!("{name}: {ty}"),
                            default: default.to_owned(),
                        })
                    }
                    _ => Err(Refusal::new(
                        "bad-arguments",
                        "an added parameter needs name, type and default",
                    )),
                }
            }
            _ => Err(Refusal::new(
                "bad-arguments",
                "a params entry is a parameter name or {name, type, default}",
            )),
        })
        .collect()
}

/// A literal, a name, or a field path (`a.b.c`, with an optional `borrow` /
/// `inout` marker): moving it cannot change what is evaluated first.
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

pub(crate) fn change_signature_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let changes = arguments
        .get("changes")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                "changes must be an array of {name, params}",
            )
        })?
        .clone();
    if changes.is_empty() {
        return Err(Refusal::new("bad-arguments", "changes is empty"));
    }
    with_program(root, |program, analysis, timing| {
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut summary = Vec::new();
        let mut introduced = Vec::new();
        let mut reordered_effectful_sites = 0usize;
        let mut dropped_effectful_sites = 0usize;
        let mut probes = Vec::new();
        // Added parameters whose default names something: (name, default).
        let mut named_defaults = Vec::new();
        for change in &changes {
            let name = change
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| Refusal::new("bad-arguments", "each change needs a name"))?;
            let new_params = parse_new_params(change.get("params").unwrap_or(&Value::Null))?;
            let removals = change
                .get("remove")
                .and_then(Value::as_array)
                .map(|names| {
                    names
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect::<BTreeSet<_>>()
                })
                .unwrap_or_default();
            let mut selector = Map::new();
            selector.insert("name".to_owned(), json!(name));
            let target = select_target(&selector, analysis)?;
            let ResolvedUseTarget::Definition(id) = &target else {
                return Err(Refusal::new(
                    "not-a-function",
                    format!("`{name}` is not a function"),
                ));
            };
            if !matches!(id.kind, "function" | "method" | "associated-function") {
                return Err(Refusal::new(
                    "not-a-function",
                    format!("`{name}` is a {}", id.kind),
                ));
            }
            refuse_foreign_target(&target, analysis)?;
            let references = collect_references(analysis, target.clone());
            if !references.unverified.is_empty() {
                let (rows, count, _) = grouped(
                    analysis,
                    references
                        .unverified
                        .iter()
                        .map(|(f, s, e, r)| (*f, *s, *e, (*r).to_owned())),
                    50,
                    false,
                );
                return Err(Refusal::new(
                    "unverified-sites",
                    format!("`{name}`: {count} same-named tokens are in places the compiler does not resolve"),
                )
                .with(json!({"count": count, "sites": rows})));
            }
            if let Some(site) = references.sites.iter().find(|site| site.role != "call") {
                let info = analysis.file(site.file).expect("file of a site");
                return Err(Refusal::new(
                    "function-reference",
                    format!(
                        "`{name}` is used as a value, so its call sites cannot all be rewritten"
                    ),
                )
                .with(json!([
                    info.path,
                    site_row(info, site.start, site.end, site.role, true)
                ])));
            }

            // The declaration's parameter list.
            let declaration = analysis
                .resolved
                .declarations
                .iter()
                .find(|declaration| declaration.id == *id)
                .and_then(|declaration| declaration.location)
                .ok_or_else(|| {
                    Refusal::new("not-found", format!("no declaration site for `{name}`"))
                })?;
            let (file, start, end) = declaration;
            for entry in &new_params {
                if let NewParam::Add { name, default, .. } = entry
                    && names_something(default)
                {
                    named_defaults.push((name.clone(), default.clone()));
                }
            }
            // An added parameter is a new binding in the function's body.
            for entry in &new_params {
                if let NewParam::Add { name, .. } = entry {
                    introduced.push(crate::edits::Introduced {
                        name: name.clone(),
                        scope: vec![(file, start, end)],
                        member: false,
                    });
                }
            }
            let info = analysis.file(file).expect("declaration file");
            let tree = info
                .tree()
                .ok_or_else(|| Refusal::new("no-tree", "no syntax tree"))?;
            let node = node_at(tree, start, end)
                .or_else(|| tree.covering_node(start..end))
                .ok_or_else(|| Refusal::new("no-tree", "declaration not found in the tree"))?;
            let (open_start, open_end) =
                token_range_of_kind(node, rue_lexer::TokenKind::LParen, false)
                    .ok_or_else(|| Refusal::new("no-tree", "no parameter list"))?;
            let _ = open_start;
            let (close_start, _) = token_range_of_kind(node, rue_lexer::TokenKind::RParen, false)
                .ok_or_else(|| Refusal::new("no-tree", "no parameter list"))?;
            let params = child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::Param)
                .filter(|child| {
                    !child
                        .tokens()
                        .any(|token| token.kind() == rue_lexer::TokenKind::SelfValue)
                })
                .map(|child| {
                    let range = child.text_range();
                    let name = first_ident(child)
                        .map(|(s, e)| info.text()[s as usize..e as usize].to_owned())
                        .unwrap_or_default();
                    (name, (range.start, range.end))
                })
                .collect::<Vec<_>>();
            let (_, separators, _) =
                list_elements(info.text(), node, open_end, close_start, |child| {
                    matches!(child, SyntaxElement::Node(param) if param.kind() == SyntaxKind::Param
                    && !param.tokens().any(|token| token.kind() == rue_lexer::TokenKind::SelfValue))
                });
            let old_names = params
                .iter()
                .map(|(name, _)| name.clone())
                .collect::<Vec<_>>();
            let mut seen = BTreeSet::new();
            for entry in &new_params {
                if let NewParam::Keep(kept) = entry {
                    if !old_names.contains(kept) {
                        return Err(Refusal::new(
                            "unknown-parameter",
                            format!("`{name}` has no parameter `{kept}`"),
                        )
                        .with(json!({"parameters": old_names})));
                    }
                    if !seen.insert(kept.clone()) {
                        return Err(Refusal::new(
                            "duplicate-parameter",
                            format!("`{kept}` is listed twice"),
                        ));
                    }
                }
            }
            let dropped = old_names
                .iter()
                .filter(|old| !seen.contains(*old))
                .cloned()
                .collect::<Vec<_>>();
            // An omitted parameter is removed only when the caller says so;
            // an accidental omission is refused.
            if let Some(missing) = dropped.iter().find(|old| !removals.contains(*old)) {
                return Err(Refusal::new(
                    "missing-parameter",
                    format!("`{missing}` is not in params; list it, or add it to remove"),
                ));
            }
            let has_self = child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::Param)
                .any(|child| {
                    child
                        .tokens()
                        .any(|token| token.kind() == rue_lexer::TokenKind::SelfValue)
                });
            let new_texts = new_params
                .iter()
                .map(|entry| match entry {
                    NewParam::Keep(kept) => {
                        let (_, (s, e)) = params
                            .iter()
                            .find(|(name, _)| name == kept)
                            .expect("checked");
                        info.text()[*s as usize..*e as usize].to_owned()
                    }
                    NewParam::Add { text, .. } => text.clone(),
                })
                .collect::<Vec<_>>();
            // The end of the `self` receiver, which always stays first. It is
            // written as tokens directly in the parameter list, not as a
            // parameter node.
            let after_self = direct_tokens(node)
                .find(|token| {
                    token.kind() == rue_lexer::TokenKind::SelfValue
                        && token.text_range().start >= open_end
                        && token.text_range().end <= close_start
                })
                .map(|token| token.text_range().end);
            if let (Some((_, (first, _))), Some((_, (_, last)))) = (params.first(), params.last()) {
                // Removing every parameter also removes the separators and
                // any trailing comma, so no `f(,)` is left.
                let (start, end) = if new_texts.is_empty() {
                    (after_self.unwrap_or(open_end), close_start)
                } else {
                    (*first, *last)
                };
                edits.entry(file).or_default().push(TextEdit {
                    start,
                    end,
                    text: join_with(&new_texts, &separators),
                });
            } else if !new_texts.is_empty() {
                // `self` alone, or no parameters: insert after `(` or after
                // the receiver.
                let (at, prefix) = match after_self {
                    Some(end) => (end, ", "),
                    None => (open_end, ""),
                };
                edits.entry(file).or_default().push(TextEdit {
                    start: at,
                    end: at,
                    text: format!("{prefix}{}", new_texts.join(", ")),
                });
            }

            // Every call site, including calls through an alias: only their
            // arguments change.
            for site in references.sites.iter().chain(&references.aliased) {
                let info = analysis.file(site.file).expect("site file");
                let tree = info
                    .tree()
                    .ok_or_else(|| Refusal::new("no-tree", "no syntax tree"))?;
                let call = tree
                    .token_at_offset(site.start)
                    .map(|token| token.parent())
                    .and_then(|mut node| {
                        loop {
                            if matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
                                break Some(node);
                            }
                            node = node.parent()?;
                        }
                    })
                    .ok_or_else(|| Refusal::new("inexact-site", "a call site has no call node"))?;
                let arg_list = child_nodes(call)
                    .find(|child| child.kind() == SyntaxKind::ArgList)
                    .ok_or_else(|| {
                        Refusal::new("inexact-site", "a call site has no argument list")
                    })?;
                let (_, open_end) =
                    token_range_of_kind(arg_list, rue_lexer::TokenKind::LParen, false)
                        .ok_or_else(|| Refusal::new("inexact-site", "argument list without `(`"))?;
                let (close_start, _) =
                    token_range_of_kind(arg_list, rue_lexer::TokenKind::RParen, true)
                        .ok_or_else(|| Refusal::new("inexact-site", "argument list without `)`"))?;
                let (args, separators, _) = list_elements(
                    info.text(),
                    arg_list,
                    open_end,
                    close_start,
                    |child| !matches!(child, SyntaxElement::Token(token) if matches!(token.kind(), rue_lexer::TokenKind::LParen | rue_lexer::TokenKind::RParen)),
                );
                // A path call `T::f(x, a)` passes the receiver as its first
                // argument; it stays first.
                let receiver = usize::from(has_self && call.kind() == SyntaxKind::Call);
                let (receiver_args, args) = args.split_at(receiver.min(args.len()));
                let receiver_args = receiver_args.to_vec();
                let separators = separators.get(receiver..).unwrap_or_default().to_vec();
                if args.len() != old_names.len() {
                    return Err(Refusal::new(
                        "arity-mismatch",
                        format!(
                            "a call to `{name}` passes {} arguments for {} parameters",
                            args.len(),
                            old_names.len()
                        ),
                    )
                    .with(json!([
                        info.path,
                        site_row(info, site.start, site.end, site.role, true)
                    ])));
                }
                let new_args = new_params
                    .iter()
                    .map(|entry| match entry {
                        NewParam::Keep(kept) => {
                            let index = old_names
                                .iter()
                                .position(|old| old == kept)
                                .expect("checked");
                            let (s, e) = args[index];
                            info.text()[s as usize..e as usize].to_owned()
                        }
                        NewParam::Add { default, .. } => default.clone(),
                    })
                    .collect::<Vec<_>>();
                // Moving an argument with side effects changes evaluation
                // order; count such sites so the change is obvious.
                let moved_effectful = new_params.iter().enumerate().any(|(position, entry)| {
                    let NewParam::Keep(kept) = entry else {
                        return false;
                    };
                    let index = old_names
                        .iter()
                        .position(|old| old == kept)
                        .expect("checked");
                    let (s, e) = args[index];
                    index != position && !simple_argument(&info.text()[s as usize..e as usize])
                });
                if moved_effectful {
                    reordered_effectful_sites += 1;
                }
                // Dropping an argument with side effects removes them.
                let dropped_effectful = old_names.iter().zip(args.iter()).any(|(old, &(s, e))| {
                    !new_params
                        .iter()
                        .any(|entry| matches!(entry, NewParam::Keep(kept) if kept == old))
                        && !simple_argument(&info.text()[s as usize..e as usize])
                });
                if dropped_effectful {
                    dropped_effectful_sites += 1;
                }
                // Where each added default lands inside this site's edit, so
                // the check can report what its names resolve to here.
                let probe_defaults = |edit_start: u32, prefix: usize, offsets: &[u32]| {
                    new_params
                        .iter()
                        .zip(offsets)
                        .filter_map(|(entry, &offset)| match entry {
                            NewParam::Add { name, default, .. } if names_something(default) => {
                                Some(crate::edits::Probe {
                                    file: site.file,
                                    edit_start,
                                    offset: prefix as u32 + offset,
                                    len: default.len() as u32,
                                    label: name.clone(),
                                    expect: None,
                                })
                            }
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                };
                match (args.first(), args.last()) {
                    (Some((first, _)), Some((_, last))) => {
                        // Dropping every argument also drops the separators
                        // and any trailing comma.
                        let (start, end) = if new_args.is_empty() {
                            (
                                receiver_args.last().map_or(open_end, |(_, end)| *end),
                                close_start,
                            )
                        } else {
                            (*first, *last)
                        };
                        let (text, offsets) = join_with_offsets(&new_args, &separators);
                        probes.extend(probe_defaults(start, 0, &offsets));
                        edits
                            .entry(site.file)
                            .or_default()
                            .push(TextEdit { start, end, text })
                    }
                    _ if !new_args.is_empty() => {
                        let (at, prefix) = match receiver_args.last() {
                            Some((_, end)) => (*end, ", "),
                            None => (open_end, ""),
                        };
                        let (joined, offsets) = join_with_offsets(&new_args, &[]);
                        probes.extend(probe_defaults(at, prefix.len(), &offsets));
                        edits.entry(site.file).or_default().push(TextEdit {
                            start: at,
                            end: at,
                            text: format!("{prefix}{joined}"),
                        })
                    }
                    _ => {}
                }
            }
            let mut entry = json!({"name": name, "calls": references.sites.len()});
            if !dropped.is_empty() {
                entry["dropped"] = json!(dropped);
            }
            summary.push(entry);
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
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.introduced = introduced;
        options.probes = probes;
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let mut result = json!({"changed": summary});
        let mut behaviour = Vec::new();
        if reordered_effectful_sites > 0 {
            behaviour.push(format!(
                "{reordered_effectful_sites} call sites move an argument that is not a literal, name or field path; its evaluation order changes"
            ));
        }
        if dropped_effectful_sites > 0 {
            behaviour.push(format!(
                "{dropped_effectful_sites} call sites drop an argument that is not a literal, name or field path; it is no longer evaluated"
            ));
        }
        let probed = outcome
            .iter()
            .find(|(key, _)| *key == "probed")
            .map(|(_, value)| value.clone())
            .unwrap_or(Value::Null);
        for (name, default) in &named_defaults {
            let mut note = format!(
                "the default `{default}` for `{name}` is inserted as text at each call site and evaluated there"
            );
            if let Some(counts) = probed.get(name.as_str()) {
                let differ = counts["differ"].as_u64().unwrap_or(0);
                let unrecorded = counts["unrecorded"].as_u64().unwrap_or(0);
                if differ > 0 || unrecorded > 0 {
                    note.push_str(&format!(
                        "; of {} sites, {differ} resolve its names to a different declaration than the first and {unrecorded} to nothing recorded (a named constant or an unresolved name)",
                        counts["sites"]
                    ));
                }
            }
            behaviour.push(note);
        }
        if !behaviour.is_empty() {
            result["behaviour"] = json!(behaviour);
        }
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
