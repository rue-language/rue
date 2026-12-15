//! What a use does to the place it names, beyond what the compiler records.
//!
//! The compiler records the target of `a.b += 1` as a read of `b`, and so a
//! place lent `inout`, or one that only a part of is assigned. The code
//! around the name says which of them it is.

use super::*;
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Written {
    /// `a.b += 1`: read, then written.
    Updated,
    /// `a.b.c = 1` or `a.b[i] = 1`, for `b`; `read` with `+=`.
    Part { read: bool },
    /// Lent `inout`, or a part of it is: the callee may write it.
    Lent,
}

impl Written {
    /// The role `references` shows.
    pub(super) fn role(self) -> &'static str {
        match self {
            Self::Updated => "update",
            Self::Part { .. } => "part",
            Self::Lent => "inout",
        }
    }

    /// What a row among the writes says of it.
    pub(super) fn note(self) -> Option<&'static str> {
        match self {
            Self::Updated => None,
            Self::Part { .. } => Some("a part of it"),
            Self::Lent => Some("lent inout: may write"),
        }
    }

    pub(super) fn reads(self) -> bool {
        matches!(self, Self::Updated | Self::Part { read: true })
    }
}

pub(super) struct Writes<'a> {
    analysis: &'a Analysis,
    /// What each call calls, by where its name is written.
    callees: HashMap<(u32, u32), &'a ResolvedUseTarget>,
    /// The names of methods that take `inout self`, for the calls of which
    /// the compiler records no use.
    changing: OnceCell<HashSet<&'a str>>,
}

impl<'a> Writes<'a> {
    pub(super) fn new(analysis: &'a Analysis) -> Self {
        let calls = analysis.sites.iter().filter(|site| site.role == "call");
        Self {
            analysis,
            callees: calls
                .map(|site| ((site.file, site.start), &site.target))
                .collect(),
            changing: OnceCell::new(),
        }
    }

    /// How the code at `site`, recorded as a read, writes what it names.
    pub(super) fn of(&self, site: &Site) -> Option<Written> {
        if site.role != "read" || !site.exact || site.shorthand {
            return None;
        }
        let tree = self.analysis.file(site.file)?.tree()?;
        let mut node = tree.token_at_offset(site.start)?.parent();
        let mut part = false;
        loop {
            let parent = node.parent()?;
            if child_nodes(parent).next() != Some(node) || parent.kind() == SyntaxKind::ArgList {
                return lent(tree, parent, node).then_some(Written::Lent);
            }
            match parent.kind() {
                SyntaxKind::Paren => {}
                SyntaxKind::FieldAccess | SyntaxKind::Index => part = true,
                SyntaxKind::MethodCall => {
                    if self.changes_receiver(site.file, parent) {
                        return Some(Written::Lent);
                    }
                    // An accessor's result is a place in its receiver.
                    part = true;
                }
                SyntaxKind::Assign => {
                    let plain = direct_tokens(parent).any(|token| token.kind() == TokenKind::Eq);
                    return match (part, plain) {
                        (true, plain) => Some(Written::Part { read: !plain }),
                        (false, false) => Some(Written::Updated),
                        (false, true) => None,
                    };
                }
                _ => return lent(tree, parent, node).then_some(Written::Lent),
            }
            node = parent;
        }
    }

    /// Whether the method that `call` calls takes `inout self`.
    fn changes_receiver(&self, file: u32, call: SyntaxNode<'_>) -> bool {
        let Some((start, end)) = name_before(call, is_arg_list) else {
            return false;
        };
        let declared = self
            .callees
            .get(&(file, start))
            .and_then(|target| self.analysis.declaration_names.get(target));
        if let Some((file, start, _)) = declared
            && let Some(tree) = self.analysis.file(*file).and_then(FileInfo::tree)
            && let Some(name) = tree.token_at_offset(*start)
        {
            return takes_inout_self(tree, name);
        }
        let Some(info) = self.analysis.file(file) else {
            return false;
        };
        let changing = self.changing.get_or_init(|| {
            let trees = self.analysis.files.iter().filter_map(FileInfo::tree);
            trees
                .flat_map(|tree| {
                    let named = tree.root().tokens().filter(is_ident);
                    named.filter(|name| takes_inout_self(tree, *name))
                })
                .map(|name| name.text())
                .collect()
        });
        changing.contains(&info.text()[start as usize..end as usize])
    }
}

/// Whether `node`, a child of `parent`, is written `inout place`, or is the
/// place a pointer to write through is made from.
fn lent(tree: &SyntaxTree, parent: SyntaxNode<'_>, node: SyntaxNode<'_>) -> bool {
    let before = previous_token(tree, node.first_token());
    before.is_some_and(|token| token.kind() == TokenKind::Inout)
        || std::iter::successors(Some(parent), |node| node.parent())
            .take(2)
            .find(|node| node.kind() == SyntaxKind::Intrinsic)
            .is_some_and(|call| code_name(call) == "raw_mut")
}

/// The name of an intrinsic, without its `@`.
fn code_name(call: SyntaxNode<'_>) -> &str {
    call.tokens()
        .take(2)
        .map(|token| token.text().trim_start_matches('@'))
        .find(|text| !text.is_empty())
        .unwrap_or("")
}

/// Whether `name` is declared as `fn name(inout self`.
fn takes_inout_self(tree: &SyntaxTree, name: SyntaxToken<'_>) -> bool {
    let wanted = [TokenKind::LParen, TokenKind::Inout, TokenKind::SelfValue];
    let mut token = name;
    previous_token(tree, name).is_some_and(|before| before.kind() == TokenKind::Fn)
        && wanted.into_iter().all(|kind| {
            next_token(tree, token).is_some_and(|next| {
                token = next;
                next.kind() == kind
            })
        })
}
