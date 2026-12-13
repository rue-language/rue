//! The typed authority for intrinsic semantics.
//!
//! An intrinsic's spelling is retained on AIR for diagnostics and stable
//! presentation, but this operation is the only value consumed by later
//! phases.  In particular, runtime helper identity is derived from this value
//! rather than carried in a second optional channel.

use rue_builtins::IntrinsicName;

use crate::{
    Air, AirArgMode, AirInstData, AirProjection, AirRef, EnumDef, FrozenTypeInternPool,
    RuntimeAirArgument, RuntimeAirType, RuntimeCallKind, Type, TypeInternPool, TypeKind,
};

/// The structural origin of an AIR intrinsic operand.
///
/// Most intrinsics consume ordinary rvalues. Address-taking intrinsics instead
/// require a durable place read, and `@field_ptr` additionally requires that
/// the read's final projection select a field. Keeping this evidence beside
/// the operand's type and mode lets durable import and CFG construction apply
/// one complete contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntrinsicAirArgumentSource {
    Value,
    Load,
    Param,
    PlaceRead { terminal_field: bool },
}

/// One argument presented to the shared operation-level AIR validator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IntrinsicAirArgument {
    pub ty: Type,
    pub mode: AirArgMode,
    pub source: IntrinsicAirArgumentSource,
}

impl IntrinsicAirArgument {
    /// Describe an ordinary computed value. Tests and post-AIR consumers that
    /// do not carry a place operand use this constructor.
    pub const fn value(ty: Type, mode: AirArgMode) -> Self {
        Self {
            ty,
            mode,
            source: IntrinsicAirArgumentSource::Value,
        }
    }

    #[cfg(test)]
    const fn load(ty: Type, mode: AirArgMode) -> Self {
        Self {
            ty,
            mode,
            source: IntrinsicAirArgumentSource::Load,
        }
    }

    #[cfg(test)]
    const fn field_place_read(ty: Type, mode: AirArgMode) -> Self {
        Self {
            ty,
            mode,
            source: IntrinsicAirArgumentSource::PlaceRead {
                terminal_field: true,
            },
        }
    }
}

/// Build the exact operand descriptor consumed by [`IntrinsicOperation::validate_call`].
/// Both durable import and CFG construction call this function on their AIR,
/// so provenance cannot drift between the two trust boundaries.
pub fn intrinsic_air_argument_with_place_lookup(
    air: &Air,
    value: AirRef,
    mode: AirArgMode,
    terminal_field: impl FnOnce(crate::AirPlaceRef) -> bool,
) -> IntrinsicAirArgument {
    let instruction = air.get(value);
    let source = match &instruction.data {
        AirInstData::Load { .. } => IntrinsicAirArgumentSource::Load,
        AirInstData::Param { .. } => IntrinsicAirArgumentSource::Param,
        AirInstData::PlaceRead { place } => IntrinsicAirArgumentSource::PlaceRead {
            terminal_field: terminal_field(*place),
        },
        _ => IntrinsicAirArgumentSource::Value,
    };
    IntrinsicAirArgument {
        ty: instruction.ty,
        mode,
        source,
    }
}

/// Build an intrinsic operand descriptor from a fully constructed AIR owner.
pub fn intrinsic_air_argument(air: &Air, value: AirRef, mode: AirArgMode) -> IntrinsicAirArgument {
    intrinsic_air_argument_with_place_lookup(air, value, mode, |place| {
        let place = air.get_place(place);
        matches!(
            air.get_place_projections(place).last(),
            Some(AirProjection::Field { .. })
        )
    })
}

/// Type-pool operations needed to validate and marshal an intrinsic call.
/// Implementations for both mutable semantic-import pools and frozen CFG pools
/// keep the operation validator single-sourced across phase boundaries.
pub trait RuntimeAirTypePool {
    fn runtime_air_type(&self, ty: Type) -> Option<RuntimeAirType>;
    fn runtime_air_result_type(&self, ty: Type) -> Option<RuntimeAirType>;
    fn ptr_const_def(&self, id: crate::PtrConstTypeId) -> Type;
    fn ptr_mut_def(&self, id: crate::PtrMutTypeId) -> Type;
    fn array_def(&self, id: crate::ArrayTypeId) -> (Type, u64);
}

/// Whether a pool text-view classification is one of the two-word string
/// views: `str` or `Str(N)`. A `[T]` slice is a view too, but it is not text.
fn is_text_view(kind: Option<crate::TextViewKind>) -> bool {
    matches!(
        kind,
        Some(crate::TextViewKind::Str | crate::TextViewKind::StrFixed(_))
    )
}

/// Convert an AIR value type to the compact type vocabulary used by the
/// runtime-call manifest.  This is shared by durable import and CFG so the
/// manifest remains the sole authority for runtime intrinsic call shapes.
fn runtime_air_type_in_pool(pool: &TypeInternPool, ty: Type) -> Option<RuntimeAirType> {
    if ty.as_function().is_some() {
        return Some(RuntimeAirType::CodePointer);
    }
    if ty == Type::UNIT {
        return Some(RuntimeAirType::Unit);
    }
    if ty == Type::I64 {
        return Some(RuntimeAirType::I64);
    }
    if ty == Type::U64 {
        return Some(RuntimeAirType::U64);
    }
    if ty == Type::U32 {
        return Some(RuntimeAirType::U32);
    }
    if ty == Type::BOOL {
        return Some(RuntimeAirType::Bool);
    }
    if ty == Type::NEVER {
        return Some(RuntimeAirType::Never);
    }
    if let TypeKind::Array(array) = ty.kind() {
        let (element, length) = pool.array_def(array);
        if element == Type::U64 && length == rue_runtime_abi::FAILURE_REPORT_SLOTS as u64 {
            return Some(RuntimeAirType::FailureReport);
        }
    }
    if ty.is_signed() {
        return Some(RuntimeAirType::SignedInteger);
    }
    if ty.is_unsigned() {
        return Some(RuntimeAirType::UnsignedInteger);
    }
    if let TypeKind::Struct(struct_id) = ty.kind()
        && (pool.is_strbuf(struct_id) || is_text_view(pool.text_view_kind(struct_id)))
    {
        return Some(RuntimeAirType::Text);
    }
    if let Some(ptr) = ty.as_ptr_const()
        && pool.ptr_const_def(ptr) == Type::U8
    {
        return Some(RuntimeAirType::ConstBytePointer);
    }
    if let Some(ptr) = ty.as_ptr_mut() {
        return Some(if pool.ptr_mut_def(ptr) == Type::U8 {
            RuntimeAirType::MutBytePointer
        } else {
            RuntimeAirType::MutPointer
        });
    }
    None
}

/// Convert an intrinsic result type to the runtime manifest vocabulary.
fn runtime_air_result_type_in_pool(pool: &TypeInternPool, ty: Type) -> Option<RuntimeAirType> {
    if ty == Type::U8 {
        return Some(RuntimeAirType::U8);
    }
    if let TypeKind::Struct(struct_id) = ty.kind()
        && pool.is_strbuf(struct_id)
    {
        return Some(RuntimeAirType::StrBuf);
    }
    if let TypeKind::Array(array) = ty.kind()
        && is_runtime_text_words(pool.array_def(array))
    {
        return Some(RuntimeAirType::StrBuf);
    }
    if let TypeKind::Enum(enum_id) = ty.kind() {
        let definition = pool.enum_def(enum_id);
        let payload = exact_option_payload(&definition)?;
        if let TypeKind::Struct(struct_id) = payload.kind()
            && pool.is_strbuf(struct_id)
        {
            return Some(RuntimeAirType::OptionStrBuf);
        }
        return Some(match payload {
            Type::I32 => RuntimeAirType::OptionI32,
            Type::I64 => RuntimeAirType::OptionI64,
            Type::U32 => RuntimeAirType::OptionU32,
            Type::U64 => RuntimeAirType::OptionU64,
            _ => return None,
        });
    }
    runtime_air_type_in_pool(pool, ty)
}

/// Whether `ty` is the raw machine-word spelling of the runtime's
/// `StrBufResult` out-pointer shape.
///
/// A source `StrBuf` is the ordinary way to receive one of these, but a
/// *compiler-synthesized* body may not name a standard-library declaration —
/// the structural error printer is demanded by a `?` or an assertion, not by a
/// call the request's closure walked, so anything it named would have to be
/// scheduled into that closure after the fact. Such a body receives the
/// helper's `{ptr, cap, len}` triple as the three machine words it already is.
/// Every Rue target is 64-bit, so this array and that triple have one layout.
pub fn is_runtime_text_words((element, len): (Type, u64)) -> bool {
    element == Type::U64
        && len
            == rue_runtime_abi::AggregateShapeId::StrBufResult
                .shape()
                .slots
                .len() as u64
}

