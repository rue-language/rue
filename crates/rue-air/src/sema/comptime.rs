//! Host-generic canonical compile-time evaluator.
//!
//! This module owns every recursive RIR edge for compile-time evaluation. Hosts
//! provide semantic facts and side effects through named hooks; they never walk
//! child instructions or invoke another evaluator.

use ahash::{AHashMap, AHashSet};
use rue_rir::{
    InstData, InstRef, RepeatCount, Rir, RirCallArgsRange, RirMatchArmsRange, SymbolHandle,
    ValidatedRir,
};
use rue_span::Span;
use std::borrow::Cow;
use std::hash::Hash;
use std::sync::Arc;

use super::aggregate_resolution::{decode_intrinsic_rooted_spine, decode_module_spine};
use crate::integer_semantics::{CheckedIntegerResult, IntegerType};

// Source-level partitions of this one evaluator (RUE-1831), following the
// RUE-1829 `durable_comptime` playbook. The `ComptimeHost` boundary and the
// single recursive `ComptimeEngine` stay here -- they are what the module
// exists for -- along with the two engine-internal control-flow macros, which
// are textually scoped and so must precede their only user. The glob
// re-exports keep every `sema::comptime::…` path and each item's visibility
// exactly as they were.
mod frames;
mod intrinsics;
mod model;
mod registry;
mod sites;
mod structured_type;
mod value_policy;

pub use frames::*;
pub use intrinsics::*;
pub use model::*;
pub use registry::*;
pub use sites::*;
pub use structured_type::*;
pub use value_policy::*;

#[cfg(test)]
mod value_domain_tests;

// The module tree as one string, for the structural guards that used to read
// `include_str!("comptime.rs")` when all of this was one file. Left alone they
// would have kept passing while no longer seeing most of what they guard --
// the vacuous pass RUE-1152 is about.
//
// Two strings, because the split made a distinction the single file could only
// express by string surgery: guards that scan production now say so directly
// instead of carving the test module back out by matching on the text that
// happened to follow it.
#[cfg(test)]
pub(crate) const COMPTIME_PRODUCTION_SOURCE: &str = concat!(
    include_str!("comptime/registry.rs"),
    include_str!("comptime/model.rs"),
    include_str!("comptime/intrinsics.rs"),
    include_str!("comptime/sites.rs"),
    include_str!("comptime/frames.rs"),
    include_str!("comptime/structured_type.rs"),
    include_str!("comptime/value_policy.rs"),
    include_str!("comptime.rs"),
);

/// Production plus the value-domain tests, whose fake host several guards
/// count overrides in.
#[cfg(test)]
pub(crate) const COMPTIME_SOURCE: &str = concat!(
    include_str!("comptime/registry.rs"),
    include_str!("comptime/model.rs"),
    include_str!("comptime/intrinsics.rs"),
    include_str!("comptime/sites.rs"),
    include_str!("comptime/frames.rs"),
    include_str!("comptime/structured_type.rs"),
    include_str!("comptime/value_policy.rs"),
    include_str!("comptime.rs"),
    "\n#[cfg(test)]\nmod value_domain_tests {\n",
    include_str!("comptime/value_domain_tests.rs"),
    "\n}\n",
);
/// Maximum propagated comptime call depth. Depth zero is the root call, and
/// expression recursion does not spend this budget.
pub const MAX_COMPTIME_CALL_DEPTH: usize = 64;

/// Return the selected body only when a comptime-known match can use the
/// pruned semantic path.
///
/// Inference and AIR analysis must agree on this boundary. In particular,
/// integer matches without a wildcard are non-exhaustive and therefore take
/// the ordinary all-arms path so sema can report that error. Recording a
/// selection for such a match would make inference skip the unselected bodies
/// even though AIR analysis still visits them.
pub(crate) fn prunable_match_body(
    rir: &Rir,
    arms: &RirMatchArmsRange,
    selected_arm: usize,
) -> Option<InstRef> {
    let arm_views = rir.match_arms(arms);
    let selected = arm_views.get(selected_arm).map(|(_, body)| body)?;
    let mut has_wildcard = false;
    let mut bool_true_covered = false;
    let mut bool_false_covered = false;
    for (pattern, _) in arm_views.iter() {
        match decode_comptime_match_pattern(&pattern, |_| ()) {
            ComptimeMatchPattern::Wildcard => has_wildcard = true,
            ComptimeMatchPattern::Bool(value) => {
                if value {
                    bool_true_covered = true;
                } else {
                    bool_false_covered = true;
                }
            }
            ComptimeMatchPattern::Integer(_) => {}
            ComptimeMatchPattern::Path { .. } | ComptimeMatchPattern::Struct => return None,
        }
    }
    (has_wildcard || (bool_true_covered && bool_false_covered)).then_some(selected)
}

/// Convert the number of active ancestor calls into the propagated depth of a
/// child call. Root evaluation is depth zero, so its first child is depth one.
#[inline]
pub const fn next_comptime_depth(active_ancestors: usize) -> usize {
    active_ancestors.saturating_add(1)
}

/// Return whether a propagated comptime call depth is beyond the language
/// limit. Depth zero denotes the root call, so the normative boundary itself
/// remains admissible and only the next frame is rejected.
#[inline]
pub const fn comptime_depth_over_limit(depth: usize) -> bool {
    depth > MAX_COMPTIME_CALL_DEPTH
}

/// The one wording for a comptime call that ran past
/// [`MAX_COMPTIME_CALL_DEPTH`] (spec 4.14:18).
///
/// Three independent mechanisms can be the first to observe the same overrun:
/// the engine's own frame stack, the query boundary that re-enters a child
/// comptime-call query, and the body scheduler's specialization frontier. They
/// bound different quantities but enforce one language rule, so which one trips
/// first is an implementation detail of the path a program takes. Spelling the
/// sentence here keeps that detail invisible: the same program cannot be
/// described two ways depending on whether it was reached from a `const`
/// initializer, a `comptime` block, or an ordinary body.
pub fn comptime_depth_exceeded_reason(name: &str) -> String {
    format!(
        "specialization of '{name}' exceeded the maximum nesting depth ({MAX_COMPTIME_CALL_DEPTH}); is a comptime-recursive function missing a compile-time-known base case, or a generic function recursively instantiating itself with new types?"
    )
}

/// The one wording for a comptime call that is required to evaluate itself
/// (spec 4.14:18a).
///
/// A call whose reduction demands the very same call with the very same
/// compile-time arguments is a cycle, not an overrun: no depth budget, however
/// large, would let it finish, and reporting a nesting depth invites the
/// reader to look for a runaway argument that is not there.
pub fn comptime_call_cycle_reason(name: &str) -> String {
    format!(
        "specialization of '{name}' depends on its own result: reducing this call with these compile-time arguments requires that same call, so the recursion has no base case to start from"
    )
}

/// A dotted module path decoded by `ComptimeEngine::decode_module_path`:
/// the accessing file, the module a local binding of the root holds (`None`
/// when the root is a module binding of that file), and every segment,
/// root included.
struct DecodedModulePath<F, N, T> {
    file: F,
    root_module: Option<T>,
    segments: Vec<N>,
}

/// Both operands of a binary arithmetic or ordering operation, classified by
/// the value domain they were reduced to.
/// A leaf of an arithmetic region whose type run time fixes before the
/// region is typed: a local of declared type, or a float literal.
#[derive(Clone)]
enum DeclaredLeaf<T> {
    Declared(T),
    FloatLiteral,
}

/// What [`ComptimeEngine::analyze_declared_region`] finds in the arithmetic
/// region rooted at one instruction.
struct DeclaredRegion<T> {
    /// The region's operations (empty when the root is a leaf).
    operations: Vec<InstRef>,
    /// The declared integer type the region's results are range-checked at.
    checked: Option<T>,
    /// The type of the region's leftmost local of declared type, integer or
    /// float: the type run time gives every operand of the region.
    leaf_type: Option<T>,
    /// The first leaf that cannot have `leaf_type`: a local of another
    /// declared type (with that type), or a float literal (`None`) in an
    /// integer region.
    conflict: Option<(InstRef, Option<T>)>,
    /// The first integer literal leaf that does not fit an integer
    /// `leaf_type`, with its value.
    unfit_literal: Option<(InstRef, i128)>,
}

enum ArithOperands<V> {
    Integer(V, V),
    Float(V, V),
}

macro_rules! outcome_value {
    ($value:expr) => {
        match $value {
            ComptimeOutcome::Known(value) => value,
            ComptimeOutcome::RuntimeDependent => return ComptimeOutcome::RuntimeDependent,
            ComptimeOutcome::NotReady => return ComptimeOutcome::NotReady,
            ComptimeOutcome::UnsupportedContext => return ComptimeOutcome::UnsupportedContext,
            ComptimeOutcome::Trap(trap) => return ComptimeOutcome::Trap(trap),
            ComptimeOutcome::HostFailure(error) => return ComptimeOutcome::HostFailure(error),
            ComptimeOutcome::Abort(error) => return ComptimeOutcome::Abort(error),
        }
    };
}

macro_rules! host_value {
    ($value:expr) => {
        match $value {
            Ok(value) => value,
            Err(ComptimeHostError::HostFailure(error)) => {
                return ComptimeOutcome::HostFailure(error)
            }
            Err(ComptimeHostError::Abort(error)) => return ComptimeOutcome::Abort(error),
        }
    };
}

/// Error classification for fallible semantic host operations. Ordinary host
/// failures are distinct from query cancellation/abort so the engine can
/// preserve aborts through entered frames and keep them out of memoization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComptimeHostError<F> {
    HostFailure(F),
    Abort(F),
}

pub type ComptimeHostResult<T, F> = Result<T, ComptimeHostError<F>>;

impl<F> From<F> for ComptimeHostError<F> {
    fn from(value: F) -> Self {
        Self::HostFailure(value)
    }
}

impl<F> ComptimeHostError<F> {
    pub(crate) fn into_failure(self) -> F {
        match self {
            Self::HostFailure(error) | Self::Abort(error) => error,
        }
    }
}

/// Semantic host boundary for the canonical dispatcher. No method accepts an
/// instruction callback or a child RIR reference for evaluation.
/// The associated types every comptime capability speaks in terms of.
///
/// Split out so the capability traits below can each carry only their own
/// methods while still naming `Self::Value`, `Self::Type`, and the rest. The
/// engine's bounds resolve through `ComptimeHost`, so this is a regrouping of
/// one contract rather than a new authority.
pub trait ComptimeDomain {
    type Type: ComptimeType;
    type Value: ComptimeValue<Type = Self::Type>;
    type Name: ComptimeName;
    type File: ComptimeFile;
    type CanonicalIdentity: ComptimeIdentity;
    type AnonymousIdentity: ComptimeIdentity;
    type ProgramKey: Clone;
    type Failure;
    type CallAdmission;
    /// Host-owned, non-replayable binding state. The engine creates one state
    /// immediately after admission and feeds it source-order arguments before
    /// evaluating the next child.
    type CallBinding;
    /// Opaque, host-owned completed binding. The engine does not reconstruct
    /// ordered arguments or couple preparation to a map representation.
    type BoundCall;
    /// Opaque host-owned completion state issued during ordered preparation.
    type CompletionTicket;
    /// The sole continuation representation accepted by the engine for a
    /// structured type reduction. This is sealed below to prevent a peer
    /// resolver state machine from being hidden behind the host boundary.
    type StructuredTypeSuspension: ComptimeStructuredTypeSuspension;
}

/// Cancellation, checked once at the entry to `eval`.
pub trait ComptimeInterrupts: ComptimeDomain {
    /// Check the owning query's cancellation state before reading any RIR for
    /// an evaluation node. This is deliberately required so every host makes
    /// abort semantics explicit; the engine performs the checkpoint exactly
    /// once at the entry to `eval`.
    fn check_canceled(&self) -> ComptimeHostResult<(), Self::Failure>;
}

/// Durable lookups against the owning program: its RIR, names, and files.
pub trait ComptimeProgramFacts: ComptimeDomain {
    fn program_rir(&self, program: &Self::ProgramKey) -> &Rir;
    fn name_from_symbol(&self, program: &Self::ProgramKey, symbol: SymbolHandle) -> Self::Name;
    fn display_name(&self, name: &Self::Name) -> String;
    fn file_for_program_span(&self, program: &Self::ProgramKey, span: &Span) -> Self::File;
}

