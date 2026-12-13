//! Compiler-owned descriptions of semantic operands at the runtime ABI.

use rue_runtime_abi::{
    AbiParameter, AbiResult, AbiType, AggregateShapeId, ParameterMode, ReturnBehavior,
    RuntimeHelperId,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeOperandOrigin {
    OutResult(AggregateShapeId),
    ValueArgument {
        index: u8,
        ty: AbiType,
    },
    /// A typed executable callback pointer. It is kept distinct from data
    /// pointers so the hosted join bridge cannot receive a context in its
    /// code-pointer slot.
    CodePointerArgument(u8),
    SignExtendedArgument(u8),
    ZeroExtendedArgument(u8),
    BoolWordArgument(u8),
    AbiExtendedIntegerArgument(u8),
    MutablePointerArgument {
        index: u8,
        source: RuntimeAirType,
    },
    /// A `ptr const u8` / `ptr mut u8` argument passed straight through to a
    /// `const u8*` runtime parameter (the `@byte_copy`/`@byte_move` source,
    /// ADR-0059).
    BytePointerArgument(u8),
    TextPointer(u8),
    TextLength(u8),
    FailureReportArgument(u8),
    ProjectedTextPointer(u8),
    ProjectedTextLength(u8),
    OptionDiscriminant(OptionVariant),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OptionVariant {
    Some,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeCallActivation {
    Always,
    WhenArgumentIsFalse(u8),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeAirType {
    Unit,
    U8,
    I64,
    U64,
    U32,
    Bool,
    SignedInteger,
    UnsignedInteger,
    Integer,
    Text,
    FailureReport,
    BytePointer,
    ConstBytePointer,
    MutPointer,
    MutBytePointer,
    CodePointer,
    StrBuf,
    OptionStrBuf,
    OptionI32,
    OptionI64,
    OptionU32,
    OptionU64,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeAirArgument {
    pub ty: RuntimeAirType,
    pub mode: crate::AirArgMode,
}

impl RuntimeOperandOrigin {
    fn accepts(self, parameter: AbiParameter) -> bool {
        match self {
            Self::OutResult(shape) => parameter.mode == ParameterMode::OutPointer(shape),
            Self::TextPointer(_) | Self::ProjectedTextPointer(_) | Self::BytePointerArgument(_) => {
                parameter.ty == AbiType::Byte && parameter.mode == ParameterMode::ConstPointer
            }
            Self::TextLength(_) | Self::ProjectedTextLength(_) | Self::OptionDiscriminant(_) => {
                parameter.ty == AbiType::U64 && parameter.mode == ParameterMode::Value
            }
            Self::FailureReportArgument(_) => {
                parameter.ty == AbiType::FailureReport
                    && parameter.mode == ParameterMode::ConstPointer
            }
            Self::ValueArgument { ty, .. } => {
                parameter.ty == ty && parameter.mode == ParameterMode::Value
            }
            Self::CodePointerArgument(_) => {
                parameter.ty == AbiType::CodePointer && parameter.mode == ParameterMode::Value
            }
            Self::SignExtendedArgument(_) => {
                parameter.ty == AbiType::I64 && parameter.mode == ParameterMode::Value
            }
            Self::ZeroExtendedArgument(_) | Self::AbiExtendedIntegerArgument(_) => {
                parameter.ty == AbiType::U64 && parameter.mode == ParameterMode::Value
            }
            Self::BoolWordArgument(_) => {
                parameter.ty == AbiType::BoolWordI64 && parameter.mode == ParameterMode::Value
            }
            Self::MutablePointerArgument { .. } => {
                parameter.ty == AbiType::Byte && parameter.mode == ParameterMode::MutPointer
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuntimeCallKind {
    StrByteAt,
    StrCharScalar,
    StrCharNext,
    StrCharScalarLossy,
    StrCharNextLossy,
    ToString,
    ToStringUnsigned,
    /// `@to_string` of an `f32`/`f64`, passed as its bit pattern beside an
    /// explicit width discriminator (ADR-0065 §6).
    ToStringFloat,
    StrPrintAggregate,
    StrPrintProjected,
    StrPrintlnAggregate,
    StrPrintlnProjected,
    StrEprintAggregate,
    StrEprintProjected,
    StrEprintlnAggregate,
    StrEprintlnProjected,
    DebugI64,
    DebugU64,
    DebugBool,
    /// `@dbg` of an `f32`/`f64`, passed as its bit pattern beside an explicit
    /// width discriminator (ADR-0065 §6).
    DebugFloat,
    DebugStr,
    Panic,
    PanicNoMessage,
    AssertFailed,
    /// Typed identity for compiler-inserted slice bounds traps. This shares
    /// the `assert` intrinsic's conditional shape while selecting the
    /// dedicated `__rue_bounds_check` runtime helper in codegen.
    BoundsCheck,
    ReadLine,
    ParseI32,
    ParseI64,
    ParseU32,
    ParseU64,
    RandomU32,
    RandomU64,
    Alloc,
    AllocZeroed,
    Free,
    Realloc,
    Resize,
    ArgCount,
    ArgPtr,
    ArgLen,
    EnvCount,
    EnvPtr,
    EnvLen,
    ByteCopy,
    ByteMove,
    ByteSet,
    JoinInout,
    /// Present the pinned test-visible process inventory (ADR-0083 §3).
    TestNormalizeProcess,
    /// Write the dispatcher's terminal completion frame (ADR-0083 §3).
    TestComplete,
    /// Report a structured failure on the §5.1 channel, then abort.
    TestFail,
    /// Report a structured comparison failure — the two rendered operands as
    /// `expected` and `actual` — on the §5.1 channel, then abort. What
    /// `@assert_eq` and `@assert_ne` lower to (ADR-0083 Phase 2.5).
    TestFailComparison,
    /// Report a failed `@assert` — the pinned or user-supplied message — on
    /// the §5.1 channel, then abort. What `@assert` lowers to (spec 4.13:5d).
    TestFailAssert,
    /// Write the pinned malformed-selector diagnostic and return.
    TestUsageError,
    /// The runtime panic that replaces a read through a pointer to an
    /// uninhabited type (spec 9.2:6f). CFG construction emits it in place of
    /// the `@ptr_read`/`@ptr_read_unaligned` memory access once the read's
    /// operand has been evaluated; no source spelling selects it directly.
    UninhabitedRead,
}

const STR_BYTE_AT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::TextPointer(0),
    RuntimeOperandOrigin::TextLength(0),
    RuntimeOperandOrigin::AbiExtendedIntegerArgument(1),
];
const CHAR_INDEX: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::ProjectedTextPointer(0),
    RuntimeOperandOrigin::ProjectedTextLength(1),
    RuntimeOperandOrigin::ValueArgument {
        index: 2,
        ty: AbiType::U64,
    },
];
const FORMAT_SIGNED: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::OutResult(AggregateShapeId::StrBufResult),
    RuntimeOperandOrigin::ValueArgument {
        index: 0,
        ty: AbiType::I64,
    },
];
const FORMAT_UNSIGNED: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::OutResult(AggregateShapeId::StrBufResult),
    RuntimeOperandOrigin::ValueArgument {
        index: 0,
        ty: AbiType::U64,
    },
];
const FORMAT_FLOAT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::OutResult(AggregateShapeId::StrBufResult),
    RuntimeOperandOrigin::ValueArgument {
        index: 0,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U32,
    },
];
const TEXT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::TextPointer(0),
    RuntimeOperandOrigin::TextLength(0),
];
const PROJECTED_TEXT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::ProjectedTextPointer(0),
    RuntimeOperandOrigin::ProjectedTextLength(1),
];
const SIGNED_SCALAR: &[RuntimeOperandOrigin] = &[RuntimeOperandOrigin::SignExtendedArgument(0)];
const UNSIGNED_SCALAR: &[RuntimeOperandOrigin] = &[RuntimeOperandOrigin::ZeroExtendedArgument(0)];
const BOOL_SCALAR: &[RuntimeOperandOrigin] = &[RuntimeOperandOrigin::BoolWordArgument(0)];
// A float crosses into the runtime as its IEEE-754 bit pattern in one `u64`
// beside an explicit `u32` width discriminator (ADR-0065 §6): sema
// reinterprets the value with a same-width `BitCast`, zero-extends an `f32`
// pattern, and materializes `FLOAT_WIDTH_F32`/`FLOAT_WIDTH_F64` as the second
// argument, so the helper has no floating-point ABI and never infers a width.
const FLOAT_BITS_AND_WIDTH: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::ValueArgument {
        index: 0,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U32,
    },
];
const NONE: &[RuntimeOperandOrigin] = &[];
const READ_LINE: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::OutResult(AggregateShapeId::OptionStrBufResult),
    RuntimeOperandOrigin::OptionDiscriminant(OptionVariant::Some),
    RuntimeOperandOrigin::OptionDiscriminant(OptionVariant::None),
];
const PARSE: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::OutResult(AggregateShapeId::OptionIntResult),
    RuntimeOperandOrigin::TextPointer(0),
    RuntimeOperandOrigin::TextLength(0),
    RuntimeOperandOrigin::OptionDiscriminant(OptionVariant::Some),
    RuntimeOperandOrigin::OptionDiscriminant(OptionVariant::None),
];
// The unified allocation family is byte-shaped end to end (ADR-0059 Phase 3,
// RUE-961): `@alloc(size, align)` and `@alloc_zeroed(size, align)` hand their
// two `u64` operands straight to the runtime helper, so no operand is derived
// from a pointee type. Typed allocation is source-computed sugar over
// `@size_of`/`@align_of` and never reaches this table.
const ALLOC: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::ValueArgument {
        index: 0,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U64,
    },
];
// The indexed process-inventory accessors (`@arg_ptr`/`@arg_len`/`@env_ptr`/
// `@env_len`, RUE-935) all pass a single `u64` index straight through to the
// runtime helper.
const PROCESS_INDEX: &[RuntimeOperandOrigin] = &[RuntimeOperandOrigin::ValueArgument {
    index: 0,
    ty: AbiType::U64,
}];
// `@free(p, size, align)` — the sizeless-allocator ABI hands the block's layout
// back to the runtime (ADR-0059 Phase 3, RUE-961).
const FREE: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::MutablePointerArgument {
        index: 0,
        source: RuntimeAirType::MutBytePointer,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 2,
        ty: AbiType::U64,
    },
];
// `@realloc(p, old_size, align, new_size)` and `@resize(p, old_size, align,
// new_size)` map onto the runtime helper signatures `__rue_realloc(ptr,
// old_size, new_size, align)` and `__rue_resize(ptr, old_size, new_size,
// align)`, so the alignment operand (AIR argument 2) is passed last while
// `new_size` (AIR argument 3) precedes it. Keeping the intrinsic's `align`
// ahead of `new_size` keeps `(p, old_size, align, ...)` identical across
// `@free`, `@realloc`, and `@resize` at the call site.
const RESIZE_LAYOUT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::MutablePointerArgument {
        index: 0,
        source: RuntimeAirType::MutBytePointer,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 3,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::ValueArgument {
        index: 2,
        ty: AbiType::U64,
    },
];
// `@byte_copy` and `@byte_move` share one operand plan and differ only in the
// helper they select (memcpy vs memmove, RUE-937 / RUE-964).
const BYTE_COPY: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::MutablePointerArgument {
        index: 0,
        source: RuntimeAirType::MutBytePointer,
    },
    RuntimeOperandOrigin::BytePointerArgument(1),
    RuntimeOperandOrigin::ValueArgument {
        index: 2,
        ty: AbiType::U64,
    },
];
const BYTE_SET: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::MutablePointerArgument {
        index: 0,
        source: RuntimeAirType::MutBytePointer,
    },
    RuntimeOperandOrigin::ZeroExtendedArgument(1),
    RuntimeOperandOrigin::ValueArgument {
        index: 2,
        ty: AbiType::U64,
    },
];
const JOIN_INOUT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::MutablePointerArgument {
        index: 0,
        source: RuntimeAirType::MutPointer,
    },
    RuntimeOperandOrigin::CodePointerArgument(1),
    RuntimeOperandOrigin::MutablePointerArgument {
        index: 2,
        source: RuntimeAirType::MutPointer,
    },
    RuntimeOperandOrigin::CodePointerArgument(3),
];

