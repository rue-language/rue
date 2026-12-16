fn evict_diagnostic_index(session: &mut CompilerSession) {
    for revision in 0..=FRONTEND_DIAGNOSTIC_RETENTION_LIMIT {
        let source = snapshot(
            &[(
                91,
                "/eviction/main.rue",
                "main.rue",
                &format!("fn main() -> i32 {{ {revision} }}"),
            )],
            91,
        );
        let snapshot = Arc::new(FrontendDiagnosticSnapshot {
            source,
            stage: FrontendDiagnosticIdentity::Syntax,
            provenance: DiagnosticAttemptProvenance::Canonical,
            errors: Arc::from([]),
            warnings: Arc::from([]),
        });
        session.diagnostics.select_test_snapshot(snapshot);
    }
}

/// Publish `source` and, when it imports, commit its graph through a real
/// discovery epoch served from the fixture's own modules. The returned work
/// is the epoch's accumulated parse work, which is the parse an
/// import-bearing revision actually performs.

fn publish_with_test_imports(
    session: &mut CompilerSession,
    source: &SourceSnapshot,
) -> ParsedModulesWork {
    if !crate::test_support::fixture_has_imports(source).unwrap() {
        let update = session.update(source);
        let work = update.work();
        update.into_owner_result().unwrap();
        return work;
    }
    crate::test_support::TestDiscoveryHost::new(source)
        .unwrap()
        .drive(session)
        .unwrap()
        .parse_work
}

fn body_query_key(
    _session: &mut CompilerSession,
    options: &CompileOptions,
    name: &str,
) -> crate::body_query::BodyQueryKey {
    body_query_key_in(options, "main.rue", name)
}

fn body_query_key_in(
    options: &CompileOptions,
    module: &str,
    name: &str,
) -> crate::body_query::BodyQueryKey {
    let function =
        crate::FunctionInstanceKey::Definition(crate::StableDefinitionKey::from_stable_parts(
            crate::ModuleId::from_logical_path(module).unwrap(),
            crate::StableDefinitionNamespace::Value,
            crate::StableDefinitionKind::Function,
            name,
            None,
        ));
    crate::body_query::BodyQueryKey::new(
        function,
        crate::semantic_query_nucleus::SemanticQueryConfiguration {
            target: options.target,
            preview_features: StablePreviewFeatures::new(&options.preview_features),
        },
    )
}

/// The comptime arguments of a specialization of the definition named
/// `source_name`, or `None` for any other callable.
///
/// A live callable name is never a source name: an ordinary definition's
/// internal symbol is module-qualified (RUE-1125) and a specialization
/// appends its argument mangling to that. Tests therefore select a
/// specialization through its durable identity.
fn specialization_arguments<'a>(
    function: &'a RootedCfgUnit,
    source_name: &str,
) -> Option<&'a crate::CanonicalArguments> {
    let crate::FunctionInstanceKey::Specialization { base, arguments } = &function.function else {
        return None;
    };
    let crate::FunctionInstanceKey::Definition(definition) = base.as_ref() else {
        return None;
    };
    (definition.name() == source_name).then_some(arguments)
}

fn retained_body_query_stamps(
    session: &CompilerSession,
    key: &crate::body_query::BodyQueryKey,
) -> (u64, u64) {
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let cancellation = rue_query::CancellationToken::new();
    let transaction = session
        .queries
        .revisioned
        .body_transaction(revision, key.clone(), cancellation.clone())
        .unwrap();
    let produced_anonymous = session
        .queries
        .revisioned
        .body_produced_anonymous_projection(revision, key.clone(), cancellation)
        .unwrap();
    (transaction.stamp(), produced_anonymous.stamp())
}

fn retained_body_transaction(
    session: &CompilerSession,
    key: &crate::body_query::BodyQueryKey,
) -> (
    u64,
    rue_query::QueryTerminalKind,
    crate::body_query::BodyTransaction,
) {
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let terminal = session
        .queries
        .revisioned
        .body_transaction(revision, key.clone(), rue_query::CancellationToken::new())
        .unwrap();
    let rue_query::QueryOutcome::Success(transaction) = terminal.outcome() else {
        unreachable!("BodyTransaction publishes typed values")
    };
    (terminal.stamp(), terminal.kind(), transaction.clone())
}

fn retained_body_closure_stamps(
    session: &CompilerSession,
    key: &crate::body_query::BodyQueryKey,
) -> (u64, u64) {
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let crate::FunctionInstanceKey::Definition(definition) = &key.instance else {
        panic!("test closure root must be an ordinary definition")
    };
    let request = session
        .queries
        .revisioned
        .body_closure(
            revision,
            crate::body_query::BodyClosureQueryKey {
                modules: Arc::from([definition.module().clone()]),
                roots: Arc::from([key.instance.clone()]),
                configuration: key.configuration.clone(),
            },
            rue_query::CancellationToken::new(),
        )
        .unwrap();
    let rue_query::QueryOutcome::Success(output) = request.terminal.outcome() else {
        unreachable!("BodyClosure publishes typed values")
    };
    let body = output
        .bodies
        .iter()
        .find(|body| body.key == *key)
        .expect("test closure contains its root body");
    (request.terminal.stamp(), body.bundle.stamp())
}

fn retained_body_source_basis(
    session: &CompilerSession,
    key: &crate::body_query::BodyQueryKey,
) -> (u64, crate::body_query::BodySourceLocator) {
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let terminal = session
        .queries
        .revisioned
        .body_source_basis_projection(revision, key.clone(), rue_query::CancellationToken::new())
        .unwrap();
    let rue_query::QueryOutcome::Success(Some(locator)) = terminal.outcome() else {
        panic!("ordinary test body has a current source locator")
    };
    (terminal.stamp(), locator.clone())
}

fn retained_body_dependency_nodes(
    session: &CompilerSession,
    key: &crate::body_query::BodyQueryKey,
) -> Vec<String> {
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    session
        .queries
        .revisioned
        .body_transaction(revision, key.clone(), rue_query::CancellationToken::new())
        .unwrap()
        .dependencies()
        .iter()
        .map(|dependency| format!("{:?}", dependency.node))
        .collect()
}

/// A trusted-std `Option` snapshot for the well-known query-edge isolation
/// regression: the root is `root_source`, and the trusted std `Option` module
/// is provided at `\0rue-std/option.rue`, reached with
/// `@import("std/option.rue")` (physical-suffix match).

fn well_known_option_isolation_snapshot(root_source: &str) -> SourceSnapshot {
    well_known_option_snapshot_with_source(
        root_source,
        "pub fn Option(comptime T: type) -> type { enum { Some(T), None } }",
    )
}

fn well_known_option_snapshot_with_source(
    root_source: &str,
    option_source: &str,
) -> SourceSnapshot {
    let root = FileId::new(1);
    let option = FileId::new(2);
    let metadata = SourceMetadata::new_with_trusted_standard_library(
        root,
        AHashMap::from([
            (root, "/project/main.rue".to_owned()),
            (option, "/project/std/option.rue".to_owned()),
        ]),
        AHashMap::from([
            (root, "main.rue".to_owned()),
            (option, "\0rue-std/option.rue".to_owned()),
        ]),
        AHashSet::from([option]),
    )
    .unwrap();
    SourceSnapshot::new(
        metadata,
        vec![
            (root, Arc::new(root_source.to_owned())),
            (option, Arc::new(option_source.to_owned())),
        ],
    )
    .unwrap()
}

use ahash::{AHashMap, AHashSet};
use std::sync::Arc;

use rue_span::FileId;

use super::*;
use crate::{OptLevel, PreviewFeature, PreviewFeatures, SourceMetadata, SourceSnapshot, Target};

#[test]
fn compiler_session_implementation_has_exact_owner_modules() {
    let facade = include_str!("../session.rs");
    let production = SESSION_PRODUCTION_SOURCE;
    let production_partitions = [
        ("metrics", include_str!("metrics.rs")),
        ("rooted_artifacts", include_str!("rooted_artifacts.rs")),
        (
            "discovery_continuation",
            include_str!("discovery_continuation.rs"),
        ),
        ("frontend_queries", include_str!("frontend_queries.rs")),
        ("revision_lifecycle", include_str!("revision_lifecycle.rs")),
        (
            "import_discovery_owner",
            include_str!("import_discovery_owner.rs"),
        ),
        ("metrics_attempts", include_str!("metrics_attempts.rs")),
        ("program_artifacts", include_str!("program_artifacts.rs")),
        ("rooted_projections", include_str!("rooted_projections.rs")),
        ("session_facade", facade),
    ];
    for (name, source) in production_partitions {
        assert!(!source.trim().is_empty(), "{name} partition is empty");
        assert!(
            production.contains(source),
            "the production-session inventory omitted {name}"
        );
    }
    let owners = [
        ("revision_lifecycle", include_str!("revision_lifecycle.rs")),
        (
            "import_discovery_owner",
            include_str!("import_discovery_owner.rs"),
        ),
        ("metrics_attempts", include_str!("metrics_attempts.rs")),
        ("program_artifacts", include_str!("program_artifacts.rs")),
        ("rooted_projections", include_str!("rooted_projections.rs")),
    ];
    for (name, source) in owners {
        assert_eq!(
            source.matches("impl CompilerSession {").count(),
            1,
            "{name} must remain one cohesive inherent-implementation owner"
        );
        assert_eq!(
            facade.matches(&format!("mod {name};")).count(),
            1,
            "the session facade must declare the {name} owner exactly once"
        );
        assert!(
            production.contains(source),
            "the production-session inventory must include {name} non-vacuously"
        );
        assert!(
            SESSION_SOURCE.contains(source),
            "the whole-session inventory must include {name} non-vacuously"
        );
    }
    assert_eq!(
        production.matches("pub struct CompilerSession {").count(),
        1,
        "CompilerSession must retain one concrete owner"
    );
    assert!(
        !facade.contains("impl CompilerSession {"),
        "the stable session facade cannot regrow phase implementation"
    );
    assert!(
        facade.lines().count() < 450,
        "the stable session facade exceeded its reviewed declaration budget"
    );

    let revision = include_str!("revision_lifecycle.rs");
    let discovery = include_str!("import_discovery_owner.rs");
    let metrics = include_str!("metrics_attempts.rs");
    let program = include_str!("program_artifacts.rs");
    let rooted = include_str!("rooted_projections.rs");
    for (method, owner) in [
        ("pub fn new() -> Self", revision),
        ("pub(crate) fn begin_import_input_request", discovery),
        (
            "pub fn unstable_metrics(&self) -> crate::unstable::MetricsSnapshot",
            metrics,
        ),
        ("pub fn update", program),
        ("pub(crate) fn rooted_cfg(\n", rooted),
    ] {
        assert_eq!(
            production.matches(method).count(),
            1,
            "{method} must retain one session-wide implementation"
        );
        assert!(
            owner.contains(method),
            "{method} moved outside its reviewed owner"
        );
    }

    assert_eq!(
        facade.matches("imports: ImportDiscoveryOwner,").count(),
        1,
        "CompilerSession must store exactly one opaque import owner"
    );
    let import_owner = production
        .split_once("pub(super) struct ImportDiscoveryOwner {")
        .expect("production inventory contains the import owner")
        .1
        .split_once("\n}")
        .expect("import owner has a closed field declaration")
        .0;
    assert!(
        !import_owner.contains("pub(") && !import_owner.contains("pub "),
        "import lifecycle fields must remain private to their owner module"
    );

    // Projection owners can revoke discovery capabilities only through the
    // narrow owner methods; the opaque owner itself is not reachable there.
    for (name, source) in [
        ("revision_lifecycle", revision),
        ("metrics_attempts", metrics),
        ("program_artifacts", program),
        ("rooted_projections", rooted),
    ] {
        assert!(
            !source.contains("self.imports"),
            "{name} reached through the opaque import-discovery owner"
        );
    }
    assert!(program.contains("self.invalidate_import_successor_authority()"));
    assert!(program.contains("self.retain_open_discovery_for_exact_snapshot(snapshot)"));
    assert!(rooted.contains("self.queries.revisioned"));
    for bypass in [
        "canonical_semantic::",
        "canonical_cfg::",
        "RevisionedQueryDatabase::new",
    ] {
        assert!(
            !rooted.contains(bypass),
            "rooted projections bypassed the canonical query database through {bypass}"
        );
    }
}

#[test]
fn phase_three_module_queries_close_the_exact_import_deletion_gate() {
    let production = SESSION_PRODUCTION_SOURCE;
    assert!(!production.contains("RUE-1024 DELETION GATE"));
    let discovery = include_str!("../import_discovery.rs");
    assert!(!discovery.contains("pub fn pending_requests("));
    let revisioned = crate::revisioned_query_database::REVISIONED_DATABASE_SOURCE;
    for family in [
        "compiler.parse-module",
        "compiler.module-index",
        "compiler.lookup-name",
        "compiler.resolve-import",
        "compiler.declaration-body-plan-artifacts",
    ] {
        assert!(
            revisioned.contains(family),
            "missing canonical family {family}"
        );
    }
    assert_eq!(
        revisioned
            .matches(
                "family_with_equality_and_evaluator_and_retained_charge(\n                \
                     \"compiler.declaration-body-plan-artifacts\","
            )
            .count(),
        1,
        "candidate lowering must have one registered artifact family"
    );
    assert!(!revisioned.contains("\"compiler.module-rir\""));
    assert!(!revisioned.contains(&["ModuleRir", "Value"].concat()));
    let candidate_evaluator = include_str!(
        "../revisioned_query_database/registrations/semantic/declaration_body_plan_artifacts.rs"
    );
    assert!(candidate_evaluator.contains("lower_parsed_declaration_body_plan"));
    assert!(!candidate_evaluator.contains("lower_declaration_body_plan("));
    assert!(!candidate_evaluator.contains("lower_module_rir"));

    let canonical_lower = include_str!("../canonical_lower.rs");
    assert!(canonical_lower.contains("compose_module_rir_from_candidate_artifacts"));
    assert!(!canonical_lower.contains("pub(crate) fn lower_declaration_body_plan("));
    for oracle in ["fn lower_module_rir_with_work_internal("] {
        let before = canonical_lower.split(oracle).next().unwrap();
        assert!(
            before.trim_end().ends_with("#[cfg(test)]"),
            "former module-wide lowering helper must remain test-only: {oracle}"
        );
    }
    assert!(!revisioned.contains("ImportModuleDemand"));
    assert!(!revisioned.contains("compiler.import-module-frontier"));
    assert_eq!(
        revisioned
            .matches("RUE-1026 DELETION GATE: this selected-revision compatibility")
            .count(),
        0
    );
    let unstable = include_str!("../unstable.rs");
    assert_eq!(
        unstable
            .matches("Full-plan host compatibility adapter. RUE-1026")
            .count(),
        0
    );
}

#[test]
fn import_discovery_has_no_public_bypass_authority() {
    let discovery = include_str!("../import_discovery.rs")
        .split("\n#[cfg(test)]\nmod tests {")
        .next()
        .unwrap();
    let session = SESSION_PRODUCTION_SOURCE;
    assert!(!discovery.contains("RUE-1033 DELETION/REPLACEMENT GATE"));
    for declaration in [
        "pub fn import_discovery_plan(",
        "pub fn stage_import_discovery(",
        "pub fn close_import_discovery(",
    ] {
        assert!(
            !session.contains(declaration),
            "public import-discovery bypass returned: {declaration}"
        );
    }

    let unstable = include_str!("../unstable.rs");
    let begin = unstable
        .split_once("pub fn begin_import_input_request(")
        .unwrap()
        .1
        .split_once(") -> crate::CompileResult<ImportInputRevision>")
        .unwrap()
        .0;
    assert!(!begin.contains("ImportObservationLedger"));
    assert!(!begin.contains("carried_ledger"));
    for boundary in [
        "pub fn stage_import_input_request(",
        "pub fn close_import_input_request(",
    ] {
        assert!(
            unstable.contains(boundary),
            "canonical import boundary is missing: {boundary}"
        );
    }
}

pub(super) fn snapshot(entries: &[(u32, &str, &str, &str)], root: u32) -> SourceSnapshot {
    let physical = entries
        .iter()
        .map(|(id, path, _, _)| (FileId::new(*id), (*path).to_owned()))
        .collect::<AHashMap<_, _>>();
    let logical = entries
        .iter()
        .map(|(id, _, logical, _)| (FileId::new(*id), (*logical).to_owned()))
        .collect::<AHashMap<_, _>>();
    let metadata = SourceMetadata::new(FileId::new(root), physical, logical).unwrap();
    SourceSnapshot::new(
        metadata,
        entries
            .iter()
            .map(|(id, _, _, text)| (FileId::new(*id), Arc::new((*text).to_owned())))
            .collect(),
    )
    .unwrap()
}

#[test]
fn o3_publishes_nested_unrolled_work_for_canonical_slot_loops() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn main() -> i32 { let mut outer: i32 = 0; let mut total: i32 = 0; while outer < 2 { let mut inner: i32 = 0; while inner < 2 { total = total + outer * 10 + inner; inner = inner + 1; } @dbg(total); outer = outer + 1; } total }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let o2 = session
        .rooted_cfg(&CompileOptions {
            opt_level: OptLevel::O2,
            ..CompileOptions::default()
        })
        .unwrap();
    assert_eq!(o2.work().cfg.optimization_loops_unrolled, 0);
    session.update(&source).into_result().unwrap();
    let o3 = session
        .rooted_cfg(&CompileOptions {
            opt_level: OptLevel::O3,
            ..CompileOptions::default()
        })
        .unwrap();
    assert_eq!(o3.work().cfg.optimization_loops_unrolled, 2);
    assert_eq!(o3.work().cfg.optimization_loops_analyzed, 2);
    assert_eq!(
        o3.work().cfg.optimization_passes,
        crate::canonical_semantic::CfgOptimizationWork {
            // Includes the final observed-no-progress cleanup round.
            constopt_fold_attempts: 425,
            constopt_folded: 26,
            constopt_loads_rewritten: 0,
            peephole_divmods_reduced: 0,
            peephole_identities_rewired: 6,
            simplify_blocks_scanned: 38,
            simplify_branches_folded: 0,
            simplify_switches_folded: 0,
            simplify_edges_threaded: 0,
            simplify_forwarders_resolved: 0,
            simplify_blocks_merged: 15,
            dce_instructions_removed: 123,
            dce_blocks_removed: 28,
            forward_insts_scanned: 189,
            forward_loads_single_write: 0,
            forward_loads_block_local: 7,
            forward_rule1_dominance_pairs_checked: 0,
            forward_dominator_computations: 0,
            cse_insts_scanned: 255,
            cse_duplicates_replaced: 55,
            cse_max_table_entries_sum: 11,
            cse_dominator_computations: 4,
            preheader_normalization_forest_computations: 1,
            preheader_normalization_loops_examined: 2,
            preheader_normalization_preheaders_materialized: 0,
            preheader_normalization_verifier_dominator_computations: 0,
            licm_forest_computations: 1,
            licm_def_block_scans: 1,
            licm_loops_analyzed: 2,
            licm_instructions_examined: 48,
            licm_slot_fact_instructions_scanned: 48,
            licm_slot_fact_entries_initialized: 3,
            licm_slot_fact_workspace_growths: 1,
            // Production-pipeline sentinels: candidate use-index work must
            // survive batch publication and rooted work projection.
            licm_use_index_users_visited: 36,
            licm_use_index_edges_visited: 12,
            licm_use_index_domain_entries_initialized: 42,
            licm_candidate_dependencies: 2,
            licm_worklist_pops: 15,
            licm_invariants_hoisted: 15,
            // Deliberate regression sentinel: production O3 must surface the
            // reusable LICM discovery workspace growth, not discard it.
            licm_hoist_workspace_growths: 1,
            unroll_forest_computations: 3,
            unroll_loops_analyzed: 2,
            unroll_loops_unrolled: 2,
            unroll_budget_refusals: 0,
            unroll_shape_refusals: 0,
            unroll_blocks_cloned: 22,
            unroll_values_cloned: 110,
            unroll_instructions_cloned: 110,
            publication_verifier_dominator_computations: 1,
            accessor_splice_imported_callee_verifier_dominator_computations: 0,
            accessor_splice_preoptimization_verifier_dominator_computations: 0,
            general_inline_splice_imported_callee_verifier_dominator_computations: 0,
            inline_splice_pre_reoptimization_verifier_dominator_computations: 0,
        }
    );
}

#[test]
fn cleanup_handles_builder_drop_flags_at_o1_and_o2() {
    let source = snapshot(
        &[((
            1,
            "/p/main.rue",
            "main.rue",
            "struct D { v: i32 }\ndrop fn D(self) { @dbg(self.v); }\nfn take(d: D) {}\nfn main() -> i32 { let d = D { v: 7 }; if true { take(d); } 0 }",
        ))],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let assert_ownership_shape = |output: &crate::RootedCfgOutput, expect_take_call: bool| {
        let main = output
            .functions()
            .iter()
            .find(|unit| unit.definition_source_name() == Some("main"))
            .unwrap();
        assert!(
            main.cfg()
                .blocks()
                .iter()
                .all(|block| match block.terminator {
                    rue_cfg::Terminator::Branch { cond, .. } => !matches!(
                        main.cfg().get_inst(cond).data,
                        rue_cfg::CfgInstData::BoolConst(_)
                    ),
                    _ => true,
                })
        );
        assert_eq!(
            main.cfg()
                .blocks()
                .iter()
                .any(|block| matches!(block.terminator, rue_cfg::Terminator::Branch { .. })),
            expect_take_call,
            "O1 retains the dynamic drop guard; O2 inlines and resolves it"
        );
        let main_source_calls = main
            .cfg()
            .blocks()
            .iter()
            .flat_map(|block| block.insts.iter())
            .filter_map(|value| match main.cfg().get_inst(*value).data {
                rue_cfg::CfgInstData::Call {
                    runtime: None,
                    name,
                    ..
                } => Some(main.interner().resolve(&name)),
                _ => None,
            })
            .collect::<Vec<_>>();
        if expect_take_call {
            assert_eq!(main_source_calls.len(), 1);
            assert!(main_source_calls[0].ends_with("__take"));
        } else {
            assert!(main_source_calls.is_empty(), "O2 should inline `take`");
        }
        assert!(main.cfg().blocks().iter().any(|block| matches!(
            block.terminator,
            rue_cfg::Terminator::Return { value: Some(value) }
                if matches!(main.cfg().get_inst(value).data, rue_cfg::CfgInstData::Const(0))
        )));

        let drops_by_function = output
            .functions()
            .iter()
            .map(|unit| {
                let drops = unit
                    .cfg()
                    .blocks()
                    .iter()
                    .flat_map(|block| block.insts.iter())
                    .filter(|value| {
                        matches!(
                            unit.cfg().get_inst(**value).data,
                            rue_cfg::CfgInstData::Drop { .. }
                        )
                    })
                    .count();
                (unit.definition_source_name(), drops)
            })
            .collect::<Vec<_>>();
        let take_drops = drops_by_function
            .iter()
            .find(|(name, _)| *name == Some("take"))
            .map(|(_, drops)| *drops);
        assert_eq!(
            take_drops,
            expect_take_call.then_some(1),
            "O1 keeps callee ownership while O2 transfers its drop into the inlined caller: {drops_by_function:?}"
        );
        assert_eq!(
            drops_by_function
                .iter()
                .find(|(name, _)| *name == Some("main"))
                .map(|(_, drops)| *drops),
            Some(1),
            "the caller must retain its flag-guarded fallback drop: {drops_by_function:?}"
        );

        let debug_calls = output
            .functions()
            .iter()
            .flat_map(|unit| {
                unit.cfg()
                    .blocks()
                    .iter()
                    .flat_map(|block| block.insts.iter())
                    .filter(|value| {
                        matches!(
                            unit.cfg().get_inst(**value).data,
                            rue_cfg::CfgInstData::Intrinsic {
                                operation: rue_air::IntrinsicOperation::DebugI64,
                                ..
                            }
                        )
                    })
            })
            .count();
        assert_eq!(
            debug_calls, 1,
            "the destructor's observable body must survive"
        );
    };
    let o1 = session
        .rooted_cfg(&CompileOptions {
            opt_level: OptLevel::O1,
            ..CompileOptions::default()
        })
        .unwrap();
    assert_ownership_shape(&o1, true);
    assert!(o1.work().cfg.optimization_passes.simplify_branches_folded > 0);
    assert!(o1.work().cfg.optimization_passes.dce_blocks_removed > 0);
    assert!(o1.work().cfg.optimization_passes.dce_instructions_removed > 0);

    session.update(&source).into_result().unwrap();
    let o2 = session
        .rooted_cfg(&CompileOptions {
            opt_level: OptLevel::O2,
            ..CompileOptions::default()
        })
        .unwrap();
    assert_ownership_shape(&o2, false);
    assert!(o2.work().cfg.optimization_passes.simplify_branches_folded > 0);
    assert!(o2.work().cfg.optimization_passes.dce_blocks_removed > 0);
    assert!(o2.work().cfg.optimization_passes.dce_instructions_removed > 0);
}

fn c_ffi_options() -> CompileOptions {
    CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::CFfi]),
        ..CompileOptions::default()
    }
}

#[test]
fn rooted_foreign_conflict_diagnostic_orders_sites_by_source_not_query_order() {
    let source = snapshot(
        &[
            (
                10,
                "/p/main.rue",
                "main.rue",
                "const a = @import(\"a.rue\");\n\
                     const b = @import(\"b.rue\");\n\
                     fn main() -> i32 { 0 }",
            ),
            (
                40,
                "/p/a.rue",
                "a.rue",
                "extern \"C\" { fn shared(x: i64) -> i64; }",
            ),
            (
                2,
                "/p/b.rue",
                "b.rue",
                "extern \"C\" { fn shared() -> bool; }",
            ),
        ],
        10,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);
    let errors = session.rooted_cfg(&c_ffi_options()).unwrap_err();
    let error = errors
        .iter()
        .find(|error| matches!(error.kind, ErrorKind::ForeignSignatureConflict(_)))
        .unwrap_or_else(|| panic!("rooted declaration projection reports E1107: {errors:?}"));
    let ErrorKind::ForeignSignatureConflict(payload) = &error.kind else {
        unreachable!("just matched")
    };
    assert_eq!(payload.symbol, "shared");
    assert_eq!(payload.declared, "fn() -> bool");
    assert_eq!(payload.previously_declared, "fn(i64) -> i64");
    let primary = error.span().expect("E1107 has a primary declaration span");
    let first = error
        .diagnostic()
        .labels
        .iter()
        .find(|label| label.message == "first declared here")
        .expect("E1107 labels the first declaration")
        .span;
    assert!(
        (first.file_id.index(), first.start) < (primary.file_id.index(), primary.start),
        "diagnostic source order must not depend on projection traversal: {error:?}"
    );
}

#[test]
fn rooted_foreign_conflict_explains_same_spelling_with_distinct_nominals() {
    let source = snapshot(
        &[
            (
                1,
                "/p/main.rue",
                "main.rue",
                "const a = @import(\"a.rue\");\n\
                     const b = @import(\"b.rue\");\n\
                     fn main() -> i32 { 0 }",
            ),
            (
                2,
                "/p/a.rue",
                "a.rue",
                "@repr(c)\n\
                     pub struct Point { x: i32, y: i32 }\n\
                     extern \"C\" { fn takes(p: Point) -> i32; }",
            ),
            (
                3,
                "/p/b.rue",
                "b.rue",
                "@repr(c)\n\
                     pub struct Point { x: i64 }\n\
                     extern \"C\" { fn takes(p: Point) -> i32; }",
            ),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);
    let errors = session.rooted_cfg(&c_ffi_options()).unwrap_err();
    let error = errors
        .iter()
        .find(|error| matches!(error.kind, ErrorKind::ForeignSignatureConflict(_)))
        .unwrap_or_else(|| panic!("distinct nominal identities report E1107: {errors:?}"));
    assert!(error.diagnostic().notes.iter().any(|note| {
        note.0
            .contains("spelled alike but resolve to different types")
    }));
}

fn base() -> SourceSnapshot {
    snapshot(
        &[
            (7, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }"),
            (2, "/p/a.rue", "a.rue", "fn a() {}"),
        ],
        7,
    )
}

#[test]
fn warm_compiler_queries_report_bounded_runtime_retention() {
    let source = base();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    let cold = session.unstable_metrics().retention();
    assert!(cold.retained_query_records > 0);
    assert!(cold.retained_bytes > 0);
    assert!(cold.dependency_pins > 0);
    assert!(cold.retained_bytes <= cold.retained_byte_budget);
    assert!(cold.dependency_pins <= cold.dependency_pin_budget);

    session.rooted_cfg(&options).unwrap();
    let warm = session.unstable_metrics().retention();
    assert_eq!(warm.retained_query_records, cold.retained_query_records);
    assert_eq!(warm.retained_bytes, cold.retained_bytes);
    assert_eq!(warm.dependency_pins, cold.dependency_pins);
    assert!(warm.peak_retained_bytes >= warm.retained_bytes);
    assert!(warm.peak_dependency_pins >= warm.dependency_pins);
}

#[test]
fn unstable_metrics_observe_live_query_runtime_work() {
    let source = base();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let merged = session.merge().unwrap();
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let before = session.queries.revisioned.runtime_metrics_for_test();

    session
        .queries
        .revisioned
        .projected_declaration_shells(revision, merged.ast(), rue_query::CancellationToken::new())
        .unwrap();

    let live = session.queries.revisioned.runtime_metrics_for_test();
    assert!(live.validation.traversals > before.validation.traversals);
    let observed = session.unstable_metrics().query_runtime();
    assert_eq!(observed.claims, live.claims);
    assert_eq!(observed.reuses, live.reuses);
    assert_eq!(observed.joins, live.joins);
    assert_eq!(observed.declined_joins, live.declined_joins);
    assert_eq!(observed.body_completions, live.body_completions);
    assert_eq!(observed.red_publications, live.red_publications);
    assert_eq!(observed.green_publications, live.green_publications);
    assert_eq!(observed.cancellations, live.cancellations);
    assert_eq!(observed.cycles, live.cycles);
    assert_eq!(observed.validation, live.validation.into());
    assert_eq!(observed.retention_enforcements, live.retention_enforcements);
    assert_eq!(observed.retention_scan_entries, live.retention_scan_entries);
}

#[test]
fn absent_trusted_option_parks_the_rooted_attempt_with_exact_demand_and_anchor() {
    // RUE-1112: a freestanding program whose reached `main` body uses a
    // fallible intrinsic while NO trusted std module is present. The
    // rooted attempt must park with exactly the `option.rue` demand, anchored
    // on the demanding body (`main`), and must NOT run or publish any body
    // transaction — the unsatisfied prerequisite stops the worklist before it
    // enters `body_transaction`.
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn main() -> i32 { let _ = @parse_i64(\"1\"); 0 }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let park = match session.rooted_or_toolchain_park(&CompileOptions::default()) {
        RootedParkOutcome::Parked(park) => park,
        RootedParkOutcome::Ready => {
            panic!("expected a trusted-toolchain park, got successful analysis")
        }
        RootedParkOutcome::Errors(errors) => {
            panic!("expected a trusted-toolchain park, got errors: {errors:?}")
        }
        RootedParkOutcome::Canceled => panic!("an uncanceled probe cannot report cancellation"),
    };

    // Exact demand set: exactly the trusted std `Option` module.
    let demands: Vec<&str> = park
        .demands()
        .iter()
        .map(crate::TrustedToolchainModuleDemand::logical_path)
        .collect();
    assert_eq!(demands, vec![crate::OPTION_MODULE_LOGICAL_PATH]);

    // Exact requester anchor: the demanding body's stable key (`main`).
    assert_eq!(park.requesters().len(), 1);
    let anchor = &park.requesters()[0];
    assert_eq!(anchor.name(), "main");
    assert_eq!(anchor.kind(), crate::StableDefinitionKind::Function);

    // No body transaction ran or published a terminal.
    assert!(
        !session.queries.revisioned.any_body_transaction_terminal(),
        "the park must precede any body transaction",
    );
}

/// RUE-2174: the toolchain probe runs under the request's own token. A
/// request canceled before admission or during its body-closure work settles
/// nothing — no terminal, no park, no diagnostics — and the next probe over
/// the same session parks with the exact demand a fresh session would.
#[test]
fn canceled_toolchain_probe_settles_nothing_and_recovers() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn main() -> i32 { let _ = @parse_i64(\"1\"); 0 }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let options = CompileOptions::default();

    // Before admission.
    let canceled = rue_query::CancellationToken::new();
    canceled.cancel();
    assert!(matches!(
        session.rooted_or_toolchain_park_with_cancellation(&options, canceled),
        RootedParkOutcome::Canceled
    ));
    assert!(!session.queries.revisioned.any_body_transaction_terminal());

    // During the body-closure work every semantic consumer shares.
    let token = rue_query::CancellationToken::new();
    crate::session::set_rooted_cancellation_tripwire(Some((
        token.clone(),
        crate::session::RootedCancellationSite::BodyClosure,
    )));
    let outcome = session.rooted_or_toolchain_park_with_cancellation(&options, token.clone());
    crate::session::set_rooted_cancellation_tripwire(None);
    assert!(token.is_canceled(), "the tripwire must have fired");
    assert!(matches!(outcome, RootedParkOutcome::Canceled));
    assert!(!session.queries.revisioned.any_body_transaction_terminal());

    // Recovery: a live request parks with exactly the demand a fresh session
    // reports, so the canceled attempts left no park attached and no state
    // behind.
    let park = match session
        .rooted_or_toolchain_park_with_cancellation(&options, rue_query::CancellationToken::new())
    {
        RootedParkOutcome::Parked(park) => park,
        RootedParkOutcome::Ready => panic!("expected a trusted-toolchain park"),
        RootedParkOutcome::Errors(errors) => panic!("expected a park, got errors: {errors:?}"),
        RootedParkOutcome::Canceled => panic!("a live token cannot report cancellation"),
    };
    let demands: Vec<&str> = park
        .demands()
        .iter()
        .map(crate::TrustedToolchainModuleDemand::logical_path)
        .collect();
    assert_eq!(demands, vec![crate::OPTION_MODULE_LOGICAL_PATH]);
    assert_eq!(park.requesters().len(), 1);
    assert_eq!(park.requesters()[0].name(), "main");
}

/// RUE-2174: a listing canceled before admission or during its closure
/// analysis reports neither a partial inventory nor diagnostics, and the next
/// listing over the same session is byte-for-byte the fresh one: every test
/// listed, the broken one's diagnostics beside it.
#[test]
fn canceled_test_inventory_reports_nothing_and_recovers() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn main() -> i32 { 0 }\n\
             test \"broken\" { let _bad: i32 = true; }\n\
             test \"fine\" { }\n",
        )],
        1,
    );
    let options = test_declaration_options(crate::RootSelection::Tests);
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let canceled = crate::unstable::CompilationCancellation::new();
    canceled.cancel();
    assert!(matches!(
        crate::unstable::cancellable_test_inventory(&mut session, &options, canceled),
        crate::unstable::CancellableTestListingOutcome::Canceled
    ));

    let cancellation = crate::unstable::CompilationCancellation::new();
    let probe = rue_query::CancellationToken::new();
    crate::session::set_rooted_cancellation_tripwire(Some((
        probe.clone(),
        crate::session::RootedCancellationSite::BodyClosure,
    )));
    // The tripwire cancels the query token; the host-facing handle observes it
    // through the same shared state.
    let outcome = crate::unstable::cancellable_test_inventory(
        &mut session,
        &options,
        cancellation_from_token(&probe),
    );
    crate::session::set_rooted_cancellation_tripwire(None);
    assert!(probe.is_canceled(), "the tripwire must have fired");
    assert!(matches!(
        outcome,
        crate::unstable::CancellableTestListingOutcome::Canceled
    ));
    drop(cancellation);

    let listed = match crate::unstable::cancellable_test_inventory(
        &mut session,
        &options,
        crate::unstable::CompilationCancellation::new(),
    ) {
        crate::unstable::CancellableTestListingOutcome::Completed(listing) => listing,
        crate::unstable::CancellableTestListingOutcome::Errors(errors) => {
            panic!("a live listing analyzes: {errors:?}")
        }
        crate::unstable::CancellableTestListingOutcome::Canceled => {
            panic!("a live token cannot report cancellation")
        }
    };
    let mut fresh = CompilerSession::new();
    fresh.update(&source).into_result().unwrap();
    let expected = crate::unstable::test_inventory(&mut fresh, &options).unwrap();
    assert_eq!(listed.inventory, expected.inventory);
    assert_eq!(
        listed.failure_diagnostics.as_slice(),
        expected.failure_diagnostics.as_slice()
    );
    let ids = listed
        .inventory
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, vec!["main.rue::broken", "main.rue::fine"]);
    assert!(
        listed
            .failure_diagnostics
            .iter()
            .any(|error| matches!(error.kind, rue_error::ErrorKind::TypeMismatch { .. }))
    );
}

