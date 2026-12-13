//! Frames, outcomes, traps, patterns, and call admission records.

use super::*;

/// One child position of a structural literal, named by the engine so a host
/// can report the type declared for it. A child is evaluated against its own
/// slot's type, never the type of the literal that contains it: the inner
/// `[1, 2]` of `[[1, 2], [3, 4]]` at `[[i32; 2]; 2]` fills an `[i32; 2]`
/// element, and the `[1, 3]` of `S { a: [1, 3] }` fills the field `a`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeChildSlot<'a, N> {
    /// An element of an array literal or of an array-repeat literal.
    ArrayElement,
    /// The named field of a struct literal.
    Field(&'a N),
    /// The payload position `index` of the named enum variant.
    EnumPayload { variant: &'a N, index: usize },
}

/// The source shape of a structural literal, named by the engine before any
/// child reduces so a host can hold it to its type's declaration as the body
/// type checker does: every field of a struct literal named once and none
/// left out, and an enum variant that exists with as many payloads as it
/// declares (RUE-2407).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeLiteralShape<'a, N> {
    /// The field names of a struct literal, in source order.
    Struct { fields: &'a [N] },
    /// The variant a payload constructor or a bare variant path names, and
    /// the number of payloads it supplies (zero for a bare path).
    EnumVariant { variant: &'a N, payloads: usize },
    /// The number of elements of an array literal, admitted against the
    /// array type its position declares.
    Array { len: u64 },
}

/// Where a host reports a structural literal's failure relative to the
/// type checks of the literal's children. The body type checker reports a
/// child's type mismatch before the literal's structural errors, and those
/// before a child's range, finite-literal or evaluation errors (RUE-2407).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeFailureOrder {
    /// Reported as it happens.
    Immediate,
    /// A type check: a child's is reported as it happens, ahead of any held
    /// failure; the literal's own, made before its children reduce, is held
    /// until theirs have run.
    TypeCheck,
    /// Held until every sibling's type check has run, then reported if no
    /// sibling reported one first.
    AfterTypeChecks,
}

/// The failures a structural literal holds while its children reduce. A
/// child's type check is reported as it happens. The literal's own type
/// check against its position, made before any child reduces, is held
/// until every child's type check has run, and is reported ahead of any
/// failure held per [`ComptimeFailureOrder::AfterTypeChecks`], of which the
/// first wins: the body type checker reports a child's type mismatch, then
/// the literal's, then the literal's structure, then the rest (RUE-2407).
#[derive(Debug)]
pub(crate) struct ComptimeChildOrder<V, F> {
    held_type_check: Option<ComptimeOutcome<V, F>>,
    held: Option<ComptimeOutcome<V, F>>,
}

impl<V, F> Default for ComptimeChildOrder<V, F> {
    fn default() -> Self {
        Self {
            held_type_check: None,
            held: None,
        }
    }
}

impl<V, F> ComptimeChildOrder<V, F> {
    pub(crate) fn hold(&mut self, outcome: ComptimeOutcome<V, F>) {
        self.held.get_or_insert(outcome);
    }

    /// Hold the literal's own type check until its children's have run.
    pub(crate) fn hold_type_check(&mut self, outcome: ComptimeOutcome<V, F>) {
        self.held_type_check.get_or_insert(outcome);
    }

    /// The literal's reduced children, or the failure it held.
    pub(crate) fn finish<T>(self, values: T) -> ComptimeOutcome<T, F> {
        match self.held_type_check.or(self.held) {
            Some(held) => retype_outcome(held),
            None => ComptimeOutcome::Known(values),
        }
    }
}

/// Carry a non-value outcome over to another value type. A known value has
/// no counterpart and is never passed here.
pub(crate) fn retype_outcome<V, T, F>(outcome: ComptimeOutcome<V, F>) -> ComptimeOutcome<T, F> {
    match outcome {
        ComptimeOutcome::Known(_) | ComptimeOutcome::RuntimeDependent => {
            ComptimeOutcome::RuntimeDependent
        }
        ComptimeOutcome::NotReady => ComptimeOutcome::NotReady,
        ComptimeOutcome::UnsupportedContext => ComptimeOutcome::UnsupportedContext,
        ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
        ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
        ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
    }
}

#[derive(Debug)]
pub struct ComptimeFrame<V, T, N, F, P, I> {
    pub program: P,
    pub body: InstRef,
    pub name: Option<N>,
    pub context: Option<F>,
    pub span: Span,
    pub function_span: Span,
    pub type_bindings: AHashMap<N, T>,
    pub value_bindings: AHashMap<N, V>,
    pub name_bindings: AHashMap<N, N>,
    pub call_identity: Option<I>,
    pub expected_result: Option<T>,
}

impl<V, T, N, F, P, I> ComptimeFrame<V, T, N, F, P, I> {
    pub fn expression(program: P, body: InstRef) -> Self {
        Self {
            program,
            body,
            name: None,
            context: None,
            span: Span::new(0, 0),
            function_span: Span::new(0, 0),
            type_bindings: AHashMap::new(),
            value_bindings: AHashMap::new(),
            name_bindings: AHashMap::new(),
            call_identity: None,
            expected_result: None,
        }
    }

    /// Create a ticket-free root for a callable body whose canonical identity
    /// was already established by the surrounding query. Keeping that root on
    /// the explicit frame stack makes its depth contribution structural.
    pub fn callable_body(program: P, body: InstRef, call_identity: I) -> Self {
        Self {
            call_identity: Some(call_identity),
            ..Self::expression(program, body)
        }
    }
}

#[derive(Debug)]
pub enum ComptimeCallPreparation<V, T, N, File, P, I, Failure, K> {
    /// A completed fact from the evaluation-local memo. This includes
    /// not-ready/runtime-dependent facts and therefore must not be confused
    /// with a cache miss.
    Memoized(ComptimeOutcome<V, Failure>),
    /// A cache miss represented by an owned foreign frame. The engine enters
    /// it and evaluates it; hosts never recursively dispatch its RIR.
    Enter {
        frame: ComptimeFrame<V, T, N, File, P, I>,
        ticket: K,
    },
}

#[derive(Debug)]
pub enum ComptimeOutcome<V, F> {
    Known(V),
    RuntimeDependent,
    NotReady,
    UnsupportedContext,
    Trap(ComptimeTrap),
    HostFailure(F),
    Abort(F),
}

/// A fact produced by the canonical evaluator for a control-flow selector.
/// The index is the source-order arm index, rather than an instruction
/// reference, so the fact remains valid for both inference and semantic AIR
/// emission without exposing the evaluator's traversal state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeSelection {
    Branch { taken: bool },
    Match { arm: usize },
}

