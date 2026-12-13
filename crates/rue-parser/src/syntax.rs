//! Parser-built lossless syntax tree (ADR-0099 Phase 2, RUE-2676).
//!
//! **Unstable.** The tree's shape and this read API are an internal surface
//! for the compiler's own tooling primitives. They are not part of the
//! supported compiler facade (ADR-0061) and may change without notice.
//!
//! The parser records one [`NodeRecord`] per grammar production it completes,
//! as a half-open range of token indices, in completion (post-) order. After
//! the grammar runs, the builder walks the lexer's lossless fragment partition
//! once to give every token its leading trivia, then folds the post-order
//! records into an arena in which every byte of the source belongs to exactly
//! one element: a token's own spelling, or a trivia piece in the leading
//! trivia of the token that follows it. Text after the last token is the
//! leading trivia of the zero-width end-of-file token.
//!
//! Every compiler parse builds the tree beside its AST and the AST retains
//! it. Nothing in the compile pipeline reads it; it exists for tools that
//! must read and rewrite source without losing comments or layout.
//!
//! The build fails closed. When the tree cannot be built faithfully, the AST
//! retains a [`SyntaxTreeFailure`] instead of a tree, the parser's completion
//! event counts it and logs a warning, and the compiler's parse work counts
//! it. A consumer that needs the tree must treat such a file as unsupported
//! and say so; it must never reconstruct text from the AST instead.

use std::ops::Range;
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
    /// A U+FEFF byte-order mark. The lexer accepts one only at the start of
    /// a file; one anywhere else in a gap is text the lexer has already
    /// reported, and is classified the same way.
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

/// Why a parse retained no tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyntaxTreeFailure {
    /// The file has too many tokens to index beside the packed node/token
    /// tag bit.
    TooManyTokens,
    /// The parser's tokens were not lexed from the text it was given: a span
    /// is out of order, past the end, or not on a character boundary.
    TokensNotFromSource,
    /// Two sibling productions overlapped instead of nesting, so no tree can
    /// give every token exactly one parent. This is a parser bug.
    OverlappingRecords,
}

impl SyntaxTreeFailure {
    /// A stable spelling for logs and counters.
    pub fn name(self) -> &'static str {
        match self {
            SyntaxTreeFailure::TooManyTokens => "too-many-tokens",
            SyntaxTreeFailure::TokensNotFromSource => "tokens-not-from-source",
            SyntaxTreeFailure::OverlappingRecords => "overlapping-records",
        }
    }
}

/// The lossless tree a parse retained beside its AST.
///
/// It never participates in AST equality: two ASTs that differ only in
/// layout or comments stay equal.
#[derive(Debug, Clone, Default)]
pub enum RetainedSyntax {
    /// The parse was not given its source text (a parser entry point used by
    /// tests and tools that do not need a tree), so none was built.
    #[default]
    NotBuilt,
    /// The tree.
    Tree(Arc<SyntaxTree>),
    /// The tree was requested and could not be built faithfully; nothing
    /// half-built is retained.
    Failed(SyntaxTreeFailure),
}

impl PartialEq for RetainedSyntax {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for RetainedSyntax {}

impl RetainedSyntax {
    /// Build the tree for `source` from the parser's `tokens` and post-order
    /// `records`.
    pub(crate) fn build(
        source: &str,
        file_id: FileId,
        tokens: &[Token],
        records: &[NodeRecord],
    ) -> Self {
        match SyntaxTree::build(source, file_id, tokens, records) {
            Ok(tree) => Self::Tree(Arc::new(tree)),
            Err(failure) => Self::Failed(failure),
        }
    }

    /// The tree, when this parse built one.
    pub fn tree(&self) -> Option<&SyntaxTree> {
        match self {
            Self::Tree(tree) => Some(tree),
            _ => None,
        }
    }

    /// Why the tree was not built, when it was requested and failed.
    pub fn failure(&self) -> Option<SyntaxTreeFailure> {
        match self {
            Self::Failed(failure) => Some(*failure),
            _ => None,
        }
    }