/// The host-facing cancellation handle over a query token a test already
/// holds, so a tripwire armed on the token is observed by the request.
fn cancellation_from_token(
    token: &rue_query::CancellationToken,
) -> crate::unstable::CompilationCancellation {
    crate::unstable::CompilationCancellation::from_token_for_test(token.clone())
}

#[test]
fn already_reached_parks_batch_into_one_park_with_unioned_demands_and_anchors() {
    // RUE-1112 C2: two reached helper bodies demand different trusted modules
    // (a: parse -> Option; b: read_line -> Option+StrBuf) while no trusted std
    // is present. `main` reaches both, then the first to park must batch the
    // remaining already-reached body: ONE park carrying the UNION of absent
    // modules ([Option, StrBuf]) and BOTH requester anchors, so a single
    // successor acquisition satisfies everything.
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn a() -> i32 { let _ = @parse_i64(\"1\"); 0 }\n\
                 fn b() -> i32 { let _ = @read_line(); 0 }\n\
                 fn main() -> i32 { a() + b() }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let park = match session.rooted_or_toolchain_park(&CompileOptions::default()) {
        RootedParkOutcome::Parked(park) => park,
        RootedParkOutcome::Ready => panic!("expected a batched park, got ready analysis"),
        RootedParkOutcome::Errors(errors) => {
            panic!("expected a batched park, got errors: {errors:?}")
        }
        RootedParkOutcome::Canceled => panic!("an uncanceled probe cannot report cancellation"),
    };

    // Union of absent modules across both already-reached bodies, sorted.
    let demands: Vec<&str> = park
        .demands()
        .iter()
        .map(crate::TrustedToolchainModuleDemand::logical_path)
        .collect();
    assert_eq!(
        demands,
        vec![
            crate::OPTION_MODULE_LOGICAL_PATH,
            crate::STRBUF_MODULE_LOGICAL_PATH
        ]
    );

    // Both demanding bodies contribute a requester anchor. That both `a` and
    // `b` appear proves neither transacted before the park — each was still
    // pending and got projected into the one batch (`main`, which has no
    // fallible intrinsic, does run its transaction first, as expected).
    let anchors: std::collections::BTreeSet<&str> =
        park.requesters().iter().map(|key| key.name()).collect();
    assert_eq!(anchors, std::collections::BTreeSet::from(["a", "b"]));
}

// ---- RUE-1112: trusted-toolchain continuation + successor publication ----

#[test]
fn stable_no_filesystem_boundary_classifies_unsatisfied_toolchain_input_not_ice() {
    // RUE-1112 C3: the stable no-filesystem `rooted_cfg` entry cannot
    // acquire, so an unsatisfied trusted-toolchain demand for otherwise-valid
    // source is a deterministic CONTRACT failure, never an ICE (E9000).
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn main() -> i32 { let _ = @parse_i64(\"1\"); 0 }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let errors = session.rooted_cfg(&CompileOptions::default()).unwrap_err();
    let error = errors.first().expect("unsatisfied toolchain input error");
    assert!(
        matches!(
            error.kind,
            rue_error::ErrorKind::UnsatisfiedTrustedToolchainInput(_)
        ),
        "expected an unsatisfied-trusted-toolchain-input classification, got {:?}",
        error.kind
    );
    assert_ne!(error.kind.code(), rue_error::ErrorCode::INTERNAL_ERROR);
    assert_eq!(
        error.kind.code(),
        rue_error::ErrorCode::UNSATISFIED_TRUSTED_TOOLCHAIN_INPUT
    );
}

#[test]
fn provider_observation_counters_record_exact_production_work() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn helper(x: i32) -> i32 { x + 1 } fn main() -> i32 { helper(2) }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("the program analyzes");
    let metrics = crate::unstable::provider_observation_metrics(&session);
    assert_eq!(
        metrics.name_lookups, 4,
        "the two distinct named primitive signatures each perform their canonical file-alias probe, \
         and the unqualified call resolves on its file-local function probe — the function-valued \
         `const` alias probe runs only when that one misses (RUE-2161): {metrics:?}"
    );
    assert_eq!(metrics.import_lookups, 0);
    assert_eq!(metrics.method_candidates, 0);
    assert_eq!(metrics.operator_candidates, 0);
    assert_eq!(metrics.declaration_facts, 6, "{metrics:?}");
    assert_eq!(
        metrics.identity_facts, 3,
        "one exact function payload must serve every body-transaction consumer: {metrics:?}"
    );
    assert_eq!(metrics.signature_facts, 3, "{metrics:?}");
    assert_eq!(metrics.materializations, 2, "{metrics:?}");
    assert_eq!(metrics.function_materializations, 2, "{metrics:?}");
    assert_eq!(
        metrics.function_materialization_reuses, 3,
        "the provider host must pass its already-read function payload into call-signature minting: {metrics:?}"
    );
    assert_eq!(
        metrics.materializations,
        metrics.shared_payload_materializations + metrics.owned_payload_materializations,
        "the durable materialization aggregate must be exactly partitioned by payload ownership"
    );
    assert_eq!(
        metrics.materializations,
        metrics.const_materializations
            + metrics.nominal_materializations
            + metrics.function_materializations
            + metrics.method_materializations,
        "the durable materialization aggregate must be exactly partitioned by declaration kind"
    );
    assert_eq!(
        metrics.declaration_facts,
        metrics.identity_facts + metrics.signature_facts + metrics.type_facts + metrics.const_facts,
        "the declaration aggregate must be exactly partitioned by real fact families"
    );
    assert_eq!(metrics.anonymous_facts, 0);
    assert_eq!(metrics.producer_facts, 0);
    assert_eq!(metrics.toolchain_facts, 4);
    assert_eq!(metrics.import_named_nominal_probes, 0, "{metrics:?}");
    assert_eq!(metrics.import_named_nominals_registered, 0, "{metrics:?}");
}

#[test]
fn repeated_named_imports_register_their_identity_closure_once_per_body() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Item { value: i32 } \
                 fn identity(item: Item) -> Item { item } \
                 fn main() -> i32 { identity(Item { value: 7 }).value }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("the program analyzes");

    let metrics = crate::unstable::provider_observation_metrics(&session);
    assert_eq!(
        metrics.name_lookups, 13,
        "the first Item payload must serve type minting and endpoint installation without repeating \
         candidate/destructor lookups; signature and struct-literal names also perform their \
         canonical file-const alias probes, while the unqualified call resolves on its file-local \
         function probe alone (RUE-2161): {metrics:?}"
    );
    assert_eq!(metrics.declaration_facts, 10, "{metrics:?}");
    assert_eq!(metrics.identity_facts, 5, "{metrics:?}");
    assert_eq!(metrics.signature_facts, 5, "{metrics:?}");
    assert_eq!(metrics.materializations, 3, "{metrics:?}");
    assert_eq!(metrics.nominal_materializations, 1, "{metrics:?}");
    assert_eq!(metrics.nominal_materialization_reuses, 3, "{metrics:?}");
    assert_eq!(metrics.function_materializations, 2, "{metrics:?}");
    assert_eq!(
        metrics.function_materialization_reuses, 3,
        "the provider host must not re-fetch an already-read callable payload: {metrics:?}"
    );
    assert_eq!(
        metrics.materializations,
        metrics.shared_payload_materializations + metrics.owned_payload_materializations,
        "the durable materialization aggregate must be exactly partitioned by payload ownership"
    );
    assert_eq!(
        metrics.materializations,
        metrics.const_materializations
            + metrics.nominal_materializations
            + metrics.function_materializations
            + metrics.method_materializations,
        "the durable materialization aggregate must be exactly partitioned by declaration kind"
    );
    assert!(
        metrics.import_nominal_registration_requests > 0,
        "named types must enter the imported-type registration path: {metrics:?}"
    );
    assert!(
        metrics.import_named_nominal_complete_hits > 0,
        "repeated named imports in one body must hit the complete closure cache: {metrics:?}"
    );
    assert_eq!(
        metrics.import_named_nominal_probes,
        metrics.import_named_nominal_complete_hits
            + metrics.import_named_nominal_cycle_hits
            + metrics.import_named_nominals_registered,
        "every successful named probe must be a complete hit, a cycle break, or a fresh registration"
    );
}

#[test]
fn recursive_named_import_identity_closure_terminates() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "enum List { Nil, More(ptr const List) } \
                 fn identity(value: List) -> List { value } \
                 fn main() -> i32 { let _value = identity(List.Nil); 0 }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("recursive named imports use the in-progress cycle break");
    let metrics = crate::unstable::provider_observation_metrics(&session);
    assert!(
        metrics.import_named_nominal_cycle_hits > 0,
        "the recursive List edge must exercise the in-progress cycle marker: {metrics:?}"
    );
    assert_eq!(
        metrics.import_named_nominal_probes,
        metrics.import_named_nominal_complete_hits
            + metrics.import_named_nominal_cycle_hits
            + metrics.import_named_nominals_registered,
        "every successful recursive named probe must be classified exactly once"
    );
}

#[test]
fn published_lookup_root_lease_retains_production_body_lookups() {
    // Production body analysis publishes its exact lookup-name terminals
    // into the session lease. The lease owns retention independently from
    // the request-scoped provider that observed those terminals.
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn helper(x: i32) -> i32 { x + 1 } fn main() -> i32 { helper(2) }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("the program analyzes");

    let metrics = crate::unstable::lookup_pressure_metrics(&session);
    assert!(metrics.published_roots > 0, "{metrics:?}");
    assert!(metrics.leased_terminals > 0, "{metrics:?}");
    assert!(metrics.retained_logical_keys > 0, "{metrics:?}");
    assert!(metrics.retained_family_nodes > 0, "{metrics:?}");
    assert!(metrics.retained_family_terminals > 0, "{metrics:?}");
    assert_eq!(
        metrics.protected_growth, 0,
        "no lease supersession grew a family"
    );
    assert_eq!(
        metrics.evictions, 0,
        "no lease supersession evicted a terminal"
    );
    assert_eq!(metrics.rederivations_after_eviction, 0);
    // Exact lookup collection runs through the same provider-backed body
    // transaction as production analysis.
    assert!(
        crate::unstable::provider_observation_metrics(&session).name_lookups > 0,
        "production lookup terminals must be observed by the provider"
    );
}

#[test]
fn successful_closure_retires_unreachable_and_deleted_body_lookup_roots() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> i32 { 1 } fn main() -> i32 { helper() }",
        )],
        1,
    );
    let unreachable = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> i32 { 1 } fn main() -> i32 { 0 }",
        )],
        1,
    );
    let deleted = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }")],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("initial closure analyzes");
    let initial = crate::unstable::lookup_pressure_metrics(&session);
    assert_eq!(initial.published_roots, 2, "{initial:?}");

    session.update(&unreachable).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("unreachable successor analyzes");
    let after_unreachable = crate::unstable::lookup_pressure_metrics(&session);
    assert_eq!(
        after_unreachable.published_roots, 1,
        "helper root must retire when it leaves the reached closure: {after_unreachable:?}"
    );

    session.update(&deleted).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("deleted successor analyzes");
    let after_deleted = crate::unstable::lookup_pressure_metrics(&session);
    assert_eq!(
        after_deleted.published_roots, 1,
        "deleting an already-unreachable body cannot resurrect its root: {after_deleted:?}"
    );
}

#[test]
fn nested_duplicate_parameter_diagnostics_rejoin_the_exact_current_occurrence() {
    for source_text in [
        "struct S {\n    fn m(self, a: i32, a: i32) {}\n}\nfn main() {}",
        "struct S {\n    fn make(a: i32, a: i32) {}\n}\nfn main() {}",
    ] {
        let duplicate_start = source_text
            .rfind("a: i32")
            .expect("fixture contains the duplicate parameter");
        let expected = rue_span::Span::with_file(
            FileId::new(1),
            duplicate_start as u32,
            (duplicate_start + "a: i32".len()) as u32,
        );
        let source = snapshot(&[(1, "/p/main.rue", "main.rue", source_text)], 1);
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        let errors = session.rooted_cfg(&CompileOptions::default()).unwrap_err();
        let error = errors.first().expect("duplicate parameter diagnostic");
        assert!(
            error.to_string().contains("duplicate parameter name 'a'"),
            "unexpected diagnostic: {error}"
        );
        assert_eq!(error.span(), Some(expected));
    }
}

#[test]
fn anonymous_comptime_producer_failure_is_a_deterministic_diagnostic() {
    let source = SourceSnapshot::single(
            "main.rue",
            "fn empty() -> type {\n    struct { }\n}\nfn main() -> i32 {\n    let E = empty();\n    0\n}",
        )
        .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let first = session
        .rooted_cfg(&CompileOptions::default())
        .expect_err("empty anonymous struct is rejected");
    let second = session
        .rooted_cfg(&CompileOptions::default())
        .expect_err("the retained producer failure remains deterministic");

    assert_eq!(first, second);
    assert_eq!(first.len(), 1, "unexpected diagnostics: {first:?}");
    let diagnostic = first.first().unwrap();
    assert!(
        matches!(&diagnostic.kind, ErrorKind::EmptyStruct),
        "producer failure must remain a source diagnostic, not request cancellation: {diagnostic:?}"
    );
}

#[test]
fn keyed_destructor_validity_preserves_production_diagnostics_and_spans() {
    for (source_text, marker, message) in [
        (
            "drop fn Missing(self) {}\nfn main() {}",
            "drop fn Missing(self) {}",
            "unknown type 'Missing' in destructor",
        ),
        (
            "struct S {}\ndrop fn S(self) {}\ndrop fn S(self) {}\nfn main() {}",
            "drop fn S(self) {}",
            "duplicate destructor for type 'S'",
        ),
    ] {
        let declaration_start = source_text
            .rfind(marker)
            .expect("fixture contains the rejected destructor");
        let expected = rue_span::Span::with_file(
            FileId::new(1),
            declaration_start as u32,
            (declaration_start + marker.len()) as u32,
        );
        let source = snapshot(&[(1, "/p/main.rue", "main.rue", source_text)], 1);
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        let errors = session.rooted_cfg(&CompileOptions::default()).unwrap_err();
        let error = errors.first().expect("destructor validity diagnostic");
        assert!(
            error.to_string().contains(message),
            "unexpected diagnostic: {error}"
        );
        assert_eq!(error.span(), Some(expected));
    }
}

#[test]
fn nested_layout_change_invalidates_only_layout_consumers() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Inner { a: i32 }\nstruct Outer { inner: Inner }\nfn consume(value: Outer) -> i32 { value.inner.a }\nfn unaffected() -> i32 { 7 }\nfn main() -> i32 { consume(Outer { inner: Inner { a: 1 } }) + unaffected() }",
        )],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Inner { a: i32, b: i32 }\nstruct Outer { inner: Inner }\nfn consume(value: Outer) -> i32 { value.inner.a }\nfn unaffected() -> i32 { 7 }\nfn main() -> i32 { consume(Outer { inner: Inner { a: 1, b: 2 } }) + unaffected() }",
        )],
        1,
    );
    let options = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let consume_key = body_query_key(&mut session, &options, "consume");
    let consume_transaction = retained_body_transaction(&session, &consume_key).2;
    assert!(
        consume_transaction.references().0.iter().any(|reference| {
            matches!(
                reference,
                crate::body_query::BodyReference::Type(crate::TypeInstanceKey::Nominal(
                    crate::NominalInstanceKey::Named(definition)
                )) if definition.name() == "Inner"
            )
        }),
        "{consume_transaction:?}"
    );
    let dependency_nodes = retained_body_dependency_nodes(&session, &consume_key);
    assert!(
        dependency_nodes
            .iter()
            .any(|node| node.contains("signature") && node.contains("Inner")),
        "{dependency_nodes:?}"
    );
    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(warm.work().cfg.cfg_reuses, 1);
    assert_eq!(warm.work().cfg.cfg_builds_attempted, 2);
    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        format!("{:?}", warm.functions()),
        format!("{:?}", fresh.functions())
    );
}

#[test]
fn pointer_only_consumer_ignores_pointee_layout_but_field_consumer_rebuilds() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Foo { a: i32 }\nfn pointer_only(value: ptr const Foo) -> i32 { 7 }\nfn field(value: Foo) -> i32 { value.a }\nfn main() -> i32 { let value = Foo { a: 1 }; checked { pointer_only(@raw(value)) + field(value) } }",
        )],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Foo { a: i32, b: i32 }\nfn pointer_only(value: ptr const Foo) -> i32 { 7 }\nfn field(value: Foo) -> i32 { value.a }\nfn main() -> i32 { let value = Foo { a: 1, b: 2 }; checked { pointer_only(@raw(value)) + field(value) } }",
        )],
        1,
    );
    let options = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(warm.work().cfg.cfg_reuses, 1);
    assert_eq!(warm.work().cfg.cfg_builds_attempted, 2);
    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        format!("{:?}", warm.functions()),
        format!("{:?}", fresh.functions())
    );
}

#[test]
fn cfg_reuse_is_per_function_and_preserves_exact_build_work() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn a() -> i32 { @dbg(\"same\"); @dbg(\"same\"); @dbg(\"alpha\"); 1 }\n\
                 fn b() -> i32 { @dbg(\"beta\"); 2 }\n\
                 fn main() -> i32 { @dbg(\"gamma\"); a() + b() }",
        )],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "// move every retained body and perturb another body's string projection\n\
                 fn a() -> i32 { @dbg(\"same\"); @dbg(\"same\"); @dbg(\"alpha\"); 1 }\n\
                 fn b() -> i32 { @dbg(\"delta\"); @dbg(\"beta\"); 3 }\n\
                 fn main() -> i32 { @dbg(\"gamma\"); a() + b() }",
        )],
        1,
    );
    let options = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    let cold = session.rooted_cfg(&options).unwrap();
    assert_eq!(cold.work().cfg.cfg_builds_attempted, 3);
    assert_eq!(cold.work().cfg.optimization_attempts, 3);
    assert_eq!(cold.work().cfg.optimization_loops_analyzed, 0);
    assert_eq!(cold.work().cfg.optimization_loops_unrolled, 0);
    assert_eq!(cold.work().cfg.optimization_budget_refusals, 0);
    let cold_atoms = cold
        .functions()
        .iter()
        .flat_map(|function| function.record.local_atoms.iter())
        .collect::<Vec<_>>();
    assert_eq!(cold_atoms.len(), 5);
    assert_eq!(
        cold_atoms
            .iter()
            .filter(|atom| atom.content.as_ref() == "same")
            .count(),
        2
    );
    for function in cold.functions() {
        for atom in function.record.local_atoms.iter() {
            assert_eq!(
                function
                    .record
                    .strings
                    .get(atom.dense_id as usize)
                    .map(String::as_str),
                Some(atom.content.as_ref())
            );
        }
    }
    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(
        warm.work().cfg.cfg_reuses,
        2,
        "cfg work: {:?}",
        warm.work().cfg
    );
    assert_eq!(warm.work().cfg.cfg_builds_attempted, 1);
    assert_eq!(warm.work().cfg.optimization_attempts, 1);
    assert_eq!(warm.work().cfg.optimized_level_attempts, 1);
    for function in warm.functions() {
        for atom in function.record.local_atoms.iter() {
            assert_eq!(
                function
                    .record
                    .strings
                    .get(atom.dense_id as usize)
                    .map(String::as_str),
                Some(atom.content.as_ref())
            );
        }
    }

    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        format!("{:?}", warm.functions()),
        format!("{:?}", fresh.functions())
    );
    assert_eq!(
        format!("{:?}", warm.warnings()),
        format!("{:?}", fresh.warnings())
    );
}

#[test]
fn cfg_local_materialization_preserves_body_callable_names() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn probe() -> u32 { @random_u32() }\nfn main() { probe(); }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let semantic = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let cfg_work = semantic.work().cfg;
    assert_eq!(cfg_work.materialization_index_builds, 1, "{cfg_work:?}");
    assert_eq!(
        cfg_work.materialization_fact_selections,
        cfg_work.functions_considered + cfg_work.drop_glue_functions_synthesized,
        "{cfg_work:?}"
    );
    assert_eq!(
        cfg_work.local_epochs, cfg_work.materialization_fact_selections,
        "one rooted CFG record reports one local semantic epoch: {cfg_work:?}"
    );
    assert_eq!(
        cfg_work.materialization_declarations_scanned, 0,
        "CFG selection reuses the semantic projection's declaration index: {cfg_work:?}"
    );
    assert_eq!(
        cfg_work.materialization_type_nodes_scanned, 0,
        "CFG selection reuses the semantic projection's destructor index: {cfg_work:?}"
    );
    assert!(cfg_work.local_air_payload_bytes > 0, "{cfg_work:?}");
    assert!(cfg_work.local_type_entries > 0, "{cfg_work:?}");
    assert!(cfg_work.local_interner_entries > 0, "{cfg_work:?}");
    assert!(
        cfg_work.local_interner_utf8_bytes >= cfg_work.local_interner_entries,
        "{cfg_work:?}"
    );
    assert_eq!(
        cfg_work.retained_interner_charge_scans, 0,
        "logical interner charge is maintained during insertion, not reconstructed at CFG publication: {cfg_work:?}"
    );
    assert_eq!(
        cfg_work.prerequisite_drop_glue_requests, 0,
        "a CFG containing only statically dropless types needs no drop-glue terminals: {cfg_work:?}"
    );
    assert_eq!(
        cfg_work.retained_interner_entries_scanned, 0,
        "{cfg_work:?}"
    );
    assert_eq!(
        cfg_work.retained_interner_utf8_bytes_scanned, 0,
        "{cfg_work:?}"
    );
    let names = semantic
        .functions()
        .iter()
        .map(|function| {
            (
                function.record.source_name.as_ref(),
                function.record.cfg.fn_name(),
            )
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    assert_eq!(
        names.get("__rue_fn_main_2erue__probe"),
        Some(&"__rue_fn_main_2erue__probe")
    );
    assert_eq!(names.get("main"), Some(&"main"));
}

#[test]
fn cfg_drop_facts_invalidate_same_layout_cleanup_changes() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Resource { value: i32 }\n\
                 fn main() -> i32 { let resource = Resource { value: 1 }; 0 }",
        )],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct Resource { value: i32 }\n\
                 drop fn Resource(self) { @dbg(self.value); }\n\
                 fn main() -> i32 { let resource = Resource { value: 1 }; 0 }",
        )],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert!(
        warm.work().cfg.cfg_builds_attempted > 0,
        "same-layout drop-fact changes must rebuild affected CFGs: {:?}",
        warm.work().cfg
    );
    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", warm.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh.functions()))
    );
}

#[test]
fn cfg_relocation_covers_runtime_param_drop_and_nominal_field_domains() {
    let program = |prefix: &str| {
        format!(
            "{prefix}\
                 struct Leaf {{ value: i32 }}\n\
                 drop fn Leaf(self) {{ @dbg(self.value); }}\n\
                 struct Holder {{ leaf: Leaf }}\n\
                 fn consume(value: Holder) -> i32 {{\n\
                     @dbg(value.leaf.value);\n\
                     value.leaf.value\n\
                 }}\n\
                 fn main() -> i32 {{ consume(Holder {{ leaf: Leaf {{ value: 7 }} }}) }}"
        )
    };
    let first_text = program("");
    let second_text = program(
        "struct Noise { pad: i64 }\n\
             fn noise(value: Noise) -> i64 { @assert(value.pad >= 0); value.pad }\n",
    );
    let first = snapshot(&[(1, "/p/main.rue", "main.rue", first_text.as_str())], 1);
    let second = snapshot(&[(1, "/p/main.rue", "main.rue", second_text.as_str())], 1);
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(
        warm.work().cfg.cfg_builds_attempted,
        0,
        "live-domain relocation must not rebuild reusable unoptimized CFGs: {:?}",
        warm.work().cfg
    );
    assert_eq!(
        warm.work().cfg.cfg_reuses,
        5,
        "every unchanged reachable CFG must be reused: {:?}",
        warm.work().cfg
    );
    assert_eq!(
        warm.work().cfg.optimization_attempts,
        0,
        "complete relocation domains must reuse optimized terminals: {:?}",
        warm.work().cfg
    );
    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", warm.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh.functions()))
    );
    assert_eq!(
        format!("{:?}", warm.warnings()),
        format!("{:?}", fresh.warnings())
    );
}

#[test]
fn cfg_terminal_owned_domain_relocates_without_rebuild() {
    let first = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 7 }")],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "// relocate the retained body\nfn main() -> i32 { 7 }",
        )],
        1,
    );
    let options = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(warm.work().cfg.cfg_reuse_candidates, 1);
    assert_eq!(warm.work().cfg.cfg_reuses, 1);
    assert_eq!(warm.work().cfg.cfg_builds_attempted, 0);
    assert_eq!(warm.work().cfg.cfg_builds_succeeded, 0);
    assert_eq!(warm.work().cfg.cfg_builds_failed, 0);
    assert_eq!(warm.work().cfg.optimization_attempts, 0);
    assert_eq!(warm.work().cfg.optimization_completions, 0);
    assert_eq!(warm.work().cfg.optimized_level_attempts, 0);

    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", warm.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh.functions()))
    );
}

#[test]
fn reused_parse_runtime_symbol_relocates_to_the_current_interner() {
    let program = |prefix: &str| {
        format!(
            "{prefix}\
                 const opt = @import(\"std/option.rue\");\n\
                 fn parse_runtime() -> i32 {{ let _ = @parse_i64(\"7\"); 0 }}\n\
                 fn main() -> i32 {{ parse_runtime() }}"
        )
    };
    let first_text = program("");
    let second_text =
        program("struct Noise { value: i64 }\nfn noise(value: Noise) -> i64 { value.value }\n");
    let first = well_known_option_isolation_snapshot(&first_text);
    let second = well_known_option_isolation_snapshot(&second_text);
    let options = CompileOptions::default();
    let runtime_symbols = |output: &crate::RootedCfgOutput| {
        output
            .functions()
            .iter()
            .flat_map(|function| {
                let cfg = &function.record.cfg;
                cfg.blocks()
                    .iter()
                    .flat_map(|block| block.insts.iter())
                    .filter_map(|value| match cfg.get_inst(*value).data {
                        rue_cfg::CfgInstData::Intrinsic {
                            operation: rue_air::IntrinsicOperation::ParseI64,
                            name,
                            ..
                        } => Some(function.record.interner.resolve(&name).to_owned()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };

    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &first);
    session.rooted_cfg(&options).unwrap();
    publish_with_test_imports(&mut session, &second);
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(warm.work().cfg.cfg_builds_attempted, 0);
    assert!(warm.work().cfg.cfg_reuses >= 2, "{:?}", warm.work().cfg);
    assert_eq!(
        warm.work().cfg.optimization_attempts,
        0,
        "the collector must relocate the complete optimized terminal: {:?}",
        warm.work().cfg
    );
    let warm_symbols = runtime_symbols(&warm);
    assert_eq!(warm_symbols.len(), 1);
    assert_eq!(warm_symbols[0], "parse_i64");

    let mut fresh = CompilerSession::new();
    publish_with_test_imports(&mut fresh, &second);
    let fresh_output = fresh.rooted_cfg(&options).unwrap();
    let fresh_symbols = runtime_symbols(&fresh_output);
    assert_eq!(fresh_symbols.len(), 1);
    assert_eq!(fresh_symbols[0], "parse_i64");
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", warm.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh_output.functions()))
    );
}

#[test]
fn reused_print_runtime_call_relocates_to_the_current_helper_symbol() {
    let program = |prefix: &str| {
        format!(
            "{prefix}\
                 fn probe_print() {{ println(\"literal\"); }}\n\
                 fn main() -> i32 {{ probe_print(); 0 }}"
        )
    };
    let runtime_calls = |output: &crate::RootedCfgOutput| {
        output
            .functions()
            .iter()
            .flat_map(|function| {
                let cfg = &function.record.cfg;
                cfg.blocks()
                    .iter()
                    .flat_map(|block| block.insts.iter())
                    .filter_map(|value| match cfg.get_inst(*value).data {
                        rue_cfg::CfgInstData::Call {
                            runtime: Some(runtime),
                            name,
                            ..
                        } => Some((runtime, function.record.interner.resolve(&name).to_owned())),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let first_text = program("");
    let second_text = program("fn noise() -> i32 { let interner_churn = 1; interner_churn }\n");
    let first = snapshot(&[(1, "/p/main.rue", "main.rue", &first_text)], 1);
    let second = snapshot(&[(1, "/p/main.rue", "main.rue", &second_text)], 1);
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    let cold = session.rooted_cfg(&options).unwrap();
    let cold_calls = runtime_calls(&cold);
    assert_eq!(cold_calls.len(), 1);
    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert_eq!(warm.work().cfg.cfg_builds_attempted, 0);
    assert_eq!(warm.work().cfg.cfg_reuses, 2);
    assert_eq!(warm.work().cfg.optimization_attempts, 0);
    let warm_calls = runtime_calls(&warm);
    assert_eq!(warm_calls.len(), 1);
    assert_eq!(
        cold_calls, warm_calls,
        "function-local domains keep stable runtime-call spellings"
    );
    for (runtime, symbol) in &warm_calls {
        assert_eq!(symbol, runtime.helper().helper().symbol);
    }

    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let fresh_output = fresh.rooted_cfg(&options).unwrap();
    let fresh_calls = runtime_calls(&fresh_output);
    assert_eq!(fresh_calls.len(), 1);
    for (runtime, symbol) in &fresh_calls {
        assert_eq!(symbol, runtime.helper().helper().symbol);
    }
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", warm.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh_output.functions()))
    );
}

#[test]
fn opt_level_only_change_reuses_cfg_and_recomputes_optimization_per_function() {
    let source = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn left() -> i32 { 20 }\n\
                 fn right() -> i32 { 22 }\n\
                 fn main() -> i32 { left() + right() }",
        )],
        1,
    );
    let o0 = CompileOptions {
        opt_level: OptLevel::O0,
        ..CompileOptions::default()
    };
    let o1 = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let cold = session.rooted_cfg(&o0).unwrap();
    assert_eq!(cold.functions().len(), 3);
    assert_eq!(cold.work().cfg.cfg_builds_attempted, 3);
    assert_eq!(cold.work().cfg.optimization_attempts, 3);

    let optimized = session.rooted_cfg(&o1).unwrap();
    assert_eq!(optimized.functions().len(), 3);
    assert_eq!(optimized.work().cfg.cfg_builds_attempted, 0);
    assert_eq!(optimized.work().cfg.cfg_builds_succeeded, 0);
    assert_eq!(optimized.work().cfg.cfg_builds_failed, 0);
    assert_eq!(optimized.work().cfg.cfg_reuses, 3);
    assert_eq!(optimized.work().cfg.optimization_attempts, 3);
    assert_eq!(optimized.work().cfg.optimization_completions, 3);
    assert_eq!(optimized.work().cfg.optimized_level_attempts, 3);
}

#[test]
fn specialized_cfg_reuse_is_stable_across_unrelated_body_edits() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn choose(comptime n: i32) -> i32 { n }\nfn b() -> i32 { 2 }\nfn main() -> i32 { choose(40) + b() }",
        )],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn choose(comptime n: i32) -> i32 { n }\nfn b() -> i32 { 3 }\nfn main() -> i32 { choose(40) + b() }",
        )],
        1,
    );
    let options = CompileOptions {
        opt_level: OptLevel::O0,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    assert!(warm.functions().iter().any(|function| {
        matches!(
            function.function,
            crate::FunctionInstanceKey::Specialization { .. }
        )
    }));
}

