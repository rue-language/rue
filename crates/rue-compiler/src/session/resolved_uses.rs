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
    pub(super) fn from_key(key: &crate::StableDefinitionKey) -> Self {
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
    /// in the same place, so `a.b.c` reports `b` at 0 and `c` at 1. `of` is how
    /// many the place has: what is in front of them may be a place of its own,
    /// as in `f().b.c`, where each field is read by itself.
    FieldRead {
        position: u32,
        of: u32,
    },
    FieldWrite {
        position: u32,
        of: u32,
    },
    /// The `position`-th field initializer of a struct literal, in source
    /// order.
    FieldInit {
        position: u32,
    },
    VariantConstruction,
    /// The variant arm `arm` of a `match` tests, in arm order.
    VariantPattern {
        arm: u32,
    },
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

/// The resolved structure of a written type, as far as tools can map it back
/// onto its syntax: named declarations, and the arrays, pointers, slices and
/// function types around them, and the compiler's own types. Everything else is
/// `Other`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolvedTypeShape {
    Named(ResolvedDefinitionId),
    Array(Box<ResolvedTypeShape>),
    Pointer(Box<ResolvedTypeShape>),
    Slice(Box<ResolvedTypeShape>),
    Function(Vec<ResolvedTypeShape>, Box<ResolvedTypeShape>),
    /// A type a generic produced, such as `ArrayBuf(Demand)`: its type
    /// arguments in order.
    Generic(Vec<ResolvedTypeShape>),
    /// A type the compiler defines, which holds nothing: a number, `bool`,
    /// `()`, `type`, a string view or a built-in enum, under any spelling.
    Builtin,
    /// A type parameter, or a generated type without type arguments.
    Other,
}

impl ResolvedTypeShape {
    fn from_type(ty: &crate::durable_semantics::DurableType) -> Self {
        use rue_air::SemanticImportType as T;
        match ty {
            T::Nominal(key) => Self::Named(ResolvedDefinitionId::from_key(key)),
            T::Array { element, .. } => Self::Array(Box::new(Self::from_type(element))),
            T::PtrConst(element) | T::PtrMut(element) => {
                Self::Pointer(Box::new(Self::from_type(element)))
            }
            T::Slice { element, .. } => Self::Slice(Box::new(Self::from_type(element))),
            T::Function { params, result } => Self::Function(
                params
                    .iter()
                    .map(|(_, param)| Self::from_type(param))
                    .collect(),
                Box::new(Self::from_type(result)),
            ),
            T::AnonymousNominal(key) => Self::from_anonymous(key),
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
            | T::BuiltinNominal { .. } => Self::Builtin,
            T::Module(_) | T::GenericParameter(_) => Self::Other,
        }
    }

    fn from_anonymous(
        key: &rue_air::AnonymousNominalKey<crate::StableDefinitionKey, crate::ModuleId>,
    ) -> Self {
        match key.producer_arguments() {
            Some(arguments) if !arguments.types.is_empty() => {
                Self::Generic(arguments.types.iter().map(Self::from_instance).collect())
            }
            _ => Self::Other,
        }
    }

    fn from_instance(
        ty: &rue_air::TypeInstanceKey<crate::StableDefinitionKey, crate::ModuleId>,
    ) -> Self {
        use rue_air::TypeInstanceKey as I;
        match ty {
            I::Nominal(rue_air::NominalInstanceKey::Named(key)) => {
                Self::Named(ResolvedDefinitionId::from_key(key))
            }
            I::Nominal(rue_air::NominalInstanceKey::Anonymous(key)) => Self::from_anonymous(key),
            I::Array { element, .. } => Self::Array(Box::new(Self::from_instance(element))),
            I::Slice { element, .. } => Self::Slice(Box::new(Self::from_instance(element))),
            I::PtrConst(element) | I::PtrMut(element) => {
                Self::Pointer(Box::new(Self::from_instance(element)))
            }
            _ => Self::Other,
        }
    }

    /// Whether a declaration of the program is in it.
    pub fn names_anything(&self) -> bool {
        match self {
            Self::Named(_) => true,
            Self::Array(inner) | Self::Pointer(inner) | Self::Slice(inner) => {
                inner.names_anything()
            }
            Self::Function(params, result) => {
                params.iter().any(Self::names_anything) || result.names_anything()
            }
            Self::Generic(arguments) => arguments.iter().any(Self::names_anything),
            Self::Builtin | Self::Other => false,
        }
    }
}