    /// Every heap byte the retained tree keeps alive: its shared allocation
    /// (the reference counts and the tree itself) plus the tree's own
    /// buffers.
    pub fn retained_charge(&self) -> u64 {
        const ARC_COUNTS: usize = 2 * std::mem::size_of::<usize>();
        match self {
            Self::Tree(tree) => {
                (ARC_COUNTS + std::mem::size_of::<SyntaxTree>() + tree.work().retained_bytes) as u64
            }
            _ => 0,
        }
    }

    /// Element and byte counts for the retained tree.
    pub fn work(&self) -> SyntaxTreeWork {
        self.tree().map(SyntaxTree::work).unwrap_or_default()
    }
}

/// Element and byte counts for one retained tree.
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

/// The root's parent.
const NO_PARENT: u32 = u32::MAX;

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

/// One node as the fold completes it: its kind, the index of its first
/// element, and its half-open token range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FoldedNode {
    kind: SyntaxKind,
    first_element: u32,
    tokens: (u32, u32),
}

/// Fold post-order records over `token_count` tokens into nodes. Children of
/// a record were all completed before it, so they are the topmost stack
/// entries whose ranges start at or after the record's start. Zero-width
/// records own no bytes and are dropped. `node` receives each node after
/// `element` has received all of its children; nodes are numbered in that
/// order and the root is last. Returns how many records had to be widened to
/// cover a child that ended past them, or `None` when two sibling records
/// overlap: no nesting can give every token exactly one parent then, so the
/// fold fails closed. It also fails closed if the node or element count would
/// overflow its `u32` index.
fn fold_records(
    records: &[NodeRecord],
    token_count: u32,
    mut element: impl FnMut(Element),
    mut node: impl FnMut(FoldedNode),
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
            emitted = emitted.checked_add(child_start - cursor + 1)?;
            cursor = child_end;
        }
        for token in cursor..end {
            element(Element::token(token));
        }
        emitted = emitted.checked_add(end - cursor)?;
        node(FoldedNode {
            kind: record.kind,
            first_element: first,
            tokens: (start, end),
        });
        stack.push((start, end, nodes));
        nodes = nodes.checked_add(1)?;
    }
    Some(widened)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct NodeData {
    kind: SyntaxKind,
    /// The enclosing node, or [`NO_PARENT`] for the root.
    parent: u32,
    /// Node `i` owns elements `first_element` up to the next node's
    /// `first_element` (or the end of the element list for the root).
    first_element: u32,
    first_token: u32,
    end_token: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TokenData {
    kind: TokenKind,
    start: u32,
    end: u32,
    first_trivia: u32,
    trivia_count: u32,
}

impl TokenData {
    /// Where this token's leading trivia, or the token itself, begins.
    fn full_start(&self, trivia: &[TriviaData]) -> u32 {
        if self.trivia_count == 0 {
            self.start
        } else {
            trivia[self.first_trivia as usize].start
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TriviaData {
    kind: TriviaKind,
    start: u32,
    end: u32,
}

/// A lossless syntax tree for one source file.
///
/// It keeps a private copy of the text; each token stores its full kind,
/// both ends and its leading trivia; each node stores its kind, parent,
/// children and token range.
///
/// Byte ranges are half-open offsets into the file. Two ranges are offered
/// for a node or token: [`SyntaxNode::text_range`] starts at the first
/// token's own spelling, and [`SyntaxNode::full_range`] also includes that
/// token's leading trivia. The full ranges of a node's children tile its
/// full range, and the root's full range is the whole file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyntaxTree {
    text: Box<str>,
    tokens: Vec<TokenData>,
    trivia: Vec<TriviaData>,
    nodes: Vec<NodeData>,
    elements: Vec<Element>,
    widened_records: u32,
}

impl SyntaxTree {
    /// Build the tree from the parser's post-order records, the token stream
    /// the parser consumed, and the source those tokens were lexed from.
    fn build(
        source: &str,
        file_id: FileId,
        tokens: &[Token],
        records: &[NodeRecord],
    ) -> Result<Self, SyntaxTreeFailure> {
        if !indexable(tokens.len()) {
            return Err(SyntaxTreeFailure::TooManyTokens);
        }
        let fragments = rue_lexer::lossless_fragments(source, tokens, file_id)
            .ok_or(SyntaxTreeFailure::TokensNotFromSource)?;
        let mut tree = SyntaxTree {
            text: source.into(),
            tokens: Vec::with_capacity(tokens.len().max(1)),
            trivia: Vec::with_capacity(trivia_capacity(tokens.len())),
            nodes: Vec::with_capacity(records.len() + 1),
            elements: Vec::with_capacity(records.len() + tokens.len() + 1),
            widened_records: 0,
        };

        // Fragments omit the EOF token; it is appended last and owns any
        // trailing trivia.
        let mut pending = 0u32;
        for fragment in fragments {
            match fragment {
                LexedFragment::Gap { span, text } => {
                    pending += classify_trivia(span.start, text, |kind, start, end| {
                        tree.trivia.push(TriviaData { kind, start, end })
                    });
                }
                LexedFragment::Token { kind, span, .. } => {
                    tree.push_token(kind, span.start, span.end, pending);
                    pending = 0;
                }
            }
        }
        let end = source.len() as u32;
        tree.push_token(TokenKind::Eof, end, end, pending);
        trim(&mut tree.trivia);

        let token_count = tree.tokens.len() as u32;
        let elements = &mut tree.elements;
        let nodes = &mut tree.nodes;
        tree.widened_records = fold_records(
            records,
            token_count,
            |element| elements.push(element),
            |folded| {
                nodes.push(NodeData {
                    kind: folded.kind,
                    parent: NO_PARENT,
                    first_element: folded.first_element,
                    first_token: folded.tokens.0,
                    end_token: folded.tokens.1,
                })
            },
        )
        .ok_or(SyntaxTreeFailure::OverlappingRecords)?;
        for parent in 0..tree.nodes.len() as u32 {
            for index in tree.children_range(parent) {
                if tree.elements[index].as_token().is_none() {
                    let child = tree.elements[index].0;
                    tree.nodes[child as usize].parent = parent;
                }
            }
        }
        Ok(tree)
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

    fn node(&self, index: u32) -> SyntaxNode<'_> {
        SyntaxNode { tree: self, index }
    }

    fn token(&self, index: u32) -> SyntaxToken<'_> {
        SyntaxToken { tree: self, index }
    }

    fn element(&self, element: Element) -> SyntaxElement<'_> {
        match element.as_token() {
            Some(index) => SyntaxElement::Token(self.token(index)),
            None => SyntaxElement::Node(self.node(element.0)),
        }
    }

    fn children_range(&self, node: u32) -> Range<usize> {
        let first = self.nodes[node as usize].first_element as usize;
        let end = self
            .nodes
            .get(node as usize + 1)
            .map_or(self.elements.len(), |next| next.first_element as usize);
        first..end
    }

    /// The root node, which covers the whole file.
    pub fn root(&self) -> SyntaxNode<'_> {
        self.node(self.nodes.len() as u32 - 1)
    }

    /// The file's text.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The tree written back out as a new string. It equals [`Self::text`]:
    /// the tree is built so that every byte belongs to exactly one token or
    /// trivia piece, and this walks the tree rather than copying the text.
    pub fn to_text(&self) -> String {
        let mut out = String::with_capacity(self.text.len());
        self.root().write_text(&mut out);
        out
    }

    /// The token that owns the byte at `offset`: the token whose full range
    /// (its leading trivia and its spelling) contains it. An offset inside
    /// trivia names the token the trivia belongs to, an offset on a boundary
    /// between two tokens names the right-hand one, and the file's length
    /// names the end-of-file token. `None` when `offset` is past the end of
    /// the file.
    ///
    /// For a cursor position rather than a byte, use [`Self::covering_node`]
    /// with an empty range, which prefers the token the cursor touches on its
    /// left.
    pub fn token_at_offset(&self, offset: u32) -> Option<SyntaxToken<'_>> {
        if offset as usize > self.text.len() {
            return None;
        }
        let after = self
            .tokens
            .partition_point(|token| token.full_start(&self.trivia) <= offset);
        Some(self.token(after.saturating_sub(1) as u32))
    }

    /// For a non-empty range, the deepest node whose
    /// [`SyntaxNode::text_range`] contains `range`, or the root when none does
    /// (a range inside the file's leading trivia, for instance). `None` when
    /// `range` is reversed or extends past the end of the file.
    ///
    /// An empty range is a cursor, and the walk starts from the token the
    /// cursor selects (below) rather than from the byte at the cursor. A cursor that touches the end of a token's
    /// spelling (`foo|` or `foo|.bar`) starts from that left-hand token, so a
    /// cursor just after an identifier names the identifier's node; any other
    /// cursor starts from the token that owns the byte at the cursor, as
    /// [`Self::token_at_offset`] does.
    pub fn covering_node(&self, range: Range<u32>) -> Option<SyntaxNode<'_>> {
        if range.start > range.end {
            return None;
        }
        self.token_at_offset(range.end)?;
        let start = match range.start.checked_sub(1) {
            Some(before) if range.is_empty() => self
                .token_at_offset(before)
                .filter(|token| token.text_range().end == range.start)
                .or_else(|| self.token_at_offset(range.start)),
            _ => self.token_at_offset(range.start),
        }?;
        let mut node = start.parent();
        loop {
            let covered = node.text_range();
            if covered.start <= range.start && range.end <= covered.end {
                return Some(node);
            }
            match node.parent() {
                Some(parent) => node = parent,
                None => return Some(node),
            }
        }
    }

    /// Element and byte counts for this tree.
    pub fn work(&self) -> SyntaxTreeWork {
        SyntaxTreeWork {
            nodes: self.nodes.len(),
            tokens: self.tokens.len(),
            trivia: self.trivia.len(),
            retained_bytes: self.text.len()
                + vec_bytes(&self.tokens)
                + vec_bytes(&self.trivia)
                + vec_bytes(&self.nodes)
                + vec_bytes(&self.elements),
        }
    }

    /// How many parser records had to be widened because they overlapped a
    /// sibling rather than nesting. Zero for every source without
    /// diagnostics.
    pub fn widened_records(&self) -> u32 {
        self.widened_records
    }
}