#[test]
#[ignore = "platform_native_ host coverage; run by rue-compiler-platform-native-test"]
fn platform_native_cfg_reuse_rejects_target_and_callable_identity_changes() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn old() -> i32 { 1 }\nfn stable() -> i32 { 2 }\nfn main() -> i32 { old() + stable() }",
        )],
        1,
    );
    let renamed = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn new() -> i32 { 1 }\nfn stable() -> i32 { 2 }\nfn main() -> i32 { new() + stable() }",
        )],
        1,
    );
    let host = Target::host().unwrap();
    let other = if host == Target::Aarch64Linux {
        Target::X86_64Linux
    } else {
        Target::Aarch64Linux
    };
    let first_options = CompileOptions {
        target: host,
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let other_options = CompileOptions {
        target: other,
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&first_options).unwrap();
    let cross_target = session.rooted_cfg(&other_options).unwrap();
    assert_eq!(cross_target.work().cfg.cfg_reuses, 0);
    assert_eq!(cross_target.work().cfg.cfg_builds_attempted, 3);
    session.update(&renamed).into_result().unwrap();
    let changed = session.rooted_cfg(&other_options).unwrap();
    assert_eq!(changed.work().cfg.cfg_reuses, 1);
    assert_eq!(changed.work().cfg.cfg_builds_attempted, 2);
    let mut fresh = CompilerSession::new();
    fresh.update(&renamed).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&other_options).unwrap();
    assert_eq!(
        format!("{:?}", changed.functions()),
        format!("{:?}", fresh.functions())
    );
}

#[test]
fn value_constants_install_from_the_semantic_nucleus_without_fallback() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "const n: i32 = 1; fn main() -> i32 { n }",
        )],
        1,
    );
    let second = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "const n: i32 = 1; fn main() -> i32 { n + 1 }",
        )],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let main = body_query_key(&mut session, &options, "main");
    let (first_stamp, _, first_transaction) = retained_body_transaction(&session, &main);
    session.update(&second).into_result().unwrap();
    let output = session.rooted_cfg(&options).unwrap();
    let (second_stamp, _, second_transaction) = retained_body_transaction(&session, &main);
    assert_ne!(first_stamp, second_stamp);
    assert!(matches!(
        first_transaction,
        crate::body_query::BodyTransaction::Success { .. }
    ));
    assert!(matches!(
        second_transaction,
        crate::body_query::BodyTransaction::Success { .. }
    ));
    assert_eq!(output.work().body_analysis.body_analyses_computed, 1);
}

fn assert_rooted_cfg_parity(
    session: &CompilerSession,
    actual: &RootedCfgOutput,
    fresh: &RootedCfgOutput,
) {
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", actual.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh.functions()))
    );
    assert_eq!(
        actual.string_domains().collect::<Vec<_>>(),
        fresh.string_domains().collect::<Vec<_>>()
    );
    assert_eq!(
        format!("{:?}", actual.warnings()),
        format!("{:?}", fresh.warnings())
    );
    let diagnostics = session
        .diagnostics
        .latest()
        .expect("semantic query publishes diagnostics");
    assert!(diagnostics.is_success());
    assert_eq!(
        format!("{:?}", diagnostics.warnings()),
        format!("{:?}", fresh.warnings())
    );
}

fn normalize_session_local_spurs(value: String) -> String {
    let mut normalized = String::with_capacity(value.len());
    let mut rest = value.as_str();
    while let Some(start) = rest.find("Spur(") {
        normalized.push_str(&rest[..start]);
        normalized.push_str("Spur(_)");
        let after = &rest[start + "Spur(".len()..];
        let Some(end) = after.find(')') else {
            normalized.push_str(after);
            return normalized;
        };
        rest = &after[end + 1..];
    }
    normalized.push_str(rest);
    normalized
}

fn assert_body_artifact_parity(actual: &RootedCfgOutput, fresh: &RootedCfgOutput) {
    assert_eq!(
        format!("{:?}", actual.functions()),
        format!("{:?}", fresh.functions())
    );
    assert_eq!(
        actual.string_domains().collect::<Vec<_>>(),
        fresh.string_domains().collect::<Vec<_>>()
    );
    assert_eq!(
        format!("{:?}", actual.warnings()),
        format!("{:?}", fresh.warnings())
    );
    assert_eq!(actual.type_pool_stats(), fresh.type_pool_stats());
}

fn assert_diagnostic_parity(actual: &CompilerSession, fresh: &CompilerSession) {
    let actual = actual.diagnostics.latest().unwrap();
    let fresh = fresh.diagnostics.latest().unwrap();
    assert_eq!(
        format!("{:?}", actual.stage()),
        format!("{:?}", fresh.stage())
    );
    assert_eq!(
        format!("{:?}", actual.errors()),
        format!("{:?}", fresh.errors())
    );
    assert_eq!(
        format!("{:?}", actual.warnings()),
        format!("{:?}", fresh.warnings())
    );
}

#[test]
fn semantic_failure_preserves_the_last_good_semantic_diagnostic_baseline() {
    let good = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }")],
        1,
    );
    let broken = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { missing }")],
        1,
    );
    let recovered = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 1 }")],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&good).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let baseline = session
        .diagnostics
        .last_good_semantic()
        .cloned()
        .expect("successful semantic query publishes a last-good baseline");
    assert!(baseline.is_success());

    session.update(&broken).into_result().unwrap();
    session.rooted_cfg(&options).unwrap_err();
    let retained = session
        .diagnostics
        .last_good_semantic()
        .cloned()
        .expect("semantic failure retains the last-good baseline");
    assert!(
        Arc::ptr_eq(&retained, &baseline),
        "a semantic failure must never replace the last-good semantic baseline"
    );

    session.update(&recovered).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let updated = session
        .diagnostics
        .last_good_semantic()
        .cloned()
        .expect("recovery publishes a new last-good baseline");
    assert!(updated.is_success());
    assert!(
        !Arc::ptr_eq(&updated, &baseline),
        "recovery must advance the last-good semantic baseline"
    );
}

#[test]
fn injected_diagnostic_oracle_fault_diverges_from_a_fresh_session() {
    let source = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }")],
        1,
    );
    let options = CompileOptions::default();
    let mut warm = CompilerSession::new();
    warm.update(&source).into_result().unwrap();
    warm.rooted_cfg(&options).unwrap();
    let mut fresh = CompilerSession::new();
    fresh.update(&source).into_result().unwrap();
    fresh.rooted_cfg(&options).unwrap();
    assert_diagnostic_parity(&warm, &fresh);

    assert!(
        warm.inject_stale_query_for_oracle(crate::unstable::DifferentialOracleFault::Diagnostic)
    );
    let corrupted = warm.diagnostics.latest().unwrap();
    assert!(
        !corrupted.is_success(),
        "the injected fault selects a distinct failing canonical attempt"
    );
    assert!(fresh.diagnostics.latest().unwrap().is_success());
}

#[test]
fn composite_generic_signature_reuses_across_relocation_and_specialization_edit() {
    let source = |file, physical: &str, value| {
        snapshot(
            &[(
                file,
                physical,
                "main.rue",
                &format!(
                    "fn first(comptime T: type, values: [[T; 2]; 2]) -> T {{ values[0][0] }} fn main() -> i32 {{ first(i32, [[1, 2], [3, {value}]]) }}"
                ),
            )],
            file,
        )
    };
    let first = source(1, "/old/main.rue", 4);
    let relocated_edit = source(99, "/new/main.rue", 5);
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    session.update(&relocated_edit).into_result().unwrap();
    let reused = session.rooted_cfg(&options).unwrap();
    assert!(reused.work().body_analysis.body_analyses_computed > 0);

    let mut fresh = CompilerSession::new();
    fresh.update(&relocated_edit).into_result().unwrap();
    let ordinary = fresh.rooted_cfg(&options).unwrap();
    assert_rooted_cfg_parity(&session, &reused, &ordinary);
    assert_diagnostic_parity(&session, &fresh);
}

#[test]
fn semantic_nucleus_installs_nested_generic_signatures_without_fallback() {
    let source = |value| {
        snapshot(
            &[(
                1,
                "/p/main.rue",
                "main.rue",
                &format!(
                    "fn first(comptime T: type, values: [[T; 2]; 2]) -> T {{ values[0][0] }} fn main() -> i32 {{ first(i32, [[1, 2], [3, {value}]]) }}"
                ),
            )],
            1,
        )
    };
    let first = source(4);
    let edited = source(5);
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    session.update(&edited).into_result().unwrap();
    let actual = session.rooted_cfg(&options).unwrap();
    assert_eq!(actual.work().body_analysis.body_analyses_computed, 1);

    let mut fresh = CompilerSession::new();
    fresh.update(&edited).into_result().unwrap();
    let ordinary = fresh.rooted_cfg(&options).unwrap();
    assert_rooted_cfg_parity(&session, &actual, &ordinary);
    assert_eq!(actual.type_pool_stats(), ordinary.type_pool_stats());
    assert_diagnostic_parity(&session, &fresh);
}

#[test]
fn comptime_named_method_reuses_declarations_while_body_reuse_fails_closed() {
    let source = |body: &str| snapshot(&[(1, "/p/main.rue", "main.rue", body)], 1);
    let first = source(
        "struct Value { fn choose(borrow self, comptime n: i32) -> i32 { n } } fn main() -> i32 { let value = Value {}; value.choose(1) }",
    );
    let edited = source(
        "struct Value { fn choose(borrow self, comptime n: i32) -> i32 { n + 1 } } fn main() -> i32 { let value = Value {}; value.choose(1) }",
    );
    let supported = source("fn main() -> i32 { 1 }");
    let supported_edit = source("fn main() -> i32 { 2 }");
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    let cold = session.rooted_cfg(&options).unwrap();
    assert!(cold.work().body_analysis.body_analyses_computed > 0);

    session.update(&edited).into_result().unwrap();
    let ordinary = session.rooted_cfg(&options).unwrap();
    assert!(ordinary.work().body_analysis.body_analyses_computed > 0);
    let mut fresh = CompilerSession::new();
    fresh.update(&edited).into_result().unwrap();
    let expected = fresh.rooted_cfg(&options).unwrap();
    assert_rooted_cfg_parity(&session, &ordinary, &expected);

    // Moving to a different declaration universe seeds a new baseline, and
    // its next body edit can reuse normally.
    session.update(&supported).into_result().unwrap();
    let seeded = session.rooted_cfg(&options).unwrap();
    assert!(seeded.work().body_analysis.body_analyses_computed > 0);
    session.update(&supported_edit).into_result().unwrap();
    let recovered = session.rooted_cfg(&options).unwrap();
    assert!(recovered.work().body_analysis.body_analyses_computed > 0);
}

#[test]
fn anonymous_structural_body_operations_export_durably_after_declaration_reuse() {
    let first = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn Box(comptime T: type) -> type { struct { value: T, fn get(borrow self) -> T { self.value } } } fn main() -> i32 { let B = Box(i32); let value = B { value: 1 }; value.get() }",
        )],
        1,
    );
    let edited = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn Box(comptime T: type) -> type { struct { value: T, fn get(borrow self) -> T { self.value } } } fn main() -> i32 { let B = Box(i32); let value = B { value: 2 }; value.get() }",
        )],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    let cold = session.rooted_cfg(&options).unwrap();
    assert!(cold.work().body_analysis.body_analyses_computed > 0);

    session.update(&edited).into_result().unwrap();
    let ordinary = session.rooted_cfg(&options).unwrap();
    assert!(ordinary.work().body_analysis.body_analyses_computed > 0);
    // Type producers are query inputs, not runtime function bodies. The
    // reached executable set is `main` plus the anonymous `get` method.
    assert_eq!(ordinary.functions().len(), 2);
    let mut fresh = CompilerSession::new();
    fresh.update(&edited).into_result().unwrap();
    let expected = fresh.rooted_cfg(&options).unwrap();
    assert_rooted_cfg_parity(&session, &ordinary, &expected);

    let supported = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 1 }")],
        1,
    );
    let supported_edit = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 2 }")],
        1,
    );
    session.update(&supported).into_result().unwrap();
    let seeded = session.rooted_cfg(&options).unwrap();
    assert!(seeded.work().body_analysis.body_analyses_computed > 0);
    session.update(&supported_edit).into_result().unwrap();
    let recovered = session.rooted_cfg(&options).unwrap();
    assert!(recovered.work().body_analysis.body_analyses_computed > 0);
}

#[test]
fn signature_target_and_failed_body_changes_fail_closed_and_recovery_reuses() {
    let base = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn value() -> i32 { 1 } fn main() { value(); }",
        )],
        1,
    );
    let signature = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn value() -> i64 { 1 } fn main() { value(); }",
        )],
        1,
    );
    let broken_body = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn value() -> i64 { missing } fn main() { value(); }",
        )],
        1,
    );
    let recovered = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn value() -> i64 { 2 } fn main() { value(); }",
        )],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&base).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    session.update(&signature).into_result().unwrap();
    let changed = session.rooted_cfg(&options).unwrap();
    assert!(changed.work().body_analysis.body_analyses_computed > 0);

    session.update(&broken_body).into_result().unwrap();
    assert!(session.rooted_cfg(&options).is_err());
    session.update(&recovered).into_result().unwrap();
    let recovered = session.rooted_cfg(&options).unwrap();
    assert!(recovered.work().body_analysis.body_analyses_computed > 0);

    let mut other_target = options.clone();
    other_target.target = *Target::all()
        .iter()
        .find(|target| **target != options.target)
        .unwrap();
    let target_changed = session.rooted_cfg(&other_target).unwrap();
    assert!(target_changed.work().body_analysis.body_analyses_computed > 0);
}

#[test]
fn root_relocation_file_id_and_logical_changes_invalidate_correctly() {
    let base = snapshot(
        &[
            (1, "/old/a.rue", "a.rue", "fn a() {}"),
            (2, "/old/b.rue", "b.rue", "fn b() {}"),
        ],
        1,
    );
    let root_only = snapshot(
        &[
            (1, "/old/a.rue", "a.rue", "fn a() {}"),
            (2, "/old/b.rue", "b.rue", "fn b() {}"),
        ],
        2,
    );
    let relocated = snapshot(
        &[
            (1, "/new/a.rue", "a.rue", "fn a() {}"),
            (2, "/new/b.rue", "b.rue", "fn b() {}"),
        ],
        2,
    );
    let reassigned = snapshot(
        &[
            (11, "/new/a.rue", "a.rue", "fn a() {}"),
            (12, "/new/b.rue", "b.rue", "fn b() {}"),
        ],
        12,
    );
    let renamed = snapshot(
        &[
            (11, "/new/a2.rue", "a2.rue", "fn a() {}"),
            (12, "/new/b.rue", "b.rue", "fn b() {}"),
        ],
        12,
    );
    let mut session = CompilerSession::new();
    session.update(&base).into_result().unwrap();
    session.canonical_rir().unwrap();

    let root = session.update(&root_only);
    assert!(root.downstream_invalidated);
    assert_eq!(root.work().modules_reused, 2);
    root.into_result().unwrap();
    session.canonical_rir().unwrap();
    let moved = session.update(&relocated);
    assert!(moved.downstream_invalidated);
    assert_eq!(moved.work().modules_rebound, 2);
    moved.into_result().unwrap();
    session.canonical_rir().unwrap();
    let ids = session.update(&reassigned);
    assert!(ids.downstream_invalidated);
    assert_eq!(ids.work().modules_reparsed, 0);
    assert_eq!(ids.work().modules_rebound, 2);
    ids.into_result().unwrap();
    session.canonical_rir().unwrap();
    let rename = session.update(&renamed);
    assert!(rename.downstream_invalidated);
    assert_eq!(rename.invalidation().added.len(), 1);
    assert_eq!(rename.invalidation().removed.len(), 1);
    // ParseModule is keyed by stable logical module identity. A logical
    // rename is a removed leaf plus a new demanded leaf, so its syntax is
    // recomputed even when the source bytes happen to match.
    assert_eq!(rename.work().modules_reparsed, 1);
}

#[test]
fn retained_body_failure_reprojects_spans_after_leading_trivia_edit() {
    let first_text = "fn main() -> i32 { missing_name }";
    let shifted_text = "// newly inserted leading trivia\n\nfn main() -> i32 { missing_name }";
    let first = snapshot(&[(1, "/p/main.rue", "main.rue", first_text)], 1);
    let shifted = snapshot(&[(1, "/p/main.rue", "main.rue", shifted_text)], 1);
    let valid = snapshot(
        &[(1, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }")],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();

    session.update(&valid).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let key = body_query_key(&mut session, &options, "main");
    session.update(&first).into_result().unwrap();
    let first_errors = session.rooted_cfg(&options).unwrap_err();
    let (first_stamp, _, _) = retained_body_transaction(&session, &key);
    let first_closure_stamps = retained_body_closure_stamps(&session, &key);
    let (first_locator_stamp, _) = retained_body_source_basis(&session, &key);
    assert_eq!(
        first_errors
            .first()
            .and_then(|error| error.span())
            .unwrap()
            .start,
        u32::try_from(first_text.find("missing_name").unwrap()).unwrap(),
    );

    session.update(&shifted).into_result().unwrap();
    let shifted_errors = session.rooted_cfg(&options).unwrap_err();
    let (shifted_stamp, _, _) = retained_body_transaction(&session, &key);
    let shifted_closure_stamps = retained_body_closure_stamps(&session, &key);
    let (shifted_locator_stamp, _) = retained_body_source_basis(&session, &key);
    assert_eq!(
        shifted_stamp, first_stamp,
        "a locator-only edit must reuse the semantic body transaction",
    );
    assert_eq!(
        shifted_closure_stamps, first_closure_stamps,
        "positioned diagnostic payload must not restamp the semantic body closure",
    );
    assert_eq!(
        shifted_locator_stamp, first_locator_stamp,
        "absolute relocation keeps the semantic source-basis stamp green",
    );
    let shifted_span = shifted_errors
        .first()
        .and_then(|error| error.span())
        .unwrap();
    assert_eq!(
        shifted_span.start,
        u32::try_from(shifted_text.find("missing_name").unwrap()).unwrap(),
    );
    assert_eq!(shifted_span.file_id, crate::FileId::new(1));
}

#[test]
fn whitespace_above_definition_reuses_semantic_shards_and_body_closure() {
    let first_text = "fn main() -> i32 { 0 }";
    let shifted_text = "// position-only leading trivia\n\nfn main() -> i32 { 0 }";
    let first = snapshot(&[(1, "/p/main.rue", "main.rue", first_text)], 1);
    let shifted = snapshot(&[(1, "/p/main.rue", "main.rue", shifted_text)], 1);
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();

    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    session.canonical_rir().unwrap();
    let key = body_query_key(&mut session, &options, "main");
    let first_body_stamps = retained_body_query_stamps(&session, &key);
    let first_closure_stamps = retained_body_closure_stamps(&session, &key);
    let (first_locator_stamp, first_locator) = retained_body_source_basis(&session, &key);

    session.update(&shifted).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    session.canonical_rir().unwrap();
    let shifted_body_stamps = retained_body_query_stamps(&session, &key);
    let shifted_closure_stamps = retained_body_closure_stamps(&session, &key);
    let (shifted_locator_stamp, shifted_locator) = retained_body_source_basis(&session, &key);

    assert_eq!(
        shifted_body_stamps, first_body_stamps,
        "position-only edits keep the body transaction and anonymous-production projection green",
    );
    assert_eq!(
        shifted_closure_stamps, first_closure_stamps,
        "the body transaction retained by the body closure stays green",
    );
    assert_eq!(
        shifted_locator_stamp, first_locator_stamp,
        "position-only relocation keeps the source-basis stamp green",
    );
    assert_eq!(first_locator.declaration_start, 0);
    assert_eq!(
        shifted_locator.declaration_start,
        u32::try_from(shifted_text.find("fn main").unwrap()).unwrap(),
    );
    assert_eq!(
        shifted_locator.body_start,
        u32::try_from(shifted_text.find("{ 0 }").unwrap()).unwrap(),
    );
    // The retained terminal stamps above are the canonical evidence that
    // the body and closure stayed green. Root-level reuse may satisfy the
    // request before per-body execution counters are accrued.

    let merge = session.unstable_metrics().merge_metrics();
    assert_eq!(merge.definition_shards_indexed, 1);
    assert_eq!(merge.definition_shards_reused, 1);
    assert_eq!(merge.definition_shards_rebuilt, 0);
    let merged = session.merge().unwrap();
    let main = merged
        .definitions()
        .definitions()
        .find(|definition| definition.name_key().name() == "main")
        .unwrap();
    assert_eq!(
        main.declaration_span().start,
        u32::try_from(shifted_text.find("fn main").unwrap()).unwrap(),
        "reusing the position-free shard must still rebuild current navigation records",
    );
}

#[test]
fn comptime_depth_boundary_fits_an_eight_mib_worker_stack() {
    let sources = [
        "fn count(comptime n: i64) -> i64 { comptime { if n == 0 { 0 } else { count(n - 1) + 1 } } } const X: i64 = count(64); fn main() -> i32 { if X != 64 { return 1; } 0 }",
        "fn count(comptime n: i64) -> i64 { if n <= 0 { 0 } else { 1 + count(n - 1) } } fn main() -> i32 { let x: i64 = comptime { count(64) }; if x != 64 { return 1; } 0 }",
        "fn count(comptime n: i64) -> i64 { if n <= 0 { 0 } else { 1 + count(n - 1) } } fn main() -> i32 { let x: i64 = count(64); if x != 64 { return 1; } 0 }",
    ];
    std::thread::Builder::new()
        .name("rue-comptime-depth-8mib".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || {
            for source in sources {
                let mut session = CompilerSession::new();
                let input = snapshot(&[(1, "/p/main.rue", "main.rue", source)], 1);
                session.update(&input).into_result().unwrap();
                session
                    .rooted_cfg(&CompileOptions::default())
                    .expect("64-level comptime recursion fits an 8 MiB worker stack");
            }
        })
        .expect("8 MiB comptime worker must spawn")
        .join()
        .expect("64-level comptime recursion must not overflow its worker stack");
}

#[test]
fn many_shallow_specializations_compile() {
    // Regression (RUE-1083): breadth is not depth. A program may reach far
    // more than `MAX_COMPTIME_CALL_DEPTH` distinct specializations as long
    // as each sits at a shallow instantiation depth. Here `tag` has a
    // compile-time-known base case, so every `tag(k)` is a leaf
    // specialization at nesting depth 1; `main` reaches
    // `MAX_COMPTIME_CALL_DEPTH + 8` of them. The retired total-count budget
    // failed this program with E1200; the chain-depth budget compiles it.
    let count = rue_air::specialize::MAX_COMPTIME_CALL_DEPTH + 8;
    let mut body = String::from("fn main() -> i32 {\n    let mut total = 0;\n");
    for k in 0..count {
        body.push_str(&format!("    total = total + tag({k});\n"));
    }
    body.push_str("    total\n}\n");
    let program = format!("fn tag(comptime n: i32) -> i32 {{ n }}\n{body}");
    let valid = snapshot(&[(1, "/p/main.rue", "main.rue", program.as_str())], 1);
    let mut session = CompilerSession::new();
    session.update(&valid).into_result().unwrap();
    session
        .rooted_cfg(&CompileOptions::default())
        .expect("many shallow specializations must compile");
}

#[test]
fn revision_shared_semantic_and_cfg_interning_exhaustion_is_typed() {
    // Search the owner-controlled bound, rather than relying on a public
    // thread-local override. The first successful canonical projection
    // followed by a failing rooted-CFG query proves that the exhaustion
    // occurs in post-lexer semantic/CFG work.
    let valid = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn id(comptime T: type, value: T) -> T { value } fn main() -> i32 { id(i32, 42) }",
        )],
        1,
    );
    let mut observed = None;
    for limit in 20..256 {
        let mut session = CompilerSession::with_interner_limit(limit);
        session.update(&valid).into_result().unwrap();
        if session.canonical_rir().is_err() {
            continue;
        }
        if let Err(errors) = session.rooted_cfg(&CompileOptions::default()) {
            let resource_errors = errors
                .iter()
                .filter(|error| {
                    error.kind.code() == rue_error::ErrorCode::COMPILER_RESOURCE_LIMIT
                        || error.kind.code() == rue_error::ErrorCode::COMPILER_RESOURCE_EXHAUSTION
                })
                .collect::<Vec<_>>();
            if resource_errors.len() == 1
                && errors.len() == 1
                && !errors
                    .iter()
                    .any(|error| matches!(error.kind, ErrorKind::InternalError(_)))
                && format!("{:?}", resource_errors[0].kind)
                    .to_ascii_lowercase()
                    .contains("provider")
            {
                observed = Some(limit);
                break;
            }
        }
    }
    assert!(
        observed.is_some(),
        "a successful canonical projection must expose a typed revision-shared semantic/CFG exhaustion"
    );
}

#[test]
fn two_lazy_named_nominals_after_bound_report_one_typed_error() {
    let valid = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "struct First { second: Second } struct Second { value: i32 } fn main() -> i32 { 0 }",
        )],
        1,
    );
    let mut observed = false;
    for limit in 20..256 {
        let mut session = CompilerSession::with_interner_limit(limit);
        session.update(&valid).into_result().unwrap();
        if session.canonical_rir().is_err() {
            continue;
        }
        let Err(errors) = session.rooted_cfg(&CompileOptions::default()) else {
            continue;
        };
        if errors.len() == 1
            && errors.iter().all(|error| {
                matches!(
                    error.kind,
                    ErrorKind::CompilerResourceLimit(_) | ErrorKind::CompilerResourceExhaustion(_)
                )
            })
            && !errors
                .iter()
                .any(|error| matches!(error.kind, ErrorKind::InternalError(_)))
        {
            observed = true;
            break;
        }
    }
    assert!(
        observed,
        "lazy named nominal materialization must fail once with a typed resource diagnostic"
    );
}

#[test]
fn bounded_request_local_cfg_projection_reports_typed_exhaustion() {
    let valid = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn main() -> i32 { let value = 42; value }",
        )],
        1,
    );
    let mut observed = false;
    for limit in 0..64 {
        let mut session = CompilerSession::with_cfg_interner_limit(limit);
        session.update(&valid).into_result().unwrap();
        if session.canonical_rir().is_err() {
            continue;
        }
        let Err(errors) = session.rooted_cfg(&CompileOptions::default()) else {
            continue;
        };
        if errors.len() == 1
            && errors.iter().any(|error| {
                matches!(error.kind, ErrorKind::CompilerResourceLimit(_))
                    && format!("{:?}", error.kind).contains("request-local CFG")
            })
            && !errors
                .iter()
                .any(|error| matches!(error.kind, ErrorKind::InternalError(_)))
        {
            observed = true;
            break;
        }
    }
    assert!(
        observed,
        "the production CFG query must classify request-local symbol exhaustion"
    );
}

#[test]
fn accessor_cfg_failure_preserves_callee_source_span() {
    let main = r#"const lib = @import("lib.rue");
fn main() -> i32 {
    let value = lib.Box { value: 7 };
    if value.get() == 7 { 0 } else { 1 }
}"#;
    let lib = r#"pub struct Box {
    value: i32,
    fn get(borrow self) -> borrow i32 { yield self.value; }
}"#;
    let source = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", main),
            (2, "/p/lib.rue", "lib.rue", lib),
        ],
        1,
    );
    let options = CompileOptions::default();
    let mut session = CompilerSession::with_cfg_accessor_failure();
    publish_with_test_imports(&mut session, &source);
    let errors = session
        .rooted_cfg(&options)
        .expect_err("the accessor CFG hook must publish a failure");
    assert_eq!(errors.len(), 1, "unexpected diagnostics: {errors:?}");
    assert!(
        matches!(
            errors.first().map(|error| &error.kind),
            Some(ErrorKind::InternalError(message)) if message == "test CFG accessor failure"
        ),
        "unexpected diagnostics: {errors:?}"
    );
    assert_eq!(
        errors
            .first()
            .and_then(CompileError::span)
            .map(|span| span.file_id),
        Some(FileId::new(2)),
        "accessor failure must remain anchored in the callee module: {errors:?}"
    );

    let first_span = errors.first().and_then(CompileError::span).unwrap();
    let shifted_lib = format!("// shift the callee body\n{lib}");
    let shifted = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", main),
            (2, "/p/lib.rue", "lib.rue", shifted_lib.as_str()),
        ],
        1,
    );
    publish_with_test_imports(&mut session, &shifted);
    let shifted_errors = session
        .rooted_cfg(&options)
        .expect_err("the shifted accessor CFG must still publish a failure");
    let shifted_span = shifted_errors
        .first()
        .and_then(CompileError::span)
        .expect("the shifted failure must retain its span");
    assert_eq!(shifted_span.file_id, FileId::new(2));
    assert_eq!(
        shifted_span.start,
        first_span.start + "// shift the callee body\n".len() as u32,
        "a reused accessor failure must be remapped to the current callee body"
    );
    assert_ne!(shifted_span, first_span);
    assert!(
        session
            .rooted_cfg_executions()
            .iter()
            .any(|(function, execution)| {
                matches!(
                    function,
                    crate::FunctionInstanceKey::Definition(definition)
                        if definition.name() == "main"
                ) && *execution == rue_query::RequestExecution::Reused
            }),
        "the shifted diagnostic must come from the retained caller optimized-CFG terminal"
    );
}