/// Return the payload of the one accepted Option layout. Runtime return
/// marshalling assumes a two-variant `Some(T) | None` enum, so accepting a
/// lookalike with extra variants or a payload-bearing `None` would make its
/// result-slot layout unsound.
fn exact_option_payload(definition: &EnumDef) -> Option<Type> {
    if definition.variant_count() != 2 {
        return None;
    }
    let mut some = None;
    let mut none = None;
    for (index, name) in definition.variants.iter().enumerate() {
        match name.as_ref() {
            "Some" if some.replace(index).is_none() => {}
            "None" if none.replace(index).is_none() => {}
            _ => return None,
        }
    }
    let some = some?;
    let none = none?;
    let [payload] = definition.variant_payload(some) else {
        return None;
    };
    if !definition.variant_payload(none).is_empty() {
        return None;
    }
    Some(*payload)
}

impl RuntimeAirTypePool for TypeInternPool {
    fn runtime_air_type(&self, ty: Type) -> Option<RuntimeAirType> {
        runtime_air_type_in_pool(self, ty)
    }

    fn runtime_air_result_type(&self, ty: Type) -> Option<RuntimeAirType> {
        runtime_air_result_type_in_pool(self, ty)
    }

    fn ptr_const_def(&self, id: crate::PtrConstTypeId) -> Type {
        self.ptr_const_def(id)
    }

    fn ptr_mut_def(&self, id: crate::PtrMutTypeId) -> Type {
        self.ptr_mut_def(id)
    }

    fn array_def(&self, id: crate::ArrayTypeId) -> (Type, u64) {
        self.array_def(id)
    }
}

impl RuntimeAirTypePool for FrozenTypeInternPool {
    fn runtime_air_type(&self, ty: Type) -> Option<RuntimeAirType> {
        if ty.as_function().is_some() {
            return Some(RuntimeAirType::CodePointer);
        }
        if ty == Type::UNIT {
            return Some(RuntimeAirType::Unit);
        }
        if ty == Type::I64 {
            return Some(RuntimeAirType::I64);
        }
        if ty == Type::U64 {
            return Some(RuntimeAirType::U64);
        }
        if ty == Type::U32 {
            return Some(RuntimeAirType::U32);
        }
        if ty == Type::BOOL {
            return Some(RuntimeAirType::Bool);
        }
        if ty == Type::NEVER {
            return Some(RuntimeAirType::Never);
        }
        if let TypeKind::Array(array) = ty.kind() {
            let (element, length) = self.array_def(array);
            if element == Type::U64 && length == rue_runtime_abi::FAILURE_REPORT_SLOTS as u64 {
                return Some(RuntimeAirType::FailureReport);
            }
        }
        if ty.is_signed() {
            return Some(RuntimeAirType::SignedInteger);
        }
        if ty.is_unsigned() {
            return Some(RuntimeAirType::UnsignedInteger);
        }
        if let TypeKind::Struct(struct_id) = ty.kind()
            && (self.is_strbuf(struct_id) || is_text_view(self.text_view_kind(struct_id)))
        {
            return Some(RuntimeAirType::Text);
        }
        if let Some(ptr) = ty.as_ptr_const()
            && self.ptr_const_def(ptr) == Type::U8
        {
            return Some(RuntimeAirType::ConstBytePointer);
        }
        if let Some(ptr) = ty.as_ptr_mut() {
            return Some(if self.ptr_mut_def(ptr) == Type::U8 {
                RuntimeAirType::MutBytePointer
            } else {
                RuntimeAirType::MutPointer
            });
        }
        None
    }

    fn runtime_air_result_type(&self, ty: Type) -> Option<RuntimeAirType> {
        if ty == Type::U8 {
            return Some(RuntimeAirType::U8);
        }
        if let TypeKind::Struct(struct_id) = ty.kind()
            && self.is_strbuf(struct_id)
        {
            return Some(RuntimeAirType::StrBuf);
        }
        if let TypeKind::Array(array) = ty.kind()
            && is_runtime_text_words(self.array_def(array))
        {
            return Some(RuntimeAirType::StrBuf);
        }
        if let TypeKind::Enum(enum_id) = ty.kind() {
            let definition = self.enum_def(enum_id);
            let payload = exact_option_payload(definition)?;
            if let TypeKind::Struct(struct_id) = payload.kind()
                && self.is_strbuf(struct_id)
            {
                return Some(RuntimeAirType::OptionStrBuf);
            }
            return Some(match payload {
                Type::I32 => RuntimeAirType::OptionI32,
                Type::I64 => RuntimeAirType::OptionI64,
                Type::U32 => RuntimeAirType::OptionU32,
                Type::U64 => RuntimeAirType::OptionU64,
                _ => return None,
            });
        }
        self.runtime_air_type(ty)
    }

    fn ptr_const_def(&self, id: crate::PtrConstTypeId) -> Type {
        self.ptr_const_def(id)
    }

    fn ptr_mut_def(&self, id: crate::PtrMutTypeId) -> Type {
        self.ptr_mut_def(id)
    }

    fn array_def(&self, id: crate::ArrayTypeId) -> (Type, u64) {
        self.array_def(id)
    }
}

pub fn runtime_air_type(pool: &impl RuntimeAirTypePool, ty: Type) -> Option<RuntimeAirType> {
    pool.runtime_air_type(ty)
}

pub fn runtime_air_result_type(pool: &impl RuntimeAirTypePool, ty: Type) -> Option<RuntimeAirType> {
    pool.runtime_air_result_type(ty)
}

/// A total, semantically selected intrinsic operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IntrinsicOperation {
    AssertFailed,
    BoundsCheck,
    DebugI64,
    DebugU64,
    DebugBool,
    /// `@dbg` of an `f32`/`f64`: the arguments are the value's bit pattern as
    /// `u64` and its `u32` width discriminator (ADR-0065 §6).
    DebugFloat,
    DebugStr,
    ReadLine,
    ParseI32,
    ParseI64,
    ParseU32,
    ParseU64,
    RandomU32,
    RandomU64,
    PtrToInt,
    IntToPtr,
    PtrRead,
    PtrReadUnaligned,
    PtrWrite,
    PtrWriteUnaligned,
    PtrOffset,
    Alloc,
    AllocZeroed,
    Free,
    Realloc,
    Resize,
    ByteCopy,
    ByteMove,
    ByteSet,
    ArgCount,
    ArgPtr,
    ArgLen,
    EnvCount,
    EnvPtr,
    EnvLen,
    Raw,
    RawMut,
    FieldPtr,
    Syscall,
    BitCast,
    IntToFloat,
    FloatToInt,
    FloatCast,
    TotalCmp,
    /// `@sqrt(x)`: IEEE-754 correctly rounded square root of an `f32`/`f64`.
    FloatSqrt,
    /// `@floor(x)`: round toward negative infinity to an integral float.
    FloatFloor,
    /// `@ceil(x)`: round toward positive infinity to an integral float.
    FloatCeil,
    /// `@trunc(x)`: round toward zero to an integral float.
    FloatTrunc,
    /// `@round(x)`: round to the nearest integral float, ties away from zero.
    FloatRound,
}

/// The register width of an integer or float scalar, for same-width
/// reinterpretation checks; `None` for every other type.
fn scalar_bits(ty: Type) -> Option<u32> {
    if let Some(integer) = ty.integer_semantics() {
        Some(integer.bits())
    } else if ty == Type::F32 {
        Some(32)
    } else if ty == Type::F64 {
        Some(64)
    } else {
        None
    }
}

impl IntrinsicOperation {
    /// Every semantic identity, kept in one place so consumers and tests can
    /// prove that dispatch remains exhaustive when a new intrinsic is added.
    pub const ALL: [Self; 49] = [
        Self::AssertFailed,
        Self::BoundsCheck,
        Self::DebugI64,
        Self::DebugU64,
        Self::DebugBool,
        Self::DebugFloat,
        Self::DebugStr,
        Self::ReadLine,
        Self::ParseI32,
        Self::ParseI64,
        Self::ParseU32,
        Self::ParseU64,
        Self::RandomU32,
        Self::RandomU64,
        Self::PtrToInt,
        Self::IntToPtr,
        Self::PtrRead,
        Self::PtrReadUnaligned,
        Self::PtrWrite,
        Self::PtrWriteUnaligned,
        Self::PtrOffset,
        Self::Alloc,
        Self::AllocZeroed,
        Self::Free,
        Self::Realloc,
        Self::Resize,
        Self::ByteCopy,
        Self::ByteMove,
        Self::ByteSet,
        Self::ArgCount,
        Self::ArgPtr,
        Self::ArgLen,
        Self::EnvCount,
        Self::EnvPtr,
        Self::EnvLen,
        Self::Raw,
        Self::RawMut,
        Self::FieldPtr,
        Self::Syscall,
        Self::BitCast,
        Self::IntToFloat,
        Self::FloatToInt,
        Self::FloatCast,
        Self::TotalCmp,
        Self::FloatSqrt,
        Self::FloatFloor,
        Self::FloatCeil,
        Self::FloatTrunc,
        Self::FloatRound,
    ];

