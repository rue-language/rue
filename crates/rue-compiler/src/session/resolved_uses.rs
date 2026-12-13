//! Resolved name uses of one rooted analysis, for tools (ADR-0099 P3).
//!
//! This is a projection of the canonical rooted body graph, not a second
//! resolver: every use it reports is an instruction of an analysed body
//! (`CanonicalBody`) whose target the semantic analysis already resolved, and
//! every declaration site comes from the parser's declaration locator for the
//! declaration's stable key. Nothing here resolves a name.
//!
//! What it cannot report is as important as what it can. Sema records a
//! resolved target, with a source anchor, only for calls, function
//! references, struct literals, field places, enum-variant construction,
//! locals and parameters. Named constants are inlined, module bindings leave no
//! instruction, type names live only inside types, and match-arm patterns have
//! no anchor; uses of those kinds are absent. Bodies the rooted request did not
//! reach are not analysed, so their uses are absent too; the declarations list
//! says which bodies were analysed so a consumer can report the rest.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::rooted_artifacts::RootedBodyGraph;
use crate::{CompileErrors, CompileOptions, CompilerSession};

/// A declaration's stable identity: its module's logical path, its kind, the
/// type that owns it (for methods, associated functions and destructors), and
/// its name.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResolvedDefinitionId {
    pub module: Arc<str>,
    /// One of `function`, `struct`, `enum`, `const`, `module`, `destructor`,
    /// `method`, `associated-function` or `test`.
    pub kind: &'static str,
    pub owner: Option<Arc<str>>,
    pub name: Arc<str>,
}

impl ResolvedDefinitionId {
    fn from_key(key: &crate::StableDefinitionKey) -> Self {
        Self {
            module: Arc::from(key.module().logical_path()),
            kind: match key.kind() {
                crate::StableDefinitionKind::Function => "function",
                crate::StableDefinitionKind::Struct => "struct",
                crate::StableDefinitionKind::Enum => "enum",
                crate::StableDefinitionKind::ValueConst => "const",
                crate::StableDefinitionKind::ModuleBinding => "module",
                crate::StableDefinitionKind::Destructor => "destructor",
                crate::StableDefinitionKind::Method => "method",
                crate::StableDefinitionKind::AssociatedFunction => "associated-function",
                crate::StableDefinitionKind::Test => "test",
            },
            owner: key.owner().map(|owner| Arc::from(owner.name())),
            name: Arc::from(key.name()),
        }
    }
}

/// What a resolved use refers to.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResolvedUseTarget {
    /// A function, method, associated function, struct or enum.
    Definition(ResolvedDefinitionId),
    /// Field `index`, in declaration order, of the struct `owner`.
    Field {
        owner: ResolvedDefinitionId,
        index: u32,
    },
    /// Variant `index`, in declaration order, of the enum `owner`.
    Variant {
        owner: ResolvedDefinitionId,
        index: u32,
    },
    /// Local `slot` of analysed body `body` (an index into
    /// [`ResolvedUses::bodies`]).
    Local { body: u32, slot: u32 },
    /// Parameter slot `index` of analysed body `body`.
    Param { body: u32, index: u32 },
}

/// How a use refers to its target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResolvedUseRole {
    Call,
    FunctionReference,
    StructLiteral,
    /// A field projection. `position` counts the field projections before it
    /// in the same place expression, so `a.b.c` reports `b` at 0 and `c` at 1.
    FieldRead {
        position: u32,
    },
    FieldWrite {
        position: u32,
    },
    /// The `position`-th field initializer of a struct literal, in source
    /// order.
    FieldInit {
        position: u32,
    },
    VariantConstruction,
    LocalDeclaration,
    Read,
    Write,
}

/// One resolved use. The range is the source range of the instruction that
/// carries it, which is the whole expression (a call's range covers its
/// arguments); a consumer narrows it to the name token with the syntax tree.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResolvedUse {
    /// The module's `FileId` number in this revision.
    pub file: u32,
    pub start: u32,
    pub end: u32,
    pub target: ResolvedUseTarget,
    pub role: ResolvedUseRole,
}

/// One analysed body. Specializations of one generic share the generic's
/// source and therefore one entry.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ResolvedBody {
    pub owner: Option<ResolvedDefinitionId>,
    /// The module's `FileId` number in this revision.
    pub file: u32,
    pub start: u32,
    pub end: u32,
}

