//! The canonical ordinary-body algorithm over its two concrete storage hosts.
//!
//! [`OrdinaryBodyAnalysisHost`] names the state the algorithm actually needs;
//! the query-backed provider host is its one production implementation. [`OrdinaryBodyEngine`] only gives that one generic algorithm an
//! inherent-method receiver, which stable Rust cannot define on a trait. It
//! owns only a body-analysis-local successful comptime reduction memo in
//! addition to the borrowed storage handle; it has no alternate semantic
//! policy or representation conversion.

use crate::Node;
use ahash::{AHashMap, AHashSet};
use std::sync::Arc;
use std::time::Instant;

use lasso::{Spur, ThreadedRodeo};
use rue_error::{CompileError, CompileResult, CompileWarning, ErrorKind};
use rue_rir::{InstRef, Rir, RirParamMode, RirTypeSyntaxRef};
use rue_span::{FileId, Span};

use super::aggregate_resolution::is_accessible as aggregate_is_accessible;
use super::analysis::FirstClassStrSite;
use super::anon_structs::{
    IssuedCanonicalArguments, IssuedFunctionInstanceKey, IssuedStableProducerId,
};
use super::comptime::{
    ComptimeCallKey, ComptimeCallMemoLookup, ComptimeCompletedCallMemo, ComptimeMemoizedOutcome,
};
use super::context::{AnalysisContext, DivergenceKinds, ParamIndex, ParamInfo};
use super::fact_mode::{
    ArrayLengthRequest, BodyAnalysisReadHost, ModulePrefixRequest, StructuredTypeSyntax,
    StructuredTypeSyntaxRequest, TypeSyntaxResult,
};
use super::info::{
    ConformanceAssertion, FunctionCallInfo, InterfaceFacts, MethodCallInfo, RequirementSignature,
};
use super::ownership_state::LoopHeadHints;
use super::{
    AnalyzedBodyOwnerEvent, AnalyzedFunction, BodyAnalysisWork, ConstInfo, ConstValue,
    DeclarationTypeDependencyKind, DeclarationTypeDependencySourceKind, FunctionInfo,
    InferenceContext, KnownSymbols, MethodInfo, ParamSlotModes,
};
use crate::inference::{InferType, LazyInferenceFacts};
use crate::inst::Air;
use crate::inst::{AirInst, AirInstData};
use crate::intern_pool::TypeInternPool;
use crate::types::{ArrayTypeId, EnumId, ModuleDef, ModuleId, StructId, Type, TypeKind};
use crate::{ParamRange, ParamRangeData};
use rue_target::Target;

/// Bound semantic statement recovery so malformed bodies cannot consume
/// unbounded rollback work or diagnostic memory. Reaching the bound is a
/// fatal resource failure, which keeps omitted diagnostics distinguishable
/// from cancellation and never permits publication.
pub(crate) const BODY_ANALYSIS_DIAGNOSTIC_BUDGET: usize = 100;

/// Whether an error is a diagnostic about the source, as opposed to a
/// cancellation (reported as an internal error), resource, input,
/// publication or internal failure, which keeps its authority as a body's
/// first error.
pub(crate) fn is_source_diagnostic(error: &CompileError) -> bool {
    !matches!(
        error.kind,
        ErrorKind::InvalidCompilerInput(_)
            | ErrorKind::CompilerResourceLimit(_)
            | ErrorKind::CompilerResourceExhaustion(_)
            | ErrorKind::OutputPublication(_)
            | ErrorKind::UnsatisfiedTrustedToolchainInput(_)
            | ErrorKind::CompilerProducerInvariant(_)
            | ErrorKind::InternalError(_)
            | ErrorKind::InternalCodegenError(_)
    )
}

pub(crate) fn reject_runtime_type_value(
    ty: Type,
    is_comptime: bool,
    span: Span,
) -> CompileResult<()> {
    if ty.is_comptime_type() && !is_comptime {
        return Err(CompileError::new(
            ErrorKind::ComptimeEvaluationFailed {
                reason: "a parameter of type `type` must be marked `comptime`".to_string(),
            },
            span,
        ));
    }
    Ok(())
}

/// Adjacent intervals inside one successful canonical expression analysis.
///
/// Provider-backed analysis publishes these fields with its existing body
/// completion event so detailed attribution does not add a second tracing
/// event per body.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ExpressionAnalysisBreakdown {
    pub(crate) setup_ns: u64,
    pub(crate) inference_precompute_ns: u64,
    pub(crate) inference_precompute_structural_ns: u64,
    pub(crate) inference_precompute_eval_provider_ns: u64,
    pub(crate) precompute_work: super::comptime_eval::ComptimePrecomputeAttribution,
    pub(crate) constraint_generation_ns: u64,
    pub(crate) unification_resolution_ns: u64,
    pub(crate) staged_frontier_bodies: u64,
    pub(crate) staged_frontier_instructions: u64,
    pub(crate) staged_fact_nodes: u64,
    pub(crate) staged_canonical_evaluations: u64,
    pub(crate) staged_constraints_generated: u64,
    pub(crate) staged_binding_scope_nodes: u64,
    pub(crate) staged_binding_materializations: u64,
    pub(crate) staged_binding_trie_updates: u64,
    pub(crate) staged_binding_trie_lookups: u64,
    pub(crate) staged_probe_nodes: u64,
    pub(crate) checked_const_index_evaluations: u64,
    pub(crate) checked_const_index_cache_hits: u64,
    pub(crate) checked_const_index_candidate_comparisons: u64,
    pub(crate) checked_const_index_comparison_nodes: u64,
    pub(crate) air_emission_validation_ns: u64,
}

/// Cancellation authority and staged-frontier instrumentation hooks
/// consulted between analysis steps.
pub(crate) trait HostInterrupts {
    /// Check the owning query before bounded frontier work or canonical
    /// comptime evaluation.  Standalone hosts explicitly return `Ok(())`.
    fn check_canceled(&self) -> CompileResult<()>;

    /// Borrowed query cancellation authority used by recursive constraint
    /// generation. Standalone hosts use the explicit no-op default.
    fn cancellation_probe(&self) -> Option<Box<dyn Fn() -> bool + '_>> {
        None
    }

    /// Host observation immediately before a sibling operand is attempted.
    /// Query-backed hosts use this only for cancellation-unwind tests.
    fn sibling_attempt_hook(&self) -> Option<Box<dyn Fn() + '_>> {
        None
    }

    /// Marks the beginning of a staged selector frontier. Query-backed hosts
    /// use this only for test instrumentation; it has no semantic effect.
    fn staged_frontier_started(&self) {}
}

/// The body's own storage: its RIR, interner, type pool, parameter
/// arena, known symbols, and lazy inference facts.
pub(crate) trait BodyAuthority {
    type InferenceFacts<'a>: LazyInferenceFacts
    where
        Self: 'a;

    fn inference_facts<'a>(&'a self, ctx: &'a InferenceContext) -> Self::InferenceFacts<'a>;

    fn body_param_data(&self, range: ParamRange) -> ParamRangeData;

    fn known_symbols(&self) -> &KnownSymbols;

    fn body_interner(&self) -> &ThreadedRodeo;

    /// Fallible form used by every body-derived spelling. Canonical hosts
    /// route this through their owning revision symbol policy; standalone
    /// hosts retain their private interner and its exact Lasso classification.
    fn try_intern_body_symbol(&self, text: impl AsRef<str>) -> Result<Spur, lasso::LassoErrorKind> {
        self.body_interner()
            .try_get_or_intern(text)
            .map_err(|error| error.kind())
    }

    fn body_type_pool(&self) -> &TypeInternPool;

    /// The live symbol of a callable owned by `struct_id` — a method
    /// (`P.get`), an associated function (`P::make`), or a destructor
    /// (`P.__drop`).
    ///
    /// Definition sites and call sites are one spelling family: the host
    /// renders both, so a second separator policy cannot appear on the call
    /// side and unjoin a map keyed by a member callable symbol (RUE-1236).
    fn body_member_callable_name(
        &self,
        struct_id: StructId,
        method: &str,
        has_self: bool,
    ) -> String;

    /// The interned handle for that spelling.
    ///
    /// Separate from rendering because a host may hold the generation's
    /// derived-spelling memo: an owner and member the shared space already
    /// issued handles for answer without rendering the join at all.
    fn try_member_callable_symbol(
        &self,
        struct_id: StructId,
        method: &str,
        has_self: bool,
    ) -> Result<Spur, lasso::LassoErrorKind> {
        self.try_intern_body_symbol(self.body_member_callable_name(struct_id, method, has_self))
    }

    fn body_rir_ref(&self) -> &Rir;

    /// Whole-arena census of inline type-constructor head shapes (RUE-596),
    /// taken by the body RIR index build. Zero proves the inference
    /// precompute's reachability scan would collect no candidates.
    fn body_inline_ctor_head_candidates(&self) -> usize;
}

/// Resolution of declaration-owned type syntax, array lengths, and
/// type identity questions against the host's semantic overlays.
pub(crate) trait TypeResolutionHost {
    fn resolve_structured_type_syntax(
        &mut self,
        request: StructuredTypeSyntaxRequest<'_>,
    ) -> TypeSyntaxResult;

    fn resolve_type_module_prefix(
        &mut self,
        request: ModulePrefixRequest<'_>,
    ) -> CompileResult<(ModuleId, Option<FileId>, String)>;

    fn resolve_array_length(&mut self, request: ArrayLengthRequest<'_>) -> CompileResult<u64>;

    fn strbuf_type(&self) -> Option<Type>;

    fn is_strbuf(&self, ty: Type) -> bool;

    fn types_equivalent(&self, left: Type, right: Type) -> bool;

    fn resolve_body_type(&mut self, syntax: RirTypeSyntaxRef, span: Span) -> CompileResult<Type>;

    fn resolve_body_type_with_substitutions(
        &mut self,
        syntax: RirTypeSyntaxRef,
        span: Span,
        type_substitutions: Option<&AHashMap<Spur, Type>>,
        value_substitutions: Option<&AHashMap<Spur, ConstValue>>,
        runtime_bindings: Option<&AHashSet<Spur>>,
    ) -> CompileResult<Type>;

    fn well_known_option(&self, payload: Type) -> Option<Type>;

    fn intern_array_type(&mut self, element: Type, length: u64) -> ArrayTypeId;
}

/// Exact declaration and call facts: functions, consts, modules,
/// structs, builtins, and the target. Host facts, not analyzer
/// callbacks.
pub(crate) trait DeclarationFacts {
    fn struct_id_for_name(&self, name: Spur) -> Option<StructId>;

    fn comptime_type_param_flags(&self, function: &FunctionCallInfo) -> Vec<bool>;

    fn function_param_type_syntax(
        &self,
        function: &FunctionCallInfo,
        param_index: usize,
    ) -> Option<StructuredTypeSyntax>;

    fn function_return_type_syntax(
        &self,
        function: &FunctionCallInfo,
    ) -> Option<StructuredTypeSyntax>;

    /// File whose declaration namespace owns the callable's retained type
    /// syntax. Provider-backed foreign callables override this; request-local
    /// callables use the body's span file.
    fn function_signature_root_file(&self, _function: &FunctionCallInfo) -> Option<FileId> {
        None
    }

    /// Whether the callable's signature applied an interface bound to one of
    /// its own type parameters (`comptime a: W(T, 2)` where `W` takes
    /// `comptime T: Equatable`). The resolved signature cannot carry that
    /// bound, so each call checks it by resolving the signature's type syntax
    /// under the call's arguments (spec 6.8:15).
    fn function_signature_applies_generic_bounds(&self, _function: &FunctionCallInfo) -> bool {
        false
    }

    /// Reduce a comptime call whose body is not owned by this request. `None`
    /// means the callable is request-local and the ordinary evaluator should
    /// read its body; `Some` is the provider's exact reduction result and must
    /// never fall back to a request-local RIR handle.
    fn reduce_external_comptime_call(
        &mut self,
        _name: Spur,
        _callee_types: &AHashMap<Spur, Type>,
        _callee_values: &AHashMap<Spur, ConstValue>,
        _span: Span,
    ) -> Option<CompileResult<Option<ConstValue>>> {
        None
    }

    fn function_info(&self, name: Spur) -> Option<FunctionCallInfo>;

    fn function_body_info(&self, name: Spur) -> Option<FunctionInfo>;

    fn value_const(&self, file: FileId, name: Spur) -> Option<ConstInfo>;

    fn source_function_name(&self, name: Spur) -> Spur;

    fn resolve_function_name_local(&self, name: Spur, file: FileId) -> Option<Spur>;

    fn module_def(&self, module: ModuleId) -> ModuleDef;

    fn struct_in_file(&self, file: FileId, name: Spur) -> Option<StructId>;

    fn builtin_struct(&self, name: Spur) -> Option<StructId>;

    fn target(&self) -> Target;

    fn builtin_arch_id(&self) -> Option<EnumId>;

    fn builtin_os_id(&self) -> Option<EnumId>;

    fn builtin_data_model_id(&self) -> Option<EnumId>;

    fn destructor_span(&self, struct_id: StructId) -> Option<Span>;

    fn infectious_linear_reason(&self, struct_id: StructId) -> Option<(String, String)>;

    fn require_preview(
        &self,
        feature: rue_error::PreviewFeature,
        what: &str,
        span: Span,
    ) -> CompileResult<()>;

    /// The interface facts of `interface` when it is an `interface` shell
    /// (spec 6.8), or `None` for an ordinary struct.
    fn interface_facts(&mut self, interface: StructId) -> Option<InterfaceFacts>;

    /// The associated type `name` declared in the body of the struct
    /// `subject` (`pub const Name = Type;`, spec 6.8:10).
    fn assoc_type(&mut self, subject: Type, name: &str) -> Option<Type>;

    /// Every conformance assertion for `subject` this body can see: the
    /// subject's struct-header list and the freestanding assertions of the
    /// selected program's import graph (spec 6.8:15).
    fn conformance_assertions(&mut self, subject: Type) -> Vec<ConformanceAssertion>;

    /// The interfaces bounding comptime parameter `index` of `function`
    /// (spec 6.8:14); empty for an unbounded parameter.
    fn comptime_parameter_bounds(
        &mut self,
        function: &FunctionCallInfo,
        index: usize,
    ) -> Vec<StructId>;

    /// The signature of requirement `name` of `interface` with `self_type`
    /// substituted for `Self` and `assoc_types` for the interface's
    /// associated-constant names (spec 6.8:10). `None` when the interface
    /// declares no such requirement.
    fn interface_requirement_signature(
        &mut self,
        interface: StructId,
        name: &str,
        self_type: Type,
        assoc_types: &[(Arc<str>, Type)],
        span: Span,
    ) -> CompileResult<Option<RequirementSignature>>;

    /// The user-facing name of a skolem struct (spec 6.8:20) — the bounded
    /// parameter it stands for — or `None` for an ordinary struct.
    fn skolem_display_name(&mut self, struct_id: StructId) -> Option<Arc<str>>;

    /// Whether a skolem's synthesized members are already installed.
    fn skolem_prepared(&self, struct_id: StructId) -> bool;

    /// The span of the analyzed function's comptime parameter that a skolem
    /// stands for, where a bound-set conflict is reported (spec 6.8:21);
    /// the function's own span when the parameter cannot be located.
    fn skolem_parameter_span(&self, display: &str) -> Span;

    /// Install the synthesized inherent members of a skolem (spec 6.8:20)
    /// so the ordinary named-method lookup answers for it.
    fn install_skolem_members(
        &mut self,
        struct_id: StructId,
        members: Vec<super::analysis::SkolemMember>,
    );

    fn declaration_binding_active(&self) -> bool;

    fn known_linear_during_binding(&self, ty: Type) -> Option<bool>;

    fn known_drop_glue_during_binding(&self, ty: Type) -> Option<bool>;

    fn trusted_try_producer(&self, ty: Type) -> Option<super::anon_structs::TrustedTryProducer>;

    /// The durable source's test seam of the same name
    /// (`DurableBodyLookupSource::withholds_inline_import_head_fact`):
    /// `false` in every production build (RUE-2474).
    fn withholds_inline_import_head_fact(&self) -> bool;

    fn resolve_canonical_import(
        &self,
        import_path: &str,
        span: Span,
    ) -> CompileResult<crate::ModuleId>;
}

/// Request-local ledgers for anonymous nominals: issued identities,
/// generated ids, captures, substitutions, and the stable-symbol
/// components minted for them.
pub(crate) trait AnonymousNominalLedger {
    fn allocate_method_params(
        &mut self,
        names: impl IntoIterator<Item = Spur>,
        types: impl IntoIterator<Item = Type>,
        modes: impl IntoIterator<Item = RirParamMode>,
        comptime: impl IntoIterator<Item = bool>,
    ) -> ParamRange;

    fn install_anonymous_method(&mut self, key: (StructId, Spur), info: MethodInfo);

    fn generated_structs(&self) -> &AHashMap<Spur, StructId>;

    fn generated_structs_mut(&mut self) -> &mut AHashMap<Spur, StructId>;

    fn generated_enums_mut(&mut self) -> &mut AHashMap<Spur, EnumId>;