/// Where in a declaration a resolved type is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedTypeSlot {
    /// Parameter `index`, counting written parameters other than `self`.
    Parameter(u32),
    Result,
    /// Field `index` of a struct, in declaration order.
    Field(u32),
    /// Payload position `position` of variant `variant` of an enum.
    VariantPayload {
        variant: u32,
        position: u32,
    },
    /// The written type of a constant.
    Const,
    /// The value of a type-valued constant (`const Ids = ArrayBuf(Id);`).
    ConstValue,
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
    /// Whether the executable or a test reaches one that was: an analysis of
    /// every function has others.
    pub reached: bool,
    /// For a module binding (`const m = @import("m.rue")`), the logical path
    /// of the module it binds.
    pub imports: Option<Arc<str>>,
    /// The resolved types the declaration's signature, fields or payloads
    /// spell, for the slots whose type is known.
    pub types: Vec<(ResolvedTypeSlot, ResolvedTypeShape)>,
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
    /// The resolved type of each local declaration (`let`), keyed by the
    /// declaration instruction's file and range.
    pub local_types: Vec<(u32, u32, u32, ResolvedTypeShape)>,
}

/// The resolved uses of every function of a program that can be analysed, and
/// the errors in the others, by what reaches them.
#[derive(Debug, Clone, Default)]
pub struct ResolvedUsesEverywhere {
    pub uses: ResolvedUses,
    /// Why the executable does not compile: the errors in what `main` and the
    /// exports reach, or that there is no such `main`.
    pub executable: CompileErrors,
    pub tests: CompileErrors,
    /// The errors in what neither reaches, each with the function it is in
    /// where that is a declaration.
    pub unreached: Vec<(Option<ResolvedDefinitionId>, crate::CompileError)>,
}

/// What a rooted request starts from besides its selection's own roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MoreRoots {
    None,
    /// An executable request starts from every test too, and so reads the
    /// bodies that either selection reaches. One body closure is retained at
    /// a time, so asking for the two in turn would drop the first one's bodies
    /// each time and analyse them again after every edit.
    Tests,
    /// Every test and the body of every function that the program's own
    /// modules declare, as far as it can be analysed by itself: without
    /// `comptime` arguments. The bodies that have errors stand beside the
    /// others.
    Functions,
}

#[derive(Default)]
struct Collector {
    modules: BTreeMap<u32, ResolvedModule>,
    declarations: BTreeMap<ResolvedDefinitionId, ResolvedDeclaration>,
    bodies: BTreeMap<ResolvedBody, u32>,
    uses: BTreeSet<ResolvedUse>,
    local_types: BTreeMap<(u32, u32, u32), ResolvedTypeShape>,
}

impl Collector {
    fn finish(self) -> ResolvedUses {
        let mut bodies = vec![None; self.bodies.len()];
        for (body, index) in self.bodies {
            bodies[index as usize] = Some(body);
        }
        ResolvedUses {
            modules: self.modules.into_values().collect(),
            declarations: self.declarations.into_values().collect(),
            bodies: bodies
                .into_iter()
                .map(|body| body.expect("dense"))
                .collect(),
            uses: self.uses.into_iter().collect(),
            local_types: self
                .local_types
                .into_iter()
                .map(|((file, start, end), shape)| (file, start, end, shape))
                .collect(),
        }
    }
}

impl CompilerSession {
    /// Resolved uses of the analysis rooted by each of `selections` over the
    /// current revision, merged. A selection whose analysis is rejected fails
    /// the whole request with its diagnostics. The executable and the tests
    /// together are one analysis, which the next revision reuses whole.
    pub(crate) fn resolved_uses(
        &mut self,
        options: &CompileOptions,
        selections: &[crate::RootSelection],
    ) -> Result<ResolvedUses, CompileErrors> {
        let mut collector = Collector::default();
        let cancellation = rue_query::CancellationToken::new();
        for graph in self.rooted_body_graphs(options, selections, &cancellation)? {
            self.collect_resolved_uses(&graph, &cancellation, &|_| true, &mut collector)?;
        }
        Ok(collector.finish())
    }