#[test]
fn durable_preview_help_projects_through_imported_producer_and_current_snapshot() {
    let main = r#"const lib = @import("lib.rue");
const T = lib.Token();
fn main() -> i32 { 0 }"#;
    let helper = "pub fn Token() -> type { @thread_bound struct { value: i32 } }";
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();

    for prefix in ["", "// shifted source\n"] {
        let current_helper = format!("{prefix}{helper}");
        let source = snapshot(
            &[
                (1, "/p/main.rue", "main.rue", main),
                (2, "/p/lib.rue", "lib.rue", current_helper.as_str()),
            ],
            1,
        );
        publish_with_test_imports(&mut session, &source);
        let errors = session.rooted_cfg(&options).unwrap_err();
        let error = errors
            .iter()
            .find(|error| {
                matches!(
                    error.kind,
                    ErrorKind::PreviewFeatureRequired {
                        feature: PreviewFeature::Concurrency,
                        ..
                    }
                )
            })
            .unwrap_or_else(|| panic!("missing durable preview diagnostic: {errors:?}"));
        let span = error
            .span()
            .expect("preview gate retains its producer span");
        let source_start = current_helper.find("struct {").unwrap() as u32;
        let source_end = source_start + "struct { value: i32 }".len() as u32;
        assert_eq!(span.file_id, FileId::new(2));
        assert_eq!(span.start, source_start);
        assert_eq!(span.end, source_end);
        assert!(error.diagnostic().helps.iter().any(|help| {
            help.0 == "use --preview concurrency to enable this feature (ADR-0098)"
        }));
    }
}

#[test]
fn same_file_accessor_cfg_failure_reprojects_without_caller_remap() {
    let program = r#"struct Box {
    value: i32,
    fn get(borrow self) -> borrow i32 { yield self.value; }
}
fn main() -> i32 {
    let value = Box { value: 7 };
    if value.get() == 7 { 0 } else { 1 }
}"#;
    let options = CompileOptions::default();
    let mut session = CompilerSession::with_cfg_accessor_failure();
    let source = SourceSnapshot::single("main.rue", program).unwrap();
    session.update(&source).into_result().unwrap();
    let first = session
        .rooted_cfg(&options)
        .expect_err("the accessor CFG hook must publish a same-file failure");
    let first_span = first.first().and_then(CompileError::span).unwrap();
    assert_eq!(first_span.file_id, FileId::new(0));

    let prefix = "// shift the accessor\n";
    let shifted_source =
        SourceSnapshot::single("main.rue", format!("{prefix}{program}").as_str()).unwrap();
    session.update(&shifted_source).into_result().unwrap();
    let shifted = session
        .rooted_cfg(&options)
        .expect_err("the shifted same-file accessor must still fail");
    let shifted_span = shifted.first().and_then(CompileError::span).unwrap();
    assert_eq!(shifted_span.file_id, FileId::new(0));
    assert_eq!(
        shifted_span.start,
        first_span.start + prefix.len() as u32,
        "same-file retained failures must not be remapped into the caller"
    );
}

#[test]
fn specialization_symbol_exhaustion_is_typed_at_the_session_boundary() {
    let mut main = String::from("fn choose(comptime n: i32) -> i32 { n } fn main() -> i32 {\n");
    for value in 0..32 {
        main.push_str(&format!("    choose({value}) +\n"));
    }
    main.push_str("    0\n}\n");
    let specialization_call = main.find("choose(0)").expect("generated call") as u32;
    let specialization_span = rue_span::Span::with_file(
        FileId::new(1),
        specialization_call,
        specialization_call + "choose(0)".len() as u32,
    );
    let valid = snapshot(&[(1, "/p/main.rue", "main.rue", main.as_str())], 1);
    let mut observed = None;
    for limit in 20..256 {
        let mut session = CompilerSession::with_interner_limit(limit);
        session.update(&valid).into_result().unwrap();
        if session.canonical_rir().is_err() {
            continue;
        }
        let Err(errors) = session.rooted_cfg(&CompileOptions::default()) else {
            continue;
        };
        if errors.len() == 1
            && !errors
                .iter()
                .any(|error| matches!(error.kind, ErrorKind::InternalError(_)))
            && errors.iter().any(|error| {
                error.kind.code() == rue_error::ErrorCode::COMPILER_RESOURCE_LIMIT
                    && format!("{:?}", error.kind)
                        .contains("specialization symbol interning failed")
                    && error.span() == Some(specialization_span)
            })
        {
            observed = Some(limit);
            break;
        }
    }
    assert!(
        observed.is_some(),
        "specialization materialization must report the owning symbol-space exhaustion"
    );
}

#[test]
fn cross_body_specialization_chain_still_overflows() {
    // The chain-depth budget must still reject unbounded cross-body
    // instantiation chains: `deepen<n>` instantiates `deepen<n + 1>`, so
    // each body publishes a strictly deeper specialization and the nesting
    // depth grows without bound. This must fail with the same E1200
    // (`maximum nesting depth`) diagnostic as before.
    let invalid = snapshot(
        &[(
            1,
            "/p/main.rue",
            "main.rue",
            "fn deepen(comptime n: i32) -> i32 { deepen(n + 1) }\n\
                 fn main() -> i32 { deepen(0) }",
        )],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&invalid).into_result().unwrap();
    let errors = session.rooted_cfg(&CompileOptions::default()).unwrap_err();
    assert!(
        matches!(
            errors.first().map(|error| &error.kind),
            Some(ErrorKind::ComptimeEvaluationFailed { reason })
                if reason.contains("maximum nesting depth")
        ),
        "runaway cross-body specialization chain must overflow with E1200"
    );
}

#[test]
fn file_const_anonymous_types_use_epoch_local_comptime_producers() {
    for source in [
        r#"
const T: type = struct { value: i32 };
fn main() -> i32 {
    let value: T = T { value: 42 };
    value.value
}
"#,
        r#"
const T: type = enum { A, B(i32) };
fn main() -> i32 { 0 }
"#,
    ] {
        let source = snapshot(&[(7, "/p/main.rue", "main.rue", source)], 7);
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        let semantic = session.rooted_cfg(&CompileOptions::default()).unwrap();
        assert!(!semantic.functions().is_empty());
    }
}

#[test]
fn declaration_failures_surface_one_exact_diagnostic_per_fixture() {
    for (text, expected) in [
        (
            "const value: i32 = 1; const value: i32 = 2; fn main() {}",
            "duplicate constant 'value'",
        ),
        (
            "struct Value {} drop fn Value(self) {} drop fn Value(self) {} fn main() {}",
            "duplicate destructor for type 'Value'",
        ),
        (
            "drop fn Missing(self) {} fn main() {}",
            "unknown type 'Missing' in destructor",
        ),
    ] {
        let source = snapshot(&[(1, "/main.rue", "main.rue", text)], 1);
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        let query = match session.rooted_cfg(&CompileOptions::default()) {
            Err(errors) => errors,
            Ok(_) => panic!("query path unexpectedly accepted failure fixture"),
        };
        let messages = query.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            messages,
            vec![expected.to_owned()],
            "declaration failure diagnostics changed for fixture: {text}"
        );
    }
}

#[test]
fn import_graph_requires_committed_discovery_for_import_bearing_revisions() {
    let source = snapshot(
        &[
            (
                1,
                "/p/app/main.rue",
                "app/main.rue",
                "fn main() -> i32 { let h = @import(\"helper.rue\"); 0 }",
            ),
            (2, "/p/app/helper.rue", "app/helper.rue", "fn helper() {}"),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let error = session.committed_import_graph().unwrap_err();
    assert!(
        error
            .to_string()
            .contains("no closed-valid import discovery revision is committed")
    );
}

#[test]
fn committed_discovery_graph_is_consumed_without_resolution_fallback() {
    let source = snapshot(
        &[
            (
                1,
                "/p/main.rue",
                "main.rue",
                "fn main() -> i32 { let s = @import(\"helper.rue\"); 0 }",
            ),
            (2, "/p/helper.rue", "helper.rue", "fn helper() {}"),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);
    assert!(session.committed_import_graph().is_ok());
}

#[test]
fn empty_import_graph_is_send_sync_and_concurrently_readable() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<CanonicalImportGraphOutput>();
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&base())
        .unwrap()
        .drive(&mut session)
        .unwrap();
    let graph = session.committed_import_graph().unwrap();
    assert!(graph.graph().records().is_empty());
    std::thread::spawn(move || assert!(graph.validation().is_valid()))
        .join()
        .unwrap();
}

#[test]
fn parse_family_reselects_canonical_origin_after_diagnostic_index_eviction() {
    let source = base();
    let mut session = CompilerSession::new();
    let origin = session.update(&source).diagnostics().clone();

    evict_diagnostic_index(&mut session);
    assert!(
        session
            .most_recent_diagnostics_for(&source, &FrontendDiagnosticIdentity::Syntax)
            .is_none()
    );
    let publications = session.work().diagnostic_publications;
    let invalidations = session.work().diagnostic_invalidations;
    let reuses = session.work().diagnostic_reuses;

    let exact = session.update(&source);

    assert!(Arc::ptr_eq(exact.diagnostics(), &origin));
    assert_eq!(exact.work(), ParsedModulesWork::default());
    assert_eq!(session.work().diagnostic_publications, publications);
    assert_eq!(session.work().diagnostic_invalidations, invalidations);
    assert_eq!(session.work().diagnostic_reuses, reuses + 1);
    assert!(Arc::ptr_eq(
        session
            .most_recent_diagnostics_for(&source, &FrontendDiagnosticIdentity::Syntax)
            .unwrap(),
        &origin
    ));
}

#[test]
fn parse_family_reselects_presentation_origin_after_diagnostic_index_eviction() {
    let source = base();
    let mut session = CompilerSession::new();
    let origin = session
        .update_for_presentation(&source)
        .diagnostics()
        .clone();

    evict_diagnostic_index(&mut session);
    assert!(
        session
            .most_recent_diagnostics_for(&source, &FrontendDiagnosticIdentity::Syntax)
            .is_none()
    );
    let publications = session.work().diagnostic_publications;
    let invalidations = session.work().diagnostic_invalidations;
    let reuses = session.work().diagnostic_reuses;

    let exact = session.update_for_presentation(&source);

    assert!(Arc::ptr_eq(exact.diagnostics(), &origin));
    assert_eq!(exact.work(), ParsedModulesWork::default());
    assert_eq!(session.work().diagnostic_publications, publications);
    assert_eq!(session.work().diagnostic_invalidations, invalidations);
    assert_eq!(session.work().diagnostic_reuses, reuses + 1);
    assert!(Arc::ptr_eq(
        session
            .most_recent_diagnostics_for(&source, &FrontendDiagnosticIdentity::Syntax)
            .unwrap(),
        &origin
    ));
}

#[test]
fn reselected_parse_terminal_is_the_only_baseline_for_the_next_miss() {
    let a = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }"),
            (2, "/p/helper.rue", "helper.rue", "fn helper() -> i32 { 0 }"),
        ],
        1,
    );
    let b = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", "fn main() -> i32 { 1 }"),
            (2, "/p/helper.rue", "helper.rue", "fn helper() -> i32 { 0 }"),
        ],
        1,
    );
    let c = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", "fn main() -> i32 { 0 }"),
            (2, "/p/helper.rue", "helper.rue", "fn helper() -> i32 { 2 }"),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    session.update(&a).into_result().unwrap();
    session.update(&b).into_result().unwrap();

    let reselected = session.update(&a);
    assert_eq!(reselected.work(), ParsedModulesWork::default());

    let next = session.update(&c);
    assert_eq!(next.work().modules_reused, 1);
    assert_eq!(next.work().modules_reparsed, 1);
}

#[test]
fn direct_import_cache_reselects_its_origin_after_diagnostic_index_eviction() {
    let source = base();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let origin = session.import_diagnostics().unwrap();
    let stage = origin.identity().clone();

    evict_diagnostic_index(&mut session);
    assert!(
        session
            .most_recent_diagnostics_for(&source, &stage)
            .is_none()
    );
    let publications = session.work().diagnostic_publications;

    let reused = session.import_diagnostics().unwrap();

    assert!(Arc::ptr_eq(&reused, &origin));
    assert_eq!(session.work().import_diagnostics.executions, 1);
    assert_eq!(session.work().import_diagnostics.reuses, 1);
    assert_eq!(session.work().diagnostic_publications, publications);
    assert!(Arc::ptr_eq(
        session
            .most_recent_diagnostics_for(&source, &stage)
            .unwrap(),
        &origin
    ));
}

#[test]
fn specialized_reuse_survives_relocation_file_ids_and_input_order() {
    let original = snapshot(
        &[
            (
                71,
                "/old/main.rue",
                "main.rue",
                "const lib = @import(\"lib.rue\"); fn main() -> i32 { lib.id(i32, 42) }",
            ),
            (
                72,
                "/old/lib.rue",
                "lib.rue",
                "pub fn id(comptime T: type, value: T) -> T { value }",
            ),
        ],
        71,
    );
    let relocated = snapshot(
        &[
            (
                4,
                "/new/lib.rue",
                "lib.rue",
                "pub fn id(comptime T: type, value: T) -> T { value }",
            ),
            (
                9,
                "/new/main.rue",
                "main.rue",
                "const lib = @import(\"lib.rue\"); fn main() -> i32 { lib.id(i32, 42) }",
            ),
        ],
        9,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &original);
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    publish_with_test_imports(&mut session, &relocated);
    let options = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let reused = session.rooted_cfg(&options).unwrap();
    let mut fresh_session = CompilerSession::new();
    publish_with_test_imports(&mut fresh_session, &relocated);
    let fresh = fresh_session.rooted_cfg(&options).unwrap();
    assert_eq!(
        reused
            .functions()
            .iter()
            .map(|function| (
                &function.function,
                function.record.codegen.defined_symbol.as_ref()
            ))
            .collect::<Vec<_>>(),
        fresh
            .functions()
            .iter()
            .map(|function| (
                &function.function,
                function.record.codegen.defined_symbol.as_ref()
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        reused.string_domains().collect::<Vec<_>>(),
        fresh.string_domains().collect::<Vec<_>>()
    );
    assert_eq!(
        format!("{:?}", reused.warnings()),
        format!("{:?}", fresh.warnings())
    );
    assert_diagnostic_parity(&session, &fresh_session);
}

#[test]
fn specialized_target_and_preview_boundaries_fail_closed_exactly() {
    let source = snapshot(
        &[(
            42,
            "/p/main.rue",
            "main.rue",
            "fn id(comptime T: type, value: T) -> T { value } fn main() -> i32 { id(i32, 42) }",
        )],
        42,
    );
    let run = |options: CompileOptions| {
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        session.rooted_cfg(&CompileOptions::default()).unwrap();
        session.rooted_cfg(&options).unwrap()
    };
    let other_target = *Target::all()
        .iter()
        .find(|target| **target != CompileOptions::default().target)
        .unwrap();
    let target = run(CompileOptions {
        target: other_target,
        ..CompileOptions::default()
    });
    assert_eq!(target.functions().len(), 2);

    let preview = run(CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::TestInfra]),
        ..CompileOptions::default()
    });
    assert_eq!(preview.functions().len(), 2);
}

#[test]
fn warning_specializations_recompute_once_and_are_never_published() {
    let source = snapshot(
        &[(
            42,
            "/p/main.rue",
            "main.rue",
            "fn noisy(comptime n: i32) -> i32 { let unused = 0; n } fn main() -> i32 { noisy(1) + noisy(1) }",
        )],
        42,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let cold = session.rooted_cfg(&CompileOptions::default()).unwrap();
    assert_eq!(cold.warnings().len(), 1);

    let warm = session
        .rooted_cfg(&CompileOptions {
            opt_level: OptLevel::O1,
            ..CompileOptions::default()
        })
        .unwrap();
    assert_eq!(warm.warnings().len(), 1);
    assert_eq!(
        format!("{:?}", warm.warnings()),
        format!("{:?}", cold.warnings())
    );
}

/// Warnings are presented in module-path order, then by span, then by
/// rendered text — never in file-id, import, or query-scheduling order.
///
/// The fixture crosses all three sources of warnings that reach a rooted
/// CFG: imported body warnings from a called module, imported body
/// warnings from the root, and unused-function warnings collected from the
/// declaration set.
#[test]
fn warnings_are_ordered_by_module_then_span_across_modules() {
    const ROOT: &str = "const zeta = @import(\"zeta.rue\");\n\
             const alpha = @import(\"alpha.rue\");\n\
             fn main() -> i32 {\n\
             let unused_main = 1;\n\
             zeta.z() + alpha.a()\n\
             }\n";
    const ALPHA: &str = "pub fn a() -> i32 {\n\
             let unused_alpha = 2;\n\
             3\n\
             }\n\
             fn dead_alpha() -> i32 { 4 }\n";
    const ZETA: &str = "pub fn z() -> i32 {\n\
             let unused_zeta = 5;\n\
             6\n\
             }\n\
             fn dead_zeta() -> i32 { 7 }\n";
    // The root module's own path sorts between its two imports, so
    // module-path order (alpha, main, zeta) and the root-first order that
    // discovery and file ids follow (main, alpha, zeta) disagree.
    let source = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", ROOT),
            (2, "/p/zeta.rue", "zeta.rue", ZETA),
            (3, "/p/alpha.rue", "alpha.rue", ALPHA),
        ],
        1,
    );

    let observe = || {
        let mut session = CompilerSession::new();
        publish_with_test_imports(&mut session, &source);
        let rooted = session.rooted_cfg(&CompileOptions::default()).unwrap();
        let published = session
            .published_snapshot
            .clone()
            .expect("the rooted CFG published its program");
        rooted
            .warnings()
            .iter()
            .map(|warning| {
                let span = warning.span().expect("every fixture warning is located");
                let module = published
                    .metadata()
                    .logical_path(span.file_id)
                    .expect("every fixture warning names a published module")
                    .to_owned();
                (module, span.start, warning.to_string())
            })
            .collect::<Vec<_>>()
    };
    let observed = observe();

    let placement = observed
        .iter()
        .map(|(module, start, _)| (module.clone(), *start))
        .collect::<Vec<_>>();
    let modules = placement
        .iter()
        .map(|(module, _)| module.clone())
        .collect::<Vec<_>>();
    assert_eq!(
        modules,
        ["alpha.rue", "alpha.rue", "main.rue", "zeta.rue", "zeta.rue"],
        "warnings group by module path, not by file id: {observed:?}"
    );
    for window in placement.windows(2) {
        let (left, right) = (&window[0], &window[1]);
        assert!(
            left.0 != right.0 || left.1 < right.1,
            "warnings within one module ascend by span: {observed:?}"
        );
    }

    let named = |index: usize, needle: &str| {
        assert!(
            observed[index].2.contains(needle),
            "warning {index} should name `{needle}`: {observed:?}"
        );
    };
    named(0, "unused_alpha");
    named(1, "dead_alpha");
    named(2, "unused_main");
    named(3, "unused_zeta");
    named(4, "dead_zeta");

    assert_eq!(
        observe(),
        observed,
        "the same program must present the same warnings in the same order"
    );
}

#[test]
fn callable_alias_is_rejected_as_comptime_value_argument() {
    let source = snapshot(
        &[(
            42,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> i32 { 1 } const F = helper; fn Witness(comptime T: type, comptime value: T) -> type { struct { marker: i32 } } fn bad(value: Witness(type, F)) -> i32 { value.marker } fn main() -> i32 { 0 }",
        )],
        42,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let errors = session.rooted_cfg(&CompileOptions::default()).unwrap_err();
    assert!(errors.iter().any(|error| {
        error
            .to_string()
            .contains("callable alias cannot be passed as a comptime value argument")
    }));
}

#[test]
fn nested_specialized_bodies_reuse_and_close_over_changed_callees() {
    let source_text = "fn inner(comptime T: type, value: T) -> T { value }\n\
             fn outer(comptime T: type, value: T) -> T { inner(T, value) }\n\
             fn main() -> i32 { outer(i32, 41) + outer(i32, 1) }";
    let source = snapshot(&[(42, "/p/main.rue", "main.rue", source_text)], 42);
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();

    let optimized = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    session.rooted_cfg(&optimized).unwrap();

    let unrelated_text = format!("{source_text}\nfn unrelated() -> i32 {{ 7 }}");
    let unrelated = snapshot(
        &[(42, "/p/main.rue", "main.rue", unrelated_text.as_str())],
        42,
    );
    session.update(&unrelated).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();

    let changed_text = "fn inner(comptime T: type, value: T) -> T { let copy = value; copy }\n\
             fn outer(comptime T: type, value: T) -> T { inner(T, value) }\n\
             fn main() -> i32 { outer(i32, 41) + outer(i32, 1) }\n\
             fn unrelated() -> i32 { 7 }";
    let changed_source = snapshot(&[(42, "/p/main.rue", "main.rue", changed_text)], 42);
    session.update(&changed_source).into_result().unwrap();
    let changed = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh = CompilerSession::new();
    fresh.update(&changed_source).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&CompileOptions::default()).unwrap();
    assert_eq!(
        normalize_session_local_spurs(format!("{:?}", changed.functions())),
        normalize_session_local_spurs(format!("{:?}", fresh.functions()))
    );
}

#[test]
fn recursive_specialized_candidates_reenter_the_fixed_point_once_each() {
    let source = snapshot(
        &[(
            42,
            "/p/main.rue",
            "main.rue",
            r#"fn fib(comptime n: i32) -> i32 {
                       if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
                   }
                   fn main() -> i32 { fib(5) + fib(5) }"#,
        )],
        42,
    );
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();

    let optimized = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let warm = session.rooted_cfg(&optimized).unwrap();
    assert_eq!(warm.functions().len(), 7);
}

#[test]
fn evaluated_away_named_const_provenance_invalidates_only_affected_instance() {
    let first_text = "const answer: i32 = 41;\n\
             fn choose(comptime use_answer: bool) -> i32 {\n\
                 if use_answer { answer } else { 1 }\n\
             }\n\
             fn main() -> i32 { choose(true) + choose(false) }";
    let first = snapshot(&[(42, "/p/main.rue", "main.rue", first_text)], 42);
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    let cold = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let choose_true = cold
        .functions()
        .iter()
        .find(|function| {
            specialization_arguments(function, "choose").is_some_and(|arguments| {
                arguments.values.as_ref() == [crate::CanonicalArgumentValue::Bool(true)]
            })
        })
        .unwrap();
    let choose_true_key = crate::body_query::BodyQueryKey::new(
        choose_true.function.clone(),
        crate::semantic_query_nucleus::SemanticQueryConfiguration {
            target: CompileOptions::default().target,
            preview_features: StablePreviewFeatures::new(
                &CompileOptions::default().preview_features,
            ),
        },
    );
    let transaction = retained_body_transaction(&session, &choose_true_key).2;
    assert!(
        transaction.references().0.iter().any(|reference| matches!(
            reference,
            crate::body_query::BodyReference::Definition(definition)
                if definition.name() == "answer"
        )),
        "{transaction:?}"
    );
    let dependency_nodes = retained_body_dependency_nodes(&session, &choose_true_key);
    assert!(
        dependency_nodes
            .iter()
            .any(|node| node.contains("const:") && node.contains("answer")),
        "{dependency_nodes:?}"
    );

    let changed_text = first_text.replace("41", "42");
    let changed_source = snapshot(
        &[(42, "/p/main.rue", "main.rue", changed_text.as_str())],
        42,
    );
    session.update(&changed_source).into_result().unwrap();
    let changed = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh = CompilerSession::new();
    fresh.update(&changed_source).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&CompileOptions::default()).unwrap();
    assert_eq!(
        format!("{:?}", changed.functions()),
        format!("{:?}", fresh.functions())
    );
}

#[test]
fn specialized_drop_provenance_invalidates_only_the_owning_instance() {
    let first_text = "fn cleanup() {}\n\
             struct Resource { value: i32 }\n\
             drop fn Resource(self) { cleanup(); }\n\
             fn borrowed(comptime n: i32, borrow resource: Resource) -> i32 {\n\
                 resource.value + n\n\
             }\n\
             fn owned(comptime n: i32, resource: Resource) -> i32 {\n\
                 resource.value + n\n\
             }\n\
             fn main() -> i32 {\n\
                 let left = Resource { value: 20 };\n\
                 let right = Resource { value: 20 };\n\
                 borrowed(1, borrow left) + owned(1, right)\n\
             }";
    let first = snapshot(&[(43, "/p/main.rue", "main.rue", first_text)], 43);
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();

    let changed_text = first_text.replace("cleanup();", "cleanup(); let marker = 0;");
    let changed_source = snapshot(
        &[(43, "/p/main.rue", "main.rue", changed_text.as_str())],
        43,
    );
    session.update(&changed_source).into_result().unwrap();
    let changed = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh_session = CompilerSession::new();
    fresh_session.update(&changed_source).into_result().unwrap();
    let fresh = fresh_session
        .rooted_cfg(&CompileOptions::default())
        .unwrap();
    assert_body_artifact_parity(&changed, &fresh);
    assert_diagnostic_parity(&session, &fresh_session);
}

#[test]
fn unreachable_composite_body_candidate_is_never_imported() {
    let original = snapshot(
        &[(
            71,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> [i32; 2] { [1, 2] }\nfn main() -> i32 { helper()[0] }",
        )],
        71,
    );
    let edited = snapshot(
        &[(
            71,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> [i32; 2] { [1, 2] }\nfn main() -> i32 { 0 }",
        )],
        71,
    );
    let mut session = CompilerSession::new();
    session.update(&original).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&edited).into_result().unwrap();
    let reused = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh = CompilerSession::new();
    fresh.update(&edited).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&CompileOptions::default()).unwrap();
    assert_eq!(
        format!("{:?}", reused.functions()),
        format!("{:?}", fresh.functions())
    );
    assert_eq!(reused.type_pool_stats(), fresh.type_pool_stats());
}

#[test]
fn exact_semantic_cache_hit_restores_its_successful_body_baseline() {
    let a = snapshot(
        &[(
            73,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> i32 { 1 }\nfn main() -> i32 { helper() }",
        )],
        73,
    );
    let b = snapshot(
        &[(
            73,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> i32 { 2 }\nfn main() -> i32 { helper() }",
        )],
        73,
    );
    let a_prime = snapshot(
        &[(
            73,
            "/p/main.rue",
            "main.rue",
            "fn helper() -> i32 { 1 }\nfn main() -> i32 { helper() + 1 }",
        )],
        73,
    );
    let mut session = CompilerSession::new();
    session.update(&a).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&b).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&a).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&a_prime).into_result().unwrap();
    let output = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh = CompilerSession::new();
    fresh.update(&a_prime).into_result().unwrap();
    let fresh = fresh.rooted_cfg(&CompileOptions::default()).unwrap();
    assert_eq!(
        format!("{:?}", output.functions()),
        format!("{:?}", fresh.functions())
    );
}

#[test]
fn mutual_recursion_edit_rebuilds_the_cycle_and_callers_only() {
    let original = snapshot(
        &[(
            82,
            "/p/main.rue",
            "main.rue",
            r#"
            fn a(n: i32) -> i32 { if n == 0 { 0 } else { b(n - 1) } }
            fn b(n: i32) -> i32 { if n == 0 { 0 } else { a(n - 1) } }
            fn spare() -> i32 { 7 }
            fn main() -> i32 { a(2) + spare() }
        "#,
        )],
        82,
    );
    let edited = snapshot(
        &[(
            82,
            "/p/main.rue",
            "main.rue",
            r#"
            fn a(n: i32) -> i32 { if n == 0 { 1 } else { b(n - 1) } }
            fn b(n: i32) -> i32 { if n == 0 { 0 } else { a(n - 1) } }
            fn spare() -> i32 { 7 }
            fn main() -> i32 { a(2) + spare() }
        "#,
        )],
        82,
    );
    let mut session = CompilerSession::new();
    session.update(&original).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&edited).into_result().unwrap();
    let actual = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh_session = CompilerSession::new();
    fresh_session.update(&edited).into_result().unwrap();
    let fresh = fresh_session
        .rooted_cfg(&CompileOptions::default())
        .unwrap();
    assert_body_artifact_parity(&actual, &fresh);
    assert_diagnostic_parity(&session, &fresh_session);
}

#[test]
fn recursive_body_edit_rebuilds_self_and_transitive_caller_only() {
    let original = snapshot(
        &[(
            83,
            "/p/main.rue",
            "main.rue",
            "fn recurse(n: i32) -> i32 { if n == 0 { 0 } else { recurse(n - 1) } } fn spare() -> i32 { 3 } fn main() -> i32 { recurse(2) + spare() }",
        )],
        83,
    );
    let edited = snapshot(
        &[(
            83,
            "/p/main.rue",
            "main.rue",
            "fn recurse(n: i32) -> i32 { if n == 0 { 1 } else { recurse(n - 1) } } fn spare() -> i32 { 3 } fn main() -> i32 { recurse(2) + spare() }",
        )],
        83,
    );
    let mut session = CompilerSession::new();
    session.update(&original).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&edited).into_result().unwrap();
    let actual = session.rooted_cfg(&CompileOptions::default()).unwrap();
    let mut fresh_session = CompilerSession::new();
    fresh_session.update(&edited).into_result().unwrap();
    let fresh = fresh_session
        .rooted_cfg(&CompileOptions::default())
        .unwrap();
    assert_body_artifact_parity(&actual, &fresh);
    assert_diagnostic_parity(&session, &fresh_session);
}

#[test]
fn body_reuse_survives_relocation_file_ids_and_input_permutation() {
    let original = snapshot(
        &[
            (
                91,
                "/one/main.rue",
                "main.rue",
                "fn helper() -> i32 { 1 } fn main() -> i32 { helper() }",
            ),
            (92, "/one/dead.rue", "dead.rue", "fn dead() -> i32 { 2 }"),
        ],
        91,
    );
    let relocated = snapshot(
        &[
            (4, "/else/dead.rue", "dead.rue", "fn dead() -> i32 { 2 }"),
            (
                7,
                "/else/main.rue",
                "main.rue",
                "fn helper() -> i32 { 1 } fn main() -> i32 { helper() }",
            ),
        ],
        7,
    );
    let mut session = CompilerSession::new();
    session.update(&original).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&relocated).into_result().unwrap();
    let options = CompileOptions {
        opt_level: OptLevel::O1,
        ..CompileOptions::default()
    };
    let actual = session.rooted_cfg(&options).unwrap();
    let mut fresh_session = CompilerSession::new();
    fresh_session.update(&relocated).into_result().unwrap();
    let fresh = fresh_session.rooted_cfg(&options).unwrap();
    assert_body_artifact_parity(&actual, &fresh);
    assert_diagnostic_parity(&session, &fresh_session);
}

#[test]
fn target_preview_root_and_signature_changes_reject_body_artifacts() {
    let source = snapshot(
        &[(
            101,
            "/p/main.rue",
            "main.rue",
            "fn value() -> i32 { 1 } fn main() -> i32 { value(); 0 }",
        )],
        101,
    );
    let signature = snapshot(
        &[(
            101,
            "/p/main.rue",
            "main.rue",
            "fn value() -> i64 { 1 } fn main() -> i32 { value(); 0 }",
        )],
        101,
    );
    let run = |options: CompileOptions, next: &SourceSnapshot| {
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        session.rooted_cfg(&CompileOptions::default()).unwrap();
        session.update(next).into_result().unwrap();
        session.rooted_cfg(&options).unwrap()
    };
    let other_target = *Target::all()
        .iter()
        .find(|target| **target != CompileOptions::default().target)
        .unwrap();
    let target = run(
        CompileOptions {
            target: other_target,
            ..CompileOptions::default()
        },
        &source,
    );
    assert_eq!(target.functions().len(), 2);
    let preview = run(
        CompileOptions {
            preview_features: PreviewFeatures::from([PreviewFeature::TestInfra]),
            ..CompileOptions::default()
        },
        &source,
    );
    assert_eq!(preview.functions().len(), 2);
    let signature = run(CompileOptions::default(), &signature);
    assert_eq!(signature.functions().len(), 2);

    // Both files carry a top-level `main` so either can serve as the root
    // (RUE-920: a non-root `main` is an ordinary, inert function). Only the
    // designated root's `main` is the entry point, so switching the root
    // still forces a body re-analysis without a duplicate-main error.
    let both_roots = snapshot(
        &[
            (101, "/p/main.rue", "main.rue", "fn main() -> i32 { 1 }"),
            (102, "/p/other.rue", "other.rue", "fn main() -> i32 { 2 }"),
        ],
        101,
    );
    let other_root = snapshot(
        &[
            (101, "/p/main.rue", "main.rue", "fn main() -> i32 { 1 }"),
            (102, "/p/other.rue", "other.rue", "fn main() -> i32 { 2 }"),
        ],
        102,
    );
    let mut session = CompilerSession::new();
    session.update(&both_roots).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&other_root).into_result().unwrap();
    let root = session.rooted_cfg(&CompileOptions::default()).unwrap();
    assert_eq!(root.functions().len(), 1);
}

