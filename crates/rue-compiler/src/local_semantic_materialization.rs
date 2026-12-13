//! Canonical body to body-local AIR materialization.
//!
//! This adapter joins one query-owned body with exact declaration, anonymous
//! nominal, nominal-metadata, callable-symbol, and module facts. It deliberately
//! owns no retained state: request-local lookup preparation is discarded after
//! CFG keys are assembled, the returned AIR carries its issuing pool/interner,
//! and the temporary import epoch is consumed by the request. Target and preview
//! configuration are absent because relocation of already-analyzed AIR is
//! configuration-neutral; they remain part of the downstream CFG query key.

use rue_air::{CanonicalAggregateKind, Node};
use std::hash::Hash;
use std::sync::Arc;

// Request-scoped selection maps keyed by stable identities. Typed equality
// stays authoritative, so the hasher is only a bucket selector; fact selection
// rebuilds these for every body on the fresh-compile path.
use ahash::{AHashMap, AHashSet};

use crate::durable_semantics::{
    DurableAnonymousNominal, DurableAnonymousNominalShape, DurableDeclarationPayload,
    DurableDeclarationSemantic,
};
use crate::retained_charge::RetainedCharge;
use crate::{FunctionInstanceKey, ModuleId, StableDefinitionKey, StableDefinitionKind};

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LocalCallableFact {
    pub(crate) identity: FunctionInstanceKey,
    pub(crate) symbol: Arc<str>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct LocalFactSelectionIndexWork {
    pub(crate) declarations_scanned: usize,
    pub(crate) anonymous_nominals_scanned: usize,
    pub(crate) type_nodes_scanned: usize,
}

/// Immutable lookup substrate derived with one semantic-nucleus projection.
///
/// Reachability and every CFG input reuse this index over exact query-owned
/// facts. It is never semantic or query authority: selected facts are still
/// cloned into each exact CFG memo key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SharedDeclarationFactIndex {
    declarations: AHashMap<StableDefinitionKey, usize>,
    destructors: Vec<Option<usize>>,
    slice_sources: AHashMap<Arc<str>, crate::TypeInstanceKey>,
}

impl SharedDeclarationFactIndex {
    pub(crate) fn new(declarations: &[DurableDeclarationSemantic]) -> Self {
        let mut declaration_index = AHashMap::with_capacity(declarations.len());
        let mut destructors = vec![None; declarations.len()];
        let named_types = declarations
            .iter()
            .enumerate()
            .map(|(index, declaration)| {
                (
                    (
                        declaration.key.module(),
                        declaration.key.kind(),
                        declaration.key.name(),
                    ),
                    index,
                )
            })
            .collect::<AHashMap<_, _>>();
        let mut slice_sources = AHashMap::new();
        let mut work = LocalFactSelectionIndexWork::default();
        for (index, declaration) in declarations.iter().enumerate() {
            match &declaration.payload {
                DurableDeclarationPayload::Callable {
                    parameters, result, ..
                } => {
                    for parameter in parameters.iter() {
                        collect_slice_sources(&parameter.ty, &mut slice_sources, &mut work);
                    }
                    collect_slice_sources(result, &mut slice_sources, &mut work);
                }
                DurableDeclarationPayload::Struct { fields, .. } => {
                    for (_, ty) in fields.iter() {
                        collect_slice_sources(ty, &mut slice_sources, &mut work);
                    }
                }
                DurableDeclarationPayload::Enum { variants, .. } => {
                    for (_, fields) in variants.iter() {
                        for ty in fields.iter() {
                            collect_slice_sources(ty, &mut slice_sources, &mut work);
                        }
                    }
                }
                DurableDeclarationPayload::Const { ty, .. } => {
                    collect_slice_sources(ty, &mut slice_sources, &mut work);
                }
                _ => {}
            }
            if matches!(declaration.payload, DurableDeclarationPayload::Destructor)
                && let Some(owner) = declaration.key.owner()
                && let Some(&owner_index) =
                    named_types.get(&(owner.module(), owner.kind(), owner.name()))
            {
                destructors[owner_index] = Some(index);
            }
            declaration_index.insert(declaration.key.clone(), index);
        }
        Self {
            declarations: declaration_index,
            destructors,
            slice_sources,
        }
    }

    pub(crate) fn declaration<'facts>(
        &self,
        declarations: &'facts [DurableDeclarationSemantic],
        key: &StableDefinitionKey,
    ) -> Option<&'facts DurableDeclarationSemantic> {
        self.declarations
            .get(key)
            .and_then(|&index| declarations.get(index))
    }

    fn destructor<'facts>(
        &self,
        declarations: &'facts [DurableDeclarationSemantic],
        owner: &StableDefinitionKey,
    ) -> Option<&'facts DurableDeclarationSemantic> {
        let owner_index = *self.declarations.get(owner)?;
        let destructor_index = *self.destructors.get(owner_index)?.as_ref()?;
        declarations.get(destructor_index)
    }
}

pub(crate) struct LocalFactSelectionIndex<'facts> {
    declarations: &'facts [DurableDeclarationSemantic],
    shared: &'facts SharedDeclarationFactIndex,
    anonymous: AHashMap<crate::AnonymousNominalKey, &'facts DurableAnonymousNominal>,
}

impl<'facts> LocalFactSelectionIndex<'facts> {
    pub(crate) fn new(
        shared: &'facts SharedDeclarationFactIndex,
        declarations: &'facts [DurableDeclarationSemantic],
        anonymous_nominals: &'facts [DurableAnonymousNominal],
    ) -> Result<(Self, LocalFactSelectionIndexWork), LocalFactSelectionFailure> {
        let mut work = LocalFactSelectionIndexWork::default();
        let mut anonymous = AHashMap::with_capacity(anonymous_nominals.len());
        for nominal in anonymous_nominals {
            work.anonymous_nominals_scanned += 1;
            let identity = nominal.identity.with_canonical_producer().into_owned();
            match anonymous.entry(identity.clone()) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(nominal);
                }
                std::collections::hash_map::Entry::Occupied(entry)
                    if entry.get().with_canonical_identity()
                        == nominal.with_canonical_identity() => {}
                std::collections::hash_map::Entry::Occupied(_) => {
                    return Err(LocalFactSelectionFailure::ConflictingAnonymous(identity));
                }
            }
        }
        Ok((
            Self {
                declarations,
                shared,
                anonymous,
            },
            work,
        ))
    }

    fn declaration(&self, key: &StableDefinitionKey) -> Option<&'facts DurableDeclarationSemantic> {
        self.shared.declaration(self.declarations, key)
    }

    fn destructor(
        &self,
        owner: &StableDefinitionKey,
    ) -> Option<&'facts DurableDeclarationSemantic> {
        self.shared.destructor(self.declarations, owner)
    }

    /// The declared shape of a nominal type, named or anonymous.
    fn nominal_shape(&self, ty: &crate::TypeInstanceKey) -> Option<NominalShape<'facts>> {
        match ty {
            crate::TypeInstanceKey::Nominal(crate::NominalInstanceKey::Named(key)) => {
                match &self.declaration(key)?.payload {
                    DurableDeclarationPayload::Struct { fields, .. } => {
                        Some(NominalShape::Struct(fields.to_vec()))
                    }
                    DurableDeclarationPayload::Enum { variants, .. } => Some(NominalShape::Enum(
                        variants
                            .iter()
                            .map(|(name, fields)| (name.clone(), fields.to_vec()))
                            .collect(),
                    )),
                    _ => None,
                }
            }
            crate::TypeInstanceKey::Nominal(crate::NominalInstanceKey::Anonymous(key)) => {
                let canonical = key.with_canonical_producer().into_owned();
                match &self.anonymous.get(&canonical)?.shape {
                    DurableAnonymousNominalShape::Struct { fields, .. } => {
                        Some(NominalShape::Struct(fields.to_vec()))
                    }
                    DurableAnonymousNominalShape::Enum { variants } => Some(NominalShape::Enum(
                        variants
                            .iter()
                            .map(|(name, fields)| (name.clone(), fields.to_vec()))
                            .collect(),
                    )),
                }
            }
            _ => None,
        }
    }
}

/// The declared shape of one nominal, in the vocabulary the printer planner
/// reads. Named and anonymous nominals carry the same information behind two
/// different fact shapes; this is where the two meet.
enum NominalShape<'facts> {
    Struct(Vec<(Arc<str>, crate::durable_semantics::DurableType)>),
    Enum(Vec<(Arc<str>, Vec<crate::durable_semantics::DurableType>)>),
    #[allow(dead_code)]
    Never(std::marker::PhantomData<&'facts ()>),
}

impl crate::error_printer::ErrorPrinterTypes for LocalFactSelectionIndex<'_> {
    fn struct_fields(
        &self,
        ty: &crate::TypeInstanceKey,
    ) -> Option<Vec<(Arc<str>, crate::durable_semantics::DurableType)>> {
        match self.nominal_shape(ty)? {
            NominalShape::Struct(fields) => Some(fields),
            _ => None,
        }
    }

    fn enum_variants(
        &self,
        ty: &crate::TypeInstanceKey,
    ) -> Option<Vec<(Arc<str>, Vec<crate::durable_semantics::DurableType>)>> {
        match self.nominal_shape(ty)? {
            NominalShape::Enum(variants) => Some(variants),
            _ => None,
        }
    }

    fn lang_item(&self, ty: &crate::TypeInstanceKey) -> Option<rue_air::LangItem> {
        let crate::TypeInstanceKey::Nominal(crate::NominalInstanceKey::Named(key)) = ty else {
            return None;
        };
        // The same provenance gate `select_materialization_facts` applies when
        // it publishes nominal metadata: a language item is a trusted
        // standard-library nominal, never a same-named user struct.
        (key.kind() == StableDefinitionKind::Struct && key.module().is_trusted_standard_library())
            .then(|| {
                rue_air::LangItem::from_standard_library_nominal(key.module().as_str(), key.name())
            })
            .flatten()
    }

    fn std_container(&self, ty: &crate::TypeInstanceKey) -> Option<rue_air::StdContainer> {
        // A standard container is an anonymous struct minted by a std type
        // function, so the identity to gate on is the *producer's*, reached
        // through the same trusted-provenance boundary a language item uses.
        let crate::TypeInstanceKey::Nominal(crate::NominalInstanceKey::Anonymous(key)) = ty else {
            return None;
        };
        if key.kind != rue_air::AnonymousNominalKind::Struct {
            return None;
        }
        let crate::StableProducerId::Function(function) = &key.producer else {
            return None;
        };
        let definition = crate::semantic_identity::function_base_definition(function)?;
        if !definition.module().is_trusted_standard_library() {
            return None;
        }
        rue_air::StdContainer::from_standard_library_type_function(
            definition.module().as_str(),
            definition.name(),
        )
    }

    fn type_name(&self, ty: &crate::TypeInstanceKey) -> Arc<str> {
        Arc::from(crate::durable_comptime::durable_type_diagnostic_name(
            &crate::semantic_identity::semantic_type_from_instance(ty),
        ))
    }
}

impl RetainedCharge for SharedDeclarationFactIndex {
    fn retained_charge(&self) -> u64 {
        self.declarations
            .retained_charge()
            .saturating_add(self.destructors.retained_charge())
            .saturating_add(self.slice_sources.retained_charge())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct LocalMaterializationIndexes {
    destructors:
        std::collections::BTreeMap<(ModuleId, StableDefinitionKind, Arc<str>), FunctionInstanceKey>,
    nominal_metadata: std::collections::BTreeMap<StableDefinitionKey, Option<rue_air::LangItem>>,
    has_ambiguous_named_destructor: bool,
    has_duplicate_nominal_metadata: bool,
}

impl LocalMaterializationIndexes {
    pub(crate) fn new(
        declarations: &[DurableDeclarationSemantic],
        nominal_metadata: &[LocalNominalMetadataFact],
    ) -> Self {
        let mut indexes = Self::default();
        for candidate in declarations {
            if !matches!(candidate.payload, DurableDeclarationPayload::Destructor) {
                continue;
            }
            let Some(owner) = candidate.key.owner() else {
                continue;
            };
            if indexes
                .destructors
                .insert(
                    (
                        owner.module().clone(),
                        owner.kind(),
                        Arc::<str>::from(owner.name()),
                    ),
                    FunctionInstanceKey::Definition(candidate.key.clone()),
                )
                .is_some()
            {
                indexes.has_ambiguous_named_destructor = true;
            }
        }
        for fact in nominal_metadata {
            if indexes
                .nominal_metadata
                .insert(fact.identity().clone(), fact.lang_item())
                .is_some()
            {
                indexes.has_duplicate_nominal_metadata = true;
            }
        }
        indexes
    }

    fn destructor(&self, owner: &StableDefinitionKey) -> Option<FunctionInstanceKey> {
        self.destructors
            .get(&(
                owner.module().clone(),
                owner.kind(),
                Arc::<str>::from(owner.name()),
            ))
            .cloned()
    }

    fn nominal_metadata(
        &self,
        identity: &StableDefinitionKey,
    ) -> Option<Option<rue_air::LangItem>> {
        self.nominal_metadata.get(identity).copied()
    }
}

impl RetainedCharge for LocalMaterializationIndexes {
    fn retained_charge(&self) -> u64 {
        self.destructors
            .values()
            .map(RetainedCharge::retained_charge)
            .sum::<u64>()
            .saturating_add(
                (self.destructors.len()
                    * std::mem::size_of::<(
                        (ModuleId, StableDefinitionKind, Arc<str>),
                        FunctionInstanceKey,
                    )>()) as u64,
            )
            .saturating_add(
                self.nominal_metadata
                    .keys()
                    .map(RetainedCharge::retained_charge)
                    .sum::<u64>(),
            )
            .saturating_add(
                (self.nominal_metadata.len() * std::mem::size_of::<Option<rue_air::LangItem>>())
                    as u64,
            )
    }
}

fn collect_slice_sources(
    ty: &crate::durable_semantics::DurableType,
    output: &mut AHashMap<Arc<str>, crate::TypeInstanceKey>,
    work: &mut LocalFactSelectionIndexWork,
) {
    use rue_air::SemanticImportType as T;
    work.type_nodes_scanned += 1;
    match ty {
        T::Slice { element, name } => {
            output.insert(
                name.clone(),
                crate::TypeInstanceKey::Slice {
                    element: Node::new(crate::semantic_identity::type_instance_from_semantic(
                        element,
                    )),
                    name: name.clone(),
                },
            );
            collect_slice_sources(element, output, work);
        }
        T::Array { element, .. } | T::PtrConst(element) | T::PtrMut(element) => {
            collect_slice_sources(element, output, work)
        }
        T::Function { params, result } => {
            for (_, ty) in params.iter() {
                collect_slice_sources(ty, output, work);
            }
            collect_slice_sources(result, output, work);
        }
        _ => {}
    }
}

/// Exact classification projected from the selected nominal's query-owned
/// lookup/index fact. `None` is meaningful: every supplied named nominal has a
/// record, so omission cannot silently strip compiler-recognized metadata.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LocalNominalMetadataFact {
    identity: StableDefinitionKey,
    lang_item: Option<rue_air::LangItem>,
}

impl LocalNominalMetadataFact {
    pub(crate) fn new(identity: StableDefinitionKey, lang_item: Option<rue_air::LangItem>) -> Self {
        Self {
            identity,
            lang_item,
        }
    }

