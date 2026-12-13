//! Parser-built lossless syntax tree (ADR-0099 Phase 2 measurement prototype).
//!
//! The parser records one [`NodeRecord`] per grammar production it completes,
//! as a half-open range of token indices, in completion (post-) order. After
//! the grammar runs, a builder walks the lexer's lossless fragment partition
//! once to give every token its leading trivia, then folds the post-order
//! records into a green-style arena in which every byte of the source belongs
//! to exactly one element: a token's own spelling, or a trivia piece in the
//! leading trivia of the token that follows it. Text after the last token is
//! the leading trivia of the zero-width end-of-file token.
//!
//! Two layouts exist so that their costs can be compared. The wide layout
//! ([`TriviaTable`], [`SyntaxTree`]) copies the source and stores each token's
//! full kind and both ends. The compact layout ([`CompactTriviaTable`],
//! [`CompactSyntaxTree`]) shares the caller's source, stores a one-byte kind
//! tag, and derives every end from the next start.
//!
//! The structure is built alongside the AST when a session asks for it and is
//! retained by the AST. It does not feed any later phase; it exists so that
//! its cost can be measured on the compile path (RUE-2676). Its shape and API
//! are not a tool-facing surface.

use std::sync::Arc;

use rue_lexer::{LexedFragment, Token, TokenKind};
use rue_span::FileId;

/// The grammar production a [`SyntaxNode`] was built by.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxKind {
    Root,
    ErrorItem,
    ErrorStatement,
    Directive,
    Function,
    ExternBlock,
    ExternFn,
    Struct,
    Enum,
    Variant,
    Interface,
    InterfaceRequirement,
    Conformance,
    AssocType,
    DropFn,
    Const,
    Test,
    Method,
    Param,
    Field,
    // Types
    Type,
    ArrayLength,
    // Expressions
    Literal,
    Paren,
    Unary,
    Binary,
    Path,
    Call,
    MethodCall,
    FieldAccess,
    Index,
    Try,
    StructLit,
    FieldInit,
    ArrayLit,
    Intrinsic,
    TypeLit,
    /// `comptime { .. }` and `checked "reason" { .. }`.
    PrefixedBlock,
    ArgList,
    If,
    While,
    For,
    Loop,
    Match,
    MatchArm,
    Block,
    Jump,
    // Statements
    Let,
    Assign,
    ExprStatement,
    // Patterns
    Pattern,
    PatternElement,
    LetPattern,
    StructPattern,
    StructPatternField,
}

/// The classification of one trivia piece.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TriviaKind {
    /// A run of spaces, tabs, carriage returns and line feeds.
    Whitespace,
    /// A `//` comment up to, not including, its line ending.
    LineComment,
    /// A leading byte-order mark.
    Bom,
    /// Text the recovering lexer could not classify and left out of the
    /// token stream. Present only in files with lexer diagnostics.
    Unrecognized,
}

/// A completed grammar production, as recorded by the parser: a half-open
/// range of token indices.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NodeRecord {
    pub(crate) kind: SyntaxKind,
    pub(crate) start: u32,
    pub(crate) end: u32,
}

/// Which lossless structure, if any, a parse builds beside its AST.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SyntaxMode {
    /// No lossless structure; the parser records nothing.
    #[default]
    Off,
    /// Only the token and trivia table (RUE-2681's fallback), wide layout.
    SideTable,
    /// The full parser-built tree (RUE-2676), wide layout.
    Tree,
    /// The token and trivia table in the compact layout.
    CompactSideTable,
    /// The full tree in the compact layout.
    CompactTree,
    /// ADR-0099's fallback in its narrowest form: only the trivia, keyed by
    /// the index of the token it precedes. Tokens and nodes are not
    /// retained; writing back re-lexes the shared source.
    TriviaOnly,
}

impl SyntaxMode {
    /// Every mode, in the order their spellings are listed.
    pub const ALL: [SyntaxMode; 6] = [
        SyntaxMode::Off,
        SyntaxMode::SideTable,
        SyntaxMode::Tree,
        SyntaxMode::CompactSideTable,
        SyntaxMode::CompactTree,
        SyntaxMode::TriviaOnly,
    ];

    /// The mode's command-line spelling.
    pub fn name(self) -> &'static str {
        match self {
            SyntaxMode::Off => "off",
            SyntaxMode::SideTable => "side-table",
            SyntaxMode::Tree => "tree",
            SyntaxMode::CompactSideTable => "side-table-compact",
            SyntaxMode::CompactTree => "tree-compact",
            SyntaxMode::TriviaOnly => "trivia-only",
        }
    }

    /// Whether the parser must record its productions for this mode.
    pub fn records_nodes(self) -> bool {
        matches!(self, SyntaxMode::Tree | SyntaxMode::CompactTree)
    }
}

impl std::str::FromStr for SyntaxMode {
    type Err = ();

    /// Parse a command-line spelling; anything else is rejected.
    fn from_str(spelling: &str) -> Result<Self, ()> {
        SyntaxMode::ALL
            .into_iter()
            .find(|mode| mode.name() == spelling)
            .ok_or(())
    }
}

/// The lossless structure a parse retained beside its AST.
///
/// It never participates in AST equality: two ASTs that differ only in
/// layout or comments stay equal.
#[derive(Debug, Clone, Default)]
pub enum RetainedSyntax {
    #[default]
    None,
    SideTable(Arc<TriviaTable>),
    Tree(Arc<SyntaxTree>),
    CompactSideTable(Arc<CompactTriviaTable>),
    CompactTree(Arc<CompactSyntaxTree>),
    TriviaOnly(Arc<TriviaOnlyTable>),
}

impl PartialEq for RetainedSyntax {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RetainedSyntax {}

impl RetainedSyntax {
    /// Build the structure `mode` names. It is `None` when the structure
    /// cannot be built faithfully: `tokens` were not lexed from `source`,
    /// there are too many tokens to index, or the parser's records overlap
    /// instead of nesting. A failed build retains nothing rather than a
    /// structure that would not write back.
    pub(crate) fn build(
        mode: SyntaxMode,
        source: &str,
        shared_source: Option<&Arc<String>>,
        file_id: FileId,
        tokens: &[Token],
        records: &[NodeRecord],
    ) -> Self {
        let shared = || {
            shared_source
                .cloned()
                .unwrap_or_else(|| Arc::new(source.to_owned()))
        };
        let built = match mode {
            SyntaxMode::Off => return Self::None,
            SyntaxMode::SideTable => {
                TriviaTable::build(source, file_id, tokens).map(|t| Self::SideTable(Arc::new(t)))
            }
            SyntaxMode::Tree => {
                SyntaxTree::build(source, file_id, tokens, records).map(|t| Self::Tree(Arc::new(t)))
            }
            SyntaxMode::CompactSideTable => CompactTriviaTable::build(shared(), file_id, tokens)
                .map(|t| Self::CompactSideTable(Arc::new(t))),
            SyntaxMode::CompactTree => CompactSyntaxTree::build(shared(), file_id, tokens, records)
                .map(|t| Self::CompactTree(Arc::new(t))),
            SyntaxMode::TriviaOnly => TriviaOnlyTable::build(shared(), file_id, tokens)
                .map(|t| Self::TriviaOnly(Arc::new(t))),
        };
        built.unwrap_or(Self::None)
    }

