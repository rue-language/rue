//! What a value of a written type owns: the structs and enums inside it, and
//! so whether dropping it runs a destructor or it must be consumed.

use super::fields::Items;
use super::introduce::{block_tail, descendants};
use super::*;
use rue_compiler::unstable::{
    ResolvedDeclaration, ResolvedTypeShape, ResolvedTypeSlot, is_builtin_type_name,
};
use rue_lexer::TokenKind;

/// The types a value of some type holds, itself included.
#[derive(Default)]
pub(super) struct Owned<'a> {
    types: BTreeSet<&'a ResolvedDefinitionId>,
    /// Types as written whose contents the tool cannot tell.
    opaque: BTreeSet<String>,
    /// The program's type functions looked through so far.
    seen: BTreeSet<&'a ResolvedDefinitionId>,
    /// The parameters of those being looked through now: each stands for an
    /// argument, which counts where it is written.
    parameters: Vec<&'a str>,
}

type Tokens<'t> = [(TokenKind, &'t str)];

fn tokens_of<'t>(node: SyntaxNode<'t>) -> Vec<(TokenKind, &'t str)> {
    node.tokens()
        .map(|token| (token.kind(), token.text()))
        .collect()
}

impl<'a> Owned<'a> {
    /// What the type `written` owns, where `module` is the one it is written
    /// in.
    pub(super) fn of(items: &Items<'a>, module: &str, written: SyntaxNode<'_>) -> Self {
        let mut owned = Self::default();
        owned.add(items, module, &tokens_of(written));
        owned
    }

    /// What a value of the type `declaration` owns.
    pub(super) fn declaration(items: &Items<'a>, declaration: &'a ResolvedDeclaration) -> Self {
        let mut owned = Self::default();
        owned.add_type(items, declaration);
        owned
    }

    /// Whether the tool can tell all it holds.
    pub(super) fn is_known(&self) -> bool {
        self.opaque.is_empty()
    }

    /// What the struct literal `node`, written in `module`, owns.
    fn built(items: &Items<'a>, module: &str, node: SyntaxNode<'_>) -> Self {
        let mut written = tokens_of(node);
        let brace = written
            .iter()
            .position(|(kind, _)| *kind == TokenKind::LBrace);
        written.truncate(brace.unwrap_or(0));
        let mut owned = Self::default();
        owned.add(items, module, &written);
        owned
    }

    /// What the part `slot` of `declaration` owns, which is written as
    /// `written`: as the compiler resolved it, where it did.
    pub(super) fn declared(
        items: &Items<'a>,
        declaration: &'a ResolvedDeclaration,
        slot: ResolvedTypeSlot,
        written: SyntaxNode<'_>,
    ) -> Self {
        let mut owned = Self::default();
        owned.add_slot(items, declaration, slot, written);
        owned
    }

    pub(super) fn holds(&self, id: &ResolvedDefinitionId) -> bool {
        self.types.contains(id)
    }

    /// The linear type in it.
    pub(super) fn linear(&self, items: &Items<'a>) -> Option<String> {
        self.types
            .iter()
            .find(|id| {
                items
                    .declaration(id)
                    .and_then(|declaration| items.node(declaration))
                    .is_some_and(is_linear)
            })
            .map(|id| id.name.to_string())
    }

    /// Why dropping it may do more than release memory, for a message:
    /// "`D` has a destructor (`drop fn`)".
    pub(super) fn destructor(&self, items: &Items<'a>) -> Option<String> {
        let declared = self.types.iter().find(|id| {
            let root = items
                .declaration(id)
                .and_then(|declaration| items.analysis.file(declaration.location?.0)?.tree())
                .map(SyntaxTree::root);
            root.is_some_and(|root| {
                child_nodes(root)
                    .filter(|item| item.kind() == SyntaxKind::DropFn)
                    .filter_map(|item| direct_tokens(item).find(is_ident))
                    .any(|name| name.text() == &*id.name)
            })
        });
        match declared {
            Some(id) => Some(format!("`{}` has a destructor (`drop fn`)", id.name)),
            None => self
                .opaque
                .first()
                .map(|written| format!("`{written}` may hold a type with a destructor")),
        }
    }

    fn add_slot(
        &mut self,
        items: &Items<'a>,
        declaration: &'a ResolvedDeclaration,
        slot: ResolvedTypeSlot,
        written: SyntaxNode<'_>,
    ) {
        let resolved = declaration
            .types
            .iter()
            .find(|(known, _)| *known == slot)
            .and_then(|(_, shape)| held_by(items, shape));
        match resolved {
            Some(held) => held.into_iter().for_each(|id| self.add_type(items, id)),
            None => self.add(items, &declaration.id.module, &tokens_of(written)),
        }
    }

