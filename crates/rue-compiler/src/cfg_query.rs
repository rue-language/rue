//! Canonical per-function CFG query values.
//!
//! The unoptimized family owns AIR-to-CFG lowering. The optimized family owns
//! only the selected optimization pipeline and observes the exact unoptimized
//! terminal. Both publish stable relocation domains and own the body-local AIR,
//! type pool, symbols, strings, and local atoms required by their CFG.

use rue_air::Node;
use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::{Arc, OnceLock};

use ahash::AHashMap;
use lasso::Key as _;
use rue_query::{QueryAbort, QueryContext, QueryFamily, QueryKey, QueryOutcome, QueryOutput};
use rue_span::Span;

use crate::retained_charge::RetainedCharge;

#[cfg(test)]
thread_local! {
    static CFG_QUERY_KEY_CONSTRUCTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn with_test_cfg_query_key_construction_count<T>(run: impl FnOnce() -> T) -> (T, usize) {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            CFG_QUERY_KEY_CONSTRUCTIONS.with(|count| count.set(self.0));
        }
    }

    CFG_QUERY_KEY_CONSTRUCTIONS.with(|count| {
        let reset = Reset(count.replace(0));
        let output = run();
        let constructions = count.get();
        drop(reset);
        (output, constructions)
    })
}

#[derive(Debug, Clone)]
pub(crate) enum CfgSemanticInput {
    Body {
        input: Arc<CfgBodyInput>,
        materialization: Arc<crate::local_semantic_materialization::LocalMaterializationFacts>,
    },
    DropGlue {
        owner: crate::TypeInstanceKey,
        facts: Box<crate::type_queries::DropGlueFacts>,
        materialization: Arc<crate::local_semantic_materialization::LocalMaterializationFacts>,
        body_span: Span,
    },
    /// The synthesized `main` of a test image (ADR-0083 §3).
    ///
    /// The table is the request's tests in inventory order, so the ordinal a
    /// selector names is an index into it. It is the whole semantic input:
    /// the body is a pure function of the ordered table, so two requests with
    /// the same tests in the same order share one CFG terminal, and adding or
    /// renaming a test invalidates it exactly as it should.
    ///
    /// An entry is `None` for a test excluded from this image because its
    /// closure failed to analyze (ADR-0083 §3). The hole keeps every later
    /// ordinal where the inventory put it, and it is part of the key: an image
    /// that excludes a test is not the image that dispatches it.
    TestDispatcher {
        table: Arc<[Option<crate::FunctionInstanceKey>]>,
        materialization: Arc<crate::local_semantic_materialization::LocalMaterializationFacts>,
        body_span: Span,
    },
    /// The synthesized structural printer for one error type (ADR-0083 §1).
    ///
    /// Keyed exactly like drop glue: the error type plus the plan resolved for
    /// it, so two requests that render the same error type share one CFG
    /// terminal and a change to the type's shape invalidates it.
    ErrorPrinter {
        owner: crate::TypeInstanceKey,
        facts: Box<crate::error_printer::ErrorPrinterFacts>,
        materialization: Arc<crate::local_semantic_materialization::LocalMaterializationFacts>,
        body_span: Span,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct CfgBodyInput {
    pub(crate) function: crate::FunctionInstanceKey,
    pub(crate) canonical: Arc<crate::body_query::CanonicalBody>,
    pub(crate) body_span: Span,
    #[cfg(test)]
    pub(crate) interner_limit: Option<usize>,
    #[cfg(test)]
    pub(crate) force_failure: bool,
}

impl PartialEq for CfgBodyInput {
    fn eq(&self, other: &Self) -> bool {
        self.function == other.function && self.canonical == other.canonical && {
            #[cfg(test)]
            {
                self.interner_limit == other.interner_limit
                    && self.force_failure == other.force_failure
            }
            #[cfg(not(test))]
            {
                true
            }
        }
    }
}

impl Eq for CfgBodyInput {}

impl PartialEq for CfgSemanticInput {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Body {
                    input: left_input,
                    materialization: left_materialization,
                },
                Self::Body {
                    input: right_input,
                    materialization: right_materialization,
                },
            ) => left_input == right_input && left_materialization == right_materialization,
            (
                Self::DropGlue {
                    owner: left_owner,
                    facts: left_facts,
                    materialization: left_materialization,
                    ..
                },
                Self::DropGlue {
                    owner: right_owner,
                    facts: right_facts,
                    materialization: right_materialization,
                    ..
                },
            ) => {
                left_owner == right_owner
                    && left_facts == right_facts
                    && left_materialization == right_materialization
            }
            (
                Self::TestDispatcher {
                    table: left_table,
                    materialization: left_materialization,
                    ..
                },
                Self::TestDispatcher {
                    table: right_table,
                    materialization: right_materialization,
                    ..
                },
            ) => left_table == right_table && left_materialization == right_materialization,
            (
                Self::ErrorPrinter {
                    owner: left_owner,
                    facts: left_facts,
                    materialization: left_materialization,
                    ..
                },
                Self::ErrorPrinter {
                    owner: right_owner,
                    facts: right_facts,
                    materialization: right_materialization,
                    ..
                },
            ) => {
                left_owner == right_owner
                    && left_facts == right_facts
                    && left_materialization == right_materialization
            }
            _ => false,
        }
    }
}

impl Eq for CfgSemanticInput {}

#[derive(Debug, Clone)]
pub(crate) struct CfgQueryKey {
    pub(crate) function: crate::FunctionInstanceKey,
    pub(crate) configuration: crate::semantic_query_nucleus::SemanticQueryConfiguration,
    pub(crate) semantic_input: CfgSemanticInput,
    memo_hash: u64,
    /// Formatted only when something asks what this node is called
    /// (ADR-0074); ordinary compilation never reads it.
    display_identity: OnceLock<Arc<str>>,
}

impl CfgQueryKey {
    pub(crate) fn new(
        function: crate::FunctionInstanceKey,
        configuration: crate::semantic_query_nucleus::SemanticQueryConfiguration,
        semantic_input: CfgSemanticInput,
    ) -> Self {
        #[cfg(test)]
        CFG_QUERY_KEY_CONSTRUCTIONS.with(|count| count.set(count.get() + 1));

        let mut hasher = rue_query::StableHasher::new();
        // The family index needs a well-distributed in-process partition, not a
        // durable fingerprint of the whole semantic payload. Function and
        // configuration distribute independent CFGs across shards; the small
        // bounded set of retained semantic versions for one function may share
        // a bucket. Typed `Eq` below remains authoritative under those deliberate
        // collisions. Avoiding a Debug render of the complete body and local
        // materialization facts keeps key construction allocation-free and
        // proportional to the stable function identity rather than body size.
        function.hash(&mut hasher);
        configuration.hash(&mut hasher);
        let memo_hash = hasher.finish();
        Self {
            function,
            configuration,
            semantic_input,
            memo_hash,
            display_identity: OnceLock::new(),
        }
    }

    fn format_identity(&self) -> String {
        let function = &self.function;
        format!(
            "{function:?};target={:?};preview={:?}",
            self.configuration.target, self.configuration.preview_features
        )
    }
}

impl PartialEq for CfgQueryKey {
    fn eq(&self, other: &Self) -> bool {
        self.function == other.function
            && self.configuration == other.configuration
            && self.semantic_input == other.semantic_input
    }
}

impl Eq for CfgQueryKey {}

impl Hash for CfgQueryKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.memo_hash.hash(state);
    }
}

impl QueryKey for CfgQueryKey {
    fn stable_identity(&self) -> String {
        self.format_identity()
    }

    fn shared_stable_identity(&self) -> Arc<str> {
        self.display_identity
            .get_or_init(|| self.format_identity().into())
            .clone()
    }

    /// Function and configuration, which is exactly what `memo_hash` and the
    /// display identity above already summarize. The retained semantic
    /// versions of one function deliberately share a digest, as they already
    /// share a memo bucket and a rendered name; typed `Eq` separates them.
    fn stable_hash(&self, hasher: &mut rue_query::StableHasher) {
        self.function.hash(hasher);
        self.configuration.hash(hasher);
    }
}

#[derive(Debug)]
pub(crate) struct AccessorCfgSubgraph {
    pub(crate) roots: std::collections::BTreeMap<crate::FunctionInstanceKey, CfgQueryKey>,
    pub(crate) dependencies:
        std::collections::BTreeMap<crate::FunctionInstanceKey, Arc<[CfgQueryKey]>>,
    pub(crate) accessors: std::collections::BTreeSet<crate::FunctionInstanceKey>,
}

#[derive(Debug)]
pub(crate) enum AccessorCfgSubgraphFailure {
    Missing(crate::FunctionInstanceKey),
    Cycle(crate::FunctionInstanceKey),
}

#[derive(Debug)]
enum AccessorDagFailure<K> {
    Missing(K),
    Cycle(K),
}

#[derive(Debug, Default)]
struct AccessorGraphWork {
    #[cfg(test)]
    validation_edges: usize,
    #[cfg(test)]
    closure_edges: usize,
}

impl AccessorGraphWork {
    fn validation_edge(&mut self) {
        #[cfg(test)]
        {
            self.validation_edges += 1;
        }
    }

    fn closure_edge(&mut self) {
        #[cfg(test)]
        {
            self.closure_edges += 1;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VisitState {
    Visiting,
    Complete,
}

/// Validate the whole accessor graph once. Keeping validation separate from
/// root closure construction prevents a chain of accessor-only functions from
/// being walked again from every intermediate accessor.
fn validate_accessor_dag<K: Clone + Ord>(
    direct: &std::collections::BTreeMap<K, Vec<K>>,
    mut contains_key: impl FnMut(&K) -> bool,
    work: &mut AccessorGraphWork,
) -> Result<(), AccessorDagFailure<K>> {
    let mut states = std::collections::BTreeMap::new();
    for start in direct.keys() {
        if states.get(start) == Some(&VisitState::Complete) {
            continue;
        }
        states.insert(start.clone(), VisitState::Visiting);
        let mut stack = vec![(start.clone(), 0usize)];
        while let Some((function, next)) = stack.last_mut() {
            let Some(callee) = direct
                .get(function)
                .and_then(|callees| callees.get(*next))
                .cloned()
            else {
                let function = function.clone();
                states.insert(function, VisitState::Complete);
                stack.pop();
                continue;
            };
            *next += 1;
            work.validation_edge();
            if !contains_key(&callee) {
                return Err(AccessorDagFailure::Missing(callee));
            }
            match states.get(&callee) {
                Some(VisitState::Visiting) => return Err(AccessorDagFailure::Cycle(callee)),
                Some(VisitState::Complete) => {}
                None => {
                    states.insert(callee.clone(), VisitState::Visiting);
                    stack.push((callee, 0));
                }
            }
        }
    }
    Ok(())
}

/// Return the unique transitive callees of one executable root in the same
/// callee-before-caller order used by mandatory splicing. The graph has already
/// been validated, so this walk only computes the flat query dependency list
/// that the optimized-CFG key must own.
fn accessor_postorder<K: Clone + Ord>(
    root: &K,
    direct: &std::collections::BTreeMap<K, Vec<K>>,
    work: &mut AccessorGraphWork,
) -> Vec<K> {
    let mut seen = std::collections::BTreeSet::from([root.clone()]);
    let mut stack = vec![(root.clone(), 0usize)];
    let mut output = Vec::new();
    while let Some((function, next)) = stack.last_mut() {
        let Some(callee) = direct
            .get(function)
            .and_then(|callees| callees.get(*next))
            .cloned()
        else {
            let (function, _) = stack.pop().expect("accessor traversal stack is nonempty");
            if &function != root {
                output.push(function);
            }
            continue;
        };
        *next += 1;
        work.closure_edge();
        if seen.insert(callee.clone()) {
            stack.push((callee, 0));
        }
    }
    output
}

pub(crate) fn accessor_source_name(identity: &crate::FunctionInstanceKey) -> String {
    match crate::semantic_identity::function_specialization_base(identity) {
        crate::FunctionInstanceKey::Definition(definition) => definition.name().to_owned(),
        crate::FunctionInstanceKey::AnonymousMember { member, .. } => member.name.to_string(),
        crate::FunctionInstanceKey::Specialization { .. }
        | crate::FunctionInstanceKey::DropGlue(_)
        | crate::FunctionInstanceKey::ErrorPrinter(_)
        | crate::FunctionInstanceKey::TestDispatcher => "<accessor>".to_owned(),
    }
}

/// Build the exact accessor dependency closure shared by the session and
/// one-shot query collectors. Dependencies are in callee-before-caller
/// postorder so nested mandatory splices are deterministic.
pub(crate) fn accessor_cfg_subgraph(
    keys: std::collections::BTreeMap<crate::FunctionInstanceKey, CfgQueryKey>,
) -> Result<AccessorCfgSubgraph, AccessorCfgSubgraphFailure> {
    let direct = keys
        .iter()
        .map(|(function, key)| {
            let callees = match &key.semantic_input {
                CfgSemanticInput::Body { input, .. } => canonical_body(&input.canonical)
                    .instructions
                    .iter()
                    .filter_map(|instruction| match &instruction.data {
                        rue_air::SemanticBodyInstData::AccessorCall { function, .. } => {
                            Some(function.clone())
                        }
                        _ => None,
                    })
                    .collect(),
                CfgSemanticInput::DropGlue { .. }
                | CfgSemanticInput::TestDispatcher { .. }
                | CfgSemanticInput::ErrorPrinter { .. } => Vec::new(),
            };
            (function.clone(), callees)
        })
        .collect::<std::collections::BTreeMap<_, Vec<_>>>();
    let mut accessors = keys
        .iter()
        .filter_map(|(function, key)| match &key.semantic_input {
            CfgSemanticInput::Body { input, .. }
                if canonical_body(&input.canonical).is_accessor =>
            {
                Some(function.clone())
            }
            _ => None,
        })
        .collect::<std::collections::BTreeSet<_>>();
    accessors.extend(direct.values().flatten().cloned());

    fn facts(
        key: &CfgQueryKey,
    ) -> Option<&crate::local_semantic_materialization::LocalMaterializationFacts> {
        match &key.semantic_input {
            CfgSemanticInput::Body {
                materialization, ..
            } => Some(materialization),
            CfgSemanticInput::DropGlue { .. }
            | CfgSemanticInput::TestDispatcher { .. }
            | CfgSemanticInput::ErrorPrinter { .. } => None,
        }
    }
    fn with_facts(
        key: &CfgQueryKey,
        materialization: Arc<crate::local_semantic_materialization::LocalMaterializationFacts>,
    ) -> CfgQueryKey {
        let semantic_input = match &key.semantic_input {
            CfgSemanticInput::Body { input, .. } => CfgSemanticInput::Body {
                input: input.clone(),
                materialization,
            },
            CfgSemanticInput::DropGlue { .. }
            | CfgSemanticInput::TestDispatcher { .. }
            | CfgSemanticInput::ErrorPrinter { .. } => key.semantic_input.clone(),
        };
        CfgQueryKey::new(
            key.function.clone(),
            key.configuration.clone(),
            semantic_input,
        )
    }

    let mut graph_work = AccessorGraphWork::default();
    validate_accessor_dag(
        &direct,
        |function| keys.contains_key(function),
        &mut graph_work,
    )
    .map_err(|failure| match failure {
        AccessorDagFailure::Missing(function) => AccessorCfgSubgraphFailure::Missing(function),
        AccessorDagFailure::Cycle(function) => AccessorCfgSubgraphFailure::Cycle(function),
    })?;

    let mut roots = std::collections::BTreeMap::new();
    let mut dependencies = std::collections::BTreeMap::new();
    // Accessors have no standalone ABI unit, so their own closure keys are
    // never consumed. Build flat closures only for executable roots.
    for function in keys
        .keys()
        .filter(|function| !accessors.contains(*function))
    {
        let output = accessor_postorder(function, &direct, &mut graph_work)
            .into_iter()
            .map(|callee| keys[&callee].clone())
            .collect::<Vec<_>>();
        let root = &keys[function];
        if output.is_empty() {
            roots.insert(function.clone(), root.clone());
            dependencies.insert(function.clone(), Arc::<[CfgQueryKey]>::from([]));
            continue;
        }
        let merged = Arc::new(
            crate::local_semantic_materialization::LocalMaterializationFacts::union(
                std::iter::once(root).chain(output.iter()).filter_map(facts),
            ),
        );
        roots.insert(function.clone(), with_facts(root, merged.clone()));
        dependencies.insert(function.clone(), output.iter().cloned().collect());
    }
    Ok(AccessorCfgSubgraph {
        roots,
        dependencies,
        accessors,
    })
}

#[derive(Debug, Clone)]
pub(crate) struct OptimizedCfgQueryKey {
    pub(crate) cfg: CfgQueryKey,
    pub(crate) opt_level: rue_cfg::OptLevel,
    pub(crate) accessor_dependencies: Arc<[CfgQueryKey]>,
    /// Lazy for the same reason as [`CfgQueryKey`]: building it forced the
    /// inner CFG key's identity too, so every optimized-CFG key formatted a
    /// recursive function identity that normal compilation never reads.
    display_identity: OnceLock<Arc<str>>,
}

impl OptimizedCfgQueryKey {
    pub(crate) fn new(
        cfg: CfgQueryKey,
        opt_level: rue_cfg::OptLevel,
        accessor_dependencies: Arc<[CfgQueryKey]>,
    ) -> Self {
        Self {
            cfg,
            opt_level,
            accessor_dependencies,
            display_identity: OnceLock::new(),
        }
    }

    fn format_identity(&self) -> String {
        let cfg_identity = self.cfg.shared_stable_identity();
        let opt_level = self.opt_level;
        format!(
            "{cfg_identity};opt={opt_level:?};accessors={}",
            self.accessor_dependencies.len()
        )
    }
}

impl PartialEq for OptimizedCfgQueryKey {
    fn eq(&self, other: &Self) -> bool {
        self.cfg == other.cfg
            && self.opt_level == other.opt_level
            && self.accessor_dependencies == other.accessor_dependencies
    }
}

impl Eq for OptimizedCfgQueryKey {}

impl std::hash::Hash for OptimizedCfgQueryKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.cfg.hash(state);
        std::mem::discriminant(&self.opt_level).hash(state);
        self.accessor_dependencies.hash(state);
    }
}

impl QueryKey for OptimizedCfgQueryKey {
    fn stable_identity(&self) -> String {
        self.format_identity()
    }

    fn shared_stable_identity(&self) -> Arc<str> {
        self.display_identity
            .get_or_init(|| self.format_identity().into())
            .clone()
    }