/// A borrowed child of a [`SyntaxNode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntaxElement<'t> {
    Node(SyntaxNode<'t>),
    Token(SyntaxToken<'t>),
}

/// A node borrowed from a [`SyntaxTree`].
#[derive(Debug, Clone, Copy)]
pub struct SyntaxNode<'t> {
    tree: &'t SyntaxTree,
    index: u32,
}

impl PartialEq for SyntaxNode<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.index == other.index
    }
}

impl Eq for SyntaxNode<'_> {}

impl<'t> SyntaxNode<'t> {
    fn data(self) -> NodeData {
        self.tree.nodes[self.index as usize]
    }

    /// The production that built this node.
    pub fn kind(self) -> SyntaxKind {
        self.data().kind
    }

    /// The enclosing node, or `None` for the root.
    pub fn parent(self) -> Option<SyntaxNode<'t>> {
        let parent = self.data().parent;
        (parent != NO_PARENT).then(|| self.tree.node(parent))
    }

    /// This node's direct children, nodes and tokens, in source order.
    pub fn children(self) -> impl Iterator<Item = SyntaxElement<'t>> {
        let tree = self.tree;
        tree.elements[tree.children_range(self.index)]
            .iter()
            .map(move |&element| tree.element(element))
    }

    /// Every token under this node, in source order. A node always has at
    /// least one.
    pub fn tokens(self) -> impl Iterator<Item = SyntaxToken<'t>> {
        let tree = self.tree;
        let data = self.data();
        (data.first_token..data.end_token).map(move |index| tree.token(index))
    }

    /// The first token under this node.
    pub fn first_token(self) -> SyntaxToken<'t> {
        self.tree.token(self.data().first_token)
    }

    /// The last token under this node.
    pub fn last_token(self) -> SyntaxToken<'t> {
        self.tree.token(self.data().end_token - 1)
    }

    /// From the start of the first token's spelling to the end of the last
    /// token's.
    pub fn text_range(self) -> Range<u32> {
        self.first_token().text_range().start..self.last_token().text_range().end
    }

    /// [`Self::text_range`] widened to include the first token's leading
    /// trivia.
    pub fn full_range(self) -> Range<u32> {
        self.first_token().full_range().start..self.last_token().text_range().end
    }

    /// The text of [`Self::full_range`], borrowed from the tree.
    pub fn text(self) -> &'t str {
        let range = self.full_range();
        &self.tree.text[range.start as usize..range.end as usize]
    }

    /// This node written back out as a new string: every token under it with
    /// its leading trivia. It equals [`Self::text`].
    pub fn to_text(self) -> String {
        let mut out = String::new();
        self.write_text(&mut out);
        out
    }

    fn write_text(self, out: &mut String) {
        for token in self.tokens() {
            token.write_text(out);
        }
    }
}