    pub(crate) fn identity(&self) -> &StableDefinitionKey {
        &self.identity
    }

    pub(crate) fn lang_item(&self) -> Option<rue_air::LangItem> {
        self.lang_item
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocalMaterializationFacts {
    pub(crate) declarations: Arc<[DurableDeclarationSemantic]>,
    pub(crate) anonymous_nominals: Arc<[DurableAnonymousNominal]>,
    pub(crate) callables: Arc<[LocalCallableFact]>,
    pub(crate) nominal_metadata: Arc<[LocalNominalMetadataFact]>,
    pub(crate) modules: Arc<[ModuleId]>,
    pub(crate) builtin_nominals: Arc<[LocalBuiltinNominalRequest]>,
    /// Exact stable types that must exist in this local epoch even when they
    /// originate in an accessor body that will be mandatorily spliced here.
    pub(crate) required_types: Arc<[crate::durable_semantics::DurableType]>,
    pub(crate) indexes: Arc<LocalMaterializationIndexes>,
}

/// Shares equal immutable slices across the fact closures of one CFG-input
/// selection pass.
///
/// `select_materialization_facts` builds a fresh closure per body: seven
/// `Arc` slices plus an index derived from two of them. Whole closures never
/// repeat — every closure seeds its own callable identity, so each is unique
/// by construction — but the slices inside them repeat heavily, because they
/// are the transitive nominal universe a body reaches rather than anything
/// about the body. On the maintained Lattice workload, across 1,280
/// selections, `declarations` and `nominal_metadata` repeat 1,150 times each
/// and `anonymous_nominals` 1,234 times.
///
/// So the sharing is per slice, not per closure. Each slice is interned by
/// exact content in its existing deterministic order, so a shared slice is
/// indistinguishable from the one each body would have built alone.
///
/// The tables are request-local and bounded by the number of distinct slices
/// one pass selects. They are deliberately neither a process-global arena nor
/// a whole-program store — nothing here outlives the selection that produced
/// it, so an edit cannot find a stale slice to reuse.
#[derive(Default)]
pub(crate) struct LocalMaterializationFactInterner {
    declarations: SliceInterner<DurableDeclarationSemantic>,
    anonymous_nominals: SliceInterner<DurableAnonymousNominal>,
    callables: SliceInterner<LocalCallableFact>,
    nominal_metadata: SliceInterner<LocalNominalMetadataFact>,
    modules: SliceInterner<ModuleId>,
    builtin_nominals: SliceInterner<LocalBuiltinNominalRequest>,
    required_types: SliceInterner<crate::durable_semantics::DurableType>,
    /// Indexes keyed by the identity of the two interned slices they are
    /// derived from. Once those slices are shared, pointer identity is an
    /// exact key: equal content is the same allocation.
    indexes: AHashMap<(usize, usize), Arc<LocalMaterializationIndexes>>,
    /// Closures selected, slices newly allocated, and slice requests served
    /// from a slice an earlier selection already built.
    pub(crate) selections: usize,
    pub(crate) allocated: usize,
    pub(crate) reused: usize,
}

/// One slice kind's request-local content table.
///
/// Bucketed by content hash; a bucket resolves collisions by exact
/// comparison, so a hash collision costs one comparison rather than sharing
/// two slices that merely hash alike.
struct SliceInterner<T> {
    buckets: AHashMap<u64, Vec<Arc<[T]>>>,
}

impl<T> Default for SliceInterner<T> {
    fn default() -> Self {
        Self {
            buckets: AHashMap::new(),
        }
    }
}

impl<T: Clone + Eq + Hash> SliceInterner<T> {
    /// Share `values` with an equal slice from an earlier selection, or adopt
    /// it as the shared copy. Returns whether the slice was reused.
    fn intern(&mut self, values: Vec<T>) -> (Arc<[T]>, bool) {
        use std::hash::Hasher;
        // Bucket selector only: the scan below compares slice contents, so a
        // collision costs one extra comparison rather than sharing a wrong
        // slice. SipHash over every selected fact slice was measurable on the
        // fresh-compile materialization path.
        let mut hasher = rue_query::StableHasher::new();
        values.hash(&mut hasher);
        let bucket = self.buckets.entry(hasher.finish()).or_default();
        if let Some(shared) = bucket
            .iter()
            .find(|candidate| candidate.as_ref() == values.as_slice())
        {
            return (Arc::clone(shared), true);
        }
        let shared: Arc<[T]> = values.into();
        bucket.push(Arc::clone(&shared));
        (shared, false)
    }
}

impl LocalMaterializationFactInterner {
    /// Assemble one closure, sharing every slice that an earlier selection in
    /// this pass already built.
    ///
    /// The index is derived from `declarations` and `nominal_metadata` alone,
    /// so two closures sharing both share the index too — which also skips
    /// rebuilding it, the part of assembly that walks the declarations again.
    #[allow(clippy::too_many_arguments)]
    fn assemble(
        &mut self,
        declarations: Vec<DurableDeclarationSemantic>,
        anonymous_nominals: Vec<DurableAnonymousNominal>,
        callables: Vec<LocalCallableFact>,
        nominal_metadata: Vec<LocalNominalMetadataFact>,
        modules: Vec<ModuleId>,
        builtin_nominals: Vec<LocalBuiltinNominalRequest>,
        required_types: Vec<crate::durable_semantics::DurableType>,
    ) -> LocalMaterializationFacts {
        self.selections += 1;
        let mut account = |reused: bool| {
            if reused {
                self.reused += 1;
            } else {
                self.allocated += 1;
            }
        };

        let (declarations, hit) = self.declarations.intern(declarations);
        account(hit);
        let (nominal_metadata, hit) = self.nominal_metadata.intern(nominal_metadata);
        account(hit);
        let (anonymous_nominals, hit) = self.anonymous_nominals.intern(anonymous_nominals);
        account(hit);
        let (callables, hit) = self.callables.intern(callables);
        account(hit);
        let (modules, hit) = self.modules.intern(modules);
        account(hit);
        let (builtin_nominals, hit) = self.builtin_nominals.intern(builtin_nominals);
        account(hit);
        let (required_types, hit) = self.required_types.intern(required_types);
        account(hit);

        let index_key = (
            Arc::as_ptr(&declarations).cast::<()>() as usize,
            Arc::as_ptr(&nominal_metadata).cast::<()>() as usize,
        );
        let indexes = match self.indexes.get(&index_key) {
            Some(indexes) => {
                self.reused += 1;
                Arc::clone(indexes)
            }
            None => {
                self.allocated += 1;
                let indexes = Arc::new(LocalMaterializationIndexes::new(
                    &declarations,
                    &nominal_metadata,
                ));
                self.indexes.insert(index_key, Arc::clone(&indexes));
                indexes
            }
        };

        LocalMaterializationFacts {
            indexes,
            declarations,
            anonymous_nominals,
            callables,
            nominal_metadata,
            modules,
            builtin_nominals,
            required_types,
        }
    }
}

impl LocalMaterializationFacts {
    pub(crate) fn union<'a>(facts: impl IntoIterator<Item = &'a Self>) -> Self {
        fn extend_unique<'a, T: Clone + Eq + Hash>(
            destination: &mut Vec<T>,
            seen: &mut AHashSet<&'a T>,
            source: &'a [T],
        ) {
            for value in source {
                if seen.insert(value) {
                    destination.push(value.clone());
                }
            }
        }

        let mut declarations = Vec::new();
        let mut seen_declarations = AHashSet::new();
        let mut anonymous_nominals = Vec::new();
        let mut seen_anonymous_nominals = AHashSet::new();
        let mut callables = Vec::new();
        let mut seen_callables = AHashSet::new();
        let mut nominal_metadata = Vec::new();
        let mut seen_nominal_metadata = AHashSet::new();
        let mut modules = Vec::new();
        let mut seen_modules = AHashSet::new();
        let mut builtin_nominals = Vec::new();
        let mut seen_builtin_nominals = AHashSet::new();
        let mut required_types = Vec::new();
        let mut seen_required_types = AHashSet::new();
        for facts in facts {
            extend_unique(
                &mut declarations,
                &mut seen_declarations,
                &facts.declarations,
            );
            extend_unique(
                &mut anonymous_nominals,
                &mut seen_anonymous_nominals,
                &facts.anonymous_nominals,
            );
            extend_unique(&mut callables, &mut seen_callables, &facts.callables);
            extend_unique(
                &mut nominal_metadata,
                &mut seen_nominal_metadata,
                &facts.nominal_metadata,
            );
            extend_unique(&mut modules, &mut seen_modules, &facts.modules);
            extend_unique(
                &mut builtin_nominals,
                &mut seen_builtin_nominals,
                &facts.builtin_nominals,
            );
            extend_unique(
                &mut required_types,
                &mut seen_required_types,
                &facts.required_types,
            );
        }
        let declarations: Arc<[DurableDeclarationSemantic]> = declarations.into();
        let nominal_metadata: Arc<[LocalNominalMetadataFact]> = nominal_metadata.into();
        Self {
            indexes: Arc::new(LocalMaterializationIndexes::new(
                &declarations,
                &nominal_metadata,
            )),
            declarations,
            anonymous_nominals: anonymous_nominals.into(),
            callables: callables.into(),
            nominal_metadata,
            modules: modules.into(),
            builtin_nominals: builtin_nominals.into(),
            required_types: required_types.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct LocalBuiltinNominalRequest {
    pub(crate) kind: crate::AnonymousNominalKind,
    pub(crate) name: Arc<str>,
    pub(crate) query_ty: crate::TypeInstanceKey,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalBuiltinNominalFact {
    pub(crate) request: LocalBuiltinNominalRequest,
    pub(crate) facts: crate::type_queries::TypeFacts,
}

impl RetainedCharge for LocalCallableFact {
    fn retained_charge(&self) -> u64 {
        self.identity
            .retained_charge()
            .saturating_add(self.symbol.retained_charge())
    }
}

impl RetainedCharge for LocalNominalMetadataFact {
    fn retained_charge(&self) -> u64 {
        self.identity.retained_charge()
    }
}

impl RetainedCharge for LocalBuiltinNominalRequest {
    fn retained_charge(&self) -> u64 {
        self.name
            .retained_charge()
            .saturating_add(self.query_ty.retained_charge())
    }
}

impl RetainedCharge for LocalMaterializationFacts {
    fn retained_charge(&self) -> u64 {
        self.declarations
            .retained_charge()
            .saturating_add(self.anonymous_nominals.retained_charge())
            .saturating_add(self.callables.retained_charge())
            .saturating_add(self.nominal_metadata.retained_charge())
            .saturating_add(self.modules.retained_charge())
            .saturating_add(self.builtin_nominals.retained_charge())
            .saturating_add(self.required_types.retained_charge())
            .saturating_add(self.indexes.retained_charge())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalFactSelectionFailure {
    MissingNamed(StableDefinitionKey),
    MissingAnonymous(crate::AnonymousNominalKey),
    ConflictingAnonymous(crate::AnonymousNominalKey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LocalMaterializationFailure {
    InvalidSpecializationIdentity,
    DuplicateNominalMetadata,
    MissingNominalMetadata,
    ExtraNominalMetadata,
    AmbiguousNamedDestructor,
    Import(rue_air::SemanticImportFailure),
    Body(rue_air::SemanticBodyImportFailure),
}

impl From<rue_air::SemanticImportFailure> for LocalMaterializationFailure {
    fn from(value: rue_air::SemanticImportFailure) -> Self {
        Self::Import(value)
    }
}

impl From<rue_air::SemanticBodyImportFailure> for LocalMaterializationFailure {
    fn from(value: rue_air::SemanticBodyImportFailure) -> Self {
        Self::Body(value)
    }
}

pub(crate) type LocalSemanticMaterialization =
    rue_air::SemanticLocalMaterialization<StableDefinitionKey, ModuleId>;

fn callable_kind_for_identity(identity: &FunctionInstanceKey) -> rue_air::AnalyzedCallableKind {
    match crate::semantic_identity::function_specialization_base(identity) {
        FunctionInstanceKey::Definition(key) if key.kind() == StableDefinitionKind::Destructor => {
            rue_air::AnalyzedCallableKind::Destructor
        }
        FunctionInstanceKey::AnonymousMember { member, .. }
            if member.kind == crate::AnonymousMemberKind::Destructor =>
        {
            rue_air::AnalyzedCallableKind::Destructor
        }
        FunctionInstanceKey::DropGlue(_) => rue_air::AnalyzedCallableKind::DropGlue,
        _ => rue_air::AnalyzedCallableKind::Ordinary,
    }
}

pub(crate) fn fallback_callable_symbol(identity: &FunctionInstanceKey) -> Arc<str> {
    if let Some(symbol) = crate::semantic_identity::anonymous_member_source_symbol(identity) {
        return Arc::from(symbol);
    }
    let encoded = crate::StableSymbolEncoder::encode(&crate::StableSymbolId::Callable(
        crate::StableCallableId::Function(identity.clone()),
    ));
    if callable_kind_for_identity(identity) == rue_air::AnalyzedCallableKind::Destructor {
        Arc::from(rue_air::live_symbols::member_callable_name(
            &encoded, "__drop", true,
        ))
    } else {
        Arc::from(encoded)
    }
}

/// Reconstruct the canonical live AIR symbol for a rooted callable.
///
/// The durable graph retains the declaration, owner, and specialization facts
/// that whole-program analysis uses for presentation names. A rooted local
/// epoch projects those names here while the CFG codegen domain continues to
/// own the separate stable machine-symbol encoding.
pub(crate) fn rooted_callable_symbol(identity: &FunctionInstanceKey) -> Arc<str> {
    live_callable_symbol(identity)
        .map(Arc::from)
        .unwrap_or_else(|| fallback_callable_symbol(identity))
}

fn live_callable_symbol(identity: &FunctionInstanceKey) -> Option<String> {
    match identity {
        FunctionInstanceKey::Definition(definition) => match definition.kind() {
            StableDefinitionKind::Function => {
                let module = rue_air::live_symbols::module_symbol_component(
                    definition.module().logical_path(),
                );
                Some(format!("__rue_fn_{module}__{}", definition.name()))
            }
            StableDefinitionKind::Destructor
            | StableDefinitionKind::Method
            | StableDefinitionKind::AssociatedFunction => {
                let owner = crate::semantic_identity::named_type_source_symbol(definition.owner()?);
                let (has_self, member) = match definition.kind() {
                    StableDefinitionKind::Destructor => (true, "__drop"),
                    StableDefinitionKind::Method => (true, definition.name()),
                    StableDefinitionKind::AssociatedFunction => (false, definition.name()),
                    _ => unreachable!(),
                };
                Some(rue_air::live_symbols::member_callable_name(
                    &owner, member, has_self,
                ))
            }
            // A test declaration's linker symbol is
            // `__rue_test_{module}__{digest}` (ADR-0083 §1): the same mangled
            // module component a function uses, then the 32-hex fixed-seed
            // FNV-1a digest of the test's NAME. The raw name is never embedded
            // — it is a string literal and may contain spaces, punctuation, or
            // any other Unicode a symbol may not carry — and the digest is a
            // function of the name's bytes alone, so it is identical across
            // warm, fresh, and differently scheduled compiles. The exact test
            // identity, not the digest, stays the semantic authority; this only
            // decides how the symbol is spelled.
            StableDefinitionKind::Test => {
                let module = rue_air::live_symbols::module_symbol_component(
                    definition.module().logical_path(),
                );
                let digest =
                    rue_air::stable_digest::stable_test_name_digest_component(definition.name());
                Some(format!("__rue_test_{module}__{digest}"))
            }
            _ => None,
        },
        // A specialization's rooted symbol appends one `.`-separated segment per
        // canonical argument, spelled from the argument's CONTENT.
        //
        // `specialize::mangle_specialized_name` spells the same shape inside
        // one body analysis, but from live pool handles (`struct3`), and this
        // side has no pool: a rooted callable is named from durable identities
        // alone, and a handle's numeric value is scheduling-dependent once one
        // interner and one pool are shared across a revision's bodies
        // (ADR-0076). The two spellings never have to meet — a call site's live
        // name reaches its callee through the stable identity `durable_cfg`
        // records beside it, not by matching the callee's own name — so each
        // vocabulary keeps the spelling its inputs can support.
        FunctionInstanceKey::Specialization { base, arguments } => {
            let mut symbol = live_callable_symbol(base)?;
            for ty in arguments.types.iter() {
                symbol.push('.');
                symbol.push_str(&mangle_canonical_type(ty));
            }
            for value in arguments.values.iter() {
                symbol.push('.');
                symbol.push_str(&mangle_canonical_value(value));
            }
            Some(symbol)
        }
        FunctionInstanceKey::AnonymousMember { .. } => {
            crate::semantic_identity::anonymous_member_source_symbol(identity)
        }
        FunctionInstanceKey::DropGlue(owner) => Some(rue_air::drop_glue_names::drop_glue_symbol(
            &drop_glue_type_name(owner)?,
        )),
        // A structural printer's linker symbol is
        // `__rue_error_printer__{digest}` (ADR-0083 §1): the 32-hex fixed-seed
        // FNV-1a digest of the stable symbol encoding of this exact identity.
        // Unlike drop glue, no raw type spelling is embedded. An error type is
        // an ordinary user type whose name may collide across modules and whose
        // specialization arguments would otherwise have to be spelled out, and
        // the printer is never named by a human — only the linker reads it — so
        // digesting the identity that already distinguishes two printers is
        // both shorter and exactly as discriminating. The encoding is the same
        // request-independent one `fallback_callable_symbol` mangles, so the
        // digest is a function of the identity's content alone.
        FunctionInstanceKey::ErrorPrinter(_) => Some(format!(
            "__rue_error_printer__{}",
            rue_air::stable_digest::stable_content_digest_component(
                &crate::StableSymbolEncoder::encode(&crate::StableSymbolId::Callable(
                    crate::StableCallableId::Function(identity.clone()),
                ))
            )
        )),
        // The test image's entry point. The loader looks up `main` by that
        // exact unmangled spelling (`entry.rs`), so the dispatcher's symbol is
        // not a naming preference — it is the ABI. Spelling it here rather than
        // as a second special case beside the executable's `main` keeps one
        // symbol authority for every rooted callable.
        FunctionInstanceKey::TestDispatcher => Some("main".to_owned()),
    }
}

/// The drop-glue type fragment for one durable type instance.
///
/// The fragment grammar belongs to `rue_air::drop_glue_names`, which sema and
/// both codegen backends spell glue through; this side only relocates the
/// instance into the semantic vocabulary and answers the leaves a durable
/// identity spells for itself. A type with no fragment — a slice, a module, or
/// a generic parameter, none of which ever own glue — has no live glue symbol,
/// and its callable falls back to the stable encoding.
fn drop_glue_type_name(ty: &crate::TypeInstanceKey) -> Option<String> {
    rue_air::drop_glue_names::drop_glue_type_fragment(&DurableDropGlueType(
        &crate::semantic_identity::semantic_type_from_instance(ty),
    ))
}

/// One durable semantic type, the vocabulary a rooted callable is named from.
struct DurableDropGlueType<'a>(
    &'a rue_air::SemanticImportType<StableDefinitionKey, crate::ModuleId>,
);

impl rue_air::drop_glue_names::DropGlueTypeShapeSource for DurableDropGlueType<'_> {
    fn drop_glue_shape(&self) -> Option<rue_air::drop_glue_names::DropGlueTypeShape<Self>> {
        use rue_air::SemanticImportType as T;
        use rue_air::drop_glue_names::DropGlueTypeShape as Shape;
        let leaf = |name: &str| Some(Shape::Leaf(name.to_owned()));
        Some(match self.0 {
            T::I8 => return leaf("i8"),
            T::I16 => return leaf("i16"),
            T::I32 => return leaf("i32"),
            T::I64 => return leaf("i64"),
            T::U8 => return leaf("u8"),
            T::U16 => return leaf("u16"),
            T::U32 => return leaf("u32"),
            T::U64 => return leaf("u64"),
            T::Bool => return leaf("bool"),
            T::Unit => return leaf("unit"),
            T::Never => return leaf("never"),
            T::ComptimeType => return leaf("comptime_type"),
            T::F32 => return leaf("f32"),
            T::F64 => return leaf("f64"),
            T::ComptimeFloat => return leaf("comptime_float"),
            T::BuiltinNominal { name, .. } => Shape::Leaf(name.to_string()),
            T::Nominal(definition) => Shape::Leaf(
                crate::semantic_identity::named_nominal_source_symbol(definition)?,
            ),
            T::AnonymousNominal(identity) => Shape::Leaf(
                crate::semantic_identity::anonymous_nominal_source_symbol(identity),
            ),
            T::Array { element, len } => Shape::Array {
                element: DurableDropGlueType(element),
                len: *len,
            },
            T::PtrConst(pointee) => Shape::PtrConst(DurableDropGlueType(pointee)),
            T::PtrMut(pointee) => Shape::PtrMut(DurableDropGlueType(pointee)),
            T::Slice { .. } | T::Module(_) | T::GenericParameter(_) | T::Function { .. } => {
                return None;
            }
        })
    }
}

fn mangle_canonical_type(ty: &crate::TypeInstanceKey) -> String {
    use crate::{NominalInstanceKey, TypeInstanceKey};
    match ty {
        TypeInstanceKey::I8 => "i8".to_owned(),
        TypeInstanceKey::I16 => "i16".to_owned(),
        TypeInstanceKey::I32 => "i32".to_owned(),
        TypeInstanceKey::I64 => "i64".to_owned(),
        TypeInstanceKey::U8 => "u8".to_owned(),
        TypeInstanceKey::U16 => "u16".to_owned(),
        TypeInstanceKey::U32 => "u32".to_owned(),
        TypeInstanceKey::U64 => "u64".to_owned(),
        TypeInstanceKey::Bool => "bool".to_owned(),
        TypeInstanceKey::Unit => "()".to_owned(),
        TypeInstanceKey::Never => "!".to_owned(),
        TypeInstanceKey::ComptimeType => "type".to_owned(),
        TypeInstanceKey::F32 => "f32".to_owned(),
        TypeInstanceKey::F64 => "f64".to_owned(),
        TypeInstanceKey::ComptimeFloat => "comptime_float".to_owned(),
        TypeInstanceKey::BuiltinNominal { kind, name }
        | TypeInstanceKey::Nominal(NominalInstanceKey::Builtin { kind, name }) => {
            format!("builtin{kind:?}{}", rue_air::mangle_symbol_component(name))
        }
        TypeInstanceKey::Nominal(NominalInstanceKey::Named(definition)) => format!(
            "{:?}{}{}",
            definition.kind(),
            rue_air::mangle_symbol_component(definition.module().logical_path()),
            rue_air::mangle_symbol_component(definition.name()),
        ),
        TypeInstanceKey::Nominal(NominalInstanceKey::Anonymous(identity)) => format!(
            "anon{:032x}",
            crate::semantic_identity::anonymous_nominal_digest(identity)
        ),
        TypeInstanceKey::Array { element, len } => {
            format!("array{}_{len}", mangle_canonical_type(element))
        }
        TypeInstanceKey::Slice { element, name } => format!(
            "slice{}_{}",
            mangle_canonical_type(element),
            rue_air::mangle_symbol_component(name),
        ),
        TypeInstanceKey::PtrConst(pointee) => {
            format!("ptr_const{}", mangle_canonical_type(pointee))
        }
        TypeInstanceKey::PtrMut(pointee) => {
            format!("ptr_mut{}", mangle_canonical_type(pointee))
        }
        TypeInstanceKey::Function { params, result } => format!(
            "fn{}_{}_r{}",
            params.len(),
            params
                .iter()
                .map(|(mode, ty)| format!("{}{}", mode.stable_word(), mangle_canonical_type(ty)))
                .collect::<Vec<_>>()
                .join("_"),
            mangle_canonical_type(result)
        ),
        TypeInstanceKey::Module(module) => format!(
            "module{}",
            rue_air::mangle_symbol_component(module.logical_path())
        ),
        TypeInstanceKey::GenericParameter(index) => format!("generic{index}"),
    }
}

fn mangle_canonical_value(value: &crate::CanonicalArgumentValue) -> String {
    use crate::CanonicalArgumentValue;
    match value {
        CanonicalArgumentValue::Integer(value) if *value < 0 => {
            format!("vm{}", value.unsigned_abs())
        }
        CanonicalArgumentValue::Integer(value) => format!("v{value}"),
        CanonicalArgumentValue::Bool(value) => format!("v{value}"),
        CanonicalArgumentValue::Type(ty) => format!("v{}", mangle_canonical_type(ty)),
        CanonicalArgumentValue::Function(function) => format!(
            "vfn{}",
            rue_air::mangle_symbol_component(&live_callable_symbol(function).unwrap_or_else(
                || {
                    crate::StableSymbolEncoder::encode(&crate::StableSymbolId::Callable(
                        crate::StableCallableId::Function(function.as_ref().clone()),
                    ))
                }
            ))
        ),
        CanonicalArgumentValue::Unit => "vunit".to_owned(),
        CanonicalArgumentValue::String(value) => {
            format!("vstr{}", rue_air::mangle_symbol_component(value))
        }
        CanonicalArgumentValue::Float(value) => {
            format!("vfloat{}", rue_air::mangle_symbol_component(value))
        }
        CanonicalArgumentValue::Aggregate(value) => {
            let children = match &value.kind {
                CanonicalAggregateKind::Struct(values) | CanonicalAggregateKind::Array(values) => {
                    values
                        .iter()
                        .map(mangle_canonical_value)
                        .collect::<Vec<_>>()
                        .join("_")
                        .to_string()
                }
                CanonicalAggregateKind::Enum { variant, payload } => format!(
                    "e{variant}_{}",
                    payload
                        .iter()
                        .map(mangle_canonical_value)
                        .collect::<Vec<_>>()
                        .join("_")
                ),
            };
            format!("vagg{}_{}", mangle_canonical_type(&value.ty), children)
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) fn materialize_canonical_body_with_indexes(
    canonical: &crate::body_query::CanonicalBody,
    body_span: rue_span::Span,
    declarations: &[DurableDeclarationSemantic],
    anonymous_nominals: &[DurableAnonymousNominal],
    callable_facts: &[LocalCallableFact],
    nominal_metadata: &[LocalNominalMetadataFact],
    modules: &[ModuleId],
    builtin_facts: &[LocalBuiltinNominalFact],
    materialization_types: &[crate::durable_semantics::DurableType],
    indexes: &LocalMaterializationIndexes,
) -> Result<LocalSemanticMaterialization, LocalMaterializationFailure> {
    materialize_canonical_body_with_indexes_in_space(
        canonical,
        body_span,
        declarations,
        anonymous_nominals,
        callable_facts,
        nominal_metadata,
        modules,
        builtin_facts,
        materialization_types,
        indexes,
        rue_rir::SharedSymbolSpace::private(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_canonical_body_with_indexes_in_space(
    canonical: &crate::body_query::CanonicalBody,
    body_span: rue_span::Span,
    declarations: &[DurableDeclarationSemantic],
    anonymous_nominals: &[DurableAnonymousNominal],
    callable_facts: &[LocalCallableFact],
    nominal_metadata: &[LocalNominalMetadataFact],
    modules: &[ModuleId],
    builtin_facts: &[LocalBuiltinNominalFact],
    materialization_types: &[crate::durable_semantics::DurableType],
    indexes: &LocalMaterializationIndexes,
    symbol_space: rue_rir::SharedSymbolSpace,
) -> Result<LocalSemanticMaterialization, LocalMaterializationFailure> {
    let (identity, body) = match canonical {
        crate::body_query::CanonicalBody::Ordinary { owner, body, .. } => {
            (FunctionInstanceKey::Definition(owner.clone()), body)
        }
        crate::body_query::CanonicalBody::Anonymous { identity, body, .. } => {
            (identity.clone(), body)
        }
        crate::body_query::CanonicalBody::Specialization { identity, body, .. } => (
            crate::semantic_identity::function_instance_from_specialization(identity)
                .ok_or(LocalMaterializationFailure::InvalidSpecializationIdentity)?,
            body,
        ),
    };
    materialize_semantic_body_with_indexes_in_space(
        identity,
        body,
        body_span,
        declarations,
        anonymous_nominals,
        callable_facts,
        nominal_metadata,
        modules,
        builtin_facts,
        materialization_types,
        indexes,
        symbol_space,
    )
}

#[allow(clippy::too_many_arguments)]
#[allow(dead_code)]
pub(crate) fn materialize_semantic_body_with_indexes(
    identity: FunctionInstanceKey,
    body: &rue_air::SemanticBody<StableDefinitionKey, ModuleId>,
    body_span: rue_span::Span,
    declarations: &[DurableDeclarationSemantic],
    anonymous_nominals: &[DurableAnonymousNominal],
    callable_facts: &[LocalCallableFact],
    _nominal_metadata: &[LocalNominalMetadataFact],
    modules: &[ModuleId],
    builtin_facts: &[LocalBuiltinNominalFact],
    materialization_types: &[crate::durable_semantics::DurableType],
    indexes: &LocalMaterializationIndexes,
) -> Result<LocalSemanticMaterialization, LocalMaterializationFailure> {
    materialize_semantic_body_with_indexes_in_space(
        identity,
        body,
        body_span,
        declarations,
        anonymous_nominals,
        callable_facts,
        _nominal_metadata,
        modules,
        builtin_facts,
        materialization_types,
        indexes,
        rue_rir::SharedSymbolSpace::private(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_semantic_body_with_indexes_in_space(
    identity: FunctionInstanceKey,
    body: &rue_air::SemanticBody<StableDefinitionKey, ModuleId>,
    body_span: rue_span::Span,
    declarations: &[DurableDeclarationSemantic],
    anonymous_nominals: &[DurableAnonymousNominal],
    callable_facts: &[LocalCallableFact],
    _nominal_metadata: &[LocalNominalMetadataFact],
    modules: &[ModuleId],
    builtin_facts: &[LocalBuiltinNominalFact],
    materialization_types: &[crate::durable_semantics::DurableType],
    indexes: &LocalMaterializationIndexes,
    symbol_space: rue_rir::SharedSymbolSpace,
) -> Result<LocalSemanticMaterialization, LocalMaterializationFailure> {
    let callable_kind = if body.is_accessor {
        rue_air::AnalyzedCallableKind::Accessor
    } else {
        callable_kind_for_identity(&identity)
    };

    if indexes.has_ambiguous_named_destructor {
        return Err(LocalMaterializationFailure::AmbiguousNamedDestructor);
    }
    let destructor_for = |owner: &StableDefinitionKey| indexes.destructor(owner);
    if indexes.has_duplicate_nominal_metadata {
        return Err(LocalMaterializationFailure::DuplicateNominalMetadata);
    }
    let mut nominals =
        Vec::with_capacity(declarations.len() + anonymous_nominals.len() + builtin_facts.len());
    let mut named_nominal_count = 0;
    for declaration in declarations {
        let (kind, shape) = match &declaration.payload {
            DurableDeclarationPayload::Struct {
                fields,
                is_copy,
                is_linear,
                ..
            } => (
                rue_air::SemanticImportNominalKind::Struct,
                rue_air::SemanticLocalNominalShape::Struct {
                    fields: fields.clone(),
                    is_copy: *is_copy,
                    is_linear: *is_linear,
                    // The durable declaration payload carries the source
                    // declaration bit verbatim; the infectious-containment
                    // join happens later, in the completed local type pool.
                    declared_linear: *is_linear,
                    destructor: destructor_for(&declaration.key),
                },
            ),
            DurableDeclarationPayload::Enum {
                variants,
                is_non_exhaustive,
            } => (
                rue_air::SemanticImportNominalKind::Enum,
                rue_air::SemanticLocalNominalShape::Enum {
                    variants: variants.clone(),
                    is_non_exhaustive: *is_non_exhaustive,
                },
            ),
            _ => continue,
        };
        named_nominal_count += 1;
        let lang_item = indexes
            .nominal_metadata(&declaration.key)
            .ok_or(LocalMaterializationFailure::MissingNominalMetadata)?;
        nominals.push(rue_air::SemanticLocalNominal {
            key: rue_air::NominalInstanceKey::Named(declaration.key.clone()),
            module_path: Arc::from(declaration.key.module().as_str()),
            name: Arc::from(declaration.key.name()),
            kind,
            is_public: declaration.is_public,
            lang_item,
            shape,
        });
    }
    if indexes.nominal_metadata.len() != named_nominal_count {
        return Err(LocalMaterializationFailure::ExtraNominalMetadata);
    }
    nominals.extend(anonymous_nominals.iter().map(|nominal| {
        let (kind, shape) = match &nominal.shape {
            DurableAnonymousNominalShape::Struct {
                fields, methods, ..
            } => {
                let destructor = methods
                    .iter()
                    .find(|method| {
                        rue_air::drop_glue::is_anonymous_destructor(
                            method.name.as_ref(),
                            method.has_self,
                        )
                    })
                    .map(|_| FunctionInstanceKey::AnonymousMember {
                        owner: Node::new(crate::TypeInstanceKey::Nominal(
                            crate::NominalInstanceKey::Anonymous(Node::new(
                                nominal.identity.clone(),
                            )),
                        )),
                        member: crate::AnonymousMemberKey {
                            kind: crate::AnonymousMemberKind::Destructor,
                            name: Arc::from("__drop"),
                        },
                    });
                (
                    rue_air::SemanticImportNominalKind::Struct,
                    rue_air::SemanticLocalNominalShape::Struct {
                        fields: fields.clone(),
                        // Anonymous structs have no `copy` modifier. Carry
                        // only destructor eligibility here; the AIR import
                        // pool recursively derives the field portion after it
                        // has resolved the durable children.
                        is_copy: destructor.is_none(),
                        is_linear: false,
                        declared_linear: false,
                        destructor,
                    },
                )
            }
            DurableAnonymousNominalShape::Enum { variants, .. } => (
                rue_air::SemanticImportNominalKind::Enum,
                rue_air::SemanticLocalNominalShape::Enum {
                    variants: variants.clone(),
                    is_non_exhaustive: false,
                },
            ),
        };
        rue_air::SemanticLocalNominal {
            key: rue_air::NominalInstanceKey::Anonymous(Node::new(nominal.identity.clone())),
            module_path: Arc::from("<anonymous>"),
            name: nominal.source_symbol().clone(),
            kind,
            is_public: false,
            lang_item: None,
            shape,
        }
    }));
    for fact in builtin_facts {
        let identity_kind = fact.request.kind;
        let name = fact.request.name.clone();
        let (kind, shape) = match (&identity_kind, &fact.facts.shape, &fact.request.query_ty) {
            (
                crate::AnonymousNominalKind::Struct,
                crate::type_queries::TypeShape::Struct { fields },
                _,
            ) => (
                rue_air::SemanticImportNominalKind::Struct,
                rue_air::SemanticLocalNominalShape::Struct {
                    fields: fields
                        .iter()
                        .map(|(name, ty)| {
                            (
                                name.clone(),
                                crate::semantic_identity::semantic_type_from_instance(ty),
                            )
                        })
                        .collect::<Vec<_>>()
                        .into(),
                    is_copy: fact.facts.is_copy,
                    is_linear: fact.facts.carries_linear,
                    // `TypeFacts` has no declaration bit — `carries_linear` is
                    // already the containment join. That is fine here: builtin
                    // nominals are anonymous and can never be declared linear.
                    declared_linear: false,
                    destructor: fact.facts.destructor.clone(),
                },
            ),
            (
                crate::AnonymousNominalKind::Enum,
                crate::type_queries::TypeShape::Enum { variants },
                _,
            ) => (
                rue_air::SemanticImportNominalKind::Enum,
                rue_air::SemanticLocalNominalShape::Enum {
                    variants: variants
                        .iter()
                        .map(|(name, fields)| {
                            (
                                name.clone(),
                                fields
                                    .iter()
                                    .map(crate::semantic_identity::semantic_type_from_instance)
                                    .collect::<Vec<_>>()
                                    .into(),
                            )
                        })
                        .collect::<Vec<_>>()
                        .into(),
                    is_non_exhaustive: false,
                },
            ),
            (
                crate::AnonymousNominalKind::Struct,
                crate::type_queries::TypeShape::Slice,
                crate::TypeInstanceKey::Slice { element, .. },
            ) => (
                rue_air::SemanticImportNominalKind::Struct,
                rue_air::SemanticLocalNominalShape::Struct {
                    fields: vec![
                        (
                            Arc::from("ptr"),
                            rue_air::SemanticImportType::PtrConst(Arc::new(
                                crate::semantic_identity::semantic_type_from_instance(element),
                            )),
                        ),
                        (Arc::from("len"), rue_air::SemanticImportType::U64),
                    ]
                    .into(),
                    is_copy: true,
                    is_linear: false,
                    declared_linear: false,
                    destructor: None,
                },
            ),
            _ => {
                return Err(LocalMaterializationFailure::Import(
                    rue_air::SemanticImportFailure::NominalKindMismatch,
                ));
            }
        };
        nominals.push(rue_air::SemanticLocalNominal {
            key: rue_air::NominalInstanceKey::Builtin {
                kind: identity_kind,
                name: name.clone(),
            },
            module_path: Arc::from("<builtin>"),
            name,
            kind,
            is_public: true,
            lang_item: None,
            shape,
        });
    }
    let callables = callable_facts
        .iter()
        .map(|fact| rue_air::SemanticLocalCallable {
            key: fact.identity.clone(),
            symbol: fact.symbol.clone(),
        })
        .collect();
    let epoch = rue_air::SemanticImportEpoch::new_local_in_space(
        nominals,
        callables,
        modules.to_vec(),
        symbol_space,
    )?;
    Ok(epoch.materialize_local_body_with_types(
        identity,
        callable_kind,
        body,
        body_span,
        materialization_types,
    )?)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn materialize_canonical_body_for_test(
    canonical: &crate::body_query::CanonicalBody,
    body_span: rue_span::Span,
    declarations: &[DurableDeclarationSemantic],
    anonymous_nominals: &[DurableAnonymousNominal],
    callable_facts: &[LocalCallableFact],
    nominal_metadata: &[LocalNominalMetadataFact],
    modules: &[ModuleId],
    builtin_facts: &[LocalBuiltinNominalFact],
    materialization_types: &[crate::durable_semantics::DurableType],
) -> Result<LocalSemanticMaterialization, LocalMaterializationFailure> {
    let indexes = LocalMaterializationIndexes::new(declarations, nominal_metadata);
    materialize_canonical_body_with_indexes(
        canonical,
        body_span,
        declarations,
        anonymous_nominals,
        callable_facts,
        nominal_metadata,
        modules,
        builtin_facts,
        materialization_types,
        &indexes,
    )
}

/// Select the transitive nominal and callable closure needed to materialize one
/// stable body. The returned value contains no whole-program collection: edits
/// outside this closure cannot change CFG memo identity.
pub(crate) fn select_materialization_facts(
    identity: &FunctionInstanceKey,
    body: &rue_air::SemanticBody<StableDefinitionKey, ModuleId>,
    index: &LocalFactSelectionIndex<'_>,
    callable_symbols: &ahash::AHashMap<FunctionInstanceKey, Arc<str>>,
    interner: &mut LocalMaterializationFactInterner,
) -> Result<LocalMaterializationFacts, LocalFactSelectionFailure> {
    use rue_air::SemanticBodyInstDependency as Dependency;

    struct Selection<'index, 'facts> {
        index: &'index LocalFactSelectionIndex<'facts>,
        selected_declarations:
            std::collections::BTreeMap<StableDefinitionKey, DurableDeclarationSemantic>,
        selected_anonymous:
            std::collections::BTreeMap<crate::AnonymousNominalKey, DurableAnonymousNominal>,
        pending_nominals: Vec<crate::NominalInstanceKey>,
        // Pure dedup: `pending_nominals` owns the worklist order and
        // `opaque_nominals` is the only one of the two that is iterated.
        seen_nominals: AHashSet<crate::NominalInstanceKey>,
        opaque_nominals: std::collections::BTreeSet<crate::NominalInstanceKey>,
        callables: std::collections::BTreeSet<FunctionInstanceKey>,
        modules: std::collections::BTreeSet<ModuleId>,
        builtins: std::collections::BTreeSet<LocalBuiltinNominalRequest>,
        // A slice view that no declaration signature names is sourced here:
        // from the body's own record of the views it names, which is a
        // specialization's only signature (`borrow s: [T]`, RUE-2555), and
        // from an anonymous method signature, which the selected anonymous
        // fact carries. Those views resolve once the nominal worklist has
        // drained, because a body names the view before the walk reaches its
        // owner.
        local_slice_sources: AHashMap<Arc<str>, crate::TypeInstanceKey>,
        pending_slice_builtins: Vec<(crate::AnonymousNominalKind, Arc<str>)>,
        seen_semantic_types: AHashSet<crate::durable_semantics::DurableType>,
        seen_opaque_types: AHashSet<crate::durable_semantics::DurableType>,
    }

    impl Selection<'_, '_> {
        fn builtin(&mut self, kind: crate::AnonymousNominalKind, name: &Arc<str>) {
            // The local semantic epoch owns the canonical fixed builtins and
            // lazily materializes fixed-capacity strings. Supplying query
            // facts for either would shadow that canonical registry. Only
            // synthetic builtin-shaped values such as slice views need an
            // exact fact request here.
            if name.as_ref() == "str"
                || rue_builtins::get_builtin_enum(name).is_some()
                || rue_air::fixed_string_capacity(name).is_some()
            {
                return;
            }
            let query_ty = match self.index.shared.slice_sources.get(name) {
                Some(source) => source.clone(),
                None if rue_air::is_slice_struct_name(name) => {
                    self.pending_slice_builtins.push((kind, name.clone()));
                    return;
                }
                None => crate::TypeInstanceKey::BuiltinNominal {
                    kind,
                    name: name.clone(),
                },
            };
            self.request_builtin(kind, name, query_ty);
        }

        fn request_builtin(
            &mut self,
            kind: crate::AnonymousNominalKind,
            name: &Arc<str>,
            query_ty: crate::TypeInstanceKey,
        ) {
            // A slice view is materialized from its source type, and its `ptr`
            // field names the element type. The element's nominal therefore has
            // to exist in this body's epoch even when the body reaches the view
            // only by its builtin name and never mentions the element type on
            // its own (RUE-1610). The view's own layout is two words whatever
            // the element is, so the element enters opaquely — the same shapeless
            // registration a pointee gets.
            if let crate::TypeInstanceKey::Slice { element, .. } = &query_ty {
                let element = element.as_ref().clone();
                self.opaque_instance_type(&element);
            }
            self.builtins.insert(LocalBuiltinNominalRequest {
                kind,
                name: name.clone(),
                query_ty,
            });
        }

        fn semantic_type(&mut self, ty: &crate::durable_semantics::DurableType) {
            // Probe before cloning. A `DurableType` is a recursive enum whose
            // every indirection allocates, and the overwhelmingly common
            // outcome here is a repeat, so cloning to build the probe key
            // allocates a whole tree only to drop it again.
            if self.seen_semantic_types.contains(ty) {
                return;
            }
            self.seen_semantic_types.insert(ty.clone());
            use rue_air::SemanticImportType as T;
            match ty {
                T::Nominal(key) => self.nominal(&crate::NominalInstanceKey::Named(key.clone())),
                T::AnonymousNominal(key) => self.nominal(&crate::NominalInstanceKey::Anonymous(
                    Node::new(key.clone()),
                )),
                T::BuiltinNominal { kind, name } => {
                    self.builtin(
                        match kind {
                            rue_air::SemanticImportNominalKind::Struct => {
                                crate::AnonymousNominalKind::Struct
                            }
                            rue_air::SemanticImportNominalKind::Enum => {
                                crate::AnonymousNominalKind::Enum
                            }
                        },
                        name,
                    );
                }
                T::Array { element, .. } => self.semantic_type(element),
                T::PtrConst(element) | T::PtrMut(element) | T::Slice { element, .. } => {
                    self.opaque_semantic_type(element)
                }
                // A callback is one code pointer (ADR-0096): the types its
                // signature names are reached through it exactly as a
                // pointee is, and the instructions that pass or receive the
                // values carry them in full.
                T::Function { params, result } => {
                    for (_, ty) in params.iter() {
                        self.opaque_semantic_type(ty);
                    }
                    self.opaque_semantic_type(result);
                }
                T::Module(module) => {
                    self.modules.insert(module.clone());
                }
                _ => {}
            }
        }

        fn opaque_semantic_type(&mut self, ty: &crate::durable_semantics::DurableType) {
            if self.seen_opaque_types.contains(ty) {
                return;
            }
            self.seen_opaque_types.insert(ty.clone());
            use rue_air::SemanticImportType as T;
            match ty {
                T::Nominal(key) => {
                    self.opaque_nominals
                        .insert(crate::NominalInstanceKey::Named(key.clone()));
                }
                T::AnonymousNominal(key) => {
                    let key = key.with_canonical_producer().into_owned();
                    self.opaque_nominals
                        .insert(crate::NominalInstanceKey::Anonymous(Node::new(key)));
                }
                T::BuiltinNominal { kind, name } => {
                    self.builtin(
                        match kind {
                            rue_air::SemanticImportNominalKind::Struct => {
                                crate::AnonymousNominalKind::Struct
                            }
                            rue_air::SemanticImportNominalKind::Enum => {
                                crate::AnonymousNominalKind::Enum
                            }
                        },
                        name,
                    );
                }
                T::Array { element, .. }
                | T::PtrConst(element)
                | T::PtrMut(element)
                | T::Slice { element, .. } => self.opaque_semantic_type(element),
                T::Function { params, result } => {
                    for (_, ty) in params.iter() {
                        self.opaque_semantic_type(ty);
                    }
                    self.opaque_semantic_type(result);
                }
                T::Module(module) => {
                    self.modules.insert(module.clone());
                }
                _ => {}
            }
        }

        fn nominal(&mut self, nominal: &crate::NominalInstanceKey) {
            let nominal = match nominal {
                crate::NominalInstanceKey::Anonymous(key) => crate::NominalInstanceKey::Anonymous(
                    Node::new(key.with_canonical_producer().into_owned()),
                ),
                _ => nominal.clone(),
            };
            if self.seen_nominals.insert(nominal.clone()) {
                self.pending_nominals.push(nominal);
            }
        }

        fn instance_type(&mut self, ty: &crate::TypeInstanceKey) {
            use crate::TypeInstanceKey as T;
            match ty {
                T::BuiltinNominal { kind, name } => {
                    self.builtin(*kind, name);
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
                | T::GenericParameter(_) => {}
                T::Nominal(crate::NominalInstanceKey::Builtin { kind, name }) => {
                    self.builtin(*kind, name);
                }
                T::Nominal(nominal) => self.nominal(nominal),
                T::Array { element, .. } => self.instance_type(element),
                T::Slice { element, .. } | T::PtrConst(element) | T::PtrMut(element) => {
                    self.opaque_instance_type(element)
                }
                T::Function { params, result } => {
                    for (_, ty) in params {
                        self.opaque_instance_type(ty);
                    }
                    self.opaque_instance_type(result);
                }
                T::Module(module) => {
                    self.modules.insert(module.clone());
                }
            }
        }

        fn opaque_instance_type(&mut self, ty: &crate::TypeInstanceKey) {
            use crate::TypeInstanceKey as T;
            match ty {
                T::BuiltinNominal { kind, name }
                | T::Nominal(crate::NominalInstanceKey::Builtin { kind, name }) => {
                    self.builtin(*kind, name);
                }
                T::Nominal(nominal) => {
                    self.opaque_nominals.insert(nominal.clone());
                }
                T::Array { element, .. }
                | T::Slice { element, .. }
                | T::PtrConst(element)
                | T::PtrMut(element) => self.opaque_instance_type(element),
                T::Module(module) => {
                    self.modules.insert(module.clone());
                }
                _ => {}
            }
        }

        fn arguments(&mut self, arguments: &crate::CanonicalArguments) {
            for ty in arguments.types.iter() {
                self.instance_type(ty);
            }
            for value in arguments.values.iter() {
                self.argument(value);
            }
        }

        fn argument(&mut self, value: &crate::CanonicalArgumentValue) {
            match value {
                crate::CanonicalArgumentValue::Type(ty) => self.instance_type(ty),
                crate::CanonicalArgumentValue::Function(function) => self.callable(function),
                crate::CanonicalArgumentValue::Aggregate(value) => {
                    self.instance_type(&value.ty);
                    let values = match &value.kind {
                        CanonicalAggregateKind::Struct(values)
                        | CanonicalAggregateKind::Array(values) => values,
                        CanonicalAggregateKind::Enum { payload, .. } => payload,
                    };
                    for value in values.iter() {
                        self.argument(value);
                    }
                }
                crate::CanonicalArgumentValue::Integer(_)
                | crate::CanonicalArgumentValue::Bool(_)
                | crate::CanonicalArgumentValue::Unit
                | crate::CanonicalArgumentValue::String(_)
                | crate::CanonicalArgumentValue::Float(_) => {}
            }
        }

        fn callable(&mut self, callable: &FunctionInstanceKey) {
            if !self.callables.insert(callable.clone()) {
                return;
            }
            match callable {
                FunctionInstanceKey::Definition(definition) => {
                    self.modules.insert(definition.module().clone());
                }
                FunctionInstanceKey::Specialization { base, arguments } => {
                    if let FunctionInstanceKey::Definition(definition) = base.as_ref() {
                        self.modules.insert(definition.module().clone());
                    }
                    self.arguments(arguments);
                }
                FunctionInstanceKey::AnonymousMember { owner, .. }
                | FunctionInstanceKey::DropGlue(owner)
                | FunctionInstanceKey::ErrorPrinter(owner) => self.instance_type(owner),
                // The dispatcher names no declaration and no type, so it
                // contributes no module or nominal fact of its own; the tests
                // it calls contribute theirs through the same walk.
                FunctionInstanceKey::TestDispatcher => {}
            }
        }

        fn finish_nominals(&mut self) -> Result<(), LocalFactSelectionFailure> {
            while let Some(nominal) = self.pending_nominals.pop() {
                match nominal {
                    crate::NominalInstanceKey::Builtin { .. } => {}
                    crate::NominalInstanceKey::Named(key) => {
                        let declaration =
                            self.index.declaration(&key).cloned().ok_or_else(|| {
                                LocalFactSelectionFailure::MissingNamed(key.clone())
                            })?;
                        self.modules.insert(key.module().clone());
                        self.selected_declarations
                            .insert(key.clone(), declaration.clone());
                        match &declaration.payload {
                            DurableDeclarationPayload::Struct { fields, .. } => {
                                for (_, ty) in fields.iter() {
                                    self.semantic_type(ty);
                                }
                                if let Some(destructor) = self.index.destructor(&key).cloned() {
                                    self.selected_declarations
                                        .insert(destructor.key.clone(), destructor.clone());
                                    self.callable(&FunctionInstanceKey::Definition(
                                        destructor.key.clone(),
                                    ));
                                }
                            }
                            DurableDeclarationPayload::Enum { variants, .. } => {
                                for (_, fields) in variants.iter() {
                                    for ty in fields.iter() {
                                        self.semantic_type(ty);
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    crate::NominalInstanceKey::Anonymous(key) => {
                        let canonical = key.with_canonical_producer().into_owned();
                        let nominal = self
                            .index
                            .anonymous
                            .get(&canonical)
                            .copied()
                            .ok_or_else(|| {
                                LocalFactSelectionFailure::MissingAnonymous((*key).clone())
                            })?
                            .with_canonical_identity();
                        self.selected_anonymous
                            .insert(canonical.clone(), nominal.clone());
                        for (_, ty) in nominal.type_captures.iter() {
                            self.semantic_type(ty);
                        }
                        match &nominal.shape {
                            DurableAnonymousNominalShape::Struct {
                                fields, methods, ..
                            } => {
                                for (_, ty) in fields.iter() {
                                    self.semantic_type(ty);
                                }
                                for method in methods.iter() {
                                    for (ty, _, _) in method.parameters.iter() {
                                        if let crate::durable_semantics::DurableAnonymousMethodType::Concrete(ty) = ty {
                                            let mut work = LocalFactSelectionIndexWork::default();
                                            collect_slice_sources(ty, &mut self.local_slice_sources, &mut work);
                                            self.semantic_type(ty);
                                        }
                                    }
                                    if let crate::durable_semantics::DurableAnonymousMethodType::Concrete(ty) = &method.result {
                                        self.semantic_type(ty);
                                    }
                                    if rue_air::drop_glue::is_anonymous_destructor(
                                        method.name.as_ref(),
                                        method.has_self,
                                    ) {
                                        self.callable(&FunctionInstanceKey::AnonymousMember {
                                            owner: Node::new(crate::TypeInstanceKey::Nominal(
                                                crate::NominalInstanceKey::Anonymous(Node::new(
                                                    canonical.clone(),
                                                )),
                                            )),
                                            member: crate::AnonymousMemberKey {
                                                kind: crate::AnonymousMemberKind::Destructor,
                                                name: Arc::from("__drop"),
                                            },
                                        });
                                    }
                                }
                            }
                            DurableAnonymousNominalShape::Enum { variants } => {
                                for (_, fields) in variants.iter() {
                                    for ty in fields.iter() {
                                        self.semantic_type(ty);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            // Drain until empty: requesting a deferred builtin could in
            // principle defer another, and none may be dropped.
            while !self.pending_slice_builtins.is_empty() {
                for (kind, name) in std::mem::take(&mut self.pending_slice_builtins) {
                    let query_ty =
                        self.local_slice_sources
                            .get(&name)
                            .cloned()
                            .unwrap_or_else(|| crate::TypeInstanceKey::BuiltinNominal {
                                kind,
                                name: name.clone(),
                            });
                    self.request_builtin(kind, &name, query_ty);
                }
            }
            for nominal in std::mem::take(&mut self.opaque_nominals) {
                if self.seen_nominals.contains(&nominal) {
                    continue;
                }
                match nominal {
                    crate::NominalInstanceKey::Builtin { .. } => {}
                    crate::NominalInstanceKey::Named(key) => {
                        let declaration = self
                            .index
                            .declaration(&key)
                            .ok_or_else(|| LocalFactSelectionFailure::MissingNamed(key.clone()))?;
                        let payload = match declaration.payload {
                            DurableDeclarationPayload::Struct { .. } => {
                                DurableDeclarationPayload::Struct {
                                    fields: Arc::new([]),
                                    is_copy: false,
                                    is_linear: false,
                                    thread_bound: false,
                                    unchecked_transfer_reason: None,
                                    conformance:
                                        crate::durable_semantics::DurableConformanceFacts::default(),
                                }
                            }
                            DurableDeclarationPayload::Enum { .. } => {
                                DurableDeclarationPayload::Enum {
                                    variants: Arc::new([]),
                                    is_non_exhaustive: false,
                                }
                            }
                            _ => continue,
                        };
                        self.modules.insert(key.module().clone());
                        self.selected_declarations.insert(
                            key.clone(),
                            DurableDeclarationSemantic {
                                key,
                                is_public: false,
                                payload,
                            },
                        );
                    }
                    crate::NominalInstanceKey::Anonymous(key) => {
                        let canonical = key.with_canonical_producer().into_owned();
                        let nominal =
                            self.index
                                .anonymous
                                .get(&canonical)
                                .copied()
                                .ok_or_else(|| {
                                    LocalFactSelectionFailure::MissingAnonymous((*key).clone())
                                })?;
                        let shape = match &nominal.shape {
                            DurableAnonymousNominalShape::Struct {
                                thread_bound,
                                unchecked_transfer_reason,
                                ..
                            } => DurableAnonymousNominalShape::Struct {
                                fields: Arc::new([]),
                                methods: Arc::new([]),
                                thread_bound: *thread_bound,
                                unchecked_transfer_reason: unchecked_transfer_reason.clone(),
                            },
                            DurableAnonymousNominalShape::Enum { .. } => {
                                DurableAnonymousNominalShape::Enum {
                                    variants: Arc::new([]),
                                }
                            }
                        };
                        self.selected_anonymous.insert(
                            canonical,
                            nominal.with_shape(shape).with_canonical_identity(),
                        );
                    }
                }
            }
            Ok(())
        }
    }

    let mut selection = Selection {
        index,
        selected_declarations: std::collections::BTreeMap::new(),
        selected_anonymous: std::collections::BTreeMap::new(),
        pending_nominals: Vec::new(),
        seen_nominals: AHashSet::new(),
        opaque_nominals: std::collections::BTreeSet::new(),
        callables: std::collections::BTreeSet::new(),
        modules: std::collections::BTreeSet::new(),
        builtins: std::collections::BTreeSet::new(),
        local_slice_sources: AHashMap::new(),
        pending_slice_builtins: Vec::new(),
        seen_semantic_types: AHashSet::new(),
        seen_opaque_types: AHashSet::new(),
    };
    for view in body.slice_views.iter() {
        let mut work = LocalFactSelectionIndexWork::default();
        collect_slice_sources(view, &mut selection.local_slice_sources, &mut work);
    }
    selection.callable(identity);
    let mut required_types = Vec::with_capacity(
        1 + body.instructions.len()
            + body.places.len()
            + body.param_drops.len()
            + body.comptime_param_types.len(),
    );
    let mut seen_required_types = AHashSet::new();
    let mut require_type = |ty: &crate::durable_semantics::DurableType| {
        if seen_required_types.contains(ty) {
            return;
        }
        seen_required_types.insert(ty.clone());
        required_types.push(ty.clone());
    };
    require_type(&body.return_type);
    if !body.strings.is_empty() {
        require_type(&rue_air::SemanticImportType::PtrConst(Arc::new(
            rue_air::SemanticImportType::U8,
        )));
    }
    selection.semantic_type(&body.return_type);
    for instruction in body.instructions.iter() {
        require_type(&instruction.ty);
        selection.semantic_type(&instruction.ty);
        if let rue_air::SemanticBodyInstData::CallSpecialized { identity, .. } = &instruction.data
            && let Some(callable) =
                crate::semantic_identity::function_instance_from_specialization(identity)
        {
            selection.callable(&callable);
        }
        instruction
            .data
            .visit_dependencies(&mut |dependency| match dependency {
                Dependency::Definition(definition) => {
                    selection.modules.insert(definition.module().clone());
                }
                Dependency::Nominal(nominal) => selection.nominal(nominal),
                Dependency::Function(function) => selection.callable(function),
                Dependency::Type(ty) => {
                    require_type(ty);
                    selection.semantic_type(ty);
                }
                Dependency::Instruction(_) | Dependency::Place(_) | Dependency::String(_) => {}
            });
    }
    for place in body.places.iter() {
        require_type(&place.base_type);
        selection.semantic_type(&place.base_type);
        for projection in place.projections.iter() {
            match projection {
                rue_air::SemanticBodyProjection::Field { struct_key, .. } => {
                    selection.nominal(struct_key)
                }
                rue_air::SemanticBodyProjection::Index { array_type, .. } => {
                    require_type(array_type);
                    selection.semantic_type(array_type)
                }
            }
        }
    }
    for (_, ty) in body
        .param_drops
        .iter()
        .chain(body.comptime_param_types.iter())
    {
        require_type(ty);
        selection.semantic_type(ty);
    }
    // A cleanup callee's whole parameter list is its owner, which the body's
    // own instructions need never mention — a destructor that ignores `self`,
    // glue that reads only its owner's leaves — so the owner is required here
    // to reach the CFG's parameter layout (RUE-2074).
    if let Some(owner) = body.cleanup_owner.as_ref() {
        require_type(owner);
        selection.semantic_type(owner);
    }
    for reference in body.method_references.iter() {
        selection.nominal(&reference.receiver);
    }
    selection.finish_nominals()?;

    let callables = selection
        .callables
        .into_iter()
        .map(|identity| {
            let symbol = callable_symbols
                .get(&identity)
                .cloned()
                .unwrap_or_else(|| fallback_callable_symbol(&identity));
            Ok(LocalCallableFact { identity, symbol })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let nominal_metadata = selection
        .selected_declarations
        .values()
        .filter(|declaration| {
            matches!(
                declaration.payload,
                DurableDeclarationPayload::Struct { .. } | DurableDeclarationPayload::Enum { .. }
            )
        })
        .map(|declaration| {
            let lang_item = (declaration.key.kind() == StableDefinitionKind::Struct
                && declaration.key.module().is_trusted_standard_library())
            .then(|| {
                rue_air::LangItem::from_standard_library_nominal(
                    declaration.key.module().as_str(),
                    declaration.key.name(),
                )
            })
            .flatten();
            LocalNominalMetadataFact::new(declaration.key.clone(), lang_item)
        })
        .collect::<Vec<_>>();
    let declarations = selection
        .selected_declarations
        .into_values()
        .collect::<Vec<_>>();
    Ok(interner.assemble(
        declarations,
        selection
            .selected_anonymous
            .into_values()
            .collect::<Vec<_>>(),
        callables,
        nominal_metadata,
        selection.modules.into_iter().collect::<Vec<_>>(),
        selection.builtins.into_iter().collect::<Vec<_>>(),
        required_types,
    ))
}

pub(crate) fn select_drop_glue_materialization_facts(
    owner: &crate::TypeInstanceKey,
    facts: &crate::type_queries::DropGlueFacts,
    index: &LocalFactSelectionIndex<'_>,
    callable_symbols: &ahash::AHashMap<FunctionInstanceKey, Arc<str>>,
    interner: &mut LocalMaterializationFactInterner,
) -> Result<LocalMaterializationFacts, LocalFactSelectionFailure> {
    let identity = FunctionInstanceKey::DropGlue(Node::new(owner.clone()));
    let mut roots = vec![(
        0,
        crate::semantic_identity::semantic_type_from_instance(owner),
    )];
    roots.extend(facts.nested.iter().enumerate().map(|(index, ty)| {
        (
            u32::try_from(index + 1).expect("drop-glue fact count fits u32"),
            crate::semantic_identity::semantic_type_from_instance(ty),
        )
    }));
    let body = rue_air::SemanticBody {
        is_accessor: false,
        return_type: rue_air::SemanticImportType::Unit,
        instructions: Arc::new([]),
        places: Arc::new([]),
        strings: Arc::new([]),
        local_atoms: Arc::new([]),
        param_drops: roots.into(),
        comptime_param_types: Arc::new([]),
        slice_views: Arc::new([]),
        borrow_slots: Arc::new([]),
        num_locals: 0,
        num_param_slots: 0,
        cleanup_owner: None,
        param_by_ref: Arc::new([]),
        param_writable: Arc::new([]),
        allow_unreachable_code: false,
        warnings: Arc::new([]),
        method_references: Arc::new([]),
    };
    select_materialization_facts(&identity, &body, index, callable_symbols, interner)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One durable nominal fixture and the live pool nominal it names.
    struct NominalFixture {
        key: crate::NominalInstanceKey,
        nominal: rue_air::SemanticLocalNominal<StableDefinitionKey, ModuleId>,
    }

    fn named_nominal_fixture(
        module: &ModuleId,
        kind: StableDefinitionKind,
        name: &str,
        lang_item: Option<rue_air::LangItem>,
    ) -> NominalFixture {
        let definition = StableDefinitionKey::for_test(
            module.clone(),
            rue_air::StableDefinitionNamespace::Type,
            kind,
            Arc::<str>::from(name),
            None,
        );
        NominalFixture {
            key: crate::NominalInstanceKey::Named(definition),
            nominal: rue_air::SemanticLocalNominal {
                key: crate::NominalInstanceKey::Named(StableDefinitionKey::for_test(
                    module.clone(),
                    rue_air::StableDefinitionNamespace::Type,
                    kind,
                    Arc::<str>::from(name),
                    None,
                )),
                module_path: Arc::from(module.logical_path()),
                name: Arc::from(name),
                kind: match kind {
                    StableDefinitionKind::Enum => rue_air::SemanticImportNominalKind::Enum,
                    _ => rue_air::SemanticImportNominalKind::Struct,
                },
                is_public: true,
                lang_item,
                shape: match kind {
                    StableDefinitionKind::Enum => rue_air::SemanticLocalNominalShape::Enum {
                        variants: Arc::from([]),
                        is_non_exhaustive: false,
                    },
                    _ => rue_air::SemanticLocalNominalShape::Struct {
                        fields: Arc::from([]),
                        is_copy: false,
                        is_linear: false,
                        declared_linear: false,
                        destructor: None,
                    },
                },
            },
        }
    }

    /// Live symbol spelling has one owner per family, so the same type spells
    /// the same fragment whichever vocabulary reaches it: `rue-air`'s live type
    /// pool during sema and codegen, and this crate's durable adapter when the
    /// rooted projection names a callable.
    ///
    /// The two sides join for real — `durable_cfg` keys a body's symbol
    /// mappings on both, and drop glue defined under one spelling is called
    /// under the other — so a fixture that disagrees here is a link-time miss
    /// or a `CfgDomainFailure::Shape`, not a cosmetic difference.
    #[test]
    fn every_durable_type_spells_the_live_pool_drop_glue_fragment() {
        let user = ModuleId::from_validated_canonical("pkg/main.rue");
        let strbuf_module = ModuleId::from_trusted_validated_canonical("\0rue-std/strbuf.rue");

        let record = named_nominal_fixture(&user, StableDefinitionKind::Struct, "Record", None);
        // A canonical standard-library nominal: exempt through the lang-item
        // registry on both sides, never through a name table.
        let strbuf = named_nominal_fixture(
            &strbuf_module,
            StableDefinitionKind::Struct,
            "StrBuf",
            Some(rue_air::LangItem::StrBuf),
        );
        let choice = named_nominal_fixture(&user, StableDefinitionKind::Enum, "Choice", None);
        // A user enum that happens to carry a reserved built-in enum name is
        // the exemption both sides have to agree about.
        let arch = named_nominal_fixture(&user, StableDefinitionKind::Enum, "Arch", None);

        let anonymous_key = crate::AnonymousNominalKey {
            kind: crate::AnonymousNominalKind::Struct,
            producer: crate::semantic_identity::StableProducerId::Definition(
                StableDefinitionKey::for_test(
                    user.clone(),
                    rue_air::StableDefinitionNamespace::Value,
                    StableDefinitionKind::Function,
                    Arc::<str>::from("Wrap"),
                    None,
                ),
            ),
            anchor: crate::semantic_identity::StructuralAnchor::new(vec![
                crate::semantic_identity::StructuralPathSegment::AnonymousType(0),
            ]),
        };
        let anonymous = NominalFixture {
            key: crate::NominalInstanceKey::Anonymous(Node::new(anonymous_key.clone())),
            nominal: rue_air::SemanticLocalNominal {
                key: crate::NominalInstanceKey::Anonymous(Node::new(anonymous_key.clone())),
                module_path: Arc::from(user.logical_path()),
                name: Arc::from(crate::semantic_identity::anonymous_nominal_source_symbol(
                    &anonymous_key,
                )),
                kind: rue_air::SemanticImportNominalKind::Struct,
                is_public: false,
                lang_item: None,
                shape: rue_air::SemanticLocalNominalShape::Struct {
                    fields: Arc::from([]),
                    is_copy: false,
                    is_linear: false,
                    declared_linear: false,
                    destructor: None,
                },
            },
        };
        let builtin = NominalFixture {
            key: crate::NominalInstanceKey::Builtin {
                kind: crate::AnonymousNominalKind::Struct,
                name: Arc::from("String"),
            },
            nominal: rue_air::SemanticLocalNominal {
                key: crate::NominalInstanceKey::Builtin {
                    kind: crate::AnonymousNominalKind::Struct,
                    name: Arc::from("String"),
                },
                module_path: Arc::from("<builtin>"),
                name: Arc::from("String"),
                kind: rue_air::SemanticImportNominalKind::Struct,
                is_public: true,
                lang_item: None,
                shape: rue_air::SemanticLocalNominalShape::Struct {
                    fields: Arc::from([]),
                    is_copy: false,
                    is_linear: false,
                    declared_linear: false,
                    destructor: None,
                },
            },
        };

        let fixtures = [&record, &strbuf, &choice, &arch, &anonymous, &builtin];
        let epoch = rue_air::SemanticImportEpoch::new_local_in_space(
            fixtures
                .iter()
                .map(|fixture| fixture.nominal.clone())
                .collect(),
            Vec::new(),
            vec![user.clone(), strbuf_module.clone()],
            rue_rir::SharedSymbolSpace::private(),
        )
        .expect("the fixture nominals form a valid body-local epoch");

        // Recover each fixture's live type, then build the composite shapes
        // from it with the pool's own interning so both vocabularies describe
        // the same types.
        let pool = epoch.type_pool();
        let live = |fixture: &NominalFixture| -> rue_air::Type {
            let name = fixture.nominal.name.as_ref();
            match fixture.nominal.kind {
                rue_air::SemanticImportNominalKind::Struct => pool
                    .all_struct_ids()
                    .into_iter()
                    .find(|id| &*pool.struct_def(*id).name == name)
                    .map(rue_air::Type::new_struct),
                rue_air::SemanticImportNominalKind::Enum => pool
                    .all_enum_ids()
                    .into_iter()
                    .find(|id| &*pool.enum_def(*id).name == name)
                    .map(rue_air::Type::new_enum),
            }
            .unwrap_or_else(|| panic!("epoch registered no live nominal for {name}"))
        };

        let mut cases: Vec<(crate::TypeInstanceKey, rue_air::Type)> = vec![
            (crate::TypeInstanceKey::I8, rue_air::Type::I8),
            (crate::TypeInstanceKey::I16, rue_air::Type::I16),
            (crate::TypeInstanceKey::I32, rue_air::Type::I32),
            (crate::TypeInstanceKey::I64, rue_air::Type::I64),
            (crate::TypeInstanceKey::U8, rue_air::Type::U8),
            (crate::TypeInstanceKey::U16, rue_air::Type::U16),
            (crate::TypeInstanceKey::U32, rue_air::Type::U32),
            (crate::TypeInstanceKey::U64, rue_air::Type::U64),
            (crate::TypeInstanceKey::Bool, rue_air::Type::BOOL),
            (crate::TypeInstanceKey::Unit, rue_air::Type::UNIT),
            (crate::TypeInstanceKey::Never, rue_air::Type::NEVER),
            (
                crate::TypeInstanceKey::ComptimeType,
                rue_air::Type::COMPTIME_TYPE,
            ),
            (crate::TypeInstanceKey::F32, rue_air::Type::F32),
            (crate::TypeInstanceKey::F64, rue_air::Type::F64),
            (
                crate::TypeInstanceKey::ComptimeFloat,
                rue_air::Type::COMPTIME_FLOAT,
            ),
        ];
        for fixture in fixtures {
            let ty = live(fixture);
            let key = crate::TypeInstanceKey::Nominal(fixture.key.clone());
            cases.push((key.clone(), ty));
            // Arrays and pointers exercise the recursion and every separator
            // the fragment grammar spells.
            let array = pool.intern_array_from_type(ty, 3);
            cases.push((
                crate::TypeInstanceKey::Array {
                    element: Node::new(key.clone()),
                    len: 3,
                },
                rue_air::Type::new_array(array),
            ));
            cases.push((
                crate::TypeInstanceKey::Array {
                    element: Node::new(crate::TypeInstanceKey::Array {
                        element: Node::new(key.clone()),
                        len: 3,
                    }),
                    len: 2,
                },
                rue_air::Type::new_array(
                    pool.intern_array_from_type(rue_air::Type::new_array(array), 2),
                ),
            ));
            cases.push((
                crate::TypeInstanceKey::PtrConst(Node::new(key.clone())),
                rue_air::Type::new_ptr_const(pool.intern_ptr_const_from_type(ty)),
            ));
            cases.push((
                crate::TypeInstanceKey::PtrMut(Node::new(key)),
                rue_air::Type::new_ptr_mut(pool.intern_ptr_mut_from_type(ty)),
            ));
        }

        let frozen = pool.clone().freeze();
        for (key, ty) in &cases {
            let durable = drop_glue_type_name(key)
                .unwrap_or_else(|| panic!("no durable drop-glue fragment for {key:?}"));
            assert_eq!(
                durable,
                rue_air::drop_glue_names::type_name(*ty, &frozen),
                "durable and live spellings disagree for {key:?}"
            );
            assert_eq!(
                rooted_callable_symbol(&FunctionInstanceKey::DropGlue(Node::new(key.clone())))
                    .as_ref(),
                rue_air::drop_glue_names::drop_glue_symbol(&durable),
                "the rooted drop-glue symbol is not the live one for {key:?}"
            );
        }

        // The named nominals carry the qualification decision itself.
        assert_eq!(
            drop_glue_type_name(&crate::TypeInstanceKey::Nominal(record.key.clone())).as_deref(),
            Some("Record$pkg_2fmain_2erue")
        );
        assert_eq!(
            drop_glue_type_name(&crate::TypeInstanceKey::Nominal(strbuf.key.clone())).as_deref(),
            Some("StrBuf")
        );
        assert_eq!(
            drop_glue_type_name(&crate::TypeInstanceKey::Nominal(choice.key.clone())).as_deref(),
            Some("Choice$pkg_2fmain_2erue")
        );
        assert_eq!(
            drop_glue_type_name(&crate::TypeInstanceKey::Nominal(arch.key.clone())).as_deref(),
            Some("Arch")
        );

        // A type that never owns glue has no live glue symbol in either
        // vocabulary: the live pool has no such type at all, and the durable
        // side answers `None` rather than inventing a spelling.
        for unspellable in [
            crate::TypeInstanceKey::Module(user.clone()),
            crate::TypeInstanceKey::GenericParameter(0),
            crate::TypeInstanceKey::Slice {
                element: Node::new(crate::TypeInstanceKey::U8),
                name: Arc::from("Slice"),
            },
        ] {
            assert_eq!(drop_glue_type_name(&unspellable), None);
        }
    }

    /// A member callable is spelled by the one renderer whichever side names
    /// it, including the separator that carries the receiver.
    #[test]
    fn member_callables_spell_through_one_renderer() {
        let module = ModuleId::from_validated_canonical("pkg/main.rue");
        let owner = ("Record", StableDefinitionKind::Struct);
        let member = |kind, name: &str| {
            StableDefinitionKey::for_test(
                module.clone(),
                rue_air::StableDefinitionNamespace::Value,
                kind,
                Arc::<str>::from(name),
                Some((owner.1, Arc::<str>::from(owner.0))),
            )
        };
        let owner_symbol = "Record$pkg_2fmain_2erue";
        for (kind, name, expected) in [
            (
                StableDefinitionKind::Method,
                "get",
                rue_air::live_symbols::member_callable_name(owner_symbol, "get", true),
            ),
            (
                StableDefinitionKind::AssociatedFunction,
                "make",
                rue_air::live_symbols::member_callable_name(owner_symbol, "make", false),
            ),
            (
                StableDefinitionKind::Destructor,
                "__drop",
                rue_air::live_symbols::member_callable_name(owner_symbol, "__drop", true),
            ),
        ] {
            assert_eq!(
                live_callable_symbol(&FunctionInstanceKey::Definition(member(kind, name)))
                    .as_deref(),
                Some(expected.as_str())
            );
        }

        // An anonymous nominal's members take the same separators: the
        // receiver decides, not which vocabulary reached the member.
        let anonymous = crate::AnonymousNominalKey {
            kind: crate::AnonymousNominalKind::Struct,
            producer: crate::semantic_identity::StableProducerId::Definition(
                StableDefinitionKey::for_test(
                    module.clone(),
                    rue_air::StableDefinitionNamespace::Value,
                    StableDefinitionKind::Function,
                    Arc::<str>::from("Wrap"),
                    None,
                ),
            ),
            anchor: crate::semantic_identity::StructuralAnchor::new(vec![
                crate::semantic_identity::StructuralPathSegment::AnonymousType(0),
            ]),
        };
        let anonymous_owner = crate::semantic_identity::anonymous_nominal_source_symbol(&anonymous);
        for (kind, name, has_self) in [
            (crate::AnonymousMemberKind::Method, "get", true),
            (
                crate::AnonymousMemberKind::AssociatedFunction,
                "make",
                false,
            ),
            (crate::AnonymousMemberKind::Destructor, "__drop", true),
        ] {
            let identity = FunctionInstanceKey::AnonymousMember {
                owner: Node::new(crate::TypeInstanceKey::Nominal(
                    crate::NominalInstanceKey::Anonymous(Node::new(anonymous.clone())),
                )),
                member: crate::AnonymousMemberKey {
                    kind,
                    name: Arc::from(name),
                },
            };
            assert_eq!(
                live_callable_symbol(&identity),
                Some(rue_air::live_symbols::member_callable_name(
                    &anonymous_owner,
                    name,
                    has_self
                ))
            );
        }
    }

    fn facts_with_modules(modules: Vec<ModuleId>) -> LocalMaterializationFacts {
        LocalMaterializationFacts {
            declarations: Arc::new([]),
            anonymous_nominals: Arc::new([]),
            callables: Arc::new([]),
            nominal_metadata: Arc::new([]),
            modules: modules.into(),
            builtin_nominals: Arc::new([]),
            required_types: Arc::new([]),
            indexes: Arc::new(LocalMaterializationIndexes::default()),
        }
    }

    #[test]
    fn slice_interner_shares_equal_content_and_keeps_distinct_content_apart() {
        let a = ModuleId::from_validated_canonical("a.rue");
        let b = ModuleId::from_validated_canonical("b.rue");
        let mut interner = SliceInterner::<ModuleId>::default();

        let (first, reused) = interner.intern(vec![a.clone(), b.clone()]);
        assert!(!reused, "the first slice of its content is allocated");
        let (second, reused) = interner.intern(vec![a.clone(), b.clone()]);
        assert!(reused, "equal content is served from the first slice");
        assert!(
            Arc::ptr_eq(&first, &second),
            "equal content must be one allocation, not two equal ones"
        );

        // Order is part of identity: these slices have the same members and
        // are not interchangeable, because the order feeds body-local epoch
        // construction.
        let (reordered, reused) = interner.intern(vec![b.clone(), a.clone()]);
        assert!(!reused, "a reordered slice is different content");
        assert!(!Arc::ptr_eq(&first, &reordered));
        assert_eq!(reordered.as_ref(), [b.clone(), a.clone()].as_slice());

        let (subset, reused) = interner.intern(vec![a.clone()]);
        assert!(!reused);
        assert_eq!(subset.as_ref(), [a].as_slice());
        // The original is unchanged by anything interned after it.
        assert_eq!(first.as_ref(), [reordered[1].clone(), b].as_slice());
    }

    #[test]
    fn interned_closures_share_slices_without_sharing_whole_closures() {
        // Two closures that agree on six slices and differ on `callables` —
        // the shape every real pair of bodies has, because each closure seeds
        // its own callable identity. Whole-closure interning would share
        // nothing here; per-slice interning shares six of seven plus the
        // index.
        let module = ModuleId::from_validated_canonical("a.rue");
        let mut interner = LocalMaterializationFactInterner::default();
        let callable = |name: &str| LocalCallableFact {
            identity: FunctionInstanceKey::DropGlue(Node::new(crate::TypeInstanceKey::I32)),
            symbol: Arc::from(name),
        };

        let left = interner.assemble(
            Vec::new(),
            Vec::new(),
            vec![callable("left")],
            Vec::new(),
            vec![module.clone()],
            Vec::new(),
            Vec::new(),
        );
        let right = interner.assemble(
            Vec::new(),
            Vec::new(),
            vec![callable("right")],
            Vec::new(),
            vec![module],
            Vec::new(),
            Vec::new(),
        );

        assert!(Arc::ptr_eq(&left.declarations, &right.declarations));
        assert!(Arc::ptr_eq(
            &left.anonymous_nominals,
            &right.anonymous_nominals
        ));
        assert!(Arc::ptr_eq(&left.nominal_metadata, &right.nominal_metadata));
        assert!(Arc::ptr_eq(&left.modules, &right.modules));
        assert!(Arc::ptr_eq(&left.builtin_nominals, &right.builtin_nominals));
        assert!(Arc::ptr_eq(&left.required_types, &right.required_types));
        // Derived from `declarations` and `nominal_metadata`, both shared, so
        // the second closure skips rebuilding it.
        assert!(Arc::ptr_eq(&left.indexes, &right.indexes));
        // The one slice that genuinely differs stays separate.
        assert!(!Arc::ptr_eq(&left.callables, &right.callables));
        assert_eq!(left.callables[0].symbol.as_ref(), "left");
        assert_eq!(right.callables[0].symbol.as_ref(), "right");

        // Two selections, sixteen slice-or-index requests, seven of which are
        // the second closure reusing the first's.
        assert_eq!(interner.selections, 2);
        assert_eq!(interner.reused, 7);
        assert_eq!(interner.allocated, 9);
        assert_eq!(
            interner.allocated + interner.reused,
            interner.selections * 8
        );
    }

    #[test]
    fn materialization_union_preserves_first_seen_order() {
        let a = ModuleId::from_validated_canonical("a.rue");
        let b = ModuleId::from_validated_canonical("b.rue");
        let c = ModuleId::from_validated_canonical("c.rue");
        let left = facts_with_modules(vec![a.clone(), b.clone()]);
        let right = facts_with_modules(vec![b.clone(), c.clone(), a.clone()]);

        let union = LocalMaterializationFacts::union([&left, &right]);

        assert_eq!(union.modules.as_ref(), &[a, b, c]);
    }

    fn body() -> rue_air::SemanticBody<StableDefinitionKey, ModuleId> {
        use rue_air::{SemanticBody, SemanticBodyAnchor, SemanticBodyInst, SemanticBodyInstData};
        SemanticBody {
            is_accessor: false,
            return_type: rue_air::SemanticImportType::I32,
            instructions: vec![
                SemanticBodyInst {
                    data: SemanticBodyInstData::Const(7),
                    ty: rue_air::SemanticImportType::I32,
                    anchor: SemanticBodyAnchor { start: 1, end: 2 },
                },
                SemanticBodyInst {
                    data: SemanticBodyInstData::Ret(Some(0)),
                    ty: rue_air::SemanticImportType::I32,
                    anchor: SemanticBodyAnchor { start: 2, end: 3 },
                },
            ]
            .into(),
            places: Arc::new([]),
            strings: Arc::new([]),
            local_atoms: Arc::new([]),
            param_drops: Arc::new([]),
            comptime_param_types: Arc::new([]),
            slice_views: Arc::new([]),
            borrow_slots: Arc::new([]),
            num_locals: 0,
            num_param_slots: 0,
            cleanup_owner: None,
            param_by_ref: Arc::new([]),
            param_writable: Arc::new([]),
            allow_unreachable_code: false,
            warnings: Arc::new([]),
            method_references: Arc::new([]),
        }
    }

    fn definition(
        module: ModuleId,
        kind: StableDefinitionKind,
        name: &str,
        owner: Option<(StableDefinitionKind, Arc<str>)>,
    ) -> StableDefinitionKey {
        StableDefinitionKey::for_test(module, kind.namespace(), kind, name, owner)
    }

    #[test]
    fn bounded_space_observes_actual_materialization_failure_and_keeps_bound() {
        let module = ModuleId::from_validated_canonical("main.rue");
        let function = definition(
            module.clone(),
            StableDefinitionKind::Function,
            "probe",
            None,
        );
        let canonical = crate::body_query::CanonicalBody::Ordinary {
            anchor_origin: 0,
            owner: function.clone(),
            body: body(),
        };
        let declarations = [];
        let nominal_metadata = [];
        let indexes = LocalMaterializationIndexes::new(&declarations, &nominal_metadata);
        let bounded = rue_rir::SharedSymbolSpace::with_owner_bound(0);
        let witness = bounded.clone();

        let error = materialize_canonical_body_with_indexes_in_space(
            &canonical,
            rue_span::Span::with_file(rue_span::FileId::new(3), 100, 200),
            &declarations,
            &[],
            &[LocalCallableFact {
                identity: FunctionInstanceKey::Definition(function),
                symbol: Arc::from("probe"),
            }],
            &nominal_metadata,
            std::slice::from_ref(&module),
            &[],
            &[],
            &indexes,
            bounded,
        )
        .err()
        .unwrap_or_else(|| {
            panic!("a zero-entry space must reject the first materialization symbol")
        });

        assert!(matches!(
            error,
            LocalMaterializationFailure::Import(rue_air::SemanticImportFailure::Interner(
                lasso::LassoErrorKind::KeySpaceExhaustion
            ))
        ));
        assert_eq!(
            witness.interner_failure(),
            Some(lasso::LassoErrorKind::KeySpaceExhaustion)
        );
        assert_eq!(witness.interner().len(), 0);
    }

    #[test]
    fn exact_metadata_restores_strbuf_language_item() {
        let module = ModuleId::from_trusted_validated_canonical("\0rue-std/strbuf.rue");
        let function = definition(
            module.clone(),
            StableDefinitionKind::Function,
            "probe",
            None,
        );
        let strbuf = definition(module.clone(), StableDefinitionKind::Struct, "StrBuf", None);
        let canonical = crate::body_query::CanonicalBody::Ordinary {
            anchor_origin: 0,
            owner: function.clone(),
            body: body(),
        };
        let declaration = DurableDeclarationSemantic {
            key: strbuf.clone(),
            is_public: true,
            payload: DurableDeclarationPayload::Struct {
                fields: Arc::new([]),
                is_copy: false,
                is_linear: false,
                thread_bound: false,
                unchecked_transfer_reason: None,
                conformance: crate::durable_semantics::DurableConformanceFacts::default(),
            },
        };
        assert_eq!(
            materialize_canonical_body_for_test(
                &canonical,
                rue_span::Span::with_file(rue_span::FileId::new(3), 100, 200),
                std::slice::from_ref(&declaration),
                &[],
                &[LocalCallableFact {
                    identity: FunctionInstanceKey::Definition(function.clone()),
                    symbol: Arc::from("probe"),
                }],
                &[],
                std::slice::from_ref(&module),
                &[],
                &[],
            )
            .err(),
            Some(LocalMaterializationFailure::MissingNominalMetadata)
        );
        let output = materialize_canonical_body_for_test(
            &canonical,
            rue_span::Span::with_file(rue_span::FileId::new(3), 100, 200),
            std::slice::from_ref(&declaration),
            &[],
            &[LocalCallableFact {
                identity: FunctionInstanceKey::Definition(function),
                symbol: Arc::from("probe"),
            }],
            &[LocalNominalMetadataFact::new(
                strbuf.clone(),
                Some(rue_air::LangItem::StrBuf),
            )],
            std::slice::from_ref(&module),
            &[],
            &[],
        )
        .unwrap();
        let ty = output
            .aggregate_type_entries()
            .find_map(|(ty, identity)| {
                (identity
                    == &crate::TypeInstanceKey::Nominal(crate::NominalInstanceKey::Named(
                        strbuf.clone(),
                    )))
                    .then_some(*ty)
            })
            .expect("StrBuf stable identity is retained");
        assert_eq!(
            output.type_pool.struct_lang_item(ty.as_struct().unwrap()),
            Some(rue_air::LangItem::StrBuf)
        );
    }

    #[test]
    fn duplicate_named_destructor_facts_are_ambiguous() {
        let module = ModuleId::from_validated_canonical("main.rue");
        let function = definition(
            module.clone(),
            StableDefinitionKind::Function,
            "probe",
            None,
        );
        let record = definition(module.clone(), StableDefinitionKind::Struct, "Record", None);
        let destructor = definition(
            module.clone(),
            StableDefinitionKind::Destructor,
            "Record",
            Some((StableDefinitionKind::Struct, Arc::from("Record"))),
        );
        let declarations = vec![
            DurableDeclarationSemantic {
                key: record.clone(),
                is_public: false,
                payload: DurableDeclarationPayload::Struct {
                    fields: Arc::new([]),
                    is_copy: false,
                    is_linear: false,
                    thread_bound: false,
                    unchecked_transfer_reason: None,
                    conformance: crate::durable_semantics::DurableConformanceFacts::default(),
                },
            },
            DurableDeclarationSemantic {
                key: destructor.clone(),
                is_public: false,
                payload: DurableDeclarationPayload::Destructor,
            },
            DurableDeclarationSemantic {
                key: destructor,
                is_public: false,
                payload: DurableDeclarationPayload::Destructor,
            },
        ];
        let error = materialize_canonical_body_for_test(
            &crate::body_query::CanonicalBody::Ordinary {
                anchor_origin: 0,
                owner: function.clone(),
                body: body(),
            },
            rue_span::Span::with_file(rue_span::FileId::new(3), 100, 200),
            &declarations,
            &[],
            &[LocalCallableFact {
                identity: FunctionInstanceKey::Definition(function),
                symbol: Arc::from("probe"),
            }],
            &[LocalNominalMetadataFact::new(record, None)],
            &[module],
            &[],
            &[],
        )
        .err()
        .expect("duplicate destructor records must not select the first");
        assert_eq!(error, LocalMaterializationFailure::AmbiguousNamedDestructor);
    }

    #[test]
    fn fallback_destructor_symbol_satisfies_the_source_naming_contract() {
        let module = ModuleId::from_validated_canonical("main.rue");
        let function = definition(
            module.clone(),
            StableDefinitionKind::Function,
            "probe",
            None,
        );
        let record = definition(module.clone(), StableDefinitionKind::Struct, "Record", None);
        let destructor = definition(
            module.clone(),
            StableDefinitionKind::Destructor,
            "Record",
            Some((StableDefinitionKind::Struct, Arc::from("Record"))),
        );
        let declarations = vec![
            DurableDeclarationSemantic {
                key: record.clone(),
                is_public: false,
                payload: DurableDeclarationPayload::Struct {
                    fields: Arc::new([]),
                    is_copy: false,
                    is_linear: false,
                    thread_bound: false,
                    unchecked_transfer_reason: None,
                    conformance: crate::durable_semantics::DurableConformanceFacts::default(),
                },
            },
            DurableDeclarationSemantic {
                key: destructor.clone(),
                is_public: false,
                payload: DurableDeclarationPayload::Destructor,
            },
        ];
        let mut selection_body = body();
        selection_body.return_type = rue_air::SemanticImportType::Nominal(record);
        let shared = SharedDeclarationFactIndex::new(&declarations);
        let (index, work) =
            LocalFactSelectionIndex::new(&shared, &declarations, &[]).expect("facts are unique");
        assert_eq!(work, LocalFactSelectionIndexWork::default());
        let facts = select_materialization_facts(
            &FunctionInstanceKey::Definition(function.clone()),
            &selection_body,
            &index,
            &AHashMap::from([(
                FunctionInstanceKey::Definition(function.clone()),
                Arc::from("probe"),
            )]),
            &mut LocalMaterializationFactInterner::default(),
        )
        .unwrap();

        let destructor_symbol = facts
            .callables
            .iter()
            .find(|fact| fact.identity == FunctionInstanceKey::Definition(destructor.clone()))
            .expect("the selected nominal contributes its destructor callable")
            .symbol
            .as_ref();
        assert!(destructor_symbol.ends_with(".__drop"));

        materialize_canonical_body_for_test(
            &crate::body_query::CanonicalBody::Ordinary {
                anchor_origin: 0,
                owner: function,
                body: body(),
            },
            rue_span::Span::with_file(rue_span::FileId::new(3), 100, 200),
            &facts.declarations,
            &facts.anonymous_nominals,
            &facts.callables,
            &facts.nominal_metadata,
            &facts.modules,
            &[],
            &[],
        )
        .expect("fallback destructor symbols materialize without violating AIR invariants");
    }

    #[test]
    fn anonymous_fact_selection_preserves_the_carried_source_symbol() {
        use rue_rir::{RirStructuralAnchor, RirStructuralPathSegment};

        let module = ModuleId::from_validated_canonical("main.rue");
        let function = definition(module, StableDefinitionKind::Function, "probe", None);
        let identity = crate::AnonymousNominalKey {
            kind: crate::AnonymousNominalKind::Struct,
            producer: crate::StableProducerId::Definition(function.clone()),
            anchor: RirStructuralAnchor::new(vec![
                RirStructuralPathSegment::Body,
                RirStructuralPathSegment::AnonymousType(0),
            ]),
        };
        let nominal = DurableAnonymousNominal::new(
            identity.clone(),
            DurableAnonymousNominalShape::Struct {
                fields: Arc::from([(Arc::from("value"), rue_air::SemanticImportType::I32)]),
                methods: Arc::from([]),

                thread_bound: false,
                unchecked_transfer_reason: None,
            },
            Arc::from([]),
            Arc::from([]),
        );
        let expected_symbol = crate::semantic_identity::anonymous_nominal_source_symbol(&identity);
        assert_eq!(nominal.source_symbol().as_ref(), expected_symbol);
        assert_eq!(
            nominal.anonymous_identity_digest(),
            crate::semantic_identity::anonymous_nominal_digest(&identity)
        );
        let shared = SharedDeclarationFactIndex::new(&[]);
        let (index, _) = LocalFactSelectionIndex::new(&shared, &[], std::slice::from_ref(&nominal))
            .expect("facts are unique");
        let symbols = AHashMap::from([(
            FunctionInstanceKey::Definition(function.clone()),
            Arc::from("probe"),
        )]);

        // One interner across both selections, so this also exercises the
        // sharing path rather than only the cold one.
        let mut interner = LocalMaterializationFactInterner::default();
        let mut select = |return_type| {
            let mut body = body();
            body.return_type = return_type;
            select_materialization_facts(
                &FunctionInstanceKey::Definition(function.clone()),
                &body,
                &index,
                &symbols,
                &mut interner,
            )
            .unwrap()
        };
        let full = select(rue_air::SemanticImportType::AnonymousNominal(
            identity.clone(),
        ));
        let opaque = select(rue_air::SemanticImportType::PtrConst(Arc::new(
            rue_air::SemanticImportType::AnonymousNominal(identity),
        )));

        assert!(Arc::ptr_eq(
            nominal.source_symbol(),
            full.anonymous_nominals[0].source_symbol()
        ));
        assert!(Arc::ptr_eq(
            nominal.source_symbol(),
            opaque.anonymous_nominals[0].source_symbol()
        ));
        assert!(matches!(
            &opaque.anonymous_nominals[0].shape,
            DurableAnonymousNominalShape::Struct { fields, methods, .. }
                if fields.is_empty() && methods.is_empty()
        ));
    }

    #[test]
    fn anonymous_fact_selection_index_rejects_conflicting_duplicate_identity() {
        use rue_rir::{RirStructuralAnchor, RirStructuralPathSegment};

        let function = definition(
            ModuleId::from_validated_canonical("main.rue"),
            StableDefinitionKind::Function,
            "probe",
            None,
        );
        let identity = crate::AnonymousNominalKey {
            kind: crate::AnonymousNominalKind::Struct,
            producer: crate::StableProducerId::Definition(function),
            anchor: RirStructuralAnchor::new(vec![
                RirStructuralPathSegment::Body,
                RirStructuralPathSegment::AnonymousType(0),
            ]),
        };
        let original = DurableAnonymousNominal::new(
            identity.clone(),
            DurableAnonymousNominalShape::Struct {
                fields: Arc::from([(Arc::from("value"), rue_air::SemanticImportType::I32)]),
                methods: Arc::from([]),

                thread_bound: false,
                unchecked_transfer_reason: None,
            },
            Arc::from([]),
            Arc::from([]),
        );
        let counterfeit = original.with_shape(DurableAnonymousNominalShape::Struct {
            fields: Arc::from([(Arc::from("counterfeit"), rue_air::SemanticImportType::I64)]),
            methods: Arc::from([]),

            thread_bound: false,
            unchecked_transfer_reason: None,
        });
        let shared = SharedDeclarationFactIndex::new(&[]);
        assert!(matches!(
            LocalFactSelectionIndex::new(&shared, &[], &[original, counterfeit]),
            Err(LocalFactSelectionFailure::ConflictingAnonymous(found))
                if found == identity
        ));
    }

    #[test]
    fn anonymous_fact_selection_resolves_empty_specialization_alias_canonically() {
        let function = definition(
            ModuleId::from_validated_canonical("main.rue"),
            StableDefinitionKind::Function,
            "probe",
            None,
        );
        let canonical = crate::AnonymousNominalKey {
            kind: crate::AnonymousNominalKind::Struct,
            producer: crate::StableProducerId::Function(Node::new(
                FunctionInstanceKey::Definition(function.clone()),
            )),
            anchor: rue_rir::RirStructuralAnchor::new(vec![
                rue_rir::RirStructuralPathSegment::Body,
                rue_rir::RirStructuralPathSegment::AnonymousType(0),
            ]),
        };
        let mut alias = canonical.clone();
        alias.producer =
            crate::StableProducerId::Function(Node::new(FunctionInstanceKey::Specialization {
                base: Node::new(FunctionInstanceKey::Definition(function.clone())),
                arguments: crate::CanonicalArguments::default(),
            }));
        let nominal = DurableAnonymousNominal::new(
            canonical.clone(),
            DurableAnonymousNominalShape::Struct {
                fields: Arc::from([]),
                methods: Arc::from([]),

                thread_bound: false,
                unchecked_transfer_reason: None,
            },
            Arc::from([]),
            Arc::from([]),
        );
        let shared = SharedDeclarationFactIndex::new(&[]);
        let (index, _) = LocalFactSelectionIndex::new(&shared, &[], std::slice::from_ref(&nominal))
            .expect("canonical fact is unique");
        let mut selection_body = body();
        selection_body.return_type = rue_air::SemanticImportType::AnonymousNominal(alias);
        let selected = select_materialization_facts(
            &FunctionInstanceKey::Definition(function.clone()),
            &selection_body,
            &index,
            &AHashMap::from([(
                FunctionInstanceKey::Definition(function),
                Arc::from("probe"),
            )]),
            &mut LocalMaterializationFactInterner::default(),
        )
        .expect("empty-specialization spelling selects the canonical fact");
        assert_eq!(selected.anonymous_nominals.len(), 1);
        assert_eq!(selected.anonymous_nominals[0].identity, canonical);
    }

    #[test]
    fn anonymous_destructor_instances_keep_the_cleanup_callable_kind() {
        let destructor = FunctionInstanceKey::AnonymousMember {
            owner: Node::new(crate::TypeInstanceKey::I32),
            member: crate::AnonymousMemberKey {
                kind: crate::AnonymousMemberKind::Destructor,
                name: Arc::from("__drop"),
            },
        };
        assert_eq!(
            callable_kind_for_identity(&destructor),
            rue_air::AnalyzedCallableKind::Destructor
        );
        assert_eq!(
            callable_kind_for_identity(&FunctionInstanceKey::Specialization {
                base: Node::new(destructor),
                arguments: crate::CanonicalArguments::default(),
            }),
            rue_air::AnalyzedCallableKind::Destructor
        );
    }
}