/// One declaration of the program and where it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedDeclaration {
    pub id: ResolvedDefinitionId,
    pub is_public: bool,
    /// The declaration's file and full source range, when the parser's
    /// locator has one for this key.
    pub location: Option<(u32, u32, u32)>,
    /// Whether at least one body of this declaration was analysed.
    pub analysed: bool,
}

/// One module of the program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModule {
    /// The module's `FileId` number in this revision.
    pub file: u32,
    pub logical_path: Arc<str>,
    pub physical_path: Arc<str>,
    pub is_standard_library: bool,
}

/// The resolved uses of one or more rooted analyses of one source revision.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedUses {
    pub modules: Vec<ResolvedModule>,
    pub declarations: Vec<ResolvedDeclaration>,
    pub bodies: Vec<ResolvedBody>,
    /// Sorted and free of duplicates.
    pub uses: Vec<ResolvedUse>,
}

#[derive(Default)]
struct Collector {
    modules: BTreeMap<u32, ResolvedModule>,
    declarations: BTreeMap<ResolvedDefinitionId, ResolvedDeclaration>,
    bodies: BTreeMap<ResolvedBody, u32>,
    uses: BTreeSet<ResolvedUse>,
}

impl CompilerSession {
    /// Resolved uses of the analysis rooted by each of `selections` over the
    /// current revision, merged. A selection whose analysis is rejected fails
    /// the whole request with its diagnostics.
    pub(crate) fn resolved_uses(
        &mut self,
        options: &CompileOptions,
        selections: &[crate::RootSelection],
    ) -> Result<ResolvedUses, CompileErrors> {
        let mut collector = Collector::default();
        for selection in selections {
            let mut options = options.clone();
            options.root_selection = *selection;
            let cancellation = rue_query::CancellationToken::new();
            let graph = self
                .rooted_body_graph_with_cancellation(&options, cancellation.clone())
                .map_err(|control| {
                    super::rooted_projections::semantic_control_errors("resolved uses", control)
                })?;
            self.collect_resolved_uses(&graph, &cancellation, &mut collector)?;
        }
        let mut bodies = vec![None; collector.bodies.len()];
        for (body, index) in collector.bodies {
            bodies[index as usize] = Some(body);
        }
        Ok(ResolvedUses {
            modules: collector.modules.into_values().collect(),
            declarations: collector.declarations.into_values().collect(),
            bodies: bodies
                .into_iter()
                .map(|body| body.expect("dense"))
                .collect(),
            uses: collector.uses.into_iter().collect(),
        })
    }