    /// Resolved uses of the executable, the tests and every other function that
    /// can be analysed by itself, and the errors in the bodies that have some,
    /// whose uses are absent. It fails on an error that no body has, since
    /// what it stops is not known.
    pub(crate) fn resolved_uses_everywhere(
        &mut self,
        options: &CompileOptions,
    ) -> Result<ResolvedUsesEverywhere, CompileErrors> {
        const TEST: crate::StableDefinitionKind = crate::StableDefinitionKind::Test;
        let cancellation = rue_query::CancellationToken::new();
        let (graph, no_executable) = self.body_graph_everywhere(options, &cancellation)?;
        let exports = graph.c_export_roots.iter().map(|export| &export.key);
        let exports = exports.collect::<BTreeSet<_>>();
        let executable =
            graph.reached_from(|key| graph.main.as_ref() == Some(key) || exports.contains(key));
        let tests = graph.reached_from(|key| key.kind() == TEST);
        let mut collector = Collector::default();
        let reached = |instance: &_| executable.contains(instance) || tests.contains(instance);
        self.collect_resolved_uses(&graph, &cancellation, &reached, &mut collector)?;
        let errors_in = |wanted: &dyn Fn(&crate::FunctionInstanceKey) -> bool| {
            let errors = graph.body_errors.iter();
            let errors = errors.filter(|(body, _)| body.as_ref().is_some_and(wanted));
            let errors = errors.map(|(_, error)| error.clone());
            CompileErrors::from(super::rooted_projections::distinct_diagnostics(errors))
        };
        Ok(ResolvedUsesEverywhere {
            executable: no_executable
                .unwrap_or_else(|| errors_in(&|body| executable.contains(body))),
            tests: errors_in(&|body| tests.contains(body)),
            unreached: graph
                .body_errors
                .iter()
                .filter_map(|(body, error)| Some((body.as_ref()?, error)))
                .filter(|(body, _)| !reached(body))
                .map(|(body, error)| {
                    let key = crate::semantic_identity::function_base_definition(body);
                    (key.map(ResolvedDefinitionId::from_key), error.clone())
                })
                .collect(),
            uses: collector.finish(),
        })
    }

    /// One body graph of the executable, the tests and every other function;
    /// and why it is without an executable, where the program has none.
    pub(super) fn body_graph_everywhere(
        &mut self,
        options: &CompileOptions,
        cancellation: &rue_query::CancellationToken,
    ) -> Result<(RootedBodyGraph, Option<CompileErrors>), CompileErrors> {
        let mut graph = |selection| {
            let mut options = options.clone();
            options.root_selection = selection;
            self.more_roots = MoreRoots::Functions;
            let graph = self.rooted_body_graph_with_cancellation(&options, cancellation.clone());
            self.more_roots = MoreRoots::None;
            graph.map_err(|control| {
                super::rooted_projections::semantic_control_errors("resolved uses", control)
            })
        };
        match graph(crate::RootSelection::Executable) {
            Ok(graph) => Ok((graph, None)),
            Err(errors) => Ok((graph(crate::RootSelection::Tests)?, Some(errors))),
        }
    }

    /// The body graph of each of `selections`, or one of the executable and
    /// the tests together.
    pub(super) fn rooted_body_graphs(
        &mut self,
        options: &CompileOptions,
        selections: &[crate::RootSelection],
        cancellation: &rue_query::CancellationToken,
    ) -> Result<Vec<RootedBodyGraph>, CompileErrors> {
        use crate::RootSelection::{Executable, Tests};
        let both = selections.contains(&Executable) && selections.contains(&Tests);
        let mut graphs = Vec::new();
        for selection in selections {
            if both && *selection == Tests {
                continue;
            }
            let mut options = options.clone();
            options.root_selection = *selection;
            if both && *selection == Executable {
                self.more_roots = MoreRoots::Tests;
            }
            let graph = self.rooted_body_graph_with_cancellation(&options, cancellation.clone());
            self.more_roots = MoreRoots::None;
            graphs.push(graph.map_err(|control| {
                super::rooted_projections::semantic_control_errors("resolved uses", control)
            })?);
        }
        Ok(graphs)
    }

    /// Where the body `key` is written.
    pub(super) fn body_locator(
        &self,
        graph: &RootedBodyGraph,
        key: &crate::body_query::BodyQueryKey,
        cancellation: &rue_query::CancellationToken,
    ) -> Result<Option<crate::body_query::BodySourceLocator>, CompileErrors> {
        let locator = self
            .queries
            .revisioned
            .body_source_basis_projection(graph.revision, key.clone(), cancellation.clone())
            .map_err(|abort| {
                CompileErrors::from(crate::CompileError::without_span(
                    crate::ErrorKind::InternalError(format!(
                        "resolved uses: body locator query aborted: {abort:?}"
                    )),
                ))
            })?;
        Ok(match locator.outcome() {
            rue_query::QueryOutcome::Success(locator) => locator.as_ref().cloned(),
            _ => None,
        })
    }

