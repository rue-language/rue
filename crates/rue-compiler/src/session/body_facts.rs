//! What the analysis knows of the types and places in a function, for tools
//! that move its code (ADR-0099 named refactorings).
//!
//! Like [`super::resolved_uses`] this is a projection of the canonical rooted
//! body graph: the type of every expression, and for every place the code
//! names whether it is read, moved, lent or written, as semantic analysis
//! decided it. It is asked for by function, since a program has too many
//! expressions to list them all for every request.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::ResolvedDefinitionId;
use super::rooted_artifacts::RootedBodyGraph;
use crate::durable_semantics::{
    DurableAnonymousNominalShape, DurableDeclarationPayload, DurableType,
};
use crate::{CompileErrors, CompileOptions, CompilerSession, StableDefinitionKey};

/// A type, as far as its name can be written.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ResolvedType {
    /// One the compiler defines, under its own name: `i32`, `()`, `str`.
    Builtin(Arc<str>),
    Named(ResolvedDefinitionId),
    Array(Box<ResolvedType>, u64),
    /// `ptr const T`, or `ptr mut T`.
    Pointer {
        mutable: bool,
        to: Box<ResolvedType>,
    },
    Slice(Box<ResolvedType>),
    /// What a function that returns a type built, with the comptime arguments
    /// it was given.
    Built {
        by: ResolvedDefinitionId,
        types: Vec<ResolvedType>,
        values: Vec<Arc<str>>,
    },
    /// Anything else, which has no name to write.
    Unnamed,
}

/// A type and what may be done with its values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyType {
    pub ty: ResolvedType,
    /// Using a value copies it.
    pub is_copy: bool,
    /// The first type with a destructor that a value is or holds. What std's
    /// own type functions build counts only for what it is told to hold.
    pub destructor: Option<ResolvedDefinitionId>,
}

/// What code does with a place it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PlaceAccess {
    /// Its value is copied, compared or looked into.
    Read,
    Move,
    Borrow,
    Inout,
    Write,
}

/// One use of a place that starts at a local or a parameter.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PlaceUse {
    pub start: u32,
    pub end: u32,
    pub access: PlaceAccess,
    /// A field or an element of it, not the whole.
    pub is_part: bool,
    /// The type of the whole local or parameter, as an index into
    /// [`BodyFacts::types`].
    pub of: u32,
}

/// One analysed instance of a body. A generic function has one for each set
/// of arguments it is used with. Ranges are in the body's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BodyFacts {
    pub file: u32,
    pub start: u32,
    pub end: u32,
    /// The types the comptime type parameters in scope stand for, in order:
    /// the function's own, or for a method those of the type function.
    pub type_arguments: Vec<ResolvedType>,
    pub types: Vec<BodyType>,
    /// What the body gives, as an index into `types`.
    pub result: u32,
    /// The type of each expression, as an index into `types`. Where several
    /// are written with the same text the last is the outermost.
    pub expressions: Vec<(u32, u32, u32)>,
    /// The type of each local, by the range of its declaration.
    pub locals: Vec<(u32, u32, u32)>,
    pub places: Vec<PlaceUse>,
}

impl ResolvedType {
    fn new(ty: &DurableType) -> Self {
        use rue_air::SemanticImportType as T;
        let name = match ty {
            T::Nominal(key) if !key.name().starts_with('\0') => {
                return Self::Named(ResolvedDefinitionId::from_key(key));
            }
            T::Array { element, len } => return Self::Array(Box::new(Self::new(element)), *len),
            T::PtrConst(to) | T::PtrMut(to) => {
                return Self::Pointer {
                    mutable: matches!(ty, T::PtrMut(_)),
                    to: Box::new(Self::new(to)),
                };
            }
            T::Slice { element, .. } => return Self::Slice(Box::new(Self::new(element))),
            T::AnonymousNominal(key) => return Self::anonymous(key),
            T::BuiltinNominal { name, .. } => name,
            T::I8 => "i8",
            T::I16 => "i16",
            T::I32 => "i32",
            T::I64 => "i64",
            T::U8 => "u8",
            T::U16 => "u16",
            T::U32 => "u32",
            T::U64 => "u64",
            T::Bool => "bool",
            T::Unit => "()",
            T::Never => "!",
            T::ComptimeType => "type",
            T::F32 => "f32",
            T::F64 => "f64",
            T::Nominal(_)
            | T::ComptimeFloat
            | T::Function { .. }
            | T::Module(_)
            | T::GenericParameter(_) => return Self::Unnamed,
        };
        Self::Builtin(Arc::from(name))
    }

