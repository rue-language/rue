//! Exact model-gap inventory for the expanded `rue-spec` corpus.

use super::{InventoryScope, ModelGapAudit, ModelGapRegistration};
use rue_oracle::{ExternalDependencyKind, ModelGapKind, SemanticGapKind, UnsupportedIntrinsicKind};
use std::fmt;

/// Stable spec-corpus identity. The case name is the post-template-expansion
/// name returned by `rue-test-runner`; file paths are deliberately excluded.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CaseId {
    section: String,
    case: String,
}

impl CaseId {
    pub(crate) fn new(section: impl Into<String>, case: impl Into<String>) -> Self {
        Self {
            section: section.into(),
            case: case.into(),
        }
    }
}

impl fmt::Display for CaseId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} :: {}", self.section, self.case)
    }
}

struct Entry {
    section: &'static str,
    case: &'static str,
    kind: ModelGapKind,
    only_on: &'static [&'static str],
}

impl Entry {
    const fn new(
        section: &'static str,
        case: &'static str,
        kind: ModelGapKind,
        only_on: &'static [&'static str],
    ) -> Self {
        Self {
            section,
            case,
            kind,
            only_on,
        }
    }

    fn registration(&self) -> ModelGapRegistration<CaseId> {
        ModelGapRegistration::new(
            CaseId::new(self.section, self.case),
            self.kind,
            self.only_on.iter().copied(),
        )
    }
}