    fn collect_resolved_uses(
        &self,
        graph: &RootedBodyGraph,
        cancellation: &rue_query::CancellationToken,
        reached: &dyn Fn(&crate::FunctionInstanceKey) -> bool,
        out: &mut Collector,
    ) -> Result<(), CompileErrors> {
        let modules = graph
            .modules
            .iter()
            .map(|module| (module.module_id().clone(), module))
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
                    reached: false,
                    types: declaration_types(&declaration.payload),
                    imports: match &declaration.payload {
                        crate::durable_semantics::DurableDeclarationPayload::ModuleBinding {
                            target,
                        } => Some(Arc::from(target.logical_path())),
                        _ => None,
                    },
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
            let Some(locator) = self.body_locator(graph, &closure_body.key, cancellation)? else {
                continue;
            };
            let semantic = body.semantic();
            let owner = match body.as_ref() {
                crate::body_query::CanonicalBody::Ordinary { owner, .. } => Some(owner.clone()),
                crate::body_query::CanonicalBody::Anonymous { .. } => None,
                crate::body_query::CanonicalBody::Specialization { identity, .. } => {
                    Some(identity.base.clone())
                }
            };
            if let Some(owner) = &owner
                && let Some(declaration) = out
                    .declarations
                    .get_mut(&ResolvedDefinitionId::from_key(owner))
            {
                declaration.analysed = true;
                declaration.reached |= reached(&closure_body.key.instance);
            }
            let (base, end) = body.source_range(&locator);
            let resolved_body = ResolvedBody {
                owner: owner.as_ref().map(ResolvedDefinitionId::from_key),
                file: locator.file_id.0,
                start: base,
                end,
            };
            let next = out.bodies.len() as u32;
            let body_index = *out.bodies.entry(resolved_body).or_insert(next);
            collect_body_uses(semantic, locator.file_id.0, base, body_index, &mut out.uses);
            for inst in semantic.instructions.iter() {
                if let rue_air::SemanticBodyInstData::Alloc { init, .. } = &inst.data
                    && let Some(init) = semantic.instructions.get(*init as usize)
                {
                    let shape = ResolvedTypeShape::from_type(&init.ty);
                    if shape.names_anything() {
                        out.local_types.insert(
                            (
                                locator.file_id.0,
                                base + inst.anchor.start,
                                base + inst.anchor.end,
                            ),
                            shape,
                        );
                    }
                }
            }
        }
        Ok(())
    }
}

fn declaration_types(
    payload: &crate::durable_semantics::DurableDeclarationPayload,
) -> Vec<(ResolvedTypeSlot, ResolvedTypeShape)> {
    use crate::durable_semantics::DurableDeclarationPayload as P;
    let mut types = Vec::new();
    let mut push = |slot, ty: &crate::durable_semantics::DurableType| {
        let shape = ResolvedTypeShape::from_type(ty);
        if shape != ResolvedTypeShape::Other {
            types.push((slot, shape));
        }
    };
    match payload {
        P::Callable {
            parameters, result, ..
        } => {
            for (index, parameter) in parameters.iter().enumerate() {
                push(ResolvedTypeSlot::Parameter(index as u32), &parameter.ty);
            }
            push(ResolvedTypeSlot::Result, result);
        }
        P::Struct { fields, .. } => {
            for (index, (_, ty)) in fields.iter().enumerate() {
                push(ResolvedTypeSlot::Field(index as u32), ty);
            }
        }
        P::Enum { variants, .. } => {
            for (variant, (_, payload)) in variants.iter().enumerate() {
                for (position, ty) in payload.iter().enumerate() {
                    push(
                        ResolvedTypeSlot::VariantPayload {
                            variant: variant as u32,
                            position: position as u32,
                        },
                        ty,
                    );
                }
            }
        }
        P::Const { ty, value } => {
            push(ResolvedTypeSlot::Const, ty);
            if let rue_air::SemanticImportConstValue::Type(value) = value {
                push(ResolvedTypeSlot::ConstValue, value);
            }
        }
        P::ModuleBinding { .. } | P::Destructor => {}
    }
    types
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
            D::Match { arms, .. } => {
                for (arm, case) in arms.iter().enumerate() {
                    if let rue_air::SemanticBodyPattern::EnumVariant {
                        enum_key: rue_air::NominalInstanceKey::Named(key),
                        variant_index,
                    } = &case.pattern
                    {
                        push(
                            anchor,
                            ResolvedUseTarget::Variant {
                                owner: ResolvedDefinitionId::from_key(key),
                                index: *variant_index,
                            },
                            ResolvedUseRole::VariantPattern { arm: arm as u32 },
                        );
                    }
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
                let field = |projection: &&rue_air::SemanticBodyProjection<_, _>| {
                    matches!(projection, rue_air::SemanticBodyProjection::Field { .. })
                };
                let of = place.projections.iter().filter(field).count() as u32;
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
                            ResolvedUseRole::FieldWrite { position, of }
                        } else {
                            ResolvedUseRole::FieldRead { position, of }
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