/// A token borrowed from a [`SyntaxTree`], with its leading trivia.
#[derive(Debug, Clone, Copy)]
pub struct SyntaxToken<'t> {
    tree: &'t SyntaxTree,
    index: u32,
}

impl PartialEq for SyntaxToken<'_> {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.tree, other.tree) && self.index == other.index
    }
}

impl Eq for SyntaxToken<'_> {}

impl<'t> SyntaxToken<'t> {
    fn data(self) -> TokenData {
        self.tree.tokens[self.index as usize]
    }

    /// The lexer's kind for this token. The zero-width token that ends every
    /// file is [`TokenKind::Eof`].
    pub fn kind(self) -> TokenKind {
        self.data().kind
    }

    /// The token's own spelling, without its leading trivia.
    pub fn text(self) -> &'t str {
        let range = self.text_range();
        &self.tree.text[range.start as usize..range.end as usize]
    }

    /// The byte range of the token's own spelling.
    pub fn text_range(self) -> Range<u32> {
        let data = self.data();
        data.start..data.end
    }

    /// The byte range of the token's leading trivia and its spelling.
    pub fn full_range(self) -> Range<u32> {
        let data = self.data();
        data.full_start(&self.tree.trivia)..data.end
    }

    /// The trivia between the previous token and this one, piece by piece.
    pub fn leading_trivia(self) -> impl Iterator<Item = (TriviaKind, &'t str)> {
        let data = self.data();
        let tree = self.tree;
        let range = data.first_trivia as usize..(data.first_trivia + data.trivia_count) as usize;
        tree.trivia[range].iter().map(move |piece| {
            (
                piece.kind,
                &tree.text[piece.start as usize..piece.end as usize],
            )
        })
    }

    /// The innermost node this token is a direct child of. Every token has
    /// one; the root's own tokens answer the root.
    pub fn parent(self) -> SyntaxNode<'t> {
        // Descend from the root, choosing at each level the child whose token
        // range contains this token. Children are in source order and their
        // token ranges tile the parent's, so a binary search finds it.
        let tree = self.tree;
        let mut node = tree.root().index;
        loop {
            let elements = &tree.elements[tree.children_range(node)];
            let position = elements.partition_point(|element| match element.as_token() {
                Some(token) => token < self.index,
                None => tree.nodes[element.0 as usize].end_token <= self.index,
            });
            match elements[position].as_token() {
                Some(_) => return tree.node(node),
                None => node = elements[position].0,
            }
        }
    }

    fn write_text(self, out: &mut String) {
        for (_, text) in self.leading_trivia() {
            out.push_str(text);
        }
        out.push_str(self.text());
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
    /// parse kernel does.
    fn parse(source: &str) -> Option<Parsed> {
        let lexer = Lexer::with_file_id(source, FileId::new(1));
        let (tokens, interner, lex_errors) = lexer.tokenize_recovered_preserving_interner();
        let (ast, _, _, parse_errors) =
            Parser::new(tokens, interner).parse_recovered_with_tree(source);
        Some(Parsed {
            syntax: ast?.syntax,
            parsed_cleanly: lex_errors.is_empty() && parse_errors.is_empty(),
        })
    }

    fn tree(source: &str) -> Arc<SyntaxTree> {
        match parse(source).expect("parses").syntax {
            RetainedSyntax::Tree(tree) => tree,
            other => panic!("expected a tree, got {other:?}"),
        }
    }

    fn assert_round_trips(source: &str) {
        let tree = tree(source);
        assert_eq!(tree.to_text(), source);
        assert_eq!(tree.widened_records(), 0, "{source:?}");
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

    /// Check every structural invariant the read API promises, node by node:
    /// parents and children agree, children's full ranges tile their
    /// parent's, `text` and `to_text` agree with the ranges, and every token
    /// names its parent.
    fn assert_consistent(tree: &SyntaxTree) {
        let root = tree.root();
        assert_eq!(root.parent(), None);
        assert_eq!(root.full_range(), 0..tree.text().len() as u32);
        let mut stack = vec![root];
        while let Some(node) = stack.pop() {
            assert_eq!(node.text(), node.to_text());
            let mut cursor = node.full_range().start;
            for child in node.children() {
                let range = match child {
                    SyntaxElement::Node(child) => {
                        assert_eq!(child.parent(), Some(node));
                        stack.push(child);
                        child.full_range()
                    }
                    SyntaxElement::Token(token) => {
                        assert_eq!(token.parent(), node);
                        token.full_range()
                    }
                };
                assert_eq!(range.start, cursor, "children tile {:?}", node.kind());
                cursor = range.end;
            }
            assert_eq!(cursor, node.full_range().end);
        }
    }

    #[test]
    fn zz_debug_shapes() {
        fn dump(node: SyntaxNode<'_>, depth: usize, out: &mut String) {
            out.push_str(&format!(
                "{}{:?} {:?} {:?}\n",
                "  ".repeat(depth),
                node.kind(),
                node.text_range(),
                node.text().trim()
            ));
            for child in node.children() {
                if let SyntaxElement::Node(child) = child {
                    dump(child, depth + 1, out);
                }
            }
        }
        let mut out = String::new();
        let t = tree(
            "fn f() { let x = if a { 1 } else { s.d.get_or(d, model.empty_demand()).deadline }; }",
        );
        dump(t.root(), 0, &mut out);
        panic!("{out}");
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
            assert_consistent(&tree(source));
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
            assert_consistent(&tree);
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
        let expected: Vec<u32> = (0..tree.tokens.len() as u32).collect();
        assert_eq!(seen, expected);
        assert_consistent(&tree);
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
            let parsed = parse(source).expect("parses");
            assert!(parsed.parsed_cleanly, "{source}");
            let tree = parsed.syntax.tree().expect("tree");
            assert_eq!(tree.to_text(), source);
            assert_eq!(tree.widened_records(), 0, "{source}");
            let mut found = Vec::new();
            kinds(tree.root(), &mut found);
            assert!(found.contains(&head), "{source}: {found:?}");
            assert!(found.ends_with(&[Block, Path]), "{source}: {found:?}");
        }
    }

    /// Sibling records that overlap cannot give every token one parent, so
    /// the fold fails closed instead of emitting a token twice, and the AST
    /// retains the reason rather than a tree.
    #[test]
    fn overlapping_sibling_records_fail_closed() {
        let record = |start, end| NodeRecord {
            kind: SyntaxKind::Path,
            start,
            end,
        };
        let fold = |records: &[NodeRecord]| fold_records(records, 6, |_| {}, |_| {});
        // Nested and adjacent records fold.
        assert_eq!(fold(&[record(0, 2), record(2, 4), record(0, 4)]), Some(0));
        // A child that ends past its parent widens the parent.
        assert_eq!(fold(&[record(1, 4), record(0, 3)]), Some(1));
        // Siblings [0, 3) and [2, 5) under one parent overlap.
        let overlapping = [record(0, 3), record(2, 5), record(0, 6)];
        assert_eq!(fold(&overlapping), None);

        let source = "fn f() {}";
        let (tokens, _) = Lexer::new(source).tokenize().unwrap();
        let built = RetainedSyntax::build(source, FileId::DEFAULT, &tokens, &overlapping);
        assert_eq!(built.failure(), Some(SyntaxTreeFailure::OverlappingRecords));
        assert!(built.tree().is_none());
        assert_eq!(built.retained_charge(), 0);
        // Tokens lexed from other text are refused, not misaligned.
        let built = RetainedSyntax::build("fn", FileId::DEFAULT, &tokens, &[]);
        assert_eq!(
            built.failure(),
            Some(SyntaxTreeFailure::TokensNotFromSource)
        );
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
    fn token_layer_is_the_lexers_lossless_partition() {
        let source = "fn main() -> i32 {\n    // c\n    1 + 2\n}\n";
        let (view, _) = Lexer::new(source).tokenize_lossless().unwrap();
        let tree = tree(source);
        let mut fragments = Vec::new();
        for token in tree.root().tokens() {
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
        let first = tree.root().first_token();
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

    #[test]
    fn nodes_report_ranges_text_and_parents() {
        let source = "fn f() -> i32 {\n    // keep\n    let b = 1 + 2;\n    b\n}\n";
        let tree = tree(source);
        let function = match tree.root().children().next() {
            Some(SyntaxElement::Node(node)) => node,
            other => panic!("expected the function node, got {other:?}"),
        };
        assert_eq!(function.kind(), SyntaxKind::Function);
        assert_eq!(function.parent(), Some(tree.root()));
        assert_eq!(function.text_range(), 0..source.len() as u32 - 1);
        assert_eq!(function.first_token().kind(), TokenKind::Fn);
        assert_eq!(function.last_token().kind(), TokenKind::RBrace);

        // The `let` statement's full range starts at the comment that
        // precedes it; its text range starts at `let`.
        let start = source.find("let").unwrap() as u32;
        let end = source.find(';').unwrap() as u32 + 1;
        let statement = tree.covering_node(start..end).unwrap();
        assert_eq!(statement.kind(), SyntaxKind::Let);
        assert_eq!(statement.text_range(), start..end);
        assert_eq!(
            statement.text(),
            "\n    // keep\n    let b = 1 + 2;",
            "full text includes the first token's leading trivia"
        );
        assert_eq!(statement.to_text(), statement.text());
        let ancestors: Vec<_> = std::iter::successors(Some(statement), |node| node.parent())
            .map(SyntaxNode::kind)
            .collect();
        use SyntaxKind::*;
        assert_eq!(ancestors, [Let, Block, Function, Root]);

        // A range inside the binary expression names the expression.
        let plus = source.find('+').unwrap() as u32;
        let binary = tree.covering_node(plus..plus + 1).unwrap();
        assert_eq!(binary.kind(), Binary);
        assert_eq!(&source[binary.text_range().start as usize..][..5], "1 + 2");
    }

    #[test]
    fn token_at_offset_names_the_token_that_owns_each_byte() {
        let source = "fn f() {\n    // note\n    x\n}\n// tail";
        let tree = tree(source);
        // Every byte is owned by the token whose full range contains it,
        // and every offset agrees with a linear scan.
        for offset in 0..=source.len() as u32 {
            let token = tree.token_at_offset(offset).unwrap();
            let range = token.full_range();
            assert!(
                range.start <= offset && (offset < range.end || offset == source.len() as u32),
                "{offset}: {range:?}"
            );
        }
        let comment = source.find("// note").unwrap() as u32;
        let owner = tree.token_at_offset(comment).unwrap();
        assert_eq!(owner.text(), "x");
        assert_eq!(owner.parent().kind(), SyntaxKind::Path);
        let tail = source.find("// tail").unwrap() as u32;
        assert_eq!(tree.token_at_offset(tail).unwrap().kind(), TokenKind::Eof);
        assert_eq!(
            tree.token_at_offset(source.len() as u32).unwrap().kind(),
            TokenKind::Eof
        );
        assert!(tree.token_at_offset(source.len() as u32 + 1).is_none());
        // Ranges that are reversed or run past the end name nothing; a range
        // in the leading trivia names the root.
        assert!(tree.covering_node(3..2).is_none());
        assert!(tree.covering_node(0..source.len() as u32 + 1).is_none());
        let leading = tree.covering_node(0..0).unwrap();
        assert_eq!(leading.kind(), SyntaxKind::Function);
        let empty = super::tests::tree("  // only trivia\n");
        assert_eq!(empty.covering_node(1..3).unwrap(), empty.root());
        assert_eq!(empty.root().first_token().kind(), TokenKind::Eof);
    }

    /// A cursor (an empty range) that touches the end of a token's spelling
    /// names that token's node; a byte offset on the same boundary names the
    /// token that owns the byte, which is the right-hand one.
    #[test]
    fn a_cursor_after_a_token_prefers_the_token_on_its_left() {
        use SyntaxKind::*;
        let source = "fn f() -> i32 { value.len() + other }";
        let tree = tree(source);
        let after = |text: &str| (source.find(text).unwrap() + text.len()) as u32;
        let at = |text: &str| source.find(text).unwrap() as u32;

        // `value|.len()`: the cursor touches `value`, not the `.`.
        let cursor = after("value");
        let node = tree.covering_node(cursor..cursor).unwrap();
        assert_eq!((node.kind(), node.first_token().text()), (Path, "value"));
        assert_eq!(tree.token_at_offset(cursor).unwrap().text(), ".");

        // `other| }`: the cursor touches `other`, not the trivia before `}`.
        let cursor = after("other");
        let node = tree.covering_node(cursor..cursor).unwrap();
        assert_eq!((node.kind(), node.first_token().text()), (Path, "other"));
        assert_eq!(tree.token_at_offset(cursor).unwrap().text(), "}");

        // `+ |other`: the cursor follows trivia, so it names the token it
        // precedes.
        let cursor = at("other");
        let node = tree.covering_node(cursor..cursor).unwrap();
        assert_eq!(node.first_token().text(), "other");

        // A non-empty range is unaffected: `.` alone is covered by the
        // method call.
        let dot = after("value");
        assert_eq!(tree.covering_node(dot..dot + 1).unwrap().kind(), MethodCall);
    }

    /// A left-deep chain nests one node per operator, up to the parser's
    /// nesting limit; navigation from its innermost token reaches the root.
    #[test]
    fn operator_chains_nest_one_node_per_operator() {
        let mut source = String::from("fn f() -> i32 { 0");
        for _ in 0..200 {
            source.push_str(" + 1");
        }
        source.push_str(" }");
        let tree = tree(&source);
        assert_eq!(tree.to_text(), source);
        let first = source.find('0').unwrap() as u32;
        let zero = tree.token_at_offset(first).unwrap();
        assert_eq!(zero.parent().kind(), SyntaxKind::Literal);
        let depth = std::iter::successors(Some(zero.parent()), |node| node.parent()).count();
        assert!(depth > 200, "{depth}");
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

    /// Round-trip one source through the tree and check its structure.
    /// Returns `false` only for a source the parser's nesting pre-scan
    /// rejected, which produces no AST and so retains nothing.
    fn round_trip(name: &str, source: &str, counts: &mut RoundTripCounts) -> bool {
        counts.sources += 1;
        let lexer = Lexer::with_file_id(source, FileId::new(1));
        let (tokens, interner, lex_errors) = lexer.tokenize_recovered_preserving_interner();
        let (ast, _, _, parse_errors) =
            Parser::new(tokens, interner).parse_recovered_with_tree(source);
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
        let tree = ast
            .syntax
            .tree()
            .unwrap_or_else(|| panic!("{name}: no tree ({:?})", ast.syntax.failure()));
        assert!(
            tree.to_text() == source,
            "{name}: the tree does not write back to the original bytes"
        );
        assert_consistent(tree);
        if !lex_errors.is_empty() {
            counts.lex_errors += 1;
        } else if !parse_errors.is_empty() {
            counts.parse_errors += 1;
        } else {
            assert_eq!(tree.widened_records(), 0, "{name}: records do not nest");
            counts.clean += 1;
        }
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