    /// The wide-layout tree, when this parse built one.
    pub fn tree(&self) -> Option<&SyntaxTree> {
        match self {
            Self::Tree(tree) => Some(tree),
            _ => None,
        }
    }

    /// Write the retained structure back out as source text, or `None` when
    /// nothing was retained.
    pub fn to_text(&self) -> Option<String> {
        let mut out = String::new();
        match self {
            Self::None => return None,
            Self::SideTable(table) => table.write_text(&mut out),
            Self::Tree(tree) => tree.write_text(&mut out),
            Self::CompactSideTable(table) => table.write_text(&mut out),
            Self::CompactTree(tree) => tree.write_text(&mut out),
            Self::TriviaOnly(table) => table.write_text(&mut out),
        }
        Some(out)
    }

    /// Records the parser emitted that overlapped a sibling instead of
    /// nesting and were widened to cover it.
    pub fn widened_records(&self) -> u32 {
        match self {
            Self::Tree(tree) => tree.widened_records,
            Self::CompactTree(tree) => tree.widened_records,
            _ => 0,
        }
    }

    /// Every heap byte the retained structure keeps alive: its shared
    /// allocation (the reference counts and the structure itself) plus the
    /// structure's own buffers. A compact structure shares the caller's
    /// source text, which is charged where that text is owned.
    pub fn retained_charge(&self) -> u64 {
        const ARC_COUNTS: usize = 2 * std::mem::size_of::<usize>();
        let allocation = match self {
            Self::None => return 0,
            Self::SideTable(_) => std::mem::size_of::<TriviaTable>(),
            Self::Tree(_) => std::mem::size_of::<SyntaxTree>(),
            Self::CompactSideTable(_) => std::mem::size_of::<CompactTriviaTable>(),
            Self::CompactTree(_) => std::mem::size_of::<CompactSyntaxTree>(),
            Self::TriviaOnly(_) => std::mem::size_of::<TriviaOnlyTable>(),
        };
        (ARC_COUNTS + allocation + self.work().retained_bytes) as u64
    }

    /// Element and byte counts for the retained structure.
    pub fn work(&self) -> SyntaxTreeWork {
        match self {
            Self::None => SyntaxTreeWork::default(),
            Self::SideTable(table) => table.work(),
            Self::Tree(tree) => tree.work(),
            Self::CompactSideTable(table) => table.work(),
            Self::CompactTree(tree) => tree.work(),
            Self::TriviaOnly(table) => table.work(),
        }
    }
}

/// Element and byte counts for one retained lossless structure.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyntaxTreeWork {
    pub nodes: usize,
    pub tokens: usize,
    pub trivia: usize,
    pub retained_bytes: usize,
}

fn vec_bytes<T>(values: &Vec<T>) -> usize {
    values.capacity() * std::mem::size_of::<T>()
}

/// Typical source has about one trivia piece per two tokens (1.14M pieces
/// for 2.24M tokens across the repository).
fn trivia_capacity(tokens: usize) -> usize {
    tokens / 2 + 1
}

/// Whether every token (and the end-of-file token) has an index that fits
/// beside the node/token tag bit of a packed [`Element`].
fn indexable(token_count: usize) -> bool {
    token_count < TOKEN_BIT as usize - 1
}

/// Return an over-reservation larger than a quarter of what is used.
fn trim<T>(values: &mut Vec<T>) {
    if values.capacity() > values.len() + values.len() / 4 {
        values.shrink_to_fit();
    }
}

/// One child of a node: either a node or a token, packed into a `u32`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Element(u32);

const TOKEN_BIT: u32 = 1 << 31;

impl Element {
    fn node(index: u32) -> Self {
        Element(index)
    }
    fn token(index: u32) -> Self {
        Element(index | TOKEN_BIT)
    }
    fn as_token(self) -> Option<u32> {
        (self.0 & TOKEN_BIT != 0).then_some(self.0 & !TOKEN_BIT)
    }
}

/// Fold post-order records over `token_count` tokens into nodes. Children of
/// a record were all completed before it, so they are the topmost stack
/// entries whose ranges start at or after the record's start. Zero-width
/// records own no bytes and are dropped. `node` receives each node's kind
/// and the index of its first element, after `element` has received all of
/// its children; nodes are numbered in that order and the root is last.
/// Returns how many records had to be widened to cover a child that ended
/// past them, or `None` when two sibling records overlap: no nesting can
/// give every token exactly one parent then, so the fold fails closed.
fn fold_records(
    records: &[NodeRecord],
    token_count: u32,
    mut element: impl FnMut(Element),
    mut node: impl FnMut(SyntaxKind, u32),
) -> Option<u32> {
    let mut widened = 0;
    let mut emitted = 0u32;
    let mut nodes = 0u32;
    let mut stack: Vec<(u32, u32, u32)> = Vec::with_capacity(64);
    let mut children: Vec<(u32, u32, u32)> = Vec::with_capacity(16);
    let root = NodeRecord {
        kind: SyntaxKind::Root,
        start: 0,
        end: token_count,
    };
    for record in records.iter().chain(std::iter::once(&root)) {
        let (start, mut end) = (record.start, record.end.min(token_count));
        if start >= end && record.kind != SyntaxKind::Root {
            continue;
        }
        children.clear();
        while let Some(&top) = stack.last() {
            if top.0 < start {
                break;
            }
            stack.pop();
            if top.1 > end {
                end = top.1;
                widened += 1;
            }
            children.push(top);
        }
        children.reverse();
        let first = emitted;
        let mut cursor = start;
        for &(child_start, child_end, child_node) in &children {
            if child_start < cursor {
                return None;
            }
            for token in cursor..child_start {
                element(Element::token(token));
            }
            element(Element::node(child_node));
            emitted += child_start - cursor + 1;
            cursor = child_end;
        }
        for token in cursor..end {
            element(Element::token(token));
        }
        emitted += end - cursor;
        node(record.kind, first);
        stack.push((start, end, nodes));
        nodes += 1;
    }
    Some(widened)
}

