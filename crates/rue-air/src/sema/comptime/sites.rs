//! Evaluation sites, diagnostic sites, identity, and the environment.

use super::*;

/// The semantic operation whose source occurrence is being resolved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeSiteKind {
    Intrinsic,
    Import,
    EnumVariant,
    Member,
}

/// Controls whether a comptime method receiver is evaluated as a semantic
/// value before callable admission. Ordinary body probing keeps the historical
/// path-only behavior; durable declaration hosts can opt into receiver
/// evaluation for exact module-receiver identity and diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeMethodReceiverPolicy {
    SyntacticModulePath,
    EvaluateReceiver,
}

/// An engine-owned semantic site identity. The owning program, operation kind,
/// and source-order occurrence make equal instruction indices and spans from
/// different programs distinct without exposing an instruction reference to a
/// host.
#[derive(Debug, Clone)]
pub struct ComptimeSite<P> {
    pub(super) program: P,
    pub(super) kind: ComptimeSiteKind,
    pub(super) occurrence: u32,
    pub(super) span: Span,
}

/// What an integer operation's result was computed from, handed to
/// `ComptimeHost::finish_arith` with the result: the operand values in
/// source order, and whether the operation's context gave it an integer type
/// (a declared result type or the host's expression type). Evaluation never
/// depends on it. A host may read it to name the result in a later
/// diagnostic: the durable declaration host names an operation on untyped
/// literals alone `{integer}`, as the body path does (RUE-2668).
#[derive(Debug, Clone, Copy)]
pub struct ComptimeArithOperands<'a, V> {
    pub operands: &'a [&'a V],
    pub contextual_type: bool,
}

/// The exact owning program and source range for an engine-created diagnostic.
/// Unlike `ComptimeSite`, this carries no semantic occurrence classification:
/// terminal hooks need only the active program and the span supplied by the
/// engine.
#[derive(Debug, Clone)]
pub struct ComptimeDiagnosticSite<P> {
    pub(super) program: P,
    pub(super) span: Span,
}

impl<P> ComptimeDiagnosticSite<P> {
    /// Constructs the producer-keyed site for the active engine frame.
    ///
    /// Kept private so hosts cannot manufacture a site for an unrelated
    /// program authority.
    pub(super) fn new(program: P, span: Span) -> Self {
        Self { program, span }
    }

    pub fn program(&self) -> &P {
        &self.program
    }

    pub fn span(&self) -> Span {
        self.span
    }
}

impl<P: Clone> ComptimeSite<P> {
    /// Constructs a semantic site from an operation kind and source-order
    /// occurrence. The occurrence is never an instruction reference.
    pub fn from_occurrence(
        program: P,
        kind: ComptimeSiteKind,
        occurrence: u32,
        span: Span,
    ) -> Self {
        Self::new(program, kind, occurrence, span)
    }

    /// Constructs an import site from its semantic source-order occurrence.
    ///
    /// The occurrence is an operation-order fact, not an `InstRef`; callers
    /// must obtain it from the owning program's semantic import metadata.
    pub fn from_import_occurrence(program: P, occurrence: u32, span: Span) -> Self {
        Self::from_occurrence(program, ComptimeSiteKind::Import, occurrence, span)
    }

    pub(super) fn new(program: P, kind: ComptimeSiteKind, occurrence: u32, span: Span) -> Self {
        Self {
            program,
            kind,
            occurrence,
            span,
        }
    }

    pub fn program(&self) -> &P {
        &self.program
    }

    pub fn kind(&self) -> ComptimeSiteKind {
        self.kind
    }

    /// Source-order occurrence within the semantic operation kind. This is
    /// never an RIR index and cannot be used to retrieve an instruction.
    pub fn occurrence(&self) -> u32 {
        self.occurrence
    }

    pub fn span(&self) -> Span {
        self.span
    }
}

pub trait ComptimeName: Clone + Eq + Hash {}

pub trait ComptimeFile: Clone + Eq + Hash {}

