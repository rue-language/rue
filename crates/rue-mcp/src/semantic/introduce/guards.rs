//! What the conditions around an expression say of a value where the
//! expression is evaluated.
//!
//! In `if t.kind == INT { .. }` the kind is INT. A set of values is kept as
//! the values that are in it or as those that are not, so nothing said is
//! every value, and each condition can only take some away.

use super::*;

/// A set of constants, by their value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Values {
    Only(BTreeSet<String>),
    AllBut(BTreeSet<String>),
}

impl Values {
    pub(super) fn any() -> Self {
        Self::AllBut(BTreeSet::new())
    }

    pub(super) fn none() -> Self {
        Self::Only(BTreeSet::new())
    }

    pub(super) fn one(value: String) -> Self {
        Self::Only(BTreeSet::from([value]))
    }

    pub(super) fn is_any(&self) -> bool {
        *self == Self::any()
    }

    pub(super) fn contains(&self, value: &str) -> bool {
        match self {
            Self::Only(values) => values.contains(value),
            Self::AllBut(values) => !values.contains(value),
        }
    }

    pub(super) fn not(self) -> Self {
        match self {
            Self::Only(values) => Self::AllBut(values),
            Self::AllBut(values) => Self::Only(values),
        }
    }

    pub(super) fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::Only(one), Self::Only(other)) => Self::Only(&one & &other),
            (Self::AllBut(one), Self::AllBut(other)) => Self::AllBut(&one | &other),
            (Self::Only(only), Self::AllBut(but)) | (Self::AllBut(but), Self::Only(only)) => {
                Self::Only(&only - &but)
            }
        }
    }

    pub(super) fn or(self, other: Self) -> Self {
        self.not().and(other.not()).not()
    }

    /// Whether a value may be in both.
    pub(super) fn meets(&self, other: &Self) -> bool {
        self.clone().and(other.clone()) != Self::none()
    }
}

/// Something that is so wherever an expression is evaluated.
pub(super) enum Fact<'t> {
    /// This condition holds, or does not.
    Is(SyntaxNode<'t>, bool),
    /// The value of the first was taken by this arm of a `match`.
    Taken(SyntaxNode<'t>, SyntaxNode<'t>),
}

/// The facts that the code around `node`, up to its function, gives.
pub(super) fn facts<'t>(node: SyntaxNode<'t>) -> Vec<Fact<'t>> {
    let mut facts = Vec::new();
    let mut child = node;
    while let Some(parent) = child.parent() {
        let mut parts = child_nodes(parent);
        match parent.kind() {
            SyntaxKind::If => {
                let (condition, then) = (parts.next(), parts.next());
                if let Some(condition) = condition.filter(|condition| *condition != child) {
                    facts.push(Fact::Is(condition, then == Some(child)));
                }
            }
            SyntaxKind::While => {
                let condition = parts.next().filter(|condition| *condition != child);
                facts.extend(condition.map(|condition| Fact::Is(condition, true)));
            }
            SyntaxKind::Binary => {
                let first = parts.next().filter(|first| *first != child);
                match (first, operator(parent).as_deref()) {
                    (Some(first), Some("&&")) => facts.push(Fact::Is(first, true)),
                    (Some(first), Some("||")) => facts.push(Fact::Is(first, false)),
                    _ => {}
                }
            }
            SyntaxKind::Match if child.kind() == SyntaxKind::MatchArm => {
                facts.extend(parts.next().map(|value| Fact::Taken(value, child)));
            }
            SyntaxKind::Block => {
                for before in parts.take_while(|before| *before != child) {
                    let before = match before.kind() {
                        SyntaxKind::ExprStatement => child_nodes(before).next().unwrap_or(before),
                        _ => before,
                    };
                    if before.kind() != SyntaxKind::If {
                        continue;
                    }
                    let mut parts = child_nodes(before);
                    let (Some(condition), Some(then)) = (parts.next(), parts.next()) else {
                        continue;
                    };
                    let otherwise = parts.next().is_some_and(leaves_block);
                    if leaves_block(then) != otherwise {
                        facts.push(Fact::Is(condition, otherwise));
                    }
                }
            }
            SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::Test | SyntaxKind::DropFn => {
                break;
            }
            _ => {}
        }
        child = parent;
    }
    facts
}

/// Whether nothing after `node`, a statement or a block, is evaluated.
fn leaves_block(node: SyntaxNode<'_>) -> bool {
    match node.kind() {
        SyntaxKind::Jump => true,
        SyntaxKind::Block | SyntaxKind::ExprStatement => {
            child_nodes(node).last().is_some_and(leaves_block)
        }
        SyntaxKind::If => {
            let branches = child_nodes(node).skip(1).collect::<Vec<_>>();
            branches.len() == 2 && branches.into_iter().all(leaves_block)
        }
        _ => false,
    }
}

/// Whether `other` is evaluated only when `node` is, in the same run of their
/// function: it is in the innermost branch that `node` is in, with no way out
/// between the two.
pub(super) fn goes_with(other: SyntaxNode<'_>, node: SyntaxNode<'_>) -> bool {
    let mut branch = node;
    let mut condition = None;
    while let Some(parent) = branch.parent() {
        let first = child_nodes(parent).next();
        let optional = match parent.kind() {
            SyntaxKind::If => {
                condition = first;
                first != Some(branch)
            }
            SyntaxKind::While | SyntaxKind::For => first != Some(branch),
            SyntaxKind::Binary => {
                first != Some(branch) && matches!(operator(parent).as_deref(), Some("&&" | "||"))
            }
            SyntaxKind::Match => first != Some(branch),
            SyntaxKind::Root => return false,
            SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::Test | SyntaxKind::DropFn => {
                true
            }
            _ => false,
        };
        if optional {
            break;
        }
        condition = None;
        branch = parent;
    }
    let (outer, at) = (branch.text_range(), node.text_range());
    let range = other.text_range();
    // `if id != NONE { text(id) }`.
    let tested = condition.is_some_and(|condition| {
        consumer(other).is_some_and(|(parent, _)| parent == condition)
            && matches!(operator(condition).as_deref(), Some("==" | "!="))
    });
    if tested {
        return true;
    }
    if range.start < outer.start || range.end > outer.end {
        return false;
    }
    // One after `node` is evaluated after it.
    range.start >= at.start
        || !descendants(branch).into_iter().any(|jump| {
            let jump = matches!(jump.kind(), SyntaxKind::Jump).then(|| jump.text_range());
            jump.is_some_and(|jump| jump.start >= range.end && jump.end <= at.start)
        })
}