#[test]
fn malformed_well_known_option_repairs_to_fresh_rooted_cfgs() {
    let options = CompileOptions::default();
    let program = r#"
const opt = @import("std/option.rue");
fn main() -> i32 {
    let O = opt.Option(i32);
    match @parse_i32("42") {
        O.Some(value) => value,
        O.None => 0,
    }
}
"#;
    let malformed = well_known_option_snapshot_with_source(
        program,
        "pub fn Option(comptime T: type) -> type { missing }",
    );
    let repaired = well_known_option_isolation_snapshot(program);

    let mut warm = CompilerSession::new();
    publish_with_test_imports(&mut warm, &malformed);
    let errors = warm
        .rooted_cfg(&options)
        .expect_err("the malformed trusted Option specialization must fail");
    assert!(
        errors.to_string().contains("missing"),
        "the failed attempt must retain the trusted declaration diagnostic: {errors}"
    );
    assert!(
        warm.queries.revisioned.any_body_transaction_terminal(),
        "typed body-control classification must be published atomically"
    );
    publish_with_test_imports(&mut warm, &repaired);
    let warm_repaired = warm
        .rooted_cfg(&options)
        .expect("the repaired successor must compile");

    let mut fresh = CompilerSession::new();
    publish_with_test_imports(&mut fresh, &repaired);
    let fresh_repaired = fresh
        .rooted_cfg(&options)
        .expect("the repaired snapshot must compile fresh");

    crate::test_support::assert_rooted_cfg_value_parity(
        "malformed-state warming must not change repaired canonical semantics",
        &warm_repaired,
        &fresh_repaired,
    );
    assert!(warm.queries.revisioned.any_body_transaction_terminal());
}

/// Query-edge isolation. Two reached bodies demand DIFFERENT well-known
/// `Option` payloads: `left` uses `@parse_i32` (payload i32), `right` uses
/// `@parse_i64` (payload i64). Each body derives its OWN exact payload set from
/// its canonical raw body and roots only that payload's `Option`
/// specialization, so:
///
/// 1. `left`'s dependency edges reach the i32 `Option` specialization and NOT
///    the i64 one; `right`'s reach the i64 specialization and NOT the i32 one.
///    A body therefore cannot inherit failure or cancellation from an
///    unrelated body's specialization — it has no edge to it.
/// 2. Invalidating the i64 specialization's owning body (editing `right`)
///    leaves `left`'s terminal identity (its published stamp) unchanged: with
///    no edge to the churned specialization, `left` is reused, not recomputed.
#[test]
fn sibling_body_retains_no_edge_to_a_distinct_payload_specialization() {
    let options = CompileOptions::default();

    // Locate the ComptimeCall specialization edges by the payload spelled in
    // the dependency node's Debug rendering. The two bodies demand distinct
    // payloads, so distinct nodes carry the i32 and i64 type arguments.
    let has_i32_option_edge = |nodes: &[String]| {
        nodes.iter().any(|node| {
            node.contains("comptime:") && node.contains("Option") && node.contains("I32)")
        })
    };
    let has_i64_option_edge = |nodes: &[String]| {
        nodes.iter().any(|node| {
            node.contains("comptime:") && node.contains("Option") && node.contains("I64)")
        })
    };

    let program_v1 = r#"
const opt = @import("std/option.rue");
fn left(s: str) -> opt.Option(i32) {
    let O = opt.Option(i32);
    O.Some(@parse_i32(s)?)
}
fn right(s: str) -> opt.Option(i64) {
    let O = opt.Option(i64);
    O.Some(@parse_i64(s)?)
}
fn main() -> i32 {
    let OA = opt.Option(i32);
    let OB = opt.Option(i64);
    let a = match left("1") { OA.Some(v) => v, OA.None => 0 };
    let b = match right("2") { OB.Some(v) => @intCast(v), OB.None => 0 };
    a + b
}
"#;

    let source_v1 = well_known_option_isolation_snapshot(program_v1);
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source_v1);
    session.rooted_cfg(&options).unwrap();

    let left_key = body_query_key(&mut session, &options, "left");
    let right_key = body_query_key(&mut session, &options, "right");

    let left_nodes = retained_body_dependency_nodes(&session, &left_key);
    let right_nodes = retained_body_dependency_nodes(&session, &right_key);

    assert!(
        has_i32_option_edge(&left_nodes),
        "left (i32) must have an edge to the Option(i32) specialization: {left_nodes:?}",
    );
    assert!(
        !has_i64_option_edge(&left_nodes),
        "left (i32) must have NO edge to the sibling's Option(i64) specialization: {left_nodes:?}",
    );
    assert!(
        has_i64_option_edge(&right_nodes),
        "right (i64) must have an edge to the Option(i64) specialization: {right_nodes:?}",
    );
    assert!(
        !has_i32_option_edge(&right_nodes),
        "right (i64) must have NO edge to the sibling's Option(i32) specialization: {right_nodes:?}",
    );

    // `left`'s terminal identity before the sibling churns.
    let left_stamp_v1 = retained_body_transaction(&session, &left_key).0;

    // Invalidate the i64 specialization's owning body: edit ONLY `right`,
    // keeping its i64 payload demand. `left`'s raw body and its i32 demand are
    // untouched, and it has no edge to the i64 specialization, so its terminal
    // must be reused with an unchanged stamp.
    let program_v2 = r#"
const opt = @import("std/option.rue");
fn left(s: str) -> opt.Option(i32) {
    let O = opt.Option(i32);
    O.Some(@parse_i32(s)?)
}
fn right(s: str) -> opt.Option(i64) {
    let O = opt.Option(i64);
    let _churn = 7 + 8;
    O.Some(@parse_i64(s)?)
}
fn main() -> i32 {
    let OA = opt.Option(i32);
    let OB = opt.Option(i64);
    let a = match left("1") { OA.Some(v) => v, OA.None => 0 };
    let b = match right("2") { OB.Some(v) => @intCast(v), OB.None => 0 };
    a + b
}
"#;
    let source_v2 = well_known_option_isolation_snapshot(program_v2);
    publish_with_test_imports(&mut session, &source_v2);
    session.rooted_cfg(&options).unwrap();

    let left_key_v2 = body_query_key(&mut session, &options, "left");
    let left_stamp_v2 = retained_body_transaction(&session, &left_key_v2).0;

    assert_eq!(
        left_stamp_v1, left_stamp_v2,
        "editing the i64-owning sibling must not disturb left's terminal identity: \
             left has no edge to the i64 specialization",
    );
}

#[allow(dead_code)]
fn projected_anonymous_nominals(
    session: &mut CompilerSession,
    options: &CompileOptions,
) -> Arc<[crate::durable_semantics::DurableAnonymousNominal]> {
    let merged = session.merge().unwrap();
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    session
        .queries
        .revisioned
        .projected_declaration_semantics(
            revision,
            merged.ast(),
            options.target,
            &options.preview_features,
            rue_query::CancellationToken::new(),
        )
        .unwrap()
        .anonymous_nominals
}

/// Warm-session locality of callable identity (RUE-1125).
///
/// Inserting an unreachable, same-named free function into an unrelated
/// module must not touch an existing function at all. Identity is derived
/// from a declaration's own module and source name, so `helpers.value`
/// keeps its semantic identity, its body/declaration terminals, its
/// dependency set, its machine symbol, and its presentation name, and its
/// body is reused rather than recomputed.
#[test]
fn an_unrelated_same_named_declaration_does_not_disturb_a_warm_body() {
    const ROOT: &str = "const helpers = @import(\"helpers.rue\");\n\
             const spare = @import(\"spare.rue\");\n\
             fn main() -> i32 { helpers.value() + spare.unrelated() }";
    const HELPERS: &str = "pub fn value() -> i32 { 10 }";
    const SPARE: &str = "pub fn unrelated() -> i32 { 20 }";
    let program = |spare: &str| {
        snapshot(
            &[
                (1, "/p/main.rue", "main.rue", ROOT),
                (2, "/p/helpers.rue", "helpers.rue", HELPERS),
                (3, "/p/spare.rue", "spare.rue", spare),
            ],
            1,
        )
    };
    let options = CompileOptions::default();

    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &program(SPARE));
    let cold = session.rooted_cfg(&options).unwrap();
    let value = body_query_key_in(&options, "helpers.rue", "value");

    // Everything RUE-1125 requires to be a function of `value`'s own
    // declaration: its query terminals, its dependency set, its emitted
    // symbols, and how it is presented.
    let observed = |session: &CompilerSession, semantic: &crate::RootedCfgOutput| {
        let function = semantic
            .functions()
            .iter()
            .find(|function| function.definition_source_name() == Some("value"))
            .expect("value is reached from main");
        (
            retained_body_query_stamps(session, &value),
            retained_body_closure_stamps(session, &value),
            retained_body_dependency_nodes(session, &value),
            function.function.clone(),
            function.legacy_name().to_owned(),
            function.record.codegen.defined_symbol.clone(),
        )
    };
    let before = observed(&session, &cold);
    assert_eq!(
        before.4, "__rue_fn_helpers_2erue__value",
        "an ordinary free function is module-qualified from the start"
    );
    let codegen = |session: &mut CompilerSession, semantic| {
        session
            .codegen_units(
                semantic,
                &options,
                rue_codegen::BackendArtifactRequest::default(),
            )
            .unwrap();
        session
            .codegen_executions()
            .iter()
            .find(|(identity, _)| *identity == before.3)
            .map(|(_, execution)| *execution)
            .expect("value publishes a codegen unit")
    };
    assert_eq!(
        codegen(&mut session, &cold),
        rue_query::RequestExecution::Computed
    );

    // Insert an unreachable free function with the same source name into a
    // module `value` has no relationship with. Appending leaves every
    // existing span in `spare.rue` untouched.
    let edited = format!("{SPARE}\n@allow(unused_function)\npub fn value() -> i32 {{ 99 }}\n");
    publish_with_test_imports(&mut session, &program(&edited));
    let warm = session.rooted_cfg(&options).unwrap();
    let after = observed(&session, &warm);

    assert_eq!(
        before.0, after.0,
        "the body transaction and produced-anonymous terminal must keep their stamps"
    );
    assert_eq!(
        before.1, after.1,
        "the body closure and its retained transaction must keep their stamps"
    );
    assert_eq!(before.2, after.2, "the dependency set must be unchanged");
    assert_eq!(
        (&before.3, &before.4, &before.5),
        (&after.3, &after.4, &after.5),
        "semantic identity, internal symbol, and machine symbol must be unchanged"
    );
    assert_eq!(
        warm.work().body_analysis.body_analyses_computed,
        0,
        "no body may be recomputed: {:?}",
        warm.work().body_analysis
    );
    assert_eq!(
        codegen(&mut session, &warm),
        rue_query::RequestExecution::Reused,
        "the machine-code terminal must be reused, not re-emitted"
    );

    // The declaration terminal and the presentation identity are equally
    // unaffected, and the new declaration really is present and distinct.
    let bound = warm
        .declarations()
        .iter()
        .filter(|declaration| declaration.key.name() == "value")
        .map(|declaration| declaration.key.clone())
        .collect::<Vec<_>>();
    let helpers_value = match &before.3 {
        crate::FunctionInstanceKey::Definition(key) => key.clone(),
        other => panic!("value is an ordinary definition: {other:?}"),
    };
    assert!(
        bound.contains(&helpers_value),
        "helpers.value keeps its declaration identity: {bound:?}"
    );
    assert!(
        bound
            .iter()
            .any(|key| key.module().logical_path() == "spare.rue"),
        "the inserted declaration is really bound, as its own module's: {bound:?}"
    );
    assert_eq!(bound.len(), 2, "{bound:?}");
    let presented = session
        .rooted_cfg(&options)
        .unwrap()
        .functions()
        .iter()
        .map(|function| function.source_name().to_owned())
        .collect::<Vec<_>>();
    assert!(
        presented.contains(&"value".to_owned()),
        "presentation names the declaration, not its internal symbol: {presented:?}"
    );

    // Warm and fresh must agree on the whole artifact.
    let mut fresh = CompilerSession::new();
    publish_with_test_imports(&mut fresh, &program(&edited));
    let expected = fresh.rooted_cfg(&options).unwrap();
    assert_rooted_cfg_parity(&session, &warm, &expected);
}

#[test]
fn body_query_stamps_preserve_caller_and_reference_values_across_body_only_edits() {
    let options = CompileOptions::default();
    let first = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 1 } fn main() -> i32 { helper() }",
    )
    .unwrap();
    let second = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 2 } fn main() -> i32 { helper() }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let main = body_query_key(&mut session, &options, "main");
    let helper = body_query_key(&mut session, &options, "helper");
    let first_main = retained_body_query_stamps(&session, &main);
    let first_helper = retained_body_query_stamps(&session, &helper);

    session.update(&second).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let second_main = retained_body_query_stamps(&session, &main);
    let second_helper = retained_body_query_stamps(&session, &helper);

    assert_eq!(
        first_main, second_main,
        "callee bodies are not caller inputs"
    );
    assert_ne!(first_helper.0, second_helper.0);
    assert_eq!(first_helper.1, second_helper.1);
}

#[test]
fn codegen_units_observe_exact_owned_dependencies_and_reuse_unchanged_callers() {
    let options = CompileOptions::default();
    let first = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 1 } fn main() -> i32 { if false { helper() } else { 0 } }",
    )
    .unwrap();
    let second = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 2 } fn main() -> i32 { if false { helper() } else { 0 } }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    let compile_units = |session: &mut CompilerSession| {
        let semantic = session.rooted_cfg(&options).unwrap();
        session
            .codegen_units(
                &semantic,
                &options,
                rue_codegen::BackendArtifactRequest::default(),
            )
            .unwrap();
        semantic
    };

    session.update(&first).into_result().unwrap();
    let cold = compile_units(&mut session);
    assert_eq!(session.codegen_collections(), cold.functions().len());
    assert!(
        session
            .codegen_executions()
            .iter()
            .all(|(_, execution)| { *execution == rue_query::RequestExecution::Computed })
    );
    for (_, work) in session.codegen_attempt_work() {
        let amount = |label: &str| {
            work.iter()
                .find_map(|(candidate, amount)| (candidate.as_ref() == label).then_some(*amount))
                .unwrap_or(0)
        };
        assert_eq!(amount("codegen.dependencies.optimized-cfg"), 1);
        assert_eq!(amount("codegen.lowering.local"), 1);
        assert_eq!(amount("codegen.unit.successes"), 1);
    }
    let cold_main = cold
        .functions()
        .iter()
        .find(|function| function.record.codegen.defined_symbol.as_ref() == "main")
        .unwrap();
    let cold_main_work = session
        .codegen_attempt_work()
        .iter()
        .find(|(identity, _)| identity == &cold_main.function)
        .unwrap();
    assert!(cold_main_work.1.iter().any(|(label, amount)| {
        label.as_ref() == "codegen.domain.symbol-aliases" && *amount > 0
    }));

    session.update(&second).into_result().unwrap();
    let warm = compile_units(&mut session);
    assert_eq!(session.codegen_collections(), warm.functions().len());
    let identity_for = |name: &str| {
        warm.functions()
            .iter()
            .find(|function| function.definition_source_name() == Some(name))
            .unwrap()
            .function
            .clone()
    };
    let execution_for = |identity: &crate::FunctionInstanceKey| {
        session
            .codegen_executions()
            .iter()
            .find_map(|(candidate, execution)| (candidate == identity).then_some(*execution))
            .unwrap()
    };
    assert_eq!(
        execution_for(&identity_for("main")),
        rue_query::RequestExecution::Reused,
        "an optimized-away alias does not make a callee implementation an exact caller dependency"
    );
    assert_eq!(
        execution_for(&identity_for("helper")),
        rue_query::RequestExecution::Computed
    );
    let main_work = session
        .codegen_attempt_work()
        .iter()
        .find(|(identity, _)| identity == &identity_for("main"))
        .unwrap();
    assert!(
        main_work.1.is_empty(),
        "reused codegen terminals perform no local lowering or dependency collection"
    );
}

#[test]
fn sibling_only_edit_reuses_anonymous_member_transaction_cfg_and_codegen() {
    let program = |sibling: &str| {
        let text = format!(
            "fn sibling() -> i32 {{ {sibling} }}\n\
                 const T: type = struct {{\n\
                     value: i32,\n\
                     fn get(self) -> i32 {{ self.value }}\n\
                 }};\n\
                 fn main() -> i32 {{\n\
                     let value: T = T {{ value: 5 }};\n\
                     value.get()\n\
                 }}"
        );
        snapshot(&[(1, "/p/main.rue", "main.rue", text.as_str())], 1)
    };
    let options = CompileOptions::default();
    let configuration = crate::semantic_query_nucleus::SemanticQueryConfiguration {
        target: options.target,
        preview_features: StablePreviewFeatures::new(&options.preview_features),
    };
    let observe = |session: &mut CompilerSession| {
        let semantic = session.rooted_cfg(&options).unwrap();
        let get = semantic
            .functions()
            .iter()
            .find_map(|function| {
                matches!(
                    &function.function,
                    crate::FunctionInstanceKey::AnonymousMember { member, .. }
                        if member.name.as_ref() == "get"
                )
                .then(|| function.function.clone())
            })
            .expect("main reaches the anonymous T.get member");
        let cfg_execution = session
            .rooted_cfg_executions()
            .iter()
            .find_map(|(function, execution)| (function == &get).then_some(*execution))
            .expect("rooted CFG records T.get's optimized-CFG request");
        let transaction_stamp = retained_body_transaction(
            session,
            &crate::body_query::BodyQueryKey::new(get.clone(), configuration.clone()),
        )
        .0;
        let units = session
            .codegen_units(
                &semantic,
                &options,
                rue_codegen::BackendArtifactRequest::default(),
            )
            .unwrap();
        let unit = units
            .iter()
            .find_map(|unit| (unit.function == get).then(|| unit.unit.clone()))
            .expect("T.get publishes a codegen unit");
        let codegen_execution = session
            .codegen_executions()
            .iter()
            .find_map(|(function, execution)| (function == &get).then_some(*execution))
            .expect("codegen records T.get's request");
        (
            get,
            transaction_stamp,
            cfg_execution,
            codegen_execution,
            unit,
        )
    };

    let mut session = CompilerSession::new();
    session.update(&program("1")).into_result().unwrap();
    let first = observe(&mut session);
    assert_eq!(first.2, rue_query::RequestExecution::Computed);
    assert_eq!(first.3, rue_query::RequestExecution::Computed);

    session.update(&program("123456")).into_result().unwrap();
    let second = observe(&mut session);
    assert_eq!(second.0, first.0);
    assert_eq!(second.1, first.1);
    assert_eq!(second.2, rue_query::RequestExecution::Reused);
    assert_eq!(second.3, rue_query::RequestExecution::Reused);
    assert!(Arc::ptr_eq(&first.4, &second.4));
}

#[test]
fn cfg_keys_are_constructed_once_and_typed_equality_resolves_memo_hash_collisions() {
    fn hash(key: &crate::cfg_query::CfgQueryKey) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        std::hash::Hash::hash(key, &mut hasher);
        std::hash::Hasher::finish(&hasher)
    }

    let first = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 1 } fn main() -> i32 { helper() }",
    )
    .unwrap();
    let second = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 2 } fn main() -> i32 { helper() }",
    )
    .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();

    session.update(&first).into_result().unwrap();
    let (first_cfgs, constructions) =
        crate::cfg_query::with_test_cfg_query_key_construction_count(|| {
            session.rooted_cfg(&options)
        });
    let first_cfgs = first_cfgs.unwrap();
    assert_eq!(
        constructions,
        first_cfgs.cfgs.len(),
        "a no-accessor production root constructs each final CFG key exactly once"
    );
    let first_helper = first_cfgs
        .cfgs
        .iter()
        .find(|cfg| crate::cfg_query::accessor_source_name(&cfg.function) == "helper")
        .unwrap()
        .optimized_cfg_key
        .cfg
        .clone();
    drop(first_cfgs);

    session.update(&second).into_result().unwrap();
    let second_cfgs = session.rooted_cfg(&options).unwrap();
    let second_helper = second_cfgs
        .cfgs
        .iter()
        .find(|cfg| crate::cfg_query::accessor_source_name(&cfg.function) == "helper")
        .unwrap()
        .optimized_cfg_key
        .cfg
        .clone();

    assert_ne!(first_helper, second_helper);
    assert_eq!(
        hash(&first_helper),
        hash(&second_helper),
        "semantic versions of one function deliberately share the cheap memo partition"
    );
    let mut exact = AHashMap::new();
    exact.insert(first_helper, "first");
    exact.insert(second_helper, "second");
    assert_eq!(exact.len(), 2, "typed equality resolves the hash collision");
}

#[test]
fn canonical_codegen_units_preserve_named_and_anonymous_bytes_on_both_architectures() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn add(left: i32, right: i32) -> i32 { left + right }\n\
             fn Box() -> type {\n\
                 struct {\n\
                     value: i32,\n\
                     fn make(value: i32) -> Self { Self { value: value } }\n\
                     fn get(borrow self) -> i32 { self.value }\n\
                     drop fn(self) {}\n\
                 }\n\
             }\n\
             fn main() -> i32 {\n\
                 let message = \"owned\";\n\
                 @dbg(message);\n\
                 let B = Box();\n\
                 let boxed = B.make(add(20, 22));\n\
                 boxed.get()\n\
             }",
    )
    .unwrap();
    for target in [Target::X86_64Linux, Target::Aarch64Linux] {
        let options = CompileOptions {
            target,
            ..CompileOptions::default()
        };
        let mut session = CompilerSession::new();
        session.update(&source).into_result().unwrap();
        let semantic = session.rooted_cfg(&options).unwrap();
        let units = session
            .codegen_units(
                &semantic,
                &options,
                rue_codegen::BackendArtifactRequest::default(),
            )
            .unwrap();
        assert!(!units.is_empty());
        assert!(units.iter().all(|unit| {
            unit.unit
                .sections
                .iter()
                .any(|section| section.kind == crate::codegen_query::SectionKind::Text)
        }));
    }
}

#[test]
fn unchanged_consumer_observes_function_produced_anonymous_fact_changes() {
    let first = SourceSnapshot::single(
            "main.rue",
            "const N: i32 = 1; fn Make() -> type { struct { values: [i32; N] } } fn size(comptime T: type) -> i32 { @size_of(T) } fn main() -> i32 { size(Make()) }",
        )
        .unwrap();
    let second = SourceSnapshot::single(
            "main.rue",
            "const N: i32 = 2; fn Make() -> type { struct { values: [i32; N] } } fn size(comptime T: type) -> i32 { @size_of(T) } fn main() -> i32 { size(Make()) }",
        )
        .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&first).into_result().unwrap();
    let cold = session.rooted_cfg(&options).unwrap();
    let main = body_query_key(&mut session, &options, "main");
    let make_definition = body_query_key(&mut session, &options, "Make");
    let make = crate::body_query::BodyQueryKey::new(
        crate::FunctionInstanceKey::Specialization {
            base: Node::new(make_definition.instance.clone()),
            arguments: crate::CanonicalArguments::default(),
        },
        main.configuration.clone(),
    );
    let size = cold
        .functions()
        .iter()
        .find(|function| specialization_arguments(function, "size").is_some())
        .unwrap();
    let size =
        crate::body_query::BodyQueryKey::new(size.function.clone(), main.configuration.clone());
    let first_make_stamps = retained_body_query_stamps(&session, &make);
    let first_size_stamps = retained_body_query_stamps(&session, &size);
    let make_dependencies = retained_body_dependency_nodes(&session, &make);
    assert!(
        make_dependencies
            .iter()
            .any(|dependency| dependency.contains("const:") && dependency.contains(":N:")),
        "{make_dependencies:?}"
    );
    let main_transaction = retained_body_transaction(&session, &main).2;
    let main_dependencies = retained_body_dependency_nodes(&session, &main);
    assert!(
        main_dependencies.iter().any(|dependency| {
            dependency.contains("body-produced-anonymous") && dependency.contains("Make")
        }),
        "transaction={main_transaction:?}; dependencies={main_dependencies:?}"
    );

    session.update(&second).into_result().unwrap();
    let warm = session.rooted_cfg(&options).unwrap();
    let second_make_stamps = retained_body_query_stamps(&session, &make);
    let second_size_stamps = retained_body_query_stamps(&session, &size);
    assert_ne!(first_make_stamps.1, second_make_stamps.1);
    assert_ne!(first_size_stamps.0, second_size_stamps.0);

    let mut fresh = CompilerSession::new();
    fresh.update(&second).into_result().unwrap();
    let expected = fresh.rooted_cfg(&options).unwrap();
    assert_rooted_cfg_parity(&session, &warm, &expected);
}

#[test]
fn deferred_value_type_constructor_positions_publish_a_complete_body_closure() {
    let source = SourceSnapshot::single(
        "main.rue",
        r#"
                fn Witness(comptime T: type, comptime value: T) -> type {
                    struct { payload: T }
                }

                fn Wrap(comptime T: type) -> type {
                    struct { inner: T }
                }

                fn read(w: Witness(i32, 7)) -> i32 { w.payload }

                fn main() -> i32 {
                    let W = Witness(i32, 7);
                    let Wrapped = Wrap(Witness(i32, 7));
                    let wrapped = Wrapped { inner: W { payload: 42 } };
                    read(wrapped.inner)
                }
            "#,
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
}

#[test]
fn anonymous_specialization_dependency_priority_prevents_lexical_starvation() {
    let source = SourceSnapshot::single(
        "main.rue",
        r#"
                fn ABox(comptime T: type) -> type { struct { item: T } }
                fn ZItem() -> type { struct { value: i32 } }
                fn main() -> i32 {
                    let Item = ZItem();
                    let Box = ABox(Item);
                    let boxed = Box { item: Item { value: 42 } };
                    boxed.item.value
                }
            "#,
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let options = CompileOptions::default();
    session.rooted_cfg(&options).unwrap();
    let main = body_query_key(&mut session, &options, "main");
    let transaction = retained_body_transaction(&session, &main).2;
    let mut producers = BTreeSet::new();
    for reference in transaction.references().0.iter() {
        match reference {
            crate::body_query::BodyReference::Callable(function) => {
                if let Some(definition) = stable_function_definition_root(function) {
                    producers.insert(definition.name().to_owned());
                }
            }
            crate::body_query::BodyReference::Type(ty)
            | crate::body_query::BodyReference::DropGlue(ty) => {
                let owner = crate::FunctionInstanceKey::DropGlue(Node::new(ty.clone()));
                producers.extend(
                    crate::revisioned_query_database::collect_instance_anonymous_nominals(&owner)
                        .iter()
                        .filter_map(|identity| {
                            stable_producer_definition_root(&identity.producer)
                                .map(|definition| definition.name().to_owned())
                        }),
                );
            }
            crate::body_query::BodyReference::Definition(definition) => {
                producers.insert(definition.name().to_owned());
            }
        }
    }
    assert!(producers.contains("ABox"));
    assert!(producers.contains("ZItem"));
}

#[test]
fn negative_body_lookup_recomputes_when_a_declaration_is_added() {
    let missing = SourceSnapshot::single("main.rue", "fn main() -> i32 { helper() }").unwrap();
    let resolved = SourceSnapshot::single(
        "main.rue",
        "fn main() -> i32 { helper() } fn helper() -> i32 { 42 }",
    )
    .unwrap();
    let options = CompileOptions::default();
    let mut warm = CompilerSession::new();
    warm.update(&missing).into_result().unwrap();
    assert!(warm.rooted_cfg(&options).is_err());
    let main = crate::body_query::BodyQueryKey::new(
        crate::FunctionInstanceKey::Definition(crate::StableDefinitionKey::from_stable_parts(
            crate::ModuleId::from_logical_path("main.rue").unwrap(),
            crate::StableDefinitionNamespace::Value,
            crate::StableDefinitionKind::Function,
            "main",
            None,
        )),
        crate::semantic_query_nucleus::SemanticQueryConfiguration {
            target: options.target,
            preview_features: StablePreviewFeatures::new(&options.preview_features),
        },
    );
    let dependencies = retained_body_dependency_nodes(&warm, &main);
    assert!(
        dependencies
            .iter()
            .any(|node| node.contains("lookup-name") && node.contains("helper")),
        "{dependencies:?}"
    );
    assert!(
        dependencies
            .iter()
            .all(|node| !node.contains("module-declaration-set")),
        "{dependencies:?}"
    );

    warm.update(&resolved).into_result().unwrap();
    let warm_output = warm.rooted_cfg(&options).unwrap();
    let mut fresh = CompilerSession::new();
    fresh.update(&resolved).into_result().unwrap();
    let fresh_output = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        format!("{:?}", warm_output.functions()),
        format!("{:?}", fresh_output.functions())
    );
    assert_eq!(warm_output.functions().len(), 2);
}

#[test]
fn qualified_negative_body_lookup_recomputes_when_imported_member_is_added() {
    let main = r#"const lib = @import("lib.rue"); fn main() -> i32 { lib.helper() }"#;
    let missing = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", main),
            (2, "/p/lib.rue", "lib.rue", "pub const value: i32 = 1;"),
        ],
        1,
    );
    let resolved = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", main),
            (2, "/p/lib.rue", "lib.rue", "pub fn helper() -> i32 { 42 }"),
        ],
        1,
    );
    let options = CompileOptions::default();
    let mut warm = CompilerSession::new();
    publish_with_test_imports(&mut warm, &missing);
    assert!(warm.rooted_cfg(&options).is_err());

    publish_with_test_imports(&mut warm, &resolved);
    let warm_output = warm.rooted_cfg(&options).unwrap();
    let mut fresh = CompilerSession::new();
    publish_with_test_imports(&mut fresh, &resolved);
    let fresh_output = fresh.rooted_cfg(&options).unwrap();
    assert_eq!(
        format!("{:?}", warm_output.functions()),
        format!("{:?}", fresh_output.functions())
    );
    assert_eq!(warm_output.functions().len(), 2);
}

#[test]
fn body_query_values_survive_relocation_and_input_order() {
    let program = "fn helper() -> i32 { 41 } fn main() -> i32 { helper() + 1 }";
    let first = snapshot(&[(1, "/old/main.rue", "main.rue", program)], 1);
    let relocated = snapshot(&[(91, "/new/main.rue", "main.rue", program)], 91);
    let options = CompileOptions::default();
    let build = |source: &SourceSnapshot| {
        let mut session = CompilerSession::new();
        session.update(source).into_result().unwrap();
        session.rooted_cfg(&options).unwrap();
        let key = body_query_key(&mut session, &options, "main");
        let transaction = retained_body_transaction(&session, &key).2;
        (key, transaction)
    };
    let (first_key, first_transaction) = build(&first);
    let (relocated_key, relocated_transaction) = build(&relocated);
    assert_eq!(first_key, relocated_key);
    assert!(crate::body_query::transaction_equal(
        &first_transaction,
        &relocated_transaction,
    ));
}

#[test]
fn body_closure_bundle_reuses_the_transaction_canonical_body_arc() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 40 } fn main() -> i32 { helper() + 2 }",
    )
    .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();

    let key = body_query_key(&mut session, &options, "main");
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let cancellation = rue_query::CancellationToken::new();
    let transaction = session
        .queries
        .revisioned
        .body_transaction(revision, key.clone(), cancellation.clone())
        .unwrap();
    let closure = session
        .queries
        .revisioned
        .body_closure(
            revision,
            crate::body_query::BodyClosureQueryKey {
                modules: Arc::from([crate::ModuleId::from_logical_path("main.rue").unwrap()]),
                roots: Arc::from([key.instance.clone()]),
                configuration: key.configuration.clone(),
            },
            cancellation,
        )
        .unwrap();
    let rue_query::QueryOutcome::Success(output) = closure.terminal.outcome() else {
        panic!("body closure must publish a value");
    };
    let retained = output
        .bodies
        .iter()
        .find(|body| body.key == key)
        .expect("body closure retains its root transaction");
    let rue_query::QueryOutcome::Success(retained) = retained.bundle.outcome() else {
        panic!("body-analysis bundle must publish a value")
    };
    let rue_query::QueryOutcome::Success(crate::body_query::BodyTransaction::Success {
        body: transaction_body,
        ..
    }) = transaction.outcome()
    else {
        panic!("body transaction must publish a canonical body")
    };
    let crate::body_query::BodyTransaction::Success {
        body: retained_body,
        ..
    } = &retained.transaction
    else {
        panic!("body closure must retain the successful transaction value")
    };
    assert!(Arc::ptr_eq(transaction_body, retained_body));
}

#[test]
fn recursive_body_query_publishes_a_terminal_without_a_query_cycle() {
    let source = SourceSnapshot::single(
            "main.rue",
            "fn recurse(n: i32) -> i32 { if n == 0 { 0 } else { recurse(n - 1) } } fn main() -> i32 { recurse(4) }",
        )
        .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let key = body_query_key(&mut session, &options, "recurse");
    let transaction = retained_body_transaction(&session, &key).2;
    assert!(matches!(
        transaction,
        crate::body_query::BodyTransaction::Success { .. }
    ));
    assert!(
        transaction
            .references()
            .0
            .iter()
            .any(|reference| match reference {
                crate::body_query::BodyReference::Callable(instance) => instance == &key.instance,
                crate::body_query::BodyReference::Definition(definition) => {
                    matches!(
                        &key.instance,
                        crate::FunctionInstanceKey::Definition(owner) if owner == definition
                    )
                }
                crate::body_query::BodyReference::Type(_)
                | crate::body_query::BodyReference::DropGlue(_) => false,
            })
    );
}