/// Walk the elements under `root` in source order with an explicit stack: a
/// left-deep operator chain nests one node per operator, so recursion depth
/// would grow with expression length rather than with the parser's nesting
/// bound.
fn walk_tokens(
    root: u32,
    children: impl Fn(u32) -> std::ops::Range<usize>,
    elements: &[Element],
    mut token: impl FnMut(u32),
) {
    let mut stack = vec![children(root)];
    while let Some(range) = stack.last_mut() {
        let Some(index) = range.next() else {
            stack.pop();
            continue;
        };
        let element = elements[index];
        match element.as_token() {
            Some(index) => token(index),
            None => {
                let next = children(element.0);
                stack.push(next);
            }
        }
    }
}

// --- Wide layout ---------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodeData {
    kind: SyntaxKind,
    first_element: u32,
    element_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TokenData {
    kind: TokenKind,
    start: u32,
    end: u32,
    first_trivia: u32,
    trivia_count: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TriviaData {
    kind: TriviaKind,
    start: u32,
    end: u32,
}

/// Every token of one source file with its classified leading trivia, in
/// source order, in the wide layout: a private copy of the text, and each
/// token's full kind and both ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriviaTable {
    text: Box<str>,
    tokens: Vec<TokenData>,
    trivia: Vec<TriviaData>,
}

/// A lossless syntax tree for one source file, in the wide layout.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxTree {
    table: TriviaTable,
    nodes: Vec<NodeData>,
    elements: Vec<Element>,
    widened_records: u32,
}

/// A borrowed child of a [`SyntaxNode`].
#[derive(Debug, Clone, Copy)]
pub enum SyntaxElement<'t> {
    Node(SyntaxNode<'t>),
    Token(SyntaxToken<'t>),
}

impl TriviaTable {
    /// Give every token its leading trivia by walking the lexer's lossless
    /// fragment partition of `source` once. Fragments omit the EOF token; it
    /// is appended last and owns any trailing trivia.
    pub(crate) fn build(source: &str, file_id: FileId, tokens: &[Token]) -> Option<Self> {
        if !indexable(tokens.len()) {
            return None;
        }
        let fragments = rue_lexer::lossless_fragments(source, tokens, file_id)?;
        let mut table = TriviaTable {
            text: source.into(),
            tokens: Vec::with_capacity(tokens.len().max(1)),
            trivia: Vec::with_capacity(trivia_capacity(tokens.len())),
        };
        let mut pending = 0u32;
        for fragment in fragments {
            match fragment {
                LexedFragment::Gap { span, text } => {
                    pending += classify_trivia(span.start, text, |kind, start, end| {
                        table.trivia.push(TriviaData { kind, start, end })
                    });
                }
                LexedFragment::Token { kind, span, .. } => {
                    table.push_token(kind, span.start, span.end, pending);
                    pending = 0;
                }
            }
        }
        let end = source.len() as u32;
        table.push_token(TokenKind::Eof, end, end, pending);
        trim(&mut table.trivia);
        Some(table)
    }

    fn push_token(&mut self, kind: TokenKind, start: u32, end: u32, trivia_count: u32) {
        let first_trivia = self.trivia.len() as u32 - trivia_count;
        self.tokens.push(TokenData {
            kind,
            start,
            end,
            first_trivia,
            trivia_count,
        });
    }

    fn token(&self, index: u32) -> SyntaxToken<'_> {
        SyntaxToken { table: self, index }
    }

    /// Write the table back out as source text, token by token.
    pub fn write_text(&self, out: &mut String) {
        out.reserve(self.text.len());
        for index in 0..self.tokens.len() as u32 {
            self.token(index).write_text(out);
        }
    }

    /// Element and byte counts for this table.
    pub fn work(&self) -> SyntaxTreeWork {
        SyntaxTreeWork {
            nodes: 0,
            tokens: self.tokens.len(),
            trivia: self.trivia.len(),
            retained_bytes: self.text.len() + vec_bytes(&self.tokens) + vec_bytes(&self.trivia),
        }
    }
}

impl SyntaxTree {
    /// Build the tree from the parser's post-order records, the token stream
    /// the parser consumed, and the source those tokens were lexed from.
    pub(crate) fn build(
        source: &str,
        file_id: FileId,
        tokens: &[Token],
        records: &[NodeRecord],
    ) -> Option<Self> {
        let table = TriviaTable::build(source, file_id, tokens)?;
        let token_count = table.tokens.len() as u32;
        let mut nodes = Vec::with_capacity(records.len() + 1);
        let mut elements = Vec::with_capacity(records.len() + table.tokens.len() + 1);
        let widened_records = fold_records(
            records,
            token_count,
            |element| elements.push(element),
            |kind, first_element| nodes.push((kind, first_element)),
        )?;
        let total = elements.len() as u32;
        let nodes = nodes
            .iter()
            .enumerate()
            .map(|(index, &(kind, first_element))| {
                let next = nodes.get(index + 1).map_or(total, |&(_, first)| first);
                NodeData {
                    kind,
                    first_element,
                    element_count: next - first_element,
                }
            })
            .collect();
        Some(SyntaxTree {
            table,
            nodes,
            elements,
            widened_records,
        })
    }

    /// The root node, which covers the whole file.
    pub fn root(&self) -> SyntaxNode<'_> {
        SyntaxNode {
            tree: self,
            index: self.nodes.len() as u32 - 1,
        }
    }

    fn children_range(&self, node: u32) -> std::ops::Range<usize> {
        let data = self.nodes[node as usize];
        data.first_element as usize..(data.first_element + data.element_count) as usize
    }

    /// Write the tree back out as source text by walking it from the root.
    pub fn write_text(&self, out: &mut String) {
        out.reserve(self.table.text.len());
        walk_tokens(
            self.nodes.len() as u32 - 1,
            |node| self.children_range(node),
            &self.elements,
            |token| self.table.token(token).write_text(out),
        );
    }

    /// The tree written back out as a new string.
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        self.write_text(&mut out);
        out
    }

    /// Element and byte counts for this tree.
    pub fn work(&self) -> SyntaxTreeWork {
        let table = self.table.work();
        SyntaxTreeWork {
            nodes: self.nodes.len(),
            retained_bytes: table.retained_bytes
                + vec_bytes(&self.nodes)
                + vec_bytes(&self.elements),
            ..table
        }
    }

    /// How many parser records had to be widened because they overlapped a
    /// sibling rather than nesting.
    pub fn widened_records(&self) -> u32 {
        self.widened_records
    }
}