/// The complete accepted spec oracle-debt inventory across every supported
/// host. Entries are generated from production typed diagnostics and reviewed
/// against the authoritative, post-template-expansion corpus.
const ENTRIES: &[Entry] = &[
    // Borrowing an EMPTY fixed array as a slice (7.2:14) materializes the
    // pointer word as `@int_to_ptr(0)` rather than `@raw(arr[0])`, because
    // `[T; 0]` has no element 0 to address. The oracle models neither that
    // conventional null pointer nor a read through it — and it never needs to:
    // every slice read is guarded by `i < len`, and `len` is 0, so the pointer
    // is unobservable. Non-empty slice cases in this section are fully modeled
    // and diffed; only the empty-view cases are debt.
    Entry::new(
        "arrays.slices",
        "slice_coercion_empty_array_is_exempt_from_narrow_restriction",
        intrinsic(UnsupportedIntrinsicKind::EmptySlicePointer),
        &[],
    ),
    Entry::new(
        "arrays.slices",
        "slice_index_into_empty_view_traps",
        intrinsic(UnsupportedIntrinsicKind::EmptySlicePointer),
        &[],
    ),
    Entry::new(
        "arrays.slices",
        "slice_len_of_empty_view_is_zero",
        intrinsic(UnsupportedIntrinsicKind::EmptySlicePointer),
        &[],
    ),
    // The same empty-view debt where the element is itself a fixed array
    // (RUE-2270). The element type decides nothing here: `[T; 0]` has no
    // element 0 to address whatever `T` is, which is exactly why the
    // coercion's stride rule exempts it.
    Entry::new(
        "arrays.slices",
        "slice_of_a_fixed_array_element_over_an_empty_array_coerces",
        intrinsic(UnsupportedIntrinsicKind::EmptySlicePointer),
        &[],
    ),
    Entry::new(
        "arrays.slices",
        "slice_of_a_narrow_fixed_array_element_over_an_empty_array_coerces",
        intrinsic(UnsupportedIntrinsicKind::EmptySlicePointer),
        &[],
    ),
    // A *failing* comparison assertion renders both operands first (spec
    // 4.13:5f), and the compiler-synthesized structural printer opens by taking
    // a bounded buffer from the allocation helper. The interpreter stops there;
    // the holding cases beside these are modeled and agree, because a passing
    // comparison renders nothing.
    Entry::new(
        "expressions.intrinsics",
        "assert_eq_failing_aborts_with_its_pinned_message",
        intrinsic(UnsupportedIntrinsicKind::Allocate),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "assert_eq_on_a_string_carrying_struct_aborts_on_different_bytes",
        intrinsic(UnsupportedIntrinsicKind::Allocate),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "assert_ne_failing_names_the_other_comparison",
        intrinsic(UnsupportedIntrinsicKind::Allocate),
        &[],
    ),
    // Source-defined StrBuf methods may still expose an unsupported target or
    // runtime boundary; their ordinary projection, allocation, pointer, and
    // inout representation paths are modeled.
    Entry::new(
        "expressions.intrinsics",
        "parse_empty_string_yields_none",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_basic",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_boundary",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_leading_zeros",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_max",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_min",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_negative",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_string_not_consumed",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i32_zero",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i64_basic",
        intrinsic(UnsupportedIntrinsicKind::ParseI64),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_i64_negative",
        intrinsic(UnsupportedIntrinsicKind::ParseI64),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_invalid_char_yields_none",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_negative_unsigned_yields_none",
        intrinsic(UnsupportedIntrinsicKind::ParseU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_overflow_i32_yields_none",
        intrinsic(UnsupportedIntrinsicKind::ParseI32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_overflow_u32_yields_none",
        intrinsic(UnsupportedIntrinsicKind::ParseU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_u32_basic",
        intrinsic(UnsupportedIntrinsicKind::ParseU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "parse_u64_basic",
        intrinsic(UnsupportedIntrinsicKind::ParseU64),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u32_entropy_failure_behavior",
        external(ExternalDependencyKind::RandomU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u32_in_range_expression",
        external(ExternalDependencyKind::RandomU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u32_multiple_calls",
        external(ExternalDependencyKind::RandomU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u32_no_args",
        external(ExternalDependencyKind::RandomU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u32_returns_u32",
        external(ExternalDependencyKind::RandomU32),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u64_multiple_calls",
        external(ExternalDependencyKind::RandomU64),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u64_no_args",
        external(ExternalDependencyKind::RandomU64),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "random_u64_returns_u64",
        external(ExternalDependencyKind::RandomU64),
        &[],
    ),
    // std.env's process-argument/environment intrinsics read captured process
    // state, an external dependency like `@random_*` (RUE-935). Each case's
    // first such read (its `@arg_count`/`@env_count`) decides the kind.
    Entry::new(
        "expressions.intrinsics",
        "arg_count_includes_argv0",
        external(ExternalDependencyKind::ArgCount),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "arg_len_and_ptr_in_and_out_of_range",
        external(ExternalDependencyKind::ArgCount),
        &[],
    ),
    Entry::new(
        "expressions.intrinsics",
        "env_len_and_ptr_out_of_range",
        external(ExternalDependencyKind::EnvCount),
        &[],
    ),
    Entry::new(
        "expressions.try",
        "try_parse_freestanding_no_imports",
        intrinsic(UnsupportedIntrinsicKind::ParseI64),
        &[],
    ),
    Entry::new(
        "expressions.try",
        "try_parse_intrinsic_none_short_circuits",
        intrinsic(UnsupportedIntrinsicKind::ParseI64),
        &[],
    ),
    Entry::new(
        "expressions.try",
        "try_parse_intrinsic_some",
        intrinsic(UnsupportedIntrinsicKind::ParseI64),
        &[],
    ),
    // RUE-2167: `@int_to_ptr` of a literal address. The oracle's heap is
    // allocation-shaped, so it models exactly two address sources: a zero
    // address, which is the null pointer, and an address carrying the
    // provenance of the pointer `@ptr_to_int` produced it from. A bare numeric
    // address names no allocation it knows, so the interpreter stops with the
    // typed `IntToPointer` gap rather than inventing one. The sibling
    // `int_to_ptr_zero_is_the_null_pointer` and `@ptr_to_int` round-trip cases
    // in this section are fully modeled and diffed; only these literal
    // addresses are debt.
    Entry::new(
        "runtime.pointers",
        "int_to_ptr_literal_address_spans_the_u64_range",
        intrinsic(UnsupportedIntrinsicKind::IntToPointer),
        &[],
    ),
    Entry::new(
        "runtime.pointers",
        "int_to_ptr_literal_address_takes_u64",
        intrinsic(UnsupportedIntrinsicKind::IntToPointer),
        &[],
    ),
    // RUE-2548 (9.2:6f): a read through a pointer whose pointee is a type with
    // a zero-length `never` part, or an enum with a buildable variant,
    // completes. The oracle does not model `@ptr_read`/`@ptr_write`, so it
    // stops with the typed gap; the spec runner still checks the compiler's
    // run.
    Entry::new(
        "runtime.pointers",
        "ptr_read_enum_with_a_buildable_variant_completes",
        intrinsic(UnsupportedIntrinsicKind::PointerWrite),
        &[],
    ),
    Entry::new(
        "runtime.pointers",
        "ptr_read_struct_with_zero_length_never_field_completes",
        intrinsic(UnsupportedIntrinsicKind::PointerWrite),
        &[],
    ),
    Entry::new(
        "runtime.pointers",
        "ptr_read_zero_length_never_array_completes",
        intrinsic(UnsupportedIntrinsicKind::PointerRead),
        &[],
    ),
    // RUE-2548 (9.2:6f): the dangling-pointer case re-forms a pointer to a
    // freed block from its address. The oracle's heap names no live
    // allocation for that address, so it stops with the typed `IntToPointer`
    // gap before the read; every other uninhabited-read panic case in this
    // section is fully modeled and diffed (`TrapKind::UninhabitedRead`).
    Entry::new(
        "runtime.pointers",
        "ptr_read_uninhabited_through_dangling_panics",
        intrinsic(UnsupportedIntrinsicKind::IntToPointer),
        &[],
    ),
    Entry::new(
        "runtime.pointers",
        "ptr_read_unaligned_uninhabited_through_dangling_panics",
        intrinsic(UnsupportedIntrinsicKind::IntToPointer),
        &[],
    ),
    // ADR-0059 phase 5 (RUE-963): the typed-access width and unaligned round
    // trip cases anchor their pointers via @int_to_ptr, which the oracle does
    // not model.

    // ADR-0052 phase 7 (RUE-978): these cases still depend on an unaligned
    // access outcome that is outside the modeled contract; allocation and
    // typed byte access themselves are modeled by the oracle.
    Entry::new(
        "runtime.syscall",
        "syscall_basic_aarch64",
        external(ExternalDependencyKind::SystemCall),
        &["aarch64-linux"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_basic_x86_64",
        external(ExternalDependencyKind::SystemCall),
        &["x86-64-linux"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_checked_block_expression",
        external(ExternalDependencyKind::SystemCall),
        &["x86-64-linux"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_checked_block_expression_aarch64",
        external(ExternalDependencyKind::SystemCall),
        &["aarch64-linux"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_error_is_negative_aarch64_macos",
        external(ExternalDependencyKind::SystemCall),
        &["aarch64-macos"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_max_args",
        external(ExternalDependencyKind::SystemCall),
        &["x86-64-linux"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_returns_i64",
        external(ExternalDependencyKind::SystemCall),
        &["x86-64-linux"],
    ),
    Entry::new(
        "runtime.syscall",
        "syscall_returns_i64_aarch64",
        external(ExternalDependencyKind::SystemCall),
        &["aarch64-linux"],
    ),
    // RUE-1614: the legal consume-before-`?` regression case exercises the
    // early-return failure edge through @parse_i64, which the oracle does
    // not model (same debt as the expressions.try entries above).
    Entry::new(
        "types.move-semantics",
        "linear_consumed_before_try_accepted",
        intrinsic(UnsupportedIntrinsicKind::ParseI64),
        &[],
    ),
];

pub(crate) fn audit(scope: InventoryScope) -> ModelGapAudit<CaseId> {
    ModelGapAudit::new(
        "rue-spec",
        scope,
        ENTRIES.iter().map(Entry::registration),
        render_registration,
    )
}

fn render_registration(identity: &CaseId, kind: ModelGapKind, only_on: &[String]) -> String {
    let only_on = if only_on.is_empty() {
        "&[]".to_string()
    } else {
        format!(
            "&[{}]",
            only_on
                .iter()
                .map(|platform| format!("{platform:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    format!(
        "        Entry::new({:?}, {:?}, {}, {}),",
        identity.section,
        identity.case,
        render_kind(kind),
        only_on
    )
}

fn render_kind(kind: ModelGapKind) -> String {
    match kind {
        ModelGapKind::Semantic(SemanticGapKind::Intrinsic(kind)) => {
            format!("intrinsic(UnsupportedIntrinsicKind::{kind:?})")
        }
        ModelGapKind::Semantic(SemanticGapKind::RuntimeCall(kind)) => {
            format!("runtime_call(UnsupportedRuntimeCallKind::{kind:?})")
        }
        ModelGapKind::Semantic(SemanticGapKind::FlattenedParameterSlot) => {
            "semantic(SemanticGapKind::FlattenedParameterSlot)".to_string()
        }
        ModelGapKind::Semantic(SemanticGapKind::TextProjectionRead) => {
            "semantic(SemanticGapKind::TextProjectionRead)".to_string()
        }
        ModelGapKind::Semantic(SemanticGapKind::FloatArithmetic) => {
            "semantic(SemanticGapKind::FloatArithmetic)".to_string()
        }
        ModelGapKind::ExternalDependency(kind) => {
            format!("external(ExternalDependencyKind::{kind:?})")
        }
        ModelGapKind::ImplementationDefined(kind) => {
            format!("implementation_defined(ImplementationDefinedKind::{kind:?})")
        }
    }
}

const fn intrinsic(kind: UnsupportedIntrinsicKind) -> ModelGapKind {
    ModelGapKind::Semantic(SemanticGapKind::Intrinsic(kind))
}

const fn external(kind: ExternalDependencyKind) -> ModelGapKind {
    ModelGapKind::ExternalDependency(kind)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rendered_unknown_entry_uses_expanded_spec_identity_and_exact_scope() {
        assert_eq!(
            render_registration(
                &CaseId::new("runtime.syscall", "syscall_basic_aarch64"),
                external(ExternalDependencyKind::SystemCall),
                &["aarch64-linux".to_string()],
            ),
            concat!(
                "        Entry::new(\"runtime.syscall\", \"syscall_basic_aarch64\", ",
                "external(ExternalDependencyKind::SystemCall), &[\"aarch64-linux\"]),"
            )
        );
    }

    #[test]
    fn registry_identity_is_section_and_expanded_case_name() {
        assert_eq!(
            CaseId::new("types.integers", "u8_overflow_addition").to_string(),
            "types.integers :: u8_overflow_addition"
        );
    }
}