#[test]
fn reachable_comptime_specialization_is_composed_from_its_body_terminal() {
    let source = SourceSnapshot::single(
            "main.rue",
            "fn make(comptime N: i32) -> [i32; N] { [7; N] } fn main() -> i32 { let a: [i32; 3] = make(1 + 2); a[0] + a[1] + a[2] }",
        )
        .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let output = session.rooted_cfg(&options).unwrap();

    assert!(
        output.functions().iter().any(|function| matches!(
            function.function,
            crate::FunctionInstanceKey::Specialization { .. }
        )),
        "the reachable specialization must be composed into canonical output"
    );
}

#[test]
fn target_and_preview_configuration_select_distinct_body_terminals() {
    let source = SourceSnapshot::single("main.rue", "fn main() -> i32 { 42 }").unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let default_options = CompileOptions::default();
    session.rooted_cfg(&default_options).unwrap();
    let default_key = body_query_key(&mut session, &default_options, "main");
    let default = retained_body_transaction(&session, &default_key);

    let configured_options = CompileOptions {
        target: if default_options.target == crate::Target::X86_64Linux {
            crate::Target::Aarch64Linux
        } else {
            crate::Target::X86_64Linux
        },
        preview_features: PreviewFeatures::from([PreviewFeature::TestInfra]),
        ..CompileOptions::default()
    };
    session.rooted_cfg(&configured_options).unwrap();
    let configured_key = body_query_key(&mut session, &configured_options, "main");
    let configured = retained_body_transaction(&session, &configured_key);

    assert_ne!(default_key, configured_key);
    assert!(matches!(
        default.2,
        crate::body_query::BodyTransaction::Success { .. }
    ));
    assert!(matches!(
        configured.2,
        crate::body_query::BodyTransaction::Success { .. }
    ));
}

#[test]
fn ordinary_body_transaction_runs_from_exact_input_and_provider_facts() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 40 } fn main() -> i32 { helper() + 2 }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let options = CompileOptions::default();
    session.rooted_cfg(&options).unwrap();

    let key = body_query_key(&mut session, &options, "main");
    let transaction = retained_body_transaction(&session, &key).2;
    let crate::body_query::BodyTransaction::Success {
        body, references, ..
    } = transaction
    else {
        panic!("provider-backed ordinary body must publish success");
    };
    assert!(matches!(
        body.as_ref(),
        crate::body_query::CanonicalBody::Ordinary { owner, .. }
            if owner.name() == "main"
    ));
    assert!(references.0.iter().any(|reference| matches!(
        reference,
        crate::body_query::BodyReference::Callable(
            crate::FunctionInstanceKey::Definition(definition)
        ) if definition.name() == "helper"
    )));
    let dependencies = retained_body_dependency_nodes(&session, &key);
    assert!(
        dependencies
            .iter()
            .any(|dependency| dependency.contains("compiler.declaration-body-plan-artifacts")),
        "{dependencies:?}"
    );
    assert!(
        dependencies
            .iter()
            .any(|dependency| dependency.contains("compiler.body-source-basis")),
        "{dependencies:?}"
    );
    assert!(
        dependencies
            .iter()
            .all(|dependency| !dependency.contains("compiler.body-input")),
        "{dependencies:?}"
    );
}

#[test]
fn failed_body_transaction_retains_every_positive_provider_reference() {
    let source = SourceSnapshot::single(
        "main.rue",
        "struct S { fn value(self) -> i32 { 1 } }\n\
             const C: i32 = 2;\n\
             fn helper() -> i32 { 3 }\n\
             fn main() -> i32 {\n\
                 let s = S {};\n\
                 let resolved = helper() + s.value() + C;\n\
                 resolved + missing\n\
             }",
    )
    .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    assert!(session.rooted_cfg(&options).is_err());
    let key = crate::body_query::BodyQueryKey::new(
        crate::FunctionInstanceKey::Definition(crate::StableDefinitionKey::from_stable_parts(
            crate::ModuleId::from_logical_path("main.rue").unwrap(),
            crate::StableDefinitionNamespace::Value,
            crate::StableDefinitionKind::Function,
            Arc::from("main"),
            None,
        )),
        crate::semantic_query_nucleus::SemanticQueryConfiguration {
            target: options.target,
            preview_features: StablePreviewFeatures::new(&options.preview_features),
        },
    );
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("failed semantic request retains its revision");
    let terminal = session
        .queries
        .revisioned
        .body_transaction(revision, key, rue_query::CancellationToken::new())
        .expect("deterministic body error publishes a typed terminal");
    let rue_query::QueryOutcome::Success(
        crate::body_query::BodyTransaction::DeterministicFailure { references, .. },
    ) = terminal.outcome()
    else {
        panic!(
            "expected deterministic body failure: {:?}",
            terminal.outcome()
        );
    };
    assert!(references.0.iter().any(|reference| matches!(
        reference,
        crate::body_query::BodyReference::Callable(
            crate::FunctionInstanceKey::Definition(definition)
        ) if definition.name() == "helper"
    )));
    assert!(references.0.iter().any(|reference| matches!(
        reference,
        crate::body_query::BodyReference::Callable(
            crate::FunctionInstanceKey::Definition(definition)
        ) if definition.name() == "value"
    )));
    assert!(references.0.iter().any(|reference| matches!(
        reference,
        crate::body_query::BodyReference::Definition(definition)
            if definition.name() == "C"
    )));
    assert!(references.0.iter().any(|reference| matches!(
        reference,
        crate::body_query::BodyReference::Type(crate::TypeInstanceKey::Nominal(
            crate::NominalInstanceKey::Named(definition)
        )) if definition.name() == "S"
    )));
}

#[test]
fn body_callable_dependencies_stop_at_exact_semantic_signature_candidates() {
    let source = SourceSnapshot::single(
        "main.rue",
        "extern \"C\" { fn foreign() -> i32; }\n\
             fn helper(value: i32) -> i32 { value + 1 }\n\
             fn unrelated() -> i32 { 7 }\n\
             fn main() -> i32 { helper(1) + checked { foreign() } }",
    )
    .unwrap();
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::CFfi]),
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let main = body_query_key(&mut session, &options, "main");
    let main_transaction = retained_body_transaction(&session, &main).2;
    let dependencies = retained_body_dependency_nodes(&session, &main);

    for name in ["helper", "foreign"] {
        assert!(
            dependencies
                .iter()
                .any(|node| { node.contains("compiler.lookup-name") && node.contains(name) }),
            "body transaction must observe the exact provider lookup for {name}: \
                 transaction={main_transaction:?}; dependencies={dependencies:?}"
        );
    }
    assert!(
        dependencies
            .iter()
            .all(|node| !node.contains("compiler.declaration-signature-projection")),
        "body analysis must not regain the deleted peer signature family: \
             transaction={main_transaction:?}; dependencies={dependencies:?}"
    );
    assert!(
        dependencies.iter().any(|node| {
            node.contains("compiler.semantic-nucleus")
                && node.contains("signature:")
                && node.contains(":Function:")
                && node.contains("helper")
        }),
        "{dependencies:?}"
    );
    for (category, name) in [("ExternFunction", "helper"), ("Function", "foreign")] {
        assert!(
            dependencies.iter().all(|node| {
                !(node.contains("compiler.semantic-nucleus")
                    && node.contains("signature:")
                    && node.contains(&format!(":{category}:"))
                    && node.contains(name))
            }),
            "the unselected opposite-category signature must stay behind the lookup for \
                 {name}: dependencies={dependencies:?}"
        );
    }
    assert!(
        dependencies.iter().any(|node| {
            node.contains("compiler.semantic-nucleus")
                && node.contains("signature:")
                && node.contains(":ExternFunction:")
                && node.contains("foreign")
        }),
        "{dependencies:?}"
    );
    assert!(
        dependencies.iter().all(|node| !node.contains("unrelated")),
        "an unrelated declaration must not become a body dependency: {dependencies:?}"
    );
    assert!(
        dependencies
            .iter()
            .all(|node| !node.contains("compiler.declaration-occurrence-index")),
        "the module-wide occurrence index must stay behind the stable classifier: \
             {dependencies:?}"
    );

    let ambiguous = SourceSnapshot::single(
        "main.rue",
        "extern \"C\" { fn foreign() -> i32; fn helper(value: i32) -> i32; }\n\
             fn helper(value: i32) -> i32 { value + 1 }\n\
             fn unrelated() -> i32 { 7 }\n\
             fn main() -> i32 { helper(1) + checked { foreign() } }",
    )
    .unwrap();
    session.update(&ambiguous).into_result().unwrap();
    assert!(session.rooted_cfg(&options).is_err());
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("failed semantic attempt publishes its revision");
    let result = session.queries.revisioned.body_transaction(
        revision,
        main.clone(),
        rue_query::CancellationToken::new(),
    );
    let terminal = result.expect("ambiguous callable publishes a typed body failure");
    assert!(matches!(
        terminal.outcome(),
        rue_query::QueryOutcome::Success(
            crate::body_query::BodyTransaction::DeterministicFailure { .. }
        )
    ));

    let mut fresh = CompilerSession::new();
    fresh.update(&ambiguous).into_result().unwrap();
    assert!(fresh.rooted_cfg(&options).is_err());
    let fresh_revision = fresh
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("fresh failed semantic attempt publishes its revision");
    let fresh_result = fresh.queries.revisioned.body_transaction(
        fresh_revision,
        main,
        rue_query::CancellationToken::new(),
    );
    let terminal = fresh_result.expect("fresh ambiguity publishes a typed body failure");
    assert!(matches!(
        terminal.outcome(),
        rue_query::QueryOutcome::Success(
            crate::body_query::BodyTransaction::DeterministicFailure { .. }
        )
    ));
}

#[test]
fn body_candidate_classifier_invalidates_same_category_duplicates_warm_and_fresh() {
    let valid = SourceSnapshot::single(
        "main.rue",
        "fn helper(value: i32) -> i32 { value + 1 }\n\
             fn main() -> i32 { helper(1) }",
    )
    .unwrap();
    let duplicate = SourceSnapshot::single(
        "main.rue",
        "fn helper(value: i32) -> i32 { value + 1 }\n\
             fn helper(value: i32) -> i32 { value + 2 }\n\
             fn main() -> i32 { helper(1) }",
    )
    .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&valid).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let main = body_query_key(&mut session, &options, "main");
    let dependencies = retained_body_dependency_nodes(&session, &main);
    assert!(
        dependencies
            .iter()
            .any(|node| { node.contains("compiler.lookup-name") && node.contains("helper") }),
        "{dependencies:?}"
    );

    session.update(&duplicate).into_result().unwrap();
    assert!(session.rooted_cfg(&options).is_err());
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("failed semantic attempt publishes its revision");
    let result = session.queries.revisioned.body_transaction(
        revision,
        main.clone(),
        rue_query::CancellationToken::new(),
    );
    let terminal = result.expect("warm duplicate publishes a typed body failure");
    assert!(matches!(
        terminal.outcome(),
        rue_query::QueryOutcome::Success(
            crate::body_query::BodyTransaction::DeterministicFailure { .. }
        )
    ));

    let mut fresh = CompilerSession::new();
    fresh.update(&duplicate).into_result().unwrap();
    assert!(fresh.rooted_cfg(&options).is_err());
    let fresh_revision = fresh
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("fresh failed semantic attempt publishes its revision");
    let fresh_result = fresh.queries.revisioned.body_transaction(
        fresh_revision,
        main,
        rue_query::CancellationToken::new(),
    );
    let terminal = fresh_result.expect("fresh duplicate publishes a typed body failure");
    assert!(matches!(
        terminal.outcome(),
        rue_query::QueryOutcome::Success(
            crate::body_query::BodyTransaction::DeterministicFailure { .. }
        )
    ));
}

#[test]
fn non_exhaustive_directive_invalidates_external_match_body() {
    let root = r#"const colors = @import("colors.rue");
fn main() -> i32 {
    match colors.pick() {
        colors.Color.Red => 1,
        colors.Color.Green => 2,
    }
}"#;
    let closed = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", root),
            (
                2,
                "/p/colors.rue",
                "colors.rue",
                "pub enum Color { Red, Green }\n\
                     pub fn pick() -> Color { Color.Green }",
            ),
        ],
        1,
    );
    let open = snapshot(
        &[
            (1, "/p/main.rue", "main.rue", root),
            (
                2,
                "/p/colors.rue",
                "colors.rue",
                "@non_exhaustive pub enum Color { Red, Green }\n\
                     pub fn pick() -> Color { Color.Green }",
            ),
        ],
        1,
    );
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::NonExhaustiveEnums]),
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &closed);
    session
        .rooted_cfg(&options)
        .expect("a closed imported enum remains exhaustive");
    let key = body_query_key(&mut session, &options, "main");
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("the closed match publishes a semantic revision");
    let first = session
        .queries
        .revisioned
        .body_transaction(revision, key.clone(), rue_query::CancellationToken::new())
        .expect("the closed match publishes a body terminal");
    assert!(matches!(
        first.outcome(),
        rue_query::QueryOutcome::Success(crate::body_query::BodyTransaction::Success { .. })
    ));

    publish_with_test_imports(&mut session, &open);
    let errors = session
        .rooted_cfg(&options)
        .expect_err("an external match must require a wildcard after the directive is added");
    assert!(
        errors
            .iter()
            .any(|error| matches!(error.kind, ErrorKind::NonExhaustiveMatch)),
        "unexpected diagnostics: {errors:?}"
    );
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .expect("the failed match publishes a semantic revision");
    let second = session
        .queries
        .revisioned
        .body_transaction(revision, key, rue_query::CancellationToken::new())
        .expect("the non-exhaustive match publishes a deterministic body failure");
    assert_ne!(
        second.stamp(),
        first.stamp(),
        "changing @non_exhaustive must invalidate the external match body terminal"
    );
    assert!(matches!(
        second.outcome(),
        rue_query::QueryOutcome::Success(
            crate::body_query::BodyTransaction::DeterministicFailure { .. }
        )
    ));
}

#[test]
fn unreachable_body_is_not_requested_by_production_reachability() {
    let source =
        SourceSnapshot::single("main.rue", "fn dead() -> i32 { 1 } fn main() -> i32 { 42 }")
            .unwrap();
    let options = CompileOptions::default();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    session.rooted_cfg(&options).unwrap();
    let dead = body_query_key(&mut session, &options, "dead");
    assert!(
        !session.queries.revisioned.has_retained_body_key(&dead),
        "an unreachable body must not have a retained transaction"
    );
}

fn test_declaration_options(root_selection: crate::RootSelection) -> CompileOptions {
    CompileOptions {
        root_selection,
        ..CompileOptions::default()
    }
}

/// The source names of the test declarations in a rooted CFG closure.
fn test_units(output: &crate::session::RootedCfgOutput) -> Vec<&str> {
    output
        .functions()
        .iter()
        .filter(|unit| {
            matches!(
                &unit.function,
                crate::FunctionInstanceKey::Definition(key)
                    if key.kind() == crate::StableDefinitionKind::Test
            )
        })
        .map(|unit| unit.source_name())
        .collect()
}

/// The invisibility invariant of ADR-0083 §1: an executable request never
/// analyzes a test body, and a test request does.
#[test]
fn test_bodies_are_analyzed_only_under_the_tests_root_selection() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn main() -> i32 { 0 }\n\
         test \"has a type error\" { let x: i32 = true; }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    // Executable: the test body is not a root, so its error is never reached.
    session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("a test body's type error must not reject the executable program");

    // Tests: the same body is a root, and the same error rejects the request.
    let errors = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Tests))
        .expect_err("a test request roots the test body");
    assert!(
        errors
            .iter()
            .any(|error| matches!(error.kind, ErrorKind::TypeMismatch { .. })),
        "unexpected diagnostics: {errors:?}"
    );
}

/// A test request has no entry point: it must not demand `main` (ADR-0083 §1).
#[test]
fn tests_root_selection_does_not_require_a_main_function() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 7 }\n\
         test \"uses the helper\" { let x = helper(); }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let errors = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect_err("an executable request still requires `main`");
    assert!(
        errors
            .iter()
            .any(|error| matches!(error.kind, ErrorKind::NoMainFunction)),
        "unexpected diagnostics: {errors:?}"
    );

    let output = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Tests))
        .expect("a test request roots tests and needs no entry point");
    assert_eq!(test_units(&output), vec!["uses the helper"]);
}

/// An executable request's CFG closure contains no test unit, and a test
/// request's does (ADR-0083 §1).
#[test]
fn executable_cfg_closure_excludes_test_units() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 7 }\n\
         test \"exercises the helper\" { let x = helper(); }\n\
         fn main() -> i32 { 0 }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let executable = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("the executable program compiles");
    assert!(
        test_units(&executable).is_empty(),
        "an executable closure must contain no test unit: {:?}",
        executable.functions()
    );
    // `helper` is called only from the test, so an executable request does not
    // reach it either.
    assert!(
        !executable
            .functions()
            .iter()
            .any(|unit| unit.source_name() == "helper"),
        "a test-only helper is unreachable from `main`"
    );

    let tests = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Tests))
        .expect("the test closure compiles");
    assert_eq!(test_units(&tests), vec!["exercises the helper"]);
    assert!(
        tests
            .functions()
            .iter()
            .any(|unit| unit.source_name() == "helper"),
        "a test closure reaches what its bodies call"
    );

    // The test's linker symbol is the ADR-0083 module-plus-name-digest scheme;
    // it never embeds the raw name, which may contain spaces.
    let symbol = tests
        .functions()
        .iter()
        .find(|unit| unit.source_name() == "exercises the helper")
        .map(|unit| crate::local_semantic_materialization::rooted_callable_symbol(&unit.function))
        .expect("the test unit has a callable symbol");
    assert!(
        symbol.starts_with("__rue_test_main_2erue__"),
        "unexpected test symbol: {symbol}"
    );
    assert!(!symbol.contains(' '), "unexpected test symbol: {symbol}");
    assert!(
        symbol.rsplit("__").next().is_some_and(
            |digest| digest.len() == 32 && digest.bytes().all(|byte| byte.is_ascii_hexdigit())
        ),
        "unexpected test symbol: {symbol}"
    );
}

/// Two modules' tests share one inventory, ordered by the whole stable ID.
///
/// The ordering is what binds a listing to the image's selectors, so this pins
/// both the ID spelling and that an ordinal is its index (ADR-0083 §2, §3).
#[test]
fn test_inventory_orders_every_module_by_stable_id() {
    let source = snapshot(
        &[
            (
                1,
                "/p/main.rue",
                "main.rue",
                "fn main() -> i32 { let h = @import(\"helper.rue\"); 0 }\n\
                 test \"zulu\" { }\n\
                 test \"alpha\" { }\n",
            ),
            (
                2,
                "/p/helper.rue",
                "helper.rue",
                "pub fn used() -> i32 { 3 }\n\
                 test \"beta\" { let x = used(); }\n",
            ),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);

    let listing = crate::unstable::test_inventory(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the test closure analyzes");
    assert!(
        listing.failure_diagnostics.is_empty(),
        "a closure that analyzes has nothing to report: {:?}",
        listing.failure_diagnostics
    );
    let inventory = listing.inventory;

    let ids = inventory
        .entries
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        ids,
        vec!["helper.rue::beta", "main.rue::alpha", "main.rue::zulu"],
        "the inventory is byte order over the whole `<module>::<name>` ID"
    );
    for (index, entry) in inventory.entries.iter().enumerate() {
        assert_eq!(entry.ordinal as usize, index, "{entry:?}");
        assert_eq!(entry.id, format!("{}::{}", entry.module, entry.name));
        assert!(entry.line > 0 && entry.column > 0, "{entry:?}");
        assert!(entry.file.ends_with(&entry.module), "{entry:?}");
    }
    let alpha = &inventory.entries[1];
    assert_eq!(alpha.module, "main.rue");
    assert_eq!(alpha.name, "alpha");
    // `test "alpha"` is the third line of `main.rue`, at its first column.
    assert_eq!((alpha.line, alpha.column), (3, 1));
}

/// Metadata-only source revisions must refresh the canonical inventory even
/// when test identities and executable bodies stay the same.
#[test]
fn test_inventory_refreshes_known_bug_metadata_in_a_retained_session() {
    let mut session = CompilerSession::new();
    let options = test_declaration_options(crate::RootSelection::Tests);
    for (directive, expected) in [
        ("", None),
        ("@known_bug(\"RUE-1\")", Some(("RUE-1", None))),
        ("@known_bug(\"RUE-2\")", Some(("RUE-2", None))),
        (
            "@known_bug_on(\"aarch64-macos\", \"RUE-2\")",
            Some(("RUE-2", Some("aarch64-macos"))),
        ),
        (
            "@known_bug_on(\"x86-64-linux\", \"RUE-2\")",
            Some(("RUE-2", Some("x86-64-linux"))),
        ),
        ("", None),
    ] {
        let source =
            SourceSnapshot::single("main.rue", format!("{directive}\ntest \"stable\" {{ }}"))
                .unwrap();
        session.update(&source).into_result().unwrap();
        let listing = crate::unstable::test_inventory(&mut session, &options).unwrap();
        assert!(listing.failure_diagnostics.is_empty());
        let entries = listing.inventory.entries;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].id, "main.rue::stable");
        assert_eq!(entries[0].ordinal, 0);
        let actual = entries[0]
            .expected_failures
            .iter()
            .map(|marker| (marker.issue.as_str(), marker.platform.as_deref()))
            .collect::<Vec<_>>();
        assert_eq!(
            actual,
            expected.into_iter().collect::<Vec<_>>(),
            "{directive}"
        );
    }
}

/// A listing analyzes the closure and stops (ADR-0083 §2): no codegen, no
/// object projection.
#[test]
fn test_inventory_performs_no_codegen() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 7 }\ntest \"lists\" { let x = helper(); }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let options = test_declaration_options(crate::RootSelection::Tests);
    let inventory = crate::unstable::test_inventory(&mut session, &options)
        .expect("the closure analyzes")
        .inventory;
    assert_eq!(inventory.entries.len(), 1);
    assert_eq!(inventory.entries[0].id, "main.rue::lists");
    assert!(
        session.codegen_executions().is_empty(),
        "a listing must not reach codegen: {:?}",
        session.codegen_executions()
    );
    assert_eq!(session.codegen_collections(), 0);
    assert!(session.object_projection_executions().is_empty());
    assert_eq!(session.object_projection_collections(), 0);
}

/// The facade refuses a request whose roots are not tests: answering an
/// executable request with an empty inventory would report "no tests" for a
/// program full of them.
#[test]
fn test_requests_require_the_tests_root_selection() {
    let source =
        SourceSnapshot::single("main.rue", "fn main() -> i32 { 0 }\ntest \"present\" { }").unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let options = test_declaration_options(crate::RootSelection::Executable);
    let listing = crate::unstable::test_inventory(&mut session, &options)
        .err()
        .expect("a listing refuses an executable root selection");
    let image = crate::unstable::test_image_in_compile_scope(&mut session, &options)
        .map(|_| ())
        .err()
        .expect("an image refuses an executable root selection");
    for errors in [listing, image] {
        assert!(
            errors
                .iter()
                .any(|error| matches!(error.kind, ErrorKind::InvalidCompilerInput(_))),
            "unexpected diagnostics: {errors:?}"
        );
    }
}

/// The dispatcher joins a test request's CFG closure under the unmangled
/// `main`, and an executable request's closure is unchanged (ADR-0083 §3).
#[test]
fn the_test_dispatcher_is_the_test_image_entry_point() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn main() -> i32 { 0 }\ntest \"dispatched\" { }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let executable = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("the executable program compiles");
    assert!(
        !executable
            .functions()
            .iter()
            .any(|unit| unit.function == crate::FunctionInstanceKey::TestDispatcher),
        "an executable request synthesizes no dispatcher"
    );
    let executable_symbols = defined_symbols(&executable);
    assert!(executable_symbols.iter().any(|symbol| symbol == "main"));

    let tests = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Tests))
        .expect("the test image compiles");
    let dispatchers = tests
        .functions()
        .iter()
        .filter(|unit| unit.function == crate::FunctionInstanceKey::TestDispatcher)
        .collect::<Vec<_>>();
    assert_eq!(
        dispatchers.len(),
        1,
        "exactly one dispatcher per test image"
    );
    assert_eq!(
        dispatchers[0].record.codegen.defined_symbol.as_ref(),
        "main",
        "the loader looks the entry point up by that exact spelling"
    );

    // The executable graph is identical to what it was before a test request
    // ran: the two root sets are disjoint (ADR-0083 §1).
    let executable_again = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("the executable program still compiles");
    assert_eq!(defined_symbols(&executable_again), executable_symbols);
}

/// Alternating test and executable root selections must preserve the shared
/// closure cone.  In particular, a retained body-reachability terminal may be
/// reused while the second root set is validated, but it must still be owned by
/// the publication task before that task promotes the closure's exact cone.
#[test]
fn alternating_test_and_executable_roots_retain_shared_closure_cone() {
    let source = snapshot(
        &[
            (
                1,
                "/p/main.rue",
                "main.rue",
                "const helper = @import(\"helper.rue\");\n\
                 fn main() -> i32 { helper.value() }\n\
                 test \"helper stays positive\" { @assert(helper.value() > 0); }\n",
            ),
            (
                2,
                "/p/helper.rue",
                "helper.rue",
                "pub fn value() -> i32 { 42 }\n",
            ),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);

    let executable = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("the executable root compiles");
    let tests = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the test root compiles after the executable root");
    let executable_again = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("the executable root remains valid after the test root");
    let tests_again = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the test root remains valid on its second request");

    assert_rooted_cfg_parity(&session, &executable, &executable_again);
    assert_eq!(tests.output.elf, tests_again.output.elf);
    assert_eq!(tests.inventory.entries, tests_again.inventory.entries);
}

/// The dispatcher is a root of a test request, so whole-program reachability
/// keeps it (RUE-1995).
///
/// General inlining runs only at -O2/-O3, and it publishes only what the
/// request's roots reach. Nothing calls the dispatcher — it is the entry point
/// the loader calls — so a root set holding only the test declarations left it
/// unreachable and dropped the test image's `main`.
///
/// The bodies are deliberately call-free. A test body that calls anything the
/// batch cannot resolve makes dependency discovery incomplete, and an
/// incomplete graph removes nothing at all, so a call-heavy image hid this.
#[test]
fn the_test_dispatcher_survives_general_inlining() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn main() -> i32 { 0 }\ntest \"empty\" { }\ntest \"trivial\" { let _x = 1; }",
    )
    .unwrap();
    let mut session = CompilerSession::new();

    for opt_level in [OptLevel::O0, OptLevel::O1, OptLevel::O2, OptLevel::O3] {
        session.update(&source).into_result().unwrap();
        let tests = session
            .rooted_cfg(&CompileOptions {
                opt_level,
                ..test_declaration_options(crate::RootSelection::Tests)
            })
            .unwrap_or_else(|errors| {
                panic!("the test image compiles at {opt_level:?}: {errors:?}")
            });
        assert!(
            tests
                .functions()
                .iter()
                .any(|unit| unit.function == crate::FunctionInstanceKey::TestDispatcher),
            "the dispatcher must reach the backend at {opt_level:?}"
        );
        assert!(
            defined_symbols(&tests)
                .iter()
                .any(|symbol| symbol == "main"),
            "the image keeps its entry symbol at {opt_level:?}"
        );
        assert_eq!(test_units(&tests), ["empty", "trivial"], "at {opt_level:?}");
    }
}

/// A test whose closure fails to analyze is excluded from the image and
/// reported as one `compile_error` verdict, while every other test still links
/// (ADR-0083 §3).
///
/// The excluded test keeps its ordinal: ordinals are the inventory's own
/// indices, and renumbering would make a `--list` and a run disagree about what
/// a selector means.
#[test]
fn a_broken_test_body_excludes_only_its_own_test() {
    let source = SourceSnapshot::single(
        "main.rue",
        "test \"aaa broken\" { let x: i32 = true; }\n\
         test \"bbb fine\" { let _y = 1; }\n",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();

    let image = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the surviving test still links");
    assert_eq!(
        image
            .inventory
            .entries
            .iter()
            .map(|entry| (entry.id.as_str(), entry.ordinal))
            .collect::<Vec<_>>(),
        [("main.rue::aaa broken", 0), ("main.rue::bbb fine", 1)],
        "every declaration is inventoried, in stable-ID order"
    );
    assert_eq!(image.compile_failures.len(), 1);
    assert_eq!(image.compile_failures[0].entry.id, "main.rue::aaa broken");
    assert_eq!(
        image.compile_failures[0].entry.ordinal, 0,
        "an excluded test keeps its ordinal"
    );
    assert_eq!(image.failure_diagnostics.len(), 1);
    assert!(
        image
            .failure_diagnostics
            .iter()
            .all(|error| matches!(error.kind, ErrorKind::TypeMismatch { .. })),
        "unexpected diagnostics: {:?}",
        image.failure_diagnostics
    );
}

/// A `drop fn` is reached by destruction rather than by a call, and it is
/// still ordinary analyzed source, so a broken one is its dependents' verdict
/// (ADR-0083 §3).
///
/// The glue that calls a destructor is synthesized and cannot fail, so the
/// attribution walk has to follow the closure's drop-glue plans to cross that
/// edge. Without it the failed body would be reachable from no test root and
/// the walk's honest fallback would fail the whole run.
#[test]
fn a_broken_destructor_fails_the_tests_whose_values_are_destroyed() {
    let source = SourceSnapshot::single(
        "main.rue",
        "struct Res { v: i32 }\n\
         drop fn Res(self) { let bad: i32 = true; }\n\
         test \"aaa destroys one\" { let r = Res { v: 1 }; }\n\
         test \"bbb destroys one too\" { let r = Res { v: 2 }; }\n\
         test \"ccc destroys nothing\" { let _c = 1; }\n",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();

    let image = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the test that destroys nothing still links");
    assert_eq!(
        image
            .compile_failures
            .iter()
            .map(|failure| failure.entry.id.as_str())
            .collect::<Vec<_>>(),
        [
            "main.rue::aaa destroys one",
            "main.rue::bbb destroys one too"
        ],
        "destruction is an attribution edge, and only for the values destroyed"
    );
    assert_eq!(
        image.failure_diagnostics.len(),
        1,
        "the destructor's diagnostic reaches stderr once"
    );
}

/// A helper several tests share attributes one diagnostic to every dependent
/// test, and to no other (ADR-0083 §3, maintainer ruling 2026-09-04).
///
/// This is the attribution the per-test contract turns on: the broken body is
/// not a test, so it is found by walking the closure's own call relation
/// backwards to the roots that reach it.
#[test]
fn a_broken_helper_fails_every_test_that_reaches_it_and_no_other() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn broken() -> i32 { let bad: i32 = true; bad }\n\
         fn fine() -> i32 { 1 }\n\
         test \"aaa reaches broken\" { let _a = broken(); }\n\
         test \"bbb reaches broken too\" { let _b = broken(); }\n\
         test \"ccc independent\" { let _c = fine(); }\n",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();

    let image = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the independent test still links");
    assert_eq!(
        image
            .compile_failures
            .iter()
            .map(|failure| failure.entry.id.as_str())
            .collect::<Vec<_>>(),
        [
            "main.rue::aaa reaches broken",
            "main.rue::bbb reaches broken too"
        ],
        "both dependents fail; the independent test does not"
    );
    assert!(
        image
            .compile_failures
            .iter()
            .all(|failure| failure.errors.len() == 1),
        "each dependent carries the helper's own diagnostic"
    );
    assert_eq!(
        image.failure_diagnostics.len(),
        1,
        "the diagnostic stderr publishes is the broken body's, once"
    );
}

/// Every test broken is still an image: the dispatcher links alone, so the
/// runner emits a complete event stream rather than the empty one a whole-run
/// compile failure produces (ADR-0083 §3).
#[test]
fn a_wholly_broken_selection_still_links_its_dispatcher() {
    let source = SourceSnapshot::single(
        "main.rue",
        "test \"aaa\" { let x: i32 = true; }\ntest \"bbb\" { let y: i32 = false; }\n",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();

    let image = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("an image with no runnable test still links");
    assert_eq!(image.compile_failures.len(), 2);
    assert_eq!(image.inventory.entries.len(), 2);
    assert!(!image.output.elf.is_empty(), "the dispatcher is the image");
}

/// A listing reports declarations, so a test whose body does not analyze is
/// still listed: its declaration parsed (ADR-0083 §3). It publishes that body's
/// diagnostics alongside the entries rather than swallowing them, so the caller
/// can write them to stderr exactly as a run does (ADR-0083 §2).
#[test]
fn a_listing_still_names_a_test_whose_body_does_not_analyze() {
    let source = SourceSnapshot::single(
        "main.rue",
        "test \"aaa broken\" { let x: i32 = true; }\ntest \"bbb fine\" { }\n",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let listing = crate::unstable::test_inventory(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("a listing tolerates a body that does not analyze");
    assert_eq!(
        listing
            .inventory
            .entries
            .iter()
            .map(|entry| entry.id.as_str())
            .collect::<Vec<_>>(),
        ["main.rue::aaa broken", "main.rue::bbb fine"]
    );
    assert_eq!(
        listing.failure_diagnostics.len(),
        1,
        "the broken body's diagnostic reaches the caller: {:?}",
        listing.failure_diagnostics
    );
    let analysis = session
        .rooted_test_closure_analysis(&test_declaration_options(crate::RootSelection::Tests))
        .expect("the run path attributes the same failure");
    assert_eq!(
        listing.failure_diagnostics, analysis.diagnostics,
        "a listing and the run it previews report the same diagnostics"
    );
}

/// A second-request failure never costs the first request's diagnostics: the
/// excluded roots the second request runs with were derived from the first
/// request's failures, so reporting only the second pass would print the
/// consequence and hide the cause. The composition is checked here rather than
/// driven from source because the second request analyzes a subset of the
/// first's closure, so no program is known that fails only the second time.
#[test]
fn a_second_analysis_failure_keeps_the_first_analysis_diagnostics_first() {
    let undefined =
        |name: &str| CompileError::without_span(ErrorKind::UndefinedVariable(name.to_owned()));
    let merged = crate::unstable::carrying_first_pass(
        crate::CompileErrors::from(vec![undefined("alpha"), undefined("bravo")]),
        crate::CompileErrors::from(vec![undefined("bravo"), undefined("charlie")]),
    );
    assert_eq!(
        merged
            .iter()
            .map(|error| format!("{:?}", error.kind))
            .collect::<Vec<_>>(),
        ["alpha", "bravo", "charlie"]
            .map(|name| format!("{:?}", ErrorKind::UndefinedVariable(name.to_owned())))
            .to_vec(),
        "the first pass comes first, and a diagnostic both passes report is carried once"
    );
}

/// The excluded test's body reaches no CFG unit, and the surviving one does —
/// exclusion, not stubbing (ADR-0083 §3).
#[test]
fn an_excluded_test_lowers_no_body() {
    let source = SourceSnapshot::single(
        "main.rue",
        "test \"aaa broken\" { let x: i32 = true; }\ntest \"bbb fine\" { let _y = 1; }\n",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();

    let excluded = crate::unstable::test_image_in_compile_scope(
        &mut session,
        &test_declaration_options(crate::RootSelection::Tests),
    )
    .expect("the surviving test links")
    .compile_failures;
    assert_eq!(excluded.len(), 1);

    // The image request left the exclusion behind it, so an ordinary rooted
    // CFG for the same options is the whole-closure request again and still
    // reports the diagnostic.
    let errors = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Tests))
        .err()
        .expect("the unrestricted request still fails");
    assert_eq!(errors.len(), 1);
}

/// `extern "C"` exports are executable-only (ADR-0083 §1). A test image carries
/// no C entry, because a test request roots no c-export.
#[test]
fn a_test_request_roots_no_c_export() {
    let source = SourceSnapshot::single(
        "main.rue",
        "pub extern \"C\" fn rue_add(a: i32, b: i32) -> i32 { a + b }\n\
         fn main() -> i32 { 0 }\n\
         test \"present\" { }",
    )
    .unwrap();
    let options = |root_selection| CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::CFfi]),
        root_selection,
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let executable = session
        .rooted_cfg(&options(crate::RootSelection::Executable))
        .expect("the executable program compiles");
    let exported = crate::session::collect_rooted_exports(&executable.graph, &executable.cfgs);
    assert_eq!(
        exported
            .iter()
            .map(|export| export.exported_symbol.as_str())
            .collect::<Vec<_>>(),
        vec!["rue_add"],
        "an executable request links its c-export entry"
    );

    let tests = session
        .rooted_cfg(&options(crate::RootSelection::Tests))
        .expect("the test image compiles");
    assert!(
        crate::session::collect_rooted_exports(&tests.graph, &tests.cfgs).is_empty(),
        "a test image exposes only its dispatcher entry point"
    );
    assert!(
        !tests
            .functions()
            .iter()
            .any(|unit| unit.source_name() == "rue_add"),
        "an unreferenced c-export is not even reached by a test request"
    );
}

/// The defined machine symbols of a rooted CFG closure, sorted.
fn defined_symbols(output: &crate::session::RootedCfgOutput) -> Vec<String> {
    let mut symbols = output
        .functions()
        .iter()
        .map(|unit| unit.record.codegen.defined_symbol.to_string())
        .collect::<Vec<_>>();
    symbols.sort();
    symbols
}

/// A test body's calls are whole-program references, so a helper called only
/// from a test does not warn as unused in an executable build (ADR-0083 §1).
#[test]
fn test_body_calls_count_as_warning_references_in_an_executable_build() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn only_a_test_calls_me() -> i32 { 7 }\n\
         test \"calls the helper\" { let x = only_a_test_calls_me(); }\n\
         fn main() -> i32 { 0 }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let output = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("the executable program compiles");
    assert!(
        !output
            .warnings()
            .iter()
            .any(|warning| format!("{warning:?}").contains("only_a_test_calls_me")),
        "a helper referenced from a test body must not warn as unused: {:?}",
        output.warnings()
    );
}