    fn anonymous(key: &crate::AnonymousNominalKey) -> Self {
        use rue_air::{CanonicalArgumentValue as V, StableProducerId};
        // A second type in one function, or a type in a method, is not what
        // a call of the function gives.
        let by = match &key.producer {
            StableProducerId::Function(function) => {
                crate::semantic_identity::function_base_definition(function)
            }
            StableProducerId::Definition(_) => None,
        };
        let (Some(by), Some(arguments)) = (by, key.producer_arguments()) else {
            return Self::Unnamed;
        };
        let values = arguments
            .values
            .iter()
            .map(|value| match value {
                V::Integer(value) => Some(Arc::from(value.to_string())),
                V::Bool(value) => Some(Arc::from(value.to_string())),
                _ => None,
            })
            .collect::<Option<Vec<_>>>();
        match values {
            Some(values) => Self::Built {
                by: ResolvedDefinitionId::from_key(by),
                types: arguments.types.iter().map(Self::instance).collect(),
                values,
            },
            None => Self::Unnamed,
        }
    }

    fn instance(ty: &crate::TypeInstanceKey) -> Self {
        Self::new(&crate::semantic_identity::semantic_type_from_instance(ty))
    }
}

/// The declarations of the program, for what the values of a type do.
struct Nominals<'a> {
    named: BTreeMap<&'a StableDefinitionKey, &'a DurableDeclarationPayload>,
    anonymous: BTreeMap<&'a crate::AnonymousNominalKey, &'a DurableAnonymousNominalShape>,
    /// The types with a destructor, as module and name.
    dropped: BTreeSet<(&'a crate::ModuleId, &'a str)>,
}

impl<'a> Nominals<'a> {
    fn new(graph: &'a RootedBodyGraph) -> Self {
        Self {
            named: graph
                .declarations
                .iter()
                .map(|declaration| (&declaration.key, &declaration.payload))
                .collect(),
            anonymous: graph
                .anonymous_nominals
                .iter()
                .map(|nominal| (&nominal.identity, &nominal.shape))
                .collect(),
            dropped: graph
                .declarations
                .iter()
                .filter(|declaration| {
                    matches!(declaration.payload, DurableDeclarationPayload::Destructor)
                })
                .map(|declaration| {
                    let key = &declaration.key;
                    let of = key.owner().map_or(key.name(), |owner| owner.name());
                    (key.module(), of)
                })
                .collect(),
        }
    }

    /// Whether using a value copies it (spec 3.8:2).
    fn is_copy(&self, ty: &DurableType) -> bool {
        use rue_air::SemanticImportType as T;
        match ty {
            T::Nominal(key) => match self.named.get(key) {
                Some(DurableDeclarationPayload::Struct { is_copy, .. }) => *is_copy,
                Some(DurableDeclarationPayload::Enum { variants, .. }) => variants
                    .iter()
                    .flat_map(|(_, payload)| payload.iter())
                    .all(|ty| self.is_copy(ty)),
                _ => false,
            },
            T::Array { element, .. } => self.is_copy(element),
            T::AnonymousNominal(_) | T::Slice { .. } => false,
            _ => true,
        }
    }