    /// The intrinsic spelling this operation is written with, as a row of the
    /// one intrinsic table. Several operations intentionally select the same
    /// row (the panic and debug families), so this is a diagnostic and display
    /// identity rather than a dispatch key.
    pub const fn intrinsic_name(self) -> IntrinsicName {
        match self {
            Self::AssertFailed | Self::BoundsCheck => IntrinsicName::Assert,
            Self::DebugI64
            | Self::DebugU64
            | Self::DebugBool
            | Self::DebugFloat
            | Self::DebugStr => IntrinsicName::Dbg,
            Self::ReadLine => IntrinsicName::ReadLine,
            Self::ParseI32 => IntrinsicName::ParseI32,
            Self::ParseI64 => IntrinsicName::ParseI64,
            Self::ParseU32 => IntrinsicName::ParseU32,
            Self::ParseU64 => IntrinsicName::ParseU64,
            Self::RandomU32 => IntrinsicName::RandomU32,
            Self::RandomU64 => IntrinsicName::RandomU64,
            Self::PtrToInt => IntrinsicName::PtrToInt,
            Self::IntToPtr => IntrinsicName::IntToPtr,
            Self::PtrRead => IntrinsicName::PtrRead,
            Self::PtrReadUnaligned => IntrinsicName::PtrReadUnaligned,
            Self::PtrWrite => IntrinsicName::PtrWrite,
            Self::PtrWriteUnaligned => IntrinsicName::PtrWriteUnaligned,
            Self::PtrOffset => IntrinsicName::PtrOffset,
            Self::Alloc => IntrinsicName::Alloc,
            Self::AllocZeroed => IntrinsicName::AllocZeroed,
            Self::Free => IntrinsicName::Free,
            Self::Realloc => IntrinsicName::Realloc,
            Self::Resize => IntrinsicName::Resize,
            Self::ByteCopy => IntrinsicName::ByteCopy,
            Self::ByteMove => IntrinsicName::ByteMove,
            Self::ByteSet => IntrinsicName::ByteSet,
            Self::ArgCount => IntrinsicName::ArgCount,
            Self::ArgPtr => IntrinsicName::ArgPtr,
            Self::ArgLen => IntrinsicName::ArgLen,
            Self::EnvCount => IntrinsicName::EnvCount,
            Self::EnvPtr => IntrinsicName::EnvPtr,
            Self::EnvLen => IntrinsicName::EnvLen,
            Self::Raw => IntrinsicName::Raw,
            Self::RawMut => IntrinsicName::RawMut,
            Self::FieldPtr => IntrinsicName::FieldPtr,
            Self::Syscall => IntrinsicName::Syscall,
            Self::BitCast => IntrinsicName::BitCast,
            Self::IntToFloat => IntrinsicName::IntToFloat,
            Self::FloatToInt => IntrinsicName::FloatToInt,
            Self::FloatCast => IntrinsicName::FloatCast,
            Self::TotalCmp => IntrinsicName::TotalCmp,
            Self::FloatSqrt => IntrinsicName::Sqrt,
            Self::FloatFloor => IntrinsicName::Floor,
            Self::FloatCeil => IntrinsicName::Ceil,
            Self::FloatTrunc => IntrinsicName::Trunc,
            Self::FloatRound => IntrinsicName::Round,
        }
    }