    fn anonymous_struct_id(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Result<Option<StructId>, crate::SemanticBodyExportFailure>;

    fn anonymous_enum_id(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Result<Option<EnumId>, crate::SemanticBodyExportFailure>;

    fn anonymous_struct_identities_mut(
        &mut self,
    ) -> &mut AHashMap<super::anon_structs::IssuedAnonymousNominalKey, StructId>;

    fn anonymous_enum_identities_mut(
        &mut self,
    ) -> &mut AHashMap<super::anon_structs::IssuedAnonymousNominalKey, EnumId>;

    /// Struct ids declared for anonymous nominals whose shape is still being
    /// resolved. `Self` names the struct while its own field types resolve
    /// (spec 6.4:18), so the nominal has to exist before its shape does; the
    /// entry is consumed by the registration that completes it.
    fn anonymous_struct_declarations_mut(
        &mut self,
    ) -> &mut AHashMap<super::anon_structs::IssuedAnonymousNominalKey, StructId>;

    fn anonymous_digest_owner(
        &self,
        digest: u128,
    ) -> Option<&super::anon_structs::IssuedAnonymousNominalKey>;

    fn install_anonymous_digest_owner(
        &mut self,
        digest: u128,
        identity: super::anon_structs::IssuedAnonymousNominalKey,
    );

    #[cfg(test)]
    fn forced_anonymous_digest(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<u128>;

    fn install_canonical_anonymous_type(
        &mut self,
        ty: Type,
        identity: super::anon_structs::IssuedAnonymousNominalKey,
    );

    fn anonymous_struct_methods_mut(
        &mut self,
    ) -> &mut AHashMap<StructId, Vec<super::AnonMethodSig>>;

    fn anonymous_struct_captures_mut(
        &mut self,
    ) -> &mut AHashMap<StructId, AHashMap<Spur, ConstValue>>;

    fn anonymous_struct_ids_mut(&mut self) -> &mut AHashSet<StructId>;

    fn anonymous_enum_ids_mut(&mut self) -> &mut AHashSet<EnumId>;

    fn canonical_type_instance(
        &self,
        ty: Type,
    ) -> Result<super::anon_structs::IssuedTypeInstanceKey, crate::SemanticBodyExportFailure>;

    /// Bind a body-local call symbol to a synthesized callable identity.
    ///
    /// Ordinary calls name a declaration, so body export resolves them by
    /// looking the symbol's declaration up. A compiler-synthesized callee has no
    /// declaration to look up: the analysis that emits the call is also the only
    /// thing that knows what it is calling, so it records the identity here and
    /// export publishes that instead. The test-body `?` failure arm is the one
    /// caller (ADR-0083 §1).
    fn register_synthesized_callable(&self, symbol: Spur, identity: IssuedFunctionInstanceKey);

    /// The source coordinate of a span in this body's own file, as
    /// `(physical path, 1-based line, 1-based column)`.
    ///
    /// Spans travel as byte offsets and become coordinates only when a
    /// diagnostic is rendered, which is right for every consumer but one: a
    /// test body's `?` puts its own site into the code it generates
    /// (ADR-0083 §1), and generated code cannot defer. Resolving it through the
    /// body's source locator keeps that one coordinate identical to the one a
    /// diagnostic for the same span would print. `None` when the span belongs
    /// to another file or the host has no locator.
    fn body_source_coordinate(&self, span: Span) -> Option<(std::sync::Arc<str>, u32, u32)>;

    fn canonical_argument_value(
        &self,
        value: ConstValue,
    ) -> Result<
        crate::CanonicalArgumentValue<crate::SemanticDefinitionToken, crate::SemanticModuleToken>,
        crate::SemanticBodyExportFailure,
    >;

    fn function_identity(
        &self,
        symbol: Spur,
    ) -> Result<crate::SemanticDefinitionToken, crate::SemanticBodyExportFailure>;

    fn stable_definition_symbol_component(&self, token: &crate::SemanticDefinitionToken) -> String;

    fn stable_module_symbol_component(&self, token: &crate::SemanticModuleToken) -> String;

    fn replace_active_anonymous_producer(
        &mut self,
        producer: Option<IssuedStableProducerId>,
    ) -> Option<IssuedStableProducerId>;

    fn active_anonymous_producer(&self) -> Option<&IssuedStableProducerId>;

    fn set_anon_struct_type_subst(&mut self, struct_id: StructId, subst: AHashMap<Spur, Type>);

    fn anon_struct_type_subst(&self, struct_id: StructId) -> AHashMap<Spur, Type>;

    fn anon_struct_captured_values(&self, struct_id: StructId) -> AHashMap<Spur, ConstValue>;

    fn set_anon_transfer_metadata(
        &mut self,
        _struct_id: StructId,
        _thread_bound: bool,
        _unchecked_transfer_reason: Option<Arc<str>>,
    ) {
    }

    fn anon_transfer_metadata(&self, _struct_id: StructId) -> Option<(bool, Option<Arc<str>>)> {
        None
    }
}

/// Mutable per-body analysis ledgers: work records, recovered errors,
/// dependency observers, and deferred ownership gates.
pub(crate) trait AnalysisLedgers {
    fn record_expression_analysis_breakdown(&mut self, _breakdown: ExpressionAnalysisBreakdown) {}

    fn body_declaration_type_observer(
        &self,
    ) -> Option<&(
        FileId,
        String,
        Option<String>,
        DeclarationTypeDependencySourceKind,
        DeclarationTypeDependencyKind,
    )>;

    fn body_analysis_work_mut(&mut self) -> &mut BodyAnalysisWork;

    fn record_resolved_declaration_type(&mut self, ty: Type);

    fn body_analysis_error_recovery(&self) -> bool;

    /// Whether a body error can be isolated to the current statement. Hosts
    /// must keep cancellation, resource exhaustion, invalid compiler input,
    /// ownership, and publication failures fatal even when statement recovery
    /// is enabled.
    fn body_analysis_error_is_recoverable(&self, error: &CompileError) -> bool {
        // These diagnostics describe an isolated expression or binding. Keep
        // this list explicit: numeric error-code bands also contain ownership
        // and other stateful failures whose rollback cannot be trusted.
        matches!(
            error.kind,
            ErrorKind::UndefinedVariable(_)
                | ErrorKind::UndefinedFunction(_)
                | ErrorKind::AssignToImmutable(_)
                | ErrorKind::InoutArgOfImmutable { .. }
                | ErrorKind::InoutSelfOfImmutable { .. }
                | ErrorKind::UnknownType(_)
                | ErrorKind::TypeMismatch { .. }
                | ErrorKind::WrongArgumentCount { .. }
                | ErrorKind::StrViewReassignment
        )
    }

    fn body_analysis_first_recovered_error(&self) -> Option<CompileError>;

    fn body_analysis_recovered_errors_mut(&mut self) -> &mut Vec<CompileError>;

    fn body_dependency_observer(&self) -> Option<AnalyzedBodyOwnerEvent>;

    fn record_body_named_dependency(&mut self, target: super::NamedConstDependencyTargetEvent);

    fn record_body_callable_dependency(&mut self, symbol: Spur);

    fn record_specialization_dependency(
        &mut self,
        identity: crate::FunctionInstanceKey<
            crate::SemanticDefinitionToken,
            crate::SemanticModuleToken,
        >,
    );

    fn deferred_requirements_gates_mut(&mut self) -> &mut Vec<super::DeferredRequirement>;
}

/// Where an anonymous type's literal lives, for diagnostics that suggest
/// naming the type (RUE-2589).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnonymousLocality {
    /// A named type, a constructor application or a module constant: a
    /// module-level item can name it.
    Nameable,
    /// A literal local to a function body.
    FunctionLocal,
    /// A literal local to a type constructor's body (`A(i64).B`).
    ConstructorLocal,
}

/// The presentation authority for type names in body diagnostics.
pub(crate) trait DiagnosticPresentation {
    fn has_ctor_type_display(&self, ty: Type) -> bool;

    fn record_body_ctor_type_display(&mut self, ty: Type, display: String);

    fn friendly_type_display(&self, ty: Type) -> String;

    /// Render the two sides of a type comparison together, adding source
    /// provenance only when distinct nominal types would otherwise look the
    /// same to the reader.
    fn friendly_type_display_pair(&self, expected: Type, found: Type) -> (String, String) {
        (
            self.friendly_type_display(expected),
            self.friendly_type_display(found),
        )
    }

    /// Where `ty`'s literal lives, if it is an anonymous nominal (RUE-2589).
    fn anonymous_type_locality(&self, ty: Type) -> AnonymousLocality;

    /// Record the `let` name the anonymous nominal `identity` is bound to,
    /// for presentation only (RUE-2589).
    fn record_anonymous_binding(
        &mut self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
        binding: Arc<str>,
        line: Option<u32>,
    );
}

/// The neutral receiver contract consumed by the canonical ordinary-body engine.
///
/// This is intentionally narrower than the eventual full engine state. It
/// covers the body authority, semantic overlays, and exact point facts needed
/// by the ordinary expression engine. Transaction publication remains outside
/// this extraction.
pub(crate) trait OrdinaryBodyAnalysisHost:
    BodyAnalysisReadHost
    + Sized
    + HostInterrupts
    + BodyAuthority
    + TypeResolutionHost
    + DeclarationFacts
    + AnonymousNominalLedger
    + AnalysisLedgers
    + DiagnosticPresentation
{
}

/// How an unqualified call name reached its callee (RUE-2161).
///
/// The callee key is the same either way; the alias arm additionally carries
/// the constant the name was bound by, because a site that reached its callee
/// through an alias depends on that constant as well as on the target.
#[derive(Debug, Clone)]
pub(crate) enum ResolvedCalleeName {
    /// A function declared in the naming file.
    Local(Spur),
    /// A `const F = <function>;` binding in the naming file.
    Alias { callee: Spur, alias: ConstInfo },
}

impl ResolvedCalleeName {
    pub(crate) fn callee(self) -> Spur {
        match self {
            Self::Local(callee) | Self::Alias { callee, .. } => callee,
        }
    }
}

/// A callee and the substitution one call applies to it, in name order.
type SignatureBoundsKey = (ParamRange, Vec<(Spur, Type)>, Vec<(Spur, ConstValue)>);

/// Inherent-method receiver for the generic ordinary-body algorithm.
///
/// The engine owns no analyzer representation or alternate semantic algorithm.
/// It carries only the host-owned body-analysis-local successful reduction
/// memo needed by the ordinary comptime path. Both concrete hosts enter the
/// same methods through this receiver.
pub(crate) struct OrdinaryBodyEngine<'h, H: OrdinaryBodyAnalysisHost> {
    storage: &'h mut H,
    comptime_reduction_memo:
        ComptimeCompletedCallMemo<IssuedStableProducerId, Target, Type, ConstValue, ConstValue>,
    /// Conformance assertions this body has already verified against the
    /// subject's inherent members (spec 6.8:10), keyed by subject type and
    /// interface. Repeated assertions of one fact are identical (spec
    /// 6.8:11), so one verification per body answers every call relying on
    /// it.
    pub(super) verified_conformances: AHashSet<(Type, StructId)>,
    /// Calls whose callee signature's applied bounds this body has already
    /// checked, keyed by the callee and its substitution: re-resolving the
    /// same signature under the same arguments reaches the same answer.
    checked_signature_bounds: AHashSet<SignatureBoundsKey>,
    /// The loop-head states settled for the loop nest being analysed, reused
    /// across the enclosing loops' rechecks (RUE-2354).
    pub(super) loop_head_hints: LoopHeadHints,
    /// How many loop-head rechecks (discarded passes) are in progress.
    pub(super) loop_recheck_depth: usize,
    /// The spans of moves that a loop's later-iteration exit, and not its
    /// first iteration's, leaves unrestored; recorded outside rechecks only,
    /// so a use after the loop can say why the value is moved (RUE-2354).
    pub(super) later_iteration_exit_moves: AHashSet<Span>,
    /// Every member callable symbol this engine has rendered, with the
    /// member it names, so AIR validation can find a method call's declared
    /// signature without rendering the symbol again (RUE-2452).
    member_symbols: std::cell::RefCell<AHashMap<Spur, (StructId, Spur)>>,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ComptimeReductionTestStats {
    pub(crate) misses: usize,
    pub(crate) hits: usize,
    pub(crate) publications: usize,
    pub(crate) canonical_issuances: usize,
    pub(crate) non_successful_completions: usize,
    pub(crate) last_known_integer: Option<i128>,
    pub(crate) max_entries: usize,
    pub(crate) body_instances_dropped: usize,
    pub(crate) last_dropped_entries: usize,
}

#[cfg(test)]
thread_local! {
    static COMPTIME_REDUCTION_TEST_STATS: std::cell::Cell<ComptimeReductionTestStats> =
        const { std::cell::Cell::new(ComptimeReductionTestStats {
            misses: 0,
            hits: 0,
            publications: 0,
            canonical_issuances: 0,
            non_successful_completions: 0,
            last_known_integer: None,
            max_entries: 0,
            body_instances_dropped: 0,
            last_dropped_entries: 0,
        }) };
    static COMPTIME_REDUCTION_TEST_KEYS: std::cell::RefCell<Vec<ComptimeCallKey<IssuedStableProducerId, Target, Type, ConstValue>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(test)]
pub(crate) fn reset_comptime_reduction_test_stats() {
    COMPTIME_REDUCTION_TEST_STATS.with(|stats| stats.set(ComptimeReductionTestStats::default()));
    COMPTIME_REDUCTION_TEST_KEYS.with(|keys| keys.borrow_mut().clear());
}

#[cfg(test)]
pub(crate) fn comptime_reduction_test_keys()
-> Vec<ComptimeCallKey<IssuedStableProducerId, Target, Type, ConstValue>> {
    COMPTIME_REDUCTION_TEST_KEYS.with(|keys| keys.borrow().clone())
}

#[cfg(test)]
pub(crate) fn comptime_reduction_test_stats() -> ComptimeReductionTestStats {
    COMPTIME_REDUCTION_TEST_STATS.with(std::cell::Cell::get)
}

#[cfg(test)]
fn update_comptime_reduction_test_stats(update: impl FnOnce(&mut ComptimeReductionTestStats)) {
    COMPTIME_REDUCTION_TEST_STATS.with(|stats| {
        let mut current = stats.get();
        update(&mut current);
        stats.set(current);
    });
}

impl<'h, H: OrdinaryBodyAnalysisHost> OrdinaryBodyEngine<'h, H> {
    pub(crate) fn new(storage: &'h mut H) -> Self {
        Self {
            storage,
            comptime_reduction_memo: ComptimeCompletedCallMemo::new(),
            verified_conformances: AHashSet::new(),
            checked_signature_bounds: AHashSet::new(),
            loop_head_hints: LoopHeadHints::default(),
            loop_recheck_depth: 0,
            later_iteration_exit_moves: AHashSet::new(),
            member_symbols: Default::default(),
        }
    }

    pub(crate) fn lookup_comptime_reduction(
        &self,
        key: &ComptimeCallKey<IssuedStableProducerId, Target, Type, ConstValue>,
    ) -> Option<ConstValue> {
        match self.comptime_reduction_memo.lookup(key) {
            ComptimeCallMemoLookup::Memoized(ComptimeMemoizedOutcome::Known(value)) => {
                #[cfg(test)]
                update_comptime_reduction_test_stats(|stats| stats.hits += 1);
                Some(value.clone())
            }
            ComptimeCallMemoLookup::Memoized(_) | ComptimeCallMemoLookup::Miss => None,
        }
    }

    pub(crate) fn memoize_comptime_reduction(
        &mut self,
        key: ComptimeCallKey<IssuedStableProducerId, Target, Type, ConstValue>,
        value: ConstValue,
    ) {
        // The key is admitted only after a completed call has been evaluated.
        // A duplicate would indicate an impossible second completion of the
        // same frame, so retain the first successful result deterministically.
        let insertion = self
            .comptime_reduction_memo
            .insert(key, ComptimeMemoizedOutcome::Known(value.clone()))
            .is_ok();
        #[cfg(test)]
        if insertion {
            update_comptime_reduction_test_stats(|stats| {
                stats.publications += 1;
                stats.last_known_integer = value.as_int_value();
                stats.max_entries = stats.max_entries.max(self.comptime_reduction_memo.len());
            });
        }
        #[cfg(not(test))]
        let _ = insertion;
    }

    #[cfg(test)]
    pub(crate) fn record_comptime_reduction_miss(&self) {
        update_comptime_reduction_test_stats(|stats| stats.misses += 1);
    }

    #[cfg(test)]
    pub(crate) fn record_comptime_reduction_key(
        &self,
        key: &ComptimeCallKey<IssuedStableProducerId, Target, Type, ConstValue>,
    ) {
        COMPTIME_REDUCTION_TEST_KEYS.with(|keys| keys.borrow_mut().push(key.clone()));
    }

    #[cfg(test)]
    pub(crate) fn record_comptime_canonical_issuance(&self) {
        update_comptime_reduction_test_stats(|stats| stats.canonical_issuances += 1);
    }

    #[cfg(test)]
    pub(crate) fn record_non_successful_comptime_completion(&self) {
        update_comptime_reduction_test_stats(|stats| stats.non_successful_completions += 1);
    }

    pub(crate) fn check_canceled(&self) -> CompileResult<()> {
        self.storage.check_canceled()
    }

    pub(crate) fn cancellation_probe(&self) -> Option<Box<dyn Fn() -> bool + '_>> {
        self.storage.cancellation_probe()
    }

    pub(crate) fn sibling_attempt_hook(&self) -> Option<Box<dyn Fn() + '_>> {
        self.storage.sibling_attempt_hook()
    }

    pub(crate) fn staged_frontier_started(&self) {
        self.storage.staged_frontier_started();
    }