    fn stable_hash(&self, hasher: &mut rue_query::StableHasher) {
        self.cfg.stable_hash(hasher);
        std::mem::discriminant(&self.opt_level).hash(hasher);
        hasher.write_usize(self.accessor_dependencies.len());
        for dependency in self.accessor_dependencies.iter() {
            dependency.stable_hash(hasher);
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CfgRecord {
    /// Exact body-local AIR consumed by CFG construction. Semantic presentation
    /// reads this owned artifact instead of rematerializing a program epoch.
    pub(crate) air: Arc<rue_air::ValidatedAir>,
    pub(crate) source_name: Arc<str>,
    pub(crate) num_locals: u32,
    pub(crate) num_param_slots: u32,
    pub(crate) cfg: rue_cfg::ValidatedCfg,
    /// O3 growth already spent while producing this per-function CFG. The
    /// whole-program batch carries this charge into general inlining.
    pub(crate) code_growth_used: u64,
    pub(crate) code_growth_blocks_used: u64,
    pub(crate) domains: crate::durable_cfg::CfgDomainProjection,
    pub(crate) type_pool: rue_air::FrozenTypeInternPool,
    pub(crate) interner: Arc<lasso::ThreadedRodeo>,
    /// Logical retained charge frozen with the immutable published interner.
    interner_retained_charge: u64,
    pub(crate) strings: Arc<[String]>,
    pub(crate) local_atoms:
        Arc<[rue_air::LocalAtomRecord<crate::StableDefinitionKey, crate::ModuleId>]>,
    /// Constant-time cardinalities from the original local import. Optimized
    /// projections preserve them for performance reporting; they are never
    /// semantic input or query authority.
    pub(crate) local_aggregate_type_aliases: usize,
    pub(crate) local_materialized_type_handles: usize,
    /// Owned current-domain aliases available while lowering this CFG. The
    /// domain includes cleanup aliases that optimization may leave unused; its
    /// stable identities and ABI classifications are still exact CFG-query
    /// dependencies, never a caller-owned program resolver.
    pub(crate) codegen: Arc<CfgCodegenDomain>,
    pub(crate) materialization_warnings: Arc<[rue_error::CompileWarning]>,
    pub(crate) body_span: Span,
    pub(crate) warnings: Arc<[rue_error::CompileWarning]>,
    pub(crate) implicit_destructor_targets: Arc<[crate::TypeInstanceKey]>,
    pub(crate) implicit_drop_glue_targets: Arc<[crate::TypeInstanceKey]>,
    pub(crate) implicit_destructor_dependencies_complete: bool,
    /// General interprocedural inlining changes the caller's CFG in a
    /// whole-program batch. Such a record is a backend result, not a durable
    /// function-local CFG and must not be admitted to the durable retention
    /// cone (ADR-0049 Phase 2).
    pub(crate) durable_reuse_allowed: bool,
}

#[cfg(test)]
impl CfgRecord {
    pub(crate) fn frozen_interner_retained_charge_for_test(&self) -> u64 {
        self.interner_retained_charge
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CfgCodegenDomain {
    pub(crate) defined_symbol: Arc<str>,
    pub(crate) symbol_mappings: Arc<std::collections::BTreeMap<String, String>>,
    /// Each `extern` foreign symbol this unit calls, mapped to the calling
    /// convention its declaration named (9.3:1b). Code generation reads the row
    /// from here rather than re-deriving the target's own C row, so an
    /// explicitly named convention and the `"C"` alias reach the backend the
    /// same way.
    pub(crate) foreign_symbols:
        Arc<std::collections::BTreeMap<String, rue_target::CallingConvention>>,
}

impl CfgCodegenDomain {
    /// Classify a source spelling using the exact symbol projection already
    /// consumed by codegen. A target-C callable is a legitimate external edge
    /// even when its callable identity has no body in this batch.
    pub(crate) fn is_foreign_source_symbol(&self, source: &str) -> bool {
        self.symbol_mappings
            .get(source)
            .is_some_and(|machine| self.foreign_symbols.contains_key(machine))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum CfgValue {
    Available(Arc<CfgRecord>),
    Failure {
        errors: crate::CompileErrors,
        body_span: Span,
    },
    /// A caller's optimized CFG observed a raw accessor failure. `origin`
    /// keeps the callee basis needed to re-anchor retained diagnostics on
    /// reuse; the value itself is published under the caller's optimized key.
    AccessorFailure {
        errors: crate::CompileErrors,
        origin: CfgFailureOrigin,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct CfgFailureOrigin {
    pub(crate) accessor: crate::FunctionInstanceKey,
    pub(crate) body_span: Span,
}

impl RetainedCharge for lasso::ThreadedRodeo {
    fn retained_charge(&self) -> u64 {
        measure_interner_retained_charge(self)
    }
}

fn measure_interner_retained_charge(interner: &lasso::ThreadedRodeo) -> u64 {
    let entries = interner.len() as u64;
    let utf8_bytes = interner.utf8_bytes() as u64;
    entries
        .saturating_mul(std::mem::size_of::<lasso::Spur>() as u64)
        .saturating_add(utf8_bytes)
}

fn interner_header_retained_charge(interner: &lasso::ThreadedRodeo) -> u64 {
    // `utf8_bytes` is measurement-only bookkeeping added to the vendored
    // interner. Exclude that one atomic from the logical artifact charge so
    // replacing the traversal does not change retention policy.
    (std::mem::size_of_val(interner) as u64)
        .saturating_sub(std::mem::size_of::<std::sync::atomic::AtomicUsize>() as u64)
}

fn frozen_interner_retained_charge(interner: &lasso::ThreadedRodeo) -> u64 {
    interner_header_retained_charge(interner)
        .saturating_add(measure_interner_retained_charge(interner))
}

#[derive(Debug)]
enum CfgInternerCopyFailure<E> {
    Checkpoint(E),
    InvalidSourceOrdinal(usize),
    Capacity(lasso::LassoErrorKind),
    OrdinalMismatch {
        expected: lasso::Spur,
        actual: lasso::Spur,
    },
    SourceChanged,
}

impl<E: std::fmt::Debug> std::fmt::Display for CfgInternerCopyFailure<E> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Checkpoint(error) => write!(formatter, "checkpoint failed: {error:?}"),
            Self::InvalidSourceOrdinal(ordinal) => {
                write!(formatter, "source has no symbol at ordinal {ordinal}")
            }
            Self::Capacity(kind) => write!(formatter, "interner allocation failed: {kind}"),
            Self::OrdinalMismatch { expected, actual } => write!(
                formatter,
                "copied symbol ordinal changed from {expected:?} to {actual:?}"
            ),
            Self::SourceChanged => formatter.write_str("source changed while it was copied"),
        }
    }
}

/// Copy one published CFG symbol universe into a private accessor-import
/// universe without changing any existing `Spur`. The source is observed at
/// both ends so an unexpected external mutation fails closed instead of
/// producing a mixed-generation copy.
fn copy_interner_preserving_ordinals<E>(
    source: &lasso::ThreadedRodeo,
    mut checkpoint: impl FnMut() -> Result<(), E>,
) -> Result<lasso::ThreadedRodeo, CfgInternerCopyFailure<E>> {
    let expected_entries = source.len();
    let expected_utf8_bytes = source.utf8_bytes();
    let capacity = lasso::Capacity::new(
        expected_entries,
        NonZeroUsize::new(expected_utf8_bytes).unwrap_or(NonZeroUsize::MIN),
    );
    let copy = lasso::ThreadedRodeo::with_capacity(capacity);

    for ordinal in 0..expected_entries {
        if ordinal % 64 == 0 {
            checkpoint().map_err(CfgInternerCopyFailure::Checkpoint)?;
        }
        let expected = lasso::Spur::try_from_usize(ordinal)
            .ok_or(CfgInternerCopyFailure::InvalidSourceOrdinal(ordinal))?;
        let spelling = source
            .try_resolve(&expected)
            .ok_or(CfgInternerCopyFailure::InvalidSourceOrdinal(ordinal))?;
        let actual = copy
            .try_get_or_intern(spelling)
            .map_err(|error| CfgInternerCopyFailure::Capacity(error.kind()))?;
        if actual != expected {
            return Err(CfgInternerCopyFailure::OrdinalMismatch { expected, actual });
        }
    }
    checkpoint().map_err(CfgInternerCopyFailure::Checkpoint)?;
    if source.len() != expected_entries || source.utf8_bytes() != expected_utf8_bytes {
        return Err(CfgInternerCopyFailure::SourceChanged);
    }
    Ok(copy)
}

impl RetainedCharge for rue_air::ValidatedAir {
    fn retained_charge(&self) -> u64 {
        let payload = self.payload_store_stats();
        std::mem::size_of_val(self.instructions()) as u64
            + payload.word_store_logical_bytes as u64
            + payload.projection_store_logical_bytes as u64
            + payload.place_store_logical_bytes as u64
            + std::mem::size_of_val(self.param_drops()) as u64
            + std::mem::size_of_val(self.comptime_param_types()) as u64
    }
}

impl RetainedCharge for rue_cfg::ValidatedCfg {
    fn retained_charge(&self) -> u64 {
        let payload = self.payload_storage_stats();
        let blocks = std::mem::size_of_val(self.blocks()) as u64;
        let blocks = self.blocks().iter().fold(blocks, |charge, block| {
            charge
                .saturating_add(
                    (block.params.len() * std::mem::size_of::<(rue_cfg::CfgValue, rue_air::Type)>())
                        as u64,
                )
                .saturating_add(
                    (block.insts.len() * std::mem::size_of::<rue_cfg::CfgValue>()) as u64,
                )
        });
        blocks
            .saturating_add((self.value_count() * std::mem::size_of::<rue_cfg::CfgInst>()) as u64)
            .saturating_add(payload.value_store_logical_bytes as u64)
            .saturating_add(payload.call_store_logical_bytes as u64)
            .saturating_add(self.call_contracts_storage_charge() as u64)
            .saturating_add(payload.switch_store_logical_bytes as u64)
            .saturating_add(payload.projection_store_logical_bytes as u64)
            .saturating_add(self.fn_name().len() as u64)
            .saturating_add((self.param_modes().len() * 2 * std::mem::size_of::<bool>()) as u64)
            .saturating_add(std::mem::size_of_val(self.source_param_abi()) as u64)
    }
}

impl RetainedCharge for rue_air::FrozenTypeInternPool {
    fn retained_charge(&self) -> u64 {
        let mut charge = (self.len() * std::mem::size_of::<rue_air::Type>()) as u64;
        for ty in self.all_types() {
            if let Some(id) = ty.as_struct() {
                let definition = self.struct_def(id);
                charge = charge
                    .saturating_add(definition.name.len() as u64)
                    .saturating_add(
                        (definition.fields.len() * std::mem::size_of::<rue_air::StructField>())
                            as u64,
                    )
                    .saturating_add(definition.destructor.retained_charge());
                charge = definition.fields.iter().fold(charge, |charge, field| {
                    charge.saturating_add(field.name.len() as u64)
                });
            } else if let Some(id) = ty.as_enum() {
                let definition = self.enum_def(id);
                charge = charge
                    .saturating_add(definition.name.len() as u64)
                    .saturating_add(definition.variants.retained_charge())
                    .saturating_add(
                        (definition.variant_payloads.len()
                            * std::mem::size_of::<Vec<rue_air::Type>>())
                            as u64,
                    );
                charge = definition
                    .variant_payloads
                    .iter()
                    .fold(charge, |charge, payload| {
                        charge.saturating_add(
                            (payload.len() * std::mem::size_of::<rue_air::Type>()) as u64,
                        )
                    });
            }
        }
        charge
    }
}

impl RetainedCharge for CfgBodyInput {
    fn retained_charge(&self) -> u64 {
        self.function
            .retained_charge()
            .saturating_add(self.canonical.retained_charge())
    }
}

impl RetainedCharge for CfgSemanticInput {
    fn retained_charge(&self) -> u64 {
        match self {
            Self::Body {
                input,
                materialization,
            } => input
                .retained_charge()
                .saturating_add(materialization.retained_charge()),
            Self::DropGlue {
                owner,
                facts,
                materialization,
                ..
            } => owner
                .retained_charge()
                .saturating_add(facts.retained_charge())
                .saturating_add(materialization.retained_charge()),
            Self::TestDispatcher {
                table,
                materialization,
                ..
            } => table
                .retained_charge()
                .saturating_add(materialization.retained_charge()),
            Self::ErrorPrinter {
                owner,
                facts,
                materialization,
                ..
            } => owner
                .retained_charge()
                .saturating_add(facts.retained_charge())
                .saturating_add(materialization.retained_charge()),
        }
    }
}

impl RetainedCharge for CfgCodegenDomain {
    fn retained_charge(&self) -> u64 {
        self.defined_symbol
            .retained_charge()
            .saturating_add(self.symbol_mappings.retained_charge())
            .saturating_add(self.foreign_symbols.retained_charge())
    }
}

impl RetainedCharge for CfgRecord {
    fn retained_charge(&self) -> u64 {
        self.air
            .retained_charge()
            .saturating_add(self.source_name.retained_charge())
            .saturating_add(self.cfg.retained_charge())
            .saturating_add(self.domains.retained_charge())
            .saturating_add(self.type_pool.retained_charge())
            .saturating_add(self.interner_retained_charge)
            .saturating_add(self.strings.retained_charge())
            .saturating_add(self.local_atoms.retained_charge())
            .saturating_add(self.codegen.retained_charge())
            .saturating_add(self.materialization_warnings.retained_charge())
            .saturating_add(self.warnings.retained_charge())
            .saturating_add(self.implicit_destructor_targets.retained_charge())
            .saturating_add(self.implicit_drop_glue_targets.retained_charge())
    }
}

impl RetainedCharge for CfgValue {
    fn retained_charge(&self) -> u64 {
        match self {
            Self::Available(record) => record.retained_charge(),
            Self::Failure { errors, .. } => errors.retained_charge(),
            Self::AccessorFailure { errors, origin } => errors
                .retained_charge()
                .saturating_add(origin.accessor.retained_charge()),
        }
    }
}

pub(crate) fn cfg_value_equal(left: &CfgValue, right: &CfgValue) -> bool {
    match (left, right) {
        // A computed Cfg terminal is the direct semantic input of OptimizedCfg.
        // If Cfg was forced to recompute, conservatively dirty its consumer;
        // exact-key hits are reused without invoking this equality hook.
        (CfgValue::Available(_), CfgValue::Available(_)) => false,
        (
            CfgValue::Failure {
                errors: left_errors,
                ..
            },
            CfgValue::Failure {
                errors: right_errors,
                ..
            },
        ) => left_errors == right_errors,
        (
            CfgValue::AccessorFailure {
                errors: left_errors,
                origin: left_origin,
                ..
            },
            CfgValue::AccessorFailure {
                errors: right_errors,
                origin: right_origin,
                ..
            },
        ) => {
            // Position-only edits keep this terminal reusable; consumers
            // reproject the retained basis through `origin.accessor`.
            left_errors == right_errors && left_origin.accessor == right_origin.accessor
        }
        _ => false,
    }
}

fn map_span(span: Span, old: Span, new: Span) -> Span {
    if span.file_id == old.file_id && span.start >= old.start && span.end <= old.end {
        Span {
            file_id: new.file_id,
            start: new.start + (span.start - old.start),
            end: new.start + (span.end - old.start),
        }
    } else {
        span
    }
}

pub(crate) fn import_errors(
    errors: &crate::CompileErrors,
    old: Span,
    new: Span,
) -> crate::CompileErrors {
    errors
        .iter()
        .cloned()
        .map(|error| error.map_spans(|span| map_span(span, old, new)))
        .collect::<Vec<_>>()
        .into()
}

pub(crate) fn import_accessor_failure(
    errors: &crate::CompileErrors,
    origin: &CfgFailureOrigin,
    key: &OptimizedCfgQueryKey,
) -> crate::CompileErrors {
    let current_accessor_span = key
        .accessor_dependencies
        .iter()
        .find(|dependency| dependency.function == origin.accessor)
        .map(|dependency| match &dependency.semantic_input {
            CfgSemanticInput::Body { input, .. } => input.body_span,
            CfgSemanticInput::DropGlue { body_span, .. }
            | CfgSemanticInput::TestDispatcher { body_span, .. }
            | CfgSemanticInput::ErrorPrinter { body_span, .. } => *body_span,
        })
        .expect("published accessor failure must name a dependency");
    import_errors(errors, origin.body_span, current_accessor_span)
}

pub(crate) fn import_warnings(
    warnings: &[rue_error::CompileWarning],
    old: Span,
    new: Span,
) -> Vec<rue_error::CompileWarning> {
    warnings
        .iter()
        .cloned()
        .map(|warning| warning.map_spans(|span| map_span(span, old, new)))
        .collect()
}

pub(crate) fn collect_type_dependencies(
    ty: &rue_air::SemanticImportType<crate::StableDefinitionKey, crate::ModuleId>,
    output: &mut Vec<crate::TypeInstanceKey>,
) {
    output.push(crate::semantic_identity::type_instance_from_semantic(ty));
    // Array representation and CFG indexing depend on the element layout.
    // Pointer and slice representation does not depend on the pointee.
    if let rue_air::SemanticImportType::Array { element, .. } = ty {
        collect_type_dependencies(element, output);
    }
}

pub(crate) fn collect_type_and_drop_dependencies(
    ty: &rue_air::SemanticImportType<crate::StableDefinitionKey, crate::ModuleId>,
    layout_output: &mut Vec<crate::TypeInstanceKey>,
    drop_output: &mut Vec<crate::TypeInstanceKey>,
) {
    let instance = crate::semantic_identity::type_instance_from_semantic(ty);
    if type_may_need_drop_glue(ty) {
        drop_output.push(instance.clone());
    }
    layout_output.push(instance);
    // Array representation and CFG indexing depend on the element layout.
    // Pointer and slice representation does not depend on the pointee.
    if let rue_air::SemanticImportType::Array { element, .. } = ty {
        collect_type_dependencies(element, layout_output);
    }
}

/// Return whether a semantic type can have a drop plan of its own.
///
/// Scalars, pointers, slices, and zero-length arrays are unconditionally
/// dropless. Keeping them out of the CFG's drop-glue prerequisite family avoids
/// asking the ownership query for a terminal that can only publish
/// `DropGluePlan::None`; nominal types remain in the set because their fields or
/// destructor declarations may make them droppable, and arrays recurse so an
/// array of a droppable element keeps its own glue terminal.
fn type_may_need_drop_glue<K, M>(ty: &rue_air::SemanticImportType<K, M>) -> bool {
    use rue_air::SemanticImportType as T;

    match ty {
        T::Array { element, len } => rue_air::drop_glue::may_require_drop_glue(
            rue_air::drop_glue::DropGlueShape::Array { len: *len },
            [type_may_need_drop_glue(element)],
        ),
        T::BuiltinNominal { .. } | T::Nominal(_) | T::AnonymousNominal(_) => {
            rue_air::drop_glue::may_require_drop_glue(
                rue_air::drop_glue::DropGlueShape::Aggregate {
                    // This is deliberately a conservative prefilter: exact
                    // destructor presence belongs to TypeFacts.
                    has_destructor: true,
                },
                [],
            )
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
        | T::PtrConst(_)
        | T::PtrMut(_)
        | T::Function { .. }
        | T::Slice { .. }
        | T::Module(_)
        | T::GenericParameter(_) => rue_air::drop_glue::may_require_drop_glue(
            rue_air::drop_glue::DropGlueShape::Trivial,
            [],
        ),
    }
}

pub(crate) fn evaluate_cfg(
    context: &QueryContext,
    layouts: &QueryFamily<crate::type_queries::TypeQueryKey, crate::type_queries::LayoutValue>,
    type_facts: &QueryFamily<
        crate::type_queries::TypeQueryKey,
        crate::type_queries::TypeFactsValue,
    >,
    drop_glues: &QueryFamily<crate::type_queries::TypeQueryKey, crate::type_queries::DropGlueValue>,
    call_abis: &QueryFamily<
        crate::type_queries::CallAbiQueryKey,
        crate::type_queries::CallAbiValue,
    >,
    key: &CfgQueryKey,
) -> Result<QueryOutput<CfgValue>, QueryAbort> {
    let _span = tracing::info_span!("cfg_construction", phase = "cfg_and_optimization").entered();
    #[cfg(test)]
    if let CfgSemanticInput::Body { input, .. } = &key.semantic_input {
        if input.force_failure {
            return Ok(QueryOutput::success(CfgValue::Failure {
                errors: crate::CompileError::new(
                    rue_error::ErrorKind::InternalError("test CFG accessor failure".to_owned()),
                    input.body_span,
                )
                .into(),
                body_span: input.body_span,
            })
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        }
    }
    let value =
        materialize_and_build_cfg(context, layouts, type_facts, drop_glues, call_abis, key)?;
    let kind = if matches!(value, CfgValue::Failure { .. }) {
        rue_query::QueryTerminalKind::Failure
    } else {
        rue_query::QueryTerminalKind::Success
    };
    Ok(QueryOutput::success(value).with_terminal_kind(kind))
}

fn internal_failure(message: impl Into<String>, body_span: Span) -> CfgValue {
    CfgValue::Failure {
        errors: crate::CompileError::new(
            rue_error::ErrorKind::InternalError(message.into()),
            body_span,
        )
        .into(),
        body_span,
    }
}

fn interner_copy_capacity_failure(kind: lasso::LassoErrorKind, body_span: Span) -> CfgValue {
    let message = format!("CFG interner isolation failed: {kind}");
    let kind = rue_lexer::interner_error_kind(kind, message);
    CfgValue::Failure {
        errors: crate::CompileError::new(kind, body_span).into(),
        body_span,
    }
}

fn interner_resource_failure(
    kind: lasso::LassoErrorKind,
    context: impl std::fmt::Display,
    body_span: Span,
) -> CfgValue {
    let message = format!("{context}: {kind}");
    let kind = rue_lexer::interner_error_kind(kind, message);
    CfgValue::Failure {
        errors: crate::CompileError::new(kind, body_span).into(),
        body_span,
    }
}

/// Whether the splice primitive's argument-to-parameter mapping agrees with
/// the keys semantic analysis gave the callee's zero-width parameters.
///
/// A CFG call carries every runtime source argument, while the callee's ABI
/// descriptors list only the parameters that occupy slots. The splice maps
/// each zero-width argument passed by value to the next key past the callee's
/// ABI range (RUE-2534, RUE-2539). Sema keys exactly its zero-width by-value
/// parameters that are not `comptime`, and each one has a drop entry at its
/// key, so the callee AIR's drop entries past `num_param_slots` count the
/// keys. A zero-width `comptime` value parameter still travels in the call
/// but has no key; when one is present, the zero-width arguments outnumber
/// the keys and the call site is left alone. Equal counts mean every
/// zero-width argument is a keyed parameter, in key order.
///
/// A call with no zero-width argument passes exactly one argument per
/// descriptor, so the common case is decided without classifying arguments.
fn zero_width_arguments_reach_their_keys(
    caller: &CfgRecord,
    call: rue_cfg::CfgValue,
    callee: &CfgRecord,
) -> bool {
    let args = caller.cfg.get_call_args(&caller.cfg.get_inst(call).data);
    let occupying = callee.cfg.source_param_abi().len();
    if args.len() == occupying {
        return true;
    }
    let keys = callee
        .air
        .param_drops()
        .iter()
        .filter(|(slot, _)| *slot >= callee.num_param_slots)
        .count();
    let zero_width = args
        .iter()
        .filter(|arg| {
            arg.mode == rue_cfg::CfgArgMode::Normal
                && caller
                    .type_pool
                    .abi_slot_count(caller.cfg.get_inst(arg.value).ty)
                    == 0
        })
        .count();
    zero_width == keys && args.len() == occupying + keys
}

fn canonical_body(
    canonical: &crate::body_query::CanonicalBody,
) -> &rue_air::SemanticBody<crate::StableDefinitionKey, crate::ModuleId> {
    match canonical {
        crate::body_query::CanonicalBody::Ordinary { body, .. }
        | crate::body_query::CanonicalBody::Anonymous { body, .. }
        | crate::body_query::CanonicalBody::Specialization { body, .. } => body,
    }
}

fn collect_plan_types(
    owner: &crate::TypeInstanceKey,
    facts: &crate::type_queries::DropGlueFacts,
) -> std::collections::BTreeSet<crate::TypeInstanceKey> {
    let mut output = std::collections::BTreeSet::from([owner.clone()]);
    output.extend(facts.nested.iter().cloned());
    match &facts.plan {
        crate::type_queries::DropGluePlan::Struct { fields } => {
            output.extend(fields.iter().map(|field| field.ty.clone()));
        }
        crate::type_queries::DropGluePlan::Array { element, .. } => {
            output.insert(element.clone());
        }
        crate::type_queries::DropGluePlan::Enum { variants } => {
            output.extend(
                variants
                    .iter()
                    .flat_map(|variant| variant.fields.iter())
                    .map(|field| field.ty.clone()),
            );
        }
        crate::type_queries::DropGluePlan::None => {}
    }
    output
}

#[derive(Debug, Clone, Copy)]
struct CfgConstructionBreakdown {
    input_preparation_ns: u64,
    semantic_materialization_ns: u64,
    domain_prerequisites_ns: u64,
    domain_projection_ns: u64,
    prerequisite_collection_ns: u64,
    prerequisite_queries_ns: u64,
}

fn elapsed_ns(started: std::time::Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

fn materialize_and_build_cfg(
    context: &QueryContext,
    layouts: &QueryFamily<crate::type_queries::TypeQueryKey, crate::type_queries::LayoutValue>,
    type_facts: &QueryFamily<
        crate::type_queries::TypeQueryKey,
        crate::type_queries::TypeFactsValue,
    >,
    drop_glues: &QueryFamily<crate::type_queries::TypeQueryKey, crate::type_queries::DropGlueValue>,
    call_abis: &QueryFamily<
        crate::type_queries::CallAbiQueryKey,
        crate::type_queries::CallAbiValue,
    >,
    key: &CfgQueryKey,
) -> Result<CfgValue, QueryAbort> {
    let input_preparation_started = std::time::Instant::now();
    let synthesized;
    let (body, body_span, facts) = match &key.semantic_input {
        CfgSemanticInput::Body {
            input,
            materialization,
        } => (
            canonical_body(&input.canonical),
            input.body_span,
            materialization.as_ref(),
        ),
        CfgSemanticInput::DropGlue {
            owner,
            facts,
            materialization,
            body_span,
        } => {
            // Probed by type inside the drop-glue synthesizer and never
            // iterated, so this is a bucket selector, not an ordered map.
            let mut slots = ahash::AHashMap::new();
            let plan_types = collect_plan_types(owner, facts)
                .into_iter()
                .collect::<Vec<_>>();
            let terminals = context.query_registered_adaptive_batch(
                layouts,
                plan_types
                    .iter()
                    .cloned()
                    .map(|ty| crate::type_queries::TypeQueryKey {
                        ty,
                        configuration: key.configuration.clone(),
                    }),
            )?;
            for (ty, terminal) in plan_types.into_iter().zip(terminals) {
                let QueryOutcome::Success(value) = terminal.outcome() else {
                    unreachable!("Layout publishes typed values")
                };
                let crate::type_queries::LayoutValue::Available(layout) = value else {
                    return Ok(internal_failure(
                        format!("drop-glue layout unavailable for {ty:?}: {value:?}"),
                        *body_span,
                    ));
                };
                slots.insert(ty, layout.abi_slots);
            }
            synthesized =
                match crate::drop_glue::synthesize_canonical_drop_glue(owner, facts, &slots) {
                    Ok(body) => body,
                    Err(error) => return Ok(internal_failure(error.as_ref(), *body_span)),
                };
            (&synthesized, *body_span, materialization.as_ref())
        }
        CfgSemanticInput::TestDispatcher {
            table,
            materialization,
            body_span,
        } => {
            // Unlike drop glue, the dispatcher needs no layout prerequisite:
            // its body is a pure function of the ordered table, so it can be
            // synthesized directly. Fact selection built the same body from the
            // same table when it chose this key's materialization facts.
            synthesized = crate::test_dispatcher::synthesize_test_dispatcher(table);
            (&synthesized, *body_span, materialization.as_ref())
        }
        CfgSemanticInput::ErrorPrinter {
            owner,
            facts,
            materialization,
            body_span,
        } => {
            // A printer reads its error value out of flattened parameter slots,
            // so it needs the same layout prerequisite drop glue does: the
            // width of every type in the plan. Probed by type and never
            // iterated, so a bucket selector rather than an ordered map.
            let mut slots = ahash::AHashMap::new();
            let plan_types = crate::error_printer::collect_printer_plan_types(owner, facts)
                .into_iter()
                .collect::<Vec<_>>();
            let terminals = context.query_registered_adaptive_batch(
                layouts,
                plan_types
                    .iter()
                    .cloned()
                    .map(|ty| crate::type_queries::TypeQueryKey {
                        ty,
                        configuration: key.configuration.clone(),
                    }),
            )?;
            for (ty, terminal) in plan_types.into_iter().zip(terminals) {
                let QueryOutcome::Success(value) = terminal.outcome() else {
                    unreachable!("Layout publishes typed values")
                };
                let crate::type_queries::LayoutValue::Available(layout) = value else {
                    return Ok(internal_failure(
                        format!("error-printer layout unavailable for {ty:?}: {value:?}"),
                        *body_span,
                    ));
                };
                slots.insert(ty, layout.abi_slots);
            }
            synthesized =
                match crate::error_printer::synthesize_error_printer(owner, facts, &|ty| {
                    slots.get(ty).copied()
                }) {
                    Ok(body) => body,
                    Err(error) => return Ok(internal_failure(error.as_ref(), *body_span)),
                };
            (&synthesized, *body_span, materialization.as_ref())
        }
    };
    let mut builtin_facts = Vec::with_capacity(facts.builtin_nominals.len());
    let builtin_terminals = context.query_registered_adaptive_batch(
        type_facts,
        facts
            .builtin_nominals
            .iter()
            .map(|request| crate::type_queries::TypeQueryKey {
                ty: request.query_ty.clone(),
                configuration: key.configuration.clone(),
            }),
    )?;
    for (request, terminal) in facts.builtin_nominals.iter().zip(builtin_terminals) {
        let QueryOutcome::Success(value) = terminal.outcome() else {
            unreachable!("TypeFacts publishes typed values")
        };
        let crate::type_queries::TypeFactsValue::Available(value) = value else {
            return Ok(internal_failure(
                format!("builtin nominal facts unavailable for {request:?}: {value:?}"),
                body_span,
            ));
        };
        builtin_facts.push(
            crate::local_semantic_materialization::LocalBuiltinNominalFact {
                request: request.clone(),
                facts: value.as_ref().clone(),
            },
        );
    }
    context.record_work(rue_query::WorkItem::new("cfg.materialize.attempts", 1));
    let input_preparation_ns = elapsed_ns(input_preparation_started);
    let materialization_started = std::time::Instant::now();
    #[cfg(test)]
    let local_interner_limit = match &key.semantic_input {
        CfgSemanticInput::Body { input, .. } => input.interner_limit,
        CfgSemanticInput::DropGlue { .. }
        | CfgSemanticInput::TestDispatcher { .. }
        | CfgSemanticInput::ErrorPrinter { .. } => None,
    };
    // The local semantic epoch owns the actual insertion path. Tests inject
    // their request-local ceiling into that owner so a regression to an
    // infallible insertion cannot pass by merely checking the final length.
    let materialization_symbol_space = {
        #[cfg(test)]
        {
            local_interner_limit
                .map(rue_rir::SharedSymbolSpace::with_owner_bound)
                .unwrap_or_else(rue_rir::SharedSymbolSpace::private)
        }
        #[cfg(not(test))]
        {
            rue_rir::SharedSymbolSpace::private()
        }
    };
    // Every CFG input uses the exact fact-side indexes prepared during
    // selection, keeping canonical-body and synthesized-body materialization on
    // one indexed path each. A synthesized input's identity is the only thing
    // that distinguishes drop glue from the test dispatcher here: both bodies
    // were already built above, and the local epoch just needs to know whose
    // they are.
    let synthesized_identity = match &key.semantic_input {
        CfgSemanticInput::Body { .. } => None,
        CfgSemanticInput::DropGlue { owner, .. } => Some(crate::FunctionInstanceKey::DropGlue(
            Node::new(owner.clone()),
        )),
        CfgSemanticInput::TestDispatcher { .. } => Some(crate::FunctionInstanceKey::TestDispatcher),
        CfgSemanticInput::ErrorPrinter { owner, .. } => {
            Some(crate::error_printer::error_printer_identity(owner))
        }
    };
    let materialized = match synthesized_identity {
        None => {
            let CfgSemanticInput::Body { input, .. } = &key.semantic_input else {
                unreachable!("only a canonical source body has no synthesized identity")
            };
            crate::local_semantic_materialization::materialize_canonical_body_with_indexes_in_space(
                &input.canonical,
                body_span,
                &facts.declarations,
                &facts.anonymous_nominals,
                &facts.callables,
                &facts.nominal_metadata,
                &facts.modules,
                &builtin_facts,
                &facts.required_types,
                &facts.indexes,
                materialization_symbol_space,
            )
        }
        Some(identity) => {
            crate::local_semantic_materialization::materialize_semantic_body_with_indexes_in_space(
                identity,
                body,
                body_span,
                &facts.declarations,
                &facts.anonymous_nominals,
                &facts.callables,
                &facts.nominal_metadata,
                &facts.modules,
                &builtin_facts,
                &facts.required_types,
                &facts.indexes,
                materialization_symbol_space,
            )
        }
    };
    let semantic_materialization_ns = elapsed_ns(materialization_started);
    let domain_prerequisites_started = std::time::Instant::now();
    let materialized = match materialized {
        Ok(value) => value,
        Err(error) => {
            context.record_work(rue_query::WorkItem::new("cfg.materialize.failures", 1));
            if let crate::local_semantic_materialization::LocalMaterializationFailure::Import(
                rue_air::SemanticImportFailure::Interner(kind),
            ) = &error
            {
                return Ok(interner_resource_failure(
                    *kind,
                    "request-local CFG symbol domain",
                    body_span,
                ));
            }
            if let crate::local_semantic_materialization::LocalMaterializationFailure::Body(
                rue_air::SemanticBodyImportFailure::Semantic(
                    rue_air::SemanticImportFailure::Interner(kind),
                ),
            ) = &error
            {
                return Ok(interner_resource_failure(
                    *kind,
                    "request-local CFG symbol domain",
                    body_span,
                ));
            }
            return Ok(internal_failure(
                format!("canonical CFG materialization failed: {error:?}"),
                body_span,
            ));
        }
    };
    context.record_work(rue_query::WorkItem::new("cfg.materialize.successes", 1));

    // Backstop for the composite-type ceiling, checked before this body's type
    // graph is projected or its layouts, drop facts, and drop glues are
    // queried. A latched universe aliases later registrations onto the final
    // pool entry, and those backend-facing reads require a well-kinded graph,
    // so the check has to precede them rather than guard only `build_cfg`.
    // Declaration binding normally reports the limit first (spec C.1:2); this
    // covers a universe that latched after binding completed.
    if materialized.type_pool.capacity_exceeded() {
        return Ok(composite_type_limit_failure(materialized.body_span));
    }

    let domain_projection_started = std::time::Instant::now();
    let mut callable_by_symbol = AHashMap::with_capacity(facts.callables.len());
    for fact in facts.callables.iter() {
        match callable_by_symbol.entry(fact.symbol.as_ref()) {
            std::collections::hash_map::Entry::Vacant(entry) => {
                entry.insert(&fact.identity);
            }
            std::collections::hash_map::Entry::Occupied(entry)
                if *entry.get() != &fact.identity =>
            {
                return Ok(internal_failure(
                    "canonical CFG callable facts contain conflicting symbols".to_string(),
                    body_span,
                ));
            }
            std::collections::hash_map::Entry::Occupied(_) => {}
        }
    }
    let domains =
        match crate::durable_cfg::CfgDomainProjection::from_local_body(&materialized, |symbol| {
            let name = materialized.interner.resolve(&symbol);
            callable_by_symbol
                .get(name)
                .map(|identity| (*identity).clone())
        }) {
            Ok(value) => value,
            Err(error) => {
                if let crate::durable_cfg::CfgDomainFailure::Interner(kind) = error {
                    return Ok(interner_resource_failure(
                        kind,
                        "canonical CFG domain interner",
                        body_span,
                    ));
                }
                return Ok(internal_failure(
                    format!("canonical CFG domain projection failed: {error:?}"),
                    body_span,
                ));
            }
        };
    let domain_projection_ns = elapsed_ns(domain_projection_started);

    let prerequisite_collection_started = std::time::Instant::now();
    // The local type pool is already deduplicated, so per-type tree inserts
    // buy nothing here: on the maintained workloads every scanned type yields
    // exactly one unique layout key (the only collisions are array elements,
    // whose keys the pool also carries). Collect into vectors and normalize
    // once; the sort matches the ordered-set iteration this replaced, so the
    // batch request order is unchanged.
    let stable_type_count = domains.stable_type_count();
    let mut layout_dependencies: Vec<crate::TypeInstanceKey> =
        Vec::with_capacity(stable_type_count);
    let mut drop_dependencies: Vec<crate::TypeInstanceKey> = Vec::with_capacity(stable_type_count);
    let mut stable_types_scanned = 0_u64;
    for ty in domains.stable_types() {
        stable_types_scanned = stable_types_scanned.saturating_add(1);
        collect_type_and_drop_dependencies(ty, &mut layout_dependencies, &mut drop_dependencies);
    }
    layout_dependencies.sort_unstable();
    layout_dependencies.dedup();
    drop_dependencies.sort_unstable();
    drop_dependencies.dedup();
    let layout_prerequisite_requests = layout_dependencies.len() as u64;
    let drop_prerequisite_requests = drop_dependencies.len() as u64;
    context.record_work(rue_query::WorkItem::new(
        "cfg.prerequisite.stable-types-scanned",
        stable_types_scanned,
    ));
    context.record_work(rue_query::WorkItem::new(
        "cfg.prerequisite.layout-requests",
        layout_prerequisite_requests,
    ));
    context.record_work(rue_query::WorkItem::new(
        "cfg.prerequisite.drop-glue-requests",
        drop_prerequisite_requests,
    ));
    let prerequisite_collection_ns = elapsed_ns(prerequisite_collection_started);
    let prerequisite_queries_started = std::time::Instant::now();
    context.query_registered_adaptive_batch(
        layouts,
        layout_dependencies
            .into_iter()
            .map(|ty| crate::type_queries::TypeQueryKey {
                ty,
                configuration: key.configuration.clone(),
            }),
    )?;
    let drop_dependencies = drop_dependencies
        .into_iter()
        .map(|ty| crate::type_queries::TypeQueryKey {
            ty,
            configuration: key.configuration.clone(),
        })
        .collect::<Vec<_>>();
    // Every DropGlue terminal observes the exact TypeFacts terminal for the
    // same key. Keep one direct CFG edge to that transitive cone instead of
    // issuing and validating a duplicate top-level TypeFacts request.
    let drop_glue_terminals =
        context.query_registered_adaptive_batch(drop_glues, drop_dependencies.clone())?;
    // Both maps are built here, threaded straight to the codegen-domain
    // projection, and only ever probed by key there. Nothing iterates them, so
    // their order is not observable and a `BTreeMap` only buys a recursive
    // `TypeInstanceKey` comparison at every level of every probe.
    let mut drop_glue_symbols = ahash::AHashMap::new();
    let mut destructor_symbols = ahash::AHashMap::new();
    for (query, terminal) in drop_dependencies.iter().zip(drop_glue_terminals) {
        let QueryOutcome::Success(crate::type_queries::DropGlueValue::Available(facts)) =
            terminal.outcome()
        else {
            continue;
        };
        if let Some(symbol) = &facts.machine_symbol {
            drop_glue_symbols.insert(query.ty.clone(), symbol.clone());
        }
        if let Some(symbol) = &facts.destructor_symbol {
            destructor_symbols.insert(query.ty.clone(), symbol.clone());
        }
    }
    let prerequisite_queries_ns = elapsed_ns(prerequisite_queries_started);
    let breakdown = CfgConstructionBreakdown {
        input_preparation_ns,
        semantic_materialization_ns,
        domain_prerequisites_ns: elapsed_ns(domain_prerequisites_started),
        domain_projection_ns,
        prerequisite_collection_ns,
        prerequisite_queries_ns,
    };
    build_cfg(
        context,
        call_abis,
        key,
        materialized,
        domains,
        drop_glue_symbols,
        destructor_symbols,
        breakdown,
    )
}

/// The published composite-type ceiling was reached while this body's type
/// universe was being built (spec Appendix C.6:1).
///
/// Composite interning is infallible at hundreds of sites, so the pool latches
/// the rejection and stops growing; this is the query boundary that turns the
/// latch into the `E1401` diagnostic spec C.1:2 requires, instead of letting a
/// wrapped 24-bit index alias two distinct types.
fn composite_type_limit_failure(body_span: Span) -> CfgValue {
    CfgValue::Failure {
        errors: crate::CompileError::new(
            rue_error::ErrorKind::CompilerResourceLimit(rue_air::composite_type_limit_message()),
            body_span,
        )
        .into(),
        body_span,
    }
}

fn build_cfg(
    context: &QueryContext,
    call_abis: &QueryFamily<
        crate::type_queries::CallAbiQueryKey,
        crate::type_queries::CallAbiValue,
    >,
    key: &CfgQueryKey,
    materialized: crate::local_semantic_materialization::LocalSemanticMaterialization,
    domains: crate::durable_cfg::CfgDomainProjection,
    drop_glue_symbols: ahash::AHashMap<crate::TypeInstanceKey, Arc<str>>,
    destructor_symbols: ahash::AHashMap<crate::TypeInstanceKey, Arc<str>>,
    breakdown: CfgConstructionBreakdown,
) -> Result<CfgValue, QueryAbort> {
    context.record_work(rue_query::WorkItem::new("cfg.build.attempts", 1));
    context.record_work(rue_query::WorkItem::new(
        "cfg.air.instructions",
        materialized.air.instructions().len() as u64,
    ));
    let builder_started = std::time::Instant::now();
    // Canonical AIR already owns every source symbol. CFG projection must
    // resolve that body-local domain without extending it; compiler-generated
    // spellings are admitted by the semantic provider before this boundary.
    let output = rue_cfg::CfgBuilder::build_with_symbol_resolver(
        &materialized.air,
        materialized.num_locals,
        materialized.num_param_slots,
        &materialized.name,
        &materialized.type_pool,
        materialized.param_modes.clone(),
        &materialized.interner,
        materialized.allow_unreachable_code,
        materialized.callable_kind,
        materialized.cleanup_owner,
        |name| materialized.interner.get(name),
    );
    let cfg_builder_ns = elapsed_ns(builder_started);
    let publication_started = std::time::Instant::now();
    if !output.errors.is_empty() {
        context.record_work(rue_query::WorkItem::new("cfg.build.failures", 1));
        return Ok(CfgValue::Failure {
            errors: output.errors.into(),
            body_span: materialized.body_span,
        });
    }
    context.record_work(rue_query::WorkItem::new("cfg.build.successes", 1));
    context.record_work(rue_query::WorkItem::new(
        "cfg.warnings",
        output.warnings.len() as u64,
    ));
    let cfg = output
        .cfg
        .as_ref()
        .expect("successful CFG construction publishes a validated CFG");
    let callables = match domains.runtime_callables(cfg) {
        Ok(value) => value,
        Err(error) => {
            return Ok(internal_failure(
                format!("canonical runtime-call projection failed: {error:?}"),
                materialized.body_span,
            ));
        }
    };
    let call_abi_terminals = context.query_registered_adaptive_batch(
        call_abis,
        callables
            .iter()
            .map(|callable| crate::type_queries::CallAbiQueryKey {
                callable: callable.clone(),
                configuration: key.configuration.clone(),
            }),
    )?;
    // Probed by callable identity inside the codegen-domain projection and
    // never iterated, so this is a bucket selector, not an ordered map.
    let mut call_abi_facts = ahash::AHashMap::new();
    for (callable, terminal) in callables.into_iter().zip(call_abi_terminals) {
        let QueryOutcome::Success(value) = terminal.outcome() else {
            unreachable!("CallAbi publishes typed values")
        };
        match value {
            crate::type_queries::CallAbiValue::Available(facts) => {
                call_abi_facts.insert(callable, facts.clone());
            }
            crate::type_queries::CallAbiValue::Failure(failure) => {
                let detail = match failure {
                    crate::type_queries::TypeQueryFailure::Unavailable(detail)
                    | crate::type_queries::TypeQueryFailure::Invalid(detail) => detail,
                    // A safety net (see `specialized_type_failure`): the
                    // callable key carries no call site, so the user error
                    // is reported at the calling body.
                    crate::type_queries::TypeQueryFailure::Diagnostic(kind) => {
                        return Ok(CfgValue::Failure {
                            errors: crate::CompileError::new(kind.clone(), materialized.body_span)
                                .into(),
                            body_span: materialized.body_span,
                        });
                    }
                };
                return Ok(internal_failure(
                    format!("call ABI unavailable for {callable:?}: {detail}"),
                    materialized.body_span,
                ));
            }
        }
    }
    let codegen = match domains.codegen_domain(
        &key.function,
        &materialized.name,
        &materialized.type_pool,
        &materialized.interner,
        &call_abi_facts,
        &drop_glue_symbols,
        &destructor_symbols,
    ) {
        Ok(value) => value,
        Err(error) => {
            return Ok(internal_failure(
                format!("canonical codegen domain projection failed: {error:?}"),
                materialized.body_span,
            ));
        }
    };
    let implicit_destructor_dependencies_complete = output
        .implicit_named_destructors
        .iter()
        .all(|id| materialized.has_aggregate_type(rue_air::Type::new_struct(*id)));
    let mut implicit_destructor_targets = output
        .implicit_named_destructors
        .iter()
        .filter_map(|id| {
            materialized
                .aggregate_type(rue_air::Type::new_struct(*id))
                .cloned()
        })
        .collect::<std::collections::BTreeSet<_>>();
    let implicit_drop_glue_dependencies_complete = output
        .implicit_drop_glue_types
        .iter()
        .all(|ty| materialized.has_aggregate_type(*ty));
    let implicit_drop_glue_targets = output
        .implicit_drop_glue_types
        .iter()
        .filter_map(|ty| materialized.aggregate_type(*ty).cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if let CfgSemanticInput::DropGlue { owner, facts, .. } = &key.semantic_input
        && facts.destructor.is_some()
    {
        // A synthesized struct glue body does not explicitly drop its owner,
        // but the exact DropGlue terminal records whether that owner has a
        // source destructor. Observe that local query fact instead of scanning
        // the live type pool for same-named structs outside this CFG's domain.
        implicit_destructor_targets.insert(owner.clone());
    }
    let local_aggregate_type_aliases = materialized.aggregate_type_count();
    let local_materialized_type_handles = materialized.materialized_types.len();
    let interner_retained_charge = frozen_interner_retained_charge(&materialized.interner);
    let value = CfgValue::Available(Arc::new(CfgRecord {
        air: Arc::new(materialized.air),
        source_name: materialized.name.into(),
        num_locals: materialized.num_locals,
        num_param_slots: materialized.num_param_slots,
        cfg: output
            .cfg
            .expect("successful CFG construction publishes a validated CFG"),
        code_growth_used: 0,
        code_growth_blocks_used: 0,
        domains,
        type_pool: materialized.type_pool,
        interner: materialized.interner,
        interner_retained_charge,
        strings: materialized.strings.into(),
        local_atoms: materialized.local_atoms.into(),
        local_aggregate_type_aliases,
        local_materialized_type_handles,
        codegen: Arc::new(codegen),
        materialization_warnings: materialized.warnings,
        body_span: materialized.body_span,
        warnings: output.warnings.into(),
        implicit_destructor_targets: implicit_destructor_targets
            .into_iter()
            .collect::<Vec<_>>()
            .into(),
        implicit_drop_glue_targets: implicit_drop_glue_targets.into(),
        implicit_destructor_dependencies_complete: materialized.completeness.is_complete()
            && implicit_destructor_dependencies_complete
            && implicit_drop_glue_dependencies_complete
            && !output.anonymous_destructor_dependency_incomplete,
        durable_reuse_allowed: true,
    }));
    let cfg_publication_ns = elapsed_ns(publication_started);
    tracing::event!(
        name: "cfg_construction_breakdown",
        target: "rue::timing",
        tracing::Level::INFO,
        input_preparation_ns = breakdown.input_preparation_ns,
        semantic_materialization_ns = breakdown.semantic_materialization_ns,
        domain_prerequisites_ns = breakdown.domain_prerequisites_ns,
        domain_projection_ns = breakdown.domain_projection_ns,
        prerequisite_collection_ns = breakdown.prerequisite_collection_ns,
        prerequisite_queries_ns = breakdown.prerequisite_queries_ns,
        cfg_builder_ns,
        cfg_publication_ns,
    );
    Ok(value)
}

fn semantic_input_body_span(input: &CfgSemanticInput) -> Span {
    match input {
        CfgSemanticInput::Body { input, .. } => input.body_span,
        CfgSemanticInput::DropGlue { body_span, .. }
        | CfgSemanticInput::TestDispatcher { body_span, .. }
        | CfgSemanticInput::ErrorPrinter { body_span, .. } => *body_span,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpliceWarningPolicy {
    Import,
    Ignore,
}

#[derive(Debug)]
enum SpliceCalleeFailure {
    Canceled(QueryAbort),
    StringIndex,
    Domain(crate::durable_cfg::CfgDomainFailure),
    ImportedCfg(rue_cfg::CfgVerificationError),
    MissingAtomString,
    ConflictingAtom,
    ConflictingSourceSymbol,
    ConflictingMachineSymbol,
    ConflictingForeignSymbol,
    Splice(rue_cfg::CfgInlineError),
}

impl std::fmt::Display for SpliceCalleeFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Canceled(_) => formatter.write_str("splice canceled"),
            Self::StringIndex => formatter.write_str("string index is not representable"),
            Self::Domain(error) => write!(formatter, "domain import failed: {error:?}"),
            Self::ImportedCfg(error) => {
                write!(formatter, "imported CFG failed verification: {error}")
            }
            Self::MissingAtomString => formatter.write_str("local atom has no imported string id"),
            Self::ConflictingAtom => {
                formatter.write_str("local atom identity has conflicting content")
            }
            Self::ConflictingSourceSymbol => {
                formatter.write_str("source symbol maps to conflicting machine symbols")
            }
            Self::ConflictingMachineSymbol => {
                formatter.write_str("machine symbol maps from conflicting source symbols")
            }
            Self::ConflictingForeignSymbol => {
                formatter.write_str("machine symbol has conflicting foreign classification")
            }
            Self::Splice(error) => write!(formatter, "CFG splice failed: {error}"),
        }
    }
}

struct CfgSpliceState {
    // The batch's editable caller: one copy of the published record's CFG,
    // spliced in place and verified once when the batch completes. Failed
    // batches are discarded whole, so a partially spliced editor is never
    // observable (RUE-1314).
    cfg: rue_cfg::Cfg,
    domains: crate::durable_cfg::CfgDomainProjection,
    interner: Arc<lasso::ThreadedRodeo>,
    pending_interner_strings: Vec<String>,
    symbol_by_spelling: AHashMap<String, lasso::Spur>,
    strings: Vec<String>,
    string_indices: AHashMap<String, u32>,
    local_atoms: Vec<rue_air::LocalAtomRecord<crate::StableDefinitionKey, crate::ModuleId>>,
    local_atom_positions:
        AHashMap<rue_air::LocalAtomId<crate::StableDefinitionKey, crate::ModuleId>, usize>,
    symbol_mappings: std::collections::BTreeMap<String, String>,
    source_by_machine: std::collections::BTreeMap<String, String>,
    foreign_symbols: std::collections::BTreeMap<String, rue_target::CallingConvention>,
    materialization_warnings: Vec<rue_error::CompileWarning>,
    warnings: Vec<rue_error::CompileWarning>,
    implicit_destructor_targets: std::collections::BTreeSet<crate::TypeInstanceKey>,
    implicit_drop_glue_targets: std::collections::BTreeSet<crate::TypeInstanceKey>,
    implicit_destructor_dependencies_complete: bool,
}

impl CfgSpliceState {
    fn new(record: &CfgRecord) -> Result<Self, SpliceCalleeFailure> {
        let mut symbol_by_spelling = AHashMap::with_capacity(record.interner.len());
        for (symbol, spelling) in record.interner.iter() {
            symbol_by_spelling.insert(spelling.to_owned(), symbol);
        }
        let mut string_indices = AHashMap::with_capacity(record.strings.len());
        for (index, spelling) in record.strings.iter().enumerate() {
            let index = u32::try_from(index).map_err(|_| SpliceCalleeFailure::StringIndex)?;
            string_indices.entry(spelling.clone()).or_insert(index);
        }
        let local_atom_positions = record
            .local_atoms
            .iter()
            .enumerate()
            .map(|(position, atom)| (atom.identity.clone(), position))
            .collect();
        // The reverse map keys only machine symbols this program DEFINES. A
        // foreign one is defined outside it, so several source declarations
        // may name it (spec 9.3:5) and it is deliberately absent here.
        let mut source_by_machine = std::collections::BTreeMap::new();
        for (source, machine) in record.codegen.symbol_mappings.iter() {
            if record.codegen.foreign_symbols.contains_key(machine) {
                continue;
            }
            if let Some(previous) = source_by_machine.insert(machine.clone(), source.clone())
                && previous != *source
            {
                return Err(SpliceCalleeFailure::ConflictingMachineSymbol);
            }
        }
        Ok(Self {
            cfg: record.cfg.clone().into_editor(),
            domains: record.domains.clone(),
            interner: record.interner.clone(),
            pending_interner_strings: Vec::new(),
            symbol_by_spelling,
            strings: record.strings.to_vec(),
            string_indices,
            local_atoms: record.local_atoms.to_vec(),
            local_atom_positions,
            symbol_mappings: record.codegen.symbol_mappings.as_ref().clone(),
            source_by_machine,
            foreign_symbols: record.codegen.foreign_symbols.as_ref().clone(),
            materialization_warnings: record.materialization_warnings.to_vec(),
            warnings: record.warnings.to_vec(),
            implicit_destructor_targets: record
                .implicit_destructor_targets
                .iter()
                .cloned()
                .collect(),
            implicit_drop_glue_targets: record.implicit_drop_glue_targets.iter().cloned().collect(),
            implicit_destructor_dependencies_complete: record
                .implicit_destructor_dependencies_complete,
        })
    }

    fn resolve_symbol(&self, symbol: lasso::Spur) -> Option<&str> {
        let ordinal = symbol.into_usize();
        if ordinal < self.interner.len() {
            self.interner.try_resolve(&symbol)
        } else {
            self.pending_interner_strings
                .get(ordinal.checked_sub(self.interner.len())?)
                .map(String::as_str)
        }
    }
}

struct SpliceCalleeOutcome {
    callee_cfg: rue_cfg::ValidatedCfg,
    callee_value_base: u32,
    callee_block_base: u32,
    /// The value every use of the spliced call must read instead (the
    /// continuation's join parameter, or the unit constant). The splice
    /// leaves the call as a detached husk; the driver applies its collected
    /// replacements in ONE use-rewrite sweep before the batch verification.
    /// Always `None` for accessor splices, whose yielded place is
    /// substituted inside the splice.
    replacement: Option<rue_cfg::CfgValue>,
}

impl SpliceCalleeOutcome {
    /// The block the splice moved the call's successors into.
    ///
    /// A splice appends the imported callee's blocks at `callee_block_base`
    /// and the continuation immediately after them, so the arithmetic is a
    /// property of the splice contract rather than of either driver. It is
    /// written once, here.
    fn continuation_block(&self) -> rue_cfg::BlockId {
        rue_cfg::BlockId::from_raw(self.callee_block_base + self.callee_cfg.block_count() as u32)
    }
}

/// Merge the callee's source-to-machine symbol map into the caller's.
///
/// Two rules hold the merged map together. A source symbol names exactly one
/// machine symbol, always. A machine symbol is *emitted* by exactly one source
/// symbol — otherwise two definitions would collide in the object file.
///
/// The second rule applies only to machine symbols the program defines. A
/// foreign one is defined outside it, and spec 9.3:5 lets several modules
/// declare the same foreign symbol; each `extern "C"` block mints its own
/// source symbol for it, so the declarations legitimately share one machine
/// symbol and nothing emits it (RUE-2271 — inlining across two such modules
/// raised a `ConflictingMachineSymbol` ICE at `-O3`). Those symbols are
/// therefore exempt from the second rule, but only while both sides agree on
/// the classification: a callee's foreign declaration of a machine symbol the
/// caller *defines* is a real collision and still fails. `source_by_machine`
/// keys defined machine symbols only, which is what makes that test exact.
fn plan_codegen_symbol_mappings(
    current: &std::collections::BTreeMap<String, String>,
    source_by_machine: &std::collections::BTreeMap<String, String>,
    imported: &std::collections::BTreeMap<String, String>,
    current_foreign: &std::collections::BTreeMap<String, rue_target::CallingConvention>,
    imported_foreign: &std::collections::BTreeMap<String, rue_target::CallingConvention>,
) -> Result<Vec<(String, String)>, SpliceCalleeFailure> {
    let mut additions = Vec::new();
    let mut added_source_by_machine = std::collections::BTreeMap::<&str, &str>::new();
    for (source, machine) in imported {
        if let Some(previous) = current.get(source)
            && previous != machine
        {
            return Err(SpliceCalleeFailure::ConflictingSourceSymbol);
        }
        let imported_convention = imported_foreign.get(machine);
        let shared_foreign_symbol = imported_convention.is_some()
            && match current_foreign.get(machine) {
                // Both sides declare it foreign: the classifications must
                // agree, or the two declarations do not describe one symbol.
                Some(convention) => Some(convention) == imported_convention,
                // The caller does not know it as foreign. If it maps a source
                // symbol onto it, that symbol defines it and the callee's
                // declaration collides with the definition.
                None => !source_by_machine.contains_key(machine),
            };
        if !shared_foreign_symbol {
            if let Some(previous) = source_by_machine.get(machine)
                && previous != source
            {
                return Err(SpliceCalleeFailure::ConflictingMachineSymbol);
            }
            if let Some(previous) = added_source_by_machine.insert(machine, source)
                && previous != source
            {
                return Err(SpliceCalleeFailure::ConflictingMachineSymbol);
            }
        }
        if !current.contains_key(source) {
            additions.push((source.clone(), machine.clone()));
        }
    }
    Ok(additions)
}

fn accessor_splice_failure_message(
    error: SpliceCalleeFailure,
    type_pool: &rue_air::FrozenTypeInternPool,
) -> String {
    match error {
        SpliceCalleeFailure::Domain(error) => {
            format!("accessor CFG domain import failed: {error:?}")
        }
        SpliceCalleeFailure::ImportedCfg(error) => {
            format!("imported accessor CFG failed verification: {error}")
        }
        SpliceCalleeFailure::MissingAtomString => {
            "accessor local atom has no imported string id".to_owned()
        }
        SpliceCalleeFailure::Splice(error) => {
            format!(
                "mandatory accessor CFG splice failed: {}",
                error.describe(type_pool)
            )
        }
        error => format!("accessor CFG splice merge failed: {error}"),
    }
}

fn general_splice_failure_message(
    error: SpliceCalleeFailure,
    type_pool: &rue_air::FrozenTypeInternPool,
) -> String {
    match error {
        SpliceCalleeFailure::Domain(error) => {
            format!("general inline CFG domain import failed: {error:?}")
        }
        SpliceCalleeFailure::ImportedCfg(error) => {
            format!("imported general inline CFG failed verification: {error}")
        }
        SpliceCalleeFailure::MissingAtomString => {
            "general inline local atom has no imported string id".to_owned()
        }
        SpliceCalleeFailure::Splice(error) => {
            format!(
                "general inline splice failed: {}",
                error.describe(type_pool)
            )
        }
        error => format!("general inline splice merge failed: {error}"),
    }
}

/// Import and splice one callee as a single transaction over every caller-owned
/// surface. The drivers retain eligibility, order, and budget policy; this is
/// the sole authority that mutates the accepted splice result.
fn splice_callee(
    state: &mut CfgSpliceState,
    call: rue_cfg::CfgValue,
    call_block: rue_cfg::BlockId,
    callee: &CfgRecord,
    current_callee_body_span: Span,
    type_pool: &rue_air::FrozenTypeInternPool,
    warning_policy: SpliceWarningPolicy,
    accessor_uses: Option<&mut rue_cfg::AccessorPlaceIndex>,
    mut checkpoint: impl FnMut() -> Result<(), QueryAbort>,
) -> Result<SpliceCalleeOutcome, SpliceCalleeFailure> {
    checkpoint().map_err(SpliceCalleeFailure::Canceled)?;
    let mut added_interner_strings = Vec::<String>::new();
    let mut added_symbols = AHashMap::<String, lasso::Spur>::new();
    let mut added_strings = Vec::<String>::new();
    let mut added_string_indices = AHashMap::<String, u32>::new();
    let (callee_cfg, string_map, domain_plan) = state
        .domains
        .import_accessor_cfg(
            &callee.domains,
            &callee.cfg,
            &callee.interner,
            |spelling| {
                if let Some(symbol) = state.symbol_by_spelling.get(spelling).copied() {
                    return Ok(symbol);
                }
                if let Some(symbol) = added_symbols.get(spelling).copied() {
                    return Ok(symbol);
                }
                let ordinal = state
                    .interner
                    .len()
                    .checked_add(state.pending_interner_strings.len())
                    .and_then(|value| value.checked_add(added_interner_strings.len()))
                    .ok_or(crate::durable_cfg::CfgDomainFailure::Shape)?;
                let symbol = lasso::Spur::try_from_usize(ordinal)
                    .ok_or(crate::durable_cfg::CfgDomainFailure::Shape)?;
                added_symbols.insert(spelling.to_owned(), symbol);
                added_interner_strings.push(spelling.to_owned());
                Ok(symbol)
            },
            |spelling| {
                if let Some(index) = state.string_indices.get(spelling).copied() {
                    return Ok(index);
                }
                if let Some(index) = added_string_indices.get(spelling).copied() {
                    return Ok(index);
                }
                let index = state
                    .strings
                    .len()
                    .checked_add(added_strings.len())
                    .and_then(|value| u32::try_from(value).ok())
                    .ok_or(crate::durable_cfg::CfgDomainFailure::Shape)?;
                added_string_indices.insert(spelling.to_owned(), index);
                added_strings.push(spelling.to_owned());
                Ok(index)
            },
            current_callee_body_span,
        )
        .map_err(SpliceCalleeFailure::Domain)?;
    let callee_cfg = callee_cfg
        .finish_after_optimization(type_pool)
        .map_err(SpliceCalleeFailure::ImportedCfg)?;

    let mut added_atoms = Vec::new();
    let mut added_atom_positions = AHashMap::new();
    for atom in callee.local_atoms.iter() {
        let dense_id = string_map
            .get(&atom.dense_id)
            .copied()
            .ok_or(SpliceCalleeFailure::MissingAtomString)?;
        let mut imported = atom.clone();
        imported.dense_id = dense_id;
        let imported_string = state
            .strings
            .get(dense_id as usize)
            .map(String::as_str)
            .or_else(|| {
                usize::try_from(dense_id)
                    .ok()
                    .and_then(|index| index.checked_sub(state.strings.len()))
                    .and_then(|index| added_strings.get(index))
                    .map(String::as_str)
            });
        if imported_string != Some(imported.content.as_ref()) {
            return Err(SpliceCalleeFailure::ConflictingAtom);
        }
        if let Some(position) = state.local_atom_positions.get(&imported.identity).copied() {
            let previous = &state.local_atoms[position];
            if previous.content != imported.content
                || state
                    .strings
                    .get(previous.dense_id as usize)
                    .map(String::as_str)
                    != imported_string
            {
                return Err(SpliceCalleeFailure::ConflictingAtom);
            }
        } else if let Some(position) = added_atom_positions.get(&imported.identity).copied() {
            let previous: &rue_air::LocalAtomRecord<_, _> = &added_atoms[position];
            if previous.content != imported.content || previous.dense_id != imported.dense_id {
                return Err(SpliceCalleeFailure::ConflictingAtom);
            }
        } else {
            added_atom_positions.insert(imported.identity.clone(), added_atoms.len());
            added_atoms.push(imported);
        }
    }
    for (source, machine) in callee.codegen.symbol_mappings.iter() {
        if state.symbol_mappings.get(source) == Some(machine)
            && state.foreign_symbols.get(machine) != callee.codegen.foreign_symbols.get(machine)
        {
            return Err(SpliceCalleeFailure::ConflictingForeignSymbol);
        }
    }
    let mapping_additions = plan_codegen_symbol_mappings(
        &state.symbol_mappings,
        &state.source_by_machine,
        &callee.codegen.symbol_mappings,
        &state.foreign_symbols,
        &callee.codegen.foreign_symbols,
    )?;
    let foreign_additions = callee
        .codegen
        .foreign_symbols
        .iter()
        .filter(|(symbol, _)| !state.foreign_symbols.contains_key(*symbol))
        .map(|(symbol, convention)| (symbol.clone(), *convention))
        .collect::<Vec<_>>();
    let mut materialization_warning_additions = Vec::new();
    let mut warning_additions = Vec::new();
    if warning_policy == SpliceWarningPolicy::Import {
        for warning in import_warnings(
            &callee.materialization_warnings,
            callee.body_span,
            current_callee_body_span,
        ) {
            if !state.materialization_warnings.contains(&warning)
                && !materialization_warning_additions.contains(&warning)
            {
                materialization_warning_additions.push(warning);
            }
        }
        for warning in import_warnings(&callee.warnings, callee.body_span, current_callee_body_span)
        {
            if !state.warnings.contains(&warning) && !warning_additions.contains(&warning) {
                warning_additions.push(warning);
            }
        }
    }
    let destructor_additions = callee
        .implicit_destructor_targets
        .iter()
        .filter(|target| !state.implicit_destructor_targets.contains(*target))
        .cloned()
        .collect::<Vec<_>>();
    let drop_glue_additions = callee
        .implicit_drop_glue_targets
        .iter()
        .filter(|target| !state.implicit_drop_glue_targets.contains(*target))
        .cloned()
        .collect::<Vec<_>>();
    let dependencies_complete = state.implicit_destructor_dependencies_complete
        && callee.implicit_destructor_dependencies_complete;

    let callee_value_base = state.cfg.value_count() as u32;
    let callee_block_base = state.cfg.block_count() as u32;
    // The in-place splice is the first mutation of `state`: every failure
    // before this point leaves the state reusable (the general driver skips
    // unimportable callees and continues), while a failure from here on
    // poisons the batch and its driver discards the whole state.
    let replacement = rue_cfg::splice_call_in_block_in_place(
        &mut state.cfg,
        call,
        call_block,
        &callee_cfg,
        type_pool,
        accessor_uses,
    )
    .map_err(SpliceCalleeFailure::Splice)?;

    state.domains.apply_splice_plan(domain_plan);
    for spelling in added_interner_strings {
        let symbol = added_symbols[&spelling];
        state.symbol_by_spelling.insert(spelling.clone(), symbol);
        state.pending_interner_strings.push(spelling);
    }
    for spelling in added_strings {
        let index = added_string_indices[&spelling];
        state.string_indices.insert(spelling.clone(), index);
        state.strings.push(spelling);
    }
    for atom in added_atoms {
        state
            .local_atom_positions
            .insert(atom.identity.clone(), state.local_atoms.len());
        state.local_atoms.push(atom);
    }
    for (source, machine) in mapping_additions {
        // A foreign machine symbol is defined outside the program and stays
        // out of the reverse map, which keys defined symbols only (RUE-2271).
        if !state.foreign_symbols.contains_key(&machine)
            && !callee.codegen.foreign_symbols.contains_key(&machine)
        {
            state
                .source_by_machine
                .insert(machine.clone(), source.clone());
        }
        state.symbol_mappings.insert(source, machine);
    }
    state.foreign_symbols.extend(foreign_additions);
    state
        .materialization_warnings
        .extend(materialization_warning_additions);
    state.warnings.extend(warning_additions);
    state
        .implicit_destructor_targets
        .extend(destructor_additions);
    state.implicit_drop_glue_targets.extend(drop_glue_additions);
    state.implicit_destructor_dependencies_complete = dependencies_complete;
    Ok(SpliceCalleeOutcome {
        callee_cfg,
        callee_value_base,
        callee_block_base,
        replacement,
    })
}

fn materialize_splice_interner(
    state: &CfgSpliceState,
    mut checkpoint: impl FnMut() -> Result<(), QueryAbort>,
) -> Result<Arc<lasso::ThreadedRodeo>, CfgInternerCopyFailure<QueryAbort>> {
    let interner = copy_interner_preserving_ordinals(&state.interner, || checkpoint())?;
    for (index, spelling) in state.pending_interner_strings.iter().enumerate() {
        if index % 64 == 0 {
            checkpoint().map_err(CfgInternerCopyFailure::Checkpoint)?;
        }
        let expected = lasso::Spur::try_from_usize(state.interner.len() + index).ok_or(
            CfgInternerCopyFailure::InvalidSourceOrdinal(state.interner.len() + index),
        )?;
        let actual = interner
            .try_get_or_intern(spelling)
            .map_err(|error| CfgInternerCopyFailure::Capacity(error.kind()))?;
        if actual != expected {
            return Err(CfgInternerCopyFailure::OrdinalMismatch { expected, actual });
        }
    }
    Ok(Arc::new(interner))
}

pub(crate) fn evaluate_optimized_cfg(
    context: &QueryContext,
    cfgs: &QueryFamily<CfgQueryKey, CfgValue>,
    key: &OptimizedCfgQueryKey,
) -> Result<QueryOutput<CfgValue>, QueryAbort> {
    let _attempts = context.retain_nested_attempts_for(&["compiler.cfg"]);
    let terminal = context.query_registered(cfgs, key.cfg.clone())?;
    let QueryOutcome::Success(value) = terminal.outcome() else {
        unreachable!("Cfg publishes typed values")
    };
    let CfgValue::Available(record) = value else {
        return Ok(QueryOutput::success(value.clone())
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
    };
    let _span = tracing::info_span!("cfg_optimization", phase = "cfg_and_optimization").entered();
    if key.accessor_dependencies.is_empty() {
        return Ok(optimize_cfg_without_accessors(context, key, record));
    }
    let accessor_terminals =
        context.query_registered_adaptive_batch_refs(cfgs, key.accessor_dependencies.iter())?;
    let mut accessor_cfgs = std::collections::BTreeMap::new();
    for (dependency, terminal) in key.accessor_dependencies.iter().zip(accessor_terminals) {
        let QueryOutcome::Success(value) = terminal.outcome() else {
            unreachable!("Cfg publishes typed values")
        };
        let dependency_body_span = semantic_input_body_span(&dependency.semantic_input);
        let CfgValue::Available(callee) = value else {
            let CfgValue::Failure {
                errors,
                body_span: old_span,
            } = value
            else {
                unreachable!("Cfg publishes typed values")
            };
            return Ok(QueryOutput::success(CfgValue::AccessorFailure {
                errors: import_errors(errors, *old_span, dependency_body_span),
                origin: CfgFailureOrigin {
                    accessor: dependency.function.clone(),
                    body_span: dependency_body_span,
                },
            })
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        };
        accessor_cfgs.insert(
            dependency.function.clone(),
            (callee.clone(), dependency_body_span),
        );
    }
    let mut state = match CfgSpliceState::new(record) {
        Ok(state) => state,
        Err(error) => {
            return Ok(QueryOutput::success(internal_failure(
                format!("accessor CFG splice merge failed: {error}"),
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        }
    };
    // One consumer index for the whole batch: each splice extends it over its
    // appended value range and substitutes only recorded consumers, so index
    // maintenance visits every value the caller ever holds exactly once
    // instead of rescanning the growing caller per splice (RUE-1314).
    let mut accessor_uses = rue_cfg::AccessorPlaceIndex::build(&state.cfg);
    let mut accessor_calls: std::collections::VecDeque<_> =
        attached_accessor_calls(&state.cfg, 0, 0).into();
    let mut splice_block_redirects = SpliceBlockRedirects::default();
    while let Some((call, call_block)) = accessor_calls.pop_front() {
        let call_block = splice_block_redirects.resolve(call_block);
        let rue_cfg::CfgInstData::AccessorCall { name, .. } = state.cfg.get_inst(call).data else {
            unreachable!()
        };
        let Some(source_name) = state.resolve_symbol(name) else {
            return Ok(QueryOutput::success(internal_failure(
                "accessor call symbol has no interned spelling",
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        };
        let Some(identity) = state.domains.callable_for_symbol(name) else {
            return Ok(QueryOutput::success(internal_failure(
                format!("accessor call '{source_name}' has no stable callable identity"),
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        };
        let Some((callee, callee_body_span)) = accessor_cfgs.get(&identity) else {
            return Ok(QueryOutput::success(internal_failure(
                format!("accessor CFG dependency is unavailable for '{source_name}'"),
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        };
        let splice = match splice_callee(
            &mut state,
            call,
            call_block,
            callee,
            *callee_body_span,
            &record.type_pool,
            SpliceWarningPolicy::Import,
            Some(&mut accessor_uses),
            || context.check_canceled(),
        ) {
            Ok(outcome) => outcome,
            Err(SpliceCalleeFailure::Canceled(abort)) => return Err(abort),
            Err(error) => {
                return Ok(QueryOutput::success(internal_failure(
                    accessor_splice_failure_message(error, &record.type_pool),
                    record.body_span,
                ))
                .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
            }
        };
        context.record_work(rue_query::WorkItem::new(
            "cfg.accessor-splice.imported-callee-verifier-dominator-computations",
            1,
        ));
        if splice.replacement.is_some() {
            // An accessor splice substitutes its yielded place itself and
            // never defers a call replacement; a deferred value here would
            // be silently dropped, so refuse the batch instead.
            return Ok(QueryOutput::success(internal_failure(
                "mandatory accessor splice deferred a call replacement",
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        }
        let introduced_calls = attached_accessor_calls(
            &splice.callee_cfg,
            splice.callee_value_base,
            splice.callee_block_base,
        );
        splice_block_redirects.record(call_block, &splice);
        accessor_calls.extend(introduced_calls);
        context.record_work(rue_query::WorkItem::new("cfg.accessor-splices", 1));
    }
    let interner = match materialize_splice_interner(&state, || context.check_canceled()) {
        Ok(interner) => interner,
        Err(CfgInternerCopyFailure::Checkpoint(abort)) => return Err(abort),
        Err(CfgInternerCopyFailure::Capacity(kind)) => {
            return Ok(QueryOutput::success(interner_copy_capacity_failure(
                kind,
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        }
        Err(error) => {
            return Ok(QueryOutput::success(internal_failure(
                format!("CFG interner isolation failed: {error}"),
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        }
    };
    context.record_work(rue_query::WorkItem::new(
        "cfg.accessor-interner-copy-symbols",
        record.interner.len() as u64,
    ));
    let interner_retained_charge = frozen_interner_retained_charge(&interner);
    // The whole accessor batch is proved here, once: `optimize` below still
    // demands a `ValidatedCfg`, so no graph reaches a consumer unverified.
    let current = match state.cfg.finish_after_optimization(&record.type_pool) {
        Ok(cfg) => cfg,
        Err(error) => {
            return Ok(QueryOutput::success(internal_failure(
                format!("mandatory accessor splice batch failed verification: {error}"),
                record.body_span,
            ))
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure));
        }
    };
    context.record_work(rue_query::WorkItem::new(
        "cfg.accessor-splice.preoptimization-verifier-dominator-computations",
        1,
    ));
    Ok(finish_cfg_optimization(
        context,
        key,
        current,
        &record.type_pool,
        record.body_span,
        move |cfg, code_growth_used, code_growth_blocks_used| CfgRecord {
            air: record.air.clone(),
            source_name: record.source_name.clone(),
            num_locals: record.num_locals,
            num_param_slots: record.num_param_slots,
            cfg,
            code_growth_used,
            code_growth_blocks_used,
            domains: state.domains,
            type_pool: record.type_pool.clone(),
            interner,
            interner_retained_charge,
            strings: state.strings.into(),
            local_atoms: state.local_atoms.into(),
            local_aggregate_type_aliases: record.local_aggregate_type_aliases,
            local_materialized_type_handles: record.local_materialized_type_handles,
            codegen: Arc::new(CfgCodegenDomain {
                defined_symbol: record.codegen.defined_symbol.clone(),
                symbol_mappings: Arc::new(state.symbol_mappings),
                foreign_symbols: Arc::new(state.foreign_symbols),
            }),
            materialization_warnings: state.materialization_warnings.into(),
            body_span: record.body_span,
            warnings: state.warnings.into(),
            implicit_destructor_targets: state
                .implicit_destructor_targets
                .into_iter()
                .collect::<Vec<_>>()
                .into(),
            implicit_drop_glue_targets: state
                .implicit_drop_glue_targets
                .into_iter()
                .collect::<Vec<_>>()
                .into(),
            implicit_destructor_dependencies_complete: state
                .implicit_destructor_dependencies_complete,
            durable_reuse_allowed: record.durable_reuse_allowed,
        },
    ))
}

/// Optimize an ordinary CFG without materializing mutable accessor-import
/// collections that cannot change when the dependency list is empty.
fn optimize_cfg_without_accessors(
    context: &QueryContext,
    key: &OptimizedCfgQueryKey,
    record: &Arc<CfgRecord>,
) -> QueryOutput<CfgValue> {
    assert!(
        key.accessor_dependencies.is_empty(),
        "ordinary CFG optimization cannot receive accessor dependencies"
    );
    finish_cfg_optimization(
        context,
        key,
        record.cfg.clone(),
        &record.type_pool,
        record.body_span,
        |cfg, code_growth_used, code_growth_blocks_used| CfgRecord {
            air: record.air.clone(),
            source_name: record.source_name.clone(),
            num_locals: record.num_locals,
            num_param_slots: record.num_param_slots,
            cfg,
            code_growth_used,
            code_growth_blocks_used,
            domains: record.domains.clone(),
            type_pool: record.type_pool.clone(),
            interner: record.interner.clone(),
            interner_retained_charge: record.interner_retained_charge,
            strings: record.strings.clone(),
            local_atoms: record.local_atoms.clone(),
            local_aggregate_type_aliases: record.local_aggregate_type_aliases,
            local_materialized_type_handles: record.local_materialized_type_handles,
            codegen: record.codegen.clone(),
            materialization_warnings: record.materialization_warnings.clone(),
            body_span: record.body_span,
            warnings: record.warnings.clone(),
            implicit_destructor_targets: record.implicit_destructor_targets.clone(),
            implicit_drop_glue_targets: record.implicit_drop_glue_targets.clone(),
            implicit_destructor_dependencies_complete: record
                .implicit_destructor_dependencies_complete,
            durable_reuse_allowed: record.durable_reuse_allowed,
        },
    )
}

/// Apply ADR-0049 Phase 2 to one optimized-CFG batch. The batch is the only
/// place where the complete reached set is available, so call discovery is
/// deliberately performed over the actual CFG instruction arenas here. This
/// keeps the semantic dependency graph out of the inlining decision and gives
/// callers a single deterministic whole-set result for both backends.
pub(crate) fn apply_general_inlining(
    context: &QueryContext,
    keys: &[OptimizedCfgQueryKey],
    values: &[CfgValue],
    roots: &[crate::FunctionInstanceKey],
) -> Result<
    (
        Vec<CfgValue>,
        std::collections::BTreeSet<crate::FunctionInstanceKey>,
        std::collections::BTreeSet<crate::FunctionInstanceKey>,
    ),
    QueryAbort,
> {
    if keys.first().is_none_or(|key| {
        key.opt_level == rue_cfg::OptLevel::O0 || key.opt_level == rue_cfg::OptLevel::O1
    }) {
        return Ok((
            values.to_vec(),
            std::collections::BTreeSet::new(),
            std::collections::BTreeSet::new(),
        ));
    }
    context.check_canceled()?;

    // Collecting sorts once and bulk-builds the tree; inserting one entry at a
    // time searched the growing tree for each, and every level of that search
    // is a recursive `FunctionInstanceKey` comparison. `BTreeMap`'s
    // `FromIterator` sorts stably and keeps the last of equal keys, so a
    // repeated function still resolves to the same record `insert` left.
    let Some(records) = keys
        .iter()
        .zip(values)
        .map(|(key, value)| match value {
            CfgValue::Available(record) => Some((key.cfg.function.clone(), record.clone())),
            _ => None,
        })
        .collect::<Option<std::collections::BTreeMap<_, _>>>()
    else {
        return Ok((
            values.to_vec(),
            std::collections::BTreeSet::new(),
            std::collections::BTreeSet::new(),
        ));
    };

    // Membership in the batch is asked once per call instruction across every
    // function, and again for every edge when the call graph is built.
    // `records` is a `BTreeMap` whose keys are recursive function identities,
    // so each probe walks a tree O(log n) times. A hash set answers the same
    // question once per probe; `records` keeps its ordered iteration, which
    // call-site selection depends on.
    let record_keys: ahash::AHashSet<crate::FunctionInstanceKey> =
        records.keys().cloned().collect();

    // Keep every edge, including duplicate edges. The multiplicity is useful
    // for deterministic call-site selection and makes the graph description
    // honest even though SCC detection only needs its distinct neighbors.
    // These three are only ever inserted into and looked up by key; nothing
    // iterates them, so their ordering is not observable and they do not need
    // to pay a recursive-identity comparison per probe. `records` and `graph`
    // stay ordered, because iteration order there does reach the output
    // through call-site selection and SCC detection.
    let mut edges: ahash::AHashMap<crate::FunctionInstanceKey, Vec<crate::FunctionInstanceKey>> =
        ahash::AHashMap::new();
    // Each site carries the block that held the call in the published record,
    // so the driver can track blocks split by earlier splices through a
    // redirect map instead of rescanning the whole grown caller per site.
    let mut callsites: ahash::AHashMap<
        crate::FunctionInstanceKey,
        Vec<(
            rue_cfg::CfgValue,
            crate::FunctionInstanceKey,
            rue_cfg::BlockId,
        )>,
    > = ahash::AHashMap::new();
    // O2's leaf rule (ADR-0049 §6) counts the calls a callee can return
    // past. A call in a block that cannot reach the callee's return sits
    // where control can only leave by aborting — a `@panic` arm staging its
    // failure site — and never executes on the inlined caller's returning
    // path, so it is not the call boundary the rule keeps O2 away from
    // (RUE-2088). Every call still contributes its edge to the call graph:
    // recursion is about what can be reached, not what can return.
    let mut has_returning_calls: ahash::AHashMap<crate::FunctionInstanceKey, bool> =
        ahash::AHashMap::new();
    for (function, record) in &records {
        let mut calls = Vec::new();
        // Every edge found in this iteration belongs to `function`, so the
        // callees accumulate locally and land in `edges` once. Going through
        // `edges.entry(function.clone())` per call instruction cost a
        // `BTreeMap` probe over a recursive identity plus a deep key clone,
        // for each of them.
        let mut function_edges: Vec<crate::FunctionInstanceKey> = Vec::new();
        let mut any_returning_call = false;
        let returning_blocks = record.cfg.returning_blocks();
        for block in record.cfg.blocks() {
            let block_returns = returning_blocks[block.id.as_u32() as usize];
            for &value in &block.insts {
                // A callback bound by `fn_addr` is an edge to its target (the
                // body is reached through the indirect call) but never a
                // direct call site; an indirect call is a call to an unknown
                // target, so it counts as a returning call and nothing else.
                let (name, is_call_site) = match record.cfg.get_inst(value).data {
                    rue_cfg::CfgInstData::Call { runtime, name, .. } => {
                        any_returning_call |= block_returns;
                        if runtime.is_some() {
                            continue;
                        }
                        (name, true)
                    }
                    rue_cfg::CfgInstData::FnAddr { name } => (name, false),
                    rue_cfg::CfgInstData::CallIndirect { .. } => {
                        any_returning_call |= block_returns;
                        continue;
                    }
                    _ => continue,
                };
                let Some(callee) = record.domains.callable_for_symbol(name) else {
                    continue;
                };
                function_edges.push(callee.clone());
                if is_call_site && record_keys.contains(&callee) {
                    calls.push((value, callee, block.id));
                }
            }
        }
        if !function_edges.is_empty() {
            edges.insert(function.clone(), function_edges);
        }
        has_returning_calls.insert(function.clone(), any_returning_call);
        callsites.insert(function.clone(), calls);
    }

    // `records` is ordered and its keys are distinct, so this collect hands
    // `BTreeMap` an already-sorted sequence and bulk-builds the tree. Inserting
    // one node at a time instead searched the growing tree for every entry,
    // paying a recursive `FunctionInstanceKey` comparison at each level.
    let graph = records
        .keys()
        .map(|function| {
            (
                function.clone(),
                edges
                    .get(function)
                    .into_iter()
                    .flatten()
                    .filter(|callee| record_keys.contains(*callee))
                    .cloned()
                    .collect::<Vec<_>>(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let recursive = recursive_scc_nodes(&graph);
    let batch_opt_level = keys
        .first()
        .map(|key| key.opt_level)
        .unwrap_or(rue_cfg::OptLevel::O0);
    // Membership and by-key lookup only; `records` keeps its ordered iteration
    // above, and `recursive` its ordered construction. Both are probed once per
    // call site below, where a `BTree` probe means walking a recursive identity.
    let recursive_set: ahash::AHashSet<&crate::FunctionInstanceKey> = recursive.iter().collect();
    let record_lookup: ahash::AHashMap<&crate::FunctionInstanceKey, _> = records.iter().collect();
    // `eligible` is asked once per call site, and used to end in a linear scan
    // of every key in the batch comparing recursive function identities. On
    // Lattice that is 1,280 keys per question, and it made this pass the
    // largest source of `FunctionInstanceKey` equality in the whole compile.
    // The first match wins here exactly as `Iterator::find` did.
    let mut key_by_function: ahash::AHashMap<&crate::FunctionInstanceKey, &OptimizedCfgQueryKey> =
        ahash::AHashMap::with_capacity(keys.len());
    for key in keys.iter() {
        key_by_function.entry(&key.cfg.function).or_insert(key);
    }
    let eligible = |function: &crate::FunctionInstanceKey| {
        let Some(record) = record_lookup.get(function).copied() else {
            return false;
        };
        if recursive_set.contains(function) || !is_true_free_function(function) {
            return false;
        }
        let size_eligible = match batch_opt_level {
            rue_cfg::OptLevel::O2 => {
                !has_returning_calls.get(function).copied().unwrap_or(true)
                    && phase2_size_eligible(record.cfg.charged_value_count())
            }
            rue_cfg::OptLevel::O3 => phase3_size_eligible(record.cfg.charged_value_count()),
            rue_cfg::OptLevel::O0 | rue_cfg::OptLevel::O1 => false,
        };
        if !size_eligible {
            return false;
        }
        matches!(
            &key_by_function
                .get(function)
                .map(|key| &key.cfg.semantic_input),
            Some(CfgSemanticInput::Body { input, .. }) if !canonical_body(&input.canonical).is_accessor
        )
    };

    let mut output = values.to_vec();
    let mut changed = std::collections::BTreeSet::new();
    for (index, key) in keys.iter().enumerate() {
        context.check_canceled()?;
        let function = &key.cfg.function;
        let Some(sites) = callsites.get(function) else {
            continue;
        };
        // The caller's own record is the same for every site in this
        // iteration, so it is resolved once rather than per site.
        let caller_record = record_lookup.get(function).copied();
        let selected = sites
            .iter()
            .filter(|(call, callee, _)| {
                eligible(callee)
                    && record_lookup.get(callee).copied().is_some_and(|callee| {
                        caller_record.is_some_and(|caller| {
                            zero_width_arguments_reach_their_keys(caller, *call, callee)
                        })
                    })
            })
            .cloned()
            .collect::<Vec<_>>();
        if selected.is_empty() {
            continue;
        }
        let CfgValue::Available(record) = &output[index] else {
            continue;
        };
        let mut state = match CfgSpliceState::new(record) {
            Ok(state) => state,
            Err(error) => {
                output[index] = internal_failure(
                    format!("general inline splice merge failed: {error}"),
                    record.body_span,
                );
                continue;
            }
        };
        // Splices run against a plain `Cfg` and the batch is verified once,
        // below. `ValidatedCfg` can only be minted by verifying, so threading
        // it through this loop re-proved the whole caller after every splice,
        // over a caller each splice had just made bigger: 2,112 verifications
        // for 760 spliced functions, 150,324,778 instructions on a fresh
        // Lattice compile. Nothing read those proofs -- `optimize_with_budget` below
        // demands a `ValidatedCfg` and mints its own, so the graph that
        // reaches a consumer is verified exactly as strictly as before.
        let mut growth_budget = (key.opt_level == rue_cfg::OptLevel::O3).then(|| {
            rue_cfg::opt::CodeGrowthBudget::with_used(
                record.code_growth_used,
                record.code_growth_blocks_used,
            )
        });
        let mut spliced = false;
        let mut failed = None;
        let mut importability_cache = ahash::AHashMap::<
            crate::FunctionInstanceKey,
            Result<(), crate::durable_cfg::CfgDomainFailure>,
        >::new();
        // Selected sites run in instruction order per block, so a splice's
        // block split moves every later same-block site into its continuation:
        // the redirect map resolves each site's current block without
        // rescanning the grown caller (RUE-1314).
        let mut splice_block_redirects = SpliceBlockRedirects::default();
        // Each splice defers its call-result replacement; the batch applies
        // them in ONE use-rewrite sweep before verification.
        let mut deferred_replacements =
            ahash::AHashMap::<rue_cfg::CfgValue, rue_cfg::CfgValue>::new();
        for (call, callee_function, original_block) in selected {
            context.check_canceled()?;
            let Some(callee) = record_lookup.get(&callee_function).copied() else {
                continue;
            };
            let growth =
                rue_cfg::splice_call_growth(&state.cfg, call, &callee.cfg, &record.type_pool);
            let growth = match growth {
                Ok(growth) => growth,
                Err(
                    rue_cfg::CfgInlineError::ByRefArgumentStorageEnded { .. }
                    | rue_cfg::CfgInlineError::ByRefArgumentCallCycle { .. },
                ) => {
                    // The call's SSA argument remains valid after its source
                    // temporary dies, but redirecting an inlined by-reference
                    // parameter back to that dead local would be invalid. Keep
                    // the original call; general inlining is optional.
                    continue;
                }
                Err(rue_cfg::CfgInlineError::ArityMismatch { .. }) => {
                    // The arguments do not map onto the callee's parameters
                    // and keys. General inlining is optional, so the call is
                    // kept rather than failing the batch.
                    continue;
                }
                Err(rue_cfg::CfgInlineError::ByRefArgumentViewAccess { .. }) => {
                    // The callee writes or projects through an `inout str`
                    // view of a `Str(N)` argument place, which has no CFG
                    // form over that storage. Keep the call.
                    continue;
                }
                Err(error) => {
                    failed = Some(format!("general inline growth preflight failed: {error}"));
                    break;
                }
            };
            let growth_charge = rue_cfg::opt::CodeGrowthBudget::charge_for_growth(growth);
            context.record_work(rue_query::WorkItem::new(
                "cfg.general-inline-growth-preflights",
                1,
            ));
            if growth_budget
                .as_ref()
                .is_some_and(|budget| !budget.can_charge(growth_charge))
            {
                context.record_work(rue_query::WorkItem::new(
                    "cfg.general-inline-budget-refusals",
                    1,
                ));
                continue;
            }
            let importability = if let Some(result) = importability_cache.get(&callee_function) {
                result.clone()
            } else {
                context.record_work(rue_query::WorkItem::new(
                    "cfg.general-inline-importability-checks",
                    1,
                ));
                let result = state.domains.check_importable(&callee.domains);
                importability_cache.insert(callee_function.clone(), result.clone());
                result
            };
            if let Err(error) = importability {
                if matches!(
                    error,
                    crate::durable_cfg::CfgDomainFailure::MissingStableType(_)
                ) {
                    context.record_work(rue_query::WorkItem::new(
                        "cfg.general-inline-importability-refusals",
                        1,
                    ));
                    continue;
                }
                failed = Some(format!(
                    "general inline importability check failed: {error:?}"
                ));
                break;
            }
            // The splice itself validates that `call` is attached to this
            // block, so a stale redirect still fails closed with a
            // per-site CallSiteNotFound rather than splicing elsewhere.
            let call_block = splice_block_redirects.resolve(original_block);
            context.record_work(rue_query::WorkItem::new(
                "cfg.general-inline-interner-stages",
                1,
            ));
            context.record_work(rue_query::WorkItem::new(
                "cfg.general-inline-import-attempts",
                1,
            ));
            let Some(callee_key) = key_by_function.get(&callee_function).copied() else {
                failed = Some("general inline callee query key is unavailable".to_owned());
                break;
            };
            let current_callee_body_span = semantic_input_body_span(&callee_key.cfg.semantic_input);
            match splice_callee(
                &mut state,
                call,
                call_block,
                callee,
                current_callee_body_span,
                &record.type_pool,
                SpliceWarningPolicy::Ignore,
                None,
                || context.check_canceled(),
            ) {
                Ok(outcome) => {
                    splice_block_redirects.record(call_block, &outcome);
                    if let Some(replacement) = outcome.replacement {
                        deferred_replacements.insert(call, replacement);
                    }
                }
                Err(SpliceCalleeFailure::Canceled(abort)) => return Err(abort),
                Err(SpliceCalleeFailure::Domain(
                    crate::durable_cfg::CfgDomainFailure::MissingStableType(_),
                )) => {
                    // A body-local type domain that is not present in the
                    // caller cannot be imported without widening the caller's
                    // immutable type pool. It is outside the conservative
                    // inlining domain.
                    continue;
                }
                Err(error) => {
                    failed = Some(general_splice_failure_message(error, &record.type_pool));
                    break;
                }
            }
            context.record_work(rue_query::WorkItem::new(
                "cfg.general-inline.imported-callee-verifier-dominator-computations",
                1,
            ));
            if let Some(budget) = growth_budget.as_mut() {
                assert!(
                    budget.can_charge(growth_charge),
                    "general inline growth preflight must precede the splice"
                );
                if !budget.try_charge(growth_charge) {
                    failed = Some("general inline growth budget changed during splice".to_owned());
                    break;
                }
            }
            spliced = true;
            if growth_budget.is_some() {
                context.record_work(rue_query::WorkItem::new(
                    "cfg.general-inline-code-growth",
                    growth_charge.values,
                ));
                context.record_work(rue_query::WorkItem::new(
                    "cfg.general-inline-code-growth-blocks",
                    growth_charge.blocks,
                ));
            }
            context.record_work(rue_query::WorkItem::new("cfg.general-inline-splices", 1));
        }
        if let Some(error) = failed {
            output[index] = internal_failure(error, record.body_span);
            continue;
        }
        if !spliced {
            continue;
        }
        // Every splice left its replaced call as a detached husk; route all
        // its uses to the recorded replacement in one sweep for the whole
        // batch, instead of one whole-graph rewrite per splice.
        if !deferred_replacements.is_empty()
            && let Err(error) = state.cfg.rewrite_value_uses_in_place(|value| {
                deferred_replacements.get(&value).copied().unwrap_or(value)
            })
        {
            output[index] = internal_failure(
                format!("general inline use rewrite failed: {error:?}"),
                record.body_span,
            );
            continue;
        }
        let interner = match materialize_splice_interner(&state, || context.check_canceled()) {
            Ok(interner) => interner,
            Err(CfgInternerCopyFailure::Checkpoint(abort)) => return Err(abort),
            Err(error) => {
                output[index] = internal_failure(
                    format!("general inlining interner isolation failed: {error}"),
                    record.body_span,
                );
                continue;
            }
        };
        // The whole batch is proved here, once.
        let current = match state.cfg.finish_after_optimization(&record.type_pool) {
            Ok(cfg) => cfg,
            Err(error) => {
                output[index] = internal_failure(
                    format!("general inline batch failed verification: {error}"),
                    record.body_span,
                );
                continue;
            }
        };
        context.record_work(rue_query::WorkItem::new(
            "cfg.general-inline.pre-reoptimization-verifier-dominator-computations",
            1,
        ));
        let budget = growth_budget.unwrap_or_else(rue_cfg::opt::CodeGrowthBudget::o3);
        context.record_work(rue_query::WorkItem::new("cfg.reoptimize.attempts", 1));
        let (current, stats, budget) = match rue_cfg::opt::optimize_with_budget(
            current,
            key.opt_level,
            &record.type_pool,
            budget,
        ) {
            Ok(result) => result,
            Err(error) => {
                // Classified like the O3 path's optimization failure: an
                // implementation limit stays E1401, and everything else is an
                // internal error rendered with its Display text.
                output[index] = CfgValue::Failure {
                    errors: crate::CompileError::new(
                        error.error_kind("general inline reoptimization failed"),
                        record.body_span,
                    )
                    .into(),
                    body_span: record.body_span,
                };
                continue;
            }
        };
        record_optimization_stats(context, "cfg.reoptimize", stats);
        context.record_work(rue_query::WorkItem::new("cfg.reoptimize.completions", 1));
        let interner_retained_charge = frozen_interner_retained_charge(&interner);
        output[index] = CfgValue::Available(Arc::new(CfgRecord {
            air: record.air.clone(),
            source_name: record.source_name.clone(),
            num_locals: record.num_locals,
            num_param_slots: record.num_param_slots,
            cfg: current,
            code_growth_used: budget.used(),
            code_growth_blocks_used: budget.used_blocks(),
            domains: state.domains,
            type_pool: record.type_pool.clone(),
            interner,
            interner_retained_charge,
            strings: state.strings.into(),
            local_atoms: state.local_atoms.into(),
            local_aggregate_type_aliases: record.local_aggregate_type_aliases,
            local_materialized_type_handles: record.local_materialized_type_handles,
            codegen: Arc::new(CfgCodegenDomain {
                defined_symbol: record.codegen.defined_symbol.clone(),
                symbol_mappings: Arc::new(state.symbol_mappings),
                foreign_symbols: Arc::new(state.foreign_symbols),
            }),
            materialization_warnings: state.materialization_warnings.into(),
            body_span: record.body_span,
            warnings: state.warnings.into(),
            implicit_destructor_targets: state
                .implicit_destructor_targets
                .into_iter()
                .collect::<Vec<_>>()
                .into(),
            implicit_drop_glue_targets: state
                .implicit_drop_glue_targets
                .into_iter()
                .collect::<Vec<_>>()
                .into(),
            implicit_destructor_dependencies_complete: state
                .implicit_destructor_dependencies_complete,
            durable_reuse_allowed: false,
        }));
        changed.insert(function.clone());
    }
    // Phase 5 consumes the post-inline CFGs produced above.  This is kept in
    // the same batch so the call-site graph and the reachability result share
    // one canonical domain projection and one deterministic function set.
    let mut final_records = std::collections::BTreeMap::new();
    for (key, value) in keys.iter().zip(output.iter()) {
        if let CfgValue::Available(record) = value {
            final_records.insert(key.cfg.function.clone(), record.clone());
        }
    }
    let final_keys: ahash::AHashSet<_> = final_records.keys().cloned().collect();
    let mut graph = std::collections::BTreeMap::<
        crate::FunctionInstanceKey,
        Vec<crate::FunctionInstanceKey>,
    >::new();
    let key_by_function = keys
        .iter()
        .map(|key| (key.cfg.function.clone(), key))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut dependency_complete = true;
    context.record_work(rue_query::WorkItem::new(
        "cfg.general-reachability.functions",
        final_records.len() as u64,
    ));
    for (function, record) in &final_records {
        context.check_canceled()?;
        if !record.implicit_destructor_dependencies_complete {
            dependency_complete = false;
        }
        let mut dependencies = Vec::new();
        for block in record.cfg.blocks() {
            for &value in &block.insts {
                // A callback target reached through `fn_addr` is a dependency
                // exactly as a direct callee is (ADR-0096).
                let name = match record.cfg.get_inst(value).data {
                    rue_cfg::CfgInstData::Call { runtime, name, .. } => {
                        if runtime.is_some() {
                            continue;
                        }
                        name
                    }
                    rue_cfg::CfgInstData::FnAddr { name } => name,
                    _ => continue,
                };
                let edge = match record.domains.callable_for_symbol(name) {
                    Some(callee) => {
                        let in_batch = final_keys.contains(&callee);
                        let foreign = record
                            .codegen
                            .is_foreign_source_symbol(record.interner.resolve(&name));
                        classify_reachability_edge(Some(callee), in_batch, foreign, false)
                    }
                    None => classify_reachability_edge(
                        None,
                        false,
                        false,
                        record.domains.is_known_non_callable_symbol(name),
                    ),
                };
                match edge {
                    ReachabilityEdge::Internal(callee) => dependencies.push(callee),
                    ReachabilityEdge::External => {}
                    ReachabilityEdge::Incomplete => {
                        // An opaque call or a resolved native Rue callable
                        // missing from this batch makes dependency discovery
                        // incomplete. Keep every unit rather than treating
                        // that edge as dead.
                        dependency_complete = false;
                    }
                }
            }
        }
        for owner in record.implicit_destructor_targets.iter() {
            let drop_glue = crate::FunctionInstanceKey::DropGlue(Node::new(owner.clone()));
            if final_keys.contains(&drop_glue) {
                dependencies.push(drop_glue);
            } else {
                // A named-destructor edge without its synthesized glue is an
                // incomplete dependency projection. Keep the whole batch so
                // an unavailable edge can never turn into removed code.
                dependency_complete = false;
            }
        }
        for owner in record.implicit_drop_glue_targets.iter() {
            let drop_glue = crate::FunctionInstanceKey::DropGlue(Node::new(owner.clone()));
            if final_keys.contains(&drop_glue) {
                dependencies.push(drop_glue);
            } else {
                dependency_complete = false;
            }
        }
        // Drop glue lowers destructor and nested-glue calls through `Drop`
        // instructions, not ordinary CFG `Call` instructions. Preserve those
        // implicit edges from the same typed drop-glue facts used to build the
        // unit, so eliminating an uncalled-looking destructor cannot break a
        // retained cleanup path.
        if let Some(CfgSemanticInput::DropGlue { facts, .. }) = key_by_function
            .get(function)
            .map(|key| &key.cfg.semantic_input)
        {
            if let Some(destructor) = &facts.destructor {
                if final_keys.contains(destructor) {
                    dependencies.push(destructor.clone());
                } else {
                    dependency_complete = false;
                }
            }
            for owner in facts.nested.iter() {
                let nested = crate::FunctionInstanceKey::DropGlue(Node::new(owner.clone()));
                if final_keys.contains(&nested) {
                    dependencies.push(nested);
                } else {
                    dependency_complete = false;
                }
            }
        }
        dependencies.sort();
        dependencies.dedup();
        graph.insert(function.clone(), dependencies);
    }

    let removed =
        whole_program_unreachable_checked(&graph, roots, &final_keys, dependency_complete, || {
            context.check_canceled()
        })?
        .unwrap_or_default();
    Ok((output, changed, removed))
}

#[derive(Debug, PartialEq, Eq)]
enum ReachabilityEdge<K> {
    Internal(K),
    External,
    Incomplete,
}

/// Classify one scanned call edge before it enters the rooted graph. A
/// resolved target-C callable is external by ABI contract; a resolved native
/// callable absent from the batch is an incomplete projection and must fail
/// closed.
fn classify_reachability_edge<K>(
    callee: Option<K>,
    in_batch: bool,
    foreign: bool,
    known_non_callable: bool,
) -> ReachabilityEdge<K> {
    match callee {
        Some(callee) if in_batch => ReachabilityEdge::Internal(callee),
        Some(_) if foreign => ReachabilityEdge::External,
        Some(_) => ReachabilityEdge::Incomplete,
        None if known_non_callable => ReachabilityEdge::External,
        None => ReachabilityEdge::Incomplete,
    }
}

/// Compute the complement of the canonical rooted closure.  `None` means the
/// graph is incomplete and callers must keep every unit; this explicit result
/// prevents a missing edge from being mistaken for an unreachable function.
#[cfg(test)]
fn whole_program_unreachable<K: Clone + Ord + std::hash::Hash + Eq>(
    graph: &std::collections::BTreeMap<K, Vec<K>>,
    roots: &[K],
    all_functions: &ahash::AHashSet<K>,
    dependency_complete: bool,
) -> Option<std::collections::BTreeSet<K>> {
    match whole_program_unreachable_checked(
        graph,
        roots,
        all_functions,
        dependency_complete,
        || Ok(()),
    ) {
        Ok(result) => result,
        Err(_) => None,
    }
}

fn whole_program_unreachable_checked<
    K: Clone + Ord + std::hash::Hash + Eq,
    F: FnMut() -> Result<(), QueryAbort>,
>(
    graph: &std::collections::BTreeMap<K, Vec<K>>,
    roots: &[K],
    all_functions: &ahash::AHashSet<K>,
    dependency_complete: bool,
    mut checkpoint: F,
) -> Result<Option<std::collections::BTreeSet<K>>, QueryAbort> {
    if !dependency_complete || roots.iter().any(|root| !all_functions.contains(root)) {
        return Ok(None);
    }
    let mut reachable = std::collections::BTreeSet::new();
    let mut pending = roots.to_vec();
    pending.sort();
    pending.dedup();
    while let Some(function) = pending.pop() {
        checkpoint()?;
        if !reachable.insert(function.clone()) {
            continue;
        }
        if let Some(dependencies) = graph.get(&function) {
            pending.extend(dependencies.iter().cloned());
        }
    }
    Ok(Some(
        all_functions
            .iter()
            .filter(|function| !reachable.contains(*function))
            .cloned()
            .collect(),
    ))
}

// Both caps are compared with `Cfg::charged_value_count`, which leaves out the
// `MoveOut` markers: they lower to nothing and must not change eligibility.
const PHASE2_VALUE_CAP: usize = 32;
/// O3 admits larger bodies after measuring the checked-in standalone examples:
/// their O0 CFG bodies range from 23 to 75 values. A 96-value cap covers that
/// observed set while leaving room below the long-tail helpers.
const PHASE3_VALUE_CAP: usize = 96;

fn phase2_size_eligible(value_count: usize) -> bool {
    value_count <= PHASE2_VALUE_CAP
}

fn phase3_size_eligible(value_count: usize) -> bool {
    value_count <= PHASE3_VALUE_CAP
}

fn is_true_free_function(function: &crate::FunctionInstanceKey) -> bool {
    crate::semantic_identity::function_base_definition(function)
        .is_some_and(|definition| definition.kind() == crate::StableDefinitionKind::Function)
}

/// Return every node in a cyclic strongly-connected component. Duplicate
/// edges are accepted because call-site multiplicity is a separate property;
/// SCC membership only depends on reachability.
fn recursive_scc_nodes<K: Clone + Ord>(
    graph: &std::collections::BTreeMap<K, Vec<K>>,
) -> std::collections::BTreeSet<K> {
    let mut reverse = graph
        .keys()
        .cloned()
        .map(|node| (node, Vec::new()))
        .collect::<std::collections::BTreeMap<_, _>>();
    for (caller, callees) in graph {
        for callee in callees {
            reverse
                .get_mut(callee)
                .expect("graph nodes are complete")
                .push(caller.clone());
        }
    }
    let mut visited = std::collections::BTreeSet::new();
    let mut order = Vec::with_capacity(graph.len());
    for start in graph.keys() {
        if !visited.insert(start.clone()) {
            continue;
        }
        // A frame retains the next edge index, so siblings are not marked
        // visited until their predecessor has been fully explored.
        let mut stack = vec![(start.clone(), 0usize)];
        while let Some((node, next_index)) = stack.last_mut() {
            let next = graph.get(node).and_then(|edges| edges.get(*next_index));
            let Some(next) = next else {
                let (node, _) = stack.pop().expect("DFS frame exists");
                order.push(node);
                continue;
            };
            *next_index += 1;
            if visited.insert(next.clone()) {
                stack.push((next.clone(), 0));
            }
        }
    }
    visited.clear();
    let mut recursive = std::collections::BTreeSet::new();
    for start in order.into_iter().rev() {
        if !visited.insert(start.clone()) {
            continue;
        }
        let mut component = Vec::new();
        let mut stack = vec![start.clone()];
        while let Some(node) = stack.pop() {
            component.push(node.clone());
            for next in reverse.get(&node).into_iter().flatten().rev() {
                if visited.insert(next.clone()) {
                    stack.push(next.clone());
                }
            }
        }
        let cyclic = component.len() > 1
            || graph
                .get(&start)
                .is_some_and(|callees| callees.iter().any(|callee| callee == &start));
        if cyclic {
            recursive.extend(component);
        }
    }
    recursive
}

fn finish_cfg_optimization(
    context: &QueryContext,
    key: &OptimizedCfgQueryKey,
    cfg: rue_cfg::ValidatedCfg,
    type_pool: &rue_air::FrozenTypeInternPool,
    body_span: Span,
    build_record: impl FnOnce(rue_cfg::ValidatedCfg, u64, u64) -> CfgRecord,
) -> QueryOutput<CfgValue> {
    context.record_work(rue_query::WorkItem::new("cfg.optimize.attempts", 1));
    context.record_work(rue_query::WorkItem::new(
        "cfg.optimize.nonzero-level",
        u64::from(key.opt_level != rue_cfg::OptLevel::O0),
    ));
    match rue_cfg::opt::optimize_with_budget(
        cfg,
        key.opt_level,
        type_pool,
        rue_cfg::opt::CodeGrowthBudget::o3(),
    ) {
        Ok((cfg, stats, budget)) => {
            context.record_work(rue_query::WorkItem::new("cfg.optimize.successes", 1));
            record_optimization_stats(context, "cfg.optimize", stats);
            QueryOutput::success(CfgValue::Available(Arc::new(build_record(
                cfg,
                budget.used(),
                budget.used_blocks(),
            ))))
        }
        Err(error) => {
            context.record_work(rue_query::WorkItem::new("cfg.optimize.failures", 1));
            QueryOutput::success(CfgValue::Failure {
                errors: crate::CompileErrors::from(crate::CompileError::without_span(
                    error.error_kind("CFG optimization failed"),
                )),
                body_span,
            })
            .with_terminal_kind(rue_query::QueryTerminalKind::Failure)
        }
    }
}

fn record_optimization_stats(
    context: &QueryContext,
    prefix: &str,
    stats: rue_cfg::opt::OptimizationStats,
) {
    macro_rules! record {
        ($name:literal, $field:ident) => {
            context.record_work(rue_query::WorkItem::new(
                format!("{prefix}.{}", $name),
                stats.$field,
            ));
        };
    }

    record!("constopt.fold-attempts", constopt_fold_attempts);
    record!("constopt.folded", constopt_folded);
    record!("constopt.loads-rewritten", constopt_loads_rewritten);
    record!("constopt.params-resolved", constopt_params_resolved);
    record!("constopt.aliases-recorded", constopt_aliases_recorded);
    record!("constopt.edges-pruned", constopt_edges_pruned);
    record!("constopt.blocks-proven-dead", constopt_blocks_proven_dead);
    record!("constopt.reachability-walks", constopt_reachability_walks);
    record!("cleanup.rounds", cleanup_rounds);
    record!("cleanup.rounds-max", cleanup_rounds_max);
    record!("cleanup.bound-exhaustions", cleanup_bound_exhaustions);
    record!("peephole.divmods-reduced", peephole_divmods_reduced);
    record!("peephole.identities-rewired", peephole_identities_rewired);
    record!("simplify.blocks-scanned", simplify_blocks_scanned);
    record!("simplify.branches-folded", simplify_branches_folded);
    record!("simplify.switches-folded", simplify_switches_folded);
    record!("simplify.edges-threaded", simplify_edges_threaded);
    record!("simplify.forwarders-resolved", simplify_forwarders_resolved);
    record!("simplify.blocks-merged", simplify_blocks_merged);
    record!("dce.instructions-removed", dce_instructions_removed);
    record!("dce.blocks-removed", dce_blocks_removed);
    record!("forward.insts-scanned", forward_insts_scanned);
    record!("forward.loads-single-write", forward_loads_single_write);
    record!("forward.loads-block-local", forward_loads_block_local);
    record!(
        "forward.rule1-dominance-pairs-checked",
        forward_rule1_dominance_pairs_checked
    );
    record!(
        "forward.dominator-computations",
        forward_dominator_computations
    );
    record!("cse.insts-scanned", cse_insts_scanned);
    record!("cse.duplicates-replaced", cse_duplicates_replaced);
    record!("cse.max-table-entries", cse_max_table_entries);
    record!("cse.dominator-computations", cse_dominator_computations);
    record!(
        "preheader-normalization.forest-computations",
        preheader_normalization_forest_computations
    );
    record!(
        "preheader-normalization.loops-examined",
        preheader_normalization_loops_examined
    );
    record!(
        "preheader-normalization.preheaders-materialized",
        preheader_normalization_preheaders_materialized
    );
    record!(
        "preheader-normalization.verifier-dominator-computations",
        preheader_normalization_verifier_dominator_computations
    );
    record!("licm.forest-computations", licm_forest_computations);
    record!("licm.def-block-scans", licm_def_block_scans);
    record!("licm.loops-analyzed", licm_loops_analyzed);
    record!("licm.instructions-examined", licm_instructions_examined);
    record!(
        "licm.slot-fact-instructions-scanned",
        licm_slot_fact_instructions_scanned
    );
    record!(
        "licm.slot-fact-entries-initialized",
        licm_slot_fact_entries_initialized
    );
    record!(
        "licm.slot-fact-workspace-growths",
        licm_slot_fact_workspace_growths
    );
    record!("licm.use-index-users-visited", licm_use_index_users_visited);
    record!("licm.use-index-edges-visited", licm_use_index_edges_visited);
    record!(
        "licm.use-index-domain-entries-initialized",
        licm_use_index_domain_entries_initialized
    );
    record!("licm.candidate-dependencies", licm_candidate_dependencies);
    record!("licm.worklist-pops", licm_worklist_pops);
    record!("licm.invariants-hoisted", licm_invariants_hoisted);
    record!("licm.hoist-workspace-growths", licm_hoist_workspace_growths);
    record!("unroll.forest-computations", unroll_forest_computations);
    record!("loops-analyzed", loops_analyzed);
    record!("loops-unrolled", loops_unrolled);
    record!("budget-refusals", budget_refusals);
    record!("unroll.shape-refusals", unroll_shape_refusals);
    record!("unroll.blocks-cloned", unroll_blocks_cloned);
    record!("unroll.values-cloned", unroll_values_cloned);
    record!("unroll.instructions-cloned", unroll_instructions_cloned);
    record!(
        "publication-verifier-dominator-computations",
        publication_verifier_dominator_computations
    );
    record!("code-growth-used", code_growth_used);
    record!("code-growth-blocks-used", code_growth_blocks_used);
}

fn attached_accessor_calls(
    cfg: &rue_cfg::Cfg,
    value_base: u32,
    block_base: u32,
) -> Vec<(rue_cfg::CfgValue, rue_cfg::BlockId)> {
    cfg.blocks()
        .iter()
        .flat_map(|block| {
            block
                .insts
                .iter()
                .copied()
                .filter(|&value| {
                    matches!(
                        cfg.get_inst(value).data,
                        rue_cfg::CfgInstData::AccessorCall { .. }
                    )
                })
                .map(|value| {
                    (
                        rue_cfg::CfgValue::from_raw(value_base + value.as_u32()),
                        rue_cfg::BlockId::from_raw(block_base + block.id.as_u32()),
                    )
                })
        })
        .collect()
}

/// Where a call site's block went as earlier splices split it.
///
/// A splice splits the block holding its call: the instructions after the
/// call move into a continuation block. Every call site a batch driver still
/// has to splice names the block it occupied in the published record, which
/// an earlier splice into that same block has since made stale. Both batch
/// drivers face exactly that, so the bookkeeping lives here once instead of
/// each driver rediscovering a site's current block by scanning the grown
/// caller's blocks for the one whose instruction list contains the call.
#[derive(Default)]
struct SpliceBlockRedirects {
    forward: AHashMap<rue_cfg::BlockId, rue_cfg::BlockId>,
}

impl SpliceBlockRedirects {
    /// The block that holds `original`'s remaining sites now.
    ///
    /// Splitting a continuation again chains redirects, so the walk follows
    /// the chain to its end and then compresses the path: each original block
    /// is walked in full at most once however many times it is split.
    fn resolve(&mut self, original: rue_cfg::BlockId) -> rue_cfg::BlockId {
        let mut current = original;
        while let Some(next) = self.forward.get(&current).copied() {
            current = next;
        }
        if current != original {
            self.forward.insert(original, current);
        }
        current
    }

    /// Note the split `splice` just made in `call_block`.
    fn record(&mut self, call_block: rue_cfg::BlockId, splice: &SpliceCalleeOutcome) {
        self.forward.insert(call_block, splice.continuation_block());
    }
}

#[cfg(test)]
mod accessor_graph_tests {
    use super::*;

    #[test]
    fn accessor_interner_copy_preserves_ordinals_without_mutating_the_source() {
        let source = lasso::ThreadedRodeo::new();
        let caller = source.get_or_intern("caller");
        let shared = source.get_or_intern("shared");
        let published_charge = frozen_interner_retained_charge(&source);

        let copy =
            copy_interner_preserving_ordinals(&source, || Ok::<_, std::convert::Infallible>(()))
                .unwrap();
        assert_eq!(copy.get("caller"), Some(caller));
        assert_eq!(copy.get("shared"), Some(shared));
        assert_eq!(copy.len(), source.len());
        for ordinal in 0..source.len() {
            let symbol = lasso::Spur::try_from_usize(ordinal).unwrap();
            assert_eq!(copy.resolve(&symbol), source.resolve(&symbol));
        }

        copy.get_or_intern("callee-only");
        assert_eq!(source.len(), 2);
        assert!(source.get("callee-only").is_none());
        assert_eq!(frozen_interner_retained_charge(&source), published_charge);
        assert!(frozen_interner_retained_charge(&copy) > published_charge);
    }

    #[test]
    fn splice_state_indexes_each_spelling_by_its_actual_interner_key() {
        let mut source = String::new();
        for index in 0..16 {
            source.push_str(&format!("fn varied_{index}() -> i32 {{ {index} }} "));
        }
        source.push_str("fn main() -> i32 { ");
        for index in 0..16 {
            source.push_str(&format!("varied_{index}() + "));
        }
        source.push_str("0 }");
        let snapshot = crate::SourceSnapshot::single("<splice-symbol-index>", source).unwrap();
        let mut session = crate::CompilerSession::new();
        session
            .update_for_presentation(&snapshot)
            .into_result()
            .unwrap();
        let raw = session
            .rooted_pre_optimization_cfg(&crate::CompileOptions::default())
            .unwrap();
        let main = raw
            .functions()
            .iter()
            .find(|unit| unit.definition_source_name() == Some("main"))
            .unwrap()
            .record
            .clone();
        assert!(main.interner.len() >= 16, "fixture must exercise many keys");

        let state = CfgSpliceState::new(&main).unwrap();
        assert_eq!(state.symbol_by_spelling.len(), main.interner.len());
        for (symbol, spelling) in main.interner.iter() {
            assert_eq!(main.interner.get(spelling), Some(symbol));
            assert_eq!(state.symbol_by_spelling.get(spelling), Some(&symbol));
            assert_eq!(state.resolve_symbol(symbol), Some(spelling));
        }
    }

    #[test]
    fn nested_accessor_splices_materialize_successive_symbol_and_string_placeholders() {
        let snapshot = crate::SourceSnapshot::single(
            "<nested-splice-placeholders>",
            r#"
                fn outer_helper() -> i32 { 1 }
                fn inner_helper() -> i32 { 2 }
                struct P {
                    x: i32,
                    fn link(borrow self) -> borrow i32 {
                        @dbg(inner_helper());
                        @dbg("inner-marker");
                        yield self.x;
                    }
                    fn xr(borrow self) -> borrow i32 {
                        @dbg(outer_helper());
                        @dbg("outer-marker");
                        yield self.link();
                    }
                }
                fn main() -> i32 {
                    let p = P { x: 7 };
                    @dbg("caller-marker");
                    if p.xr() == 7 { 0 } else { 1 }
                }
            "#,
        )
        .unwrap();
        let mut session = crate::CompilerSession::new();
        session
            .update_for_presentation(&snapshot)
            .into_result()
            .unwrap();
        let raw = session
            .rooted_pre_optimization_cfg(&crate::CompileOptions::default())
            .unwrap();
        let find = |name: &str| {
            raw.functions()
                .iter()
                .find(|unit| {
                    matches!(
                        &unit.function,
                        crate::FunctionInstanceKey::Definition(definition)
                            if definition.name() == name
                    )
                })
                .unwrap()
        };
        let main = find("main").record.clone();
        let outer = find("xr").record.clone();
        let inner_unit = find("link");
        let inner = inner_unit.record.clone();
        let inner_identity = inner_unit.function.clone();
        let (outer_call, outer_block) = attached_accessor_calls(&main.cfg, 0, 0)
            .into_iter()
            .next()
            .unwrap();
        let mut state = CfgSpliceState::new(&main).unwrap();
        let base_string_len = state.strings.len();

        let outer_splice = splice_callee(
            &mut state,
            outer_call,
            outer_block,
            &outer,
            outer.body_span,
            &main.type_pool,
            SpliceWarningPolicy::Import,
            None,
            || Ok(()),
        )
        .unwrap();
        let outer_pending_len = state.pending_interner_strings.len();
        let outer_string_len = state.strings.len();
        assert!(outer_pending_len > 0, "outer splice must plan new symbols");
        assert!(
            outer_string_len > base_string_len,
            "outer splice must add strings"
        );

        let introduced = attached_accessor_calls(
            &outer_splice.callee_cfg,
            outer_splice.callee_value_base,
            outer_splice.callee_block_base,
        );
        assert_eq!(introduced.len(), 1);
        let (inner_call, inner_block) = introduced[0];
        let rue_cfg::CfgInstData::AccessorCall { name, .. } = state.cfg.get_inst(inner_call).data
        else {
            panic!("nested call must remain an accessor call")
        };
        let nested_spelling = state.resolve_symbol(name).unwrap();
        assert_eq!(state.symbol_by_spelling.get(nested_spelling), Some(&name));
        assert_eq!(
            state.domains.callable_for_symbol(name),
            Some(inner_identity)
        );

        splice_callee(
            &mut state,
            inner_call,
            inner_block,
            &inner,
            inner.body_span,
            &main.type_pool,
            SpliceWarningPolicy::Import,
            None,
            || Ok(()),
        )
        .unwrap();
        assert!(
            state.pending_interner_strings.len() > outer_pending_len,
            "inner splice must plan another symbol"
        );
        assert!(
            state.strings.len() > outer_string_len,
            "inner splice must plan another string"
        );
        assert!(state.string_indices.contains_key("outer-marker"));
        assert!(state.string_indices.contains_key("inner-marker"));

        let planned = state
            .pending_interner_strings
            .iter()
            .map(|spelling| {
                (
                    spelling.clone(),
                    state.symbol_by_spelling.get(spelling).copied().unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let materialized = materialize_splice_interner(&state, || Ok(())).unwrap();
        for (spelling, symbol) in planned {
            assert_eq!(materialized.get(&spelling), Some(symbol));
            assert_eq!(materialized.resolve(&symbol), spelling);
        }
    }

    #[test]
    fn accessor_interner_copy_cancels_at_bounded_symbol_intervals() {
        let source = lasso::ThreadedRodeo::new();
        for ordinal in 0..130 {
            source.get_or_intern(format!("symbol-{ordinal}"));
        }
        let published_charge = frozen_interner_retained_charge(&source);
        let mut checkpoints = 0;
        let result = copy_interner_preserving_ordinals(&source, || {
            checkpoints += 1;
            (checkpoints < 3).then_some(()).ok_or("canceled")
        });

        assert!(matches!(
            result,
            Err(CfgInternerCopyFailure::Checkpoint("canceled"))
        ));
        assert_eq!(checkpoints, 3, "copy checks before symbols 0, 64, and 128");
        assert_eq!(source.len(), 130);
        assert_eq!(frozen_interner_retained_charge(&source), published_charge);
    }

    #[test]
    fn accessor_interner_copy_preserves_resource_failure_classes() {
        let body_span = Span::default();
        for kind in [
            lasso::LassoErrorKind::MemoryLimitReached,
            lasso::LassoErrorKind::KeySpaceExhaustion,
        ] {
            let CfgValue::Failure { errors, .. } = interner_copy_capacity_failure(kind, body_span)
            else {
                panic!("resource limit must publish a typed CFG failure");
            };
            assert!(matches!(
                errors.first().map(|error| &error.kind),
                Some(rue_error::ErrorKind::CompilerResourceLimit(_))
            ));
        }

        let CfgValue::Failure { errors, .. } =
            interner_copy_capacity_failure(lasso::LassoErrorKind::FailedAllocation, body_span)
        else {
            panic!("allocation failure must publish a typed CFG failure");
        };
        assert!(matches!(
            errors.first().map(|error| &error.kind),
            Some(rue_error::ErrorKind::CompilerResourceExhaustion(_))
        ));
    }

    #[test]
    fn interner_utf8_bytes_tracks_unique_dynamic_static_and_concurrent_strings() {
        let interner = Arc::new(lasso::ThreadedRodeo::<lasso::Spur>::new());
        interner.get_or_intern(String::from("dynamic"));
        interner.get_or_intern("dynamic");
        interner.get_or_intern_static("static");
        interner.get_or_intern("");
        interner.get_or_intern_static("");

        std::thread::scope(|scope| {
            for index in 0..8 {
                let interner = interner.clone();
                scope.spawn(move || {
                    interner.get_or_intern("shared");
                    interner.get_or_intern(format!("worker-{index}"));
                });
            }
        });

        let expected = "dynamic".len()
            + "static".len()
            + "shared".len()
            + (0..8)
                .map(|index| format!("worker-{index}").len())
                .sum::<usize>();
        assert_eq!(interner.len(), 12);
        assert_eq!(interner.utf8_bytes(), expected);
        assert_eq!(
            interner.strings().map(str::len).sum::<usize>(),
            interner.utf8_bytes()
        );
    }

    #[test]
    fn splice_failure_leaves_every_caller_surface_unchanged() {
        let snapshot = crate::SourceSnapshot::single(
            "<atomic-splice>",
            "fn callee() -> i32 { @dbg(\"callee\"); 1 } fn main() -> i32 { @dbg(\"caller\"); callee() }",
        )
        .unwrap();
        let options = crate::CompileOptions {
            opt_level: rue_cfg::OptLevel::O0,
            ..crate::CompileOptions::default()
        };
        let mut session = crate::CompilerSession::new();
        session
            .update_for_presentation(&snapshot)
            .into_result()
            .unwrap();
        let rooted = session.rooted_cfg(&options).unwrap();
        let main = rooted
            .cfgs
            .iter()
            .find(|unit| unit.definition_source_name() == Some("main"))
            .unwrap()
            .record
            .clone();
        let callee = rooted
            .cfgs
            .iter()
            .find(|unit| unit.definition_source_name() == Some("callee"))
            .unwrap()
            .record
            .clone();
        let (call, call_block) = main
            .cfg
            .blocks()
            .iter()
            .find_map(|block| {
                block.insts.iter().find_map(|value| {
                    matches!(
                        main.cfg.get_inst(*value).data,
                        rue_cfg::CfgInstData::Call { runtime: None, .. }
                    )
                    .then_some((*value, block.id))
                })
            })
            .unwrap();
        let mut state = CfgSpliceState::new(&main).unwrap();
        let cfg_before = format!("{:?}", state.cfg);
        let domains_before = state.domains.stable_debug_snapshot(&main.air);
        let interner_before = state
            .interner
            .strings()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let pending_interner_before = state.pending_interner_strings.clone();
        let symbol_index_before = state.symbol_by_spelling.clone();
        let strings_before = state.strings.clone();
        let string_indices_before = state.string_indices.clone();
        let atoms_before = state.local_atoms.clone();
        let atom_positions_before = state.local_atom_positions.clone();
        let mappings_before = state.symbol_mappings.clone();
        let reverse_mappings_before = state.source_by_machine.clone();
        let foreign_before = state.foreign_symbols.clone();
        let materialization_warnings_before = state.materialization_warnings.clone();
        let warnings_before = state.warnings.clone();
        let destructors_before = state.implicit_destructor_targets.clone();
        let drop_glue_before = state.implicit_drop_glue_targets.clone();
        let completeness_before = state.implicit_destructor_dependencies_complete;

        let mut poisoned = (*callee).clone();
        let (source, machine) = state
            .symbol_mappings
            .iter()
            .next()
            .map(|(source, machine)| (source.clone(), machine.clone()))
            .unwrap();
        poisoned.codegen = Arc::new(CfgCodegenDomain {
            defined_symbol: poisoned.codegen.defined_symbol.clone(),
            symbol_mappings: Arc::new(std::collections::BTreeMap::from([(
                source.clone(),
                format!("{machine}__conflict"),
            )])),
            foreign_symbols: Arc::new(std::collections::BTreeMap::from([(
                "__staged_foreign".to_owned(),
                rue_target::CallingConvention::X86_64SysV,
            )])),
        });
        poisoned.implicit_destructor_targets = Arc::from([crate::TypeInstanceKey::I32]);
        poisoned.implicit_drop_glue_targets = Arc::from([crate::TypeInstanceKey::I64]);
        poisoned.implicit_destructor_dependencies_complete = false;
        poisoned.warnings = Arc::from([rue_error::CompileWarning::new(
            rue_error::WarningKind::UnreachableCode,
            poisoned.body_span,
        )]);

        assert!(matches!(
            splice_callee(
                &mut state,
                call,
                call_block,
                &poisoned,
                poisoned.body_span,
                &main.type_pool,
                SpliceWarningPolicy::Import,
                None,
                || Ok(()),
            ),
            Err(SpliceCalleeFailure::ConflictingSourceSymbol)
        ));
        assert_eq!(format!("{:?}", state.cfg), cfg_before);
        assert_eq!(
            state.domains.stable_debug_snapshot(&main.air),
            domains_before
        );
        assert_eq!(
            state
                .interner
                .strings()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            interner_before
        );
        assert_eq!(state.pending_interner_strings, pending_interner_before);
        assert_eq!(state.symbol_by_spelling, symbol_index_before);
        assert_eq!(state.strings, strings_before);
        assert_eq!(state.string_indices, string_indices_before);
        assert_eq!(state.local_atoms, atoms_before);
        assert_eq!(state.local_atom_positions, atom_positions_before);
        assert_eq!(state.symbol_mappings, mappings_before);
        assert_eq!(state.source_by_machine, reverse_mappings_before);
        assert_eq!(state.foreign_symbols, foreign_before);
        assert_eq!(
            state.materialization_warnings,
            materialization_warnings_before
        );
        assert_eq!(state.warnings, warnings_before);
        assert_eq!(state.implicit_destructor_targets, destructors_before);
        assert_eq!(state.implicit_drop_glue_targets, drop_glue_before);
        assert_eq!(
            state.implicit_destructor_dependencies_complete,
            completeness_before
        );

        let mut poisoned = (*callee).clone();
        let foreign_conflict = !state.foreign_symbols.contains_key(&machine);
        poisoned.codegen = Arc::new(CfgCodegenDomain {
            defined_symbol: poisoned.codegen.defined_symbol.clone(),
            symbol_mappings: Arc::new(std::collections::BTreeMap::from([(
                source.clone(),
                machine.clone(),
            )])),
            foreign_symbols: if foreign_conflict {
                Arc::new(std::collections::BTreeMap::from([(
                    machine.clone(),
                    rue_target::CallingConvention::X86_64SysV,
                )]))
            } else {
                Arc::new(std::collections::BTreeMap::new())
            },
        });
        assert!(matches!(
            splice_callee(
                &mut state,
                call,
                call_block,
                &poisoned,
                poisoned.body_span,
                &main.type_pool,
                SpliceWarningPolicy::Ignore,
                None,
                || Ok(()),
            ),
            Err(SpliceCalleeFailure::ConflictingForeignSymbol)
        ));
        assert_eq!(format!("{:?}", state.cfg), cfg_before);
        assert_eq!(state.foreign_symbols, foreign_before);

        for stable_collision in [false, true] {
            let mut poisoned = (*callee).clone();
            if stable_collision {
                poisoned.domains.inject_conflicting_stable_symbol_for_test();
            } else {
                poisoned.domains.inject_conflicting_live_symbol_for_test();
            }
            assert!(matches!(
                splice_callee(
                    &mut state,
                    call,
                    call_block,
                    &poisoned,
                    poisoned.body_span,
                    &main.type_pool,
                    SpliceWarningPolicy::Ignore,
                    None,
                    || Ok(()),
                ),
                Err(SpliceCalleeFailure::Domain(
                    crate::durable_cfg::CfgDomainFailure::ConflictingLiveSymbol
                        | crate::durable_cfg::CfgDomainFailure::ConflictingStableSymbol
                ))
            ));
            assert_eq!(format!("{:?}", state.cfg), cfg_before);
            assert_eq!(
                state.domains.stable_debug_snapshot(&main.air),
                domains_before
            );
            assert_eq!(state.strings, strings_before);
            assert_eq!(state.symbol_mappings, mappings_before);
        }
    }

    #[test]
    fn codegen_mapping_merge_rejects_source_and_machine_collisions() {
        let current =
            std::collections::BTreeMap::from([("source".to_owned(), "machine".to_owned())]);
        let reverse =
            std::collections::BTreeMap::from([("machine".to_owned(), "source".to_owned())]);
        let no_foreign = std::collections::BTreeMap::new();
        assert!(matches!(
            plan_codegen_symbol_mappings(
                &current,
                &reverse,
                &std::collections::BTreeMap::from([("source".to_owned(), "other".to_owned(),)]),
                &no_foreign,
                &no_foreign,
            ),
            Err(SpliceCalleeFailure::ConflictingSourceSymbol)
        ));
        let imported = std::collections::BTreeMap::from([
            ("added-first".to_owned(), "added-machine".to_owned()),
            ("other".to_owned(), "machine".to_owned()),
        ]);
        assert!(matches!(
            plan_codegen_symbol_mappings(&current, &reverse, &imported, &no_foreign, &no_foreign),
            Err(SpliceCalleeFailure::ConflictingMachineSymbol)
        ));
        assert_eq!(current.len(), 1);
    }

    #[test]
    fn codegen_mapping_merge_shares_one_foreign_machine_symbol() {
        // RUE-2271: spec 9.3:5 lets several modules declare the same foreign
        // symbol, and each `extern "C"` block mints its own source symbol for
        // it. Nothing emits a foreign symbol, so the two declarations may
        // share one machine symbol; inlining one module into the other used to
        // read that as a machine-symbol collision and ICE at -O3.
        let current =
            std::collections::BTreeMap::from([("root::dup_add".to_owned(), "dup_add".to_owned())]);
        // A foreign machine symbol is not keyed in the reverse map, which
        // names only the symbols this program defines.
        let reverse = std::collections::BTreeMap::new();
        let foreign = std::collections::BTreeMap::from([(
            "dup_add".to_owned(),
            rue_target::CallingConvention::X86_64SysV,
        )]);
        let imported = std::collections::BTreeMap::from([(
            "module::dup_add".to_owned(),
            "dup_add".to_owned(),
        )]);
        assert_eq!(
            plan_codegen_symbol_mappings(&current, &reverse, &imported, &foreign, &foreign)
                .unwrap(),
            vec![("module::dup_add".to_owned(), "dup_add".to_owned())]
        );

        // A foreign declaration of a machine symbol the caller DEFINES is a
        // real collision and still fails.
        let defining_reverse =
            std::collections::BTreeMap::from([("dup_add".to_owned(), "root::dup_add".to_owned())]);
        let no_foreign = std::collections::BTreeMap::new();
        assert!(matches!(
            plan_codegen_symbol_mappings(
                &current,
                &defining_reverse,
                &imported,
                &no_foreign,
                &foreign,
            ),
            Err(SpliceCalleeFailure::ConflictingMachineSymbol)
        ));

        // Two foreign declarations that disagree on the calling convention do
        // not describe one symbol, so the exemption does not apply.
        let other_convention = std::collections::BTreeMap::from([(
            "dup_add".to_owned(),
            rue_target::CallingConvention::Rue,
        )]);
        assert!(matches!(
            plan_codegen_symbol_mappings(
                &current,
                &defining_reverse,
                &imported,
                &other_convention,
                &foreign,
            ),
            Err(SpliceCalleeFailure::ConflictingMachineSymbol)
        ));
    }

    fn chain(size: usize) -> std::collections::BTreeMap<usize, Vec<usize>> {
        (0..size)
            .map(|node| {
                let callees = (node + 1 < size).then_some(node + 1).into_iter().collect();
                (node, callees)
            })
            .collect()
    }

    #[test]
    fn accessor_chain_work_is_linear_in_edges() {
        for size in [32, 64, 128] {
            let direct = chain(size);
            let mut work = AccessorGraphWork::default();
            validate_accessor_dag(&direct, |node| direct.contains_key(node), &mut work).unwrap();
            let output = accessor_postorder(&0, &direct, &mut work);

            assert_eq!(work.validation_edges, size - 1);
            assert_eq!(work.closure_edges, size - 1);
            assert_eq!(output, (1..size).rev().collect::<Vec<_>>());
        }
    }

    #[test]
    fn accessor_fanout_work_is_linear_in_edges() {
        for width in [32, 64, 128] {
            let mut direct = std::collections::BTreeMap::new();
            direct.insert(0, (1..=width).collect());
            direct.extend((1..=width).map(|node| (node, Vec::new())));

            let mut work = AccessorGraphWork::default();
            validate_accessor_dag(&direct, |node| direct.contains_key(node), &mut work).unwrap();
            let output = accessor_postorder(&0, &direct, &mut work);

            assert_eq!(work.validation_edges, width);
            assert_eq!(work.closure_edges, width);
            assert_eq!(output, (1..=width).collect::<Vec<_>>());
        }
    }

    #[test]
    fn whole_program_reachability_is_ordered_and_fail_safe() {
        let graph = std::collections::BTreeMap::from([
            (1usize, vec![2]),
            (2, vec![3]),
            (3, vec![3]),
            (4, Vec::new()),
        ]);
        let all = [1, 2, 3, 4].into_iter().collect();
        assert_eq!(
            whole_program_unreachable(&graph, &[1], &all, true),
            Some(std::collections::BTreeSet::from([4]))
        );
        assert_eq!(whole_program_unreachable(&graph, &[1], &all, false), None);
        assert_eq!(whole_program_unreachable(&graph, &[99], &all, true), None);
        let mut checkpoints = 0;
        assert!(matches!(
            whole_program_unreachable_checked(&graph, &[1], &all, true, || {
                checkpoints += 1;
                (checkpoints < 2).then_some(()).ok_or(QueryAbort::Canceled)
            }),
            Err(QueryAbort::Canceled)
        ));
        assert_eq!(checkpoints, 2);
    }

    #[test]
    fn reachability_scanner_classifies_foreign_and_missing_internal_edges() {
        // Production domain construction rejects a missing live symbol before
        // the batch scanner can publish it. Exercise the scanner seam directly
        // for that fail-closed case while using the real codegen-domain foreign
        // projection for the legitimate external case.
        let foreign_domain = CfgCodegenDomain {
            defined_symbol: Arc::from("caller"),
            symbol_mappings: Arc::new(std::collections::BTreeMap::from([(
                "foreign".to_owned(),
                "ffi_symbol".to_owned(),
            )])),
            foreign_symbols: Arc::new(std::collections::BTreeMap::from([(
                "ffi_symbol".to_owned(),
                rue_target::CallingConvention::X86_64SysV,
            )])),
        };
        assert!(foreign_domain.is_foreign_source_symbol("foreign"));
        assert!(!foreign_domain.is_foreign_source_symbol("missing"));
        assert_eq!(
            classify_reachability_edge(Some(7usize), false, true, false),
            ReachabilityEdge::External
        );
        assert_eq!(
            classify_reachability_edge(Some(7usize), false, false, false),
            ReachabilityEdge::Incomplete
        );
        assert_eq!(
            classify_reachability_edge(None::<usize>, false, false, true),
            ReachabilityEdge::External
        );
        assert_eq!(
            classify_reachability_edge(Some(7usize), true, true, false),
            ReachabilityEdge::Internal(7)
        );
    }

    #[test]
    fn accessor_dag_validation_preserves_missing_and_cycle_failures() {
        let mut missing = std::collections::BTreeMap::from([(0, vec![1])]);
        let mut work = AccessorGraphWork::default();
        assert!(matches!(
            validate_accessor_dag(&missing, |node| missing.contains_key(node), &mut work),
            Err(AccessorDagFailure::Missing(1))
        ));

        missing.insert(1, vec![0]);
        let mut work = AccessorGraphWork::default();
        assert!(matches!(
            validate_accessor_dag(&missing, |node| missing.contains_key(node), &mut work),
            Err(AccessorDagFailure::Cycle(0))
        ));
    }

    #[test]
    fn general_inline_scc_detection_handles_cycles_diamonds_and_duplicates() {
        let cases = [
            (
                std::collections::BTreeMap::from([(0, vec![0])]),
                [0].as_slice(),
            ),
            (
                std::collections::BTreeMap::from([(0, vec![1]), (1, vec![0])]),
                &[0, 1][..],
            ),
            (
                std::collections::BTreeMap::from([(0, vec![1, 2]), (1, vec![2]), (2, Vec::new())]),
                &[][..],
            ),
            (
                std::collections::BTreeMap::from([
                    (0, Vec::new()),
                    (1, Vec::new()),
                    (2, Vec::new()),
                ]),
                &[][..],
            ),
            (
                std::collections::BTreeMap::from([(0, vec![1, 1]), (1, vec![0])]),
                &[0, 1][..],
            ),
        ];
        for (graph, expected) in cases {
            assert_eq!(
                recursive_scc_nodes(&graph),
                expected
                    .iter()
                    .copied()
                    .collect::<std::collections::BTreeSet<_>>()
            );
        }
    }

    #[test]
    fn phase2_policy_keeps_the_32_value_boundary_exact() {
        assert!(phase2_size_eligible(PHASE2_VALUE_CAP));
        assert!(!phase2_size_eligible(PHASE2_VALUE_CAP + 1));
    }

    #[test]
    fn phase3_policy_is_larger_and_inclusive_at_96_values() {
        assert!(phase3_size_eligible(PHASE2_VALUE_CAP + 1));
        assert!(phase3_size_eligible(PHASE3_VALUE_CAP));
        assert!(!phase3_size_eligible(PHASE3_VALUE_CAP + 1));
    }

    #[test]
    fn canonical_splice_helper_has_exactly_two_driver_calls_and_no_bypasses() {
        let source = include_str!("cfg_query.rs");
        let production = source
            .split_once("#[cfg(test)]\nmod accessor_graph_tests")
            .unwrap()
            .0;
        let helper = source
            .split_once("fn splice_callee(")
            .unwrap()
            .1
            .split_once("fn materialize_splice_interner(")
            .unwrap()
            .0;
        let accessor_driver = source
            .split_once("pub(crate) fn evaluate_optimized_cfg(")
            .unwrap()
            .1
            .split_once("fn optimize_cfg_without_accessors(")
            .unwrap()
            .0;
        let general_driver = source
            .split_once("pub(crate) fn apply_general_inlining(")
            .unwrap()
            .1
            .split_once("fn recursive_scc_nodes<")
            .unwrap()
            .0;
        assert_eq!(
            accessor_driver
                .matches("attached_accessor_calls(&state.cfg, 0, 0)")
                .count(),
            1
        );
        assert!(accessor_driver.contains("accessor_calls.pop_front()"));
        assert!(accessor_driver.contains("accessor_calls.extend(introduced_calls)"));
        assert!(accessor_driver.contains("splice_block_redirects.resolve("));
        assert!(accessor_driver.contains("AccessorPlaceIndex::build("));
        assert_eq!(accessor_driver.matches("splice_callee(").count(), 1);
        assert_eq!(general_driver.matches("splice_callee(").count(), 1);
        assert!(general_driver.contains("splice_block_redirects.resolve("));
        assert_eq!(production.matches("fn splice_callee(").count(), 1);
        assert_eq!(production.matches(".import_accessor_cfg(").count(), 1);
        // The batch drivers splice in place through the helper: exactly one
        // in-place splice site, no per-splice caller clone or verification
        // (RUE-1314), and exactly one deferred use-rewrite sweep, in the
        // general driver, applied before the batch verification.
        assert_eq!(
            production
                .matches("rue_cfg::splice_call_in_block_in_place(")
                .count(),
            1
        );
        assert_eq!(
            production.matches("rue_cfg::splice_call_in_block(").count(),
            0
        );
        assert_eq!(
            production.matches("rewrite_value_uses_in_place(").count(),
            1
        );
        assert_eq!(
            general_driver
                .matches("rewrite_value_uses_in_place(")
                .count(),
            1
        );
        // The helper still verifies each IMPORTED CALLEE (callee-sized); the
        // grown caller is proved once per batch, in each driver.
        assert!(!helper.contains("state.cfg.finish_after_optimization"));
        assert_eq!(
            accessor_driver
                .matches("state.cfg.finish_after_optimization")
                .count(),
            1
        );
        assert_eq!(
            general_driver
                .matches("state.cfg.finish_after_optimization")
                .count(),
            1
        );
        assert!(helper.contains("plan_codegen_symbol_mappings("));
        assert!(helper.contains("implicit_destructor_targets"));
        assert!(helper.contains("implicit_drop_glue_targets"));
        assert!(helper.contains("state.domains.apply_splice_plan(domain_plan)"));
        assert!(!helper.contains("copy_interner_preserving_ordinals("));
        assert!(!helper.contains("state.clone()"));
        assert!(!helper.contains("symbol_mappings.clone()"));
        for driver in [accessor_driver, general_driver] {
            for bypass in [
                ".import_accessor_cfg(",
                "rue_cfg::splice_call_in_block(",
                "rue_cfg::splice_call_in_block_in_place(",
                "rue_cfg::inline_call_in_block(",
                "symbol_mappings.extend(",
                "foreign_symbols.extend(",
                "local_atoms.extend(",
                "implicit_destructor_targets.extend(",
                "implicit_drop_glue_targets.extend(",
            ] {
                assert!(
                    !driver.contains(bypass),
                    "driver bypasses helper via {bypass}"
                );
            }
        }
        assert!(!accessor_driver.contains("loop {\n        let call = current.blocks()"));
        assert!(!accessor_driver.contains("local_atoms.iter().any("));

        for legacy_message in [
            "accessor CFG domain import failed: {error:?}",
            "imported accessor CFG failed verification: {error}",
            "accessor local atom has no imported string id",
            "mandatory accessor CFG splice failed: {}",
            "general inline CFG domain import failed: {error:?}",
            "imported general inline CFG failed verification: {error}",
            "general inline local atom has no imported string id",
            "general inline splice failed: {}",
        ] {
            assert!(production.contains(legacy_message));
        }
        // Both splice ICE messages name their types through the frozen pool.
        // `Display` alone renders every struct as `<struct#7>`, which is what
        // made RUE-2012's report undiagnosable.
        assert_eq!(production.matches("error.describe(type_pool)").count(), 2);

        let domains = include_str!("durable_cfg.rs");
        let lookup = domains
            .split_once("pub(crate) fn callable_for_symbol(")
            .unwrap()
            .1
            .split_once("pub(crate) fn stable_types(")
            .unwrap()
            .0;
        assert!(lookup.contains(".partition_point("));
        assert!(!lookup.contains(".iter().find"));
    }

    /// Both batch drivers reach a call site's current block through the one
    /// `SpliceBlockRedirects` bookkeeping, and the general driver answers
    /// eligibility from a prebuilt map. Each fact used to be a scan the
    /// driver re-derived per splice or per call site: the block by walking
    /// every block's instruction list for the one containing the call, and
    /// the callee's query key by walking the whole batch key list comparing
    /// recursive function identities (RUE-1725).
    #[test]
    fn both_splice_drivers_share_one_block_redirect_bookkeeping() {
        let source = include_str!("cfg_query.rs");
        let production = source
            .split_once("#[cfg(test)]\nmod accessor_graph_tests")
            .unwrap()
            .0;
        let accessor_driver = source
            .split_once("pub(crate) fn evaluate_optimized_cfg(")
            .unwrap()
            .1
            .split_once("fn optimize_cfg_without_accessors(")
            .unwrap()
            .0;
        let general_driver = source
            .split_once("pub(crate) fn apply_general_inlining(")
            .unwrap()
            .1
            .split_once("fn recursive_scc_nodes<")
            .unwrap()
            .0;

        // One bookkeeping type, one continuation rule, both owned here.
        assert_eq!(production.matches("struct SpliceBlockRedirects").count(), 1);
        assert_eq!(production.matches("impl SpliceBlockRedirects").count(), 1);
        assert_eq!(production.matches("fn continuation_block(").count(), 1);
        // The continuation's position after the imported callee's blocks is
        // stated exactly once, inside `continuation_block`.
        assert_eq!(production.matches("callee_block_base + ").count(), 1);

        for driver in [accessor_driver, general_driver] {
            // Every driver splice both resolves its site's block and records
            // the split that splice just made, through the shared type.
            assert_eq!(driver.matches("SpliceBlockRedirects::default()").count(), 1);
            assert_eq!(driver.matches("splice_block_redirects.resolve(").count(), 1);
            assert_eq!(driver.matches("splice_block_redirects.record(").count(), 1);
            // No driver reaches into the map, re-derives the continuation, or
            // rediscovers a site's block by scanning the grown caller.
            for bypass in [
                ".forward",
                "BlockId::from_raw(",
                ".insts.contains(",
                "blocks().iter().find(",
            ] {
                assert!(
                    !driver.contains(bypass),
                    "driver re-derives splice block bookkeeping via {bypass}"
                );
            }
        }

        // Eligibility is a map probe, not a scan of the batch key list.
        assert!(general_driver.contains("key_by_function"));
        assert!(!general_driver.contains("keys.iter().find"));
        assert!(!production.contains("keys.iter().find"));
    }

    /// A block split again by a later splice chains its redirect, and the
    /// walk compresses the chain so a site's original block is followed in
    /// full at most once.
    #[test]
    fn splice_block_redirects_follow_and_compress_chained_splits() {
        let block = rue_cfg::BlockId::from_raw;
        let mut redirects = SpliceBlockRedirects::default();
        assert_eq!(redirects.resolve(block(0)), block(0));

        redirects.forward.insert(block(0), block(1));
        redirects.forward.insert(block(1), block(2));
        assert_eq!(redirects.resolve(block(0)), block(2));
        assert_eq!(redirects.forward.get(&block(0)), Some(&block(2)));

        redirects.forward.insert(block(2), block(3));
        assert_eq!(redirects.resolve(block(0)), block(3));
        assert_eq!(redirects.resolve(block(1)), block(3));
        assert_eq!(redirects.resolve(block(9)), block(9));
        assert!(!redirects.forward.contains_key(&block(9)));
    }
}