    fn add(&mut self, items: &Items<'a>, module: &str, written: &Tokens<'_>) {
        let Some((kind, text)) = written.first() else {
            return;
        };
        match kind {
            // A pointer, a slice or a function owns nothing it refers to.
            TokenKind::Ptr | TokenKind::Fn => return,
            TokenKind::LBracket => {
                let inner = &written[1..written.len() - 1];
                if let Some(end) = at_depth_0(inner, TokenKind::Semi).first() {
                    self.add(items, module, &inner[..*end]);
                }
                return;
            }
            TokenKind::Ident(_) => {}
            // The type around a method.
            TokenKind::SelfType => {
                self.opaque.insert(spelled(written));
                return;
            }
            // A type with a name of its own: `i32`, `bool`, `type`; `()`, `!`.
            _ if written.len() == 1 || *kind == TokenKind::LParen => return,
            _ => {
                self.opaque.insert(spelled(written));
                return;
            }
        }
        let open = written
            .iter()
            .position(|(kind, _)| *kind == TokenKind::LParen)
            .unwrap_or(written.len());
        let path = written[..open]
            .iter()
            .filter(|(kind, _)| matches!(kind, TokenKind::Ident(_)))
            .map(|(_, text)| *text)
            .collect::<Vec<_>>();
        if path.len() * 2 != open + 1 {
            self.opaque.insert(spelled(written));
            return;
        }
        if open < written.len() {
            if written[written.len() - 1].0 != TokenKind::RParen {
                self.opaque.insert(spelled(written));
                return;
            }
            let arguments = &written[open + 1..written.len() - 1];
            let mut start = 0;
            for end in at_depth_0(arguments, TokenKind::Comma)
                .into_iter()
                .chain([arguments.len()])
            {
                let argument = &arguments[start..end];
                // A value, such as a length, owns nothing.
                if !matches!(argument.first(), Some((TokenKind::Int(_), _))) {
                    self.add(items, module, argument);
                }
                start = end + 1;
            }
        }
        if matches!(path.as_slice(), [name] if self.parameters.contains(name)) {
            return;
        }
        match items.path(module, &path) {
            Some((declaration, [])) => self.add_named(items, declaration, written),
            // A name no module declares is the compiler's own (`usize`,
            // `str`), or `StrBuf`, which std declares. Any other is a type
            // parameter.
            None if path.len() == 1 && is_builtin_type_name(text) => {}
            None if path.len() == 1 && items.std_type(text).is_some() => {
                let declaration = items.std_type(text).expect("found above");
                self.add_type(items, declaration);
            }
            _ => {
                self.opaque.insert(spelled(written));
            }
        }
    }

    /// What `written` names: a type, another name for one, or the function
    /// that builds one.
    fn add_named(
        &mut self,
        items: &Items<'a>,
        declaration: &'a ResolvedDeclaration,
        written: &Tokens<'_>,
    ) {
        let in_std = declaration
            .location
            .and_then(|(file, ..)| items.analysis.file(file))
            .is_some_and(|info| info.is_std);
        match declaration.id.kind {
            "struct" | "enum" => self.add_type(items, declaration),
            "const" => {
                let named = declaration
                    .types
                    .iter()
                    .find_map(|(slot, shape)| match shape {
                        ResolvedTypeShape::Named(id) if *slot == ResolvedTypeSlot::ConstValue => {
                            items.declaration(id)
                        }
                        _ => None,
                    });
                let value = items
                    .node(declaration)
                    .filter(|node| node.kind() == SyntaxKind::Const)
                    .and_then(|node| {
                        child_nodes(node)
                            .filter(|child| child.kind() != SyntaxKind::Type)
                            .last()
                    });
                match (named, value) {
                    (Some(named), _) => self.add_type(items, named),
                    _ if in_std => {}
                    // `const Ids = std.ArrayBuf(D);`, written there.
                    (None, Some(value)) => {
                        self.add(items, &declaration.id.module, &tokens_of(value));
                    }
                    (None, None) => {
                        self.opaque.insert(spelled(written));
                    }
                }
            }
            // The structs std's type functions build release their memory and
            // drop what they hold, which the arguments name.
            "function" if in_std => {}
            "function" if self.looked_through(items, declaration) => {}
            _ => {
                self.opaque.insert(spelled(written));
            }
        }
    }