    pub(crate) fn body_rir_ref(&self) -> &Rir {
        self.storage.body_rir_ref()
    }
    pub(crate) fn body_inline_ctor_head_candidates(&self) -> usize {
        self.storage.body_inline_ctor_head_candidates()
    }
    pub(crate) fn body_interner(&self) -> &ThreadedRodeo {
        self.storage.body_interner()
    }
    pub(crate) fn intern_body_symbol(&self, text: impl AsRef<str>) -> CompileResult<Spur> {
        self.storage.try_intern_body_symbol(text).map_err(|kind| {
            CompileError::without_span(rue_error::interner_error_kind(
                kind,
                "body symbol interning failed",
            ))
        })
    }
    pub(crate) fn intern_index_path_segment(&self, index: u64) -> CompileResult<Spur> {
        self.intern_body_symbol(index.to_string())
    }
    pub(crate) fn body_type_pool(&self) -> &TypeInternPool {
        self.storage.body_type_pool()
    }
    pub(crate) fn body_param_data(&self, range: ParamRange) -> ParamRangeData {
        self.storage.body_param_data(range)
    }
    pub(crate) fn known_symbols(&self) -> &KnownSymbols {
        self.storage.known_symbols()
    }
    pub(crate) fn active_anonymous_producer(&self) -> Option<&IssuedStableProducerId> {
        self.storage.active_anonymous_producer()
    }
    pub(crate) fn function_info(&self, name: Spur) -> Option<FunctionCallInfo> {
        DeclarationFacts::function_info(self.storage, name)
    }
    pub(crate) fn function_body_info(&self, name: Spur) -> Option<FunctionInfo> {
        self.storage.function_body_info(name)
    }
    pub(crate) fn function_identity(
        &self,
        symbol: Spur,
    ) -> Result<crate::SemanticDefinitionToken, crate::SemanticBodyExportFailure> {
        self.storage.function_identity(symbol)
    }
    pub(crate) fn canonical_type_instance(
        &self,
        ty: Type,
    ) -> Result<super::anon_structs::IssuedTypeInstanceKey, crate::SemanticBodyExportFailure> {
        self.storage.canonical_type_instance(ty)
    }
    pub(crate) fn register_synthesized_callable(
        &self,
        symbol: Spur,
        identity: IssuedFunctionInstanceKey,
    ) {
        self.storage.register_synthesized_callable(symbol, identity);
    }
    pub(crate) fn body_source_coordinate(
        &self,
        span: Span,
    ) -> Option<(std::sync::Arc<str>, u32, u32)> {
        self.storage.body_source_coordinate(span)
    }
    pub(crate) fn value_const(&self, key: &(FileId, Spur)) -> Option<ConstInfo> {
        DeclarationFacts::value_const(self.storage, key.0, key.1)
    }
    pub(crate) fn source_function_name(&self, name: Spur) -> Spur {
        DeclarationFacts::source_function_name(self.storage, name)
    }
    pub(crate) fn resolve_function_name_local(&self, name: Spur, file: FileId) -> Option<Spur> {
        DeclarationFacts::resolve_function_name_local(self.storage, name, file)
    }
    /// The callee a function-valued `const` alias names, with the alias's own
    /// constant, when `name` is bound in `file` by `const F = <function>;`.
    ///
    /// The callee symbol is the exact internal key the target's own spelling
    /// resolves to, so an alias is a second name for one callee rather than a
    /// second callee (RUE-2161).
    pub(crate) fn const_function_alias(
        &self,
        file: FileId,
        name: Spur,
    ) -> Option<(Spur, ConstInfo)> {
        let info = self.value_const(&(file, name))?;
        let callee = info.value.as_function()?;
        Some((callee.spur(), info))
    }
    /// How an unqualified source name reaches its callee in `file`.
    ///
    /// One resolution order for every consumer: a file-local function name,
    /// and only when there is none, a function-valued `const` alias. Canonical
    /// merge validation rejects a file that declares both, so the order is a
    /// cost decision — an ordinary call pays no constant lookup — rather than
    /// a precedence rule. Call analysis, the staged inference pre-pass, and
    /// comptime call admission all read this, so a call spelled through an
    /// alias reaches the same callee identity — and therefore the same
    /// specialization, signature, and inference facts — as the target's own
    /// spelling (RUE-2161).
    pub(crate) fn resolve_callee_name(
        &self,
        name: Spur,
        file: FileId,
    ) -> Option<ResolvedCalleeName> {
        if let Some(local) = self.resolve_function_name_local(name, file) {
            return Some(ResolvedCalleeName::Local(local));
        }
        let (callee, alias) = self.const_function_alias(file, name)?;
        Some(ResolvedCalleeName::Alias { callee, alias })
    }
    /// The internal callee key [`Self::resolve_callee_name`] selects.
    pub(crate) fn resolve_callee_name_local(&self, name: Spur, file: FileId) -> Option<Spur> {
        self.resolve_callee_name(name, file)
            .map(ResolvedCalleeName::callee)
    }
    pub(crate) fn module_def(&self, module: ModuleId) -> ModuleDef {
        DeclarationFacts::module_def(self.storage, module)
    }
    pub(crate) fn file_module_is_trusted_standard_library(&self, file: FileId) -> bool {
        self.storage
            .endpoint_file_is_trusted_standard_library(file.index())
    }
    pub(crate) fn struct_in_file(&self, file: FileId, name: Spur) -> Option<StructId> {
        DeclarationFacts::struct_in_file(self.storage, file, name)
    }
    pub(crate) fn builtin_struct(&self, name: Spur) -> Option<StructId> {
        DeclarationFacts::builtin_struct(self.storage, name)
    }
    pub(crate) fn target(&self) -> Target {
        self.storage.target()
    }
    pub(crate) fn builtin_arch_id(&self) -> Option<EnumId> {
        self.storage.builtin_arch_id()
    }
    pub(crate) fn builtin_os_id(&self) -> Option<EnumId> {
        self.storage.builtin_os_id()
    }
    pub(crate) fn builtin_data_model_id(&self) -> Option<EnumId> {
        self.storage.builtin_data_model_id()
    }
    pub(crate) fn destructor_span(&self, struct_id: StructId) -> Option<Span> {
        self.storage.destructor_span(struct_id)
    }
    pub(crate) fn infectious_linear_reason(&self, struct_id: StructId) -> Option<(String, String)> {
        self.storage.infectious_linear_reason(struct_id)
    }
    pub(crate) fn well_known_option(&self, payload: Type) -> Option<Type> {
        self.storage.well_known_option(payload)
    }
    pub(crate) fn set_anon_struct_type_subst(
        &mut self,
        struct_id: StructId,
        subst: AHashMap<Spur, Type>,
    ) {
        self.storage.set_anon_struct_type_subst(struct_id, subst)
    }
    pub(crate) fn body_dependency_observer(&self) -> Option<AnalyzedBodyOwnerEvent> {
        self.storage.body_dependency_observer()
    }
    pub(crate) fn record_body_named_dependency(
        &mut self,
        target: super::NamedConstDependencyTargetEvent,
    ) {
        self.storage.record_body_named_dependency(target)
    }
    pub(crate) fn record_body_callable_dependency(&mut self, symbol: Spur) {
        self.storage.record_body_callable_dependency(symbol)
    }
    pub(crate) fn record_body_method_dependency(
        &mut self,
        key: (StructId, Spur),
    ) -> CompileResult<()> {
        let Some(info) = self.method_info(key) else {
            return Ok(());
        };
        let symbol =
            self.method_symbol_handle(key.0, self.body_interner().resolve(&key.1), info.has_self)?;
        self.record_body_callable_dependency(symbol);
        Ok(())
    }
    pub(crate) fn record_specialization_dependency(
        &mut self,
        identity: crate::FunctionInstanceKey<
            crate::SemanticDefinitionToken,
            crate::SemanticModuleToken,
        >,
    ) {
        self.storage.record_specialization_dependency(identity)
    }
    pub(crate) fn body_analysis_recovered_errors_mut(&mut self) -> &mut Vec<CompileError> {
        self.storage.body_analysis_recovered_errors_mut()
    }
    pub(crate) fn body_analysis_error_is_recoverable(&self, error: &CompileError) -> bool {
        self.storage.body_analysis_error_is_recoverable(error)
    }
    pub(crate) fn get_or_create_array_type(&mut self, element: Type, length: u64) -> ArrayTypeId {
        self.storage.intern_array_type(element, length)
    }
    pub(crate) fn pre_create_array_types_from_infer_type(&mut self, ty: &InferType) {
        match ty {
            InferType::Array { element, length } => {
                self.pre_create_array_types_from_infer_type(element);
                let element = self.infer_type_to_concrete_type_for_key(element);
                if element != Type::ERROR && !Self::is_non_internable_element(element) {
                    self.get_or_create_array_type(element, *length);
                }
            }
            InferType::Concrete(_) | InferType::Var(_) | InferType::IntLiteral => {}
        }
    }
    pub(crate) fn require_preview(
        &self,
        feature: rue_error::PreviewFeature,
        what: &str,
        span: Span,
    ) -> CompileResult<()> {
        self.storage.require_preview(feature, what, span)
    }
    pub(crate) fn interface_facts(&mut self, interface: StructId) -> Option<InterfaceFacts> {
        self.storage.interface_facts(interface)
    }
    pub(crate) fn assoc_type(&mut self, subject: Type, name: &str) -> Option<Type> {
        self.storage.assoc_type(subject, name)
    }
    pub(crate) fn conformance_assertions(&mut self, subject: Type) -> Vec<ConformanceAssertion> {
        self.storage.conformance_assertions(subject)
    }
    pub(crate) fn comptime_parameter_bounds(
        &mut self,
        function: &FunctionCallInfo,
        index: usize,
    ) -> Vec<StructId> {
        self.storage.comptime_parameter_bounds(function, index)
    }
    pub(crate) fn interface_requirement_signature(
        &mut self,
        interface: StructId,
        name: &str,
        self_type: Type,
        assoc_types: &[(Arc<str>, Type)],
        span: Span,
    ) -> CompileResult<Option<RequirementSignature>> {
        self.storage
            .interface_requirement_signature(interface, name, self_type, assoc_types, span)
    }
    pub(crate) fn skolem_display_name(&mut self, struct_id: StructId) -> Option<Arc<str>> {
        self.storage.skolem_display_name(struct_id)
    }
    pub(crate) fn skolem_prepared(&self, struct_id: StructId) -> bool {
        self.storage.skolem_prepared(struct_id)
    }
    pub(crate) fn skolem_parameter_span(&self, display: &str) -> Span {
        self.storage.skolem_parameter_span(display)
    }
    pub(crate) fn install_skolem_members(
        &mut self,
        struct_id: StructId,
        members: Vec<super::analysis::SkolemMember>,
    ) {
        self.storage.install_skolem_members(struct_id, members)
    }
    pub(crate) fn format_type_name(&self, ty: Type) -> String {
        self.storage.friendly_type_display(ty)
    }

    /// Where `ty`'s literal lives, if it is an anonymous struct or enum
    /// (RUE-2589).
    pub(crate) fn anonymous_type_locality(&self, ty: Type) -> AnonymousLocality {
        self.storage.anonymous_type_locality(ty)
    }

    /// Record the `let` name an anonymous struct or enum literal is bound to
    /// (`let I = struct { .. };`) before its shape resolves, so diagnostics
    /// call the nominal by it (RUE-2589). Presentation only.
    pub(crate) fn record_anonymous_binding(
        &mut self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
        binding: Spur,
        span: Span,
    ) {
        let binding = Arc::from(self.body_interner().resolve(&binding));
        let line = self.body_source_coordinate(span).map(|(_, line, _)| line);
        self.storage
            .record_anonymous_binding(identity, binding, line);
    }

    /// Render an inference type through the same presentation authority as
    /// concrete body types. Inference arrays and variables are structural
    /// syntax, but concrete leaves can be anonymous nominals whose friendly
    /// identity is owned by the provider.
    pub(crate) fn format_infer_type_name(&self, ty: &InferType) -> String {
        match ty {
            InferType::Concrete(ty) => self.format_type_name(*ty),
            // Unsolved variables can reach diagnostics before defaulting or
            // recovery. Their allocation IDs are an inference detail, so use
            // a stable placeholder in user-facing type names.
            InferType::Var(_) => "_".to_string(),
            InferType::IntLiteral => "{integer}".to_string(),
            InferType::Array { element, length } => {
                crate::types::array_type_name(&self.format_infer_type_name(element), *length)
            }
        }
    }

    pub(crate) fn format_type_pair(&self, expected: Type, found: Type) -> (String, String) {
        self.storage.friendly_type_display_pair(expected, found)
    }

    /// Render compared inference types together so equal short names for
    /// distinct nominal identities can be disambiguated at the point they
    /// collide, without changing ordinary type spellings.
    pub(crate) fn format_infer_type_pair(
        &self,
        expected: &InferType,
        found: &InferType,
    ) -> (String, String) {
        match (expected, found) {
            (
                InferType::Array {
                    element: expected,
                    length: expected_length,
                },
                InferType::Array {
                    element: found,
                    length: found_length,
                },
            ) if expected_length == found_length => {
                let (expected, found) = self.format_infer_type_pair(expected, found);
                (
                    crate::types::array_type_name(&expected, *expected_length),
                    crate::types::array_type_name(&found, *found_length),
                )
            }
            (InferType::Concrete(expected), InferType::Concrete(found)) => {
                self.storage.friendly_type_display_pair(*expected, *found)
            }
            _ => (
                self.format_infer_type_name(expected),
                self.format_infer_type_name(found),
            ),
        }
    }

    /// Render a type for an internal invariant message. These messages are
    /// deliberately excluded from the user-facing display authority: their
    /// raw nominal spelling helps identify an impossible compiler state.
    pub(crate) fn format_internal_type_name(&self, ty: Type) -> String {
        ty.safe_name_with_pool(Some(self.body_type_pool()))
    }
    pub(crate) fn comptime_type_param_flags(&self, function: &FunctionCallInfo) -> Vec<bool> {
        self.storage.comptime_type_param_flags(function)
    }
    pub(crate) fn reduce_external_comptime_call(
        &mut self,
        name: Spur,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> Option<CompileResult<Option<ConstValue>>> {
        self.storage
            .reduce_external_comptime_call(name, callee_types, callee_values, span)
    }
    pub(crate) fn resolve_type(&mut self, type_sym: Spur, span: Span) -> CompileResult<Type> {
        self.resolve_type_with_substitutions(type_sym, span, None, None)
    }
    pub(crate) fn resolve_type_with_ctx(
        &mut self,
        type_sym: Spur,
        span: Span,
        ctx: &AnalysisContext,
    ) -> CompileResult<Type> {
        self.resolve_type_with_substitutions(
            type_sym,
            span,
            Some(&ctx.comptime_type_vars),
            Some(&ctx.comptime_value_vars),
        )
    }

    pub(crate) fn rir_type_named_symbol(&self, syntax: RirTypeSyntaxRef) -> Option<Spur> {
        let arena = self.body_rir_ref().type_syntax();
        let rue_rir::RirTypeSyntaxNode::Named(symbol) = arena.node(syntax)? else {
            return None;
        };
        arena.symbol(*symbol).copied()
    }

    pub(crate) fn render_rir_type(&self, syntax: RirTypeSyntaxRef) -> String {
        self.body_rir_ref()
            .type_syntax()
            .render_type_with(syntax, |symbol| self.body_interner().resolve(symbol))
            .unwrap_or_else(|| "<invalid structured type syntax>".to_owned())
    }

    pub(crate) fn resolve_rir_type(
        &mut self,
        syntax: RirTypeSyntaxRef,
        span: Span,
    ) -> CompileResult<Type> {
        self.storage.resolve_body_type(syntax, span)
    }

    pub(crate) fn resolve_rir_type_with_ctx(
        &mut self,
        syntax: RirTypeSyntaxRef,
        span: Span,
        ctx: &AnalysisContext,
    ) -> CompileResult<Type> {
        let type_substitutions = self.with_local_module_roots(
            syntax,
            std::borrow::Cow::Borrowed(&ctx.comptime_type_vars),
            ctx,
        );
        let runtime_bindings = self.runtime_bindings_named_in(syntax, ctx);
        self.storage.resolve_body_type_with_substitutions(
            syntax,
            span,
            Some(&type_substitutions),
            Some(&ctx.comptime_value_vars),
            runtime_bindings.as_ref(),
        )
    }

    /// The names a body-position type mentions that bind, at this point, to
    /// a runtime local or parameter. Resolution consults them in a value
    /// position — an array length, a type-constructor value argument — before
    /// any comptime value or module-level `const`, so a runtime binding
    /// shadows a same-named `const` there exactly as it does in an expression
    /// (spec 5.1:10, 7.1:37, RUE-2446). Only names the syntax mentions are
    /// classified, so the common annotation costs one walk of its own syntax.
    pub(crate) fn runtime_bindings_named_in(
        &self,
        syntax: RirTypeSyntaxRef,
        ctx: &AnalysisContext,
    ) -> Option<AHashSet<Spur>> {
        self.names_in_type_syntax(syntax, |name| ctx.is_runtime_binding(name))
    }

    /// The names `syntax` mentions that satisfy `is_runtime_binding`.
    pub(crate) fn names_in_type_syntax(
        &self,
        syntax: RirTypeSyntaxRef,
        is_runtime_binding: impl Fn(Spur) -> bool,
    ) -> Option<AHashSet<Spur>> {
        let arena = self.body_rir_ref().type_syntax();
        let mut runtime_bindings = None::<AHashSet<Spur>>;
        let mut pending = vec![syntax];
        while let Some(reference) = pending.pop() {
            let symbol = match arena.node(reference) {
                Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) => arena.symbol(*symbol).copied(),
                _ => None,
            };
            if let Some(name) = symbol
                && is_runtime_binding(name)
            {
                runtime_bindings.get_or_insert_default().insert(name);
            }
            arena.visit_child_references(reference, |child| pending.push(child));
        }
        runtime_bindings
    }