/// Type construction, inspection, and resolution.
pub trait ComptimeTypeAlgebra: ComptimeDomain {
    fn unsupported_anon_method_type_param(
        &self,
        method_name: &str,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure;
    fn non_function_anon_method(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure;
    /// Whether `ty` is a slice view, or an array or pointer whose element is
    /// one: the shapes a return type may not have (spec 7.2:4).
    fn type_contains_slice(&self, ty: &Self::Type) -> bool;
    /// An anonymous method whose return type is or holds a slice view
    /// (spec 7.2:4), reported as a named function's is (E0487).
    fn slice_return_anon_method(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure;
    fn resolve_named_array_length(
        &mut self,
        name: &Self::Name,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
        // The historical substitution view used by ordinary hosts. The
        // engine separately supplies `binding`, which classifies lexical
        // locals/runtime shadows before any host or global lookup.
        values: Option<&AHashMap<Self::Name, Self::Value>>,
        binding: ComptimeArrayLengthBinding<Self::Value>,
    ) -> ComptimeOutcome<u64, Self::Failure>;
    fn rir_type_named_symbol(
        &self,
        program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
    ) -> Option<Self::Name>;
    /// Render an unsupported type syntax using the owning program's arena and
    /// semantic symbol mapping. The engine never derives identity from the
    /// compact syntax reference itself.
    fn render_rir_type(
        &self,
        program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
    ) -> String;
    fn get_or_create_array_type(&mut self, element: Self::Type, length: u64) -> Self::Type;
    /// The type `Self` denotes inside the anonymous nominal `identity` names
    /// (spec 6.4:18). An anonymous nominal's identity is its producer and
    /// structural anchor, both fixed before any field type resolves, so a
    /// host can answer this without having seen the shape. `None` leaves
    /// `Self` unbound, which is how a host that cannot name a nominal ahead
    /// of registering it opts out.
    fn anonymous_nominal_self_type(
        &mut self,
        _identity: &Self::AnonymousIdentity,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    /// Record the `let` name an anonymous nominal's literal is bound to
    /// (`let I = struct { .. };`), before its shape resolves, so every
    /// diagnostic that names the nominal -- including one raised while its
    /// fields resolve -- can call it by that name (RUE-2589). Presentation
    /// only: the identity is unaffected. The default keeps no names.
    fn record_anonymous_binding(
        &mut self,
        _identity: &Self::AnonymousIdentity,
        _binding: &Self::Name,
        _span: Span,
    ) {
    }
    fn find_or_create_anon_struct(
        &mut self,
        identity: Self::AnonymousIdentity,
        fields: &[ComptimeField<Self::Name, Self::Type>],
        sigs: &[ComptimeMethodDescriptor<Self::Name, Self::Type>],
        thread_bound: bool,
        unchecked_transfer_reason: Option<Self::Name>,
        type_subst: &AHashMap<Self::Name, Self::Type>,
        value_subst: &AHashMap<Self::Name, Self::Value>,
    ) -> ComptimeHostResult<(Self::Type, bool), Self::Failure>;
    fn find_or_create_anon_enum(
        &mut self,
        identity: Self::AnonymousIdentity,
        names: &[String],
        payloads: &[Vec<Self::Type>],
        type_subst: &AHashMap<Self::Name, Self::Type>,
        value_subst: &AHashMap<Self::Name, Self::Value>,
    ) -> ComptimeHostResult<Self::Type, Self::Failure>;
    fn check_require_droppable(
        &mut self,
        ty: Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    fn check_require_transferable(
        &mut self,
        ty: Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    fn check_trivially_droppable(
        &mut self,
        ty: Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    fn type_name(&self, ty: &Self::Type) -> String;
    /// Whether a type value names an enum. This keeps enum-constructor
    /// dispatch precise without evaluating receivers twice or treating every
    /// associated type call as a variant constructor.
    fn type_is_enum(&self, _ty: &Self::Type) -> bool {
        false
    }
    /// Whether a type value is a module: a `let`-bound module (`let m =
    /// @import("x.rue")`) reaches the engine as a module-typed substitution,
    /// and a module path rooted at it resolves from that module (RUE-2426).
    /// The default describes a domain without module-valued bindings.
    fn type_is_module(&self, _ty: &Self::Type) -> bool {
        false
    }
    /// The module an inline `@import("path")` names, when it roots a module
    /// path (`@import("x.rue").Option(u64)`, `@import("std").arraybuf.ArrayBuf`).
    /// The specifier resolves through the same canonical-import lookup that
    /// analyzes the intrinsic, from the file `span` is in; an unresolvable
    /// specifier answers `None` and is reported where the intrinsic is
    /// analyzed (RUE-2439). The default describes a domain without
    /// module-valued roots.
    fn inline_import_module(&self, _specifier: &Self::Name, _span: Span) -> Option<Self::Type> {
        None
    }
    fn type_is_unsigned(&self, ty: &Self::Type) -> bool;
    fn type_integer_semantics(&self, ty: &Self::Type) -> Option<IntegerType>;
    /// The float width of `ty`, or `None` for a non-float type. The default
    /// describes a domain without floating-point types.
    fn type_float_width(&self, _ty: &Self::Type) -> Option<ComptimeFloatWidth> {
        None
    }
    /// The concrete float type of `width`; `None` for a domain without
    /// floating-point types, which keeps every float operation runtime-dependent.
    fn float_type(&self, _width: ComptimeFloatWidth) -> Option<Self::Type> {
        None
    }
    /// Resolve a classified type intrinsic after its type argument has been
    /// reduced. The default delegates to the ordinary ownership hooks and
    /// integer-bound behavior; durable hosts can override this one typed seam
    /// to preserve their immediate mismatch diagnostics.
    fn resolve_comptime_type_intrinsic(
        &mut self,
        intrinsic: ComptimeTypeIntrinsic,
        ty: Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Value>, Self::Failure> {
        match intrinsic {
            ComptimeTypeIntrinsic::RequireDroppable => {
                self.check_require_droppable(ty, site)?;
                Ok(Some(Self::Value::unit()))
            }
            ComptimeTypeIntrinsic::RequireTransferable => {
                self.check_require_transferable(ty, site)?;
                Ok(Some(Self::Value::unit()))
            }
            ComptimeTypeIntrinsic::RequireTriviallyDroppable => {
                self.check_trivially_droppable(ty, site)?;
                Ok(Some(Self::Value::unit()))
            }
            ComptimeTypeIntrinsic::IntegerBound(bound) => {
                let Some(integer) = self.type_integer_semantics(&ty) else {
                    return Ok(None);
                };
                let value = match bound {
                    ComptimeIntegerBound::Max => integer.max_i128(),
                    ComptimeIntegerBound::Min => integer.min_i128(),
                };
                Ok(Some(Self::Value::integer_typed(value, Some(ty))))
            }
        }
    }
    fn const_expr_type(
        &self,
        program: &Self::ProgramKey,
        env: &ComptimeEnv<
            '_,
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::CanonicalIdentity,
        >,
        inst_ref: InstRef,
    ) -> Option<Self::Type>;
    /// Resolve the nominal type of a structural literal after the engine has
    /// reduced its children. The engine supplies the semantic name directly;
    /// hosts do not inspect the literal instruction or its child RIR.
    fn resolve_comptime_struct_type(
        &mut self,
        program: &Self::ProgramKey,
        name: Self::Name,
        span: Span,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        self.resolve_named_type_value(program, name, span)
    }
    /// Resolve the nominal struct a module-qualified literal names
    /// (`lib.S { .. }`) from its evaluated module base, for a host that
    /// evaluates module receivers ([`ComptimeMethodReceiverPolicy`]).
    /// `Ok(None)` is a base that is not a module value; an unknown or private
    /// member is the host's diagnostic, as in a body (RUE-2440).
    fn resolve_comptime_module_struct_type(
        &mut self,
        _module: Self::Value,
        _name: Self::Name,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    /// Resolve the nominal struct a module-qualified literal names from its
    /// decoded module path, for a host that reaches module receivers
    /// syntactically. `root_module` is as for
    /// [`ComptimeTypeAlgebra::resolve_comptime_type_path`]; `Ok(None)` is a
    /// path that does not name a module (RUE-2440).
    fn resolve_comptime_module_path_struct_type(
        &mut self,
        _file: Self::File,
        _root_module: Option<&Self::Type>,
        _segments: &[Self::Name],
        _name: Self::Name,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    /// The module a decoded module path names, as a module-typed
    /// substitution, for a host that reaches module receivers syntactically:
    /// a block-local `let m = lib;` binds `m` to it, so `m` roots module paths
    /// as a function body's `let`-bound module does (RUE-2445). `root_module`
    /// is as for [`ComptimeTypeAlgebra::resolve_comptime_type_path`];
    /// `Ok(None)` is a path that does not name a module.
    fn resolve_comptime_local_module(
        &mut self,
        _file: Self::File,
        _root_module: Option<&Self::Type>,
        _segments: &[Self::Name],
        _span: Span,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    /// Resolve an array literal's type from reduced child values. Contextual
    /// hosts may retain their resolved expression type; durable hosts use the
    /// typed value projection and never decode RIR here.
    fn resolve_comptime_array_type(
        &mut self,
        program: &Self::ProgramKey,
        env: &ComptimeEnv<
            '_,
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::CanonicalIdentity,
        >,
        inst_ref: InstRef,
        element: Option<&Self::Value>,
        length: u64,
    ) -> Option<Self::Type> {
        env.expected_result
            .clone()
            .or_else(|| self.const_expr_type(program, env, inst_ref))
            .or_else(|| {
                element
                    .and_then(ComptimeValue::value_type)
                    .map(|element| self.get_or_create_array_type(element, length))
            })
    }
    /// The type declared for one child slot of a structural literal whose
    /// type is `parent`: an array's element type, a struct field's type, or
    /// an enum variant's payload type. The engine evaluates each child with
    /// this as its expected result, so a nested literal is typed by the slot
    /// it fills rather than by the literal that contains it. `None` means
    /// the host cannot name the slot; the child then has no expected result.
    fn comptime_child_slot_type(
        &mut self,
        _parent: &Self::Type,
        _slot: ComptimeChildSlot<'_, Self::Name>,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    /// Resolve the concrete float type of an operand expression. This is
    /// separate from `const_expr_type` so comparisons inspect their operands
    /// rather than their boolean result expression.
    fn float_expr_type(
        &self,
        _program: &Self::ProgramKey,
        _env: &ComptimeEnv<
            '_,
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::CanonicalIdentity,
        >,
        _inst_ref: InstRef,
    ) -> Option<Self::Type> {
        None
    }
    /// Select the integer type for a binary operation. The default preserves
    /// the existing resolved-type lookup; durable hosts can fall back to the
    /// typed metadata carried by the reduced operands without inspecting RIR.
    fn integer_operation_type(
        &self,
        resolved_type: Option<&Self::Type>,
        lhs: &Self::Value,
        rhs: &Self::Value,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(resolved_type
            .cloned()
            .or_else(|| lhs.as_integer_type())
            .or_else(|| rhs.as_integer_type()))
    }
    /// Select the integer type for a unary operation. A durable host can
    /// preserve the operand's type metadata after the child has been reduced,
    /// while the default retains the ordinary resolved-type lookup.
    fn unary_integer_type(
        &self,
        resolved_type: Option<&Self::Type>,
        operand: &Self::Value,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(resolved_type.cloned().or_else(|| operand.as_integer_type()))
    }
    fn resolve_named_type_value(
        &mut self,
        program: &Self::ProgramKey,
        _name: Self::Name,
        span: Span,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure>;
    /// Resolve a decoded module type path. `root_module` is the module a
    /// lexical binding of `segments[0]` holds, when the root is a local
    /// module rather than a module binding of `file`.
    fn resolve_comptime_type_path(
        &mut self,
        file: Self::File,
        root_module: Option<&Self::Type>,
        segments: &[Self::Name],
        span: Span,
    ) -> ComptimeHostResult<Option<Self::Value>, Self::Failure>;
    fn resolve_rir_type_for_comptime_with_subst_and_values_at_span(
        &mut self,
        program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
        types: &AHashMap<Self::Name, Self::Type>,
        values: &AHashMap<Self::Name, Self::Value>,
        span: Span,
    ) -> Option<Self::Type>;
}

/// Value resolution, arithmetic, comparison, and member/pattern selection.
pub trait ComptimeValueAlgebra: ComptimeDomain {
    /// Construct a bounded structural value after the engine has reduced every
    /// child. Hosts only adapt the resulting value representation; traversal
    /// and resource accounting remain owned by this engine.
    fn resolve_comptime_struct(
        &mut self,
        _ty: Self::Type,
        _fields: Vec<(Self::Name, Self::Value)>,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    fn resolve_comptime_array(
        &mut self,
        _ty: Self::Type,
        _elements: Vec<Self::Value>,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Admit one reduced child of a structural literal into the slot it
    /// fills: an array element, a struct field or an enum payload, at any
    /// depth. `slot` is the type [`ComptimeTypeAlgebra::comptime_child_slot_type`]
    /// declared for it and `site` is the child's own span, so a host
    /// reports a value the slot cannot hold where the body type checker
    /// would, on the element (RUE-2392, RUE-2395). The host may retag the
    /// value to the slot's type. The default admits it unchanged.
    fn admit_comptime_child(
        &mut self,
        value: Self::Value,
        _slot: &Self::Type,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Self::Value, Self::Failure> {
        Ok(value)
    }
    /// Admit a block-local `let`'s reduced initializer into the type its
    /// annotation names, as the body type checker admits it (5.1:8): `ty`
    /// is the annotation's type, `binding` the `let` statement and
    /// `initializer` its initializer. A host reports what the body path
    /// reports for the same `let`: a value of another type is E0206 on the
    /// statement and an integer literal out of the annotation's range is
    /// E0800 on the literal. The host retags the value to the annotation's
    /// type, so every use of the binding reads it at that type (RUE-2617).
    /// The default admits it unchanged: the ordinary body host has already
    /// type-checked the block before it evaluates it.
    fn admit_comptime_binding(
        &mut self,
        value: Self::Value,
        _ty: &Self::Type,
        _binding: &ComptimeDiagnosticSite<Self::ProgramKey>,
        _initializer: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Self::Value, Self::Failure> {
        Ok(value)
    }
    /// Admit a structural literal's shape against its type's declaration
    /// before any child reduces: `shape` is the literal's field names, its
    /// variant and payload count, or its length, `declared` the type its
    /// position declares, if any, and `site` the literal. A host reports
    /// what the body type checker reports for the same literal: the literal's
    /// own type against `declared`, then an unknown, duplicate or missing
    /// field, an unknown variant, or a payload count or length the type does
    /// not declare (RUE-2407). A failure the host orders after type checks
    /// (see [`Self::comptime_literal_failure_order`]) still yields to a
    /// child's type mismatch. The default admits every shape.
    fn admit_comptime_literal_shape(
        &mut self,
        _ty: &Self::Type,
        _shape: ComptimeLiteralShape<'_, Self::Name>,
        _declared: Option<&Self::Type>,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        Ok(())
    }
    /// Where a structural literal's failure is reported relative to its
    /// siblings' type checks: `failure` is a host failure, or `None` for a
    /// trap or a runtime-dependent child. The default reports every failure
    /// as it happens.
    fn comptime_literal_failure_order(
        &self,
        _failure: Option<&Self::Failure>,
    ) -> ComptimeFailureOrder {
        ComptimeFailureOrder::Immediate
    }
    fn resolve_comptime_array_repeat(
        &mut self,
        _ty: Self::Type,
        _element: Self::Value,
        _count: u64,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Retag enum payload projections with their declared field types before
    /// a match arm evaluates a bound. Durable values store content separately
    /// from wrapper metadata, so this keeps width and nominal identity intact
    /// without putting host-specific type tables in the generic value algebra.
    fn project_comptime_enum_payload(
        &mut self,
        _value: &Self::Value,
        _variant: u32,
        payload: Vec<Self::Value>,
    ) -> ComptimeHostResult<Vec<Self::Value>, Self::Failure> {
        Ok(payload)
    }
    fn resolve_comptime_named_value(
        &mut self,
        file: Self::File,
        name: Self::Name,
        span: Span,
    ) -> ComptimeHostResult<ComptimeNamedValueResolution<Self::Value>, Self::Failure>;
    /// Decide an enum-variant path pattern against an already-reduced
    /// scrutinee. Wildcard, boolean, and integer patterns are decided once
    /// for every host by `comptime_scalar_pattern_decision` (RUE-1968); a
    /// path pattern is the one form whose meaning depends on which
    /// enum-shaped values a domain can represent, and the default domain
    /// represents none of them.
    fn match_path_pattern(
        &mut self,
        _pattern: &ComptimeMatchPattern<Self::Name>,
        _value: &Self::Value,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<bool>, Self::Failure> {
        Ok(None)
    }
    /// Decide an enum-variant path pattern whose head the engine already
    /// resolved to a type: a module-qualified head (`lib.Choice.A(x)`) or an
    /// inline type-constructor head (`Result(i32, i32).Ok(v)`), neither of
    /// which a bare name in the caller's namespace can answer (RUE-2637).
    fn match_typed_path_pattern(
        &mut self,
        _ty: &Self::Type,
        _variant: &Self::Name,
        _value: &Self::Value,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<bool>, Self::Failure> {
        Ok(None)
    }
    /// The type a member of an evaluated module value names, for a
    /// module-qualified path pattern head (`lib.Choice.A`) in a host that
    /// evaluates module receivers rather than walking a module path
    /// (RUE-2640). `None` when the value is not a module or the member is
    /// not a type.
    fn resolve_comptime_module_type_member(
        &mut self,
        _module: Self::Value,
        _member: Self::Name,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    /// Report a comptime-known `match` whose reached arms all declined.
    /// Selection happens over an exhaustive pattern set (4.14:19, 4.7:9), so
    /// arriving here means the set was not exhaustive: an error in `const`
    /// position and in `comptime {}` position alike. Hosts differ only in how
    /// they carry the failure, and both spell it
    /// `COMPTIME_MATCH_NO_SELECTED_ARM`.
    fn match_no_selected_arm(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure>;
    /// Whether a durable semantic host needs both source-order operands before
    /// validating an integer operation. Ordinary body evaluation short-circuits
    /// after a known invalid lhs; durable declaration evaluation preserves its
    /// historical evaluate-both-before-validation order.
    fn evaluate_binary_rhs_after_rejection(&self) -> bool;
    /// Compare values that are not represented by the generic integer/bool
    /// algebra (for example target descriptors). String equality is handled
    /// by the engine from this shared content projection; other domains may
    /// provide their own comparison policy here.
    fn compare_comptime_values(
        &mut self,
        _lhs: &Self::Value,
        _rhs: &Self::Value,
        _equal: bool,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Finish an integer operation: its checked `result` at `ty` (`None`
    /// for an untyped operation), and `operands`, what it was computed from.
    fn finish_arith(
        &self,
        result: CheckedIntegerResult,
        ty: Option<Self::Type>,
        op: &str,
        operands: ComptimeArithOperands<'_, Self::Value>,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Self::Value>, Self::Failure>;
    /// Resolve a string literal in a semantic context. Hosts retain the
    /// content in their value domain and expose it to the engine through
    /// `string_value_text` for equality and inequality.
    fn resolve_string_const(
        &mut self,
        _content: Self::Name,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Return the stable string content of a known compile-time string value.
    /// The engine owns equality semantics; hosts only project their value
    /// representation into this common content view.
    fn string_value_text(&self, _value: &Self::Value) -> Option<String> {
        None
    }
    /// Preserve a float literal's exact decimal identity without selecting a
    /// runtime width.
    fn resolve_float_const(
        &mut self,
        _content: Self::Name,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// The decimal text of a compile-time float value — a literal's exact
    /// canonical spelling, or a computed value's shortest round-trip rendering
    /// at its width — or `None` for any other value.
    fn float_value_text(&self, _value: &Self::Value) -> Option<String> {
        None
    }
    /// Build a compile-time float value from its text, carrying `ty` (a
    /// concrete float type, or `None` for an untyped `comptime_float`). The
    /// default describes a domain without floating-point values.
    fn float_value_from_text(
        &mut self,
        _text: &str,
        _ty: Option<Self::Type>,
    ) -> ComptimeHostResult<Option<Self::Value>, Self::Failure> {
        Ok(None)
    }
    /// Resolve a classified expression intrinsic after AIR has decoded its
    /// exact argument shape. No child argument is evaluated for this finite
    /// family; durable hosts can perform the keyed semantic operation directly.
    fn resolve_comptime_expression_intrinsic(
        &mut self,
        _request: ComptimeExpressionIntrinsicRequest<Self::Name>,
        _site: &ComptimeSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Resolve a discriminant-only or payload-bearing enum variant after the
    /// optional module expression has been reduced by the engine. The default
    /// preserves ordinary body behavior, where enum values are runtime data.
    fn resolve_comptime_enum_variant(
        &mut self,
        _module: Option<Self::Value>,
        _type_name: Self::Name,
        _variant: Self::Name,
        _site: &ComptimeSite<Self::ProgramKey>,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Construct a payload-bearing enum variant whose receiver reduced to a
    /// type value (the `Choice.Some(value)` spelling). The engine evaluates
    /// the receiver and payloads once, then delegates the typed construction
    /// to the host so ordinary and durable domains share the same path.
    fn resolve_comptime_enum_variant_with_payload(
        &mut self,
        _enum_type: Self::Type,
        _variant: Self::Name,
        _payload: Vec<Self::Value>,
        _site: &ComptimeSite<Self::ProgramKey>,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    fn admit_comptime_enum_variant(
        &mut self,
        _type_name: Self::Name,
        _variant: Self::Name,
        _has_module: bool,
        _site: &ComptimeSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<bool, Self::Failure> {
        Ok(false)
    }
    fn admit_comptime_member(
        &mut self,
        _field: Self::Name,
        _site: &ComptimeSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<bool, Self::Failure> {
        Ok(false)
    }
    fn resolve_comptime_member(
        &mut self,
        _base: Self::Value,
        _field: Self::Name,
        _site: &ComptimeSite<Self::ProgramKey>,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
}

/// The ordered call lifecycle: admission, binding, preparation, completion.
pub trait ComptimeCallProtocol: ComptimeDomain {
    /// Resolve a callable through a decoded module path. `root_module` is as
    /// for [`ComptimeHost::resolve_comptime_type_path`].
    fn resolve_module_comptime_callable(
        &mut self,
        file_id: Self::File,
        root_module: Option<&Self::Type>,
        segments: &[Self::Name],
        method: Self::Name,
        span: Span,
    ) -> ComptimeHostResult<Option<Self::Name>, Self::Failure>;
    fn comptime_method_receiver_policy(&self) -> ComptimeMethodReceiverPolicy {
        ComptimeMethodReceiverPolicy::SyntacticModulePath
    }
    /// Admit a method call after its receiver has been evaluated. The
    /// receiver remains in the host-owned admission payload, so a durable
    /// host cannot accidentally resolve the method against an unqualified
    /// spelling in the caller's module.
    fn admit_evaluated_comptime_method(
        &mut self,
        _receiver: Self::Value,
        _method: Self::Name,
        _arg_count: usize,
        _arg_modes: &[ComptimeArgMode],
        _env: &mut ComptimeEnv<
            '_,
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::CanonicalIdentity,
        >,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
        _span: Span,
    ) -> ComptimeOutcome<
        Option<ComptimeCallAdmission<Self::CallAdmission, Self::Name>>,
        Self::Failure,
    > {
        ComptimeOutcome::RuntimeDependent
    }
    /// Admit an associated-function call on a type the receiver names
    /// syntactically (`S.md()`), for a host that reads receivers as module
    /// paths. A host admits only a callee that reduces as a free call does;
    /// the default admits none, leaving the call to the module-path reading
    /// (RUE-2602).
    fn admit_associated_comptime_call(
        &mut self,
        _owner: Self::Type,
        _function: Self::Name,
        _arg_count: usize,
    ) -> ComptimeHostResult<
        Option<ComptimeCallAdmission<Self::CallAdmission, Self::Name>>,
        Self::Failure,
    > {
        Ok(None)
    }
    fn admit_comptime_call(
        &mut self,
        name: Self::Name,
        arg_count: usize,
        arg_modes: &[ComptimeArgMode],
        env: &mut ComptimeEnv<
            '_,
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::CanonicalIdentity,
        >,
        name_is_resolved_key: bool,
    ) -> ComptimeHostResult<
        Option<ComptimeCallAdmission<Self::CallAdmission, Self::Name>>,
        Self::Failure,
    >;
    /// Does `name` head a *builtin type constructor* — a call that spells a
    /// type, such as `Str(4)`, rather than naming a declared function
    /// (RUE-2266)?
    ///
    /// Asked before any argument is reduced, and only for a call the host
    /// admitted no callable for. Most such calls are ordinary runtime calls
    /// whose arguments must stay unevaluated: reducing them speculatively
    /// would surface a trap or a hard diagnostic for an expression the engine
    /// has no reason to fold.
    fn is_builtin_type_constructor(&self, _name: &Self::Name) -> bool {
        false
    }
    /// Reduce a call to a builtin type constructor over its already-evaluated
    /// arguments (RUE-2266).
    ///
    /// Such a call spells a type rather than naming a declared function, so it
    /// never reaches admission; the engine consults this hook only after
    /// `admit_comptime_call` answered `None`, which keeps a same-named
    /// declaration winning where one could exist. `None` leaves the call
    /// runtime-dependent.
    fn reduce_builtin_type_call(
        &mut self,
        _file: Self::File,
        _name: Self::Name,
        _arguments: &[Self::Value],
        _span: Span,
    ) -> ComptimeHostResult<Option<Self::Type>, Self::Failure> {
        Ok(None)
    }
    fn begin_comptime_call_binding(
        &self,
        admission: &ComptimeCallAdmission<Self::CallAdmission, Self::Name>,
        argument_count: usize,
        span: Span,
    ) -> ComptimeHostResult<Self::CallBinding, Self::Failure>;
    /// Push one already-evaluated argument. `false` rejects the call as
    /// runtime-dependent and stops the engine before the next child runs.
    fn bind_comptime_call_argument(
        &self,
        binding: &mut Self::CallBinding,
        argument: ComptimeCallArgument<Self::Value>,
        index: usize,
        span: Span,
    ) -> ComptimeHostResult<bool, Self::Failure>;
    fn finish_comptime_call_binding(
        &mut self,
        binding: Self::CallBinding,
        span: Span,
    ) -> ComptimeHostResult<Option<Self::BoundCall>, Self::Failure>;
    /// The type an argument's value takes at its parameter, with the call's
    /// earlier type and value arguments substituted (`v: T` after `T = f32`
    /// is `f32`, `v: [T; 1]` is `[f32; 1]`). The engine evaluates the
    /// argument against it, so a contextual aggregate literal takes its slot
    /// types from the call contract and a float literal argument meets spec
    /// 3.12:10 at its own span. `None` leaves the argument untyped.
    ///
    /// It reads the binding without advancing it, but resolving the
    /// substituted type may intern one, so unlike the binding transaction's
    /// own hooks it takes the host mutably.
    fn comptime_call_parameter_type(
        &mut self,
        _binding: &Self::CallBinding,
        _index: usize,
    ) -> Option<Self::Type> {
        None
    }
    fn prepare_comptime_call(
        &mut self,
        admission: ComptimeCallAdmission<Self::CallAdmission, Self::Name>,
        bound: Self::BoundCall,
        span: Span,
    ) -> ComptimeHostResult<
        Option<
            ComptimeCallPreparation<
                Self::Value,
                Self::Type,
                Self::Name,
                Self::File,
                Self::ProgramKey,
                Self::CanonicalIdentity,
                Self::Failure,
                Self::CompletionTicket,
            >,
        >,
        Self::Failure,
    >;
    /// Look up a successful result in the host's evaluation-local completed
    /// memo after the engine has admitted this frame's depth and canonical
    /// identity. A hit returns directly without activating or finishing the
    /// completion ticket. Durable hosts retain the default miss behavior;
    /// ordinary body hosts may use this hook for their body-local memo.
    fn lookup_completed_comptime_call(
        &mut self,
        _frame: &ComptimeFrame<
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::ProgramKey,
            Self::CanonicalIdentity,
        >,
    ) -> ComptimeHostResult<Option<Self::Value>, Self::Failure> {
        Ok(None)
    }
    fn finish_comptime_call(
        &mut self,
        frame: &ComptimeFrame<
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::ProgramKey,
            Self::CanonicalIdentity,
        >,
        ticket: Self::CompletionTicket,
        result: ComptimeOutcome<Self::Value, Self::Failure>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure>;
    /// Activate a prepared completion ticket only after the engine has
    /// admitted depth and has a canonical producer identity. A host may issue
    /// that identity during preparation when it also needs it for admission;
    /// the engine then carries it into the entered frame.
    fn enter_comptime_call(
        &mut self,
        _frame: &ComptimeFrame<
            Self::Value,
            Self::Type,
            Self::Name,
            Self::File,
            Self::ProgramKey,
            Self::CanonicalIdentity,
        >,
        _ticket: &Self::CompletionTicket,
    ) -> ComptimeHostResult<(), Self::Failure>;
    fn canonical_function_producer(
        &self,
        program: &Self::ProgramKey,
        ticket: &Self::CompletionTicket,
        name: Self::Name,
        types: &AHashMap<Self::Name, Self::Type>,
        values: &AHashMap<Self::Name, Self::Value>,
        span: Span,
    ) -> ComptimeHostResult<Self::CanonicalIdentity, Self::Failure>;
    fn issue_anonymous_identity(
        &self,
        program: &Self::ProgramKey,
        kind: ComptimeAnonymousKind,
        producer: &Self::CanonicalIdentity,
        anchor: &rue_rir::RirStructuralAnchor,
    ) -> Self::AnonymousIdentity;
}

/// Beginning, preparing, and resuming a structured-type reduction.
pub trait ComptimeStructuredTypes: ComptimeDomain + ComptimeTypeAlgebra {
    /// Begin a structured type reduction. The default is the staged
    /// synchronous adapter; an admitted keyed host may return a canonical
    /// suspension here.
    fn begin_comptime_type_syntax(
        &mut self,
        program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
        types: &AHashMap<Self::Name, Self::Type>,
        values: &AHashMap<Self::Name, Self::Value>,
        span: Span,
    ) -> ComptimeOutcome<
        ComptimeStructuredTypeResolution<Self::Type, Self::StructuredTypeSuspension>,
        Self::Failure,
    > {
        self.resolve_rir_type_for_comptime_with_subst_and_values_at_span(
            program, syntax, types, values, span,
        )
        .map_or(ComptimeOutcome::RuntimeDependent, |value| {
            ComptimeOutcome::Known(ComptimeStructuredTypeResolution::Ready(value))
        })
    }
    fn prepare_structured_type_call(
        &mut self,
        suspension: &Self::StructuredTypeSuspension,
        span: Span,
    ) -> ComptimeOutcome<
        Option<
            ComptimeCallPreparation<
                Self::Value,
                Self::Type,
                Self::Name,
                Self::File,
                Self::ProgramKey,
                Self::CanonicalIdentity,
                Self::Failure,
                Self::CompletionTicket,
            >,
        >,
        Self::Failure,
    >;
    fn resume_structured_type_call(
        &mut self,
        suspension: Self::StructuredTypeSuspension,
        result: ComptimeOutcome<Self::Value, Self::Failure>,
    ) -> ComptimeOutcome<
        ComptimeStructuredTypeResolution<Self::Type, Self::StructuredTypeSuspension>,
        Self::Failure,
    >;
}

/// Diagnostic terminals and the policy switches that choose between them.
pub trait ComptimeRejections: ComptimeDomain {
    fn reject_comptime_expression(
        &self,
        rejection: ComptimeSemanticRejection<Self::Value>,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure>;
    fn require_preview(
        &self,
        feature: rue_error::PreviewFeature,
        what: &str,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    /// Admit a transfer marker at its defining program. Trusted standard-library
    /// owners carry audited metadata even in programs without concurrency;
    /// user declarations still require the preview.
    fn require_transfer_marker_preview(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        self.require_preview(
            rue_error::PreviewFeature::Concurrency,
            "a concurrency transferability marker",
            site,
        )
    }
    /// Refuse a second-class type as a field or payload of an anonymous
    /// nominal, exactly as a named declaration's field or payload is refused:
    /// a slice view, directly or as an array or pointer element (E0488, spec
    /// 7.2:5), and a `fn` type (E0214, ADR-0096, spec 6.1:47). Neither is ever
    /// stored, so no type constructor can build a type that holds one, whether
    /// the body spells the type or a type parameter substitutes it.
    fn reject_unstorable_member(
        &self,
        ty: &Self::Type,
        position: &str,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    /// Refuse an anonymous struct that contains itself by value, exactly as
    /// a named struct that does is refused (E0483, spec 3.0:5). `self_ty` is
    /// the type `Self` named while `fields` resolved; a field reaching it
    /// through inline fields, enum payloads or array elements (of any length)
    /// would give the struct no finite size, while a pointer breaks the
    /// cycle. Checked before the struct is completed, so the type graph never
    /// holds the cycle.
    fn reject_recursive_anonymous_struct(
        &self,
        self_ty: &Self::Type,
        fields: &[ComptimeField<Self::Name, Self::Type>],
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    /// Report the depth overrun this host's failure type spells. The limit is
    /// not a parameter: hosts word it with
    /// [`comptime_depth_exceeded_reason`] rather than a number of their own,
    /// so no host can name a boundary the engine did not enforce.
    fn depth_exceeded(
        &self,
        name: &Self::Name,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure;
    /// Report an integer constant that is not representable in `ty`. `value`
    /// is the mathematical value the source denotes, so a negated literal
    /// reports `-129` rather than the magnitude its operand spells.
    fn literal_out_of_range(
        &self,
        value: i128,
        ty: &Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure;
    /// Hold a float literal to the declared float type it takes, of width
    /// `width`: spec 3.12:10 rejects one whose value rounds to an infinity
    /// there. `literal` is its source spelling, with a leading `-` when it
    /// is negated. A host applies the shared [`crate::finite_float_literal`]
    /// rule, so the E0206 reads as the body type checker's, and anchors it
    /// at `site`, the literal's own span.
    fn admit_comptime_float_literal(
        &self,
        literal: &str,
        width: ComptimeFloatWidth,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure>;
    fn cannot_negate(
        &self,
        ty: &Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure;
    /// Give a semantic host a chance to preserve a checked-negation policy
    /// after the operand has been reduced. Ordinary hosts retain the
    /// historical immediate `CannotNegate` terminal; durable hosts may defer
    /// to their checked integer-result policy.
    fn reject_unsigned_negation(
        &self,
        ty: &Self::Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Option<Self::Failure> {
        Some(self.cannot_negate(ty, site))
    }
    fn label_ctor_instantiation_site(error: Self::Failure, call_span: Span) -> Self::Failure;
    /// Preserve checked-block semantics after the child has been evaluated by
    /// the engine. A durable host can attach its own context observation while
    /// the default remains a transparent wrapper.
    fn finish_checked(
        &mut self,
        value: Self::Value,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::Known(value)
    }
    /// Give a durable host a typed rejection point for a non-type array
    /// repeat. The existing engine only folds repeats whose element is a type;
    /// ordinary body evaluation therefore remains runtime-dependent by
    /// default.
    fn reject_non_type_array_repeat(
        &mut self,
        _value: Self::Value,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::RuntimeDependent
    }
    /// Ordinary body analysis has historically treated `checked { ... }` as
    /// runtime-only during comptime probing. Durable declaration hosts opt in
    /// once they can preserve the checked-context observation.
    fn allow_checked_comptime(&self) -> bool {
        false
    }
}

/// Semantic host boundary for the canonical dispatcher. No method accepts an
/// instruction callback or a child RIR reference for evaluation.
///
/// Empty on purpose: the contract is the capability traits above, and this
/// umbrella keeps `ComptimeHost` the single name the engine and every consumer
/// bound against before the split (RUE-1831, after RUE-1802).
pub trait ComptimeHost:
    ComptimeDomain
    + ComptimeInterrupts
    + ComptimeProgramFacts
    + ComptimeTypeAlgebra
    + ComptimeValueAlgebra
    + ComptimeCallProtocol
    + ComptimeStructuredTypes
    + ComptimeRejections
{
}

pub struct ComptimeEngine<'e, H: ComptimeHost> {
    host: &'e mut H,
    frames: Vec<
        ComptimeFrame<H::Value, H::Type, H::Name, H::File, H::ProgramKey, H::CanonicalIdentity>,
    >,
    /// The already-computed outcome of an operator's first operand, handed
    /// from [`Self::eval_operator_chain`] to the operator it is evaluating.
    /// It is set immediately before dispatching that operator and consumed
    /// by the operator's first `eval`, so it is never observed by any other
    /// instruction.
    evaluated_operand: Option<(InstRef, ComptimeOutcome<H::Value, H::Failure>)>,
    /// How many `let` locals evaluation has read: an `if` or `match` whose
    /// condition reads none can be a compile-time selection (RUE-2617).
    local_reads: u64,
    #[cfg(test)]
    provenance_classifications: usize,
}

impl<'e, H: ComptimeHost> ComptimeEngine<'e, H> {
    pub fn new(host: &'e mut H) -> Self {
        Self {
            host,
            frames: Vec::new(),
            evaluated_operand: None,
            local_reads: 0,
            #[cfg(test)]
            provenance_classifications: 0,
        }
    }

    fn decode_match_pattern(
        &self,
        program: &H::ProgramKey,
        pattern: &rue_rir::RirPatternView<'_>,
    ) -> ComptimeMatchPattern<H::Name> {
        decode_comptime_match_pattern(pattern, |symbol| {
            self.host.name_from_symbol(program, symbol)
        })
    }

    /// Resolve a qualified path pattern's head to the type it names: an
    /// inline constructor head (`Result(i32, i32).Ok`, `lib.Result(i32,
    /// i32).Ok`) is evaluated as the same call a constructor expression's
    /// head is, and a module-qualified head (`lib.Choice.A`) walks the module
    /// path the `FieldGet` type-path arm walks (RUE-2637). `None` leaves the
    /// arm to the host's name-based reading.
    fn resolve_match_pattern_head(
        &mut self,
        head: &ComptimePatternHead,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<Option<H::Type>, H::Failure> {
        if let Some(ctor_head) = head.ctor_head {
            return match self.eval(ctor_head, env) {
                ComptimeOutcome::Known(value) => ComptimeOutcome::Known(value.as_type()),
                ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
                ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
                ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
                _ => ComptimeOutcome::Known(None),
            };
        }
        let Some(module) = head.module else {
            return ComptimeOutcome::Known(None);
        };
        let type_name = self.name_from_rir(head.type_name);
        if matches!(
            self.host.comptime_method_receiver_policy(),
            ComptimeMethodReceiverPolicy::EvaluateReceiver
        ) {
            // A host that evaluates module receivers reads the head as a
            // member of the evaluated module, as it reads `lib.Choice` in an
            // expression (RUE-2640).
            let module = outcome_value!(self.eval(module, env));
            let ty = host_value!(self.host.resolve_comptime_module_type_member(
                module,
                type_name,
                &self.diagnostic_site(span)
            ));
            return ComptimeOutcome::Known(ty);
        }
        let Some(mut path) = self.decode_module_path(module, env) else {
            return ComptimeOutcome::Known(None);
        };
        path.segments.push(type_name);
        let value = host_value!(self.host.resolve_comptime_type_path(
            path.file,
            path.root_module.as_ref(),
            &path.segments,
            span
        ));
        ComptimeOutcome::Known(value.and_then(|value| value.as_type()))
    }

    /// Decide one arm pattern, routing a path pattern whose qualified head
    /// resolved to a type through the host's typed reading.
    fn match_arm_pattern(
        &mut self,
        pattern: &ComptimeMatchPattern<H::Name>,
        head: Option<&H::Type>,
        value: &H::Value,
        site: &ComptimeDiagnosticSite<H::ProgramKey>,
    ) -> ComptimeHostResult<Option<bool>, H::Failure> {
        match (pattern, head) {
            (ComptimeMatchPattern::Path { variant, .. }, Some(ty)) => {
                self.host.match_typed_path_pattern(ty, variant, value, site)
            }
            _ => self.match_pattern(pattern, value, site),
        }
    }

    /// Decide one decoded arm pattern against a reduced scrutinee. The scalar
    /// domain is the engine's own (RUE-1968) so both hosts cannot answer it
    /// differently; only an enum-variant path reaches the host.
    fn match_pattern(
        &mut self,
        pattern: &ComptimeMatchPattern<H::Name>,
        value: &H::Value,
        site: &ComptimeDiagnosticSite<H::ProgramKey>,
    ) -> ComptimeHostResult<Option<bool>, H::Failure> {
        match comptime_scalar_pattern_decision(pattern, value) {
            ComptimePatternDecision::Decided(matched) => Ok(Some(matched)),
            ComptimePatternDecision::Undecidable => Ok(None),
            ComptimePatternDecision::HostPath => self.host.match_path_pattern(pattern, value, site),
        }
    }

    fn classify_array_length_binding(
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        name: &H::Name,
    ) -> ComptimeArrayLengthBinding<H::Value> {
        if let Some(value) = env.locals.get(name) {
            return ComptimeArrayLengthBinding::LocalValue(value.clone());
        }
        if env.local_modules.contains_key(name) {
            return ComptimeArrayLengthBinding::Shadowed;
        }
        if let Some(binding) = env
            .local_binding_membership
            .as_ref()
            .and_then(|membership| membership(name))
        {
            return match binding {
                ComptimeLocalBinding::Type(_) => ComptimeArrayLengthBinding::Shadowed,
                ComptimeLocalBinding::Runtime => ComptimeArrayLengthBinding::RuntimeDependent,
            };
        }
        if env.is_runtime_local_name(name) {
            return ComptimeArrayLengthBinding::RuntimeDependent;
        }
        if env.type_subst.contains_key(name) {
            return ComptimeArrayLengthBinding::Shadowed;
        }
        if let Some(value) = env.value_subst.get(name) {
            return ComptimeArrayLengthBinding::LocalValue(value.clone());
        }
        if env.runtime_binding_names.contains(name) {
            return ComptimeArrayLengthBinding::RuntimeDependent;
        }
        ComptimeArrayLengthBinding::Unbound
    }

    #[cfg(test)]
    fn provenance_classification_count(&self) -> usize {
        self.provenance_classifications
    }

    /// Drive one opaque structured-type suspension on this engine's existing
    /// frame stack. Only this method interprets `Memoized` versus `Enter` for
    /// structured-type reductions; hosts merely prepare and resume typed
    /// continuations.
    fn drive_structured_type(
        &mut self,
        suspension: H::StructuredTypeSuspension,
        span: Span,
    ) -> ComptimeOutcome<H::Type, H::Failure> {
        let mut suspension = suspension;
        loop {
            let preparation = self.host.prepare_structured_type_call(&suspension, span);
            let reduced = match preparation {
                ComptimeOutcome::Known(Some(preparation)) => match preparation {
                    ComptimeCallPreparation::Memoized(outcome) => outcome,
                    ComptimeCallPreparation::Enter { frame, ticket } => {
                        let span = frame.span;
                        self.enter_prepared_call(frame, ticket, span)
                    }
                },
                ComptimeOutcome::Known(None) => ComptimeOutcome::RuntimeDependent,
                ComptimeOutcome::RuntimeDependent => ComptimeOutcome::RuntimeDependent,
                ComptimeOutcome::NotReady => ComptimeOutcome::NotReady,
                ComptimeOutcome::UnsupportedContext => ComptimeOutcome::UnsupportedContext,
                ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
                ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
                ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
            };
            match self.host.resume_structured_type_call(suspension, reduced) {
                ComptimeOutcome::Known(ComptimeStructuredTypeResolution::Ready(value)) => {
                    return ComptimeOutcome::Known(value);
                }
                ComptimeOutcome::Known(ComptimeStructuredTypeResolution::Suspended(next)) => {
                    suspension = next;
                }
                ComptimeOutcome::RuntimeDependent => return ComptimeOutcome::RuntimeDependent,
                ComptimeOutcome::NotReady => return ComptimeOutcome::NotReady,
                ComptimeOutcome::UnsupportedContext => {
                    return ComptimeOutcome::UnsupportedContext;
                }
                ComptimeOutcome::Trap(trap) => return ComptimeOutcome::Trap(trap),
                ComptimeOutcome::HostFailure(error) => {
                    return ComptimeOutcome::HostFailure(error);
                }
                ComptimeOutcome::Abort(error) => return ComptimeOutcome::Abort(error),
            }
        }
    }

    /// Route a type-bearing instruction through the same engine-owned
    /// structured loop as every other typed reduction. A synchronous host
    /// returns `Ready`; a keyed host may return a canonical job suspension.
    fn evaluate_comptime_type_syntax(
        &mut self,
        program: &H::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        types: &AHashMap<H::Name, H::Type>,
        values: &AHashMap<H::Name, H::Value>,
        span: Span,
    ) -> ComptimeOutcome<H::Type, H::Failure> {
        outcome_value!(self.check_named_array_lengths(program, syntax, env, span));
        // Feed only the aliases actually mentioned by this syntax into the
        // host's map-based type resolver. The persistent staged scope remains
        // a point-lookup trie; this bounded syntax walk avoids materializing
        // the whole lexical prefix for every generic argument.
        let mut types = Cow::Borrowed(types);
        let mut values = Cow::Borrowed(values);
        if env.local_binding_membership.is_some() {
            let mut pending = vec![syntax];
            while let Some(reference) = pending.pop() {
                let Some(node) = self.host.program_rir(program).type_syntax().node(reference)
                else {
                    return ComptimeOutcome::RuntimeDependent;
                };
                if let rue_rir::RirTypeSyntaxNode::Named(symbol) = node {
                    let Some(symbol) = self.host.program_rir(program).type_syntax().symbol(*symbol)
                    else {
                        return ComptimeOutcome::RuntimeDependent;
                    };
                    let name = self.host.name_from_symbol(program, (*symbol).into());
                    // An expression-local binding belongs to the active evaluator
                    // frame and is nearer than the staged lexical checkpoint. This
                    // projection is also needed by raw-map callers such as
                    // composite TypeConst and TypeIntrinsic.
                    if let Some(module) = env.local_modules.get(&name) {
                        types.to_mut().insert(name.clone(), module.clone());
                        values.to_mut().remove(&name);
                        continue;
                    }
                    if let Some(local) = env.locals.get(&name) {
                        if let Some(ty) = local.as_type().or_else(|| local.as_module_root()) {
                            types.to_mut().insert(name.clone(), ty);
                            values.to_mut().remove(&name);
                        } else if local.eligible_for_comptime_capture() {
                            values.to_mut().insert(name.clone(), local.clone());
                            types.to_mut().remove(&name);
                        } else {
                            types.to_mut().remove(&name);
                            values.to_mut().remove(&name);
                            return ComptimeOutcome::RuntimeDependent;
                        }
                        continue;
                    }
                    if let Some(binding) = env
                        .local_binding_membership
                        .as_ref()
                        .and_then(|membership| membership(&name))
                    {
                        match binding {
                            ComptimeLocalBinding::Type(ty) => {
                                types.to_mut().insert(name.clone(), ty);
                                values.to_mut().remove(&name);
                            }
                            ComptimeLocalBinding::Runtime => {
                                types.to_mut().remove(&name);
                                values.to_mut().remove(&name);
                                return ComptimeOutcome::RuntimeDependent;
                            }
                        }
                    }
                }
                if !self
                    .host
                    .program_rir(program)
                    .type_syntax()
                    .visit_child_references(reference, |child| pending.push(child))
                {
                    return ComptimeOutcome::RuntimeDependent;
                }
            }
        }
        // A path rooted at a `let`-bound module, of this block or of the
        // enclosing body, walks from that module: its root reaches the
        // resolver as a module-typed substitution, as the body's own
        // annotations see it (RUE-2426, RUE-2445). The root is classified by
        // the one lexical rule module-path decoding uses. A bare name bound
        // to a runtime binding the maps do not carry is runtime-dependent,
        // as the staged walk above treats it, so the resolver's failure
        // below is a genuine one.
        if !env.local_modules.is_empty() || env.local_module_membership.is_some() {
            let mut pending = vec![syntax];
            while let Some(reference) = pending.pop() {
                let arena = self.host.program_rir(program).type_syntax();
                let path = match arena.node(reference) {
                    Some(rue_rir::RirTypeSyntaxNode::Qualified { path })
                    | Some(rue_rir::RirTypeSyntaxNode::TypeCall { path, .. }) => Some(*path),
                    Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) => {
                        if let Some(symbol) = arena.symbol(*symbol) {
                            let name = self.host.name_from_symbol(program, (*symbol).into());
                            if !types.contains_key(&name)
                                && !values.contains_key(&name)
                                && !env.locals.contains_key(&name)
                                && !env.local_modules.contains_key(&name)
                                && (env.is_runtime_local_name(&name)
                                    || env.runtime_binding_names.contains(&name))
                            {
                                return ComptimeOutcome::RuntimeDependent;
                            }
                        }
                        None
                    }
                    _ => None,
                };
                let root = path
                    .and_then(|path| arena.words(path))
                    .filter(|words| words.len() > 1)
                    .and_then(|words| {
                        arena.symbol(rue_rir::RirTypeSyntaxSymbol::from_u32(words[0]))
                    })
                    .map(|symbol| self.host.name_from_symbol(program, (*symbol).into()));
                if let Some(root) = root
                    && let Some(Some(module)) = Self::lexical_path_root(&root, env)
                    && self.host.type_is_module(&module)
                {
                    types.to_mut().insert(root.clone(), module);
                    values.to_mut().remove(&root);
                }
                if !self
                    .host
                    .program_rir(program)
                    .type_syntax()
                    .visit_child_references(reference, |child| pending.push(child))
                {
                    return ComptimeOutcome::RuntimeDependent;
                }
            }
        }
        match self.host.begin_comptime_type_syntax(
            program,
            syntax,
            types.as_ref(),
            values.as_ref(),
            span,
        ) {
            ComptimeOutcome::Known(ComptimeStructuredTypeResolution::Ready(value)) => {
                ComptimeOutcome::Known(value)
            }
            ComptimeOutcome::Known(ComptimeStructuredTypeResolution::Suspended(suspension)) => {
                self.drive_structured_type(suspension, span)
            }
            ComptimeOutcome::RuntimeDependent => ComptimeOutcome::RuntimeDependent,
            ComptimeOutcome::NotReady => ComptimeOutcome::NotReady,
            ComptimeOutcome::UnsupportedContext => ComptimeOutcome::UnsupportedContext,
            ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
            ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
            ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
        }
    }

    /// Classify every named array length in `syntax` by the lexical scope
    /// before the host's map-based type resolver sees it, exactly as a
    /// repeat count is classified (`eval_array_repeat`). A length naming a
    /// runtime binding makes the reduction runtime-dependent, and one naming
    /// a type or another non-integer binding is the host's array-length
    /// diagnostic. Neither may fall through to a same-named `const`, which
    /// the map-based resolver would otherwise reach (spec 7.1:32, 7.1:33,
    /// RUE-2446). An unbound name and an integer binding are left to the
    /// resolver.
    fn check_named_array_lengths(
        &mut self,
        program: &H::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<(), H::Failure> {
        let mut pending = vec![syntax];
        while let Some(reference) = pending.pop() {
            let arena = self.host.program_rir(program).type_syntax();
            let length_symbol = match arena.node(reference) {
                Some(rue_rir::RirTypeSyntaxNode::Array { length, .. }) => match arena.node(*length)
                {
                    Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) => {
                        arena.symbol(*symbol).copied()
                    }
                    _ => None,
                },
                _ => None,
            };
            // Malformed syntax is the resolver's to report; this pass only
            // classifies the lengths it can read.
            arena.visit_child_references(reference, |child| pending.push(child));
            let Some(symbol) = length_symbol else {
                continue;
            };
            let name = self.host.name_from_symbol(program, symbol.into());
            let binding = Self::classify_array_length_binding(env, &name);
            // An unbound name and an integer binding are the resolver's own
            // to convert, with its own diagnostics for a negative or
            // oversized value.
            match &binding {
                ComptimeArrayLengthBinding::Unbound => continue,
                ComptimeArrayLengthBinding::LocalValue(value) if value.as_integer().is_some() => {
                    continue;
                }
                _ => {}
            }
            let site = self.diagnostic_site(span);
            outcome_value!(self.host.resolve_named_array_length(
                &name,
                &site,
                Some(&env.value_subst),
                binding,
            ));
        }
        ComptimeOutcome::Known(())
    }

    /// The host-side name for `Self` as `roots` spell it, or `None` when no
    /// reachable type syntax names it. `Self` is a keyword rather than a
    /// declared symbol, so no host interns it on its own; the anonymous
    /// nominal arms recover the name from the owning program's type-syntax
    /// arena, exactly as the substitution walk recovers every other named
    /// type (RUE-2223).
    pub(crate) fn self_type_name(
        &self,
        program: &H::ProgramKey,
        roots: impl IntoIterator<Item = rue_rir::RirTypeSyntaxRef>,
    ) -> Option<H::Name> {
        let mut pending = roots.into_iter().collect::<Vec<_>>();
        while let Some(reference) = pending.pop() {
            let arena = self.host.program_rir(program).type_syntax();
            if let Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) = arena.node(reference)
                && let Some(symbol) = arena.symbol(*symbol)
            {
                let name = self.host.name_from_symbol(program, (*symbol).into());
                if self.host.display_name(&name) == "Self" {
                    return Some(name);
                }
            }
            if !self
                .host
                .program_rir(program)
                .type_syntax()
                .visit_child_references(reference, |child| pending.push(child))
            {
                return None;
            }
        }
        None
    }

    /// Every type syntax an anonymous struct's declaration spells: its field
    /// types (`field_types`) and each method's parameter and result types.
    /// These are the roots in which `Self` may name the struct being built, so
    /// a composite method signature (`borrow s: [Self]`, `-> [Self; 1]`)
    /// binds it just as a field type does (RUE-2579).
    pub(crate) fn anon_struct_type_syntax_roots(
        &self,
        program: &H::ProgramKey,
        field_types: impl IntoIterator<Item = rue_rir::RirTypeSyntaxRef>,
        methods: &rue_rir::RirAnonStructMethodsRange,
    ) -> Vec<rue_rir::RirTypeSyntaxRef> {
        let rir = self.host.program_rir(program);
        let mut roots = field_types.into_iter().collect::<Vec<_>>();
        for method_ref in rir.anon_struct_methods(methods).to_vec() {
            if let InstData::FnDecl {
                params,
                return_type,
                ..
            } = &rir.get(method_ref).data
            {
                roots.extend(
                    rir.params(params)
                        .to_vec()
                        .into_iter()
                        .map(|parameter| parameter.ty),
                );
                roots.push(*return_type);
            }
        }
        roots
    }

    /// Decode anonymous method signatures from RIR exactly once, at the AIR
    /// boundary. Hosts receive the resolved descriptor below and therefore do
    /// not need to interpret `FnDecl`, parameter ranges, or type syntax.
    pub(crate) fn decode_anon_method_descriptors(
        &mut self,
        program: &H::ProgramKey,
        methods: &rue_rir::RirAnonStructMethodsRange,
        types: &AHashMap<H::Name, H::Type>,
        values: &AHashMap<H::Name, H::Value>,
    ) -> ComptimeOutcome<Vec<ComptimeMethodDescriptor<H::Name, H::Type>>, H::Failure> {
        let env = ComptimeEnv::new();
        self.decode_anon_method_descriptors_with_env(program, methods, &env, types, values)
    }

    fn decode_anon_method_descriptors_with_env(
        &mut self,
        program: &H::ProgramKey,
        methods: &rue_rir::RirAnonStructMethodsRange,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        types: &AHashMap<H::Name, H::Type>,
        values: &AHashMap<H::Name, H::Value>,
    ) -> ComptimeOutcome<Vec<ComptimeMethodDescriptor<H::Name, H::Type>>, H::Failure> {
        let method_refs = self
            .host
            .program_rir(program)
            .anon_struct_methods(methods)
            .to_vec();
        let mut descriptors = Vec::with_capacity(method_refs.len());
        for method_ref in method_refs {
            let (instruction_data, method_span) = {
                let instruction = self.host.program_rir(program).get(method_ref);
                (instruction.data.clone(), instruction.span)
            };
            let InstData::FnDecl {
                name,
                params,
                return_type,
                has_self,
                self_mode,
                returns_borrow,
                returns_inout,
                ..
            } = instruction_data
            else {
                let site = ComptimeDiagnosticSite::new(program.clone(), method_span);
                return ComptimeOutcome::HostFailure(self.host.non_function_anon_method(&site));
            };
            let method_name = self.host.name_from_symbol(program, name.into());
            let parameter_data = self.host.program_rir(program).params(&params).to_vec();
            let parameter_names = parameter_data
                .iter()
                .map(|parameter| self.host.name_from_symbol(program, parameter.name.into()))
                .collect();
            // Preserve declaration-level diagnostic priority: reject an own
            // comptime type parameter before any other parameter or result
            // syntax can suspend or fail.
            if parameter_data.iter().any(|parameter| {
                parameter.is_comptime
                    && self
                        .host
                        .rir_type_named_symbol(program, parameter.ty)
                        .is_some_and(|name| self.host.display_name(&name) == "type")
            }) {
                let site = ComptimeDiagnosticSite::new(program.clone(), method_span);
                return ComptimeOutcome::HostFailure(self.host.unsupported_anon_method_type_param(
                    &self.host.display_name(&method_name),
                    &site,
                ));
            }
            let mut parameters = Vec::with_capacity(parameter_data.len());
            for parameter in parameter_data {
                let is_self = self
                    .host
                    .rir_type_named_symbol(program, parameter.ty)
                    .is_some_and(|name| self.host.display_name(&name) == "Self");
                let is_comptime_type = parameter.is_comptime
                    && self
                        .host
                        .rir_type_named_symbol(program, parameter.ty)
                        .is_some_and(|name| self.host.display_name(&name) == "type");
                let ty = if is_self {
                    ComptimeMethodType::SelfType
                } else {
                    match self.evaluate_comptime_type_syntax(
                        program,
                        parameter.ty,
                        env,
                        types,
                        values,
                        method_span,
                    ) {
                        ComptimeOutcome::Known(ty) => ComptimeMethodType::Concrete(ty),
                        ComptimeOutcome::RuntimeDependent | ComptimeOutcome::UnsupportedContext => {
                            ComptimeMethodType::Unsupported(
                                self.host
                                    .rir_type_named_symbol(program, parameter.ty)
                                    .map_or_else(
                                        || self.host.render_rir_type(program, parameter.ty),
                                        |name| self.host.display_name(&name),
                                    ),
                            )
                        }
                        ComptimeOutcome::NotReady => return ComptimeOutcome::NotReady,
                        ComptimeOutcome::Trap(trap) => return ComptimeOutcome::Trap(trap),
                        ComptimeOutcome::HostFailure(error) => {
                            return ComptimeOutcome::HostFailure(error);
                        }
                        ComptimeOutcome::Abort(error) => return ComptimeOutcome::Abort(error),
                    }
                };
                parameters.push(ComptimeMethodParameter {
                    ty,
                    mode: parameter.mode,
                    is_comptime: parameter.is_comptime,
                    is_comptime_type,
                });
            }
            let result = if self
                .host
                .rir_type_named_symbol(program, return_type)
                .is_some_and(|name| self.host.display_name(&name) == "Self")
            {
                ComptimeMethodType::SelfType
            } else {
                match self.evaluate_comptime_type_syntax(
                    program,
                    return_type,
                    env,
                    types,
                    values,
                    method_span,
                ) {
                    ComptimeOutcome::Known(ty) => ComptimeMethodType::Concrete(ty),
                    ComptimeOutcome::RuntimeDependent | ComptimeOutcome::UnsupportedContext => {
                        ComptimeMethodType::Unsupported(
                            self.host
                                .rir_type_named_symbol(program, return_type)
                                .map_or_else(
                                    || self.host.render_rir_type(program, return_type),
                                    |name| self.host.display_name(&name),
                                ),
                        )
                    }
                    ComptimeOutcome::NotReady => return ComptimeOutcome::NotReady,
                    ComptimeOutcome::Trap(trap) => return ComptimeOutcome::Trap(trap),
                    ComptimeOutcome::HostFailure(error) => {
                        return ComptimeOutcome::HostFailure(error);
                    }
                    ComptimeOutcome::Abort(error) => return ComptimeOutcome::Abort(error),
                }
            };
            // A named function's return type may not be or hold a slice view
            // (spec 7.2:4, ADR-0043); an anonymous method's signature has no
            // declaration query, so its producer reduction applies the rule.
            if let ComptimeMethodType::Concrete(ty) = &result
                && self.host.type_contains_slice(ty)
            {
                let site = ComptimeDiagnosticSite::new(program.clone(), method_span);
                return ComptimeOutcome::HostFailure(self.host.slice_return_anon_method(&site));
            }
            descriptors.push(ComptimeMethodDescriptor {
                name: method_name,
                has_self,
                self_mode,
                returns_borrow,
                returns_inout,
                parameters,
                parameter_names,
                result,
                declaration_span: method_span,
            });
        }
        ComptimeOutcome::Known(descriptors)
    }

    fn program_rir(&self) -> &Rir {
        let frame = self
            .frames
            .last()
            .expect("comptime evaluation requires an active frame");
        self.host.program_rir(&frame.program)
    }

    fn program_key(&self) -> H::ProgramKey {
        self.frames
            .last()
            .expect("comptime evaluation requires an active frame")
            .program
            .clone()
    }

    fn diagnostic_site(&self, span: Span) -> ComptimeDiagnosticSite<H::ProgramKey> {
        ComptimeDiagnosticSite::new(self.program_key(), span)
    }

    fn decode_expression_intrinsic(
        &self,
        name: H::Name,
        args: &RirCallArgsRange,
    ) -> Result<DecodedComptimeExpressionIntrinsic<H::Name>, String> {
        let program = self.program_key();
        let arguments = self.program_rir().intrinsic_args(args).to_vec();
        let display_name = self.host.display_name(&name);
        let Some(intrinsic) = ComptimeExpressionIntrinsic::from_name(&display_name) else {
            return Err(display_name);
        };
        let request = match intrinsic {
            ComptimeExpressionIntrinsic::Import => {
                let sole_string_literal = (arguments.len() == 1)
                    .then(|| match self.program_rir().get(arguments[0].value).data {
                        InstData::StringConst { content, .. } => {
                            Some(self.host.name_from_symbol(&program, content.into()))
                        }
                        _ => None,
                    })
                    .flatten();
                ComptimeExpressionIntrinsicRequest::Import {
                    argument_count: arguments.len(),
                    sole_string_literal,
                }
            }
            ComptimeExpressionIntrinsic::Target(target) => {
                ComptimeExpressionIntrinsicRequest::Target {
                    intrinsic: target,
                    argument_count: arguments.len(),
                }
            }
        };
        let site_kind = match &request {
            ComptimeExpressionIntrinsicRequest::Import {
                sole_string_literal: Some(_),
                ..
            } => ComptimeSiteKind::Import,
            ComptimeExpressionIntrinsicRequest::Import { .. }
            | ComptimeExpressionIntrinsicRequest::Target { .. } => ComptimeSiteKind::Intrinsic,
        };
        Ok(DecodedComptimeExpressionIntrinsic { request, site_kind })
    }

    fn semantic_site(
        &self,
        inst_ref: InstRef,
        kind: ComptimeSiteKind,
        span: Span,
    ) -> ComptimeSite<H::ProgramKey> {
        let program = self.program_key();
        let rir = self.host.program_rir(&program);
        let mut sites = Vec::new();
        for (candidate, instruction) in rir.iter() {
            let candidate_kind = match &instruction.data {
                InstData::Intrinsic { name, args } => self
                    .decode_expression_intrinsic(
                        self.host.name_from_symbol(&program, (*name).into()),
                        args,
                    )
                    .ok()
                    .map(|decoded| decoded.site_kind),
                InstData::EnumVariant { .. } if kind == ComptimeSiteKind::EnumVariant => {
                    Some(ComptimeSiteKind::EnumVariant)
                }
                InstData::FieldGet { .. } if kind == ComptimeSiteKind::Member => {
                    Some(ComptimeSiteKind::Member)
                }
                InstData::MethodCall { .. } if kind == ComptimeSiteKind::Member => {
                    Some(ComptimeSiteKind::Member)
                }
                _ => None,
            };
            if candidate_kind == Some(kind) {
                sites.push((instruction.span.start, instruction.span.end, candidate));
            }
        }
        sites.sort_by_key(|(start, end, candidate)| (*start, *end, candidate.as_u32()));
        let occurrence = sites
            .iter()
            .position(|(_, _, candidate)| *candidate == inst_ref)
            .expect("classified comptime site must be present in its owning RIR");
        let occurrence =
            u32::try_from(occurrence).expect("comptime site occurrence must fit in u32");
        ComptimeSite::new(program, kind, occurrence, span)
    }

    fn name_from_rir(&self, symbol: SymbolHandle) -> H::Name {
        let frame = self
            .frames
            .last()
            .expect("comptime evaluation requires an active frame");
        let name = self.host.name_from_symbol(&frame.program, symbol);
        frame.name_bindings.get(&name).cloned().unwrap_or(name)
    }

    pub fn evaluate(
        &mut self,
        frame: ComptimeFrame<
            H::Value,
            H::Type,
            H::Name,
            H::File,
            H::ProgramKey,
            H::CanonicalIdentity,
        >,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        // Public expression evaluation is intentionally ticket-free. Named
        // frames may only enter through the admitted-call path, after depth
        // and canonical-producer checks have issued their mandatory ticket.
        if frame.name.is_some() {
            return ComptimeOutcome::UnsupportedContext;
        }
        let body = frame.body;
        let previous_expected = env.expected_result.clone();
        env.expected_result = frame.expected_result.clone();
        // A root's result position takes the type its frame expects: a
        // callable body's declared return type, exactly as an entered call
        // frame's does, and a `const` initializer's declared type, as
        // `let x: T = e;` gives `e` its type at run time (spec 3.12:10,
        // 3.12:11). An expression root expects none.
        let literal_type = frame.expected_result.clone();
        self.frames.push(frame);
        let result = self.eval_typed(body, literal_type, env);
        self.frames.pop();
        env.expected_result = previous_expected;
        result
    }

    /// Evaluate only an if selector and return the canonical selection fact.
    /// This is used by staged inference so selector evaluation has exactly the
    /// same typed arithmetic and diagnostic behavior as semantic analysis.
    pub fn select_branch(
        &mut self,
        program: H::ProgramKey,
        condition: InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<ComptimeSelection, H::Failure> {
        match self.evaluate(ComptimeFrame::expression(program, condition), env) {
            ComptimeOutcome::Known(value) => match value.as_boolean() {
                Some(taken) => ComptimeOutcome::Known(ComptimeSelection::Branch { taken }),
                None => ComptimeOutcome::RuntimeDependent,
            },
            ComptimeOutcome::RuntimeDependent => ComptimeOutcome::RuntimeDependent,
            ComptimeOutcome::NotReady => ComptimeOutcome::NotReady,
            ComptimeOutcome::UnsupportedContext => ComptimeOutcome::UnsupportedContext,
            ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
            ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
            ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
        }
    }

    /// Evaluate only a match scrutinee and return the first matching source
    /// arm. Pattern decoding and matching remain owned by this engine/host
    /// boundary; callers never recreate the selector policy.
    pub fn select_match(
        &mut self,
        program: H::ProgramKey,
        scrutinee: InstRef,
        arms: &rue_rir::RirMatchArmsRange,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<ComptimeSelection, H::Failure> {
        let frame = ComptimeFrame::expression(program, scrutinee);
        let body = frame.body;
        let previous_expected = env.expected_result.clone();
        env.expected_result = frame.expected_result.clone();
        self.frames.push(frame);
        let value = self.eval(body, env);
        let selected = match value {
            ComptimeOutcome::Known(value) => {
                let patterns = self
                    .program_rir()
                    .match_arms(arms)
                    .iter()
                    .map(|(pattern, body)| {
                        (
                            self.decode_match_pattern(&self.program_key(), &pattern),
                            comptime_match_pattern_head(&pattern),
                            body,
                        )
                    })
                    .collect::<Vec<_>>();
                {
                    let mut selected = ComptimeOutcome::RuntimeDependent;
                    for (index, (pattern, head, _)) in patterns.into_iter().enumerate() {
                        let head = match head {
                            Some(head) => {
                                match self.resolve_match_pattern_head(&head, env, Span::new(0, 0)) {
                                    ComptimeOutcome::Known(head) => head,
                                    ComptimeOutcome::HostFailure(error) => {
                                        selected = ComptimeOutcome::HostFailure(error);
                                        break;
                                    }
                                    ComptimeOutcome::Abort(error) => {
                                        selected = ComptimeOutcome::Abort(error);
                                        break;
                                    }
                                    ComptimeOutcome::Trap(trap) => {
                                        selected = ComptimeOutcome::Trap(trap);
                                        break;
                                    }
                                    _ => None,
                                }
                            }
                            None => None,
                        };
                        match self.match_arm_pattern(
                            &pattern,
                            head.as_ref(),
                            &value,
                            &self.diagnostic_site(Span::new(0, 0)),
                        ) {
                            Ok(Some(true)) => {
                                selected =
                                    ComptimeOutcome::Known(ComptimeSelection::Match { arm: index });
                                break;
                            }
                            Ok(Some(false)) => {}
                            Ok(None) => {}
                            Err(ComptimeHostError::HostFailure(error)) => {
                                selected = ComptimeOutcome::HostFailure(error);
                                break;
                            }
                            Err(ComptimeHostError::Abort(error)) => {
                                selected = ComptimeOutcome::Abort(error);
                                break;
                            }
                        }
                    }
                    selected
                }
            }
            ComptimeOutcome::RuntimeDependent => ComptimeOutcome::RuntimeDependent,
            ComptimeOutcome::NotReady => ComptimeOutcome::NotReady,
            ComptimeOutcome::UnsupportedContext => ComptimeOutcome::UnsupportedContext,
            ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
            ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
            ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
        };
        self.frames.pop();
        env.expected_result = previous_expected;
        selected
    }

    /// Evaluate a named call through a child call. The body host receives
    /// only the semantically named call operation; recursive expression edges
    /// stay in this engine.
    #[inline(never)]
    fn evaluate_call(
        &mut self,
        name: H::Name,
        args: &rue_rir::RirCallArgsRange,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let args = self.program_rir().call_args(args).to_vec();
        let arg_modes: Vec<ComptimeArgMode> = args
            .iter()
            .map(|arg| (arg.mode, self.program_rir().get(arg.value).span))
            .collect();
        let admission = host_value!(self.host.admit_comptime_call(
            name.clone(),
            args.len(),
            &arg_modes,
            env,
            false
        ));
        let Some(admission) = admission else {
            return self.evaluate_builtin_type_call(name, &args, env, span);
        };
        let mut binding = host_value!(self.host.begin_comptime_call_binding(
            &admission,
            args.len(),
            span,
        ));
        outcome_value!(self.evaluate_call_arguments(&args, env, &mut binding, span));
        let bound = host_value!(self.host.finish_comptime_call_binding(binding, span));
        let Some(bound) = bound else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let preparation = host_value!(self.host.prepare_comptime_call(admission, bound, span));
        let Some(preparation) = preparation else {
            return ComptimeOutcome::RuntimeDependent;
        };
        match preparation {
            ComptimeCallPreparation::Memoized(outcome) => outcome,
            ComptimeCallPreparation::Enter { frame, ticket } => {
                self.enter_prepared_call(frame, ticket, span)
            }
        }
    }

    /// A call the host admitted no callable for may still be a *builtin type
    /// constructor* call in expression position — `identity(Str(4), "hi")`,
    /// `Option(Str(4))`, `let T = Str(4);` (RUE-2266). Reduce its arguments
    /// the way any comptime call's arguments are reduced, then let the host
    /// spell the type. Anything else stays runtime-dependent, exactly as an
    /// unadmitted call was before.
    #[inline(never)]
    fn evaluate_builtin_type_call(
        &mut self,
        name: H::Name,
        args: &[rue_rir::RirCallArg],
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let Some(file) = env.defining_file.clone() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        // A local binding of the same name is the ordinary lexical answer and
        // shadows the builtin spelling, as it does for a named type value.
        if env.locals.contains_key(&name)
            || env.local_modules.contains_key(&name)
            || env.type_subst.contains_key(&name)
            || env.value_subst.contains_key(&name)
        {
            return ComptimeOutcome::RuntimeDependent;
        }
        // Classify before reducing anything. Most unadmitted calls are
        // ordinary runtime calls, and their arguments must stay unevaluated:
        // folding `f(1 / divisor)` here would raise this call's trap or
        // diagnostic for an expression that only ever runs at run time.
        if !self.host.is_builtin_type_constructor(&name) {
            return ComptimeOutcome::RuntimeDependent;
        }
        let mut arguments = Vec::with_capacity(args.len());
        for arg in args {
            let previous_expected = env.expected_result.take();
            let value = self.eval(arg.value, env);
            env.expected_result = previous_expected;
            match value {
                ComptimeOutcome::Known(value) => arguments.push(value),
                other => return Self::discard_rejection(other),
            }
        }
        let Some(ty) = host_value!(
            self.host
                .reduce_builtin_type_call(file, name, &arguments, span)
        ) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        ComptimeOutcome::Known(H::Value::type_value(ty))
    }

    /// Reduce call arguments in source order while retaining only the
    /// engine-derived provenance needed by semantic binding. Each child is
    /// reduced before its source node is inspected, while the owning program
    /// key is retained across foreign-frame evaluation.
    #[inline(never)]
    fn evaluate_call_arguments(
        &mut self,
        args: &[rue_rir::RirCallArg],
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        binding: &mut H::CallBinding,
        span: Span,
    ) -> ComptimeOutcome<(), H::Failure> {
        for (index, arg) in args.iter().enumerate() {
            let program = self.program_key();
            let previous_expected = env.expected_result.clone();
            let parameter_type = self.host.comptime_call_parameter_type(binding, index);
            env.expected_result = parameter_type.clone();
            let value = match self.eval_typed(arg.value, parameter_type, env) {
                ComptimeOutcome::Known(value) => {
                    match self.declared_integer_value(arg.value, value, env) {
                        ComptimeOutcome::Known(value) => value,
                        other => {
                            env.expected_result = previous_expected;
                            return Self::discard_rejection(other);
                        }
                    }
                }
                other => {
                    env.expected_result = previous_expected;
                    return Self::discard_rejection(other);
                }
            };
            env.expected_result = previous_expected;
            // A module is not a value (10.4:6), so an argument reducing to one
            // — a call to a module-returning `-> type` function — is no more
            // compile-time known than a module path in the same position
            // (RUE-2420).
            if self.host.comptime_method_receiver_policy()
                == ComptimeMethodReceiverPolicy::SyntacticModulePath
                && value.as_module_root().is_some()
            {
                return ComptimeOutcome::RuntimeDependent;
            }
            let direct_unit_literal = matches!(
                &self.host.program_rir(&program).get(arg.value).data,
                InstData::UnitConst
            );
            #[cfg(test)]
            {
                self.provenance_classifications += 1;
            }
            let accepted = host_value!(self.host.bind_comptime_call_argument(
                binding,
                ComptimeCallArgument::new(value, direct_unit_literal),
                index,
                span,
            ));
            if !accepted {
                return ComptimeOutcome::RuntimeDependent;
            }
        }
        ComptimeOutcome::Known(())
    }

    #[inline(never)]
    fn enter_prepared_call(
        &mut self,
        frame: ComptimeFrame<
            H::Value,
            H::Type,
            H::Name,
            H::File,
            H::ProgramKey,
            H::CanonicalIdentity,
        >,
        ticket: H::CompletionTicket,
        call_span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        // Root expression frames are intentionally ticket-free. A host must
        // not be able to smuggle one through Enter and silently bypass the
        // enter/finish lifecycle.
        if frame.name.is_none() {
            return ComptimeOutcome::UnsupportedContext;
        }
        self.enter_call(frame, ticket, call_span)
    }

    #[inline(never)]
    fn enter_call(
        &mut self,
        frame: ComptimeFrame<
            H::Value,
            H::Type,
            H::Name,
            H::File,
            H::ProgramKey,
            H::CanonicalIdentity,
        >,
        ticket: H::CompletionTicket,
        call_span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        self.run_frame(frame, ticket, call_span)
    }

    pub fn evaluate_frame(
        &mut self,
        frame: ComptimeFrame<
            H::Value,
            H::Type,
            H::Name,
            H::File,
            H::ProgramKey,
            H::CanonicalIdentity,
        >,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let mut env = ComptimeEnv::with_subst(&frame.type_bindings, &frame.value_bindings);
        self.evaluate(frame, &mut env)
    }

    /// Evaluate an owned frame admitted by this engine's host on the current
    /// engine stack. The caller must pass the exact non-replayable completion
    /// ticket returned with the frame by `prepare_comptime_call`; this entry
    /// point never creates a child engine or dispatches a peer RIR walker.
    pub(crate) fn evaluate_entered_frame(
        &mut self,
        frame: ComptimeFrame<
            H::Value,
            H::Type,
            H::Name,
            H::File,
            H::ProgramKey,
            H::CanonicalIdentity,
        >,
        ticket: H::CompletionTicket,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let span = frame.span;
        self.run_frame(frame, ticket, span)
    }

    #[inline(never)]
    fn run_frame(
        &mut self,
        mut frame: ComptimeFrame<
            H::Value,
            H::Type,
            H::Name,
            H::File,
            H::ProgramKey,
            H::CanonicalIdentity,
        >,
        ticket: H::CompletionTicket,
        call_span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let entered_depth = self
            .frames
            .iter()
            .filter(|frame| frame.name.is_some() || frame.call_identity.is_some())
            .count();
        if frame.name.is_some() && comptime_depth_over_limit(entered_depth) {
            let site = ComptimeDiagnosticSite::new(frame.program.clone(), frame.function_span);
            return ComptimeOutcome::HostFailure(
                self.host
                    .depth_exceeded(frame.name.as_ref().expect("named frame"), &site),
            );
        }
        if let Some(name) = frame.name.clone() {
            let canonical_identity = if let Some(identity) = frame.call_identity.clone() {
                identity
            } else {
                host_value!(self.host.canonical_function_producer(
                    &frame.program,
                    &ticket,
                    name,
                    &frame.type_bindings,
                    &frame.value_bindings,
                    frame.span,
                ))
            };
            frame.call_identity = Some(canonical_identity);
            if let Some(value) = host_value!(self.host.lookup_completed_comptime_call(&frame)) {
                return ComptimeOutcome::Known(value);
            }
            // Admission and canonical producer issuance are complete. Only
            // now may a host activate the opaque completion ticket carried by
            // this frame; depth/producer failures above never activate it.
            host_value!(self.host.enter_comptime_call(&frame, &ticket));
        }
        let mut child_env = ComptimeEnv::with_subst(&frame.type_bindings, &frame.value_bindings);
        child_env.canonical_identity = frame.call_identity.clone();
        child_env.defining_file = frame.context.clone();
        child_env.expected_result = frame.expected_result.clone();
        let body = frame.body;
        let is_call = frame.name.is_some();
        // A call's body produces a value of its declared return type, so a
        // float literal in its result position meets spec 3.12:10 there. An
        // expression root's value is admitted by its consumer: a `const`
        // initializer or the body type checker's `comptime {}` result.
        let literal_type = is_call.then(|| frame.expected_result.clone()).flatten();
        self.frames.push(frame);
        let result = self.eval_typed(body, literal_type, &mut child_env);
        let frame = self.frames.pop().expect("comptime frame stack underflow");
        if is_call {
            let result = match result {
                ComptimeOutcome::HostFailure(error) => {
                    ComptimeOutcome::HostFailure(H::label_ctor_instantiation_site(error, call_span))
                }
                ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
                other => other,
            };
            self.host.finish_comptime_call(&frame, ticket, result)
        } else {
            result
        }
    }

    /// Evaluate a structural literal's child against the type of the slot it
    /// fills, restoring the enclosing expected result afterwards. The
    /// enclosing expected result is the type of the literal itself, so a
    /// child evaluated under it would type a nested array literal as its
    /// parent (RUE-2390). Every array element, struct field and enum payload
    /// goes through here, so this is also the one point where a reduced
    /// child is admitted into its slot, at the child's own span (RUE-2392,
    /// RUE-2395).
    fn eval_in_slot(
        &mut self,
        child: InstRef,
        slot: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let enclosing = std::mem::replace(&mut env.expected_result, slot.clone());
        let value = self.eval_typed(child, slot.clone(), env);
        env.expected_result = enclosing;
        match (value, slot) {
            (ComptimeOutcome::Known(value), Some(slot)) => {
                let value = outcome_value!(self.declared_integer_value(child, value, env));
                let site = self.diagnostic_site(self.program_rir().get(child).span);
                ComptimeOutcome::Known(host_value!(
                    self.host.admit_comptime_child(value, &slot, &site)
                ))
            }
            (value, _) => value,
        }
    }

    /// The type the host declares for `slot` of a literal of type `parent`,
    /// or none when the literal's own type is not known yet.
    fn child_slot_type(
        &mut self,
        parent: Option<&H::Type>,
        slot: ComptimeChildSlot<'_, H::Name>,
    ) -> ComptimeHostResult<Option<H::Type>, H::Failure> {
        match parent {
            Some(parent) => self.host.comptime_child_slot_type(parent, slot),
            None => Ok(None),
        }
    }

    /// The element slot type of an array literal: the element type of its
    /// contextual type, which is the expected result or, for a host that
    /// retains expression types, the literal's own resolved type.
    fn array_element_slot_type(
        &mut self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
    ) -> ComptimeHostResult<Option<H::Type>, H::Failure> {
        let contextual = env.expected_result.clone().or_else(|| {
            self.host
                .const_expr_type(&self.program_key(), env, inst_ref)
        });
        self.child_slot_type(contextual.as_ref(), ComptimeChildSlot::ArrayElement)
    }

    /// The type a structural literal at `inst_ref` is checked against: the
    /// type its own position declares (`declared`, the expression's
    /// [`ComptimeEnv::literal_type`]), or, for the root of an expression
    /// frame such as a `const` initializer, the frame's expected result. An
    /// enclosing expected result reaching an index base, a receiver, an
    /// operand or an unannotated `let` initializer is not one (RUE-2407).
    fn literal_context(
        &self,
        inst_ref: InstRef,
        declared: Option<H::Type>,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Option<H::Type> {
        declared.or_else(|| {
            let [root] = self.frames.as_slice() else {
                return None;
            };
            (root.call_identity.is_none() && root.body == inst_ref)
                .then(|| env.expected_result.clone())
                .flatten()
        })
    }

    /// Evaluate a child of an array literal whose type is only a hint: the
    /// hint types the child's own literals, but the child is not admitted
    /// into it, since no position declares it.
    fn eval_hinted(
        &mut self,
        child: InstRef,
        hint: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let enclosing = std::mem::replace(&mut env.expected_result, hint);
        let value = self.eval(child, env);
        env.expected_result = enclosing;
        value
    }

    /// Reduce an array literal's elements and resolve its type. A declared
    /// literal has its length admitted first and each element admitted into
    /// its slot; a hinted one reduces its elements at the hint only.
    fn eval_array_literal(
        &mut self,
        inst_ref: InstRef,
        elements: &[InstRef],
        declared: Option<&H::Type>,
        hinted: bool,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<(Option<H::Type>, Vec<H::Value>), H::Failure> {
        let mut order = ComptimeChildOrder::default();
        if let Some(declared) = declared {
            outcome_value!(self.admit_literal_shape(
                declared,
                ComptimeLiteralShape::Array {
                    len: elements.len() as u64,
                },
                Some(declared),
                span,
                &mut order,
            ));
        }
        let element_slot = host_value!(self.array_element_slot_type(env, inst_ref));
        let mut values = Vec::with_capacity(elements.len());
        for element in elements.iter().copied() {
            let outcome = if hinted {
                self.eval_hinted(element, element_slot.clone(), env)
            } else {
                self.eval_in_slot(element, element_slot.clone(), env)
            };
            if let Some(value) = outcome_value!(self.order_child(outcome, &mut order)) {
                values.push(value);
            }
        }
        let values = outcome_value!(order.finish(values));
        let ty = self.host.resolve_comptime_array_type(
            &self.program_key(),
            env,
            inst_ref,
            values.first(),
            values.len() as u64,
        );
        ComptimeOutcome::Known((ty, values))
    }

    /// Admit a structural literal's shape, and its own type against the
    /// type its position declares, before any child reduces. A failure the
    /// host orders is held in `order`, so a child's type mismatch is still
    /// reported first, as the body type checker reports it (RUE-2407).
    fn admit_literal_shape(
        &mut self,
        ty: &H::Type,
        shape: ComptimeLiteralShape<'_, H::Name>,
        declared: Option<&H::Type>,
        span: Span,
        order: &mut ComptimeChildOrder<H::Value, H::Failure>,
    ) -> ComptimeOutcome<(), H::Failure> {
        let site = self.diagnostic_site(span);
        match self
            .host
            .admit_comptime_literal_shape(ty, shape, declared, &site)
        {
            Ok(()) => ComptimeOutcome::Known(()),
            Err(ComptimeHostError::Abort(error)) => ComptimeOutcome::Abort(error),
            Err(ComptimeHostError::HostFailure(error)) => {
                match self.host.comptime_literal_failure_order(Some(&error)) {
                    ComptimeFailureOrder::AfterTypeChecks => {
                        order.hold(ComptimeOutcome::HostFailure(error));
                        ComptimeOutcome::Known(())
                    }
                    ComptimeFailureOrder::TypeCheck => {
                        order.hold_type_check(ComptimeOutcome::HostFailure(error));
                        ComptimeOutcome::Known(())
                    }
                    ComptimeFailureOrder::Immediate => ComptimeOutcome::HostFailure(error),
                }
            }
        }
    }

    /// Order one reduced child of a structural literal against its
    /// siblings: `Known(Some(value))` for a value, `Known(None)` for a
    /// failure held until every sibling's type check has run, and the
    /// outcome itself for one reported now.
    fn order_child(
        &mut self,
        outcome: ComptimeOutcome<H::Value, H::Failure>,
        order: &mut ComptimeChildOrder<H::Value, H::Failure>,
    ) -> ComptimeOutcome<Option<H::Value>, H::Failure> {
        let placement = match &outcome {
            ComptimeOutcome::Known(_) => None,
            ComptimeOutcome::HostFailure(error) => {
                Some(self.host.comptime_literal_failure_order(Some(error)))
            }
            ComptimeOutcome::Trap(_) | ComptimeOutcome::RuntimeDependent => {
                Some(self.host.comptime_literal_failure_order(None))
            }
            ComptimeOutcome::NotReady
            | ComptimeOutcome::UnsupportedContext
            | ComptimeOutcome::Abort(_) => Some(ComptimeFailureOrder::Immediate),
        };
        match (placement, outcome) {
            (_, ComptimeOutcome::Known(value)) => ComptimeOutcome::Known(Some(value)),
            (Some(ComptimeFailureOrder::AfterTypeChecks), held) => {
                order.hold(held);
                ComptimeOutcome::Known(None)
            }
            (_, now) => retype_outcome(now),
        }
    }

    /// Reduce an array-repeat literal, `hinted` saying whether its type is
    /// only an enclosing hint rather than one its position declares (see
    /// the `ArrayInit` arm).
    fn eval_array_repeat(
        &mut self,
        inst_ref: InstRef,
        value: InstRef,
        count: RepeatCount,
        hinted: bool,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let element_slot = host_value!(self.array_element_slot_type(env, inst_ref));
        let value = outcome_value!(if hinted {
            self.eval_hinted(value, element_slot, env)
        } else {
            self.eval_in_slot(value, element_slot, env)
        });
        let len = match count {
            RepeatCount::Literal(n) => n,
            RepeatCount::Named(sym) => {
                let name = self.name_from_rir(sym.into());
                let site = self.diagnostic_site(span);
                let binding = Self::classify_array_length_binding(env, &name);
                outcome_value!(self.host.resolve_named_array_length(
                    &name,
                    &site,
                    Some(&env.value_subst),
                    binding,
                ))
            }
        };
        if let Some(elem_ty) = value.as_type() {
            // A repeat over a type literal is itself a comptime type.
            let array_ty = self.host.get_or_create_array_type(elem_ty, len);
            return ComptimeOutcome::Known(H::Value::type_value(array_ty));
        }
        // A reduced value repeat is a structural array literal. Its
        // contextual type is resolved through the same array contract
        // as ArrayInit, then the host performs one bounded admission.
        let Some(array_ty) = self.host.resolve_comptime_array_type(
            &self.program_key(),
            env,
            inst_ref,
            Some(&value),
            len,
        ) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let site = self.diagnostic_site(span);
        let outcome = self
            .host
            .resolve_comptime_array_repeat(array_ty, value, len, &site);
        if hinted && let ComptimeOutcome::HostFailure(_) = outcome {
            return ComptimeOutcome::RuntimeDependent;
        }
        outcome
    }

    /// Reduce an enum variant's payload in source order, each argument
    /// against the declared type of its payload position, once the variant
    /// and its payload count are admitted at the constructor's `span`.
    /// `declared` is the type the constructor's position declares, if any.
    fn eval_enum_payload(
        &mut self,
        enum_type: &H::Type,
        variant: &H::Name,
        args: &[rue_rir::RirCallArg],
        declared: Option<&H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<Vec<H::Value>, H::Failure> {
        let mut order = ComptimeChildOrder::default();
        outcome_value!(self.admit_literal_shape(
            enum_type,
            ComptimeLiteralShape::EnumVariant {
                variant,
                payloads: args.len(),
            },
            declared,
            span,
            &mut order,
        ));
        let mut payload = Vec::with_capacity(args.len());
        for (index, arg) in args.iter().enumerate() {
            let slot = host_value!(self.child_slot_type(
                Some(enum_type),
                ComptimeChildSlot::EnumPayload { variant, index },
            ));
            let outcome = self.eval_in_slot(arg.value, slot, env);
            if let Some(value) = outcome_value!(self.order_child(outcome, &mut order)) {
                payload.push(value);
            }
        }
        order.finish(payload)
    }

    #[allow(clippy::too_many_arguments)]
    fn evaluate_method_call(
        &mut self,
        inst_ref: InstRef,
        receiver: InstRef,
        method: H::Name,
        args: &rue_rir::RirCallArgsRange,
        declared: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let args = self.program_rir().call_args(args).to_vec();
        if matches!(
            self.host.comptime_method_receiver_policy(),
            ComptimeMethodReceiverPolicy::SyntacticModulePath
        ) {
            let type_value = match self.program_rir().get(receiver).data {
                InstData::VarRef { name, .. } => {
                    let name = self.name_from_rir(name.into());
                    host_value!(
                        self.host
                            .resolve_named_type_value(&self.program_key(), name, span,)
                    )
                }
                _ => None,
            };
            // An enum receiver spelled through a module (`lib.Choice.A(9)`)
            // or as an inline type-constructor head (`Result(i32, i32).Ok(1)`,
            // `lib.Result(i32, i32).Ok(1)`) constructs a variant exactly as a
            // bare enum name does (RUE-2222). A qualified path resolves
            // through the walker the `FieldGet` type-path arm uses; a head is
            // evaluated. Only variant constructors are taken here: any other
            // receiver (`lib.nums.max(..)`, a runtime call) keeps the reading
            // below.
            let mut computed_receiver = None;
            let receiver_enum = match self.program_rir().get(receiver).data {
                _ if type_value.is_some() => None,
                InstData::FieldGet { .. } => match self.decode_module_path(receiver, env) {
                    Some(path) => host_value!(self.host.resolve_comptime_type_path(
                        path.file,
                        path.root_module.as_ref(),
                        &path.segments,
                        span
                    ))
                    .and_then(|value| value.as_type()),
                    None => None,
                },
                InstData::Call { .. } | InstData::MethodCall { .. } => {
                    match self.eval(receiver, env) {
                        ComptimeOutcome::Known(value) => {
                            computed_receiver = value.as_module_root().or_else(|| value.as_type());
                            value.as_type()
                        }
                        _ => None,
                    }
                }
                _ => None,
            };
            if let Some(enum_type) = receiver_enum
                && self.host.type_is_enum(&enum_type)
            {
                let payload = outcome_value!(self.eval_enum_payload(
                    &enum_type,
                    &method,
                    &args,
                    declared.as_ref(),
                    env,
                    span
                ));
                let site = self.semantic_site(inst_ref, ComptimeSiteKind::Member, span);
                return self.host.resolve_comptime_enum_variant_with_payload(
                    enum_type, method, payload, &site, span,
                );
            }
            // A call heading a member call (`f().add(30)`, `S.md().add(30)`)
            // names the member of the type value it reduced to, exactly as
            // the same value bound to a `let` does (RUE-2613): a module's
            // function, or a struct's associated function.
            if let Some(receiver_type) = computed_receiver {
                if self.host.type_is_module(&receiver_type) {
                    let Some(file) = env.defining_file.clone() else {
                        return ComptimeOutcome::RuntimeDependent;
                    };
                    // A computed root has no spelling; with a root module
                    // the walker reads only the segments after the first.
                    let name = host_value!(self.host.resolve_module_comptime_callable(
                        file,
                        Some(&receiver_type),
                        std::slice::from_ref(&method),
                        method.clone(),
                        span
                    ));
                    let Some(name) = name else {
                        return ComptimeOutcome::RuntimeDependent;
                    };
                    let arg_modes: Vec<ComptimeArgMode> = args
                        .iter()
                        .map(|arg| (arg.mode, self.program_rir().get(arg.value).span))
                        .collect();
                    let admission = host_value!(self.host.admit_comptime_call(
                        name,
                        args.len(),
                        &arg_modes,
                        env,
                        true
                    ));
                    let Some(admission) = admission else {
                        return ComptimeOutcome::RuntimeDependent;
                    };
                    return self.evaluate_admitted_call(admission, &args, env, span);
                }
                let admission = host_value!(self.host.admit_associated_comptime_call(
                    receiver_type,
                    method.clone(),
                    args.len()
                ));
                if let Some(admission) = admission {
                    return self.evaluate_admitted_call(admission, &args, env, span);
                }
                return ComptimeOutcome::RuntimeDependent;
            }
            if let Some(type_value) = type_value {
                if self.host.type_is_enum(&type_value) {
                    let payload = outcome_value!(self.eval_enum_payload(
                        &type_value,
                        &method,
                        &args,
                        declared.as_ref(),
                        env,
                        span
                    ));
                    let site = self.semantic_site(inst_ref, ComptimeSiteKind::Member, span);
                    return self.host.resolve_comptime_enum_variant_with_payload(
                        type_value, method, payload, &site, span,
                    );
                }
                // A struct receiver names an associated function, which the
                // host admits when it reduces as a free call does (a
                // zero-parameter `-> type` function, RUE-2602). One it does
                // not admit keeps the module-path reading below.
                let admission = host_value!(self.host.admit_associated_comptime_call(
                    type_value,
                    method.clone(),
                    args.len()
                ));
                if let Some(admission) = admission {
                    return self.evaluate_admitted_call(admission, &args, env, span);
                }
            }
        }
        if matches!(
            self.host.comptime_method_receiver_policy(),
            ComptimeMethodReceiverPolicy::EvaluateReceiver
        ) {
            // EvaluateReceiver owns exactly one receiver evaluation. A type
            // receiver is a variant constructor only when its type algebra
            // confirms an enum; associated calls on struct types continue
            // through ordinary method admission.
            let receiver = outcome_value!(self.eval(receiver, env));
            if let Some(enum_type) = receiver.as_type()
                && self.host.type_is_enum(&enum_type)
            {
                let payload = outcome_value!(self.eval_enum_payload(
                    &enum_type,
                    &method,
                    &args,
                    declared.as_ref(),
                    env,
                    span
                ));
                let site = self.semantic_site(inst_ref, ComptimeSiteKind::Member, span);
                return self.host.resolve_comptime_enum_variant_with_payload(
                    enum_type, method, payload, &site, span,
                );
            }
            let arg_modes: Vec<ComptimeArgMode> = args
                .iter()
                .map(|arg| (arg.mode, self.program_rir().get(arg.value).span))
                .collect();
            let admission = outcome_value!(self.host.admit_evaluated_comptime_method(
                receiver,
                method,
                args.len(),
                &arg_modes,
                env,
                &self.diagnostic_site(span),
                span,
            ));
            let Some(admission) = admission else {
                return ComptimeOutcome::RuntimeDependent;
            };
            return self.evaluate_admitted_call(admission, &args, env, span);
        }

        let decoded = self.decode_module_path(receiver, env);
        let Some(path) = decoded else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let name = host_value!(self.host.resolve_module_comptime_callable(
            path.file,
            path.root_module.as_ref(),
            &path.segments,
            method,
            span
        ));
        let Some(name) = name else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let arg_modes: Vec<ComptimeArgMode> = args
            .iter()
            .map(|arg| (arg.mode, self.program_rir().get(arg.value).span))
            .collect();
        let admission =
            host_value!(
                self.host
                    .admit_comptime_call(name, args.len(), &arg_modes, env, true)
            );
        let Some(admission) = admission else {
            return ComptimeOutcome::RuntimeDependent;
        };
        self.evaluate_admitted_call(admission, &args, env, span)
    }

    fn evaluate_admitted_call(
        &mut self,
        admission: ComptimeCallAdmission<H::CallAdmission, H::Name>,
        args: &[rue_rir::RirCallArg],
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let mut binding = host_value!(self.host.begin_comptime_call_binding(
            &admission,
            args.len(),
            span,
        ));
        outcome_value!(self.evaluate_call_arguments(args, env, &mut binding, span));
        let bound = host_value!(self.host.finish_comptime_call_binding(binding, span));
        let Some(bound) = bound else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let preparation = host_value!(self.host.prepare_comptime_call(admission, bound, span));
        let Some(preparation) = preparation else {
            return ComptimeOutcome::RuntimeDependent;
        };
        match preparation {
            ComptimeCallPreparation::Memoized(outcome) => outcome,
            ComptimeCallPreparation::Enter { frame, ticket } => {
                self.enter_prepared_call(frame, ticket, span)
            }
        }
    }

    /// Decode a dotted module path before crossing the host boundary, applying
    /// the one lexical-shadowing rule to its root.
    ///
    /// The RIR spine itself is decoded by the shared syntactic decoder
    /// [`decode_module_spine`], the same one semantic analysis and the
    /// inference prepass use, so every position agrees on what a module path
    /// even looks like (RUE-1964). Resolution of the path's declarations and
    /// visibility stays in the semantic host; the engine owns this RIR edge so
    /// hosts never need to inspect child instructions to discover a callable,
    /// nor an evaluation environment to decide whether a name is shadowed.
    ///
    /// One decoder serves both consumers — a method call's receiver
    /// (`lib.nums.max(..)`) and a dotted type path (`std.strbuf.StrBuf`) — as
    /// they ask exactly the same question of exactly the same spine.
    ///
    /// A root bound to a module-typed substitution (`let m =
    /// @import("x.rue")`, which the body's pre-inference walk binds that way)
    /// is a local module: it shadows the file's bindings, and the host walks
    /// the path from that module (spec 10.4:1, RUE-2426).
    fn decode_module_path(
        &self,
        inst_ref: InstRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Option<DecodedModulePath<H::File, H::Name, H::Type>> {
        let Some(spine) = decode_module_spine(self.program_rir(), inst_ref) else {
            return self.decode_inline_import_module_path(inst_ref, env);
        };
        let root = self.name_from_rir(spine.root.into());
        let root_module = match Self::lexical_path_root(&root, env) {
            Some(Some(ty)) if self.host.type_is_module(&ty) => Some(ty),
            Some(_) => return None,
            None => None,
        };
        let file = env.defining_file.clone()?;
        let mut segments = Vec::with_capacity(spine.fields.len() + 1);
        segments.push(root);
        segments.extend(
            spine
                .fields
                .into_iter()
                .map(|field| self.name_from_rir(field.into())),
        );
        Some(DecodedModulePath {
            file,
            root_module,
            segments,
        })
    }

    /// The nearest lexical binding of a module path's root, in the order name
    /// lookup consults them: `Some(Some(ty))` is a type-valued or module
    /// binding, `Some(None)` a value or runtime binding that is not a module,
    /// and `None` no lexical binding (the file's bindings answer). A value
    /// local or runtime name shadows the file's bindings, and a type-valued
    /// binding does too unless it is a module. A runtime local may itself be
    /// a module, which body analysis and staged inference report through
    /// `local_module_membership`.
    fn lexical_path_root(
        root: &H::Name,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Option<Option<H::Type>> {
        let local_module = |root: &H::Name| {
            env.local_module_membership
                .as_ref()
                .and_then(|membership| membership(root))
        };
        if let Some(module) = env.local_modules.get(root) {
            Some(Some(module.clone()))
        } else if env.locals.contains_key(root) {
            Some(None)
        } else if let Some(binding) = env
            .local_binding_membership
            .as_ref()
            .and_then(|membership| membership(root))
        {
            Some(match binding {
                ComptimeLocalBinding::Type(ty) => Some(ty),
                ComptimeLocalBinding::Runtime => local_module(root),
            })
        } else if env.is_runtime_local_name(root) || env.runtime_binding_names.contains(root) {
            Some(local_module(root))
        } else if let Some(ty) = env.type_subst.get(root) {
            Some(Some(ty.clone()))
        } else if env.value_subst.contains_key(root) {
            Some(None)
        } else {
            None
        }
    }

    /// Decode a module path rooted at an inline `@import("path")`
    /// (`@import("x.rue").Option(u64)`, `@import("std").arraybuf.ArrayBuf`).
    ///
    /// The root is the imported module itself, so no lexical binding can
    /// shadow it; it reaches the host as a local module root, exactly as
    /// `let m = @import("x.rue"); m.Option(u64)` does (RUE-2426), under the
    /// intrinsic's own name as the root segment. The spine is the shared
    /// [`decode_intrinsic_rooted_spine`]'s, and the intrinsic is recognized by
    /// the same decoder that classifies it as an expression, so a path the
    /// engine walks here is one it would evaluate as an import (RUE-2439).
    fn decode_inline_import_module_path(
        &self,
        inst_ref: InstRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Option<DecodedModulePath<H::File, H::Name, H::Type>> {
        let spine = decode_intrinsic_rooted_spine(self.program_rir(), inst_ref)?;
        let root = self.name_from_rir(spine.name.into());
        let ComptimeExpressionIntrinsicRequest::Import {
            sole_string_literal: Some(specifier),
            ..
        } = self
            .decode_expression_intrinsic(root.clone(), &spine.args)
            .ok()?
            .request
        else {
            return None;
        };
        let module = self
            .host
            .inline_import_module(&specifier, spine.root_span)?;
        let file = env.defining_file.clone()?;
        let mut segments = Vec::with_capacity(spine.fields.len() + 1);
        segments.push(root);
        segments.extend(
            spine
                .fields
                .into_iter()
                .map(|field| self.name_from_rir(field.into())),
        );
        Some(DecodedModulePath {
            file,
            root_module: Some(module),
            segments,
        })
    }

    /// Evaluate both operands of an arithmetic or ordering operation and
    /// classify the pair. Two integers take the integer path; a float beside a
    /// float or an integer takes the float path (an integer operand is the
    /// `comptime_int -> comptime_float` admission of ADR-0065 §3). Anything
    /// else is the host's operand rejection.
    fn eval_arith_operands(
        &mut self,
        operation: ComptimeIntegerOperation,
        lhs: InstRef,
        rhs: InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<ArithOperands<H::Value>, H::Failure> {
        let l = match self.eval(lhs, env) {
            ComptimeOutcome::Known(value) => value,
            other => return Self::discard_rejection(other),
        };
        let l_float = self.host.float_value_text(&l).is_some();
        let l_numeric = l_float || l.as_integer().is_some();
        if !l_numeric && !self.host.evaluate_binary_rhs_after_rejection() {
            return Self::discard_rejection(self.host.reject_comptime_expression(
                ComptimeSemanticRejection::ArithmeticOperandNotInteger {
                    operation,
                    lhs: l,
                    rhs: None,
                },
                &self.diagnostic_site(span),
            ));
        }
        let r = match self.eval(rhs, env) {
            ComptimeOutcome::Known(value) => value,
            other => return Self::discard_rejection(other),
        };
        let r_float = self.host.float_value_text(&r).is_some();
        let r_numeric = r_float || r.as_integer().is_some();
        if !l_numeric || !r_numeric {
            return Self::discard_rejection(self.host.reject_comptime_expression(
                ComptimeSemanticRejection::ArithmeticOperandNotInteger {
                    operation,
                    lhs: l,
                    rhs: Some(r),
                },
                &self.diagnostic_site(span),
            ));
        }
        ComptimeOutcome::Known(if l_float || r_float {
            ArithOperands::Float(l, r)
        } else {
            ArithOperands::Integer(l, r)
        })
    }

    /// Integer-only operands (bitwise and shift operations): a float operand
    /// is the same rejection as any other non-integer.
    fn eval_int_operands(
        &mut self,
        operation: ComptimeIntegerOperation,
        lhs: InstRef,
        rhs: InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<(H::Value, H::Value), H::Failure> {
        match outcome_value!(self.eval_arith_operands(operation, lhs, rhs, env, span)) {
            ArithOperands::Integer(l, r) => ComptimeOutcome::Known((l, r)),
            ArithOperands::Float(l, r) => {
                Self::discard_rejection(self.host.reject_comptime_expression(
                    ComptimeSemanticRejection::ArithmeticOperandNotInteger {
                        operation,
                        lhs: l,
                        rhs: Some(r),
                    },
                    &self.diagnostic_site(span),
                ))
            }
        }
    }

    /// The float type a compile-time float operation is evaluated at. Arithmetic
    /// uses the frame's expected result or expression type before operand
    /// metadata; comparisons use only their operand types so an enclosing
    /// boolean or float result cannot choose the comparison width. Both paths
    /// fall back to the `f64` default of ADR-0065 §3.
    fn float_operation_type(
        &mut self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        operand_refs: (InstRef, InstRef),
        lhs: &H::Value,
        rhs: Option<&H::Value>,
        comparison: bool,
    ) -> Option<(H::Type, ComptimeFloatWidth)> {
        let (lhs_ref, rhs_ref) = operand_refs;
        let candidates = [
            (!comparison).then(|| env.expected_result.clone()).flatten(),
            (!comparison)
                .then(|| {
                    self.host
                        .const_expr_type(&self.program_key(), env, inst_ref)
                })
                .flatten(),
            self.host.float_expr_type(&self.program_key(), env, lhs_ref),
            self.host.float_expr_type(&self.program_key(), env, rhs_ref),
            lhs.as_float_type(),
            rhs.and_then(ComptimeValue::as_float_type),
        ];
        for ty in candidates.into_iter().flatten() {
            if let Some(width) = self.host.type_float_width(&ty) {
                return Some((ty, width));
            }
        }
        let ty = self.host.float_type(ComptimeFloatWidth::F64)?;
        Some((ty, ComptimeFloatWidth::F64))
    }

    /// The bit pattern of a numeric operand at `width`: a float value parsed
    /// at that width, or an integer converted with round-to-nearest.
    fn float_operand_bits(&self, value: &H::Value, width: ComptimeFloatWidth) -> Option<u64> {
        let text = self
            .host
            .float_value_text(value)
            .or_else(|| value.as_integer().map(|integer| integer.to_string()))?;
        crate::float_value_bits(&text, width.air_type())
    }

    /// IEEE-754 arithmetic or comparison on two float operands at the
    /// operation's width. Division by zero yields an infinity or NaN and NaN
    /// compares unordered, exactly as at run time (ADR-0065 §§1–2); `%` has no
    /// float meaning and is rejected like any non-integer operand.
    fn float_binary(
        &mut self,
        operation: ComptimeIntegerOperation,
        lhs: H::Value,
        rhs: H::Value,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        operand_refs: (InstRef, InstRef),
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        use ComptimeIntegerOperation as Op;
        if operation == Op::Mod {
            return self.host.reject_comptime_expression(
                ComptimeSemanticRejection::FloatRemainder { lhs, rhs },
                &self.diagnostic_site(span),
            );
        }
        if !matches!(
            operation,
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Lt | Op::Gt | Op::Le | Op::Ge
        ) {
            return self.host.reject_comptime_expression(
                ComptimeSemanticRejection::ArithmeticOperandNotInteger {
                    operation,
                    lhs,
                    rhs: Some(rhs),
                },
                &self.diagnostic_site(span),
            );
        }
        let comparison_operation = matches!(operation, Op::Lt | Op::Gt | Op::Le | Op::Ge);
        let Some((ty, width)) = self.float_operation_type(
            env,
            inst_ref,
            operand_refs,
            &lhs,
            Some(&rhs),
            comparison_operation,
        ) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        // An operand that already has a concrete float width must agree with
        // the operation's width: there are no implicit float conversions.
        let width_mismatch = [&lhs, &rhs].into_iter().any(|operand| {
            operand
                .as_float_type()
                .is_some_and(|operand_ty| self.host.type_float_width(&operand_ty) != Some(width))
        });
        if width_mismatch {
            return self.host.reject_comptime_expression(
                ComptimeSemanticRejection::FloatOperandWidthMismatch {
                    operation,
                    lhs,
                    rhs,
                },
                &self.diagnostic_site(span),
            );
        }
        let (Some(l), Some(r)) = (
            self.float_operand_bits(&lhs, width),
            self.float_operand_bits(&rhs, width),
        ) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let comparison = |ordering: Option<std::cmp::Ordering>| -> Option<bool> {
            use std::cmp::Ordering::*;
            Some(match operation {
                Op::Lt => ordering == Some(Less),
                Op::Gt => ordering == Some(Greater),
                Op::Le => matches!(ordering, Some(Less | Equal)),
                Op::Ge => matches!(ordering, Some(Greater | Equal)),
                _ => return None,
            })
        };
        let text = match width {
            ComptimeFloatWidth::F64 => {
                let (a, b) = (f64::from_bits(l), f64::from_bits(r));
                if let Some(result) = comparison(a.partial_cmp(&b)) {
                    return ComptimeOutcome::Known(H::Value::boolean(result));
                }
                let value = match operation {
                    Op::Add => a + b,
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                    _ => unreachable!("comparison handled above"),
                };
                crate::render_float_bits(value.to_bits(), crate::Type::F64)
            }
            ComptimeFloatWidth::F32 => {
                let (a, b) = (f32::from_bits(l as u32), f32::from_bits(r as u32));
                if let Some(result) = comparison(a.partial_cmp(&b)) {
                    return ComptimeOutcome::Known(H::Value::boolean(result));
                }
                let value = match operation {
                    Op::Add => a + b,
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                    _ => unreachable!("comparison handled above"),
                };
                crate::render_float_bits(u64::from(value.to_bits()), crate::Type::F32)
            }
        };
        match host_value!(self.host.float_value_from_text(&text, Some(ty))) {
            Some(value) => ComptimeOutcome::Known(value),
            None => ComptimeOutcome::RuntimeDependent,
        }
    }

    /// IEEE equality of two operands of which at least one is a float: `NaN`
    /// is unequal to everything including itself and `-0.0 == 0.0`.
    fn float_equality(
        &mut self,
        lhs: &H::Value,
        rhs: &H::Value,
        equal: bool,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        operand_refs: (InstRef, InstRef),
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let Some((_, width)) =
            self.float_operation_type(env, inst_ref, operand_refs, lhs, Some(rhs), true)
        else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let (Some(l), Some(r)) = (
            self.float_operand_bits(lhs, width),
            self.float_operand_bits(rhs, width),
        ) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let same = match width {
            ComptimeFloatWidth::F64 => f64::from_bits(l) == f64::from_bits(r),
            ComptimeFloatWidth::F32 => f32::from_bits(l as u32) == f32::from_bits(r as u32),
        };
        ComptimeOutcome::Known(H::Value::boolean(same == equal))
    }

    /// Negate a float value by flipping the sign of its text: exact at every
    /// width, so a negated literal keeps its full decimal identity for a later
    /// coercion. The canonical `NaN` has no sign to flip.
    fn float_negate(
        &mut self,
        text: &str,
        value: &H::Value,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let negated = if text == "NaN" {
            text.to_owned()
        } else if let Some(magnitude) = text.strip_prefix('-') {
            magnitude.to_owned()
        } else {
            format!("-{text}")
        };
        match host_value!(
            self.host
                .float_value_from_text(&negated, value.as_float_type())
        ) {
            Some(value) => ComptimeOutcome::Known(value),
            None => ComptimeOutcome::RuntimeDependent,
        }
    }

    fn integer_pair(values: &(H::Value, H::Value)) -> Option<(i128, i128)> {
        Some((values.0.as_integer()?, values.1.as_integer()?))
    }

    fn discard_rejection<T>(
        outcome: ComptimeOutcome<H::Value, H::Failure>,
    ) -> ComptimeOutcome<T, H::Failure> {
        match outcome {
            ComptimeOutcome::Known(_) => ComptimeOutcome::RuntimeDependent,
            ComptimeOutcome::RuntimeDependent => ComptimeOutcome::RuntimeDependent,
            ComptimeOutcome::NotReady => ComptimeOutcome::NotReady,
            ComptimeOutcome::UnsupportedContext => ComptimeOutcome::UnsupportedContext,
            ComptimeOutcome::Trap(trap) => ComptimeOutcome::Trap(trap),
            ComptimeOutcome::HostFailure(error) => ComptimeOutcome::HostFailure(error),
            ComptimeOutcome::Abort(error) => ComptimeOutcome::Abort(error),
        }
    }

    /// Hold the reduced operands of a region operation to the region's
    /// declared type: an operand that already has another integer type (a
    /// constant, a call's value, a field, a local bound to one) is the body
    /// path's E0206 on the operation, which the region's leaves alone
    /// cannot show before evaluation (RUE-2617).
    fn admit_region_operands(
        &mut self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        operands: &[&H::Value],
        span: Span,
    ) -> ComptimeHostResult<(), H::Failure> {
        let Some(ty) = env.declared_region_types.get(&inst_ref).cloned() else {
            return Ok(());
        };
        for operand in operands {
            if let Some(found) = operand.as_integer_type()
                && !self.same_declared_type(&ty, &found)
            {
                let site = self.diagnostic_site(span);
                self.host
                    .admit_comptime_child((*operand).clone(), &ty, &site)?;
            }
        }
        Ok(())
    }

    /// The integer type an operation's context gives it, if any: a
    /// declared/substituted result type, else the host's expression type.
    fn integer_operation_hint(
        &self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
    ) -> Option<H::Type> {
        // A declared/substituted parameter type is an explicit contract for
        // this evaluation.  It must win over the probe's provisional i32
        // expression type (notably for `use(Id(i8), 1 << 8)`).
        env.expected_result
            .as_ref()
            .filter(|ty| self.host.type_integer_semantics(ty).is_some())
            .cloned()
            .or_else(|| {
                self.host
                    .const_expr_type(&self.program_key(), env, inst_ref)
            })
    }

    fn integer_type_for(
        &mut self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        lhs: &H::Value,
        rhs: &H::Value,
        span: Span,
    ) -> ComptimeOutcome<Option<H::Type>, H::Failure> {
        let (ty, _) =
            outcome_value!(self.integer_type_and_context_for(env, inst_ref, lhs, rhs, span));
        ComptimeOutcome::Known(ty)
    }

    /// [`Self::integer_type_for`], with whether the operation's context gave
    /// it an integer type, for [`ComptimeArithOperands::contextual_type`].
    fn integer_type_and_context_for(
        &mut self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        lhs: &H::Value,
        rhs: &H::Value,
        span: Span,
    ) -> ComptimeOutcome<(Option<H::Type>, bool), H::Failure> {
        host_value!(self.admit_region_operands(env, inst_ref, &[lhs, rhs], span));
        let hint = self.integer_operation_hint(env, inst_ref);
        let site = self.diagnostic_site(span);
        let ty = host_value!(
            self.host
                .integer_operation_type(hint.as_ref(), lhs, rhs, &site,)
        );
        ComptimeOutcome::Known((ty, hint.is_some()))
    }

    /// The unary counterpart of [`Self::integer_type_and_context_for`].
    fn unary_integer_type_for(
        &mut self,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        inst_ref: InstRef,
        operand: &H::Value,
        span: Span,
    ) -> ComptimeOutcome<(Option<H::Type>, bool), H::Failure> {
        host_value!(self.admit_region_operands(env, inst_ref, &[operand], span));
        let hint = self.integer_operation_hint(env, inst_ref);
        let site = self.diagnostic_site(span);
        let ty = host_value!(self.host.unary_integer_type(hint.as_ref(), operand, &site,));
        ComptimeOutcome::Known((ty, hint.is_some()))
    }

    fn finish_arith_value(
        &mut self,
        result: CheckedIntegerResult,
        ty: Option<H::Type>,
        op: &str,
        operands: ComptimeArithOperands<'_, H::Value>,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let site = self.diagnostic_site(span);
        let Some(value) = host_value!(self.host.finish_arith(result, ty, op, operands, &site))
        else {
            return ComptimeOutcome::RuntimeDependent;
        };
        ComptimeOutcome::Known(value)
    }

    /// `value`, the reduced `root`, at the declared type its region reads:
    /// an untyped integer computed from a local of declared type `T` (and
    /// literals) is a `T`, as run time types it. A typed position that reads
    /// it (a `let` annotation, a structural slot, a call argument, a typed
    /// block's tail) then checks that type (RUE-2617). An `if` or `match`
    /// has the type of the arm it selected. Any other value is returned as
    /// is.
    fn declared_integer_value(
        &mut self,
        root: InstRef,
        value: H::Value,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let Some(integer) = value.as_integer() else {
            return ComptimeOutcome::Known(value);
        };
        if env.declared_integer_locals.is_empty() {
            return ComptimeOutcome::Known(value);
        }
        // The region's type is the value's run time type even where the
        // evaluator typed its operations at the expected type instead.
        match self.declared_result_type(root, env) {
            Some(ty) => ComptimeOutcome::Known(H::Value::integer_typed(integer, Some(ty))),
            None => ComptimeOutcome::Known(value),
        }
    }

    /// The declared type of `root`'s value, if a declared local decides it:
    /// its arithmetic region's checked type, or for an `if` or `match` the
    /// type of the arm it selected, which run time gives the whole
    /// expression. An arm that was not selected is not looked at (4.14:19).
    fn declared_result_type(
        &self,
        root: InstRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Option<H::Type> {
        let arms: Vec<InstRef> = match &self.program_rir().get(root).data {
            InstData::Branch {
                then_block,
                else_block: Some(else_block),
                ..
            } => vec![*then_block, *else_block],
            InstData::Branch { .. } => Vec::new(),
            InstData::Match { arms, .. } => self
                .program_rir()
                .match_arms(arms)
                .iter()
                .filter(|(pattern, _)| {
                    matches!(
                        pattern.to_owned(),
                        rue_rir::RirPattern::Wildcard(_)
                            | rue_rir::RirPattern::Int { .. }
                            | rue_rir::RirPattern::Bool(..)
                    )
                })
                .map(|(_, body)| body)
                .collect(),
            _ => return self.declared_region(root, None, env).1,
        };
        let (selected, at_compile_time) = *env.selected_arms.get(&root)?;
        if let Some(ty) = self.declared_result_type(selected, env) {
            return Some(ty);
        }
        if at_compile_time {
            return None;
        }
        // A run-time `if` or `match` gives every arm one type, so an arm
        // that declares none (a literal) takes the type the others declare
        // when they agree.
        let mut declared: Option<H::Type> = None;
        for arm in arms.into_iter().filter(|arm| *arm != selected) {
            let Some(ty) = self.declared_result_type(arm, env) else {
                continue;
            };
            match &declared {
                Some(first) if !self.same_declared_type(first, &ty) => return None,
                Some(_) => {}
                None => declared = Some(ty),
            }
        }
        declared
    }

    /// Whether an instruction joins the arithmetic region of its parent: the
    /// integer operations whose operands run time types together. A
    /// comparison joins only as a region's root, since its result is a `bool`.
    fn is_declared_region_operation(data: &InstData) -> bool {
        matches!(
            data,
            InstData::Add { .. }
                | InstData::Sub { .. }
                | InstData::Mul { .. }
                | InstData::Div { .. }
                | InstData::Mod { .. }
                | InstData::Neg { .. }
                | InstData::BitAnd { .. }
                | InstData::BitOr { .. }
                | InstData::BitXor { .. }
                | InstData::Shl { .. }
                | InstData::Shr { .. }
                | InstData::BitNot { .. }
        )
    }

    fn is_declared_region_root(data: &InstData) -> bool {
        Self::is_declared_region_operation(data)
            || matches!(
                data,
                InstData::Eq { .. }
                    | InstData::Ne { .. }
                    | InstData::Lt { .. }
                    | InstData::Gt { .. }
                    | InstData::Le { .. }
                    | InstData::Ge { .. }
            )
    }

    /// Whether two declared integer types are the same type.
    fn same_declared_type(&self, lhs: &H::Type, rhs: &H::Type) -> bool {
        self.host.type_integer_semantics(lhs) == self.host.type_integer_semantics(rhs)
            && self.host.type_name(lhs) == self.host.type_name(rhs)
    }

    /// The arithmetic region rooted at `root` and the declared integer type
    /// its operations are range-checked at (RUE-2353).
    ///
    /// Declaration-time evaluation has no type inference, so an operation's
    /// value is computed at the enclosing expected type or the untyped
    /// default, never at the type of a `let` it reads. Run time types every
    /// operand of the connected `+ - * / %`, unary `-` and comparison
    /// operators alike, so a region that reads a binding of declared type T
    /// is evaluated at T there and traps when an intermediate result leaves
    /// T. The region's operations keep their computed values; each is only
    /// checked against T, so a value that does not fit is the compile-time
    /// overflow run time would trap on.
    ///
    /// A region is checked only when run time would type it at T and accept
    /// it: every leaf is a literal, an untyped local or a local of declared
    /// type T (`seed` is the annotation the region initializes), every
    /// untyped leaf fits T, and an unsigned T is not negated. Any other leaf
    /// (a call, a block, a constant, a shift, a float) or a second declared
    /// type leaves the region unchecked, as trunk evaluates it.
    ///
    /// Returns the region's operations (empty when `root` is a leaf) and the
    /// checked type. For a leaf `root` the type is still the one a `let`
    /// bound to it carries.
    fn declared_region(
        &self,
        root: InstRef,
        seed: Option<H::Type>,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> (Vec<InstRef>, Option<H::Type>) {
        let region = self.analyze_declared_region(root, seed, env);
        (region.operations, region.checked)
    }

    /// [`Self::declared_region`] with what else the walk finds: the type
    /// run time gives the whole region, which is its leftmost local of
    /// declared type, and the first leaf that cannot have it (RUE-2617).
    /// The bitwise operators, `~` and the shifts join a region as the
    /// arithmetic operators do: run time types their operands together too,
    /// and their results depend on the width.
    fn analyze_declared_region(
        &self,
        root: InstRef,
        seed: Option<H::Type>,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> DeclaredRegion<H::Type> {
        let mut operations = Vec::new();
        let mut untyped_leaves = Vec::new();
        let mut literal_leaves: Vec<(InstRef, i128)> = Vec::new();
        let mut typed_leaves: Vec<(InstRef, DeclaredLeaf<H::Type>)> = Vec::new();
        let mut declared = seed;
        let mut opaque = false;
        let mut negates_value = false;
        let mut pending = vec![root];
        while let Some(inst_ref) = pending.pop() {
            let node = &self.program_rir().get(inst_ref).data;
            match node {
                InstData::Add { lhs, rhs }
                | InstData::Sub { lhs, rhs }
                | InstData::Mul { lhs, rhs }
                | InstData::Div { lhs, rhs }
                | InstData::Mod { lhs, rhs }
                | InstData::BitAnd { lhs, rhs }
                | InstData::BitOr { lhs, rhs }
                | InstData::BitXor { lhs, rhs }
                | InstData::Shl { lhs, rhs }
                | InstData::Shr { lhs, rhs } => {
                    operations.push(inst_ref);
                    pending.extend([*rhs, *lhs]);
                }
                InstData::Eq { lhs, rhs }
                | InstData::Ne { lhs, rhs }
                | InstData::Lt { lhs, rhs }
                | InstData::Gt { lhs, rhs }
                | InstData::Le { lhs, rhs }
                | InstData::Ge { lhs, rhs }
                    if inst_ref == root =>
                {
                    operations.push(inst_ref);
                    pending.extend([*rhs, *lhs]);
                }
                InstData::Neg { operand: negated } => {
                    operations.push(inst_ref);
                    if let InstData::IntConst(magnitude) = self.program_rir().get(*negated).data {
                        let value = -(magnitude as i128);
                        untyped_leaves.push(value);
                        literal_leaves.push((inst_ref, value));
                    } else {
                        negates_value = true;
                        pending.push(*negated);
                    }
                }
                InstData::BitNot { operand } => {
                    operations.push(inst_ref);
                    pending.push(*operand);
                }
                InstData::IntConst(value) => {
                    untyped_leaves.push(*value as i128);
                    literal_leaves.push((inst_ref, *value as i128));
                }
                InstData::FloatConst { .. } => {
                    typed_leaves.push((inst_ref, DeclaredLeaf::FloatLiteral));
                    opaque = true;
                }
                InstData::VarRef { name, .. } => {
                    let name = self.name_from_rir((*name).into());
                    let Some(value) = env.locals.get(&name) else {
                        opaque = true;
                        continue;
                    };
                    if let Some(ty) = env.declared_integer_locals.get(&name) {
                        typed_leaves.push((inst_ref, DeclaredLeaf::Declared(ty.clone())));
                        match &declared {
                            Some(existing) if !self.same_declared_type(existing, ty) => {
                                opaque = true;
                            }
                            Some(_) => {}
                            None => declared = Some(ty.clone()),
                        }
                    } else if let (Some(value), None) =
                        (value.as_integer(), value.as_integer_type())
                    {
                        untyped_leaves.push(value);
                    } else {
                        // A float local is a float operand whatever its
                        // width: it cannot join an integer region.
                        if self.host.float_value_text(value).is_some() {
                            typed_leaves.push((inst_ref, DeclaredLeaf::FloatLiteral));
                        }
                        opaque = true;
                    }
                }
                _ => opaque = true,
            }
        }
        let checked = declared.filter(|ty| {
            !opaque
                && self.host.type_integer_semantics(ty).is_some_and(|integer| {
                    !(negates_value && integer.is_unsigned())
                        && untyped_leaves.iter().all(|leaf| integer.fits_i128(*leaf))
                })
        });
        let leaf_type = typed_leaves.iter().find_map(|(_, leaf)| match leaf {
            DeclaredLeaf::Declared(ty) => Some(ty.clone()),
            DeclaredLeaf::FloatLiteral => None,
        });
        let integer = leaf_type
            .as_ref()
            .and_then(|ty| self.host.type_integer_semantics(ty));
        let conflict = leaf_type.as_ref().and_then(|first| {
            typed_leaves.iter().find_map(|(leaf, kind)| match kind {
                DeclaredLeaf::Declared(ty) if !self.same_declared_type(first, ty) => {
                    Some((*leaf, Some(ty.clone())))
                }
                DeclaredLeaf::FloatLiteral if integer.is_some() => Some((*leaf, None)),
                _ => None,
            })
        });
        let unfit_literal = match (integer, &conflict) {
            (Some(integer), None) => literal_leaves
                .iter()
                .find(|(_, value)| !integer.fits_i128(*value))
                .copied(),
            _ => None,
        };
        DeclaredRegion {
            operations,
            checked,
            leaf_type,
            conflict,
            unfit_literal,
        }
    }

    /// Hold a region to the one type run time gives its operands before it
    /// is evaluated (RUE-2617): a leaf of another declared type, or a float
    /// literal in an integer region, is the body path's E0206 on that leaf,
    /// expecting the leftmost declared type; an integer literal that does
    /// not fit an integer region's type is E0800 on the literal. Returns the
    /// integer type the region is evaluated at, if it has one, or the
    /// failure outcome. A host that admits the leaf (the ordinary body host,
    /// whose blocks are type-checked already) leaves the region untyped.
    fn admit_declared_region(
        &mut self,
        region: &DeclaredRegion<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Result<Option<H::Type>, ComptimeOutcome<H::Value, H::Failure>> {
        let host_error = |error| match error {
            ComptimeHostError::HostFailure(error) => ComptimeOutcome::HostFailure(error),
            ComptimeHostError::Abort(error) => ComptimeOutcome::Abort(error),
        };
        let Some(ty) = region.leaf_type.clone() else {
            return Ok(None);
        };
        if let Some((leaf, found)) = region.conflict.clone() {
            let value = match found {
                Some(found) => {
                    let InstData::VarRef { name, .. } = self.program_rir().get(leaf).data else {
                        return Ok(None);
                    };
                    let name = self.name_from_rir(name.into());
                    let Some(value) = env.locals.get(&name).cloned() else {
                        return Ok(None);
                    };
                    match value.as_integer() {
                        Some(integer) => H::Value::integer_typed(integer, Some(found)),
                        None => value,
                    }
                }
                None => match self.eval(leaf, env) {
                    ComptimeOutcome::Known(value) => value,
                    other => return Err(other),
                },
            };
            let site = self.diagnostic_site(self.program_rir().get(leaf).span);
            self.host
                .admit_comptime_child(value, &ty, &site)
                .map_err(host_error)?;
            return Ok(None);
        }
        if let Some((leaf, value)) = region.unfit_literal {
            let site = self.diagnostic_site(self.program_rir().get(leaf).span);
            return Err(ComptimeOutcome::HostFailure(
                self.host.literal_out_of_range(value, &ty, &site),
            ));
        }
        Ok(self
            .host
            .type_integer_semantics(&ty)
            .is_some()
            .then_some(ty))
    }

    /// The operand an operator evaluates before anything else, when the
    /// operator is one [`Self::eval_operator_chain`] may evaluate on its
    /// behalf: every binary operator evaluates its left operand first, and a
    /// unary operator its operand, except a negated integer literal, which
    /// is one literal and evaluates nothing.
    fn chain_operand(&self, instruction: &InstData) -> Option<InstRef> {
        match instruction {
            InstData::Add { lhs, .. }
            | InstData::Sub { lhs, .. }
            | InstData::Mul { lhs, .. }
            | InstData::Div { lhs, .. }
            | InstData::Mod { lhs, .. }
            | InstData::Eq { lhs, .. }
            | InstData::Ne { lhs, .. }
            | InstData::Lt { lhs, .. }
            | InstData::Gt { lhs, .. }
            | InstData::Le { lhs, .. }
            | InstData::Ge { lhs, .. }
            | InstData::And { lhs, .. }
            | InstData::Or { lhs, .. }
            | InstData::BitAnd { lhs, .. }
            | InstData::BitOr { lhs, .. }
            | InstData::BitXor { lhs, .. }
            | InstData::Shl { lhs, .. }
            | InstData::Shr { lhs, .. } => Some(*lhs),
            InstData::Not { operand: first } | InstData::BitNot { operand: first } => Some(*first),
            InstData::Neg { operand: negated } => {
                (!matches!(self.program_rir().get(*negated).data, InstData::IntConst(_)))
                    .then_some(*negated)
            }
            _ => None,
        }
    }

    /// Whether `eval` hands an instruction to [`Self::eval_operator_chain`]:
    /// its outcome is the pending operand handoff, or it is a chain operator
    /// whose first operand is also one.
    #[inline(never)]
    fn enters_operator_chain(&self, inst_ref: InstRef, instruction: &InstData) -> bool {
        if self
            .evaluated_operand
            .as_ref()
            .is_some_and(|(operand, _)| *operand == inst_ref)
        {
            return true;
        }
        self.chain_operand(instruction).is_some_and(|operand| {
            self.chain_operand(&self.program_rir().get(operand).data)
                .is_some()
        })
    }

    /// Evaluate an operator whose first operand is itself an operator,
    /// without recursing once per operator (RUE-2366).
    ///
    /// The parser admits a left-nested chain such as `a + b + c + …` or
    /// `- - - … x` up to the nesting limit of spec C.6:3, and recursing
    /// through the instruction dispatcher's large frame once per operator
    /// exhausted the thread stack well before that limit. This walk descends
    /// the chain of first operands, entering each operator as [`Self::eval`]
    /// would by marking the declared integer region it roots, and then
    /// dispatches the operators from the innermost out: the innermost
    /// evaluates its first operand itself, and each outer operator receives
    /// the outcome of the one inside it through `evaluated_operand`. Every
    /// such operator evaluates that operand before anything else, so each
    /// sees the outcome, region marks and evaluation order the recursive walk
    /// gives it; only the second operands recurse. An inner operator's one
    /// cancellation checkpoint is the `eval` that hands its outcome over.
    #[inline(never)]
    fn eval_operator_chain(
        &mut self,
        root: InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        // An operator inside a chain being walked: its outcome is ready.
        if let Some((operand, _)) = &self.evaluated_operand
            && *operand == root
        {
            return self.evaluated_operand.take().expect("operand outcome").1;
        }
        // Each entered operator with the region operations it marked and,
        // when its region is evaluated at a declared type, the expected
        // result that type replaced. The innermost operator comes last.
        type Entered<T> = (InstRef, Vec<InstRef>, Option<Option<T>>);
        let mut entered: Vec<Entered<H::Type>> = Vec::new();
        let mut node = root;
        loop {
            let data = self.program_rir().get(node).data.clone();
            let operand = self
                .chain_operand(&data)
                .expect("an operator chain holds only chain operators");
            let (marked, replaced) = if !env.declared_integer_locals.is_empty()
                && Self::is_declared_region_root(&data)
                && !env.declared_integer_checks.contains_key(&node)
            {
                let region = self.analyze_declared_region(node, None, env);
                let region_type = match self.admit_declared_region(&region, env) {
                    Ok(region_type) => region_type,
                    Err(outcome) => {
                        // Nothing in the chain has been evaluated: unmark
                        // the regions entered so far and report.
                        while let Some((_, marked, replaced)) = entered.pop() {
                            for operation in &marked {
                                env.declared_integer_checks.remove(operation);
                                env.declared_region_types.remove(operation);
                            }
                            if let Some(previous) = replaced {
                                env.expected_result = previous;
                            }
                        }
                        return outcome;
                    }
                };
                for operation in &region.operations {
                    env.declared_integer_checks
                        .insert(*operation, region.checked.clone());
                    if let Some(ty) = region_type.as_ref() {
                        env.declared_region_types.insert(*operation, ty.clone());
                    }
                }
                let replaced = region_type.map(|ty| env.expected_result.replace(ty));
                (region.operations, replaced)
            } else {
                (Vec::new(), None)
            };
            entered.push((node, marked, replaced));
            if self
                .chain_operand(&self.program_rir().get(operand).data)
                .is_none()
            {
                break;
            }
            node = operand;
        }
        // The innermost operator evaluates its own first operand; each outer
        // one receives the outcome of the operator inside it.
        let mut operand_outcome: Option<(InstRef, ComptimeOutcome<H::Value, H::Failure>)> = None;
        while let Some((node, marked, replaced)) = entered.pop() {
            // Every chain operator returns a host failure or an abort of its
            // first operand unchanged, without evaluating anything more, so
            // the rest of the chain only unwinds.
            if let Some((_, ComptimeOutcome::HostFailure(_) | ComptimeOutcome::Abort(_))) =
                &operand_outcome
            {
                for operation in &marked {
                    env.declared_integer_checks.remove(operation);
                    env.declared_region_types.remove(operation);
                }
                if let Some(previous) = replaced {
                    env.expected_result = previous;
                }
                continue;
            }
            assert!(
                self.evaluated_operand.is_none(),
                "an operand handoff is consumed before the next one"
            );
            self.evaluated_operand = operand_outcome.take();
            let outcome = self.eval_dispatch(node, None, env);
            // The handoff is consumed unless cancellation stopped it first.
            assert!(
                self.evaluated_operand.is_none()
                    || matches!(
                        outcome,
                        ComptimeOutcome::HostFailure(_) | ComptimeOutcome::Abort(_)
                    ),
                "a chain operator must evaluate its first operand first"
            );
            self.evaluated_operand = None;
            for operation in &marked {
                env.declared_integer_checks.remove(operation);
                env.declared_region_types.remove(operation);
            }
            if let Some(previous) = replaced {
                env.expected_result = previous;
            }
            operand_outcome = Some((node, outcome));
        }
        operand_outcome.expect("an operator chain has a root").1
    }

    #[inline(never)]
    fn eval_declared_region_root(
        &mut self,
        root: InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let region = self.analyze_declared_region(root, None, env);
        let region_type = match self.admit_declared_region(&region, env) {
            Ok(region_type) => region_type,
            Err(outcome) => return outcome,
        };
        self.eval_declared_region(root, region.operations, region.checked, region_type, env)
    }

    /// Evaluate a region root with its operations marked for the declared
    /// integer check, then unmark them. A region with a declared integer
    /// type `region_type` is evaluated at it, as run time evaluates it: its
    /// operations take that type rather than the enclosing expectation or
    /// the untyped default, so a shift or `~` has the declared width and an
    /// overflow is the declared type's (RUE-2617).
    #[inline(never)]
    fn eval_declared_region(
        &mut self,
        root: InstRef,
        operations: Vec<InstRef>,
        checked: Option<H::Type>,
        region_type: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        if let Some(ty) = region_type.as_ref() {
            for operation in &operations {
                env.declared_region_types.insert(*operation, ty.clone());
            }
        }
        let replaced = region_type.map(|ty| env.expected_result.replace(ty));
        for operation in &operations {
            env.declared_integer_checks
                .insert(*operation, checked.clone());
        }
        let outcome = self.eval_dispatch(root, None, env);
        for operation in &operations {
            env.declared_integer_checks.remove(operation);
            env.declared_region_types.remove(operation);
        }
        if let Some(previous) = replaced {
            env.expected_result = previous;
        }
        outcome
    }

    /// The result an integer operation reports: its computed `result` at
    /// `ty`, unless the operation belongs to a region checked at a declared
    /// type and overflows there (a result outside the type, or `MIN % -1`).
    /// Then it is the same operation at the declared type, which reports the
    /// overflow run time traps on. The operands already fit the declared
    /// type, and a result that does not overflow keeps its computed value.
    fn declared_integer_result(
        &self,
        inst_ref: InstRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        result: CheckedIntegerResult,
        ty: Option<H::Type>,
        at_declared: impl FnOnce(IntegerType) -> CheckedIntegerResult,
    ) -> (CheckedIntegerResult, Option<H::Type>) {
        let Some(Some(declared)) = env.declared_integer_checks.get(&inst_ref) else {
            return (result, ty);
        };
        let Some(integer) = self.host.type_integer_semantics(declared) else {
            return (result, ty);
        };
        if result.checked().is_none() {
            return (result, ty);
        }
        let report = at_declared(integer);
        if report.checked().is_none() {
            (report, Some(declared.clone()))
        } else {
            (result, ty)
        }
    }

    /// Keep recursive control-flow and call edges out of the large instruction
    /// dispatcher stack frame. This small trampoline is important for the
    /// shared depth boundary: a deeply recursive comptime call must reach the
    /// engine's 48-frame check before the dispatcher itself exhausts the host
    /// thread stack.
    #[inline(never)]
    fn eval(
        &mut self,
        inst_ref: InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        host_value!(self.host.check_canceled());
        let (data, span) = {
            let source = self.program_rir().get(inst_ref);
            (source.data.clone(), source.span)
        };
        // The declared type this expression's value takes, if any, is
        // consumed here: only the result positions below pass it on.
        let literal_type = env.literal_type.take();
        if let Some(ty) = literal_type.as_ref() {
            host_value!(self.admit_float_literal(&data, ty, span));
            if let Some((magnitude, negated)) = self.integer_literal_at_float(&data, ty) {
                return self.integer_literal_as_float(magnitude, negated, ty.clone());
            }
        }
        match data {
            InstData::Call { name, args } => {
                let name = self.name_from_rir(name.into());
                self.evaluate_call(name, &args, env, span)
            }
            InstData::Comptime { expr } => {
                env.literal_type = literal_type;
                self.eval(expr, env)
            }
            InstData::Block { instructions } => {
                self.eval_block(instructions, literal_type, env, span)
            }
            InstData::Branch {
                cond,
                then_block,
                else_block,
            } => self.eval_branch(inst_ref, cond, then_block, else_block, literal_type, env),
            InstData::Match { .. } => {
                env.literal_type = literal_type;
                self.eval_dispatch(inst_ref, None, env)
            }
            // An operator whose first operand is another operator walks that
            // chain iteratively, and marks its own declared integer region
            // there; an operator inside a chain receives its outcome from
            // that walk (RUE-2366). A lone operator keeps the direct path,
            // which spends no chain frame per level of right nesting. Both
            // decisions live in out-of-line helpers so this trampoline's
            // frame stays small.
            ref data if self.enters_operator_chain(inst_ref, data) => {
                self.eval_operator_chain(inst_ref, env)
            }
            // A region that can read a declared binding is marked for the
            // declared integer check at its root; an operation already in a
            // region, or any other instruction, dispatches directly.
            ref data
                if !env.declared_integer_locals.is_empty()
                    && Self::is_declared_region_root(data)
                    && !env.declared_integer_checks.contains_key(&inst_ref) =>
            {
                self.eval_declared_region_root(inst_ref, env)
            }
            _ => self.eval_dispatch(inst_ref, literal_type, env),
        }
    }

    /// Hold a float literal, or a negated one, that takes the declared type
    /// `ty` to the finite-literal rule of spec 3.12:10 (RUE-2406, RUE-2411).
    /// Run time rejects `let x: f32 = 1e39;` on the literal, whatever
    /// position gives it its type; this is the same rule, through the same
    /// [`crate::finite_float_literal`], for a literal the engine gives its
    /// type. Any other expression, and a type without a float width, passes:
    /// a computed value (`1e38 * 10.0`) may be an infinity.
    #[inline(never)]
    fn admit_float_literal(
        &self,
        instruction: &InstData,
        ty: &H::Type,
        span: Span,
    ) -> ComptimeHostResult<(), H::Failure> {
        let (text, negated) = if let InstData::FloatConst { text } = instruction {
            (*text, false)
        } else if let InstData::Neg { operand } = instruction
            && let InstData::FloatConst { text } = self.program_rir().get(*operand).data
        {
            (text, true)
        } else {
            return Ok(());
        };
        let Some(width) = self.host.type_float_width(ty) else {
            return Ok(());
        };
        let spelling = self
            .host
            .display_name(&self.host.name_from_symbol(&self.program_key(), text.into()));
        let literal = if negated {
            format!("-{spelling}")
        } else {
            spelling
        };
        self.host
            .admit_comptime_float_literal(&literal, width, &self.diagnostic_site(span))
    }

    /// The magnitude of `instruction` and whether it is negated, when
    /// `instruction` is a bare integer literal (`0`) or a negated one (`-0`,
    /// `-(0)`) and `ty` is a float type, so that the literal takes `ty`
    /// before any negation is applied (spec 3.12:10, 3.12:11, 3.12:24). A
    /// typed integer value or const (a `VarRef` or anything else this match
    /// does not name) is left for the ordinary integer path, which rejects it
    /// against a float type.
    fn integer_literal_at_float(
        &self,
        instruction: &InstData,
        ty: &H::Type,
    ) -> Option<(u64, bool)> {
        let (magnitude, negated) = if let InstData::IntConst(magnitude) = instruction {
            (*magnitude, false)
        } else if let InstData::Neg { operand } = instruction
            && let InstData::IntConst(magnitude) = self.program_rir().get(*operand).data
        {
            (magnitude, true)
        } else {
            return None;
        };
        self.host.type_float_width(ty).map(|_| (magnitude, negated))
    }

    /// A bare or negated integer literal whose type is the float type `ty`.
    /// It is one literal, so it becomes the float nearest to its exact
    /// integer value (spec 3.12:11): `f(2)` and `f(-2)` at a `comptime v:
    /// f32` bind `2.0` and `-2.0` alike. The sign stays on the float, so
    /// `-0` is `-0.0`, as run time negates the converted literal (3.12:24).
    /// This is the one conversion for both the type a host retains for the
    /// expression and a declared result type (a `const` initializer, a `let`
    /// annotation, an aggregate slot, a return type or a comptime call
    /// argument), so `const N: f64 = -0;`, `let n: f64 = -0;` and
    /// `id64(-0)` agree, as do their positive counterparts (RUE-2402,
    /// RUE-2408).
    #[inline(never)]
    fn integer_literal_as_float(
        &mut self,
        magnitude: u64,
        negated: bool,
        ty: H::Type,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        // The canonical float text, so `3` is `3e0` as `3.0` is and both name
        // one value (RUE-2403).
        let text = if negated {
            crate::negated_integer_float_value_text(magnitude)
        } else {
            crate::integer_float_value_text(i128::from(magnitude))
        };
        match host_value!(self.host.float_value_from_text(&text, Some(ty))) {
            Some(value) => ComptimeOutcome::Known(value),
            None => ComptimeOutcome::RuntimeDependent,
        }
    }

    /// Evaluate `inst` as an expression whose value takes the declared type
    /// `ty`, so a float literal in its result position meets spec 3.12:10.
    fn eval_typed(
        &mut self,
        inst: InstRef,
        ty: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        env.literal_type = ty;
        let value = self.eval(inst, env);
        env.literal_type = None;
        value
    }

    #[inline(never)]
    fn eval_block(
        &mut self,
        instructions: rue_rir::RirBlockInstsRange,
        literal_type: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let stmt_refs = self.program_rir().block_insts(&instructions).to_vec();
        if stmt_refs.is_empty() {
            return self.host.reject_comptime_expression(
                ComptimeSemanticRejection::EmptyBlock,
                &self.diagnostic_site(span),
            );
        }
        // The block's bindings end with it, on every exit: its value locals,
        // their declared integer types and its `let`-bound modules.
        let saved_locals = env.locals.clone();
        let saved_declared = if env.declared_integer_locals.is_empty() {
            Default::default()
        } else {
            env.declared_integer_locals.clone()
        };
        let saved_modules = env.local_modules.clone();
        let saved_bound = env.bound_locals.clone();
        let result = self.eval_block_statements(&stmt_refs, literal_type, env);
        env.locals = saved_locals;
        env.local_modules = saved_modules;
        env.bound_locals = saved_bound;
        env.declared_integer_locals = saved_declared;
        result
    }

    /// Evaluate a block's statements in order; [`Self::eval_block`] owns the
    /// scope they bind in. A `let` whose initializer is a module path binds
    /// a local module; any other `let` binds a value local.
    fn eval_block_statements(
        &mut self,
        stmt_refs: &[InstRef],
        literal_type: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let mut result = H::Value::unit();
        for (i, stmt_ref) in stmt_refs.iter().copied().enumerate() {
            let is_tail = i + 1 == stmt_refs.len();
            if !is_tail
                && matches!(
                    self.program_rir().get(stmt_ref).data,
                    InstData::Assign { .. }
                )
            {
                return self.host.reject_comptime_expression(
                    ComptimeSemanticRejection::Assignment,
                    &self.diagnostic_site(self.program_rir().get(stmt_ref).span),
                );
            }
            let value = if let InstData::Alloc { name, init, ty, .. } =
                &self.program_rir().get(stmt_ref).data
            {
                let name = name.map(|name| self.name_from_rir(name.into()));
                let (init, annotation) = (*init, *ty);
                let span = self.program_rir().get(stmt_ref).span;
                let module = match annotation {
                    None => outcome_value!(self.local_module_initializer(init, env, span)),
                    Some(_) => None,
                };
                if let Some(module) = module {
                    if let Some(name) = name {
                        env.locals.remove(&name);
                        env.declared_integer_locals.remove(&name);
                        env.local_modules.insert(name, module);
                    }
                    // A `let` is unit-valued, which `result` already is
                    // until the tail statement sets it.
                    continue;
                }
                let (value, declared) = outcome_value!(self.eval_let(init, annotation, env, span));
                // An initializer that is not a module path but reduces to a
                // module — a call to a module-returning `-> type` function,
                // `let m = f();` — binds that module just as the path would:
                // the name is a path root, never a value (10.4:6, RUE-2420).
                // A host that evaluates module receivers keeps module values
                // as locals, which type resolution already projects.
                if annotation.is_none()
                    && self.host.comptime_method_receiver_policy()
                        == ComptimeMethodReceiverPolicy::SyntacticModulePath
                    && let Some(module) = value.as_module_root()
                {
                    if let Some(name) = name {
                        env.locals.remove(&name);
                        env.declared_integer_locals.remove(&name);
                        env.local_modules.insert(name, module);
                    }
                    continue;
                }
                if let Some(name) = name {
                    env.local_modules.remove(&name);
                    match declared {
                        Some(ty) => env.declared_integer_locals.insert(name.clone(), ty),
                        None => env.declared_integer_locals.remove(&name),
                    };
                    env.bound_locals.insert(name.clone());
                    env.locals.insert(name, value);
                }
                H::Value::unit()
            } else {
                let consumed_at_a_type =
                    is_tail && (literal_type.is_some() || env.expected_result.is_some());
                let literal_type = if is_tail { literal_type.clone() } else { None };
                let value = outcome_value!(self.eval_typed(stmt_ref, literal_type, env));
                // A tail read by a typed position is the block's value at
                // its own type: `{ let a: i64 = 5; a }` is an `i64` while
                // `a` is still in scope to say so (RUE-2617).
                if consumed_at_a_type {
                    outcome_value!(self.declared_integer_value(stmt_ref, value, env))
                } else {
                    value
                }
            };
            if is_tail {
                result = value;
            }
        }
        ComptimeOutcome::Known(result)
    }

    /// The module a block-local `let`'s initializer names, when it is a
    /// module path (`let m = lib;`, `let n = m.sub;`, `let m =
    /// @import("x.rue");`) and the host reaches modules syntactically. Such a
    /// binding is a path root, as a function body's `let`-bound module is
    /// (spec 10.4:1, RUE-2426): it is never a compile-time value, so it binds
    /// as a local module rather than being evaluated. A host
    /// that evaluates module receivers already reduces the initializer to a
    /// module value, which type resolution projects the same way
    /// ([`ComptimeValue::as_module_root`]) (RUE-2445).
    fn local_module_initializer(
        &mut self,
        init: InstRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<Option<H::Type>, H::Failure> {
        if self.host.comptime_method_receiver_policy()
            != ComptimeMethodReceiverPolicy::SyntacticModulePath
        {
            return ComptimeOutcome::Known(None);
        }
        let Some(path) = self.decode_module_path(init, env) else {
            return ComptimeOutcome::Known(None);
        };
        let module = host_value!(self.host.resolve_comptime_local_module(
            path.file,
            path.root_module.as_ref(),
            &path.segments,
            span,
        ));
        ComptimeOutcome::Known(module.filter(|ty| self.host.type_is_module(ty)))
    }

    /// Whether a `let` annotation names a primitive integer type directly
    /// (`i8` through `u64`, `isize`, `usize`). Only such an annotation seeds
    /// the initializer's arithmetic region. Run time now also applies an
    /// annotation spelled as a comptime type parameter, a module path or a
    /// type-constructor call (`let x: id(u8) = 300` is E0800 in a body), and
    /// [`Self::eval_let`] admits the value at those spellings too; only the
    /// region seeding still keys on the direct spelling.
    fn names_primitive_integer(&self, annotation: rue_rir::RirTypeSyntaxRef) -> bool {
        let program = self.program_key();
        let type_syntax = self.host.program_rir(&program).type_syntax();
        let Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) = type_syntax.node(annotation) else {
            return false;
        };
        let Some(symbol) = type_syntax.symbol(*symbol) else {
            return false;
        };
        let name = self.host.name_from_symbol(&program, (*symbol).into());
        crate::Type::from_primitive_name(&self.host.display_name(&name))
            .is_some_and(|ty| ty.integer_semantics().is_some())
    }

    /// Evaluate a block-local `let` initializer, admit its value into the
    /// annotation's type, and find the declared integer type the binding
    /// carries (RUE-2353).
    ///
    /// An annotation that reduces is the type the initializer is evaluated
    /// at, and the host admits the value into it as the body type checker
    /// does (5.1:8, RUE-2617): another type is E0206, an out-of-range
    /// literal E0800, and the binding is read at the annotated type. An
    /// integer annotation also seeds the initializer's arithmetic region, so
    /// an initializer operation that leaves the annotated type is the
    /// overflow run time traps on.
    ///
    /// Only an annotation that names a primitive integer type directly seeds
    /// the region; see [`Self::names_primitive_integer`].
    ///
    /// The binding carries the annotated type, or for an unannotated `let`
    /// the type its initializer's region is checked at, when the value is an
    /// integer that fits it. Otherwise it carries none, and every operation
    /// that reads it is unchecked, as on trunk.
    fn eval_let(
        &mut self,
        init: InstRef,
        annotation: Option<rue_rir::RirTypeSyntaxRef>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
        span: Span,
    ) -> ComptimeOutcome<(H::Value, Option<H::Type>), H::Failure> {
        // The annotation's type, when it reduces, is the type the
        // initializer's value takes: a float literal initializer meets spec
        // 3.12:10 at it, as run time holds `let y: T = 1e39;` at `T = f32`.
        let mut literal_type = None;
        let annotated = match annotation {
            Some(annotation) => {
                // A length naming a runtime binding makes the binding itself
                // runtime-dependent, as the same name in a repeat count does;
                // it must not leave the annotation merely unchecked, which
                // let it reach a shadowed `const` (RUE-2446). The helper
                // below classifies the lengths again, but maps any
                // runtime-dependent outcome to an unchecked annotation, so
                // this classification must propagate on its own.
                outcome_value!(self.check_named_array_lengths(
                    &self.program_key(),
                    annotation,
                    env,
                    span,
                ));
                let (types, values) = env.substs_with_locals();
                match self.evaluate_comptime_type_syntax(
                    &self.program_key(),
                    annotation,
                    env,
                    &types,
                    &values,
                    span,
                ) {
                    ComptimeOutcome::Known(ty) => {
                        literal_type = Some(ty.clone());
                        (self.names_primitive_integer(annotation)
                            && self.host.type_integer_semantics(&ty).is_some())
                        .then_some(ty)
                    }
                    // An annotation that does not reduce here leaves the
                    // binding unchecked, as on trunk.
                    ComptimeOutcome::RuntimeDependent | ComptimeOutcome::UnsupportedContext => None,
                    ComptimeOutcome::NotReady => return ComptimeOutcome::NotReady,
                    ComptimeOutcome::Trap(trap) => return ComptimeOutcome::Trap(trap),
                    ComptimeOutcome::HostFailure(error) => {
                        return ComptimeOutcome::HostFailure(error);
                    }
                    ComptimeOutcome::Abort(error) => return ComptimeOutcome::Abort(error),
                }
            }
            None => None,
        };
        // Only an initializer run time types from the binding joins the
        // region: an operation, a literal or a local.
        let init_data = &self.program_rir().get(init).data;
        let joins = Self::is_declared_region_operation(init_data)
            || matches!(init_data, InstData::IntConst(_) | InstData::VarRef { .. });
        let region = (joins && (annotated.is_some() || !env.declared_integer_locals.is_empty()))
            .then(|| self.analyze_declared_region(init, annotated.clone(), env));
        if let Some(region) = region.as_ref()
            && !region.operations.is_empty()
            && let Some(ty) = literal_type.as_ref()
        {
            // A region is evaluated below `eval`, so a negated float literal
            // at its root is admitted here.
            let init_inst = self.program_rir().get(init);
            host_value!(self.admit_float_literal(&init_inst.data, ty, init_inst.span));
        }
        // An annotation is the type its initializer's operations take, as
        // a call parameter's type is its argument's, rather than the type
        // the enclosing expression expects: in `const K: i32 = { let x: i8
        // = -6; ... }` the `-6` is an `i8` (RUE-2617). A region that reads
        // a local of declared type is evaluated at that type instead, and
        // the annotation then checks it. An unannotated `let` keeps the
        // enclosing expectation.
        let enclosing = literal_type
            .as_ref()
            .map(|ty| env.expected_result.replace(ty.clone()));
        let (value, checked) = match region {
            Some(region) if !region.operations.is_empty() => {
                let checked = region.checked.clone();
                match self.admit_declared_region(&region, env) {
                    Ok(region_type) => (
                        self.eval_declared_region(
                            init,
                            region.operations,
                            checked.clone(),
                            region_type,
                            env,
                        ),
                        checked,
                    ),
                    Err(outcome) => (outcome, checked),
                }
            }
            Some(region) => (
                self.eval_typed(init, literal_type.clone(), env),
                region.checked,
            ),
            None => (self.eval_typed(init, literal_type.clone(), env), None),
        };
        if let Some(enclosing) = enclosing {
            env.expected_result = enclosing;
        }
        // An unannotated `let` of an array literal reaches the literal with
        // the enclosing expected result as a hint only (RUE-2407). When that
        // hint is not an array type the literal is runtime-dependent: its
        // type would come from the binding's uses, which this evaluator does
        // not infer (RUE-2360). A literal whose elements do not type-check
        // under the hint is runtime-dependent the same way, so the host's
        // wording must not claim the literal is otherwise valid. The host
        // names the limitation instead of a bare non-reduction (RUE-2352);
        // the ordinary body host keeps the outcome runtime-dependent.
        if annotation.is_none()
            && matches!(value, ComptimeOutcome::RuntimeDependent)
            && matches!(
                self.program_rir().get(init).data,
                InstData::ArrayInit { .. } | InstData::ArrayRepeat { .. }
            )
        {
            let site = self.diagnostic_site(self.program_rir().get(init).span);
            return retype_outcome(self.host.reject_comptime_expression(
                ComptimeSemanticRejection::UnannotatedArrayLet,
                &site,
            ));
        }
        let mut value = outcome_value!(value);
        if let Some(ty) = literal_type.as_ref() {
            let binding = self.diagnostic_site(span);
            let initializer = self.diagnostic_site(self.program_rir().get(init).span);
            let value_at_its_type = outcome_value!(self.declared_integer_value(init, value, env));
            value = host_value!(self.host.admit_comptime_binding(
                value_at_its_type,
                ty,
                &binding,
                &initializer
            ));
            // An integer binding keeps its value untyped and its annotated
            // type as the declared type every region that reads it is
            // checked at, as an integer literal binding always has: a typed
            // value would meet the evaluator's untyped arithmetic, which has
            // no type until inference gives it one (RUE-2360).
            if let Some(integer) = value.as_integer()
                && self.host.type_integer_semantics(ty).is_some()
            {
                return ComptimeOutcome::Known((H::Value::integer(integer), Some(ty.clone())));
            }
            // A float binding records its annotated width the same way, so a
            // region that mixes it with another width or an integer local is
            // the body path's E0206 rather than a conversion (RUE-2617).
            if self.host.float_value_text(&value).is_some()
                && self.host.type_float_width(ty).is_some()
            {
                return ComptimeOutcome::Known((value, Some(ty.clone())));
            }
        }
        let fits = |ty: &H::Type| {
            value.as_integer().is_some_and(|integer| {
                self.host
                    .type_integer_semantics(ty)
                    .is_some_and(|semantics| semantics.fits_i128(integer))
            })
        };
        let mut declared = checked.filter(|ty| fits(ty));
        // An unannotated binding of an `if` or `match` whose arms read a
        // local of declared type has that type, as its region would.
        if annotation.is_none() && declared.is_none() && value.as_integer().is_some() {
            if let Some(ty) = self.declared_result_type(init, env)
                && fits(&ty)
            {
                declared = Some(ty);
            }
        }
        // An unannotated binding of literal arithmetic has no type of its
        // own: run time gives it the type of its uses. The evaluator computed
        // it at the untyped default, and when that is its exact value it is
        // bound untyped, as a literal is, so a region that reads it beside a
        // local of declared type takes it at that type (RUE-2617). A value
        // the default width changed keeps that width.
        if annotation.is_none()
            && declared.is_none()
            && let Some(integer) = value.as_integer()
            && value.as_integer_type().is_some()
            && self.exact_untyped_value(init, env) == Some(integer)
        {
            return ComptimeOutcome::Known((H::Value::integer(integer), None));
        }
        ComptimeOutcome::Known((value, declared))
    }

    /// The exact value of `root` when it is arithmetic on integer literals
    /// and untyped locals alone, computed without a width; `None` for any
    /// other expression, or one whose value depends on a width (`~`, or an
    /// overflow).
    fn exact_untyped_value(
        &self,
        root: InstRef,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> Option<i128> {
        let exact = |inst: InstRef| self.exact_untyped_value(inst, env);
        match self.program_rir().get(root).data {
            InstData::IntConst(value) => Some(value as i128),
            InstData::Neg { operand } => exact(operand)?.checked_neg(),
            InstData::Add { lhs, rhs } => exact(lhs)?.checked_add(exact(rhs)?),
            InstData::Sub { lhs, rhs } => exact(lhs)?.checked_sub(exact(rhs)?),
            InstData::Mul { lhs, rhs } => exact(lhs)?.checked_mul(exact(rhs)?),
            InstData::Div { lhs, rhs } => exact(lhs)?.checked_div(exact(rhs)?),
            InstData::Mod { lhs, rhs } => exact(lhs)?.checked_rem(exact(rhs)?),
            InstData::BitAnd { lhs, rhs } => Some(exact(lhs)? & exact(rhs)?),
            InstData::BitOr { lhs, rhs } => Some(exact(lhs)? | exact(rhs)?),
            InstData::BitXor { lhs, rhs } => Some(exact(lhs)? ^ exact(rhs)?),
            InstData::Shl { lhs, rhs } => {
                let (value, amount) = (exact(lhs)?, u32::try_from(exact(rhs)?).ok()?);
                let shifted = value.checked_shl(amount).filter(|_| amount < 64)?;
                (shifted >> amount == value).then_some(shifted)
            }
            InstData::Shr { lhs, rhs } => {
                let amount = u32::try_from(exact(rhs)?)
                    .ok()
                    .filter(|amount| *amount < 64)?;
                Some(exact(lhs)? >> amount)
            }
            InstData::VarRef { name, .. } => {
                let name = self.name_from_rir(name.into());
                if env.declared_integer_locals.contains_key(&name) {
                    return None;
                }
                let value = env.locals.get(&name)?;
                value
                    .as_integer()
                    .filter(|_| value.as_integer_type().is_none())
            }
            _ => None,
        }
    }

    /// Whether an `if` or `match` whose condition was just evaluated, with
    /// `reads` the local-read count before it, selects its arm at compile
    /// time as run time does (4.14:19): in a specialization with comptime
    /// value parameters, over a condition that read no `let` local, the same
    /// rule the body type checker uses to prune an arm.
    fn selects_at_compile_time(
        &self,
        reads: u64,
        env: &ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> bool {
        !env.value_subst.is_empty() && self.local_reads == reads
    }

    #[inline(never)]
    fn eval_branch(
        &mut self,
        branch: InstRef,
        cond: InstRef,
        then_block: InstRef,
        else_block: Option<InstRef>,
        literal_type: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        // The selected arm is recorded once it has run, so a recursive
        // evaluation of the same `if` inside it cannot leave its own choice.
        let reads = self.local_reads;
        let condition = self.eval(cond, env);
        let at_compile_time = self.selects_at_compile_time(reads, env);
        match condition {
            ComptimeOutcome::Known(value) if value.as_boolean() == Some(true) => {
                let result = self.eval_typed(then_block, literal_type, env);
                env.selected_arms
                    .insert(branch, (then_block, at_compile_time));
                result
            }
            ComptimeOutcome::Known(value) if value.as_boolean() == Some(false) => {
                match else_block {
                    Some(else_block) => {
                        let result = self.eval_typed(else_block, literal_type, env);
                        env.selected_arms
                            .insert(branch, (else_block, at_compile_time));
                        result
                    }
                    None => ComptimeOutcome::Known(H::Value::unit()),
                }
            }
            ComptimeOutcome::Known(value) => self.host.reject_comptime_expression(
                ComptimeSemanticRejection::ConditionNotBoolean(value),
                &self.diagnostic_site(self.program_rir().get(cond).span),
            ),
            other => other,
        }
    }

    /// The single compile-time evaluation engine. See the module docs for the
    /// result encoding is a typed `ComptimeOutcome`; no recursive edge is
    /// collapsed into a legacy optional result inside the engine.
    #[inline(never)]
    /// `declared` is the type the expression's own position declares for
    /// its value (its [`ComptimeEnv::literal_type`]), which a structural
    /// literal is checked against.
    fn eval_dispatch(
        &mut self,
        inst_ref: InstRef,
        declared: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let inst = {
            let source = self.program_rir().get(inst_ref);
            rue_rir::Inst {
                data: source.data.clone(),
                span: source.span,
            }
        };
        let span = inst.span;
        match &inst.data {
            // Integer literals. The literal itself must fit its resolved type
            // (the inner expression of a comptime block never goes through
            // `analyze_literal`, so this is where `300` at type u8 is caught).
            InstData::IntConst(value) => self.dispatch_int_const(inst_ref, value, span, env),
            InstData::FloatConst { text } => self
                .host
                .resolve_float_const(self.name_from_rir((*text).into()), span),

            // String constants are intentionally routed through the host:
            // they are not part of the ordinary four-value comptime algebra,
            // but durable declaration evaluation needs their semantic spelling
            // for controls such as `@import`. The host sees only the name; the
            // engine still owns this instruction dispatch.
            InstData::StringConst { content, .. } => self
                .host
                .resolve_string_const(self.name_from_rir((*content).into()), span),

            // Boolean literals
            InstData::BoolConst(value) => ComptimeOutcome::Known(H::Value::boolean(*value)),

            // Unit literal
            InstData::UnitConst => ComptimeOutcome::Known(H::Value::unit()),

            // Unary negation: -expr
            InstData::Neg { operand } => self.dispatch_neg(inst_ref, operand, span, env),
            // Logical NOT: !expr
            InstData::Not { operand } => self.dispatch_not(operand, span, env),
            // Binary arithmetic operations, checked at the operand type
            InstData::Add { lhs, rhs } => self.dispatch_add(inst_ref, lhs, rhs, span, env),
            InstData::Sub { lhs, rhs } => self.dispatch_sub(inst_ref, lhs, rhs, span, env),
            InstData::Mul { lhs, rhs } => self.dispatch_mul(inst_ref, lhs, rhs, span, env),
            InstData::Div { lhs, rhs } | InstData::Mod { lhs, rhs } => self.dispatch_div(
                inst_ref,
                lhs,
                rhs,
                matches!(&inst.data, InstData::Div { .. }),
                span,
                env,
            ),
            // Comparison operations
            InstData::Eq { lhs, rhs } => self.dispatch_eq(inst_ref, lhs, rhs, span, env),
            InstData::Ne { lhs, rhs } => self.dispatch_ne(inst_ref, lhs, rhs, span, env),
            InstData::Lt { lhs, rhs } => self.dispatch_lt(inst_ref, lhs, rhs, span, env),
            InstData::Gt { lhs, rhs } => self.dispatch_gt(inst_ref, lhs, rhs, span, env),
            InstData::Le { lhs, rhs } => self.dispatch_le(inst_ref, lhs, rhs, span, env),
            InstData::Ge { lhs, rhs } => self.dispatch_ge(inst_ref, lhs, rhs, span, env),
            // Logical operations: short-circuit like the runtime, so a
            // non-constant (or would-panic) RHS is irrelevant when the LHS
            // already decides the result.
            InstData::And { lhs, rhs } => self.dispatch_and(lhs, rhs, span, env),
            InstData::Or { lhs, rhs } => self.dispatch_or(lhs, rhs, span, env),
            // Bitwise operations. For values in range of their type these are
            // closed (no overflow possible), so no range check is needed.
            InstData::BitAnd { lhs, rhs } => self.dispatch_bit_and(inst_ref, lhs, rhs, span, env),
            InstData::BitOr { lhs, rhs } => self.dispatch_bit_or(inst_ref, lhs, rhs, span, env),
            InstData::BitXor { lhs, rhs } => self.dispatch_bit_xor(inst_ref, lhs, rhs, span, env),
            // Shifts: the amount is masked modulo the bit width and the
            // result truncated to the operand width (spec 4.3a:10), exactly
            // matching the runtime semantics (RUE-29).
            InstData::Shl { lhs, rhs } | InstData::Shr { lhs, rhs } => self.dispatch_shl(
                inst_ref,
                lhs,
                rhs,
                matches!(&inst.data, InstData::Shl { .. }),
                span,
                env,
            ),
            // Bitwise NOT: truncated to the operand width (`~0` as u8 = 255).
            InstData::BitNot { operand } => self.dispatch_bit_not(inst_ref, operand, span, env),
            // These control-flow and call forms are handled by `eval`'s small
            // trampoline so recursive calls do not retain this large frame.
            InstData::Comptime { .. }
            | InstData::Block { .. }
            | InstData::Branch { .. }
            | InstData::Call { .. } => unreachable!("routed by comptime eval trampoline"),

            InstData::IndexGet { base, index } => self.dispatch_index_get(base, index, env),
            // Comptime-known `match`: evaluate the scrutinee, select the first
            // arm whose pattern matches, and reduce to that arm's body value
            // (spec 4.14:19, RUE-262). Scalar patterns are decided here for
            // every host; an enum-variant (`Path`) pattern is left to the
            // host's value domain, which may not represent enum values at
            // all, and a non-constant scrutinee is not decidable either —
            // both make the `match` non-evaluable.
            InstData::Match { scrutinee, arms } => {
                self.dispatch_match(inst_ref, scrutinee, arms, span, env)
            }
            // Anonymous struct type: evaluate to a comptime type value,
            // resolving field types through the type substitution.
            InstData::AnonStructType {
                fields,
                methods,
                anchor,
                thread_bound,
                unchecked_transfer_reason,
                binding,
            } => self.dispatch_anon_struct_type(
                fields,
                methods,
                anchor,
                thread_bound,
                &unchecked_transfer_reason.map(SymbolHandle::from),
                &binding.map(SymbolHandle::from),
                span,
                env,
            ),
            // Anonymous enum type: evaluate to a comptime type value, resolving
            // each variant's payload types through the type/value substitution.
            // The enum analog of the AnonStructType arm above — this is what
            // makes `fn Option(comptime T: type) -> type { enum { Some(T), None } }`
            // monomorphize per instantiation (ADR-0038, RUE-6 phase 2).
            InstData::AnonEnumType {
                variants,
                payloads,
                anchor,
                binding,
            } => self.dispatch_anon_enum_type(
                variants,
                payloads,
                anchor,
                &binding.map(SymbolHandle::from),
                span,
                env,
            ),
            // TypeConst: a type used as a value (e.g., `i32` in `identity(i32, 42)`)
            InstData::TypeConst { type_name } => self.dispatch_type_const(type_name, span, env),
            // An array-repeat expression `[T; N]` used as a comptime *type* value
            // (RUE-565). The surface form `[i32; 2]` in expression position parses
            // as an array-repeat literal whose element is a type value; when that
            // element reduces to a type-valued comptime value, the whole expression is the
            // array TYPE `[T; N]` — a legal type-constructor argument
            // (`Option([i32; 2])`). A repeat over a *runtime* element is a genuine
            // array value literal and is not comptime-foldable here (`None`).
            InstData::ArrayRepeat { value, count } => {
                self.dispatch_array_repeat(inst_ref, value, count, span, declared, env)
            }
            // VarRef: comptime let-bindings, comptime parameters, file-level
            // constants, then type names.
            InstData::VarRef { name, .. } => {
                self.dispatch_var_ref(&SymbolHandle::from(*name), span, env)
            }
            // Module-member access (`m.CONST`) as an operand of a larger const
            // initializer. The value was pre-resolved from the module's file
            // (with privacy checks) before evaluation — see the
            // `const_module_members` field — since the engine has no file or
            // constant-collector context to resolve it here. A member absent
            // from the map may still be a member-access *type* path used as a
            // comptime type-constructor argument (`std.strbuf.StrBuf` in
            // `Result(std.strbuf.StrBuf, i32)`, RUE-948): resolve that chain to
            // its nominal type through the same walker the qualified
            // type-annotation position uses. A base that is neither a
            // pre-resolved member value nor a module type path (a runtime
            // value's field) stays non-evaluable, so the caller reports it
            // (RUE-267).
            InstData::FieldGet { base, field } => {
                self.dispatch_field_get(inst_ref, base, &SymbolHandle::from(*field), span, env)
            }
            // `checked { expr }` does not change the value produced by a
            // comptime expression. Keep the child traversal in this engine,
            // then let a semantic host observe or refine the completed value.
            InstData::Checked { expr, .. } => self.dispatch_checked(expr, span, env),
            // Expression intrinsics are classified and structurally decoded
            // before child evaluation. This finite family has no comptime
            // child arguments: a durable host receives the import literal or
            // target arity as semantic facts, while malformed controls retain
            // their intrinsic-site diagnostics.
            InstData::Intrinsic { name, args } => {
                self.dispatch_intrinsic(inst_ref, &SymbolHandle::from(*name), args, span)
            }
            // Enum variants are runtime values in the ordinary body domain.
            // Reduce a qualified module expression first, then hand only the
            // resulting semantic value and names to the host.
            InstData::EnumVariant {
                module,
                type_name,
                variant,
            } => self.dispatch_enum_variant(
                inst_ref,
                module,
                &SymbolHandle::from(*type_name),
                &SymbolHandle::from(*variant),
                span,
                env,
            ),
            // Type intrinsic in comptime position. `@require_droppable(T)` is the
            // owning-container well-formedness gate (RUE-388/RUE-646): std's
            // `ArrayBuf(T)` calls it in its `-> type` constructor body so that
            // instantiating the container with an element type it cannot yet
            // correctly own — one that is `linear` — is rejected at instantiation
            // time (E0499). Droppable-but-non-linear elements are accepted: the
            // container runs each live element's drop glue before freeing its
            // buffer (RUE-646). It reduces to unit so the surrounding block
            // body still yields the `struct { .. }` tail. `@size_of`/`@align_of`
            // are not comptime-foldable here and stay non-evaluable (spec
            // 4.14:29); `@int_max`/`@int_min` depend only on the type identity,
            // not layout, so they evaluate to their integer bound (RUE-694).
            InstData::TypeIntrinsic { name, type_arg } => {
                self.dispatch_type_intrinsic(&SymbolHandle::from(*name), type_arg, span, env)
            }
            // Module-qualified comptime type-constructor call in value position,
            // e.g. `let O = b.Mk(T)` inside a `-> type` constructor body that is
            // being reduced (RUE-511). The receiver must be an unshadowed
            // `VarRef` naming a module binding of the *defining* file; membership
            // and visibility are validated before the call is reduced through the
            // same path unqualified calls take. Any other receiver (a runtime
            // value's method, a shadowed name) is a genuine runtime call and
            // stays non-evaluable.
            InstData::MethodCall {
                receiver,
                method,
                args,
            } => self.dispatch_method_call(
                inst_ref,
                receiver,
                &SymbolHandle::from(*method),
                args,
                span,
                declared,
                env,
            ),
            InstData::StructInit {
                fields,
                module,
                ctor_head,
                type_name,
                ..
            } => self.dispatch_struct_init(
                inst_ref,
                fields,
                module,
                ctor_head,
                &SymbolHandle::from(*type_name),
                span,
                declared,
                env,
            ),
            InstData::ArrayInit { elements } => {
                self.dispatch_array_init(inst_ref, elements, span, declared, env)
            }
            // Everything else requires runtime evaluation. The semantic
            // rejection hook lets durable hosts preserve the exact
            // declaration-time reason while ordinary evaluation remains
            // runtime-dependent.
            _ => self.host.reject_comptime_expression(
                ComptimeSemanticRejection::UnsupportedExpression,
                &self.diagnostic_site(span),
            ),
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_int_const(
        &mut self,
        inst_ref: InstRef,
        value: &u64,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let v = *value as i128;
        let ty = self
            .host
            .const_expr_type(&self.program_key(), env, inst_ref);
        if let Some(ty) = &ty {
            // An integer literal is admitted where a float is
            // expected (spec 3.12:11, ADR-0065 §3): it becomes the
            // float nearest to it, as `let x: f32 = 3;` does at run
            // time. The value keeps the literal's exact decimal in
            // the canonical float text, so `3` is `3e0` as `3.0` is
            // and both name one value (RUE-2403); every float
            // consumer reads it at its own width.
            if self.host.type_float_width(ty).is_some() {
                return match host_value!(
                    self.host.float_value_from_text(
                        &crate::integer_float_value_text(v),
                        Some(ty.clone())
                    )
                ) {
                    Some(value) => ComptimeOutcome::Known(value),
                    // A domain without float values. Only the ordinary
                    // body host resolves types, and it always builds
                    // one, so this is not reached today.
                    None => ComptimeOutcome::RuntimeDependent,
                };
            }
            if !self
                .host
                .type_integer_semantics(ty)
                .is_some_and(|integer| integer.fits_i128(v))
            {
                return ComptimeOutcome::HostFailure(self.host.literal_out_of_range(
                    v,
                    ty,
                    &self.diagnostic_site(span),
                ));
            }
        }
        ComptimeOutcome::Known(H::Value::integer_typed(v, ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_neg(
        &mut self,
        inst_ref: InstRef,
        operand: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        if let InstData::IntConst(magnitude) = self.program_rir().get(*operand).data {
            // A host that retains expression types gives the
            // literal its float type here; a declared result type
            // reaches it through `eval` instead.
            if let Some(ty) = self
                .host
                .const_expr_type(&self.program_key(), env, inst_ref)
                && self.host.type_float_width(&ty).is_some()
            {
                return self.integer_literal_as_float(magnitude, true, ty);
            }
            let literal = H::Value::integer(magnitude as i128);
            let (ty, contextual_type) =
                outcome_value!(self.unary_integer_type_for(env, inst_ref, &literal, span,));
            if let Some(ref ty) = ty {
                if self.host.type_is_unsigned(ty) {
                    if let Some(failure) = self
                        .host
                        .reject_unsigned_negation(ty, &self.diagnostic_site(span))
                    {
                        return ComptimeOutcome::HostFailure(failure);
                    }
                }
            }
            // The literal path uses mathematical magnitude semantics:
            // unlike an ordinary runtime value, `128` must not first
            // canonicalize to -128 before becoming `-128`.
            let integer = ty
                .as_ref()
                .and_then(|ty| self.host.type_integer_semantics(ty));
            // A negated integer literal is one literal, not an
            // operation on one. When the value it denotes does not
            // fit its signed type, that is the literal out-of-range
            // fact (E0800, spec 6.5:5) the body path reports for the
            // same source text, not a trapping operation (6.5:12).
            if let (Some(integer), Some(literal_ty)) = (integer, ty.as_ref())
                && integer.is_signed()
                && integer
                    .checked_neg_literal_i128(magnitude as i128)
                    .is_none()
            {
                return ComptimeOutcome::HostFailure(self.host.literal_out_of_range(
                    -(magnitude as i128),
                    literal_ty,
                    &self.diagnostic_site(span),
                ));
            }
            let result = integer.map_or_else(
                || CheckedIntegerResult::from_raw((magnitude as i128).checked_neg()),
                |integer| integer.checked_neg_literal_report_i128(magnitude as i128),
            );
            self.finish_arith_value(
                result,
                ty,
                "negation",
                ComptimeArithOperands {
                    operands: &[&literal],
                    contextual_type,
                },
                span,
            )
        } else {
            match self.eval(*operand, env) {
                ComptimeOutcome::Known(value) => {
                    if let Some(text) = self.host.float_value_text(&value) {
                        return self.float_negate(&text, &value);
                    }
                    let Some(n) = value.as_integer() else {
                        return self.host.reject_comptime_expression(
                            ComptimeSemanticRejection::UnaryOperandNotInteger {
                                operation: ComptimeUnaryOperation::Neg,
                                value,
                            },
                            &self.diagnostic_site(span),
                        );
                    };
                    let (ty, contextual_type) =
                        outcome_value!(self.unary_integer_type_for(env, inst_ref, &value, span,));
                    if let Some(ref ty) = ty {
                        if self.host.type_is_unsigned(ty) {
                            if let Some(failure) = self
                                .host
                                .reject_unsigned_negation(ty, &self.diagnostic_site(span))
                            {
                                return ComptimeOutcome::HostFailure(failure);
                            }
                        }
                    }
                    let result = match ty
                        .as_ref()
                        .and_then(|ty| self.host.type_integer_semantics(ty))
                    {
                        Some(integer) => integer.checked_neg_report_i128(n),
                        None if ty.is_some() => {
                            return self.host.reject_comptime_expression(
                                ComptimeSemanticRejection::UnaryTypeNotInteger {
                                    operation: ComptimeUnaryOperation::Neg,
                                    value,
                                },
                                &self.diagnostic_site(span),
                            );
                        }
                        None => CheckedIntegerResult::from_raw(n.checked_neg()),
                    };
                    let (result, ty) =
                        self.declared_integer_result(inst_ref, env, result, ty, |integer| {
                            integer.checked_neg_report_i128(n)
                        });
                    self.finish_arith_value(
                        result,
                        ty,
                        "negation",
                        ComptimeArithOperands {
                            operands: &[&value],
                            contextual_type,
                        },
                        span,
                    )
                }
                other => other,
            }
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_not(
        &mut self,
        operand: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        match self.eval(*operand, env) {
            ComptimeOutcome::Known(value) => match value.as_boolean() {
                Some(b) => ComptimeOutcome::Known(H::Value::boolean(!b)),
                None => self.host.reject_comptime_expression(
                    ComptimeSemanticRejection::ConditionNotBoolean(value),
                    &self.diagnostic_site(span),
                ),
            },
            // Can't logical-NOT an integer, type, or unit
            other => other,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_add(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Add,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Add,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let (ty, contextual_type) = outcome_value!(self.integer_type_and_context_for(
            env,
            inst_ref,
            &operands.0,
            &operands.1,
            span,
        ));
        let result = ty
            .as_ref()
            .and_then(|ty| self.host.type_integer_semantics(ty))
            .map_or_else(
                || CheckedIntegerResult::from_raw(l.checked_add(r)),
                |integer| integer.checked_add_report_i128(l, r),
            );
        let (result, ty) = self.declared_integer_result(inst_ref, env, result, ty, |integer| {
            integer.checked_add_report_i128(l, r)
        });
        self.finish_arith_value(
            result,
            ty,
            "+",
            ComptimeArithOperands {
                operands: &[&operands.0, &operands.1],
                contextual_type,
            },
            span,
        )
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_sub(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Sub,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Sub,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let (ty, contextual_type) = outcome_value!(self.integer_type_and_context_for(
            env,
            inst_ref,
            &operands.0,
            &operands.1,
            span,
        ));
        let result = ty
            .as_ref()
            .and_then(|ty| self.host.type_integer_semantics(ty))
            .map_or_else(
                || CheckedIntegerResult::from_raw(l.checked_sub(r)),
                |integer| integer.checked_sub_report_i128(l, r),
            );
        let (result, ty) = self.declared_integer_result(inst_ref, env, result, ty, |integer| {
            integer.checked_sub_report_i128(l, r)
        });
        self.finish_arith_value(
            result,
            ty,
            "-",
            ComptimeArithOperands {
                operands: &[&operands.0, &operands.1],
                contextual_type,
            },
            span,
        )
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_mul(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Mul,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Mul,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let (ty, contextual_type) = outcome_value!(self.integer_type_and_context_for(
            env,
            inst_ref,
            &operands.0,
            &operands.1,
            span,
        ));
        let result = ty
            .as_ref()
            .and_then(|ty| self.host.type_integer_semantics(ty))
            .map_or_else(
                || CheckedIntegerResult::from_raw(l.checked_mul(r)),
                |integer| integer.checked_mul_report_i128(l, r),
            );
        let (result, ty) = self.declared_integer_result(inst_ref, env, result, ty, |integer| {
            integer.checked_mul_report_i128(l, r)
        });
        self.finish_arith_value(
            result,
            ty,
            "*",
            ComptimeArithOperands {
                operands: &[&operands.0, &operands.1],
                contextual_type,
            },
            span,
        )
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_div(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        is_div: bool,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let op = if is_div { "/" } else { "%" };
        let operation = if is_div {
            ComptimeIntegerOperation::Div
        } else {
            ComptimeIntegerOperation::Mod
        };
        let operands =
            match outcome_value!(self.eval_arith_operands(operation, *lhs, *rhs, env, span)) {
                ArithOperands::Float(l, r) => {
                    return self.float_binary(operation, l, r, env, inst_ref, (*lhs, *rhs), span);
                }
                ArithOperands::Integer(l, r) => (l, r),
            };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let (ty, contextual_type) = outcome_value!(self.integer_type_and_context_for(
            env,
            inst_ref,
            &operands.0,
            &operands.1,
            span,
        ));
        if r == 0 {
            return match ty {
                Some(_) => ComptimeOutcome::Trap(ComptimeTrap {
                    operation: if is_div {
                        "division by zero"
                    } else {
                        "remainder by zero"
                    },
                    span,
                }),
                // Untyped fallback: defer to the runtime check.
                None => ComptimeOutcome::RuntimeDependent,
            };
        }
        // Untyped evaluation retains its historical i64 fallback;
        // typed MIN / -1 trapping is owned by the kernel report.
        if r == -1 && ty.is_none() && l == i128::from(i64::MIN) {
            return ComptimeOutcome::RuntimeDependent;
        }
        let result = ty
            .as_ref()
            .and_then(|ty| self.host.type_integer_semantics(ty))
            .map_or_else(
                || {
                    CheckedIntegerResult::from_raw(if is_div {
                        l.checked_div(r)
                    } else {
                        l.checked_rem(r)
                    })
                },
                |integer| {
                    if is_div {
                        integer.checked_div_report_i128(l, r)
                    } else {
                        integer.checked_rem_report_i128(l, r)
                    }
                },
            );
        let (result, ty) = self.declared_integer_result(inst_ref, env, result, ty, |integer| {
            if is_div {
                integer.checked_div_report_i128(l, r)
            } else {
                integer.checked_rem_report_i128(l, r)
            }
        });
        self.finish_arith_value(
            result,
            ty,
            op,
            ComptimeArithOperands {
                operands: &[&operands.0, &operands.1],
                contextual_type,
            },
            span,
        )
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_eq(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let (lhs_ref, rhs_ref) = (*lhs, *rhs);
        let lhs = match self.eval(*lhs, env) {
            ComptimeOutcome::Known(value) => value,
            ComptimeOutcome::RuntimeDependent => {
                return match self.eval(*rhs, env) {
                    ComptimeOutcome::Known(_) | ComptimeOutcome::RuntimeDependent => {
                        ComptimeOutcome::RuntimeDependent
                    }
                    other => other,
                };
            }
            other => return other,
        };
        match self.eval(*rhs, env) {
            ComptimeOutcome::Known(rhs) => {
                if lhs.as_integer().is_some() && rhs.as_integer().is_some() {
                    let _ = outcome_value!(self.integer_type_for(env, inst_ref, &lhs, &rhs, span,));
                }
                match (
                    lhs.as_integer(),
                    rhs.as_integer(),
                    lhs.as_boolean(),
                    rhs.as_boolean(),
                ) {
                    (Some(lhs), Some(rhs), _, _) => {
                        ComptimeOutcome::Known(H::Value::boolean(lhs == rhs))
                    }
                    (_, _, Some(lhs), Some(rhs)) => {
                        ComptimeOutcome::Known(H::Value::boolean(lhs == rhs))
                    }
                    _ => {
                        if let (Some(lhs), Some(rhs)) = (
                            self.host.string_value_text(&lhs),
                            self.host.string_value_text(&rhs),
                        ) {
                            return ComptimeOutcome::Known(H::Value::boolean(lhs == rhs));
                        }
                        if self.host.float_value_text(&lhs).is_some()
                            || self.host.float_value_text(&rhs).is_some()
                        {
                            return self.float_equality(
                                &lhs,
                                &rhs,
                                true,
                                env,
                                inst_ref,
                                (lhs_ref, rhs_ref),
                            );
                        }
                        let site = self.diagnostic_site(span);
                        self.host.compare_comptime_values(&lhs, &rhs, true, &site)
                    }
                }
            }
            other => other,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_ne(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let (lhs_ref, rhs_ref) = (*lhs, *rhs);
        let lhs = match self.eval(*lhs, env) {
            ComptimeOutcome::Known(value) => value,
            ComptimeOutcome::RuntimeDependent => {
                return match self.eval(*rhs, env) {
                    ComptimeOutcome::Known(_) | ComptimeOutcome::RuntimeDependent => {
                        ComptimeOutcome::RuntimeDependent
                    }
                    other => other,
                };
            }
            other => return other,
        };
        match self.eval(*rhs, env) {
            ComptimeOutcome::Known(rhs) => {
                if lhs.as_integer().is_some() && rhs.as_integer().is_some() {
                    let _ = outcome_value!(self.integer_type_for(env, inst_ref, &lhs, &rhs, span,));
                }
                match (
                    lhs.as_integer(),
                    rhs.as_integer(),
                    lhs.as_boolean(),
                    rhs.as_boolean(),
                ) {
                    (Some(lhs), Some(rhs), _, _) => {
                        ComptimeOutcome::Known(H::Value::boolean(lhs != rhs))
                    }
                    (_, _, Some(lhs), Some(rhs)) => {
                        ComptimeOutcome::Known(H::Value::boolean(lhs != rhs))
                    }
                    _ => {
                        if let (Some(lhs), Some(rhs)) = (
                            self.host.string_value_text(&lhs),
                            self.host.string_value_text(&rhs),
                        ) {
                            return ComptimeOutcome::Known(H::Value::boolean(lhs != rhs));
                        }
                        if self.host.float_value_text(&lhs).is_some()
                            || self.host.float_value_text(&rhs).is_some()
                        {
                            return self.float_equality(
                                &lhs,
                                &rhs,
                                false,
                                env,
                                inst_ref,
                                (lhs_ref, rhs_ref),
                            );
                        }
                        let site = self.diagnostic_site(span);
                        self.host.compare_comptime_values(&lhs, &rhs, false, &site)
                    }
                }
            }
            other => other,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_lt(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Lt,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Lt,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let _ =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::boolean(l < r))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_gt(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Gt,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Gt,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let _ =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::boolean(l > r))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_le(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Le,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Le,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let _ =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::boolean(l <= r))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_ge(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = match outcome_value!(self.eval_arith_operands(
            ComptimeIntegerOperation::Ge,
            *lhs,
            *rhs,
            env,
            span
        )) {
            ArithOperands::Float(l, r) => {
                return self.float_binary(
                    ComptimeIntegerOperation::Ge,
                    l,
                    r,
                    env,
                    inst_ref,
                    (*lhs, *rhs),
                    span,
                );
            }
            ArithOperands::Integer(l, r) => (l, r),
        };
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let _ =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::boolean(l >= r))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_and(
        &mut self,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        match self.eval(*lhs, env) {
            ComptimeOutcome::Known(value) if value.as_boolean() == Some(false) => {
                ComptimeOutcome::Known(H::Value::boolean(false))
            }
            ComptimeOutcome::Known(value) if value.as_boolean() == Some(true) => {
                match self.eval(*rhs, env) {
                    ComptimeOutcome::Known(value) if value.as_boolean().is_some() => {
                        ComptimeOutcome::Known(value)
                    }
                    ComptimeOutcome::Known(value) => self.host.reject_comptime_expression(
                        ComptimeSemanticRejection::ConditionNotBoolean(value),
                        &self.diagnostic_site(span),
                    ),
                    other => other,
                }
            }
            ComptimeOutcome::Known(value) => self.host.reject_comptime_expression(
                ComptimeSemanticRejection::ConditionNotBoolean(value),
                &self.diagnostic_site(span),
            ),
            other => other,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_or(
        &mut self,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        match self.eval(*lhs, env) {
            ComptimeOutcome::Known(value) if value.as_boolean() == Some(true) => {
                ComptimeOutcome::Known(H::Value::boolean(true))
            }
            ComptimeOutcome::Known(value) if value.as_boolean() == Some(false) => {
                match self.eval(*rhs, env) {
                    ComptimeOutcome::Known(value) if value.as_boolean().is_some() => {
                        ComptimeOutcome::Known(value)
                    }
                    ComptimeOutcome::Known(value) => self.host.reject_comptime_expression(
                        ComptimeSemanticRejection::ConditionNotBoolean(value),
                        &self.diagnostic_site(span),
                    ),
                    other => other,
                }
            }
            ComptimeOutcome::Known(value) => self.host.reject_comptime_expression(
                ComptimeSemanticRejection::ConditionNotBoolean(value),
                &self.diagnostic_site(span),
            ),
            other => other,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_bit_and(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = outcome_value!(self.eval_int_operands(
            ComptimeIntegerOperation::BitAnd,
            *lhs,
            *rhs,
            env,
            span
        ));
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let ty =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::integer_typed(l & r, ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_bit_or(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = outcome_value!(self.eval_int_operands(
            ComptimeIntegerOperation::BitOr,
            *lhs,
            *rhs,
            env,
            span
        ));
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let ty =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::integer_typed(l | r, ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_bit_xor(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = outcome_value!(self.eval_int_operands(
            ComptimeIntegerOperation::BitXor,
            *lhs,
            *rhs,
            env,
            span
        ));
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let ty =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        ComptimeOutcome::Known(H::Value::integer_typed(l ^ r, ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_shl(
        &mut self,
        inst_ref: InstRef,
        lhs: &InstRef,
        rhs: &InstRef,
        is_shl: bool,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let operands = outcome_value!(self.eval_int_operands(
            if is_shl {
                ComptimeIntegerOperation::Shl
            } else {
                ComptimeIntegerOperation::Shr
            },
            *lhs,
            *rhs,
            env,
            span
        ));
        let (l, r) = Self::integer_pair(&operands).expect("integer operands");
        let ty =
            outcome_value!(self.integer_type_for(env, inst_ref, &operands.0, &operands.1, span,));
        match ty.as_ref() {
            Some(ty) => {
                let Some(integer) = self.host.type_integer_semantics(ty) else {
                    return ComptimeOutcome::RuntimeDependent;
                };
                // Two's-complement AND masks negative amounts the same
                // way the hardware masks the count register.
                let v = integer.shift_i128(l, r, is_shl);
                ComptimeOutcome::Known(H::Value::integer_typed(v, Some(ty.clone())))
            }
            None => {
                // Without the operand type the width is unknown, so
                // only fold amounts < 8 (safe for every width) and
                // defer the rest to runtime.
                if !(0..8).contains(&r) {
                    return ComptimeOutcome::RuntimeDependent;
                }
                ComptimeOutcome::Known(H::Value::integer_typed(
                    if is_shl { l << r } else { l >> r },
                    None,
                ))
            }
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_bit_not(
        &mut self,
        inst_ref: InstRef,
        operand: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let n = outcome_value!(self.eval(*operand, env));
        let Some(raw) = n.as_integer() else {
            return self.host.reject_comptime_expression(
                ComptimeSemanticRejection::UnaryOperandNotInteger {
                    operation: ComptimeUnaryOperation::BitNot,
                    value: n,
                },
                &self.diagnostic_site(span),
            );
        };
        let (ty, _) = outcome_value!(self.unary_integer_type_for(env, inst_ref, &n, span,));
        let v = match ty
            .as_ref()
            .and_then(|ty| self.host.type_integer_semantics(ty))
        {
            Some(integer) => integer.bitnot_i128(raw),
            None if ty.is_some() => {
                return self.host.reject_comptime_expression(
                    ComptimeSemanticRejection::UnaryTypeNotInteger {
                        operation: ComptimeUnaryOperation::BitNot,
                        value: n,
                    },
                    &self.diagnostic_site(span),
                );
            }
            None => !raw,
        };
        ComptimeOutcome::Known(H::Value::integer_typed(v, ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_index_get(
        &mut self,
        base: &InstRef,
        index: &InstRef,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let base = outcome_value!(self.eval(*base, env));
        let index = outcome_value!(self.eval(*index, env));
        let Some(index) = index
            .as_integer()
            .and_then(|value| usize::try_from(value).ok())
        else {
            return ComptimeOutcome::RuntimeDependent;
        };
        match base.aggregate_array_element(index) {
            Some(value) => ComptimeOutcome::Known(value),
            None => ComptimeOutcome::RuntimeDependent,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_match(
        &mut self,
        inst_ref: InstRef,
        scrutinee: &InstRef,
        arms: &rue_rir::RirMatchArmsRange,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let literal_type = env.literal_type.take();
        let scrutinee = *scrutinee;
        let reads = self.local_reads;
        let scrut = outcome_value!(self.eval(scrutinee, env));
        let at_compile_time = self.selects_at_compile_time(reads, env);
        let arms = self
            .program_rir()
            .match_arms(arms)
            .iter()
            .map(|(pattern, body)| {
                (
                    self.decode_match_pattern(&self.program_key(), &pattern),
                    comptime_match_pattern_head(&pattern),
                    body,
                )
            })
            .collect::<Vec<_>>();
        for (semantic_pattern, head, body) in arms.iter() {
            let head = match head {
                Some(head) => {
                    outcome_value!(self.resolve_match_pattern_head(head, env, span))
                }
                None => None,
            };
            match self.match_arm_pattern(
                semantic_pattern,
                head.as_ref(),
                &scrut,
                &self.diagnostic_site(span),
            ) {
                Ok(Some(true)) => {
                    // Payload bindings belong to the selected arm's
                    // lexical environment. The engine extracts only
                    // the already-reduced payload through the value
                    // algebra; hosts do not receive RIR or evaluate
                    // pattern children themselves.
                    let bindings = match &semantic_pattern {
                        ComptimeMatchPattern::Path { binding_names, .. } => {
                            if binding_names.iter().all(Option::is_none) {
                                Vec::new()
                            } else {
                                let Some((variant, payload)) = scrut.aggregate_enum_payload()
                                else {
                                    return ComptimeOutcome::RuntimeDependent;
                                };
                                let payload = match self
                                    .host
                                    .project_comptime_enum_payload(&scrut, variant, payload)
                                {
                                    Ok(payload) => payload,
                                    Err(ComptimeHostError::HostFailure(error)) => {
                                        return ComptimeOutcome::HostFailure(error);
                                    }
                                    Err(ComptimeHostError::Abort(error)) => {
                                        return ComptimeOutcome::Abort(error);
                                    }
                                };
                                let mut bindings = Vec::new();
                                for (index, name) in binding_names.iter().enumerate() {
                                    let Some(name) = name else { continue };
                                    let Some(value) = payload.get(index).cloned() else {
                                        return ComptimeOutcome::RuntimeDependent;
                                    };
                                    if self.host.display_name(name) != "_" {
                                        bindings.push((name.clone(), value));
                                    }
                                }
                                bindings
                            }
                        }
                        _ => Vec::new(),
                    };
                    let mut previous = Vec::with_capacity(bindings.len());
                    // A pattern binding carries no declared integer
                    // type, so it hides one it shadows.
                    let saved_declared = (!env.declared_integer_locals.is_empty())
                        .then(|| env.declared_integer_locals.clone());
                    let binds = !bindings.is_empty();
                    let saved_bound = binds.then(|| env.bound_locals.clone());
                    for (name, value) in bindings {
                        env.declared_integer_locals.remove(&name);
                        env.bound_locals.insert(name.clone());
                        previous.push((name.clone(), env.locals.insert(name, value)));
                    }
                    let result = self.eval_typed(*body, literal_type.clone(), env);
                    if binds {
                        env.selected_arms.remove(&inst_ref);
                    } else {
                        env.selected_arms.insert(inst_ref, (*body, at_compile_time));
                    }
                    if let Some(saved_declared) = saved_declared {
                        env.declared_integer_locals = saved_declared;
                    }
                    if let Some(saved_bound) = saved_bound {
                        env.bound_locals = saved_bound;
                    }
                    for (name, value) in previous {
                        match value {
                            Some(value) => {
                                env.locals.insert(name, value);
                            }
                            None => {
                                env.locals.remove(&name);
                            }
                        }
                    }
                    return result;
                }
                Ok(Some(false)) => continue,
                // Undecidable pattern (e.g. an enum-variant `Path`
                // against a non-representable scrutinee): bail out.
                Ok(None) => return ComptimeOutcome::RuntimeDependent,
                Err(ComptimeHostError::HostFailure(error)) => {
                    return ComptimeOutcome::HostFailure(error);
                }
                Err(ComptimeHostError::Abort(error)) => {
                    return ComptimeOutcome::Abort(error);
                }
            }
        }
        self.host.match_no_selected_arm(&self.diagnostic_site(span))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn dispatch_anon_struct_type(
        &mut self,
        fields: &rue_rir::RirAnonStructFieldsRange,
        methods: &rue_rir::RirAnonStructMethodsRange,
        anchor: &rue_rir::RirStructuralAnchor,
        thread_bound: &bool,
        unchecked_transfer_reason: &Option<SymbolHandle>,
        binding: &Option<SymbolHandle>,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        if *thread_bound || unchecked_transfer_reason.is_some() {
            host_value!(
                self.host
                    .require_transfer_marker_preview(&self.diagnostic_site(span))
            );
        }
        let field_decls = self.program_rir().anon_struct_fields(fields).to_vec();

        // Comptime `let` locals in scope participate in field-type
        // resolution (`let Inner = Mk(T); struct { x: Inner }`,
        // RUE-575), alongside the enclosing parameters.
        let (local_type_subst, local_value_subst) = env.substs_with_locals();

        // `Self` denotes the enclosing struct type wherever a type is
        // expected (spec 6.4:18). The anonymous nominal's identity is
        // its producer and structural anchor, both settled before any
        // field type resolves, so the binding is issued up front and
        // `next: ptr mut Self` resolves through the same substitution
        // that carries `comptime T: type` (RUE-2223), as do composite
        // method signature types such as `borrow s: [Self]`
        // (RUE-2579). A named struct binds `Self` in its declaration
        // signature instead.
        let self_identity = env.canonical_identity.as_ref().map(|producer| {
            self.host.issue_anonymous_identity(
                &self.program_key(),
                ComptimeAnonymousKind::Struct,
                producer,
                anchor,
            )
        });
        if let (Some(identity), Some(binding)) = (&self_identity, binding) {
            let binding = self.name_from_rir((*binding).into());
            self.host.record_anonymous_binding(identity, &binding, span);
        }
        let self_name = self_identity.as_ref().and_then(|_| {
            let program = self.program_key();
            let roots = self.anon_struct_type_syntax_roots(
                &program,
                field_decls.iter().map(|(_, type_sym)| *type_sym),
                methods,
            );
            self.self_type_name(&program, roots)
        });
        let mut declared_type_subst = Cow::Borrowed(&local_type_subst);
        let mut self_ty = None;
        if let Some(name) = self_name {
            let identity = self_identity
                .as_ref()
                .expect("a `Self` name is only sought once an identity is issued");
            if let Some(ty) = host_value!(self.host.anonymous_nominal_self_type(identity)) {
                declared_type_subst.to_mut().insert(name, ty.clone());
                self_ty = Some(ty);
            }
        }

        let mut struct_fields = Vec::with_capacity(field_decls.len());
        for (name_sym, type_sym) in field_decls {
            let field_name = self.name_from_rir(name_sym.into());
            // Field types resolve through both the type substitution
            // (`comptime T: type`) and the value substitution
            // (`comptime N: i32`, so an `[i32; N]` field gets a concrete
            // length at each specialization; RUE-16).
            let field_ty = outcome_value!(self.evaluate_comptime_type_syntax(
                &self.program_key(),
                type_sym,
                env,
                declared_type_subst.as_ref(),
                &local_value_subst,
                span,
            ));
            struct_fields.push(ComptimeField {
                name: field_name,
                ty: field_ty,
            });
        }

        // Decode method signatures in the canonical engine. The host
        // receives only resolved semantic descriptors below.
        let method_sigs = outcome_value!(self.decode_anon_method_descriptors_with_env(
            &self.program_key(),
            methods,
            env,
            declared_type_subst.as_ref(),
            &local_value_subst,
        ));

        let Some(identity) = self_identity else {
            return ComptimeOutcome::RuntimeDependent;
        };
        for field in &struct_fields {
            host_value!(self.host.reject_unstorable_member(
                &field.ty,
                "a struct field",
                &self.diagnostic_site(span),
            ));
        }
        // Only `Self` can name the struct before its fields resolve,
        // so only a struct that binds it can contain itself.
        if let Some(self_ty) = &self_ty {
            host_value!(self.host.reject_recursive_anonymous_struct(
                self_ty,
                &struct_fields,
                &self.diagnostic_site(span),
            ));
        }
        let (struct_ty, _is_new) = host_value!(self.host.find_or_create_anon_struct(
            identity,
            &struct_fields,
            &method_sigs,
            *thread_bound,
            unchecked_transfer_reason.map(|reason| self.name_from_rir(reason.into())),
            &local_type_subst,
            &local_value_subst,
        ));

        // Method body registration is an ordinary analysis concern.
        // The generic comptime host receives only structural method
        // descriptors and never a child-RIR token.
        ComptimeOutcome::Known(H::Value::type_value(struct_ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_anon_enum_type(
        &mut self,
        variants: &rue_rir::RirAnonEnumVariantsRange,
        payloads: &rue_rir::RirAnonEnumPayloadsRange,
        anchor: &rue_rir::RirStructuralAnchor,
        binding: &Option<SymbolHandle>,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let variant_syms = self.program_rir().anon_enum_variants(variants).to_vec();
        let payload_symbols: Vec<Vec<rue_rir::RirTypeSyntaxRef>> = self
            .program_rir()
            .anon_enum_payloads(payloads, variants)
            .map(|payload| payload.to_vec())
            .collect();

        // Decode the self-describing payload region into per-variant
        // type-symbol lists (parallel to `variant_syms`), then resolve
        // each payload type through the substitutions.
        // Comptime `let` locals participate in payload-type
        // resolution, matching the struct arm (RUE-575).
        let (enum_type_subst, enum_value_subst) = env.substs_with_locals();

        let mut variant_names: Vec<String> = Vec::with_capacity(variant_syms.len());
        let mut variant_payloads: Vec<Vec<H::Type>> = Vec::with_capacity(variant_syms.len());
        for (&vsym, symbols) in variant_syms.iter().zip(payload_symbols) {
            variant_names.push(self.host.display_name(&self.name_from_rir(vsym.into())));
            let mut tys: Vec<H::Type> = Vec::with_capacity(symbols.len());
            for ty_sym in symbols {
                let ty = outcome_value!(self.evaluate_comptime_type_syntax(
                    &self.program_key(),
                    ty_sym,
                    env,
                    &enum_type_subst,
                    &enum_value_subst,
                    span,
                ));
                tys.push(ty);
            }
            variant_payloads.push(tys);
        }

        let Some(producer) = env.canonical_identity.clone() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let identity = self.host.issue_anonymous_identity(
            &self.program_key(),
            ComptimeAnonymousKind::Enum,
            &producer,
            anchor,
        );
        if let Some(binding) = binding {
            let binding = self.name_from_rir((*binding).into());
            self.host
                .record_anonymous_binding(&identity, &binding, span);
        }
        for ty in variant_payloads.iter().flatten() {
            host_value!(self.host.reject_unstorable_member(
                ty,
                "an enum payload",
                &self.diagnostic_site(span),
            ));
        }
        let enum_ty = host_value!(self.host.find_or_create_anon_enum(
            identity,
            &variant_names,
            &variant_payloads,
            &enum_type_subst,
            &enum_value_subst,
        ));
        ComptimeOutcome::Known(H::Value::type_value(enum_ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_type_const(
        &mut self,
        type_name: &rue_rir::RirTypeSyntaxRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let type_name = *type_name;
        // Type parameters in scope substitute first.
        if let Some(type_symbol) = self
            .host
            .rir_type_named_symbol(&self.program_key(), type_name)
        {
            // A runtime local shadows every outer type substitution
            // and global type name. Only a local carrying a type value
            // is eligible for comptime use here.
            if let Some(local) = env.locals.get(&type_symbol) {
                if let Some(ty) = local.as_type() {
                    return ComptimeOutcome::Known(H::Value::type_value(ty));
                }
                return ComptimeOutcome::RuntimeDependent;
            }
            // A block-local module is a path root, never a type.
            if env.local_modules.contains_key(&type_symbol) {
                return ComptimeOutcome::RuntimeDependent;
            }
            if let Some(binding) = env
                .local_binding_membership
                .as_ref()
                .and_then(|membership| membership(&type_symbol))
            {
                return match binding {
                    ComptimeLocalBinding::Type(ty) => {
                        ComptimeOutcome::Known(H::Value::type_value(ty))
                    }
                    ComptimeLocalBinding::Runtime => ComptimeOutcome::RuntimeDependent,
                };
            }
            if let Some(ty) = env.type_subst.get(&type_symbol) {
                // A module-typed substitution is a `let`-bound module:
                // a path root, never a type value (RUE-2426).
                if self.host.type_is_module(ty) {
                    return ComptimeOutcome::RuntimeDependent;
                }
                return ComptimeOutcome::Known(H::Value::type_value(ty.clone()));
            }
            // A named type (primitive / struct / enum) resolves directly.
            if let Some(ty) = host_value!(self.host.resolve_named_type_value(
                &self.program_key(),
                type_symbol,
                span,
            )) {
                return ComptimeOutcome::Known(H::Value::type_value(ty));
            }
        }
        // A *composite* or *unit* type value — `[i32; 2]`, `()`,
        // `ptr const T` — is an equally-valid type argument (Appendix A
        // treats them as unambiguous type spellings; RUE-565). Its
        // TypeConst carries the composite spelling as the interned
        // `type_name`, so decode it through the full comptime type
        // resolver under the current substitutions (an inner element /
        // pointee naming an enclosing `comptime T` still resolves). An
        // unresolvable spelling stays non-evaluable (`None`).
        let ty = outcome_value!(self.evaluate_comptime_type_syntax(
            &self.program_key(),
            type_name,
            env,
            &env.type_subst,
            &env.value_subst,
            span,
        ));
        ComptimeOutcome::Known(H::Value::type_value(ty))
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_array_repeat(
        &mut self,
        inst_ref: InstRef,
        value: &InstRef,
        count: &rue_rir::RepeatCount,
        span: Span,
        declared: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        // Declared or hinted exactly as an array literal is.
        let declared = self.literal_context(inst_ref, declared, env);
        let enclosing = env.expected_result.clone();
        if declared.is_some() {
            env.expected_result = declared.clone();
        }
        let hinted = declared.is_none() && enclosing.is_some();
        let outcome = self.eval_array_repeat(inst_ref, *value, count.clone(), hinted, span, env);
        env.expected_result = enclosing;
        outcome
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_var_ref(
        &mut self,
        name: &SymbolHandle,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let name = self.name_from_rir((*name).into());
        // 1. `let` bindings inside the comptime expression
        if let Some(v) = env.locals.get(&name) {
            // A host may bind a comptime parameter as a local too;
            // reading one is still reading the parameter. A `let`
            // or pattern binding of the same name is a local.
            if !env.value_subst.contains_key(&name) || env.bound_locals.contains(&name) {
                self.local_reads += 1;
            }
            return ComptimeOutcome::Known(v.clone());
        }
        // A `let`-bound module is a path root, not a compile-time
        // value (10.4:6): it cannot escape as one (RUE-2445).
        if env.local_modules.contains_key(&name) {
            return ComptimeOutcome::RuntimeDependent;
        }
        if let Some(binding) = env
            .local_binding_membership
            .as_ref()
            .and_then(|membership| membership(&name))
        {
            return match binding {
                ComptimeLocalBinding::Type(ty) => ComptimeOutcome::Known(H::Value::type_value(ty)),
                ComptimeLocalBinding::Runtime => ComptimeOutcome::RuntimeDependent,
            };
        }
        // 2. Runtime locals shadow comptime parameters and file-level
        //    constants: a reference that resolves to one is not
        //    compile-time evaluable (spec 4.14:6).
        if env.is_runtime_local_name(&name) {
            return ComptimeOutcome::RuntimeDependent;
        }
        // 3. Comptime type parameters in scope. A module-typed
        //    substitution is a `let`-bound module, which is a path
        //    root and not a compile-time value (RUE-2426; a module is
        //    not a runtime value either, 10.4:6).
        if let Some(ty) = env.type_subst.get(&name) {
            if self.host.type_is_module(ty) {
                return ComptimeOutcome::RuntimeDependent;
            }
            return ComptimeOutcome::Known(H::Value::type_value(ty.clone()));
        }
        // 4. Comptime value parameters in scope
        if let Some(v) = env.value_subst.get(&name) {
            return ComptimeOutcome::Known(v.clone());
        }
        // 5. Runtime parameters shadow file-level constants and type
        //    names. A comptime parameter with a concrete value was
        //    already handled by the substitution maps above.
        if env.runtime_binding_names.contains(&name) {
            return ComptimeOutcome::RuntimeDependent;
        }
        // 6. File-level constants and named types are one atomic
        //    semantic lookup. The host owns direct dependency
        //    observation and visibility so durable adapters cannot
        //    split those effects across side channels.
        let program = self.program_key();
        let file = self.host.file_for_program_span(&program, &span);
        match host_value!(self.host.resolve_comptime_named_value(file, name, span)) {
            ComptimeNamedValueResolution::Known(value) => ComptimeOutcome::Known(value),
            ComptimeNamedValueResolution::RuntimeDependent
            | ComptimeNamedValueResolution::Missing => ComptimeOutcome::RuntimeDependent,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_field_get(
        &mut self,
        inst_ref: InstRef,
        base: &InstRef,
        field: &SymbolHandle,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        if let Some(value) = env.const_module_members.get(&inst_ref) {
            return ComptimeOutcome::Known(value.clone());
        }
        if let Some(path) = self.decode_module_path(inst_ref, env) {
            if let Some(value) = host_value!(self.host.resolve_comptime_type_path(
                path.file,
                path.root_module.as_ref(),
                &path.segments,
                span
            )) {
                return ComptimeOutcome::Known(value);
            }
        }
        let field = self.name_from_rir((*field).into());
        let site = self.semantic_site(inst_ref, ComptimeSiteKind::Member, span);
        if !host_value!(self.host.admit_comptime_member(field.clone(), &site)) {
            return ComptimeOutcome::RuntimeDependent;
        }
        let base = outcome_value!(self.eval(*base, env));
        self.host.resolve_comptime_member(base, field, &site, span)
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_checked(
        &mut self,
        expr: &InstRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        if !self.host.allow_checked_comptime() {
            return ComptimeOutcome::RuntimeDependent;
        }
        match self.eval(*expr, env) {
            ComptimeOutcome::Known(value) => self.host.finish_checked(value, span),
            other => other,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_intrinsic(
        &mut self,
        inst_ref: InstRef,
        name: &SymbolHandle,
        args: &rue_rir::RirCallArgsRange,
        span: Span,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let name = self.name_from_rir((*name).into());
        let decoded = match self.decode_expression_intrinsic(name, args) {
            Ok(decoded) => decoded,
            Err(display_name) => {
                return self.host.reject_comptime_expression(
                    ComptimeSemanticRejection::UnsupportedIntrinsic(display_name),
                    &self.diagnostic_site(span),
                );
            }
        };
        let site = self.semantic_site(inst_ref, decoded.site_kind, span);
        self.host
            .resolve_comptime_expression_intrinsic(decoded.request, &site)
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_enum_variant(
        &mut self,
        inst_ref: InstRef,
        module: &Option<InstRef>,
        type_name: &SymbolHandle,
        variant: &SymbolHandle,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let site = self.semantic_site(inst_ref, ComptimeSiteKind::EnumVariant, span);
        let type_name = self.name_from_rir((*type_name).into());
        let variant = self.name_from_rir((*variant).into());
        if !host_value!(self.host.admit_comptime_enum_variant(
            type_name.clone(),
            variant.clone(),
            module.is_some(),
            &site,
        )) {
            return ComptimeOutcome::RuntimeDependent;
        }
        let module = match module {
            Some(module) => Some(outcome_value!(self.eval(*module, env))),
            None => None,
        };
        self.host
            .resolve_comptime_enum_variant(module, type_name, variant, &site, span)
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_type_intrinsic(
        &mut self,
        name: &SymbolHandle,
        type_arg: &rue_rir::RirTypeSyntaxRef,
        span: Span,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let (name, type_arg) = (*name, *type_arg);
        let gate_name = self.name_from_rir(name.into());
        let gate = self.host.display_name(&gate_name);
        let Some(intrinsic) = ComptimeTypeIntrinsic::from_name(&gate) else {
            return self.host.reject_comptime_expression(
                ComptimeSemanticRejection::UnsupportedIntrinsic(gate),
                &self.diagnostic_site(span),
            );
        };
        // Both well-formedness gates reduce to unit at comptime:
        // `@require_droppable` (instantiation-time, rejects `linear`) and
        // `@require_trivially_droppable` (read-time, rejects drop glue —
        // RUE-651). Any other type intrinsic (`@size_of`/`@align_of`) is
        // not comptime-foldable here.
        // Resolve the element type through the enclosing comptime
        // substitutions (`T -> Inner` for `ArrayBuf(Inner)`); a
        // still-unresolved type parameter makes the gate non-evaluable
        // (it will be re-checked at a concrete instantiation).
        let intrinsic_ty = outcome_value!(self.evaluate_comptime_type_syntax(
            &self.program_key(),
            type_arg,
            env,
            &env.type_subst,
            &env.value_subst,
            span,
        ));
        match host_value!(self.host.resolve_comptime_type_intrinsic(
            intrinsic,
            intrinsic_ty,
            &self.diagnostic_site(span),
        )) {
            Some(value) => ComptimeOutcome::Known(value),
            None => ComptimeOutcome::RuntimeDependent,
        }
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_method_call(
        &mut self,
        inst_ref: InstRef,
        receiver: &InstRef,
        method: &SymbolHandle,
        args: &rue_rir::RirCallArgsRange,
        span: Span,
        declared: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let receiver = *receiver;
        let method = self.name_from_rir((*method).into());
        let declared = self.literal_context(inst_ref, declared, env);
        self.evaluate_method_call(inst_ref, receiver, method, args, declared, env, span)
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn dispatch_struct_init(
        &mut self,
        inst_ref: InstRef,
        fields: &rue_rir::RirFieldInitsRange,
        module: &Option<InstRef>,
        ctor_head: &Option<InstRef>,
        type_name: &SymbolHandle,
        span: Span,
        declared: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let (ctor_head, module) = (*ctor_head, *module);
        let site = self.diagnostic_site(span);
        let field_inits: Vec<_> = self
            .program_rir()
            .field_inits(fields)
            .iter()
            .map(|field| (field.0, field.1))
            .collect();
        // The struct's type names each field's slot, so it resolves
        // before the fields reduce against those slots.
        // An inline type-constructor head, `Wrap(u8) { ... }`, names
        // the struct by its reduction rather than by `type_name`,
        // which is only the constructor's name (spec 4.14:23).
        // A module-qualified constructor head (`lib.Wrap(u8) { .. }`)
        // carries its module in the head call (RUE-2434). A qualified
        // name (`lib.S { .. }`) reduces its module base first, and the
        // host resolves the member as a body's literal does (RUE-2440).
        let ty = if let Some(head) = ctor_head {
            let head = outcome_value!(self.eval(head, env));
            let Some(ty) = head.as_type() else {
                return ComptimeOutcome::RuntimeDependent;
            };
            Some(ty)
        } else if let Some(module) = module {
            // The module base is reached as a method call's receiver
            // is: evaluated to a module value by a durable host, or
            // decoded as a module path by the ordinary body host.
            let type_name = self.name_from_rir((*type_name).into());
            match self.host.comptime_method_receiver_policy() {
                ComptimeMethodReceiverPolicy::EvaluateReceiver => {
                    let module = outcome_value!(self.eval(module, env));
                    host_value!(
                        self.host
                            .resolve_comptime_module_struct_type(module, type_name, &site)
                    )
                }
                ComptimeMethodReceiverPolicy::SyntacticModulePath => {
                    let Some(path) = self.decode_module_path(module, env) else {
                        return ComptimeOutcome::RuntimeDependent;
                    };
                    host_value!(self.host.resolve_comptime_module_path_struct_type(
                        path.file,
                        path.root_module.as_ref(),
                        &path.segments,
                        type_name,
                        &site,
                    ))
                }
            }
        } else {
            let type_name = self.name_from_rir((*type_name).into());
            host_value!(self.host.resolve_comptime_struct_type(
                &self.program_key(),
                type_name,
                span,
            ))
        };
        let field_inits: Vec<_> = field_inits
            .into_iter()
            .map(|(name, field)| (self.name_from_rir(name.into()), field))
            .collect();
        let mut order = ComptimeChildOrder::default();
        if let Some(ty) = ty.as_ref() {
            let names: Vec<_> = field_inits.iter().map(|(name, _)| name.clone()).collect();
            let declared = self.literal_context(inst_ref, declared, env);
            outcome_value!(self.admit_literal_shape(
                ty,
                ComptimeLiteralShape::Struct { fields: &names },
                declared.as_ref(),
                span,
                &mut order,
            ));
        }
        let mut values = Vec::with_capacity(field_inits.len());
        for (name, field) in field_inits {
            let slot =
                host_value!(self.child_slot_type(ty.as_ref(), ComptimeChildSlot::Field(&name)));
            let outcome = self.eval_in_slot(field, slot, env);
            if let Some(value) = outcome_value!(self.order_child(outcome, &mut order)) {
                values.push((name, value));
            }
        }
        let values = outcome_value!(order.finish(values));
        let Some(ty) = ty else {
            return ComptimeOutcome::RuntimeDependent;
        };
        self.host.resolve_comptime_struct(ty, values, &site)
    }

    /// One arm of [`Self::eval_dispatch`], given the instruction's decoded
    /// operands. Kept out of line so the dispatcher's frame stays small at
    /// every level of nesting (RUE-2387).
    #[inline(never)]
    fn dispatch_array_init(
        &mut self,
        inst_ref: InstRef,
        elements: &rue_rir::RirArrayElemsRange,
        span: Span,
        declared: Option<H::Type>,
        env: &mut ComptimeEnv<'_, H::Value, H::Type, H::Name, H::File, H::CanonicalIdentity>,
    ) -> ComptimeOutcome<H::Value, H::Failure> {
        let site = self.diagnostic_site(span);
        let array_elements = self.program_rir().array_elements(elements).to_vec();
        // An array literal is checked against a type only where its
        // position declares one (RUE-2407). Elsewhere, as an index
        // base, a method receiver, an operand or an unannotated `let`
        // initializer, an enclosing expected result is only a hint:
        // the literal reduces at it when it fits, and is
        // runtime-dependent rather than in error when it does not.
        // With neither, its type comes from its elements.
        let declared = self.literal_context(inst_ref, declared, env);
        let enclosing = env.expected_result.clone();
        let hinted = declared.is_none() && enclosing.is_some();
        if declared.is_some() {
            env.expected_result = declared.clone();
        }
        let reduced = self.eval_array_literal(
            inst_ref,
            &array_elements,
            declared.as_ref(),
            hinted,
            span,
            env,
        );
        env.expected_result = enclosing;
        let (ty, values) = outcome_value!(reduced);
        let Some(ty) = ty else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let outcome = self.host.resolve_comptime_array(ty, values, &site);
        if hinted && let ComptimeOutcome::HostFailure(_) = outcome {
            return ComptimeOutcome::RuntimeDependent;
        }
        outcome
    }
}