    /// The canonical spelling used for diagnostics and display, read from the
    /// selected table row rather than restated here. This is not used for
    /// semantic dispatch.
    pub const fn expected_spelling(self) -> &'static str {
        self.intrinsic_name().spelling()
    }

    /// Whether this is one of the unary float-to-same-float operations
    /// (`@sqrt`, `@floor`, `@ceil`, `@trunc`, `@round`).
    pub const fn is_float_unary(self) -> bool {
        matches!(
            self,
            Self::FloatSqrt
                | Self::FloatFloor
                | Self::FloatCeil
                | Self::FloatTrunc
                | Self::FloatRound
        )
    }

    pub fn from_runtime_call(runtime: RuntimeCallKind) -> Option<Self> {
        Some(match runtime {
            RuntimeCallKind::AssertFailed => Self::AssertFailed,
            RuntimeCallKind::BoundsCheck => Self::BoundsCheck,
            RuntimeCallKind::DebugI64 => Self::DebugI64,
            RuntimeCallKind::DebugU64 => Self::DebugU64,
            RuntimeCallKind::DebugBool => Self::DebugBool,
            RuntimeCallKind::DebugFloat => Self::DebugFloat,
            RuntimeCallKind::DebugStr => Self::DebugStr,
            RuntimeCallKind::ReadLine => Self::ReadLine,
            RuntimeCallKind::ParseI32 => Self::ParseI32,
            RuntimeCallKind::ParseI64 => Self::ParseI64,
            RuntimeCallKind::ParseU32 => Self::ParseU32,
            RuntimeCallKind::ParseU64 => Self::ParseU64,
            RuntimeCallKind::RandomU32 => Self::RandomU32,
            RuntimeCallKind::RandomU64 => Self::RandomU64,
            RuntimeCallKind::Alloc => Self::Alloc,
            RuntimeCallKind::AllocZeroed => Self::AllocZeroed,
            RuntimeCallKind::Free => Self::Free,
            RuntimeCallKind::Realloc => Self::Realloc,
            RuntimeCallKind::Resize => Self::Resize,
            RuntimeCallKind::ArgCount => Self::ArgCount,
            RuntimeCallKind::ArgPtr => Self::ArgPtr,
            RuntimeCallKind::ArgLen => Self::ArgLen,
            RuntimeCallKind::EnvCount => Self::EnvCount,
            RuntimeCallKind::EnvPtr => Self::EnvPtr,
            RuntimeCallKind::EnvLen => Self::EnvLen,
            RuntimeCallKind::ByteCopy => Self::ByteCopy,
            RuntimeCallKind::ByteMove => Self::ByteMove,
            RuntimeCallKind::ByteSet => Self::ByteSet,
            RuntimeCallKind::JoinInout => return None,
            RuntimeCallKind::StrByteAt
            | RuntimeCallKind::StrCharScalar
            | RuntimeCallKind::StrCharNext
            | RuntimeCallKind::StrCharScalarLossy
            | RuntimeCallKind::StrCharNextLossy
            | RuntimeCallKind::ToString
            | RuntimeCallKind::ToStringUnsigned
            | RuntimeCallKind::ToStringFloat
            | RuntimeCallKind::StrPrintAggregate
            | RuntimeCallKind::StrPrintProjected
            | RuntimeCallKind::StrPrintlnAggregate
            | RuntimeCallKind::StrPrintlnProjected
            | RuntimeCallKind::StrEprintAggregate
            | RuntimeCallKind::StrEprintProjected
            | RuntimeCallKind::StrEprintlnAggregate
            | RuntimeCallKind::StrEprintlnProjected
            // The ADR-0083 test channel has no intrinsic identity. The
            // dispatcher's own helpers are runner plumbing no source spelling
            // selects; the reporting helpers are reached by a test body's `?`
            // and by the assertion family, which emit the calls directly rather
            // than through an `IntrinsicOperation` — an assertion is a branch
            // around a pair of calls, not one conditional runtime call.
            | RuntimeCallKind::TestNormalizeProcess
            | RuntimeCallKind::TestComplete
            | RuntimeCallKind::TestFail
            | RuntimeCallKind::TestFailComparison
            | RuntimeCallKind::TestFailAssert
            | RuntimeCallKind::TestUsageError
            | RuntimeCallKind::Panic
            | RuntimeCallKind::PanicNoMessage
            // CFG construction emits this panic in place of a read through a
            // pointer to an uninhabited type (9.2:6f); the read itself keeps
            // its `PtrRead`/`PtrReadUnaligned` identity in AIR.
            | RuntimeCallKind::UninhabitedRead => return None,
        })
    }

    pub fn takes_place_address(self) -> bool {
        matches!(self, Self::Raw | Self::RawMut | Self::FieldPtr)
    }

    /// Whether the operation's result is a value read out of memory through
    /// its pointer operand, so that its result type is the pointee type
    /// (9.2:6b, 9.2:14k). A read whose pointee type is uninhabited has no
    /// value to produce and cannot complete (RUE-2548).
    pub fn reads_pointee(self) -> bool {
        matches!(self, Self::PtrRead | Self::PtrReadUnaligned)
    }

    /// Runtime-backed operations retain their ABI identity in this enum. Pure
    /// operations intentionally return `None` and never acquire a runtime
    /// metadata side channel.
    pub fn runtime_call(self) -> Option<RuntimeCallKind> {
        Some(match self {
            Self::AssertFailed => RuntimeCallKind::AssertFailed,
            Self::BoundsCheck => RuntimeCallKind::BoundsCheck,
            Self::ReadLine => RuntimeCallKind::ReadLine,
            Self::ParseI32 => RuntimeCallKind::ParseI32,
            Self::ParseI64 => RuntimeCallKind::ParseI64,
            Self::ParseU32 => RuntimeCallKind::ParseU32,
            Self::ParseU64 => RuntimeCallKind::ParseU64,
            Self::RandomU32 => RuntimeCallKind::RandomU32,
            Self::RandomU64 => RuntimeCallKind::RandomU64,
            Self::Alloc => RuntimeCallKind::Alloc,
            Self::AllocZeroed => RuntimeCallKind::AllocZeroed,
            Self::Free => RuntimeCallKind::Free,
            Self::Realloc => RuntimeCallKind::Realloc,
            Self::Resize => RuntimeCallKind::Resize,
            Self::ArgCount => RuntimeCallKind::ArgCount,
            Self::ArgPtr => RuntimeCallKind::ArgPtr,
            Self::ArgLen => RuntimeCallKind::ArgLen,
            Self::EnvCount => RuntimeCallKind::EnvCount,
            Self::EnvPtr => RuntimeCallKind::EnvPtr,
            Self::EnvLen => RuntimeCallKind::EnvLen,
            Self::ByteCopy => RuntimeCallKind::ByteCopy,
            Self::ByteMove => RuntimeCallKind::ByteMove,
            Self::ByteSet => RuntimeCallKind::ByteSet,
            Self::DebugI64 => RuntimeCallKind::DebugI64,
            Self::DebugU64 => RuntimeCallKind::DebugU64,
            Self::DebugBool => RuntimeCallKind::DebugBool,
            Self::DebugFloat => RuntimeCallKind::DebugFloat,
            Self::DebugStr => RuntimeCallKind::DebugStr,
            Self::PtrToInt
            | Self::IntToPtr
            | Self::PtrRead
            | Self::PtrReadUnaligned
            | Self::PtrWrite
            | Self::PtrWriteUnaligned
            | Self::PtrOffset
            | Self::Raw
            | Self::RawMut
            | Self::FieldPtr
            | Self::Syscall
            | Self::BitCast => return None,
            Self::IntToFloat
            | Self::FloatToInt
            | Self::FloatCast
            | Self::TotalCmp
            | Self::FloatSqrt
            | Self::FloatFloor
            | Self::FloatCeil
            | Self::FloatTrunc
            | Self::FloatRound => return None,
        })
    }

    /// Alias named after the ABI concept for callers that need to derive a
    /// runtime helper from the typed operation.
    pub fn runtime_call_kind(self) -> Option<RuntimeCallKind> {
        self.runtime_call()
    }

    /// Validate an intrinsic's complete AIR call shape. Runtime-backed
    /// operations delegate to the RuntimeCallKind manifest; pure operations
    /// keep their pointer/provenance relationships here as well.
    pub fn validate_call(
        self,
        pool: &impl RuntimeAirTypePool,
        args: &[IntrinsicAirArgument],
        result: Type,
    ) -> bool {
        if args.iter().any(|arg| arg.mode != AirArgMode::Normal) {
            return false;
        }
        if let Some(runtime) = self.runtime_call_kind() {
            let Some(arguments) = args
                .iter()
                .map(|arg| {
                    runtime_air_type(pool, arg.ty)
                        .map(|ty| RuntimeAirArgument { ty, mode: arg.mode })
                })
                .collect::<Option<Vec<_>>>()
            else {
                return false;
            };
            return runtime.validate()
                && runtime_air_result_type(pool, result)
                    .is_some_and(|result| runtime.validate_air_call(&arguments, result));
        }
        let Some(first) = args.first() else {
            return false;
        };
        match self {
            Self::PtrToInt => {
                args.len() == 1
                    && (first.ty.is_ptr() || first.ty == Type::NEVER)
                    && result == Type::U64
            }
            Self::IntToFloat => {
                args.len() == 1
                    && (first.ty.is_integer() || first.ty == Type::NEVER)
                    && result.is_float()
            }
            Self::FloatToInt => {
                args.len() == 1
                    && (first.ty.is_float() || first.ty == Type::NEVER)
                    && result.is_integer()
            }
            Self::FloatCast => {
                args.len() == 1
                    && (first.ty == Type::NEVER || (first.ty.is_float() && first.ty != result))
                    && result.is_float()
            }
            Self::TotalCmp => {
                args.len() == 2
                    && ((first.ty.is_float()
                        && (args[1].ty == first.ty || args[1].ty == Type::NEVER))
                        || (first.ty == Type::NEVER
                            && (args[1].ty.is_float() || args[1].ty == Type::NEVER)))
                    && result == Type::I32
            }
            Self::FloatSqrt
            | Self::FloatFloor
            | Self::FloatCeil
            | Self::FloatTrunc
            | Self::FloatRound => {
                // A diverging operand makes the call diverge, typed `!`
                // (RUE-2375).
                args.len() == 1
                    && ((result.is_float() && (first.ty == result || first.ty == Type::NEVER))
                        || (first.ty == Type::NEVER && result == Type::NEVER))
            }
            Self::IntToPtr => {
                args.len() == 1
                    && (first.ty == Type::U64 || first.ty == Type::NEVER)
                    && (result.as_ptr_mut().is_some() || result == Type::NEVER)
            }
            Self::PtrRead | Self::PtrReadUnaligned => {
                args.len() == 1
                    && match first.ty.kind() {
                        TypeKind::PtrConst(id) => pool.ptr_const_def(id) == result,
                        TypeKind::PtrMut(id) => pool.ptr_mut_def(id) == result,
                        _ => false,
                    }
            }
            Self::PtrWrite | Self::PtrWriteUnaligned => {
                args.len() == 2
                    && result == Type::UNIT
                    && match first.ty.kind() {
                        TypeKind::PtrMut(id) => {
                            let pointee = pool.ptr_mut_def(id);
                            // A diverging array literal (`[return 5; 2]`)
                            // reaches the pointee slot as sema admits it at
                            // every value slot (RUE-2538); it never completes,
                            // so the write never runs.
                            args[1].ty == pointee
                                || args[1].ty == Type::NEVER
                                || args[1]
                                    .ty
                                    .diverging_array_fits(pointee, &|id| pool.array_def(id))
                        }
                        _ => false,
                    }
            }
            Self::PtrOffset => {
                args.len() == 2
                    && (args[1].ty.is_integer() || args[1].ty == Type::NEVER)
                    && if first.ty == Type::NEVER {
                        result == Type::NEVER
                    } else {
                        first.ty.is_ptr() && result == first.ty
                    }
            }
            Self::Raw => {
                args.len() == 1
                    && matches!(
                        first.source,
                        IntrinsicAirArgumentSource::Load
                            | IntrinsicAirArgumentSource::Param
                            | IntrinsicAirArgumentSource::PlaceRead { .. }
                    )
                    && match result.kind() {
                        TypeKind::PtrConst(id) => pool.ptr_const_def(id) == first.ty,
                        _ => false,
                    }
            }
            Self::RawMut => {
                args.len() == 1
                    && matches!(
                        first.source,
                        IntrinsicAirArgumentSource::Load
                            | IntrinsicAirArgumentSource::Param
                            | IntrinsicAirArgumentSource::PlaceRead { .. }
                    )
                    && match result.kind() {
                        TypeKind::PtrMut(id) => pool.ptr_mut_def(id) == first.ty,
                        _ => false,
                    }
            }
            Self::FieldPtr => {
                args.len() == 1
                    && matches!(
                        first.source,
                        IntrinsicAirArgumentSource::PlaceRead {
                            terminal_field: true
                        }
                    )
                    && match result.kind() {
                        TypeKind::PtrMut(id) => pool.ptr_mut_def(id) == first.ty,
                        _ => false,
                    }
            }
            Self::Syscall => {
                (1..=7).contains(&args.len())
                    && args
                        .iter()
                        .all(|arg| arg.ty == Type::U64 || arg.ty == Type::NEVER)
                    && result == Type::I64
            }
            // A same-width reinterpretation between integers, or between an
            // integer and a float of the same width. Source-level `@bitCast`
            // admits only the integer form (E0950); the float form is how sema
            // moves a float's bit pattern into the integer runtime ABI
            // (ADR-0065 §6). A diverging operand coerces to the source type
            // the result's width asks for.
            Self::BitCast => {
                args.len() == 1
                    && (result.is_integer() || result.is_float())
                    && (first.ty == Type::NEVER
                        || ((first.ty.is_integer() || first.ty.is_float())
                            && scalar_bits(first.ty) == scalar_bits(result)))
            }
            Self::AssertFailed
            | Self::BoundsCheck
            | Self::DebugI64
            | Self::DebugU64
            | Self::DebugBool
            | Self::DebugFloat
            | Self::DebugStr
            | Self::ReadLine
            | Self::ParseI32
            | Self::ParseI64
            | Self::ParseU32
            | Self::ParseU64
            | Self::RandomU32
            | Self::RandomU64
            | Self::Alloc
            | Self::AllocZeroed
            | Self::Free
            | Self::Realloc
            | Self::Resize
            | Self::ByteCopy
            | Self::ByteMove
            | Self::ByteSet
            | Self::ArgCount
            | Self::ArgPtr
            | Self::ArgLen
            | Self::EnvCount
            | Self::EnvPtr
            | Self::EnvLen => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{EnumDef, LangItem, StructDef};
    use lasso::ThreadedRodeo;
    use rue_span::FileId;
    use std::collections::BTreeSet;
    use std::sync::Arc;

    const EXACT_OPERATIONS: [(IntrinsicOperation, &str); 49] = [
        (IntrinsicOperation::AssertFailed, "assert"),
        (IntrinsicOperation::BoundsCheck, "assert"),
        (IntrinsicOperation::DebugI64, "dbg"),
        (IntrinsicOperation::DebugU64, "dbg"),
        (IntrinsicOperation::DebugBool, "dbg"),
        (IntrinsicOperation::DebugFloat, "dbg"),
        (IntrinsicOperation::DebugStr, "dbg"),
        (IntrinsicOperation::ReadLine, "read_line"),
        (IntrinsicOperation::ParseI32, "parse_i32"),
        (IntrinsicOperation::ParseI64, "parse_i64"),
        (IntrinsicOperation::ParseU32, "parse_u32"),
        (IntrinsicOperation::ParseU64, "parse_u64"),
        (IntrinsicOperation::RandomU32, "random_u32"),
        (IntrinsicOperation::RandomU64, "random_u64"),
        (IntrinsicOperation::PtrToInt, "ptr_to_int"),
        (IntrinsicOperation::IntToPtr, "int_to_ptr"),
        (IntrinsicOperation::PtrRead, "ptr_read"),
        (IntrinsicOperation::PtrReadUnaligned, "ptr_read_unaligned"),
        (IntrinsicOperation::PtrWrite, "ptr_write"),
        (IntrinsicOperation::PtrWriteUnaligned, "ptr_write_unaligned"),
        (IntrinsicOperation::PtrOffset, "ptr_offset"),
        (IntrinsicOperation::Alloc, "alloc"),
        (IntrinsicOperation::AllocZeroed, "alloc_zeroed"),
        (IntrinsicOperation::Free, "free"),
        (IntrinsicOperation::Realloc, "realloc"),
        (IntrinsicOperation::Resize, "resize"),
        (IntrinsicOperation::ByteCopy, "byte_copy"),
        (IntrinsicOperation::ByteMove, "byte_move"),
        (IntrinsicOperation::ByteSet, "byte_set"),
        (IntrinsicOperation::ArgCount, "arg_count"),
        (IntrinsicOperation::ArgPtr, "arg_ptr"),
        (IntrinsicOperation::ArgLen, "arg_len"),
        (IntrinsicOperation::EnvCount, "env_count"),
        (IntrinsicOperation::EnvPtr, "env_ptr"),
        (IntrinsicOperation::EnvLen, "env_len"),
        (IntrinsicOperation::Raw, "raw"),
        (IntrinsicOperation::RawMut, "raw_mut"),
        (IntrinsicOperation::FieldPtr, "field_ptr"),
        (IntrinsicOperation::Syscall, "syscall"),
        (IntrinsicOperation::BitCast, "bitCast"),
        (IntrinsicOperation::IntToFloat, "int_to_float"),
        (IntrinsicOperation::FloatToInt, "float_to_int"),
        (IntrinsicOperation::FloatCast, "float_cast"),
        (IntrinsicOperation::TotalCmp, "total_cmp"),
        (IntrinsicOperation::FloatSqrt, "sqrt"),
        (IntrinsicOperation::FloatFloor, "floor"),
        (IntrinsicOperation::FloatCeil, "ceil"),
        (IntrinsicOperation::FloatTrunc, "trunc"),
        (IntrinsicOperation::FloatRound, "round"),
    ];

    const EXACT_RUNTIME_MAPPINGS: [(IntrinsicOperation, RuntimeCallKind); 28] = [
        (
            IntrinsicOperation::AssertFailed,
            RuntimeCallKind::AssertFailed,
        ),
        (
            IntrinsicOperation::BoundsCheck,
            RuntimeCallKind::BoundsCheck,
        ),
        (IntrinsicOperation::DebugI64, RuntimeCallKind::DebugI64),
        (IntrinsicOperation::DebugU64, RuntimeCallKind::DebugU64),
        (IntrinsicOperation::DebugBool, RuntimeCallKind::DebugBool),
        (IntrinsicOperation::DebugFloat, RuntimeCallKind::DebugFloat),
        (IntrinsicOperation::DebugStr, RuntimeCallKind::DebugStr),
        (IntrinsicOperation::ReadLine, RuntimeCallKind::ReadLine),
        (IntrinsicOperation::ParseI32, RuntimeCallKind::ParseI32),
        (IntrinsicOperation::ParseI64, RuntimeCallKind::ParseI64),
        (IntrinsicOperation::ParseU32, RuntimeCallKind::ParseU32),
        (IntrinsicOperation::ParseU64, RuntimeCallKind::ParseU64),
        (IntrinsicOperation::RandomU32, RuntimeCallKind::RandomU32),
        (IntrinsicOperation::RandomU64, RuntimeCallKind::RandomU64),
        (IntrinsicOperation::Alloc, RuntimeCallKind::Alloc),
        (
            IntrinsicOperation::AllocZeroed,
            RuntimeCallKind::AllocZeroed,
        ),
        (IntrinsicOperation::Free, RuntimeCallKind::Free),
        (IntrinsicOperation::Realloc, RuntimeCallKind::Realloc),
        (IntrinsicOperation::Resize, RuntimeCallKind::Resize),
        (IntrinsicOperation::ByteCopy, RuntimeCallKind::ByteCopy),
        (IntrinsicOperation::ByteMove, RuntimeCallKind::ByteMove),
        (IntrinsicOperation::ByteSet, RuntimeCallKind::ByteSet),
        (IntrinsicOperation::ArgCount, RuntimeCallKind::ArgCount),
        (IntrinsicOperation::ArgPtr, RuntimeCallKind::ArgPtr),
        (IntrinsicOperation::ArgLen, RuntimeCallKind::ArgLen),
        (IntrinsicOperation::EnvCount, RuntimeCallKind::EnvCount),
        (IntrinsicOperation::EnvPtr, RuntimeCallKind::EnvPtr),
        (IntrinsicOperation::EnvLen, RuntimeCallKind::EnvLen),
    ];

    // Every runtime call with no intrinsic spelling: the string and formatting
    // family, which sema selects from ordinary method calls, and the ADR-0083
    // test channel, which the synthesized dispatcher and the assertion sugar
    // emit as direct calls rather than through an `IntrinsicOperation`, and
    // the uninhabited-read panic CFG construction emits (9.2:6f).
    const ORDINARY_CALL_ONLY: [RuntimeCallKind; 26] = [
        RuntimeCallKind::JoinInout,
        RuntimeCallKind::StrByteAt,
        RuntimeCallKind::StrCharScalar,
        RuntimeCallKind::StrCharNext,
        RuntimeCallKind::StrCharScalarLossy,
        RuntimeCallKind::StrCharNextLossy,
        RuntimeCallKind::ToString,
        RuntimeCallKind::ToStringUnsigned,
        RuntimeCallKind::ToStringFloat,
        RuntimeCallKind::StrPrintAggregate,
        RuntimeCallKind::StrPrintProjected,
        RuntimeCallKind::StrPrintlnAggregate,
        RuntimeCallKind::StrPrintlnProjected,
        RuntimeCallKind::StrEprintAggregate,
        RuntimeCallKind::StrEprintProjected,
        RuntimeCallKind::StrEprintlnAggregate,
        RuntimeCallKind::StrEprintlnProjected,
        RuntimeCallKind::Panic,
        RuntimeCallKind::PanicNoMessage,
        RuntimeCallKind::TestNormalizeProcess,
        RuntimeCallKind::TestComplete,
        RuntimeCallKind::TestFail,
        RuntimeCallKind::TestFailComparison,
        RuntimeCallKind::TestFailAssert,
        RuntimeCallKind::TestUsageError,
        RuntimeCallKind::UninhabitedRead,
    ];

    #[test]
    fn all_operations_are_unique_and_runtime_mapping_is_symmetric() {
        assert_eq!(IntrinsicOperation::ALL.len(), 49);

        assert_eq!(
            IntrinsicOperation::ALL,
            EXACT_OPERATIONS.map(|(operation, _)| operation)
        );
        for (index, operation) in IntrinsicOperation::ALL.iter().enumerate() {
            assert_eq!(
                IntrinsicOperation::ALL[..index]
                    .iter()
                    .filter(|previous| *previous == operation)
                    .count(),
                0,
                "duplicate intrinsic operation at index {index}"
            );
            if let Some(runtime) = operation.runtime_call_kind() {
                assert_eq!(
                    IntrinsicOperation::from_runtime_call(runtime),
                    Some(*operation)
                );
            }
            assert_eq!(
                operation.expected_spelling(),
                EXACT_OPERATIONS[index].1,
                "spelling drifted for {operation:?}"
            );
        }
    }

    #[test]
    fn inventory_and_runtime_partition_are_exact() {
        const SPELLINGS: [&str; 44] = [
            "assert",
            "dbg",
            "read_line",
            "parse_i32",
            "parse_i64",
            "parse_u32",
            "parse_u64",
            "random_u32",
            "random_u64",
            "ptr_to_int",
            "int_to_ptr",
            "ptr_read",
            "ptr_read_unaligned",
            "ptr_write",
            "ptr_write_unaligned",
            "ptr_offset",
            "alloc",
            "alloc_zeroed",
            "free",
            "realloc",
            "resize",
            "byte_copy",
            "byte_move",
            "byte_set",
            "arg_count",
            "arg_ptr",
            "arg_len",
            "env_count",
            "env_ptr",
            "env_len",
            "raw",
            "raw_mut",
            "field_ptr",
            "syscall",
            "bitCast",
            "int_to_float",
            "float_to_int",
            "float_cast",
            "total_cmp",
            "sqrt",
            "floor",
            "ceil",
            "trunc",
            "round",
        ];
        let spellings = IntrinsicOperation::ALL
            .iter()
            .map(|operation| operation.expected_spelling())
            .collect::<BTreeSet<_>>();
        assert_eq!(spellings.len(), SPELLINGS.len());
        assert_eq!(spellings, SPELLINGS.into_iter().collect());

        let runtime = IntrinsicOperation::ALL
            .iter()
            .filter_map(|operation| operation.runtime_call_kind())
            .collect::<Vec<_>>();
        assert_eq!(runtime.len(), 28);
        assert_eq!(
            IntrinsicOperation::ALL
                .iter()
                .filter(|operation| operation.runtime_call_kind().is_none())
                .count(),
            21
        );
        assert_eq!(
            runtime
                .iter()
                .enumerate()
                .filter(|(index, kind)| !runtime[..*index].contains(kind))
                .count(),
            28
        );
        assert_eq!(
            runtime,
            EXACT_RUNTIME_MAPPINGS.map(|(_, runtime)| runtime),
            "the exact intrinsic-to-runtime map drifted"
        );
        assert_eq!(RuntimeCallKind::ALL.len(), 54);

        for kind in RuntimeCallKind::ALL {
            assert_eq!(
                IntrinsicOperation::from_runtime_call(kind).is_some(),
                !ORDINARY_CALL_ONLY.contains(&kind),
                "runtime mapping partition drifted for {kind:?}"
            );
        }
        assert_eq!(
            ORDINARY_CALL_ONLY.len(),
            RuntimeCallKind::ALL.len() - runtime.len()
        );
        for (operation, runtime) in EXACT_RUNTIME_MAPPINGS {
            assert_eq!(operation.runtime_call_kind(), Some(runtime));
            assert_eq!(
                IntrinsicOperation::from_runtime_call(runtime),
                Some(operation)
            );
        }
        for runtime in ORDINARY_CALL_ONLY {
            assert_eq!(IntrinsicOperation::from_runtime_call(runtime), None);
        }
    }

    #[test]
    fn pure_validator_checks_every_shape_and_relation() {
        let pool = TypeInternPool::new();
        let ptr_const_i32 = Type::new_ptr_const(pool.intern_ptr_const_from_type(Type::I32));
        let ptr_mut_i32 = Type::new_ptr_mut(pool.intern_ptr_mut_from_type(Type::I32));
        let ptr_mut_u64 = Type::new_ptr_mut(pool.intern_ptr_mut_from_type(Type::U64));
        let normal = crate::AirArgMode::Normal;

        let describe = |operation: IntrinsicOperation, args: Vec<(Type, AirArgMode)>| {
            args.into_iter()
                .enumerate()
                .map(|(index, (ty, mode))| match (operation, index) {
                    (IntrinsicOperation::Raw | IntrinsicOperation::RawMut, 0) => {
                        IntrinsicAirArgument::load(ty, mode)
                    }
                    (IntrinsicOperation::FieldPtr, 0) => {
                        IntrinsicAirArgument::field_place_read(ty, mode)
                    }
                    _ => IntrinsicAirArgument::value(ty, mode),
                })
                .collect::<Vec<_>>()
        };

        for (operation, args, result) in [
            (
                IntrinsicOperation::PtrToInt,
                vec![(ptr_const_i32, normal)],
                Type::U64,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![(Type::U64, normal)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::PtrRead,
                vec![(ptr_const_i32, normal)],
                Type::I32,
            ),
            (
                IntrinsicOperation::PtrReadUnaligned,
                vec![(ptr_mut_i32, normal)],
                Type::I32,
            ),
            (
                IntrinsicOperation::PtrWrite,
                vec![(ptr_mut_i32, normal), (Type::I32, normal)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrWriteUnaligned,
                vec![(ptr_mut_i32, normal), (Type::I32, normal)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![(ptr_const_i32, normal), (Type::I64, normal)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::Raw,
                vec![(Type::I32, normal)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::RawMut,
                vec![(Type::I32, normal)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::FieldPtr,
                vec![(Type::I32, normal)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::Syscall,
                vec![(Type::U64, normal)],
                Type::I64,
            ),
            (
                IntrinsicOperation::Syscall,
                vec![(Type::U64, normal); 7],
                Type::I64,
            ),
            (
                IntrinsicOperation::BitCast,
                vec![(Type::I32, normal)],
                Type::U32,
            ),
            (
                IntrinsicOperation::BitCast,
                vec![(Type::I64, normal)],
                Type::U64,
            ),
            (
                IntrinsicOperation::IntToFloat,
                vec![(Type::I32, normal)],
                Type::F64,
            ),
            (
                IntrinsicOperation::FloatToInt,
                vec![(Type::F64, normal)],
                Type::I32,
            ),
            (
                IntrinsicOperation::FloatCast,
                vec![(Type::F64, normal)],
                Type::F32,
            ),
            (
                IntrinsicOperation::TotalCmp,
                vec![(Type::F32, normal), (Type::F32, normal)],
                Type::I32,
            ),
            (
                IntrinsicOperation::FloatSqrt,
                vec![(Type::F64, normal)],
                Type::F64,
            ),
            (
                IntrinsicOperation::FloatSqrt,
                vec![(Type::NEVER, normal)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::FloatRound,
                vec![(Type::F32, normal)],
                Type::F32,
            ),
        ] {
            let args = describe(operation, args);
            assert!(
                operation.validate_call(&pool, &args, result),
                "canonical pure call rejected: {operation:?} {args:?} -> {result:?}"
            );
            let mut wrong_mode = args.clone();
            wrong_mode[0].mode = crate::AirArgMode::Borrow;
            assert!(!operation.validate_call(&pool, &wrong_mode, result));
        }

        let invalid = [
            (
                IntrinsicOperation::PtrToInt,
                vec![(Type::I32, normal)],
                Type::U64,
            ),
            (
                IntrinsicOperation::PtrToInt,
                vec![(ptr_const_i32, normal)],
                Type::I64,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![(Type::I64, normal)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![(Type::U64, normal)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::PtrRead,
                vec![(ptr_const_i32, normal)],
                Type::U64,
            ),
            (
                IntrinsicOperation::PtrWrite,
                vec![(ptr_const_i32, normal), (Type::I32, normal)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrWrite,
                vec![(ptr_mut_i32, normal), (Type::U64, normal)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![(ptr_const_i32, normal), (Type::BOOL, normal)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![(ptr_const_i32, normal), (Type::I64, normal)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::Raw,
                vec![(Type::I32, normal)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::RawMut,
                vec![(Type::I32, normal)],
                ptr_mut_u64,
            ),
            (
                IntrinsicOperation::FieldPtr,
                vec![(Type::I32, normal)],
                ptr_mut_u64,
            ),
            (IntrinsicOperation::Syscall, vec![], Type::I64),
            (
                IntrinsicOperation::Syscall,
                vec![(Type::U64, normal); 8],
                Type::I64,
            ),
            (
                IntrinsicOperation::Syscall,
                vec![(Type::I64, normal)],
                Type::I64,
            ),
            (
                IntrinsicOperation::BitCast,
                vec![(Type::I32, normal)],
                Type::U64,
            ),
            (
                IntrinsicOperation::BitCast,
                vec![(Type::BOOL, normal)],
                Type::BOOL,
            ),
            (
                IntrinsicOperation::IntToFloat,
                vec![(Type::F32, normal)],
                Type::F64,
            ),
            (
                IntrinsicOperation::FloatToInt,
                vec![(Type::F32, normal)],
                Type::F64,
            ),
            (
                IntrinsicOperation::FloatCast,
                vec![(Type::F32, normal)],
                Type::F32,
            ),
            (
                IntrinsicOperation::TotalCmp,
                vec![(Type::F32, normal), (Type::F64, normal)],
                Type::I32,
            ),
            (
                IntrinsicOperation::FloatFloor,
                vec![(Type::F32, normal)],
                Type::F64,
            ),
            (
                IntrinsicOperation::FloatTrunc,
                vec![(Type::I32, normal)],
                Type::I32,
            ),
        ];
        for (operation, args, result) in invalid {
            let args = describe(operation, args);
            assert!(
                !operation.validate_call(&pool, &args, result),
                "counterfeit pure call accepted: {operation:?} {args:?} -> {result:?}"
            );
        }
        for operation in IntrinsicOperation::ALL {
            assert!(!operation.validate_call(&pool, &[], Type::UNIT));
        }
    }

    #[test]
    fn pure_validator_matches_bottom_coercion_and_place_provenance_matrix() {
        use IntrinsicAirArgumentSource as S;

        let pool = TypeInternPool::new();
        let ptr_const_i32 = Type::new_ptr_const(pool.intern_ptr_const_from_type(Type::I32));
        let ptr_mut_i32 = Type::new_ptr_mut(pool.intern_ptr_mut_from_type(Type::I32));
        let ptr_const_never = Type::new_ptr_const(pool.intern_ptr_const_from_type(Type::NEVER));
        let ptr_mut_never = Type::new_ptr_mut(pool.intern_ptr_mut_from_type(Type::NEVER));
        let n = AirArgMode::Normal;
        let value = |ty| IntrinsicAirArgument::value(ty, n);
        let source = |ty, source| IntrinsicAirArgument {
            ty,
            mode: n,
            source,
        };

        let accepted = [
            // A diverging `@bitCast` operand coerces to the source width the
            // result asks for (RUE-2375).
            (
                IntrinsicOperation::BitCast,
                vec![value(Type::NEVER)],
                Type::U64,
            ),
            (
                IntrinsicOperation::IntToFloat,
                vec![value(Type::NEVER)],
                Type::F32,
            ),
            (
                IntrinsicOperation::FloatToInt,
                vec![value(Type::NEVER)],
                Type::I32,
            ),
            (
                IntrinsicOperation::FloatCast,
                vec![value(Type::NEVER)],
                Type::F64,
            ),
            (
                IntrinsicOperation::TotalCmp,
                vec![value(Type::NEVER), value(Type::F32)],
                Type::I32,
            ),
            (
                IntrinsicOperation::TotalCmp,
                vec![value(Type::F64), value(Type::NEVER)],
                Type::I32,
            ),
            (
                IntrinsicOperation::FloatCeil,
                vec![value(Type::NEVER)],
                Type::F32,
            ),
            (
                IntrinsicOperation::PtrToInt,
                vec![value(Type::NEVER)],
                Type::U64,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![value(Type::NEVER)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![value(Type::U64)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![value(Type::NEVER)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::PtrRead,
                vec![value(ptr_const_never)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::PtrWrite,
                vec![value(ptr_mut_i32), value(Type::NEVER)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrWriteUnaligned,
                vec![value(ptr_mut_never), value(Type::NEVER)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![value(Type::NEVER), value(Type::I64)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![value(Type::NEVER), value(Type::NEVER)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![value(ptr_const_i32), value(Type::NEVER)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::Raw,
                vec![source(Type::NEVER, S::Load)],
                ptr_const_never,
            ),
            (
                IntrinsicOperation::RawMut,
                vec![source(Type::NEVER, S::Param)],
                ptr_mut_never,
            ),
            (
                IntrinsicOperation::RawMut,
                vec![source(
                    Type::I32,
                    S::PlaceRead {
                        terminal_field: false,
                    },
                )],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::FieldPtr,
                vec![source(
                    Type::NEVER,
                    S::PlaceRead {
                        terminal_field: true,
                    },
                )],
                ptr_mut_never,
            ),
            (
                IntrinsicOperation::Syscall,
                vec![value(Type::NEVER)],
                Type::I64,
            ),
            (
                IntrinsicOperation::Syscall,
                vec![value(Type::U64), value(Type::NEVER), value(Type::U64)],
                Type::I64,
            ),
        ];
        for (operation, args, result) in accepted {
            assert!(
                operation.validate_call(&pool, &args, result),
                "bottom/place call rejected: {operation:?} {args:?} -> {result:?}"
            );
        }

        let rejected = [
            (
                IntrinsicOperation::PtrToInt,
                vec![value(Type::NEVER)],
                Type::I64,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![value(Type::I32)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::IntToPtr,
                vec![value(Type::NEVER)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::PtrRead,
                vec![value(Type::NEVER)],
                Type::NEVER,
            ),
            (
                IntrinsicOperation::PtrWrite,
                vec![value(Type::NEVER), value(Type::I32)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrWrite,
                vec![value(ptr_mut_i32), value(Type::I64)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![value(Type::NEVER), value(Type::I64)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![value(ptr_const_i32), value(Type::BOOL)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::PtrOffset,
                vec![value(Type::I32), value(Type::NEVER)],
                Type::I32,
            ),
            (
                IntrinsicOperation::Raw,
                vec![value(Type::I32)],
                ptr_const_i32,
            ),
            (
                IntrinsicOperation::RawMut,
                vec![value(Type::I32)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::FieldPtr,
                vec![source(Type::I32, S::Load)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::FieldPtr,
                vec![source(Type::I32, S::Param)],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::FieldPtr,
                vec![source(
                    Type::I32,
                    S::PlaceRead {
                        terminal_field: false,
                    },
                )],
                ptr_mut_i32,
            ),
            (
                IntrinsicOperation::Syscall,
                vec![value(Type::U64), value(Type::BOOL)],
                Type::I64,
            ),
            (
                IntrinsicOperation::BitCast,
                vec![value(Type::NEVER)],
                Type::BOOL,
            ),
        ];
        for (operation, args, result) in rejected {
            assert!(
                !operation.validate_call(&pool, &args, result),
                "counterfeit bottom/place call accepted: {operation:?} {args:?} -> {result:?}"
            );
        }
    }

    #[test]
    fn runtime_function_addresses_are_code_pointers_in_both_pool_views() {
        let pool = TypeInternPool::new();
        let callback = pool
            .try_intern_function(crate::FunctionTypeDef {
                params: vec![crate::FunctionTypeParam {
                    mode: crate::FunctionParamMode::Inout,
                    ty: Type::I32,
                }],
                result: Type::UNIT,
            })
            .expect("intern callback type");
        assert_eq!(
            runtime_air_type(&pool, callback),
            Some(RuntimeAirType::CodePointer)
        );
        assert_eq!(
            runtime_air_type(&pool.freeze(), callback),
            Some(RuntimeAirType::CodePointer)
        );
    }

    #[test]
    fn runtime_option_results_require_the_exact_shape_in_mutable_and_frozen_pools() {
        let pool = TypeInternPool::new();
        let interner = ThreadedRodeo::new();
        let (strbuf_id, _) = pool.register_struct(
            interner.get_or_intern("StrBuf"),
            StructDef {
                name: "StrBuf".into(),
                fields: vec![],
                is_copy: false,
                is_linear: false,
                declared_linear: false,
                destructor: None,
                is_builtin: true,
                is_pub: true,
                file_id: FileId::DEFAULT,
            },
        );
        pool.set_struct_lang_item(strbuf_id, LangItem::StrBuf);
        let strbuf = Type::new_struct(strbuf_id);
        let register = |name: &'static str, variants: &[(&'static str, Vec<Type>)]| {
            let (id, _) = pool.register_enum(
                interner.get_or_intern(name),
                EnumDef {
                    name: name.into(),
                    variants: variants
                        .iter()
                        .map(|(name, _)| Arc::<str>::from(*name))
                        .collect::<Vec<_>>()
                        .into(),
                    variant_payloads: variants
                        .iter()
                        .map(|(_, payload)| payload.clone())
                        .collect(),
                    is_pub: true,
                    is_non_exhaustive: false,
                    file_id: FileId::DEFAULT,
                },
            );
            Type::new_enum(id)
        };

        let canonical = [
            (
                register("OptionI32", &[("Some", vec![Type::I32]), ("None", vec![])]),
                RuntimeAirType::OptionI32,
            ),
            (
                register("OptionI64", &[("Some", vec![Type::I64]), ("None", vec![])]),
                RuntimeAirType::OptionI64,
            ),
            (
                register("OptionU32", &[("Some", vec![Type::U32]), ("None", vec![])]),
                RuntimeAirType::OptionU32,
            ),
            (
                register("OptionU64", &[("Some", vec![Type::U64]), ("None", vec![])]),
                RuntimeAirType::OptionU64,
            ),
            (
                register("OptionStrBuf", &[("Some", vec![strbuf]), ("None", vec![])]),
                RuntimeAirType::OptionStrBuf,
            ),
            (
                register("Reversed", &[("None", vec![]), ("Some", vec![Type::I32])]),
                RuntimeAirType::OptionI32,
            ),
        ];
        let malformed = [
            register(
                "PayloadNoneExtra",
                &[
                    ("Some", vec![Type::I32]),
                    ("None", vec![Type::I64, Type::I64]),
                    ("Extra", vec![]),
                ],
            ),
            register(
                "PayloadNone",
                &[("Some", vec![Type::I32]), ("None", vec![Type::I64])],
            ),
            register(
                "Extra",
                &[
                    ("Some", vec![Type::I32]),
                    ("None", vec![]),
                    ("Extra", vec![]),
                ],
            ),
            register("MissingNone", &[("Some", vec![Type::I32])]),
            register(
                "DuplicateSome",
                &[("Some", vec![Type::I32]), ("Some", vec![])],
            ),
            register("MissingSome", &[("None", vec![]), ("Other", vec![])]),
            register("EmptySome", &[("Some", vec![]), ("None", vec![])]),
            register(
                "WideSome",
                &[("Some", vec![Type::I32, Type::I32]), ("None", vec![])],
            ),
            register(
                "UnsupportedSome",
                &[("Some", vec![Type::BOOL]), ("None", vec![])],
            ),
        ];

        for (ty, expected) in canonical {
            assert_eq!(runtime_air_result_type(&pool, ty), Some(expected));
        }
        for ty in malformed {
            assert_eq!(runtime_air_result_type(&pool, ty), None);
        }

        let pool = pool.freeze();
        for (ty, expected) in canonical {
            assert_eq!(runtime_air_result_type(&pool, ty), Some(expected));
        }
        for ty in malformed {
            assert_eq!(runtime_air_result_type(&pool, ty), None);
        }
    }

    #[test]
    fn runtime_validator_accepts_exact_manifest_shapes_and_rejects_counterfeits() {
        let pool = TypeInternPool::new();
        let interner = ThreadedRodeo::new();
        let register_struct = |name: &'static str| {
            let (id, _) = pool.register_struct(
                interner.get_or_intern(name),
                StructDef {
                    name: name.into(),
                    fields: vec![],
                    is_copy: true,
                    is_linear: false,
                    declared_linear: false,
                    destructor: None,
                    is_builtin: true,
                    is_pub: true,
                    file_id: FileId::DEFAULT,
                },
            );
            Type::new_struct(id)
        };
        let text = register_struct("str");
        let strbuf = register_struct("StrBuf");
        pool.set_struct_lang_item(strbuf.as_struct().unwrap(), LangItem::StrBuf);
        let option = |name: &'static str, payload: Type| {
            let (id, _) = pool.register_enum(
                interner.get_or_intern(name),
                EnumDef {
                    name: name.into(),
                    variants: Arc::from([Arc::from("Some"), Arc::from("None")]),
                    variant_payloads: vec![vec![payload], vec![]],
                    is_pub: true,
                    is_non_exhaustive: false,
                    file_id: FileId::DEFAULT,
                },
            );
            Type::new_enum(id)
        };
        let option_strbuf = option("OptionStrBuf", strbuf);
        let option_i32 = option("OptionI32", Type::I32);
        let option_i64 = option("OptionI64", Type::I64);
        let option_u32 = option("OptionU32", Type::U32);
        let option_u64 = option("OptionU64", Type::U64);
        let const_u8 = Type::new_ptr_const(pool.intern_ptr_const_from_type(Type::U8));
        let mut_u8 = Type::new_ptr_mut(pool.intern_ptr_mut_from_type(Type::U8));
        let n = crate::AirArgMode::Normal;
        let signatures = [
            (
                IntrinsicOperation::AssertFailed,
                vec![(Type::BOOL, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::BoundsCheck,
                vec![(Type::BOOL, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::DebugI64,
                vec![(Type::I64, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::DebugU64,
                vec![(Type::U64, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::DebugBool,
                vec![(Type::BOOL, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::DebugFloat,
                vec![(Type::U64, n), (Type::U32, n)],
                Type::UNIT,
            ),
            (IntrinsicOperation::DebugStr, vec![(text, n)], Type::UNIT),
            (IntrinsicOperation::ReadLine, vec![], option_strbuf),
            (IntrinsicOperation::ParseI32, vec![(text, n)], option_i32),
            (IntrinsicOperation::ParseI64, vec![(text, n)], option_i64),
            (IntrinsicOperation::ParseU32, vec![(text, n)], option_u32),
            (IntrinsicOperation::ParseU64, vec![(text, n)], option_u64),
            (IntrinsicOperation::RandomU32, vec![], Type::U32),
            (IntrinsicOperation::RandomU64, vec![], Type::U64),
            (
                IntrinsicOperation::Alloc,
                vec![(Type::U64, n), (Type::U64, n)],
                mut_u8,
            ),
            (
                IntrinsicOperation::AllocZeroed,
                vec![(Type::U64, n), (Type::U64, n)],
                mut_u8,
            ),
            (
                IntrinsicOperation::Free,
                vec![(mut_u8, n), (Type::U64, n), (Type::U64, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::Realloc,
                vec![(mut_u8, n), (Type::U64, n), (Type::U64, n), (Type::U64, n)],
                mut_u8,
            ),
            (
                IntrinsicOperation::Resize,
                vec![(mut_u8, n), (Type::U64, n), (Type::U64, n), (Type::U64, n)],
                Type::BOOL,
            ),
            (
                IntrinsicOperation::ByteCopy,
                vec![(mut_u8, n), (const_u8, n), (Type::U64, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::ByteMove,
                vec![(mut_u8, n), (const_u8, n), (Type::U64, n)],
                Type::UNIT,
            ),
            (
                IntrinsicOperation::ByteSet,
                vec![(mut_u8, n), (Type::U8, n), (Type::U64, n)],
                Type::UNIT,
            ),
            (IntrinsicOperation::ArgCount, vec![], Type::U64),
            (IntrinsicOperation::ArgPtr, vec![(Type::U64, n)], mut_u8),
            (IntrinsicOperation::ArgLen, vec![(Type::U64, n)], Type::U64),
            (IntrinsicOperation::EnvCount, vec![], Type::U64),
            (IntrinsicOperation::EnvPtr, vec![(Type::U64, n)], mut_u8),
            (IntrinsicOperation::EnvLen, vec![(Type::U64, n)], Type::U64),
        ];
        assert_eq!(signatures.len(), EXACT_RUNTIME_MAPPINGS.len());
        for (index, (operation, args, result)) in signatures.into_iter().enumerate() {
            assert_eq!(operation, EXACT_RUNTIME_MAPPINGS[index].0);
            let args = args
                .into_iter()
                .map(|(ty, mode)| IntrinsicAirArgument::value(ty, mode))
                .collect::<Vec<_>>();
            assert!(
                operation.validate_call(&pool, &args, result),
                "canonical runtime call rejected: {operation:?} {args:?} -> {result:?}"
            );
            let mut extra = args.clone();
            extra.push(IntrinsicAirArgument::value(Type::I32, n));
            assert!(!operation.validate_call(&pool, &extra, result));
            assert!(!operation.validate_call(&pool, &args, Type::ERROR));
            if !args.is_empty() {
                let mut wrong_type = args.clone();
                wrong_type[0].ty = Type::ERROR;
                assert!(!operation.validate_call(&pool, &wrong_type, result));
                let mut wrong_mode = args.clone();
                wrong_mode[0].mode = crate::AirArgMode::Inout;
                assert!(!operation.validate_call(&pool, &wrong_mode, result));
                let short = &args[..args.len() - 1];
                assert!(!operation.validate_call(&pool, short, result));
            }
        }
    }
}