/// A node borrowed from a [`SyntaxTree`].
#[derive(Debug, Clone, Copy)]
pub struct SyntaxNode<'t> {
    tree: &'t SyntaxTree,
    index: u32,
}

impl<'t> SyntaxNode<'t> {
    pub fn kind(self) -> SyntaxKind {
        self.tree.nodes[self.index as usize].kind
    }

    pub fn children(self) -> impl Iterator<Item = SyntaxElement<'t>> {
        let tree = self.tree;
        tree.elements[tree.children_range(self.index)]
            .iter()
            .map(move |&element| match element.as_token() {
                Some(index) => SyntaxElement::Token(tree.table.token(index)),
                None => SyntaxElement::Node(SyntaxNode {
                    tree,
                    index: element.0,
                }),
            })
    }
}

/// A token borrowed from a [`SyntaxTree`] or [`TriviaTable`], with its
/// leading trivia.
#[derive(Debug, Clone, Copy)]
pub struct SyntaxToken<'t> {
    table: &'t TriviaTable,
    index: u32,
}

impl<'t> SyntaxToken<'t> {
    fn data(self) -> TokenData {
        self.table.tokens[self.index as usize]
    }

    pub fn kind(self) -> TokenKind {
        self.data().kind
    }

    pub fn text(self) -> &'t str {
        let data = self.data();
        &self.table.text[data.start as usize..data.end as usize]
    }

    pub fn leading_trivia(self) -> impl Iterator<Item = (TriviaKind, &'t str)> {
        let data = self.data();
        let table = self.table;
        let range = data.first_trivia as usize..(data.first_trivia + data.trivia_count) as usize;
        table.trivia[range].iter().map(move |piece| {
            (
                piece.kind,
                &table.text[piece.start as usize..piece.end as usize],
            )
        })
    }

    fn write_text(self, out: &mut String) {
        for (_, text) in self.leading_trivia() {
            out.push_str(text);
        }
        out.push_str(self.text());
    }
}

// --- Compact layout ------------------------------------------------------

/// Every token of one source file with its classified leading trivia, in the
/// compact layout: the caller's shared source text, and per token only its
/// start, its first trivia piece, and a one-byte kind tag. A token ends where
/// the next token's leading trivia (or the next token) begins; a trivia piece
/// ends where the next piece, or its token, begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactTriviaTable {
    text: Arc<String>,
    token_start: Vec<u32>,
    token_tag: Vec<u8>,
    /// One entry per token plus a final sentinel, so token `i` owns pieces
    /// `first_trivia[i]..first_trivia[i + 1]`.
    first_trivia: Vec<u32>,
    trivia_start: Vec<u32>,
    trivia_kind: Vec<TriviaKind>,
}

/// A lossless syntax tree for one source file, in the compact layout. Node
/// `i` owns elements `node_first[i]..node_first[i + 1]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactSyntaxTree {
    table: CompactTriviaTable,
    node_kind: Vec<SyntaxKind>,
    node_first: Vec<u32>,
    elements: Vec<Element>,
    widened_records: u32,
}

impl CompactTriviaTable {
    pub(crate) fn build(text: Arc<String>, file_id: FileId, tokens: &[Token]) -> Option<Self> {
        if !indexable(tokens.len()) {
            return None;
        }
        let token_count = tokens.len().max(1);
        let mut table = CompactTriviaTable {
            token_start: Vec::with_capacity(token_count),
            token_tag: Vec::with_capacity(token_count),
            first_trivia: Vec::with_capacity(token_count + 1),
            trivia_start: Vec::with_capacity(trivia_capacity(tokens.len())),
            trivia_kind: Vec::with_capacity(trivia_capacity(tokens.len())),
            text: Arc::clone(&text),
        };
        let fragments = rue_lexer::lossless_fragments(&text, tokens, file_id)?;
        let mut first = 0u32;
        for fragment in fragments {
            match fragment {
                LexedFragment::Gap { span, text } => {
                    classify_trivia(span.start, text, |kind, start, _| {
                        table.trivia_start.push(start);
                        table.trivia_kind.push(kind);
                    });
                }
                LexedFragment::Token { kind, span, .. } => {
                    table.token_start.push(span.start);
                    table.token_tag.push(kind.tag());
                    table.first_trivia.push(first);
                    first = table.trivia_start.len() as u32;
                }
            }
        }
        table.token_start.push(text.len() as u32);
        table.token_tag.push(TokenKind::Eof.tag());
        table.first_trivia.push(first);
        table.first_trivia.push(table.trivia_start.len() as u32);
        trim(&mut table.trivia_start);
        trim(&mut table.trivia_kind);
        Some(table)
    }

    fn token_count(&self) -> usize {
        self.token_start.len()
    }

    /// Token `index`'s spelling, preceded by its leading trivia.
    fn write_token(&self, index: usize, out: &mut String) {
        let start = self.token_start[index] as usize;
        let pieces = self.first_trivia[index] as usize..self.first_trivia[index + 1] as usize;
        let piece_end = |piece: usize| {
            if piece + 1 < pieces.end {
                self.trivia_start[piece + 1] as usize
            } else {
                start
            }
        };
        for piece in pieces.clone() {
            out.push_str(&self.text[self.trivia_start[piece] as usize..piece_end(piece)]);
        }
        let end = match self.token_start.get(index + 1) {
            None => self.text.len(),
            Some(&next) => {
                let next_pieces = self.first_trivia[index + 1]..self.first_trivia[index + 2];
                if next_pieces.is_empty() {
                    next as usize
                } else {
                    self.trivia_start[next_pieces.start as usize] as usize
                }
            }
        };
        out.push_str(&self.text[start..end]);
    }

    /// Write the table back out as source text, token by token.
    pub fn write_text(&self, out: &mut String) {
        out.reserve(self.text.len());
        for index in 0..self.token_count() {
            self.write_token(index, out);
        }
    }

    /// Element and byte counts for this table. The shared text is not
    /// counted: it is owned and charged by the source snapshot.
    pub fn work(&self) -> SyntaxTreeWork {
        SyntaxTreeWork {
            nodes: 0,
            tokens: self.token_count(),
            trivia: self.trivia_start.len(),
            retained_bytes: vec_bytes(&self.token_start)
                + vec_bytes(&self.token_tag)
                + vec_bytes(&self.first_trivia)
                + vec_bytes(&self.trivia_start)
                + vec_bytes(&self.trivia_kind),
        }
    }
}