pub trait ComptimeIdentity: Clone {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComptimeAnonymousKind {
    Struct,
    Enum,
}

/// Lexical classification supplied with a named array-length lookup.
///
/// The engine owns precedence and the ordinary host may deliberately ignore
/// this durable-only fact while retaining its historical substitution input.
pub enum ComptimeArrayLengthBinding<V> {
    /// A lexical value, including non-integers. The host owns the semantic
    /// conversion; the engine must not discard the value before lookup.
    LocalValue(V),
    Shadowed,
    RuntimeDependent,
    Unbound,
}

/// The nearest lexical binding visible to a canonical comptime evaluation.
/// A type alias and a runtime value with the same source name are distinct
/// facts; callers must not merge their membership into a boolean set because
/// doing so loses shadowing order.
#[derive(Debug, Clone)]
pub enum ComptimeLocalBinding<T> {
    Type(T),
    Runtime,
}

/// Lexical and substitution state shared by the canonical comptime engine.
/// Name and file identities are supplied by the host; the evaluator does not
/// depend on the local interner or file-id representation.
pub struct ComptimeEnv<'a, V, T, N, F, I>
where
    V: ComptimeValue<Type = T>,
    T: ComptimeType,
    N: ComptimeName,
    F: ComptimeFile,
    I: ComptimeIdentity,
{
    pub canonical_identity: Option<I>,
    pub type_subst: AHashMap<N, T>,
    pub value_subst: AHashMap<N, V>,
    pub resolved_types: Option<&'a AHashMap<InstRef, T>>,
    pub runtime_local_names: AHashSet<N>,
    /// Optional persistent membership view supplied by staged inference. It
    /// keeps the canonical evaluator from flattening a lexical checkpoint;
    /// ordinary comptime frames continue to use `runtime_local_names`.
    pub runtime_local_name_membership: Option<std::sync::Arc<dyn Fn(&N) -> bool + 'a>>,
    /// Optional persistent lexical binding lookup supplied by staged
    /// inference. Unlike runtime-name membership this preserves the nearest
    /// binding's kind, so aliases can shadow runtime names and vice versa.
    pub local_binding_membership:
        Option<std::sync::Arc<dyn Fn(&N) -> Option<ComptimeLocalBinding<T>> + 'a>>,
    /// Optional capture projection for structured anonymous types. It walks
    /// the same persistent lexical checkpoint as `local_binding_membership`,
    /// but is invoked only at a capture boundary rather than per name lookup.
    pub local_binding_capture:
        Option<std::sync::Arc<dyn Fn() -> Vec<(N, ComptimeLocalBinding<T>)> + 'a>>,
    /// Optional lookup of the runtime locals that are modules (`let m =
    /// @import("x.rue")`), supplied by body analysis. A module path rooted
    /// at one resolves from its module rather than being shadowed by it
    /// (spec 10.4:1, RUE-2426).
    pub local_module_membership: Option<std::sync::Arc<dyn Fn(&N) -> Option<T> + 'a>>,
    pub runtime_binding_names: AHashSet<N>,
    pub locals: AHashMap<N, V>,
    /// The expression-local `let` bindings whose initializer is a module path
    /// (`let m = lib;`), each with its module-typed substitution, for a host
    /// that reaches modules syntactically. They sit at the lexical level of
    /// `locals`, and a name is in at most one of the two: a later `let`
    /// rebinds it in whichever its initializer belongs to. A module path
    /// rooted at one resolves from its module, and the name is never a
    /// compile-time value (spec 10.4:1, RUE-2445).
    pub local_modules: AHashMap<N, T>,
    pub const_module_members: AHashMap<InstRef, V>,
    pub defining_file: Option<F>,
    /// Expected result for the active frame. This is deliberately carried in
    /// the environment rather than keyed by program so concurrent/nested
    /// instantiations cannot observe one another's integer context.
    pub expected_result: Option<T>,
    /// The declared type of each expression-local `let` binding that carries
    /// one: an annotated integer or float binding, or an unannotated one
    /// bound to an operation that carries a declared integer type. An
    /// integer binding's value stays untyped; this map is the type a region
    /// of operators that reads it is evaluated and range-checked at, and the
    /// type every other operand of that region must have (RUE-2353,
    /// RUE-2617).
    pub declared_integer_locals: AHashMap<N, T>,
    /// The integer operations of the arithmetic regions being evaluated,
    /// each with the declared type its result must fit, or `None` when its
    /// region is not checked. A region is the arithmetic and comparison
    /// operators connected to one root; see `ComptimeEngine::declared_region`.
    pub declared_integer_checks: AHashMap<InstRef, Option<T>>,
    /// The declared type of the region each operation being evaluated
    /// belongs to, when its leftmost declared local gives it one: every
    /// operand of the operation must have that type (RUE-2617).
    pub declared_region_types: AHashMap<InstRef, T>,
    /// The arm each `if` or `match` last evaluated in this frame selected
    /// (a `match` arm that binds a pattern name is left out), and whether
    /// that selection is one run time makes at compile time too (4.14:19):
    /// in a specialization with comptime value parameters, over a condition
    /// that reads no `let` local. Only then is an arm that was not selected
    /// left out of the expression's type (RUE-2617).
    pub selected_arms: AHashMap<InstRef, (InstRef, bool)>,
    /// The names in [`Self::locals`] that a `let` or a pattern bound in the
    /// current scope. A host may also bind a comptime parameter as a local;
    /// a name in this set is a binding even when it shares a parameter's
    /// name, so reading it is a local read (RUE-2617).
    pub bound_locals: AHashSet<N>,
    /// The declared type the next evaluated expression's value takes: a
    /// structural literal's slot, a `let` annotation, a call argument's
    /// parameter or a call's return type. It flows only into the result
    /// positions of that expression (a block's tail, a branch's or match
    /// arm's body, a nested `comptime`), where a float literal is held to
    /// the finite-literal rule of spec 3.12:10 at its own span, as the body
    /// type checker holds it. Unlike `expected_result`, which is only a
    /// width hint, it is set immediately before the one evaluation it
    /// types and taken by that evaluation, so an operand never inherits it.
    pub literal_type: Option<T>,
}

impl<'a, V, T, N, F, I> ComptimeEnv<'a, V, T, N, F, I>
where
    V: ComptimeValue<Type = T>,
    T: ComptimeType,
    N: ComptimeName,
    F: ComptimeFile,
    I: ComptimeIdentity,
{
    pub(crate) fn substs_with_locals(&self) -> (AHashMap<N, T>, AHashMap<N, V>) {
        let mut type_subst = self.type_subst.clone();
        let mut value_subst = self.value_subst.clone();
        if let Some(capture) = &self.local_binding_capture {
            for (name, binding) in capture() {
                match binding {
                    ComptimeLocalBinding::Type(ty) => {
                        type_subst.insert(name.clone(), ty);
                        value_subst.remove(&name);
                    }
                    ComptimeLocalBinding::Runtime => {
                        type_subst.remove(&name);
                        value_subst.remove(&name);
                    }
                }
            }
        }
        for (name, module) in &self.local_modules {
            type_subst.insert(name.clone(), module.clone());
            value_subst.remove(name);
        }
        for (name, val) in &self.locals {
            // A module value bound by a block-local `let` is a path root,
            // as a module-typed substitution (RUE-2445).
            if let Some(t) = val.as_type().or_else(|| val.as_module_root()) {
                type_subst.insert(name.clone(), t);
                value_subst.remove(name);
            } else if val.eligible_for_comptime_capture() {
                value_subst.insert(name.clone(), val.clone());
                type_subst.remove(name);
            } else {
                value_subst.remove(name);
                type_subst.remove(name);
            }
        }
        (type_subst, value_subst)
    }

    pub fn new() -> Self {
        Self {
            canonical_identity: None,
            type_subst: AHashMap::new(),
            value_subst: AHashMap::new(),
            resolved_types: None,
            runtime_local_names: AHashSet::new(),
            runtime_local_name_membership: None,
            local_binding_membership: None,
            local_binding_capture: None,
            local_module_membership: None,
            runtime_binding_names: AHashSet::new(),
            locals: AHashMap::new(),
            local_modules: AHashMap::new(),
            const_module_members: AHashMap::new(),
            defining_file: None,
            expected_result: None,
            declared_integer_locals: AHashMap::new(),
            declared_integer_checks: AHashMap::new(),
            declared_region_types: AHashMap::new(),
            selected_arms: AHashMap::new(),
            bound_locals: AHashSet::new(),
            literal_type: None,
        }
    }

    pub fn with_subst(type_subst: &AHashMap<N, T>, value_subst: &AHashMap<N, V>) -> Self {
        Self {
            canonical_identity: None,
            type_subst: type_subst.clone(),
            value_subst: value_subst.clone(),
            resolved_types: None,
            runtime_local_names: AHashSet::new(),
            runtime_local_name_membership: None,
            local_binding_membership: None,
            local_binding_capture: None,
            local_module_membership: None,
            runtime_binding_names: AHashSet::new(),
            locals: AHashMap::new(),
            local_modules: AHashMap::new(),
            const_module_members: AHashMap::new(),
            defining_file: None,
            expected_result: None,
            declared_integer_locals: AHashMap::new(),
            declared_integer_checks: AHashMap::new(),
            declared_region_types: AHashMap::new(),
            selected_arms: AHashMap::new(),
            bound_locals: AHashSet::new(),
            literal_type: None,
        }
    }

    pub(crate) fn is_runtime_local_name(&self, name: &N) -> bool {
        self.runtime_local_names.contains(name)
            || self
                .runtime_local_name_membership
                .as_ref()
                .is_some_and(|membership| membership(name))
            || self
                .local_binding_membership
                .as_ref()
                .and_then(|membership| membership(name))
                .is_some_and(|binding| matches!(binding, ComptimeLocalBinding::Runtime))
    }
}

impl<'a, V, T, N, F, I> Default for ComptimeEnv<'a, V, T, N, F, I>
where
    V: ComptimeValue<Type = T>,
    T: ComptimeType,
    N: ComptimeName,
    F: ComptimeFile,
    I: ComptimeIdentity,
{
    fn default() -> Self {
        Self::new()
    }
}