// Panic helpers receive static source text, its packed position, and (for the
// message form) a text view as ordinary ABI operands. The runtime constructs
// its local FailureSite before entering the shared terminal reporter.
const PANIC: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::TextPointer(0),
    RuntimeOperandOrigin::TextLength(0),
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U64,
    },
    RuntimeOperandOrigin::TextPointer(2),
    RuntimeOperandOrigin::TextLength(2),
];
const PANIC_NO_MESSAGE: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::TextPointer(0),
    RuntimeOperandOrigin::TextLength(0),
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U64,
    },
];
// The ADR-0083 §5.1 failure record is a caller-owned fixed array borrowed by
// the terminal helper. `payload` remains the open, versioned field an
// assertion library fills in.
const TEST_FAILURE_REPORT: &[RuntimeOperandOrigin] =
    &[RuntimeOperandOrigin::FailureReportArgument(0)];
// `__rue_test_fail_assert(report, with_message)`. The report owns the site and
// all rendered views; the second operand states which of `@assert`'s two
// pinned stderr forms this is rather than leaving the helper to infer it from
// an empty message.
const TEST_FAIL_ASSERT: &[RuntimeOperandOrigin] = &[
    RuntimeOperandOrigin::FailureReportArgument(0),
    RuntimeOperandOrigin::ValueArgument {
        index: 1,
        ty: AbiType::U32,
    },
];