    fn collect_resolved_uses(
        &self,
        graph: &RootedBodyGraph,
        cancellation: &rue_query::CancellationToken,
        out: &mut Collector,
    ) -> Result<(), CompileErrors> {
        let modules = graph
            .modules
            .iter()
            .map(|module| (module.module_id().clone(), module))
            .collect::<BTreeMap<_, _>>();
        let modules_by_file = graph
            .modules
            .iter()
            .map(|module| (module.file_id().0, module))
            .collect::<BTreeMap<_, _>>();
        for module in graph.modules.iter() {
            out.modules
                .entry(module.file_id().0)
                .or_insert_with(|| ResolvedModule {
                    file: module.file_id().0,
                    logical_path: Arc::from(module.module_id().logical_path()),
                    physical_path: Arc::from(module.physical_path()),
                    is_standard_library: module.module_id().is_trusted_standard_library(),
                });
        }
        for declaration in graph.declarations.iter() {
            let id = ResolvedDefinitionId::from_key(&declaration.key);
            if out.declarations.contains_key(&id) {
                continue;
            }
            let location = crate::revisioned_query_database::declaration_candidate_for_stable_key(
                &declaration.key,
            )
            .and_then(|candidate| {
                let module = modules.get(declaration.key.module())?;
                let span = module
                    .definitions()
                    .declaration_locator(&candidate)?
                    .declaration_span;
                Some((module.file_id().0, span.start, span.end))
            });
            out.declarations.insert(
                id.clone(),
                ResolvedDeclaration {
                    id,
                    is_public: declaration.is_public,
                    location,
                    analysed: false,
                },
            );
        }

        for closure_body in graph.closure.bodies.iter() {
            let rue_query::QueryOutcome::Success(bundle) = closure_body.bundle.outcome() else {
                continue;
            };
            let crate::body_query::BodyTransaction::Success { body, .. } = &bundle.transaction
            else {
                continue;
            };
            if crate::skolem::instance_is_skolem_check(&closure_body.key.instance) {
                continue;
            }
            let locator = self
                .queries
                .revisioned
                .body_source_basis_projection(
                    graph.revision,
                    closure_body.key.clone(),
                    cancellation.clone(),
                )
                .map_err(|abort| {
                    CompileErrors::from(crate::CompileError::without_span(
                        crate::ErrorKind::InternalError(format!(
                            "resolved uses: body locator query aborted: {abort:?}"
                        )),
                    ))
                })?;
            let rue_query::QueryOutcome::Success(locator) = locator.outcome() else {
                continue;
            };
            let Some(locator) = locator.as_ref() else {
                continue;
            };
            // Anchors are relative to the body they were exported from. An
            // anonymous member's body is a fragment of its producer, which
            // the locator describes, so its own anchor is the extra offset.
            let (semantic, anchor_base, owner) = match body.as_ref() {
                crate::body_query::CanonicalBody::Ordinary { owner, body } => {
                    (body, 0, Some(owner.clone()))
                }
                crate::body_query::CanonicalBody::Anonymous {
                    body, body_anchor, ..
                } => (body, body_anchor.start, None),
                crate::body_query::CanonicalBody::Specialization { identity, body, .. } => {
                    (body, 0, Some(identity.base.clone()))
                }
            };
            if let Some(owner) = &owner
                && let Some(declaration) = out
                    .declarations
                    .get_mut(&ResolvedDefinitionId::from_key(owner))
            {
                declaration.analysed = true;
            }
            let origin = match body.as_ref() {
                crate::body_query::CanonicalBody::Anonymous { .. } => locator.body_start,
                _ => modules_by_file
                    .get(&locator.file_id.0)
                    .map_or(locator.body_start, |module| {
                        semantic_anchor_origin(module, locator.body_start, locator.body_end)
                    }),
            };
            let base = origin + anchor_base;
            let resolved_body = ResolvedBody {
                owner: owner.as_ref().map(ResolvedDefinitionId::from_key),
                file: locator.file_id.0,
                start: base,
                end: match body.as_ref() {
                    crate::body_query::CanonicalBody::Anonymous { body_anchor, .. } => {
                        locator.body_start + body_anchor.end
                    }
                    _ => locator.body_end,
                },
            };
            let next = out.bodies.len() as u32;
            let body_index = *out.bodies.entry(resolved_body).or_insert(next);
            collect_body_uses(semantic, locator.file_id.0, base, body_index, &mut out.uses);
        }
        Ok(())
    }
}

/// Where a body's instruction anchors are measured from.
///
/// Anchors are relative to the span of the body's RIR instruction, and AstGen
/// lowers a block with no statements to its tail expression alone
/// (`gen_block_contents`), so for `{ if c { a } else { b } }` the anchors
/// start at `if`, not at the brace the body locator records. This mirrors
/// that rule over the module's syntax tree.
fn semantic_anchor_origin(
    module: &crate::parsed_modules::ParsedModule,
    body_start: u32,
    body_end: u32,
) -> u32 {
    use rue_parser::syntax::{SyntaxElement, SyntaxKind};
    let Some(tree) = module.ast().syntax.tree() else {
        return body_start;
    };
    let Some(block) = tree.covering_node(body_start..body_end) else {
        return body_start;
    };
    if block.kind() != SyntaxKind::Block || block.text_range() != (body_start..body_end) {
        return body_start;
    }
    let mut children = block.children().filter_map(|child| match child {
        SyntaxElement::Node(node) => Some(node),
        SyntaxElement::Token(_) => None,
    });
    match (children.next(), children.next()) {
        (Some(tail), None)
            if !matches!(
                tail.kind(),
                SyntaxKind::Let
                    | SyntaxKind::Assign
                    | SyntaxKind::ExprStatement
                    | SyntaxKind::ErrorStatement
            ) =>
        {
            tail.text_range().start
        }
        _ => body_start,
    }
}