    /// Adds nothing for a type already in `seen`.
    fn destructor(
        &self,
        ty: &DurableType,
        seen: &mut BTreeSet<DurableType>,
    ) -> Option<ResolvedDefinitionId> {
        use rue_air::SemanticImportType as T;
        if !seen.insert(ty.clone()) {
            return None;
        }
        match ty {
            T::Array { element, .. } => self.destructor(element, seen),
            T::Nominal(key) if self.dropped.contains(&(key.module(), key.name())) => {
                Some(ResolvedDefinitionId::from_key(key))
            }
            T::Nominal(key) => match self.named.get(key)? {
                DurableDeclarationPayload::Struct { fields, .. } => fields
                    .iter()
                    .find_map(|(_, field)| self.destructor(field, seen)),
                DurableDeclarationPayload::Enum { variants, .. } => variants
                    .iter()
                    .flat_map(|(_, payload)| payload.iter())
                    .find_map(|ty| self.destructor(ty, seen)),
                _ => None,
            },
            T::AnonymousNominal(key) => {
                let by = match &key.producer {
                    rue_air::StableProducerId::Function(function) => {
                        crate::semantic_identity::function_base_definition(function)
                    }
                    rue_air::StableProducerId::Definition(key) => Some(key),
                };
                let in_std = by.is_some_and(|by| by.module().is_trusted_standard_library());
                let shape = self.anonymous.get(key).copied();
                let own = match shape {
                    Some(DurableAnonymousNominalShape::Struct { methods, .. }) if !in_std => {
                        methods.iter().any(|method| &*method.name == "__drop")
                    }
                    _ => false,
                };
                if own {
                    return by.map(ResolvedDefinitionId::from_key);
                }
                // What it owns through a pointer is among its arguments.
                let arguments = key.producer_arguments().into_iter();
                arguments
                    .flat_map(|arguments| arguments.types.iter())
                    .map(crate::semantic_identity::semantic_type_from_instance)
                    .find_map(|ty| self.destructor(&ty, seen))
                    .or_else(|| match shape? {
                        DurableAnonymousNominalShape::Struct { fields, .. } => fields
                            .iter()
                            .find_map(|(_, field)| self.destructor(field, seen)),
                        DurableAnonymousNominalShape::Enum { variants } => variants
                            .iter()
                            .flat_map(|(_, payload)| payload.iter())
                            .find_map(|ty| self.destructor(ty, seen)),
                    })
            }
            _ => None,
        }
    }
}

impl CompilerSession {
    /// The facts of every analysed body that contains one of `places`, each a
    /// file and an offset, under the analysis rooted by `selections`, or with
    /// none of [`Self::resolved_uses_everywhere`]'s.
    pub(crate) fn body_facts(
        &mut self,
        options: &CompileOptions,
        selections: &[crate::RootSelection],
        places: &[(u32, u32)],
    ) -> Result<Vec<BodyFacts>, CompileErrors> {
        let cancellation = rue_query::CancellationToken::new();
        let mut found: Vec<BodyFacts> = Vec::new();
        let graphs = match selections {
            [] => vec![self.body_graph_everywhere(options, &cancellation)?.0],
            selections => self.rooted_body_graphs(options, selections, &cancellation)?,
        };
        for graph in graphs {
            let nominals = Nominals::new(&graph);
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
                let Some(locator) = self.body_locator(&graph, &closure_body.key, &cancellation)?
                else {
                    continue;
                };
                let (start, end) = body.source_range(&locator);
                let file = locator.file_id.0;
                let wanted = |&(of, at): &(u32, u32)| of == file && start <= at && at < end;
                if places.iter().any(wanted) {
                    let facts = facts_of(body, file, (start, end), &nominals);
                    if !found.contains(&facts) {
                        found.push(facts);
                    }
                }
            }
        }
        Ok(found)
    }
}