impl RuntimeCallKind {
    pub const ALL: [Self; 54] = [
        Self::StrByteAt,
        Self::StrCharScalar,
        Self::StrCharNext,
        Self::StrCharScalarLossy,
        Self::StrCharNextLossy,
        Self::ToString,
        Self::ToStringUnsigned,
        Self::ToStringFloat,
        Self::StrPrintAggregate,
        Self::StrPrintProjected,
        Self::StrPrintlnAggregate,
        Self::StrPrintlnProjected,
        Self::StrEprintAggregate,
        Self::StrEprintProjected,
        Self::StrEprintlnAggregate,
        Self::StrEprintlnProjected,
        Self::DebugI64,
        Self::DebugU64,
        Self::DebugBool,
        Self::DebugFloat,
        Self::DebugStr,
        Self::Panic,
        Self::PanicNoMessage,
        Self::AssertFailed,
        Self::BoundsCheck,
        Self::ReadLine,
        Self::ParseI32,
        Self::ParseI64,
        Self::ParseU32,
        Self::ParseU64,
        Self::RandomU32,
        Self::RandomU64,
        Self::Alloc,
        Self::AllocZeroed,
        Self::Free,
        Self::Realloc,
        Self::Resize,
        Self::ArgCount,
        Self::ArgPtr,
        Self::ArgLen,
        Self::EnvCount,
        Self::EnvPtr,
        Self::EnvLen,
        Self::ByteCopy,
        Self::ByteMove,
        Self::ByteSet,
        Self::JoinInout,
        Self::TestNormalizeProcess,
        Self::TestComplete,
        Self::TestFail,
        Self::TestFailComparison,
        Self::TestFailAssert,
        Self::TestUsageError,
        Self::UninhabitedRead,
    ];

