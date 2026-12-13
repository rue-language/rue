//! Compile-time expression evaluation (the comptime const evaluator).
//!
//! This module hosts the single evaluation engine behind:
//!
//! - `comptime { ... }` block expressions (spec 4.14)
//! - comptime argument validation and value capture for `comptime` parameters
//! - opportunistic constant evaluation (array bounds checks, comptime type
//!   construction for functions returning `type`)
//!
//! # Typed evaluation
//!
//! Values are carried as [`ConstValue::Integer`] backed by `i128`, which
//! covers the full range of every Rue integer type (including u64 values
//! above `i64::MAX`, RUE-70, and negative signed results, RUE-71).
//!
//! When the evaluator runs inside a function being analyzed, it has access to
//! the Hindley-Milner `resolved_types` map and performs arithmetic *at the
//! operand type*, exactly mirroring runtime semantics (spec 8.1):
//!
//! - Add/Sub/Mul/Neg/Div/Mod results that overflow the operand type are a
//!   hard error (`Err`), because the same operation would panic at runtime
//!   (RUE-68). Division/remainder by zero likewise.
//! - Shifts mask the shift amount modulo the bit width and truncate the
//!   result to the operand width (spec 4.3a:10, matching the RUE-29 runtime
//!   semantics), so any constant shift folds (RUE-69).
//! - `~` (BitNot) truncates to the operand width (`~0` as u8 is 255).
//!
//! When no resolved types are available (evaluating a comptime function body
//! before specialization), arithmetic falls back to checked `i64` semantics:
//! results outside the `i64` range make the expression non-evaluable
//! (`Ok(None)`) rather than an error. A file-level const initializer supplies
//! operand types up front (`infer_const_init_types` builds a `resolved_types`
//! map from the declared const type), so it takes the typed path and gets the
//! same operand-type overflow checks as a `comptime { }` block (RUE-230).
//!
//! # Outcome encoding
//!
//! The engine's `eval_const_expr` returns `CompileResult<Option<ConstValue>>`:
//!
//! - `Ok(Some(v))` — fully evaluated.
//! - `Ok(None)` — not compile-time evaluable (runtime variables, calls, ...).
//!   The `comptime` block handler reports this as E1200.
//! - `Err(e)` — the expression *is* constant but would panic at runtime
//!   (overflow at the operand type, division by zero). Inside a `comptime`
//!   block this is a compile error (spec 4.14:4); opportunistic callers
//!   (`try_evaluate_const` and friends) convert it to `None` and
//!   defer to the runtime check.

use ahash::{AHashMap, AHashSet};
use std::{sync::Arc, time::Instant};

use lasso::Spur;
use rue_error::{CompileError, CompileResult, ElementGateShape, ErrorKind};
use rue_rir::{InstData, InstRef};
use rue_span::{FileId, Span};

use super::aggregate_resolution::decode_module_spine;
use super::analysis::LocalModuleScope;
use super::comptime::{
    COMPTIME_MATCH_NO_SELECTED_ARM, ComptimeAnonymousKind, ComptimeArgMode,
    ComptimeArrayLengthBinding, ComptimeCallAdmission, ComptimeCallArgument, ComptimeCallKey,
    ComptimeCallPreparation, ComptimeCallProtocol, ComptimeDiagnosticSite, ComptimeDomain,
    ComptimeEngine, ComptimeEnv as GenericComptimeEnv, ComptimeFile, ComptimeFrame, ComptimeHost,
    ComptimeHostError, ComptimeHostResult, ComptimeIdentity, ComptimeInterrupts,
    ComptimeLiteralShape, ComptimeMethodDescriptor, ComptimeName, ComptimeNamedValueResolution,
    ComptimeOutcome, ComptimeProgramFacts, ComptimeRejections, ComptimeSelection,
    ComptimeSemanticRejection, ComptimeStructuredTypeResolution, ComptimeStructuredTypes,
    ComptimeTrap, ComptimeType, ComptimeTypeAlgebra, ComptimeValue, ComptimeValueAlgebra,
    comptime_arithmetic_overflow_reason, comptime_untyped_integer_result,
};
use super::context::{
    AnalysisContext, CheckedConstIndexCandidate, ConstAggregate, ConstAggregateKind, ConstValue,
    comptime_aggregate, register_comptime_aggregate,
};
use super::info::FunctionCallInfo;
use super::ordinary_engine::{OrdinaryBodyAnalysisHost, OrdinaryBodyEngine};

impl ComptimeName for Spur {}
impl ComptimeFile for FileId {}
impl ComptimeIdentity for super::anon_structs::IssuedStableProducerId {}
impl ComptimeIdentity for super::anon_structs::IssuedAnonymousNominalKey {}

pub(crate) type ComptimeEnv<'a> = GenericComptimeEnv<
    'a,
    ConstValue,
    Type,
    Spur,
    FileId,
    super::anon_structs::IssuedStableProducerId,
>;

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct CheckedConstIndexTestStats {
    pub evaluations: u64,
    pub hits: u64,
    pub canceled_hits: u64,
    pub candidate_hits: u64,
    pub candidate_rejections: u64,
    pub candidate_comparisons: u64,
    pub comparison_nodes: u64,
}