impl<V, F> ComptimeOutcome<V, F> {
    pub(crate) fn into_result(self, trap: impl FnOnce(ComptimeTrap) -> F) -> Result<Option<V>, F> {
        match self {
            Self::Known(value) => Ok(Some(value)),
            Self::RuntimeDependent | Self::NotReady | Self::UnsupportedContext => Ok(None),
            Self::Trap(value) => Err(trap(value)),
            Self::HostFailure(error) | Self::Abort(error) => Err(error),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComptimeTrap {
    pub operation: &'static str,
    pub span: Span,
}

pub type ComptimeArgMode = (rue_rir::RirArgMode, Span);

/// A match pattern decoded by the canonical AIR engine into semantic facts.
/// The compact RIR representation, including symbol handles and instruction
/// references used by qualified paths, never crosses the host boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComptimeMatchPattern<N> {
    Wildcard,
    Bool(bool),
    Integer(i128),
    Path {
        module_qualified: bool,
        ctor_qualified: bool,
        type_name: N,
        variant: N,
        binding_count: usize,
        /// Names of payload bindings in source order; `None` marks a non-binding element.
        binding_names: Vec<Option<N>>,
    },
    /// A struct pattern (RUE-2175). Its scrutinee is a struct value, which no
    /// comptime scalar is, so a match containing one is never selected here.
    Struct,
}

/// A semantic reason why the canonical engine cannot reduce an expression.
/// The ordinary host maps every reason to runtime dependence; a durable host
/// can preserve the declaration-time failure associated with the reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeIntegerOperation {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Lt,
    Gt,
    Le,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeUnaryOperation {
    Neg,
    BitNot,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComptimeSemanticRejection<V> {
    ConditionNotBoolean(V),
    ArithmeticOperandNotInteger {
        operation: ComptimeIntegerOperation,
        lhs: V,
        rhs: Option<V>,
    },
    UnaryOperandNotInteger {
        operation: ComptimeUnaryOperation,
        value: V,
    },
    UnaryTypeNotInteger {
        operation: ComptimeUnaryOperation,
        value: V,
    },
    /// A float operand carries a concrete width different from the width the
    /// operation is evaluated at (`f32` beside `f64`): the same mismatch the
    /// body type checker reports, seen from declaration-time evaluation.
    FloatOperandWidthMismatch {
        operation: ComptimeIntegerOperation,
        lhs: V,
        rhs: V,
    },
    /// `%` on floating-point operands, which has no meaning in Rue (ADR-0065
    /// §9; `std.math.rem` is the explicit path).
    FloatRemainder {
        lhs: V,
        rhs: V,
    },
    Assignment,
    AggregateExpression,
    EmptyBlock,
    UnsupportedIntrinsic(String),
    UnsupportedExpression,
    /// An array literal bound by a `let` with no type annotation did not
    /// reduce: the enclosing expected result is only a hint for it, and
    /// when that hint is not an array type the literal's type would come
    /// from the binding's uses, which declaration-time evaluation does not
    /// infer yet (RUE-2352, RUE-2360).
    UnannotatedArrayLet,
}

/// Decode one compact RIR pattern into semantic facts.  Callers supply the
/// owning-program symbol mapping; the pattern itself is never exposed beyond
/// this canonical decoder.
pub fn decode_comptime_match_pattern<N>(
    pattern: &rue_rir::RirPatternView<'_>,
    mut name_from_symbol: impl FnMut(SymbolHandle) -> N,
) -> ComptimeMatchPattern<N> {
    match pattern {
        rue_rir::RirPatternView::Wildcard(_) => ComptimeMatchPattern::Wildcard,
        rue_rir::RirPatternView::Bool(value, _) => ComptimeMatchPattern::Bool(*value),
        rue_rir::RirPatternView::Int {
            value, negative, ..
        } => ComptimeMatchPattern::Integer(if *negative {
            -(*value as i128)
        } else {
            *value as i128
        }),
        rue_rir::RirPatternView::Path {
            module,
            ctor_head,
            type_name,
            variant,
            elements,
            ..
        } => ComptimeMatchPattern::Path {
            module_qualified: module.is_some(),
            ctor_qualified: ctor_head.is_some(),
            type_name: name_from_symbol((*type_name).into()),
            variant: name_from_symbol((*variant).into()),
            binding_count: elements.len(),
            binding_names: elements
                .iter()
                .map(|element| match element {
                    rue_rir::RirPatternElementView::Binding(symbol) => {
                        Some(name_from_symbol(symbol.into()))
                    }
                    rue_rir::RirPatternElementView::Nested(_) => None,
                })
                .collect(),
        },
        rue_rir::RirPatternView::Struct { .. } => ComptimeMatchPattern::Struct,
    }
}

/// The qualified head of a path pattern (`lib.Choice.A`, `Result(i32,
/// i32).Ok`), copied out of its RIR view so the engine can resolve it to a
/// type once the view's borrow has ended (RUE-2637).
#[derive(Clone, Copy)]
pub(super) struct ComptimePatternHead {
    pub(super) module: Option<InstRef>,
    pub(super) ctor_head: Option<InstRef>,
    pub(super) type_name: SymbolHandle,
}

/// The qualified head of one compact RIR path pattern, if it has one. An
/// unqualified head stays a bare name the host resolves.
pub(super) fn comptime_match_pattern_head(
    pattern: &rue_rir::RirPatternView<'_>,
) -> Option<ComptimePatternHead> {
    match pattern {
        rue_rir::RirPatternView::Path {
            module,
            ctor_head,
            type_name,
            ..
        } if module.is_some() || ctor_head.is_some() => Some(ComptimePatternHead {
            module: *module,
            ctor_head: *ctor_head,
            type_name: (*type_name).into(),
        }),
        _ => None,
    }
}

/// An already-evaluated call argument together with the engine-derived fact
/// that its source node was an immediate `UnitConst`. The source instruction
/// and owning program remain engine-private; hosts receive only this semantic
/// provenance alongside the reduced value.
#[derive(Debug, Clone)]
pub struct ComptimeCallArgument<V> {
    pub(super) value: V,
    pub(super) direct_unit_literal: bool,
}

impl<V> ComptimeCallArgument<V> {
    pub fn value(&self) -> &V {
        &self.value
    }

    pub fn is_direct_unit_literal(&self) -> bool {
        self.direct_unit_literal
    }

    pub(super) fn new(value: V, direct_unit_literal: bool) -> Self {
        Self {
            value,
            direct_unit_literal,
        }
    }
}

pub struct ComptimeCallAdmission<A, N> {
    pub name: N,
    pub payload: A,
}