    /// `type_substitutions` plus each `let`-bound module a body-position type
    /// names as a path root (`let b: m.S`, `let o: m.Option(u64)`, a field
    /// `struct { s: m.S }`), as a module-typed substitution: type resolution
    /// walks a path from a module-typed substitution exactly as from a
    /// file-level module binding (10.4:1, RUE-2426). The root is classified
    /// by the one shadowing rule, so a local that is not a module leaves the
    /// path to the file's bindings, as before. Only a path root is looked up,
    /// so the common annotation costs one walk of its own syntax.
    pub(crate) fn with_local_module_roots<'s>(
        &self,
        syntax: RirTypeSyntaxRef,
        mut type_substitutions: std::borrow::Cow<'s, AHashMap<Spur, Type>>,
        ctx: &AnalysisContext,
    ) -> std::borrow::Cow<'s, AHashMap<Spur, Type>> {
        let arena = self.body_rir_ref().type_syntax();
        let mut pending = vec![syntax];
        while let Some(reference) = pending.pop() {
            let path = match arena.node(reference) {
                Some(rue_rir::RirTypeSyntaxNode::Qualified { path })
                | Some(rue_rir::RirTypeSyntaxNode::TypeCall { path, .. }) => Some(*path),
                _ => None,
            };
            if let Some(root) = path
                .and_then(|path| arena.words(path))
                .filter(|words| words.len() > 1)
                .and_then(|words| arena.symbol(rue_rir::RirTypeSyntaxSymbol::from_u32(words[0])))
                .copied()
                && let super::aggregate_resolution::ModuleSpineRoot::LocalModule(module) =
                    self.classify_module_spine_root(root, ctx)
            {
                type_substitutions
                    .to_mut()
                    .insert(root, Type::new_module(module));
            }
            arena.visit_child_references(reference, |child| pending.push(child));
        }
        type_substitutions
    }

    /// Resolve a type written in a body-position declaration (an anonymous
    /// struct field or enum payload) under explicit type substitutions and
    /// the body's lexical scope at this point. A length or constructor
    /// argument naming a runtime binding keeps its own diagnostic (E0481,
    /// E1201). So does a constructor's interface-bound check (E0302-E0305),
    /// and so does any comptime evaluation failure (E1200), with or without
    /// the interfaces preview, both as the declaration path reports them:
    /// a constructor dividing by zero, overflowing, given an out-of-range
    /// value argument or not returning a type is reported as that failure
    /// (RUE-2665). Any other failure is the declaration's unknown type, as
    /// before (RUE-2446).
    pub(crate) fn resolve_body_declaration_type(
        &mut self,
        syntax: RirTypeSyntaxRef,
        type_subst: &AHashMap<Spur, Type>,
        span: Span,
        ctx: &AnalysisContext,
    ) -> CompileResult<Type> {
        let runtime_bindings = self.runtime_bindings_named_in(syntax, ctx);
        self.storage
            .resolve_body_type_with_substitutions(
                syntax,
                span,
                Some(type_subst),
                Some(&ctx.comptime_value_vars),
                runtime_bindings.as_ref(),
            )
            .map_err(|error| match error.kind {
                ErrorKind::InvalidArrayLength { .. }
                | ErrorKind::ComptimeArgNotConst { .. }
                | ErrorKind::InterfaceBoundNotSatisfied { .. }
                | ErrorKind::InterfaceMemberMissing(_)
                | ErrorKind::InterfaceSignatureMismatch(_)
                | ErrorKind::MissingAssociatedType(_)
                | ErrorKind::ComptimeEvaluationFailed { .. } => error,
                _ => CompileError::new(ErrorKind::UnknownType(self.render_rir_type(syntax)), span),
            })
    }

    pub(crate) fn resolve_rir_type_for_comptime_with_subst_and_values_at_span(
        &mut self,
        syntax: RirTypeSyntaxRef,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> Option<Type> {
        self.resolve_rir_type_under_runtime_bindings(syntax, type_subst, value_subst, None, span)
    }

    /// [`Self::resolve_rir_type_for_comptime_with_subst_and_values_at_span`]
    /// with the runtime bindings in scope, which shadow a same-named `const`
    /// in a value position (RUE-2446).
    pub(crate) fn resolve_rir_type_under_runtime_bindings(
        &mut self,
        syntax: RirTypeSyntaxRef,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        runtime_bindings: Option<&AHashSet<Spur>>,
        span: Span,
    ) -> Option<Type> {
        self.resolve_rir_type_with_bindings(syntax, type_subst, value_subst, runtime_bindings, span)
            .ok()
    }

    /// [`Self::resolve_rir_type_under_runtime_bindings`], keeping the
    /// resolver's diagnostic when the type does not resolve.
    pub(crate) fn resolve_rir_type_with_bindings(
        &mut self,
        syntax: RirTypeSyntaxRef,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        runtime_bindings: Option<&AHashSet<Spur>>,
        span: Span,
    ) -> CompileResult<Type> {
        self.storage.resolve_body_type_with_substitutions(
            syntax,
            span,
            Some(type_subst),
            Some(value_subst),
            runtime_bindings,
        )
    }
    /// Register the executable bodies of a freshly minted anonymous struct's
    /// methods.
    ///
    /// Every refusal reports the rule it enforces at the method's own
    /// declaration span. It used to answer `Option<()>`, and the one caller
    /// turned every `None` into `E1200: comptime evaluation failed: anonymous
    /// method registration failed` at the struct span, which named neither the
    /// method nor the rule (RUE-2259).
    pub(crate) fn register_anon_struct_method_bodies(
        &mut self,
        struct_id: StructId,
        struct_type: Type,
        method_range: &rue_rir::RirAnonStructMethodsRange,
        methods: &[super::comptime::ComptimeMethodDescriptor<Spur, Type>],
        struct_span: Span,
    ) -> CompileResult<()> {
        let method_refs = self
            .body_rir_ref()
            .anon_struct_methods(method_range)
            .to_vec();
        if method_refs.len() != methods.len() {
            return Err(CompileError::new(
                ErrorKind::InternalError(format!(
                    "anonymous struct has {} method declarations but {} descriptors",
                    method_refs.len(),
                    methods.len()
                )),
                struct_span,
            ));
        }
        let mut seen_methods = AHashSet::new();
        let mut staged = Vec::with_capacity(methods.len());
        for (method_ref, method) in method_refs.iter().zip(methods) {
            // This local registration path needs only the executable body
            // facts. Signature fields, parameter names, and type resolution
            // have already been decoded by the canonical AIR engine.
            let source = self.body_rir_ref().get(*method_ref);
            let span = method.declaration_span;
            let method_str = self.body_interner().resolve(&method.name).to_string();
            let (body, self_is_mut) = match &source.data {
                rue_rir::InstData::FnDecl {
                    body, self_is_mut, ..
                } => (*body, *self_is_mut),
                _ => {
                    return Err(CompileError::new(
                        ErrorKind::InternalError(format!(
                            "anonymous struct member `{method_str}` is not a function declaration"
                        )),
                        span,
                    ));
                }
            };
            let method_name = method.name;
            let key = (struct_id, method_name);
            // Anonymous accessors remain a user-language restriction (spec
            // 6.6:4). The trusted std source path is the deliberate exception
            // required by generic `ArrayBuf(T)`/collection bodies (RUE-1017).
            let trusted_std_accessor = self
                .file_module_is_trusted_standard_library(method.declaration_span.file_id)
                && (method.returns_borrow || method.returns_inout);
            if (method.returns_borrow || method.returns_inout) && !trusted_std_accessor {
                return Err(CompileError::new(
                    ErrorKind::AnonymousStructAccessor {
                        method: method_str,
                        result: if method.returns_inout {
                            "-> inout".to_owned()
                        } else {
                            "-> borrow".to_owned()
                        },
                    },
                    span,
                ));
            }
            // A duplicate member name is already reported by the comptime
            // engine that built the descriptors; this is the backstop, so it
            // names the member rather than the minted internal type.
            if !seen_methods.insert(method_name) || self.has_method(key) {
                return Err(CompileError::new(
                    ErrorKind::ComptimeEvaluationFailed {
                        reason: format!("duplicate method `{method_str}` in an anonymous struct"),
                    },
                    span,
                ));
            }
            let mut parameter_types = Vec::with_capacity(method.parameters.len());
            for parameter in method.parameters.iter() {
                parameter_types.push(match &parameter.ty {
                    super::comptime::ComptimeMethodType::SelfType => struct_type,
                    super::comptime::ComptimeMethodType::Concrete(ty) => *ty,
                    super::comptime::ComptimeMethodType::Unsupported(found) => {
                        return Err(CompileError::new(
                            ErrorKind::UnknownType(found.clone()),
                            span,
                        ));
                    }
                });
            }
            let return_ty = match &method.result {
                super::comptime::ComptimeMethodType::SelfType => struct_type,
                super::comptime::ComptimeMethodType::Concrete(ty) => *ty,
                super::comptime::ComptimeMethodType::Unsupported(found) => {
                    return Err(CompileError::new(
                        ErrorKind::UnknownType(found.clone()),
                        span,
                    ));
                }
            };
            let param_range = self.storage.allocate_method_params(
                method.parameter_names.iter().copied(),
                parameter_types,
                method.parameters.iter().map(|parameter| parameter.mode),
                method
                    .parameters
                    .iter()
                    .map(|parameter| parameter.is_comptime),
            );
            staged.push((
                key,
                MethodInfo {
                    struct_type,
                    has_self: method.has_self,
                    self_mode: method.self_mode,
                    self_is_mut,
                    params: param_range,
                    return_type: return_ty,
                    body,
                    span: method.declaration_span,
                    returns_borrow: trusted_std_accessor && method.returns_borrow,
                    returns_inout: trusted_std_accessor && method.returns_inout,
                },
            ));
        }
        // A call to one of these members from the body that declares the
        // struct exports the member's producer-owned identity, exactly as a
        // call reached through a provider endpoint does; the member body is
        // then analyzed as its own anonymous-member producer (RUE-2587).
        let owner = self
            .canonical_type_instance(struct_type)
            .map_err(|failure| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "an anonymous struct's members could not name their owner: {failure:?}"
                    )),
                    struct_span,
                )
            })?;
        for (key, info) in staged {
            let method_str = self.body_interner().resolve(&key.1).to_string();
            let kind = if crate::drop_glue::is_anonymous_destructor(&method_str, info.has_self) {
                crate::AnonymousMemberKind::Destructor
            } else if info.has_self {
                crate::AnonymousMemberKind::Method
            } else {
                crate::AnonymousMemberKind::AssociatedFunction
            };
            let callable = self
                .method_symbol_handle(struct_id, &method_str, info.has_self)
                .map_err(|error| error.with_primary_span(info.span))?;
            self.register_synthesized_callable(
                callable,
                crate::FunctionInstanceKey::AnonymousMember {
                    owner: Node::new(owner.clone()),
                    member: crate::AnonymousMemberKey {
                        kind,
                        name: Arc::from(method_str.as_str()),
                    },
                },
            );
            self.storage.install_anonymous_method(key, info);
        }
        Ok(())
    }

    fn resolve_type_with_substitutions(
        &mut self,
        type_sym: Spur,
        span: Span,
        type_substitutions: Option<&AHashMap<Spur, Type>>,
        value_substitutions: Option<&AHashMap<Spur, ConstValue>>,
    ) -> CompileResult<Type> {
        self.resolve_type_with_substitutions_in_file(
            type_sym,
            span.file_id,
            span,
            type_substitutions,
            value_substitutions,
        )
    }

    fn resolve_type_with_substitutions_in_file(
        &mut self,
        type_sym: Spur,
        root_file: FileId,
        span: Span,
        type_substitutions: Option<&AHashMap<Spur, Type>>,
        value_substitutions: Option<&AHashMap<Spur, ConstValue>>,
    ) -> CompileResult<Type> {
        let mut builder = rue_rir::RirTypeSyntaxBuilder::default();
        let root = builder.push_named_type(type_sym).map_err(|failure| {
            CompileError::new(
                ErrorKind::InternalError(format!(
                    "failed to preserve a resolved type-name token: {failure:?}"
                )),
                span,
            )
        })?;
        let syntax = StructuredTypeSyntax {
            arena: builder.finish(),
            root,
        };
        self.storage
            .resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                syntax: &syntax,
                root_file,
                span,
                type_substitutions,
                value_substitutions,
                runtime_bindings: None,
            })
            .map_err(|failure| {
                super::typeck::semantic_type_syntax_compile_error(
                    self.body_interner(),
                    failure,
                    span,
                )
            })
    }
    pub(crate) fn type_carries_linear(&self, ty: Type) -> bool {
        self.body_type_pool().type_carries_linear(ty)
    }
    pub(crate) fn get_or_create_str_struct(&mut self, _span: Span) -> CompileResult<Type> {
        use crate::builtin_universe::BuiltinUniverse;
        let type_sym = self.intern_body_symbol(BuiltinUniverse::CORE_STR_NAME)?;
        if let Some(struct_id) = self.storage.struct_id_for_name(type_sym) {
            return Ok(Type::new_struct(struct_id));
        }
        let struct_id = BuiltinUniverse::register_core_str_with_symbol(
            self.storage.body_type_pool(),
            self.body_interner(),
            type_sym,
        )
        .map_err(|error| {
            CompileError::without_span(ErrorKind::InternalError(format!(
                "builtin core str registration failed: {error:?}"
            )))
        })?;
        self.storage
            .generated_structs_mut()
            .insert(type_sym, struct_id);
        Ok(Type::new_struct(struct_id))
    }
    pub(crate) fn canonical_specialization_instance(
        &self,
        function_name: Spur,
        type_args: &[Type],
        value_args: &[ConstValue],
    ) -> Result<IssuedFunctionInstanceKey, crate::SemanticBodyExportFailure> {
        let arguments = IssuedCanonicalArguments {
            types: type_args
                .iter()
                .map(|ty| self.storage.canonical_type_instance(*ty))
                .collect::<Result<Vec<_>, _>>()?
                .into(),
            values: value_args
                .iter()
                .cloned()
                .map(|value| self.storage.canonical_argument_value(value))
                .collect::<Result<Vec<_>, _>>()?
                .into(),
        };
        Ok(IssuedFunctionInstanceKey::Specialization {
            base: Node::new(IssuedFunctionInstanceKey::Definition(
                self.storage.function_identity(function_name)?,
            )),
            arguments,
        })
    }
    pub(crate) fn trusted_try_producer(
        &self,
        ty: Type,
    ) -> Option<super::anon_structs::TrustedTryProducer> {
        self.storage.trusted_try_producer(ty)
    }
    pub(crate) fn label_ctor_instantiation_site(err: CompileError, span: Span) -> CompileError {
        if matches!(err.kind, ErrorKind::ContainerElementIsLinear { .. }) {
            err.with_label("required by the type-constructor application here", span)
        } else {
            err
        }
    }
    pub(crate) fn resolve_builtin_struct_name(&self, name: Spur) -> Option<StructId> {
        self.builtin_struct(name)
    }
    pub(crate) fn resolve_substituted_param_type(
        &mut self,
        function: &FunctionCallInfo,
        param_index: usize,
        declared: Type,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<Type> {
        if declared != Type::COMPTIME_TYPE {
            return Ok(declared);
        }
        let root_file = self
            .storage
            .function_signature_root_file(function)
            .unwrap_or(function.file_id);
        if let Some(syntax) = self
            .storage
            .function_param_type_syntax(function, param_index)
        {
            return self
                .storage
                .resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                    syntax: &syntax,
                    root_file,
                    span,
                    type_substitutions: Some(type_subst),
                    value_substitutions: Some(value_subst),
                    runtime_bindings: None,
                })
                .map_err(|failure| {
                    super::typeck::semantic_type_syntax_compile_error(
                        self.body_interner(),
                        failure,
                        span,
                    )
                });
        }
        Err(CompileError::new(
            ErrorKind::InternalError(
                "generic parameter type is missing its structured declaration syntax".to_owned(),
            ),
            span,
        ))
    }
    /// Check, at one call, the interface bounds the callee's signature
    /// applied to its own type parameters (spec 6.8:15). The signature was
    /// resolved with those parameters generic, so `comptime a: W(T, 2)` with
    /// `W` taking `comptime T: Equatable` holds no checkable bound until a
    /// call fixes `T`. Resolving each written parameter and result type again
    /// under the call's arguments applies every constructor in it, which
    /// checks its bounds at this call as body type syntax does.
    pub(crate) fn check_signature_bounds_at_call(
        &mut self,
        function: &FunctionCallInfo,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<()> {
        if !self
            .storage
            .function_signature_applies_generic_bounds(function)
        {
            return Ok(());
        }
        let mut types = type_subst
            .iter()
            .map(|(name, ty)| (*name, *ty))
            .collect::<Vec<_>>();
        types.sort_unstable_by_key(|(name, _)| *name);
        let mut values = value_subst
            .iter()
            .map(|(name, value)| (*name, value.clone()))
            .collect::<Vec<_>>();
        values.sort_unstable_by_key(|(name, _)| *name);
        let key = (function.params, types, values);
        if self.checked_signature_bounds.contains(&key) {
            return Ok(());
        }
        let root_file = self
            .storage
            .function_signature_root_file(function)
            .unwrap_or(function.file_id);
        // A type parameter's written "type" is its kind or bound
        // (`comptime T: Equatable`), not a type to resolve.
        let type_parameters = self.storage.comptime_type_param_flags(function);
        let syntaxes = (0..function.params.len())
            .filter(|index| !type_parameters.get(*index).copied().unwrap_or(false))
            .filter_map(|index| self.storage.function_param_type_syntax(function, index))
            .chain(self.storage.function_return_type_syntax(function))
            .collect::<Vec<_>>();
        for syntax in syntaxes {
            self.storage
                .resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                    syntax: &syntax,
                    root_file,
                    span,
                    type_substitutions: Some(type_subst),
                    value_substitutions: Some(value_subst),
                    runtime_bindings: None,
                })
                .map_err(|failure| {
                    super::typeck::semantic_type_syntax_compile_error(
                        self.body_interner(),
                        failure,
                        span,
                    )
                })?;
        }
        self.checked_signature_bounds.insert(key);
        Ok(())
    }

    pub(crate) fn resolve_substituted_return_type(
        &mut self,
        function: &FunctionCallInfo,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> CompileResult<Type> {
        if function.return_type != Type::COMPTIME_TYPE {
            return Ok(function.return_type);
        }
        let root_file = self
            .storage
            .function_signature_root_file(function)
            .unwrap_or(function.file_id);
        if let Some(syntax) = self.storage.function_return_type_syntax(function) {
            let return_type = self
                .storage
                .resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                    syntax: &syntax,
                    root_file,
                    span,
                    type_substitutions: Some(type_subst),
                    value_substitutions: Some(value_subst),
                    runtime_bindings: None,
                })
                .map_err(|failure| {
                    super::typeck::semantic_type_syntax_compile_error(
                        self.body_interner(),
                        failure,
                        span,
                    )
                })?;
            // A return type that depends on a comptime argument is concrete
            // only here, so the declaration's slice-return rule (ADR-0043)
            // is checked here too: `-> Wrap([i64], N)` is E0487 at the call
            // that makes it `[i64]` (RUE-2435).
            if self.type_contains_slice(return_type) {
                return Err(CompileError::new(ErrorKind::SliceReturnNotAllowed, span));
            }
            return Ok(return_type);
        }
        Err(CompileError::new(
            ErrorKind::InternalError(
                "generic return type is missing its structured declaration syntax".to_owned(),
            ),
            span,
        ))
    }

    /// Whether `ty` is a slice view, or an array or pointer whose element is
    /// one: the shapes a declared return type may not have (ADR-0043).
    pub(crate) fn type_contains_slice(&self, ty: Type) -> bool {
        use crate::types::TypeKind;
        match ty.kind() {
            TypeKind::Struct(id) => {
                self.body_type_pool().text_view_kind(id) == Some(crate::types::TextViewKind::Slice)
            }
            TypeKind::Array(id) => self.type_contains_slice(self.body_type_pool().array_def(id).0),
            TypeKind::PtrConst(id) => {
                self.type_contains_slice(self.body_type_pool().ptr_const_def(id))
            }
            TypeKind::PtrMut(id) => self.type_contains_slice(self.body_type_pool().ptr_mut_def(id)),
            _ => false,
        }
    }
    pub(crate) fn resolve_array_length(
        &mut self,
        length: &crate::types::ArrayLen,
        span: Span,
        values: Option<&AHashMap<Spur, ConstValue>>,
        runtime_bindings: Option<&AHashSet<Spur>>,
    ) -> CompileResult<u64> {
        TypeResolutionHost::resolve_array_length(
            self.storage,
            super::fact_mode::ArrayLengthRequest {
                length,
                span,
                type_substitutions: None,
                value_substitutions: values,
                runtime_bindings,
            },
        )
    }

    /// Resolve an array length written in a body, under the body's lexical
    /// scope at this point: a runtime local or parameter, a comptime type
    /// parameter or a type alias of that name shadows a same-named `const`
    /// and is not a compile-time integer (spec 5.1:10, 7.1:37, RUE-2446).
    pub(crate) fn resolve_array_length_in_body(
        &mut self,
        name: Spur,
        span: Span,
        ctx: &AnalysisContext,
    ) -> CompileResult<u64> {
        let runtime_bindings = ctx
            .is_runtime_binding(name)
            .then(|| AHashSet::from_iter([name]));
        let length = crate::types::ArrayLen::Named(self.body_interner().resolve(&name).to_owned());
        TypeResolutionHost::resolve_array_length(
            self.storage,
            super::fact_mode::ArrayLengthRequest {
                length: &length,
                span,
                type_substitutions: Some(&ctx.comptime_type_vars),
                value_substitutions: Some(&ctx.comptime_value_vars),
                runtime_bindings: runtime_bindings.as_ref(),
            },
        )
    }
    pub(crate) fn resolve_type_module_prefix_in_file(
        &mut self,
        root_file: FileId,
        segments: &[&str],
        span: Span,
    ) -> CompileResult<(ModuleId, Option<FileId>, String)> {
        self.resolve_type_module_prefix_from(root_file, None, segments, span)
    }

    /// Resolve a dotted module prefix, optionally continuing from a module the
    /// caller already holds.
    ///
    /// `start_module` is `Some` only for a spine whose root is a binding that
    /// *is* a module (`let m = lib.geo; m.deep.E.A`). The remaining segments
    /// are then walked as members of that module by the same canonical per-hop
    /// visibility loop the root-from-file entry uses, so there is exactly one
    /// place where a private module hop is rejected (RUE-1964). `root_file`
    /// stays the accessing file either way — privacy is judged from where the
    /// path is written, not from where the module was bound.
    pub(crate) fn resolve_type_module_prefix_from(
        &mut self,
        root_file: FileId,
        start_module: Option<ModuleId>,
        segments: &[&str],
        span: Span,
    ) -> CompileResult<(ModuleId, Option<FileId>, String)> {
        TypeResolutionHost::resolve_type_module_prefix(
            self.storage,
            super::fact_mode::ModulePrefixRequest {
                root_file,
                start_module,
                segments,
                span,
            },
        )
    }
    pub(crate) fn resolve_qualified_type_name_in_file(
        &mut self,
        root_file: FileId,
        segments: &[&str],
        type_substitutions: Option<&AHashMap<Spur, Type>>,
        span: Span,
    ) -> CompileResult<Type> {
        let symbols = segments
            .iter()
            .map(|segment| self.intern_body_symbol(segment))
            .collect::<CompileResult<Vec<_>>>()?;
        let mut builder = rue_rir::RirTypeSyntaxBuilder::default();
        let root = builder.push_qualified_type(symbols).map_err(|failure| {
            CompileError::new(
                ErrorKind::InternalError(format!(
                    "failed to preserve a qualified type path: {failure:?}"
                )),
                span,
            )
        })?;
        let syntax = StructuredTypeSyntax {
            arena: builder.finish(),
            root,
        };
        self.storage
            .resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                syntax: &syntax,
                root_file,
                span,
                type_substitutions,
                value_substitutions: None,
                runtime_bindings: None,
            })
            .map_err(|failure| {
                super::typeck::semantic_type_syntax_compile_error(
                    self.body_interner(),
                    failure,
                    span,
                )
            })
    }
    /// Resolve a *builtin* type-constructor call — `Str(4)` — that was written
    /// in expression position, from its callee name and its already-reduced
    /// integer arguments (RUE-2266).
    ///
    /// The surface form is a call expression, not a `TypeExpr`, so no parser
    /// type syntax exists for it. Assemble the equivalent type-call syntax and
    /// hand it to the one structured type-syntax resolver, so an expression
    /// `Str(4)` produces exactly the type the annotation `Str(4)` produces —
    /// including registering the generated struct on first use. Answers `None`
    /// when the name heads no builtin constructor or an argument is not an
    /// integer, leaving the caller to treat the call as it would any other
    /// non-evaluable expression.
    pub(crate) fn resolve_builtin_type_call_in_file(
        &mut self,
        name: Spur,
        arguments: &[ConstValue],
        root_file: FileId,
        span: Span,
    ) -> CompileResult<Option<Type>> {
        if !super::typeck::is_builtin_type_constructor(self.body_interner().resolve(&name)) {
            return Ok(None);
        }
        let mut builder = rue_rir::RirTypeSyntaxBuilder::default();
        let mut argument_refs = Vec::with_capacity(arguments.len());
        for argument in arguments {
            let Some(value) = argument.as_integer() else {
                return Ok(None);
            };
            argument_refs.push(builder.push_integer(i128::from(value)).map_err(|failure| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "failed to preserve a builtin type-call argument: {failure:?}"
                    )),
                    span,
                )
            })?);
        }
        let root = builder
            .push_type_call([name], argument_refs)
            .map_err(|failure| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "failed to preserve a builtin type-call head: {failure:?}"
                    )),
                    span,
                )
            })?;
        let syntax = StructuredTypeSyntax {
            arena: builder.finish(),
            root,
        };
        self.storage
            .resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                syntax: &syntax,
                root_file,
                span,
                type_substitutions: None,
                value_substitutions: None,
                runtime_bindings: None,
            })
            .map(Some)
            .map_err(|failure| {
                super::typeck::semantic_type_syntax_compile_error(
                    self.body_interner(),
                    failure,
                    span,
                )
            })
    }
    pub(crate) fn module_binding(&self, key: &(FileId, Spur)) -> Option<ConstInfo> {
        self.call_facts().call_module_binding(key.0, key.1)
    }
    pub(crate) fn known_linear_during_binding(&self, ty: Type) -> Option<bool> {
        self.storage.known_linear_during_binding(ty)
    }
    pub(crate) fn known_drop_glue_during_binding(&self, ty: Type) -> Option<bool> {
        self.storage.known_drop_glue_during_binding(ty)
    }
    pub(crate) fn type_has_drop_glue(&self, ty: Type) -> bool {
        self.body_type_pool().type_needs_drop(ty)
    }

    /// Whether `ty` contains a skolem in a position whose ownership is part of
    /// the value. A raw pointer is an opaque handle, so its pointee is
    /// deliberately not followed here: pointers to bounded types remain
    /// independently trivially droppable. Aggregate fields, enum payloads,
    /// and array elements are followed transitively, including synthetic
    /// skolems for associated types.
    pub(crate) fn type_ownership_depends_on_skolem(&mut self, ty: Type) -> bool {
        let mut seen = AHashSet::new();
        self.type_contains_skolem_inner(ty, true, &mut seen)
    }

    /// Whether `ty` contains a skolem anywhere in its source-visible shape.
    /// Layout reflection uses this stricter mode because even a composed type
    /// exposes representation information when its layout is queried.
    pub(crate) fn type_contains_skolem(&mut self, ty: Type) -> bool {
        let mut seen = AHashSet::new();
        self.type_contains_skolem_inner(ty, false, &mut seen)
    }

    fn type_contains_skolem_inner(
        &mut self,
        ty: Type,
        ownership_only: bool,
        seen: &mut AHashSet<Type>,
    ) -> bool {
        if !seen.insert(ty) {
            return false;
        }
        match ty.kind() {
            TypeKind::Struct(id) => {
                if self.skolem_display_name(id).is_some() {
                    return true;
                }
                let fields = self
                    .body_type_pool()
                    .struct_def(id)
                    .fields
                    .iter()
                    .map(|field| field.ty)
                    .collect::<Vec<_>>();
                fields
                    .into_iter()
                    .any(|field| self.type_contains_skolem_inner(field, ownership_only, seen))
            }
            TypeKind::Enum(id) => {
                let payloads = self
                    .body_type_pool()
                    .enum_def(id)
                    .variant_payloads
                    .iter()
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>();
                payloads
                    .into_iter()
                    .any(|payload| self.type_contains_skolem_inner(payload, ownership_only, seen))
            }
            TypeKind::Array(id) => {
                let (element, length) = self.body_type_pool().array_def(id);
                // An empty array owns no element values. Its element type can
                // still matter to source-visible layout reflection, so only
                // the ownership query skips the recursive walk.
                !(ownership_only && length == 0)
                    && self.type_contains_skolem_inner(element, ownership_only, seen)
            }
            TypeKind::PtrConst(_) | TypeKind::PtrMut(_) if ownership_only => false,
            TypeKind::PtrConst(id) => {
                let pointee = self.body_type_pool().ptr_const_def(id);
                self.type_contains_skolem_inner(pointee, ownership_only, seen)
            }
            TypeKind::PtrMut(id) => {
                let pointee = self.body_type_pool().ptr_mut_def(id);
                self.type_contains_skolem_inner(pointee, ownership_only, seen)
            }
            TypeKind::Function(id) => {
                // Function values are code pointers and do not own any of the
                // parameter/result types they mention. Keep following them
                // for source-visible reflection, but treat them like raw
                // pointers for the ownership gate.
                if ownership_only {
                    return false;
                }
                let function = self.body_type_pool().function_def(id);
                function
                    .params
                    .into_iter()
                    .any(|param| self.type_contains_skolem_inner(param.ty, ownership_only, seen))
                    || self.type_contains_skolem_inner(function.result, ownership_only, seen)
            }
            _ => false,
        }
    }

    /// The canonical producer identity of one function instance: the base
    /// definition when it takes no comptime arguments, and the specialization
    /// over those arguments when it does.
    ///
    /// The arguments are not returned alongside it. They used to be, and every
    /// anonymous nominal minted under this producer stored that second copy
    /// next to the producer that already carried it, which made a nested
    /// instantiation's identity a binary tree instead of a chain (RUE-1699).
    /// `AnonymousNominalKey::producer_arguments` reads them back off the
    /// producer for the callers that render them.
    pub(crate) fn canonical_function_producer(
        &self,
        name: Spur,
        tys: &AHashMap<Spur, Type>,
        vals: &AHashMap<Spur, ConstValue>,
    ) -> Result<IssuedStableProducerId, crate::SemanticBodyExportFailure> {
        #[cfg(test)]
        self.record_comptime_canonical_issuance();
        use crate::SemanticBodyExportFailure as F;
        let function =
            DeclarationFacts::function_info(self.storage, name).ok_or(F::MissingStableIdentity)?;
        let flags = self.storage.comptime_type_param_flags(&function);
        let mut types = Vec::new();
        let mut values = Vec::new();
        for (index, (param_name, _, _, is_comptime)) in self
            .storage
            .body_param_data(function.params)
            .iter()
            .enumerate()
        {
            if !*is_comptime {
                continue;
            }
            if flags[index] {
                types.push(self.storage.canonical_type_instance(
                    *tys.get(param_name).ok_or(F::MissingStableIdentity)?,
                )?);
            } else {
                values.push(
                    self.storage.canonical_argument_value(
                        vals.get(param_name)
                            .ok_or(F::MissingStableIdentity)?
                            .clone(),
                    )?,
                );
            }
        }
        let arguments = IssuedCanonicalArguments {
            types: types.into(),
            values: values.into(),
        };
        let base = IssuedFunctionInstanceKey::Definition(self.storage.function_identity(name)?);
        let function = if arguments.types.is_empty() && arguments.values.is_empty() {
            base
        } else {
            IssuedFunctionInstanceKey::Specialization {
                base: Node::new(base),
                arguments: arguments.clone(),
            }
        };
        Ok(IssuedStableProducerId::Function(Node::new(function)))
    }
    /// The type `Self` names inside the anonymous struct `identity` names
    /// (spec 6.4:18). This is asked before the shape resolves, so an identity
    /// with no registration yet is *declared* here -- an incomplete nominal
    /// that may already be pointed at, exactly as a named struct's own
    /// declaration is while its `ptr mut Self` field resolves -- and
    /// [`Self::find_or_create_anon_struct`] completes that same declaration
    /// (RUE-2223).
    pub(crate) fn anonymous_struct_self_type(
        &mut self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> CompileResult<Type> {
        if let Some(id) = self
            .storage
            .anonymous_struct_id(identity)
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                    "anonymous struct registry lookup failed: {failure:?}"
                )))
            })?
        {
            return Ok(Type::new_struct(id));
        }
        if let Some(id) = self
            .storage
            .anonymous_struct_declarations_mut()
            .get(identity)
            .copied()
        {
            return Ok(Type::new_struct(id));
        }
        let digest = self.stable_anonymous_identity_digest(identity);
        self.guard_anonymous_digest_collision(digest, identity)?;
        let name = super::anon_structs::anonymous_struct_name(digest);
        let name_spur = self.intern_body_symbol(&name)?;
        let (id, declared) = self.storage.body_type_pool().declare_struct(
            name_spur,
            crate::types::StructDef {
                name: Arc::from(name.as_str()),
                fields: Vec::new(),
                is_copy: false,
                is_linear: false,
                declared_linear: false,
                destructor: None,
                is_builtin: false,
                is_pub: false,
                file_id: FileId::new(0),
            },
        );
        if declared {
            self.storage
                .anonymous_struct_declarations_mut()
                .insert(identity.clone(), id);
        } else {
            // The pool already held this nominal under its digest name, so it
            // is registered rather than awaiting completion; record it as such
            // so the registration below takes its already-present path.
            self.storage
                .anonymous_struct_identities_mut()
                .insert(identity.clone(), id);
        }
        Ok(Type::new_struct(id))
    }
    /// The E0483 an anonymous struct whose fields are `fields` would earn by
    /// containing `self_ty`, the declared shell `Self` named while they
    /// resolved, by value (spec 3.0:5), as a named struct that contains
    /// itself does. The shell has no edges yet, so the pool graph is still
    /// acyclic and the walk asks whether completing it would close a cycle;
    /// asking before [`Self::find_or_create_anon_struct`] keeps the cycle out
    /// of the pool. The caller anchors the span at the struct expression.
    pub(crate) fn recursive_anonymous_struct_error(
        &self,
        self_ty: Type,
        fields: &[Type],
    ) -> Option<CompileError> {
        let path = self.body_type_pool().containment_path_to(fields, self_ty)?;
        let name = self.format_type_name(self_ty);
        let cycle = std::iter::once(name.clone())
            .chain(path.into_iter().map(|ty| self.format_type_name(ty)))
            .collect::<Vec<_>>()
            .join(" -> ");
        Some(CompileError::without_span(
            rue_error::ErrorKind::RecursiveAnonymousTypeInfiniteSize { name, cycle },
        ))
    }
    pub(crate) fn find_or_create_anon_struct(
        &mut self,
        identity: super::anon_structs::IssuedAnonymousNominalKey,
        fields: &[crate::types::StructField],
        sigs: &[super::AnonMethodSig],
        thread_bound: bool,
        unchecked_transfer_reason: Option<Arc<str>>,
        captured: &AHashMap<Spur, ConstValue>,
    ) -> CompileResult<(Type, bool)> {
        if let Some(id) = self
            .storage
            .anonymous_struct_id(&identity)
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                    "anonymous struct registry lookup failed: {failure:?}"
                )))
            })?
        {
            // A canonical provider mint may have installed the pool identity
            // before this ordinary body sees its source instruction. Preserve
            // the instruction's transfer metadata on that existing type; the
            // export path reads this ledger when it publishes the produced
            // nominal. Conflicting metadata is a publication invariant failure
            // rather than a reason to silently pick one projection.
            let metadata = (thread_bound, unchecked_transfer_reason.clone());
            if let Some(existing) = self.storage.anon_transfer_metadata(id) {
                if existing != metadata {
                    return Err(CompileError::without_span(
                        rue_error::ErrorKind::OutputPublication(
                            "anonymous struct transfer metadata disagrees with its existing identity"
                                .to_owned(),
                        ),
                    ));
                }
            } else {
                self.storage.set_anon_transfer_metadata(
                    id,
                    thread_bound,
                    unchecked_transfer_reason,
                );
            }
            return Ok((Type::new_struct(id), false));
        }
        let digest = self.stable_anonymous_identity_digest(&identity);
        self.guard_anonymous_digest_collision(digest, &identity)?;
        // A `Self`-mentioning field already declared this identity before its
        // shape could resolve; complete that declaration rather than
        // registering a second nominal, so the struct the fields point at is
        // the struct being registered (RUE-2223).
        let declared = self
            .storage
            .anonymous_struct_declarations_mut()
            .remove(&identity);
        let id = declared.unwrap_or_else(|| self.storage.body_type_pool().reserve_struct_id());
        let name = super::anon_structs::anonymous_struct_name(digest);
        let name_spur = self.intern_body_symbol(&name)?;
        let has_destructor = sigs.iter().any(|sig| {
            crate::drop_glue::is_anonymous_destructor(
                self.body_interner().resolve(&sig.name),
                sig.has_self,
            )
        });
        let is_copy = !has_destructor
            && fields
                .iter()
                .all(|field| field.ty.is_copy_in_pool(self.storage.body_type_pool()));
        let destructor = has_destructor.then(|| {
            Arc::from(crate::live_symbols::member_callable_name(&name, "__drop", true).as_str())
        });
        let def = crate::types::StructDef {
            name: Arc::from(name.as_str()),
            fields: fields.to_vec(),
            is_copy,
            is_linear: false,
            declared_linear: false,
            destructor,
            is_builtin: false,
            is_pub: false,
            file_id: FileId::new(0),
        };
        if declared.is_some() {
            self.storage
                .body_type_pool()
                .complete_declared_struct(id, def);
        } else {
            self.storage
                .body_type_pool()
                .complete_struct_registration(id, name_spur, def);
        }
        if !sigs.is_empty() {
            self.storage
                .anonymous_struct_methods_mut()
                .insert(id, sigs.to_vec());
        }
        if !captured.is_empty() {
            self.storage
                .anonymous_struct_captures_mut()
                .insert(id, captured.clone());
        }
        self.storage.generated_structs_mut().insert(name_spur, id);
        self.storage.anonymous_struct_ids_mut().insert(id);
        // The pool is the authority for consumers below sema (symbol spelling,
        // CFG destructor discovery, drop glue), which cannot see the sema-side
        // registry (RUE-1050).
        self.storage.body_type_pool().mark_anonymous_struct(id);
        self.storage
            .set_anon_transfer_metadata(id, thread_bound, unchecked_transfer_reason);
        let ty = Type::new_struct(id);
        self.storage
            .anonymous_struct_identities_mut()
            .insert(identity.clone(), id);
        self.storage.install_canonical_anonymous_type(ty, identity);
        // An in-body destructor cannot own a linear field (3.9:44, RUE-1605),
        // for the same reason a named struct's `drop fn` cannot: the field
        // could only ever be discarded by the glue. Checked after the
        // registration so the diagnostic names the instantiation
        // (`Box(Token)`) rather than the digest spelling. The caller anchors
        // the span, since the type expression is what is being evaluated.
        if has_destructor
            && let Some(field) = fields
                .iter()
                .find(|field| self.type_carries_linear(field.ty))
        {
            return Err(CompileError::without_span(
                rue_error::ErrorKind::DestructorStructLinearField(Box::new(
                    rue_error::DestructorStructLinearFieldError {
                        struct_name: self.format_type_name(ty),
                        field_name: field.name.clone(),
                        field_type: self.format_type_name(field.ty),
                    },
                )),
            )
            .with_note(format!(
                "the destructor cannot consume `{}` and no other code can move it out of a \
                 value with a destructor, so the linear value could only ever be discarded by \
                 the drop glue that runs after the destructor",
                field.name
            ))
            .with_help(
                "remove the `drop fn` and consume the field explicitly, or give the field a \
                 type without a linear obligation",
            ));
        }
        Ok((ty, true))
    }
    pub(crate) fn find_or_create_anon_enum(
        &mut self,
        identity: super::anon_structs::IssuedAnonymousNominalKey,
        names: &[String],
        payloads: &[Vec<Type>],
    ) -> CompileResult<Type> {
        if let Some(id) = self
            .storage
            .anonymous_enum_id(&identity)
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                    "anonymous enum registry lookup failed: {failure:?}"
                )))
            })?
        {
            return Ok(Type::new_enum(id));
        }
        let digest = self.stable_anonymous_identity_digest(&identity);
        self.guard_anonymous_digest_collision(digest, &identity)?;
        let name = super::anon_structs::anonymous_enum_name(digest);
        let name_spur = self.intern_body_symbol(&name)?;
        let def = crate::types::EnumDef {
            name: Arc::from(name.as_str()),
            variants: names.iter().map(|n| Arc::from(n.as_str())).collect(),
            variant_payloads: payloads.to_vec(),
            is_pub: false,
            is_non_exhaustive: false,
            file_id: FileId::new(0),
        };
        let (id, _) = self.storage.body_type_pool().register_enum(name_spur, def);
        self.storage.generated_enums_mut().insert(name_spur, id);
        self.storage.anonymous_enum_ids_mut().insert(id);
        // See `find_or_create_anon_struct` (RUE-1050).
        self.storage.body_type_pool().mark_anonymous_enum(id);
        let ty = Type::new_enum(id);
        self.storage
            .anonymous_enum_identities_mut()
            .insert(identity.clone(), id);
        self.storage.install_canonical_anonymous_type(ty, identity);
        Ok(ty)
    }
    fn stable_anonymous_identity_digest(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> u128 {
        #[cfg(test)]
        if let Some(digest) = self.storage.forced_anonymous_digest(identity) {
            return digest;
        }
        let stable: crate::AnonymousNominalKey<String, String> = identity
            .try_map_identities::<String, String, std::convert::Infallible>(
                &|token| Ok(self.storage.stable_definition_symbol_component(token)),
                &|token| Ok(self.storage.stable_module_symbol_component(token)),
            )
            .expect("anonymous identity relocation is infallible");
        crate::stable_digest::stable_anonymous_identity_digest(&stable)
    }
    fn guard_anonymous_digest_collision(
        &mut self,
        digest: u128,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> CompileResult<()> {
        match self.storage.anonymous_digest_owner(digest) {
            Some(existing) if existing == identity => Ok(()),
            Some(existing) => Err(CompileError::without_span(ErrorKind::InternalError(
                format!(
                    "anonymous-symbol digest collision: existing owner {:?}, colliding key {:?} (digest {digest:032x})",
                    existing, identity,
                ),
            ))),
            None => {
                self.storage
                    .install_anonymous_digest_owner(digest, identity.clone());
                Ok(())
            }
        }
    }
    pub(crate) fn has_ctor_type_display(&self, ty: Type) -> bool {
        self.storage.has_ctor_type_display(ty)
    }
    pub(crate) fn record_body_ctor_type_display(&mut self, ty: Type, display: String) {
        self.storage.record_body_ctor_type_display(ty, display)
    }
    pub(crate) fn deferred_requirements_gates_mut(
        &mut self,
    ) -> &mut Vec<super::DeferredRequirement> {
        self.storage.deferred_requirements_gates_mut()
    }
    pub(crate) fn resolve_canonical_import(
        &self,
        path: &str,
        span: Span,
    ) -> CompileResult<crate::ModuleId> {
        self.storage.resolve_canonical_import(path, span)
    }
    pub(crate) fn withholds_inline_import_head_fact(&self) -> bool {
        self.storage.withholds_inline_import_head_fact()
    }
    pub(crate) fn resolve_module_binding_in_file(
        &self,
        file: FileId,
        name: Spur,
    ) -> CompileResult<Option<ConstInfo>> {
        Ok(self.module_binding(&(file, name)))
    }
    pub(crate) fn reject_slice_escape(
        &self,
        syntax: RirTypeSyntaxRef,
        span: Span,
        kind: ErrorKind,
    ) -> CompileResult<()> {
        if matches!(
            self.body_rir_ref().type_syntax().node(syntax),
            Some(rue_rir::RirTypeSyntaxNode::Slice { .. })
        ) {
            return Err(CompileError::new(kind, span));
        }
        Ok(())
    }
    pub(crate) fn declaration_binding_active(&self) -> bool {
        self.storage.declaration_binding_active()
    }
    pub(crate) fn generated_structs(&self) -> &AHashMap<Spur, StructId> {
        self.storage.generated_structs()
    }
    pub(crate) fn body_analysis_work_mut(&mut self) -> &mut BodyAnalysisWork {
        self.storage.body_analysis_work_mut()
    }
    pub(crate) fn body_analysis_error_recovery(&self) -> bool {
        self.storage.body_analysis_error_recovery()
    }
    pub(crate) fn is_strbuf(&self, ty: Type) -> bool {
        self.storage.is_strbuf(ty)
    }
    pub(crate) fn strbuf_type(&self) -> Option<Type> {
        self.storage.strbuf_type()
    }
    pub(crate) fn record_resolved_declaration_type(&mut self, ty: Type) {
        self.storage.record_resolved_declaration_type(ty)
    }
    pub(crate) fn types_equivalent(&self, left: Type, right: Type) -> bool {
        self.storage.types_equivalent(left, right)
    }
    pub(crate) fn aggregate_facts(&self) -> &H {
        self.storage
    }
    pub(crate) fn is_accessible(
        &self,
        accessing_file_id: FileId,
        target_file_id: FileId,
        is_pub: bool,
    ) -> bool {
        aggregate_is_accessible(
            self.aggregate_facts(),
            accessing_file_id,
            target_file_id,
            is_pub,
        )
    }
    /// The one "a private item was reached" decision and report (E0706).
    ///
    /// Privacy is uniform across item kinds and across the positions that can
    /// name an item (spec 10.3:7, 10.4:18), so every position funnels through
    /// this: the memoized [`Self::is_accessible`] predicate decides, and
    /// [`rue_air::private_member_access`](crate::private_member_access) writes
    /// the diagnostic in the one item-kind vocabulary. Callers differ only in
    /// which declaration's `pub` and defining file govern the access — a
    /// declaration's own for a plain reference, the binding's when the name
    /// arrived through a `const` alias (RUE-1956).
    pub(crate) fn check_item_visibility(
        &self,
        item_kind: crate::PrivateItemKind,
        name: &str,
        defining_file_id: FileId,
        is_pub: bool,
        span: Span,
    ) -> CompileResult<()> {
        if self.is_accessible(span.file_id, defining_file_id, is_pub) {
            return Ok(());
        }
        Err(CompileError::new(
            crate::private_member_access(item_kind, name),
            span,
        ))
    }
    pub(crate) fn call_facts(&self) -> &H {
        self.storage
    }
    pub(crate) fn method_info(&self, key: (StructId, Spur)) -> Option<MethodCallInfo> {
        self.call_facts().call_method_info(key.0, key.1)
    }
    pub(crate) fn has_method(&self, key: (StructId, Spur)) -> bool {
        self.method_info(key).is_some()
    }
    /// The handle for a member callable's live symbol, taken through the host
    /// that also names the definition — and through its derived-spelling memo
    /// rather than by re-rendering and re-interning the join.
    pub(crate) fn method_symbol_handle(
        &self,
        struct_id: StructId,
        method: &str,
        has_self: bool,
    ) -> CompileResult<Spur> {
        let symbol = self
            .storage
            .try_member_callable_symbol(struct_id, method, has_self)
            .map_err(|kind| {
                CompileError::without_span(rue_error::interner_error_kind(
                    kind,
                    "body symbol interning failed",
                ))
            })?;
        if let Some(method) = self.body_interner().get(method) {
            self.member_symbols
                .borrow_mut()
                .insert(symbol, (struct_id, method));
        }
        Ok(symbol)
    }
    pub(crate) fn is_type_copy(&self, ty: Type) -> bool {
        ty.is_copy_in_pool(self.body_type_pool())
    }
    pub(crate) fn types_compatible(&self, found: Type, expected: Type) -> bool {
        found.is_never()
            || found.is_error()
            || self.types_equivalent(found, expected)
            // The synthetic `str` view is registered in each body-facing type
            // pool. Preserve its canonical builtin identity across those pool
            // projections without accepting source-defined structs that merely
            // happen to use the same spelling.
            || (self.is_str_struct(found) && self.is_str_struct(expected))
    }
    /// [`validate_body_air`] over this engine's host and the member symbols
    /// it rendered while emitting the body's calls.
    pub(crate) fn validate_body_air(
        &self,
        air: Air,
        referenced_functions: &AHashSet<Spur>,
        referenced_methods: &AHashSet<(StructId, Spur)>,
    ) -> CompileResult<crate::ValidatedAir> {
        validate_body_air(
            &*self.storage,
            air,
            referenced_functions,
            referenced_methods,
            Some(&self.member_symbols.borrow()),
        )
    }
    pub(crate) fn function_returns_type(&self, function: &FunctionCallInfo) -> bool {
        function.returns_type
    }
    pub(crate) fn is_non_internable_element(ty: Type) -> bool {
        matches!(
            ty.kind(),
            crate::types::TypeKind::ComptimeType | crate::types::TypeKind::Module(_)
        )
    }
    pub(crate) fn infer_type_to_type(&mut self, ty: &InferType) -> Type {
        match ty {
            InferType::Concrete(t) => *t,
            InferType::Var(_) => Type::ERROR,
            InferType::IntLiteral => Type::I32,
            InferType::Array { element, length } => {
                let element = self.infer_type_to_type(element);
                if element == Type::ERROR || Self::is_non_internable_element(element) {
                    Type::ERROR
                } else {
                    Type::new_array(self.get_or_create_array_type(element, *length))
                }
            }
        }
    }
    pub(crate) fn infer_type_to_concrete_type_for_key(&mut self, ty: &InferType) -> Type {
        match ty {
            InferType::Concrete(t) => *t,
            InferType::Var(_) => Type::ERROR,
            InferType::IntLiteral => Type::I32,
            InferType::Array { element, length } => {
                let element = self.infer_type_to_concrete_type_for_key(element);
                if element == Type::ERROR || Self::is_non_internable_element(element) {
                    Type::ERROR
                } else {
                    Type::new_array(self.get_or_create_array_type(element, *length))
                }
            }
        }
    }
    pub(crate) fn type_to_infer_type(&self, ty: Type) -> InferType {
        match ty.kind() {
            crate::types::TypeKind::Array(id) => {
                let (element, length) = self.body_type_pool().array_def(id);
                InferType::Array {
                    element: Box::new(self.type_to_infer_type(element)),
                    length,
                }
            }
            _ => InferType::Concrete(ty),
        }
    }
    pub(crate) fn inference_facts<'a>(
        &'a self,
        ctx: &'a InferenceContext,
    ) -> H::InferenceFacts<'a> {
        self.storage.inference_facts(ctx)
    }

    pub(crate) fn slice_element_type(&self, ty: Type) -> Option<Type> {
        let crate::types::TypeKind::Struct(struct_id) = ty.kind() else {
            return None;
        };
        self.body_type_pool().text_view_kind(struct_id)?;
        let def = self.body_type_pool().struct_def(struct_id);
        if let crate::types::TypeKind::PtrConst(ptr_id) = def.fields[0].ty.kind() {
            return Some(self.body_type_pool().ptr_const_def(ptr_id));
        }
        None
    }

    pub(crate) fn validate_explicit_call_modes<A>(
        &self,
        args: A,
        expected_modes: impl ExactSizeIterator<Item = RirParamMode>,
    ) -> rue_error::CompileResult<()>
    where
        A: IntoIterator,
        A::IntoIter: ExactSizeIterator,
        A::Item: std::ops::Deref<Target = rue_rir::RirCallArg>,
    {
        let args = args.into_iter();
        assert_eq!(args.len(), expected_modes.len());
        for (arg, expected_mode) in args.zip(expected_modes) {
            let arg = &*arg;
            use rue_rir::RirArgMode;
            match (expected_mode, arg.mode) {
                (RirParamMode::Inout, RirArgMode::Inout)
                | (RirParamMode::Borrow, RirArgMode::Borrow)
                | (RirParamMode::Normal, RirArgMode::Normal) => {}
                (RirParamMode::Inout, _) => {
                    return Err(CompileError::new(
                        ErrorKind::InoutKeywordMissing,
                        self.body_rir_ref().get(arg.value).span,
                    ));
                }
                (RirParamMode::Borrow, _) => {
                    return Err(CompileError::new(
                        ErrorKind::BorrowKeywordMissing,
                        self.body_rir_ref().get(arg.value).span,
                    ));
                }
                (RirParamMode::Normal, actual) => {
                    let mode = match actual {
                        RirArgMode::Inout => "inout",
                        RirArgMode::Borrow => "borrow",
                        RirArgMode::Normal => unreachable!(),
                    };
                    return Err(CompileError::new(ErrorKind::UnexpectedCallArgumentMode { mode }, self.body_rir_ref().get(arg.value).span)
                        .with_help(format!("remove the `{mode}` keyword; this argument is passed without an explicit mode")));
                }
            }
        }
        Ok(())
    }

    /// Analyze a function whose body-exact return type and canonical parameter
    /// facts are already resolved in this engine's type and parameter authority.
    ///
    /// Provider-backed body analysis mints those facts while selecting the
    /// current callable. Re-resolving the explicit parameter spellings would
    /// duplicate nominal registration and type construction without adding a
    /// distinct correctness check; the body query already depends on the exact
    /// canonical parsed signature projection. The caller still resolves the declared return
    /// spelling because a call-site signature may expose a coercion-normalized
    /// type instead of the exact type checked inside the body.
    #[allow(clippy::too_many_arguments)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analyze_single_function_resolved(
        &mut self,
        infer_ctx: &InferenceContext,
        fn_name: &str,
        ret_type: Type,
        param_info: Vec<(Spur, Type, RirParamMode, bool)>,
        body: InstRef,
        span: Span,
        allow_unused_variable: bool,
        allow_unreachable_code: bool,
        owner_kind: crate::StableDefinitionKind,
    ) -> CompileResult<(
        AnalyzedFunction,
        Vec<CompileWarning>,
        Vec<String>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        for (_, ty, _, is_comptime) in &param_info {
            reject_runtime_type_value(*ty, *is_comptime, span)?;
        }
        let function_symbol = self.intern_body_symbol(fn_name)?;
        let producer = self
            .canonical_function_producer(function_symbol, &AHashMap::new(), &AHashMap::new())
            .map_err(|failure| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "failed to issue canonical producer for '{fn_name}': {failure:?}"
                    )),
                    span,
                )
            })?;
        let crate::StableProducerId::Function(identity) = &producer else {
            unreachable!("a callable body producer is always a function")
        };
        let identity = (**identity).clone();
        let previous_producer = self
            .storage
            .replace_active_anonymous_producer(Some(producer));
        let analysis = self.analyze_function(
            infer_ctx,
            ret_type,
            &param_info,
            body,
            allow_unused_variable,
            owner_kind == crate::StableDefinitionKind::Test,
        );
        self.storage
            .replace_active_anonymous_producer(previous_producer);
        let (
            air,
            num_locals,
            num_param_slots,
            param_modes,
            warnings,
            local_strings,
            local_atoms,
            ref_fns,
            ref_meths,
        ) = analysis?;
        Ok((
            AnalyzedFunction {
                identity,
                callable_kind: crate::AnalyzedCallableKind::Ordinary,
                ordinary_owner: None,
                name: fn_name.to_owned(),
                implicit_drop_source: None,
                air: self.validate_body_air(air, &ref_fns, &ref_meths)?,
                local_atoms,
                num_locals,
                num_param_slots,
                cleanup_owner: None,
                param_modes,
                allow_unreachable_code,
            },
            warnings,
            local_strings,
            ref_fns,
            ref_meths,
        ))
    }

    /// Analyze a named member from its already-resolved canonical signature.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analyze_named_method_resolved(
        &mut self,
        infer_ctx: &InferenceContext,
        full_name: &str,
        return_type: Type,
        params: Vec<(Spur, Type, RirParamMode, bool)>,
        body: InstRef,
        span: Span,
        struct_type: Type,
        has_self: bool,
        self_mode: RirParamMode,
        self_is_mut: bool,
        returns_borrow: bool,
        returns_inout: bool,
    ) -> CompileResult<(
        AnalyzedFunction,
        Vec<CompileWarning>,
        Vec<String>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        let symbol = self.intern_body_symbol(full_name)?;
        let identity = crate::FunctionInstanceKey::Definition(
            self.storage.function_identity(symbol).map_err(|failure| {
                CompileError::new(
                    ErrorKind::InternalError(format!(
                        "failed to issue canonical producer for method '{full_name}': {failure:?}"
                    )),
                    span,
                )
            })?,
        );
        let self_name = self.intern_body_symbol("self")?;
        let mut resolved_params = Vec::with_capacity(params.len() + usize::from(has_self));
        if has_self {
            resolved_params.push((self_name, struct_type, self_mode, false));
        }
        resolved_params.extend(params);
        self.analyze_method_with_identity_kind_resolved(
            infer_ctx,
            identity,
            full_name,
            return_type,
            resolved_params,
            body,
            span,
            struct_type,
            self_is_mut,
            false,
            returns_borrow || returns_inout,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analyze_method_with_identity_kind_resolved(
        &mut self,
        infer_ctx: &InferenceContext,
        identity: crate::FunctionInstanceKey<
            crate::SemanticDefinitionToken,
            crate::SemanticModuleToken,
        >,
        full_name: &str,
        return_type: Type,
        resolved_params: Vec<(Spur, Type, RirParamMode, bool)>,
        body: InstRef,
        span: Span,
        struct_type: Type,
        self_is_mut: bool,
        is_destructor: bool,
        is_accessor: bool,
    ) -> CompileResult<(
        AnalyzedFunction,
        Vec<CompileWarning>,
        Vec<String>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        for (_, ty, _, is_comptime) in &resolved_params {
            reject_runtime_type_value(*ty, *is_comptime, span)?;
        }
        let producer = crate::StableProducerId::Function(Node::new(identity.clone()));
        let previous = self
            .storage
            .replace_active_anonymous_producer(Some(producer));
        let struct_id = struct_type
            .as_struct()
            .expect("method receiver must be a struct");
        let self_type_name = self.intern_body_symbol("Self")?;
        let mut type_subst = self.storage.anon_struct_type_subst(struct_id);
        type_subst.insert(self_type_name, struct_type);
        let captured_values = self.storage.anon_struct_captured_values(struct_id);
        let analysis = self.analyze_function_internal(
            infer_ctx,
            return_type,
            &resolved_params,
            body,
            Some(&type_subst),
            Some(&captured_values),
            is_destructor,
            false,
            self_is_mut,
            is_accessor,
            false,
        );
        self.storage.replace_active_anonymous_producer(previous);
        let (
            mut air,
            num_locals,
            num_param_slots,
            param_modes,
            warnings,
            strings,
            local_atoms,
            referenced_functions,
            referenced_methods,
        ) = analysis?;
        if is_destructor {
            super::analysis::reject_self_move_in_destructor(&air, full_name)?;
            air.clear_param_drops();
        }
        Ok((
            AnalyzedFunction {
                identity,
                callable_kind: if is_destructor {
                    crate::AnalyzedCallableKind::Destructor
                } else if is_accessor {
                    crate::AnalyzedCallableKind::Accessor
                } else {
                    crate::AnalyzedCallableKind::Ordinary
                },
                ordinary_owner: None,
                name: full_name.to_owned(),
                implicit_drop_source: is_destructor
                    .then_some(super::ImplicitDropDependencySourceEvent::Anonymous),
                air: self.validate_body_air(air, &referenced_functions, &referenced_methods)?,
                local_atoms,
                num_locals,
                num_param_slots,
                // A destructor's parameter list is its owner, taken by value;
                // the body may never mention `self`, so the type travels here.
                cleanup_owner: is_destructor.then_some(struct_type),
                param_modes,
                allow_unreachable_code: false,
            },
            warnings,
            strings,
            referenced_functions,
            referenced_methods,
        ))
    }

    pub(crate) fn analyze_named_destructor(
        &mut self,
        infer_ctx: &InferenceContext,
        full_name: &str,
        body: InstRef,
        span: Span,
        struct_type: Type,
    ) -> CompileResult<(
        AnalyzedFunction,
        Vec<CompileWarning>,
        Vec<String>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        let self_name = self.intern_body_symbol("self")?;
        let params = [(self_name, struct_type, RirParamMode::Normal, false)];
        let identity_token = self.storage.function_identity(
            self.intern_body_symbol(full_name)?,
        ).map_err(|failure| {
            CompileError::new(
                ErrorKind::InternalError(format!(
                    "failed to issue canonical producer for destructor '{full_name}': {failure:?}"
                )),
                span,
            )
        })?;
        let identity = crate::FunctionInstanceKey::Definition(identity_token);
        let producer = crate::StableProducerId::Function(Node::new(identity.clone()));
        let previous = self
            .storage
            .replace_active_anonymous_producer(Some(producer));
        let analysis = self.analyze_function_internal(
            infer_ctx,
            Type::UNIT,
            &params,
            body,
            None,
            None,
            true,
            false,
            false,
            false,
            false,
        );
        self.storage.replace_active_anonymous_producer(previous);
        let (
            mut air,
            num_locals,
            num_param_slots,
            param_modes,
            warnings,
            strings,
            local_atoms,
            referenced_functions,
            referenced_methods,
        ) = analysis?;
        super::analysis::reject_self_move_in_destructor(&air, full_name)?;
        air.clear_param_drops();
        Ok((
            AnalyzedFunction {
                identity,
                callable_kind: crate::AnalyzedCallableKind::Destructor,
                ordinary_owner: None,
                name: full_name.to_owned(),
                implicit_drop_source: None,
                air: self.validate_body_air(air, &referenced_functions, &referenced_methods)?,
                local_atoms,
                num_locals,
                num_param_slots,
                // A destructor's parameter list is its owner, taken by value;
                // the body may never mention `self`, so the type travels here.
                cleanup_owner: Some(struct_type),
                param_modes,
                allow_unreachable_code: false,
            },
            warnings,
            strings,
            referenced_functions,
            referenced_methods,
        ))
    }

    /// Analyze one instruction through the canonical ordinary dispatcher and
    /// its ordinary expression helper families.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn analyze_function(
        &mut self,
        infer_ctx: &InferenceContext,
        return_type: Type,
        params: &[(Spur, Type, RirParamMode, bool)],
        body: InstRef,
        allow_unused_variable: bool,
        is_test_body: bool,
    ) -> CompileResult<(
        Air,
        u32,
        u32,
        ParamSlotModes,
        Vec<CompileWarning>,
        Vec<String>,
        Vec<crate::LocalAtomRecord<crate::SemanticDefinitionToken, crate::SemanticModuleToken>>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        self.analyze_function_internal(
            infer_ctx,
            return_type,
            params,
            body,
            None,
            None,
            false,
            allow_unused_variable,
            false,
            false,
            is_test_body,
        )
    }

    pub(crate) fn analyze_specialized_function(
        &mut self,
        infer_ctx: &InferenceContext,
        return_type: Type,
        params: &[(Spur, Type, RirParamMode, bool)],
        body: InstRef,
        type_subst: &AHashMap<Spur, Type>,
        value_subst: &AHashMap<Spur, ConstValue>,
    ) -> CompileResult<(
        Air,
        u32,
        u32,
        ParamSlotModes,
        Vec<CompileWarning>,
        Vec<String>,
        Vec<crate::LocalAtomRecord<crate::SemanticDefinitionToken, crate::SemanticModuleToken>>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        self.analyze_function_internal(
            infer_ctx,
            return_type,
            params,
            body,
            Some(type_subst),
            Some(value_subst),
            false,
            false,
            false,
            false,
            false,
        )
    }

    pub(crate) fn analyze_function_internal(
        &mut self,
        infer_ctx: &InferenceContext,
        return_type: Type,
        params: &[(Spur, Type, RirParamMode, bool)],
        body: InstRef,
        type_subst: Option<&AHashMap<Spur, Type>>,
        value_subst: Option<&AHashMap<Spur, ConstValue>>,
        is_destructor: bool,
        allow_unused_variable: bool,
        self_is_mut: bool,
        is_accessor: bool,
        is_test_body: bool,
    ) -> CompileResult<(
        Air,
        u32,
        u32,
        ParamSlotModes,
        Vec<CompileWarning>,
        Vec<String>,
        Vec<crate::LocalAtomRecord<crate::SemanticDefinitionToken, crate::SemanticModuleToken>>,
        AHashSet<Spur>,
        AHashSet<(StructId, Spur)>,
    )> {
        let expression_setup_started = Instant::now();
        let mut air = Air::new(return_type);

        // Preview gate (RUE-15 / ADR-0037): a `borrow self` / `inout self`
        // receiver lowers to a synthetic `self` parameter carrying a non-Normal
        // mode. `self` can never be a user-written parameter name (it is a
        // dedicated keyword), so this is a reliable single chokepoint for
        // every method body — named or anonymous struct — that actually
        // reaches analysis. By-value `self` (Normal) and destructors are
        // unaffected.
        let self_sym = self.intern_body_symbol("self")?;
        if let Some((_, _, mode, _)) = params
            .iter()
            .find(|(name, _, mode, _)| *name == self_sym && *mode != RirParamMode::Normal)
        {
            debug_assert!(matches!(mode, RirParamMode::Inout | RirParamMode::Borrow));
        }

        // Classify and total every parameter before allocating per-slot mode
        // metadata. This makes a cumulatively oversized signature fail with
        // E0907 instead of first attempting a displacement-sized allocation
        // (RUE-780).
        let mut num_param_slots = 0_u32;
        let mut param_layouts = Vec::with_capacity(params.len());
        for (pname, ptype, mode, _) in params.iter() {
            // Only the synthetic `self` entry of a `mut self` method can be a
            // mutable by-value binding; ordinary parameters have no `mut`
            // form.
            let is_mut_binding = self_is_mut && *pname == self_sym && *mode == RirParamMode::Normal;
            // Inout and Borrow parameters are passed by reference.
            // Comptime parameters are VALUE params (like `comptime n: i32`), passed by value.
            // Normal parameters are passed by value.
            //
            // Exception (ADR-0043, RUE-322): a slice parameter `borrow s: [T]`
            // is itself a two-word fat pointer `{ptr, len}`. The `borrow`/`inout`
            // keyword marks shared-vs-exclusive access, not an extra level of
            // indirection, so the slice value is passed BY VALUE through the
            // existing multi-slot aggregate ABI (2 slots) rather than as a
            // pointer-to-slice. The call site materializes the fat pointer.
            //
            // `str` intentionally diverges for `inout`: it is first-class and
            // reassignable, so assigning to an `inout str` parameter must
            // rebind the caller's `{ptr, len}` fat pointer. That requires a
            // normal by-reference parameter slot; otherwise AIR emits
            // ParamStore but codegen sees a by-value param slot and panics
            // (RUE-385).
            let is_slice = self.slice_element_type(*ptype).is_some();
            let is_inout_str = *mode == RirParamMode::Inout && self.is_str_struct(*ptype);
            // Exact `borrow Str(N)` / `inout Str(N)` parameters retain their
            // nominal fixed-capacity type and use the ordinary one-pointer
            // by-reference ABI. Only actual slice views (including bare
            // `borrow str`) use the materialized two-slot by-value ABI.
            let is_exact_str_fixed_ref = matches!(mode, RirParamMode::Borrow | RirParamMode::Inout)
                && self.is_str_fixed_struct(*ptype);
            let is_slice_by_value = is_slice && !is_inout_str && !is_exact_str_fixed_ref;
            let is_by_ref = (*mode == RirParamMode::Inout || *mode == RirParamMode::Borrow)
                && !is_slice_by_value;
            let slot_count = if is_by_ref {
                // By-ref parameters are always 1 slot (pointer)
                1
            } else {
                // A by-value parameter materializes the whole object in the
                // frame: reject an oversized type (E0906, RUE-561).
                self.require_layout_slots(*ptype, self.body_rir_ref().get(body).span)?
            };
            self.reserve_frame_slots(
                &mut num_param_slots,
                slot_count,
                self.body_rir_ref().get(body).span,
            )?;
            param_layouts.push((is_by_ref, is_mut_binding, slot_count));
        }

        let mut param_vec: Vec<ParamInfo> = Vec::with_capacity(params.len());
        let mut param_by_ref: Vec<bool> = Vec::with_capacity(num_param_slots as usize);
        let mut param_writable: Vec<bool> = Vec::with_capacity(num_param_slots as usize);

        // Publish the already-validated offsets and per-slot modes.
        //
        // A zero-width by-value parameter occupies no ABI slot, so the next
        // free slot would name the parameter that follows it (or, for the last
        // one, no parameter at all). It has no storage to address, but drop
        // elaboration and the moved-state keys still need it to be a parameter
        // of its own (RUE-2534). It is therefore identified past the end of
        // the ABI range, at `num_param_slots` plus its position among the
        // zero-width by-value parameters: a key no occupied slot can collide
        // with, which callers and the calling convention never see.
        let mut next_abi_slot = 0_u32;
        let mut next_zero_width_key = num_param_slots;
        let mut comptime_param_types = Vec::new();
        for ((pname, ptype, mode, is_comptime), (is_by_ref, is_mut_binding, slot_count)) in
            params.iter().zip(param_layouts)
        {
            let abi_slot = if slot_count == 0 && *mode == RirParamMode::Normal && !*is_comptime {
                let key = next_zero_width_key;
                next_zero_width_key = next_zero_width_key.checked_add(1).ok_or_else(|| {
                    CompileError::new(
                        ErrorKind::InternalError(
                            "zero-width parameter identity overflowed u32".to_owned(),
                        ),
                        self.body_rir_ref().get(body).span,
                    )
                })?;
                key
            } else {
                next_abi_slot
            };
            // A comptime value parameter is substituted into the body, yet it
            // still occupies its slots: the caller materializes the argument
            // there. Record its type: when the body never reads it, nothing
            // else types those slots, and the callee must classify them as
            // the caller places the argument (RUE-2563).
            if *is_comptime && slot_count > 0 {
                comptime_param_types.push((abi_slot, *ptype));
            }
            param_vec.push(ParamInfo {
                name: *pname,
                abi_slot,
                ty: *ptype,
                mode: *mode,
                is_comptime: *is_comptime,
                is_mut: is_mut_binding,
            });
            param_by_ref.resize(param_by_ref.len() + slot_count as usize, is_by_ref);
            // "Writable" means the body may store to the slot: `inout`
            // (by-ref, written back to the caller) or a `mut self` receiver
            // (by-value, callee-local).
            param_writable.resize(
                param_writable.len() + slot_count as usize,
                *mode == RirParamMode::Inout || is_mut_binding,
            );
            next_abi_slot += slot_count;
        }
        debug_assert_eq!(next_abi_slot, num_param_slots);
        let param_modes = ParamSlotModes::new(param_by_ref, param_writable);

        // The callee owns its pass-by-value (Normal) parameters and must drop
        // them at exit unless they are moved out (RUE-61). Inout/borrow params
        // stay owned by the caller; comptime params are substituted away.
        // Destructors clear this list after analysis (see the destructor path).
        // A zero-width parameter is listed under its own key (above), so its
        // destructor runs at exit like any other parameter's (RUE-2534).
        air.set_param_drops(
            param_vec
                .iter()
                .filter(|p| p.mode == RirParamMode::Normal && !p.is_comptime)
                .map(|p| (p.abi_slot, p.ty))
                .collect(),
        );
        air.set_comptime_param_types(comptime_param_types);
        let param_index = ParamIndex::new(&param_vec);

        // ======================================================================
        // Phase 1-2: Hindley-Milner Type Inference
        // ======================================================================
        // Run constraint generation and unification to determine types
        // for all expressions BEFORE emitting AIR.
        let expression_setup_ns =
            u64::try_from(expression_setup_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        let (
            resolved_types,
            resolved_continues,
            comptime_selections,
            inference_breakdown,
            inference_diagnostic_facts,
            inference_statement_errors,
        ) = self.run_type_inference(
            infer_ctx,
            return_type,
            params,
            body,
            type_subst,
            value_subst,
        )?;
        let air_emission_started = Instant::now();

        // Create analysis context with resolved types
        // If type_subst is provided, initialize comptime_type_vars with the substitutions
        // so that type parameters can be resolved during struct initialization.
        let comptime_type_vars = type_subst.map(|s| s.clone()).unwrap_or_else(AHashMap::new);
        let comptime_value_vars = value_subst.map(|s| s.clone()).unwrap_or_else(AHashMap::new);
        let canonical_producer = self.active_anonymous_producer().cloned().ok_or_else(|| {
            CompileError::new(
                ErrorKind::InternalError(
                    "body analysis started without a canonical producer identity".into(),
                ),
                self.body_rir_ref().get(body).span,
            )
        })?;
        let crate::StableProducerId::Function(canonical_function_identity) = &canonical_producer
        else {
            return Err(CompileError::new(
                ErrorKind::InternalError(
                    "callable body has a non-function canonical producer".into(),
                ),
                self.body_rir_ref().get(body).span,
            ));
        };
        let canonical_function_identity = (**canonical_function_identity).clone();
        let mut ctx = AnalysisContext {
            producer: body,
            canonical_producer,
            canonical_function_identity,
            current_file_id: self.body_rir_ref().get(body).span.file_id,
            locals: super::context::ScopeStateMap::new(AHashMap::new()),
            params: &param_vec,
            param_index: &param_index,
            next_slot: 0,
            loop_depth: 0,
            checked_depth: 0,
            used_locals: AHashSet::new(),
            return_type,
            scope_stack: Vec::new(),
            comptime_type_scope_stack: Vec::new(),
            checked_const_index_scope_state: super::context::CheckedConstIndexScopeState::new(),
            resolved_types: &resolved_types,
            resolved_continues: &resolved_continues,
            inference_diagnostic_facts: &inference_diagnostic_facts,
            inference_statement_errors: &inference_statement_errors,
            comptime_selections: &comptime_selections,
            divergence_kinds: DivergenceKinds::NONE,
            ownership: super::ownership_state::OwnershipState::default(),
            warnings: Vec::new(),
            allow_unused_variables: allow_unused_variable,
            local_string_table: AHashMap::new(),
            local_strings: Vec::new(),
            local_atoms: Vec::new(),
            comptime_type_vars: super::context::ScopeStateMap::new(comptime_type_vars),
            comptime_value_vars,
            checked_const_index_cache: std::rc::Rc::new(std::cell::RefCell::new(AHashMap::new())),
            checked_const_index_candidates: std::rc::Rc::new(std::cell::RefCell::new(
                AHashMap::new(),
            )),
            checked_const_index_evaluations: std::rc::Rc::new(std::cell::Cell::new(0)),
            checked_const_index_cache_hits: std::rc::Rc::new(std::cell::Cell::new(0)),
            checked_const_index_candidate_comparisons: std::rc::Rc::new(std::cell::Cell::new(0)),
            checked_const_index_comparison_nodes: std::rc::Rc::new(std::cell::Cell::new(0)),
            referenced_functions: AHashSet::new(),
            referenced_methods: AHashSet::new(),
            expected_type: None,
            missing_inference_integer_type: None,
            recover_missing_ctor_head_arguments: false,
            statement_recovery_depth: 0,
            infer_ctx,
            accessor_trailing_yield: None,
            accessor_call_insts: AHashMap::new(),
            linear_pattern_temporaries: AHashSet::new(),
            linear_pattern_destructor_temporaries: AHashSet::new(),
            accessor_place_refs: AHashMap::new(),
            join_receiver: None,
            inline_resolved_types: Vec::new(),
            place_aliases: AHashMap::new(),
            try_operand: false,
            is_destructor,
            is_test_body,
            error_printer_symbols: AHashMap::new(),
        };

        // Accessor body shape (ADR-0062 phase 1): the body block must end in
        // a single trailing `yield`, and only that instruction may be a
        // `yield` — every other non-diverging exit is E0254, enforced by the
        // per-instruction `yield`/`return`/`?` analysis against the trailing
        // reference recorded here.
        if is_accessor {
            // Signature legality is a declaration invariant. The whole-RIR
            // host freezes checked declarations before body analysis, and the
            // provider host obtains this method's facts through its successful
            // durable signature query. Re-checking 6.6:3-6.6:5 here would add
            // a third producer without admitting any new body-analysis path.
            ctx.accessor_trailing_yield = Some(super::declarations::accessor_trailing_yield(
                self.body_rir_ref(),
                body,
            )?);
        }

        // ======================================================================
        // Phase 3: AIR Emission
        // ======================================================================
        // Analyze the body expression, emitting AIR with resolved types. A
        // `str`-returning function (ADR-0043 Phase 3, RUE-324) supplies `str` as
        // the expected type so an implicit-return string literal (the block's
        // tail expression) materializes as a static-backed first-class `str`.
        // Inner `let`s clear `expected_type` for their own initializers (they
        // `take()` it), so this only reaches the tail value.
        if self.is_str_like(return_type) {
            ctx.expected_type = Some(return_type);
        }
        let body_result = self.analyze_inst(&mut air, body, &mut ctx)?;
        ctx.expected_type = None;
        // Every recovered inference failure belongs to a top-level statement
        // that statement recovery reported or poisoned, so the recovery
        // ledger is never empty here. Keep the body rejected regardless, and
        // likewise when a selected body failed while staging.
        if self.body_analysis_recovered_errors_mut().is_empty()
            && let Some(error) = inference_statement_errors
                .failures
                .values()
                .flatten()
                .min_by_key(|error| error.span().map(|span| span.start))
                .or(inference_statement_errors.staged_failure.as_ref())
        {
            return Err(error.clone());
        }

        // Linear parameters: the callee owns its pass-by-value parameters and
        // drops them at exit unless moved out (RUE-61), so a by-value
        // parameter carrying a linear value must be consumed by the body on
        // every path — exactly like a linear local (RUE-176). Inout/borrow
        // parameters stay owned by the caller and comptime parameters are
        // substituted away; destructors are exempt (see the doc comment).
        let no_unchecked_divergence_body =
            !body_result.continues && !ctx.divergence_kinds.has_other();
        if !is_destructor && !no_unchecked_divergence_body {
            for p in &param_vec {
                let state = self.moved_state(&ctx, &p.name);
                self.check_linear_param_consumed(p, state, self.body_rir_ref().get(body).span)?;
            }
        }

        // Inference equality is intentionally symmetric: it joins operands and
        // lets context-driven intrinsics acquire their semantic result type.
        // Once AIR emission has resolved the actual body type, the function
        // boundary is directional. A value cannot flow into declared `!`, even
        // though `!` itself can flow into every value type (RUE-1911), and a
        // value inference had no fact for (an unreduced constructor head) may
        // be another nominal instance than the declared result (RUE-2438).
        // Enforce the declared type before constructing the implicit Ret, as
        // an explicit `return` does, so malformed AIR never reaches CFG
        // verification.
        self.require_operand_slot_type(
            return_type,
            body_result.ty,
            body_result.continues,
            self.body_rir_ref().get(body).span,
        )?;

        // Add implicit return only if body doesn't already diverge (e.g., explicit return)
        if body_result.ty != Type::NEVER {
            // An accessor result cannot be the function's tail value: the
            // borrowed place is scoped to its full expression (ADR-0062).
            {
                let tail = self.rir_block_tail_expr(body);
                self.reject_accessor_result_escape(
                    tail,
                    super::analysis::AccessorEscapeSite::Return,
                    self.body_rir_ref().get(tail).span,
                    &ctx,
                )?;
            }
            // Two-types model (ADR-0043, RUE-386): a `str`-returning function's
            // implicit-return (tail) value must be a first-class `str`. A buffer
            // (`StrBuf`/`Str(N)`) or a borrowed `str` view escaping here dangles
            // once its backing storage is dropped. (Explicit `return x;` is
            // checked in `analyze_return`.)
            if self.is_str_struct(return_type) {
                let tail = self.rir_block_tail_expr(body);
                self.reject_non_first_class_str(
                    tail,
                    body_result.ty,
                    FirstClassStrSite::Return,
                    self.body_rir_ref().get(tail).span,
                    &ctx,
                )?;
            }
            air.add_inst(AirInst {
                data: AirInstData::Ret(Some(body_result.air_ref)),
                ty: return_type,
                span: self.body_rir_ref().get(body).span,
            });
        }

        // AIR emission can select a nominal type through paths which already
        // carry a resolved `Type` (match patterns, inferred expressions, and
        // comptime type values) without calling the textual type resolver.
        // Observe those types while the current body owner is still installed;
        // this walks produced AIR values, never RIR, and retains no AIR.
        if self
            .storage
            .body_declaration_type_observer()
            .as_ref()
            .is_some_and(|observer| observer.4 == crate::DeclarationTypeDependencyKind::Body)
        {
            let mut observed_types =
                Vec::with_capacity(1 + param_vec.len() + air.instructions().len());
            observed_types.push(return_type);
            observed_types.extend(param_vec.iter().map(|param| param.ty));
            observed_types.extend(air.instructions().iter().map(|inst| inst.ty));
            self.storage
                .body_analysis_work_mut()
                .body_dependency_air_instructions_observed += air.instructions().len();
            for ty in observed_types {
                self.storage.record_resolved_declaration_type(ty);
            }
        }

        if self.storage.body_analysis_error_recovery() {
            if self.storage.body_analysis_first_recovered_error().is_some() {
                return Err(self
                    .storage
                    .body_analysis_first_recovered_error()
                    .expect("error was checked"));
            }
        }

        let air_emission_validation_ns =
            u64::try_from(air_emission_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
        self.storage
            .record_expression_analysis_breakdown(ExpressionAnalysisBreakdown {
                setup_ns: expression_setup_ns,
                inference_precompute_ns: inference_breakdown.precompute_ns,
                inference_precompute_structural_ns: inference_breakdown.precompute_structural_ns,
                inference_precompute_eval_provider_ns: inference_breakdown
                    .precompute_eval_provider_ns,
                precompute_work: inference_breakdown.precompute_work,
                constraint_generation_ns: inference_breakdown.constraint_generation_ns,
                unification_resolution_ns: inference_breakdown.unification_resolution_ns,
                staged_frontier_bodies: inference_breakdown.staged_frontier_bodies,
                staged_frontier_instructions: inference_breakdown.staged_frontier_instructions,
                staged_fact_nodes: inference_breakdown.staged_fact_nodes,
                staged_canonical_evaluations: inference_breakdown.staged_canonical_evaluations,
                staged_constraints_generated: inference_breakdown.staged_constraints_generated,
                staged_binding_scope_nodes: inference_breakdown.staged_binding_scope_nodes,
                staged_binding_materializations: inference_breakdown
                    .staged_binding_materializations,
                staged_binding_trie_updates: inference_breakdown.staged_binding_trie_updates,
                staged_binding_trie_lookups: inference_breakdown.staged_binding_trie_lookups,
                staged_probe_nodes: inference_breakdown.staged_probe_nodes,
                checked_const_index_evaluations: ctx.checked_const_index_evaluations.get(),
                checked_const_index_cache_hits: ctx.checked_const_index_cache_hits.get(),
                checked_const_index_candidate_comparisons: ctx
                    .checked_const_index_candidate_comparisons
                    .get(),
                checked_const_index_comparison_nodes: ctx
                    .checked_const_index_comparison_nodes
                    .get(),
                air_emission_validation_ns,
            });

        Ok((
            air,
            ctx.next_slot,
            num_param_slots,
            param_modes,
            ctx.warnings,
            ctx.local_strings,
            ctx.local_atoms,
            ctx.referenced_functions,
            ctx.referenced_methods,
        ))
    }
}

#[cfg(test)]
impl<H: OrdinaryBodyAnalysisHost> Drop for OrdinaryBodyEngine<'_, H> {
    fn drop(&mut self) {
        update_comptime_reduction_test_stats(|stats| {
            stats.body_instances_dropped += 1;
            stats.last_dropped_entries = self.comptime_reduction_memo.len();
        });
    }
}

/// Publish an analyzed body's AIR across the validation boundary, checking
/// every direct call's arguments against the declared parameters of the
/// callee it names (RUE-2452).
///
/// The callee's signature comes from the declaration facts the call was
/// resolved through, not from the call: a free function by its symbol, a
/// method or associated function by the member symbol one of this body's
/// `referenced_methods` renders to. A generic callee, whose declared types
/// still mention type parameters, and a callee none of those names (a
/// runtime or synthesized callable) are left unchecked.
///
/// Signatures are resolved lazily and memoized per symbol, so a body pays
/// only for the callees it calls. A method symbol is looked up in
/// `member_symbols`, the symbols the emitting engine rendered; a free
/// function only when it is one of the body's `referenced_functions`.
/// Without an engine's symbols (a specialized body), referenced methods are
/// rendered one at a time until the symbol turns up, and each rendered
/// symbol is remembered for later lookups.
pub(crate) fn validate_body_air<H: OrdinaryBodyAnalysisHost>(
    host: &H,
    air: Air,
    referenced_functions: &AHashSet<Spur>,
    referenced_methods: &AHashSet<(StructId, Spur)>,
    member_symbols: Option<&AHashMap<Spur, (StructId, Spur)>>,
) -> CompileResult<crate::ValidatedAir> {
    type Signature = Option<std::rc::Rc<crate::AirCalleeSignature>>;
    let declared = |params: ParamRangeData, receiver: Option<crate::AirCalleeParam>| -> Signature {
        if params.comptime().iter().any(|&is_comptime| is_comptime) {
            return None;
        }
        let has_receiver = receiver.is_some();
        let params = receiver
            .into_iter()
            .chain(
                params
                    .types()
                    .iter()
                    .zip(params.modes())
                    .map(|(&ty, &mode)| crate::AirCalleeParam {
                        ty,
                        mode: air_arg_mode(mode),
                    }),
            )
            .collect();
        Some(std::rc::Rc::new(crate::AirCalleeSignature {
            has_receiver,
            params,
        }))
    };
    let method_signature = |info: &MethodCallInfo| -> Signature {
        let receiver = info.has_self.then_some(crate::AirCalleeParam {
            ty: info.struct_type,
            mode: air_arg_mode(info.self_mode),
        });
        declared(host.body_param_data(info.params), receiver)
    };
    // Memoized signatures by call symbol, and the referenced methods not yet
    // rendered to their symbols.
    let memo: std::cell::RefCell<AHashMap<Spur, Signature>> = Default::default();
    let unrendered = std::cell::RefCell::new(referenced_methods.iter());
    let resolve = |name: Spur| -> Signature {
        if let Some(signature) = memo.borrow().get(&name) {
            return signature.clone();
        }
        // Only names this body resolved as callables are looked up, so the
        // validator repeats lookups sema already made and records no new
        // name-resolution dependency.
        let signature = if let Some(&(struct_id, method)) =
            member_symbols.and_then(|members| members.get(&name))
        {
            host.call_method_info(struct_id, method)
                .and_then(|info| method_signature(&info))
        } else if referenced_functions.contains(&name) {
            host.call_function_info(name).and_then(|function| {
                if function.is_generic {
                    None
                } else {
                    declared(host.body_param_data(function.params), None)
                }
            })
        } else if member_symbols.is_some() {
            // The emitting engine rendered every member symbol it called.
            None
        } else {
            let mut found = None;
            let mut unrendered = unrendered.borrow_mut();
            for &(struct_id, method) in unrendered.by_ref() {
                let Some(info) = host.call_method_info(struct_id, method) else {
                    continue;
                };
                let method_name = host.body_interner().resolve(&method);
                let Ok(symbol) =
                    host.try_member_callable_symbol(struct_id, method_name, info.has_self)
                else {
                    continue;
                };
                let signature = method_signature(&info);
                if symbol == name {
                    found = signature;
                    break;
                }
                memo.borrow_mut().insert(symbol, signature);
            }
            found
        };
        memo.borrow_mut().insert(name, signature.clone());
        signature
    };
    Ok(crate::ValidatedAir::from_semantic_air_with_callees(
        air,
        host.body_type_pool(),
        host.body_interner(),
        &resolve,
    )?)
}

/// The AIR passing mode of a declared parameter mode.
fn air_arg_mode(mode: RirParamMode) -> crate::AirArgMode {
    match mode {
        RirParamMode::Inout => crate::AirArgMode::Inout,
        RirParamMode::Borrow => crate::AirArgMode::Borrow,
        _ => crate::AirArgMode::Normal,
    }
}