/// Test declarations are stable (RUE-1955): no flag is needed, in either
/// request shape. The executable half is the one that used to be surprising —
/// an ordinary build parses test items for the unused-item scan.
#[test]
fn test_declarations_need_no_preview_feature_in_any_request() {
    let source =
        SourceSnapshot::single("main.rue", "fn main() -> i32 { 0 }\ntest \"stable\" { }").unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    for selection in [
        crate::RootSelection::Executable,
        crate::RootSelection::Tests,
    ] {
        session
            .rooted_cfg(&CompileOptions {
                root_selection: selection,
                ..CompileOptions::default()
            })
            .unwrap_or_else(|errors| panic!("{selection:?}: unexpected diagnostics: {errors:?}"));
    }
}

/// Duplicate test names are rejected, and a test never collides with a
/// same-named function (ADR-0083 §1).
#[test]
fn duplicate_test_names_are_rejected_and_never_collide_with_functions() {
    let colliding = SourceSnapshot::single(
        "main.rue",
        "fn parse() -> i32 { 1 }\n\
         test \"parse\" { let x = parse(); }\n\
         fn main() -> i32 { parse() }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&colliding).into_result().unwrap();
    session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect("a test may share its spelling with a function");

    let duplicated = SourceSnapshot::single(
        "main.rue",
        "test \"same\" { }\ntest \"same\" { }\nfn main() -> i32 { 0 }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&duplicated).into_result().unwrap();
    let errors = session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Executable))
        .expect_err("two tests may not share a name in one module");
    assert!(
        errors.iter().any(|error| matches!(
            &error.kind,
            ErrorKind::DuplicateTestDefinition { test_name } if test_name == "same"
        )),
        "unexpected diagnostics: {errors:?}"
    );
}

/// `?` in a test body is legal and lowers (ADR-0083 §1, spec 6.7:9). It was the
/// ordinary `()`-body error through Phase 1; this pins the transition, while the
/// rule's lowered shape and dynamic semantics are covered by
/// `test_body_try_tests` and `test_image_tests`. It is observable only under a
/// test request, since an executable request never analyzes the body at all.
#[test]
fn question_operator_in_a_test_body_is_legal_and_lowers() {
    let source = well_known_option_isolation_snapshot(
        "const opt = @import(\"std/option.rue\");\n\
         fn maybe(flag: bool) -> opt.Option(i32) {\n\
             let o = opt.Option(i32);\n\
             if flag { o.Some(1) } else { o.None }\n\
         }\n\
         test \"question mark unwraps and reports\" {\n\
             let value = maybe(true)?;\n\
         }\n\
         fn main() -> i32 { 0 }",
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);
    session
        .rooted_cfg(&test_declaration_options(crate::RootSelection::Tests))
        .expect("`?` in a test body analyzes and lowers");
}

/// The differential CFG-transformation fault targets `main`, which a
/// `RootSelection::Tests` graph does not have (ADR-0083 §1). Arming it on a
/// test request must corrupt a test unit instead of panicking on a missing
/// entry point.
#[test]
fn cfg_transformation_oracle_fault_tolerates_a_test_request_without_main() {
    let source = SourceSnapshot::single(
        "main.rue",
        "fn helper() -> i32 { 1 }\n\
         test \"compares two values\" { let same = helper() == helper(); }",
    )
    .unwrap();
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();

    let options = test_declaration_options(crate::RootSelection::Tests);
    session
        .rooted_cfg(&options)
        .expect("a test request compiles with no entry point");

    assert!(session.inject_stale_query_for_oracle(
        crate::unstable::DifferentialOracleFault::CfgTransformation
    ));
    // The assertion under test is that this returns rather than panicking; the
    // fault deliberately corrupts the published CFG, so either outcome is
    // acceptable as long as the request survives the missing `main`.
    let _ = session.rooted_cfg(&options);
}

// ---------------------------------------------------------------------------
// Declared test candidates (ADR-0083 §1)
// ---------------------------------------------------------------------------

/// A committed two-module closure: `main.rue` imports `helper.rue`, and the
/// helper is where the in-closure test declaration lives.
fn committed_test_closure() -> CompilerSession {
    let source = snapshot(
        &[
            (
                1,
                "/rue-fixture/main.rue",
                "main.rue",
                "const helper = @import(\"helper.rue\");\nfn main() -> i32 { helper.value() }\n",
            ),
            (
                2,
                "/rue-fixture/helper.rue",
                "helper.rue",
                "pub fn value() -> i32 { 7 }\ntest \"helper answers\" { }\n",
            ),
        ],
        1,
    );
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &source);
    session
}

fn committed_candidate_inventory(session: &CompilerSession) -> crate::TestCandidateInventory {
    let context = session
        .committed_import_discovery_artifact()
        .expect("the fixture commits a closed-valid discovery revision")
        .context()
        .clone();
    crate::TestCandidateInventory::new(&context)
}

fn present(source: &str) -> crate::TestCandidateOutcome {
    crate::TestCandidateOutcome::Present(Arc::from(source))
}

/// The whole point of the inventory: a declared file the closure never reached
/// is reported when it declares tests, and a file the closure DID reach is not
/// — its tests are already rooted by a test request.
#[test]
fn unimported_test_files_reports_only_declared_candidates_outside_the_closure() {
    let mut session = committed_test_closure();
    let mut candidates = committed_candidate_inventory(&session);
    // In the closure, with a test: already discovered, so silent.
    candidates
        .declare(
            "helper.rue",
            present("pub fn value() -> i32 { 7 }\ntest \"helper answers\" { }\n"),
        )
        .unwrap();
    // Outside the closure, with tests: the orphan the warning exists for.
    candidates
        .declare(
            "orphan_tests.rue",
            present("test \"a\" { }\ntest \"b\" { }\ntest \"c\" { }\n"),
        )
        .unwrap();
    // Outside the closure, no tests: a plain unimported module is not this
    // warning's business.
    candidates
        .declare("plain.rue", present("fn unused() -> i32 { 0 }\n"))
        .unwrap();
    // Declared but absent: a sibling target's glob entry, silent by design.
    candidates
        .declare("gone.rue", crate::TestCandidateOutcome::Absent)
        .unwrap();

    let reported = session.unimported_test_files(&candidates).unwrap();
    assert_eq!(
        reported,
        vec![crate::UnimportedTestFile {
            path: "orphan_tests.rue".to_owned(),
            tests: 3,
            parse_failed: false,
        }]
    );
}

/// A candidate that could not be read or parsed is reported with the count
/// marked unknown rather than silently counted as zero.
#[test]
fn unreadable_and_unparsable_candidates_are_reported_and_ordered_by_path() {
    let mut session = committed_test_closure();
    let mut candidates = committed_candidate_inventory(&session);
    candidates
        .declare("z_orphan.rue", present("test \"z\" { }\n"))
        .unwrap();
    candidates
        .declare("a_broken.rue", present("fn main( -> {\n"))
        .unwrap();
    candidates
        .declare(
            "m_denied.rue",
            crate::TestCandidateOutcome::Unreadable(Arc::from("permission denied")),
        )
        .unwrap();

    let reported = session.unimported_test_files(&candidates).unwrap();
    assert_eq!(
        reported,
        vec![
            crate::UnimportedTestFile {
                path: "a_broken.rue".to_owned(),
                tests: 0,
                parse_failed: true,
            },
            crate::UnimportedTestFile {
                path: "m_denied.rue".to_owned(),
                tests: 0,
                parse_failed: true,
            },
            crate::UnimportedTestFile {
                path: "z_orphan.rue".to_owned(),
                tests: 1,
                parse_failed: false,
            },
        ]
    );
}

/// An inventory acquired under a different read regime cannot describe this
/// closure: the same spelling names a different file.
#[test]
fn candidates_declared_under_another_read_policy_are_refused() {
    let mut session = committed_test_closure();
    let foreign = crate::ImportDiscoveryContext::new(
        1,
        "/rue-fixture",
        None,
        None,
        "a-different-source-manifest",
    )
    .unwrap();
    let mut candidates = crate::TestCandidateInventory::new(&foreign);
    candidates
        .declare("orphan_tests.rue", present("test \"a\" { }\n"))
        .unwrap();
    let errors = session.unimported_test_files(&candidates).unwrap_err();
    assert!(
        errors.to_string().contains("different read policy"),
        "{errors}"
    );
}