fn collect_body_uses(
    body: &rue_air::SemanticBody<crate::StableDefinitionKey, crate::ModuleId>,
    file: u32,
    base: u32,
    body_index: u32,
    out: &mut BTreeSet<ResolvedUse>,
) {
    use rue_air::SemanticBodyInstData as D;
    let mut push =
        |anchor: rue_air::SemanticBodyAnchor, target: ResolvedUseTarget, role: ResolvedUseRole| {
            out.insert(ResolvedUse {
                file,
                start: base + anchor.start,
                end: base + anchor.end,
                target,
                role,
            });
        };
    let definition = |key: &crate::StableDefinitionKey| {
        ResolvedUseTarget::Definition(ResolvedDefinitionId::from_key(key))
    };
    for inst in body.instructions.iter() {
        let anchor = inst.anchor;
        match &inst.data {
            D::Call { function, .. } | D::AccessorCall { function, .. } => {
                if let Some(key) = crate::semantic_identity::function_base_definition(function) {
                    push(anchor, definition(key), ResolvedUseRole::Call);
                }
            }
            D::CallSpecialized { identity, .. } => {
                push(anchor, definition(&identity.base), ResolvedUseRole::Call);
            }
            D::FnRef { function } => {
                if let Some(key) = crate::semantic_identity::function_base_definition(function) {
                    push(anchor, definition(key), ResolvedUseRole::FunctionReference);
                }
            }
            D::StructInit {
                struct_key,
                source_order,
                ..
            } => {
                if let rue_air::NominalInstanceKey::Named(key) = struct_key {
                    push(anchor, definition(key), ResolvedUseRole::StructLiteral);
                    // `source_order[i]` is the field the literal's i-th
                    // initializer names.
                    for (position, field_index) in source_order.iter().enumerate() {
                        push(
                            anchor,
                            ResolvedUseTarget::Field {
                                owner: ResolvedDefinitionId::from_key(key),
                                index: *field_index,
                            },
                            ResolvedUseRole::FieldInit {
                                position: position as u32,
                            },
                        );
                    }
                }
            }
            D::EnumVariant {
                enum_key,
                variant_index,
                ..
            } => {
                if let rue_air::NominalInstanceKey::Named(key) = enum_key {
                    push(
                        anchor,
                        ResolvedUseTarget::Variant {
                            owner: ResolvedDefinitionId::from_key(key),
                            index: *variant_index,
                        },
                        ResolvedUseRole::VariantConstruction,
                    );
                }
            }
            D::Alloc { slot, .. } => push(
                anchor,
                ResolvedUseTarget::Local {
                    body: body_index,
                    slot: *slot,
                },
                ResolvedUseRole::LocalDeclaration,
            ),
            D::Load { slot } => push(
                anchor,
                ResolvedUseTarget::Local {
                    body: body_index,
                    slot: *slot,
                },
                ResolvedUseRole::Read,
            ),
            D::Store { slot, .. } => push(
                anchor,
                ResolvedUseTarget::Local {
                    body: body_index,
                    slot: *slot,
                },
                ResolvedUseRole::Write,
            ),
            D::Param { index } => push(
                anchor,
                ResolvedUseTarget::Param {
                    body: body_index,
                    index: *index,
                },
                ResolvedUseRole::Read,
            ),
            D::ParamStore { param_slot, .. } => push(
                anchor,
                ResolvedUseTarget::Param {
                    body: body_index,
                    index: *param_slot,
                },
                ResolvedUseRole::Write,
            ),
            D::PlaceRead { place } | D::PlaceWrite { place, .. } => {
                let write = matches!(inst.data, D::PlaceWrite { .. });
                let Some(place) = body.places.get(*place as usize) else {
                    continue;
                };
                match place.base {
                    rue_air::AirPlaceBase::Local(slot) => push(
                        anchor,
                        ResolvedUseTarget::Local {
                            body: body_index,
                            slot,
                        },
                        if write && place.projections.is_empty() {
                            ResolvedUseRole::Write
                        } else {
                            ResolvedUseRole::Read
                        },
                    ),
                    rue_air::AirPlaceBase::Param(index) => push(
                        anchor,
                        ResolvedUseTarget::Param {
                            body: body_index,
                            index,
                        },
                        if write && place.projections.is_empty() {
                            ResolvedUseRole::Write
                        } else {
                            ResolvedUseRole::Read
                        },
                    ),
                    _ => {}
                }
                // `position` counts every field projection, named or not, so
                // it lines up with the `.name` segments of the expression.
                let last = place.projections.len().saturating_sub(1);
                let mut position = 0u32;
                for (index, projection) in place.projections.iter().enumerate() {
                    let rue_air::SemanticBodyProjection::Field {
                        struct_key,
                        field_index,
                    } = projection
                    else {
                        continue;
                    };
                    if let rue_air::NominalInstanceKey::Named(key) = struct_key {
                        let role = if write && index == last {
                            ResolvedUseRole::FieldWrite { position }
                        } else {
                            ResolvedUseRole::FieldRead { position }
                        };
                        push(
                            anchor,
                            ResolvedUseTarget::Field {
                                owner: ResolvedDefinitionId::from_key(key),
                                index: *field_index,
                            },
                            role,
                        );
                    }
                    position += 1;
                }
            }
            _ => {}
        }
    }
}