    pub const fn helper(self) -> RuntimeHelperId {
        match self {
            Self::StrByteAt => RuntimeHelperId::StrByteAt,
            Self::StrCharScalar => RuntimeHelperId::StrCharScalar,
            Self::StrCharNext => RuntimeHelperId::StrCharNext,
            Self::StrCharScalarLossy => RuntimeHelperId::StrCharScalarLossy,
            Self::StrCharNextLossy => RuntimeHelperId::StrCharNextLossy,
            Self::ToString => RuntimeHelperId::ToString,
            Self::ToStringUnsigned => RuntimeHelperId::ToStringUnsigned,
            Self::ToStringFloat => RuntimeHelperId::ToStringFloat,
            Self::StrPrintAggregate | Self::StrPrintProjected => RuntimeHelperId::StrPrint,
            Self::StrPrintlnAggregate | Self::StrPrintlnProjected => RuntimeHelperId::StrPrintln,
            Self::StrEprintAggregate | Self::StrEprintProjected => RuntimeHelperId::StrEprint,
            Self::StrEprintlnAggregate | Self::StrEprintlnProjected => RuntimeHelperId::StrEprintln,
            Self::DebugI64 => RuntimeHelperId::DebugI64,
            Self::DebugU64 => RuntimeHelperId::DebugU64,
            Self::DebugBool => RuntimeHelperId::DebugBool,
            Self::DebugFloat => RuntimeHelperId::DebugFloat,
            Self::DebugStr => RuntimeHelperId::DebugStr,
            Self::Panic => RuntimeHelperId::Panic,
            Self::PanicNoMessage => RuntimeHelperId::PanicNoMessage,
            Self::AssertFailed => RuntimeHelperId::AssertFailed,
            Self::BoundsCheck => RuntimeHelperId::BoundsCheck,
            Self::ReadLine => RuntimeHelperId::ReadLine,
            Self::ParseI32 => RuntimeHelperId::ParseI32,
            Self::ParseI64 => RuntimeHelperId::ParseI64,
            Self::ParseU32 => RuntimeHelperId::ParseU32,
            Self::ParseU64 => RuntimeHelperId::ParseU64,
            Self::RandomU32 => RuntimeHelperId::RandomU32,
            Self::RandomU64 => RuntimeHelperId::RandomU64,
            Self::Alloc => RuntimeHelperId::Alloc,
            Self::AllocZeroed => RuntimeHelperId::AllocZeroed,
            Self::Free => RuntimeHelperId::Free,
            Self::Realloc => RuntimeHelperId::Realloc,
            Self::Resize => RuntimeHelperId::Resize,
            Self::ArgCount => RuntimeHelperId::ArgCount,
            Self::ArgPtr => RuntimeHelperId::ArgPtr,
            Self::ArgLen => RuntimeHelperId::ArgLen,
            Self::EnvCount => RuntimeHelperId::EnvCount,
            Self::EnvPtr => RuntimeHelperId::EnvPtr,
            Self::EnvLen => RuntimeHelperId::EnvLen,
            Self::ByteCopy => RuntimeHelperId::ByteCopy,
            Self::ByteMove => RuntimeHelperId::ByteMove,
            Self::ByteSet => RuntimeHelperId::ByteSet,
            Self::JoinInout => RuntimeHelperId::JoinInout,
            Self::TestNormalizeProcess => RuntimeHelperId::TestNormalizeProcess,
            Self::TestComplete => RuntimeHelperId::TestComplete,
            Self::TestFail => RuntimeHelperId::TestFail,
            Self::TestFailComparison => RuntimeHelperId::TestFailComparison,
            Self::TestFailAssert => RuntimeHelperId::TestFailAssert,
            Self::TestUsageError => RuntimeHelperId::TestUsageError,
            Self::UninhabitedRead => RuntimeHelperId::UninhabitedRead,
        }
    }