/// The scan is revision-keyed: republishing an inventory in which exactly one
/// candidate's bytes changed recomputes that candidate and reuses the rest.
#[test]
fn editing_one_candidate_rescans_only_that_candidate() {
    let mut session = committed_test_closure();
    let build = |session: &CompilerSession, edited: &str| {
        let mut candidates = committed_candidate_inventory(session);
        candidates.declare("edited.rue", present(edited)).unwrap();
        candidates
            .declare("stable.rue", present("test \"stable\" { }\n"))
            .unwrap();
        candidates
    };

    let first = build(&session, "test \"one\" { }\n");
    let revision = session
        .queries
        .revisioned
        .publish_test_candidate_inputs(&first)
        .unwrap();
    for candidate in first.candidates() {
        assert_eq!(
            session
                .queries
                .revisioned
                .test_candidate_scan(revision, candidate.identity().clone())
                .execution(),
            rue_query::RequestExecution::Computed,
            "the first inventory computes every scan"
        );
    }

    let second = build(&session, "test \"one\" { }\ntest \"two\" { }\n");
    let successor = session
        .queries
        .revisioned
        .publish_test_candidate_inputs(&second)
        .unwrap();
    let executions = second
        .candidates()
        .iter()
        .map(|candidate| {
            (
                candidate.path().to_owned(),
                session
                    .queries
                    .revisioned
                    .test_candidate_scan(successor, candidate.identity().clone())
                    .execution(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        executions,
        vec![
            (
                "edited.rue".to_owned(),
                rue_query::RequestExecution::Computed
            ),
            ("stable.rue".to_owned(), rue_query::RequestExecution::Reused),
        ],
        "only the edited candidate is rescanned"
    );

    assert_eq!(
        session.unimported_test_files(&second).unwrap(),
        vec![
            crate::UnimportedTestFile {
                path: "edited.rue".to_owned(),
                tests: 2,
                parse_failed: false,
            },
            crate::UnimportedTestFile {
                path: "stable.rue".to_owned(),
                tests: 1,
                parse_failed: false,
            },
        ]
    );
}

#[test]
fn a_refused_query_worker_becomes_an_internal_error_diagnostic() {
    let abort = rue_query::QueryAbort::WorkerSpawn(rue_query::WorkerSpawnFailure::new(
        &std::io::Error::from_raw_os_error(35),
        7,
        8 * 1024 * 1024,
    ));
    let errors = pipeline_abort_errors("rooted CFG", abort);

    let error = errors
        .first()
        .expect("a refusal must publish one diagnostic");
    assert_eq!(error.kind.code(), crate::ErrorCode::INTERNAL_ERROR);
    let crate::ErrorKind::InternalError(message) = &error.kind else {
        panic!(
            "a refused worker thread must be an internal error: {:?}",
            error.kind
        )
    };
    assert!(
        message.starts_with(rue_query::WORKER_SPAWN_MESSAGE_PREFIX),
        "the diagnostic must open with the contracted sentence: {message}"
    );
    assert!(
        message.ends_with("; 7 workers of 8 MiB stack were live"),
        "the diagnostic must name the live worker budget: {message}"
    );
    assert!(
        message.contains("os error 35"),
        "the diagnostic must name the host's own refusal: {message}"
    );
    // A resource condition is not a cancellation: it must not be rendered as
    // the structural dump every other abort gets.
    assert!(!message.contains("query aborted"), "{message}");
}

/// A program wide enough that registration dispatches real parallel batches:
/// the physical worker threads under test are created only when a batch has
/// siblings to run beside the one the caller runs inline.
fn parallel_batch_fixture() -> String {
    use std::fmt::Write as _;

    const HELPERS: usize = 24;
    let mut source = String::new();
    for index in 0..HELPERS {
        writeln!(
            source,
            "fn helper_{index}(x: i32) -> i32 {{ return x + {index}; }}"
        )
        .expect("writing to a String cannot fail");
    }
    source.push_str("fn main() -> i32 {\n    let mut total: i32 = 0;\n");
    for index in 0..HELPERS {
        writeln!(source, "    total = total + helper_{index}(total);")
            .expect("writing to a String cannot fail");
    }
    source.push_str("    return total - total;\n}\n");
    source
}

/// RUE-2043: dropping a `CompilerSession` ends the query worker threads its
/// database created, even though the query graph outlives the database.
///
/// The handles retained past each drop are what makes the assertion mean
/// something: a compilation leaves its runtime core reachable from reference
/// cycles among the registered families, so the core outlives the session that
/// owned it and worker threads waiting for the last reference would never exit.
/// The full account is at `RevisionedQueryDatabase`'s destructor.
#[test]
fn dropped_compiler_sessions_end_their_query_worker_threads() {
    const SESSIONS: usize = 4;

    let source = parallel_batch_fixture();
    let mut retained = Vec::with_capacity(SESSIONS);
    for _ in 0..SESSIONS {
        let snapshot =
            SourceSnapshot::single("<test>", &source).expect("the fixture is a valid snapshot");
        // Two workers of query concurrency give the executor a capacity of
        // exactly one physical worker, so the fixture dispatches onto a real
        // thread on any host, including a single-CPU runner.
        let mut session = CompilerSession::with_query_concurrency(2);
        let published = crate::test_support::publish_test_snapshot(&mut session, &snapshot)
            .expect("the fixture publishes");
        crate::queries::compile_with_session(&mut session, &published, &CompileOptions::default())
            .expect("the fixture compiles");
        let runtime = crate::revisioned_query_database::test_support::query_runtime(
            &session.queries.revisioned,
        );
        drop(session);
        retained.push(runtime);
    }

    let births: u64 = retained
        .iter()
        .map(|runtime| runtime.metrics().batch_worker_thread_births)
        .sum();
    assert!(
        births > 0,
        "the fixture must dispatch batches onto physical workers, or a worker \
         count of zero after the drop proves nothing"
    );
    let live: usize = retained
        .iter()
        .map(rue_query::QueryRuntime::live_worker_threads)
        .sum();
    assert_eq!(
        live, 0,
        "{SESSIONS} dropped sessions created {births} worker threads and must \
         own none of them now"
    );
}

/// RUE-2072: dropping a `CompilerSession` frees the query graph it built, not
/// merely the worker threads.
///
/// Every memo node holds a strong reference to the runtime core, so the core's
/// reference count is a census of the retained graph: a compiled program left
/// it in the thousands while the session that produced it was gone. What kept
/// it alive were the reference cycles named at `RevisionedQueryDatabase`'s
/// destructor, and the probe for them is a handle that cannot itself keep the
/// core alive — after the drop there must be nothing left to upgrade to.
#[test]
fn dropping_a_compiler_session_frees_its_query_runtime() {
    let source = parallel_batch_fixture();
    let snapshot =
        SourceSnapshot::single("<test>", &source).expect("the fixture is a valid snapshot");
    let mut session = CompilerSession::with_query_concurrency(2);
    let published = crate::test_support::publish_test_snapshot(&mut session, &snapshot)
        .expect("the fixture publishes");
    crate::queries::compile_with_session(&mut session, &published, &CompileOptions::default())
        .expect("the fixture compiles");

    let runtime =
        crate::revisioned_query_database::test_support::query_runtime(&session.queries.revisioned);
    let weak = runtime.downgrade();
    let retained_terminals = runtime.metrics().retained_terminals;
    // One reference is the handle above; the rest are the compiled program's.
    let held_by_the_graph = weak.strong_count() - 1;
    drop(runtime);
    assert!(
        retained_terminals > 0 && held_by_the_graph > 100,
        "the fixture must leave a real memo graph behind, or freeing it proves \
         nothing: {retained_terminals} retained terminals, {held_by_the_graph} \
         references to the core"
    );

    drop(session);

    assert_eq!(
        weak.strong_count(),
        0,
        "{held_by_the_graph} references to the runtime core survived the session \
         that created every one of them"
    );
    assert!(
        weak.upgrade().is_none(),
        "a freed core must not be reachable from a weak handle"
    );
}

/// RUE-2072: a family handle can outlive the database that registered it, and a
/// request on one must be refused rather than served from a released evaluator.
///
/// Teardown empties the back-patched holders the registered evaluators read.
/// A caller still holding a family and the runtime therefore reaches an
/// evaluator whose dependencies are gone, which is a defect in that caller —
/// but it must arrive as a typed abort, never as a panic or as work done
/// against a half-released graph.
#[test]
fn a_request_on_a_query_graph_outliving_its_session_is_refused() {
    let source = parallel_batch_fixture();
    let snapshot =
        SourceSnapshot::single("<test>", &source).expect("the fixture is a valid snapshot");
    let mut session = CompilerSession::with_query_concurrency(2);
    let published = crate::test_support::publish_test_snapshot(&mut session, &snapshot)
        .expect("the fixture publishes");
    crate::queries::compile_with_session(&mut session, &published, &CompileOptions::default())
        .expect("the fixture compiles");
    let (family, revision, key) =
        crate::revisioned_query_database::test_support::absent_body_request(
            &mut session.queries.revisioned,
            &published,
        );
    let runtime =
        crate::revisioned_query_database::test_support::query_runtime(&session.queries.revisioned);
    drop(session);

    let abort = runtime
        .request_registered(&family, revision, key, rue_query::CancellationToken::new())
        .into_result()
        .expect_err("a torn-down graph must refuse the request rather than serve it");
    assert_eq!(abort, rue_query::QueryAbort::ForeignRuntime);
}

/// Repointing a callable `const` alias must re-analyze every site that named
/// it (RUE-2161). A signature or body that reaches its callee through the
/// alias records the constant alongside the target, so the warm session's
/// artifacts after the edit match a session that never saw the old program.
#[test]
fn repointing_a_callable_alias_reanalyzes_every_site_that_named_it() {
    let program = |target: &str| {
        format!(
            r#"
            fn Wrap1(comptime T: type) -> type {{
                struct {{ v: T, fn get(borrow self) -> T {{ self.v }} }}
            }}
            fn Wrap2(comptime T: type) -> type {{
                struct {{ v: T, fn get(borrow self) -> T {{ self.v + 1 }} }}
            }}
            const W = {target};
            fn read(borrow w: W(i32)) -> i32 {{ w.get() }}
            fn main() -> i32 {{
                let w = W(i32) {{ v: 41 }};
                read(borrow w)
            }}
        "#
        )
    };
    let before = program("Wrap1");
    let after = program("Wrap2");
    let original = snapshot(&[(91, "/p/main.rue", "main.rue", &before)], 91);
    let edited = snapshot(&[(91, "/p/main.rue", "main.rue", &after)], 91);

    let mut session = CompilerSession::new();
    session.update(&original).into_result().unwrap();
    session.rooted_cfg(&CompileOptions::default()).unwrap();
    session.update(&edited).into_result().unwrap();
    let actual = session.rooted_cfg(&CompileOptions::default()).unwrap();

    let mut fresh_session = CompilerSession::new();
    fresh_session.update(&edited).into_result().unwrap();
    let fresh = fresh_session
        .rooted_cfg(&CompileOptions::default())
        .unwrap();
    assert_body_artifact_parity(&actual, &fresh);
    assert_diagnostic_parity(&session, &fresh_session);
}

#[test]
fn program_conformances_follow_assertion_import_and_root_revisions() {
    let common = r#"
pub interface Show { fn show(borrow self) -> i64; }
pub struct Value { fn show(borrow self) -> i64 { 7 } }
pub fn read(comptime T: Show, borrow value: T) -> i64 { value.show() }
pub fn Wrapper(comptime T: Show) -> type { struct { value: T } }
pub fn run() -> i64 {
    let W = Wrapper(Value);
    let wrapped = W { value: Value {} };
    read(Value, borrow wrapped.value)
}
"#;
    let with_assertion = "const c = @import(\"common.rue\"); c.Value is c.Show;";
    let without_assertion = "const c = @import(\"common.rue\");";
    let entry = "const c = @import(\"common.rue\"); const a = @import(\"assertions.rue\"); fn main() -> i32 { @intCast(c.run()) }";
    let other_entry = "const c = @import(\"common.rue\"); fn main() -> i32 { @intCast(c.run()) }";
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let mut warm = CompilerSession::new();
    for (root, main, assertion, should_pass) in [
        (1, entry, with_assertion, true),
        (1, entry, without_assertion, false),
        (1, entry, with_assertion, true),
        (1, other_entry, with_assertion, false),
        (1, entry, with_assertion, true),
        (4, entry, with_assertion, false),
        (1, entry, with_assertion, true),
    ] {
        let source = snapshot(
            &[
                (1, "/project/main.rue", "main.rue", main),
                (2, "/project/common.rue", "common.rue", common),
                (3, "/project/assertions.rue", "assertions.rue", assertion),
                (4, "/project/other.rue", "other.rue", other_entry),
            ],
            root,
        );
        publish_with_test_imports(&mut warm, &source);
        let actual = warm.rooted_cfg(&options);
        let mut cold = CompilerSession::new();
        publish_with_test_imports(&mut cold, &source);
        let expected = cold.rooted_cfg(&options);
        assert_eq!(actual.is_ok(), should_pass, "warm: {actual:?}");
        assert_eq!(expected.is_ok(), should_pass, "cold: {expected:?}");
        if let Err(errors) = actual {
            assert!(
                errors.iter().any(|error| matches!(
                    &error.kind,
                    ErrorKind::InterfaceBoundNotSatisfied { .. }
                )),
                "{errors:?}"
            );
        }
    }
}

#[test]
fn program_conformance_failures_survive_independent_body_queries() {
    let source = SourceSnapshot::single(
        "main.rue",
        r#"
interface Show { fn show(borrow self) -> i64; }
struct Value is Show { fn show(borrow self) -> i64 { 1 } }
Value is Missing;
fn read(comptime T: Show, borrow value: T) -> i64 { value.show() }
fn main() -> i32 { @intCast(read(Value, borrow Value {})) }
"#,
    )
    .unwrap();
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    session.update(&source).into_result().unwrap();
    let key = body_query_key_in(&options, "main.rue", "main");
    let revision = session
        .queries
        .revisioned
        .current_semantic_revision()
        .unwrap();
    let failure = session
        .queries
        .revisioned
        .body_transaction(revision, key, rue_query::CancellationToken::new())
        .unwrap_err();
    let crate::revisioned_query_database::BodyTransactionRequestFailure::ProducerFailed(failure) =
        failure
    else {
        panic!("{failure:?}");
    };
    assert!(
        matches!(failure.as_ref(), crate::semantic_query_nucleus::SemanticNucleusFailure::DiagnosticAtModuleRange {
        kind: ErrorKind::InterfaceNotFound { name }, ..
    } if name == "Missing"),
        "{failure:?}"
    );
}

#[test]
fn interface_definition_checks_fail_the_whole_test_request() {
    let source = SourceSnapshot::single(
        "main.rue",
        r#"
interface Show { fn show(borrow self) -> i64; }
fn invalid(comptime T: Show, borrow x: T) { x.missing(); }
test "fine" {}
"#,
    )
    .unwrap();
    let options = CompileOptions {
        root_selection: crate::RootSelection::Tests,
        preview_features: PreviewFeatures::from([PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();
    let errors = session
        .rooted_test_closure_analysis(&options)
        .err()
        .expect("an invalid definition fails the whole test request");
    assert!(errors.to_string().contains("missing"), "{errors:?}");
    let errors = crate::unstable::test_image_in_compile_scope(&mut session, &options).unwrap_err();
    assert!(errors.to_string().contains("missing"), "{errors:?}");
}

#[test]
fn interface_definition_checks_preserve_test_recovery_and_stay_out_of_cfg() {
    let declarations = r#"
interface Show { fn show(borrow self) -> i64; }
fn valid(comptime T: Show, borrow x: T) -> i64 { x.show() }
test "bbb fine" {}
"#;
    let options = CompileOptions {
        root_selection: crate::RootSelection::Tests,
        preview_features: PreviewFeatures::from([PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let mut session = CompilerSession::new();
    publish_with_test_imports(
        &mut session,
        &SourceSnapshot::single("main.rue", declarations).unwrap(),
    );
    let cfg = session.rooted_cfg(&options).unwrap();
    assert_eq!(cfg.work().cfg.skolem_checks_filtered, 1);
    assert!(
        cfg.functions()
            .iter()
            .all(|unit| !crate::skolem::instance_is_skolem_check(&unit.function))
    );
    let source = SourceSnapshot::single(
        "main.rue",
        format!("{declarations}\ntest \"aaa broken\" {{ let x: i32 = true; }}"),
    )
    .unwrap();
    crate::test_support::TestDiscoveryHost::new(&source)
        .unwrap()
        .drive(&mut session)
        .unwrap();
    let image = crate::unstable::test_image_in_compile_scope(&mut session, &options).unwrap();
    assert_eq!(image.compile_failures.len(), 1);
    assert_eq!(image.compile_failures[0].entry.id, "main.rue::aaa broken");
    assert_eq!(image.compile_failures[0].entry.ordinal, 0);
    assert_eq!(image.inventory.entries[1].id, "main.rue::bbb fine");
    assert_eq!(image.inventory.entries[1].ordinal, 1);
}

#[test]
fn constructor_bound_requirements_survive_cached_declaration_projections() {
    let common = r#"
pub interface Show { fn show(borrow self) -> i64; }
pub struct Value { fn show(borrow self) -> i64 { 7 } }
pub fn Wrapper(comptime T: Show) -> type { struct { value: T } }
pub struct Holder { wrapped: Wrapper(Value) }
"#;
    let entry =
        "const c = @import(\"common.rue\"); const a = @import(\"assertions.rue\"); fn main() {}";
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let mut warm = CompilerSession::new();
    for assertion in [
        "const c = @import(\"common.rue\"); c.Value is c.Show;",
        "const c = @import(\"common.rue\");",
        "const c = @import(\"common.rue\"); c.Value is c.Show;",
    ] {
        let source = snapshot(
            &[
                (1, "/project/main.rue", "main.rue", entry),
                (2, "/project/common.rue", "common.rue", common),
                (3, "/project/assertions.rue", "assertions.rue", assertion),
            ],
            1,
        );
        let should_pass = assertion.contains(" is ");
        publish_with_test_imports(&mut warm, &source);
        let actual = warm.rooted_cfg(&options);
        let mut cold = CompilerSession::new();
        publish_with_test_imports(&mut cold, &source);
        let expected = cold.rooted_cfg(&options);
        assert_eq!(actual.is_ok(), should_pass, "warm: {actual:?}");
        assert_eq!(expected.is_ok(), should_pass, "cold: {expected:?}");
        if let Err(errors) = actual {
            assert!(
                errors.iter().any(|error| matches!(
                    &error.kind,
                    ErrorKind::InterfaceBoundNotSatisfied { .. }
                )),
                "{errors:?}"
            );
        }
    }
}

#[test]
fn constructor_bound_diagnostics_preserve_labels_across_source_edits() {
    let common = "pub interface Both { fn first(borrow self); fn second(borrow self); }\n\
        pub struct Value {}\n\
        pub fn Wrapper(comptime T: Both) -> type { struct { value: T } }\n\
        pub struct Holder { wrapped: Wrapper(Value) }";
    let entry =
        "const c = @import(\"common.rue\"); const a = @import(\"assertions.rue\"); fn main() {}";
    let assertion = "const c = @import(\"common.rue\"); c.Value is c.Both;";
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let mut warm = CompilerSession::new();
    for (prefix, common_id, assertion_id) in [("", 2, 3), ("// shifted\n\n", 2, 3), ("", 9, 4)] {
        let padding = " ".repeat(32 - prefix.len());
        let shifted_common = format!("{prefix}{common}{padding}");
        let shifted_assertion = format!("{prefix}{assertion}{padding}");
        let source = snapshot(
            &[
                (1, "/project/main.rue", "main.rue", entry),
                (
                    common_id,
                    "/project/common.rue",
                    "common.rue",
                    &shifted_common,
                ),
                (
                    assertion_id,
                    "/project/assertions.rue",
                    "assertions.rue",
                    &shifted_assertion,
                ),
            ],
            1,
        );
        publish_with_test_imports(&mut warm, &source);
        let actual = warm.rooted_cfg(&options).unwrap_err();
        let mut cold = CompilerSession::new();
        publish_with_test_imports(&mut cold, &source);
        let expected = cold.rooted_cfg(&options).unwrap_err();
        assert_eq!(format!("{actual:?}"), format!("{expected:?}"));
        let error = actual
            .iter()
            .find(|error| matches!(error.kind, ErrorKind::InterfaceMemberMissing(_)))
            .expect("the constructor checks both required members");
        let primary = error.span().unwrap();
        let published = warm.import_diagnostics().unwrap();
        assert_eq!(
            published.source().metadata().physical_path(primary.file_id),
            Some("assertions.rue")
        );
        assert_eq!(
            primary.start as usize,
            shifted_assertion.find("c.Value").unwrap()
        );
        assert!(
            error
                .diagnostic()
                .labels
                .iter()
                .any(|label| label.message == "missing member `second`" && label.span == primary)
        );
        assert!(error.diagnostic().labels.iter().any(|label| {
            label.message == "conformance relied on here"
                && published
                    .source()
                    .metadata()
                    .physical_path(label.span.file_id)
                    == Some("common.rue")
        }));
    }
}

const RESOLVED_USES_MAIN: &str = r#"const util = @import("util.rue");

struct P { x: i32, y: i32 }

struct W { p: P }

enum E { A, B(i32) }

fn unused() -> i32 { util.pick(1, 2) }

fn main() -> i32 {
    let mut p = P { x: 1, y: 2 };
    p.x = util.pick(p.y, 3);
    let w = W { p: p };
    let e = E.B(w.p.x);
    match e {
        E.A => 0,
        E.B(v) => v,
    }
}

test "broken" {
    let wrong: bool = 3;
}
"#;

const RESOLVED_USES_UTIL: &str = "pub fn pick(a: i32, b: i32) -> i32 { a + b }\n";

fn resolved_uses_snapshot() -> SourceSnapshot {
    snapshot(
        &[
            (1, "/p/main.rue", "main.rue", RESOLVED_USES_MAIN),
            (2, "/p/util.rue", "util.rue", RESOLVED_USES_UTIL),
        ],
        1,
    )
}

fn definition_id(
    module: &str,
    kind: &'static str,
    owner: Option<&str>,
    name: &str,
) -> ResolvedDefinitionId {
    ResolvedDefinitionId {
        module: Arc::from(module),
        kind,
        owner: owner.map(Arc::from),
        name: Arc::from(name),
    }
}

/// The text of a use's range in its file.
fn use_text<'a>(resolved: &ResolvedUse) -> &'a str {
    let source = if resolved.file == 1 {
        RESOLVED_USES_MAIN
    } else {
        RESOLVED_USES_UTIL
    };
    &source[resolved.start as usize..resolved.end as usize]
}

const BODY_FACTS: &str = r#"struct Noisy { id: i32 }
drop fn Noisy(self) { @dbg(self.id); }
struct Holder { name: Noisy, count: i32 }
@copy struct Point { x: i32 }
fn Box(comptime T: type) -> type { struct { value: T, } }
fn take(v: Noisy) -> i32 { v.id }
fn look(borrow v: Holder) -> i32 { v.count }
fn bump(inout v: i32) { v = v + 1; }
fn same(comptime T: type, v: T) -> T { v }
fn main() -> i32 {
    let mut n = 1;
    let noisy = Noisy { id: 2 };
    let holder = Holder { name: Noisy { id: 3 }, count: 4 };
    let boxed: Box(Noisy) = Box(Noisy) { value: Noisy { id: 5 } };
    let p = Point { x: 6 };
    let q = [p, p];
    bump(inout n);
    n = n + 1;
    take(noisy) + look(borrow holder) + same(i32, p.x) + q[0].x + boxed.value.id + n
}
"#;

#[test]
fn body_facts_report_types_and_what_is_done_to_each_place() {
    let mut session = CompilerSession::new();
    let source = snapshot(&[(1, "/p/main.rue", "main.rue", BODY_FACTS)], 1);
    publish_with_test_imports(&mut session, &source);
    let mut at = |text: &str| {
        let at = BODY_FACTS.find(text).unwrap() as u32;
        session
            .body_facts(
                &CompileOptions::default(),
                &[crate::RootSelection::Executable],
                &[(1, at)],
            )
            .unwrap()
    };
    let bodies = at("let mut n");
    let [main] = bodies.as_slice() else {
        panic!("one body for main, not {}", bodies.len())
    };
    let text = |start: u32, end: u32| &BODY_FACTS[start as usize..end as usize];
    let locals = main
        .locals
        .iter()
        .map(|&(start, end, ty)| {
            let ty = &main.types[ty as usize];
            let dropped = ty.destructor.as_ref().map(|id| &*id.name);
            (
                text(start, end).split(['=', ':']).next().unwrap().trim(),
                ty.is_copy,
                dropped,
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        locals,
        [
            ("let mut n", true, None),
            ("let noisy", false, Some("Noisy")),
            ("let holder", false, Some("Noisy")),
            ("let boxed", false, Some("Noisy")),
            ("let p", true, None),
            ("let q", true, None),
        ]
    );
    let uses = main
        .places
        .iter()
        .map(|used| (text(used.start, used.end), used.access, used.is_part))
        .collect::<BTreeSet<_>>();
    for expected in [
        ("p", PlaceAccess::Read, false),
        ("n", PlaceAccess::Inout, false),
        ("n", PlaceAccess::Read, false),
        ("noisy", PlaceAccess::Move, false),
        ("holder", PlaceAccess::Borrow, false),
        ("p.x", PlaceAccess::Read, true),
        ("boxed.value.id", PlaceAccess::Read, true),
    ] {
        assert!(uses.contains(&expected), "{expected:?} is not in {uses:?}");
    }
    assert!(
        uses.iter()
            .any(|(_, access, _)| *access == PlaceAccess::Write)
    );
    let boxed = &main.types[main.locals[3].2 as usize].ty;
    let ResolvedType::Built { by, types, .. } = boxed else {
        panic!("a type that a function builds, not {boxed:?}")
    };
    assert_eq!((&*by.name, types.len()), ("Box", 1));

    // A generic function has a body for each type it is used with.
    let same = at("v }\nfn main");
    assert_eq!(same.len(), 1);
    assert_eq!(
        same[0].type_arguments,
        [ResolvedType::Builtin("i32".into())]
    );
}

fn executable_uses() -> ResolvedUses {
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &resolved_uses_snapshot());
    session
        .resolved_uses(
            &CompileOptions::default(),
            &[crate::RootSelection::Executable],
        )
        .unwrap()
}

#[test]
fn resolved_uses_reports_modules_declarations_and_analysed_bodies() {
    let uses = executable_uses();
    let mut modules = uses
        .modules
        .iter()
        .map(|module| {
            (
                module.file,
                &*module.logical_path,
                module.is_standard_library,
            )
        })
        .collect::<Vec<_>>();
    modules.sort();
    assert_eq!(modules, [(1, "main.rue", false), (2, "util.rue", false)]);

    let declaration = |id: &ResolvedDefinitionId| {
        uses.declarations
            .iter()
            .find(|declaration| declaration.id == *id)
            .unwrap_or_else(|| panic!("no declaration {id:?}"))
    };
    let pick = declaration(&definition_id("util.rue", "function", None, "pick"));
    assert!(pick.is_public && pick.analysed);
    let (file, start, _) = pick.location.unwrap();
    assert_eq!(file, 2);
    assert!(RESOLVED_USES_UTIL[start as usize..].starts_with("pub fn pick"));
    // A body no root reaches is declared but not analysed.
    assert!(!declaration(&definition_id("main.rue", "function", None, "unused")).analysed);
    assert!(
        !uses
            .uses
            .iter()
            .any(|resolved| resolved.file == 1 && use_text(resolved).contains("pick(1, 2)"))
    );
    // A module binding reports the module it imports.
    let binding = declaration(&definition_id("main.rue", "module", None, "util"));
    assert_eq!(binding.imports.as_deref(), Some("util.rue"));
    // A slot of a compiler type says that it holds nothing.
    let p = definition_id("main.rue", "struct", None, "P");
    let wrapper = declaration(&definition_id("main.rue", "struct", None, "W"));
    assert_eq!(
        wrapper.types,
        [(ResolvedTypeSlot::Field(0), ResolvedTypeShape::Named(p))]
    );
    assert_eq!(
        pick.types,
        [
            ResolvedTypeSlot::Parameter(0),
            ResolvedTypeSlot::Parameter(1),
            ResolvedTypeSlot::Result
        ]
        .map(|slot| (slot, ResolvedTypeShape::Builtin))
    );
}

/// No root reaches any of it, and two bodies have an error.
const UNREACHED: &str = r#"extern "C" {
    fn abs(x: i32) -> i32;
}
struct P { x: i32, fn twice(borrow self) -> i32 { add(self.x, self.x) } fn zero() -> P { P { x: 0 } } }
drop fn P(self) { let gone = self.x; }
fn add(a: i32, b: i32) -> i32 { a + b }
fn caller() -> i32 { add(1, 2) }
fn bad() -> i32 { nope(1) }
fn calls_bad() -> i32 { bad() }
fn worse() -> bool { 3 }
fn pick(comptime T: type, x: T) -> T { x }
fn kind() -> type { i32 }
"#;

#[test]
fn resolved_uses_everywhere_analyses_functions_that_no_root_reaches() {
    let mut session = CompilerSession::new();
    let source = snapshot(&[(1, "/p/main.rue", "main.rue", UNREACHED)], 1);
    publish_with_test_imports(&mut session, &source);
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::CFfi]),
        ..CompileOptions::default()
    };
    let found = session.resolved_uses_everywhere(&options).unwrap();
    let uses = found.uses;
    let analysed = uses
        .declarations
        .iter()
        .filter(|declaration| declaration.analysed)
        .map(|declaration| &*declaration.id.name)
        .collect::<BTreeSet<_>>();
    assert!(
        analysed.is_superset(&BTreeSet::from([
            "twice",
            "zero",
            "add",
            "caller",
            "calls_bad"
        ])),
        "{analysed:?}"
    );
    // Neither what has an error nor what cannot be analysed by itself.
    for name in ["abs", "bad", "worse", "pick", "kind"] {
        assert!(!analysed.contains(name), "{name}");
    }
    let destructor = |declaration: &&ResolvedDeclaration| declaration.id.kind == "destructor";
    assert!(uses.declarations.iter().find(destructor).unwrap().analysed);
    let add = ResolvedUseTarget::Definition(definition_id("main.rue", "function", None, "add"));
    assert_eq!(
        uses.uses
            .iter()
            .filter(|resolved| resolved.target == add)
            .count(),
        2
    );
    assert!(
        uses.declarations
            .iter()
            .all(|declaration| !declaration.reached)
    );
    // Without a `main` there is no executable, and that is all that is wrong
    // with it.
    let executable = found.executable.iter().map(|error| &error.kind);
    assert!(matches!(
        executable.collect::<Vec<_>>()[..],
        [ErrorKind::NoMainFunction]
    ));
    assert!(found.tests.is_empty());
    let unreached = found.unreached.iter();
    let unreached = unreached.map(|(body, _)| body.as_ref().map(|body| &*body.name));
    assert_eq!(
        unreached.collect::<BTreeSet<_>>(),
        BTreeSet::from([Some("bad"), Some("worse")])
    );

    // Asking for the roots again gives what they reach, and their errors.
    let tests = [crate::RootSelection::Tests];
    let uses = session.resolved_uses(&options, &tests).unwrap();
    let mut declarations = uses.declarations.iter();
    assert!(declarations.all(|declaration| !declaration.analysed));
}

/// What `main` and a test reach, what neither does, and an error in each.
#[test]
fn resolved_uses_everywhere_tells_what_the_roots_reach() {
    const SOURCE: &str = r#"fn main() -> i32 { shared() + for_main() }
fn shared() -> i32 { 1 }
fn for_main() -> i32 { nope(1) }
fn for_test() -> i32 { nope(2) }
fn dead() -> i32 { deader() }
fn deader() -> i32 { nope(3) }
fn fine() -> i32 { shared() }
test "t" { @assert(shared() == for_test()); }
"#;
    let mut session = CompilerSession::new();
    let source = snapshot(&[(1, "/p/main.rue", "main.rue", SOURCE)], 1);
    publish_with_test_imports(&mut session, &source);
    let options = CompileOptions::default();
    let found = session.resolved_uses_everywhere(&options).unwrap();
    let line = |error: &crate::CompileError| {
        let span = error.span().expect("a place");
        SOURCE[..span.start as usize].lines().count()
    };
    let at = |errors: &crate::CompileErrors| errors.iter().map(line).collect::<Vec<_>>();
    assert_eq!(at(&found.executable), [3]);
    assert_eq!(at(&found.tests), [4]);
    let [(body, error)] = &found.unreached[..] else {
        panic!("{:?}", found.unreached);
    };
    assert_eq!((&*body.as_ref().unwrap().name, line(error)), ("deader", 6));
    let named = |wanted: fn(&ResolvedDeclaration) -> bool| {
        let declarations = found.uses.declarations.iter();
        let mut names = declarations
            .filter(|declaration| wanted(declaration))
            .map(|declaration| &*declaration.id.name)
            .collect::<Vec<_>>();
        names.sort();
        names
    };
    assert_eq!(
        named(|declaration| declaration.analysed),
        ["dead", "fine", "main", "shared", "t"]
    );
    assert_eq!(
        named(|declaration| declaration.reached),
        ["main", "shared", "t"]
    );

    // Facts of what no root reaches are asked for without a selection.
    let dead = SOURCE.find("deader()").unwrap() as u32;
    let facts = session.body_facts(&options, &[], &[(1, dead)]).unwrap();
    assert_eq!(facts.len(), 1);
}

/// The roots reach what they destroy, what is exported and what a bounded
/// function's own check is of, besides what they call.
#[test]
fn resolved_uses_everywhere_follows_more_than_calls() {
    const SOURCE: &str = r#"interface Sized { fn size(borrow self) -> i32; }
struct Outer { inner: Inner }
struct Inner { x: i32 }
struct Alone { x: i32 }
drop fn Outer(self) { of_outer(); }
drop fn Inner(self) { of_inner(); }
drop fn Alone(self) { of_alone(); }
fn of_outer() { nope(8); }
fn of_inner() { nope(9); }
fn of_alone() { nope(10); }
fn bounded(comptime T: Sized, borrow value: T) -> i32 { nope(11) }
pub extern "C" fn exported() -> i32 { nope(12) }
fn main() -> i32 { let outer = Outer { inner: Inner { x: 1 } }; 0 }
"#;
    let mut session = CompilerSession::new();
    let source = snapshot(&[(1, "/p/main.rue", "main.rue", SOURCE)], 1);
    publish_with_test_imports(&mut session, &source);
    let options = CompileOptions {
        preview_features: PreviewFeatures::from([PreviewFeature::CFfi, PreviewFeature::Interfaces]),
        ..CompileOptions::default()
    };
    let found = session.resolved_uses_everywhere(&options).unwrap();
    let line = |error: &crate::CompileError| {
        let span = error.span().expect("a place");
        SOURCE[..span.start as usize].lines().count()
    };
    let lines = found.executable.iter().map(line).collect::<BTreeSet<_>>();
    assert_eq!(lines, BTreeSet::from([8, 9, 11, 12]));
    let unreached = found.unreached.iter().map(|(_, error)| line(error));
    assert_eq!(unreached.collect::<Vec<_>>(), [10]);
}

#[test]
fn resolved_uses_reports_each_resolved_instruction_with_its_role() {
    let uses = executable_uses();
    let find = |target: &ResolvedUseTarget, role: ResolvedUseRole| {
        uses.uses
            .iter()
            .filter(|resolved| resolved.target == *target && resolved.role == role)
            .map(use_text)
            .collect::<Vec<_>>()
    };
    let pick = ResolvedUseTarget::Definition(definition_id("util.rue", "function", None, "pick"));
    assert_eq!(find(&pick, ResolvedUseRole::Call), ["util.pick(p.y, 3)"]);

    let p = definition_id("main.rue", "struct", None, "P");
    let x = ResolvedUseTarget::Field {
        owner: p.clone(),
        index: 0,
    };
    let y = ResolvedUseTarget::Field {
        owner: p.clone(),
        index: 1,
    };
    assert_eq!(
        find(
            &ResolvedUseTarget::Definition(p.clone()),
            ResolvedUseRole::StructLiteral
        ),
        ["P { x: 1, y: 2 }"]
    );
    assert_eq!(
        find(&x, ResolvedUseRole::FieldInit { position: 0 }),
        ["P { x: 1, y: 2 }"]
    );
    assert_eq!(
        find(&y, ResolvedUseRole::FieldInit { position: 1 }),
        ["P { x: 1, y: 2 }"]
    );
    assert_eq!(
        find(&y, ResolvedUseRole::FieldRead { position: 0, of: 1 }),
        ["p.y"]
    );
    assert_eq!(
        find(&x, ResolvedUseRole::FieldWrite { position: 0, of: 1 }).len(),
        1
    );
    // A nested place reports each field with its position along the path.
    assert_eq!(
        find(&x, ResolvedUseRole::FieldRead { position: 1, of: 2 }),
        ["w.p.x"]
    );

    let e = definition_id("main.rue", "enum", None, "E");
    let a = ResolvedUseTarget::Variant {
        owner: e.clone(),
        index: 0,
    };
    let b = ResolvedUseTarget::Variant {
        owner: e.clone(),
        index: 1,
    };
    assert_eq!(
        find(&b, ResolvedUseRole::VariantConstruction),
        ["E.B(w.p.x)"]
    );
    assert_eq!(
        find(&a, ResolvedUseRole::VariantPattern { arm: 0 }).len(),
        1
    );
    assert_eq!(
        find(&b, ResolvedUseRole::VariantPattern { arm: 1 }).len(),
        1
    );

    // A local's declaration and reads share one target; a parameter is
    // read through its index in its own body.
    let local = uses
        .uses
        .iter()
        .find(|resolved| {
            resolved.role == ResolvedUseRole::LocalDeclaration
                && use_text(resolved).starts_with("let mut p")
        })
        .expect("local declaration")
        .target
        .clone();
    assert!(matches!(local, ResolvedUseTarget::Local { .. }));
    assert!(
        uses.uses
            .iter()
            .any(|resolved| resolved.target == local && resolved.role == ResolvedUseRole::Read)
    );
    let reads = uses
        .uses
        .iter()
        .filter(|resolved| resolved.file == 2 && resolved.role == ResolvedUseRole::Read)
        .map(|resolved| (&resolved.target, use_text(resolved)))
        .collect::<Vec<_>>();
    assert!(
        matches!(
            reads.as_slice(),
            [
                (ResolvedUseTarget::Param { index: 0, .. }, "a"),
                (ResolvedUseTarget::Param { index: 1, .. }, "b"),
            ]
        ),
        "{reads:?}"
    );
}

/// `main` calls `f0` to `f19` and each test calls one of `g0` to `g19`, with
/// `first` the body of `f0`.
fn many_bodies_snapshot(first: &str) -> SourceSnapshot {
    let mut source = format!("fn f0() -> i32 {{ {first} }}\n");
    for index in 1..20 {
        source.push_str(&format!("fn f{index}() -> i32 {{ {index} }}\n"));
    }
    for index in 0..20 {
        source.push_str(&format!("fn g{index}() -> i32 {{ f1() + {index} }}\n"));
        source.push_str(&format!("test \"t{index}\" {{ let x = g{index}(); }}\n"));
    }
    let calls = (0..20).map(|index| format!("f{index}()"));
    source.push_str(&format!(
        "fn main() -> i32 {{ {} }}\n",
        calls.collect::<Vec<_>>().join(" + ")
    ));
    snapshot(&[(1, "/p/main.rue", "main.rue", &source)], 1)
}

#[test]
fn resolved_uses_of_both_selections_keep_the_bodies_an_edit_leaves_alone() {
    let options = CompileOptions::default();
    let both = [
        crate::RootSelection::Executable,
        crate::RootSelection::Tests,
    ];
    let names = (0..20)
        .flat_map(|index| [format!("f{index}"), format!("g{index}")])
        .collect::<Vec<_>>();
    let mut warm = CompilerSession::new();
    publish_with_test_imports(&mut warm, &many_bodies_snapshot("0"));
    warm.resolved_uses(&options, &both).unwrap();
    let before = warm.retained_body_transaction_origins_for_test(&names);
    publish_with_test_imports(&mut warm, &many_bodies_snapshot("f1()"));
    let uses = warm.resolved_uses(&options, &both).unwrap();
    let after = warm.retained_body_transaction_origins_for_test(&names);
    let changed = names
        .iter()
        .filter(|name| before.get(*name) != after.get(*name))
        .collect::<Vec<_>>();
    assert_eq!(changed, ["f0"]);

    let mut fresh = CompilerSession::new();
    publish_with_test_imports(&mut fresh, &many_bodies_snapshot("f1()"));
    assert_eq!(uses, fresh.resolved_uses(&options, &both).unwrap());
    // Both at once are what each alone reaches, and no test stays rooted.
    let calls = |uses: &ResolvedUses| {
        uses.uses
            .iter()
            .filter(|found| found.role == ResolvedUseRole::Call)
            .map(|found| (found.start, found.target.clone()))
            .collect::<BTreeSet<_>>()
    };
    let [executable, tests] =
        both.map(|selection| calls(&fresh.resolved_uses(&options, &[selection]).unwrap()));
    assert_eq!(executable.len(), 21);
    assert_eq!(tests.len(), 40);
    assert!(executable.is_disjoint(&tests));
    assert_eq!(calls(&uses), executable.union(&tests).cloned().collect());
}

/// A program whose declarations can each be changed away from what the rest
/// of it expects of them.
#[derive(Clone, Default)]
struct EditedProgram {
    /// Of each function: its body, and what is wrong with it.
    functions: [(u64, u64); 30],
    /// Of each struct, what is wrong with it.
    structs: [u64; 3],
}

impl EditedProgram {
    fn snapshot(&self) -> SourceSnapshot {
        let mut modules = [
            String::from(
                "const util = @import(\"util.rue\");\nconst S0 = util.S0;\nconst S1 = util.S1;\nconst S2 = util.S2;\n",
            ),
            String::from(
                "pub fn Box(comptime T: type) -> type { struct { v: T, fn get(borrow self) -> T { self.v } } }\n",
            ),
        ];
        for (index, wrong) in self.structs.iter().enumerate() {
            let fields = match wrong {
                1 => "x: i32",
                2 => "x: i32, y: bool",
                3 => "x: i32, y: i32, z: i32",
                4 => "y: i32, x: i32",
                _ => "x: i32, y: i32",
            };
            modules[1].push_str(&format!("pub struct S{index} {{ {fields} }}\n"));
        }
        // Each function calls earlier ones. The last are in the root.
        for (index, (body, wrong)) in self.functions.iter().enumerate() {
            let here = usize::from(index < 20);
            let call = |back: usize, value: &str| {
                let Some(callee) = index.checked_sub(back) else {
                    return value.to_owned();
                };
                let module = if callee < 20 && here == 0 {
                    "util."
                } else {
                    ""
                };
                format!("{module}f{callee}({value})")
            };
            let of = index % 3;
            let builder = if here == 0 { "util.Box" } else { "Box" };
            let (near, far) = (call(1, "a"), call(7, "a"));
            let value = match body % 6 {
                0 => format!("{near} + {body}"),
                1 => format!("let s = S{of} {{ x: a, y: {far} }}; s.x + s.y"),
                2 => format!("let B = {builder}(i32); let b = B {{ v: {near} }}; b.get() + {body}"),
                3 => format!(
                    "let s = S{of} {{ x: {body}, y: a }}; if s.x > 2 {{ {far} }} else {{ s.y }}"
                ),
                4 => format!("{near} + {far}"),
                _ => format!("a + {body}"),
            };
            let (name, params, result, value) = match wrong {
                1 => (format!("f{index}"), "a: i32, b: i32", "i32", value),
                2 => (
                    format!("f{index}"),
                    "a: i32",
                    "bool",
                    format!("let r: i32 = {{ {value} }}; r > 0"),
                ),
                3 => (format!("g{index}"), "a: i32", "i32", value),
                4 => (format!("f{index}"), "a: bool", "i32", "1".to_owned()),
                5 => (
                    format!("f{index}"),
                    "a: i32",
                    "i32",
                    "missing(a)".to_owned(),
                ),
                6 => continue,
                _ => (format!("f{index}"), "a: i32", "i32", value),
            };
            modules[here].push_str(&format!(
                "pub fn {name}({params}) -> {result} {{ {value} }}\n"
            ));
        }
        for index in 20..24 {
            modules[0].push_str(&format!("test \"t{index}\" {{ let x = f{index}(1); }}\n"));
        }
        modules[0].push_str("fn main() -> i32 { f29(1) + util.f3(2) }\n");
        snapshot(
            &[
                (1, "/p/main.rue", "main.rue", &modules[0]),
                (2, "/p/util.rue", "util.rue", &modules[1]),
            ],
            1,
        )
    }
}

/// A session that has seen every edit says of the last what a new one does:
/// also of an error far from the edit, as in a caller of a function whose
/// parameters changed, and of a program that is right again.
#[test]
fn resolved_uses_after_random_edits_are_those_of_a_new_session() {
    let options = CompileOptions::default();
    let both = [
        crate::RootSelection::Executable,
        crate::RootSelection::Tests,
    ];
    let observe = |session: &mut CompilerSession, program: &SourceSnapshot| {
        publish_with_test_imports(session, program);
        let mut found = vec![session.resolved_uses(&options, &both)];
        if found[0].is_err() {
            found.extend(both.map(|selection| session.resolved_uses(&options, &[selection])));
        }
        found
            .into_iter()
            .map(|found| found.map_err(|errors| format!("{errors:?}")))
            .collect::<Vec<_>>()
    };
    let (mut right, mut wrong, mut mixed) = (0, 0, 0);
    for seed in 1..=3_u64 {
        let mut state = seed;
        let mut random = |below: u64| {
            // splitmix64
            state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut mixed = state;
            mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            (mixed ^ (mixed >> 31)) % below
        };
        let mut program = EditedProgram::default();
        for function in &mut program.functions {
            function.0 = random(12);
        }
        let mut warm = CompilerSession::with_query_concurrency(4);
        for step in 0..40 {
            let at = random(30) as usize;
            match random(6) {
                // Every declaration is again as the others expect it.
                0 | 1 => {
                    program.functions.iter_mut().for_each(|one| one.1 = 0);
                    program.structs = [0; 3];
                }
                2 => program.functions[at].0 = random(12),
                3 => program.structs[at % 3] = random(5),
                _ => program.functions[at].1 = random(7),
            }
            let source = program.snapshot();
            let warm = observe(&mut warm, &source);
            let fresh = observe(&mut CompilerSession::new(), &source);
            assert!(
                warm == fresh,
                "seed {seed}, step {step}: {warm:#?}\n{fresh:#?}"
            );
            match fresh.as_slice() {
                [Ok(_)] => right += 1,
                [_, executable, tests] => {
                    wrong += 1;
                    mixed += usize::from(executable.is_ok() != tests.is_ok());
                }
                _ => unreachable!(),
            }
        }
    }
    assert!(
        right > 30 && wrong > 30 && mixed > 0,
        "{right} {wrong} {mixed}"
    );
}

/// A body that fails while the last closure's bodies are brought up to date,
/// many at a time, is reported as by a new session: also one that stops at a
/// limit or needs itself, and one that nothing reaches any more is not.
#[test]
fn resolved_uses_report_a_body_that_fails_ahead_of_its_closure() {
    let program = |changed: &[(&str, &str)]| {
        let mut source = String::from(
            "fn count(comptime n: i32) -> i32 { if n == 0 { 0 } else { 1 + count(n - 1) } }\n\
             fn same(comptime n: i32) -> i32 { n }\n\
             fn Of(comptime n: i32) -> type { struct { v: [i32; 4] } }\n\
             fn f0(a: i32) -> i32 { a + comptime { count(3) } }\n\
             fn f1(a: i32) -> i32 { a + comptime { same(3) } }\n\
             fn f2(a: i32) -> i32 { let T = Of(1); let t = T { v: [a, 2, 3, 4] }; t.v[0] }\n",
        );
        for index in 3..16 {
            source.push_str(&format!("fn f{index}(a: i32) -> i32 {{ a + {index} }}\n"));
        }
        source.push_str("test \"t\" { let x = f9(1); }\n");
        source.push_str("fn main() -> i32 { let mut x = 0; x = x + f0(1) + f1(1) + f2(1)");
        for index in (3..16).filter(|index| *index != 9) {
            source.push_str(&format!(" + f{index}(1)"));
        }
        source.push_str("; x }\n");
        for (from, to) in changed {
            assert_eq!(source.matches(from).count(), 1, "{from}");
            source = source.replace(from, to);
        }
        snapshot(&[(1, "/p/main.rue", "main.rue", &source)], 1)
    };
    let endless = (
        "if n == 0 { 0 } else { 1 + count(n - 1) }",
        "1 + count(n + 1)",
    );
    let itself = ("-> i32 { n }", "-> i32 { same(n) }");
    let types = ("type { struct { v: [i32; 4] } }", "type { Of(n + 1) }");
    let wrong = ("a + 5 }", "a + true }");
    let gone = (" + f5(1)", "");
    let tested = ("a + 9 }", "missing(a) }");
    let cases: [(&[(&str, &str)], [Option<&str>; 2]); 9] = [
        (&[endless], [Some("maximum nesting depth"), None]),
        (&[itself], [Some("depends on its own result"), None]),
        (&[itself, wrong], [Some("depends on its own result"), None]),
        (&[types], [Some("Of"), None]),
        (&[types, endless, itself], [Some("Of"), None]),
        (&[wrong], [Some("TypeMismatch"), None]),
        // `f5` is as wrong as before, and nothing calls it.
        (&[wrong, gone], [None, None]),
        (&[tested], [None, Some("missing")]),
        (&[wrong, tested], [Some("TypeMismatch"), Some("missing")]),
    ];
    // Each is seen after a program that is right, the bodies of which are
    // then asked for, and after the one before it.
    let right = cases.iter().map(|_| (&[][..], [None, None]));
    let cases = cases
        .into_iter()
        .chain(right.zip(cases).flat_map(|(right, wrong)| [right, wrong]));
    let options = CompileOptions::default();
    let both = [
        crate::RootSelection::Executable,
        crate::RootSelection::Tests,
    ];
    let mut warm = CompilerSession::with_query_concurrency(4);
    for (changed, wanted) in cases {
        let source = program(changed);
        let mut fresh = CompilerSession::new();
        publish_with_test_imports(&mut warm, &source);
        publish_with_test_imports(&mut fresh, &source);
        for selection in [&both[..], &both[..1], &both[1..]] {
            let [warm, fresh] = [&mut warm, &mut fresh].map(|session| {
                session
                    .resolved_uses(&options, selection)
                    .map_err(|errors| format!("{errors:?}"))
            });
            assert!(
                warm == fresh,
                "{changed:?} {selection:?}: {warm:#?}\n{fresh:#?}"
            );
            let wanted = both.iter().zip(wanted);
            let mut wanted =
                wanted.filter_map(|(one, wanted)| wanted.filter(|_| selection.contains(one)));
            match (wanted.next(), warm) {
                (None, Ok(_)) => {}
                (Some(wanted), Err(errors)) if errors.contains(wanted) => {}
                (wanted, found) => panic!("{changed:?} {selection:?}: {wanted:?}, {found:#?}"),
            }
        }
    }
}

#[test]
fn resolved_uses_fails_when_a_selected_root_is_rejected() {
    let mut session = CompilerSession::new();
    publish_with_test_imports(&mut session, &resolved_uses_snapshot());
    let options = CompileOptions::default();
    assert!(
        session
            .resolved_uses(&options, &[crate::RootSelection::Tests])
            .is_err()
    );
    assert!(
        session
            .resolved_uses(
                &options,
                &[
                    crate::RootSelection::Executable,
                    crate::RootSelection::Tests
                ]
            )
            .is_err()
    );
    assert!(
        session
            .resolved_uses(&options, &[crate::RootSelection::Executable])
            .is_ok()
    );
}