impl CompactSyntaxTree {
    pub(crate) fn build(
        text: Arc<String>,
        file_id: FileId,
        tokens: &[Token],
        records: &[NodeRecord],
    ) -> Option<Self> {
        let table = CompactTriviaTable::build(text, file_id, tokens)?;
        let token_count = table.token_count() as u32;
        let mut node_kind = Vec::with_capacity(records.len() + 1);
        let mut node_first = Vec::with_capacity(records.len() + 2);
        let mut elements = Vec::with_capacity(records.len() + table.token_count() + 1);
        let widened_records = fold_records(
            records,
            token_count,
            |element| elements.push(element),
            |kind, first| {
                node_kind.push(kind);
                node_first.push(first);
            },
        )?;
        node_first.push(elements.len() as u32);
        Some(CompactSyntaxTree {
            table,
            node_kind,
            node_first,
            elements,
            widened_records,
        })
    }

    /// Write the tree back out as source text by walking it from the root.
    pub fn write_text(&self, out: &mut String) {
        out.reserve(self.table.text.len());
        walk_tokens(
            self.node_kind.len() as u32 - 1,
            |node| {
                self.node_first[node as usize] as usize..self.node_first[node as usize + 1] as usize
            },
            &self.elements,
            |token| self.table.write_token(token as usize, out),
        );
    }

    /// Element and byte counts for this tree.
    pub fn work(&self) -> SyntaxTreeWork {
        let table = self.table.work();
        SyntaxTreeWork {
            nodes: self.node_kind.len(),
            retained_bytes: table.retained_bytes
                + vec_bytes(&self.node_kind)
                + vec_bytes(&self.node_first)
                + vec_bytes(&self.elements),
            ..table
        }
    }
}

// --- Trivia only -----------------------------------------------------------

/// Only the trivia of one source file, keyed by token position: each gap
/// records the index of the token it precedes and its classified pieces. No
/// token or node is retained; a consumer that needs them re-lexes (and
/// re-parses) the shared source on demand. This is the narrowest form of
/// ADR-0099's fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriviaOnlyTable {
    text: Arc<String>,
    /// Index of the token each gap precedes; the end-of-file token's index
    /// for trailing trivia.
    gap_token: Vec<u32>,
    /// One entry per gap plus a final sentinel, so gap `g` owns pieces
    /// `gap_first_piece[g]..gap_first_piece[g + 1]`.
    gap_first_piece: Vec<u32>,
    piece_start: Vec<u32>,
    piece_kind: Vec<TriviaKind>,
}

impl TriviaOnlyTable {
    pub(crate) fn build(text: Arc<String>, file_id: FileId, tokens: &[Token]) -> Option<Self> {
        if !indexable(tokens.len()) {
            return None;
        }
        let gaps = trivia_capacity(tokens.len());
        let mut table = TriviaOnlyTable {
            gap_token: Vec::with_capacity(gaps),
            gap_first_piece: Vec::with_capacity(gaps + 1),
            piece_start: Vec::with_capacity(gaps),
            piece_kind: Vec::with_capacity(gaps),
            text: Arc::clone(&text),
        };
        let fragments = rue_lexer::lossless_fragments(&text, tokens, file_id)?;
        let mut token = 0u32;
        for fragment in fragments {
            match fragment {
                LexedFragment::Gap { span, text } => {
                    table.gap_token.push(token);
                    table.gap_first_piece.push(table.piece_start.len() as u32);
                    classify_trivia(span.start, text, |kind, start, _| {
                        table.piece_start.push(start);
                        table.piece_kind.push(kind);
                    });
                }
                LexedFragment::Token { .. } => token += 1,
            }
        }
        table.gap_first_piece.push(table.piece_start.len() as u32);
        trim(&mut table.gap_token);
        trim(&mut table.gap_first_piece);
        trim(&mut table.piece_start);
        trim(&mut table.piece_kind);
        Some(table)
    }

    /// Write the source back out from the table and a fresh lex of the
    /// shared text: tokens come from the lex, every gap from the table.
    pub fn write_text(&self, out: &mut String) {
        let (tokens, _, _) =
            rue_lexer::Lexer::new(&self.text).tokenize_recovered_preserving_interner();
        let token_start = |index: u32| {
            tokens
                .get(index as usize)
                .filter(|token| token.kind != TokenKind::Eof)
                .map_or(self.text.len(), |token| token.span.start as usize)
        };
        let token_text = |index: u32| {
            let token = &tokens[index as usize];
            &self.text[token.span.start as usize..token.span.end as usize]
        };
        let real_tokens = tokens
            .iter()
            .filter(|token| token.kind != TokenKind::Eof)
            .count() as u32;
        out.reserve(self.text.len());
        let mut next_token = 0u32;
        for gap in 0..self.gap_token.len() {
            let before = self.gap_token[gap];
            while next_token < before {
                out.push_str(token_text(next_token));
                next_token += 1;
            }
            let pieces = self.gap_first_piece[gap] as usize..self.gap_first_piece[gap + 1] as usize;
            for piece in pieces.clone() {
                let end = if piece + 1 < pieces.end {
                    self.piece_start[piece + 1] as usize
                } else {
                    token_start(before)
                };
                out.push_str(&self.text[self.piece_start[piece] as usize..end]);
            }
        }
        while next_token < real_tokens {
            out.push_str(token_text(next_token));
            next_token += 1;
        }
    }

    /// Element and byte counts for this table. The shared text is not
    /// counted: it is owned and charged by the source snapshot.
    pub fn work(&self) -> SyntaxTreeWork {
        SyntaxTreeWork {
            nodes: 0,
            tokens: 0,
            trivia: self.piece_start.len(),
            retained_bytes: vec_bytes(&self.gap_token)
                + vec_bytes(&self.gap_first_piece)
                + vec_bytes(&self.piece_start)
                + vec_bytes(&self.piece_kind),
        }
    }
}