    pub const fn operands(self) -> &'static [RuntimeOperandOrigin] {
        match self {
            Self::StrByteAt => STR_BYTE_AT,
            Self::StrCharScalar
            | Self::StrCharNext
            | Self::StrCharScalarLossy
            | Self::StrCharNextLossy => CHAR_INDEX,
            Self::ToString => FORMAT_SIGNED,
            Self::ToStringUnsigned => FORMAT_UNSIGNED,
            Self::ToStringFloat => FORMAT_FLOAT,
            Self::Panic => PANIC,
            Self::StrPrintAggregate
            | Self::StrPrintlnAggregate
            | Self::StrEprintAggregate
            | Self::StrEprintlnAggregate
            | Self::DebugStr => TEXT,
            Self::StrPrintProjected
            | Self::StrPrintlnProjected
            | Self::StrEprintProjected
            | Self::StrEprintlnProjected => PROJECTED_TEXT,
            Self::DebugI64 => SIGNED_SCALAR,
            Self::DebugU64 => UNSIGNED_SCALAR,
            Self::DebugBool => BOOL_SCALAR,
            Self::DebugFloat => FLOAT_BITS_AND_WIDTH,

            Self::PanicNoMessage => PANIC_NO_MESSAGE,
            Self::AssertFailed
            | Self::BoundsCheck
            | Self::RandomU32
            | Self::RandomU64
            | Self::ArgCount
            | Self::EnvCount
            | Self::TestNormalizeProcess
            | Self::TestComplete
            | Self::TestUsageError
            | Self::UninhabitedRead => NONE,
            Self::ArgPtr | Self::ArgLen | Self::EnvPtr | Self::EnvLen => PROCESS_INDEX,
            Self::ReadLine => READ_LINE,
            Self::ParseI32 | Self::ParseI64 | Self::ParseU32 | Self::ParseU64 => PARSE,
            Self::Alloc | Self::AllocZeroed => ALLOC,
            Self::Free => FREE,
            Self::Realloc | Self::Resize => RESIZE_LAYOUT,
            Self::ByteCopy | Self::ByteMove => BYTE_COPY,
            Self::ByteSet => BYTE_SET,
            Self::JoinInout => JOIN_INOUT,
            // The comparison form carries `kind`, `left`, and `right` where the
            // open form carries `kind`, `message`, and `payload`: three byte
            // views either way, so one operand plan serves both.
            Self::TestFail | Self::TestFailComparison => TEST_FAILURE_REPORT,
            Self::TestFailAssert => TEST_FAIL_ASSERT,
        }
    }

    pub const fn activation(self) -> RuntimeCallActivation {
        match self {
            Self::AssertFailed | Self::BoundsCheck => RuntimeCallActivation::WhenArgumentIsFalse(0),
            _ => RuntimeCallActivation::Always,
        }
    }

    pub fn validate(self) -> bool {
        let parameters = self.helper().helper().parameters;
        parameters.len() == self.operands().len()
            && self
                .operands()
                .iter()
                .zip(parameters)
                .all(|(o, p)| o.accepts(*p))
    }

    pub fn validate_air_arguments(self, arguments: &[RuntimeAirArgument]) -> bool {
        if self == Self::JoinInout {
            return arguments.len() == 4
                && matches!(arguments[0].mode, crate::AirArgMode::Inout)
                && matches!(arguments[2].mode, crate::AirArgMode::Inout)
                && matches!(arguments[1].mode, crate::AirArgMode::Normal)
                && matches!(arguments[3].mode, crate::AirArgMode::Normal)
                && matches!(
                    arguments[0].ty,
                    RuntimeAirType::MutPointer | RuntimeAirType::MutBytePointer
                )
                && arguments[1].ty == RuntimeAirType::CodePointer
                && matches!(
                    arguments[2].ty,
                    RuntimeAirType::MutPointer | RuntimeAirType::MutBytePointer
                )
                && arguments[3].ty == RuntimeAirType::CodePointer;
        }
        Self::validate_air_arguments_for_plan(self.operands(), self.activation(), arguments)
    }

    /// Classify one AIR argument at the runtime boundary.
    ///
    /// JoinInout's context values are arbitrary source types, so their ordinary
    /// AIR type may have no scalar runtime classification. Their `inout` role
    /// therefore supplies the mutable-pointer ABI type here. Callback slots
    /// retain the source classification so malformed non-function values are
    /// rejected by [`Self::validate_air_arguments`].
    pub fn classify_air_argument(
        self,
        index: usize,
        source: Option<RuntimeAirType>,
        mode: crate::AirArgMode,
    ) -> Option<RuntimeAirArgument> {
        if self == Self::JoinInout {
            return match index {
                0 | 2 => Some(RuntimeAirArgument {
                    ty: RuntimeAirType::MutPointer,
                    mode,
                }),
                1 | 3 => source.map(|ty| RuntimeAirArgument { ty, mode }),
                _ => None,
            };
        }
        source.map(|ty| RuntimeAirArgument { ty, mode })
    }

    pub fn validate_air_call(
        self,
        arguments: &[RuntimeAirArgument],
        result: RuntimeAirType,
    ) -> bool {
        self.validate_air_arguments(arguments) && self.validate_air_result(result)
    }

    pub fn validate_air_result(self, result: RuntimeAirType) -> bool {
        let helper = self.helper().helper();
        self.validate_air_result_for_manifest(helper.result, helper.return_behavior, result)
    }

    fn validate_air_result_for_manifest(
        self,
        helper_result: AbiResult,
        return_behavior: ReturnBehavior,
        result: RuntimeAirType,
    ) -> bool {
        if return_behavior == ReturnBehavior::Never && helper_result != AbiResult::Void {
            return false;
        }
        let expected = match self.activation() {
            RuntimeCallActivation::WhenArgumentIsFalse(_) => {
                if return_behavior != ReturnBehavior::Never {
                    return false;
                }
                RuntimeAirType::Unit
            }
            RuntimeCallActivation::Always => {
                if return_behavior == ReturnBehavior::Never {
                    RuntimeAirType::Never
                } else if let Some(shape) = self.out_result_shape() {
                    if helper_result != AbiResult::Void {
                        return false;
                    }
                    match shape {
                        AggregateShapeId::StrBufResult => RuntimeAirType::StrBuf,
                        AggregateShapeId::OptionStrBufResult => RuntimeAirType::OptionStrBuf,
                        AggregateShapeId::OptionIntResult => match self {
                            Self::ParseI32 => RuntimeAirType::OptionI32,
                            Self::ParseI64 => RuntimeAirType::OptionI64,
                            Self::ParseU32 => RuntimeAirType::OptionU32,
                            Self::ParseU64 => RuntimeAirType::OptionU64,
                            _ => return false,
                        },
                    }
                } else if helper_result == AbiResult::Scalar(AbiType::MutBytePointer) {
                    self.pointer_result_type()
                } else {
                    self.logical_scalar_result()
                        .unwrap_or_else(|| Self::air_type_for_abi_result(helper_result))
                }
            }
        };
        if result == RuntimeAirType::Never {
            expected == RuntimeAirType::Never
        } else {
            Self::air_type_accepts(expected, result)
        }
    }

    fn out_result_shape(self) -> Option<AggregateShapeId> {
        let mut shape = None;
        for operand in self.operands() {
            if let RuntimeOperandOrigin::OutResult(candidate) = operand {
                if shape.replace(*candidate).is_some() {
                    return None;
                }
            }
        }
        shape
    }

    fn pointer_result_type(self) -> RuntimeAirType {
        self.operands()
            .iter()
            .find_map(|operand| match operand {
                RuntimeOperandOrigin::MutablePointerArgument { source, .. } => Some(*source),
                _ => None,
            })
            .unwrap_or(RuntimeAirType::MutBytePointer)
    }

    fn logical_scalar_result(self) -> Option<RuntimeAirType> {
        match self {
            Self::StrByteAt => Some(RuntimeAirType::U8),
            Self::StrCharScalar | Self::StrCharScalarLossy => Some(RuntimeAirType::U32),
            _ => None,
        }
    }

    fn validate_air_arguments_for_plan(
        operands: &[RuntimeOperandOrigin],
        activation: RuntimeCallActivation,
        arguments: &[RuntimeAirArgument],
    ) -> bool {
        let mut requirements = vec![None; arguments.len()];
        let mut require = |index: u8, ty: RuntimeAirType| {
            let Some(slot) = requirements.get_mut(index as usize) else {
                return false;
            };
            match *slot {
                Some(existing) => existing == ty,
                None => {
                    *slot = Some(ty);
                    true
                }
            }
        };
        for operand in operands {
            let valid = match *operand {
                RuntimeOperandOrigin::OutResult(_)
                | RuntimeOperandOrigin::OptionDiscriminant(_) => true,
                RuntimeOperandOrigin::ValueArgument { index, ty } => {
                    require(index, Self::air_type_for_abi_value(ty))
                }
                RuntimeOperandOrigin::CodePointerArgument(index) => {
                    require(index, RuntimeAirType::CodePointer)
                }
                RuntimeOperandOrigin::SignExtendedArgument(index) => {
                    require(index, RuntimeAirType::SignedInteger)
                }
                RuntimeOperandOrigin::ZeroExtendedArgument(index) => {
                    require(index, RuntimeAirType::UnsignedInteger)
                }
                RuntimeOperandOrigin::BoolWordArgument(index) => {
                    require(index, RuntimeAirType::Bool)
                }
                RuntimeOperandOrigin::AbiExtendedIntegerArgument(index) => {
                    require(index, RuntimeAirType::Integer)
                }
                RuntimeOperandOrigin::MutablePointerArgument { index, source } => {
                    matches!(
                        source,
                        RuntimeAirType::MutPointer | RuntimeAirType::MutBytePointer
                    ) && require(index, source)
                }
                RuntimeOperandOrigin::TextPointer(index)
                | RuntimeOperandOrigin::TextLength(index) => require(index, RuntimeAirType::Text),
                RuntimeOperandOrigin::BytePointerArgument(index) => {
                    require(index, RuntimeAirType::BytePointer)
                }
                RuntimeOperandOrigin::ProjectedTextPointer(index) => {
                    require(index, RuntimeAirType::BytePointer)
                }
                RuntimeOperandOrigin::ProjectedTextLength(index) => {
                    require(index, RuntimeAirType::U64)
                }
                RuntimeOperandOrigin::FailureReportArgument(index) => {
                    require(index, RuntimeAirType::FailureReport)
                }
            };
            if !valid {
                return false;
            }
        }
        if let RuntimeCallActivation::WhenArgumentIsFalse(index) = activation
            && !require(index, RuntimeAirType::Bool)
        {
            return false;
        }
        requirements
            .iter()
            .zip(arguments)
            .all(|(expected, actual)| {
                let Some(expected) = expected else {
                    return false;
                };
                if !Self::air_type_accepts(*expected, actual.ty) {
                    return false;
                }
                match expected {
                    RuntimeAirType::FailureReport => actual.mode == crate::AirArgMode::Borrow,
                    _ => actual.mode == crate::AirArgMode::Normal,
                }
            })
    }

    fn air_type_for_abi_value(ty: AbiType) -> RuntimeAirType {
        match ty {
            AbiType::I32 => RuntimeAirType::SignedInteger,
            AbiType::I64 => RuntimeAirType::I64,
            AbiType::U32 => RuntimeAirType::U32,
            AbiType::U64 | AbiType::Usize => RuntimeAirType::U64,
            AbiType::BoolWordI64 => RuntimeAirType::Bool,
            AbiType::Byte => RuntimeAirType::UnsignedInteger,
            AbiType::MutBytePointer => RuntimeAirType::MutBytePointer,
            AbiType::FailureReport => RuntimeAirType::FailureReport,
            AbiType::CodePointer => RuntimeAirType::CodePointer,
        }
    }

    fn air_type_for_abi_result(result: AbiResult) -> RuntimeAirType {
        match result {
            AbiResult::Void => RuntimeAirType::Unit,
            AbiResult::Scalar(AbiType::Byte) => RuntimeAirType::U8,
            AbiResult::Scalar(ty) => Self::air_type_for_abi_value(ty),
        }
    }

    fn air_type_accepts(expected: RuntimeAirType, actual: RuntimeAirType) -> bool {
        use RuntimeAirType as T;
        if actual == T::Never {
            return true;
        }
        match expected {
            T::SignedInteger => matches!(actual, T::SignedInteger | T::I64),
            T::UnsignedInteger => {
                matches!(actual, T::UnsignedInteger | T::U64 | T::U32)
            }
            T::Integer => matches!(
                actual,
                T::Integer | T::SignedInteger | T::UnsignedInteger | T::I64 | T::U64 | T::U32
            ),
            T::BytePointer => matches!(
                actual,
                T::BytePointer | T::ConstBytePointer | T::MutBytePointer
            ),
            // No runtime helper takes a non-`u8` pointer since the allocation
            // family became byte-shaped (ADR-0059 Phase 3), but the AIR
            // classification still distinguishes the two, and a `ptr mut u8`
            // satisfies a plan written for any mutable pointer.
            T::MutPointer => matches!(actual, T::MutPointer | T::MutBytePointer),
            _ => expected == actual,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_runtime_call_plan_matches_the_manifest() {
        for kind in RuntimeCallKind::ALL {
            assert!(kind.validate(), "{kind:?}");
        }
        assert_eq!(
            RuntimeCallKind::Panic.activation(),
            RuntimeCallActivation::Always
        );
        assert_eq!(
            RuntimeCallKind::BoundsCheck.helper(),
            RuntimeHelperId::BoundsCheck
        );
        assert_eq!(
            RuntimeCallKind::BoundsCheck.activation(),
            RuntimeCallActivation::WhenArgumentIsFalse(0)
        );
    }

    #[test]
    fn air_argument_validation_rejects_arity_type_and_mode_drift() {
        let normal = |ty| RuntimeAirArgument {
            ty,
            mode: crate::AirArgMode::Normal,
        };
        assert!(RuntimeCallKind::ToString.validate_air_arguments(&[normal(RuntimeAirType::I64)]));
        assert!(!RuntimeCallKind::ToString.validate_air_arguments(&[normal(RuntimeAirType::U64)]));
        assert!(
            !RuntimeCallKind::Alloc
                .validate_air_arguments(&[normal(RuntimeAirType::SignedInteger)])
        );
        assert!(
            !RuntimeCallKind::StrCharNext.validate_air_arguments(&[
                normal(RuntimeAirType::Text),
                normal(RuntimeAirType::U64),
            ])
        );
        assert!(
            !RuntimeCallKind::AssertFailed.validate_air_arguments(&[RuntimeAirArgument {
                ty: RuntimeAirType::Bool,
                mode: crate::AirArgMode::Borrow,
            }])
        );
        for mode in [
            crate::AirArgMode::Normal,
            crate::AirArgMode::Borrow,
            crate::AirArgMode::Inout,
        ] {
            for (kind, ty, extra) in [
                (
                    RuntimeCallKind::TestFail,
                    RuntimeAirType::FailureReport,
                    None,
                ),
                (
                    RuntimeCallKind::TestFailComparison,
                    RuntimeAirType::FailureReport,
                    None,
                ),
                (
                    RuntimeCallKind::TestFailAssert,
                    RuntimeAirType::FailureReport,
                    Some(RuntimeAirType::U32),
                ),
            ] {
                let mut arguments = vec![RuntimeAirArgument { ty, mode }];
                if let Some(extra) = extra {
                    arguments.push(normal(extra));
                }
                assert_eq!(
                    kind.validate_air_arguments(&arguments),
                    mode == crate::AirArgMode::Borrow,
                    "{kind:?} must require an exact borrowed report, got {mode:?}",
                );
            }
        }
        assert!(
            RuntimeCallKind::PanicNoMessage.validate_air_arguments(&[
                normal(RuntimeAirType::Text),
                normal(RuntimeAirType::U64),
            ])
        );
        assert!(!RuntimeCallKind::PanicNoMessage.validate_air_arguments(&[
            RuntimeAirArgument {
                ty: RuntimeAirType::Text,
                mode: crate::AirArgMode::Borrow,
            },
            normal(RuntimeAirType::U64),
        ]));
        assert!(RuntimeCallKind::Panic.validate_air_arguments(&[
            normal(RuntimeAirType::Text),
            normal(RuntimeAirType::U64),
            normal(RuntimeAirType::Text),
        ]));
    }

    #[test]
    fn join_inout_classification_owns_roles_and_rejects_malformed_arguments() {
        let normal = |ty| RuntimeAirArgument {
            ty,
            mode: crate::AirArgMode::Normal,
        };
        let inout = |ty| RuntimeAirArgument {
            ty,
            mode: crate::AirArgMode::Inout,
        };

        assert_eq!(
            RuntimeCallKind::JoinInout.classify_air_argument(0, None, crate::AirArgMode::Inout),
            Some(inout(RuntimeAirType::MutPointer))
        );
        assert_eq!(
            RuntimeCallKind::JoinInout.classify_air_argument(
                1,
                Some(RuntimeAirType::CodePointer),
                crate::AirArgMode::Normal,
            ),
            Some(normal(RuntimeAirType::CodePointer))
        );
        assert_eq!(
            RuntimeCallKind::JoinInout.classify_air_argument(
                1,
                Some(RuntimeAirType::I64),
                crate::AirArgMode::Normal,
            ),
            Some(normal(RuntimeAirType::I64))
        );
        assert_eq!(
            RuntimeCallKind::JoinInout.classify_air_argument(
                4,
                Some(RuntimeAirType::CodePointer),
                crate::AirArgMode::Normal,
            ),
            None
        );

        assert!(RuntimeCallKind::JoinInout.validate_air_arguments(&[
            inout(RuntimeAirType::MutBytePointer),
            normal(RuntimeAirType::CodePointer),
            inout(RuntimeAirType::MutPointer),
            normal(RuntimeAirType::CodePointer),
        ]));
        assert!(!RuntimeCallKind::JoinInout.validate_air_arguments(&[
            normal(RuntimeAirType::MutPointer),
            normal(RuntimeAirType::CodePointer),
            inout(RuntimeAirType::MutPointer),
            normal(RuntimeAirType::CodePointer),
        ]));
        assert!(!RuntimeCallKind::JoinInout.validate_air_arguments(&[
            inout(RuntimeAirType::MutPointer),
            normal(RuntimeAirType::I64),
            inout(RuntimeAirType::MutPointer),
            normal(RuntimeAirType::CodePointer),
        ]));
    }

    #[test]
    fn operand_origin_validation_rejects_out_of_range_and_wrong_source_types() {
        let normal = |ty| RuntimeAirArgument {
            ty,
            mode: crate::AirArgMode::Normal,
        };
        assert!(!RuntimeCallKind::validate_air_arguments_for_plan(
            &[RuntimeOperandOrigin::ValueArgument {
                index: 1,
                ty: AbiType::U64,
            }],
            RuntimeCallActivation::Always,
            &[normal(RuntimeAirType::U64)],
        ));
        assert!(!RuntimeCallKind::validate_air_arguments_for_plan(
            &[RuntimeOperandOrigin::TextPointer(0)],
            RuntimeCallActivation::Always,
            &[normal(RuntimeAirType::U64)],
        ));
        assert!(!RuntimeCallKind::validate_air_arguments_for_plan(
            &[RuntimeOperandOrigin::MutablePointerArgument {
                index: 0,
                source: RuntimeAirType::MutBytePointer,
            }],
            RuntimeCallActivation::Always,
            &[normal(RuntimeAirType::MutPointer)],
        ));
    }

    #[test]
    fn layout_returning_plans_require_a_byte_pointer_and_u64_sizes() {
        let normal = |ty| RuntimeAirArgument {
            ty,
            mode: crate::AirArgMode::Normal,
        };
        // `@realloc`/`@resize`: (ptr mut u8, old_size, align, new_size).
        let layout = [
            normal(RuntimeAirType::MutBytePointer),
            normal(RuntimeAirType::U64),
            normal(RuntimeAirType::U64),
            normal(RuntimeAirType::U64),
        ];
        assert!(RuntimeCallKind::Realloc.validate_air_arguments(&layout));
        assert!(RuntimeCallKind::Resize.validate_air_arguments(&layout));
        // The pointer operand is not interchangeable with a size operand.
        assert!(!RuntimeCallKind::Realloc.validate_air_arguments(&[
            normal(RuntimeAirType::U64),
            normal(RuntimeAirType::U64),
            normal(RuntimeAirType::U64),
            normal(RuntimeAirType::MutBytePointer),
        ]));
        // `@free`: (ptr mut u8, size, align) — one operand shorter.
        assert!(!RuntimeCallKind::Free.validate_air_arguments(&layout));
        assert!(RuntimeCallKind::Free.validate_air_arguments(&layout[..3]));
    }

    #[test]
    fn result_validation_rejects_aggregate_pointer_and_control_flow_drift() {
        assert!(RuntimeCallKind::ToString.validate_air_result(RuntimeAirType::StrBuf));
        assert!(!RuntimeCallKind::ToString.validate_air_result(RuntimeAirType::Text));
        assert!(RuntimeCallKind::ReadLine.validate_air_result(RuntimeAirType::OptionStrBuf));
        assert!(!RuntimeCallKind::ReadLine.validate_air_result(RuntimeAirType::StrBuf));
        for (kind, expected, wrong_width) in [
            (
                RuntimeCallKind::ParseI32,
                RuntimeAirType::OptionI32,
                RuntimeAirType::OptionI64,
            ),
            (
                RuntimeCallKind::ParseI64,
                RuntimeAirType::OptionI64,
                RuntimeAirType::OptionI32,
            ),
            (
                RuntimeCallKind::ParseU32,
                RuntimeAirType::OptionU32,
                RuntimeAirType::OptionU64,
            ),
            (
                RuntimeCallKind::ParseU64,
                RuntimeAirType::OptionU64,
                RuntimeAirType::OptionU32,
            ),
        ] {
            assert!(kind.validate_air_result(expected));
            assert!(!kind.validate_air_result(wrong_width));
            assert!(!kind.validate_air_result(RuntimeAirType::OptionStrBuf));
        }
        for kind in [RuntimeCallKind::Alloc, RuntimeCallKind::AllocZeroed] {
            assert!(kind.validate_air_result(RuntimeAirType::MutBytePointer));
            assert!(!kind.validate_air_result(RuntimeAirType::U64));
        }
        // `@resize` reports success as a `bool`, not as a pointer.
        assert!(RuntimeCallKind::Resize.validate_air_result(RuntimeAirType::Bool));
        assert!(!RuntimeCallKind::Resize.validate_air_result(RuntimeAirType::MutBytePointer));
        assert!(RuntimeCallKind::Realloc.validate_air_result(RuntimeAirType::MutBytePointer));
        assert!(!RuntimeCallKind::Realloc.validate_air_result(RuntimeAirType::Bool));
        // The overlapping and non-overlapping bulk moves are both statements.
        assert!(RuntimeCallKind::ByteMove.validate_air_result(RuntimeAirType::Unit));
        assert!(!RuntimeCallKind::ByteMove.validate_air_result(RuntimeAirType::U64));
        assert!(RuntimeCallKind::Panic.validate_air_result(RuntimeAirType::Never));
        assert!(!RuntimeCallKind::Panic.validate_air_result(RuntimeAirType::Unit));
        assert!(RuntimeCallKind::AssertFailed.validate_air_result(RuntimeAirType::Unit));
        assert!(!RuntimeCallKind::AssertFailed.validate_air_result(RuntimeAirType::Never));
        assert!(RuntimeCallKind::RandomU32.validate_air_result(RuntimeAirType::U32));
        assert!(!RuntimeCallKind::RandomU32.validate_air_result(RuntimeAirType::U64));
        assert!(RuntimeCallKind::RandomU64.validate_air_result(RuntimeAirType::U64));
        assert!(!RuntimeCallKind::RandomU64.validate_air_result(RuntimeAirType::U32));
        assert!(RuntimeCallKind::StrByteAt.validate_air_result(RuntimeAirType::U8));
        assert!(!RuntimeCallKind::StrByteAt.validate_air_result(RuntimeAirType::U32));
        assert!(
            !RuntimeCallKind::AssertFailed.validate_air_result_for_manifest(
                AbiResult::Scalar(AbiType::U64),
                ReturnBehavior::Never,
                RuntimeAirType::Unit,
            )
        );
    }

    #[test]
    fn abi_scalar_result_mapping_preserves_exact_widths_and_bool() {
        assert_eq!(
            RuntimeCallKind::air_type_for_abi_result(AbiResult::Scalar(AbiType::I64)),
            RuntimeAirType::I64
        );
        assert_eq!(
            RuntimeCallKind::air_type_for_abi_result(AbiResult::Scalar(AbiType::U32)),
            RuntimeAirType::U32
        );
        assert_eq!(
            RuntimeCallKind::air_type_for_abi_result(AbiResult::Scalar(AbiType::U64)),
            RuntimeAirType::U64
        );
        assert_eq!(
            RuntimeCallKind::air_type_for_abi_result(AbiResult::Scalar(AbiType::BoolWordI64)),
            RuntimeAirType::Bool
        );
        assert_eq!(
            RuntimeCallKind::air_type_for_abi_result(AbiResult::Void),
            RuntimeAirType::Unit
        );
    }
}