    /// Add what the struct or enum that a type function of the program ends
    /// in holds, as in `fn Box(comptime T: type) -> type { struct { v: T } }`.
    /// False when its body ends in anything else, or the type has a `drop fn`.
    fn looked_through(&mut self, items: &Items<'a>, declaration: &'a ResolvedDeclaration) -> bool {
        let Some(node) = items
            .node(declaration)
            .filter(|node| node.kind() == SyntaxKind::Function)
        else {
            return false;
        };
        let Some(built) = child_nodes(node)
            .find(|child| child.kind() == SyntaxKind::Block)
            .and_then(block_tail)
        else {
            return false;
        };
        let tokens = tokens_of(built);
        if !matches!(
            tokens.first(),
            Some((TokenKind::Struct | TokenKind::Enum, _))
        ) || tokens
            .windows(2)
            .any(|pair| pair[0].1 == "drop" && pair[1].0 == TokenKind::Fn)
        {
            return false;
        }
        if !self.seen.insert(&declaration.id) {
            return true;
        }
        let outer = std::mem::take(&mut self.parameters);
        self.parameters = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::Param)
            .filter_map(|param| param.tokens().find(is_ident))
            .map(|name| name.text())
            .collect();
        for member in descendants(built)
            .into_iter()
            .filter(|node| matches!(node.kind(), SyntaxKind::Field | SyntaxKind::Variant))
        {
            for written in child_nodes(member).filter(|child| child.kind() == SyntaxKind::Type) {
                self.add(items, &declaration.id.module, &tokens_of(written));
            }
        }
        self.parameters = outer;
        true
    }

    fn add_type(&mut self, items: &Items<'a>, declaration: &'a ResolvedDeclaration) {
        if !self.types.insert(&declaration.id) {
            return;
        }
        let Some(node) = items.node(declaration) else {
            self.opaque.insert(declaration.id.name.to_string());
            return;
        };
        let members = child_nodes(node)
            .filter(|child| matches!(child.kind(), SyntaxKind::Field | SyntaxKind::Variant));
        for (index, member) in members.enumerate() {
            let types = child_nodes(member).filter(|child| child.kind() == SyntaxKind::Type);
            for (position, written) in types.enumerate() {
                let slot = match member.kind() {
                    SyntaxKind::Field => ResolvedTypeSlot::Field(index as u32),
                    _ => ResolvedTypeSlot::VariantPayload {
                        variant: index as u32,
                        position: position as u32,
                    },
                };
                self.add_slot(items, declaration, slot, written);
            }
        }
    }
}

/// The declared types a value of a type of `shape` holds directly; `None` where
/// the shape does not say.
fn held_by<'a>(
    items: &Items<'a>,
    shape: &ResolvedTypeShape,
) -> Option<Vec<&'a ResolvedDeclaration>> {
    match shape {
        ResolvedTypeShape::Named(id) => Some(vec![items.declaration(id)?]),
        ResolvedTypeShape::Array(element) => held_by(items, element),
        // What it points to is not its own.
        ResolvedTypeShape::Pointer(_)
        | ResolvedTypeShape::Slice(_)
        | ResolvedTypeShape::Function(..)
        | ResolvedTypeShape::Builtin => Some(Vec::new()),
        // Which generic built it is in the source only.
        ResolvedTypeShape::Generic(_) | ResolvedTypeShape::Other => None,
    }
}

/// The destructor that evaluating `node`, written in `module`, runs for a
/// struct literal it takes a field of: `D { n: 1 }.n` drops the rest.
pub(super) fn discarded(items: &Items<'_>, module: &str, node: SyntaxNode<'_>) -> Option<String> {
    descendants(node)
        .into_iter()
        .filter(|node| node.kind() == SyntaxKind::FieldAccess)
        .filter_map(|access| {
            std::iter::successors(child_nodes(access).next(), |node| {
                let inside = node.kind() == SyntaxKind::Paren;
                inside.then(|| child_nodes(*node).next()).flatten()
            })
            .find(|node| node.kind() == SyntaxKind::StructLit)
        })
        .find_map(|literal| Owned::built(items, module, literal).destructor(items))
}

pub(super) fn is_linear(node: SyntaxNode<'_>) -> bool {
    direct_tokens(node).any(|token| token.kind() == TokenKind::Linear)
}

fn spelled(written: &Tokens<'_>) -> String {
    let text = written.iter().map(|(_, text)| *text).collect::<String>();
    text.replace(',', ", ")
}

/// Where `wanted` is in `written` outside any parentheses and brackets.
fn at_depth_0(written: &Tokens<'_>, wanted: TokenKind) -> Vec<usize> {
    let mut depth = 0usize;
    let mut found = Vec::new();
    for (index, (kind, _)) in written.iter().enumerate() {
        match kind {
            TokenKind::LParen | TokenKind::LBracket => depth += 1,
            TokenKind::RParen | TokenKind::RBracket => depth = depth.saturating_sub(1),
            kind if depth == 0 && *kind == wanted => found.push(index),
            _ => {}
        }
    }
    found
}