/// Split one inter-token gap into classified trivia pieces, handing each to
/// `push` as `(kind, start, end)`, and return how many there were.
fn classify_trivia(base: u32, text: &str, mut push: impl FnMut(TriviaKind, u32, u32)) -> u32 {
    let bytes = text.as_bytes();
    let mut count = 0;
    let mut i = 0;
    while i < bytes.len() {
        let start = i;
        let kind = match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' => {
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
                    i += 1;
                }
                TriviaKind::Whitespace
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && !matches!(bytes[i], b'\n' | b'\r') {
                    i += 1;
                }
                TriviaKind::LineComment
            }
            0xEF if text[i..].starts_with('\u{feff}') => {
                i += '\u{feff}'.len_utf8();
                TriviaKind::Bom
            }
            _ => {
                // Merge a run of unclassifiable characters, stopping at the
                // next character that begins whitespace or a comment.
                i += utf8_len(bytes[i]);
                while i < bytes.len()
                    && !matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r')
                    && !(bytes[i] == b'/' && bytes.get(i + 1) == Some(&b'/'))
                {
                    i += utf8_len(bytes[i]);
                }
                TriviaKind::Unrecognized
            }
        };
        push(kind, base + start as u32, base + i as u32);
        count += 1;
    }
    count
}