#[cfg(test)]
thread_local! {
    static CANCEL_ON_CHECKED_CONST_INDEX_HIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static CHECKED_CONST_INDEX_HIT_REACHED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(crate) fn with_cancellation_on_checked_const_index_hit<R>(action: impl FnOnce() -> R) -> R {
    CANCEL_ON_CHECKED_CONST_INDEX_HIT.with(|armed| {
        let previous = armed.replace(true);
        CHECKED_CONST_INDEX_HIT_REACHED.with(|reached| reached.set(false));
        let result = action();
        armed.set(previous);
        CHECKED_CONST_INDEX_HIT_REACHED.with(|reached| reached.set(false));
        result
    })
}

#[cfg(test)]
pub(crate) fn checked_const_index_hit_requests_cancellation() -> bool {
    CANCEL_ON_CHECKED_CONST_INDEX_HIT.with(std::cell::Cell::get)
        && CHECKED_CONST_INDEX_HIT_REACHED.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    static CHECKED_CONST_INDEX_TEST_STATS: std::cell::Cell<CheckedConstIndexTestStats> =
        const { std::cell::Cell::new(CheckedConstIndexTestStats {
            evaluations: 0,
            hits: 0,
            canceled_hits: 0,
            candidate_hits: 0,
            candidate_rejections: 0,
            candidate_comparisons: 0,
            comparison_nodes: 0,
        }) };
}

#[cfg(test)]
pub(crate) fn reset_checked_const_index_test_stats() {
    CHECKED_CONST_INDEX_TEST_STATS.with(|stats| stats.set(CheckedConstIndexTestStats::default()));
}

#[cfg(test)]
pub(crate) fn checked_const_index_test_stats() -> CheckedConstIndexTestStats {
    CHECKED_CONST_INDEX_TEST_STATS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn update_checked_const_index_test_stats(update: impl FnOnce(&mut CheckedConstIndexTestStats)) {
    CHECKED_CONST_INDEX_TEST_STATS.with(|stats| {
        let mut current = stats.get();
        update(&mut current);
        stats.set(current);
    });
}

/// Incremental ordinary-body binding state. It is intentionally not Clone:
/// each admitted call owns one source-order binding transaction, and the
/// engine must not replay already validated arguments.
pub struct OrdinaryComptimeCallBinding {
    function: FunctionCallInfo,
    span: Span,
    parameter_names: Vec<Spur>,
    parameter_types: Vec<Type>,
    parameter_is_type: Vec<bool>,
    arguments: Vec<ConstValue>,
}

/// Completed ordinary binding kept opaque until call preparation. The maps
/// remain an ordinary-body detail; the AIR engine never reconstructs them.
pub struct OrdinaryComptimeBoundCall {
    pub(crate) callee_types: AHashMap<Spur, Type>,
    pub(crate) callee_values: AHashMap<Spur, ConstValue>,
}

fn push_ordinary_comptime_call_argument(
    binding: &mut OrdinaryComptimeCallBinding,
    value: ConstValue,
) -> bool {
    binding.arguments.push(value);
    true
}

fn finish_ordinary_comptime_call_binding(
    binding: OrdinaryComptimeCallBinding,
) -> Option<OrdinaryComptimeBoundCall> {
    let (callee_types, callee_values) = ordinary_comptime_call_substitutions(&binding)?;
    Some(OrdinaryComptimeBoundCall {
        callee_types,
        callee_values,
    })
}

/// Split the arguments bound so far into the callee's type and value
/// substitutions. `None` rejects a type parameter bound to a non-type value.
fn ordinary_comptime_call_substitutions(
    binding: &OrdinaryComptimeCallBinding,
) -> Option<(AHashMap<Spur, Type>, AHashMap<Spur, ConstValue>)> {
    let mut callee_types = AHashMap::new();
    let mut callee_values = AHashMap::new();
    for (index, value) in binding.arguments.iter().enumerate() {
        let is_comptime_type = binding
            .parameter_is_type
            .get(index)
            .copied()
            .unwrap_or(matches!(value, ConstValue::Type(_)));
        let parameter_name = binding.parameter_names.get(index).copied()?;
        match (is_comptime_type, value) {
            (true, ConstValue::Type(ty)) => {
                callee_types.insert(parameter_name, *ty);
            }
            // Ordinary body semantics deliberately ignore direct-unit
            // provenance: computed Unit remains a valid body type argument.
            (true, ConstValue::Unit) => {
                callee_types.insert(parameter_name, Type::UNIT);
            }
            (true, _) => return None,
            (false, value) => {
                callee_values.insert(parameter_name, value.clone());
            }
        }
    }
    Some((callee_types, callee_values))
}

impl super::comptime::ComptimeValue for ConstValue {
    type Type = Type;
    fn integer(value: i128) -> Self {
        Self::Integer(value)
    }
    fn boolean(value: bool) -> Self {
        Self::Bool(value)
    }
    fn unit() -> Self {
        Self::Unit
    }
    fn type_value(value: Type) -> Self {
        Self::Type(value)
    }
    fn as_integer(&self) -> Option<i128> {
        self.as_int_value()
    }
    fn as_boolean(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }
    fn as_type(&self) -> Option<Type> {
        match self {
            Self::Type(value) => Some(*value),
            _ => None,
        }
    }
    /// A module a call reduced to (RUE-2420) roots paths when a block-local
    /// `let` binds it, as `let m = @import(..)` does.
    fn as_module_root(&self) -> Option<Type> {
        match self {
            Self::Module(module) => Some(Type::new_module(*module)),
            _ => None,
        }
    }
    /// The element type an array literal takes from this value when no
    /// expected or resolved type names one. The result is interned as an
    /// array child, so it must be a type the pool can hold there: an untyped
    /// float literal takes the `f64` default of ADR-0065 §3 (as an untyped
    /// integer takes `i64`), and a type or function value, whose
    /// `comptime_type` the pool rejects as a structural child, has no array
    /// element type (RUE-2348).
    fn value_type(&self) -> Option<Type> {
        match self {
            ConstValue::Integer(_) => Some(self.get_type()),
            ConstValue::Bool(_) => Some(Type::BOOL),
            ConstValue::Float(_) => Some(Type::F64),
            ConstValue::Aggregate(aggregate) => Some(aggregate.ty),
            ConstValue::Unit => Some(Type::UNIT),
            ConstValue::Type(_)
            | ConstValue::Function(_)
            | ConstValue::String(_)
            | ConstValue::Module(_) => None,
        }
    }
    fn aggregate_struct(ty: Type, fields: Vec<Self>) -> Option<Self> {
        register_comptime_aggregate(ConstAggregate {
            ty,
            kind: ConstAggregateKind::Struct(fields.into()),
        })
    }
    fn aggregate_array(ty: Type, elements: Vec<Self>) -> Option<Self> {
        register_comptime_aggregate(ConstAggregate {
            ty,
            kind: ConstAggregateKind::Array(elements.into()),
        })
    }
    fn aggregate_enum(ty: Type, variant: u32, payload: Vec<Self>) -> Option<Self> {
        register_comptime_aggregate(ConstAggregate {
            ty,
            kind: ConstAggregateKind::Enum {
                variant,
                payload: payload.into(),
            },
        })
    }
    fn aggregate_enum_payload(&self) -> Option<(u32, Vec<Self>)> {
        let aggregate = comptime_aggregate(self.clone())?;
        let ConstAggregateKind::Enum { variant, payload } = &aggregate.kind else {
            return None;
        };
        Some((*variant, payload.to_vec()))
    }
    fn aggregate_array_element(&self, index: usize) -> Option<Self> {
        let aggregate = comptime_aggregate(self.clone())?;
        let ConstAggregateKind::Array(values) = &aggregate.kind else {
            return None;
        };
        values.get(index).cloned()
    }
}

impl ComptimeType for Type {}

pub(super) fn validate_comptime_value_for_type_impl(
    interner: &lasso::ThreadedRodeo,
    function_name: Spur,
    param_name: Spur,
    value: ConstValue,
    expected: Type,
    span: Span,
    friendly_type_display: impl Fn(Type) -> String,
    string_type: Option<Type>,
    is_string_type: impl Fn(Type) -> bool,
) -> CompileResult<()> {
    if matches!(value, ConstValue::Function(_)) {
        return Err(CompileError::new(
            ErrorKind::ComptimeEvaluationFailed {
                reason: format!(
                    "callable alias passed to compile-time parameter '{}' of '{}'; callable aliases cannot be passed as arguments",
                    interner.resolve(&param_name),
                    interner.resolve(&function_name)
                ),
            },
            span,
        ));
    }
    if let ConstValue::Integer(integer) = value
        && expected.is_integer()
    {
        if expected
            .integer_semantics()
            .is_some_and(|integer_type| integer_type.fits_i128(integer))
        {
            return Ok(());
        }
        return Err(CompileError::new(
            ErrorKind::ComptimeEvaluationFailed {
                reason: format!(
                    "compile-time argument '{}' for '{}' has value {} outside the range of {}",
                    interner.resolve(&param_name),
                    interner.resolve(&function_name),
                    integer,
                    friendly_type_display(expected)
                ),
            },
            span,
        ));
    }
    // Float literals carry their exact decimal spelling as a comptime value
    // until the call's contextual type selects f32 or f64. Keep that
    // established literal-typing rule at this shared validation boundary;
    // rejecting the `comptime_float` marker here would make ordinary and
    // comptime-block calls disagree.
    if matches!(value, ConstValue::Float(_)) && expected.is_float() {
        return Ok(());
    }
    if matches!(value, ConstValue::String(_)) && is_string_type(expected) {
        return Ok(());
    }
    let found = match value {
        ConstValue::String(_) => string_type.unwrap_or(Type::ERROR),
        _ => value.get_type(),
    };
    if found != expected {
        return Err(CompileError::new(
            ErrorKind::TypeMismatch {
                expected: friendly_type_display(expected),
                found: friendly_type_display(found),
            },
            span,
        )
        .with_help(format!(
            "compile-time argument '{}' must match its declared type in '{}'",
            interner.resolve(&param_name),
            interner.resolve(&function_name)
        )));
    }
    Ok(())
}
use super::{DeferredRequirement, DeferredRequirementKind};
use crate::integer_semantics::CheckedIntegerResult;
use crate::types::{ArrayLen, StructField, Type, TypeKind};

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

impl<'a>
    GenericComptimeEnv<
        'a,
        ConstValue,
        Type,
        Spur,
        FileId,
        super::anon_structs::IssuedStableProducerId,
    >
{
    /// The environment for expressions inside the function currently being
    /// analyzed: comptime parameters in scope plus HM-resolved types.
    pub(crate) fn for_analysis(ctx: &'a AnalysisContext) -> Self {
        Self {
            canonical_identity: Some(ctx.canonical_producer.clone()),
            // A parameter that rebinds a type parameter's name reads as that
            // parameter: a comptime value from `value_subst`, a runtime one
            // through `runtime_binding_names`.
            type_subst: ctx.value_visible_comptime_type_vars(),
            value_subst: ctx.comptime_value_vars.clone(),
            resolved_types: Some(ctx.resolved_types),
            // Borrow the caller's live locals instead of snapshotting their
            // names. `for_analysis` sits on per-expression probe paths (every
            // array index, every borrow operand, every `comptime` block), so a
            // fresh O(locals) set allocation and hash per probe made a body with
            // L locals and I probe sites do O(L x I) redundant set-building.
            // The borrowed-membership hook already exists and is already used by
            // the staged entry points; `is_runtime_local_name` consults both.
            runtime_local_names: AHashSet::new(),
            runtime_local_name_membership: Some(std::sync::Arc::new({
                // Capture only the locals map, not the whole context: `&ctx`
                // is neither `Send` nor `Sync`, and an `Arc` over a closure
                // holding it trips `clippy::arc_with_non_send_sync`.
                let locals = &ctx.locals;
                move |name: &Spur| locals.contains_key(name)
            })),
            local_binding_membership: None,
            local_binding_capture: None,
            local_module_membership: Some(std::sync::Arc::new({
                let locals = &ctx.locals;
                move |name: &Spur| {
                    locals
                        .get(name)
                        .and_then(|local| local.ty.as_module())
                        .map(Type::new_module)
                }
            })),
            runtime_binding_names: ctx.params.iter().map(|param| param.name).collect(),
            locals: AHashMap::new(),
            local_modules: AHashMap::new(),
            const_module_members: AHashMap::new(),
            defining_file: Some(ctx.current_file_id),
            expected_result: None,
            declared_integer_locals: AHashMap::new(),
            declared_integer_checks: AHashMap::new(),
            declared_region_types: AHashMap::new(),
            selected_arms: AHashMap::new(),
            bound_locals: AHashSet::new(),
            literal_type: None,
        }
    }
}

/// Build the E1200 error for a constant operation that would panic at runtime.
pub(crate) fn comptime_panic_err(reason: String, span: Span) -> CompileError {
    CompileError::new(ErrorKind::ComptimeEvaluationFailed { reason }, span)
}

impl<H: OrdinaryBodyAnalysisHost> OrdinaryBodyEngine<'_, H> {
    /// Try to evaluate an RIR expression as a compile-time constant, with no
    /// substitutions or type context.
    ///
    /// Returns `Some(value)` if the expression can be fully evaluated at
    /// compile time, or `None` if evaluation requires runtime information
    /// (e.g. variable values, function calls) or would cause overflow/panic
    /// (callers using this entry point defer such cases to the runtime check).
    pub(crate) fn try_evaluate_const(&mut self, inst_ref: InstRef) -> Option<ConstValue> {
        let mut env = ComptimeEnv::new();
        self.eval_const_expr(inst_ref, &mut env).ok().flatten()
    }

    /// Like [`try_evaluate_const`], but evaluated inside the function being
    /// analyzed: comptime parameters in scope (`ctx.comptime_*_vars`) resolve
    /// to their values, and arithmetic is checked at HM-resolved types.
    ///
    /// [`try_evaluate_const`]: Self::try_evaluate_const
    pub(crate) fn try_evaluate_const_in_fn(
        &mut self,
        inst_ref: InstRef,
        ctx: &AnalysisContext,
    ) -> Option<ConstValue> {
        let mut env = ComptimeEnv::for_analysis(ctx);
        self.eval_const_expr(inst_ref, &mut env).ok().flatten()
    }

    pub(crate) fn try_evaluate_const_with_resolved_types_and_membership(
        &mut self,
        inst_ref: InstRef,
        resolved_types: &AHashMap<InstRef, Type>,
        type_subst: Option<&AHashMap<Spur, Type>>,
        value_subst: Option<&AHashMap<Spur, ConstValue>>,
        local_binding_membership: std::sync::Arc<
            dyn Fn(&Spur) -> Option<super::ComptimeLocalBinding<Type>>,
        >,
        local_binding_capture: std::sync::Arc<
            dyn Fn() -> Vec<(Spur, super::ComptimeLocalBinding<Type>)>,
        >,
        local_module_membership: std::sync::Arc<dyn Fn(&Spur) -> Option<Type>>,
        expected_result: Option<Type>,
    ) -> Option<ConstValue> {
        let empty_types = AHashMap::new();
        let empty_values = AHashMap::new();
        let mut env = ComptimeEnv::with_subst(
            type_subst.unwrap_or(&empty_types),
            value_subst.unwrap_or(&empty_values),
        );
        env.resolved_types = Some(resolved_types);
        env.local_binding_membership = Some(local_binding_membership);
        env.local_binding_capture = Some(local_binding_capture);
        env.local_module_membership = Some(local_module_membership);
        env.defining_file = Some(self.body_rir_ref().get(inst_ref).span.file_id);
        env.expected_result = expected_result;
        env.canonical_identity = self.active_anonymous_producer().cloned();
        self.eval_const_expr(inst_ref, &mut env).ok().flatten()
    }

    pub(crate) fn select_comptime_branch_with_resolved_types_and_membership(
        &mut self,
        condition: InstRef,
        resolved_types: &AHashMap<InstRef, Type>,
        type_subst: Option<&AHashMap<Spur, Type>>,
        value_subst: Option<&AHashMap<Spur, ConstValue>>,
        local_binding_membership: std::sync::Arc<
            dyn Fn(&Spur) -> Option<super::ComptimeLocalBinding<Type>>,
        >,
        local_binding_capture: std::sync::Arc<
            dyn Fn() -> Vec<(Spur, super::ComptimeLocalBinding<Type>)>,
        >,
        local_module_membership: std::sync::Arc<dyn Fn(&Spur) -> Option<Type>>,
    ) -> CompileResult<Option<bool>> {
        let empty_types = AHashMap::new();
        let empty_values = AHashMap::new();
        let mut env = ComptimeEnv::with_subst(
            type_subst.unwrap_or(&empty_types),
            value_subst.unwrap_or(&empty_values),
        );
        env.resolved_types = Some(resolved_types);
        env.local_binding_membership = Some(local_binding_membership);
        env.local_binding_capture = Some(local_binding_capture);
        env.local_module_membership = Some(local_module_membership);
        env.defining_file = Some(self.body_rir_ref().get(condition).span.file_id);
        env.canonical_identity = self.active_anonymous_producer().cloned();
        match ComptimeEngine::new(self).select_branch((), condition, &mut env) {
            ComptimeOutcome::Known(crate::sema::ComptimeSelection::Branch { taken }) => {
                Ok(Some(taken))
            }
            ComptimeOutcome::RuntimeDependent
            | ComptimeOutcome::NotReady
            | ComptimeOutcome::UnsupportedContext => Ok(None),
            ComptimeOutcome::Trap(trap) => Err(self.trap_failure(trap)),
            ComptimeOutcome::HostFailure(error) | ComptimeOutcome::Abort(error) => Err(error),
            ComptimeOutcome::Known(ComptimeSelection::Match { .. }) => Ok(None),
        }
    }

    pub(crate) fn select_comptime_match_with_resolved_types_and_membership(
        &mut self,
        scrutinee: InstRef,
        arms: &rue_rir::RirMatchArmsRange,
        resolved_types: &AHashMap<InstRef, Type>,
        type_subst: Option<&AHashMap<Spur, Type>>,
        value_subst: Option<&AHashMap<Spur, ConstValue>>,
        local_binding_membership: std::sync::Arc<
            dyn Fn(&Spur) -> Option<super::ComptimeLocalBinding<Type>>,
        >,
        local_binding_capture: std::sync::Arc<
            dyn Fn() -> Vec<(Spur, super::ComptimeLocalBinding<Type>)>,
        >,
        local_module_membership: std::sync::Arc<dyn Fn(&Spur) -> Option<Type>>,
    ) -> CompileResult<Option<usize>> {
        let empty_types = AHashMap::new();
        let empty_values = AHashMap::new();
        let mut env = ComptimeEnv::with_subst(
            type_subst.unwrap_or(&empty_types),
            value_subst.unwrap_or(&empty_values),
        );
        env.resolved_types = Some(resolved_types);
        env.local_binding_membership = Some(local_binding_membership);
        env.local_binding_capture = Some(local_binding_capture);
        env.local_module_membership = Some(local_module_membership);
        env.defining_file = Some(self.body_rir_ref().get(scrutinee).span.file_id);
        env.canonical_identity = self.active_anonymous_producer().cloned();
        match ComptimeEngine::new(self).select_match((), scrutinee, arms, &mut env) {
            ComptimeOutcome::Known(ComptimeSelection::Match { arm }) => Ok(Some(arm)),
            ComptimeOutcome::RuntimeDependent
            | ComptimeOutcome::NotReady
            | ComptimeOutcome::UnsupportedContext => Ok(None),
            ComptimeOutcome::Trap(trap) => Err(self.trap_failure(trap)),
            ComptimeOutcome::HostFailure(error) | ComptimeOutcome::Abort(error) => Err(error),
            ComptimeOutcome::Known(ComptimeSelection::Branch { .. }) => Ok(None),
        }
    }

    /// Evaluate an expression in the current function while preserving hard
    /// diagnostics. Required comptime arguments use this entry point: preview
    /// gates, privacy failures, and constant operations that would panic are
    /// source errors, not evidence that the argument is merely runtime.
    pub(crate) fn evaluate_const_in_fn(
        &mut self,
        inst_ref: InstRef,
        ctx: &AnalysisContext,
    ) -> CompileResult<Option<ConstValue>> {
        let mut env = ComptimeEnv::for_analysis(ctx);
        self.eval_const_expr(inst_ref, &mut env)
    }

    /// Try to evaluate an RIR instruction to a compile-time constant value
    /// with type/value substitution.
    ///
    /// This is used when evaluating generic functions that return `type`. For
    /// example, when calling `fn Pair(comptime T: type) -> type { struct {
    /// first: T, second: T } }` with `Pair(i32)`, we need to substitute
    /// `T -> i32` when evaluating the body.
    pub(crate) fn try_evaluate_const_with_subst(
        &mut self,
        inst_ref: InstRef,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        runtime_bindings: &AHashSet<Spur>,
    ) -> Option<ConstValue> {
        let mut env = ComptimeEnv::with_subst(type_subst, value_subst);
        env.runtime_local_names = runtime_bindings.clone();
        env.canonical_identity = self.active_anonymous_producer().cloned();
        // A module-qualified comptime call in the evaluated expression resolves
        // its receiver against the expression's own file's imports (RUE-511).
        env.defining_file = Some(self.body_rir_ref().get(inst_ref).span.file_id);
        self.eval_const_expr(inst_ref, &mut env).ok().flatten()
    }

    /// Try to extract a constant integer value from an RIR index expression.
    ///
    /// This is used for compile-time bounds checking. Returns `Some(value)` if
    /// the index can be evaluated to an integer constant at compile time.
    pub(crate) fn try_get_const_index(&mut self, inst_ref: InstRef) -> Option<i64> {
        self.try_evaluate_const(inst_ref)?.as_integer()
    }

    /// Like [`try_get_const_index`], but evaluated inside the function being
    /// analyzed, so the index is checked at its HM-resolved operand types.
    ///
    /// The type-unaware [`try_get_const_index`] folds `arr[X + 1]` as raw
    /// `i128` and only the array-length bound is checked — so `X + 1` where
    /// `X: i8 = 127` folds to `128`, fits a length-129 array, and the operand
    /// overflow is silently deferred to a runtime panic (RUE-234). Threading
    /// the resolved operand types (as [`try_evaluate_const_in_fn`] does)
    /// surfaces that overflow as a compile-time E1200/E0800 — the same check
    /// the const-initializer path gets (RUE-230) — *before* the length bound is
    /// consulted. Returns:
    /// - `Ok(Some(i))` — a compile-time-known, in-operand-type index `i`;
    /// - `Ok(None)`    — not a compile-time constant (runtime index);
    /// - `Err(..)`     — the index expression overflows at its operand type.
    ///
    /// [`try_get_const_index`]: Self::try_get_const_index
    /// [`try_evaluate_const_in_fn`]: Self::try_evaluate_const_in_fn
    pub(crate) fn try_get_const_index_checked(
        &mut self,
        inst_ref: InstRef,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<Option<i128>> {
        let scope = ctx.checked_const_index_scope_key();
        let cache_key = AnalysisContext::checked_const_index_cache_key(inst_ref, scope.clone());
        if let Some(value) = ctx
            .checked_const_index_cache
            .borrow()
            .get(&cache_key)
            .copied()
        {
            #[cfg(test)]
            CHECKED_CONST_INDEX_HIT_REACHED.with(|reached| reached.set(true));
            // A memo hit must not let retained work bypass the owning query's
            // cancellation boundary.
            let cancellation = self.check_canceled();
            #[cfg(test)]
            if cancellation.is_err() {
                update_checked_const_index_test_stats(|stats| stats.canceled_hits += 1);
            }
            cancellation?;
            ctx.checked_const_index_cache_hits
                .set(ctx.checked_const_index_cache_hits.get().saturating_add(1));
            #[cfg(test)]
            update_checked_const_index_test_stats(|stats| stats.hits += 1);
            return Ok(Some(value));
        }
        let span = self.body_rir_ref().get(inst_ref).span;
        let candidate_key = AnalysisContext::checked_const_index_candidate_key(span);
        let candidates = ctx
            .checked_const_index_candidates
            .borrow()
            .get(&candidate_key)
            .cloned()
            .unwrap_or_default();
        for candidate in candidates {
            ctx.checked_const_index_candidate_comparisons.set(
                ctx.checked_const_index_candidate_comparisons
                    .get()
                    .saturating_add(1),
            );
            let (equivalent, nodes) =
                self.checked_const_index_expressions_equivalent(&candidate, inst_ref, ctx);
            ctx.checked_const_index_comparison_nodes.set(
                ctx.checked_const_index_comparison_nodes
                    .get()
                    .saturating_add(nodes),
            );
            #[cfg(test)]
            update_checked_const_index_test_stats(|stats| {
                stats.candidate_comparisons += 1;
                stats.comparison_nodes = stats.comparison_nodes.saturating_add(nodes);
            });
            if equivalent {
                #[cfg(test)]
                CHECKED_CONST_INDEX_HIT_REACHED.with(|reached| reached.set(true));
                let cancellation = self.check_canceled();
                #[cfg(test)]
                if cancellation.is_err() {
                    update_checked_const_index_test_stats(|stats| stats.canceled_hits += 1);
                }
                cancellation?;
                ctx.checked_const_index_cache
                    .borrow_mut()
                    .insert(cache_key, candidate.value);
                ctx.checked_const_index_cache_hits
                    .set(ctx.checked_const_index_cache_hits.get().saturating_add(1));
                #[cfg(test)]
                update_checked_const_index_test_stats(|stats| {
                    stats.hits += 1;
                    stats.candidate_hits += 1;
                });
                return Ok(Some(candidate.value));
            }
            #[cfg(test)]
            update_checked_const_index_test_stats(|stats| stats.candidate_rejections += 1);
        }
        ctx.checked_const_index_evaluations
            .set(ctx.checked_const_index_evaluations.get().saturating_add(1));
        #[cfg(test)]
        update_checked_const_index_test_stats(|stats| stats.evaluations += 1);
        let mut env = ComptimeEnv::for_analysis(ctx);
        // Full i128 backing value, NOT the i64 narrowing: `as_integer()`
        // returns None for a u64 constant above i64::MAX, which made an
        // exactly-known out-of-bounds index (`a[18446744073709551615]`)
        // indistinguishable from a runtime index and skip the compile-time
        // bounds check (RUE-532).
        let value = self
            .eval_const_expr(inst_ref, &mut env)?
            .and_then(|v| v.as_int_value());
        drop(env);
        if let Some(value) = value {
            ctx.checked_const_index_cache
                .borrow_mut()
                .insert(cache_key, value);
            ctx.checked_const_index_candidates
                .borrow_mut()
                .entry(candidate_key)
                .or_default()
                .push(CheckedConstIndexCandidate {
                    root: inst_ref,
                    value,
                    runtime_local_names: ctx.locals.keys().copied().collect(),
                    comptime_type_vars: ctx.comptime_type_vars.snapshot(),
                });
        }
        Ok(value)
    }

    /// Typed equivalence for the expression forms admitted to cross-root reuse.
    /// Unsupported forms conservatively miss and evaluate normally. This work
    /// runs only after a successful same-span candidate exists. Failed probes
    /// are never admitted to either cache; an ordinary failure with no prior
    /// candidate avoids structural comparison entirely.
    fn checked_const_index_expressions_equivalent(
        &self,
        candidate: &CheckedConstIndexCandidate,
        right: InstRef,
        ctx: &AnalysisContext,
    ) -> (bool, u64) {
        let mut pending = vec![(candidate.root, right)];
        let mut visited = AHashSet::new();
        let mut nodes = 0_u64;
        while let Some((left, right)) = pending.pop() {
            if !visited.insert((left, right)) {
                continue;
            }
            nodes = nodes.saturating_add(1);
            let left_inst = self.body_rir_ref().get(left);
            let right_inst = self.body_rir_ref().get(right);
            if left_inst.span != right_inst.span
                || ctx.resolved_type_of(left) != ctx.resolved_type_of(right)
            {
                return (false, nodes);
            }
            let equivalent = match (&left_inst.data, &right_inst.data) {
                (InstData::IntConst(left), InstData::IntConst(right)) => left == right,
                (InstData::BoolConst(left), InstData::BoolConst(right)) => left == right,
                (InstData::UnitConst, InstData::UnitConst) => true,
                (
                    InstData::VarRef {
                        name: left_name, ..
                    },
                    InstData::VarRef {
                        name: right_name, ..
                    },
                ) => {
                    left_name == right_name
                        && candidate.runtime_local_names.contains(left_name)
                            == ctx.locals.contains_key(right_name)
                        && candidate.comptime_type_vars.get(left_name)
                            == ctx.comptime_type_vars.get(right_name)
                }
                (
                    InstData::FieldGet {
                        base: left_base,
                        field: left_field,
                    },
                    InstData::FieldGet {
                        base: right_base,
                        field: right_field,
                    },
                ) => {
                    pending.push((*left_base, *right_base));
                    left_field == right_field
                }
                (InstData::Neg { operand: left }, InstData::Neg { operand: right })
                | (InstData::Not { operand: left }, InstData::Not { operand: right })
                | (InstData::BitNot { operand: left }, InstData::BitNot { operand: right })
                | (InstData::Comptime { expr: left }, InstData::Comptime { expr: right }) => {
                    pending.push((*left, *right));
                    true
                }
                (InstData::Add { lhs: ll, rhs: lr }, InstData::Add { lhs: rl, rhs: rr })
                | (InstData::Sub { lhs: ll, rhs: lr }, InstData::Sub { lhs: rl, rhs: rr })
                | (InstData::Mul { lhs: ll, rhs: lr }, InstData::Mul { lhs: rl, rhs: rr })
                | (InstData::Div { lhs: ll, rhs: lr }, InstData::Div { lhs: rl, rhs: rr })
                | (InstData::Mod { lhs: ll, rhs: lr }, InstData::Mod { lhs: rl, rhs: rr })
                | (InstData::BitAnd { lhs: ll, rhs: lr }, InstData::BitAnd { lhs: rl, rhs: rr })
                | (InstData::BitOr { lhs: ll, rhs: lr }, InstData::BitOr { lhs: rl, rhs: rr })
                | (InstData::BitXor { lhs: ll, rhs: lr }, InstData::BitXor { lhs: rl, rhs: rr })
                | (InstData::Shl { lhs: ll, rhs: lr }, InstData::Shl { lhs: rl, rhs: rr })
                | (InstData::Shr { lhs: ll, rhs: lr }, InstData::Shr { lhs: rl, rhs: rr }) => {
                    pending.extend([(*lr, *rr), (*ll, *rl)]);
                    true
                }
                (
                    InstData::TypeIntrinsic {
                        name: left_name,
                        type_arg: left_type,
                    },
                    InstData::TypeIntrinsic {
                        name: right_name,
                        type_arg: right_type,
                    },
                ) => {
                    let syntax_equivalent = self
                        .checked_const_index_named_type_syntax_equivalent(*left_type, *right_type);
                    let binding_equivalent = self
                        .checked_const_index_named_type_syntax_symbol(*left_type)
                        .zip(self.checked_const_index_named_type_syntax_symbol(*right_type))
                        .is_none_or(|(left, right)| {
                            left == right
                                && candidate.comptime_type_vars.get(&left)
                                    == ctx.comptime_type_vars.get(&right)
                        });
                    left_name == right_name && syntax_equivalent && binding_equivalent
                }
                (
                    InstData::OffsetOf {
                        type_arg: left_type,
                        field: left_field,
                    },
                    InstData::OffsetOf {
                        type_arg: right_type,
                        field: right_field,
                    },
                ) => {
                    let syntax_equivalent = self
                        .checked_const_index_named_type_syntax_equivalent(*left_type, *right_type);
                    let binding_equivalent = self
                        .checked_const_index_named_type_syntax_symbol(*left_type)
                        .zip(self.checked_const_index_named_type_syntax_symbol(*right_type))
                        .is_none_or(|(left, right)| {
                            left == right
                                && candidate.comptime_type_vars.get(&left)
                                    == ctx.comptime_type_vars.get(&right)
                        });
                    left_field == right_field && syntax_equivalent && binding_equivalent
                }
                _ => false,
            };
            if !equivalent {
                return (false, nodes);
            }
        }
        (true, nodes)
    }

    /// The checked-index cases needing type-syntax reuse currently name a
    /// comptime alias or generic parameter. Compare that spelling through the
    /// typed arena; every richer syntax conservatively evaluates again.
    fn checked_const_index_named_type_syntax_equivalent(
        &self,
        left: rue_rir::RirTypeSyntaxRef,
        right: rue_rir::RirTypeSyntaxRef,
    ) -> bool {
        use rue_rir::RirTypeSyntaxNode;

        let arena = self.body_rir_ref().type_syntax();
        match (arena.node(left), arena.node(right)) {
            (Some(RirTypeSyntaxNode::Named(left)), Some(RirTypeSyntaxNode::Named(right))) => {
                arena.symbol(*left) == arena.symbol(*right)
            }
            (Some(RirTypeSyntaxNode::Unit), Some(RirTypeSyntaxNode::Unit))
            | (Some(RirTypeSyntaxNode::Never), Some(RirTypeSyntaxNode::Never)) => true,
            _ => false,
        }
    }

    fn checked_const_index_named_type_syntax_symbol(
        &self,
        reference: rue_rir::RirTypeSyntaxRef,
    ) -> Option<Spur> {
        use rue_rir::RirTypeSyntaxNode;

        let arena = self.body_rir_ref().type_syntax();
        let RirTypeSyntaxNode::Named(symbol) = arena.node(reference)? else {
            return None;
        };
        arena.symbol(*symbol).copied()
    }

    /// Check if an RIR instruction is a direct reference to a `comptime`
    /// parameter of the function currently being analyzed.
    ///
    /// Such a reference is compile-time known to every caller, so it may be
    /// forwarded to another function's comptime parameter (spec 4.14:5):
    ///
    /// ```rue
    /// fn g(comptime m: i32) -> i32 { m * 2 }
    /// fn f(comptime n: i32) -> i32 { g(n) }  // forwarding
    /// ```
    ///
    /// Since per-value specialization (RUE-166), bodies with comptime value
    /// parameters are only analyzed with the concrete values in
    /// `ctx.comptime_value_vars`, so forwards normally evaluate directly and
    /// this check is a fallback.
    pub(crate) fn is_comptime_param_forward(
        &self,
        inst_ref: InstRef,
        ctx: &AnalysisContext,
    ) -> bool {
        if let InstData::VarRef { name, .. } = &self.body_rir_ref().get(inst_ref).data {
            // A runtime local of the same name shadows the parameter.
            !ctx.locals.contains_key(name)
                && ctx.param(*name).is_some_and(|param| param.is_comptime)
        } else {
            false
        }
    }

    /// The resolved type of an expression, when known. Aggregate literals use
    /// the same query-backed type map as scalar literals so the shared engine
    /// can construct one typed structural value.
    fn const_expr_type(&self, env: &ComptimeEnv, inst_ref: InstRef) -> Option<Type> {
        env.resolved_types?.get(&inst_ref).copied()
    }

    /// Finish an arithmetic operation using the kernel's typed result and its
    /// available raw mathematical result for diagnostics.
    ///
    /// Both the overflow wording and the untyped-result rule come from the
    /// shared value policy (RUE-1968), so the same fragment reads the same in
    /// `const` position and in `comptime {}` position; this host only decides
    /// how to carry the failure.
    fn finish_arith(
        &self,
        result: CheckedIntegerResult,
        ty: Option<Type>,
        op: &str,
        span: Span,
    ) -> CompileResult<Option<ConstValue>> {
        let Some(ty) = ty else {
            return Ok(comptime_untyped_integer_result(result).map(ConstValue::Integer));
        };
        match result.checked() {
            Some(value) => Ok(Some(ConstValue::Integer(value))),
            None => Err(comptime_panic_err(
                comptime_arithmetic_overflow_reason(op, &self.format_type_name(ty), result),
                span,
            )),
        }
    }

    /// Resolve a bare name used as a type value through the canonical type
    /// resolver. Synthetic type values such as `str` are registered lazily, so looking
    /// only in the already-populated struct and enum maps made their first use
    /// as a generic type argument spuriously non-constant.
    fn resolve_named_type_value(&mut self, name: Spur, span: Span) -> CompileResult<Option<Type>> {
        match self.resolve_type(name, span) {
            Ok(ty) => Ok(Some(ty)),
            Err(error) if matches!(error.kind, ErrorKind::UnknownType(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Thin adapter into the canonical compile-time dispatcher.
    pub(crate) fn eval_const_expr(
        &mut self,
        inst_ref: InstRef,
        env: &mut ComptimeEnv,
    ) -> CompileResult<Option<ConstValue>> {
        // A call to a module-returning `-> type` function reduces to a module
        // (RUE-2420), which is never a compile-time value (10.4:6). An
        // expression evaluated for its value — a `comptime` argument, a
        // length, an operand, a `let` the inference walk binds as a type — is
        // therefore not compile-time known when it is one, exactly as an
        // `@import` in the same position is not. `let` bindings and module
        // path heads reach the module through the call's own analysis.
        Ok(ComptimeEngine::new(self)
            .evaluate(ComptimeFrame::expression((), inst_ref), env)
            .into_result(|trap| self.trap_failure(trap))?
            .filter(|value| !matches!(value, ConstValue::Module(_))))
    }

    fn trap_failure(&self, trap: ComptimeTrap) -> CompileError {
        comptime_panic_err(
            format!("{} (this operation would panic at runtime)", trap.operation),
            trap.span,
        )
    }

    /// Build the exact body-local key for one admitted callable. Parameter
    /// order is part of the key's representation: the maps are convenient
    /// binding state, but their hash iteration order is intentionally not a
    /// semantic identity. The stable producer distinguishes callable and
    /// imported/generic identities; the target distinguishes target-sensitive
    /// intrinsic results; the concrete substitutions distinguish each state.
    fn comptime_reduction_key(
        &self,
        name: Spur,
        identity: super::anon_structs::IssuedStableProducerId,
        type_bindings: &AHashMap<Spur, Type>,
        value_bindings: &AHashMap<Spur, ConstValue>,
    ) -> Option<
        ComptimeCallKey<
            super::anon_structs::IssuedStableProducerId,
            rue_target::Target,
            Type,
            ConstValue,
        >,
    > {
        let info = self.function_info(name)?;
        let param_data = self.body_param_data(info.params);
        let type_flags = self.comptime_type_param_flags(&info);
        let mut type_arguments = Vec::new();
        let mut value_arguments = Vec::new();
        for (index, (parameter, _, _, is_comptime)) in param_data.iter().enumerate() {
            if !*is_comptime {
                continue;
            }
            if type_flags[index] {
                type_arguments.push(*type_bindings.get(parameter)?);
            } else {
                value_arguments.push(value_bindings.get(parameter)?.clone());
            }
        }
        let key = ComptimeCallKey {
            declaration: identity,
            configuration: self.target(),
            type_arguments: type_arguments.into(),
            value_arguments: value_arguments.into(),
        };
        #[cfg(test)]
        self.record_comptime_reduction_key(&key);
        Some(key)
    }

    /// Complete a child call after the engine has evaluated its body. This
    /// hook owns only semantic bookkeeping; it never walks RIR or starts a
    /// second evaluator.
    fn finish_comptime_call(
        &mut self,
        frame: &ComptimeFrame<
            ConstValue,
            Type,
            Spur,
            FileId,
            (),
            super::anon_structs::IssuedStableProducerId,
        >,
        _ticket: (),
        result: ComptimeOutcome<ConstValue, CompileError>,
    ) -> ComptimeOutcome<ConstValue, CompileError> {
        #[cfg(test)]
        if !matches!(result, ComptimeOutcome::Known(_)) {
            self.record_non_successful_comptime_completion();
        }
        if let (Some(name), ComptimeOutcome::Known(ConstValue::Type(ty))) = (frame.name, &result) {
            self.record_ctor_type_display(name, *ty, &frame.type_bindings, &frame.value_bindings);
        }
        if let (Some(identity), ComptimeOutcome::Known(value)) =
            (frame.call_identity.clone(), &result)
        {
            if let Some(name) = frame.name
                && let Some(key) = self.comptime_reduction_key(
                    name,
                    identity,
                    &frame.type_bindings,
                    &frame.value_bindings,
                )
            {
                self.memoize_comptime_reduction(key, value.clone());
            }
        }
        result
    }

    /// Resolve a decoded module path (`lib`, `lib.m`, a `let`-bound or
    /// inline-import root) to the module it names and that module's file.
    /// The engine has already decoded the RIR spine and applied lexical
    /// shadowing. `Ok(None)` is a path that does not name a module; walk
    /// failures (an unknown member, a non-module segment, privacy) are
    /// non-evaluable for a comptime callable's receiver, whose diagnostics
    /// sema's other paths carry. A qualified struct literal's module base
    /// passes `report_walk_errors` instead, so a comptime literal reports the
    /// walk's diagnostic as the runtime literal does (RUE-2440).
    fn resolve_comptime_module_path(
        &mut self,
        file_id: FileId,
        root_module: Option<Type>,
        segments: &[Spur],
        report_walk_errors: bool,
        span: Span,
    ) -> CompileResult<Option<(crate::types::ModuleId, FileId)>> {
        let walked =
            |walk: CompileResult<(crate::types::ModuleId, Option<FileId>, String)>| match walk {
                Ok((module, Some(module_file_id), _)) => Ok(Some((module, module_file_id))),
                Ok((_, None, _)) => Ok(None),
                Err(error) if report_walk_errors => Err(error),
                Err(_) => Ok(None),
            };
        let Some(&recv_name) = segments.first() else {
            return Ok(None);
        };
        if let Some(root_module) = root_module {
            // A `let`-bound module root: the remaining segments are members
            // of that module, walked by the same canonical per-hop loop.
            let Some(module) = root_module.as_module() else {
                return Ok(None);
            };
            if segments.len() == 1 {
                return Ok(Some((module, self.module_def(module).file_id)));
            }
            let segment_strings: Vec<String> = segments[1..]
                .iter()
                .map(|s| self.body_interner().resolve(s).to_owned())
                .collect();
            let segments: Vec<&str> = segment_strings.iter().map(String::as_str).collect();
            return walked(self.resolve_type_module_prefix_from(
                file_id,
                Some(module),
                &segments,
                span,
            ));
        }
        if segments.len() == 1 {
            // Resolve through the declaration namespace, not the raw binding
            // table: while declarations are being bound, the defining file's
            // import constant may not be collected yet. A struct field like
            // `index: std.strmap.StrMap(u64)` reduces `StrMap`'s body during
            // field resolution, and the nested `let U64s = arraybuf.ArrayBuf(..)`
            // inside that body names an import of *strmap's* file that nothing
            // has demanded before — a raw lookup miss here silently made the
            // whole reduction non-evaluable and surfaced as E1200 (RUE-993).
            // The re-export chain branch below already resolves on demand.
            let Some(binding) = self.resolve_module_binding_in_file(file_id, recv_name)? else {
                return Ok(None);
            };
            let Some(module_id) = binding.ty.as_module() else {
                return Ok(None);
            };
            return Ok(Some((module_id, self.module_def(module_id).file_id)));
        }
        let segment_strings: Vec<String> = segments
            .iter()
            .map(|s| self.body_interner().resolve(s).to_owned())
            .collect();
        let segments: Vec<&str> = segment_strings.iter().map(String::as_str).collect();
        walked(self.resolve_type_module_prefix_in_file(file_id, &segments, span))
    }

    /// Resolve a decoded module path to its semantic callable key. The engine
    /// has already decoded the receiver's RIR shape and applied lexical
    /// shadowing; this hook performs only declaration/visibility lookup.
    fn resolve_module_comptime_callable(
        &mut self,
        file_id: FileId,
        root_module: Option<Type>,
        segments: &[Spur],
        method: Spur,
        span: Span,
    ) -> CompileResult<Option<Spur>> {
        let Some((_, module_file_id)) =
            self.resolve_comptime_module_path(file_id, root_module, segments, false, span)?
        else {
            return Ok(None);
        };
        // Body analysis reads a closed declaration namespace: membership is
        // read-only and a missing signature is authoritative.
        let Some(function_key) = self.resolve_function_name_local(method, module_file_id) else {
            // A re-exported callable (`pub const Box = boxes.Box;`, spec
            // 6.5:15) is a member through its const, exactly as a runtime
            // module-member call resolves it: the const's own visibility
            // gates access, and it names the underlying function. Without
            // this, `facade.Box(i64).make(7)` left its head unreduced, so
            // inference had no fact for the call and `7` defaulted to `i32`
            // (RUE-2438).
            let reexport = self
                .call_facts()
                .call_value_const(module_file_id, method)
                .and_then(|info| match info.value {
                    ConstValue::Function(key) => Some((key.spur(), info.is_pub)),
                    _ => None,
                });
            let Some((function_key, is_pub)) = reexport else {
                return Ok(None);
            };
            let member_name = self.body_interner().resolve(&method).to_string();
            self.check_item_visibility(
                crate::PrivateItemKind::Const,
                &member_name,
                module_file_id,
                is_pub,
                span,
            )?;
            return Ok(Some(function_key));
        };
        let Some(fn_info) = self
            .function_info(function_key)
            .filter(|info| info.file_id == module_file_id)
        else {
            return Ok(None);
        };
        // Visibility: a non-`pub` member accessed through a module object is not
        // usable from another directory (spec 10.3:7).
        let member_name = self.body_interner().resolve(&method).to_string();
        self.check_item_visibility(
            crate::PrivateItemKind::Function,
            &member_name,
            fn_info.file_id,
            fn_info.is_pub,
            span,
        )?;
        Ok(Some(function_key))
    }

    /// Reduce a member-access chain (`std.strbuf.StrBuf`) that appears in
    /// *value position* — a comptime type-constructor argument — to its nominal
    /// type value (RUE-948). The `FieldGet` arm of [`eval_const_expr`] reaches
    /// here only after the chain was not found among the pre-resolved
    /// `const_module_members`, so this is the type-path case: `spec 4.14:26`
    /// treats a chain of const/import member accesses as comptime-evaluable, and
    /// the qualified type-annotation position already resolves the identical
    /// spelling. Route the value-position case through the same walker so
    /// `Result(std.strbuf.StrBuf, i32)` behaves like the accepted return-type
    /// form `-> Result(std.strbuf.StrBuf, i32)` and the alias workaround
    /// (`let S = std.strbuf.StrBuf; Result(S, i32)`).
    ///
    /// Returns `Ok(None)` (non-evaluable) when the chain is not a module type
    /// path — a shadowed root, no file context, a runtime value's field, or a
    /// member that is not a type — leaving the caller to report it. A privacy
    /// violation on an otherwise-valid path surfaces as its real diagnostic.
    fn resolve_comptime_type_path(
        &mut self,
        root_file: FileId,
        root_module: Option<Type>,
        segments: &[Spur],
        span: Span,
    ) -> CompileResult<Option<ConstValue>> {
        // The engine has already decoded the RIR spine and applied lexical
        // shadowing. This hook performs only declaration/type resolution on
        // the copied semantic path facts.
        let Some(&segments_root) = segments.first() else {
            return Ok(None);
        };
        let segment_strings: Vec<String> = segments
            .iter()
            .map(|s| self.body_interner().resolve(s).to_owned())
            .collect();
        let segments: Vec<&str> = segment_strings.iter().map(String::as_str).collect();
        // A `let`-bound module root reaches type resolution as a
        // module-typed substitution of the root's name, as a local module
        // does in a type annotation (RUE-2426).
        let local_module = root_module.map(|module| {
            let mut substitutions = AHashMap::new();
            substitutions.insert(segments_root, module);
            substitutions
        });
        match self.resolve_qualified_type_name_in_file(
            root_file,
            &segments,
            local_module.as_ref(),
            span,
        ) {
            Ok(ty) => Ok(Some(ConstValue::Type(ty))),
            // An unknown member / non-module base is simply not a type path
            // here; defer to the caller (a genuine runtime field access, or the
            // comptime-arg check's E1201). Other errors — a privacy violation
            // on a real member — are hard diagnostics that must surface.
            Err(error)
                if matches!(
                    error.kind,
                    ErrorKind::UnknownType(_) | ErrorKind::UnknownModuleMember { .. }
                ) =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Tailored E1201 help for the member-access paths that remain
    /// non-evaluable in comptime-argument position after RUE-948's type-path
    /// fix: a module-qualified path (`lib.nums.K`) that names a compile-time
    /// *value* — a re-exported `const` — rather than a type. Such a value is
    /// genuinely compile-time known, so the generic "requires a compile-time
    /// known value" wording is wrong-headed; the real limitation is that this
    /// version does not yet fold a module-member value directly in argument
    /// position (a `let`-local of it is a runtime binding and does not help,
    /// but a file-level `const` alias does).
    ///
    /// Returns `None` for any other argument shape — a runtime `let`/parameter
    /// reference, an overflowed literal, an aggregate value — so those keep the
    /// generic help. Only a `FieldGet` chain rooted at an *unshadowed* module
    /// import of the current file qualifies.
    pub(crate) fn comptime_arg_member_access_help(
        &self,
        arg: InstRef,
        ctx: &AnalysisContext,
    ) -> Option<String> {
        // Decode the dotted spine with the one shared syntactic decoder
        // (RUE-1964), then apply the same shadowing rule every other position
        // applies to its root.
        let spine = decode_module_spine(self.body_rir_ref(), arg)?;
        // A bare `VarRef` (no field) is a plain runtime binding, not a path.
        if spine.fields.is_empty() {
            return None;
        }
        // A runtime local or parameter of the same name shadows the import, so
        // this is an ordinary field access on a value — the generic help is
        // correct there.
        if self.is_runtime_value_binding(spine.root, ctx) {
            return None;
        }
        // The root must name a module import of the current file for this to be
        // a module-qualified member-access path at all.
        let binding = self.module_binding(&(ctx.current_file_id, spine.root))?;
        binding.ty.as_module()?;
        let mut segments: Vec<&str> = vec![self.body_interner().resolve(&spine.root)];
        segments.extend(spine.fields.iter().map(|s| self.body_interner().resolve(s)));
        let path = segments.join(".");
        Some(format!(
            "the module-qualified path `{path}` names a compile-time value that \
             this version does not yet evaluate directly in a comptime-argument \
             position; bind it to a file-level `const` and pass that \
             (`const X = {path};` then use `X`)"
        ))
    }

    /// The `@require_droppable(T)` well-formedness gate for owning growable
    /// containers (RUE-388, Steve's 2026-07-09 ruling).
    ///
    /// A source-level owning container such as `std/arraybuf.rue`'s `ArrayBuf(T)`
    /// owns a heap buffer of `T`. It runs each live element's drop glue in
    /// ascending index order before freeing the buffer (Rust's `Vec<T>` drop
    /// discipline, RUE-646), so droppable-but-non-linear elements — nested
    /// `ArrayBuf`, `ArrayBuf(StrBuf)`, lists of `drop fn` structs — are legal.
    /// It does **not** yet track element linearity, so a `linear` element (which
    /// must be consumed exactly once, not merely dropped) would be leaked; this
    /// gate rejects only that class:
    ///
    /// - `linear` (transitively — infectious linearity, spec 3.8:57): E0499.
    ///
    /// Until container/element multiplicity propagation is designed (its own
    /// future ADR — deliberately out of scope here), linear elements stay
    /// rejected. A droppable element (primitives, pointers, `Copy` structs,
    /// destructor-bearing structs, nested containers) passes.
    pub(crate) fn check_require_droppable(&mut self, ty: Type, span: Span) -> CompileResult<()> {
        if self.declaration_binding_active() {
            match self.known_linear_during_binding(ty) {
                Some(true) => return Err(self.require_droppable_error(ty, span)),
                Some(false) => return Ok(()),
                None => {
                    self.defer_ownership_gate(DeferredRequirementKind::Droppable, ty, span);
                    return Ok(());
                }
            }
        }
        self.check_require_droppable_finalized(ty, span)
    }

    /// Defer every transferability requirement to the canonical TypeFacts query
    /// after the body transaction and its anonymous type metadata are published.
    pub(crate) fn check_require_transferable(&mut self, ty: Type, span: Span) -> CompileResult<()> {
        self.require_preview(
            rue_error::PreviewFeature::Concurrency,
            "@require_transferable",
            span,
        )?;
        self.defer_ownership_gate(DeferredRequirementKind::Transferable, ty, span);
        Ok(())
    }

    fn check_require_droppable_finalized(&self, ty: Type, span: Span) -> CompileResult<()> {
        if self.type_carries_linear(ty) {
            return Err(self.require_droppable_error(ty, span));
        }
        // Droppable-but-non-linear element types are accepted (RUE-646): the
        // container runs each live element's drop glue before freeing its
        // buffer. Linear element types stay rejected because they require a
        // consuming discharge rather than ordinary drop glue.
        Ok(())
    }

    fn require_droppable_error(&self, ty: Type, span: Span) -> CompileError {
        CompileError::new(
            ErrorKind::ContainerElementIsLinear {
                ty: self.format_type_name(ty),
            },
            span,
        )
    }

    /// The `@require_trivially_droppable(T)` gate on an element type (RUE-651).
    /// Duplicating an element of a `T` that has drop glue (a destructor, or a
    /// field/payload/element that has one) aliases its owned resources: the copy
    /// and the still-live original both run drop glue at scope exit — a
    /// double-free. E0711 rejects the duplication.
    ///
    /// Three shapes state the gate and all of them reach here. A by-copy *read*
    /// (`ArrayBuf(T)`'s `get`/`get_or` copy the element out with `@ptr_read`
    /// while the slot stays live) has `get_ref` for an in-place read and
    /// `pop`/`pop_or` to *move* it out. A *construction* (`Grid2D(T)::new` fills
    /// every cell from one `fill`) has neither, so only a trivially droppable
    /// element type will do. Every other *duplication* — `ArrayBuf(T)`'s
    /// `extend_from` and the `RawBuf(T)` range copies underneath it, a
    /// `BinaryHeap(T)` sift, a `std.sort` pass, and a by-copy read on a
    /// container with no `get_ref`/`pop` pair to name (`Stack(T)::peek`) —
    /// has no accessor to redirect the programmer to, so it names the
    /// requirement and offers no remedy. Mirrors Swift's rule that a
    /// non-copyable element cannot use a by-value `get` subscript.
    ///
    /// The gate is deliberately placed in method bodies rather than the
    /// constructor, so demand-driven analysis (ADR-0045) fires it only when a
    /// program actually calls one — storing, pushing, popping, and dropping a
    /// drop-glue element stay legal (RUE-646). That also means the body under
    /// analysis is the library's, not the caller's, and the resulting diagnostic
    /// is re-anchored at the demanding call site when the closure is projected
    /// (`CompilerSession::element_gate_demand_site`).
    ///
    /// A `linear` `T` never reaches here: `@require_droppable` already rejects it
    /// at instantiation, so `ArrayBuf(linear)` cannot be constructed to be read.
    ///
    /// `shape` classifies what the gate guards, and it decides which of E0711's
    /// three messages is rendered. It is a thunk because classifying costs
    /// interned lookups over the receiver's method set while the overwhelming
    /// majority of gate evaluations pass: only a rejection asks for it. The
    /// caller classifies from the declared shape of the callable stating the
    /// gate — see `OrdinaryBodyEngine::element_gate_shape` for the rule and
    /// [`ElementGateShape`] for what each message commits to.
    pub(crate) fn check_trivially_droppable(
        &mut self,
        ty: Type,
        span: Span,
        shape: impl FnOnce(&Self) -> CompileResult<ElementGateShape>,
    ) -> CompileResult<()> {
        // A synthesized skolem is intentionally fieldless and has no
        // destructor, but its representation is still opaque at the generic
        // definition site. Do not let that synthetic shape satisfy a
        // duplication gate; only independently non-owning pointer types may
        // pass without knowing the pointee's ownership.
        if self.type_ownership_depends_on_skolem(ty) {
            let shape = shape(self)?;
            return Err(self.trivially_droppable_error(ty, span, shape));
        }
        if self.declaration_binding_active() {
            match self.known_drop_glue_during_binding(ty) {
                Some(true) => {
                    let shape = shape(self)?;
                    return Err(self.trivially_droppable_error(ty, span, shape));
                }
                Some(false) => return Ok(()),
                None => {
                    self.defer_ownership_gate(
                        DeferredRequirementKind::TriviallyDroppable,
                        ty,
                        span,
                    );
                    return Ok(());
                }
            }
        }
        self.check_trivially_droppable_finalized(ty, span, shape)
    }

    fn check_trivially_droppable_finalized(
        &self,
        ty: Type,
        span: Span,
        shape: impl FnOnce(&Self) -> CompileResult<ElementGateShape>,
    ) -> CompileResult<()> {
        if self.type_has_drop_glue(ty) {
            let shape = shape(self)?;
            return Err(self.trivially_droppable_error(ty, span, shape));
        }
        Ok(())
    }

    fn trivially_droppable_error(
        &self,
        ty: Type,
        span: Span,
        shape: ElementGateShape,
    ) -> CompileError {
        CompileError::new(
            ErrorKind::ContainerElementNotTriviallyDroppable {
                ty: self.format_type_name(ty),
                shape,
            },
            span,
        )
    }

    fn defer_ownership_gate(&mut self, kind: DeferredRequirementKind, ty: Type, span: Span) {
        let gate = DeferredRequirement { kind, ty, span };
        if !self.deferred_requirements_gates_mut().contains(&gate) {
            self.deferred_requirements_gates_mut().push(gate);
        }
    }

    /// Admit a comptime-evaluable call without traversing child RIR. This is
    /// deliberately the complete call-site admission order: resolve and
    /// record the dependency, check arity and explicit modes, then apply the
    /// implicit-comptime eligibility gate. Argument expressions are evaluated
    /// only after this returns.
    fn admit_comptime_call(
        &mut self,
        name: Spur,
        arg_count: usize,
        arg_modes: &[ComptimeArgMode],
        env: &mut ComptimeEnv,
        name_is_resolved_key: bool,
    ) -> CompileResult<Option<ComptimeCallAdmission<FunctionCallInfo, Spur>>> {
        // During declaration binding, the callee may simply not be collected yet:
        // constant initializers and struct-field / enum-payload types can
        // evaluate before the source-order sweep reaches the callee's `FnDecl`
        // (RUE-603). Resolve only in the evaluating expression's defining file.
        let Some(file_id) = env.defining_file else {
            return Ok(None);
        };
        // Qualified callers have already resolved the source member through
        // the receiver module's defining file and pass the exact internal
        // function key here. Unqualified callers pass a source name, which
        // must be resolved by the current environment's defining file. Keep
        // those representations explicit so neither path can fall back to a
        // graph-global source-name lookup. An unqualified source name may be
        // a function-valued `const` alias; it resolves to the same callee key
        // the target's own spelling resolves to (RUE-2161).
        let (resolved, alias) = if name_is_resolved_key {
            (self.function_info(name).map(|info| (name, info)), None)
        } else {
            let resolved = self.resolve_callee_name(name, file_id);
            let alias = match &resolved {
                Some(super::ordinary_engine::ResolvedCalleeName::Alias { alias, .. }) => {
                    Some(alias.clone())
                }
                _ => None,
            };
            (
                resolved
                    .map(super::ordinary_engine::ResolvedCalleeName::callee)
                    .and_then(|key| self.function_info(key).map(|info| (key, info))),
                alias,
            )
        };
        let Some((name_key, fn_info)) = resolved else {
            return Ok(None);
        };
        // A function-valued `const` alias is a second name for the callee, so
        // the site depends on the alias as well as on the target (RUE-2161).
        // Recording only the target would let an edit that repoints the alias
        // leave this site's cached result standing.
        if let Some(alias) = alias {
            self.record_body_named_dependency(super::NamedConstDependencyTargetEvent::ValueConst {
                file: alias.span.file_id.index(),
                name: self.body_interner().resolve(&name).to_string(),
            });
        }
        let is_type_fn = self.function_returns_type(&fn_info);
        self.record_body_named_dependency(super::NamedConstDependencyTargetEvent::FreeFunction {
            file: fn_info.file_id.index(),
            name: self
                .body_interner()
                .resolve(&self.source_function_name(name_key))
                .to_string(),
        });
        let params = fn_info.params;
        let param_data = self.body_param_data(params);
        let param_names = param_data.names().to_vec();
        let param_modes = param_data.modes().to_vec();
        let param_comptime = param_data.comptime().to_vec();
        if arg_count != param_names.len() {
            return Ok(None);
        }
        self.validate_explicit_call_modes_owned(arg_modes, param_modes.iter().copied())?;

        // Same gate as `analyze_call`'s implicit-comptime path. A `-> type`
        // constructor reduces with no args (a nullary type alias) or when every
        // parameter is comptime. A *value*-returning function reduces only when
        // it has at least one parameter and every one is comptime — the
        // comptime-recursion / forwarding shape (`fn fact(comptime n: i32)`,
        // RUE-163 facet 1). A nullary or runtime-parametered value function is a
        // genuine runtime call, not a compile-time-known value: folding
        // `get_value()` (a plain `fn get_value() -> i32`) would wrongly make it
        // acceptable as a `comptime` argument (spec 4.14:6).
        let all_params_comptime = !param_names.is_empty() && param_comptime.iter().all(|&c| c);
        let eligible = if is_type_fn {
            param_names.is_empty() || all_params_comptime
        } else {
            all_params_comptime
        };
        if !eligible {
            return Ok(None);
        }
        Ok(Some(ComptimeCallAdmission {
            name: name_key,
            payload: fn_info,
        }))
    }

    fn validate_explicit_call_modes_owned(
        &self,
        args: &[ComptimeArgMode],
        expected_modes: impl ExactSizeIterator<Item = rue_rir::RirParamMode>,
    ) -> CompileResult<()> {
        assert_eq!(args.len(), expected_modes.len());
        for ((actual, span), expected) in args.iter().copied().zip(expected_modes) {
            use rue_rir::RirArgMode;
            match (expected, actual) {
                (rue_rir::RirParamMode::Inout, RirArgMode::Inout)
                | (rue_rir::RirParamMode::Borrow, RirArgMode::Borrow)
                | (rue_rir::RirParamMode::Normal, RirArgMode::Normal) => {}
                (rue_rir::RirParamMode::Inout, _) => {
                    return Err(CompileError::new(ErrorKind::InoutKeywordMissing, span));
                }
                (rue_rir::RirParamMode::Borrow, _) => {
                    return Err(CompileError::new(ErrorKind::BorrowKeywordMissing, span));
                }
                (rue_rir::RirParamMode::Normal, actual) => {
                    let mode = match actual {
                        RirArgMode::Inout => "inout",
                        RirArgMode::Borrow => "borrow",
                        RirArgMode::Normal => unreachable!(),
                    };
                    return Err(
                        CompileError::new(ErrorKind::UnexpectedCallArgumentMode { mode }, span)
                            .with_help(format!(
                                "remove the `{mode}` keyword; this argument is passed without an explicit mode"
                            )),
                    );
                }
            }
        }
        Ok(())
    }

    /// Start an incremental binding transaction immediately after admission.
    fn begin_comptime_call_binding(
        &self,
        admission: &ComptimeCallAdmission<FunctionCallInfo, Spur>,
        argument_count: usize,
        span: Span,
    ) -> CompileResult<OrdinaryComptimeCallBinding> {
        let param_data = self.body_param_data(admission.payload.params);
        Ok(OrdinaryComptimeCallBinding {
            function: admission.payload,
            span,
            parameter_names: param_data.names().to_vec(),
            parameter_types: param_data.types().to_vec(),
            parameter_is_type: self.comptime_type_param_flags(&admission.payload),
            arguments: Vec::with_capacity(argument_count),
        })
    }

    fn bind_comptime_call_argument(
        &self,
        binding: &mut OrdinaryComptimeCallBinding,
        argument: ComptimeCallArgument<ConstValue>,
        _index: usize,
        _span: Span,
    ) -> CompileResult<bool> {
        // Ordinary semantics validate the complete batch only at finish. This
        // owned transaction therefore cannot publish an early mismatch or
        // let it mask a later child trap/abort.
        Ok(push_ordinary_comptime_call_argument(
            binding,
            argument.value().clone(),
        ))
    }

    /// A parameter's type with the call's earlier type and value arguments
    /// substituted, as call checking substitutes it: `comptime v: T` after
    /// `T = f32` takes `f32`. A declaration that does not resolve under the
    /// partial substitution leaves the argument untyped; the complete batch
    /// is validated at call preparation.
    fn comptime_call_parameter_type(
        &mut self,
        binding: &OrdinaryComptimeCallBinding,
        index: usize,
    ) -> Option<Type> {
        let declared = binding.parameter_types.get(index).copied()?;
        let (type_subst, value_subst) = ordinary_comptime_call_substitutions(binding)?;
        self.resolve_substituted_param_type(
            &binding.function,
            index,
            declared,
            &type_subst,
            &value_subst,
            binding.span,
        )
        .ok()
    }

    fn finish_comptime_call_binding(
        &mut self,
        binding: OrdinaryComptimeCallBinding,
        _span: Span,
    ) -> CompileResult<Option<OrdinaryComptimeBoundCall>> {
        Ok(finish_ordinary_comptime_call_binding(binding))
    }

    /// Finish an admitted local call after its arguments have been evaluated.
    /// Provider calls must be queried before this hook so their cached result
    /// or diagnostic remains authoritative.
    fn prepare_comptime_call(
        &mut self,
        admission: ComptimeCallAdmission<FunctionCallInfo, Spur>,
        callee_types: AHashMap<Spur, Type>,
        callee_values: AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<
        Option<
            ComptimeCallPreparation<
                ConstValue,
                Type,
                Spur,
                FileId,
                (),
                super::anon_structs::IssuedStableProducerId,
                CompileError,
                (),
            >,
        >,
    > {
        let name_key = admission.name;
        let fn_body_info = self.function_body_info(name_key);
        let Some(fn_body_info) = fn_body_info else {
            return Ok(None);
        };
        let fn_info = crate::sema::info::FunctionCallInfo::from_body(fn_body_info);
        self.validate_comptime_call_substitutions(
            name_key,
            &fn_info,
            &callee_types,
            &callee_values,
            fn_body_info.span,
        )?;
        // The callee's result position takes the substituted return type,
        // so a float literal returned by `mk(f32)` meets spec 3.12:10 at the
        // literal rather than at the enclosing `comptime` block.
        let return_type = self.resolve_substituted_return_type(
            &fn_info,
            &callee_types,
            &callee_values,
            fn_body_info.span,
        )?;
        Ok(Some(ComptimeCallPreparation::Enter {
            frame: ComptimeFrame {
                program: (),
                body: fn_body_info.body,
                name: Some(name_key),
                context: Some(fn_body_info.file_id),
                span,
                function_span: fn_body_info.span,
                type_bindings: callee_types,
                value_bindings: callee_values,
                name_bindings: AHashMap::new(),
                call_identity: None,
                expected_result: Some(return_type),
            },
            ticket: (),
        }))
    }

    pub(crate) fn validate_comptime_value_for_type(
        &mut self,
        function_name: Spur,
        param_name: Spur,
        value: ConstValue,
        expected: Type,
        span: Span,
    ) -> CompileResult<()> {
        if matches!(value, ConstValue::Aggregate(_))
            && !expected.is_copy_in_pool(self.body_type_pool())
        {
            return Err(CompileError::new(
                ErrorKind::ComptimeEvaluationFailed {
                    reason: "structural comptime values require a Copy type".to_owned(),
                },
                span,
            ));
        }
        if matches!(value, ConstValue::Aggregate(_)) {
            return self.validate_comptime_aggregate_value(&value, expected, 0, &mut 0, span);
        }
        let string_type = Some(self.get_or_create_str_struct(span)?);
        validate_comptime_value_for_type_impl(
            self.body_interner(),
            function_name,
            param_name,
            value,
            expected,
            span,
            |ty| self.format_type_name(ty),
            string_type,
            |ty| self.is_str_struct(ty),
        )
    }

    /// The value a comptime argument binds at its parameter type `expected`.
    /// A float at `f32` or `f64` is keyed by its value at that width, not by
    /// its spelling: `3`, `3.0` and `0.3e1` bind one canonical text, so they
    /// name one specialization and one type-constructor instance (RUE-2403).
    /// A float leaf of an aggregate (a struct field, an enum payload, an array
    /// element, at any depth) is keyed the same way at the leaf's own declared
    /// type, so `P { x: 0.1 }` and `P { x: 0.100000001 }` with `x: f32` bind
    /// one value (RUE-2410). Every other value binds unchanged.
    pub(crate) fn canonical_comptime_value_at(
        &self,
        value: ConstValue,
        expected: Type,
    ) -> ConstValue {
        self.canonical_comptime_value_at_depth(value, expected, 0)
    }

    fn canonical_comptime_value_at_depth(
        &self,
        value: ConstValue,
        expected: Type,
        depth: usize,
    ) -> ConstValue {
        match &value {
            ConstValue::Float(symbol) => {
                if expected != Type::F32 && expected != Type::F64 {
                    return value;
                }
                let text = self.body_interner().resolve(&symbol.spur());
                let Some(canonical) = crate::canonical_float_value_text(text, expected) else {
                    return value;
                };
                if canonical == text {
                    return value;
                }
                ConstValue::Float(rue_rir::SymbolHandle::new(
                    self.body_interner().get_or_intern(canonical),
                ))
            }
            ConstValue::Aggregate(aggregate) => {
                // An aggregate's identity is its own type, which validation
                // checks against `expected`; its leaves are keyed at the
                // field, payload and element types that type declares. The
                // value was bounded when it was built; the depth guard only
                // keeps a malformed value from recursing without end.
                if depth > crate::MAX_COMPTIME_VALUE_DEPTH {
                    return value;
                }
                let ty = aggregate.ty;
                let canonical_children = |children: &[ConstValue], types: &[Type]| {
                    let mut changed = false;
                    let rebuilt: Vec<ConstValue> = children
                        .iter()
                        .zip(types.iter())
                        .map(|(child, child_type)| {
                            let canonical = self.canonical_comptime_value_at_depth(
                                child.clone(),
                                *child_type,
                                depth + 1,
                            );
                            changed |= canonical != *child;
                            canonical
                        })
                        .collect();
                    (changed && rebuilt.len() == children.len()).then_some(rebuilt)
                };
                let kind = match (&aggregate.kind, ty.kind()) {
                    (ConstAggregateKind::Struct(values), TypeKind::Struct(id)) => {
                        let field_types: Vec<Type> = self
                            .body_type_pool()
                            .struct_def(id)
                            .fields
                            .iter()
                            .map(|field| field.ty)
                            .collect();
                        canonical_children(values, &field_types)
                            .map(|values| ConstAggregateKind::Struct(values.into()))
                    }
                    (ConstAggregateKind::Array(values), TypeKind::Array(id)) => {
                        let (element, _) = self.body_type_pool().array_def(id);
                        let element_types = vec![element; values.len()];
                        canonical_children(values, &element_types)
                            .map(|values| ConstAggregateKind::Array(values.into()))
                    }
                    (ConstAggregateKind::Enum { variant, payload }, TypeKind::Enum(id)) => {
                        let definition = self.body_type_pool().enum_def(id);
                        if *variant as usize >= definition.variant_count() {
                            return value;
                        }
                        let payload_types = definition.variant_payload(*variant as usize).to_vec();
                        canonical_children(payload, &payload_types).map(|payload| {
                            ConstAggregateKind::Enum {
                                variant: *variant,
                                payload: payload.into(),
                            }
                        })
                    }
                    _ => None,
                };
                match kind {
                    Some(kind) => ConstValue::Aggregate(Arc::new(ConstAggregate { ty, kind })),
                    None => value,
                }
            }
            _ => value,
        }
    }

    /// Rebind every float value argument of a comptime call at its
    /// (substituted) parameter type, by [`Self::canonical_comptime_value_at`],
    /// before the call is reduced or keyed. A parameter whose type does not
    /// resolve keeps its value; validation reports it.
    pub(crate) fn canonicalize_comptime_call_values(
        &mut self,
        function: &crate::sema::info::FunctionCallInfo,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &mut AHashMap<Spur, ConstValue>,
        span: Span,
    ) {
        if !callee_values
            .values()
            .any(|value| matches!(value, ConstValue::Float(_) | ConstValue::Aggregate(_)))
        {
            return;
        }
        let param_data = self.body_param_data(function.params);
        let param_names = param_data.names().to_vec();
        let param_types = param_data.types().to_vec();
        for (index, (name, declared)) in param_names.iter().zip(param_types).enumerate() {
            if !matches!(
                callee_values.get(name),
                Some(ConstValue::Float(_) | ConstValue::Aggregate(_))
            ) {
                continue;
            }
            let Ok(expected) = self.resolve_substituted_param_type(
                function,
                index,
                declared,
                callee_types,
                callee_values,
                span,
            ) else {
                continue;
            };
            let value = callee_values[name].clone();
            let value = self.canonical_comptime_value_at(value, expected);
            callee_values.insert(*name, value);
        }
    }

    /// Validate a structural argument against the complete local type shape
    /// before the comptime call is reduced.  Aggregate handles are opaque,
    /// so checking only their outer `Type` would admit malformed field counts,
    /// nested ranges, or a value whose nominal type is not Copy.
    fn validate_comptime_aggregate_value(
        &mut self,
        value: &ConstValue,
        expected: Type,
        depth: usize,
        nodes: &mut usize,
        span: Span,
    ) -> CompileResult<()> {
        if depth > crate::MAX_COMPTIME_VALUE_DEPTH {
            return Err(CompileError::new(
                ErrorKind::ComptimeEvaluationFailed {
                    reason: "structural comptime value exceeds resource limits".to_owned(),
                },
                span,
            ));
        }
        *nodes = nodes.saturating_add(1);
        if *nodes > crate::sema::MAX_COMPTIME_AGGREGATE_NODES {
            return Err(CompileError::new(
                ErrorKind::ComptimeEvaluationFailed {
                    reason: "structural comptime value exceeds resource limits".to_owned(),
                },
                span,
            ));
        }
        let ConstValue::Aggregate(aggregate) = value else {
            let valid = match value {
                ConstValue::Integer(value) => expected
                    .integer_semantics()
                    .is_some_and(|semantics| semantics.fits_i128(*value)),
                ConstValue::Bool(_) => expected == Type::BOOL,
                ConstValue::Unit => expected == Type::UNIT,
                ConstValue::Type(_) => expected == Type::COMPTIME_TYPE,
                ConstValue::Float(_) => expected.is_float(),
                ConstValue::String(_) => self.is_str_struct(expected),
                ConstValue::Function(_) | ConstValue::Module(_) => false,
                ConstValue::Aggregate(_) => unreachable!(),
            };
            if valid {
                return Ok(());
            }
            return Err(CompileError::new(
                ErrorKind::TypeMismatch {
                    expected: self.format_type_name(expected),
                    found: value.get_type().name().to_owned(),
                },
                span,
            ));
        };
        if aggregate.ty != expected {
            return Err(CompileError::new(
                ErrorKind::TypeMismatch {
                    expected: self.format_type_name(expected),
                    found: self.format_type_name(aggregate.ty),
                },
                span,
            ));
        }
        if !expected.is_copy_in_pool(self.body_type_pool()) {
            return Err(CompileError::new(
                ErrorKind::ComptimeEvaluationFailed {
                    reason: "structural comptime values require a Copy type".to_owned(),
                },
                span,
            ));
        }
        match (&aggregate.kind, expected.kind()) {
            (ConstAggregateKind::Struct(values), TypeKind::Struct(id)) => {
                let fields = self.body_type_pool().struct_def(id).fields.clone();
                if values.len() != fields.len() {
                    return Err(CompileError::new(
                        ErrorKind::ComptimeEvaluationFailed {
                            reason: "structural comptime value has the wrong field count"
                                .to_owned(),
                        },
                        span,
                    ));
                }
                for (child, field) in values.iter().zip(fields.iter()) {
                    self.validate_comptime_aggregate_value(
                        child,
                        field.ty,
                        depth + 1,
                        nodes,
                        span,
                    )?;
                }
            }
            (ConstAggregateKind::Array(values), TypeKind::Array(id)) => {
                let (element, length) = self.body_type_pool().array_def(id);
                if values.len() as u64 != length {
                    return Err(CompileError::new(
                        ErrorKind::ComptimeEvaluationFailed {
                            reason: "structural comptime value has the wrong array length"
                                .to_owned(),
                        },
                        span,
                    ));
                }
                for child in values.iter() {
                    self.validate_comptime_aggregate_value(child, element, depth + 1, nodes, span)?;
                }
            }
            (ConstAggregateKind::Enum { variant, payload }, TypeKind::Enum(id)) => {
                let definition = self.body_type_pool().enum_def(id);
                if *variant as usize >= definition.variant_count() {
                    return Err(CompileError::new(
                        ErrorKind::ComptimeEvaluationFailed {
                            reason: "structural comptime value has an invalid enum variant"
                                .to_owned(),
                        },
                        span,
                    ));
                }
                let payload_types = definition.variant_payload(*variant as usize).to_vec();
                if payload.len() != payload_types.len() {
                    return Err(CompileError::new(
                        ErrorKind::ComptimeEvaluationFailed {
                            reason: "structural comptime value has the wrong enum payload length"
                                .to_owned(),
                        },
                        span,
                    ));
                }
                for (child, child_type) in payload.iter().zip(payload_types.iter()) {
                    self.validate_comptime_aggregate_value(
                        child,
                        *child_type,
                        depth + 1,
                        nodes,
                        span,
                    )?;
                }
            }
            _ => {
                return Err(CompileError::new(
                    ErrorKind::ComptimeEvaluationFailed {
                        reason: "structural comptime value kind does not match its type".to_owned(),
                    },
                    span,
                ));
            }
        }
        Ok(())
    }

    /// Validate the complete comptime argument contract at the shared
    /// reduction boundary. Binding paths may differ, but none may reduce a
    /// body until type/value kinds, dependent declared types, and integer
    /// ranges agree with the source declaration.
    pub(crate) fn validate_comptime_call_substitutions(
        &mut self,
        function_name: Spur,
        function: &crate::sema::info::FunctionCallInfo,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<()> {
        let params = function.params;
        let param_data = self.body_param_data(params);
        let param_names = param_data.names().to_vec();
        let param_types = param_data.types().to_vec();
        let param_comptime = param_data.comptime().to_vec();
        let param_comptime_type = self.comptime_type_param_flags(function);

        let expected_type_args = param_comptime
            .iter()
            .zip(param_comptime_type.iter())
            .filter(|(is_comptime, is_type)| **is_comptime && **is_type)
            .count();
        let expected_value_args = param_comptime
            .iter()
            .zip(param_comptime_type.iter())
            .filter(|(is_comptime, is_type)| **is_comptime && !**is_type)
            .count();
        if callee_types.len() != expected_type_args || callee_values.len() != expected_value_args {
            return Err(CompileError::new(
                ErrorKind::InternalError(format!(
                    "comptime argument maps for '{}' do not match its declaration: received {}/{} type/value arguments, expected {expected_type_args}/{expected_value_args}",
                    self.body_interner().resolve(&function_name),
                    callee_types.len(),
                    callee_values.len(),
                )),
                span,
            ));
        }

        for (index, ((name, declared), is_comptime)) in param_names
            .iter()
            .zip(param_types.iter())
            .zip(param_comptime.iter())
            .enumerate()
        {
            if !is_comptime {
                continue;
            }
            if param_comptime_type[index] {
                if !callee_types.contains_key(name) {
                    return Err(CompileError::new(
                        ErrorKind::InternalError(format!(
                            "comptime type argument for '{}' is missing while reducing '{}'",
                            self.body_interner().resolve(name),
                            self.body_interner().resolve(&function_name)
                        )),
                        span,
                    ));
                }
                continue;
            }
            let value = callee_values.get(name).cloned().ok_or_else(|| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "comptime value argument for '{}' is missing while reducing '{}'",
                        self.body_interner().resolve(name),
                        self.body_interner().resolve(&function_name)
                    )),
                    span,
                )
            })?;
            let expected = self.resolve_substituted_param_type(
                function,
                index,
                *declared,
                callee_types,
                callee_values,
                span,
            )?;

            self.validate_comptime_value_for_type(function_name, *name, value, expected, span)?;
        }
        Ok(())
    }

    /// Reduce a comptime-evaluable function body under concrete substitutions.
    /// This is the shared path for type constructors and value-returning
    /// comptime functions, so it validates the argument contract once before
    /// evaluation and guards recursive reductions with the specialization
    /// depth limit (RUE-163, RUE-241, RUE-261).
    pub(crate) fn reduce_type_ctor_body(
        &mut self,
        name: Spur,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<Option<ConstValue>> {
        let Some(info) = self.function_info(name) else {
            return Ok(None);
        };
        self.reduce_admitted_comptime_call(
            ComptimeCallAdmission {
                name,
                payload: info,
            },
            callee_types,
            callee_values,
            span,
        )
    }

    /// The comptime-call admission of an associated function `S.f()` that
    /// takes no parameters and returns `type`, keyed by its member callable
    /// symbol. That symbol is the definition key the provider's canonical
    /// comptime query is reached through, exactly as a free function's
    /// symbol is, so the call reduces by the same evaluation (4.14:28,
    /// RUE-2602). Any other associated function is not admitted.
    pub(crate) fn associated_type_call_admission(
        &mut self,
        struct_id: crate::types::StructId,
        function: Spur,
        method: &super::info::MethodCallInfo,
    ) -> CompileResult<Option<ComptimeCallAdmission<FunctionCallInfo, Spur>>> {
        if method.has_self
            || method.return_type != Type::COMPTIME_TYPE
            || !self.body_param_data(method.params).names().is_empty()
        {
            return Ok(None);
        }
        let function_name = self.body_interner().resolve(&function).to_string();
        let name = self.method_symbol_handle(struct_id, &function_name, false)?;
        let owner = self.body_type_pool().struct_def(struct_id);
        Ok(Some(ComptimeCallAdmission {
            name,
            payload: FunctionCallInfo {
                params: method.params,
                return_type: method.return_type,
                returns_type: true,
                is_generic: false,
                is_pub: owner.is_pub,
                is_unchecked: false,
                is_extern: false,
                file_id: owner.file_id,
            },
        }))
    }

    /// Reduce an admitted comptime call under concrete substitutions; see
    /// [`Self::reduce_type_ctor_body`].
    pub(crate) fn reduce_admitted_comptime_call(
        &mut self,
        admission: ComptimeCallAdmission<FunctionCallInfo, Spur>,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<Option<ConstValue>> {
        let bound = OrdinaryComptimeBoundCall {
            callee_types: callee_types.clone(),
            callee_values: callee_values.clone(),
        };
        let preparation =
            <Self as ComptimeCallProtocol>::prepare_comptime_call(self, admission, bound, span)
                .map_err(super::comptime::ComptimeHostError::into_failure)?;
        let Some(preparation) = preparation else {
            return Ok(None);
        };
        match preparation {
            ComptimeCallPreparation::Memoized(outcome) => {
                outcome.into_result(|trap| self.trap_failure(trap))
            }
            ComptimeCallPreparation::Enter { frame, ticket } => ComptimeEngine::new(self)
                .evaluate_entered_frame(frame, ticket)
                .into_result(|trap| self.trap_failure(trap)),
        }
    }

    /// Record `Ctor(args...)` as the display name for an anonymous type just
    /// produced by reducing `ctor`'s body (RUE-610; see
    /// the host's constructor-display registry). Named types keep their
    /// declared names;
    /// a partial substitution records nothing rather than a wrong spelling.
    pub(crate) fn record_ctor_type_display(
        &mut self,
        ctor: Spur,
        ty: Type,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
    ) {
        // Membership in the pool's anonymous registry is the classifier, never
        // the name spelling (RUE-1050): a name-prefix test here silently broke
        // for enums when the spelling changed to `__anon_enum_…`, and a source
        // declaration is allowed to spell itself `__anon_struct_…` (RUE-125
        // reserves only `__rue_*`), so the prefix can also false-positive.
        let is_anon = match ty.kind() {
            TypeKind::Struct(id) => self.body_type_pool().is_anonymous_struct(id),
            TypeKind::Enum(id) => self.body_type_pool().is_anonymous_enum(id),
            _ => false,
        };
        if !is_anon || self.has_ctor_type_display(ty) {
            return;
        }
        if let Some(display) = self.ctor_type_display(ctor, callee_types, callee_values) {
            self.record_body_ctor_type_display(ty, display);
        }
    }

    /// The `Ctor(args...)` spelling of one constructor application, or `None`
    /// for a partial substitution or an argument with no source spelling.
    pub(crate) fn ctor_type_display(
        &self,
        ctor: Spur,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
    ) -> Option<String> {
        let fn_info = self.function_info(ctor)?;
        let param_names = self.body_param_data(fn_info.params).names().to_vec();
        let mut args: Vec<String> = Vec::with_capacity(param_names.len());
        for param in &param_names {
            if let Some(arg_ty) = callee_types.get(param) {
                args.push(self.format_type_name(*arg_ty));
            } else if let Some(value) = callee_values.get(param) {
                match value {
                    ConstValue::Integer(i) => args.push(i.to_string()),
                    ConstValue::Bool(b) => args.push(b.to_string()),
                    ConstValue::Type(t) => args.push(self.format_type_name(*t)),
                    _ => return None,
                }
            } else {
                return None;
            }
        }
        let source_name = self.source_function_name(ctor);
        Some(format!(
            "{}({})",
            self.body_interner().resolve(&source_name),
            args.join(", ")
        ))
    }

    /// Pre-resolve `let`-bound compile-time type aliases in a function body,
    /// before HM inference runs (RUE-170, RUE-164).
    ///
    /// A binding like `let P = F();` (where `F` returns `type`) only gets a
    /// concrete type during sema's analysis pass, but inference runs first.
    /// This walk evaluates those initializers eagerly so uses of `P` as a type
    /// name (`P { ... }`, `let p: P = ...`, or a method receiver) follow the
    /// same constraint paths as named structs.
    ///
    /// The walk is opportunistic: initializers that can't be evaluated at
    /// compile time are simply skipped (sema diagnoses them later). The
    /// result is keyed by the binding's own `Alloc` instruction, and the
    /// evaluation environment is block-scoped (RUE-530): an alias is visible
    /// to later initializers in its block and its nested blocks, then
    /// unwound — so sibling-branch aliases sharing a name don't collide, and
    /// a shadowed alias is restored when the shadow's block ends. The
    /// constraint generator replays the same scoping live via
    /// `ConstraintGenerator::enter_scope`/`exit_scope`.
    ///
    /// `type_subst` / `value_subst` carry the enclosing comptime parameter
    /// substitutions (specialized generic bodies), so aliases like
    /// `let P = Pair(T)` resolve. Discovered aliases also feed back into the
    /// evaluation environment, so chains (`let Q = Wrap(P)`) resolve too.
    ///
    /// The same walk pre-resolves every `let` annotation that names a fixed
    /// string `Str(N)` (3.7:49), directly or as an array element or pointee.
    /// Inference resolves an annotation only from its own nominal facts, and
    /// `Str(N)` is a value-parameterized builtin that only semantic type
    /// resolution mints; without the concrete identity, inference typed such a
    /// binding by its initializer, so `let c: Str(8) = "..."` stayed an
    /// unbound string-literal variable that a later `StrBuf` parameter claimed
    /// (RUE-2211) and `let s: Str(1) = word` never compared the annotation to
    /// the `str` initializer (RUE-2178).
    pub(crate) fn precompute_comptime_type_locals(
        &mut self,
        body: InstRef,
        type_subst: Option<&AHashMap<Spur, Type>>,
        value_subst: Option<&AHashMap<Spur, ConstValue>>,
        runtime_params: &[Spur],
        attribution_enabled: bool,
    ) -> CompileResult<(PrecomputedTypeLocals, ComptimePrecomputeAttribution)> {
        let mut attribution = ComptimePrecomputeAttribution {
            enabled: attribution_enabled,
            ..ComptimePrecomputeAttribution::default()
        };
        let inline_heads = self.inline_ctor_head_candidates(body, &mut attribution)?;
        let mut discovered = PrecomputedTypeLocals::default();
        let mut scope = WalkScope {
            types: type_subst.cloned().unwrap_or_default(),
            values: value_subst.cloned().unwrap_or_default(),
            runtime: runtime_params.iter().copied().collect(),
            ..WalkScope::default()
        };
        let mut root_frame = Vec::new();
        self.walk_comptime_type_locals(
            body,
            &inline_heads,
            &mut discovered,
            &mut scope,
            &mut root_frame,
            false,
            &mut attribution,
        )?;
        Ok((discovered, attribution))
    }

    /// The inline type-constructor heads (`F(args).Variant(..)`,
    /// `F(args) { .. }`; RUE-596, spec 4.14:23) reachable from this body,
    /// which [`walk_comptime_type_locals`] pre-reduces to their concrete
    /// struct/enum types before HM inference runs (RUE-599).
    ///
    /// The constraint generator has no comptime interpreter, so an inline
    /// head left the construction's arguments unconstrained — an integer
    /// payload literal then defaulted to `i32` and could no longer satisfy a
    /// wider declared payload type (`Result(i64, i32).Ok(41)` → E0206), even
    /// though the bound-alias form (`let R = Result(i64, i32); R.Ok(41)`)
    /// typed it correctly. The reductions are keyed by the head's own
    /// `InstRef` for the generator to look up.
    ///
    /// The scan follows only instructions reachable from this body and stops
    /// at nested declaration owners. A module RIR contains every body in that
    /// source file; scanning that whole arena once per body would multiply
    /// unrelated work by the number of declarations in the module. The walk
    /// visits a superset of the scanned instructions, so it meets every
    /// candidate.
    ///
    /// [`walk_comptime_type_locals`]: Self::walk_comptime_type_locals
    fn inline_ctor_head_candidates(
        &mut self,
        body: InstRef,
        attribution: &mut ComptimePrecomputeAttribution,
    ) -> CompileResult<AHashSet<InstRef>> {
        // The body RIR index walk already censused the whole arena for these
        // shapes. Zero occurrences anywhere proves the reachability scan below
        // — whose candidates are a subset of the arena's — would collect
        // nothing, so the common candidate-free body skips the scan outright.
        if self.body_inline_ctor_head_candidates() == 0 {
            return Ok(AHashSet::new());
        }
        // A head is the receiver of a `.NAME(..)` or `.NAME` path whose
        // receiver is itself a call (`F(args).Ok(x)`, `F(args).None`, or
        // module-qualified `m.F(args).Ok(x)`, which RIR spells as a nested
        // MethodCall), or a struct literal's explicit `ctor_head`. Runtime
        // shapes like `foo(x).bar()` and `foo(x).field` are collected too but
        // fail the reduction cheaply
        // (the comptime engine rejects callees with runtime parameters).
        let (candidates, scan) = inline_ctor_head_candidates_with_work_checked(
            self.body_rir_ref(),
            body,
            attribution.enabled,
            || self.check_canceled(),
        )?;
        if attribution.enabled {
            attribution.inline_scan_bodies += 1;
            attribution.inline_scan_pops += scan.pops;
            attribution.inline_scan_child_edges += scan.child_edges;
            attribution.inline_raw_candidates += scan.raw_candidates;
            attribution.inline_final_candidates += candidates.len() as u64;
        }
        Ok(candidates.into_iter().collect())
    }

    /// In-order walk over the current body's expressions for
    /// [`precompute_comptime_type_locals`], stopping at declaration bodies.
    ///
    /// `frame` is the innermost enclosing block's undo list: each alias
    /// discovered in that block records the name's previous binding there,
    /// and the block arm unwinds its frame (in reverse, RUE-522-style) when
    /// its statements are done, restoring `eval_types` to the enclosing
    /// scope's view.
    ///
    /// A `let` whose initializer names a module (`let m = @import("x.rue")`,
    /// `let m = lib`) binds `m` in `eval_types` as that module's type, the
    /// module in `local_modules` resolved by the same walk the generic-call
    /// gate uses. Type resolution and the comptime engine resolve a path
    /// rooted at a module-typed binding from that module, so `let b: m.S`
    /// and the heads `m.Option(u64)` and `let T = m.Option(u64)` reduce here
    /// as they do through a file-level `const m` (10.4:1, RUE-2426).
    ///
    /// Each inline constructor head in `inline_heads` is reduced when the walk
    /// reaches it, under the aliases and modules in scope there. Reducing
    /// heads afterwards through a name-flattened view let a same-named
    /// binding elsewhere in the body stand in for the one in scope, so
    /// `let m = b; { let m = a; } m.P(u64).V(3)` typed the payload from
    /// `a` (RUE-2426).
    #[allow(clippy::too_many_arguments)]
    fn walk_comptime_type_locals(
        &mut self,
        inst_ref: InstRef,
        inline_heads: &AHashSet<InstRef>,
        discovered: &mut PrecomputedTypeLocals,
        scope: &mut WalkScope,
        frame: &mut Vec<WalkFrameEntry>,
        in_comptime: bool,
        attribution: &mut ComptimePrecomputeAttribution,
    ) -> CompileResult<()> {
        self.check_canceled()?;
        if attribution.enabled {
            attribution.alias_nodes_visited += 1;
        }
        if inline_heads.contains(&inst_ref) {
            let started = attribution.enabled.then(Instant::now);
            if attribution.enabled {
                attribution.inline_eval_attempts += 1;
            }
            let result = self.try_evaluate_const_with_subst(
                inst_ref,
                &scope.types,
                &scope.values,
                &scope.runtime,
            );
            if let Some(started) = started {
                attribution.eval_provider_ns = attribution
                    .eval_provider_ns
                    .saturating_add(elapsed_ns(started));
            }
            if let Some(ConstValue::Type(ty)) = result
                && (ty.is_enum() || ty.as_struct().is_some())
            {
                if attribution.enabled {
                    attribution.inline_type_successes += 1;
                }
                discovered.inline_ctor_head_types.insert(inst_ref, ty);
            }
        }
        // A repeat count naming a `comptime` block's `let` has a value only
        // at compile time. Give inference that count where this walk is sure
        // of it, so the repeat is an array of its element at that length and
        // its element is typed by its uses, as with a literal count (4.14:27,
        // RUE-2542).
        if in_comptime
            && let InstData::ArrayRepeat {
                count: rue_rir::RepeatCount::Named(symbol),
                ..
            } = &self.body_rir_ref().get(inst_ref).data
            && !scope.runtime.contains(symbol)
            && !scope.types.contains_key(symbol)
            && let Some(length) = scope
                .values
                .get(symbol)
                .and_then(ConstValue::as_int_value)
                .and_then(|value| u64::try_from(value).ok())
        {
            discovered.local_repeat_counts.insert(inst_ref, length);
        }
        match &self.body_rir_ref().get(inst_ref).data {
            InstData::Block { instructions } => {
                let instructions = instructions.clone();
                let statement_count = self.body_rir_ref().block_inst_count(&instructions);
                let mut inner_frame = Vec::new();
                if attribution.enabled {
                    attribution.alias_block_statements += statement_count as u64;
                }
                for index in 0..statement_count {
                    let stmt = self
                        .body_rir_ref()
                        .block_inst(&instructions, index)
                        .expect("the statement count came from this block payload");
                    self.walk_comptime_type_locals(
                        stmt,
                        inline_heads,
                        discovered,
                        scope,
                        &mut inner_frame,
                        in_comptime,
                        attribution,
                    )?;
                }
                scope.unwind(inner_frame);
            }
            InstData::Alloc {
                name,
                init,
                ty,
                is_mut,
                ..
            } => {
                if attribution.enabled {
                    attribution.alias_allocations_examined += 1;
                }
                let (name, init, annotation, is_mut) = (*name, *init, *ty, *is_mut);
                let mut annotated = None;
                if let Some(annotation) = annotation {
                    // Resolved under the aliases and comptime values in
                    // scope at this statement, exactly as semantic analysis
                    // will resolve it again; an annotation that does not
                    // resolve here is left for that pass to report.
                    let span = self.body_rir_ref().get(inst_ref).span;
                    // A runtime binding in scope shadows a same-named
                    // `const` in a length, as semantic analysis will hold
                    // it (RUE-2446); such an annotation gives no hint.
                    let shadowing =
                        self.names_in_type_syntax(annotation, |name| scope.runtime.contains(&name));
                    annotated = self
                        .resolve_rir_type_under_runtime_bindings(
                            annotation,
                            &scope.types,
                            &scope.values,
                            shadowing.as_ref(),
                            span,
                        )
                        // A callback cannot annotate a local. Leave it to the
                        // position check in analyze_alloc rather than masking
                        // its E0214 with an initializer type mismatch.
                        .filter(|resolved| !resolved.is_function());
                    if annotated.is_none() && in_comptime {
                        annotated = self
                            .comptime_array_annotation_at_literal(annotation, init, scope, span);
                    }
                    if let Some(resolved) = annotated {
                        discovered.local_annotations.insert(inst_ref, resolved);
                    }
                }
                self.walk_comptime_type_locals(
                    init,
                    inline_heads,
                    discovered,
                    scope,
                    frame,
                    in_comptime,
                    attribution,
                )?;
                if let Some(name) = name {
                    self.bind_local_module(inst_ref, &mut scope.modules);
                    if let Some(Some(module)) = scope.modules.lookup(name) {
                        frame.push(scope.hide(name));
                        scope.types.insert(name, Type::new_module(module));
                        return Ok(());
                    }
                    let alias = if initializer_may_evaluate_to_type_with_bindings(
                        self.body_rir_ref(),
                        init,
                        &scope.runtime,
                    ) {
                        let started = attribution.enabled.then(Instant::now);
                        if attribution.enabled {
                            attribution.alias_filter_accepts += 1;
                            attribution.alias_eval_attempts += 1;
                        }
                        let result = self.try_eval_type_alias_init(
                            init,
                            &scope.types,
                            &scope.values,
                            &scope.runtime,
                        );
                        if let Some(started) = started {
                            attribution.eval_provider_ns = attribution
                                .eval_provider_ns
                                .saturating_add(elapsed_ns(started));
                            attribution.alias_type_successes += u64::from(result.is_some());
                        }
                        result
                    } else {
                        if attribution.enabled {
                            attribution.alias_filter_skips += 1;
                        }
                        None
                    };
                    // An immutable `let` of a `comptime` block is a
                    // compile-time value the block's later annotations and
                    // lengths read (spec 4.14:27); evaluate it as the block
                    // will, so a length naming it resolves at its value
                    // rather than at a shadowed `const` or not at all
                    // (RUE-2446). Only a value known to be the one the block
                    // binds is taken; anything else stays a runtime binding
                    // and gives no hint.
                    let comptime_value = if alias.is_none() && in_comptime && !is_mut {
                        self.comptime_local_integer(init, annotated, scope)
                    } else {
                        None
                    };
                    frame.push(scope.hide(name));
                    if let Some(ty) = alias {
                        discovered.aliases.insert(inst_ref, ty);
                        scope.types.insert(name, ty);
                    } else if let Some((value, declared)) = comptime_value {
                        scope.values.insert(name, ConstValue::Integer(value));
                        if let Some(declared) = declared {
                            scope.integer_locals.insert(name, declared);
                        }
                    } else {
                        scope.runtime.insert(name);
                        if in_comptime {
                            scope.unevaluated_comptime_locals.insert(name);
                        }
                    }
                }
            }
            InstData::Comptime { expr } => {
                let expr = *expr;
                self.walk_comptime_type_locals(
                    expr,
                    inline_heads,
                    discovered,
                    scope,
                    frame,
                    true,
                    attribution,
                )?;
            }
            InstData::Match { arms, .. } => {
                // A match arm's payload binders scope over its body and hide
                // every same-named binding outside it, as a `let` does: an
                // outer alias, comptime value, block local or `const` (spec
                // 4.7, RUE-2446). They are runtime bindings for the walk.
                let arms = self
                    .body_rir_ref()
                    .match_arms(arms)
                    .iter()
                    .map(|(pattern, body)| {
                        let mut binders = Vec::new();
                        collect_pattern_binders(&pattern, &mut binders);
                        (binders, body)
                    })
                    .collect::<Vec<_>>();
                // The scrutinee and every pattern's own operands (a module
                // root, an inline constructor head) are outside the arms.
                let mut children = Vec::new();
                self.body_rir_ref()
                    .child_instructions(inst_ref, &mut children);
                for child in children {
                    if arms.iter().any(|(_, body)| *body == child) {
                        continue;
                    }
                    self.walk_comptime_type_locals(
                        child,
                        inline_heads,
                        discovered,
                        scope,
                        frame,
                        in_comptime,
                        attribution,
                    )?;
                }
                for (binders, body) in arms {
                    let mut arm_frame = Vec::with_capacity(binders.len());
                    for binder in binders {
                        scope.modules.bind(binder, None);
                        arm_frame.push(scope.hide(binder));
                        scope.runtime.insert(binder);
                        if in_comptime {
                            scope.unevaluated_comptime_locals.insert(binder);
                        }
                    }
                    self.walk_comptime_type_locals(
                        body,
                        inline_heads,
                        discovered,
                        scope,
                        &mut arm_frame,
                        in_comptime,
                        attribution,
                    )?;
                    scope.unwind(arm_frame);
                }
            }
            // Each declaration body has its own inference pass and lexical
            // environment; it must not inherit this body's local annotations.
            InstData::FnDecl { .. } | InstData::DropFnDecl { .. } => {}
            _ => {
                // A block can occur in any expression position, including a
                // call argument, a return value, or a loop condition. Use the
                // canonical operand traversal so those annotations participate
                // before literal types are defaulted by inference.
                let mut children = Vec::new();
                self.body_rir_ref()
                    .child_instructions(inst_ref, &mut children);
                for child in children {
                    self.walk_comptime_type_locals(
                        child,
                        inline_heads,
                        discovered,
                        scope,
                        frame,
                        in_comptime,
                        attribution,
                    )?;
                }
            }
        }
        Ok(())
    }

    /// The integer a `comptime` block's immutable `let` binds, with its
    /// declared type, when the walk can be sure of the value the block will
    /// bind. Its type is the `let`'s integer annotation, or `i32` without
    /// one, and the value must fit it. An annotated `let` may read only
    /// block locals annotated with that same type, and an unannotated one
    /// none at all, so the evaluator's untyped arithmetic agrees with the
    /// block's typed arithmetic. Anything else (a mutable binding, an
    /// operand of another or an inferred width, an overflow, a non-integer)
    /// is left to the block's own evaluation and its diagnostics.
    fn comptime_local_integer(
        &mut self,
        init: InstRef,
        annotated: Option<Type>,
        scope: &WalkScope,
    ) -> Option<(i128, Option<Type>)> {
        let semantics = annotated.unwrap_or(Type::I32).integer_semantics()?;
        if !self.reads_only_integer_locals_of(init, annotated, scope) {
            return None;
        }
        let value = self
            .try_eval_comptime_local_init(init, &scope.types, &scope.values, &scope.runtime)?
            .as_int_value()?;
        semantics.fits_i128(value).then_some((value, annotated))
    }

    /// The type of a `comptime` block's `let a: [T; n] = [e0, .., ek]` whose
    /// lengths the walk could not resolve, at the lengths its array literal
    /// initializer spells. Each named length, at any depth, is bound to the
    /// element count of the literal at that depth, so inference checks the
    /// elements against `T` and types the binding's uses at it, as for
    /// lengths the walk knows (4.14:26, 4.14:27). Only the lengths are
    /// assumed: the block's own evaluation resolves each name and reports a
    /// negative one (7.1:33) or one the literal does not fill (7.1:4), so a
    /// program accepted with the assumed lengths binds the array at exactly
    /// those lengths (RUE-2546). A literal whose shape does not follow the
    /// annotation's nesting, or a length naming a type or a runtime binding,
    /// gives no hint; the evaluation reports it.
    fn comptime_array_annotation_at_literal(
        &mut self,
        annotation: rue_rir::RirTypeSyntaxRef,
        init: InstRef,
        scope: &WalkScope,
        span: Span,
    ) -> Option<Type> {
        let mut assumed = AHashMap::new();
        self.assume_literal_lengths(annotation, init, scope, &mut assumed)?;
        if assumed.is_empty() {
            return None;
        }
        let mut values = scope.values.clone();
        for (name, length) in &assumed {
            values.insert(*name, ConstValue::Integer(*length));
        }
        let shadowing = self.names_in_type_syntax(annotation, |other| {
            !assumed.contains_key(&other) && scope.runtime.contains(&other)
        });
        self.resolve_rir_type_under_runtime_bindings(
            annotation,
            &scope.types,
            &values,
            shadowing.as_ref(),
            span,
        )
        .filter(|resolved| !resolved.is_function())
    }

    /// Walk the array type `syntax` alongside the array literal `literal`,
    /// recording in `assumed` the element count at each depth whose length
    /// is a name the walk holds no valid length for. `None` when the
    /// literal's shape does not follow the annotation's (a non-literal or
    /// ragged level under a named length), when one name would take two
    /// lengths, or when a length names a type or a runtime binding. A
    /// non-literal element below the top level is skipped.
    fn assume_literal_lengths(
        &self,
        syntax: rue_rir::RirTypeSyntaxRef,
        literal: InstRef,
        scope: &WalkScope,
        assumed: &mut AHashMap<Spur, i128>,
    ) -> Option<()> {
        let arena = self.body_rir_ref().type_syntax();
        let Some(rue_rir::RirTypeSyntaxNode::Array { element, length }) = arena.node(syntax) else {
            return Some(());
        };
        let (element, length) = (*element, *length);
        let InstData::ArrayInit { elements } = &self.body_rir_ref().get(literal).data else {
            // Lengths that are all literals need no literal to read them from.
            return (!self.has_named_array_length(syntax)).then_some(());
        };
        let elements = self.body_rir_ref().array_elements(elements).to_vec();
        if let Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) = arena.node(length) {
            let name = *arena.symbol(*symbol)?;
            // A type, or a binding the evaluation holds at run time, is not
            // a length: the evaluation reports it (RUE-2446).
            if scope.types.contains_key(&name)
                || (scope.runtime.contains(&name)
                    && !scope.unevaluated_comptime_locals.contains(&name))
            {
                return None;
            }
            let known = scope
                .values
                .get(&name)
                .and_then(ConstValue::as_int_value)
                .is_some_and(|value| value >= 0);
            if !known {
                let count = elements.len() as i128;
                if *assumed.entry(name).or_insert(count) != count {
                    return None;
                }
            }
        }
        // Every literal element at this depth must follow the element type's
        // own nesting; an empty literal leaves nothing to read it from. A
        // non-literal element gives no lengths, and the evaluation checks its
        // length against the one its literal siblings fix (E0901); a name no
        // sibling fixes stays unresolved, so no hint is given.
        for element_literal in elements {
            if !matches!(
                self.body_rir_ref().get(element_literal).data,
                InstData::ArrayInit { .. }
            ) {
                continue;
            }
            self.assume_literal_lengths(element, element_literal, scope, assumed)?;
        }
        Some(())
    }

    /// Whether an array type in `syntax` has a named length.
    fn has_named_array_length(&self, syntax: rue_rir::RirTypeSyntaxRef) -> bool {
        let arena = self.body_rir_ref().type_syntax();
        let mut pending = vec![syntax];
        while let Some(reference) = pending.pop() {
            if let Some(rue_rir::RirTypeSyntaxNode::Array { length, .. }) = arena.node(reference)
                && let Some(rue_rir::RirTypeSyntaxNode::Named(_)) = arena.node(*length)
            {
                return true;
            }
            arena.visit_child_references(reference, |child| pending.push(child));
        }
        false
    }

    /// Whether every name `init` reads is a block local this walk bound with
    /// the integer annotation `ty`; with no `ty`, whether it reads none.
    fn reads_only_integer_locals_of(
        &self,
        init: InstRef,
        ty: Option<Type>,
        scope: &WalkScope,
    ) -> bool {
        let mut pending = vec![init];
        let mut children = Vec::new();
        while let Some(inst) = pending.pop() {
            match &self.body_rir_ref().get(inst).data {
                InstData::VarRef { name, .. } => {
                    if ty.is_none() || scope.integer_locals.get(name) != ty.as_ref() {
                        return false;
                    }
                }
                InstData::Block { .. } | InstData::Alloc { .. } | InstData::Match { .. } => {
                    return false;
                }
                _ => {}
            }
            children.clear();
            self.body_rir_ref().child_instructions(inst, &mut children);
            pending.extend(children.iter().copied());
        }
        true
    }

    /// Evaluate the initializer of a `comptime` block's `let` through the
    /// canonical evaluator, as the block itself will.
    fn try_eval_comptime_local_init(
        &mut self,
        init: InstRef,
        eval_types: &AHashMap<Spur, Type>,
        eval_values: &AHashMap<Spur, ConstValue>,
        runtime_bindings: &AHashSet<Spur>,
    ) -> Option<ConstValue> {
        let mut env = ComptimeEnv::with_subst(eval_types, eval_values);
        env.canonical_identity = self.active_anonymous_producer().cloned();
        env.runtime_local_names = runtime_bindings.clone();
        env.defining_file = Some(self.body_rir_ref().get(init).span.file_id);
        self.eval_const_expr(init, &mut env).ok().flatten()
    }

    /// Evaluate a `let` initializer as a compile-time type value, if it is
    /// one. Handles calls to type-returning functions (`F()`, `Pair(i32)`,
    /// `FixedBuffer(8)` — mirroring `analyze_call`'s implicit-comptime gate)
    /// and direct type expressions (`let P = Q;`, `let P = struct { .. };`).
    /// Returns `None` for anything else.
    fn try_eval_type_alias_init(
        &mut self,
        init: InstRef,
        eval_types: &AHashMap<Spur, Type>,
        eval_values: &AHashMap<Spur, ConstValue>,
        runtime_bindings: &AHashSet<Spur>,
    ) -> Option<Type> {
        // `eval_const_expr`'s `Call` arm reduces type-function calls
        // compositionally (including nested/delegating ones), so a single
        // evaluation of the initializer handles `let P = Q;`,
        // `let P = struct { .. };`, and `let P = Pair(i32);` alike (RUE-251).
        let mut env = ComptimeEnv::with_subst(eval_types, eval_values);
        env.canonical_identity = self.active_anonymous_producer().cloned();
        env.runtime_local_names = runtime_bindings.clone();
        env.defining_file = Some(self.body_rir_ref().get(init).span.file_id);
        match self.eval_const_expr(init, &mut env).ok().flatten() {
            Some(ConstValue::Type(t)) => Some(t),
            _ => None,
        }
    }
}

/// The lexical state of the pre-inference walk at one point of a body.
#[derive(Default)]
struct WalkScope {
    /// Comptime type aliases, local modules and type substitutions.
    types: AHashMap<Spur, Type>,
    /// Comptime value substitutions and `comptime` block locals.
    values: AHashMap<Spur, ConstValue>,
    /// Names bound to a runtime value.
    runtime: AHashSet<Spur>,
    /// `let`s in scope, with the module each one names.
    modules: LocalModuleScope,
    /// The declared integer type of each annotated `comptime` block local in
    /// `values`.
    integer_locals: AHashMap<Spur, Type>,
    /// The `let`s of a `comptime` block in `runtime` only because the walk
    /// could not evaluate them: compile-time values the block's own
    /// evaluation binds, unlike the other names in `runtime`.
    unevaluated_comptime_locals: AHashSet<Spur>,
}

/// One binding the pre-inference walk saved to restore when its scope ends.
struct WalkFrameEntry {
    name: Spur,
    old_type: Option<Type>,
    was_runtime: bool,
    old_value: Option<ConstValue>,
    old_integer_local: Option<Type>,
    was_unevaluated_comptime_local: bool,
}

impl WalkScope {
    /// Hide every binding of `name` for a new one and record how to restore
    /// it. The caller has already bound `name` in `modules`.
    fn hide(&mut self, name: Spur) -> WalkFrameEntry {
        WalkFrameEntry {
            name,
            old_type: self.types.remove(&name),
            was_runtime: self.runtime.remove(&name),
            old_value: self.values.remove(&name),
            old_integer_local: self.integer_locals.remove(&name),
            was_unevaluated_comptime_local: self.unevaluated_comptime_locals.remove(&name),
        }
    }

    /// Restore the bindings a scope's frame hid, innermost first.
    fn unwind(&mut self, frame: Vec<WalkFrameEntry>) {
        for entry in frame.into_iter().rev() {
            let name = entry.name;
            self.modules.unbind(name);
            restore(&mut self.types, name, entry.old_type);
            restore(&mut self.values, name, entry.old_value);
            restore(&mut self.integer_locals, name, entry.old_integer_local);
            if entry.was_unevaluated_comptime_local {
                self.unevaluated_comptime_locals.insert(name);
            } else {
                self.unevaluated_comptime_locals.remove(&name);
            }
            if entry.was_runtime {
                self.runtime.insert(name);
            } else {
                self.runtime.remove(&name);
            }
        }
    }
}

fn restore<V>(map: &mut AHashMap<Spur, V>, name: Spur, old: Option<V>) {
    match old {
        Some(value) => map.insert(name, value),
        None => map.remove(&name),
    };
}

/// Every name a match pattern binds: a payload binder, recursively through
/// nested variant patterns, or a struct pattern's hidden local.
fn collect_pattern_binders(pattern: &rue_rir::RirPatternView<'_>, out: &mut Vec<Spur>) {
    match pattern {
        rue_rir::RirPatternView::Path { elements, .. } => {
            for element in elements.iter() {
                match element {
                    rue_rir::RirPatternElementView::Binding(name) => out.push(name),
                    rue_rir::RirPatternElementView::Nested(nested) => {
                        collect_pattern_binders(&nested, out);
                    }
                }
            }
        }
        rue_rir::RirPatternView::Struct { local, .. } => out.push(*local),
        rue_rir::RirPatternView::Wildcard(_)
        | rue_rir::RirPatternView::Int { .. }
        | rue_rir::RirPatternView::Bool(..) => {}
    }
}

/// The `let` bindings a body's pre-inference walk resolved, keyed by the
/// binding's `Alloc` instruction (see `precompute_comptime_type_locals`).
#[derive(Debug, Default, Clone)]
pub(crate) struct PrecomputedTypeLocals {
    /// Comptime type aliases (`let P = F();`): the aliased concrete type.
    pub(crate) aliases: AHashMap<InstRef, Type>,
    /// Local annotations resolved in their lexical and specialization context:
    /// the concrete expected type for the binding's initializer.
    pub(crate) local_annotations: AHashMap<InstRef, Type>,
    /// Inline type-constructor heads reduced in their lexical scope, keyed
    /// by the head instruction (see `inline_ctor_head_candidates`).
    pub(crate) inline_ctor_head_types: AHashMap<InstRef, Type>,
    /// Repeat counts that name a `comptime` block's `let`, keyed by the
    /// repeat instruction: the count the block binds, when the walk is sure
    /// of it.
    pub(crate) local_repeat_counts: AHashMap<InstRef, u64>,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ComptimePrecomputeAttribution {
    enabled: bool,
    pub(crate) eval_provider_ns: u64,
    pub(crate) alias_nodes_visited: u64,
    pub(crate) alias_block_statements: u64,
    pub(crate) alias_allocations_examined: u64,
    pub(crate) alias_filter_accepts: u64,
    pub(crate) alias_filter_skips: u64,
    pub(crate) alias_eval_attempts: u64,
    pub(crate) alias_type_successes: u64,
    pub(crate) inline_scan_pops: u64,
    pub(crate) inline_scan_child_edges: u64,
    pub(crate) inline_scan_bodies: u64,
    pub(crate) inline_raw_candidates: u64,
    pub(crate) inline_final_candidates: u64,
    pub(crate) inline_eval_attempts: u64,
    pub(crate) inline_type_successes: u64,
}

impl ComptimePrecomputeAttribution {
    pub(crate) fn accrue(&mut self, other: Self) {
        self.enabled |= other.enabled;
        self.eval_provider_ns = self.eval_provider_ns.saturating_add(other.eval_provider_ns);
        self.alias_nodes_visited += other.alias_nodes_visited;
        self.alias_block_statements += other.alias_block_statements;
        self.alias_allocations_examined += other.alias_allocations_examined;
        self.alias_filter_accepts += other.alias_filter_accepts;
        self.alias_filter_skips += other.alias_filter_skips;
        self.alias_eval_attempts += other.alias_eval_attempts;
        self.alias_type_successes += other.alias_type_successes;
        self.inline_scan_pops += other.inline_scan_pops;
        self.inline_scan_child_edges += other.inline_scan_child_edges;
        self.inline_scan_bodies += other.inline_scan_bodies;
        self.inline_raw_candidates += other.inline_raw_candidates;
        self.inline_final_candidates += other.inline_final_candidates;
        self.inline_eval_attempts += other.inline_eval_attempts;
        self.inline_type_successes += other.inline_type_successes;
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct InlineCtorScanWork {
    pops: u64,
    child_edges: u64,
    raw_candidates: u64,
}

/// This one-sided shape filter excludes names already known to be runtime
/// bindings in the current lexical scope. Such a name
/// cannot evaluate to a type, while an unresolved/file-level name must remain
/// a candidate because the evaluator may resolve it through semantic facts.
pub(super) fn initializer_may_evaluate_to_type_with_bindings(
    rir: &rue_rir::Rir,
    inst_ref: InstRef,
    runtime_bindings: &AHashSet<Spur>,
) -> bool {
    match &rir.get(inst_ref).data {
        InstData::AnonStructType { .. }
        | InstData::AnonEnumType { .. }
        | InstData::TypeConst { .. }
        | InstData::Call { .. } => true,
        // A dotted head reduces to a type only through a module or type
        // binding, so its receiver spine must bottom out at a `VarRef` that a
        // runtime binding does not shadow (spec 4.14:6). A call result, an
        // index, or a runtime local's member is a genuine runtime value; the
        // evaluator would return non-evaluable for it, so skip the evaluation.
        InstData::MethodCall { receiver, .. } => {
            spine_root_names_unshadowed_binding(rir, *receiver, runtime_bindings)
        }
        InstData::FieldGet { .. } => {
            spine_root_names_unshadowed_binding(rir, inst_ref, runtime_bindings)
        }
        InstData::VarRef { name, .. } => !runtime_bindings.contains(name),
        InstData::Comptime { expr } => {
            initializer_may_evaluate_to_type_with_bindings(rir, *expr, runtime_bindings)
        }
        InstData::ArrayRepeat { value, .. } => {
            initializer_may_evaluate_to_type_with_bindings(rir, *value, runtime_bindings)
        }
        InstData::Block { instructions } => {
            let count = rir.block_inst_count(instructions);
            count != 0
                && initializer_may_evaluate_to_type_with_bindings(
                    rir,
                    rir.block_inst(instructions, count - 1)
                        .expect("the tail index came from this block payload"),
                    runtime_bindings,
                )
        }
        InstData::Branch {
            then_block,
            else_block,
            ..
        } => {
            initializer_may_evaluate_to_type_with_bindings(rir, *then_block, runtime_bindings)
                || else_block.is_some_and(|else_block| {
                    initializer_may_evaluate_to_type_with_bindings(
                        rir,
                        else_block,
                        runtime_bindings,
                    )
                })
        }
        InstData::Match { arms, .. } => rir.match_arms(arms).iter().any(|(_, body)| {
            initializer_may_evaluate_to_type_with_bindings(rir, body, runtime_bindings)
        }),
        _ => false,
    }
}

/// Whether a dotted receiver spine could still name a module, type, or
/// constant binding: it must be a chain of member accesses bottoming out at a
/// `VarRef` whose name no runtime binding shadows (spec 4.14:6), or at an
/// intrinsic, which no binding can shadow and which roots a module path when
/// it is an inline `@import("path")` (RUE-2439). This mirrors the reachability
/// requirement of the evaluator's own qualified-call walk, which rejects every
/// other receiver shape (and any other intrinsic root) as a runtime call.
fn spine_root_names_unshadowed_binding(
    rir: &rue_rir::Rir,
    mut cursor: InstRef,
    runtime_bindings: &AHashSet<Spur>,
) -> bool {
    loop {
        match &rir.get(cursor).data {
            InstData::VarRef { name, .. } => return !runtime_bindings.contains(name),
            InstData::Intrinsic { .. } => return true,
            InstData::FieldGet { base, .. } => cursor = *base,
            _ => return false,
        }
    }
}

#[cfg(test)]
pub(super) fn inline_ctor_head_candidates(rir: &rue_rir::Rir, body: InstRef) -> Vec<InstRef> {
    inline_ctor_head_candidates_with_work(rir, body, false).0
}

#[cfg(test)]
fn inline_ctor_head_candidates_with_work(
    rir: &rue_rir::Rir,
    body: InstRef,
    attribution_enabled: bool,
) -> (Vec<InstRef>, InlineCtorScanWork) {
    inline_ctor_head_candidates_with_work_checked(rir, body, attribution_enabled, || Ok(()))
        .expect("the no-op inline constructor scan cannot be canceled")
}

fn inline_ctor_head_candidates_with_work_checked<F>(
    rir: &rue_rir::Rir,
    body: InstRef,
    attribution_enabled: bool,
    mut check_canceled: F,
) -> CompileResult<(Vec<InstRef>, InlineCtorScanWork)>
where
    F: FnMut() -> CompileResult<()>,
{
    let mut pending = vec![body];
    let mut candidates = Vec::new();
    let mut work = InlineCtorScanWork::default();

    while let Some(current) = pending.pop() {
        check_canceled()?;
        if attribution_enabled {
            work.pops += 1;
        }
        if current != body
            && matches!(
                rir.get(current).data,
                InstData::FnDecl { .. }
                    | InstData::DropFnDecl { .. }
                    | InstData::StructDecl { .. }
                    | InstData::EnumDecl { .. }
                    | InstData::AnonStructType { .. }
                    | InstData::AnonEnumType { .. }
            )
        {
            continue;
        }

        match rir.get(current).data {
            InstData::MethodCall { receiver, .. } => {
                if matches!(
                    rir.get(receiver).data,
                    InstData::Call { .. } | InstData::MethodCall { .. }
                ) {
                    candidates.push(receiver);
                    if attribution_enabled {
                        work.raw_candidates += 1;
                    }
                }
            }
            // A nullary variant on an inline head (`Opt(u8).None`, RUE-2306)
            // reduces the head exactly as the payload form above does.
            InstData::FieldGet { base, .. } => {
                if matches!(
                    rir.get(base).data,
                    InstData::Call { .. } | InstData::MethodCall { .. }
                ) {
                    candidates.push(base);
                    if attribution_enabled {
                        work.raw_candidates += 1;
                    }
                }
            }
            InstData::StructInit {
                ctor_head: Some(head),
                ..
            } => {
                candidates.push(head);
                if attribution_enabled {
                    work.raw_candidates += 1;
                }
            }
            // An inline type-constructor pattern head (`Opt(u8).Some(b)`,
            // RUE-596) carries the head instruction on the pattern itself.
            // Collecting it lets inference pre-type the arm's payload
            // bindings and the pattern's scrutinee contract, so an arm
            // literal in a sibling arm sees the enclosing expectation
            // instead of defaulting to i32 (RUE-954).
            InstData::Match { ref arms, .. } => {
                for (pattern, _) in rir.match_arms(arms).iter() {
                    if let rue_rir::RirPatternView::Path {
                        ctor_head: Some(head),
                        ..
                    } = pattern
                    {
                        candidates.push(head);
                        if attribution_enabled {
                            work.raw_candidates += 1;
                        }
                    }
                }
            }
            _ => {}
        }

        let before = attribution_enabled.then_some(pending.len());
        rir.child_instructions(current, &mut pending);
        if let Some(before) = before {
            work.child_edges += (pending.len() - before) as u64;
        }
    }

    candidates.sort_unstable_by_key(|candidate| candidate.as_u32());
    candidates.dedup();
    Ok((candidates, work))
}

/// Local semantic adapter for the separated compile-time engine. The adapter only
/// exposes facts and named semantic hooks; recursive instruction traversal
/// remains in `comptime::ComptimeEngine`.
impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeDomain for OrdinaryBodyEngine<'h, H> {
    type Type = Type;
    type Value = ConstValue;
    type Name = Spur;
    type File = FileId;
    type CanonicalIdentity = super::anon_structs::IssuedStableProducerId;
    type AnonymousIdentity = super::anon_structs::IssuedAnonymousNominalKey;
    type ProgramKey = ();
    type Failure = CompileError;
    type CallAdmission = super::info::FunctionCallInfo;
    type CallBinding = OrdinaryComptimeCallBinding;
    type BoundCall = OrdinaryComptimeBoundCall;
    type CompletionTicket = ();
    type StructuredTypeSuspension = crate::semantic_type_resolution::ComptimeStructuredTypeJob<
        (),
        (),
        (),
        Spur,
        (),
        Type,
        ConstValue,
        Spur,
        std::sync::Arc<[std::sync::Arc<str>]>,
    >;
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeInterrupts for OrdinaryBodyEngine<'h, H> {
    fn check_canceled(&self) -> ComptimeHostResult<(), Self::Failure> {
        OrdinaryBodyEngine::check_canceled(self).map_err(ComptimeHostError::HostFailure)
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeProgramFacts for OrdinaryBodyEngine<'h, H> {
    fn program_rir(&self, _program: &Self::ProgramKey) -> &rue_rir::Rir {
        OrdinaryBodyEngine::body_rir_ref(self)
    }
    fn name_from_symbol(
        &self,
        _program: &Self::ProgramKey,
        symbol: rue_rir::SymbolHandle,
    ) -> Self::Name {
        symbol.spur()
    }
    fn display_name(&self, name: &Self::Name) -> String {
        self.body_interner().resolve(name).to_owned()
    }
    fn file_for_program_span(&self, _program: &Self::ProgramKey, span: &Span) -> Self::File {
        span.file_id
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeTypeAlgebra for OrdinaryBodyEngine<'h, H> {
    fn unsupported_anon_method_type_param(
        &self,
        method_name: &str,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure {
        CompileError::new(
            ErrorKind::ComptimeEvaluationFailed {
                reason: format!(
                    "method '{}' declares its own `comptime` type parameter, \
                     which is not yet supported (a method cannot be \
                     monomorphized over its own type parameter); \
                     move the type parameter to the enclosing type \
                     constructor instead",
                    method_name
                ),
            },
            site.span(),
        )
    }
    fn non_function_anon_method(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure {
        CompileError::new(
            ErrorKind::ComptimeEvaluationFailed {
                reason: "anonymous type carries a non-function method instruction".to_owned(),
            },
            site.span(),
        )
    }
    fn type_contains_slice(&self, ty: &Self::Type) -> bool {
        OrdinaryBodyEngine::type_contains_slice(self, *ty)
    }
    fn slice_return_anon_method(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure {
        CompileError::new(ErrorKind::SliceReturnNotAllowed, site.span())
    }
    fn resolve_named_array_length(
        &mut self,
        name: &Spur,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
        values: Option<&AHashMap<Spur, ConstValue>>,
        binding: ComptimeArrayLengthBinding<ConstValue>,
    ) -> ComptimeOutcome<u64, Self::Failure> {
        // The engine has classified the name by the lexical scope; only an
        // unbound name may reach the substitutions and the module-level
        // `const`s (spec 7.1:32, RUE-2446). A lexical value is converted by
        // the same resolver, as the one substitution in scope.
        let symbol = *name;
        let local;
        let (values, runtime_bindings) = match binding {
            ComptimeArrayLengthBinding::Unbound => (values, None),
            ComptimeArrayLengthBinding::LocalValue(value) => {
                local = AHashMap::from_iter([(symbol, value)]);
                (Some(&local), None)
            }
            ComptimeArrayLengthBinding::RuntimeDependent => {
                return ComptimeOutcome::RuntimeDependent;
            }
            ComptimeArrayLengthBinding::Shadowed => (None, Some(AHashSet::from_iter([symbol]))),
        };
        let name = self.body_interner().resolve(name).to_owned();
        OrdinaryBodyEngine::resolve_array_length(
            self,
            &ArrayLen::Named(name),
            site.span(),
            values,
            runtime_bindings.as_ref(),
        )
        .map_or_else(
            |error| ComptimeOutcome::HostFailure(error),
            ComptimeOutcome::Known,
        )
    }
    fn rir_type_named_symbol(
        &self,
        _program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
    ) -> Option<Spur> {
        OrdinaryBodyEngine::rir_type_named_symbol(self, syntax)
    }
    fn render_rir_type(
        &self,
        _program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
    ) -> String {
        OrdinaryBodyEngine::render_rir_type(self, syntax)
    }
    fn get_or_create_array_type(&mut self, element: Type, length: u64) -> Type {
        Type::new_array(OrdinaryBodyEngine::get_or_create_array_type(
            self, element, length,
        ))
    }
    fn anonymous_nominal_self_type(
        &mut self,
        identity: &Self::AnonymousIdentity,
    ) -> ComptimeHostResult<Option<Type>, Self::Failure> {
        OrdinaryBodyEngine::anonymous_struct_self_type(self, identity)
            .map(Some)
            .map_err(Into::into)
    }
    fn record_anonymous_binding(
        &mut self,
        identity: &Self::AnonymousIdentity,
        binding: &Spur,
        span: Span,
    ) {
        OrdinaryBodyEngine::record_anonymous_binding(self, identity, *binding, span)
    }
    fn find_or_create_anon_struct(
        &mut self,
        identity: Self::AnonymousIdentity,
        fields: &[super::comptime::ComptimeField<Spur, Type>],
        sigs: &[ComptimeMethodDescriptor<Spur, Type>],
        thread_bound: bool,
        unchecked_transfer_reason: Option<Spur>,
        _type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
    ) -> ComptimeHostResult<(Type, bool), Self::Failure> {
        let fields: Vec<StructField> = fields
            .iter()
            .map(|field| StructField {
                name: self.body_interner().resolve(&field.name).to_owned(),
                ty: field.ty,
            })
            .collect();
        let sigs: Vec<super::AnonMethodSig> = sigs
            .iter()
            .map(|sig| super::AnonMethodSig {
                name: sig.name,
                has_self: sig.has_self,
                self_mode: sig.self_mode,
                returns_borrow: sig.returns_borrow,
                returns_inout: sig.returns_inout,
                param_types: sig
                    .parameters
                    .iter()
                    .map(|parameter| match &parameter.ty {
                        super::comptime::ComptimeMethodType::SelfType => {
                            super::AnonMethodType::SelfType
                        }
                        super::comptime::ComptimeMethodType::Concrete(ty) => {
                            super::AnonMethodType::Concrete(*ty)
                        }
                        super::comptime::ComptimeMethodType::Unsupported(shape) => {
                            super::AnonMethodType::Syntax(shape.clone().into())
                        }
                    })
                    .collect(),
                param_modes: sig
                    .parameters
                    .iter()
                    .map(|parameter| parameter.mode)
                    .collect(),
                param_comptime: sig
                    .parameters
                    .iter()
                    .map(|parameter| parameter.is_comptime)
                    .collect(),
                return_type: match &sig.result {
                    super::comptime::ComptimeMethodType::SelfType => {
                        super::AnonMethodType::SelfType
                    }
                    super::comptime::ComptimeMethodType::Concrete(ty) => {
                        super::AnonMethodType::Concrete(*ty)
                    }
                    super::comptime::ComptimeMethodType::Unsupported(shape) => {
                        super::AnonMethodType::Syntax(shape.clone().into())
                    }
                },
            })
            .collect();
        OrdinaryBodyEngine::find_or_create_anon_struct(
            self,
            identity,
            &fields,
            &sigs,
            thread_bound,
            unchecked_transfer_reason
                .map(|reason| Arc::from(self.body_interner().resolve(&reason))),
            value_subst,
        )
        .map_err(Into::into)
    }
    fn find_or_create_anon_enum(
        &mut self,
        identity: Self::AnonymousIdentity,
        names: &[String],
        payloads: &[Vec<Type>],
        _type_subst: &AHashMap<Spur, Type>,
        _value_subst: &AHashMap<Spur, ConstValue>,
    ) -> ComptimeHostResult<Type, Self::Failure> {
        OrdinaryBodyEngine::find_or_create_anon_enum(self, identity, names, payloads)
            .map_err(Into::into)
    }
    fn check_require_droppable(
        &mut self,
        ty: Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        OrdinaryBodyEngine::check_require_droppable(self, ty, site.span()).map_err(Into::into)
    }
    fn check_require_transferable(
        &mut self,
        ty: Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        OrdinaryBodyEngine::check_require_transferable(self, ty, site.span()).map_err(Into::into)
    }
    fn check_trivially_droppable(
        &mut self,
        ty: Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        // A comptime type-constructor body has no receiver: a gate reduced here
        // guards the element type of the container being produced.
        OrdinaryBodyEngine::check_trivially_droppable(self, ty, site.span(), |_| {
            Ok(ElementGateShape::Construction)
        })
        .map_err(Into::into)
    }
    fn type_name(&self, ty: &Type) -> String {
        self.format_type_name(*ty)
    }
    fn type_is_enum(&self, ty: &Type) -> bool {
        ty.is_enum()
    }
    fn type_is_module(&self, ty: &Type) -> bool {
        ty.as_module().is_some()
    }
    fn inline_import_module(&self, specifier: &Spur, span: Span) -> Option<Type> {
        // A test build may withhold this fact to reach the RUE-2438 operand
        // backstop behind it (RUE-2474); production sources never do.
        if self.withholds_inline_import_head_fact() {
            return None;
        }
        let path = self.body_interner().resolve(specifier);
        self.resolve_canonical_import(path, span)
            .ok()
            .map(Type::new_module)
    }
    fn type_is_unsigned(&self, ty: &Type) -> bool {
        ty.is_unsigned()
    }
    fn type_integer_semantics(&self, ty: &Type) -> Option<crate::integer_semantics::IntegerType> {
        ty.integer_semantics()
    }
    fn type_float_width(&self, ty: &Type) -> Option<super::comptime::ComptimeFloatWidth> {
        match *ty {
            Type::F32 => Some(super::comptime::ComptimeFloatWidth::F32),
            Type::F64 => Some(super::comptime::ComptimeFloatWidth::F64),
            _ => None,
        }
    }
    fn float_type(&self, width: super::comptime::ComptimeFloatWidth) -> Option<Type> {
        Some(width.air_type())
    }
    /// The declared type of one child slot of a structural literal, so the
    /// engine evaluates an element, field or payload at its own type and
    /// holds a float literal there to spec 3.12:10 at the literal, as the
    /// durable host does (RUE-2390, RUE-2406).
    fn comptime_child_slot_type(
        &mut self,
        parent: &Type,
        slot: super::comptime::ComptimeChildSlot<'_, Spur>,
    ) -> ComptimeHostResult<Option<Type>, Self::Failure> {
        use super::comptime::ComptimeChildSlot;
        let pool = self.body_type_pool();
        Ok(match (slot, parent.kind()) {
            (ComptimeChildSlot::ArrayElement, TypeKind::Array(id)) => Some(pool.array_def(id).0),
            (ComptimeChildSlot::Field(name), TypeKind::Struct(id)) => {
                let name = self.body_interner().resolve(name);
                pool.struct_def(id)
                    .fields
                    .iter()
                    .find(|field| field.name == name)
                    .map(|field| field.ty)
            }
            (ComptimeChildSlot::EnumPayload { variant, index }, TypeKind::Enum(id)) => {
                let definition = pool.enum_def(id);
                definition
                    .find_variant(self.body_interner().resolve(variant))
                    .and_then(|variant| definition.variant_payload(variant).get(index).copied())
            }
            _ => None,
        })
    }
    fn const_expr_type(
        &self,
        _program: &Self::ProgramKey,
        env: &ComptimeEnv<'_>,
        inst_ref: InstRef,
    ) -> Option<Type> {
        OrdinaryBodyEngine::const_expr_type(self, env, inst_ref)
    }
    fn float_expr_type(
        &self,
        _program: &Self::ProgramKey,
        env: &ComptimeEnv<'_>,
        inst_ref: InstRef,
    ) -> Option<Type> {
        env.resolved_types?
            .get(&inst_ref)
            .copied()
            .filter(Type::is_float)
    }
    fn resolve_named_type_value(
        &mut self,
        _program: &Self::ProgramKey,
        name: Spur,
        span: Span,
    ) -> ComptimeHostResult<Option<Type>, Self::Failure> {
        OrdinaryBodyEngine::resolve_named_type_value(self, name, span).map_err(Into::into)
    }
    fn resolve_comptime_module_path_struct_type(
        &mut self,
        file: FileId,
        root_module: Option<&Type>,
        segments: &[Spur],
        name: Spur,
        site: &super::comptime::ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<Type>, Self::Failure> {
        let span = site.span();
        let Some((module, _)) = OrdinaryBodyEngine::resolve_comptime_module_path(
            self,
            file,
            root_module.copied(),
            segments,
            true,
            span,
        )?
        else {
            return Ok(None);
        };
        self.resolve_module_qualified_struct_literal(module, name, span)
            .map(|struct_id| Some(Type::new_struct(struct_id)))
            .map_err(Into::into)
    }
    fn resolve_comptime_local_module(
        &mut self,
        file: FileId,
        root_module: Option<&Type>,
        segments: &[Spur],
        span: Span,
    ) -> ComptimeHostResult<Option<Type>, Self::Failure> {
        // A path that does not walk to a module (a constant, a type) is not a
        // module binding; the initializer is then evaluated as any other. A
        // private hop is the E0706 the same `let` reports in a function body.
        match OrdinaryBodyEngine::resolve_comptime_module_path(
            self,
            file,
            root_module.copied(),
            segments,
            true,
            span,
        ) {
            Ok(resolved) => Ok(resolved.map(|(module, _)| Type::new_module(module))),
            Err(error) if matches!(error.kind, ErrorKind::PrivateMemberAccess { .. }) => {
                Err(error.into())
            }
            Err(_) => Ok(None),
        }
    }
    fn resolve_comptime_type_path(
        &mut self,
        file: FileId,
        root_module: Option<&Type>,
        segments: &[Spur],
        span: Span,
    ) -> ComptimeHostResult<Option<ConstValue>, Self::Failure> {
        OrdinaryBodyEngine::resolve_comptime_type_path(
            self,
            file,
            root_module.copied(),
            segments,
            span,
        )
        .map_err(Into::into)
    }
    fn resolve_rir_type_for_comptime_with_subst_and_values_at_span(
        &mut self,
        _program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
        types: &AHashMap<Spur, Type>,
        values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> Option<Type> {
        OrdinaryBodyEngine::resolve_rir_type_for_comptime_with_subst_and_values_at_span(
            self, syntax, types, values, span,
        )
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeValueAlgebra for OrdinaryBodyEngine<'h, H> {
    fn resolve_comptime_struct(
        &mut self,
        ty: Type,
        fields: Vec<(Spur, ConstValue)>,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<ConstValue, Self::Failure> {
        if !ty.is_copy_in_pool(self.body_type_pool()) {
            return ComptimeOutcome::HostFailure(comptime_panic_err(
                "structural comptime values require a Copy type".to_owned(),
                site.span(),
            ));
        }
        let TypeKind::Struct(struct_id) = ty.kind() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let definition = self.body_type_pool().struct_def(struct_id);
        let mut ordered = vec![None; definition.fields.len()];
        for (name, value) in fields {
            let Some((index, _)) = definition.find_field(self.body_interner().resolve(&name))
            else {
                return ComptimeOutcome::RuntimeDependent;
            };
            if ordered[index].replace(value).is_some() {
                return ComptimeOutcome::RuntimeDependent;
            }
        }
        let Some(ordered) = ordered.into_iter().collect::<Option<Vec<_>>>() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        ConstValue::aggregate_struct(ty, ordered)
            .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known)
    }
    fn resolve_comptime_array(
        &mut self,
        ty: Type,
        elements: Vec<ConstValue>,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<ConstValue, Self::Failure> {
        if !ty.is_copy_in_pool(self.body_type_pool()) {
            return ComptimeOutcome::HostFailure(comptime_panic_err(
                "structural comptime values require a Copy type".to_owned(),
                site.span(),
            ));
        }
        ConstValue::aggregate_array(ty, elements)
            .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known)
    }
    fn admit_comptime_literal_shape(
        &mut self,
        ty: &Type,
        shape: ComptimeLiteralShape<'_, Spur>,
        _declared: Option<&Type>,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        // Type inference checks an array literal's length against its
        // declared type only when the walk before it resolved the length. A
        // length naming a `let` of the evaluation that the walk could not
        // evaluate is known only here, so a literal that does not fill it is
        // the same E0901 (7.1:4, RUE-2546), as for a repeat (RUE-2542).
        if let ComptimeLiteralShape::Array { len } = shape
            && let TypeKind::Array(id) = ty.kind()
        {
            let (_, declared) = self.body_type_pool().array_def(id);
            if declared != len {
                return Err(ComptimeHostError::HostFailure(CompileError::new(
                    ErrorKind::ArrayLengthMismatch {
                        expected: declared,
                        found: len,
                    },
                    site.span(),
                )));
            }
        }
        if let ComptimeLiteralShape::EnumVariant { variant, payloads } = shape
            && let TypeKind::Enum(id) = ty.kind()
        {
            let definition = self.body_type_pool().enum_def(id);
            if let Some(index) = definition.find_variant(self.body_interner().resolve(variant)) {
                let expected = definition.variant_payload(index).len();
                if expected != payloads {
                    return Err(ComptimeHostError::HostFailure(CompileError::new(
                        ErrorKind::WrongArgumentCount {
                            expected,
                            found: payloads,
                        },
                        site.span(),
                    )));
                }
            }
        }
        Ok(())
    }
    fn resolve_comptime_array_repeat(
        &mut self,
        ty: Type,
        element: ConstValue,
        count: u64,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<ConstValue, Self::Failure> {
        // Type inference checks a repeat's length against its declared type
        // only when the count is known before evaluation. A count naming a
        // `let` of the evaluation itself is known only here, so a declared
        // length it does not fill is the same E0901 (RUE-2542).
        if let TypeKind::Array(id) = ty.kind() {
            let (_, declared) = self.body_type_pool().array_def(id);
            if declared != count {
                return ComptimeOutcome::HostFailure(CompileError::new(
                    ErrorKind::ArrayLengthMismatch {
                        expected: declared,
                        found: count,
                    },
                    site.span(),
                ));
            }
        }
        let Ok(count) = usize::try_from(count) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        if !ty.is_copy_in_pool(self.body_type_pool()) {
            return ComptimeOutcome::HostFailure(comptime_panic_err(
                "structural comptime values require a Copy type".to_owned(),
                site.span(),
            ));
        }
        // The repeated elements are wrapped in one array aggregate node, so
        // the largest scalar repeat that fits the shared budget is 4095.
        if count >= crate::sema::MAX_COMPTIME_AGGREGATE_NODES {
            return ComptimeOutcome::HostFailure(comptime_panic_err(
                "structural comptime value exceeds resource limits".to_owned(),
                site.span(),
            ));
        }
        ConstValue::aggregate_array(ty, vec![element; count])
            .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known)
    }

    fn resolve_comptime_named_value(
        &mut self,
        file: Self::File,
        name: Self::Name,
        span: Span,
    ) -> ComptimeHostResult<ComptimeNamedValueResolution<Self::Value>, Self::Failure> {
        let Some(info) = OrdinaryBodyEngine::value_const(self, &(file, name)) else {
            let resolved = OrdinaryBodyEngine::resolve_named_type_value(self, name, span)
                .map_err(ComptimeHostError::HostFailure)?;
            if let Some(ty) = resolved {
                let dependency = match ty.kind() {
                    TypeKind::Struct(id) => {
                        let def = self
                            .body_type_pool()
                            .struct_metadata(id)
                            .expect("struct type must have declaration metadata");
                        Some(super::NamedConstDependencyTargetEvent::NamedType {
                            file: def.file_id.index(),
                            name: def.name.to_string(),
                            kind: super::DeclarationTypeDependencyTargetKind::Struct,
                        })
                    }
                    TypeKind::Enum(id) => {
                        let def = self
                            .body_type_pool()
                            .enum_metadata(id)
                            .expect("enum type must have declaration metadata");
                        Some(super::NamedConstDependencyTargetEvent::NamedType {
                            file: def.file_id.index(),
                            name: def.name.to_string(),
                            kind: super::DeclarationTypeDependencyTargetKind::Enum,
                        })
                    }
                    _ => None,
                };
                if let Some(dependency) = dependency {
                    self.record_body_named_dependency(dependency);
                }
                return Ok(ComptimeNamedValueResolution::Known(ConstValue::Type(ty)));
            }
            return Ok(ComptimeNamedValueResolution::Missing);
        };
        let defining_file = info.span.file_id;
        let name_text = self.body_interner().resolve(&name).to_owned();
        self.record_body_named_dependency(super::NamedConstDependencyTargetEvent::ValueConst {
            file: defining_file.index(),
            name: name_text.clone(),
        });
        OrdinaryBodyEngine::check_item_visibility(
            self,
            crate::PrivateItemKind::Const,
            &name_text,
            defining_file,
            info.is_pub,
            span,
        )?;
        let value = match info.value {
            ConstValue::Integer(value) => Some(ConstValue::Integer(value)),
            ConstValue::Bool(value) => Some(ConstValue::Bool(value)),
            ConstValue::Unit => Some(ConstValue::Unit),
            ConstValue::Type(value) => Some(ConstValue::Type(value)),
            ConstValue::String(value) => Some(ConstValue::String(value)),
            ConstValue::Float(value) => Some(ConstValue::Float(value)),
            ConstValue::Aggregate(_) => Some(info.value),
            _ => None,
        };
        Ok(match value {
            Some(value) => ComptimeNamedValueResolution::Known(value),
            None => ComptimeNamedValueResolution::RuntimeDependent,
        })
    }
    fn match_path_pattern(
        &mut self,
        pattern: &super::comptime::ComptimeMatchPattern<Spur>,
        value: &ConstValue,
        site: &super::comptime::ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<bool>, Self::Failure> {
        let super::comptime::ComptimeMatchPattern::Path {
            type_name, variant, ..
        } = pattern
        else {
            return Ok(None);
        };
        let Some(aggregate) = comptime_aggregate(value.clone()) else {
            return Ok(None);
        };
        let ConstAggregateKind::Enum { variant: index, .. } = &aggregate.kind else {
            return Ok(Some(false));
        };
        let TypeKind::Enum(enum_id) = aggregate.ty.kind() else {
            return Ok(Some(false));
        };
        // Resolve the pattern head through the ordinary type authority. This
        // preserves aliases and avoids treating a declaration's display name
        // as its nominal identity.
        let Some(pattern_ty) =
            OrdinaryBodyEngine::resolve_named_type_value(self, *type_name, site.span())?
        else {
            return Ok(Some(false));
        };
        if pattern_ty != aggregate.ty {
            return Ok(Some(false));
        }
        let enum_def = self.body_type_pool().enum_def(enum_id);
        Ok(Some(enum_def.variants.get(*index as usize).is_some_and(
            |name| name.as_ref() == self.body_interner().resolve(variant),
        )))
    }
    fn match_typed_path_pattern(
        &mut self,
        ty: &Type,
        variant: &Spur,
        value: &ConstValue,
        _site: &super::comptime::ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<bool>, Self::Failure> {
        let Some(aggregate) = comptime_aggregate(value.clone()) else {
            return Ok(None);
        };
        let ConstAggregateKind::Enum { variant: index, .. } = &aggregate.kind else {
            return Ok(Some(false));
        };
        let TypeKind::Enum(enum_id) = aggregate.ty.kind() else {
            return Ok(Some(false));
        };
        if *ty != aggregate.ty {
            return Ok(Some(false));
        }
        let enum_def = self.body_type_pool().enum_def(enum_id);
        Ok(Some(enum_def.variants.get(*index as usize).is_some_and(
            |name| name.as_ref() == self.body_interner().resolve(variant),
        )))
    }
    fn resolve_comptime_enum_variant(
        &mut self,
        _module: Option<ConstValue>,
        type_name: Spur,
        variant: Spur,
        site: &super::comptime::ComptimeSite<Self::ProgramKey>,
        span: Span,
    ) -> ComptimeOutcome<ConstValue, Self::Failure> {
        let Some(ty) = (match OrdinaryBodyEngine::resolve_named_type_value(self, type_name, span) {
            Ok(value) => value,
            Err(error) => return ComptimeOutcome::HostFailure(error),
        }) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        if !ty.is_copy_in_pool(self.body_type_pool()) {
            return ComptimeOutcome::HostFailure(comptime_panic_err(
                "structural comptime values require a Copy type".to_owned(),
                site.span(),
            ));
        }
        let TypeKind::Enum(enum_id) = ty.kind() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let enum_def = self.body_type_pool().enum_def(enum_id);
        let Some(index) = enum_def.find_variant(self.body_interner().resolve(&variant)) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        ConstValue::aggregate_enum(ty, index as u32, Vec::new())
            .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known)
    }
    fn resolve_comptime_enum_variant_with_payload(
        &mut self,
        ty: Type,
        variant: Spur,
        payload: Vec<ConstValue>,
        site: &super::comptime::ComptimeSite<Self::ProgramKey>,
        _span: Span,
    ) -> ComptimeOutcome<ConstValue, Self::Failure> {
        if !ty.is_copy_in_pool(self.body_type_pool()) {
            return ComptimeOutcome::HostFailure(comptime_panic_err(
                "structural comptime values require a Copy type".to_owned(),
                site.span(),
            ));
        }
        let TypeKind::Enum(enum_id) = ty.kind() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let enum_def = self.body_type_pool().enum_def(enum_id);
        let Some(index) = enum_def.find_variant(self.body_interner().resolve(&variant)) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        ConstValue::aggregate_enum(ty, index as u32, payload)
            .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known)
    }
    fn admit_comptime_enum_variant(
        &mut self,
        type_name: Spur,
        variant: Spur,
        _has_module: bool,
        _site: &super::comptime::ComptimeSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<bool, Self::Failure> {
        let Some(ty) =
            OrdinaryBodyEngine::resolve_named_type_value(self, type_name, Span::new(0, 0))
                .map_err(ComptimeHostError::HostFailure)?
        else {
            return Ok(false);
        };
        let TypeKind::Enum(enum_id) = ty.kind() else {
            return Ok(false);
        };
        Ok(self
            .body_type_pool()
            .enum_def(enum_id)
            .find_variant(self.body_interner().resolve(&variant))
            .is_some())
    }
    fn admit_comptime_member(
        &mut self,
        _field: Spur,
        _site: &super::comptime::ComptimeSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<bool, Self::Failure> {
        Ok(true)
    }
    fn resolve_comptime_member(
        &mut self,
        base: ConstValue,
        field: Spur,
        site: &super::comptime::ComptimeSite<Self::ProgramKey>,
        _span: Span,
    ) -> ComptimeOutcome<ConstValue, Self::Failure> {
        if let ConstValue::Type(ty) = base {
            if !ty.is_copy_in_pool(self.body_type_pool()) {
                return ComptimeOutcome::HostFailure(comptime_panic_err(
                    "structural comptime values require a Copy type".to_owned(),
                    site.span(),
                ));
            }
            let TypeKind::Enum(enum_id) = ty.kind() else {
                return ComptimeOutcome::RuntimeDependent;
            };
            let Some(index) = self
                .body_type_pool()
                .enum_def(enum_id)
                .find_variant(self.body_interner().resolve(&field))
            else {
                return ComptimeOutcome::RuntimeDependent;
            };
            // A payload-carrying variant is a constructor call, not a
            // nullary member value.  Do not manufacture an empty payload and
            // let a later projection treat it as a complete enum value.
            if !self
                .body_type_pool()
                .enum_def(enum_id)
                .variant_payload(index)
                .is_empty()
            {
                return ComptimeOutcome::HostFailure(CompileError::new(
                    ErrorKind::WrongArgumentCount {
                        expected: self
                            .body_type_pool()
                            .enum_def(enum_id)
                            .variant_payload(index)
                            .len(),
                        found: 0,
                    },
                    site.span(),
                ));
            }
            return ConstValue::aggregate_enum(ty, index as u32, Vec::new())
                .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known);
        }
        let Some(aggregate) = comptime_aggregate(base) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let ConstAggregateKind::Struct(values) = &aggregate.kind else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let TypeKind::Struct(struct_id) = aggregate.ty.kind() else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let name = self.body_interner().resolve(&field);
        let Some((index, _)) = self.body_type_pool().struct_def(struct_id).find_field(name) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        values
            .get(index)
            .cloned()
            .map_or(ComptimeOutcome::RuntimeDependent, ComptimeOutcome::Known)
    }
    // The ordinary body value domain has no enum-shaped value, so every
    // path pattern stays undecidable here; the engine decides the scalar
    // patterns for both hosts (RUE-1968).
    fn match_no_selected_arm(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::HostFailure(comptime_panic_err(
            COMPTIME_MATCH_NO_SELECTED_ARM.to_owned(),
            site.span(),
        ))
    }
    fn evaluate_binary_rhs_after_rejection(&self) -> bool {
        false
    }
    fn finish_arith(
        &self,
        result: CheckedIntegerResult,
        ty: Option<Type>,
        op: &str,
        _operands: crate::sema::ComptimeArithOperands<'_, ConstValue>,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<Option<ConstValue>, Self::Failure> {
        OrdinaryBodyEngine::finish_arith(self, result, ty, op, site.span()).map_err(Into::into)
    }

    fn resolve_float_const(
        &mut self,
        content: Self::Name,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        let text = self.body_interner().resolve(&content);
        let Some(canonical) = crate::canonical_decimal_literal(text) else {
            return ComptimeOutcome::RuntimeDependent;
        };
        let symbol = self.body_interner().get_or_intern(canonical);
        ComptimeOutcome::Known(ConstValue::Float(rue_rir::SymbolHandle::new(symbol)))
    }
    fn resolve_string_const(
        &mut self,
        content: Self::Name,
        _span: Span,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        ComptimeOutcome::Known(ConstValue::String(rue_rir::SymbolHandle::new(content)))
    }
    fn string_value_text(&self, value: &ConstValue) -> Option<String> {
        match value {
            ConstValue::String(content) => {
                Some(self.body_interner().resolve(&content.spur()).to_owned())
            }
            _ => None,
        }
    }
    fn float_value_text(&self, value: &ConstValue) -> Option<String> {
        match value {
            ConstValue::Float(content) => {
                Some(self.body_interner().resolve(&content.spur()).to_owned())
            }
            _ => None,
        }
    }
    fn float_value_from_text(
        &mut self,
        text: &str,
        _ty: Option<Type>,
    ) -> ComptimeHostResult<Option<ConstValue>, Self::Failure> {
        // The ordinary domain keeps floats as untyped text: the use site
        // materializes the value at its inferred type, which is the width the
        // text was rendered at.
        let symbol = self.body_interner().get_or_intern(text);
        Ok(Some(ConstValue::Float(rue_rir::SymbolHandle::new(symbol))))
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeCallProtocol for OrdinaryBodyEngine<'h, H> {
    fn resolve_module_comptime_callable(
        &mut self,
        file: FileId,
        root_module: Option<&Type>,
        segments: &[Spur],
        method: Spur,
        span: Span,
    ) -> ComptimeHostResult<Option<Spur>, Self::Failure> {
        OrdinaryBodyEngine::resolve_module_comptime_callable(
            self,
            file,
            root_module.copied(),
            segments,
            method,
            span,
        )
        .map_err(Into::into)
    }
    /// A named struct receiver (`S.md()`) admits its zero-parameter
    /// associated `-> type` function, keyed as call analysis keys it, so a
    /// `comptime` block reduces the call by the same evaluation (RUE-2602).
    fn admit_associated_comptime_call(
        &mut self,
        owner: Type,
        function: Spur,
        arg_count: usize,
    ) -> ComptimeHostResult<Option<ComptimeCallAdmission<FunctionCallInfo, Spur>>, Self::Failure>
    {
        let Some(struct_id) = owner.as_struct() else {
            return Ok(None);
        };
        let Some(info) = (arg_count == 0)
            .then(|| self.call_facts().call_method_info(struct_id, function))
            .flatten()
        else {
            return Ok(None);
        };
        let admission = self.associated_type_call_admission(struct_id, function, &info)?;
        if admission.is_some() {
            self.record_body_method_dependency((struct_id, function))?;
        }
        Ok(admission)
    }
    fn admit_comptime_call(
        &mut self,
        name: Spur,
        count: usize,
        modes: &[ComptimeArgMode],
        env: &mut ComptimeEnv<'_>,
        resolved: bool,
    ) -> ComptimeHostResult<Option<ComptimeCallAdmission<FunctionCallInfo, Spur>>, Self::Failure>
    {
        OrdinaryBodyEngine::admit_comptime_call(self, name, count, modes, env, resolved)
            .map_err(Into::into)
    }
    fn is_builtin_type_constructor(&self, name: &Spur) -> bool {
        super::typeck::is_builtin_type_constructor(self.body_interner().resolve(name))
    }
    fn reduce_builtin_type_call(
        &mut self,
        file: FileId,
        name: Spur,
        arguments: &[ConstValue],
        span: Span,
    ) -> ComptimeHostResult<Option<Type>, Self::Failure> {
        OrdinaryBodyEngine::resolve_builtin_type_call_in_file(self, name, arguments, file, span)
            .map_err(Into::into)
    }
    fn begin_comptime_call_binding(
        &self,
        admission: &ComptimeCallAdmission<FunctionCallInfo, Spur>,
        argument_count: usize,
        span: Span,
    ) -> ComptimeHostResult<Self::CallBinding, Self::Failure> {
        OrdinaryBodyEngine::begin_comptime_call_binding(self, admission, argument_count, span)
            .map_err(Into::into)
    }
    fn bind_comptime_call_argument(
        &self,
        binding: &mut Self::CallBinding,
        argument: ComptimeCallArgument<ConstValue>,
        index: usize,
        span: Span,
    ) -> ComptimeHostResult<bool, Self::Failure> {
        OrdinaryBodyEngine::bind_comptime_call_argument(self, binding, argument, index, span)
            .map_err(Into::into)
    }
    fn comptime_call_parameter_type(
        &mut self,
        binding: &Self::CallBinding,
        index: usize,
    ) -> Option<Type> {
        OrdinaryBodyEngine::comptime_call_parameter_type(self, binding, index)
    }
    fn finish_comptime_call_binding(
        &mut self,
        binding: Self::CallBinding,
        span: Span,
    ) -> ComptimeHostResult<Option<Self::BoundCall>, Self::Failure> {
        OrdinaryBodyEngine::finish_comptime_call_binding(self, binding, span).map_err(Into::into)
    }
    fn prepare_comptime_call(
        &mut self,
        admission: ComptimeCallAdmission<FunctionCallInfo, Spur>,
        bound: Self::BoundCall,
        span: Span,
    ) -> ComptimeHostResult<
        Option<
            ComptimeCallPreparation<
                ConstValue,
                Type,
                Spur,
                FileId,
                (),
                Self::CanonicalIdentity,
                CompileError,
                (),
            >,
        >,
        Self::Failure,
    > {
        let mut bound = bound;
        self.canonicalize_comptime_call_values(
            &admission.payload,
            &bound.callee_types,
            &mut bound.callee_values,
            span,
        );
        let external_result = OrdinaryBodyEngine::reduce_external_comptime_call(
            self,
            admission.name,
            &bound.callee_types,
            &bound.callee_values,
            span,
        );
        if let Some(result) = external_result {
            // External declaration reduction shares the durable query graph,
            // so validate its argument contract at this body boundary too.
            // In particular, fixed-capacity `Str(N)` is a runtime text view,
            // not the canonical `str` comptime parameter type.
            self.validate_comptime_call_substitutions(
                admission.name,
                &admission.payload,
                &bound.callee_types,
                &bound.callee_values,
                span,
            )?;
            return result
                .map(|result| {
                    Some(ComptimeCallPreparation::Memoized(match result {
                        Some(value) => ComptimeOutcome::Known(value),
                        None => ComptimeOutcome::RuntimeDependent,
                    }))
                })
                .map_err(Into::into);
        }
        let name = admission.name;
        let preparation = OrdinaryBodyEngine::prepare_comptime_call(
            self,
            admission,
            bound.callee_types,
            bound.callee_values,
            span,
        )
        .map_err(ComptimeHostError::HostFailure)?;
        let Some(ComptimeCallPreparation::Enter { mut frame, ticket }) = preparation else {
            return Ok(preparation);
        };
        // Canonicalization is an optimization input to the local lookup, not
        // an admission gate. If it cannot issue an identity yet, leave the
        // frame identity-less so `run_frame` preserves its established
        // depth-first ordering: an over-limit call reports depth before the
        // original canonicalization failure. A successful issuance is carried
        // into the frame so a normal miss does not mint the same identity a
        // second time after the depth check.
        let identity = match self.canonical_function_producer(
            name,
            &frame.type_bindings,
            &frame.value_bindings,
        ) {
            Ok(identity) => identity,
            Err(_) => return Ok(Some(ComptimeCallPreparation::Enter { frame, ticket })),
        };
        // Admission already issued the exact identity used by the local
        // lookup. Carry it into the frame so `run_frame` does not mint the
        // same producer a second time after the depth check. The lookup itself
        // happens in the engine only after that depth check.
        frame.call_identity = Some(identity);
        Ok(Some(ComptimeCallPreparation::Enter { frame, ticket }))
    }
    fn lookup_completed_comptime_call(
        &mut self,
        frame: &ComptimeFrame<ConstValue, Type, Spur, FileId, (), Self::CanonicalIdentity>,
    ) -> ComptimeHostResult<Option<ConstValue>, Self::Failure> {
        let Some(name) = frame.name else {
            return Ok(None);
        };
        let Some(identity) = frame.call_identity.clone() else {
            return Ok(None);
        };
        let Some(key) = self.comptime_reduction_key(
            name,
            identity,
            &frame.type_bindings,
            &frame.value_bindings,
        ) else {
            return Ok(None);
        };
        let Some(value) = self.lookup_comptime_reduction(&key) else {
            #[cfg(test)]
            self.record_comptime_reduction_miss();
            return Ok(None);
        };
        self.check_canceled()
            .map_err(ComptimeHostError::HostFailure)?;
        Ok(Some(value))
    }
    fn finish_comptime_call(
        &mut self,
        frame: &ComptimeFrame<ConstValue, Type, Spur, FileId, (), Self::CanonicalIdentity>,
        _ticket: (),
        result: ComptimeOutcome<ConstValue, CompileError>,
    ) -> ComptimeOutcome<ConstValue, CompileError> {
        OrdinaryBodyEngine::finish_comptime_call(self, frame, (), result)
    }
    fn enter_comptime_call(
        &mut self,
        _frame: &ComptimeFrame<ConstValue, Type, Spur, FileId, (), Self::CanonicalIdentity>,
        _ticket: &(),
    ) -> ComptimeHostResult<(), CompileError> {
        Ok(())
    }
    fn canonical_function_producer(
        &self,
        _program: &Self::ProgramKey,
        _ticket: &Self::CompletionTicket,
        name: Spur,
        types: &AHashMap<Spur, Type>,
        values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> ComptimeHostResult<Self::CanonicalIdentity, Self::Failure> {
        OrdinaryBodyEngine::canonical_function_producer(self, name, types, values)
            .map_err(|failure| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "failed to issue canonical comptime producer: {failure:?}"
                    )),
                    span,
                )
            })
            .map_err(Into::into)
    }
    fn issue_anonymous_identity(
        &self,
        _program: &Self::ProgramKey,
        kind: ComptimeAnonymousKind,
        producer: &Self::CanonicalIdentity,
        anchor: &rue_rir::RirStructuralAnchor,
    ) -> Self::AnonymousIdentity {
        crate::AnonymousNominalKey {
            kind: match kind {
                ComptimeAnonymousKind::Struct => crate::AnonymousNominalKind::Struct,
                ComptimeAnonymousKind::Enum => crate::AnonymousNominalKind::Enum,
            },
            producer: producer.clone(),
            anchor: anchor.clone(),
        }
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeStructuredTypes for OrdinaryBodyEngine<'h, H> {
    /// Resolve a type the evaluation spells. No later pass checks a type only
    /// the evaluation resolves, so a failure is the resolver's diagnostic,
    /// as the same type in a function body reports it: a length that is not
    /// a non-negative integer constant (7.1:33) is E0481 (RUE-2546), and an
    /// unknown or private name is E0204 or E0706 rather than an annotation
    /// silently left unchecked (RUE-2445). When the block binds modules, the
    /// engine has already answered runtime-dependent for a bare name bound to
    /// a runtime local; a qualified root bound to one (`x.I`) reaches here and
    /// is E0204. A bare runtime name used as a type is still left unchecked
    /// (RUE-2599).
    fn begin_comptime_type_syntax(
        &mut self,
        _program: &Self::ProgramKey,
        syntax: rue_rir::RirTypeSyntaxRef,
        types: &AHashMap<Spur, Type>,
        values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> ComptimeOutcome<
        ComptimeStructuredTypeResolution<Self::Type, Self::StructuredTypeSuspension>,
        Self::Failure,
    > {
        match self.resolve_rir_type_with_bindings(syntax, types, values, None, span) {
            Ok(ty) => ComptimeOutcome::Known(ComptimeStructuredTypeResolution::Ready(ty)),
            Err(error) => ComptimeOutcome::HostFailure(error),
        }
    }
    fn prepare_structured_type_call(
        &mut self,
        _suspension: &Self::StructuredTypeSuspension,
        _span: Span,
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
                (),
            >,
        >,
        Self::Failure,
    > {
        unreachable!("ordinary comptime type resolution is synchronous")
    }
    fn resume_structured_type_call(
        &mut self,
        _suspension: Self::StructuredTypeSuspension,
        _result: ComptimeOutcome<Self::Value, Self::Failure>,
    ) -> ComptimeOutcome<
        ComptimeStructuredTypeResolution<Self::Type, Self::StructuredTypeSuspension>,
        Self::Failure,
    > {
        unreachable!("ordinary comptime type resolution is synchronous")
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeRejections for OrdinaryBodyEngine<'h, H> {
    fn reject_comptime_expression(
        &self,
        rejection: ComptimeSemanticRejection<Self::Value>,
        _site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeOutcome<Self::Value, Self::Failure> {
        match rejection {
            // Empty ordinary blocks historically reduce to unit; preserve
            // that body-domain behavior while durable hosts may reject them.
            ComptimeSemanticRejection::EmptyBlock => ComptimeOutcome::Known(ConstValue::Unit),
            _ => ComptimeOutcome::RuntimeDependent,
        }
    }
    fn require_preview(
        &self,
        feature: rue_error::PreviewFeature,
        what: &str,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        OrdinaryBodyEngine::require_preview(self, feature, what, site.span()).map_err(Into::into)
    }
    fn require_transfer_marker_preview(
        &self,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        if self.file_module_is_trusted_standard_library(site.span().file_id) {
            return Ok(());
        }
        ComptimeRejections::require_preview(
            self,
            rue_error::PreviewFeature::Concurrency,
            "a concurrency transferability marker",
            site,
        )
    }
    fn reject_unstorable_member(
        &self,
        ty: &Type,
        position: &str,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        if self.type_contains_slice(*ty) {
            return Err(CompileError::new(
                ErrorKind::SliceInAggregateField {
                    position: position.to_owned(),
                },
                site.span(),
            )
            .into());
        }
        if ty.is_function() {
            return Err(CompileError::new(
                ErrorKind::FnTypeOutsideParameter {
                    position: position.to_owned(),
                },
                site.span(),
            )
            .into());
        }
        Ok(())
    }
    fn reject_recursive_anonymous_struct(
        &self,
        self_ty: &Type,
        fields: &[super::comptime::ComptimeField<Spur, Type>],
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        let fields: Vec<Type> = fields.iter().map(|field| field.ty).collect();
        match OrdinaryBodyEngine::recursive_anonymous_struct_error(self, *self_ty, &fields) {
            Some(error) => Err(error.with_primary_span(site.span()).into()),
            None => Ok(()),
        }
    }
    fn depth_exceeded(
        &self,
        name: &Spur,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure {
        CompileError::new(
            crate::specialize::comptime_depth_exceeded_diagnostic(
                self.body_interner().resolve(name),
            ),
            site.span(),
        )
    }
    fn literal_out_of_range(
        &self,
        value: i128,
        ty: &Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure {
        CompileError::new(
            ErrorKind::LiteralOutOfRange {
                value,
                ty: self.type_name(ty),
            },
            site.span(),
        )
    }
    fn admit_comptime_float_literal(
        &self,
        literal: &str,
        width: super::comptime::ComptimeFloatWidth,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> ComptimeHostResult<(), Self::Failure> {
        crate::finite_float_literal(literal, width.air_type(), false, || literal.to_owned())
            .map(|_| ())
            .map_err(|kind| ComptimeHostError::HostFailure(CompileError::new(kind, site.span())))
    }
    fn cannot_negate(
        &self,
        ty: &Type,
        site: &ComptimeDiagnosticSite<Self::ProgramKey>,
    ) -> Self::Failure {
        CompileError::new(ErrorKind::CannotNegate(self.type_name(ty)), site.span())
    }
    fn label_ctor_instantiation_site(error: CompileError, span: Span) -> CompileError {
        OrdinaryBodyEngine::<H>::label_ctor_instantiation_site(error, span)
    }
}

impl<'h, H: OrdinaryBodyAnalysisHost> ComptimeHost for OrdinaryBodyEngine<'h, H> {}

#[cfg(test)]
mod binding_tests {
    use super::super::comptime::{
        ComptimeMatchPattern, ComptimePatternDecision, comptime_scalar_pattern_decision,
    };
    use super::*;

    #[test]
    fn ordinary_values_answer_the_shared_pattern_policy() {
        // The ordinary body domain owns no pattern decision of its own
        // (RUE-1968): the shared policy reads its values through
        // `ComptimeValue`, and an enum-variant path is left to the host,
        // which has no enum-shaped value to answer with.
        let interner = lasso::ThreadedRodeo::<lasso::Spur>::new();
        let type_name = interner.get_or_intern("Os");
        let variant = interner.get_or_intern("Macos");
        let target = ComptimeMatchPattern::Path {
            module_qualified: false,
            ctor_qualified: false,
            type_name,
            variant,
            binding_count: 0,
            binding_names: Vec::new(),
        };
        assert_eq!(
            comptime_scalar_pattern_decision(
                &ComptimeMatchPattern::<lasso::Spur>::Wildcard,
                &ConstValue::Unit
            ),
            ComptimePatternDecision::Decided(true)
        );
        assert_eq!(
            comptime_scalar_pattern_decision(
                &ComptimeMatchPattern::<lasso::Spur>::Integer(-3),
                &ConstValue::Integer(-3)
            ),
            ComptimePatternDecision::Decided(true)
        );
        assert_eq!(
            comptime_scalar_pattern_decision(
                &ComptimeMatchPattern::<lasso::Spur>::Integer(-3),
                &ConstValue::Integer(3)
            ),
            ComptimePatternDecision::Decided(false)
        );
        assert_eq!(
            comptime_scalar_pattern_decision(
                &ComptimeMatchPattern::<lasso::Spur>::Bool(true),
                &ConstValue::Integer(1)
            ),
            ComptimePatternDecision::Undecidable
        );
        assert_eq!(
            comptime_scalar_pattern_decision(&target, &ConstValue::Unit),
            ComptimePatternDecision::HostPath
        );
    }

    #[test]
    fn ordinary_value_types_are_array_children_the_type_pool_holds() {
        // `value_type` is the element type an untyped array literal is
        // interned with, so every answer must be a legal array child: an
        // untyped float takes the `f64` default rather than
        // `comptime_float`, and a type or function value has no element
        // type at all (RUE-2348).
        let interner = lasso::ThreadedRodeo::<lasso::Spur>::new();
        let symbol = rue_rir::SymbolHandle::from(interner.get_or_intern("1.1"));
        let pool = crate::TypeInternPool::new();
        let expected = [
            (ConstValue::Integer(3), Some(Type::I64)),
            (ConstValue::Bool(true), Some(Type::BOOL)),
            (ConstValue::Float(symbol), Some(Type::F64)),
            (ConstValue::Unit, Some(Type::UNIT)),
            (ConstValue::Type(Type::I32), None),
            (ConstValue::Function(symbol), None),
            (ConstValue::String(symbol), None),
        ];
        for (value, element) in expected {
            let found = ComptimeValue::value_type(&value);
            assert_eq!(found, element, "{value:?}");
            if let Some(element) = found {
                assert!(pool.try_intern_array(element, 1).is_ok(), "{value:?}");
            }
        }
    }

    #[test]
    fn ordinary_binding_stores_invalid_shape_then_rejects_only_at_finish() {
        let interner = lasso::ThreadedRodeo::new();
        let value_name = interner.get_or_intern("value");
        let later_name = interner.get_or_intern("later");
        let mut binding = OrdinaryComptimeCallBinding {
            function: FunctionCallInfo {
                params: crate::param_arena::ParamRange::default(),
                return_type: Type::I32,
                returns_type: false,
                is_generic: false,
                is_pub: false,
                is_unchecked: false,
                is_extern: false,
                file_id: FileId::new(0),
            },
            span: Span::new(0, 0),
            parameter_names: vec![value_name, later_name],
            parameter_types: vec![Type::I32, Type::I32],
            parameter_is_type: vec![true, false],
            arguments: Vec::new(),
        };

        // Push is the ordinary host's transactional operation: it records
        // the shape without publishing an early mismatch. The whole batch
        // policy is applied exactly once by finish.
        assert!(push_ordinary_comptime_call_argument(
            &mut binding,
            ConstValue::Integer(7),
        ));
        assert!(push_ordinary_comptime_call_argument(
            &mut binding,
            ConstValue::Integer(7),
        ));
        assert_eq!(binding.arguments.len(), 2);
        assert!(finish_ordinary_comptime_call_binding(binding).is_none());
    }
}
