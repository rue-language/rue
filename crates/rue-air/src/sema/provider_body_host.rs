//! Concrete body-local host for query-backed ordinary body evaluation.
//!
//! This receiver owns only body analysis's RIR and compact semantic state. Durable
//! declaration facts are materialized through the provider-owned fact state as they are
//! consulted; no declaration epoch or whole-program analyzer is reachable here.

use std::cell::{Cell, RefCell};
use std::hash::Hash;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use ahash::{AHashMap, AHashSet};
use lasso::{Spur, ThreadedRodeo};
use rue_error::{CompileError, CompileResult, ErrorKind, PreviewFeatures};
use rue_rir::{
    InstData, InstRef, Rir, RirParam, RirParamMode, RirTypeSyntaxBuilder, RirTypeSyntaxRef,
    SymbolHandle, WarningName,
};
use rue_span::{FileId, Span};
use rue_target::Target;

use super::aggregate_resolution::AggregateFacts as AggregateFactsTrait;
use super::body_endpoint::BodyEndpointProvider;
use super::call_resolution::CallResolutionFacts;
use super::fact_mode::{ArrayLengthRequest, ModulePrefixRequest, StructuredTypeSyntaxRequest};
use super::inference_ctx::{InferenceFactSource, InferenceGeneratedNominalOverlays};
use super::info::{
    ConformanceAssertion, FunctionCallInfo, InterfaceFacts, MethodCallInfo, RequirementSignature,
};
use super::ordinary_engine::{
    AnalysisLedgers, AnonymousNominalLedger, BodyAuthority, DeclarationFacts,
    DiagnosticPresentation, ExpressionAnalysisBreakdown, HostInterrupts, OrdinaryBodyAnalysisHost,
    OrdinaryBodyEngine, TypeResolutionHost,
};
use super::semantic_body_export::SemanticBodyExportHost;
use super::typeck::{
    SemaTypeResolutionContext, TypeRootAuthority, TypeSyntaxHost, TypeSyntaxNamedKind,
    TypeSyntaxProvider, TypeSyntaxProviderState, semantic_type_syntax_compile_error,
};
use super::{
    AnalyzedFunction, BodyAnalysisWork, BodyFactProvider, ConstInfo, ConstValue,
    DeclarationTypeDependencyKind, DeclarationTypeDependencySourceKind, FunctionInfo,
    HostInferenceFacts, InferenceContext, KnownSymbols, MethodInfo, ProviderAggregateFacts,
    ProviderBodyAnalysisState, ProviderCallFacts, ProviderEndpointFacts,
};
use crate::Node;
use crate::inference::{FunctionSig, MethodSig};
use crate::intern_pool::TypeInternPool;
use crate::types::{ArrayTypeId, EnumId, ModuleDef, ModuleId, StructId, Type, TypeKind};
use crate::{
    BodyRirBundle, CanonicalArgumentValue, DurableAnonymousSource, DurableCallableSource,
    DurableConstSource, DurableNominalSource, FunctionInstanceKey, ParamRange, ParamRangeData,
    SemanticDefinitionToken, SemanticModuleToken, TypeInstanceKey,
};

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
thread_local! {
    static PROVIDER_BODY_TEST_OWNER_FILE: Cell<Option<FileId>> = const { Cell::new(None) };
}

#[cfg(test)]
fn provider_body_test_owner_file() -> Option<FileId> {
    PROVIDER_BODY_TEST_OWNER_FILE.get()
}

#[cfg(not(test))]
fn provider_body_test_owner_file() -> Option<FileId> {
    None
}

/// Admit a deliberately multi-file counterfeit RIR to the ordinary-body test
/// engine while preserving the one-source-file production contract.
#[cfg(test)]
pub(crate) fn with_provider_body_test_owner_file<T>(
    owner_file: FileId,
    f: impl FnOnce() -> T,
) -> T {
    struct Restore(Option<FileId>);

    impl Drop for Restore {
        fn drop(&mut self) {
            PROVIDER_BODY_TEST_OWNER_FILE.set(self.0);
        }
    }

    let previous = PROVIDER_BODY_TEST_OWNER_FILE.replace(Some(owner_file));
    let _restore = Restore(previous);
    f()
}

fn publish_provider_body_breakdown(
    host_setup_ns: u64,
    expression_engine_ns: u64,
    specialization_selection_ns: u64,
    body_export_ns: u64,
    result_projection_ns: u64,
    expression: ExpressionAnalysisBreakdown,
) {
    let precompute = expression.precompute_work;
    tracing::event!(
        name: "semantic_provider_breakdown",
        target: "rue::timing",
        tracing::Level::INFO,
        host_setup_ns,
        expression_engine_ns,
        specialization_selection_ns,
        body_export_ns,
        result_projection_ns,
        setup_ns = expression.setup_ns,
        inference_precompute_ns = expression.inference_precompute_ns,
        inference_precompute_structural_ns = expression.inference_precompute_structural_ns,
        inference_precompute_eval_provider_ns = expression.inference_precompute_eval_provider_ns,
        precompute_alias_nodes_visited = precompute.alias_nodes_visited,
        precompute_alias_block_statements = precompute.alias_block_statements,
        precompute_alias_allocations_examined = precompute.alias_allocations_examined,
        precompute_alias_filter_accepts = precompute.alias_filter_accepts,
        precompute_alias_filter_skips = precompute.alias_filter_skips,
        precompute_alias_eval_attempts = precompute.alias_eval_attempts,
        precompute_alias_type_successes = precompute.alias_type_successes,
        precompute_inline_scan_pops = precompute.inline_scan_pops,
        precompute_inline_scan_child_edges = precompute.inline_scan_child_edges,
        precompute_inline_scan_bodies = precompute.inline_scan_bodies,
        precompute_inline_raw_candidates = precompute.inline_raw_candidates,
        precompute_inline_final_candidates = precompute.inline_final_candidates,
        precompute_inline_eval_attempts = precompute.inline_eval_attempts,
        precompute_inline_type_successes = precompute.inline_type_successes,
        constraint_generation_ns = expression.constraint_generation_ns,
        unification_resolution_ns = expression.unification_resolution_ns,
        staged_frontier_bodies = expression.staged_frontier_bodies,
        staged_frontier_instructions = expression.staged_frontier_instructions,
        staged_fact_nodes = expression.staged_fact_nodes,
        staged_canonical_evaluations = expression.staged_canonical_evaluations,
        staged_constraints_generated = expression.staged_constraints_generated,
        staged_binding_scope_nodes = expression.staged_binding_scope_nodes,
        staged_binding_materializations = expression.staged_binding_materializations,
        staged_binding_trie_updates = expression.staged_binding_trie_updates,
        staged_binding_trie_lookups = expression.staged_binding_trie_lookups,
        staged_probe_nodes = expression.staged_probe_nodes,
        checked_const_index_evaluations = expression.checked_const_index_evaluations,
        checked_const_index_cache_hits = expression.checked_const_index_cache_hits,
        checked_const_index_candidate_comparisons = expression
            .checked_const_index_candidate_comparisons,
        checked_const_index_comparison_nodes = expression.checked_const_index_comparison_nodes,
        staged_precompute_nodes = precompute
            .alias_nodes_visited
            .saturating_add(precompute.alias_block_statements)
            .saturating_add(precompute.alias_allocations_examined)
            .saturating_add(precompute.inline_scan_pops)
            .saturating_add(precompute.inline_scan_child_edges)
            .saturating_add(precompute.inline_scan_bodies)
            .saturating_add(precompute.inline_raw_candidates)
            .saturating_add(precompute.inline_final_candidates),
        air_emission_validation_ns = expression.air_emission_validation_ns,
    );
}

#[cfg(test)]
fn intern_synthetic_argument_name(interner: &ThreadedRodeo, index: usize) -> Spur {
    let mut bytes = [0_u8; 3 + 20];
    bytes[..3].copy_from_slice(b"arg");
    let mut value = index;
    let mut start = bytes.len();
    loop {
        start -= 1;
        bytes[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let digits = bytes.len() - start;
    bytes.copy_within(start.., 3);
    let end = 3 + digits;
    let name = std::str::from_utf8(&bytes[..end]).expect("synthetic argument name is ASCII");
    interner.get_or_intern(name)
}

fn intern_synthetic_argument_name_in_space(
    space: &rue_rir::SharedSymbolSpace,
    index: usize,
) -> Option<Spur> {
    let mut bytes = [0_u8; 3 + 20];
    bytes[..3].copy_from_slice(b"arg");
    let mut value = index;
    let mut start = bytes.len();
    loop {
        start -= 1;
        bytes[start] = b'0' + (value % 10) as u8;
        value /= 10;
        if value == 0 {
            break;
        }
    }
    let digits = bytes.len() - start;
    bytes.copy_within(start.., 3);
    let end = 3 + digits;
    let name = std::str::from_utf8(&bytes[..end]).expect("synthetic argument name is ASCII");
    space.try_intern(name).ok()
}

fn check_shared_interner(
    space: &rue_rir::SharedSymbolSpace,
    phase: &'static str,
) -> CompileResult<()> {
    if let Some(kind) = space.interner_failure() {
        return Err(CompileError::without_span(rue_error::interner_error_kind(
            kind,
            format!("{phase} shared symbol interner failed: {kind}"),
        )));
    }
    Ok(())
}

fn append_file_callable_name(mut module_path: String, name: &str) -> String {
    module_path.reserve(1 + name.len());
    module_path.push('$');
    module_path.push_str(name);
    module_path
}

fn issue_anonymous_identity<K, M>(
    durable: &crate::AnonymousNominalKey<K, M>,
    definition: &impl Fn(&K) -> Result<SemanticDefinitionToken, ()>,
    module: &impl Fn(&M) -> Result<SemanticModuleToken, ()>,
) -> Option<super::anon_structs::IssuedAnonymousNominalKey> {
    durable.try_map_identities(definition, module).ok()
}

#[cfg(test)]
#[test]
fn synthetic_argument_names_match_the_canonical_spelling_without_a_heap_buffer() {
    let interner = ThreadedRodeo::new();
    for index in [0, 9, 10, 1_024, usize::MAX] {
        let symbol = intern_synthetic_argument_name(&interner, index);
        assert_eq!(interner.resolve(&symbol), format!("arg{index}"));
    }
}

#[cfg(test)]
mod type_syntax_provider_trace_tests {
    use super::*;

    #[derive(Default)]
    struct SymbolTrace {
        symbol_lookups: usize,
    }

    impl TypeSyntaxHost for SymbolTrace {
        fn type_syntax_symbol(&mut self, _name: &str) -> Spur {
            self.symbol_lookups += 1;
            panic!("the no-substitution path must not intern a symbol")
        }

        fn type_syntax_symbol_text(&self, _symbol: Spur) -> String {
            panic!("unused test host hook")
        }

        fn type_syntax_module_binding(
            &mut self,
            _authority: TypeRootAuthority,
            _module: Option<ModuleId>,
            _name: Spur,
        ) -> CompileResult<Option<crate::SemanticModuleBinding<ModuleId, FileId>>> {
            panic!("unused test host hook")
        }

        fn type_syntax_module_display_name(&self, _module: ModuleId) -> Arc<str> {
            panic!("unused test host hook")
        }

        fn type_syntax_accessing_domain(
            &self,
            _authority: TypeRootAuthority,
        ) -> crate::SemanticVisibilityDomain {
            panic!("unused test host hook")
        }

        fn type_syntax_named_type(
            &mut self,
            _authority: TypeRootAuthority,
            _module: Option<ModuleId>,
            _name: Spur,
            _kind: TypeSyntaxNamedKind,
        ) -> CompileResult<Option<crate::SemanticTypeFact<Type, FileId>>> {
            panic!("unused test host hook")
        }

        fn type_syntax_is_interface(&self, _ty: Type) -> bool {
            panic!("unused test host hook")
        }

        fn type_syntax_make_str(&mut self, _span: Span) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_make_array(
            &mut self,
            _element: Type,
            _length: u64,
            _span: Span,
        ) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_make_ptr_const(
            &mut self,
            _pointee: Type,
            _span: Span,
        ) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_make_ptr_mut(&mut self, _pointee: Type, _span: Span) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_make_function(
            &mut self,
            _params: Vec<(crate::FunctionParamMode, Type)>,
            _result: Type,
            _span: Span,
        ) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_make_slice(
            &mut self,
            _syntax: &str,
            _element: Type,
            _span: Span,
        ) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_make_fixed_str(
            &mut self,
            _capacity: u64,
            _span: Span,
        ) -> CompileResult<Type> {
            panic!("unused test host hook")
        }

        fn type_syntax_record_builtin_call(&mut self) {
            panic!("unused test host hook")
        }

        fn type_syntax_constructor(
            &mut self,
            _authority: TypeRootAuthority,
            _module: Option<ModuleId>,
            _name: Spur,
        ) -> CompileResult<Option<crate::SemanticTypeConstructorHead<Spur, Spur, FileId>>> {
            panic!("unused test host hook")
        }

        fn type_syntax_reduce_constructor(
            &mut self,
            _head: &crate::SemanticTypeConstructorHead<Spur, Spur, FileId>,
            _constructor: &str,
            _type_arguments: &[(Spur, Type)],
            _value_arguments: &[(Spur, ConstValue)],
            _span: Span,
        ) -> CompileResult<Option<ConstValue>> {
            panic!("unused test host hook")
        }

        fn type_syntax_value_const(
            &self,
            _file: FileId,
            _name: Spur,
        ) -> Option<super::super::info::ConstInfo> {
            panic!("unused test host hook")
        }

        fn type_syntax_recover_const(
            &mut self,
            _file: FileId,
            _name: Spur,
        ) -> CompileResult<Option<ConstValue>> {
            panic!("unused test host hook")
        }

        fn type_syntax_record_named_const_dependency(&mut self, _file: FileId, _name: String) {
            panic!("unused test host hook")
        }

        fn type_syntax_out_of_scope_const_hint(&self, _name: Spur, _exclude: FileId) -> String {
            panic!("unused test host hook")
        }

        fn type_syntax_dependencies(
            &self,
            _ty: Type,
        ) -> Vec<(
            FileId,
            String,
            super::super::DeclarationTypeDependencyTargetKind,
        )> {
            panic!("unused test host hook")
        }

        fn type_syntax_flush_dependency(
            &mut self,
            _file: FileId,
            _name: String,
            _kind: super::super::DeclarationTypeDependencyTargetKind,
        ) {
            panic!("unused test host hook")
        }
    }

    #[test]
    fn missing_substitutions_skip_symbol_lookup() {
        let mut host = SymbolTrace::default();
        let mut state = TypeSyntaxProviderState::new(
            Span::new(0, 1),
            TypeRootAuthority::in_file(FileId::new(0)),
            SemaTypeResolutionContext::Type,
            None,
            None,
        );
        let result = {
            let mut provider = TypeSyntaxProvider::new(&mut host, &mut state);
            <TypeSyntaxProvider<'_, '_, SymbolTrace> as crate::SemanticTypeSyntaxProvider<
                FileId,
                ModuleId,
                FileId,
                Spur,
                Spur,
                Type,
                ConstValue,
            >>::substituted_type(&mut provider, &FileId::new(0), "T")
        };
        assert_eq!(result.unwrap(), None);
        assert_eq!(host.symbol_lookups, 0);
    }
}

#[cfg(test)]
#[test]
fn file_callable_names_extend_the_owned_module_path() {
    assert_eq!(
        append_file_callable_name("pkg/support.rue".to_owned(), "build"),
        "pkg/support.rue$build"
    );
}

#[cfg(test)]
fn nested_anonymous_identity() -> crate::AnonymousNominalKey<&'static str, &'static str> {
    use crate::{
        AnonymousMemberKey, AnonymousMemberKind, AnonymousNominalKey, AnonymousNominalKind,
        CanonicalArgumentValue, CanonicalArguments, FunctionInstanceKey, NominalInstanceKey,
        StableProducerId, TypeInstanceKey,
    };

    // Comptime arguments reach an anonymous key through the producer
    // specialization that consumed them, which is the only place they live
    // (RUE-1699). Both levels are specializations so the corpus still reaches
    // a definition, a module, and a function-valued argument through them.
    let nested = AnonymousNominalKey {
        kind: AnonymousNominalKind::Struct,
        producer: StableProducerId::Function(Node::new(FunctionInstanceKey::Specialization {
            base: Node::new(FunctionInstanceKey::Definition("nested-producer")),
            arguments: CanonicalArguments {
                types: Arc::from([TypeInstanceKey::Module("nested-module")]),
                values: Arc::new([]),
            },
        })),
        anchor: rue_rir::RirStructuralAnchor::new(Vec::new()),
    };
    AnonymousNominalKey {
        kind: AnonymousNominalKind::Struct,
        producer: StableProducerId::Function(Node::new(FunctionInstanceKey::Specialization {
            base: Node::new(FunctionInstanceKey::AnonymousMember {
                owner: Node::new(TypeInstanceKey::Nominal(NominalInstanceKey::Anonymous(
                    Node::new(nested),
                ))),
                member: AnonymousMemberKey {
                    kind: AnonymousMemberKind::Method,
                    name: Arc::from("value"),
                },
            }),
            arguments: CanonicalArguments {
                types: Arc::from([
                    TypeInstanceKey::Nominal(NominalInstanceKey::Named("outer-type")),
                    TypeInstanceKey::Module("outer-module"),
                ]),
                values: Arc::from([CanonicalArgumentValue::Function(Node::new(
                    FunctionInstanceKey::Definition("argument-function"),
                ))]),
            },
        })),
        anchor: rue_rir::RirStructuralAnchor::new(Vec::new()),
    }
}

#[cfg(test)]
#[test]
fn anonymous_identity_issuance_visits_nested_graph_once_in_structural_order() {
    let durable = nested_anonymous_identity();
    let visited = RefCell::new(Vec::new());
    let issue = || {
        issue_anonymous_identity(
            &durable,
            &|definition| {
                visited
                    .borrow_mut()
                    .push(format!("definition:{definition}"));
                Ok(SemanticDefinitionToken::new(1, 1))
            },
            &|module| {
                visited.borrow_mut().push(format!("module:{module}"));
                Ok(SemanticModuleToken::new(1, 1))
            },
        )
        .expect("the complete identity graph issues")
    };

    let first = issue();
    assert_eq!(
        visited.take(),
        [
            "definition:nested-producer",
            "module:nested-module",
            "definition:outer-type",
            "module:outer-module",
            "definition:argument-function",
        ]
    );
    let second = issue();
    assert_eq!(first, second, "repeat issuance preserves the exact key");
    assert_eq!(
        visited.take().len(),
        5,
        "repeat issuance still performs exactly one graph traversal"
    );
}

#[cfg(test)]
#[test]
fn anonymous_identity_issuance_preserves_partial_failure_order() {
    let durable = nested_anonymous_identity();
    let visited = RefCell::new(Vec::new());
    let issued = issue_anonymous_identity(
        &durable,
        &|definition| {
            visited
                .borrow_mut()
                .push(format!("definition:{definition}"));
            (definition != &"outer-type")
                .then_some(SemanticDefinitionToken::new(1, 1))
                .ok_or(())
        },
        &|module| {
            visited.borrow_mut().push(format!("module:{module}"));
            Ok(SemanticModuleToken::new(1, 1))
        },
    );

    assert!(issued.is_none(), "a missing nested token fails closed");
    assert_eq!(
        visited.take(),
        [
            "definition:nested-producer",
            "module:nested-module",
            "definition:outer-type",
        ],
        "callbacks before the failure remain ordered and later nodes are untouched"
    );
}

/// Stable, request-independent description of an anonymous nominal created by
/// one successful provider body transaction.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticProducedAnonymousNominal {
    pub identity: crate::AnonymousNominalKey<SemanticDefinitionToken, SemanticModuleToken>,
    pub shape: SemanticProducedAnonymousNominalShape,
    pub type_captures: Arc<
        [(
            Arc<str>,
            TypeInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
        )],
    >,
    pub value_captures: Arc<
        [(
            Arc<str>,
            crate::CanonicalArgumentValue<SemanticDefinitionToken, SemanticModuleToken>,
        )],
    >,
    /// The `let` name the producer bound this nominal's literal to, if any.
    /// Presentation only (RUE-2589): diagnostics call the nominal by it.
    pub binding: Option<Arc<str>>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SemanticProducedAnonymousNominalShape {
    Struct {
        fields: Arc<
            [(
                Arc<str>,
                TypeInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
            )],
        >,
        methods: Arc<[SemanticProducedAnonymousMethodSignature]>,
        thread_bound: bool,
        unchecked_transfer_reason: Option<Arc<str>>,
    },
    Enum {
        variants: Arc<
            [(
                Arc<str>,
                Arc<[TypeInstanceKey<SemanticDefinitionToken, SemanticModuleToken>]>,
            )],
        >,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SemanticProducedAnonymousMethodSignature {
    pub name: Arc<str>,
    pub has_self: bool,
    pub self_mode: crate::SemanticParameterMode,
    pub returns_borrow: bool,
    pub returns_inout: bool,
    pub parameters: Arc<
        [(
            SemanticProducedAnonymousMethodType,
            crate::SemanticParameterMode,
            bool,
        )],
    >,
    pub result: SemanticProducedAnonymousMethodType,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum SemanticProducedAnonymousMethodType {
    SelfType,
    Concrete(TypeInstanceKey<SemanticDefinitionToken, SemanticModuleToken>),
}

/// Minimal canonical result of one provider-backed ordinary free body. The
/// compiler relocates the issuer-local token vocabulary before publication.
pub struct ProviderOrdinaryBody<K, M> {
    pub owner: crate::BodyOwnerToken,
    pub work: ProviderBodyWork,
    pub export: crate::SemanticBodyExport,
    /// Exact current-source span of the body instruction the export's
    /// anchors are measured from. AstGen lowers a statement-free block to its
    /// tail expression, so this can start after the body's brace. The
    /// compiler converts it to a coordinate relative to the body locator
    /// before retaining the transaction.
    pub body_span: rue_span::Span,
    pub function: AnalyzedFunction,
    pub warnings: Vec<rue_error::CompileWarning>,
    pub strings: Vec<String>,
    pub referenced_functions: AHashSet<Spur>,
    pub referenced_definitions: Vec<K>,
    pub referenced_values: Vec<K>,
    pub referenced_specializations:
        Vec<FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>,
    pub produced_anonymous_nominals: Arc<[crate::SemanticProducedAnonymousNominal]>,
    pub type_pool: Rc<TypeInternPool>,
    pub interner: Arc<ThreadedRodeo>,
    pub definition_tokens: Vec<(SemanticDefinitionToken, K)>,
    pub module_tokens: Vec<(SemanticModuleToken, M)>,
    pub transfer_requirements: Vec<ProviderTransferRequirement>,
}

/// A transfer gate observed while reducing a provider-backed body. The type is
/// already in the issuer-stable semantic vocabulary; the compiler relocates
/// its tokens before publishing the body transaction and checks it after the
/// raw transaction has made anonymous producer facts available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderTransferRequirement {
    pub ty: crate::SemanticImportType<SemanticDefinitionToken, SemanticModuleToken>,
    pub span: rue_span::Span,
}

/// Canonical result of one provider-backed specialization transaction.
pub struct ProviderSpecializedBody<K, M> {
    pub work: ProviderBodyWork,
    pub export: crate::SemanticSpecializedBodyExport,
    /// Exact current-source span of the generic body instruction the
    /// export's anchors are measured from, as for [`ProviderOrdinaryBody`].
    pub body_span: rue_span::Span,
    /// Exact body-local AIR and its issuing domains. The compiler currently
    /// publishes the durable export; the local materializer/CFG cutover can
    /// consume these without reconstructing a reachable-program semantic epoch.
    pub function: AnalyzedFunction,
    pub warnings: Vec<rue_error::CompileWarning>,
    pub strings: Vec<String>,
    pub type_pool: Rc<TypeInternPool>,
    pub interner: Arc<ThreadedRodeo>,
    pub produced_anonymous_nominals: Arc<[crate::SemanticProducedAnonymousNominal]>,
    pub referenced_definitions: Vec<K>,
    pub referenced_values: Vec<K>,
    pub referenced_specializations:
        Vec<FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>,
    pub definition_tokens: Vec<(SemanticDefinitionToken, K)>,
    pub module_tokens: Vec<(SemanticModuleToken, M)>,
    pub transfer_requirements: Vec<ProviderTransferRequirement>,
}

/// Canonical result of one provider-backed anonymous member body.
pub struct ProviderAnonymousBody<K, M> {
    pub work: ProviderBodyWork,
    pub export: crate::SemanticAnonymousBodyExport,
    /// Exact current-source span of the selected anonymous member body.
    ///
    /// The compiler converts this to the producer body's relative coordinate
    /// before retaining the transaction; no absolute source coordinate crosses
    /// the query boundary.
    pub body_span: rue_span::Span,
    /// Exact body-local AIR and its issuing domains; retained for the canonical
    /// local-materialization boundary rather than discarded after export.
    pub function: AnalyzedFunction,
    pub warnings: Vec<rue_error::CompileWarning>,
    pub strings: Vec<String>,
    pub type_pool: Rc<TypeInternPool>,
    pub interner: Arc<ThreadedRodeo>,
    pub produced_anonymous_nominals: Arc<[crate::SemanticProducedAnonymousNominal]>,
    pub referenced_definitions: Vec<K>,
    pub referenced_values: Vec<K>,
    pub referenced_specializations:
        Vec<FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>,
    pub definition_tokens: Vec<(SemanticDefinitionToken, K)>,
    pub module_tokens: Vec<(SemanticModuleToken, M)>,
    pub transfer_requirements: Vec<ProviderTransferRequirement>,
}

/// Value-only structural work performed inside one provider-backed body
/// analysis. The compiler aggregates these counters only when the registered
/// body transaction actually computes; retained query reuse adds no work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ProviderBodyWork {
    /// Top-level requests to install the nominal identities needed by an
    /// imported durable type.
    pub import_nominal_registration_requests: usize,
    /// Durable type nodes reached by those requests, including cache hits and
    /// primitive/container nodes.
    pub import_nominal_type_visits: usize,
    /// Named nominal nodes probed against the request-local registration cache.
    pub import_named_nominal_probes: usize,
    /// Named nominal probes satisfied by a fully installed closure.
    pub import_named_nominal_complete_hits: usize,
    /// Recursive named nominal probes stopped by an in-progress cycle marker.
    pub import_named_nominal_cycle_hits: usize,
    /// Named nominal closures installed completely in the body-local identity
    /// universe.
    pub import_named_nominals_registered: usize,
    /// Container-element and nominal-field edges actually traversed while
    /// installing fresh closures.
    pub import_nominal_type_edges_traversed: usize,
    /// Anonymous nominal identities installed through imported durable types.
    pub import_anonymous_nominals_registered: usize,
    /// RIR nodes visited while discovering reachable comptime fact sites.
    pub staged_probe_nodes: u64,
    /// Reachable selector frontiers generated during staged inference.
    pub staged_frontier_bodies: u64,
    /// Resolved instruction facts generated by staged frontiers.
    pub staged_resolved_instructions: u64,
    /// Fact nodes inspected by the canonical selector frontier.
    pub staged_fact_nodes: u64,
    /// Actual canonical selector/generic evaluation calls.
    pub staged_canonical_evaluations: u64,
    /// Constraints generated by probe and frontier passes (excluding final).
    pub staged_constraints_generated: u64,
    /// Persistent lexical scope nodes pushed during staging.
    pub staged_binding_scope_nodes: u64,
    /// Persistent scope lookup/materialization visits charged by staging.
    pub staged_binding_materializations: u64,
    /// Persistent trie path nodes written by lexical scope pushes.
    pub staged_binding_trie_updates: u64,
    /// Persistent trie levels consulted by runtime-name membership checks.
    pub staged_binding_trie_lookups: u64,
    /// Precompute nodes visited once by the staged snapshot.
    pub staged_precompute_nodes: u64,
    /// Checked integer-index evaluator invocations after body-local reuse.
    pub checked_const_index_evaluations: u64,
    /// Successful body-local checked integer-index cache lookups.
    pub checked_const_index_cache_hits: u64,
    /// Distinct-root occurrence candidates compared structurally.
    pub checked_const_index_candidate_comparisons: u64,
    /// RIR node pairs visited by structural candidate comparisons.
    pub checked_const_index_comparison_nodes: u64,
}

impl ProviderBodyWork {
    fn with_expression_breakdown(mut self, expression: ExpressionAnalysisBreakdown) -> Self {
        let precompute = expression.precompute_work;
        self.staged_probe_nodes = expression.staged_probe_nodes;
        self.staged_frontier_bodies = expression.staged_frontier_bodies;
        self.staged_resolved_instructions = expression.staged_frontier_instructions;
        self.staged_fact_nodes = expression.staged_fact_nodes;
        self.staged_canonical_evaluations = expression.staged_canonical_evaluations;
        self.staged_constraints_generated = expression.staged_constraints_generated;
        self.staged_binding_scope_nodes = expression.staged_binding_scope_nodes;
        self.staged_binding_materializations = expression.staged_binding_materializations;
        self.staged_binding_trie_updates = expression.staged_binding_trie_updates;
        self.staged_binding_trie_lookups = expression.staged_binding_trie_lookups;
        self.staged_precompute_nodes = precompute
            .alias_nodes_visited
            .saturating_add(precompute.alias_block_statements)
            .saturating_add(precompute.alias_allocations_examined)
            .saturating_add(precompute.inline_scan_pops)
            .saturating_add(precompute.inline_scan_child_edges)
            .saturating_add(precompute.inline_scan_bodies)
            .saturating_add(precompute.inline_raw_candidates)
            .saturating_add(precompute.inline_final_candidates);
        self.checked_const_index_evaluations = expression.checked_const_index_evaluations;
        self.checked_const_index_cache_hits = expression.checked_const_index_cache_hits;
        self.checked_const_index_candidate_comparisons =
            expression.checked_const_index_candidate_comparisons;
        self.checked_const_index_comparison_nodes = expression.checked_const_index_comparison_nodes;
        self
    }
}

#[derive(Default)]
struct ProviderBodyWorkCounters {
    import_nominal_registration_requests: Cell<usize>,
    import_nominal_type_visits: Cell<usize>,
    import_named_nominal_probes: Cell<usize>,
    import_named_nominal_complete_hits: Cell<usize>,
    import_named_nominal_cycle_hits: Cell<usize>,
    import_named_nominals_registered: Cell<usize>,
    import_nominal_type_edges_traversed: Cell<usize>,
    import_anonymous_nominals_registered: Cell<usize>,
}

#[derive(Clone, Copy)]
enum ProviderBodyWorkEvent {
    RegistrationRequest,
    TypeVisit,
    NamedProbe,
    CompleteHit,
    CycleHit,
    NamedRegistered,
    TypeEdgeTraversed,
    AnonymousRegistered,
}

impl ProviderBodyWorkCounters {
    #[inline]
    fn record(&self, event: ProviderBodyWorkEvent) {
        let counter = match event {
            ProviderBodyWorkEvent::RegistrationRequest => {
                &self.import_nominal_registration_requests
            }
            ProviderBodyWorkEvent::TypeVisit => &self.import_nominal_type_visits,
            ProviderBodyWorkEvent::NamedProbe => &self.import_named_nominal_probes,
            ProviderBodyWorkEvent::CompleteHit => &self.import_named_nominal_complete_hits,
            ProviderBodyWorkEvent::CycleHit => &self.import_named_nominal_cycle_hits,
            ProviderBodyWorkEvent::NamedRegistered => &self.import_named_nominals_registered,
            ProviderBodyWorkEvent::TypeEdgeTraversed => &self.import_nominal_type_edges_traversed,
            ProviderBodyWorkEvent::AnonymousRegistered => {
                &self.import_anonymous_nominals_registered
            }
        };
        counter.set(counter.get() + 1);
    }

    fn snapshot(&self) -> ProviderBodyWork {
        ProviderBodyWork {
            import_nominal_registration_requests: self.import_nominal_registration_requests.get(),
            import_nominal_type_visits: self.import_nominal_type_visits.get(),
            import_named_nominal_probes: self.import_named_nominal_probes.get(),
            import_named_nominal_complete_hits: self.import_named_nominal_complete_hits.get(),
            import_named_nominal_cycle_hits: self.import_named_nominal_cycle_hits.get(),
            import_named_nominals_registered: self.import_named_nominals_registered.get(),
            import_nominal_type_edges_traversed: self.import_nominal_type_edges_traversed.get(),
            import_anonymous_nominals_registered: self.import_anonymous_nominals_registered.get(),
            ..ProviderBodyWork::default()
        }
    }
}

#[derive(Clone, Default)]
pub struct ProviderWellKnownOptionFacts<K, M> {
    pub nominals: Vec<crate::AnonymousNominalKey<K, M>>,
    pub option_by_payload: Vec<(
        crate::SemanticImportType<K, M>,
        crate::SemanticImportType<K, M>,
    )>,
}

#[derive(Clone)]
pub struct DurableBodyModuleBinding<K, M> {
    pub definition: K,
    pub target: M,
    pub is_public: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DurableBodySourceLocator {
    pub file_id: FileId,
    pub physical_path: Arc<str>,
    pub source_length: u32,
    /// The module's source text, shared with the parse artifact that owns it.
    ///
    /// Held so a body can put a *source coordinate* into the code it generates:
    /// a test body's `?` reports the line and column of its site (ADR-0083 §1),
    /// and a line and column are a function of the text, not of a span. The
    /// handle is a refcount of the parse artifact's own string, so carrying it
    /// costs a pointer rather than a copy — which is why the coordinate is
    /// computed here, with the same index diagnostics use, instead of being
    /// approximated from an offset.
    pub source_text: Arc<String>,
}

/// The anonymous nominals a runtime body passes to a comptime call while its
/// own analysis is still running: `local` lends the facts of the finished
/// ones, as the body will export them (RUE-2590), and `declared` names by
/// identity alone the ones still being declared, `I` while `let I = struct {
/// next: Opt(ptr const Self) }` resolves its own members (RUE-2607).
#[derive(Clone, Copy)]
pub struct DurableLocalNominalLoan<'a, K, M> {
    pub local: &'a [crate::SemanticProducedAnonymousNominal],
    pub declared: &'a [crate::AnonymousNominalKey<K, M>],
}

#[derive(Clone)]
pub struct DurableReducedComptimeCall<K, M> {
    pub result: crate::SemanticComptimeCallResult<
        crate::SemanticImportType<K, M>,
        crate::SemanticImportConstValue<K, M>,
    >,
}

pub struct DurableComptimeDiagnostic {
    pub kind: rue_error::ErrorKind,
    /// Exact producer-owned source anchor, when the semantic query identified
    /// one. Consumers use their call-site span only as a fallback.
    pub span: Option<Span>,
    /// The remedy attached by the semantic authority, if present.
    pub help: Option<Arc<str>>,
    /// Additional explanation attached by the semantic authority, if present.
    pub note: Option<Arc<str>>,
}

impl DurableComptimeDiagnostic {
    fn into_compile_error(self, fallback: Span) -> CompileError {
        let mut error = CompileError::new(self.kind, self.span.unwrap_or(fallback));
        if let Some(help) = self.help {
            error = error.with_help(help.as_ref());
        }
        if let Some(note) = self.note {
            error = error.with_note(note.as_ref());
        }
        error
    }
}

pub enum DurableComptimeCallOutcome<K, M> {
    Reduced(DurableReducedComptimeCall<K, M>),
    NotReduced,
    Diagnostic(DurableComptimeDiagnostic),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurableTryProducer {
    Option,
    Result,
}

pub trait DurableBodyLookupSource<K, M>: Clone {
    /// Return the defining module for a body owner. The owner itself is not
    /// necessarily registered as an imported module in the request-local
    /// endpoint registry.
    fn definition_module(&self, _definition: &K) -> Option<M> {
        None
    }

    fn anonymous_definition_module(
        &self,
        _identity: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<M> {
        None
    }

    fn free_function(&self, current: &K, name: &str) -> Option<K>;
    fn value_const(&self, current: &K, name: &str) -> Option<K>;
    fn nominal(&self, current: &K, name: &str) -> Option<(K, crate::StableDefinitionKind)>;
    fn named_member(&self, current: &K, owner: &str, name: &str) -> Option<(K, bool)>;
    fn root_module_binding(
        &self,
        current: &K,
        name: &str,
    ) -> Option<DurableBodyModuleBinding<K, M>>;
    fn module_binding(&self, module: &M, name: &str) -> Option<DurableBodyModuleBinding<K, M>>;
    fn qualified_free_function(&self, module: &M, name: &str) -> Option<K>;
    fn qualified_value_const(&self, module: &M, name: &str) -> Option<K>;
    fn qualified_nominal(&self, module: &M, name: &str)
    -> Option<(K, crate::StableDefinitionKind)>;
    fn module_path(&self, module: &M) -> String;
    fn definition_source(&self, _definition: &K) -> Option<DurableBodySourceLocator> {
        None
    }
    fn module_source(&self, _module: &M) -> Option<DurableBodySourceLocator> {
        None
    }
    fn source_path(&self, _file: FileId) -> Option<Arc<str>> {
        None
    }
    /// The visibility domain of a file, derived from its source path.
    ///
    /// `None` means the source has no path for the file at all, which callers
    /// distinguish from a path that yields no domain. Implementors backed by a
    /// path table should override this to memoize per file (RUE-1840): the
    /// default derivation is a path parse plus an `Arc<str>` allocation, and
    /// the same few files are asked for repeatedly.
    fn visibility_domain(&self, file: FileId) -> Option<crate::SemanticVisibilityDomain> {
        self.source_path(file)
            .map(|path| crate::SemanticVisibilityDomain::from_file_path(Some(&path)))
    }
    fn out_of_scope_integer_const_paths(&self, _current: &K, _name: &str) -> Vec<Arc<str>> {
        Vec::new()
    }
    fn foreign_function_module(&self, _current: &K, _function: &K) -> Option<M> {
        None
    }
    fn foreign_definition_module(&self, current: &K, definition: &K) -> Option<M> {
        self.foreign_function_module(current, definition)
    }
    fn definition_kind(&self, _definition: &K) -> Option<crate::StableDefinitionKind> {
        None
    }
    /// Shared source owner name for a durable definition.
    fn definition_owner_name(&self, _definition: &K) -> Option<Arc<str>> {
        None
    }
    fn canonical_import(&self, _current: &K, _specifier: &str) -> Option<M> {
        None
    }
    /// Whether body analysis withholds the inline-`@import` constructor-head
    /// fact (RUE-2439) from the comptime engine, so inference types such a
    /// head `<error>` as it did before that fix while AIR emission still
    /// reduces it to its nominal.
    ///
    /// A test seam, not a language or driver option: it is the one way to
    /// reach the analyzed-operand backstop of RUE-2438 now that inference
    /// rejects every known probe first (RUE-2474). Every production source
    /// keeps this default, and the compiler's source answers `true` only from
    /// its own `#[cfg(test)]` code, so no CLI or release build can turn it on.
    fn withholds_inline_import_head_fact(&self) -> bool {
        false
    }
    fn trusted_try_producer(
        &self,
        _identity: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<DurableTryProducer> {
        None
    }
    fn language_item_nominal(&self, _current: &K, _lang_item: crate::LangItem) -> Option<K> {
        None
    }
    /// Shared source name for a durable definition.
    fn definition_name(&self, _definition: &K) -> Option<Arc<str>> {
        None
    }
    fn reduce_comptime_call(
        &self,
        _definition: &K,
        _type_arguments: &[(Arc<str>, crate::SemanticImportType<K, M>)],
        _value_arguments: &[(Arc<str>, crate::SemanticImportConstValue<K, M>)],
    ) -> DurableComptimeCallOutcome<K, M> {
        DurableComptimeCallOutcome::NotReduced
    }
    /// [`Self::reduce_comptime_call`] for a call whose arguments name
    /// anonymous nominals the calling runtime body is still producing (`let
    /// I = struct { .. }; W(I)`, RUE-2590). Such a body publishes its
    /// nominals only when its analysis finishes, so the call cannot ask their
    /// producer for them; `loan` lends the facts of the finished ones, as
    /// the body would export them, with the tokens they name, and names the
    /// ones still being declared (RUE-2607), which have no facts yet, so the
    /// call takes them by identity alone.
    fn reduce_comptime_call_with_local_nominals(
        &self,
        _definition: &K,
        _type_arguments: &[(Arc<str>, crate::SemanticImportType<K, M>)],
        _value_arguments: &[(Arc<str>, crate::SemanticImportConstValue<K, M>)],
        _loan: DurableLocalNominalLoan<'_, K, M>,
        _definitions: &[(SemanticDefinitionToken, K)],
        _modules: &[(SemanticModuleToken, M)],
    ) -> DurableComptimeCallOutcome<K, M> {
        DurableComptimeCallOutcome::NotReduced
    }
}

impl<P, S, K, M> super::semantic_body_export::SemanticBodyExportHost
    for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn export_body_type(
        &self,
        ty: Type,
    ) -> Result<
        crate::SemanticImportType<SemanticDefinitionToken, SemanticModuleToken>,
        crate::SemanticBodyExportFailure,
    > {
        use crate::SemanticImportType as T;
        Ok(match ty.kind() {
            TypeKind::I8 => T::I8,
            TypeKind::I16 => T::I16,
            TypeKind::I32 => T::I32,
            TypeKind::I64 => T::I64,
            TypeKind::U8 => T::U8,
            TypeKind::U16 => T::U16,
            TypeKind::U32 => T::U32,
            TypeKind::U64 => T::U64,
            TypeKind::Bool => T::Bool,
            TypeKind::Unit => T::Unit,
            TypeKind::Never => T::Never,
            TypeKind::ComptimeType => T::ComptimeType,
            TypeKind::F32 => T::F32,
            TypeKind::F64 => T::F64,
            TypeKind::ComptimeFloat => T::ComptimeFloat,
            TypeKind::Array(id) => {
                let (element, len) = self.type_pool.array_def(id);
                T::Array {
                    element: Arc::new(self.export_body_type(element)?),
                    len,
                }
            }
            TypeKind::PtrConst(id) => T::PtrConst(Arc::new(
                self.export_body_type(self.type_pool.ptr_const_def(id))?,
            )),
            TypeKind::PtrMut(id) => T::PtrMut(Arc::new(
                self.export_body_type(self.type_pool.ptr_mut_def(id))?,
            )),
            TypeKind::Function(id) => {
                let def = self.type_pool.function_def(id);
                T::Function {
                    params: def
                        .params
                        .iter()
                        .map(|param| Ok((param.mode, self.export_body_type(param.ty)?)))
                        .collect::<Result<Vec<_>, _>>()?
                        .into(),
                    result: Arc::new(self.export_body_type(def.result)?),
                }
            }
            TypeKind::Struct(id) => {
                let def = self.type_pool.struct_def(id);
                if let Some(identity) = self.issued_anonymous_identity_for_type(ty) {
                    T::AnonymousNominal(identity)
                } else if let Some((name, kind)) = self.builtin_nominal_identity(ty) {
                    self.record_exported_slice_view(id, &name);
                    T::BuiltinNominal { name, kind }
                } else {
                    let (token, _) = self.ensure_named_nominal_identity(ty, &def.name)?;
                    T::Nominal(token)
                }
            }
            TypeKind::Enum(id) => {
                let def = self.type_pool.enum_def(id);
                if let Some(identity) = self.issued_anonymous_identity_for_type(ty) {
                    T::AnonymousNominal(identity)
                } else if let Some((name, kind)) = self.builtin_nominal_identity(ty) {
                    T::BuiltinNominal { name, kind }
                } else {
                    let (token, _) = self.ensure_named_nominal_identity(ty, &def.name)?;
                    T::Nominal(token)
                }
            }
            TypeKind::Module(id) => {
                let (token, _) = self
                    .module_tokens
                    .borrow()
                    .get(&id)
                    .cloned()
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                T::Module(token)
            }
            TypeKind::Error => {
                return Err(crate::SemanticBodyExportFailure::MissingStableIdentity);
            }
        })
    }
    fn body_struct_identity(
        &self,
        id: StructId,
    ) -> Result<
        crate::NominalInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
        crate::SemanticBodyExportFailure,
    > {
        let ty = Type::new_struct(id);
        if let Some(identity) = self.issued_anonymous_identity_for_type(ty) {
            return Ok(crate::NominalInstanceKey::Anonymous(Node::new(identity)));
        }
        let def = self.type_pool.struct_def(id);
        if def.is_builtin || &*def.name == "str" {
            return Ok(crate::NominalInstanceKey::Builtin {
                kind: crate::AnonymousNominalKind::Struct,
                name: def.name.clone(),
            });
        }
        let (token, _) = self.ensure_named_nominal_identity(ty, &def.name)?;
        Ok(crate::NominalInstanceKey::Named(token))
    }
    fn body_enum_identity(
        &self,
        id: EnumId,
    ) -> Result<
        crate::NominalInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
        crate::SemanticBodyExportFailure,
    > {
        let ty = Type::new_enum(id);
        let def = self.type_pool.enum_def(id);
        if self.is_builtin_enum_id(id) {
            return Ok(crate::NominalInstanceKey::Builtin {
                kind: crate::AnonymousNominalKind::Enum,
                name: def.name.clone(),
            });
        }
        if let Some(identity) = self.issued_anonymous_identity_for_type(ty) {
            return Ok(crate::NominalInstanceKey::Anonymous(Node::new(identity)));
        }
        let (token, _) = self.ensure_named_nominal_identity(ty, &def.name)?;
        Ok(crate::NominalInstanceKey::Named(token))
    }
    fn body_function_identity(
        &self,
        symbol: Spur,
    ) -> Result<
        FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
        crate::SemanticBodyExportFailure,
    > {
        if symbol == self.function_symbol
            && let Some(identity) = &self.current_anonymous_identity
        {
            return Ok(identity.clone());
        }
        if let Some(identity) = self.specialized_function_identities.borrow().get(&symbol) {
            return Ok(identity.clone());
        }
        if let Some(identity) = self.anonymous_function_identities.borrow().get(&symbol) {
            return Ok(identity.clone());
        }
        Ok(FunctionInstanceKey::Definition(
            self.function_identity(symbol)?,
        ))
    }

    fn resolve_publication_symbol(&self, symbol: &Spur) -> &str {
        self.interner.resolve(symbol)
    }

    fn body_struct_symbol(&self, id: StructId) -> String {
        self.type_pool.struct_symbol_name(id)
    }

    fn exported_slice_views(
        &self,
    ) -> Vec<crate::SemanticImportType<SemanticDefinitionToken, SemanticModuleToken>> {
        self.exported_slice_views
            .borrow()
            .values()
            .cloned()
            .collect()
    }
}

#[derive(Clone, Copy)]
enum ImportNominalRegistration {
    InProgress,
    Complete,
}

#[derive(Clone)]
struct ProviderCallableTypeSyntax {
    arena: rue_rir::RirTypeSyntaxArena<Spur>,
    parameters: Arc<[RirTypeSyntaxRef]>,
    result: RirTypeSyntaxRef,
}

struct ProviderBodyHost<'a, P, S, K, M> {
    provider: &'a P,
    endpoint: ProviderEndpointFacts<'a, P, S, K, M>,
    calls: ProviderCallFacts<'a, P, S, K, M>,
    aggregate: ProviderAggregateFacts<K, M, S>,
    state: ProviderBodyAnalysisState<K, M, S>,
    rir: super::BodyRirView<'a>,
    interner: Arc<ThreadedRodeo>,
    type_pool: Rc<TypeInternPool>,
    known: KnownSymbols,
    target: Target,
    preview: PreviewFeatures,
    owner: crate::BodyOwnerToken,
    function_symbol: Spur,
    owner_source_symbol: Spur,
    owner_kind: crate::StableDefinitionKind,
    owner_file: FileId,
    owner_name: Option<Arc<str>>,
    /// Exact declaration selected inside a producer candidate for an
    /// anonymous-member transaction. Named bodies continue to resolve through
    /// the request-local declaration index; anonymous members have no named
    /// source owner and therefore carry their already-validated `InstRef`
    /// directly.
    current_declaration_override: Option<InstRef>,
    source: S,
    key: K,
    // Request-local exact-lookup registries. Their iteration order is never a
    // semantic input, so independently keyed fast maps avoid paying the
    // standard hasher's collision-resistance cost on compiler-owned keys.
    function_infos: RefCell<AHashMap<Spur, FunctionCallInfo>>,
    function_tokens: RefCell<AHashMap<Spur, (SemanticDefinitionToken, K)>>,
    anonymous_definition_tokens: RefCell<AHashMap<K, SemanticDefinitionToken>>,
    function_alias_keys: RefCell<AHashMap<Spur, K>>,
    specialized_function_identities:
        RefCell<AHashMap<Spur, FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>>,
    observed_comptime_producers:
        RefCell<AHashSet<FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>>,
    /// The slice views this body's export named by builtin name, keyed by
    /// that name, each with its element (see `SemanticBody::slice_views`).
    exported_slice_views: RefCell<
        std::collections::BTreeMap<
            Arc<str>,
            crate::SemanticImportType<SemanticDefinitionToken, SemanticModuleToken>,
        >,
    >,
    anonymous_function_identities:
        RefCell<AHashMap<Spur, FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>>,
    durable_comptime_type_flags: RefCell<AHashMap<ParamRange, Vec<bool>>>,
    durable_callable_type_syntax: RefCell<AHashMap<ParamRange, ProviderCallableTypeSyntax>>,
    durable_signature_files: RefCell<AHashMap<ParamRange, FileId>>,
    /// Callables whose signature applied an interface bound to one of their
    /// own type parameters; each call re-resolves their type syntax under its
    /// type arguments so the bound is checked there (spec 6.8:15).
    durable_generic_bound_signatures: RefCell<AHashSet<ParamRange>>,
    named_method_infos: RefCell<AHashMap<(StructId, Spur), MethodCallInfo>>,
    const_infos: RefCell<AHashMap<(FileId, Spur), ConstInfo>>,
    /// The conformance assertions visible from this body per subject type
    /// (spec 6.8:15): header assertions from the subject's durable nominal
    /// and freestanding assertions from the durable source, resolved once
    /// per body.
    conformance_assertions: RefCell<AHashMap<Type, Vec<ConformanceAssertion>>>,
    // Requirement signatures can themselves apply bounded constructors. This
    // request-local set rejects recursive proofs without assuming conformance.
    active_constructor_bound_checks: AHashSet<(Spur, usize, Type)>,
    observed_named_definitions: RefCell<AHashSet<K>>,
    /// Request-local state for recursive named-import identity closures. The
    /// in-progress state breaks type cycles; the complete state skips repeated
    /// registrations only after every nested field succeeded. A failed outer
    /// walk clears the request-local cache, so no partial cycle member survives.
    /// Compact endpoint tokens avoid retaining a second copy of each durable key.
    import_nominal_registrations:
        RefCell<AHashMap<SemanticDefinitionToken, ImportNominalRegistration>>,
    provider_body_work: ProviderBodyWorkCounters,
    nominal_tokens: RefCell<AHashMap<Type, (SemanticDefinitionToken, K)>>,
    modules_by_file: RefCell<AHashMap<FileId, M>>,
    module_tokens: RefCell<AHashMap<ModuleId, (SemanticModuleToken, M)>>,
    module_tokens_by_target: RefCell<AHashMap<M, SemanticModuleToken>>,
    next_module_file: Cell<u32>,
    generated_structs: AHashMap<Spur, StructId>,
    generated_enums: AHashMap<Spur, EnumId>,
    anonymous_methods: RefCell<AHashMap<(StructId, Spur), MethodCallInfo>>,
    /// Anonymous method endpoints whose complete durable signature set has
    /// already been installed in this body request. Provider type resolution
    /// handles recursive nominal shells inside the type pool and does not call
    /// back into endpoint installation, so only successful walks are cached.
    anonymous_method_registrations: RefCell<AHashSet<Type>>,
    anonymous_struct_ids: AHashSet<StructId>,
    anonymous_enum_ids: AHashSet<EnumId>,
    anon_struct_identities: AHashMap<super::anon_structs::IssuedAnonymousNominalKey, StructId>,
    anon_enum_identities: AHashMap<super::anon_structs::IssuedAnonymousNominalKey, EnumId>,
    /// Struct ids declared for anonymous nominals still resolving their own
    /// shape, so a `Self`-mentioning field can name the struct it belongs to
    /// (spec 6.4:18, RUE-2223).
    anon_struct_declarations: AHashMap<super::anon_structs::IssuedAnonymousNominalKey, StructId>,
    anonymous_digest_owners: AHashMap<u128, super::anon_structs::IssuedAnonymousNominalKey>,
    canonical_anonymous_types:
        ahash::AHashMap<Type, super::anon_structs::IssuedAnonymousNominalKey>,
    consulted_anonymous_types:
        RefCell<ahash::AHashMap<Type, super::anon_structs::IssuedAnonymousNominalKey>>,
    durable_anonymous_types: AHashMap<Type, crate::AnonymousNominalKey<K, M>>,
    anon_struct_method_sigs: AHashMap<StructId, Vec<super::AnonMethodSig>>,
    anon_struct_captured_values: AHashMap<StructId, AHashMap<Spur, ConstValue>>,
    anon_struct_type_subst: AHashMap<StructId, AHashMap<Spur, Type>>,
    anon_transfer_metadata: AHashMap<StructId, (bool, Option<Arc<str>>)>,
    /// The `let` name each anonymous literal this body evaluated is bound
    /// to, keyed by canonical-producer identity. Presentation only
    /// (RUE-2589); exported beside the produced nominal's shape.
    anon_bindings:
        AHashMap<super::anon_structs::IssuedAnonymousNominalKey, (Arc<str>, Option<u32>)>,
    /// Anonymous types whose structural display is being rendered, so a
    /// field that names the type itself renders as `Self`.
    structural_display_stack: RefCell<Vec<Type>>,
    active_anonymous_producer: Option<super::anon_structs::IssuedStableProducerId>,
    body_work: BodyAnalysisWork,
    expression_breakdown: Option<ExpressionAnalysisBreakdown>,
    recover_body_errors: bool,
    recovered_errors: Vec<CompileError>,
    deferred_requirements: Vec<super::DeferredRequirement>,
    ctor_displays: AHashMap<Type, String>,
    current_anonymous_identity:
        Option<FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>>,
    /// The synthesized inherent members of every skolem prepared for this
    /// body (spec 6.8:20), keyed by member name. Present, possibly empty,
    /// for each prepared skolem; the named-method lookup answers a skolem
    /// from here and never from the interface shells' own candidates.
    skolem_members: RefCell<AHashMap<StructId, AHashMap<Spur, MethodCallInfo>>>,
}

impl<'a, P, S, K, M> ProviderBodyHost<'a, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    /// Builtin enum spelling is reserved, but spelling alone is not provenance:
    /// a source declaration may use the same identifier in a body-local pool.
    /// Export only the enum identity seeded by the builtin endpoint.
    fn is_builtin_enum_id(&self, id: EnumId) -> bool {
        let Some(symbol) = self.intern_name(self.type_pool.enum_def(id).name.as_ref()) else {
            return false;
        };
        self.endpoint.endpoint_builtin_enum(symbol) == Some(id)
    }

    fn intern_name(&self, name: impl AsRef<str>) -> Option<Spur> {
        self.state.symbol_space().try_intern(name).ok()
    }

    fn intern_name_at(&self, name: impl AsRef<str>, span: Span) -> CompileResult<Spur> {
        self.state.symbol_space().try_intern(name).map_err(|kind| {
            CompileError::new(
                rue_error::interner_error_kind(kind, "provider-generated symbol interning failed"),
                span,
            )
        })
    }

    fn issued_anonymous_identity_for_type(
        &self,
        ty: Type,
    ) -> Option<super::anon_structs::IssuedAnonymousNominalKey> {
        if let Some(identity) = self
            .canonical_anonymous_types
            .get(&ty)
            .cloned()
            .or_else(|| self.consulted_anonymous_types.borrow().get(&ty).cloned())
        {
            return Some(identity);
        }
        let durable = self.endpoint.durable_anonymous_identity(ty)?;
        let issued = self.register_and_issue_anonymous_identity(&durable)?;
        self.endpoint
            .register_anonymous_nominal(issued.clone(), durable);
        self.consulted_anonymous_types
            .borrow_mut()
            .insert(ty, issued.clone());
        Some(issued)
    }

    fn new(
        provider: &'a P,
        source: S,
        bundle: &'a BodyRirBundle,
        key: K,
        file: FileId,
        name: &str,
        owner_kind: crate::StableDefinitionKind,
        owner_name: Option<&str>,
        target: Target,
        preview: PreviewFeatures,
        well_known: &ProviderWellKnownOptionFacts<K, M>,
    ) -> Result<Option<Self>, super::body_identity::IdentityMintError> {
        let state = bundle.try_provider_body_state(source.clone())?;
        let rir = bundle.view();
        let endpoint = ProviderEndpointFacts::with_state(provider, &state, rir.clone());
        let calls = ProviderCallFacts::with_state(provider, &state, rir.clone());
        let mut aggregate = ProviderAggregateFacts::with_state(&state);
        if let Some(locator) = source.definition_source(&key) {
            if locator.file_id != file {
                return Ok(None);
            }
            aggregate.register_file_path(file, &locator.physical_path);
        }
        let function_token = endpoint
            .register_body_owner(key.clone(), file, name, owner_kind, owner_name)
            .ok_or(super::body_identity::IdentityMintError::Interner(
                state
                    .symbol_space()
                    .interner_failure()
                    .unwrap_or(lasso::LassoErrorKind::FailedAllocation),
            ))?;
        let function_symbol = state
            .symbol_space()
            .try_intern(name)
            .map_err(super::body_identity::IdentityMintError::Interner)?;
        let interner = state.interner();
        let type_pool = state.type_pool();
        let known = KnownSymbols::new_in_space(state.symbol_space())
            .map_err(super::body_identity::IdentityMintError::Interner)?;
        if endpoint
            .install_well_known_option_types(&well_known.nominals, &well_known.option_by_payload)
            .is_none()
        {
            return Ok(None);
        }
        if endpoint.finalize_containment_metadata().is_none() {
            return Ok(None);
        }
        let mut host = Self {
            provider,
            endpoint,
            calls,
            aggregate,
            state,
            rir,
            interner,
            type_pool,
            known,
            target,
            preview,
            owner: crate::BodyOwnerToken::new(function_token.issuer(), function_token.slot()),
            function_symbol,
            owner_source_symbol: function_symbol,
            owner_kind,
            owner_file: file,
            owner_name: owner_name.map(Arc::from),
            current_declaration_override: None,
            source,
            key: key.clone(),
            function_infos: RefCell::new(AHashMap::new()),
            function_tokens: RefCell::new(AHashMap::from([(
                function_symbol,
                (function_token, key),
            )])),
            anonymous_definition_tokens: RefCell::new(AHashMap::new()),
            function_alias_keys: RefCell::new(AHashMap::new()),
            specialized_function_identities: RefCell::new(AHashMap::new()),
            observed_comptime_producers: RefCell::new(AHashSet::new()),
            exported_slice_views: RefCell::new(std::collections::BTreeMap::new()),
            anonymous_function_identities: RefCell::new(AHashMap::new()),
            durable_comptime_type_flags: RefCell::new(AHashMap::new()),
            durable_callable_type_syntax: RefCell::new(AHashMap::new()),
            durable_signature_files: RefCell::new(AHashMap::new()),
            durable_generic_bound_signatures: RefCell::new(AHashSet::new()),
            named_method_infos: RefCell::new(AHashMap::new()),
            const_infos: RefCell::new(AHashMap::new()),
            conformance_assertions: RefCell::new(AHashMap::new()),
            active_constructor_bound_checks: AHashSet::new(),
            observed_named_definitions: RefCell::new(AHashSet::new()),
            import_nominal_registrations: RefCell::new(AHashMap::new()),
            provider_body_work: ProviderBodyWorkCounters::default(),
            nominal_tokens: RefCell::new(AHashMap::new()),
            modules_by_file: RefCell::new(AHashMap::new()),
            module_tokens: RefCell::new(AHashMap::new()),
            module_tokens_by_target: RefCell::new(AHashMap::new()),
            next_module_file: Cell::new(u32::MAX),
            generated_structs: AHashMap::new(),
            generated_enums: AHashMap::new(),
            anonymous_methods: RefCell::new(AHashMap::new()),
            anonymous_method_registrations: RefCell::new(AHashSet::new()),
            anonymous_struct_ids: AHashSet::new(),
            anonymous_enum_ids: AHashSet::new(),
            anon_struct_identities: AHashMap::new(),
            anon_struct_declarations: AHashMap::new(),
            anon_enum_identities: AHashMap::new(),
            anonymous_digest_owners: AHashMap::new(),
            canonical_anonymous_types: AHashMap::new(),
            consulted_anonymous_types: RefCell::new(AHashMap::new()),
            durable_anonymous_types: AHashMap::new(),
            anon_struct_method_sigs: AHashMap::new(),
            anon_struct_captured_values: AHashMap::new(),
            anon_struct_type_subst: AHashMap::new(),
            anon_transfer_metadata: AHashMap::new(),
            anon_bindings: AHashMap::new(),
            structural_display_stack: RefCell::new(Vec::new()),
            active_anonymous_producer: None,
            body_work: BodyAnalysisWork::default(),
            expression_breakdown: None,
            recover_body_errors: false,
            recovered_errors: Vec::new(),
            deferred_requirements: Vec::new(),
            ctor_displays: AHashMap::new(),
            current_anonymous_identity: None,
            skolem_members: RefCell::new(AHashMap::new()),
        };
        for identity in &well_known.nominals {
            if host
                .install_canonical_anonymous_identity(identity)
                .is_none()
            {
                return Ok(None);
            }
        }
        Ok(Some(host))
    }

    fn push_durable_type_syntax(
        &self,
        builder: &mut RirTypeSyntaxBuilder<Spur>,
        ty: &crate::SemanticImportType<K, M>,
        parameters: &[crate::DurableSignatureParameter<K, M>],
    ) -> Option<RirTypeSyntaxRef> {
        use crate::SemanticImportType as T;
        let named = |builder: &mut RirTypeSyntaxBuilder<Spur>, name: &str| {
            builder.push_named_type(self.intern_name(name)?).ok()
        };
        match ty {
            T::I8 => named(builder, "i8"),
            T::I16 => named(builder, "i16"),
            T::I32 => named(builder, "i32"),
            T::I64 => named(builder, "i64"),
            T::U8 => named(builder, "u8"),
            T::U16 => named(builder, "u16"),
            T::U32 => named(builder, "u32"),
            T::U64 => named(builder, "u64"),
            T::Bool => named(builder, "bool"),
            T::Unit => builder.push_unit_type().ok(),
            T::Never => builder.push_never_type().ok(),
            T::ComptimeType => named(builder, "type"),
            T::F32 => named(builder, "f32"),
            T::F64 => named(builder, "f64"),
            T::ComptimeFloat => named(builder, "comptime_float"),
            T::BuiltinNominal { name, .. } => named(builder, name),
            T::Nominal(definition) => named(builder, &self.source.definition_name(definition)?),
            T::AnonymousNominal(_) => {
                let resolved = self
                    .state
                    .identity_context()
                    .pool_mut()?
                    .resolve_provider_type(ty)
                    .ok()?;
                named(
                    builder,
                    &resolved.safe_name_with_pool(Some(&self.type_pool)),
                )
            }
            T::Array { element, len } => {
                let element = self.push_durable_type_syntax(builder, element, parameters)?;
                let length = builder.push_integer(i128::from(*len)).ok()?;
                builder.push_array_type(element, length).ok()
            }
            T::PtrConst(pointee) => {
                let pointee = self.push_durable_type_syntax(builder, pointee, parameters)?;
                builder.push_pointer_const_type(pointee).ok()
            }
            T::PtrMut(pointee) => {
                let pointee = self.push_durable_type_syntax(builder, pointee, parameters)?;
                builder.push_pointer_mut_type(pointee).ok()
            }
            T::Function { params, result } => {
                let mut pushed = Vec::with_capacity(params.len());
                for (mode, ty) in params.iter() {
                    let ty = self.push_durable_type_syntax(builder, ty, parameters)?;
                    pushed.push((mode.stable_word(), ty));
                }
                let result = self.push_durable_type_syntax(builder, result, parameters)?;
                builder.push_function_type(pushed, result).ok()
            }
            T::Slice { element, .. } => {
                let element = self.push_durable_type_syntax(builder, element, parameters)?;
                builder.push_slice_type(element).ok()
            }
            T::Module(module) => {
                let path = self.source.module_path(module);
                named(builder, &path)
            }
            T::GenericParameter(index) => {
                named(builder, parameters.get(*index as usize)?.name.as_ref())
            }
        }
    }

    fn build_durable_callable_type_syntax(
        &self,
        function: &crate::DurableFunction<K, M>,
    ) -> Option<ProviderCallableTypeSyntax> {
        let mut builder = RirTypeSyntaxBuilder::default();
        let parameters = function
            .parameters
            .iter()
            .map(|parameter| {
                self.push_durable_type_syntax(&mut builder, &parameter.ty, &function.parameters)
            })
            .collect::<Option<Arc<[_]>>>()?;
        let result =
            self.push_durable_type_syntax(&mut builder, &function.result, &function.parameters)?;
        Some(ProviderCallableTypeSyntax {
            arena: builder.finish(),
            parameters,
            result,
        })
    }

    fn remap_callable_type_syntax(
        &self,
        syntax: &crate::DurableCallableTypeSyntax,
    ) -> Option<ProviderCallableTypeSyntax> {
        let mut builder = RirTypeSyntaxBuilder::default();
        for symbol in syntax.syntax.symbols().iter() {
            self.intern_name(symbol.as_ref())?;
        }
        let mapped = builder
            .append_remapped(
                &syntax.syntax,
                |symbol| {
                    self.intern_name(symbol.as_ref())
                        .expect("type-syntax symbols were admitted before remapping")
                },
                || Ok::<_, std::convert::Infallible>(()),
            )
            .ok()?;
        let map = |reference: RirTypeSyntaxRef| mapped.get(reference.index()).copied();
        let parameters = syntax
            .parameters
            .iter()
            .copied()
            .map(map)
            .collect::<Option<Arc<[_]>>>()?;
        let result = map(syntax.result)?;
        Some(ProviderCallableTypeSyntax {
            arena: builder.finish(),
            parameters,
            result,
        })
    }

    fn callable_returns_type(
        &self,
        function: &crate::DurableFunction<K, M>,
        exact_type_syntax: Option<&crate::DurableCallableTypeSyntax>,
    ) -> bool {
        exact_type_syntax.map_or_else(
            || matches!(function.result, crate::SemanticImportType::ComptimeType),
            |syntax| {
                let Some(rue_rir::RirTypeSyntaxNode::Named(symbol)) =
                    syntax.syntax.node(syntax.result)
                else {
                    return false;
                };
                syntax
                    .syntax
                    .symbol(*symbol)
                    .is_some_and(|symbol| symbol.as_ref() == "type")
            },
        )
    }

    fn install_durable_callable_metadata(
        &self,
        info: FunctionCallInfo,
        function: &crate::DurableFunction<K, M>,
        retain_rir_type_syntax: bool,
        exact_type_syntax: Option<&crate::DurableCallableTypeSyntax>,
        signature_file: FileId,
    ) {
        self.durable_comptime_type_flags.borrow_mut().insert(
            info.params,
            function
                .parameters
                .iter()
                .map(|parameter| parameter.is_type_parameter())
                .collect(),
        );
        if !retain_rir_type_syntax {
            self.durable_signature_files
                .borrow_mut()
                .insert(info.params, signature_file);
            let requires_deferred_syntax = |ty: &crate::SemanticImportType<K, M>| {
                // The semantic nucleus uses `ComptimeType` as the placeholder
                // for both type-parameter and value-parameter dependent
                // annotations (for example `[i32; N]`). Preserve exact syntax
                // for either form so specialization can substitute the
                // declaration instead of treating the placeholder as a type.
                matches!(ty, crate::SemanticImportType::ComptimeType)
                    || super::body_identity::semantic_import_type_mentions_generic_parameter(ty)
            };
            let has_deferred_type = function
                .parameters
                .iter()
                .any(|parameter| requires_deferred_syntax(&parameter.ty))
                || requires_deferred_syntax(&function.result);
            if function.applies_generic_interface_bounds {
                self.durable_generic_bound_signatures
                    .borrow_mut()
                    .insert(info.params);
            }
            if has_deferred_type || function.applies_generic_interface_bounds {
                if let Some(syntax) = exact_type_syntax
                    .and_then(|syntax| self.remap_callable_type_syntax(syntax))
                    .or_else(|| self.build_durable_callable_type_syntax(function))
                {
                    self.durable_callable_type_syntax
                        .borrow_mut()
                        .insert(info.params, syntax);
                }
            }
        }
    }

    fn current_callable_locator(&self) -> Option<(InstRef, InstRef, Span)> {
        let declaration = if let Some(declaration) = self.current_declaration_override {
            declaration
        } else {
            let name = self.interner.resolve(&self.owner_source_symbol);
            match self.owner_kind {
                crate::StableDefinitionKind::Function => {
                    self.endpoint.first_free_function(name, self.owner_file)?
                }
                crate::StableDefinitionKind::Method
                | crate::StableDefinitionKind::AssociatedFunction => self
                    .endpoint
                    .named_method_declaration(self.owner_file, self.owner_name.as_deref()?, name)?,
                crate::StableDefinitionKind::Destructor => self
                    .endpoint
                    .destructor(self.owner_file, self.owner_name.as_deref()?)?,
                crate::StableDefinitionKind::Test => {
                    self.endpoint.first_test(name, self.owner_file)?
                }
                _ => return None,
            }
        };
        let instruction = self.rir.rir().get(declaration);
        let body = match instruction.data {
            InstData::FnDecl { body, .. } | InstData::DropFnDecl { body, .. } => body,
            _ => return None,
        };
        Some((body, declaration, instruction.span))
    }

    fn function_info_for_symbol(&self, symbol: Spur) -> Option<FunctionCallInfo> {
        if let Some(info) = self.function_infos.borrow().get(&symbol).copied() {
            return Some(info);
        }
        if symbol == self.function_symbol {
            // A test's body-owner facts come from the test index: it is absent
            // from the name-keyed free-function maps by construction, since a
            // test is never named by an expression (ADR-0083 §1).
            if self.owner_kind == crate::StableDefinitionKind::Test {
                return self
                    .endpoint
                    .endpoint_test_info(&self.key, self.owner_file, symbol)
                    .map(FunctionCallInfo::from_body);
            }
            return self
                .endpoint
                .endpoint_function_info(symbol)
                .map(FunctionCallInfo::from_body);
        }
        let (key, file, name) =
            if let Some(key) = self.function_alias_keys.borrow().get(&symbol).cloned() {
                let file = match self.source.foreign_function_module(&self.key, &key) {
                    Some(module) => self.register_module_target(module)?.1,
                    None => self.owner_file,
                };
                let name = self.source.definition_name(&key)?;
                (key, file, name)
            } else {
                let name = self.interner.resolve(&symbol);
                (
                    self.source.free_function(&self.key, name)?,
                    self.owner_file,
                    Arc::from(name),
                )
            };
        let function = DurableCallableSource::function(&self.source, &key)?;
        for parameter in function.parameters.iter() {
            if !super::body_identity::semantic_import_type_mentions_generic_parameter(&parameter.ty)
            {
                self.register_import_nominal_identities(&parameter.ty)
                    .ok()?;
            }
        }
        if !super::body_identity::semantic_import_type_mentions_generic_parameter(&function.result)
        {
            self.register_import_nominal_identities(&function.result)
                .ok()?;
        }
        let exact_type_syntax = function.type_syntax.as_ref();
        let returns_type = self.callable_returns_type(&function, exact_type_syntax);
        let info = self
            .state
            .identity_context()
            .pool_mut()?
            .resolve_function_call_from(&key, &function, returns_type, file)
            .ok()?;
        self.install_durable_callable_metadata(info, &function, false, exact_type_syntax, file);
        let token = self.endpoint.register_function(key.clone(), file, &name)?;
        self.function_infos.borrow_mut().insert(symbol, info);
        self.function_tokens
            .borrow_mut()
            .insert(symbol, (token, key));
        Some(info)
    }

    fn issue_consulted_anonymous_identity(
        &self,
        durable: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<super::anon_structs::IssuedAnonymousNominalKey> {
        issue_anonymous_identity(
            durable,
            &|definition| {
                self.anonymous_definition_tokens
                    .borrow()
                    .get(definition)
                    .copied()
                    .ok_or(())
            },
            &|module| {
                self.module_tokens_by_target
                    .borrow()
                    .get(module)
                    .copied()
                    .ok_or(())
            },
        )
    }

    fn register_and_issue_anonymous_identity(
        &self,
        durable: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<super::anon_structs::IssuedAnonymousNominalKey> {
        // Each relocation callback publishes its token before returning it. The
        // host owns those maps for the request lifetime, so successful
        // registration has no later issuance-failure boundary. This keeps
        // partial-failure order and registration-before-mint intact while
        // constructing only the issued key for a successful graph.
        issue_anonymous_identity(
            durable,
            &|definition| {
                if let Some(token) = self
                    .anonymous_definition_tokens
                    .borrow()
                    .get(definition)
                    .copied()
                {
                    return Ok::<SemanticDefinitionToken, ()>(token);
                }
                let name = self.source.definition_name(definition).ok_or(())?;
                let kind = self.source.definition_kind(definition).ok_or(())?;
                let file = match self.source.foreign_definition_module(&self.key, definition) {
                    Some(module) => self.register_module_target(module).ok_or(())?.1,
                    None => self.owner_file,
                };
                let token = match kind {
                    crate::StableDefinitionKind::Struct | crate::StableDefinitionKind::Enum => self
                        .endpoint
                        .register_named_nominal(definition.clone(), file.index(), &name, kind)
                        .ok_or(())?,
                    crate::StableDefinitionKind::Function => self
                        .endpoint
                        .register_function(definition.clone(), file, &name)
                        .ok_or(())?,
                    crate::StableDefinitionKind::ValueConst
                    | crate::StableDefinitionKind::ModuleBinding
                    | crate::StableDefinitionKind::Destructor
                    | crate::StableDefinitionKind::Method
                    | crate::StableDefinitionKind::AssociatedFunction
                    // A test declaration owns a body and names no owning type,
                    // so `definition_owner_name` is `None` for it (ADR-0083 §1).
                    | crate::StableDefinitionKind::Test => {
                        let owner = self.source.definition_owner_name(definition);
                        self.endpoint
                            .register_body_owner(
                                definition.clone(),
                                file,
                                &name,
                                kind,
                                owner.as_deref(),
                            )
                            .ok_or(())?
                    }
                };
                self.anonymous_definition_tokens
                    .borrow_mut()
                    .insert(definition.clone(), token);
                Ok::<SemanticDefinitionToken, ()>(token)
            },
            &|module| {
                self.register_module_target(module.clone()).ok_or(())?;
                self.module_tokens_by_target
                    .borrow()
                    .get(module)
                    .copied()
                    .ok_or(())
            },
        )
    }

    fn install_anon_transfer_metadata(
        &mut self,
        struct_id: StructId,
        identity: &crate::AnonymousNominalKey<K, M>,
    ) {
        if let Some(crate::DurableAnonymousShape::Struct {
            thread_bound,
            unchecked_transfer_reason,
            ..
        }) = self.source.anonymous_shape(identity)
        {
            self.anon_transfer_metadata
                .insert(struct_id, (thread_bound, unchecked_transfer_reason));
        }
    }

    fn install_canonical_anonymous_identity(
        &mut self,
        durable: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<Type> {
        let issued = self.register_and_issue_anonymous_identity(durable)?;
        self.endpoint
            .register_anonymous_nominal(issued.clone(), durable.clone());
        let ty = self.endpoint.mint_anonymous(durable)?;
        self.canonical_anonymous_types.insert(ty, issued.clone());
        self.durable_anonymous_types.insert(ty, durable.clone());
        match ty.kind() {
            TypeKind::Struct(id) => {
                self.anon_struct_identities.insert(issued.clone(), id);
                self.anonymous_struct_ids.insert(id);
                self.install_anon_transfer_metadata(id, durable);
            }
            TypeKind::Enum(id) => {
                self.anon_enum_identities.insert(issued.clone(), id);
                self.anonymous_enum_ids.insert(id);
            }
            _ => return None,
        }
        self.install_provider_anonymous_methods_with_issued(durable, ty, issued)?;
        Some(ty)
    }

    fn function_for_file_symbol(&self, file: FileId, source_symbol: Spur) -> Option<Spur> {
        if file == self.owner_file {
            self.function_info_for_symbol(source_symbol)?;
            return Some(source_symbol);
        }
        let module = self.modules_by_file.borrow().get(&file)?.clone();
        let name = self.interner.resolve(&source_symbol);
        let internal = self.intern_name(append_file_callable_name(
            self.source.module_path(&module),
            name,
        ))?;
        if self.function_infos.borrow().contains_key(&internal) {
            return Some(internal);
        }
        let key = self.source.qualified_free_function(&module, name)?;
        let function = DurableCallableSource::function(&self.source, &key)?;
        for parameter in function.parameters.iter() {
            if !super::body_identity::semantic_import_type_mentions_generic_parameter(&parameter.ty)
            {
                self.register_import_nominal_identities(&parameter.ty)
                    .ok()?;
            }
        }
        if !super::body_identity::semantic_import_type_mentions_generic_parameter(&function.result)
        {
            self.register_import_nominal_identities(&function.result)
                .ok()?;
        }
        let exact_type_syntax = function.type_syntax.as_ref();
        let returns_type = self.callable_returns_type(&function, exact_type_syntax);
        let info = self
            .state
            .identity_context()
            .pool_mut()?
            .resolve_function_call_from(&key, &function, returns_type, file)
            .ok()?;
        self.install_durable_callable_metadata(info, &function, false, exact_type_syntax, file);
        let token = self.endpoint.register_function(key.clone(), file, name)?;
        self.function_infos.borrow_mut().insert(internal, info);
        self.function_tokens
            .borrow_mut()
            .insert(internal, (token, key));
        Some(internal)
    }

    fn register_module_target(&self, target: M) -> Option<(ModuleId, FileId)> {
        if let Some((id, (_, _))) = self
            .module_tokens
            .borrow()
            .iter()
            .find(|(_, (_, module))| module == &target)
        {
            let id = *id;
            let file = self.calls.module_def(id)?.file_id;
            return Some((id, file));
        }
        let locator = self.source.module_source(&target);
        let file = locator.as_ref().map_or_else(
            || {
                let mut candidate = self.next_module_file.get();
                while candidate == self.owner_file.index()
                    || self
                        .modules_by_file
                        .borrow()
                        .contains_key(&FileId::new(candidate))
                {
                    candidate = candidate.checked_sub(1)?;
                }
                self.next_module_file.set(candidate.saturating_sub(1));
                Some(FileId::new(candidate))
            },
            |locator| Some(locator.file_id),
        )?;
        let physical_path = locator
            .map(|locator| locator.physical_path.to_string())
            .unwrap_or_else(|| self.source.module_path(&target));
        let logical_path = self.source.module_path(&target);
        let token = self.endpoint.register_module(
            target.clone(),
            file,
            &physical_path,
            &logical_path,
            &logical_path,
        )?;
        let id = self.calls.register_module(
            target.clone(),
            file,
            &physical_path,
            &logical_path,
            &logical_path,
        )?;
        self.aggregate.register_module(
            target.clone(),
            file,
            &physical_path,
            &logical_path,
            &logical_path,
        )?;
        self.modules_by_file
            .borrow_mut()
            .insert(file, target.clone());
        self.module_tokens_by_target
            .borrow_mut()
            .insert(target.clone(), token);
        self.module_tokens.borrow_mut().insert(id, (token, target));
        Some((id, file))
    }

    fn module_binding_for_symbol(&self, file: FileId, symbol: Spur) -> Option<ConstInfo> {
        let name = self.interner.resolve(&symbol);
        if let Some(info) = self.calls.module_binding(file, name) {
            return Some(info);
        }
        let binding = if file == self.owner_file {
            self.source.root_module_binding(&self.key, name)?
        } else {
            let module = self.modules_by_file.borrow().get(&file)?.clone();
            self.source.module_binding(&module, name)?
        };
        let (module, _) = self.register_module_target(binding.target)?;
        let ty = Type::new_module(module);
        let info = ConstInfo {
            is_pub: binding.is_public,
            ty,
            value: ConstValue::Type(ty),
            span: if file == self.owner_file {
                self.current_callable_locator()?.2
            } else {
                Span::point_in_file(file, 0)
            },
        };
        self.calls.register_module_binding(file, name, info.clone());
        self.aggregate
            .register_module_binding(file, name, info.clone());
        Some(info)
    }

    fn function_token_for_symbol(&self, symbol: Spur) -> Option<(SemanticDefinitionToken, K)> {
        if let Some(token) = self.function_tokens.borrow().get(&symbol).cloned() {
            return Some(token);
        }
        self.function_info_for_symbol(symbol)?;
        self.function_tokens.borrow().get(&symbol).cloned()
    }

    /// The callable symbol `Owner.method` / `Owner::method` for a member of
    /// `struct_id`, with the owner component rendered by
    /// [`Self::member_callable_owner`] — which is
    /// [`TypeInternPool::struct_symbol_name`], the same renderer call-site
    /// analysis uses. Every map keyed by a member callable symbol
    /// (`anonymous_function_identities`, `function_tokens`) must write and
    /// read through the one spelling in
    /// [`crate::live_symbols::member_callable_name`] (RUE-1236); a second
    /// renderer would reintroduce a join that only holds while two policies
    /// agree.
    fn member_callable_name(&self, struct_id: StructId, method: &str, has_self: bool) -> String {
        crate::live_symbols::member_callable_name(
            &self.member_callable_owner(struct_id),
            method,
            has_self,
        )
    }

    /// The owner component every member callable symbol of `struct_id` shares.
    ///
    /// A pool entry's name never changes after registration — completing a
    /// declared shell rewrites its fields, not its name, and anonymity
    /// registration precedes any member installation — so a caller spelling
    /// several members of one owner renders this once and reuses it instead of
    /// taking the pool's read lock and rebuilding the same string per member.
    fn member_callable_owner(&self, struct_id: StructId) -> String {
        self.type_pool.struct_symbol_name(struct_id)
    }

    fn member_callable_symbol(
        &self,
        struct_id: StructId,
        method: &str,
        has_self: bool,
    ) -> Option<Spur> {
        self.member_callable_symbol_for_owner(
            &self.member_callable_owner(struct_id),
            method,
            has_self,
        )
    }

    fn member_callable_symbol_for_owner(
        &self,
        owner: &str,
        method: &str,
        has_self: bool,
    ) -> Option<Spur> {
        self.try_member_callable_symbol_for_issued_owner(None, owner, None, method, has_self)
            .ok()
    }

    /// The handle for a member callable of an owner whose own spelling the
    /// shared space has already issued a handle for.
    ///
    /// Sharing the symbol space (ADR-0076) made the interner call a lookup
    /// rather than an insertion, but a lookup still needs the rendered text, so
    /// every body that mentions an owner re-rendered and re-hashed the same
    /// fifty-character member name. The join is a total function of the owner
    /// spelling, the member spelling, and the separator, so the generation's
    /// derived-spelling memo holds that association and only the first body to
    /// spell a member renders it.
    fn member_callable_symbol_for_issued_owner(
        &self,
        owner_symbol: Option<Spur>,
        owner: &str,
        method_symbol: Spur,
        method: &str,
        has_self: bool,
    ) -> Option<Spur> {
        self.try_member_callable_symbol_for_issued_owner(
            owner_symbol,
            owner,
            Some(method_symbol),
            method,
            has_self,
        )
        .ok()
    }

    /// The one memo policy for member callable handles.
    ///
    /// `owner_symbol` and `method_symbol` are the handles the shared space
    /// already issued for the two components; a caller missing either falls
    /// back to rendering the join and interning it. Both arms spell through
    /// [`crate::live_symbols::member_callable_name`], the one renderer
    /// (RUE-1236), so definition sites and call sites cannot disagree about a
    /// spelling the memo then keys.
    fn try_member_callable_symbol_for_issued_owner(
        &self,
        owner_symbol: Option<Spur>,
        owner: &str,
        method_symbol: Option<Spur>,
        method: &str,
        has_self: bool,
    ) -> Result<Spur, lasso::LassoErrorKind> {
        let render = || crate::live_symbols::member_callable_name(owner, method, has_self);
        match (owner_symbol, method_symbol) {
            (Some(owner_symbol), Some(method_symbol)) => self
                .state
                .symbol_space()
                .try_derived_symbol(owner_symbol, method_symbol, u8::from(has_self), render),
            _ => self.state.symbol_space().try_intern(render()),
        }
    }

    /// The handle the shared space already holds for an owner's own spelling,
    /// which is what keys its members' derived spellings.
    ///
    /// This is deliberately a lookup and never an insertion: the retention
    /// counters are read from the interner's length and byte count, so a
    /// spelling the unmemoized path never interned must not appear because the
    /// memo wanted a key. An owner that is not already interned simply takes
    /// the rendering path.
    fn member_callable_owner_symbol(&self, owner: &str) -> Option<Spur> {
        self.interner.get(owner)
    }

    fn named_method_info_for_symbol(
        &self,
        struct_id: StructId,
        symbol: Spur,
    ) -> Option<MethodCallInfo> {
        if let Some(info) = self
            .named_method_infos
            .borrow()
            .get(&(struct_id, symbol))
            .copied()
        {
            return Some(info);
        }
        // A skolem's members are its bound's requirements, already
        // instantiated and registered by `install_skolem_members`; it has no
        // declaration to consult (spec 6.8:20).
        if let Some(members) = self.skolem_members.borrow().get(&struct_id) {
            return members.get(&symbol).copied();
        }
        let owner_type = Type::new_struct(struct_id);
        let receiver_key = self
            .nominal_tokens
            .borrow()
            .get(&owner_type)
            .map(|(_, key)| key.clone())
            .or_else(|| self.endpoint.durable_named_identity(owner_type))?;
        let owner = self.source.definition_name(&receiver_key)?;
        let name = self.interner.resolve(&symbol);
        let (key, has_self) = self.source.named_member(&receiver_key, &owner, name)?;
        // Durable method signatures carry the exact accessor result mode.
        // Request-local RIR remains authoritative when the owner declaration
        // is present, preserving parity for bodies materialized from a slice.
        let mut info = self.calls.method_signature_info(&key)?;
        if let Some(method_ref) = self.named_method_declaration(struct_id, symbol)
            && let InstData::FnDecl {
                returns_borrow,
                returns_inout,
                ..
            } = &self.rir.rir().get(method_ref).data
        {
            info.returns_borrow = *returns_borrow;
            info.returns_inout = *returns_inout;
        }
        let full_symbol = self.member_callable_symbol(struct_id, name, has_self)?;
        let token = self.endpoint.register_body_owner(
            key.clone(),
            self.owner_file,
            name,
            if has_self {
                crate::StableDefinitionKind::Method
            } else {
                crate::StableDefinitionKind::AssociatedFunction
            },
            Some(&owner),
        )?;
        self.function_tokens
            .borrow_mut()
            .insert(full_symbol, (token, key));
        self.named_method_infos
            .borrow_mut()
            .insert((struct_id, symbol), info);
        Some(info)
    }

    /// The declaration index's key preimage for a named struct owner: the
    /// `(owner_file, owner_type_name)` half of the key
    /// `BodyRirIndex::named_method_declaration` takes.
    ///
    /// The index owns the fact "which `FnDecl` is `S.m`". Reaching that
    /// `FnDecl` is what recovers declaration-level facts the durable signature
    /// subset does not carry — like the `-> borrow T` accessor flag (ADR-0062)
    /// — from the request RIR, which holds the owning `StructDecl` (types are
    /// part of every consumer's inputs) even when the method's own body query
    /// is a different request.
    ///
    /// The RIR names structs by their source name, so the declaring file
    /// qualifies the key and same-named structs in sibling files cannot
    /// collide. The lookup goes through strings because a distinct semantic
    /// interner cannot be allowed to skew the Spurs.
    fn named_method_owner_key(&self, struct_id: StructId) -> Option<(FileId, Spur)> {
        let struct_def = self.type_pool.struct_def(struct_id);
        // A cross-file-unique pool name is `Source$escaped_file`; the RIR
        // declaration carries the bare source name ('$' cannot appear in a
        // source identifier).
        let source_name = struct_def
            .name
            .split('$')
            .next()
            .expect("split yields at least one segment");
        let owner_sym = self.rir.rir_interner().get(source_name)?;
        Some((struct_def.file_id, owner_sym))
    }

    /// The request RIR's `FnDecl` for the named method `S.m`, answered by the
    /// declaration index so the cost is one map probe regardless of RIR size.
    /// `None` when the owner or method name is not interned in the RIR or the
    /// index holds no such method, which is also the answer for anonymous and
    /// comptime-produced owners that have no `StructDecl`.
    fn named_method_declaration(&self, struct_id: StructId, method: Spur) -> Option<InstRef> {
        let (owner_file, owner_sym) = self.named_method_owner_key(struct_id)?;
        let method_sym = self
            .rir
            .rir_interner()
            .get(self.interner.resolve(&method))?;
        self.rir
            .rir_index()
            .named_method_declaration(owner_file, owner_sym, method_sym)
    }

    fn named_method_definition(&self, struct_id: StructId, symbol: Spur) -> Option<K> {
        if self
            .anonymous_methods
            .borrow()
            .contains_key(&(struct_id, symbol))
        {
            return None;
        }
        let info = self.named_method_info_for_symbol(struct_id, symbol)?;
        let full_symbol =
            self.member_callable_symbol(struct_id, self.interner.resolve(&symbol), info.has_self)?;
        self.function_tokens
            .borrow()
            .get(&full_symbol)
            .map(|(_, key)| key.clone())
    }

    fn method_info_for_symbol(&self, struct_id: StructId, name: Spur) -> Option<MethodCallInfo> {
        if let Some(info) = self
            .anonymous_methods
            .borrow()
            .get(&(struct_id, name))
            .copied()
        {
            return Some(self.recover_trusted_anonymous_accessor(struct_id, name, info));
        }
        if let Some(info) = self
            .endpoint
            .method_info(struct_id, name)
            .map(MethodCallInfo::from_body)
        {
            return Some(self.recover_trusted_anonymous_accessor(struct_id, name, info));
        }
        if let Some(info) = self.named_method_info_for_symbol(struct_id, name) {
            return Some(info);
        }
        let owner_type = Type::new_struct(struct_id);
        let identity = self
            .durable_anonymous_types
            .get(&owner_type)
            .cloned()
            .or_else(|| self.endpoint.durable_anonymous_identity(owner_type))?;
        let issued = self.register_and_issue_anonymous_identity(&identity)?;
        self.endpoint
            .register_anonymous_nominal(issued.clone(), identity.clone());
        self.register_provider_anonymous_method_endpoints_with_issued(
            &identity, owner_type, issued,
        )?;
        self.anonymous_methods
            .borrow()
            .get(&(struct_id, name))
            .copied()
            .map(|info| self.recover_trusted_anonymous_accessor(struct_id, name, info))
            .or_else(|| {
                self.endpoint
                    .method_info(struct_id, name)
                    .map(MethodCallInfo::from_body)
                    .map(|info| self.recover_trusted_anonymous_accessor(struct_id, name, info))
            })
    }

    fn recover_trusted_anonymous_accessor(
        &self,
        struct_id: StructId,
        name: Spur,
        mut info: MethodCallInfo,
    ) -> MethodCallInfo {
        if info.returns_borrow || info.returns_inout {
            return info;
        }
        let owner_type = Type::new_struct(struct_id);
        let durable = self
            .durable_anonymous_types
            .get(&owner_type)
            .cloned()
            .or_else(|| self.endpoint.durable_anonymous_identity(owner_type));
        if let Some(durable) = durable {
            let trusted = self
                .source
                .anonymous_definition_module(&durable)
                .is_some_and(|module| self.source.module_is_trusted_standard_library(&module));
            if trusted
                && let Some((returns_borrow, returns_inout)) = self
                    .source
                    .anonymous_method_return_modes(&durable, self.interner.resolve(&name))
            {
                info.returns_borrow = returns_borrow;
                info.returns_inout = returns_inout;
                return info;
            }
        }
        let Some(definition) = self.named_method_declaration(struct_id, name) else {
            return info;
        };
        let trusted = self.endpoint_file_is_trusted_standard_library(
            self.type_pool.struct_def(struct_id).file_id.index(),
        );
        if !trusted {
            return info;
        }
        if let InstData::FnDecl {
            returns_borrow,
            returns_inout,
            ..
        } = &self.rir.rir().get(definition).data
        {
            info.returns_borrow = *returns_borrow;
            info.returns_inout = *returns_inout;
        }
        info
    }

    fn const_info_for_symbol(&self, file: FileId, symbol: Spur) -> Option<ConstInfo> {
        if let Some(info) = self.const_infos.borrow().get(&(file, symbol)).cloned() {
            return Some(info);
        }
        let name = self.interner.resolve(&symbol);
        let key = if file == self.owner_file {
            self.source.value_const(&self.key, name)?
        } else {
            let module = self.modules_by_file.borrow().get(&file)?.clone();
            self.source.qualified_value_const(&module, name)?
        };
        self.observed_named_definitions
            .borrow_mut()
            .insert(key.clone());
        let constant = self.source.constant(&key)?;
        let function = match &constant.value {
            crate::SemanticImportConstValue::Function(function) => Some(function.clone()),
            _ => None,
        };
        let span = if file == self.owner_file {
            self.current_callable_locator()?.2
        } else {
            Span::point_in_file(file, 0)
        };
        self.register_import_nominal_identities(&constant.ty).ok()?;
        if let crate::SemanticImportConstValue::Type(ty) = &constant.value {
            self.register_import_nominal_identities(ty).ok()?;
        }
        let mut info = self
            .state
            .identity_context()
            .pool_mut()?
            .resolve_const(&key, super::body_identity::ConstIdentityHandle { span })
            .ok()?;
        if let (
            crate::SemanticImportConstValue::Type(crate::SemanticImportType::AnonymousNominal(
                identity,
            )),
            ConstValue::Type(resolved),
        ) = (&constant.value, info.value.clone())
        {
            self.register_provider_anonymous_method_endpoints(identity, resolved)?;
        }
        if let Some(function) = function {
            let source_symbol = info.value.as_function()?.spur();
            let alias_symbol =
                if let Some(module) = self.source.foreign_function_module(&self.key, &function) {
                    self.intern_name(format!(
                        "{}${}",
                        self.source.module_path(&module),
                        self.source.definition_name(&function)?
                    ))?
                } else {
                    source_symbol
                };
            info.value = ConstValue::Function(alias_symbol.into());
            self.function_alias_keys
                .borrow_mut()
                .insert(alias_symbol, function);
        }
        self.const_infos
            .borrow_mut()
            .insert((file, symbol), info.clone());
        Some(info)
    }

    /// The durable key of a registered named struct, for the interface facts
    /// that read its durable nominal (spec 6.8).
    fn durable_struct_key(&self, struct_id: StructId) -> Option<K> {
        self.durable_nominal_key(Type::new_struct(struct_id))
    }

    /// The durable key of any registered named nominal type -- a struct or an
    /// enum. Conformance is asserted about whole nominal subjects (spec
    /// 6.8:9, 6.8:10), so an enum subject must be keyed like a struct one.
    fn durable_nominal_key(&self, ty: Type) -> Option<K> {
        self.nominal_tokens
            .borrow()
            .get(&ty)
            .map(|(_, key)| key.clone())
            .or_else(|| self.endpoint.durable_named_identity(ty))
    }

    /// Register and resolve a durable type that a declaration fact names
    /// (an asserted interface, an associated type), on the same path an
    /// imported signature type takes.
    fn resolve_durable_type(&self, ty: &crate::SemanticImportType<K, M>) -> Option<Type> {
        self.register_import_nominal_identities(ty).ok()?;
        self.state
            .identity_context()
            .pool_mut()?
            .resolve_provider_type(ty)
            .ok()
    }

    /// The pool struct a durable nominal key names, registering it on first
    /// sight so its methods can be looked up by name.
    fn struct_for_durable_key(&self, key: &K) -> Option<StructId> {
        self.resolve_durable_type(&crate::SemanticImportType::Nominal(key.clone()))?
            .as_struct()
    }

    /// The durable signature behind a resolved free-function call, when the
    /// callee is a provider-backed definition rather than a request-local
    /// closure.
    fn durable_function_for_call(
        &self,
        function: &FunctionCallInfo,
    ) -> Option<crate::DurableFunction<K, M>> {
        let same_body = |candidate: FunctionInfo| candidate.params == function.params;
        let same_call = |candidate: FunctionCallInfo| candidate.params == function.params;
        let symbol = if self
            .endpoint
            .endpoint_function_info(self.function_symbol)
            .is_some_and(same_body)
        {
            Some(self.function_symbol)
        } else {
            self.function_infos
                .borrow()
                .iter()
                .find_map(|(symbol, info)| same_call(*info).then_some(*symbol))
        };
        let key = symbol
            .and_then(|symbol| self.function_tokens.borrow().get(&symbol).cloned())
            .map(|(_, key)| key)?;
        DurableCallableSource::function(&self.source, &key)
    }

    /// Register one synthesized skolem member (spec 6.8:20): its call
    /// signature in the parameter arena, and the requirement stub of the
    /// interface it comes from as the callee identity a call records. The
    /// stub is never analyzed or emitted — a skolem body is analysis-only
    /// (spec 6.8:22) — so recording it draws nothing into the closure.
    fn register_skolem_member(
        &self,
        struct_id: StructId,
        member: &super::analysis::SkolemMember,
    ) -> Option<MethodCallInfo> {
        let RequirementSignature {
            has_self,
            self_mode,
            params,
            result,
            returns_borrow,
            returns_inout,
        } = &member.signature;
        let names = params
            .iter()
            .map(|(name, _, _, _)| self.intern_name(name.as_ref()))
            .collect::<Option<Vec<_>>>()?;
        let range = self.state.allocate_params(
            names,
            params.iter().map(|(_, _, ty, _)| *ty),
            params.iter().map(|(_, mode, _, _)| *mode),
            params.iter().map(|(_, _, _, comptime)| *comptime),
        );
        let interface_key = self.durable_struct_key(member.interface)?;
        let owner = self.source.definition_name(&interface_key)?;
        let (key, _) = self
            .source
            .named_member(&interface_key, &owner, &member.name)?;
        let full_symbol = self.member_callable_symbol(struct_id, &member.name, *has_self)?;
        let kind = if *has_self {
            crate::StableDefinitionKind::Method
        } else {
            crate::StableDefinitionKind::AssociatedFunction
        };
        let token = self.endpoint.register_body_owner(
            key.clone(),
            self.owner_file,
            &member.name,
            kind,
            Some(&owner),
        )?;
        self.function_tokens
            .borrow_mut()
            .insert(full_symbol, (token, key));
        Some(MethodCallInfo {
            struct_type: Type::new_struct(struct_id),
            has_self: *has_self,
            self_mode: *self_mode,
            params: range,
            return_type: *result,
            returns_borrow: *returns_borrow,
            returns_inout: *returns_inout,
        })
    }

    fn declared_nominal_type_for_symbol(&self, file: FileId, symbol: Spur) -> Option<Type> {
        if let Some(id) = self.generated_structs.get(&symbol) {
            return Some(Type::new_struct(*id));
        }
        if let Some(id) = self.generated_enums.get(&symbol) {
            return Some(Type::new_enum(*id));
        }
        let name = self.interner.resolve(&symbol);
        let declared = if file == self.owner_file {
            DurableBodyLookupSource::nominal(&self.source, &self.key, name)
        } else {
            self.modules_by_file
                .borrow()
                .get(&file)
                .cloned()
                .and_then(|module| self.source.qualified_nominal(&module, name))
        };
        if let Some((key, kind)) = declared {
            let token =
                self.endpoint
                    .register_named_nominal(key.clone(), file.index(), name, kind)?;
            let imported = crate::SemanticImportType::Nominal(key.clone());
            self.register_import_nominal_identities(&imported).ok()?;
            let ty = self
                .state
                .identity_context()
                .pool_mut()?
                .resolve_provider_type(&imported)
                .ok()?;
            match kind {
                crate::StableDefinitionKind::Struct if ty.as_struct().is_some() => {}
                crate::StableDefinitionKind::Enum if ty.as_enum().is_some() => {}
                _ => return None,
            }
            self.nominal_tokens.borrow_mut().insert(ty, (token, key));
            return Some(ty);
        }
        None
    }

    fn nominal_type_for_symbol(&self, file: FileId, symbol: Spur) -> Option<Type> {
        self.declared_nominal_type_for_symbol(file, symbol)
            .or_else(|| {
                self.endpoint
                    .endpoint_builtin_or_generated_struct(symbol)
                    .map(Type::new_struct)
            })
            .or_else(|| {
                self.endpoint
                    .endpoint_builtin_enum(symbol)
                    .map(Type::new_enum)
            })
    }

    fn ensure_named_nominal_identity(
        &self,
        ty: Type,
        name: &str,
    ) -> Result<(SemanticDefinitionToken, K), crate::SemanticBodyExportFailure> {
        if let Some(identity) = self.nominal_tokens.borrow().get(&ty).cloned() {
            return Ok(identity);
        }
        if let Some(key) = self.endpoint.durable_named_identity(ty) {
            let nominal = DurableNominalSource::nominal(&self.source, &key)
                .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
            let kind = match nominal.body {
                crate::DurableNominalBody::Struct { .. } => crate::StableDefinitionKind::Struct,
                crate::DurableNominalBody::Enum { .. } => crate::StableDefinitionKind::Enum,
            };
            let token = self
                .endpoint
                .register_named_nominal(
                    key.clone(),
                    self.owner_file.index(),
                    nominal.name.as_ref(),
                    kind,
                )
                .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
            self.nominal_tokens
                .borrow_mut()
                .insert(ty, (token, key.clone()));
            return Ok((token, key));
        }
        let Some((key, kind)) = DurableBodyLookupSource::nominal(&self.source, &self.key, name)
        else {
            return Err(crate::SemanticBodyExportFailure::MissingStableIdentity);
        };
        let token = self
            .endpoint
            .register_named_nominal(key.clone(), self.owner_file.index(), name, kind)
            .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
        self.nominal_tokens
            .borrow_mut()
            .insert(ty, (token, key.clone()));
        Ok((token, key))
    }

    fn materialize_type_instance(
        &mut self,
        value: &TypeInstanceKey<K, M>,
    ) -> Result<Type, crate::SemanticBodyExportFailure> {
        use crate::NominalInstanceKey as N;
        use crate::SemanticImportType as S;
        use crate::TypeInstanceKey as T;
        let import = match value {
            T::I8 => S::I8,
            T::I16 => S::I16,
            T::I32 => S::I32,
            T::I64 => S::I64,
            T::U8 => S::U8,
            T::U16 => S::U16,
            T::U32 => S::U32,
            T::U64 => S::U64,
            T::Bool => S::Bool,
            T::Unit => S::Unit,
            T::Never => S::Never,
            T::ComptimeType => S::ComptimeType,
            T::F32 => S::F32,
            T::F64 => S::F64,
            T::ComptimeFloat => S::ComptimeFloat,
            T::BuiltinNominal { kind, name } => S::BuiltinNominal {
                kind: match kind {
                    crate::AnonymousNominalKind::Struct => crate::SemanticImportNominalKind::Struct,
                    crate::AnonymousNominalKind::Enum => crate::SemanticImportNominalKind::Enum,
                },
                name: name.clone(),
            },
            T::Nominal(N::Builtin { kind, name }) => S::BuiltinNominal {
                kind: match kind {
                    crate::AnonymousNominalKind::Struct => crate::SemanticImportNominalKind::Struct,
                    crate::AnonymousNominalKind::Enum => crate::SemanticImportNominalKind::Enum,
                },
                name: name.clone(),
            },
            T::Nominal(N::Named(key)) => S::Nominal(key.clone()),
            T::Nominal(N::Anonymous(identity)) => {
                let ty = self
                    .install_canonical_anonymous_identity(identity)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                return Ok(ty);
            }
            T::Array { element, len } => S::Array {
                element: Arc::new(self.type_instance_import(element)?),
                len: *len,
            },
            T::Slice { element, name } => S::Slice {
                element: Arc::new(self.type_instance_import(element)?),
                name: name.clone(),
            },
            T::PtrConst(inner) => S::PtrConst(Arc::new(self.type_instance_import(inner)?)),
            T::PtrMut(inner) => S::PtrMut(Arc::new(self.type_instance_import(inner)?)),
            T::Function { params, result } => S::Function {
                params: params
                    .iter()
                    .map(|(mode, ty)| Ok((*mode, self.type_instance_import(ty)?)))
                    .collect::<Result<Vec<_>, _>>()?
                    .into(),
                result: Arc::new(self.type_instance_import(result)?),
            },
            T::Module(module) => {
                let (id, _) = self
                    .register_module_target(module.clone())
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                return Ok(Type::new_module(id));
            }
            T::GenericParameter(_) => {
                return Err(crate::SemanticBodyExportFailure::MissingStableIdentity);
            }
        };
        self.install_anonymous_dependencies(&import, &mut AHashSet::new())?;
        let ty = self
            .state
            .identity_context()
            .pool_mut()
            .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?
            .resolve_provider_type(&import)
            .map_err(|_| crate::SemanticBodyExportFailure::MissingStableIdentity)?;
        self.register_import_nominal_identities(&import)?;
        if let T::Nominal(N::Named(key)) = value {
            let nominal = DurableNominalSource::nominal(&self.source, key)
                .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
            let kind = match nominal.body {
                crate::DurableNominalBody::Struct { .. } => crate::StableDefinitionKind::Struct,
                crate::DurableNominalBody::Enum { .. } => crate::StableDefinitionKind::Enum,
            };
            let token = self
                .endpoint
                .register_named_nominal(
                    key.clone(),
                    self.owner_file.index(),
                    nominal.name.as_ref(),
                    kind,
                )
                .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
            self.nominal_tokens
                .borrow_mut()
                .insert(ty, (token, key.clone()));
        }
        Ok(ty)
    }

    fn install_anonymous_dependencies(
        &mut self,
        value: &crate::SemanticImportType<K, M>,
        visited_named: &mut AHashSet<K>,
    ) -> Result<(), crate::SemanticBodyExportFailure> {
        use crate::SemanticImportType as T;
        match value {
            T::AnonymousNominal(identity) => {
                self.install_canonical_anonymous_identity(identity)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
            }
            T::Nominal(key) if visited_named.insert(key.clone()) => {
                let nominal = DurableNominalSource::nominal(&self.source, key)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                match nominal.body {
                    crate::DurableNominalBody::Struct { fields, .. } => {
                        for (_, field) in fields.iter() {
                            self.install_anonymous_dependencies(field, visited_named)?;
                        }
                    }
                    crate::DurableNominalBody::Enum { variants, .. } => {
                        for (_, payload) in variants.iter() {
                            for field in payload.iter() {
                                self.install_anonymous_dependencies(field, visited_named)?;
                            }
                        }
                    }
                }
            }
            T::Array { element, .. }
            | T::Slice { element, .. }
            | T::PtrConst(element)
            | T::PtrMut(element) => {
                self.install_anonymous_dependencies(element, visited_named)?;
            }
            T::Function { params, result } => {
                for (_, ty) in params.iter() {
                    self.install_anonymous_dependencies(ty, visited_named)?;
                }
                self.install_anonymous_dependencies(result, visited_named)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn register_import_nominal_identities(
        &self,
        value: &crate::SemanticImportType<K, M>,
    ) -> Result<(), crate::SemanticBodyExportFailure> {
        self.provider_body_work
            .record(ProviderBodyWorkEvent::RegistrationRequest);
        let result = self.register_import_nominal_identities_inner(value);
        if result.is_err() {
            self.import_nominal_registrations.borrow_mut().clear();
        }
        result
    }

    fn register_import_nominal_identities_inner(
        &self,
        value: &crate::SemanticImportType<K, M>,
    ) -> Result<(), crate::SemanticBodyExportFailure> {
        use crate::SemanticImportType as T;
        self.provider_body_work
            .record(ProviderBodyWorkEvent::TypeVisit);
        match value {
            T::Nominal(key) => {
                self.provider_body_work
                    .record(ProviderBodyWorkEvent::NamedProbe);
                if let Some(token) = self.endpoint.registered_named_nominal_token(key) {
                    match self.import_nominal_registrations.borrow().get(&token) {
                        Some(ImportNominalRegistration::Complete) => {
                            self.provider_body_work
                                .record(ProviderBodyWorkEvent::CompleteHit);
                            return Ok(());
                        }
                        Some(ImportNominalRegistration::InProgress) => {
                            self.provider_body_work
                                .record(ProviderBodyWorkEvent::CycleHit);
                            return Ok(());
                        }
                        None => {}
                    }
                }

                let mut registration_token = None;
                let result = (|| {
                    let nominal = DurableNominalSource::nominal(&self.source, key)
                        .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                    let kind = match &nominal.body {
                        crate::DurableNominalBody::Struct { .. } => {
                            crate::StableDefinitionKind::Struct
                        }
                        crate::DurableNominalBody::Enum { .. } => crate::StableDefinitionKind::Enum,
                    };
                    let ty = self
                        .state
                        .identity_context()
                        .pool_mut()
                        .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?
                        .resolve_provider_type(value)
                        .map_err(|_| crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                    let token = self
                        .endpoint
                        .register_named_nominal(
                            key.clone(),
                            self.owner_file.index(),
                            nominal.name.as_ref(),
                            kind,
                        )
                        .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                    registration_token = Some(token);
                    self.import_nominal_registrations
                        .borrow_mut()
                        .insert(token, ImportNominalRegistration::InProgress);
                    self.nominal_tokens
                        .borrow_mut()
                        .insert(ty, (token, key.clone()));
                    match &nominal.body {
                        crate::DurableNominalBody::Struct { fields, .. } => {
                            for (_, field) in fields.iter() {
                                self.provider_body_work
                                    .record(ProviderBodyWorkEvent::TypeEdgeTraversed);
                                self.register_import_nominal_identities_inner(field)?;
                            }
                        }
                        crate::DurableNominalBody::Enum { variants, .. } => {
                            for (_, payload) in variants.iter() {
                                for field in payload.iter() {
                                    self.provider_body_work
                                        .record(ProviderBodyWorkEvent::TypeEdgeTraversed);
                                    self.register_import_nominal_identities_inner(field)?;
                                }
                            }
                        }
                    }
                    Ok(())
                })();
                if let Some(token) = registration_token {
                    if result.is_ok() {
                        self.provider_body_work
                            .record(ProviderBodyWorkEvent::NamedRegistered);
                        self.import_nominal_registrations
                            .borrow_mut()
                            .insert(token, ImportNominalRegistration::Complete);
                    } else {
                        self.import_nominal_registrations
                            .borrow_mut()
                            .remove(&token);
                    }
                }
                result?;
            }
            T::Array { element, .. }
            | T::Slice { element, .. }
            | T::PtrConst(element)
            | T::PtrMut(element) => {
                self.provider_body_work
                    .record(ProviderBodyWorkEvent::TypeEdgeTraversed);
                self.register_import_nominal_identities_inner(element)?;
            }
            T::Function { params, result } => {
                for (_, ty) in params.iter() {
                    self.provider_body_work
                        .record(ProviderBodyWorkEvent::TypeEdgeTraversed);
                    self.register_import_nominal_identities_inner(ty)?;
                }
                self.provider_body_work
                    .record(ProviderBodyWorkEvent::TypeEdgeTraversed);
                self.register_import_nominal_identities_inner(result)?;
            }
            T::I8
            | T::I16
            | T::I32
            | T::I64
            | T::U8
            | T::U16
            | T::U32
            | T::U64
            | T::Bool
            | T::Unit
            | T::Never
            | T::ComptimeType
            | T::F32
            | T::F64
            | T::ComptimeFloat
            | T::BuiltinNominal { .. }
            | T::Module(_)
            | T::GenericParameter(_) => {}
            T::AnonymousNominal(identity) => {
                // Importing the same anonymous nominal through several
                // signatures is common in a body request. The first visit
                // installs its identity and method endpoints; once that
                // succeeds, replaying the durable relocation walk only adds
                // registration work and cannot change the result.
                let ty = self
                    .endpoint
                    .mint_anonymous(identity)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                // A nominal this body declares, finished or still being
                // declared (`Pick(true, Self)` reduces to the struct whose
                // field is resolving, RUE-2607), is its own: its members are
                // installed by its declaration, and asking the source for them
                // would wait on this body.
                if self.issued_anonymous_identity(ty).is_some()
                    || self.consulted_anonymous_types.borrow().contains_key(&ty)
                {
                    return Ok(());
                }
                let issued = self
                    .register_and_issue_anonymous_identity(identity)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                self.endpoint
                    .register_anonymous_nominal(issued.clone(), identity.clone());
                self.consulted_anonymous_types
                    .borrow_mut()
                    .insert(ty, issued.clone());
                self.register_provider_anonymous_method_endpoints_with_issued(identity, ty, issued)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                self.provider_body_work
                    .record(ProviderBodyWorkEvent::AnonymousRegistered);
            }
        }
        Ok(())
    }

    fn type_instance_import(
        &self,
        value: &TypeInstanceKey<K, M>,
    ) -> Result<crate::SemanticImportType<K, M>, crate::SemanticBodyExportFailure> {
        use crate::NominalInstanceKey as N;
        use crate::SemanticImportType as S;
        use crate::TypeInstanceKey as T;
        Ok(match value {
            T::I8 => S::I8,
            T::I16 => S::I16,
            T::I32 => S::I32,
            T::I64 => S::I64,
            T::U8 => S::U8,
            T::U16 => S::U16,
            T::U32 => S::U32,
            T::U64 => S::U64,
            T::Bool => S::Bool,
            T::Unit => S::Unit,
            T::Never => S::Never,
            T::ComptimeType => S::ComptimeType,
            T::F32 => S::F32,
            T::F64 => S::F64,
            T::ComptimeFloat => S::ComptimeFloat,
            T::BuiltinNominal { kind, name } | T::Nominal(N::Builtin { kind, name }) => {
                S::BuiltinNominal {
                    kind: match kind {
                        crate::AnonymousNominalKind::Struct => {
                            crate::SemanticImportNominalKind::Struct
                        }
                        crate::AnonymousNominalKind::Enum => crate::SemanticImportNominalKind::Enum,
                    },
                    name: name.clone(),
                }
            }
            T::Nominal(N::Named(key)) => S::Nominal(key.clone()),
            T::Nominal(N::Anonymous(identity)) => S::AnonymousNominal((**identity).clone()),
            T::Array { element, len } => S::Array {
                element: Arc::new(self.type_instance_import(element)?),
                len: *len,
            },
            T::Slice { element, name } => S::Slice {
                element: Arc::new(self.type_instance_import(element)?),
                name: name.clone(),
            },
            T::PtrConst(inner) => S::PtrConst(Arc::new(self.type_instance_import(inner)?)),
            T::PtrMut(inner) => S::PtrMut(Arc::new(self.type_instance_import(inner)?)),
            T::Function { params, result } => S::Function {
                params: params
                    .iter()
                    .map(|(mode, ty)| Ok((*mode, self.type_instance_import(ty)?)))
                    .collect::<Result<Vec<_>, _>>()?
                    .into(),
                result: Arc::new(self.type_instance_import(result)?),
            },
            T::Module(module) => S::Module(module.clone()),
            T::GenericParameter(index) => S::GenericParameter(*index),
        })
    }

    /// The canonical spelling and nominal kind of a builtin nominal, if `ty`
    /// is one: the synthetic `str` struct, a compiler-generated `Str(N)` or
    /// slice view, or a builtin enum.
    ///
    /// A builtin nominal has no source declaration to tokenize, so every
    /// durable projection of it identifies it by this spelling. Both
    /// projections — the body export and the type-constructor reduction seam
    /// — read this one classification, so neither can disagree about which
    /// types are builtin.
    fn builtin_nominal_identity(
        &self,
        ty: Type,
    ) -> Option<(Arc<str>, crate::SemanticImportNominalKind)> {
        match ty.kind() {
            // A struct still being declared (an anonymous nominal whose own
            // signature names `Self`) is never builtin.
            TypeKind::Struct(id) => {
                let def = self.type_pool.try_struct_def(id)?;
                (def.is_builtin || &*def.name == "str")
                    .then(|| (def.name.clone(), crate::SemanticImportNominalKind::Struct))
            }
            TypeKind::Enum(id) => {
                let def = self.type_pool.enum_def(id);
                self.is_builtin_enum_id(id)
                    .then(|| (def.name.clone(), crate::SemanticImportNominalKind::Enum))
            }
            _ => None,
        }
    }

    /// Record the slice view `id`, which the export names by `name`, with its
    /// element, so code generation can rebuild it even when no declaration
    /// signature names the same view (RUE-2555). Any other builtin is not
    /// recorded. An element that has no stable export leaves the view
    /// unrecorded rather than failing the body: a declaration signature is
    /// then the view's only source, as it is without this record.
    fn record_exported_slice_view(&self, id: StructId, name: &Arc<str>) {
        if self.exported_slice_views.borrow().contains_key(name) {
            return;
        }
        let Some(element) = self.type_pool.slice_view_element(id) else {
            return;
        };
        let Ok(element) = self.export_body_type(element) else {
            return;
        };
        self.exported_slice_views.borrow_mut().insert(
            name.clone(),
            crate::SemanticImportType::Slice {
                element: Arc::new(element),
                name: name.clone(),
            },
        );
    }

    /// `element` relocated to stable content for naming its slice view, for an
    /// element holding an anonymous nominal this body produces (see
    /// [`Self::local_durable_type`]). Every nominal relocates exactly as
    /// [`crate::types::slice_view_name`] relocates it, so the view gets the
    /// one name every producer gives it (RUE-2571, RUE-2579).
    fn local_slice_element(
        &self,
        element: Type,
    ) -> Option<crate::SemanticImportType<String, String>> {
        self.local_durable_type(element)?
            .try_map_identities::<String, String, std::convert::Infallible>(
                &|key| Ok(self.source.definition_symbol_component(key)),
                &|module| Ok(self.source.module_symbol_component(module)),
            )
            .ok()
    }

    /// The durable form of `ty` when it holds an anonymous nominal this body
    /// produces: registered (any struct the body declares, not only the one
    /// naming `Self`), or still being declared because its own signature
    /// names `Self`. Such a nominal has no durable key in this
    /// body's maps, so its issued identity is reversed to the durable one
    /// through the tokens it was issued from. This lets a still-declared
    /// shell be named by its durable identity wherever a durable type is
    /// asked of it: the canonical name of a slice view over it, and the
    /// arguments of a type constructor applied to it (`Inner(ptr const
    /// Self)`, RUE-2579, RUE-2588).
    fn local_durable_type(&self, ty: Type) -> Option<crate::SemanticImportType<K, M>> {
        use crate::SemanticImportType as T;
        let local = self
            .canonical_anonymous_types
            .get(&ty)
            .cloned()
            .or_else(|| {
                let id = ty.as_struct()?;
                self.anon_struct_declarations
                    .iter()
                    .find_map(|(identity, declared)| (*declared == id).then(|| identity.clone()))
            });
        if let Some(identity) = local {
            return identity
                .try_map_identities::<K, M, ()>(
                    &|token| self.endpoint.definition_key_for_token(*token).ok_or(()),
                    &|token| {
                        self.module_tokens
                            .borrow()
                            .values()
                            .find_map(|(issued, module)| (issued == token).then(|| module.clone()))
                            .ok_or(())
                    },
                )
                .ok()
                .map(T::AnonymousNominal);
        }
        Some(match ty.kind() {
            TypeKind::Array(id) => {
                let (inner, len) = self.type_pool.array_def(id);
                T::Array {
                    element: Arc::new(self.local_durable_type(inner)?),
                    len,
                }
            }
            TypeKind::PtrConst(id) => T::PtrConst(Arc::new(
                self.local_durable_type(self.type_pool.ptr_const_def(id))?,
            )),
            TypeKind::PtrMut(id) => T::PtrMut(Arc::new(
                self.local_durable_type(self.type_pool.ptr_mut_def(id))?,
            )),
            // An inner slice view (`[[Self]]`) is a builtin struct over an
            // element that may itself be the struct still being produced.
            TypeKind::Struct(id)
                if self.type_pool.text_view_kind(id) == Some(crate::types::TextViewKind::Slice) =>
            {
                let def = self.type_pool.struct_def(id);
                let TypeKind::PtrConst(pointer) = def.fields.first()?.ty.kind() else {
                    return None;
                };
                T::Slice {
                    element: Arc::new(
                        self.local_durable_type(self.type_pool.ptr_const_def(pointer))?,
                    ),
                    name: def.name.clone(),
                }
            }
            _ => self.durable_type_from_concrete(ty)?,
        })
    }

    /// Whether this body is a type constructor's: a function whose result
    /// is `type`, evaluated at compile time for each of its calls.
    fn body_is_type_constructor(&self) -> bool {
        DurableCallableSource::function(&self.source, &self.key).is_some_and(|signature| {
            matches!(signature.result, crate::SemanticImportType::ComptimeType)
        })
    }

    /// Whether `ty` is an anonymous nominal this body declares itself, as
    /// opposed to one minted from a durable fact.
    fn is_local_anonymous(&self, ty: Type) -> bool {
        self.issued_anonymous_identity(ty).is_some()
            && !self.durable_anonymous_types.contains_key(&ty)
            && self.endpoint.durable_anonymous_identity(ty).is_none()
    }

    /// The anonymous nominals this body declares itself that `roots` reach,
    /// through composite types and the fields, payloads and type captures of
    /// anonymous nominals: `I` for `W(V(I))` as well as for `W(I)`.
    fn reached_local_anonymous_types(&self, roots: impl IntoIterator<Item = Type>) -> Vec<Type> {
        let mut stack = roots.into_iter().collect::<Vec<_>>();
        let mut seen = AHashSet::new();
        let mut local = Vec::new();
        while let Some(ty) = stack.pop() {
            if !seen.insert(ty) {
                continue;
            }
            match ty.kind() {
                TypeKind::Array(id) => stack.push(self.type_pool.array_def(id).0),
                TypeKind::PtrConst(id) => stack.push(self.type_pool.ptr_const_def(id)),
                TypeKind::PtrMut(id) => stack.push(self.type_pool.ptr_mut_def(id)),
                TypeKind::Function(id) => {
                    let def = self.type_pool.function_def(id);
                    stack.extend(def.params.iter().map(|param| param.ty));
                    stack.push(def.result);
                }
                TypeKind::Struct(id) => {
                    // A struct still being declared is not yet registered
                    // as anonymous, but is already issued its identity.
                    let is_local = self.is_local_anonymous(ty);
                    if !is_local
                        && !self.type_pool.is_anonymous_struct(id)
                        && self.type_pool.text_view_kind(id)
                            != Some(crate::types::TextViewKind::Slice)
                    {
                        continue;
                    }
                    if is_local {
                        local.push(ty);
                    }
                    if let Some(def) = self.type_pool.try_struct_def(id) {
                        stack.extend(def.fields.iter().map(|field| field.ty));
                    }
                    if let Some(captures) = self.anon_struct_type_subst.get(&id) {
                        stack.extend(captures.values().copied());
                    }
                }
                TypeKind::Enum(id) if self.type_pool.is_anonymous_enum(id) => {
                    if self.is_local_anonymous(ty) {
                        local.push(ty);
                    }
                    let def = self.type_pool.enum_def(id);
                    for index in 0..def.variants.len() {
                        stack.extend(def.variant_payload(index).iter().copied());
                    }
                }
                _ => {}
            }
        }
        local
    }

    /// Register each of `local`, anonymous nominals this body declares, in
    /// the identity pool under its durable key, so a durable type a reduction
    /// returns over one materializes with the body's own type. False when one
    /// has no durable key or the pool is unavailable; callers then leave the
    /// call unreduced rather than mint a second type for the local. No source
    /// program is known to reach that: a local has a durable key whether it
    /// is declared or still being declared, since its issued identity
    /// reverses to one (RUE-2608 review, RUE-2607).
    fn alias_local_anonymous_types(&self, local: &[Type]) -> bool {
        for ty in local {
            let Some(crate::SemanticImportType::AnonymousNominal(key)) =
                self.local_durable_type(*ty)
            else {
                return false;
            };
            let context = self.state.identity_context();
            let Some(mut pool) = context.pool_mut() else {
                return false;
            };
            pool.alias_local_anonymous(&key, *ty);
        }
        true
    }

    /// Reduce a comptime call whose type arguments reach anonymous nominals
    /// this runtime body declares itself (`let I = struct { .. }; W(I)`,
    /// RUE-2590), or `None` when they reach none.
    ///
    /// The body publishes its nominals only when its analysis finishes, so
    /// the call cannot ask their producer for their facts; it is lent them,
    /// exported exactly as the body will publish them. The call is still
    /// keyed by their canonical identities, so the same local type gives one
    /// instance and two different ones give two. Each local is registered in
    /// the identity pool under its durable key first, so a type the call
    /// builds over it materializes with the body's own type in its fields.
    fn reduce_lending_local_nominals(
        &mut self,
        definition: &K,
        type_arguments: &[(Arc<str>, crate::SemanticImportType<K, M>)],
        value_arguments: &[(Arc<str>, crate::SemanticImportConstValue<K, M>)],
        concrete_types: impl IntoIterator<Item = Type>,
    ) -> Option<DurableComptimeCallOutcome<K, M>> {
        let local = self.reached_local_anonymous_types(concrete_types);
        if local.is_empty() {
            return None;
        }
        // A type constructor's own nominals are published by the comptime
        // evaluation of its call, which the reduction reads. The result still
        // names them by their durable identities (`Arr(L)` is `[L; 3]`), so
        // each declared local is aliased first: the result materializes with
        // the body's own `L`, not a second type for its identity (RUE-2608).
        if self.body_is_type_constructor() {
            let declared = local
                .into_iter()
                .filter(|ty| self.canonical_anonymous_types.contains_key(ty))
                .collect::<Vec<_>>();
            // Without the alias the result would mint a second `L`, so a
            // failure here leaves the call unreduced.
            return (!self.alias_local_anonymous_types(&declared))
                .then_some(DurableComptimeCallOutcome::NotReduced);
        }
        // A local still being declared (`Self` while the struct's own fields
        // and method signatures resolve) has no export yet: its facts are
        // what this call helps settle. It is passed by identity alone, as a
        // `const`-bound literal's call over `Self` is evaluated in place
        // while the literal is unfinished (RUE-2607).
        let (finished, declaring): (Vec<_>, Vec<_>) = local
            .iter()
            .copied()
            .partition(|ty| self.canonical_anonymous_types.contains_key(ty));
        let mut declared = Vec::with_capacity(declaring.len());
        for ty in &declaring {
            let Some(crate::SemanticImportType::AnonymousNominal(key)) =
                self.local_durable_type(*ty)
            else {
                return Some(DurableComptimeCallOutcome::NotReduced);
            };
            declared.push(key);
        }
        let Ok(exports) = self.anonymous_nominal_exports(|ty, _| finished.contains(&ty)) else {
            return Some(DurableComptimeCallOutcome::NotReduced);
        };
        if !self.alias_local_anonymous_types(&local) {
            return Some(DurableComptimeCallOutcome::NotReduced);
        }
        let definitions = self
            .function_tokens
            .borrow()
            .values()
            .cloned()
            .chain(self.nominal_tokens.borrow().values().cloned())
            .chain(
                self.anonymous_definition_tokens
                    .borrow()
                    .iter()
                    .map(|(key, token)| (*token, key.clone())),
            )
            .collect::<Vec<_>>();
        let modules = self
            .module_tokens
            .borrow()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        Some(self.source.reduce_comptime_call_with_local_nominals(
            definition,
            type_arguments,
            value_arguments,
            DurableLocalNominalLoan {
                local: &exports,
                declared: &declared,
            },
            &definitions,
            &modules,
        ))
    }

    /// The inference signature of a member of an anonymous struct this body
    /// declares, read from the signatures recorded when the struct was
    /// minted. Constraint generation runs before ordinary analysis reaches
    /// the declaration and registers the members, so without this a call's
    /// result would be an unconstrained variable and a literal combined with
    /// it would default to `i32` (RUE-2587).
    fn local_anonymous_method_sig(&self, key: (StructId, Spur)) -> Option<MethodSig> {
        let sig = self
            .anon_struct_method_sigs
            .get(&key.0)?
            .iter()
            .find(|sig| sig.name == key.1)?;
        let owner = Type::new_struct(key.0);
        let resolve = |ty: &super::AnonMethodType| match ty {
            super::AnonMethodType::SelfType => Some(provider_infer_type(&self.type_pool, owner)),
            super::AnonMethodType::Concrete(ty) => Some(provider_infer_type(&self.type_pool, *ty)),
            super::AnonMethodType::Syntax(_) => None,
        };
        Some(MethodSig {
            struct_type: owner,
            has_self: sig.has_self,
            param_types: sig
                .param_types
                .iter()
                .map(resolve)
                .collect::<Option<Vec<_>>>()?,
            param_modes: sig.param_modes.clone(),
            return_type: resolve(&sig.return_type)?,
        })
    }

    fn durable_type_from_concrete(&self, ty: Type) -> Option<crate::SemanticImportType<K, M>> {
        use crate::SemanticImportType as T;
        Some(match ty.kind() {
            TypeKind::I8 => T::I8,
            TypeKind::I16 => T::I16,
            TypeKind::I32 => T::I32,
            TypeKind::I64 => T::I64,
            TypeKind::U8 => T::U8,
            TypeKind::U16 => T::U16,
            TypeKind::U32 => T::U32,
            TypeKind::U64 => T::U64,
            TypeKind::Bool => T::Bool,
            TypeKind::Unit => T::Unit,
            TypeKind::Never => T::Never,
            TypeKind::ComptimeType => T::ComptimeType,
            TypeKind::F32 => T::F32,
            TypeKind::F64 => T::F64,
            TypeKind::ComptimeFloat => T::ComptimeFloat,
            TypeKind::Array(id) => {
                let (element, len) = self.type_pool.array_def(id);
                T::Array {
                    element: Arc::new(self.durable_type_from_concrete(element)?),
                    len,
                }
            }
            TypeKind::PtrConst(id) => T::PtrConst(Arc::new(
                self.durable_type_from_concrete(self.type_pool.ptr_const_def(id))?,
            )),
            TypeKind::PtrMut(id) => T::PtrMut(Arc::new(
                self.durable_type_from_concrete(self.type_pool.ptr_mut_def(id))?,
            )),
            TypeKind::Function(id) => {
                let def = self.type_pool.function_def(id);
                T::Function {
                    params: def
                        .params
                        .iter()
                        .map(|param| Some((param.mode, self.durable_type_from_concrete(param.ty)?)))
                        .collect::<Option<Vec<_>>>()?
                        .into(),
                    result: Arc::new(self.durable_type_from_concrete(def.result)?),
                }
            }
            // A slice view is a generated struct with no builtin-registry
            // entry, so its durable form is the structural `Slice`, which
            // materializes back to the same generated struct. As a builtin
            // nominal it could not be materialized, and a type constructor
            // given or returning `[T]` never reduced (RUE-2435).
            TypeKind::Struct(id)
                if self.type_pool.text_view_kind(id) == Some(crate::types::TextViewKind::Slice) =>
            {
                let def = self.type_pool.struct_def(id);
                let TypeKind::PtrConst(pointer) = def.fields.first()?.ty.kind() else {
                    return None;
                };
                T::Slice {
                    element: Arc::new(
                        self.durable_type_from_concrete(self.type_pool.ptr_const_def(pointer))?,
                    ),
                    name: def.name.clone(),
                }
            }
            TypeKind::Struct(_) | TypeKind::Enum(_) => {
                if let Some(identity) = self.durable_anonymous_types.get(&ty).cloned() {
                    T::AnonymousNominal(identity)
                } else if let Some(identity) = self.endpoint.durable_anonymous_identity(ty) {
                    T::AnonymousNominal(identity)
                } else if let Some((name, kind)) = self.builtin_nominal_identity(ty) {
                    // A builtin nominal — `str`, a generated `Str(N)`, a
                    // generated slice, a builtin enum — has no source
                    // declaration to tokenize. Its durable identity IS its
                    // canonical spelling, exactly as `export_body_type`
                    // records it, so a type argument naming one reduces like
                    // any other (RUE-2267).
                    T::BuiltinNominal { name, kind }
                } else {
                    // A named nominal not yet registered in this body -- a
                    // method's owner while its result type `Opt(Self)` is
                    // resolved -- is keyed through the endpoint (RUE-2585).
                    T::Nominal(self.durable_nominal_key(ty)?)
                }
            }
            TypeKind::Module(id) => {
                let (_, module) = self.module_tokens.borrow().get(&id)?.clone();
                T::Module(module)
            }
            TypeKind::Error => return None,
        })
    }

    fn durable_value_from_concrete(
        &self,
        value: ConstValue,
    ) -> Option<crate::SemanticImportConstValue<K, M>> {
        use crate::SemanticImportConstValue as V;
        Some(match value {
            ConstValue::Integer(value) => V::Integer(value),
            ConstValue::Bool(value) => V::Bool(value),
            ConstValue::Type(ty) => V::Type(self.durable_type_from_concrete(ty)?),
            ConstValue::Function(symbol) => {
                let (_, definition) = self.function_token_for_symbol(symbol.spur())?;
                V::Function(definition)
            }
            ConstValue::Unit => V::Unit,
            // A module is never a comptime argument (10.4:6, RUE-2420).
            ConstValue::Module(_) => return None,
            ConstValue::String(symbol) => {
                V::String(Arc::from(self.interner.resolve(&symbol.spur())))
            }
            ConstValue::Float(symbol) => V::Float(Arc::from(self.interner.resolve(&symbol.spur()))),
            ConstValue::Aggregate(aggregate) => {
                let ty = self.durable_type_from_concrete(aggregate.ty)?;
                let kind = match &aggregate.kind {
                    crate::sema::ConstAggregateKind::Struct(values) => {
                        crate::SemanticImportAggregateKind::Struct(
                            values
                                .iter()
                                .map(|v| self.durable_value_from_concrete(v.clone()))
                                .collect::<Option<Vec<_>>>()?
                                .into(),
                        )
                    }
                    crate::sema::ConstAggregateKind::Array(values) => {
                        crate::SemanticImportAggregateKind::Array(
                            values
                                .iter()
                                .map(|v| self.durable_value_from_concrete(v.clone()))
                                .collect::<Option<Vec<_>>>()?
                                .into(),
                        )
                    }
                    crate::sema::ConstAggregateKind::Enum { variant, payload } => {
                        crate::SemanticImportAggregateKind::Enum {
                            variant: *variant,
                            payload: payload
                                .iter()
                                .map(|v| self.durable_value_from_concrete(v.clone()))
                                .collect::<Option<Vec<_>>>()?
                                .into(),
                        }
                    }
                };
                V::Aggregate(Arc::new(crate::SemanticImportAggregate { ty, kind }))
            }
        })
    }

    fn materialize_durable_type(&mut self, ty: &crate::SemanticImportType<K, M>) -> Option<Type> {
        self.register_import_nominal_identities(ty).ok()?;
        let resolved = self
            .state
            .identity_context()
            .pool_mut()?
            .resolve_provider_type(ty)
            .ok()?;
        // A nominal the body declares itself is already installed, and asking
        // the source for its methods would wait on this body (RUE-2590).
        if let crate::SemanticImportType::AnonymousNominal(identity) = ty
            && !self.is_local_anonymous(resolved)
        {
            self.install_provider_anonymous_methods(identity, resolved)?;
        }
        Some(resolved)
    }

    fn materialize_durable_const_value(
        &mut self,
        value: &crate::SemanticImportConstValue<K, M>,
    ) -> Option<ConstValue> {
        use crate::SemanticImportConstValue as V;
        if matches!(value, V::Aggregate(_))
            && !crate::semantic_import_const_value_within_limits(value)
        {
            return None;
        }
        Some(match value {
            V::Integer(value) => ConstValue::Integer(*value),
            V::Bool(value) => ConstValue::Bool(*value),
            V::Type(ty) => ConstValue::Type(self.materialize_durable_type(ty)?),
            V::Function(definition) => ConstValue::Function(
                self.intern_name(&self.source.definition_name(definition)?)?
                    .into(),
            ),
            V::Unit => ConstValue::Unit,
            V::String(value) => ConstValue::String(self.intern_name(value.as_ref())?.into()),
            V::Float(value) => ConstValue::Float(self.intern_name(value.as_ref())?.into()),
            V::Aggregate(value) => {
                let ty = self.materialize_durable_type(&value.ty)?;
                let kind = match &value.kind {
                    crate::SemanticImportAggregateKind::Struct(values) => {
                        crate::sema::ConstAggregateKind::Struct(
                            values
                                .iter()
                                .map(|v| self.materialize_durable_const_value(v))
                                .collect::<Option<Vec<_>>>()?
                                .into(),
                        )
                    }
                    crate::SemanticImportAggregateKind::Array(values) => {
                        crate::sema::ConstAggregateKind::Array(
                            values
                                .iter()
                                .map(|v| self.materialize_durable_const_value(v))
                                .collect::<Option<Vec<_>>>()?
                                .into(),
                        )
                    }
                    crate::SemanticImportAggregateKind::Enum { variant, payload } => {
                        crate::sema::ConstAggregateKind::Enum {
                            variant: *variant,
                            payload: payload
                                .iter()
                                .map(|v| self.materialize_durable_const_value(v))
                                .collect::<Option<Vec<_>>>()?
                                .into(),
                        }
                    }
                };
                crate::sema::register_comptime_aggregate(crate::sema::ConstAggregate { ty, kind })?
            }
        })
    }

    fn produced_anonymous_nominals(
        &self,
        initial: &AHashSet<super::anon_structs::IssuedAnonymousNominalKey>,
    ) -> Result<Arc<[crate::SemanticProducedAnonymousNominal]>, crate::SemanticBodyExportFailure>
    {
        self.anonymous_nominal_exports(|_, identity| !initial.contains(identity))
    }

    /// The export of every anonymous nominal this body holds that `include`
    /// selects, as [`Self::produced_anonymous_nominals`] publishes it.
    fn anonymous_nominal_exports(
        &self,
        include: impl Fn(Type, &super::anon_structs::IssuedAnonymousNominalKey) -> bool,
    ) -> Result<Arc<[crate::SemanticProducedAnonymousNominal]>, crate::SemanticBodyExportFailure>
    {
        fn mode(value: RirParamMode) -> crate::SemanticParameterMode {
            match value {
                RirParamMode::Normal => crate::SemanticParameterMode::Value,
                RirParamMode::Borrow => crate::SemanticParameterMode::Borrow,
                RirParamMode::Inout => crate::SemanticParameterMode::Inout,
            }
        }
        fn method_type<P, S, K, M>(
            host: &ProviderBodyHost<'_, P, S, K, M>,
            ty: &super::AnonMethodType,
            owner: &super::anon_structs::IssuedAnonymousNominalKey,
        ) -> Result<crate::SemanticProducedAnonymousMethodType, crate::SemanticBodyExportFailure>
        where
            P: BodyFactProvider,
            S: DurableNominalSource<K, M>
                + DurableAnonymousSource<K, M>
                + DurableCallableSource<K, M>
                + DurableConstSource<K, M>
                + DurableBodyLookupSource<K, M>,
            K: Clone + Eq + Hash + Ord,
            M: Clone + Eq + Hash + Ord,
        {
            fn concrete<P, S, K, M>(
                host: &ProviderBodyHost<'_, P, S, K, M>,
                ty: &super::AnonMethodType,
                owner: &super::anon_structs::IssuedAnonymousNominalKey,
            ) -> Result<
                TypeInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
                crate::SemanticBodyExportFailure,
            >
            where
                P: BodyFactProvider,
                S: DurableNominalSource<K, M>
                    + DurableAnonymousSource<K, M>
                    + DurableCallableSource<K, M>
                    + DurableConstSource<K, M>
                    + DurableBodyLookupSource<K, M>,
                K: Clone + Eq + Hash + Ord,
                M: Clone + Eq + Hash + Ord,
            {
                Ok(match ty {
                    super::AnonMethodType::SelfType => TypeInstanceKey::Nominal(
                        crate::NominalInstanceKey::Anonymous(Node::new(owner.clone())),
                    ),
                    super::AnonMethodType::Concrete(ty) => host.canonical_type_instance(*ty)?,
                    super::AnonMethodType::Syntax(_) => {
                        return Err(crate::SemanticBodyExportFailure::UnsupportedType);
                    }
                })
            }
            Ok(match ty {
                super::AnonMethodType::SelfType => {
                    crate::SemanticProducedAnonymousMethodType::SelfType
                }
                _ => {
                    crate::SemanticProducedAnonymousMethodType::Concrete(concrete(host, ty, owner)?)
                }
            })
        }

        let identities = self
            .canonical_anonymous_types
            .iter()
            .filter(|(ty, identity)| include(**ty, identity))
            .map(|(ty, identity)| (*ty, identity.clone()))
            .collect::<Vec<_>>();
        let mut bindings: AHashMap<
            super::anon_structs::IssuedAnonymousNominalKey,
            Option<Arc<str>>,
        > = AHashMap::new();
        for (ty, identity) in &identities {
            let canonical = identity.with_canonical_producer().into_owned();
            let binding = self
                .anon_bindings
                .get(&canonical)
                .map(|(binding, _)| binding.clone())
                .or_else(|| {
                    self.durable_anonymous_types
                        .get(ty)
                        .and_then(|identity| self.source.anonymous_binding(identity))
                });
            let slot = bindings.entry(canonical).or_insert(None);
            if slot.is_none() {
                *slot = binding;
            }
        }
        let exports = identities.into_iter().map(|(ty, identity)| {
            let (shape, type_captures, value_captures) = match ty.kind() {
                TypeKind::Struct(struct_id) => {
                    let definition = self.type_pool.struct_def(struct_id);
                    let fields = definition
                        .fields
                        .iter()
                        .map(|field| {
                            Ok((
                                Arc::from(field.name.as_str()),
                                self.canonical_type_instance(field.ty)?,
                            ))
                        })
                        .collect::<Result<Vec<_>, crate::SemanticBodyExportFailure>>()?;
                    let methods = self
                        .anon_struct_method_sigs
                        .get(&struct_id)
                        .into_iter()
                        .flat_map(|methods| methods.iter())
                        .map(|method| {
                            Ok(crate::SemanticProducedAnonymousMethodSignature {
                                name: Arc::from(self.interner.resolve(&method.name)),
                                has_self: method.has_self,
                                self_mode: mode(method.self_mode),
                                returns_borrow: method.returns_borrow,
                                returns_inout: method.returns_inout,
                                parameters: method
                                    .param_types
                                    .iter()
                                    .zip(&method.param_modes)
                                    .zip(&method.param_comptime)
                                    .map(|((ty, parameter_mode), comptime)| {
                                        Ok((
                                            method_type(self, ty, &identity)?,
                                            mode(*parameter_mode),
                                            *comptime,
                                        ))
                                    })
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into(),
                                result: method_type(self, &method.return_type, &identity)?,
                            })
                        })
                        .collect::<Result<Vec<_>, crate::SemanticBodyExportFailure>>()?;
                    let mut type_captures: Vec<(
                        Arc<str>,
                        TypeInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
                    )> = self
                        .anon_struct_type_subst
                        .get(&struct_id)
                        .into_iter()
                        .flat_map(|captures| captures.iter())
                        .map(|(name, ty)| {
                            Ok((
                                Arc::from(self.interner.resolve(name)),
                                self.canonical_type_instance(*ty)?,
                            ))
                        })
                        .collect::<Result<Vec<_>, crate::SemanticBodyExportFailure>>()?;
                    type_captures.sort_by(|left, right| left.0.cmp(&right.0));
                    let mut value_captures: Vec<(
                        Arc<str>,
                        CanonicalArgumentValue<SemanticDefinitionToken, SemanticModuleToken>,
                    )> = self
                        .anon_struct_captured_values
                        .get(&struct_id)
                        .into_iter()
                        .flat_map(|captures| captures.iter())
                        .map(|(name, value)| {
                            Ok((
                                Arc::from(self.interner.resolve(name)),
                                self.canonical_argument_value(value.clone())?,
                            ))
                        })
                        .collect::<Result<Vec<_>, crate::SemanticBodyExportFailure>>()?;
                    value_captures.sort_by(|left, right| left.0.cmp(&right.0));
                    let (thread_bound, unchecked_transfer_reason) = self
                        .anon_transfer_metadata(struct_id)
                        .or_else(|| {
                            self.durable_anonymous_types
                                .get(&ty)
                                .and_then(|identity| self.source.anonymous_shape(identity))
                                .and_then(|shape| match shape {
                                    crate::DurableAnonymousShape::Struct {
                                        thread_bound,
                                        unchecked_transfer_reason,
                                        ..
                                    } => Some((thread_bound, unchecked_transfer_reason)),
                                    crate::DurableAnonymousShape::Enum { .. } => None,
                                })
                        })
                        .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                    (
                        crate::SemanticProducedAnonymousNominalShape::Struct {
                            fields: fields.into(),
                            methods: methods.into(),
                            thread_bound,
                            unchecked_transfer_reason,
                        },
                        type_captures,
                        value_captures,
                    )
                }
                TypeKind::Enum(enum_id) => {
                    let definition = self.type_pool.enum_def(enum_id);
                    let variants = definition
                        .variants
                        .iter()
                        .enumerate()
                        .map(|(index, name)| {
                            Ok((
                                name.clone(),
                                definition
                                    .variant_payload(index)
                                    .iter()
                                    .map(|ty| self.canonical_type_instance(*ty))
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into(),
                            ))
                        })
                        .collect::<Result<Vec<_>, crate::SemanticBodyExportFailure>>()?;
                    (
                        crate::SemanticProducedAnonymousNominalShape::Enum {
                            variants: variants.into(),
                        },
                        Vec::new(),
                        Vec::new(),
                    )
                }
                _ => return Err(crate::SemanticBodyExportFailure::UnsupportedType),
            };
            // One binding per canonical identity, whichever live type
            // aliases it, so the exact-equality dedup below never splits an
            // identity over this presentation field.
            let binding = bindings
                .get(identity.with_canonical_producer().as_ref())
                .cloned()
                .flatten();
            Ok(crate::SemanticProducedAnonymousNominal {
                identity,
                shape,
                type_captures: type_captures.into(),
                value_captures: value_captures.into(),
                binding,
            })
        });
        super::anon_structs::collect_anonymous_exports(exports)
    }

    fn install_provider_anonymous_methods(
        &mut self,
        identity: &crate::AnonymousNominalKey<K, M>,
        owner_type: Type,
    ) -> Option<()> {
        let issued_identity = self.register_and_issue_anonymous_identity(identity)?;
        self.install_provider_anonymous_methods_with_issued(identity, owner_type, issued_identity)
    }

    fn install_provider_anonymous_methods_with_issued(
        &mut self,
        identity: &crate::AnonymousNominalKey<K, M>,
        owner_type: Type,
        issued_identity: super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<()> {
        self.endpoint
            .register_anonymous_nominal(issued_identity.clone(), identity.clone());
        self.canonical_anonymous_types
            .insert(owner_type, issued_identity.clone());
        self.durable_anonymous_types
            .insert(owner_type, identity.clone());
        if let Some(struct_id) = owner_type.as_struct() {
            self.install_anon_transfer_metadata(struct_id, identity);
        }
        if let Some(enum_id) = owner_type.as_enum() {
            self.anon_enum_identities.insert(issued_identity, enum_id);
            return Some(());
        }
        let Some(struct_id) = owner_type.as_struct() else {
            return Some(());
        };
        self.anon_struct_identities
            .insert(issued_identity.clone(), struct_id);
        let methods = self.source.anonymous_methods(identity);
        if methods.is_empty() {
            return Some(());
        }
        let mut infos = Vec::with_capacity(methods.len());
        let mut signatures = Vec::with_capacity(methods.len());
        let owner_name = self.member_callable_owner(struct_id);
        let owner_symbol = self.member_callable_owner_symbol(&owner_name);
        for method in methods {
            let resolve = |ty: &crate::DurableAnonymousMethodType<K, M>| {
                Some(match ty {
                    crate::DurableAnonymousMethodType::SelfType => owner_type,
                    crate::DurableAnonymousMethodType::Concrete(ty) => self
                        .state
                        .identity_context()
                        .pool_mut()?
                        .resolve_provider_type(ty)
                        .ok()?,
                })
            };
            let parameter_types = method
                .parameters
                .iter()
                .map(|(ty, _, _)| resolve(ty))
                .collect::<Option<Vec<_>>>()?;
            let return_type = resolve(&method.result)?;
            let name = self.intern_name(method.name.as_ref())?;
            let callable = self.member_callable_symbol_for_issued_owner(
                owner_symbol,
                &owner_name,
                name,
                &method.name,
                method.has_self,
            )?;
            let kind =
                if crate::drop_glue::is_anonymous_destructor(method.name.as_ref(), method.has_self)
                {
                    crate::AnonymousMemberKind::Destructor
                } else if method.has_self {
                    crate::AnonymousMemberKind::Method
                } else {
                    crate::AnonymousMemberKind::AssociatedFunction
                };
            self.anonymous_function_identities.borrow_mut().insert(
                callable,
                FunctionInstanceKey::AnonymousMember {
                    owner: Node::new(TypeInstanceKey::Nominal(
                        crate::NominalInstanceKey::Anonymous(Node::new(issued_identity.clone())),
                    )),
                    member: crate::AnonymousMemberKey {
                        kind,
                        name: method.name.clone(),
                    },
                },
            );
            // Comptime type expressions may be reduced once during inference
            // and again during instruction analysis. The exact anonymous
            // identity joins both reads, so its callable overlay is idempotent.
            if self.endpoint.method_info(struct_id, name).is_some() {
                continue;
            }
            let parameter_names = (0..parameter_types.len())
                .map(|index| {
                    intern_synthetic_argument_name_in_space(self.state.symbol_space(), index)
                })
                .collect::<Option<Vec<_>>>()?;
            let params = self.state.allocate_params(
                parameter_names,
                parameter_types.iter().copied(),
                method.parameters.iter().map(|(_, mode, _)| *mode),
                method.parameters.iter().map(|(_, _, comptime)| *comptime),
            );
            let returns_borrow = method.returns_borrow;
            let returns_inout = method.returns_inout;
            let trusted_std_accessor = self
                .source
                .anonymous_definition_module(identity)
                .is_some_and(|module| self.source.module_is_trusted_standard_library(&module));
            // Consumer analysis needs only the signature. The producer-owned
            // anonymous-member transaction later lowers and analyzes the exact
            // body fragment; these locators are therefore deliberately opaque
            // compatibility fields in MethodInfo and are never followed here.
            infos.push((
                (struct_id, name),
                MethodCallInfo {
                    struct_type: owner_type,
                    has_self: method.has_self,
                    self_mode: method.self_mode,
                    params,
                    return_type,
                    returns_borrow: trusted_std_accessor && returns_borrow,
                    returns_inout: trusted_std_accessor && returns_inout,
                },
            ));
            signatures.push(super::AnonMethodSig {
                name,
                has_self: method.has_self,
                self_mode: method.self_mode,
                returns_borrow,
                returns_inout,
                param_types: parameter_types
                    .into_iter()
                    .map(super::AnonMethodType::Concrete)
                    .collect(),
                param_modes: method.parameters.iter().map(|(_, mode, _)| *mode).collect(),
                param_comptime: method
                    .parameters
                    .iter()
                    .map(|(_, _, comptime)| *comptime)
                    .collect(),
                return_type: super::AnonMethodType::Concrete(return_type),
            });
        }
        self.anonymous_methods.borrow_mut().extend(infos);
        if !signatures.is_empty() {
            self.anon_struct_method_sigs.insert(struct_id, signatures);
        }
        self.anonymous_struct_ids.insert(struct_id);
        Some(())
    }

    fn register_provider_anonymous_method_endpoints(
        &self,
        identity: &crate::AnonymousNominalKey<K, M>,
        owner_type: Type,
    ) -> Option<()> {
        let issued_identity = self.issue_consulted_anonymous_identity(identity)?;
        self.register_provider_anonymous_method_endpoints_with_issued(
            identity,
            owner_type,
            issued_identity,
        )
    }

    fn register_provider_anonymous_method_endpoints_with_issued(
        &self,
        identity: &crate::AnonymousNominalKey<K, M>,
        owner_type: Type,
        issued_identity: super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<()> {
        if self
            .anonymous_method_registrations
            .borrow()
            .contains(&owner_type)
        {
            return Some(());
        }
        let result = self.register_provider_anonymous_method_endpoints_inner(
            identity,
            owner_type,
            issued_identity,
        );
        if result.is_some() {
            self.anonymous_method_registrations
                .borrow_mut()
                .insert(owner_type);
        }
        result
    }

    fn register_provider_anonymous_method_endpoints_inner(
        &self,
        identity: &crate::AnonymousNominalKey<K, M>,
        owner_type: Type,
        issued_identity: super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<()> {
        let Some(struct_id) = owner_type.as_struct() else {
            return Some(());
        };
        let methods = self.source.anonymous_methods(identity);
        if methods.is_empty() {
            return Some(());
        }
        self.anonymous_function_identities
            .borrow_mut()
            .reserve(methods.len());
        self.anonymous_methods.borrow_mut().reserve(methods.len());
        let owner_name = self.member_callable_owner(struct_id);
        let owner_symbol = self.member_callable_owner_symbol(&owner_name);
        let trusted_std_accessor_owner = self
            .source
            .anonymous_definition_module(identity)
            .is_some_and(|module| self.source.module_is_trusted_standard_library(&module));
        for method in methods {
            let name = self.intern_name(method.name.as_ref())?;
            let callable = self.member_callable_symbol_for_issued_owner(
                owner_symbol,
                &owner_name,
                name,
                &method.name,
                method.has_self,
            )?;
            let kind =
                if crate::drop_glue::is_anonymous_destructor(method.name.as_ref(), method.has_self)
                {
                    crate::AnonymousMemberKind::Destructor
                } else if method.has_self {
                    crate::AnonymousMemberKind::Method
                } else {
                    crate::AnonymousMemberKind::AssociatedFunction
                };
            self.anonymous_function_identities.borrow_mut().insert(
                callable,
                FunctionInstanceKey::AnonymousMember {
                    owner: Node::new(TypeInstanceKey::Nominal(
                        crate::NominalInstanceKey::Anonymous(Node::new(issued_identity.clone())),
                    )),
                    member: crate::AnonymousMemberKey {
                        kind,
                        name: method.name.clone(),
                    },
                },
            );
            if self.endpoint.method_info(struct_id, name).is_some() {
                continue;
            }
            let parameter_names = (0..method.parameters.len())
                .map(|index| {
                    intern_synthetic_argument_name_in_space(self.state.symbol_space(), index)
                })
                .collect::<Option<Vec<_>>>()?;
            self.anonymous_methods.borrow_mut().insert(
                (struct_id, name),
                MethodCallInfo {
                    struct_type: owner_type,
                    has_self: method.has_self,
                    self_mode: method.self_mode,
                    // Anonymous accessors remain forbidden for user types.
                    // The durable std owner identity is the narrow exception,
                    // and its second-class result mode must survive every
                    // provider endpoint just like the direct declaration path.
                    returns_borrow: trusted_std_accessor_owner && method.returns_borrow,
                    returns_inout: trusted_std_accessor_owner && method.returns_inout,
                    params: self.state.allocate_params(
                        parameter_names,
                        method
                            .parameters
                            .iter()
                            .map(|(ty, _, _)| match ty {
                                crate::DurableAnonymousMethodType::SelfType => Some(owner_type),
                                crate::DurableAnonymousMethodType::Concrete(ty) => self
                                    .state
                                    .identity_context()
                                    .pool_mut()?
                                    .resolve_provider_type(ty)
                                    .ok(),
                            })
                            .collect::<Option<Vec<_>>>()?,
                        method.parameters.iter().map(|(_, mode, _)| *mode),
                        method.parameters.iter().map(|(_, _, comptime)| *comptime),
                    ),
                    return_type: match &method.result {
                        crate::DurableAnonymousMethodType::SelfType => owner_type,
                        crate::DurableAnonymousMethodType::Concrete(ty) => self
                            .state
                            .identity_context()
                            .pool_mut()?
                            .resolve_provider_type(ty)
                            .ok()?,
                    },
                },
            );
        }
        Some(())
    }

    fn materialize_argument_value(
        &mut self,
        value: &CanonicalArgumentValue<K, M>,
    ) -> Result<ConstValue, crate::SemanticBodyExportFailure> {
        // Canonical arguments can arrive from another query epoch. Reject
        // excessive values before resolving types, interning strings, or
        // recursively allocating local children.
        if !value.within_resource_limits() {
            return Err(crate::SemanticBodyExportFailure::MissingStableIdentity);
        }
        self.materialize_bounded_argument_value(value)
    }

    fn materialize_bounded_argument_value(
        &mut self,
        value: &CanonicalArgumentValue<K, M>,
    ) -> Result<ConstValue, crate::SemanticBodyExportFailure> {
        Ok(match value {
            CanonicalArgumentValue::Integer(value) => ConstValue::Integer(*value),
            CanonicalArgumentValue::Bool(value) => ConstValue::Bool(*value),
            CanonicalArgumentValue::Type(ty) => {
                ConstValue::Type(self.materialize_type_instance(ty)?)
            }
            CanonicalArgumentValue::Unit => ConstValue::Unit,
            CanonicalArgumentValue::String(value) => ConstValue::String(
                self.intern_name(value.as_ref())
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?
                    .into(),
            ),
            CanonicalArgumentValue::Float(value) => ConstValue::Float(
                self.intern_name(value.as_ref())
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?
                    .into(),
            ),
            CanonicalArgumentValue::Function(function) => {
                let FunctionInstanceKey::Definition(definition) = function.as_ref() else {
                    return Err(crate::SemanticBodyExportFailure::MissingStableIdentity);
                };
                let name = self
                    .source
                    .definition_name(definition)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                let symbol = self
                    .intern_name(&name)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                let token = self
                    .endpoint
                    .register_function(definition.clone(), self.owner_file, &name)
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                self.function_tokens
                    .borrow_mut()
                    .insert(symbol, (token, definition.clone()));
                ConstValue::Function(symbol.into())
            }
            CanonicalArgumentValue::Aggregate(value) => {
                let ty = self.materialize_type_instance(&value.ty)?;
                let kind = match &value.kind {
                    crate::CanonicalAggregateKind::Struct(values) => {
                        crate::sema::ConstAggregateKind::Struct(
                            values
                                .iter()
                                .map(|v| self.materialize_bounded_argument_value(v))
                                .collect::<Result<Vec<_>, _>>()?
                                .into(),
                        )
                    }
                    crate::CanonicalAggregateKind::Array(values) => {
                        crate::sema::ConstAggregateKind::Array(
                            values
                                .iter()
                                .map(|v| self.materialize_bounded_argument_value(v))
                                .collect::<Result<Vec<_>, _>>()?
                                .into(),
                        )
                    }
                    crate::CanonicalAggregateKind::Enum { variant, payload } => {
                        crate::sema::ConstAggregateKind::Enum {
                            variant: *variant,
                            payload: payload
                                .iter()
                                .map(|v| self.materialize_bounded_argument_value(v))
                                .collect::<Result<Vec<_>, _>>()?
                                .into(),
                        }
                    }
                };
                crate::sema::register_comptime_aggregate(crate::sema::ConstAggregate { ty, kind })
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?
            }
        })
    }
}

impl<P, S, K, M> BodyEndpointProvider for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn endpoint_name_symbol(&self, name: &str) -> Option<Spur> {
        self.endpoint.endpoint_name_symbol(name)
    }
    fn endpoint_definition_endpoint(
        &self,
        token: SemanticDefinitionToken,
    ) -> Option<crate::SemanticDefinitionEndpoint> {
        self.endpoint.endpoint_definition_endpoint(token)
    }
    fn endpoint_module_endpoint(
        &self,
        token: SemanticModuleToken,
    ) -> Option<crate::SemanticModuleEndpoint> {
        self.endpoint.endpoint_module_endpoint(token)
    }
    fn endpoint_struct_by_file_name(&self, file: FileId, name: Spur) -> Option<StructId> {
        self.declared_nominal_type_for_symbol(file, name)?
            .as_struct()
    }
    fn endpoint_enum_by_file_name(&self, file: FileId, name: Spur) -> Option<EnumId> {
        self.declared_nominal_type_for_symbol(file, name)?.as_enum()
    }
    fn endpoint_builtin_or_generated_struct(&self, name: Spur) -> Option<StructId> {
        self.endpoint.endpoint_builtin_or_generated_struct(name)
    }
    fn endpoint_generated_struct(&self, name: Spur) -> Option<StructId> {
        self.endpoint.endpoint_generated_struct(name)
    }
    fn endpoint_builtin_enum(&self, name: Spur) -> Option<EnumId> {
        self.endpoint.endpoint_builtin_enum(name)
    }
    fn endpoint_anon_struct(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<StructId> {
        self.endpoint.endpoint_anon_struct(identity)
    }
    fn endpoint_anon_enum(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<EnumId> {
        self.endpoint.endpoint_anon_enum(identity)
    }
    fn endpoint_function_info(&self, name: Spur) -> Option<FunctionInfo> {
        self.endpoint.endpoint_function_info(name)
    }
    fn endpoint_source_function_name(&self, name: Spur) -> Spur {
        self.endpoint.endpoint_source_function_name(name)
    }
    fn endpoint_module_id_for_file(&self, file: u32) -> Option<ModuleId> {
        self.endpoint.endpoint_module_id_for_file(file)
    }
    fn endpoint_module_is_trusted_standard_library(&self, module: ModuleId) -> bool {
        self.endpoint
            .endpoint_module_is_trusted_standard_library(module)
    }
    fn endpoint_file_is_trusted_standard_library(&self, file: u32) -> bool {
        if FileId::new(file) == self.owner_file {
            return self
                .source
                .definition_module(&self.key)
                .is_some_and(|module| self.source.module_is_trusted_standard_library(&module));
        }
        self.endpoint_module_id_for_file(file)
            .is_some_and(|module| self.endpoint_module_is_trusted_standard_library(module))
    }
    fn endpoint_intern_array(&self, element: Type, len: u64) -> Option<Type> {
        self.type_pool.try_intern_array(element, len).ok()
    }
    fn endpoint_intern_ptr_const(&self, pointee: Type) -> Option<Type> {
        self.type_pool.try_intern_ptr_const(pointee).ok()
    }
    fn endpoint_intern_ptr_mut(&self, pointee: Type) -> Option<Type> {
        self.type_pool.try_intern_ptr_mut(pointee).ok()
    }

    fn endpoint_intern_function(&self, def: crate::FunctionTypeDef) -> Option<Type> {
        self.type_pool.try_intern_function(def).ok()
    }
}

impl<P, S, K, M> CallResolutionFacts for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn call_function_info(&self, name: Spur) -> Option<FunctionCallInfo> {
        self.function_info_for_symbol(name)
    }
    fn call_source_function_name(&self, name: Spur) -> Spur {
        self.endpoint.endpoint_source_function_name(name)
    }
    fn call_resolve_function_name_local(&self, name: Spur, file: FileId) -> Option<Spur> {
        self.function_for_file_symbol(file, name)
    }
    fn call_resolve_const_info_in_file(&self, name: Spur, file: FileId) -> Option<ConstInfo> {
        self.const_info_for_symbol(file, name)
    }
    fn call_value_const(&self, file: FileId, name: Spur) -> Option<ConstInfo> {
        self.const_info_for_symbol(file, name)
    }
    fn call_module_binding(&self, file: FileId, name: Spur) -> Option<ConstInfo> {
        self.module_binding_for_symbol(file, name)
    }
    fn call_method_info(&self, struct_id: StructId, name: Spur) -> Option<MethodCallInfo> {
        self.method_info_for_symbol(struct_id, name)
    }
    fn call_module_def(&self, module: ModuleId) -> ModuleDef {
        self.calls
            .module_def(module)
            .expect("provider body module must be registered before use")
    }
}

impl<P, S, K, M> AggregateFactsTrait for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn aggregate_value_const(&self, file: FileId, name: Spur) -> Option<ConstInfo> {
        self.const_info_for_symbol(file, name)
    }
    fn aggregate_module_binding(&self, file: FileId, name: Spur) -> Option<ConstInfo> {
        self.module_binding_for_symbol(file, name)
    }
    fn aggregate_struct_in_file(&self, file: FileId, name: Spur) -> Option<StructId> {
        self.declared_nominal_type_for_symbol(file, name)?
            .as_struct()
    }
    fn aggregate_enum_in_file(&self, file: FileId, name: Spur) -> Option<EnumId> {
        self.declared_nominal_type_for_symbol(file, name)?.as_enum()
    }
    fn aggregate_primitive_type(&self, name: Spur) -> Option<Type> {
        Type::from_primitive_name(self.interner.resolve(&name))
    }
    fn aggregate_builtin_struct(&self, name: Spur) -> Option<StructId> {
        AggregateFactsTrait::aggregate_builtin_struct(&self.aggregate, name)
    }
    fn aggregate_builtin_enum(&self, name: Spur) -> Option<EnumId> {
        AggregateFactsTrait::aggregate_builtin_enum(&self.aggregate, name)
    }
    fn aggregate_module(
        &self,
        module: ModuleId,
    ) -> super::aggregate_resolution::AggregateModuleFact {
        AggregateFactsTrait::aggregate_module(&self.aggregate, module)
    }
    fn aggregate_file_path(&self, file: FileId) -> Option<&str> {
        AggregateFactsTrait::aggregate_file_path(&self.aggregate, file)
    }
    fn aggregate_source_path(&self, span: Span) -> Option<&str> {
        AggregateFactsTrait::aggregate_source_path(&self.aggregate, span)
    }
    fn aggregate_visibility_domain(&self, file: FileId) -> crate::SemanticVisibilityDomain {
        self.source.visibility_domain(file).unwrap_or_else(|| {
            AggregateFactsTrait::aggregate_visibility_domain(&self.aggregate, file)
        })
    }
}

fn provider_infer_type(pool: &TypeInternPool, ty: Type) -> crate::inference::InferType {
    match ty.kind() {
        TypeKind::Array(id) => {
            let (element, length) = pool.array_def(id);
            crate::inference::InferType::Array {
                element: Box::new(provider_infer_type(pool, element)),
                length,
            }
        }
        _ => crate::inference::InferType::Concrete(ty),
    }
}

impl<P, S, K, M> InferenceFactSource for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn inference_generated_nominal_overlays(&self) -> InferenceGeneratedNominalOverlays {
        let mut builtin_struct_types = AHashMap::new();
        let mut struct_types_by_file = AHashMap::new();
        for (name, id) in &self.generated_structs {
            let def = self.type_pool.struct_def(*id);
            if def.is_builtin {
                builtin_struct_types.insert(*name, Type::new_struct(*id));
            }
            struct_types_by_file.insert((def.file_id, *name), Type::new_struct(*id));
        }
        let mut enum_types_by_file = AHashMap::new();
        for (name, id) in &self.generated_enums {
            let def = self.type_pool.enum_def(*id);
            enum_types_by_file.insert((def.file_id, *name), Type::new_enum(*id));
        }
        InferenceGeneratedNominalOverlays {
            builtin_struct_types,
            struct_types_by_file,
            enum_types_by_file,
        }
    }
    fn uncached_function_sig(&self, name: Spur) -> Option<FunctionSig> {
        let info = self.function_info_for_symbol(name)?;
        let params = self.state.param_data(info.params);
        let param_type_syntax = (0..params.types().len())
            .map(|index| <Self as DeclarationFacts>::function_param_type_syntax(self, &info, index))
            .collect();
        let return_type_syntax =
            <Self as DeclarationFacts>::function_return_type_syntax(self, &info);
        let signature_file = <Self as DeclarationFacts>::function_signature_root_file(self, &info)
            .unwrap_or(info.file_id);
        let param_comptime_type = self
            .durable_comptime_type_flags
            .borrow()
            .get(&info.params)
            .cloned()
            .unwrap_or_else(|| {
                params
                    .types()
                    .iter()
                    .map(|ty| *ty == Type::COMPTIME_TYPE)
                    .collect()
            });
        Some(FunctionSig {
            param_types: params
                .types()
                .iter()
                .map(|ty| provider_infer_type(&self.type_pool, *ty))
                .collect(),
            return_type: provider_infer_type(&self.type_pool, info.return_type),
            is_generic: info.is_generic,
            param_modes: params.modes().to_vec(),
            param_comptime: params.comptime().to_vec(),
            param_comptime_type,
            param_names: params.names().to_vec(),
            param_type_syntax,
            return_type_syntax,
            signature_file,
        })
    }
    fn uncached_method_sig(&self, key: (StructId, Spur)) -> Option<MethodSig> {
        let Some(info) = self.method_info_for_symbol(key.0, key.1) else {
            return self.local_anonymous_method_sig(key);
        };
        let params = self.state.param_data(info.params);
        Some(MethodSig {
            struct_type: info.struct_type,
            has_self: info.has_self,
            param_types: params
                .types()
                .iter()
                .map(|ty| provider_infer_type(&self.type_pool, *ty))
                .collect(),
            param_modes: params.modes().to_vec(),
            return_type: provider_infer_type(&self.type_pool, info.return_type),
        })
    }
    fn inference_builtin_struct_type(&self, name: Spur) -> Option<Type> {
        self.endpoint
            .endpoint_builtin_or_generated_struct(name)
            .map(Type::new_struct)
    }
    fn inference_struct_type_by_file(&self, key: (FileId, Spur)) -> Option<Type> {
        // An interface shell is not a type (spec 6.8:18): inference gets no
        // hint for it, and the annotation's ordinary resolution reports it.
        self.nominal_type_for_symbol(key.0, key.1).filter(|ty| {
            ty.as_struct()
                .is_some_and(|id| !self.type_pool.is_struct_interface(id))
        })
    }
    fn inference_builtin_enum_type(&self, name: Spur) -> Option<Type> {
        self.endpoint
            .endpoint_builtin_enum(name)
            .map(Type::new_enum)
    }
    fn inference_enum_type_by_file(&self, key: (FileId, Spur)) -> Option<Type> {
        self.declared_nominal_type_for_symbol(key.0, key.1)
            .filter(|ty| ty.as_enum().is_some())
    }
    fn inference_nominal_type_accessible(&self, accessing_file: FileId, ty: Type) -> bool {
        let (defining_file, is_pub) = if let Some(id) = ty.as_struct() {
            let def = self.type_pool.struct_def(id);
            (def.file_id, def.is_pub)
        } else if let Some(id) = ty.as_enum() {
            let def = self.type_pool.enum_def(id);
            (def.file_id, def.is_pub)
        } else {
            return false;
        };
        crate::sema::aggregate_resolution::is_accessible(
            self,
            accessing_file,
            defining_file,
            is_pub,
        )
    }
    fn inference_const_type(&self, key: (FileId, Spur)) -> Option<Type> {
        self.call_value_const(key.0, key.1)
            .map(|info| match info.value {
                ConstValue::Type(_) => Type::COMPTIME_TYPE,
                _ => info.ty,
            })
    }
    fn inference_const_type_alias(&self, key: (FileId, Spur)) -> Option<Type> {
        self.call_value_const(key.0, key.1)
            .and_then(|info| match info.value {
                ConstValue::Type(ty) => Some(ty),
                _ => None,
            })
    }
    fn inference_const_value(&self, key: (FileId, Spur)) -> Option<i128> {
        self.call_value_const(key.0, key.1)
            .and_then(|info| info.value.as_int_value())
    }
    fn inference_const_function_alias(&self, key: (FileId, Spur)) -> Option<Spur> {
        self.call_value_const(key.0, key.1)
            .and_then(|info| info.value.as_function())
            .map(SymbolHandle::spur)
    }
    fn inference_module_binding_type(&self, key: (FileId, Spur)) -> Option<Type> {
        self.call_module_binding(key.0, key.1).map(|info| info.ty)
    }
    fn inference_module_file_id(&self, module: ModuleId) -> Option<FileId> {
        self.calls.module_def(module).map(|def| def.file_id)
    }
    fn inference_function_by_file(&self, key: (FileId, Spur)) -> Option<Spur> {
        self.function_for_file_symbol(key.0, key.1)
    }
    fn inference_import_module(&self, import_path: &str) -> Option<ModuleId> {
        // Compiler preflight already accepted every `@import` site, so the
        // span only matters for an error inference discards: semantic
        // analysis resolves the same site again and owns its diagnostic.
        DeclarationFacts::resolve_canonical_import(self, import_path, Span::default()).ok()
    }
}

impl<P, S, K, M> TypeSyntaxHost for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn type_syntax_symbol(&mut self, name: &str) -> Spur {
        self.state.symbol_space().try_intern(name).expect(
            "type-syntax symbol interning must succeed before this infallible legacy boundary",
        )
    }

    fn type_syntax_symbol_text(&self, symbol: Spur) -> String {
        self.interner.resolve(&symbol).to_owned()
    }

    fn type_syntax_module_binding(
        &mut self,
        authority: TypeRootAuthority,
        module: Option<ModuleId>,
        name: Spur,
    ) -> CompileResult<Option<crate::SemanticModuleBinding<ModuleId, FileId>>> {
        let file = module
            .and_then(|module| {
                self.calls
                    .module_def(module)
                    .map(|definition| definition.file_id)
            })
            .unwrap_or_else(|| authority.file());
        let Some(binding) = self.module_binding_for_symbol(file, name) else {
            return Ok(None);
        };
        let Some(target) = binding.ty.as_module() else {
            return Ok(None);
        };
        let defining_file = binding.span.file_id;
        let defining_path = self
            .source
            .source_path(defining_file)
            .unwrap_or_else(|| Arc::from("<unknown>"));
        Ok(Some(crate::SemanticModuleBinding {
            target,
            site: defining_file,
            is_public: binding.is_pub,
            defining_domain: crate::SemanticVisibilityDomain::from_file_path(Some(
                defining_path.as_ref(),
            )),
            defining_file: defining_path,
        }))
    }

    fn type_syntax_module_display_name(&self, module: ModuleId) -> Arc<str> {
        self.calls
            .module_def(module)
            .map(|definition| Arc::from(crate::module_display_name(&definition.import_path)))
            .unwrap_or_else(|| Arc::from("<unknown module>"))
    }

    fn type_syntax_accessing_domain(
        &self,
        authority: TypeRootAuthority,
    ) -> crate::SemanticVisibilityDomain {
        self.source
            .visibility_domain(authority.file())
            .unwrap_or_else(|| crate::SemanticVisibilityDomain::from_file_path(None))
    }

    fn type_syntax_named_type(
        &mut self,
        authority: TypeRootAuthority,
        module: Option<ModuleId>,
        name: Spur,
        kind: TypeSyntaxNamedKind,
    ) -> CompileResult<Option<crate::SemanticTypeFact<Type, FileId>>> {
        let file = module
            .and_then(|module| {
                self.calls
                    .module_def(module)
                    .map(|definition| definition.file_id)
            })
            .unwrap_or_else(|| authority.file());
        let selected = match kind {
            TypeSyntaxNamedKind::Struct => self
                .declared_nominal_type_for_symbol(file, name)
                .filter(|ty| ty.as_struct().is_some())
                .map(|ty| {
                    let metadata = self
                        .type_pool
                        .struct_metadata(ty.as_struct().expect("checked struct type"))
                        .expect("provider struct type has registered metadata");
                    (ty, metadata.file_id, metadata.is_pub)
                }),
            TypeSyntaxNamedKind::Enum => self
                .declared_nominal_type_for_symbol(file, name)
                .filter(|ty| ty.as_enum().is_some())
                .map(|ty| {
                    let metadata = self
                        .type_pool
                        .enum_metadata(ty.as_enum().expect("checked enum type"))
                        .expect("provider enum type has registered metadata");
                    (ty, metadata.file_id, metadata.is_pub)
                }),
            TypeSyntaxNamedKind::Alias => {
                self.const_info_for_symbol(file, name)
                    .and_then(|info| match info.value {
                        ConstValue::Type(ty) => Some((ty, info.span.file_id, info.is_pub)),
                        _ => None,
                    })
            }
        };
        let Some((value, site, is_public)) = selected else {
            return Ok(None);
        };
        let defining_file = self
            .source
            .source_path(site)
            .unwrap_or_else(|| Arc::from("<unknown>"));
        Ok(Some(crate::SemanticTypeFact {
            value,
            site,
            is_public,
            defining_domain: crate::SemanticVisibilityDomain::from_file_path(Some(
                defining_file.as_ref(),
            )),
            defining_file,
        }))
    }

    fn type_syntax_is_interface(&self, ty: Type) -> bool {
        ty.as_struct()
            .is_some_and(|id| self.type_pool.is_struct_interface(id))
    }

    fn type_syntax_make_str(&mut self, span: Span) -> CompileResult<Type> {
        let name =
            self.state.symbol_space().try_intern("str").expect(
                "builtin str interning must succeed before this infallible legacy boundary",
            );
        self.nominal_type_for_symbol(span.file_id, name)
            .filter(|ty| ty.as_struct().is_some())
            .ok_or_else(|| {
                CompileError::new(rue_error::ErrorKind::UnknownType("str".to_owned()), span)
            })
    }

    fn type_syntax_make_array(
        &mut self,
        element: Type,
        length: u64,
        span: Span,
    ) -> CompileResult<Type> {
        reject_function_child(element, "an array element", span)?;
        self.type_pool
            .try_intern_array(element, length)
            .map_err(|failure| {
                structural_child_error(failure, "array type", "an array element", span)
            })
    }

    fn type_syntax_make_ptr_const(&mut self, pointee: Type, span: Span) -> CompileResult<Type> {
        reject_function_child(pointee, "a pointer pointee", span)?;
        self.type_pool
            .try_intern_ptr_const(pointee)
            .map_err(|failure| {
                structural_child_error(failure, "pointer type", "a pointer pointee", span)
            })
    }

    fn type_syntax_make_ptr_mut(&mut self, pointee: Type, span: Span) -> CompileResult<Type> {
        reject_function_child(pointee, "a pointer pointee", span)?;
        self.type_pool
            .try_intern_ptr_mut(pointee)
            .map_err(|failure| {
                structural_child_error(failure, "pointer type", "a pointer pointee", span)
            })
    }

    fn type_syntax_make_function(
        &mut self,
        params: Vec<(crate::FunctionParamMode, Type)>,
        result: Type,
        span: Span,
    ) -> CompileResult<Type> {
        self.type_pool
            .try_intern_function(crate::FunctionTypeDef {
                params: params
                    .into_iter()
                    .map(|(mode, ty)| crate::FunctionTypeParam { mode, ty })
                    .collect(),
                result,
            })
            .map_err(|failure| {
                // A `fn` type can neither take nor return a type value, which
                // cannot exist at run time (4.14:6); a parameter of such a
                // type says the same (RUE-2420, RUE-2600).
                let kind = match failure {
                    crate::TypeValidationError::ComptimeStructuralChild => {
                        crate::declaration_validation::fn_type_value()
                    }
                    failure => {
                        rue_error::ErrorKind::UnknownType(format!("function type: {failure:?}"))
                    }
                };
                CompileError::new(kind, span)
            })
    }

    fn type_syntax_make_slice(
        &mut self,
        syntax: &str,
        element: Type,
        span: Span,
    ) -> CompileResult<Type> {
        reject_function_child(element, "a slice element", span)?;
        // The view's `ptr` field interns a pointer to `element`, which the
        // pool refuses for a child it cannot hold; refused here, before the
        // view is minted, rather than at that infallible interning.
        self.type_pool
            .validate_structural_child(element)
            .map_err(|failure| {
                structural_child_error(failure, "slice type", "a slice element", span)
            })?;
        let Some(durable) = self.durable_type_from_concrete(element) else {
            // An element holding an anonymous nominal this body produces has
            // no durable form in this body's maps; its durable identity is
            // recovered from the issued one so the view gets its canonical
            // name, and the view is minted over the resolved element, since
            // that nominal may still be being declared (RUE-2579).
            let id = self
                .local_slice_element(element)
                .and_then(|stable| {
                    let name = crate::types::stable_slice_view_name(&stable);
                    self.endpoint.register_generated_slice_of(element, &name)
                })
                .ok_or_else(|| {
                    CompileError::new(rue_error::ErrorKind::UnknownType(syntax.to_owned()), span)
                })?;
            return Ok(Type::new_struct(id));
        };
        // The view is named by its element type, not by `syntax`: `[T]` names a
        // different view at every `T` (RUE-2571).
        let name = crate::types::slice_view_name(
            &durable,
            |key| self.source.definition_symbol_component(key),
            |module| self.source.module_symbol_component(module),
        );
        let id = self
            .endpoint
            .register_generated_slice(&durable, &name)
            .ok_or_else(|| {
                CompileError::new(rue_error::ErrorKind::UnknownType(syntax.to_owned()), span)
            })?;
        Ok(Type::new_struct(id))
    }

    fn type_syntax_make_fixed_str(&mut self, capacity: u64, span: Span) -> CompileResult<Type> {
        let spelling = crate::types::fixed_string_name(capacity);
        let id = self
            .endpoint
            .register_generated_fixed_string(capacity)
            .ok_or_else(|| {
                CompileError::new(rue_error::ErrorKind::UnknownType(spelling.clone()), span)
            })?;
        let name = self
            .interner
            .get(&spelling)
            .expect("generated Str name must be admitted before publication");
        self.generated_structs.insert(name, id);
        Ok(Type::new_struct(id))
    }

    fn type_syntax_record_builtin_call(&mut self) {}

    fn type_syntax_constructor(
        &mut self,
        authority: TypeRootAuthority,
        module: Option<ModuleId>,
        name: Spur,
    ) -> CompileResult<Option<crate::SemanticTypeConstructorHead<Spur, Spur, FileId>>> {
        let file = module
            .and_then(|module| {
                self.calls
                    .module_def(module)
                    .map(|definition| definition.file_id)
            })
            .unwrap_or_else(|| authority.file());
        // A function-valued `const` alias names the same constructor the
        // target's own spelling names, so `Alias(i64)` in type position
        // resolves to one head and one specialization (RUE-2161).
        let (symbol, alias) = match self.function_for_file_symbol(file, name) {
            Some(symbol) => (symbol, None),
            None => {
                let Some(info) = self.const_info_for_symbol(file, name) else {
                    return Ok(None);
                };
                let Some(callee) = info.value.as_function() else {
                    return Ok(None);
                };
                (callee.spur(), Some(info))
            }
        };
        let Some((_, definition)) = self.function_token_for_symbol(symbol) else {
            return Ok(None);
        };
        let Some(signature) = DurableCallableSource::function(&self.source, &definition) else {
            return Ok(None);
        };
        // Visibility follows the name that was written: a `pub` alias
        // re-exports a private constructor and a private alias is rejected as
        // the constant it is (10.4:22, ADR-0026), exactly as expression
        // position already decides it.
        let (site, is_public) = match &alias {
            Some(info) => (info.span.file_id, info.is_pub),
            None => (
                self.source
                    .definition_source(&definition)
                    .map_or(file, |locator| locator.file_id),
                signature.is_public,
            ),
        };
        let defining_file = self
            .source
            .source_path(site)
            .unwrap_or_else(|| Arc::from("<unknown>"));
        let parameters = signature
            .parameters
            .iter()
            .map(|parameter| crate::SemanticTypeConstructorParameter {
                name: self
                    .interner
                    .get(parameter.name.as_ref())
                    .expect("signature parameter names must be admitted before analysis"),
                is_comptime: parameter.is_comptime,
                is_type: parameter.is_type_parameter(),
            })
            .collect::<Vec<_>>();
        Ok(Some(crate::SemanticTypeConstructorHead {
            key: symbol,
            site,
            parameters: parameters.into(),
            returns_type: self.callable_returns_type(&signature, signature.type_syntax.as_ref()),
            is_public,
            defining_domain: crate::SemanticVisibilityDomain::from_file_path(Some(
                defining_file.as_ref(),
            )),
            defining_file,
        }))
    }

    fn type_syntax_reduce_constructor(
        &mut self,
        head: &crate::SemanticTypeConstructorHead<Spur, Spur, FileId>,
        constructor: &str,
        type_arguments: &[(Spur, Type)],
        value_arguments: &[(Spur, ConstValue)],
        span: Span,
    ) -> CompileResult<Option<ConstValue>> {
        for (_, ty) in type_arguments {
            reject_function_child(*ty, "a type argument", span)?;
        }
        let Some((_, definition)) = self.function_token_for_symbol(head.key) else {
            return Ok(None);
        };
        let mut canonical_values: Vec<(Spur, ConstValue)> = Vec::new();
        // Type constructors are calls too.  Their type arguments used to
        // bypass the ordinary call-bound check because the structured type
        // resolver went straight to the durable reduction seam.  Reuse the
        // canonical interface checker while the constructor's concrete
        // arguments and full parameter positions are still available.
        if let Some(function) = self.function_info_for_symbol(head.key) {
            for (index, parameter) in head.parameters.iter().enumerate() {
                if !parameter.is_comptime || !parameter.is_type {
                    continue;
                }
                let Some((_, argument)) = type_arguments
                    .iter()
                    .find(|(name, _)| *name == parameter.name)
                else {
                    continue;
                };
                let bounds = DeclarationFacts::comptime_parameter_bounds(self, &function, index);
                if bounds.is_empty() {
                    continue;
                }
                // `Self` of a local still being declared (`let I = struct {
                // n: Opt(Self) }`) is refused with the declaration path's
                // wording: whether it can satisfy a bound before its
                // declaration completes is not decided (RUE-2620, RUE-2665).
                if self.is_local_anonymous(*argument)
                    && !self.canonical_anonymous_types.contains_key(argument)
                {
                    let bounds = {
                        let mut engine = OrdinaryBodyEngine::new(self);
                        bounds
                            .into_iter()
                            .map(|bound| engine.interface_display_name(bound))
                            .collect::<Vec<_>>()
                            .join(" + ")
                    };
                    let (kind, help) =
                        crate::declaration_validation::bounded_self_under_construction(
                            constructor,
                            self.interner.resolve(&parameter.name),
                            &bounds,
                        );
                    return Err(CompileError::new(kind, span).with_help(help));
                }
                // The application is reported at `span`; the bound it fails
                // is labeled at the constructor that declares it.
                let bound_span = self.source.definition_span(&definition).unwrap_or(span);
                let active = (head.key, index, *argument);
                if !self.active_constructor_bound_checks.insert(active) {
                    return Err(CompileError::new(
                        ErrorKind::ComptimeEvaluationFailed {
                            reason: format!(
                                "recursive interface-bound verification through `{}` is not supported in the interfaces preview",
                                self.interner.resolve(&head.key),
                            ),
                        },
                        span,
                    ));
                }
                let checked = OrdinaryBodyEngine::new(self).check_interface_bounds_at(
                    &function,
                    index,
                    parameter.name,
                    *argument,
                    span,
                    span,
                    bound_span,
                );
                self.active_constructor_bound_checks.remove(&active);
                checked?;
            }
            // The value arguments obey the same contract as at a call
            // expression: kinds, dependent declared types and integer ranges
            // agree with the constructor's parameters. The durable reduction
            // trusts its arguments, so an unchecked `K(300)` at `comptime n:
            // u8`, or an aggregate of the wrong shape bound through a
            // deferred signature type (`-> K(a)`, RUE-2550), used to resolve
            // here and fail only at the specialized signature downstream.
            let callee_types = type_arguments.iter().copied().collect();
            let mut callee_values = value_arguments.iter().cloned().collect();
            // A float argument binds by its value at the parameter's width,
            // as at a call expression, so `Mk(0.1)` and its exact f32 value
            // `Mk(0.10000000149011612)` name one instance (RUE-2403, RUE-2642).
            OrdinaryBodyEngine::new(self).canonicalize_comptime_call_values(
                &function,
                &callee_types,
                &mut callee_values,
                span,
            );
            // Diagnostics name the constructor as the source wrote it
            // (`lib.K`), never by its internal symbol.
            let display = self.intern_name_at(constructor, span)?;
            OrdinaryBodyEngine::new(self).validate_comptime_call_substitutions(
                display,
                &function,
                &callee_types,
                &callee_values,
                span,
            )?;
            canonical_values = value_arguments
                .iter()
                .map(|(name, value)| {
                    (
                        *name,
                        callee_values
                            .get(name)
                            .cloned()
                            .unwrap_or_else(|| value.clone()),
                    )
                })
                .collect();
        }
        let value_arguments: &[(Spur, ConstValue)] = if canonical_values.is_empty() {
            value_arguments
        } else {
            &canonical_values
        };
        let mut durable_types = Vec::with_capacity(type_arguments.len());
        for &(name, value) in type_arguments {
            // An argument naming an anonymous nominal this body produces
            // (`Inner(ptr const Self)`, its struct still being declared) has
            // no durable form in this body's maps, so its identity is
            // recovered from the issued one. A type constructor's body's
            // nominals are published by the comptime evaluation of its call,
            // which the reduction reads. A runtime body publishes its
            // nominals only when its own analysis finishes, so it lends their
            // facts to the reduction instead (RUE-2590).
            let Some(value) = self
                .durable_type_from_concrete(value)
                .or_else(|| self.local_durable_type(value))
            else {
                return Ok(None);
            };
            durable_types.push((Arc::from(self.interner.resolve(&name)), value));
        }
        let mut durable_values = Vec::with_capacity(value_arguments.len());
        for (name, value) in value_arguments {
            let Some(value) = self.durable_value_from_concrete(value.clone()) else {
                return Ok(None);
            };
            durable_values.push((Arc::from(self.interner.resolve(name)), value));
        }
        let outcome = match self.reduce_lending_local_nominals(
            &definition,
            &durable_types,
            &durable_values,
            type_arguments.iter().map(|(_, ty)| *ty),
        ) {
            Some(outcome) => outcome,
            None => self
                .source
                .reduce_comptime_call(&definition, &durable_types, &durable_values),
        };
        let reduced = match outcome {
            DurableComptimeCallOutcome::Reduced(reduced) => reduced,
            DurableComptimeCallOutcome::NotReduced => return Ok(None),
            DurableComptimeCallOutcome::Diagnostic(diagnostic) => {
                return Err(diagnostic.into_compile_error(span));
            }
        };
        let value = match reduced.result {
            crate::SemanticComptimeCallResult::Type(ty) => {
                crate::SemanticImportConstValue::Type(ty)
            }
            crate::SemanticComptimeCallResult::Value(value) => value,
        };
        let materialized = self.materialize_durable_const_value(&value);
        // A constructor that returns the body's own local (`Id(I)`) names no
        // new type; the local keeps its own name.
        if let Some(ConstValue::Type(ty)) = materialized.as_ref()
            && !self.is_local_anonymous(*ty)
        {
            let type_arguments = type_arguments.iter().cloned().collect();
            let value_arguments = value_arguments.iter().cloned().collect();
            OrdinaryBodyEngine::new(self).record_ctor_type_display(
                head.key,
                *ty,
                &type_arguments,
                &value_arguments,
            );
        }
        Ok(materialized)
    }

    fn type_syntax_value_const(&self, file: FileId, name: Spur) -> Option<ConstInfo> {
        self.const_info_for_symbol(file, name)
    }

    fn type_syntax_recover_const(
        &mut self,
        file: FileId,
        name: Spur,
    ) -> CompileResult<Option<ConstValue>> {
        Ok(self
            .const_info_for_symbol(file, name)
            .map(|info| info.value))
    }

    fn type_syntax_record_named_const_dependency(&mut self, _file: FileId, _name: String) {}

    fn type_syntax_out_of_scope_const_hint(&self, name: Spur, _exclude: FileId) -> String {
        let mut paths = self
            .source
            .out_of_scope_integer_const_paths(&self.key, self.interner.resolve(&name));
        paths.sort_unstable();
        paths.dedup();
        if paths.is_empty() {
            String::new()
        } else {
            format!(
                "; an integer constant of that name is declared in {} — import that module and bind a file-level `const` (for example `const {}: i32 = <module>.{};`) to use it as an array length here",
                paths
                    .iter()
                    .map(AsRef::as_ref)
                    .collect::<Vec<&str>>()
                    .join(", "),
                self.interner.resolve(&name),
                self.interner.resolve(&name),
            )
        }
    }

    fn type_syntax_dependencies(
        &self,
        _ty: Type,
    ) -> Vec<(FileId, String, super::DeclarationTypeDependencyTargetKind)> {
        Vec::new()
    }

    fn type_syntax_flush_dependency(
        &mut self,
        _file: FileId,
        _name: String,
        _kind: super::DeclarationTypeDependencyTargetKind,
    ) {
    }
}

impl<P, S, K, M> ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    /// Reconstruct a constructor display from the durable producer identity.
    /// The request-local cache is only an accelerator: imported signatures and
    /// warm query results may materialize a type without evaluating the call
    /// in this body, so presentation must remain available from the durable
    /// anonymous key itself.
    fn friendly_durable_type_display(&self, ty: &TypeInstanceKey<K, M>) -> Option<String> {
        use crate::NominalInstanceKey as N;
        use crate::TypeInstanceKey as T;
        Some(match ty {
            T::I8 => "i8".into(),
            T::I16 => "i16".into(),
            T::I32 => "i32".into(),
            T::I64 => "i64".into(),
            T::U8 => "u8".into(),
            T::U16 => "u16".into(),
            T::U32 => "u32".into(),
            T::U64 => "u64".into(),
            T::Bool => "bool".into(),
            T::Unit => "()".into(),
            T::Never => "!".into(),
            T::ComptimeType => "type".into(),
            T::F32 => "f32".into(),
            T::F64 => "f64".into(),
            T::ComptimeFloat => "comptime_float".into(),
            T::BuiltinNominal { name, .. } => name.to_string(),
            T::Nominal(N::Builtin { name, .. }) => name.to_string(),
            T::Nominal(N::Named(key)) => self.source.definition_name(key)?.to_string(),
            T::Nominal(N::Anonymous(identity)) => self.anonymous_display(identity, None)?.0,
            T::Array { element, len } => {
                crate::types::array_type_name(&self.friendly_durable_type_display(element)?, *len)
            }
            // A view's name is an identity spelling (RUE-2571); present the
            // view from its element.
            T::Slice { element, .. } => {
                crate::types::slice_struct_name(&self.friendly_durable_type_display(element)?)
            }
            T::PtrConst(element) => {
                format!("ptr const {}", self.friendly_durable_type_display(element)?)
            }
            T::PtrMut(element) => {
                format!("ptr mut {}", self.friendly_durable_type_display(element)?)
            }
            T::Function { params, result } => crate::types::function_type_name(
                params
                    .iter()
                    .map(|(mode, ty)| Some((*mode, self.friendly_durable_type_display(ty)?)))
                    .collect::<Option<Vec<_>>>()?,
                if **result == T::Unit {
                    None
                } else {
                    Some(self.friendly_durable_type_display(result)?)
                },
            ),
            T::Module(module) => self.source.module_path(module),
            T::GenericParameter(index) => format!("T{index}"),
        })
    }

    fn friendly_durable_type_display_pair(
        &self,
        expected: &TypeInstanceKey<K, M>,
        found: &TypeInstanceKey<K, M>,
    ) -> Option<(String, String)> {
        use crate::NominalInstanceKey as N;
        use crate::TypeInstanceKey as T;
        Some(match (expected, found) {
            (T::Nominal(N::Named(expected)), T::Nominal(N::Named(found))) => {
                let expected_name = self.source.definition_name(expected)?.to_string();
                let found_name = self.source.definition_name(found)?.to_string();
                if expected_name == found_name && expected != found {
                    let expected_module = self
                        .source
                        .definition_module(expected)
                        .map(|module| self.source.module_path(&module));
                    let found_module = self
                        .source
                        .definition_module(found)
                        .map(|module| self.source.module_path(&module));
                    if let (Some(expected_module), Some(found_module)) =
                        (expected_module, found_module)
                        && expected_module != found_module
                    {
                        (
                            format!("{expected_name} (in {expected_module})"),
                            format!("{found_name} (in {found_module})"),
                        )
                    } else {
                        (expected_name, found_name)
                    }
                } else {
                    (expected_name, found_name)
                }
            }
            (T::Nominal(N::Anonymous(expected)), T::Nominal(N::Anonymous(found))) => {
                let (mut expected_display, mut found_display) =
                    self.friendly_durable_anonymous_display_pair(expected, found)?;
                if expected_display == found_display {
                    let expected_module = self
                        .source
                        .anonymous_definition_module(expected)
                        .map(|module| self.source.module_path(&module));
                    let found_module = self
                        .source
                        .anonymous_definition_module(found)
                        .map(|module| self.source.module_path(&module));
                    if let (Some(expected_module), Some(found_module)) =
                        (expected_module, found_module)
                        && expected_module != found_module
                    {
                        expected_display = format!("{expected_display} (in {expected_module})");
                        found_display = format!("{found_display} (in {found_module})");
                    }
                }
                (expected_display, found_display)
            }
            (
                T::Array {
                    element: a,
                    len: al,
                },
                T::Array {
                    element: b,
                    len: bl,
                },
            ) if al == bl => {
                let (a, b) = self.friendly_durable_type_display_pair(a, b)?;
                (
                    crate::types::array_type_name(&a, *al),
                    crate::types::array_type_name(&b, *bl),
                )
            }
            (T::PtrConst(a), T::PtrConst(b)) => {
                let (a, b) = self.friendly_durable_type_display_pair(a, b)?;
                (format!("ptr const {a}"), format!("ptr const {b}"))
            }
            (T::PtrMut(a), T::PtrMut(b)) => {
                let (a, b) = self.friendly_durable_type_display_pair(a, b)?;
                (format!("ptr mut {a}"), format!("ptr mut {b}"))
            }
            (T::Slice { element: a, .. }, T::Slice { element: b, .. }) => {
                let (a, b) = self.friendly_durable_type_display_pair(a, b)?;
                (
                    crate::types::slice_struct_name(&a),
                    crate::types::slice_struct_name(&b),
                )
            }
            (
                T::Function {
                    params: expected_params,
                    result: expected_result,
                },
                T::Function {
                    params: found_params,
                    result: found_result,
                },
            ) if expected_params.len() == found_params.len()
                && expected_params
                    .iter()
                    .zip(found_params.iter())
                    .all(|(a, b)| a.0 == b.0) =>
            {
                let mut expected_params_rendered = Vec::with_capacity(expected_params.len());
                let mut found_params_rendered = Vec::with_capacity(found_params.len());
                for ((mode, expected), (_, found)) in
                    expected_params.iter().zip(found_params.iter())
                {
                    let (expected, found) =
                        self.friendly_durable_type_display_pair(expected, found)?;
                    expected_params_rendered.push((*mode, expected));
                    found_params_rendered.push((*mode, found));
                }
                let (expected_result, found_result) =
                    self.friendly_durable_type_display_pair(expected_result, found_result)?;
                (
                    crate::types::function_type_name(
                        expected_params_rendered,
                        (expected_result.as_str() != "()").then_some(expected_result),
                    ),
                    crate::types::function_type_name(
                        found_params_rendered,
                        (found_result.as_str() != "()").then_some(found_result),
                    ),
                )
            }
            _ => (
                self.friendly_durable_type_display(expected)?,
                self.friendly_durable_type_display(found)?,
            ),
        })
    }

    fn friendly_durable_anonymous_display_pair(
        &self,
        expected: &crate::AnonymousNominalKey<K, M>,
        found: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<(String, String)> {
        fn base_definition<K, M>(function: &crate::FunctionInstanceKey<K, M>) -> Option<&K> {
            match function {
                crate::FunctionInstanceKey::Definition(definition) => Some(definition),
                crate::FunctionInstanceKey::Specialization { base, .. } => base_definition(base),
                _ => None,
            }
        }
        let definition = match (&expected.producer, &found.producer) {
            (
                crate::StableProducerId::Function(expected),
                crate::StableProducerId::Function(found),
            ) => {
                let (expected, found) = (base_definition(expected)?, base_definition(found)?);
                (expected == found).then_some(expected)
            }
            (
                crate::StableProducerId::Definition(expected),
                crate::StableProducerId::Definition(found),
            ) => (expected == found).then_some(expected),
            _ => None,
        };
        let Some(definition) = definition else {
            return Some((
                self.friendly_durable_anonymous_display(expected)?,
                self.friendly_durable_anonymous_display(found)?,
            ));
        };
        let Some(signature) = self.source.function(definition) else {
            return Some((
                self.friendly_durable_anonymous_display(expected)?,
                self.friendly_durable_anonymous_display(found)?,
            ));
        };
        let parameters =
            signature
                .parameters
                .iter()
                .map(|parameter| crate::CanonicalDisplayParameter {
                    is_comptime: parameter.is_comptime,
                    is_type: parameter.is_type_parameter(),
                });
        let (mut expected_display, mut found_display) = crate::format_canonical_application_pair(
            &self.source.definition_name(definition)?,
            parameters,
            expected.producer_arguments(),
            found.producer_arguments(),
            |expected, found| self.friendly_durable_type_display_pair(expected, found),
        )?;
        // The durable application is only the producer prefix. Preserve a
        // constructor-local binding suffix (`Wrap(T).Inner`) from the same
        // canonical anonymous display authority.
        if let Some(binding) = self.source.anonymous_binding(expected) {
            let suffix = format!(".{binding}");
            if self
                .anonymous_display(expected, None)
                .is_some_and(|(display, _)| display.ends_with(&suffix))
            {
                expected_display.push_str(&suffix);
            }
        }
        if let Some(binding) = self.source.anonymous_binding(found) {
            let suffix = format!(".{binding}");
            if self
                .anonymous_display(found, None)
                .is_some_and(|(display, _)| display.ends_with(&suffix))
            {
                found_display.push_str(&suffix);
            }
        }
        Some((expected_display, found_display))
    }

    /// The display of an anonymous nominal (RUE-2589). A literal its producer
    /// binds with `let` is called by that name, qualified by the producer's
    /// application when the producer was specialized (`A(i64).B`), so two
    /// constructors' locals never read alike. An unbound literal that is a
    /// type constructor's result keeps the constructor's spelling (`F(i64)`);
    /// any other unbound literal -- a `comptime` block's, or one written
    /// inline in a runtime body -- is spelled by its shape.
    fn friendly_anonymous_display(
        &self,
        ty: Type,
        identity: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<String> {
        self.anonymous_display(identity, Some(ty))
            .map(|(display, _)| display)
    }

    /// [`Self::friendly_anonymous_display`] for an identity met inside
    /// another type's spelling (`Inner(B)`), with or without its live type,
    /// with where the display's literal lives: a module-nameable constructor
    /// application or constant, or a literal local to a function's or a type
    /// constructor's body that no module-level item can name.
    fn anonymous_display(
        &self,
        identity: &crate::AnonymousNominalKey<K, M>,
        ty: Option<Type>,
    ) -> Option<(String, super::AnonymousLocality)> {
        use super::AnonymousLocality as L;
        if matches!(identity.producer, crate::StableProducerId::Definition(_)) {
            return self
                .friendly_durable_anonymous_display(identity)
                .map(|display| (display, L::Nameable));
        }
        let ty = ty.or_else(|| self.local_anonymous_type(identity));
        // A nominal minted from a durable fact carries its producer's name
        // there; one this body produces is named by this body's own record,
        // and asking the source about it would ask for this body's output.
        let local = ty.filter(|ty| {
            !self.durable_anonymous_types.contains_key(ty)
                && self.endpoint.durable_anonymous_identity(*ty).is_none()
        });
        let (binding, line, canonical) = match local {
            Some(ty) => match self.issued_anonymous_identity(ty) {
                Some(issued) => {
                    let canonical = issued.with_canonical_producer().into_owned();
                    match self.anon_bindings.get(&canonical) {
                        Some((binding, line)) => (Some(binding.clone()), *line, Some(canonical)),
                        None => (None, None, Some(canonical)),
                    }
                }
                None => (None, None, None),
            },
            None => (self.source.anonymous_binding(identity), None, None),
        };
        let constructor = self.anonymous_producer_is_type_constructor(identity);
        if let Some(binding) = binding {
            // A type constructor's local is qualified by the application
            // that produced it, so two constructors' `I`s never read alike.
            let specialized = identity.producer_arguments().is_some_and(|arguments| {
                !arguments.types.is_empty() || !arguments.values.is_empty()
            });
            if (constructor || specialized)
                && let Some(producer) = self.friendly_durable_anonymous_display(identity)
            {
                return Some((format!("{producer}.{binding}"), L::ConstructorLocal));
            }
            // A function's local whose name another type in this body also
            // answers to (a shadowed `let`, a module struct) is told apart by
            // where it is declared.
            let ambiguous = canonical.as_ref().is_some_and(|canonical| {
                self.anon_bindings
                    .iter()
                    .any(|(other, (name, _))| other != canonical && *name == binding)
                    || DurableBodyLookupSource::nominal(&self.source, &self.key, &binding).is_some()
            });
            let display = match line {
                Some(line) if ambiguous => format!(
                    "{binding} (local {} at line {line})",
                    match identity.kind {
                        crate::AnonymousNominalKind::Struct => "struct",
                        crate::AnonymousNominalKind::Enum => "enum",
                    }
                ),
                _ => binding.to_string(),
            };
            return Some((display, L::FunctionLocal));
        }
        if constructor {
            return self
                .friendly_durable_anonymous_display(identity)
                .map(|display| (display, L::Nameable));
        }
        let display = match ty {
            Some(ty) => self.structural_anonymous_display(ty),
            None => match identity.kind {
                crate::AnonymousNominalKind::Struct => "anonymous struct".to_owned(),
                crate::AnonymousNominalKind::Enum => "anonymous enum".to_owned(),
            },
        };
        Some((display, L::FunctionLocal))
    }

    /// Where an anonymous type's literal lives (see
    /// [`Self::anonymous_display`]); `Nameable` for any other type.
    fn anonymous_type_locality(&self, ty: Type) -> super::AnonymousLocality {
        if !(matches!(ty.kind(), TypeKind::Struct(id) if self.type_pool.is_anonymous_struct(id))
            || matches!(ty.kind(), TypeKind::Enum(id) if self.type_pool.is_anonymous_enum(id)))
        {
            return super::AnonymousLocality::Nameable;
        }
        let identity = self.endpoint.durable_anonymous_identity(ty).or_else(|| {
            match self.local_durable_type(ty)? {
                crate::SemanticImportType::AnonymousNominal(identity) => Some(identity),
                _ => None,
            }
        });
        identity
            .and_then(|identity| self.anonymous_display(&identity, Some(ty)))
            .map_or(super::AnonymousLocality::Nameable, |(_, locality)| locality)
    }

    /// The issued identity of an anonymous type this body holds: registered,
    /// or still being declared.
    fn issued_anonymous_identity(
        &self,
        ty: Type,
    ) -> Option<&super::anon_structs::IssuedAnonymousNominalKey> {
        self.canonical_anonymous_types.get(&ty).or_else(|| {
            let id = ty.as_struct()?;
            self.anon_struct_declarations
                .iter()
                .find_map(|(identity, declared)| (*declared == id).then_some(identity))
        })
    }

    /// The live type this body holds for a durable anonymous identity, if
    /// any. Presentation only: a linear scan, filtered by anchor first.
    fn local_anonymous_type(&self, identity: &crate::AnonymousNominalKey<K, M>) -> Option<Type> {
        let canonical = identity.with_canonical_producer();
        if let Some((ty, _)) = self
            .durable_anonymous_types
            .iter()
            .find(|(_, durable)| durable.with_canonical_producer() == canonical)
        {
            return Some(*ty);
        }
        self.canonical_anonymous_types
            .iter()
            .map(|(ty, issued)| (*ty, issued))
            .chain(
                self.anon_struct_declarations
                    .iter()
                    .map(|(issued, id)| (Type::new_struct(*id), issued)),
            )
            .filter(|(_, issued)| issued.anchor == identity.anchor && issued.kind == identity.kind)
            .find_map(|(ty, _)| match self.local_durable_type(ty)? {
                crate::SemanticImportType::AnonymousNominal(local)
                    if local.with_canonical_producer() == canonical =>
                {
                    Some(ty)
                }
                _ => None,
            })
    }

    /// Whether `identity`'s producer is a function returning `type`, whose
    /// unbound literal is the type the constructor builds.
    fn anonymous_producer_is_type_constructor(
        &self,
        identity: &crate::AnonymousNominalKey<K, M>,
    ) -> bool {
        fn base<K, M>(function: &crate::FunctionInstanceKey<K, M>) -> Option<&K> {
            match function {
                crate::FunctionInstanceKey::Definition(definition) => Some(definition),
                crate::FunctionInstanceKey::Specialization { base: inner, .. } => base(inner),
                crate::FunctionInstanceKey::AnonymousMember { .. }
                | crate::FunctionInstanceKey::DropGlue(_)
                | crate::FunctionInstanceKey::ErrorPrinter(_)
                | crate::FunctionInstanceKey::TestDispatcher => None,
            }
        }
        let crate::StableProducerId::Function(function) = &identity.producer else {
            return false;
        };
        let Some(definition) = base(function) else {
            return false;
        };
        let result = match self.source.function(definition) {
            Some(function) => function.result,
            None => match self.source.method(definition) {
                Some(method) => method.result,
                None => return false,
            },
        };
        matches!(result, crate::SemanticImportType::ComptimeType)
    }

    /// An unbound, non-constructor anonymous nominal spelled by its shape:
    /// `struct { v: i64, w: [Self; 1] }`, at most three members before `..`.
    /// A member naming the nominal itself reads `Self`; a struct still
    /// resolving its own fields has no shape yet and reads `anonymous struct`.
    fn structural_anonymous_display(&self, ty: Type) -> String {
        const SHOWN: usize = 3;
        if self.structural_display_stack.borrow().contains(&ty) {
            return "Self".to_owned();
        }
        self.structural_display_stack.borrow_mut().push(ty);
        let members = |items: Vec<String>| {
            let more = items.len() > SHOWN;
            let mut shown = items.into_iter().take(SHOWN).collect::<Vec<_>>();
            if more {
                shown.push("..".to_owned());
            }
            shown.join(", ")
        };
        let display = match ty.kind() {
            TypeKind::Struct(id)
                if self
                    .anon_struct_declarations
                    .values()
                    .any(|declared| *declared == id) =>
            {
                "anonymous struct".to_owned()
            }
            TypeKind::Struct(id) => {
                let fields = self
                    .type_pool
                    .struct_def(id)
                    .fields
                    .iter()
                    .map(|field| {
                        format!("{}: {}", field.name, self.friendly_type_display(field.ty))
                    })
                    .collect::<Vec<_>>();
                if fields.is_empty() {
                    "struct {}".to_owned()
                } else {
                    format!("struct {{ {} }}", members(fields))
                }
            }
            TypeKind::Enum(id) => {
                let definition = self.type_pool.enum_def(id);
                let variants = definition
                    .variants
                    .iter()
                    .enumerate()
                    .map(|(index, name)| {
                        let payload = definition.variant_payload(index);
                        if payload.is_empty() {
                            name.to_string()
                        } else {
                            format!(
                                "{name}({})",
                                payload
                                    .iter()
                                    .map(|ty| self.friendly_type_display(*ty))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        }
                    })
                    .collect::<Vec<_>>();
                format!("enum {{ {} }}", members(variants))
            }
            _ => ty.safe_name_with_pool(Some(&self.type_pool)),
        };
        self.structural_display_stack.borrow_mut().pop();
        display
    }

    fn friendly_durable_anonymous_display(
        &self,
        identity: &crate::AnonymousNominalKey<K, M>,
    ) -> Option<String> {
        let crate::StableProducerId::Function(function) = &identity.producer else {
            return match &identity.producer {
                crate::StableProducerId::Definition(definition) => self
                    .source
                    .definition_name(definition)
                    .map(|name| name.to_string()),
                crate::StableProducerId::Function(_) => None,
            };
        };
        let definition = match function.as_ref() {
            crate::FunctionInstanceKey::Definition(definition) => definition,
            crate::FunctionInstanceKey::Specialization { base, .. } => {
                fn base_definition<K, M>(
                    function: &crate::FunctionInstanceKey<K, M>,
                ) -> Option<&K> {
                    match function {
                        crate::FunctionInstanceKey::Definition(definition) => Some(definition),
                        crate::FunctionInstanceKey::Specialization { base, .. } => {
                            base_definition(base)
                        }
                        crate::FunctionInstanceKey::AnonymousMember { .. }
                        | crate::FunctionInstanceKey::DropGlue(_)
                        | crate::FunctionInstanceKey::ErrorPrinter(_)
                        | crate::FunctionInstanceKey::TestDispatcher => None,
                    }
                }
                base_definition(base)?
            }
            crate::FunctionInstanceKey::AnonymousMember { .. }
            | crate::FunctionInstanceKey::DropGlue(_)
            | crate::FunctionInstanceKey::ErrorPrinter(_)
            | crate::FunctionInstanceKey::TestDispatcher => return None,
        };
        let name = self.source.definition_name(definition)?;
        let signature = self.source.function(definition)?;
        let parameters =
            signature
                .parameters
                .iter()
                .map(|parameter| crate::CanonicalDisplayParameter {
                    is_comptime: parameter.is_comptime,
                    is_type: parameter.is_type_parameter(),
                });
        crate::format_canonical_application(
            &name,
            parameters,
            identity.producer_arguments(),
            |ty| self.friendly_durable_type_display(ty),
        )
    }

    fn friendly_type_display(&self, ty: Type) -> String {
        let declared = || {
            ty.as_struct()
                .is_some_and(|id| self.anon_struct_declarations.values().any(|d| *d == id))
        };
        if matches!(ty.kind(), TypeKind::Struct(id) if self.type_pool.is_anonymous_struct(id))
            || matches!(ty.kind(), TypeKind::Enum(id) if self.type_pool.is_anonymous_enum(id))
            || declared()
        {
            // A nominal this body is still producing has no durable entry
            // yet; its issued identity reverses to the durable one.
            let identity = self.endpoint.durable_anonymous_identity(ty).or_else(|| {
                match self.local_durable_type(ty)? {
                    crate::SemanticImportType::AnonymousNominal(identity) => Some(identity),
                    _ => None,
                }
            });
            if let Some(identity) = identity
                && let Some(display) = self.friendly_anonymous_display(ty, &identity)
            {
                return display;
            }
        }
        // A request-local entry is only an accelerator. For anonymous types,
        // the durable producer identity above is the portable authority; in
        // particular it prevents an imported callable's identity spelling
        // (`path$Wrap`) from escaping into a body diagnostic.
        if let Some(display) = self.ctor_displays.get(&ty) {
            return display.clone();
        }
        match ty.try_kind() {
            Some(TypeKind::Array(id)) => self
                .type_pool
                .try_array_def(id)
                .map(|(element, length)| {
                    crate::types::array_type_name(&self.friendly_type_display(element), length)
                })
                .unwrap_or_else(|| ty.safe_name_with_pool(Some(&self.type_pool))),
            Some(TypeKind::PtrConst(id)) => format!(
                "ptr const {}",
                self.friendly_type_display(self.type_pool.ptr_const_def(id))
            ),
            Some(TypeKind::PtrMut(id)) => format!(
                "ptr mut {}",
                self.friendly_type_display(self.type_pool.ptr_mut_def(id))
            ),
            Some(TypeKind::Function(id)) => {
                let def = self.type_pool.function_def(id);
                crate::types::function_type_name(
                    def.params
                        .iter()
                        .map(|param| (param.mode, self.friendly_type_display(param.ty))),
                    (def.result != Type::UNIT).then(|| self.friendly_type_display(def.result)),
                )
            }
            // A view's name is an identity spelling (RUE-2571); present the
            // view from its element.
            Some(TypeKind::Struct(id))
                if self.type_pool.text_view_kind(id) == Some(crate::types::TextViewKind::Slice) =>
            {
                self.type_pool.index_element_type(ty).map_or_else(
                    || ty.safe_name_with_pool(Some(&self.type_pool)),
                    |element| crate::types::slice_struct_name(&self.friendly_type_display(element)),
                )
            }
            _ => ty.safe_name_with_pool(Some(&self.type_pool)),
        }
    }

    fn diagnostic_nominal_module(&self, ty: Type) -> Option<String> {
        if let Some(key) = self.endpoint.durable_named_identity(ty) {
            let module = self.source.definition_module(&key)?;
            return Some(self.source.module_path(&module));
        }
        let identity = self.diagnostic_anonymous_identity(ty)?;
        let module = self.source.anonymous_definition_module(&identity)?;
        Some(self.source.module_path(&module))
    }

    fn diagnostic_anonymous_identity(&self, ty: Type) -> Option<crate::AnonymousNominalKey<K, M>> {
        self.endpoint.durable_anonymous_identity(ty).or_else(|| {
            match self.local_durable_type(ty)? {
                crate::SemanticImportType::AnonymousNominal(identity) => Some(identity),
                _ => None,
            }
        })
    }

    fn friendly_type_display_pair(&self, expected: Type, found: Type) -> (String, String) {
        if expected == found {
            let display = self.friendly_type_display(expected);
            return (display.clone(), display);
        }
        match (expected.kind(), found.kind()) {
            // Every module value displays as `<module>`, so a mismatch of two
            // distinct modules names each one's import path (RUE-2418).
            (TypeKind::Module(expected_id), TypeKind::Module(found_id)) => {
                return (
                    format!(
                        "<module \"{}\">",
                        self.type_syntax_module_display_name(expected_id)
                    ),
                    format!(
                        "<module \"{}\">",
                        self.type_syntax_module_display_name(found_id)
                    ),
                );
            }
            (TypeKind::Array(expected_id), TypeKind::Array(found_id)) => {
                let (expected_element, expected_length) = self.type_pool.array_def(expected_id);
                let (found_element, found_length) = self.type_pool.array_def(found_id);
                if expected_length == found_length {
                    let (expected, found) =
                        self.friendly_type_display_pair(expected_element, found_element);
                    return (
                        crate::types::array_type_name(&expected, expected_length),
                        crate::types::array_type_name(&found, found_length),
                    );
                }
            }
            (TypeKind::PtrConst(expected_id), TypeKind::PtrConst(found_id)) => {
                let (expected, found) = self.friendly_type_display_pair(
                    self.type_pool.ptr_const_def(expected_id),
                    self.type_pool.ptr_const_def(found_id),
                );
                return (
                    format!("ptr const {expected}"),
                    format!("ptr const {found}"),
                );
            }
            (TypeKind::PtrMut(expected_id), TypeKind::PtrMut(found_id)) => {
                let (expected, found) = self.friendly_type_display_pair(
                    self.type_pool.ptr_mut_def(expected_id),
                    self.type_pool.ptr_mut_def(found_id),
                );
                return (format!("ptr mut {expected}"), format!("ptr mut {found}"));
            }
            (TypeKind::Function(expected_id), TypeKind::Function(found_id)) => {
                let expected = self.type_pool.function_def(expected_id);
                let found = self.type_pool.function_def(found_id);
                if expected.params.len() == found.params.len()
                    && expected
                        .params
                        .iter()
                        .zip(&found.params)
                        .all(|(left, right)| left.mode == right.mode)
                {
                    let mut expected_params = Vec::with_capacity(expected.params.len());
                    let mut found_params = Vec::with_capacity(found.params.len());
                    for (left, right) in expected.params.iter().zip(&found.params) {
                        let expected_mode = left.mode;
                        let found_mode = right.mode;
                        let (left, right) = self.friendly_type_display_pair(left.ty, right.ty);
                        expected_params.push((expected_mode, left));
                        found_params.push((found_mode, right));
                    }
                    let (expected_result, found_result) =
                        self.friendly_type_display_pair(expected.result, found.result);
                    return (
                        crate::types::function_type_name(
                            expected_params,
                            (expected.result != Type::UNIT).then_some(expected_result),
                        ),
                        crate::types::function_type_name(
                            found_params,
                            (found.result != Type::UNIT).then_some(found_result),
                        ),
                    );
                }
            }
            (TypeKind::Struct(expected_id), TypeKind::Struct(found_id))
                if self.type_pool.text_view_kind(expected_id)
                    == Some(crate::types::TextViewKind::Slice)
                    && self.type_pool.text_view_kind(found_id)
                        == Some(crate::types::TextViewKind::Slice) =>
            {
                if let (Some(expected), Some(found)) = (
                    self.type_pool.index_element_type(expected),
                    self.type_pool.index_element_type(found),
                ) {
                    let (expected, found) = self.friendly_type_display_pair(expected, found);
                    return (
                        crate::types::slice_struct_name(&expected),
                        crate::types::slice_struct_name(&found),
                    );
                }
            }
            _ => {}
        }
        let expected_display = self.friendly_type_display(expected);
        let found_display = self.friendly_type_display(found);
        if expected_display == found_display {
            if let (Some(expected), Some(found)) = (
                self.diagnostic_anonymous_identity(expected),
                self.diagnostic_anonymous_identity(found),
            ) && let Some((expected_display, found_display)) =
                self.friendly_durable_anonymous_display_pair(&expected, &found)
                && expected_display != found_display
            {
                return (expected_display, found_display);
            }
            let expected_module = self.diagnostic_nominal_module(expected);
            let found_module = self.diagnostic_nominal_module(found);
            if let (Some(expected_module), Some(found_module)) = (expected_module, found_module)
                && expected_module != found_module
            {
                return (
                    format!("{expected_display} (in {expected_module})"),
                    format!("{found_display} (in {found_module})"),
                );
            }
        }
        (expected_display, found_display)
    }

    /// Apply the 6.6:3-6.6:5 accessor declaration rules to a free function
    /// whose body this host is about to analyze. Predeclaration already ran
    /// them over every declaration in the program; repeating them at the body
    /// entry keeps a host that analyzes a body it did not predeclare from
    /// admitting `-> borrow T` on a receiverless callable.
    fn reject_free_function_accessor(&self, declaration: InstRef) -> CompileResult<()> {
        super::declarations::check_accessor_declaration_shape(
            self.rir.rir(),
            &self.interner,
            declaration,
            None,
            false,
        )
    }
}

fn recover_body_analysis<T>(
    recovered_errors: Vec<CompileError>,
    result: CompileResult<T>,
) -> Result<T, rue_error::CompileErrors> {
    match result {
        Ok(value) if recovered_errors.is_empty() => Ok(value),
        Ok(_) => Err(recovered_errors.into()),
        // The first-error attempt returns the ledger's first entry as its
        // terminal sentinel, and a statement that stopped the body before
        // independent inference failures records itself ahead of them. Avoid
        // duplicating it when the ledger already owns the complete batch.
        Err(error) if recovered_errors.contains(&error) => Err(recovered_errors.into()),
        Err(error) if is_statement_recoverable(&error) => {
            let mut errors = recovered_errors;
            errors.push(error);
            Err(errors.into())
        }
        Err(error) => {
            // A fatal query failure has authority over statement recovery.
            // Keep the fatal error first so cancellation, resource limits,
            // and publication failures retain their outer classification.
            let mut errors = rue_error::CompileErrors::from_error(error);
            errors.extend(recovered_errors.into());
            Err(errors)
        }
    }
}

fn is_statement_recoverable(error: &CompileError) -> bool {
    matches!(
        &error.kind,
        ErrorKind::UndefinedVariable(_)
            | ErrorKind::UndefinedFunction(_)
            | ErrorKind::AssignToImmutable(_)
            | ErrorKind::InoutArgOfImmutable { .. }
            | ErrorKind::InoutSelfOfImmutable { .. }
            | ErrorKind::UnknownType(_)
            | ErrorKind::TypeMismatch { .. }
            | ErrorKind::WrongArgumentCount { .. }
            | ErrorKind::StrViewReassignment
            // A type that fails an interface bound stops its statement as an
            // unknown type does, so later statements are still checked
            // (RUE-2665).
            | ErrorKind::InterfaceMemberMissing(_)
            | ErrorKind::InterfaceSignatureMismatch(_)
            | ErrorKind::MissingAssociatedType(_)
            | ErrorKind::InterfaceBoundNotSatisfied { .. }
    )
}

fn finish_provider_result<T>(
    result: Result<T, rue_error::CompileErrors>,
    shared_interner: CompileResult<()>,
) -> Result<T, rue_error::CompileErrors> {
    match (result, shared_interner) {
        (Err(errors), Err(_shared_error))
            if errors.iter().any(|error| {
                matches!(
                    error.kind,
                    ErrorKind::CompilerResourceLimit(_) | ErrorKind::CompilerResourceExhaustion(_)
                )
            }) =>
        {
            // The provider's typed resource failure owns an exhausted symbol
            // space already observed while projecting the result. The shared
            // boundary can observe the same event again, but must not publish
            // a duplicate diagnostic.
            Err(errors)
        }
        (Err(mut errors), Err(error)) => {
            // Shared interner exhaustion is a provider-wide fatal boundary;
            // retain it ahead of any body-local batch. Avoid repeating it if
            // the closure already observed the same failure.
            if !errors.iter().any(|existing| existing == &error) {
                let mut merged = rue_error::CompileErrors::from_error(error);
                merged.extend(errors);
                errors = merged;
            }
            Err(errors)
        }
        (Err(errors), Ok(())) => Err(errors),
        (Ok(_), Err(error)) => Err(rue_error::CompileErrors::from_error(error)),
        (Ok(value), Ok(())) => Ok(value),
    }
}

#[cfg(test)]
#[test]
fn fatal_body_failure_keeps_priority_over_recovered_errors() {
    let recovered = CompileError::without_span(ErrorKind::UndefinedVariable("value".into()));
    let fatal = CompileError::without_span(ErrorKind::CompilerResourceLimit("AIR words".into()));
    let errors = recover_body_analysis(vec![recovered], Err::<(), _>(fatal.clone())).unwrap_err();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors.first(), Some(&fatal));
}

impl<P, S, K, M> HostInterrupts for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn check_canceled(&self) -> CompileResult<()> {
        if self.provider.is_canceled() {
            Err(CompileError::without_span(ErrorKind::InternalError(
                "body analysis query canceled".to_owned(),
            )))
        } else {
            Ok(())
        }
    }

    fn cancellation_probe(&self) -> Option<Box<dyn Fn() -> bool + '_>> {
        let provider = self.provider;
        Some(Box::new(move || provider.is_canceled()))
    }

    fn sibling_attempt_hook(&self) -> Option<Box<dyn Fn() + '_>> {
        let provider = self.provider;
        Some(Box::new(move || provider.staged_sibling_attempt()))
    }

    fn staged_frontier_started(&self) {
        self.provider.staged_frontier_started();
    }
}

impl<P, S, K, M> BodyAuthority for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    type InferenceFacts<'b>
        = HostInferenceFacts<'b, Self>
    where
        Self: 'b;

    fn inference_facts<'b>(&'b self, ctx: &'b InferenceContext) -> Self::InferenceFacts<'b> {
        HostInferenceFacts::new(ctx, self)
    }

    fn body_param_data(&self, range: ParamRange) -> ParamRangeData {
        self.state.param_data(range)
    }

    fn known_symbols(&self) -> &KnownSymbols {
        &self.known
    }

    fn body_interner(&self) -> &ThreadedRodeo {
        &self.interner
    }

    fn try_intern_body_symbol(&self, text: impl AsRef<str>) -> Result<Spur, lasso::LassoErrorKind> {
        self.state.symbol_space().try_intern(text)
    }

    fn body_type_pool(&self) -> &TypeInternPool {
        // This accessor is the engine's containment-read boundary. The pool's
        // dirty check is O(1), so ordinary reads pay no graph walk; a batch that
        // declared or completed composite types pays one metered join before
        // the first containment-dependent read.
        self.type_pool
            .finalize_containment_metadata()
            .expect("provider type materialization must produce an acyclic containment graph");
        &self.type_pool
    }

    fn body_member_callable_name(
        &self,
        struct_id: StructId,
        method: &str,
        has_self: bool,
    ) -> String {
        self.member_callable_name(struct_id, method, has_self)
    }

    /// Call sites reach the same derived-spelling memo the installation loops
    /// use, so a member named from a body the generation already spelled it in
    /// costs a memo probe rather than a render and a hash of the join.
    fn try_member_callable_symbol(
        &self,
        struct_id: StructId,
        method: &str,
        has_self: bool,
    ) -> Result<Spur, lasso::LassoErrorKind> {
        let owner = self.member_callable_owner(struct_id);
        self.try_member_callable_symbol_for_issued_owner(
            self.member_callable_owner_symbol(&owner),
            &owner,
            self.interner.get(method),
            method,
            has_self,
        )
    }

    fn body_rir_ref(&self) -> &Rir {
        self.rir.rir()
    }

    fn body_inline_ctor_head_candidates(&self) -> usize {
        self.rir.rir_index().inline_ctor_head_candidates()
    }
}

impl<P, S, K, M> TypeResolutionHost for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn resolve_structured_type_syntax(
        &mut self,
        request: StructuredTypeSyntaxRequest<'_>,
    ) -> Result<
        Type,
        crate::SemanticTypeSyntaxError<std::convert::Infallible, CompileError, FileId, Spur>,
    > {
        let interner = Arc::clone(&self.interner);
        let mut state = TypeSyntaxProviderState::new(
            request.span,
            TypeRootAuthority::in_file(request.root_file),
            SemaTypeResolutionContext::Type,
            request.type_substitutions,
            request.value_substitutions,
        )
        .with_runtime_bindings(request.runtime_bindings);
        let result = {
            let mut provider = TypeSyntaxProvider::new(self, &mut state);
            crate::resolve_structured_semantic_type_syntax_with(
                &mut provider,
                &request.root_file,
                &request.syntax.arena,
                request.syntax.root,
                |symbol| interner.resolve(symbol),
            )
        };
        let mut provider = TypeSyntaxProvider::new(self, &mut state);
        provider.flush_observed_type_dependencies();
        result
    }

    fn resolve_type_module_prefix(
        &mut self,
        request: ModulePrefixRequest<'_>,
    ) -> CompileResult<(ModuleId, Option<FileId>, String)> {
        let mut state = TypeSyntaxProviderState::new(
            request.span,
            TypeRootAuthority::in_file(request.root_file),
            SemaTypeResolutionContext::Type,
            None,
            None,
        );
        // A spine rooted at a binding that already *is* a module enters the
        // canonical walk at that module; every other spine resolves its root as
        // a module binding of the accessing file first. Both then share the one
        // per-hop visibility loop (RUE-1964).
        let start = request.start_module.map(|module| {
            let site = self
                .calls
                .module_def(module)
                .map_or(request.root_file, |definition| definition.file_id);
            crate::SemanticResolvedModule { module, site }
        });
        let resolved = {
            let mut provider = TypeSyntaxProvider::new(self, &mut state);
            match start {
                Some(start) => crate::resolve_semantic_module_path_from(
                    &mut provider,
                    &request.root_file,
                    start,
                    request.segments,
                ),
                None => crate::resolve_semantic_module_path(
                    &mut provider,
                    &request.root_file,
                    request.segments,
                ),
            }
        }
        .map_err(|failure| {
            super::typeck::module_path_resolution_compile_error(failure, request.span)
        })?;
        let mut provider = TypeSyntaxProvider::new(self, &mut state);
        provider.flush_observed_type_dependencies();
        let definition = self.calls.module_def(resolved.module).ok_or_else(|| {
            CompileError::new(
                rue_error::ErrorKind::UnknownType(request.segments.join(".")),
                request.span,
            )
        })?;
        // `resolved.site` is the source file containing the final module
        // binding. Member lookup must continue from the target module's file;
        // imports commonly bind a module in a different file.
        Ok((
            resolved.module,
            Some(definition.file_id),
            definition.file_path,
        ))
    }

    fn resolve_array_length(&mut self, request: ArrayLengthRequest<'_>) -> CompileResult<u64> {
        let mut state = TypeSyntaxProviderState::new(
            request.span,
            TypeRootAuthority::in_file(request.span.file_id),
            SemaTypeResolutionContext::Type,
            request.type_substitutions,
            request.value_substitutions,
        )
        .with_runtime_bindings(request.runtime_bindings);
        let result = {
            let mut provider = TypeSyntaxProvider::new(self, &mut state);
            provider.resolve_array_length_fact(request.span.file_id, request.length)
        };
        let mut provider = TypeSyntaxProvider::new(self, &mut state);
        provider.flush_observed_type_dependencies();
        result
    }

    fn strbuf_type(&self) -> Option<Type> {
        if let Some(ty) = self.type_pool.lang_item_type(crate::LangItem::StrBuf) {
            return Some(ty);
        }
        let key = self
            .source
            .language_item_nominal(&self.key, crate::LangItem::StrBuf)?;
        self.register_import_nominal_identities(&crate::SemanticImportType::Nominal(key))
            .ok()?;
        self.type_pool.lang_item_type(crate::LangItem::StrBuf)
    }

    fn is_strbuf(&self, ty: Type) -> bool {
        matches!(ty.kind(), TypeKind::Struct(id) if self.type_pool.is_strbuf(id))
    }

    fn types_equivalent(&self, left: Type, right: Type) -> bool {
        left == right
    }

    fn resolve_body_type(&mut self, syntax: RirTypeSyntaxRef, span: Span) -> CompileResult<Type> {
        self.resolve_body_type_with_substitutions(syntax, span, None, None, None)
    }

    fn resolve_body_type_with_substitutions(
        &mut self,
        syntax: RirTypeSyntaxRef,
        span: Span,
        type_substitutions: Option<&AHashMap<Spur, Type>>,
        value_substitutions: Option<&AHashMap<Spur, ConstValue>>,
        runtime_bindings: Option<&AHashSet<Spur>>,
    ) -> CompileResult<Type> {
        let syntax = super::fact_mode::StructuredTypeSyntax {
            arena: self.rir.rir().type_syntax().clone(),
            root: syntax,
        };
        let interner = Arc::clone(&self.interner);
        TypeResolutionHost::resolve_structured_type_syntax(
            self,
            StructuredTypeSyntaxRequest {
                syntax: &syntax,
                root_file: span.file_id,
                span,
                type_substitutions,
                value_substitutions,
                runtime_bindings,
            },
        )
        .map_err(|failure| semantic_type_syntax_compile_error(&interner, failure, span))
    }

    fn well_known_option(&self, payload: Type) -> Option<Type> {
        self.endpoint.well_known_option_for_payload(payload)
    }

    fn intern_array_type(&mut self, element: Type, length: u64) -> ArrayTypeId {
        self.type_pool.intern_array_from_type(element, length)
    }
}

impl<P, S, K, M> DeclarationFacts for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn struct_id_for_name(&self, name: Spur) -> Option<StructId> {
        self.generated_structs.get(&name).copied().or_else(|| {
            self.nominal_type_for_symbol(self.owner_file, name)
                .and_then(|ty| ty.as_struct())
        })
    }

    fn comptime_type_param_flags(&self, function: &FunctionCallInfo) -> Vec<bool> {
        if let Some(flags) = self
            .durable_comptime_type_flags
            .borrow()
            .get(&function.params)
            .filter(|flags| flags.len() == function.params.len())
        {
            return flags.clone();
        }
        if let Some(durable) = self.durable_function_for_call(function) {
            let flags = durable
                .parameters
                .iter()
                .map(|parameter| parameter.is_type_parameter())
                .collect::<Vec<_>>();
            if flags.len() == function.params.len() {
                return flags;
            }
        }
        let flags = self
            .state
            .param_data(function.params)
            .types()
            .iter()
            .map(|ty| *ty == Type::COMPTIME_TYPE)
            .collect::<Vec<_>>();
        assert_eq!(flags.len(), function.params.len());
        flags
    }

    fn function_param_type_syntax(
        &self,
        function: &FunctionCallInfo,
        param_index: usize,
    ) -> Option<super::fact_mode::StructuredTypeSyntax> {
        if let Some(syntax) = self
            .durable_callable_type_syntax
            .borrow()
            .get(&function.params)
            .cloned()
        {
            return Some(super::fact_mode::StructuredTypeSyntax {
                root: *syntax.parameters.get(param_index)?,
                arena: syntax.arena,
            });
        }
        let local = self.endpoint.endpoint_function_info(self.function_symbol)?;
        if local.params != function.params {
            return None;
        }
        let InstData::FnDecl { params, .. } = &self.rir.rir().get(local.declaration).data else {
            return None;
        };
        let root = self.rir.rir().params(params).get(param_index)?.ty;
        Some(super::fact_mode::StructuredTypeSyntax {
            arena: self.rir.rir().type_syntax().clone(),
            root,
        })
    }

    fn function_return_type_syntax(
        &self,
        function: &FunctionCallInfo,
    ) -> Option<super::fact_mode::StructuredTypeSyntax> {
        if let Some(syntax) = self
            .durable_callable_type_syntax
            .borrow()
            .get(&function.params)
            .cloned()
        {
            return Some(super::fact_mode::StructuredTypeSyntax {
                arena: syntax.arena,
                root: syntax.result,
            });
        }
        let local = self.endpoint.endpoint_function_info(self.function_symbol)?;
        if local.params != function.params {
            return None;
        }
        let InstData::FnDecl { return_type, .. } = &self.rir.rir().get(local.declaration).data
        else {
            return None;
        };
        Some(super::fact_mode::StructuredTypeSyntax {
            arena: self.rir.rir().type_syntax().clone(),
            root: *return_type,
        })
    }

    fn function_signature_applies_generic_bounds(&self, function: &FunctionCallInfo) -> bool {
        self.durable_generic_bound_signatures
            .borrow()
            .contains(&function.params)
    }

    fn function_signature_root_file(&self, function: &FunctionCallInfo) -> Option<FileId> {
        self.durable_signature_files
            .borrow()
            .get(&function.params)
            .copied()
    }

    fn reduce_external_comptime_call(
        &mut self,
        name: Spur,
        callee_types: &AHashMap<Spur, Type>,
        callee_values: &AHashMap<Spur, ConstValue>,
        span: Span,
    ) -> Option<CompileResult<Option<ConstValue>>> {
        let definition = if name == self.function_symbol {
            self.key.clone()
        } else {
            let (_, definition) = self.function_token_for_symbol(name)?;
            definition
        };
        // An associated function (`S.md()`) is a member callable whose
        // durable signature is a method's; reduced, it asks the same
        // canonical comptime query a free function does (RUE-2602).
        let (parameters, result, associated) =
            match DurableCallableSource::function(&self.source, &definition) {
                Some(function) => (function.parameters, function.result, false),
                None => {
                    let method = DurableCallableSource::method(&self.source, &definition)
                        .filter(|method| !method.has_self)?;
                    (method.parameters, method.result, true)
                }
            };
        // A self call asks the canonical comptime query like any other call.
        // The query is keyed by declaration *plus arguments*, so the recursive
        // step of a terminating comptime recursion (`f(1)` reducing `f(0)`) is
        // a different key, not a cycle; only a genuinely non-terminating
        // recursion revisits a key, and the cycle abort inside
        // `reduce_comptime_call` turns that into the depth diagnostic.
        //
        // A value-returning self call used to opt out here and fall back to the
        // request-local evaluator, which reduces the callee body with no
        // resolved types and so did its arithmetic under the untyped-i64
        // fallback: `~0` at u8 came back as -1 and was rejected, and an
        // overflowing `n + 100` at u8 silently produced a wrapped result
        // instead of the compile error 4.14:4 requires (RUE-1700). The durable
        // evaluator knows the declared operand types, so routing through it
        // makes a value reached through a self call equal the same value
        // computed directly.
        let self_call = name == self.function_symbol;
        let required_type_reduction = matches!(result, crate::SemanticImportType::ComptimeType);
        // A `-> type` self call already asked the canonical query and had no
        // local fallback; only the value-returning self call, which is the one
        // that used to opt out entirely, gains one. Keeping the two apart is
        // what makes this change a strict addition for type constructors.
        let value_self_call = self_call && !required_type_reduction;
        let type_arguments = parameters
            .iter()
            .filter_map(|parameter| {
                let symbol = self.interner.get(parameter.name.as_ref())?;
                callee_types.get(&symbol).copied().map(|ty| {
                    (
                        parameter.name.clone(),
                        self.durable_type_from_concrete(ty)
                            .or_else(|| self.local_durable_type(ty)),
                    )
                })
            })
            .map(|(name, value)| value.map(|value| (name, value)))
            .collect::<Option<Vec<_>>>();
        let value_arguments = parameters
            .iter()
            .filter_map(|parameter| {
                let symbol = self.interner.get(parameter.name.as_ref())?;
                callee_values.get(&symbol).cloned().map(|value| {
                    (
                        parameter.name.clone(),
                        self.durable_value_from_concrete(value),
                    )
                })
            })
            .map(|(name, value)| value.map(|value| (name, value)))
            .collect::<Option<Vec<_>>>();
        let Some(type_arguments) = type_arguments else {
            return Some(Ok(None));
        };
        let Some(value_arguments) = value_arguments else {
            return Some(Ok(None));
        };
        // A type constructor's arguments obey the contract of its
        // parameters before the reduction trusts them, as in a type
        // annotation (`type_syntax_reduce_comptime_call`). Reducing first
        // would mint `Buf(3000000000)` and analyze its body, reporting the
        // out-of-range argument a second time at the constructor's
        // declaration rather than once at the use (RUE-2615).
        if required_type_reduction
            && let Some(function) = self.function_info_for_symbol(name)
            && {
                // The split must match the declaration's, as
                // `validate_comptime_call_substitutions` requires, so it
                // cannot reach its internal error.
                let comptime = self.body_param_data(function.params).comptime().to_vec();
                let is_type = self.comptime_type_param_flags(&function);
                let types = comptime
                    .iter()
                    .zip(is_type.iter())
                    .filter(|(c, t)| **c && **t)
                    .count();
                let values = comptime
                    .iter()
                    .zip(is_type.iter())
                    .filter(|(c, t)| **c && !**t)
                    .count();
                types == callee_types.len() && values == callee_values.len()
            }
        {
            let (callee_types, callee_values) = (callee_types.clone(), callee_values.clone());
            if let Err(error) = OrdinaryBodyEngine::new(self).validate_comptime_call_substitutions(
                name,
                &function,
                &callee_types,
                &callee_values,
                span,
            ) {
                return Some(Err(error));
            }
        }
        // Every call reaching this point already bound every parameter to a
        // constant, so a durable `Diagnostic` is a real evaluation failure and
        // must surface rather than be swallowed into "not compile-time known"
        // — that swallowing is what let direction 2 of RUE-1700 compile.
        //
        // RUE-1700 narrowed the swallow to non-self, non-type calls; RUE-1767
        // removes what was left of it. The remnant was why a `comptime { }`
        // block that overran the comptime nesting depth reported E1200
        // "expression contains values that cannot be known at compile time"
        // — pointing at 4.14:4, a runtime-value problem — instead of naming
        // the depth limit as 4.14:18 requires. The depth guard fires and
        // produces the right diagnostic; only this arm discarded it, because
        // `count(49)` inside a block is neither a self call nor a `-> type`
        // call. The `const` position, which routes around this host, reported
        // the depth message correctly all along.
        //
        // Suppressing a diagnostic here can only ever downgrade a specific
        // message to a vaguer one: the call is already fully bound, so there
        // is no runtime reading of it left to preserve. Measured on the three
        // comptime positions, the depth at which each accepts or rejects is
        // unchanged — only the message the block position prints improves.
        //
        // When the durable evaluator cannot represent the callable at all it
        // reports `NotReduced`, which is a representation gap rather than a
        // diagnosis; the request-local evaluator remains the fallback for the
        // value self call there, so no shape that reduced before stops
        // reducing.
        let outcome = match self.reduce_lending_local_nominals(
            &definition,
            &type_arguments,
            &value_arguments,
            callee_types.values().copied(),
        ) {
            Some(outcome) => outcome,
            None => {
                self.source
                    .reduce_comptime_call(&definition, &type_arguments, &value_arguments)
            }
        };
        let reduced = match outcome {
            DurableComptimeCallOutcome::Reduced(reduced) => reduced,
            DurableComptimeCallOutcome::NotReduced if value_self_call => return None,
            DurableComptimeCallOutcome::NotReduced => return Some(Ok(None)),
            DurableComptimeCallOutcome::Diagnostic(diagnostic) => {
                return Some(Err(diagnostic.into_compile_error(span)));
            }
        };
        // An associated call reduces only to a module (RUE-2602). A type
        // result would name its producer as a specialization of the member
        // callable, which no body query can analyze, so it stays unreduced
        // here — not compile-time known — in every position, as before
        // associated calls reduced at all.
        if associated
            && !matches!(
                reduced.result,
                crate::SemanticComptimeCallResult::Type(crate::SemanticImportType::Module(_))
            )
        {
            return Some(Ok(None));
        }
        let producer = (|| {
            Some(FunctionInstanceKey::Specialization {
                base: Node::new(FunctionInstanceKey::Definition(
                    self.function_tokens.borrow().get(&name)?.0,
                )),
                arguments: crate::CanonicalArguments {
                    types: parameters
                        .iter()
                        .filter(|parameter| parameter.is_type_parameter())
                        .map(|parameter| {
                            let symbol = self.interner.get(parameter.name.as_ref())?;
                            self.canonical_type_instance(*callee_types.get(&symbol)?)
                                .ok()
                        })
                        .collect::<Option<Vec<_>>>()?
                        .into(),
                    values: parameters
                        .iter()
                        .filter(|parameter| !parameter.is_type_parameter())
                        .map(|parameter| {
                            let symbol = self.interner.get(parameter.name.as_ref())?;
                            self.canonical_argument_value(callee_values.get(&symbol)?.clone())
                                .ok()
                        })
                        .collect::<Option<Vec<_>>>()?
                        .into(),
                },
            })
        })();
        // A call reducing to a module produces no type, so it lends this body
        // nothing to specialize: its producer body is not analyzed, exactly as
        // when a `const` binds the same call (RUE-2420). Analyzing it would
        // check the module its body names against its `type` result.
        let produces_module = matches!(
            reduced.result,
            crate::SemanticComptimeCallResult::Type(crate::SemanticImportType::Module(_))
        );
        if let Some(producer) = producer
            && !produces_module
        {
            self.observed_comptime_producers
                .borrow_mut()
                .insert(producer);
        }
        let value = match reduced.result {
            // A call reducing to a module (`fn m() -> type { @import("x") }`)
            // names that module in value position, where a module path is
            // accepted; the pool has no module identity of its own, so it is
            // registered as any import target this request reaches. A type
            // position never materializes one: a module is not a type
            // (RUE-2420).
            crate::SemanticComptimeCallResult::Type(crate::SemanticImportType::Module(module)) => {
                self.register_module_target(module)
                    .map(|(id, _)| ConstValue::Module(id))
            }
            crate::SemanticComptimeCallResult::Type(ty) => {
                self.materialize_durable_type(&ty).map(ConstValue::Type)
            }
            crate::SemanticComptimeCallResult::Value(value) => {
                self.materialize_durable_const_value(&value)
            }
        };
        if let Some(ConstValue::Type(ty)) = value.as_ref()
            && !self.is_local_anonymous(*ty)
        {
            OrdinaryBodyEngine::new(self).record_ctor_type_display(
                name,
                *ty,
                callee_types,
                callee_values,
            );
        }
        // A durable result this request cannot materialize is the same kind of
        // representation gap as `NotReduced`, so a value self call keeps its
        // local fallback there too.
        if value.is_none() && value_self_call {
            return None;
        }
        Some(Ok(value))
    }

    fn function_info(&self, name: Spur) -> Option<FunctionCallInfo> {
        self.function_info_for_symbol(name)
    }

    fn function_body_info(&self, name: Spur) -> Option<FunctionInfo> {
        self.endpoint.endpoint_function_info(name)
    }

    fn value_const(&self, file: FileId, name: Spur) -> Option<ConstInfo> {
        self.call_value_const(file, name)
    }

    fn source_function_name(&self, name: Spur) -> Spur {
        self.endpoint.endpoint_source_function_name(name)
    }

    fn resolve_function_name_local(&self, name: Spur, file: FileId) -> Option<Spur> {
        self.function_for_file_symbol(file, name)
    }

    fn module_def(&self, module: ModuleId) -> ModuleDef {
        self.calls
            .module_def(module)
            .expect("provider body module must be registered before use")
    }

    fn struct_in_file(&self, file: FileId, name: Spur) -> Option<StructId> {
        self.declared_nominal_type_for_symbol(file, name)?
            .as_struct()
    }

    fn builtin_struct(&self, name: Spur) -> Option<StructId> {
        self.endpoint.endpoint_builtin_or_generated_struct(name)
    }

    fn target(&self) -> Target {
        self.target
    }

    fn builtin_arch_id(&self) -> Option<EnumId> {
        self.intern_name("Arch")
            .and_then(|symbol| self.endpoint.endpoint_builtin_enum(symbol))
    }

    fn builtin_os_id(&self) -> Option<EnumId> {
        self.intern_name("Os")
            .and_then(|symbol| self.endpoint.endpoint_builtin_enum(symbol))
    }

    fn builtin_data_model_id(&self) -> Option<EnumId> {
        self.intern_name("DataModel")
            .and_then(|symbol| self.endpoint.endpoint_builtin_enum(symbol))
    }

    fn destructor_span(&self, _struct_id: StructId) -> Option<Span> {
        None
    }

    fn infectious_linear_reason(&self, struct_id: StructId) -> Option<(String, String)> {
        let ty = Type::new_struct(struct_id);
        let explicitly_linear = self
            .endpoint
            .durable_named_identity(ty)
            .and_then(|key| DurableNominalSource::nominal(&self.source, &key))
            .is_some_and(|nominal| {
                matches!(
                    nominal.body,
                    crate::DurableNominalBody::Struct {
                        is_linear: true,
                        ..
                    }
                )
            });
        if explicitly_linear {
            return None;
        }
        let definition = self.type_pool.struct_def(struct_id);
        if !definition.is_linear {
            return None;
        }
        definition
            .fields
            .iter()
            .find(|field| self.type_pool.type_carries_linear(field.ty))
            .map(|field| (field.name.clone(), self.friendly_type_display(field.ty)))
    }

    fn require_preview(
        &self,
        feature: rue_error::PreviewFeature,
        what: &str,
        span: Span,
    ) -> CompileResult<()> {
        if self.preview.contains(&feature) {
            Ok(())
        } else {
            Err(CompileError::new(
                rue_error::ErrorKind::PreviewFeatureRequired {
                    feature,
                    what: what.to_owned(),
                },
                span,
            )
            .with_help(feature.enable_help()))
        }
    }

    fn interface_facts(&mut self, interface: StructId) -> Option<InterfaceFacts> {
        let key = self.durable_struct_key(interface)?;
        let nominal = DurableNominalSource::nominal(&self.source, &key)?;
        let crate::DurableNominalBody::Struct { conformance, .. } = nominal.body else {
            return None;
        };
        if !conformance.is_interface {
            return None;
        }
        let parents = conformance
            .conformances
            .iter()
            .filter_map(|parent| self.struct_for_durable_key(&parent.interface))
            .collect();
        Some(InterfaceFacts {
            name: nominal.name,
            parents,
            assoc_requirements: conformance
                .assoc_types
                .iter()
                .map(|(name, _, _)| name.clone())
                .collect(),
            method_requirements: conformance.requirements.to_vec(),
        })
    }

    fn assoc_type(&mut self, subject: Type, name: &str) -> Option<Type> {
        let key = self.durable_struct_key(subject.as_struct()?)?;
        let nominal = DurableNominalSource::nominal(&self.source, &key)?;
        let crate::DurableNominalBody::Struct { conformance, .. } = nominal.body else {
            return None;
        };
        let (_, ty, is_public) = conformance
            .assoc_types
            .iter()
            .find(|(declared, _, _)| declared.as_ref() == name)?;
        if !is_public {
            return None;
        }
        self.resolve_durable_type(ty)
    }

    fn conformance_assertions(&mut self, subject: Type) -> Vec<ConformanceAssertion> {
        if let Some(assertions) = self.conformance_assertions.borrow().get(&subject) {
            return assertions.clone();
        }
        let mut assertions = Vec::new();
        // The subject's own header list (`struct S is I + J`, spec 6.8:9).
        // The key is taken for any named nominal subject, enums included, so
        // a freestanding assertion about an enum is matched and verified
        // rather than silently ignored.
        let subject_key = self.durable_nominal_key(subject);
        if let Some(key) = &subject_key
            && let Some(nominal) = DurableNominalSource::nominal(&self.source, key)
            && let crate::DurableNominalBody::Struct { conformance, .. } = nominal.body
        {
            for asserted in conformance.conformances.iter() {
                if let Some(interface) = self.struct_for_durable_key(&asserted.interface) {
                    assertions.push(ConformanceAssertion {
                        interface,
                        span: self
                            .source
                            .nominal_producer_span(key, asserted.start, asserted.end),
                    });
                }
            }
        }
        // Freestanding assertions visible from this body (`S is I;`). A
        // nominal subject is matched by durable key without resolving it;
        // any other subject (a primitive) resolves without registration.
        for assertion in self.source.visible_conformance_assertions().iter() {
            let matches = match &assertion.subject {
                crate::SemanticImportType::Nominal(asserted) => {
                    subject_key.as_ref() == Some(asserted)
                }
                other => self.resolve_durable_type(other) == Some(subject),
            };
            if !matches {
                continue;
            }
            for interface in assertion.interfaces.iter() {
                if let Some(interface) = self.struct_for_durable_key(interface) {
                    assertions.push(ConformanceAssertion {
                        interface,
                        span: self.source.module_range_span(
                            &assertion.module,
                            assertion.start,
                            assertion.end,
                        ),
                    });
                }
            }
        }
        self.conformance_assertions
            .borrow_mut()
            .insert(subject, assertions.clone());
        assertions
    }

    fn comptime_parameter_bounds(
        &mut self,
        function: &FunctionCallInfo,
        index: usize,
    ) -> Vec<StructId> {
        let Some(durable) = self.durable_function_for_call(function) else {
            return Vec::new();
        };
        let Some(parameter) = durable.parameters.get(index) else {
            return Vec::new();
        };
        parameter
            .bounds
            .iter()
            .filter_map(|bound| self.struct_for_durable_key(bound))
            .collect()
    }

    fn interface_requirement_signature(
        &mut self,
        interface: StructId,
        name: &str,
        self_type: Type,
        assoc_types: &[(Arc<str>, Type)],
        span: Span,
    ) -> CompileResult<Option<RequirementSignature>> {
        let Some(key) = self.durable_struct_key(interface) else {
            return Ok(None);
        };
        let Some(owner) = self.source.definition_name(&key) else {
            return Ok(None);
        };
        let Some((requirement, _)) = self.source.named_member(&key, &owner, name) else {
            return Ok(None);
        };
        let Some(method) = DurableCallableSource::requirement_signature(&self.source, &requirement)
        else {
            return Ok(None);
        };
        // A requirement mentioning `Self` or an associated-constant name is
        // deferred in its durable signature (the nucleus binds those names
        // as generic placeholders), so its exact syntax is re-resolved under
        // the subject's substitutions; every other type is already exact.
        let syntax = method
            .type_syntax
            .as_ref()
            .and_then(|syntax| self.remap_callable_type_syntax(syntax));
        let root_file = self.source.nominal_file_id(&key).unwrap_or(self.owner_file);
        // The requirement's syntax is resolved in the interface's own file,
        // so a module path in it (`std.option.Option(Self)`) names that
        // file's bindings. A host specializing some other body (a type
        // constructor applied to the skolem) has not registered that file's
        // module yet; without it the path's root is unknown (RUE-2217).
        if root_file != self.owner_file
            && !self.modules_by_file.borrow().contains_key(&root_file)
            && let Some(module) = self.source.foreign_definition_module(&self.key, &key)
        {
            self.register_module_target(module);
        }
        let mut substitutions = AHashMap::new();
        if let Some(symbol) = self.intern_name("Self") {
            substitutions.insert(symbol, self_type);
        }
        for (assoc, ty) in assoc_types {
            if let Some(symbol) = self.intern_name(assoc.as_ref()) {
                substitutions.insert(symbol, *ty);
            }
        }
        let interner = Arc::clone(&self.interner);
        let resolve = |host: &mut Self,
                       ty: &crate::SemanticImportType<K, M>,
                       root: Option<rue_rir::RirTypeSyntaxRef>|
         -> CompileResult<Type> {
            let deferred = matches!(ty, crate::SemanticImportType::ComptimeType)
                || super::body_identity::semantic_import_type_mentions_generic_parameter(ty);
            let exact = if deferred {
                None
            } else {
                host.resolve_durable_type(ty)
            };
            if let Some(exact) = exact {
                return Ok(exact);
            }
            let (Some(syntax), Some(root)) = (syntax.as_ref(), root) else {
                return Err(CompileError::new(
                    ErrorKind::InternalError(format!(
                        "interface requirement `{owner}.{name}` is missing its structured declaration syntax"
                    )),
                    span,
                ));
            };
            let structured = super::fact_mode::StructuredTypeSyntax {
                arena: syntax.arena.clone(),
                root,
            };
            host.resolve_structured_type_syntax(StructuredTypeSyntaxRequest {
                syntax: &structured,
                root_file,
                span,
                type_substitutions: Some(&substitutions),
                value_substitutions: None,
                runtime_bindings: None,
            })
            .map_err(|failure| semantic_type_syntax_compile_error(&interner, failure, span))
        };
        let mut params = Vec::with_capacity(method.parameters.len());
        for (index, parameter) in method.parameters.iter().enumerate() {
            let root = syntax
                .as_ref()
                .and_then(|syntax| syntax.parameters.get(index).copied());
            let ty = resolve(self, &parameter.ty, root)?;
            let mode = match parameter.mode {
                crate::SemanticParameterMode::Value => RirParamMode::Normal,
                crate::SemanticParameterMode::Borrow => RirParamMode::Borrow,
                crate::SemanticParameterMode::Inout => RirParamMode::Inout,
            };
            params.push((parameter.name.clone(), mode, ty, parameter.is_comptime));
        }
        let result_root = syntax.as_ref().map(|syntax| syntax.result);
        let result = resolve(self, &method.result, result_root)?;
        Ok(Some(RequirementSignature {
            has_self: method.has_self,
            self_mode: match method.self_mode {
                crate::SemanticParameterMode::Value => RirParamMode::Normal,
                crate::SemanticParameterMode::Borrow => RirParamMode::Borrow,
                crate::SemanticParameterMode::Inout => RirParamMode::Inout,
            },
            params,
            result,
            returns_borrow: method.returns_borrow,
            returns_inout: method.returns_inout,
        }))
    }

    fn skolem_display_name(&mut self, struct_id: StructId) -> Option<Arc<str>> {
        let key = self.durable_struct_key(struct_id)?;
        self.source.skolem_display_name(&key)
    }

    fn skolem_prepared(&self, struct_id: StructId) -> bool {
        self.skolem_members.borrow().contains_key(&struct_id)
    }

    fn skolem_parameter_span(&self, display: &str) -> Span {
        // `T.Element` stands for an associated type of parameter `T`; the
        // parameter is what the source declares.
        let parameter = display.split('.').next().unwrap_or(display);
        let Some(info) = self.endpoint.endpoint_function_info(self.function_symbol) else {
            return Span::with_file(self.owner_file, 0, 0);
        };
        if let InstData::FnDecl { params, .. } = &self.rir.rir().get(info.declaration).data {
            for param in self.rir.rir().params(params) {
                if self.interner.resolve(&param.name) == parameter {
                    return param.span;
                }
            }
        }
        info.span
    }

    fn install_skolem_members(
        &mut self,
        struct_id: StructId,
        members: Vec<super::analysis::SkolemMember>,
    ) {
        let mut table = AHashMap::with_capacity(members.len());
        for member in members {
            let Some(symbol) = self.intern_name(member.name.as_ref()) else {
                continue;
            };
            if let Some(info) = self.register_skolem_member(struct_id, &member) {
                table.insert(symbol, info);
            }
        }
        self.skolem_members.borrow_mut().insert(struct_id, table);
    }

    fn declaration_binding_active(&self) -> bool {
        false
    }

    fn known_linear_during_binding(&self, _ty: Type) -> Option<bool> {
        None
    }

    fn known_drop_glue_during_binding(&self, _ty: Type) -> Option<bool> {
        None
    }

    fn trusted_try_producer(&self, ty: Type) -> Option<super::anon_structs::TrustedTryProducer> {
        match self
            .endpoint
            .durable_anonymous_identity(ty)
            .and_then(|identity| self.source.trusted_try_producer(&identity))
        {
            Some(DurableTryProducer::Option) => {
                Some(super::anon_structs::TrustedTryProducer::Option)
            }
            Some(DurableTryProducer::Result) => {
                Some(super::anon_structs::TrustedTryProducer::Result)
            }
            None => None,
        }
    }

    fn withholds_inline_import_head_fact(&self) -> bool {
        self.source.withholds_inline_import_head_fact()
    }

    fn resolve_canonical_import(&self, import_path: &str, span: Span) -> CompileResult<ModuleId> {
        let target = self
            .source
            .canonical_import(&self.key, import_path)
            .ok_or_else(|| {
                CompileError::new(
                    rue_error::ErrorKind::UnknownType(import_path.to_owned()),
                    span,
                )
            })?;
        self.register_module_target(target)
            .map(|(id, _)| id)
            .ok_or_else(|| {
                CompileError::new(
                    rue_error::ErrorKind::InvalidCompilerInput(
                        "canonical import target could not be registered".into(),
                    ),
                    span,
                )
            })
    }
}

impl<P, S, K, M> AnonymousNominalLedger for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn allocate_method_params(
        &mut self,
        names: impl IntoIterator<Item = Spur>,
        types: impl IntoIterator<Item = Type>,
        modes: impl IntoIterator<Item = RirParamMode>,
        comptime: impl IntoIterator<Item = bool>,
    ) -> ParamRange {
        self.state.allocate_params(names, types, modes, comptime)
    }

    fn install_anonymous_method(&mut self, key: (StructId, Spur), info: MethodInfo) {
        self.anonymous_methods
            .borrow_mut()
            .insert(key, MethodCallInfo::from_body(info));
    }

    fn generated_structs(&self) -> &AHashMap<Spur, StructId> {
        &self.generated_structs
    }

    fn generated_structs_mut(&mut self) -> &mut AHashMap<Spur, StructId> {
        &mut self.generated_structs
    }

    fn generated_enums_mut(&mut self) -> &mut AHashMap<Spur, EnumId> {
        &mut self.generated_enums
    }

    fn anonymous_struct_id(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Result<Option<StructId>, crate::SemanticBodyExportFailure> {
        let local = self.anon_struct_identities.get(identity).copied();
        let consulted = super::anon_structs::canonical_consulted_type(
            self.consulted_anonymous_types.borrow().iter(),
            identity,
            crate::AnonymousNominalKind::Struct,
        )?
        .map(|ty| {
            ty.as_struct()
                .ok_or(crate::SemanticBodyExportFailure::WrongStableIdentityKind)
        })
        .transpose()?;
        match (local, consulted) {
            (Some(local), Some(consulted)) if local != consulted => {
                Err(crate::SemanticBodyExportFailure::AmbiguousStableIdentity)
            }
            (Some(local), _) => Ok(Some(local)),
            (_, Some(consulted)) => Ok(Some(consulted)),
            (None, None) => Ok(None),
        }
    }

    fn anonymous_enum_id(
        &self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Result<Option<EnumId>, crate::SemanticBodyExportFailure> {
        let local = self.anon_enum_identities.get(identity).copied();
        let consulted = super::anon_structs::canonical_consulted_type(
            self.consulted_anonymous_types.borrow().iter(),
            identity,
            crate::AnonymousNominalKind::Enum,
        )?
        .map(|ty| {
            ty.as_enum()
                .ok_or(crate::SemanticBodyExportFailure::WrongStableIdentityKind)
        })
        .transpose()?;
        match (local, consulted) {
            (Some(local), Some(consulted)) if local != consulted => {
                Err(crate::SemanticBodyExportFailure::AmbiguousStableIdentity)
            }
            (Some(local), _) => Ok(Some(local)),
            (_, Some(consulted)) => Ok(Some(consulted)),
            (None, None) => Ok(None),
        }
    }

    fn anonymous_struct_identities_mut(
        &mut self,
    ) -> &mut AHashMap<super::anon_structs::IssuedAnonymousNominalKey, StructId> {
        &mut self.anon_struct_identities
    }

    fn anonymous_enum_identities_mut(
        &mut self,
    ) -> &mut AHashMap<super::anon_structs::IssuedAnonymousNominalKey, EnumId> {
        &mut self.anon_enum_identities
    }

    fn anonymous_struct_declarations_mut(
        &mut self,
    ) -> &mut AHashMap<super::anon_structs::IssuedAnonymousNominalKey, StructId> {
        &mut self.anon_struct_declarations
    }

    fn anonymous_digest_owner(
        &self,
        digest: u128,
    ) -> Option<&super::anon_structs::IssuedAnonymousNominalKey> {
        self.anonymous_digest_owners.get(&digest)
    }

    fn install_anonymous_digest_owner(
        &mut self,
        digest: u128,
        identity: super::anon_structs::IssuedAnonymousNominalKey,
    ) {
        self.anonymous_digest_owners.insert(digest, identity);
    }

    #[cfg(test)]
    fn forced_anonymous_digest(
        &self,
        _identity: &super::anon_structs::IssuedAnonymousNominalKey,
    ) -> Option<u128> {
        None
    }

    fn install_canonical_anonymous_type(
        &mut self,
        ty: Type,
        identity: super::anon_structs::IssuedAnonymousNominalKey,
    ) {
        self.canonical_anonymous_types.insert(ty, identity);
    }

    fn anonymous_struct_methods_mut(
        &mut self,
    ) -> &mut AHashMap<StructId, Vec<super::AnonMethodSig>> {
        &mut self.anon_struct_method_sigs
    }

    fn anonymous_struct_captures_mut(
        &mut self,
    ) -> &mut AHashMap<StructId, AHashMap<Spur, ConstValue>> {
        &mut self.anon_struct_captured_values
    }

    fn anonymous_struct_ids_mut(&mut self) -> &mut AHashSet<StructId> {
        &mut self.anonymous_struct_ids
    }

    fn anonymous_enum_ids_mut(&mut self) -> &mut AHashSet<EnumId> {
        &mut self.anonymous_enum_ids
    }

    fn set_anon_transfer_metadata(
        &mut self,
        struct_id: StructId,
        thread_bound: bool,
        unchecked_transfer_reason: Option<Arc<str>>,
    ) {
        self.anon_transfer_metadata
            .insert(struct_id, (thread_bound, unchecked_transfer_reason));
    }

    fn anon_transfer_metadata(&self, struct_id: StructId) -> Option<(bool, Option<Arc<str>>)> {
        self.anon_transfer_metadata.get(&struct_id).cloned()
    }

    fn register_synthesized_callable(
        &self,
        symbol: Spur,
        identity: super::anon_structs::IssuedFunctionInstanceKey,
    ) {
        self.anonymous_function_identities
            .borrow_mut()
            .insert(symbol, identity);
    }

    fn body_source_coordinate(&self, span: Span) -> Option<(Arc<str>, u32, u32)> {
        let locator = self.source.definition_source(&self.key)?;
        if locator.file_id != span.file_id {
            return None;
        }
        let (line, column) = rue_span::LineIndex::new(&locator.source_text).line_col(span.start);
        Some((locator.physical_path.clone(), line, column))
    }

    fn canonical_type_instance(
        &self,
        ty: Type,
    ) -> Result<super::anon_structs::IssuedTypeInstanceKey, crate::SemanticBodyExportFailure> {
        let recurse = |ty| self.canonical_type_instance(ty);
        Ok(match ty.kind() {
            TypeKind::I8 => TypeInstanceKey::I8,
            TypeKind::I16 => TypeInstanceKey::I16,
            TypeKind::I32 => TypeInstanceKey::I32,
            TypeKind::I64 => TypeInstanceKey::I64,
            TypeKind::U8 => TypeInstanceKey::U8,
            TypeKind::U16 => TypeInstanceKey::U16,
            TypeKind::U32 => TypeInstanceKey::U32,
            TypeKind::U64 => TypeInstanceKey::U64,
            TypeKind::Bool => TypeInstanceKey::Bool,
            TypeKind::Unit => TypeInstanceKey::Unit,
            TypeKind::Never => TypeInstanceKey::Never,
            TypeKind::ComptimeType => TypeInstanceKey::ComptimeType,
            TypeKind::F32 => TypeInstanceKey::F32,
            TypeKind::F64 => TypeInstanceKey::F64,
            TypeKind::ComptimeFloat => TypeInstanceKey::ComptimeFloat,
            TypeKind::Array(id) => {
                let (element, len) = self.type_pool.array_def(id);
                TypeInstanceKey::Array {
                    element: Node::new(recurse(element)?),
                    len,
                }
            }
            TypeKind::PtrConst(id) => {
                TypeInstanceKey::PtrConst(Node::new(recurse(self.type_pool.ptr_const_def(id))?))
            }
            TypeKind::PtrMut(id) => {
                TypeInstanceKey::PtrMut(Node::new(recurse(self.type_pool.ptr_mut_def(id))?))
            }
            TypeKind::Function(id) => {
                let def = self.type_pool.function_def(id);
                TypeInstanceKey::Function {
                    params: def
                        .params
                        .iter()
                        .map(|param| Ok((param.mode, Node::new(recurse(param.ty)?))))
                        .collect::<Result<Vec<_>, _>>()?,
                    result: Node::new(recurse(def.result)?),
                }
            }
            TypeKind::Struct(id) => match self.body_struct_identity(id)? {
                // A slice view is a synthetic builtin struct, but its durable
                // identity is its element type: the declaration-side resolver
                // and `export_type_local` both spell it `Slice`, so the body
                // export must too, or one anonymous method signature projects
                // to two different facts (RUE-2567).
                crate::NominalInstanceKey::Builtin { name, .. }
                    if self.type_pool.text_view_kind(id)
                        == Some(crate::types::TextViewKind::Slice) =>
                {
                    let def = self.type_pool.struct_def(id);
                    let Some(TypeKind::PtrConst(pointer)) =
                        def.fields.first().map(|field| field.ty.kind())
                    else {
                        return Err(crate::SemanticBodyExportFailure::UnsupportedType);
                    };
                    TypeInstanceKey::Slice {
                        element: Node::new(recurse(self.type_pool.ptr_const_def(pointer))?),
                        name,
                    }
                }
                crate::NominalInstanceKey::Builtin { kind, name } => {
                    TypeInstanceKey::BuiltinNominal { kind, name }
                }
                identity => TypeInstanceKey::Nominal(identity),
            },
            TypeKind::Enum(id) => match self.body_enum_identity(id)? {
                crate::NominalInstanceKey::Builtin { kind, name } => {
                    TypeInstanceKey::BuiltinNominal { kind, name }
                }
                identity => TypeInstanceKey::Nominal(identity),
            },
            TypeKind::Module(id) => {
                let (token, _) = self
                    .module_tokens
                    .borrow()
                    .get(&id)
                    .cloned()
                    .ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)?;
                TypeInstanceKey::Module(token)
            }
            TypeKind::Error => {
                return Err(crate::SemanticBodyExportFailure::MissingStableIdentity);
            }
        })
    }

    fn canonical_argument_value(
        &self,
        value: ConstValue,
    ) -> Result<
        CanonicalArgumentValue<SemanticDefinitionToken, SemanticModuleToken>,
        crate::SemanticBodyExportFailure,
    > {
        Ok(match value {
            ConstValue::Integer(value) => CanonicalArgumentValue::Integer(value),
            ConstValue::Bool(value) => CanonicalArgumentValue::Bool(value),
            ConstValue::Type(ty) => {
                CanonicalArgumentValue::Type(Node::new(self.canonical_type_instance(ty)?))
            }
            ConstValue::Function(symbol) => CanonicalArgumentValue::Function(Node::new(
                FunctionInstanceKey::Definition(self.function_identity(symbol.spur())?),
            )),
            // A module is never a comptime argument (10.4:6, RUE-2420).
            ConstValue::Module(_) => return Err(crate::SemanticBodyExportFailure::UnsupportedType),
            ConstValue::String(symbol) => {
                CanonicalArgumentValue::String(self.interner.resolve(&symbol.spur()).into())
            }
            ConstValue::Float(symbol) => {
                CanonicalArgumentValue::Float(self.interner.resolve(&symbol.spur()).into())
            }
            ConstValue::Unit => CanonicalArgumentValue::Unit,
            ConstValue::Aggregate(aggregate) => {
                CanonicalArgumentValue::Aggregate(Node::new(crate::CanonicalAggregateValue {
                    ty: Node::new(self.canonical_type_instance(aggregate.ty)?),
                    kind: match &aggregate.kind {
                        crate::sema::ConstAggregateKind::Struct(values) => {
                            crate::CanonicalAggregateKind::Struct(
                                values
                                    .iter()
                                    .map(|v| self.canonical_argument_value(v.clone()))
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into(),
                            )
                        }
                        crate::sema::ConstAggregateKind::Array(values) => {
                            crate::CanonicalAggregateKind::Array(
                                values
                                    .iter()
                                    .map(|v| self.canonical_argument_value(v.clone()))
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into(),
                            )
                        }
                        crate::sema::ConstAggregateKind::Enum { variant, payload } => {
                            crate::CanonicalAggregateKind::Enum {
                                variant: *variant,
                                payload: payload
                                    .iter()
                                    .map(|v| self.canonical_argument_value(v.clone()))
                                    .collect::<Result<Vec<_>, _>>()?
                                    .into(),
                            }
                        }
                    },
                }))
            }
        })
    }

    fn function_identity(
        &self,
        symbol: Spur,
    ) -> Result<SemanticDefinitionToken, crate::SemanticBodyExportFailure> {
        let token = self
            .function_token_for_symbol(symbol)
            .map(|(token, _)| token);
        token.ok_or(crate::SemanticBodyExportFailure::MissingStableIdentity)
    }

    fn stable_definition_symbol_component(&self, token: &SemanticDefinitionToken) -> String {
        format!("d{}-{}", token.issuer(), token.slot())
    }

    fn stable_module_symbol_component(&self, token: &SemanticModuleToken) -> String {
        format!("m{}-{}", token.issuer(), token.slot())
    }

    fn replace_active_anonymous_producer(
        &mut self,
        producer: Option<super::anon_structs::IssuedStableProducerId>,
    ) -> Option<super::anon_structs::IssuedStableProducerId> {
        std::mem::replace(&mut self.active_anonymous_producer, producer)
    }

    fn active_anonymous_producer(&self) -> Option<&super::anon_structs::IssuedStableProducerId> {
        self.active_anonymous_producer.as_ref()
    }

    fn set_anon_struct_type_subst(&mut self, struct_id: StructId, subst: AHashMap<Spur, Type>) {
        self.anon_struct_type_subst.insert(struct_id, subst);
    }

    fn anon_struct_type_subst(&self, struct_id: StructId) -> AHashMap<Spur, Type> {
        self.anon_struct_type_subst
            .get(&struct_id)
            .cloned()
            .unwrap_or_default()
    }

    fn anon_struct_captured_values(&self, struct_id: StructId) -> AHashMap<Spur, ConstValue> {
        self.anon_struct_captured_values
            .get(&struct_id)
            .cloned()
            .unwrap_or_default()
    }
}

impl<P, S, K, M> AnalysisLedgers for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn record_expression_analysis_breakdown(&mut self, breakdown: ExpressionAnalysisBreakdown) {
        self.expression_breakdown = Some(breakdown);
    }

    fn body_declaration_type_observer(
        &self,
    ) -> Option<&(
        FileId,
        String,
        Option<String>,
        DeclarationTypeDependencySourceKind,
        DeclarationTypeDependencyKind,
    )> {
        None
    }

    fn body_analysis_work_mut(&mut self) -> &mut BodyAnalysisWork {
        &mut self.body_work
    }

    fn record_resolved_declaration_type(&mut self, _ty: Type) {}

    fn body_analysis_error_recovery(&self) -> bool {
        self.recover_body_errors
    }

    fn body_analysis_error_is_recoverable(&self, error: &CompileError) -> bool {
        is_statement_recoverable(error)
    }

    fn body_analysis_first_recovered_error(&self) -> Option<CompileError> {
        self.recovered_errors.first().cloned()
    }

    fn body_analysis_recovered_errors_mut(&mut self) -> &mut Vec<CompileError> {
        &mut self.recovered_errors
    }

    fn body_dependency_observer(&self) -> Option<super::AnalyzedBodyOwnerEvent> {
        None
    }

    fn record_body_named_dependency(&mut self, _target: super::NamedConstDependencyTargetEvent) {}

    fn record_body_callable_dependency(&mut self, _symbol: Spur) {}

    fn record_specialization_dependency(
        &mut self,
        _identity: FunctionInstanceKey<SemanticDefinitionToken, SemanticModuleToken>,
    ) {
    }

    fn deferred_requirements_gates_mut(&mut self) -> &mut Vec<super::DeferredRequirement> {
        &mut self.deferred_requirements
    }
}

impl<P, S, K, M> ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn transfer_requirements(&self) -> CompileResult<Vec<ProviderTransferRequirement>> {
        self.deferred_requirements
            .iter()
            .filter(|gate| gate.kind == super::DeferredRequirementKind::Transferable)
            .map(|gate| {
                Ok(ProviderTransferRequirement {
                    ty: self.export_body_type(gate.ty).map_err(|failure| {
                        CompileError::without_span(ErrorKind::OutputPublication(format!(
                            "transfer gate type export failed: {failure:?}"
                        )))
                    })?,
                    span: gate.span,
                })
            })
            .collect()
    }
}

impl<P, S, K, M> DiagnosticPresentation for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    fn has_ctor_type_display(&self, ty: Type) -> bool {
        self.ctor_displays.contains_key(&ty)
    }

    fn record_body_ctor_type_display(&mut self, ty: Type, display: String) {
        self.ctor_displays.insert(ty, display);
    }

    fn friendly_type_display(&self, ty: Type) -> String {
        Self::friendly_type_display(self, ty)
    }

    fn friendly_type_display_pair(&self, expected: Type, found: Type) -> (String, String) {
        Self::friendly_type_display_pair(self, expected, found)
    }

    fn anonymous_type_locality(&self, ty: Type) -> super::AnonymousLocality {
        Self::anonymous_type_locality(self, ty)
    }

    fn record_anonymous_binding(
        &mut self,
        identity: &super::anon_structs::IssuedAnonymousNominalKey,
        binding: Arc<str>,
        line: Option<u32>,
    ) {
        self.anon_bindings.insert(
            identity.with_canonical_producer().into_owned(),
            (binding, line),
        );
    }
}

/// The umbrella host contract; the capability impls above supply
/// every method, so nothing remains to implement here.
impl<P, S, K, M> OrdinaryBodyAnalysisHost for ProviderBodyHost<'_, P, S, K, M>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
}

#[cfg(test)]
pub(crate) struct ConsultedAnonymousConflictProbe {
    pub(super) result: CompileResult<(Type, bool)>,
    pub(super) export_result:
        Result<Arc<[crate::SemanticProducedAnonymousNominal]>, crate::SemanticBodyExportFailure>,
    pub(super) generated_symbol_was_added: bool,
    pub(super) additional_canonical_type_was_published: bool,
    pub(super) type_pool_len_changed: bool,
}

/// Exercise the production host/ordinary-engine mint boundary with a
/// deliberately counterfeit consulted registry. The two pre-existing live
/// types are test input; the probe reports whether lookup incorrectly minted
/// and published a third type after detecting their shared identity.
#[cfg(test)]
pub(super) fn probe_consulted_anonymous_struct_conflict<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    key: K,
    name: &str,
    durable_identity: &crate::AnonymousNominalKey<K, M>,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
) -> CompileResult<ConsultedAnonymousConflictProbe>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let owner_file = bundle.source_file_id().ok_or_else(|| {
        CompileError::without_span(ErrorKind::InvalidCompilerInput(
            "conflict probe body has no source file".into(),
        ))
    })?;
    let mut host = ProviderBodyHost::new(
        provider,
        source,
        bundle,
        key,
        owner_file,
        name,
        crate::StableDefinitionKind::Function,
        None,
        Target::host().ok_or_else(|| {
            CompileError::without_span(ErrorKind::InvalidCompilerInput(
                "conflict probe target is unavailable".into(),
            ))
        })?,
        PreviewFeatures::new(),
        well_known,
    )
    .map_err(identity_mint_compile_error)?
    .ok_or_else(|| {
        CompileError::without_span(ErrorKind::InvalidCompilerInput(
            "conflict probe host could not be constructed".into(),
        ))
    })?;
    let identity = host
        .register_and_issue_anonymous_identity(durable_identity)
        .ok_or_else(|| {
            CompileError::without_span(ErrorKind::InvalidCompilerInput(
                "conflict probe identity could not be issued".into(),
            ))
        })?;
    let first = Type::new_struct(host.type_pool.reserve_struct_id());
    let second = Type::new_struct(host.type_pool.reserve_struct_id());
    for (ty, name, field, field_ty) in [
        (first, "counterfeit_a", "a", Type::I32),
        (second, "counterfeit_b", "b", Type::I64),
    ] {
        let id = ty.as_struct().expect("probe types are structs");
        // Both counterfeit records are otherwise complete; this probe isolates
        // conflicting identity/shape facts rather than missing transfer facts.
        host.anon_transfer_metadata.insert(id, (false, None));
        let name_spur = host.intern_name(name).ok_or_else(|| {
            CompileError::without_span(ErrorKind::InvalidCompilerInput(
                "conflict probe symbol could not be interned".into(),
            ))
        })?;
        host.type_pool.complete_struct_registration(
            id,
            name_spur,
            crate::types::StructDef {
                name: Arc::from(name),
                fields: vec![crate::types::StructField {
                    name: field.to_owned(),
                    ty: field_ty,
                }],
                is_copy: true,
                is_linear: false,
                declared_linear: false,
                destructor: None,
                is_builtin: false,
                is_pub: false,
                file_id: FileId::DEFAULT,
            },
        );
    }
    host.consulted_anonymous_types
        .borrow_mut()
        .extend([(first, identity.clone()), (second, identity.clone())]);
    host.canonical_anonymous_types
        .extend([(first, identity.clone()), (second, identity.clone())]);
    let generated_before = host.generated_structs.len();
    let canonical_before = host.canonical_anonymous_types.len();
    let type_pool_len_before = host.type_pool.len();
    let result = OrdinaryBodyEngine::new(&mut host).find_or_create_anon_struct(
        identity,
        &[],
        &[],
        false,
        None,
        &AHashMap::new(),
    );
    let export_result = host.produced_anonymous_nominals(&AHashSet::new());
    Ok(ConsultedAnonymousConflictProbe {
        result,
        export_result,
        generated_symbol_was_added: host.generated_structs.len() != generated_before,
        additional_canonical_type_was_published: host.canonical_anonymous_types.len()
            != canonical_before,
        type_pool_len_changed: host.type_pool.len() != type_pool_len_before,
    })
}

/// Run the canonical ordinary expression engine over one exact local RIR.
fn identity_mint_compile_error(error: super::body_identity::IdentityMintError) -> CompileError {
    match error {
        super::body_identity::IdentityMintError::Interner(kind) => {
            CompileError::without_span(rue_error::interner_error_kind(
                kind,
                format!("provider semantic interner failed while minting a symbol: {kind}"),
            ))
        }
        other => CompileError::without_span(ErrorKind::InternalError(format!(
            "provider identity bootstrap failed: {other:?}"
        ))),
    }
}

pub fn analyze_provider_ordinary_body<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    key: K,
    name: &str,
    owner_kind: crate::StableDefinitionKind,
    owner_name: Option<&str>,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
) -> Result<ProviderOrdinaryBody<K, M>, rue_error::CompileErrors>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>
        + Clone,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let result = analyze_provider_ordinary_body_with_recovery(
        provider,
        source.clone(),
        bundle,
        key.clone(),
        name,
        owner_kind,
        owner_name,
        target,
        preview.clone(),
        well_known,
        false,
    );
    if result
        .as_ref()
        .err()
        .and_then(|errors| errors.first())
        .is_some_and(is_statement_recoverable)
    {
        analyze_provider_ordinary_body_with_recovery(
            provider, source, bundle, key, name, owner_kind, owner_name, target, preview,
            well_known, true,
        )
    } else {
        result
    }
}

fn analyze_provider_ordinary_body_with_recovery<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    key: K,
    name: &str,
    owner_kind: crate::StableDefinitionKind,
    owner_name: Option<&str>,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
    recover_body_errors: bool,
) -> Result<ProviderOrdinaryBody<K, M>, rue_error::CompileErrors>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>
        + Clone,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let result = (|| -> Result<ProviderOrdinaryBody<K, M>, rue_error::CompileErrors> {
        let owner_file = bundle
            .source_file_id()
            .or_else(provider_body_test_owner_file)
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "provider body RIR does not have one source file".into(),
                ))
            })?;
        let host_setup_started = Instant::now();
        let mut host = ProviderBodyHost::new(
            provider, source, bundle, key, owner_file, name, owner_kind, owner_name, target,
            preview, well_known,
        )
        .map_err(identity_mint_compile_error)?
        .ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "provider body host could not be constructed".into(),
            ))
        })?;
        host.recover_body_errors = recover_body_errors;
        let initial_anonymous_identities = host
            .canonical_anonymous_types
            .values()
            .cloned()
            .collect::<AHashSet<_>>();
        let infer = InferenceContext::new(&host);
        let host_setup_ns = elapsed_ns(host_setup_started);
        let expression_engine_started = Instant::now();
        let (analyzed, body_span) = match owner_kind {
            crate::StableDefinitionKind::Function => {
                let info = host
                    .endpoint
                    .endpoint_function_info(host.function_symbol)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UndefinedFunction(
                            name.to_owned(),
                        ))
                    })?;
                let declaration = host
                    .endpoint
                    .first_free_function(name, owner_file)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UndefinedFunction(
                            name.to_owned(),
                        ))
                    })?;
                host.reject_free_function_accessor(declaration)?;
                let (return_type, body) = match &host.rir.rir().get(declaration).data {
                    InstData::FnDecl {
                        return_type, body, ..
                    } => (*return_type, *body),
                    _ => unreachable!("registered provider function points at FnDecl"),
                };
                let body_span = host.rir.rir().get(body).span;
                // The durable call-site signature may normalize body-local types
                // such as `Str(N)` to their coercion surface. Resolve the exact
                // declared return spelling for body checking; explicit parameters
                // retain their exact canonical facts and need no second lookup.
                let return_type = host.resolve_body_type(return_type, info.span)?;
                let params = host
                    .state
                    .param_data(info.params)
                    .iter()
                    .map(|(name, ty, mode, comptime)| (*name, *ty, *mode, *comptime))
                    .collect();
                host.endpoint
                    .finalize_containment_metadata()
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                            "provider function containment metadata is unavailable".into(),
                        ))
                    })?;
                let analysis = OrdinaryBodyEngine::new(&mut host).analyze_single_function_resolved(
                    &infer,
                    name,
                    return_type,
                    params,
                    body,
                    info.span,
                    info.allow_unused_variable,
                    info.allow_unreachable_code,
                    crate::StableDefinitionKind::Function,
                );
                let recovered_errors = host.recovered_errors.clone();
                (
                    recover_body_analysis(recovered_errors, analysis)?,
                    body_span,
                )
            }
            crate::StableDefinitionKind::Method
            | crate::StableDefinitionKind::AssociatedFunction => {
                let owner_name = owner_name.ok_or_else(|| {
                    CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                        "provider member body has no owner".into(),
                    ))
                })?;
                let declaration = host
                    .endpoint
                    .named_method_declaration(owner_file, owner_name, name)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UndefinedFunction(
                            name.to_owned(),
                        ))
                    })?;
                let info = host
                    .calls
                    .method_info(&host.key, owner_file, owner_name, name)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UndefinedFunction(
                            name.to_owned(),
                        ))
                    })?;
                let (return_type, body) = match &host.rir.rir().get(declaration).data {
                    InstData::FnDecl {
                        return_type, body, ..
                    } => (*return_type, *body),
                    _ => unreachable!("registered provider member points at FnDecl"),
                };
                let body_span = host.rir.rir().get(body).span;
                // `Self` names the owner wherever a type is expected in the
                // result, composite or not (`-> [Self; 2]`, spec 6.4:18).
                let self_substitution = host
                    .intern_name("Self")
                    .map(|symbol| AHashMap::from_iter([(symbol, info.struct_type)]));
                let return_type = host.resolve_body_type_with_substitutions(
                    return_type,
                    info.span,
                    self_substitution.as_ref(),
                    None,
                    None,
                )?;
                let params = host
                    .state
                    .param_data(info.params)
                    .iter()
                    .map(|(name, ty, mode, comptime)| (*name, *ty, *mode, *comptime))
                    .collect();
                let full_name = host.member_callable_name(
                    info.struct_type
                        .as_struct()
                        .expect("named method receiver must be a struct"),
                    name,
                    info.has_self,
                );
                let full_symbol = host.intern_name_at(&full_name, body_span)?;
                let owner_token = host.function_tokens.borrow()[&host.function_symbol].clone();
                host.function_tokens
                    .borrow_mut()
                    .insert(full_symbol, owner_token);
                host.endpoint
                    .finalize_containment_metadata()
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                            "provider method containment metadata is unavailable".into(),
                        ))
                    })?;
                let analysis = OrdinaryBodyEngine::new(&mut host).analyze_named_method_resolved(
                    &infer,
                    &full_name,
                    return_type,
                    params,
                    body,
                    info.span,
                    info.struct_type,
                    info.has_self,
                    info.self_mode,
                    info.self_is_mut,
                    info.returns_borrow,
                    info.returns_inout,
                );
                let recovered_errors = host.recovered_errors.clone();
                (
                    recover_body_analysis(recovered_errors, analysis)?,
                    body_span,
                )
            }
            crate::StableDefinitionKind::Destructor => {
                let owner_name = owner_name.ok_or_else(|| {
                    CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                        "provider destructor body has no owner".into(),
                    ))
                })?;
                let declaration = host
                    .endpoint
                    .destructor(owner_file, owner_name)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UndefinedFunction(
                            format!("{owner_name}.__drop"),
                        ))
                    })?;
                let (body, declaration_span) = match &host.rir.rir().get(declaration).data {
                    InstData::DropFnDecl { body, .. } => {
                        (*body, host.rir.rir().get(declaration).span)
                    }
                    _ => unreachable!("registered provider destructor points at DropFnDecl"),
                };
                let body_span = host.rir.rir().get(body).span;
                let owner_symbol = host.intern_name_at(owner_name, body_span)?;
                let owner_type = host
                    .nominal_type_for_symbol(owner_file, owner_symbol)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UnknownType(
                            owner_name.to_owned(),
                        ))
                    })?;
                let full_name = format!(
                    "{}.__drop",
                    host.type_pool.struct_symbol_name(
                        owner_type
                            .as_struct()
                            .expect("named destructor owner must be a struct")
                    )
                );
                let full_symbol = host.intern_name_at(&full_name, body_span)?;
                let owner_token = host.function_tokens.borrow()[&host.function_symbol].clone();
                host.function_tokens
                    .borrow_mut()
                    .insert(full_symbol, owner_token);
                host.endpoint
                    .finalize_containment_metadata()
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                            "provider destructor containment metadata is unavailable".into(),
                        ))
                    })?;
                let analysis = OrdinaryBodyEngine::new(&mut host).analyze_named_destructor(
                    &infer,
                    &full_name,
                    body,
                    declaration_span,
                    owner_type,
                );
                let recovered_errors = host.recovered_errors.clone();
                (
                    recover_body_analysis(recovered_errors, analysis)?,
                    body_span,
                )
            }
            // A test declaration is an ordinary `()`-returning, parameterless
            // body (ADR-0083 §1), so it reuses the free-function mechanics
            // above rather than forking a second analysis path. The only
            // difference is where the declaration is found — its own RIR
            // index, since a test's name is not a callable name.
            crate::StableDefinitionKind::Test => {
                let declaration = host.endpoint.first_test(name, owner_file).ok_or_else(|| {
                    CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(format!(
                        "test declaration `{name}` has no RIR declaration"
                    )))
                })?;
                let instruction = host.rir.rir().get(declaration);
                let declaration_span = instruction.span;
                let InstData::FnDecl {
                    return_type,
                    body,
                    directives,
                    ..
                } = &instruction.data
                else {
                    unreachable!("registered provider test points at FnDecl")
                };
                let (return_type, body, directives) = (*return_type, *body, directives.clone());
                let body_span = host.rir.rir().get(body).span;
                let allow = |warning| {
                    rue_rir::directives_allow(
                        host.rir.rir_interner(),
                        host.rir.rir().directives(&directives).iter(),
                        warning,
                    )
                };
                let allow_unused_variable = allow(WarningName::UnusedVariable);
                let allow_unreachable_code = allow(WarningName::UnreachableCode);
                let return_type = host.resolve_body_type(return_type, declaration_span)?;
                host.endpoint
                    .finalize_containment_metadata()
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                            "provider test containment metadata is unavailable".into(),
                        ))
                    })?;
                let analysis = OrdinaryBodyEngine::new(&mut host).analyze_single_function_resolved(
                    &infer,
                    name,
                    return_type,
                    Vec::new(),
                    body,
                    declaration_span,
                    allow_unused_variable,
                    allow_unreachable_code,
                    crate::StableDefinitionKind::Test,
                );
                let recovered_errors = host.recovered_errors.clone();
                (
                    recover_body_analysis(recovered_errors, analysis)?,
                    body_span,
                )
            }
            _ => {
                return Err(CompileError::without_span(
                    rue_error::ErrorKind::InvalidCompilerInput(
                        "provider body request does not own an executable body".into(),
                    ),
                )
                .into());
            }
        };
        let expression_engine_ns = elapsed_ns(expression_engine_started);
        let expression_breakdown = host
            .expression_breakdown
            .expect("provider ordinary body analysis records its expression breakdown");
        let specialization_selection_started = Instant::now();
        let (mut function, warnings, strings, referenced_functions, referenced_methods) = analyzed;
        function.ordinary_owner = Some(host.owner);
        let (function, selected_calls, mut referenced_specializations) =
            crate::specialize::select_provider_body_specializations(&mut host, function)?;
        referenced_specializations.extend(referenced_methods.iter().filter_map(
            |(owner, method)| {
                let info = host.method_info_for_symbol(*owner, *method)?;
                let callable = host.member_callable_symbol(
                    *owner,
                    host.interner.resolve(method),
                    info.has_self,
                )?;
                host.anonymous_function_identities
                    .borrow()
                    .get(&callable)
                    .cloned()
            },
        ));
        referenced_specializations
            .extend(host.observed_comptime_producers.borrow().iter().cloned());
        host.specialized_function_identities.borrow_mut().extend(
            selected_calls
                .iter()
                .zip(referenced_specializations.iter())
                .map(|((symbol, _), instance)| (*symbol, instance.clone())),
        );
        let selected_calls = selected_calls.into_iter().collect::<AHashMap<_, _>>();
        let specialization_selection_ns = elapsed_ns(specialization_selection_started);
        let body_export_started = Instant::now();
        let export = super::semantic_body_export::export_body(
            &host,
            host.owner,
            body_span,
            &function,
            &strings,
            &warnings,
            Some(&selected_calls),
            &referenced_methods,
        )
        .map_err(|failure| {
            CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                "provider body export failed: {failure:?}"
            )))
        })?;
        let body_export_ns = elapsed_ns(body_export_started);
        let result_projection_started = Instant::now();
        let mut referenced_definitions = referenced_functions
            .iter()
            .filter_map(|symbol| {
                host.function_tokens
                    .borrow()
                    .get(symbol)
                    .map(|(_, key)| key.clone())
            })
            .collect::<AHashSet<_>>();
        referenced_definitions.extend(
            referenced_methods
                .iter()
                .filter_map(|(owner, method)| host.named_method_definition(*owner, *method)),
        );
        let referenced_definitions = referenced_definitions.into_iter().collect();
        let referenced_values = host
            .observed_named_definitions
            .borrow()
            .iter()
            .cloned()
            .collect();
        let produced_anonymous_nominals = host
            .produced_anonymous_nominals(&initial_anonymous_identities)
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                    "provider ordinary produced-nominal export failed: {failure:?}"
                )))
            })?;
        let work = host
            .provider_body_work
            .snapshot()
            .with_expression_breakdown(expression_breakdown);
        let transfer_requirements = host.transfer_requirements()?;
        let definition_tokens = host
            .function_tokens
            .into_inner()
            .into_values()
            .chain(host.nominal_tokens.into_inner().into_values())
            .chain(
                host.anonymous_definition_tokens
                    .into_inner()
                    .into_iter()
                    .map(|(key, token)| (token, key)),
            )
            .collect();
        let module_tokens = host.module_tokens.into_inner().into_values().collect();
        let result_projection_ns = elapsed_ns(result_projection_started);
        publish_provider_body_breakdown(
            host_setup_ns,
            expression_engine_ns,
            specialization_selection_ns,
            body_export_ns,
            result_projection_ns,
            expression_breakdown,
        );
        check_shared_interner(bundle.symbol_space(), "ordinary provider analysis")?;
        Ok(ProviderOrdinaryBody {
            owner: host.owner,
            work,
            export,
            body_span,
            function,
            warnings,
            strings,
            referenced_functions,
            referenced_definitions,
            referenced_values,
            referenced_specializations,
            produced_anonymous_nominals,
            type_pool: host.type_pool,
            interner: host.interner,
            definition_tokens,
            module_tokens,
            transfer_requirements,
        })
    })();
    finish_provider_result(
        result,
        check_shared_interner(bundle.symbol_space(), "ordinary provider analysis"),
    )
}

fn anonymous_member_in_producer(
    rir: &rue_rir::Rir,
    interner: &ThreadedRodeo,
    producer_root: InstRef,
    owner_anchor: &rue_rir::RirStructuralAnchor,
    member: &crate::AnonymousMemberKey,
) -> Result<InstRef, &'static str> {
    let member_symbol = interner
        .get(member.name.as_ref())
        .ok_or("anonymous member name is absent from its producer artifact")?;
    let mut pending = vec![producer_root];
    let mut visited = AHashSet::new();
    let mut owner_found = false;
    let mut declaration = None;
    while let Some(reference) = pending.pop() {
        if !visited.insert(reference) {
            continue;
        }
        let instruction = rir.get(reference);
        if let InstData::AnonStructType {
            anchor, methods, ..
        } = &instruction.data
        {
            // Anonymous method bodies are independent semantic producers. A
            // nested producer can legitimately reuse the same relative anchor,
            // so never cross method edges while locating an owner in this root.
            if anchor != owner_anchor {
                continue;
            }
            if owner_found {
                return Err("anonymous owner anchor is duplicated in its producer artifact");
            }
            owner_found = true;
            for method_ref in rir.anon_struct_methods(methods) {
                let InstData::FnDecl { name, has_self, .. } = &rir.get(method_ref).data else {
                    return Err("anonymous owner method edge does not reference a function");
                };
                let kind =
                    if crate::drop_glue::is_anonymous_destructor(interner.resolve(name), *has_self)
                    {
                        crate::AnonymousMemberKind::Destructor
                    } else if *has_self {
                        crate::AnonymousMemberKind::Method
                    } else {
                        crate::AnonymousMemberKind::AssociatedFunction
                    };
                if *name == member_symbol
                    && kind == member.kind
                    && declaration.replace(method_ref).is_some()
                {
                    return Err("anonymous member is duplicated in its producer artifact");
                }
            }
            continue;
        }
        rir.child_instructions(reference, &mut pending);
    }
    if !owner_found {
        return Err("anonymous owner anchor is absent from its producer artifact");
    }
    declaration.ok_or("anonymous member is absent from its producer artifact")
}

fn anonymous_producer_root<K, M>(
    rir: &rue_rir::Rir,
    interner: &ThreadedRodeo,
    candidate_root: InstRef,
    source_key: &K,
    producer: &crate::StableProducerId<K, M>,
) -> Result<InstRef, &'static str>
where
    K: Eq,
{
    match producer {
        crate::StableProducerId::Definition(key) if key == source_key => Ok(candidate_root),
        crate::StableProducerId::Definition(_) => {
            Err("anonymous producer definition disagrees with its candidate artifact")
        }
        crate::StableProducerId::Function(function) => {
            anonymous_function_producer_root(rir, interner, candidate_root, source_key, function)
        }
    }
}

fn anonymous_function_producer_root<K, M>(
    rir: &rue_rir::Rir,
    interner: &ThreadedRodeo,
    candidate_root: InstRef,
    source_key: &K,
    function: &crate::FunctionInstanceKey<K, M>,
) -> Result<InstRef, &'static str>
where
    K: Eq,
{
    match function {
        crate::FunctionInstanceKey::Definition(key) if key == source_key => Ok(candidate_root),
        crate::FunctionInstanceKey::Definition(_) => {
            Err("anonymous function producer disagrees with its candidate artifact")
        }
        crate::FunctionInstanceKey::Specialization { base, .. } => {
            anonymous_function_producer_root(rir, interner, candidate_root, source_key, base)
        }
        crate::FunctionInstanceKey::AnonymousMember { owner, member } => {
            let crate::TypeInstanceKey::Nominal(crate::NominalInstanceKey::Anonymous(owner)) =
                owner.as_ref()
            else {
                return Err("nested anonymous producer has a non-anonymous owner");
            };
            let producer_root = anonymous_producer_root(
                rir,
                interner,
                candidate_root,
                source_key,
                &owner.producer,
            )?;
            anonymous_member_in_producer(rir, interner, producer_root, &owner.anchor, member)
        }
        crate::FunctionInstanceKey::DropGlue(_) => {
            Err("drop glue cannot produce an anonymous member body")
        }
        crate::FunctionInstanceKey::ErrorPrinter(_) => {
            Err("an error printer cannot produce an anonymous member body")
        }
        crate::FunctionInstanceKey::TestDispatcher => {
            Err("the test dispatcher cannot produce an anonymous member body")
        }
    }
}

/// Run one exact anonymous-member request from the canonical artifact of the
/// named declaration that ultimately produced its owner. Producer boundaries,
/// structural anchors, and exact member identity select the nested declaration
/// without source assembly, parsing, AstGen, or a fake named owner.
pub fn analyze_provider_anonymous_body<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    candidate_root: InstRef,
    source_key: K,
    owner: &TypeInstanceKey<K, M>,
    member: &crate::AnonymousMemberKey,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
) -> Result<ProviderAnonymousBody<K, M>, rue_error::CompileErrors>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>
        + Clone,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let result = analyze_provider_anonymous_body_with_recovery(
        provider,
        source.clone(),
        bundle,
        candidate_root,
        source_key.clone(),
        owner,
        member,
        target,
        preview.clone(),
        well_known,
        false,
    );
    if result
        .as_ref()
        .err()
        .and_then(|errors| errors.first())
        .is_some_and(is_statement_recoverable)
    {
        analyze_provider_anonymous_body_with_recovery(
            provider,
            source,
            bundle,
            candidate_root,
            source_key,
            owner,
            member,
            target,
            preview,
            well_known,
            true,
        )
    } else {
        result
    }
}

fn analyze_provider_anonymous_body_with_recovery<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    candidate_root: InstRef,
    source_key: K,
    owner: &TypeInstanceKey<K, M>,
    member: &crate::AnonymousMemberKey,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
    recover_body_errors: bool,
) -> Result<ProviderAnonymousBody<K, M>, rue_error::CompileErrors>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let result = (|| -> Result<ProviderAnonymousBody<K, M>, rue_error::CompileErrors> {
        let owner_file = bundle.source_file_id().ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "provider anonymous body RIR does not have one source file".into(),
            ))
        })?;
        let TypeInstanceKey::Nominal(crate::NominalInstanceKey::Anonymous(durable_owner)) = owner
        else {
            return Err(
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member owner is not an anonymous nominal".into(),
                ))
                .into(),
            );
        };
        let declaration = {
            let view = bundle.view();
            let producer_root = anonymous_producer_root(
                view.rir(),
                view.rir_interner(),
                candidate_root,
                &source_key,
                &durable_owner.producer,
            )
            .map_err(|detail| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    detail.into(),
                ))
            })?;
            anonymous_member_in_producer(
                view.rir(),
                view.rir_interner(),
                producer_root,
                &durable_owner.anchor,
                member,
            )
            .map_err(|detail| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    detail.into(),
                ))
            })?
        };
        let host_setup_started = Instant::now();
        let mut host = ProviderBodyHost::new(
            provider,
            source,
            bundle,
            source_key.clone(),
            owner_file,
            member.name.as_ref(),
            match member.kind {
                crate::AnonymousMemberKind::Method => crate::StableDefinitionKind::Method,
                crate::AnonymousMemberKind::AssociatedFunction => {
                    crate::StableDefinitionKind::AssociatedFunction
                }
                crate::AnonymousMemberKind::Destructor => crate::StableDefinitionKind::Destructor,
            },
            None,
            target,
            preview,
            well_known,
        )
        .map_err(identity_mint_compile_error)?
        .ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "provider anonymous body host could not be constructed".into(),
            ))
        })?;
        host.recover_body_errors = recover_body_errors;
        host.current_declaration_override = Some(declaration);
        let issued_owner = host
            .register_and_issue_anonymous_identity(durable_owner)
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member owner identities are unavailable".into(),
                ))
            })?;
        host.endpoint
            .register_anonymous_nominal(issued_owner.clone(), (**durable_owner).clone());
        let owner_type = host
            .state
            .identity_context()
            .pool_mut()
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member owner identity pool is unavailable".into(),
                ))
            })?
            .resolve_provider_type(&crate::SemanticImportType::AnonymousNominal(
                (**durable_owner).clone(),
            ))
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(format!(
                    "anonymous member owner shape is unavailable: {failure:?}"
                )))
            })?;
        host.endpoint
            .finalize_containment_metadata()
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member owner containment metadata is unavailable".into(),
                ))
            })?;
        let struct_id = owner_type.as_struct().ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "anonymous member owner is not a struct".into(),
            ))
        })?;
        host.canonical_anonymous_types
            .insert(owner_type, issued_owner.clone());
        host.anon_struct_identities
            .insert(issued_owner.clone(), struct_id);
        host.anonymous_struct_ids.insert(struct_id);
        let type_captures = host.source.anonymous_type_captures(durable_owner);
        let mut type_subst = AHashMap::with_capacity(type_captures.len());
        for (name, durable_type) in type_captures {
            let ty = host
                .state
                .identity_context()
                .pool_mut()
                .and_then(|mut pool| pool.resolve_provider_type(&durable_type).ok())
                .ok_or_else(|| {
                    CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                        "anonymous member type capture cannot be materialized".into(),
                    ))
                })?;
            let symbol = host.intern_name_at(
                ty.safe_name_with_pool(Some(&host.type_pool)),
                host.rir.rir().get(declaration).span,
            )?;
            if let Some(id) = ty.as_struct() {
                host.generated_structs.insert(symbol, id);
            } else if let Some(id) = ty.as_enum() {
                host.generated_enums.insert(symbol, id);
            }
            if host.endpoint.durable_anonymous_identity(ty).is_some() {
                host.issued_anonymous_identity_for_type(ty).ok_or_else(|| {
                    CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                        "anonymous member type capture identity cannot be issued".into(),
                    ))
                })?;
            } else if host.endpoint.durable_named_identity(ty).is_some() {
                host.ensure_named_nominal_identity(ty, host.interner.resolve(&symbol))
                    .map_err(|_| {
                        CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                            "anonymous member type capture identity cannot be registered".into(),
                        ))
                    })?;
            }
            type_subst.insert(
                host.intern_name_at(name.as_ref(), host.rir.rir().get(declaration).span)?,
                ty,
            );
        }
        // A constructor applied to a bound parameter during that function's
        // skolem check (`Wrap(T)` inside `fn f(comptime T: Show, ..)`)
        // captures the skolem, and a member body may call its requirements
        // (`self.a.show()`). Their members exist only once synthesized,
        // exactly as for a specialization's own type arguments (6.8:20,
        // RUE-2210).
        let captured_types = type_subst.values().copied().collect::<Vec<_>>();
        OrdinaryBodyEngine::new(&mut host).prepare_skolems(&captured_types)?;
        if !type_subst.is_empty() {
            host.anon_struct_type_subst.insert(struct_id, type_subst);
        }
        let value_captures = host.source.anonymous_value_captures(durable_owner);
        let mut captured_values = AHashMap::with_capacity(value_captures.len());
        for (name, durable_value) in value_captures {
            let value = host
                .materialize_durable_const_value(&durable_value)
                .ok_or_else(|| {
                    CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                        "anonymous member value capture cannot be materialized".into(),
                    ))
                })?;
            captured_values.insert(
                host.intern_name_at(name.as_ref(), host.rir.rir().get(declaration).span)?,
                value,
            );
        }
        if !captured_values.is_empty() {
            host.anon_struct_captured_values
                .insert(struct_id, captured_values);
        }
        let initial_anonymous_identities = host
            .canonical_anonymous_types
            .values()
            .cloned()
            .collect::<AHashSet<_>>();

        let (params, body, has_self, self_mode, self_is_mut, returns_borrow, returns_inout, span) =
            match &host.rir.rir().get(declaration).data {
                InstData::FnDecl {
                    params,
                    body,
                    has_self,
                    self_mode,
                    self_is_mut,
                    returns_borrow,
                    returns_inout,
                    ..
                } => (
                    params.clone(),
                    *body,
                    *has_self,
                    *self_mode,
                    *self_is_mut,
                    *returns_borrow,
                    *returns_inout,
                    host.rir.rir().get(declaration).span,
                ),
                _ => {
                    return Err(CompileError::without_span(
                        rue_error::ErrorKind::InvalidCompilerInput(
                            "anonymous member fragment did not lower to a method".into(),
                        ),
                    )
                    .into());
                }
            };
        let expected_kind =
            if crate::drop_glue::is_anonymous_destructor(member.name.as_ref(), has_self) {
                crate::AnonymousMemberKind::Destructor
            } else if has_self {
                crate::AnonymousMemberKind::Method
            } else {
                crate::AnonymousMemberKind::AssociatedFunction
            };
        if expected_kind != member.kind {
            return Err(
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member kind disagrees with its producer fragment".into(),
                ))
                .into(),
            );
        }
        let issued_identity = FunctionInstanceKey::AnonymousMember {
            owner: Node::new(TypeInstanceKey::Nominal(
                crate::NominalInstanceKey::Anonymous(Node::new(issued_owner.clone())),
            )),
            member: member.clone(),
        };
        host.current_anonymous_identity = Some(issued_identity.clone());
        host.register_provider_anonymous_method_endpoints_with_issued(
            durable_owner,
            owner_type,
            issued_owner,
        )
        .ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "anonymous member sibling endpoints are unavailable".into(),
            ))
        })?;
        let full_name = host.member_callable_name(struct_id, &member.name, has_self);
        let full_symbol = host.intern_name_at(&full_name, host.rir.rir().get(declaration).span)?;
        host.function_symbol = full_symbol;
        let owner_token = host
            .function_tokens
            .borrow()
            .values()
            .next()
            .cloned()
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member has no producer token".into(),
                ))
            })?;
        host.function_tokens
            .borrow_mut()
            .insert(full_symbol, owner_token);

        let params = host
            .rir
            .rir()
            .params(&params)
            .values()
            .collect::<Vec<RirParam>>();
        let projected = host
            .source
            .anonymous_methods(durable_owner)
            .into_iter()
            .find(|candidate| candidate.name == member.name)
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member signature is unavailable from its producer".into(),
                ))
            })?;
        if projected.has_self != has_self
            || projected.self_mode != self_mode
            || projected.parameters.len() != params.len()
            || !projected
                .parameters
                .iter()
                .zip(&params)
                .all(|((_, mode, comptime), parameter)| {
                    *mode == parameter.mode && *comptime == parameter.is_comptime
                })
        {
            return Err(
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "anonymous member signature disagrees with its producer fragment".into(),
                ))
                .into(),
            );
        }
        let materialize = |host: &mut ProviderBodyHost<'_, P, S, K, M>,
                           ty: &crate::DurableAnonymousMethodType<K, M>| {
            let ty = match ty {
                crate::DurableAnonymousMethodType::SelfType => owner_type,
                crate::DurableAnonymousMethodType::Concrete(ty) => host
                    .state
                    .identity_context()
                    .pool_mut()?
                    .resolve_provider_type(ty)
                    .ok()?,
            };
            let symbol = host.intern_name(ty.safe_name_with_pool(Some(&host.type_pool)))?;
            if host.endpoint.durable_anonymous_identity(ty).is_some() {
                host.issued_anonymous_identity_for_type(ty)?;
            } else if host.endpoint.durable_named_identity(ty).is_some() {
                host.ensure_named_nominal_identity(ty, host.interner.resolve(&symbol))
                    .ok()?;
            }
            Some(ty)
        };
        let mut resolved_params = params
            .iter()
            .zip(&projected.parameters)
            .map(|(parameter, (projected_type, _, _))| {
                materialize(&mut host, projected_type)
                    .map(|ty| (parameter.name, ty, parameter.mode, parameter.is_comptime))
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                            "anonymous member parameter type cannot be materialized".into(),
                        ))
                    })
            })
            .collect::<CompileResult<Vec<_>>>()?;
        let return_type = materialize(&mut host, &projected.result).ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "anonymous member result type cannot be materialized".into(),
            ))
        })?;
        let infer = InferenceContext::new(&host);
        let host_setup_ns = elapsed_ns(host_setup_started);
        let expression_engine_started = Instant::now();
        if has_self {
            resolved_params.insert(
                0,
                (
                    host.intern_name_at("self", span)?,
                    owner_type,
                    self_mode,
                    false,
                ),
            );
        }
        let analyzed = OrdinaryBodyEngine::new(&mut host)
            .analyze_method_with_identity_kind_resolved(
                &infer,
                issued_identity.clone(),
                &full_name,
                return_type,
                resolved_params,
                body,
                span,
                owner_type,
                self_is_mut,
                member.kind == crate::AnonymousMemberKind::Destructor,
                returns_borrow || returns_inout,
            );
        let analyzed = recover_body_analysis(host.recovered_errors.clone(), analyzed)?;
        let expression_engine_ns = elapsed_ns(expression_engine_started);
        let expression_breakdown = host
            .expression_breakdown
            .expect("provider anonymous body analysis records its expression breakdown");
        let specialization_selection_started = Instant::now();
        let (function, warnings, strings, referenced_functions, referenced_methods) = analyzed;
        let (function, selected_calls, mut referenced_specializations) =
            crate::specialize::select_provider_body_specializations(&mut host, function)?;
        referenced_specializations.extend(referenced_methods.iter().filter_map(
            |(owner, method)| {
                let info = host.method_info_for_symbol(*owner, *method)?;
                let callable = host.member_callable_symbol(
                    *owner,
                    host.interner.resolve(method),
                    info.has_self,
                )?;
                host.anonymous_function_identities
                    .borrow()
                    .get(&callable)
                    .cloned()
            },
        ));
        referenced_specializations
            .extend(host.observed_comptime_producers.borrow().iter().cloned());
        host.specialized_function_identities.borrow_mut().extend(
            selected_calls
                .iter()
                .zip(referenced_specializations.iter())
                .map(|((symbol, _), instance)| (*symbol, instance.clone())),
        );
        let selected_calls = selected_calls.into_iter().collect::<AHashMap<_, _>>();
        let body_span = host.rir.rir().get(body).span;
        let specialization_selection_ns = elapsed_ns(specialization_selection_started);
        let body_export_started = Instant::now();
        let export = super::semantic_body_export::export_body(
            &host,
            crate::BodyOwnerToken::new(0, 0),
            body_span,
            &function,
            &strings,
            &warnings,
            Some(&selected_calls),
            &referenced_methods,
        )
        .map(|export| crate::SemanticAnonymousBodyExport {
            identity: issued_identity,
            body: export.body,
        })
        .map_err(|failure| {
            CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                "provider anonymous body export failed: {failure:?}"
            )))
        })?;
        let body_export_ns = elapsed_ns(body_export_started);
        let result_projection_started = Instant::now();
        let produced_anonymous_nominals = host
            .produced_anonymous_nominals(&initial_anonymous_identities)
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                    "provider anonymous produced-nominal export failed: {failure:?}"
                )))
            })?;
        let mut referenced_definitions = referenced_functions
            .iter()
            .filter_map(|symbol| {
                host.function_tokens
                    .borrow()
                    .get(symbol)
                    .map(|(_, key)| key.clone())
            })
            .collect::<AHashSet<_>>();
        referenced_definitions.extend(
            referenced_methods
                .iter()
                .filter_map(|(owner, method)| host.named_method_definition(*owner, *method)),
        );
        let referenced_definitions = referenced_definitions.into_iter().collect();
        let referenced_values = host
            .observed_named_definitions
            .borrow()
            .iter()
            .cloned()
            .collect();
        let work = host
            .provider_body_work
            .snapshot()
            .with_expression_breakdown(expression_breakdown);
        let transfer_requirements = host.transfer_requirements()?;
        let definition_tokens = host
            .function_tokens
            .into_inner()
            .into_values()
            .chain(host.nominal_tokens.into_inner().into_values())
            .chain(
                host.anonymous_definition_tokens
                    .into_inner()
                    .into_iter()
                    .map(|(key, token)| (token, key)),
            )
            .collect();
        let module_tokens = host.module_tokens.into_inner().into_values().collect();
        let result_projection_ns = elapsed_ns(result_projection_started);
        publish_provider_body_breakdown(
            host_setup_ns,
            expression_engine_ns,
            specialization_selection_ns,
            body_export_ns,
            result_projection_ns,
            expression_breakdown,
        );
        check_shared_interner(bundle.symbol_space(), "anonymous provider analysis")?;
        Ok(ProviderAnonymousBody {
            work,
            export,
            body_span,
            function,
            warnings,
            strings,
            type_pool: host.type_pool,
            interner: host.interner,
            produced_anonymous_nominals,
            referenced_definitions,
            referenced_values,
            referenced_specializations,
            definition_tokens,
            module_tokens,
            transfer_requirements,
        })
    })();
    finish_provider_result(
        result,
        check_shared_interner(bundle.symbol_space(), "anonymous provider analysis"),
    )
}

/// Validate a deferred constructor argument through the ordinary interface
/// checker. The bundle supplies the callable's canonical declaration metadata;
/// its body is neither evaluated nor specialized by this operation.
pub fn check_provider_interface_bound<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    base: K,
    name: &str,
    parameter_index: usize,
    argument: &TypeInstanceKey<K, M>,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
) -> CompileResult<()>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let invalid = |detail: &str| {
        CompileError::without_span(ErrorKind::InvalidCompilerInput(detail.to_owned()))
    };
    let owner_file = bundle
        .source_file_id()
        .ok_or_else(|| invalid("interface-bound declaration RIR does not have one source file"))?;
    let mut host = ProviderBodyHost::new(
        provider,
        source,
        bundle,
        base,
        owner_file,
        name,
        crate::StableDefinitionKind::Function,
        None,
        target,
        preview,
        well_known,
    )
    .map_err(identity_mint_compile_error)?
    .ok_or_else(|| invalid("interface-bound provider host could not be constructed"))?;
    let function = host
        .function_info_for_symbol(host.function_symbol)
        .ok_or_else(|| invalid("interface-bound callable metadata is unavailable"))?;
    let parameter = host
        .state
        .param_data(function.params)
        .names()
        .get(parameter_index)
        .copied()
        .ok_or_else(|| invalid("interface-bound parameter index is out of range"))?;
    let span = host
        .endpoint
        .endpoint_function_info(host.function_symbol)
        .ok_or_else(|| invalid("interface-bound callable declaration is unavailable"))?
        .span;
    let argument = host
        .materialize_type_instance(argument)
        .map_err(|failure| {
            CompileError::without_span(ErrorKind::InvalidCompilerInput(format!(
                "interface-bound type argument is unavailable: {failure:?}"
            )))
        })?;
    OrdinaryBodyEngine::new(&mut host).prepare_skolems(&[argument])?;
    OrdinaryBodyEngine::new(&mut host).check_interface_bounds(
        &function,
        parameter_index,
        parameter,
        argument,
        span,
        span,
    )
}

/// Run one exact specialization request through the provider-backed body host.
pub fn analyze_provider_specialized_body<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    base: K,
    name: &str,
    arguments: &crate::CanonicalArguments<K, M>,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
) -> Result<ProviderSpecializedBody<K, M>, rue_error::CompileErrors>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>
        + Clone,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let result = analyze_provider_specialized_body_with_recovery(
        provider,
        source.clone(),
        bundle,
        base.clone(),
        name,
        arguments,
        target,
        preview.clone(),
        well_known,
        false,
    );
    if result
        .as_ref()
        .err()
        .and_then(|errors| errors.first())
        .is_some_and(is_statement_recoverable)
    {
        analyze_provider_specialized_body_with_recovery(
            provider, source, bundle, base, name, arguments, target, preview, well_known, true,
        )
    } else {
        result
    }
}

fn analyze_provider_specialized_body_with_recovery<P, S, K, M>(
    provider: &P,
    source: S,
    bundle: &BodyRirBundle,
    base: K,
    name: &str,
    arguments: &crate::CanonicalArguments<K, M>,
    target: Target,
    preview: PreviewFeatures,
    well_known: &ProviderWellKnownOptionFacts<K, M>,
    recover_body_errors: bool,
) -> Result<ProviderSpecializedBody<K, M>, rue_error::CompileErrors>
where
    P: BodyFactProvider,
    S: DurableNominalSource<K, M>
        + DurableAnonymousSource<K, M>
        + DurableCallableSource<K, M>
        + DurableConstSource<K, M>
        + DurableBodyLookupSource<K, M>,
    K: Clone + Eq + Hash + Ord,
    M: Clone + Eq + Hash + Ord,
{
    let result = (|| -> Result<ProviderSpecializedBody<K, M>, rue_error::CompileErrors> {
        let owner_file = bundle.source_file_id().ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "provider specialized body RIR does not have one source file".into(),
            ))
        })?;
        let host_setup_started = Instant::now();
        let mut host = ProviderBodyHost::new(
            provider,
            source,
            bundle,
            base,
            owner_file,
            name,
            crate::StableDefinitionKind::Function,
            None,
            target,
            preview,
            well_known,
        )
        .map_err(identity_mint_compile_error)?
        .ok_or_else(|| {
            CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                "provider specialization host could not be constructed".into(),
            ))
        })?;
        host.recover_body_errors = recover_body_errors;
        // A generic free function reaches analysis only through its
        // specializations, so the 6.6:3/6.6:4 accessor gate runs here as well.
        if let Some(declaration) = host.endpoint.first_free_function(name, owner_file) {
            host.reject_free_function_accessor(declaration)?;
        }
        let type_args = arguments
            .types
            .iter()
            .map(|ty| host.materialize_type_instance(ty))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(format!(
                    "provider specialization type argument is unavailable: {failure:?}"
                )))
            })?;
        let value_args = arguments
            .values
            .iter()
            .map(|value| host.materialize_argument_value(value))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(format!(
                    "provider specialization value argument is unavailable: {failure:?}"
                )))
            })?;
        // A skolem check is this same entry with skolems as the type
        // arguments (spec 6.8:19); their members exist only once synthesized.
        OrdinaryBodyEngine::new(&mut host).prepare_skolems(&type_args)?;
        let key = crate::specialize::SpecializationKey {
            base_name: host.function_symbol,
            type_args,
            value_args,
        };
        host.endpoint
            .finalize_containment_metadata()
            .ok_or_else(|| {
                CompileError::without_span(rue_error::ErrorKind::InvalidCompilerInput(
                    "provider specialization containment metadata is unavailable".into(),
                ))
            })?;
        // Type arguments may materialize anonymous producer identities while
        // they are imported into the specialization. Snapshot after that
        // import work so the export contains only identities produced by this
        // body, with their canonical transfer metadata retained by the import
        // registry.
        let initial_anonymous_identities = host
            .canonical_anonymous_types
            .values()
            .cloned()
            .collect::<AHashSet<_>>();
        let infer = InferenceContext::new(&host);
        let host_setup_ns = elapsed_ns(host_setup_started);
        let expression_engine_started = Instant::now();
        let specialized =
            crate::specialize::analyze_one_specialization_with_host(&mut host, &infer, key);
        let specialized = recover_body_analysis(host.recovered_errors.clone(), specialized)?;
        let expression_engine_ns = elapsed_ns(expression_engine_started);
        let expression_breakdown = host
            .expression_breakdown
            .expect("provider specialized body analysis records its expression breakdown");
        let body_span = host
            .rir
            .rir()
            .get(
                host.endpoint
                    .endpoint_function_info(host.function_symbol)
                    .ok_or_else(|| {
                        CompileError::without_span(rue_error::ErrorKind::UndefinedFunction(
                            name.to_owned(),
                        ))
                    })?
                    .body,
            )
            .span;
        let specialization_selection_started = Instant::now();
        let (function, selected_calls, referenced_specializations) =
            crate::specialize::select_provider_body_specializations(
                &mut host,
                specialized.function,
            )?;
        host.specialized_function_identities.borrow_mut().extend(
            selected_calls
                .iter()
                .zip(referenced_specializations.iter())
                .map(|((symbol, _), instance)| (*symbol, instance.clone())),
        );
        let selected_calls = selected_calls.into_iter().collect::<AHashMap<_, _>>();
        let specialization_selection_ns = elapsed_ns(specialization_selection_started);
        let body_export_started = Instant::now();
        let body = super::semantic_body_export::export_body(
            &host,
            host.owner,
            body_span,
            &function,
            &specialized.local_strings,
            &specialized.warnings,
            Some(&selected_calls),
            &specialized.referenced_methods,
        )
        .map_err(|failure| {
            CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                "provider specialization export failed: {failure:?}"
            )))
        })?
        .body;
        let body_export_ns = elapsed_ns(body_export_started);
        let result_projection_started = Instant::now();
        let mut referenced_definitions = specialized
            .referenced_functions
            .iter()
            .filter_map(|symbol| {
                host.function_tokens
                    .borrow()
                    .get(symbol)
                    .map(|(_, key)| key.clone())
            })
            .collect::<AHashSet<_>>();
        referenced_definitions.extend(
            specialized
                .referenced_methods
                .iter()
                .filter_map(|(owner, method)| host.named_method_definition(*owner, *method)),
        );
        let referenced_definitions = referenced_definitions.into_iter().collect();
        let referenced_values = host
            .observed_named_definitions
            .borrow()
            .iter()
            .cloned()
            .collect();
        let export = crate::SemanticSpecializedBodyExport {
            identity: specialized.identity,
            body,
            dependencies: specialized.dependencies.into(),
            dependency_boundary_complete: specialized.dependency_boundary_complete,
        };
        let produced_anonymous_nominals = host
            .produced_anonymous_nominals(&initial_anonymous_identities)
            .map_err(|failure| {
                CompileError::without_span(rue_error::ErrorKind::OutputPublication(format!(
                    "provider specialization produced-nominal export failed: {failure:?}"
                )))
            })?;
        let work = host
            .provider_body_work
            .snapshot()
            .with_expression_breakdown(expression_breakdown);
        let transfer_requirements = host.transfer_requirements()?;
        let definition_tokens = host
            .function_tokens
            .into_inner()
            .into_values()
            .chain(host.nominal_tokens.into_inner().into_values())
            .chain(
                host.anonymous_definition_tokens
                    .into_inner()
                    .into_iter()
                    .map(|(key, token)| (token, key)),
            )
            .collect();
        let module_tokens = host.module_tokens.into_inner().into_values().collect();
        let result_projection_ns = elapsed_ns(result_projection_started);
        publish_provider_body_breakdown(
            host_setup_ns,
            expression_engine_ns,
            specialization_selection_ns,
            body_export_ns,
            result_projection_ns,
            expression_breakdown,
        );
        check_shared_interner(bundle.symbol_space(), "specialized provider analysis")?;
        Ok(ProviderSpecializedBody {
            work,
            export,
            body_span,
            function,
            warnings: specialized.warnings,
            strings: specialized.local_strings,
            type_pool: host.type_pool,
            interner: host.interner,
            produced_anonymous_nominals,
            referenced_definitions,
            referenced_values,
            referenced_specializations,
            definition_tokens,
            module_tokens,
            transfer_requirements,
        })
    })();
    finish_provider_result(
        result,
        check_shared_interner(bundle.symbol_space(), "specialized provider analysis"),
    )
}

/// The diagnostic for a structural child the pool cannot hold. `type` as an
/// element or pointee would be a type value at run time (4.14:6), reported as
/// a declaration's parameter, field, payload, or return type reports it.
fn structural_child_error(
    failure: crate::TypeValidationError,
    what: &str,
    position: &str,
    span: Span,
) -> CompileError {
    let kind = match failure {
        crate::TypeValidationError::ComptimeStructuralChild => {
            crate::declaration_validation::type_value_child(position)
        }
        failure => rue_error::ErrorKind::UnknownType(format!("{what}: {failure:?}")),
    };
    CompileError::new(kind, span)
}

/// Refuse a `fn` type as a structural child of another type (ADR-0096, spec
/// 6.1:47): a callback is second-class and is never an element, pointee,
/// slice element, or type argument.
fn reject_function_child(ty: Type, position: &str, span: Span) -> CompileResult<()> {
    if ty.is_function() {
        return Err(CompileError::new(
            rue_error::ErrorKind::FnTypeOutsideParameter {
                position: position.to_owned(),
            },
            span,
        ));
    }
    Ok(())
}