fn utf8_len(lead: u8) -> usize {
    match lead {
        0x00..=0x7F => 1,
        0xC0..=0xDF => 2,
        0xE0..=0xEF => 3,
        _ => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Parser;
    use rue_lexer::Lexer;
    use std::path::{Path, PathBuf};

    struct Parsed {
        syntax: RetainedSyntax,
        parsed_cleanly: bool,
    }

    /// Lex with the recovering lexer and parse exactly as the compiler's
    /// parse kernel does, retaining the structure `mode` names.
    fn parse(source: &str, mode: SyntaxMode) -> Option<Parsed> {
        let lexer = Lexer::with_file_id(source, FileId::new(1));
        let (tokens, interner, lex_errors) = lexer.tokenize_recovered_preserving_interner();
        let (ast, _, _, parse_errors) =
            Parser::new(tokens, interner).parse_recovered_with_syntax(source, None, mode);
        Some(Parsed {
            syntax: ast?.syntax,
            parsed_cleanly: lex_errors.is_empty() && parse_errors.is_empty(),
        })
    }

    fn tree(source: &str) -> SyntaxTree {
        match parse(source, SyntaxMode::Tree).expect("parses").syntax {
            RetainedSyntax::Tree(tree) => (*tree).clone(),
            other => panic!("expected a tree, got {other:?}"),
        }
    }

    /// The structures other than the wide tree, each of which must also
    /// write back to the original bytes.
    const OTHER_MODES: [SyntaxMode; 4] = [
        SyntaxMode::SideTable,
        SyntaxMode::CompactSideTable,
        SyntaxMode::CompactTree,
        SyntaxMode::TriviaOnly,
    ];

    fn assert_other_modes_round_trip(name: &str, source: &str) {
        for mode in OTHER_MODES {
            let syntax = parse(source, mode).expect("parses").syntax;
            assert!(
                syntax.to_text().as_deref() == Some(source),
                "{name}: {} does not write back to the original bytes",
                mode.name()
            );
            if mode == SyntaxMode::CompactTree {
                assert_eq!(syntax.widened_records(), tree(source).widened_records());
            }
        }
    }

    fn assert_round_trips(source: &str) {
        let tree = tree(source);
        assert_eq!(tree.to_text(), source);
        assert_eq!(tree.widened_records(), 0, "{source:?}");
        assert_other_modes_round_trip(&format!("{source:?}"), source);
    }

    fn kinds(node: SyntaxNode<'_>, out: &mut Vec<SyntaxKind>) {
        out.push(node.kind());
        for child in node.children() {
            if let SyntaxElement::Node(child) = child {
                kinds(child, out);
            }
        }
    }

    fn tokens_in_order(node: SyntaxNode<'_>, out: &mut Vec<u32>) {
        for child in node.children() {
            match child {
                SyntaxElement::Node(child) => tokens_in_order(child, out),
                SyntaxElement::Token(token) => out.push(token.index),
            }
        }
    }

    #[test]
    fn trivia_layout_and_edge_sources_round_trip() {
        for source in [
            "",
            "   \n\t",
            "// only a comment",
            "\u{feff}fn main() {}\n",
            "fn main() -> i32 {\r\n    // c\r\n    1 + 2 // trailing\r\n}\r\n// eof",
            "/// doc\nfn f(x: i32,) -> i32 { x }\n\n\n",
            "fn main() { let x = if a {} else { b }; while c { d } }",
        ] {
            assert_round_trips(source);
        }
    }

    #[test]
    fn malformed_sources_still_round_trip() {
        // Lexer recovery leaves unclassifiable text in a gap; parser
        // recovery covers a broken item or statement with an error node.
        for source in [
            "fn main() { let x = $; }",
            "fn broken( -> i32 { 0 }\nfn kept() {}",
            "fn main() -> i32 { let before = 1; before + ; let after = 2; after }",
            "struct S { fn f() {} late: i32 }",
            "fn f() { é }",
        ] {
            let tree = tree(source);
            assert_eq!(tree.to_text(), source);
            assert_other_modes_round_trip(source, source);
        }
    }

    #[test]
    fn every_token_belongs_to_exactly_one_node_in_source_order() {
        let source = "@allow(unused_variable) pub fn f(borrow xs: [i32], n: i32) -> i32 {\n\
                      let mut total = 0; for x in xs { total += x * n; }\n\
                      match total { 0 => 1, v => v.abs() } }\n\
                      struct P { x: i32, fn get(borrow self) -> i32 { self.x } }\n";
        let tree = tree(source);
        let mut seen = Vec::new();
        tokens_in_order(tree.root(), &mut seen);
        let expected: Vec<u32> = (0..tree.table.tokens.len() as u32).collect();
        assert_eq!(seen, expected);
    }

    #[test]
    fn nodes_follow_the_grammar_productions() {
        let tree = tree("fn f(a: i32) -> i32 { let b = -a + 2 * a.g()[0]; b }");
        let mut found = Vec::new();
        kinds(tree.root(), &mut found);
        use SyntaxKind::*;
        assert_eq!(
            found,
            [
                Root, Function, Param, Type, Type, Block, Let, LetPattern, Binary, Unary, Path,
                Binary, Literal, Index, MethodCall, Path, ArgList, Literal, Path,
            ]
        );
    }

    #[test]
    fn reclaimed_condition_body_becomes_one_block() {
        let tree = tree("fn f() { if ready { x } while done {} }");
        let mut found = Vec::new();
        kinds(tree.root(), &mut found);
        use SyntaxKind::*;
        assert_eq!(
            found,
            [
                Root, Function, Block, If, Path, Block, Path, While, Path, Block
            ]
        );
        assert_eq!(tree.widened_records(), 0);
    }

    #[test]
    fn reclaimed_heads_keep_their_expression_kind() {
        use SyntaxKind::*;
        for (source, expected) in [
            (
                "fn f() { if x.y { z } }",
                vec![Root, Function, Block, If, FieldAccess, Path, Block, Path],
            ),
            (
                "fn f() { for i in m.f(a) {} }",
                vec![
                    Root, Function, Block, For, LetPattern, MethodCall, Path, ArgList, Path, Block,
                ],
            ),
            (
                "fn f() { match g() {} }",
                vec![Root, Function, Block, Match, Call, ArgList],
            ),
        ] {
            let tree = tree(source);
            let mut found = Vec::new();
            kinds(tree.root(), &mut found);
            assert_eq!(found, expected, "{source}");
            assert_eq!(tree.to_text(), source);
        }
    }

    /// A shorthand brace group with a trailing comma is also reclaimed as a
    /// body, so the reshaping must locate the brace rather than assume the
    /// group's length.
    #[test]
    fn reclaimed_body_with_a_trailing_comma_round_trips() {
        use SyntaxKind::*;
        for (source, head) in [
            ("fn f() { if S { x, } }", If),
            ("fn f() { while a < S { x, } }", While),
            ("fn f() { for i in m.f() { x, } }", For),
        ] {
            let parsed = parse(source, SyntaxMode::Tree).expect("parses");
            assert!(parsed.parsed_cleanly, "{source}");
            let tree = parsed.syntax.tree().expect("tree").clone();
            assert_eq!(tree.to_text(), source);
            assert_eq!(tree.widened_records(), 0, "{source}");
            let mut found = Vec::new();
            kinds(tree.root(), &mut found);
            assert!(found.contains(&head), "{source}: {found:?}");
            assert!(found.ends_with(&[Block, Path]), "{source}: {found:?}");
        }
    }

    /// Sibling records that overlap cannot give every token one parent, so
    /// the fold fails closed instead of emitting a token twice.
    #[test]
    fn overlapping_sibling_records_fail_closed() {
        let record = |start, end| NodeRecord {
            kind: SyntaxKind::Path,
            start,
            end,
        };
        let fold = |records: &[NodeRecord]| fold_records(records, 6, |_| {}, |_, _| {});
        // Nested and adjacent records fold.
        assert_eq!(fold(&[record(0, 2), record(2, 4), record(0, 4)]), Some(0));
        // A child that ends past its parent widens the parent.
        assert_eq!(fold(&[record(1, 4), record(0, 3)]), Some(1));
        // Siblings [0, 3) and [2, 5) under one parent overlap.
        let overlapping = [record(0, 3), record(2, 5), record(0, 6)];
        assert_eq!(fold(&overlapping), None);

        let source = "fn f() {}";
        let (tokens, _) = Lexer::new(source).tokenize().unwrap();
        for mode in [SyntaxMode::Tree, SyntaxMode::CompactTree] {
            let built =
                RetainedSyntax::build(mode, source, None, FileId::DEFAULT, &tokens, &overlapping);
            assert!(matches!(built, RetainedSyntax::None), "{mode:?}");
        }
    }

    /// The token stream plus the appended end-of-file token must leave the
    /// packed element's tag bit free.
    #[test]
    fn token_index_guard_keeps_the_tag_bit_free() {
        let limit = TOKEN_BIT as usize - 1;
        assert!(indexable(0));
        assert!(indexable(limit - 1));
        assert!(!indexable(limit));
        assert!(!indexable(usize::MAX));
        // The largest accepted stream's end-of-file token still packs as a
        // token, not a node.
        let eof_index = (limit - 1) as u32;
        assert_eq!(Element::token(eof_index).as_token(), Some(eof_index));
    }

    #[test]
    fn trivia_only_retains_no_tokens() {
        let source = "// head\nfn f() {\n    1 // one\n}\n";
        let parsed = parse(source, SyntaxMode::TriviaOnly).expect("parses");
        let work = parsed.syntax.work();
        assert_eq!((work.nodes, work.tokens), (0, 0));
        assert!(work.trivia > 0);
        assert_eq!(parsed.syntax.to_text().as_deref(), Some(source));
    }

    #[test]
    fn token_layer_is_the_lexers_lossless_partition() {
        let source = "fn main() -> i32 {\n    // c\n    1 + 2\n}\n";
        let (view, _) = Lexer::new(source).tokenize_lossless().unwrap();
        let tree = tree(source);
        let mut fragments = Vec::new();
        for index in 0..tree.table.tokens.len() as u32 {
            let token = tree.table.token(index);
            let gap: String = token.leading_trivia().map(|(_, text)| text).collect();
            if !gap.is_empty() {
                fragments.push((false, gap));
            }
            if token.kind() != TokenKind::Eof {
                fragments.push((true, token.text().to_owned()));
            }
        }
        let lexer_fragments: Vec<_> = view
            .fragments()
            .map(|fragment| (fragment.is_token(), fragment.text().to_owned()))
            .collect();
        assert_eq!(fragments, lexer_fragments);
    }

    #[test]
    fn trivia_is_classified() {
        let tree = tree("\u{feff}  // note\nfn f() {}");
        let first = tree.table.token(0);
        let pieces: Vec<_> = first.leading_trivia().collect();
        assert_eq!(
            pieces,
            [
                (TriviaKind::Bom, "\u{feff}"),
                (TriviaKind::Whitespace, "  "),
                (TriviaKind::LineComment, "// note"),
                (TriviaKind::Whitespace, "\n"),
            ]
        );
    }

    /// Every file under `dir` whose name ends in `suffix`, in path order. A
    /// directory that cannot be read fails the test: a corpus that silently
    /// shrinks would pass vacuously.
    fn collect_files(dir: &Path, suffix: &str, out: &mut Vec<PathBuf>) {
        let entries = std::fs::read_dir(dir)
            .unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()));
        for entry in entries {
            let entry =
                entry.unwrap_or_else(|error| panic!("cannot read {}: {error}", dir.display()));
            let path = entry.path();
            let file_type = entry
                .file_type()
                .unwrap_or_else(|error| panic!("cannot stat {}: {error}", path.display()));
            if file_type.is_dir() {
                collect_files(&path, suffix, out);
            } else if path.to_string_lossy().ends_with(suffix) {
                out.push(path);
            }
        }
    }

    /// The directories a space-separated corpus variable names.
    fn corpus_dirs(variable: &str) -> Vec<PathBuf> {
        let value = std::env::var(variable).unwrap_or_else(|_| {
            panic!("{variable} is unset; run //crates/rue-parser:syntax-round-trip-test")
        });
        value.split_whitespace().map(PathBuf::from).collect()
    }

    /// Every Rue source embedded in a case file: each `source` and `main`
    /// string, and each value of an `aux_files` table, at any depth.
    fn embedded_sources(value: &toml::Value, out: &mut Vec<String>) {
        match value {
            toml::Value::Table(table) => {
                for (key, value) in table {
                    match (key.as_str(), value) {
                        ("source" | "main", toml::Value::String(source)) => {
                            out.push(source.clone())
                        }
                        ("aux_files", toml::Value::Table(files)) => {
                            for file in files.values() {
                                if let toml::Value::String(source) = file {
                                    out.push(source.clone());
                                }
                            }
                        }
                        _ => embedded_sources(value, out),
                    }
                }
            }
            toml::Value::Array(values) => {
                for value in values {
                    embedded_sources(value, out);
                }
            }
            _ => {}
        }
    }

    /// Corpus floors, with slack below the 1,962 repository files and 9,303
    /// case sources present when the test was written, so ordinary deletions
    /// pass while a corpus that silently stops reaching a directory fails.
    const MIN_REPOSITORY_SOURCES: usize = 1_900;
    const MIN_CASE_SOURCES: usize = 9_000;
    /// The case sources rejected by the nesting limit, which have no AST and
    /// so no tree (seven when the test was written).
    const MAX_NESTING_REJECTED_CASES: usize = 7;

    #[derive(Default)]
    struct RoundTripCounts {
        sources: usize,
        clean: usize,
        lex_errors: usize,
        parse_errors: usize,
        nesting_rejections: usize,
        bytes: usize,
        work: SyntaxTreeWork,
    }

    /// Round-trip one source through the tree and the side table. Returns
    /// `false` only for a source the parser's nesting pre-scan rejected,
    /// which produces no AST and so retains nothing.
    fn round_trip(name: &str, source: &str, counts: &mut RoundTripCounts) -> bool {
        counts.sources += 1;
        let lexer = Lexer::with_file_id(source, FileId::new(1));
        let (tokens, interner, lex_errors) = lexer.tokenize_recovered_preserving_interner();
        let (ast, _, _, parse_errors) = Parser::new(tokens, interner).parse_recovered_with_syntax(
            source,
            None,
            SyntaxMode::Tree,
        );
        let Some(ast) = ast else {
            assert!(
                parse_errors.iter().any(|error| matches!(
                    error.kind,
                    rue_error::ErrorKind::NestingLimitExceeded { .. }
                )),
                "{name}: the parser produced no AST for a reason other than the nesting limit"
            );
            counts.nesting_rejections += 1;
            return false;
        };
        let tree = ast.syntax.tree().expect("tree mode retains a tree");
        assert!(
            tree.to_text() == source,
            "{name}: the tree does not write back to the original bytes"
        );
        if !lex_errors.is_empty() {
            counts.lex_errors += 1;
        } else if !parse_errors.is_empty() {
            counts.parse_errors += 1;
        } else {
            assert_eq!(tree.widened_records(), 0, "{name}: records do not nest");
            counts.clean += 1;
        }
        assert_other_modes_round_trip(name, source);
        let work = tree.work();
        counts.work.nodes += work.nodes;
        counts.work.tokens += work.tokens;
        counts.work.trivia += work.trivia;
        counts.work.retained_bytes += work.retained_bytes;
        counts.bytes += source.len();
        true
    }

    /// ADR-0099 Phase 2 gate: parsing a source and writing its tree back out
    /// reproduces it byte for byte. Every repository `.rue` file must round
    /// trip with no exception; every source embedded in a specification, UI,
    /// or CLI case must too, except those the nesting limit rejects before
    /// any AST exists. Those deliberately failing fixtures include sources
    /// with lexer and parser diagnostics.
    #[test]
    #[ignore = "corpus round trip; run by //crates/rue-parser:syntax-round-trip-test"]
    fn syntax_round_trip_of_every_corpus_source() {
        let mut files = Vec::new();
        for dir in corpus_dirs("RUE_ROUNDTRIP_SOURCES") {
            collect_files(&dir, ".rue", &mut files);
        }
        files.sort();
        assert!(
            files.len() >= MIN_REPOSITORY_SOURCES,
            "found only {} .rue files; if .rue files were deliberately removed, lower \
             MIN_REPOSITORY_SOURCES in crates/rue-parser/src/syntax.rs, otherwise a corpus \
             filegroup in crates/rue-parser/BUCK no longer reaches them",
            files.len()
        );
        let mut repository = RoundTripCounts::default();
        for path in &files {
            let source = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
            let name = path.display().to_string();
            assert!(
                round_trip(&name, &source, &mut repository),
                "{name}: a repository source must produce a tree"
            );
        }

        let mut case_files = Vec::new();
        for dir in corpus_dirs("RUE_ROUNDTRIP_CASES") {
            collect_files(&dir, ".toml", &mut case_files);
        }
        case_files.sort();
        assert!(
            case_files.len() > 400,
            "found only {} case files",
            case_files.len()
        );
        let mut cases = RoundTripCounts::default();
        for path in &case_files {
            let text = std::fs::read_to_string(path)
                .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
            let value: toml::Value =
                toml::from_str(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            let mut sources = Vec::new();
            embedded_sources(&value, &mut sources);
            for (index, source) in sources.iter().enumerate() {
                let name = format!("{} source {index}", path.display());
                round_trip(&name, source, &mut cases);
            }
        }
        assert!(
            cases.sources >= MIN_CASE_SOURCES,
            "found only {} case sources; if cases were deliberately removed, lower \
             MIN_CASE_SOURCES in crates/rue-parser/src/syntax.rs",
            cases.sources
        );
        assert!(
            cases.nesting_rejections <= MAX_NESTING_REJECTED_CASES,
            "{} case sources were rejected by the nesting limit and have no tree; if a \
             nesting-limit fixture was added on purpose, raise MAX_NESTING_REJECTED_CASES in \
             crates/rue-parser/src/syntax.rs",
            cases.nesting_rejections
        );

        for (population, counts) in [("repository", &repository), ("case", &cases)] {
            eprintln!(
                "{population} round trip: {} sources ({} clean, {} with lexer diagnostics, \
                 {} with parser diagnostics, {} rejected by the nesting limit); {} bytes, \
                 {} tokens, {} nodes, {} trivia pieces, {} retained tree bytes",
                counts.sources,
                counts.clean,
                counts.lex_errors,
                counts.parse_errors,
                counts.nesting_rejections,
                counts.bytes,
                counts.work.tokens,
                counts.work.nodes,
                counts.work.trivia,
                counts.work.retained_bytes,
            );
        }
    }
}