fn facts_of(
    canonical: &crate::body_query::CanonicalBody,
    file: u32,
    (base, end): (u32, u32),
    nominals: &Nominals<'_>,
) -> BodyFacts {
    use crate::body_query::CanonicalBody as C;
    use rue_air::SemanticBodyInstData as D;
    let body = canonical.semantic();
    let type_arguments = match canonical {
        C::Specialization { identity, .. } => identity
            .type_arguments
            .iter()
            .map(ResolvedType::new)
            .collect(),
        C::Anonymous { identity, .. } => {
            match crate::semantic_identity::function_specialization_base(identity) {
                crate::FunctionInstanceKey::AnonymousMember { owner, .. } => {
                    match ResolvedType::instance(owner) {
                        ResolvedType::Built { types, .. } => types,
                        _ => Vec::new(),
                    }
                }
                _ => Vec::new(),
            }
        }
        C::Ordinary { .. } => Vec::new(),
    };
    let mut types = Vec::new();
    let mut index: BTreeMap<DurableType, u32> = BTreeMap::new();
    let mut type_of = |ty: &DurableType| {
        *index.entry(ty.clone()).or_insert_with(|| {
            types.push(BodyType {
                ty: ResolvedType::new(ty),
                is_copy: nominals.is_copy(ty),
                destructor: nominals.destructor(ty, &mut BTreeSet::new()),
            });
            types.len() as u32 - 1
        })
    };
    let range = |anchor: rue_air::SemanticBodyAnchor| (base + anchor.start, base + anchor.end);
    let (mut expressions, mut locals) = (Vec::new(), Vec::new());
    // Reading a place is an instruction of its own, and what is done with the
    // value is the instruction that takes it.
    let mut accesses = BTreeMap::new();
    let mut uses = Vec::new();
    for (at, inst) in body.instructions.iter().enumerate() {
        let (start, end) = range(inst.anchor);
        let part = |place: &u32| {
            let place = body.places.get(*place as usize)?;
            let named = matches!(
                place.base,
                rue_air::AirPlaceBase::Local(_) | rue_air::AirPlaceBase::Param(_)
            );
            named.then_some((!place.projections.is_empty(), &place.base_type))
        };
        let stored = |value: &u32| Some((false, &body.instructions.get(*value as usize)?.ty));
        let (place, access) = match &inst.data {
            D::Load { .. } | D::Param { .. } => (Some((false, &inst.ty)), PlaceAccess::Read),
            D::PlaceRead { place } => (part(place), PlaceAccess::Read),
            D::Store { value, .. } | D::ParamStore { value, .. } => {
                (stored(value), PlaceAccess::Write)
            }
            D::PlaceWrite { place, .. } => (part(place), PlaceAccess::Write),
            _ => (None, PlaceAccess::Read),
        };
        if let Some((is_part, of)) = place {
            uses.push((at as u32, start, end, is_part, access, type_of(of)));
        }
        match &inst.data {
            D::MarkMoved { value, .. } => {
                accesses.insert(*value, PlaceAccess::Move);
            }
            D::Call { args, .. }
            | D::AccessorCall { args, .. }
            | D::RuntimeCall { args, .. }
            | D::CallSpecialized { args, .. }
            | D::Intrinsic { args, .. }
            | D::CallIndirect { args, .. } => {
                for argument in args.iter() {
                    match argument.mode {
                        rue_air::AirArgMode::Normal => continue,
                        rue_air::AirArgMode::Inout => {
                            accesses.insert(argument.value, PlaceAccess::Inout)
                        }
                        rue_air::AirArgMode::Borrow => {
                            accesses.insert(argument.value, PlaceAccess::Borrow)
                        }
                    };
                }
            }
            D::Alloc { init, .. } => {
                if let Some(init) = body.instructions.get(*init as usize) {
                    locals.push((start, end, type_of(&init.ty)));
                }
            }
            _ => {}
        }
        let is_value = !matches!(
            inst.data,
            D::Alloc { .. }
                | D::Store { .. }
                | D::ParamStore { .. }
                | D::PlaceWrite { .. }
                | D::StorageLive { .. }
                | D::StorageDead { .. }
                | D::Drop { .. }
        );
        if is_value {
            expressions.push((start, end, type_of(&inst.ty)));
        }
    }
    let mut places = uses
        .into_iter()
        .map(|(at, start, end, is_part, access, of)| PlaceUse {
            start,
            end,
            access: accesses.get(&at).copied().unwrap_or(access),
            is_part,
            of,
        })
        .collect::<Vec<_>>();
    places.sort_unstable();
    places.dedup();
    BodyFacts {
        file,
        start: base,
        end,
        type_arguments,
        result: type_of(&body.return_type),
        types,
        expressions,
        locals,
        places,
    }
}
