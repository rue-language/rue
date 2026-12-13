//! Unification engine for Hindley-Milner type inference.
//!
//! This module provides the core unification algorithm:
//! - [`UnifyResult`] - Result of a unification attempt
//! - [`UnificationError`] - Error with span for reporting
//! - [`Unifier`] - The unification engine

use ahash::{AHashMap, AHashSet};
use lasso::Spur;

use super::constraint::{Constraint, Substitution};
use super::types::{InferType, TypeVarId};
use crate::Type;
use rue_span::Span;

/// Result of unifying two types.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnifyResult {
    /// Unification succeeded.
    Ok,

    /// Types are incompatible.
    TypeMismatch {
        expected: InferType,
        found: InferType,
    },

    /// Integer literal cannot unify with non-integer type.
    IntLiteralNonInteger { found: InferType },

    /// String literal cannot unify with a non-string type; the literal set
    /// the expectation and `found` is the other side.
    StringLiteralNonString { found: InferType },

    /// String literal cannot take the non-string type its context expects;
    /// the literal is the found side.
    StringLiteralMismatch { expected: InferType },

    /// Occurs check failed (would create infinite type).
    OccursCheck { var: TypeVarId, ty: InferType },

    /// Type must be signed but is unsigned.
    NotSigned { ty: Type },

    /// Type must be an integer but is not. An array operand is carried
    /// whole so the diagnostic names it.
    NotInteger { ty: InferType },

    /// Type must be unsigned but is signed.
    NotUnsigned { ty: InferType },

    /// Array lengths don't match.
    ArrayLengthMismatch { expected: u64, found: u64 },

    /// Two peer arrays pair a literal element with a `!` element
    /// (RUE-2559): a type mismatch of the two array types, in the
    /// constraint's (found, expected) direction. `string_literals` are the
    /// variables in the two types that stand for string literals no context
    /// has typed yet; they render as `{string}`, as an untyped integer
    /// literal renders as `{integer}`.
    PeerArrayMismatch {
        expected: InferType,
        found: InferType,
        string_literals: Vec<TypeVarId>,
    },
}

impl UnifyResult {
    /// Check if unification succeeded.
    pub fn is_ok(&self) -> bool {
        matches!(self, UnifyResult::Ok)
    }
}

/// Which side of a `(found, expected)` constraint a bound variable came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VarSide {
    Found,
    Expected,
}

/// An error that occurred during unification.
///
/// Captures the error details along with the span for error reporting.
#[derive(Debug, Clone)]
pub struct UnificationError {
    /// The type of error that occurred.
    pub kind: UnifyResult,
    /// The source location where the error occurred.
    pub span: Span,
}

impl UnificationError {
    /// Create a new unification error.
    pub fn new(kind: UnifyResult, span: Span) -> Self {
        Self { kind, span }
    }

    /// Get a human-readable error message.
    pub fn message(&self) -> String {
        match &self.kind {
            UnifyResult::Ok => unreachable!("UnificationError should never contain Ok"),
            UnifyResult::TypeMismatch { expected, found } => {
                format!("type mismatch: expected {expected}, found {found}")
            }
            UnifyResult::IntLiteralNonInteger { found } => {
                format!("integer literal cannot be used as {found}")
            }
            UnifyResult::StringLiteralNonString { found } => {
                format!("string literal cannot be used as {found}")
            }
            UnifyResult::StringLiteralMismatch { expected } if expected.is_int_literal() => {
                "type mismatch: expected integer type, found str".to_string()
            }
            UnifyResult::StringLiteralMismatch { expected } => {
                format!("type mismatch: expected {expected}, found str")
            }
            UnifyResult::OccursCheck { var, ty } => {
                format!("infinite type: {var} cannot unify with {ty}")
            }
            UnifyResult::NotSigned { ty } => {
                format!("cannot negate unsigned type {ty}")
            }
            UnifyResult::NotInteger { ty } => {
                format!("expected integer type, found {ty}")
            }
            UnifyResult::NotUnsigned { ty } => {
                format!("array index must be unsigned integer type, found {ty}")
            }
            UnifyResult::ArrayLengthMismatch { expected, found } => {
                format!("array length mismatch: expected {expected}, found {found}")
            }
            UnifyResult::PeerArrayMismatch {
                expected,
                found,
                string_literals,
            } => format!(
                "type mismatch: expected {}, found {}",
                render_peer_type(expected, string_literals),
                render_peer_type(found, string_literals)
            ),
        }
    }
}

/// Render one side of a [`UnifyResult::PeerArrayMismatch`]: an untyped
/// string literal is `{string}`, everything else as [`InferType`] displays.
fn render_peer_type(ty: &InferType, string_literals: &[TypeVarId]) -> String {
    match ty {
        InferType::Var(v) if string_literals.contains(v) => "{string}".to_string(),
        InferType::Array { element, length } => {
            format!("[{}; {length}]", render_peer_type(element, string_literals))
        }
        _ => ty.to_string(),
    }
}

/// Unification engine for type inference.
///
/// The unifier processes constraints and builds a substitution mapping
/// type variables to their resolved types.
#[derive(Debug)]
pub struct Unifier {
    /// The current substitution being built.
    pub substitution: Substitution,
    /// Type variables that stand for integer literals (plus any variables they
    /// were bound to during unification). Binding one of these to a concrete
    /// non-integer type is rejected eagerly in [`Unifier::bind`], so the error
    /// points at the constraint that introduced the conflict (e.g. the
    /// offending match arm) instead of surfacing later at an unrelated, wider
    /// span like the whole function body (RUE-133).
    int_literal_vars: AHashSet<TypeVarId>,
    float_literal_vars: AHashSet<TypeVarId>,
    /// Variables rooted at string literals, plus variables joined with them.
    string_literal_vars: AHashSet<TypeVarId>,
    /// Concrete string types that may contextualize a literal.
    string_literal_types: AHashSet<Type>,
    /// Literal (integer, float or string) variables whose class met
    /// `Type::ERROR`, the type of an erroneous sibling (an undefined name in
    /// another `if` arm). The literal is left free there (RUE-231), and a
    /// later slot that cannot hold the literal does not reject it either:
    /// the sibling's own error is the root cause,
    /// and an inference failure here would hide it (RUE-2581). Propagated
    /// along variable chains like the literal marker, so a class root carries
    /// it.
    error_joined_literal_vars: AHashSet<TypeVarId>,
    /// Joins of an integer-literal class with a float-literal class made by
    /// the constraint being solved, not yet attributed to its span.
    pending_literal_joins: Vec<(TypeVarId, VarSide)>,
    /// Every integer/float literal join with its representative, the side of
    /// the constraint the integer literal was on, and the constraint's span.
    /// A joined class is legal only if a float context later types it
    /// `f32`/`f64` (3.12:11), so the join is judged once solving is done;
    /// see [`Unifier::unresolved_literal_joins`].
    literal_joins: Vec<(TypeVarId, VarSide, Span)>,
    /// Whether a failed constraint binds its unbound variables to
    /// `Type::ERROR` so later constraints over them are not reported. A
    /// unifier without that recovery leaves them unbound; comparing its
    /// solution with the recovering one shows which types recovery decided.
    recover_failures: bool,
}

impl Default for Unifier {
    fn default() -> Self {
        Self::new()
    }
}

impl Unifier {
    /// Create a new unifier with an empty substitution.
    pub fn new() -> Self {
        Unifier {
            substitution: Substitution::new(),
            int_literal_vars: AHashSet::new(),
            float_literal_vars: AHashSet::new(),
            string_literal_vars: AHashSet::new(),
            string_literal_types: AHashSet::new(),
            error_joined_literal_vars: AHashSet::new(),
            pending_literal_joins: Vec::new(),
            literal_joins: Vec::new(),
            recover_failures: true,
        }
    }

    /// Create a new unifier with a pre-sized substitution.
    ///
    /// Use this when you know how many type variables will be created
    /// (e.g., from `TypeVarAllocator::count()`).
    pub fn with_capacity(type_var_count: u32) -> Self {
        Unifier {
            substitution: Substitution::with_capacity(type_var_count as usize),
            int_literal_vars: AHashSet::new(),
            float_literal_vars: AHashSet::new(),
            string_literal_vars: AHashSet::new(),
            string_literal_types: AHashSet::new(),
            error_joined_literal_vars: AHashSet::new(),
            pending_literal_joins: Vec::new(),
            literal_joins: Vec::new(),
            recover_failures: true,
        }
    }

    /// Leave the variables of a failed constraint unbound instead of binding
    /// them to `Type::ERROR`.
    pub(crate) fn without_failure_recovery(mut self) -> Self {
        self.recover_failures = false;
        self
    }

    /// Register the type variables that stand for integer literals.
    ///
    /// Call this before [`Unifier::solve_constraints`] so that binding one of
    /// these variables (or a variable it gets chained to) to a non-integer
    /// type is reported at the constraint that caused it. See the
    /// `int_literal_vars` field documentation.
    pub fn mark_int_literal_vars(&mut self, vars: &[TypeVarId]) {
        self.int_literal_vars.extend(vars.iter().copied());
    }

    pub fn mark_float_literal_vars(&mut self, vars: &[TypeVarId]) {
        self.float_literal_vars.extend(vars.iter().copied());
    }

    /// Register string-literal variables and the concrete string types they
    /// may acquire from context (`StrBuf`, `str`, and `Str(N)`).
    pub fn mark_string_literal_vars(&mut self, vars: &[TypeVarId], types: &[Type]) {
        self.string_literal_vars.extend(vars.iter().copied());
        self.string_literal_types.extend(types.iter().copied());
    }

    /// Unify two types.
    ///
    /// This is the core of Algorithm W. It updates the substitution
    /// to make the two types equal, or returns an error if they cannot
    /// be unified.
    ///
    /// Unification rules:
    /// 1. `Concrete(T) = Concrete(T)` → succeeds if types are equal
    /// 2. `Var(α) = τ` → binds α to τ (after occurs check)
    /// 3. `τ = Var(α)` → binds α to τ (symmetric)
    /// 4. `IntLiteral = Concrete(integer)` → succeeds (literal takes integer type)
    /// 5. `IntLiteral = IntLiteral` → succeeds (both stay as IntLiteral)
    /// 6. `IntLiteral = Concrete(non-integer)` → fails
    /// 7. `Array(T1, N) = Array(T2, N)` → succeeds if T1 unifies with T2
    /// 8. `Array(T1, N1) = Array(T2, N2)` where N1 ≠ N2 → fails
    pub fn unify(&mut self, lhs: &InferType, rhs: &InferType) -> UnifyResult {
        self.unify_with(lhs, rhs, &|left, right| left == right)
    }

    /// Unify two types using the semantic authority supplied for concrete
    /// type equality. The authority is queried only when unification actually
    /// compares two concrete types; it is never precomputed over the global
    /// type pool.
    pub(crate) fn unify_with(
        &mut self,
        lhs: &InferType,
        rhs: &InferType,
        concrete_types_equal: &dyn Fn(Type, Type) -> bool,
    ) -> UnifyResult {
        // Apply current substitution to get most specific types
        let lhs_resolved = self.substitution.apply(lhs);
        let rhs_resolved = self.substitution.apply(rhs);

        match (&lhs_resolved, &rhs_resolved) {
            // Same concrete types unify
            (InferType::Concrete(t1), InferType::Concrete(t2)) => {
                if concrete_types_equal(*t1, *t2) || t1.can_coerce_to(t2) || t2.can_coerce_to(t1) {
                    UnifyResult::Ok
                } else {
                    // Every directional constraint site passes (actual, expected):
                    // Ret is (value, return_type), Assign is (value, variable),
                    // Alloc is (init, annotation), calls are (arg, param). So the
                    // RHS is what the context expects and the LHS is what was
                    // found; diagnostics must preserve that direction
                    // (`fn main() -> i32 { true }` expects i32 and finds bool).
                    // (RUE-133)
                    UnifyResult::TypeMismatch {
                        expected: rhs_resolved,
                        found: lhs_resolved,
                    }
                }
            }

            // Variable on left: bind it to right (if occurs check passes).
            // The variable is the found side and the type the expected one.
            (InferType::Var(var), _) => self.bind(*var, &rhs_resolved, VarSide::Found),

            // Variable on right: bind it to left. The variable is the
            // expected side and the type the found one.
            (_, InferType::Var(var)) => self.bind(*var, &lhs_resolved, VarSide::Expected),

            // IntLiteral with concrete type
            (InferType::IntLiteral, InferType::Concrete(ty))
            | (InferType::Concrete(ty), InferType::IntLiteral) => {
                if ty.is_integer() {
                    // IntLiteral can become any integer type.
                    // If the original type was a variable bound to IntLiteral,
                    // rebind it to the concrete type.
                    self.rebind_int_literal_to_concrete(lhs, ty);
                    self.rebind_int_literal_to_concrete(rhs, ty);
                    UnifyResult::Ok
                } else if ty.is_error() {
                    // Error type propagates
                    UnifyResult::Ok
                } else {
                    let side = if lhs_resolved.is_int_literal() {
                        VarSide::Found
                    } else {
                        VarSide::Expected
                    };
                    Self::int_literal_mismatch(InferType::Concrete(*ty), side)
                }
            }

            // Two IntLiterals unify (both remain as IntLiteral)
            (InferType::IntLiteral, InferType::IntLiteral) => UnifyResult::Ok,

            // Two arrays: lengths must match, element types must unify
            (
                InferType::Array {
                    element: elem1,
                    length: len1,
                },
                InferType::Array {
                    element: elem2,
                    length: len2,
                },
            ) => {
                if len1 != len2 {
                    // Same (actual, expected) convention as TypeMismatch above.
                    UnifyResult::ArrayLengthMismatch {
                        expected: *len2,
                        found: *len1,
                    }
                } else {
                    // Recursively unify element types
                    self.unify_with(elem1, elem2, concrete_types_equal)
                }
            }

            // `!` and the recovery type inhabit every type, arrays included.
            // Concrete-against-concrete admits them through `can_coerce_to`,
            // but an array expectation is the structural shape, so the same
            // admission has to be stated for that pair or a diverging tail in
            // an array context reports "expected [T; N], found !" — which is
            // what an accessor body whose only exit is its `yield` produced
            // once the declared array result became structural (RUE-2255).
            (InferType::Concrete(ty), InferType::Array { .. })
            | (InferType::Array { .. }, InferType::Concrete(ty))
                if ty.is_never() || ty.is_error() =>
            {
                UnifyResult::Ok
            }

            // Array with non-array: type mismatch
            // Note: This also handles Array with IntLiteral since the IntLiteral
            // cases with Concrete and IntLiteral are already handled above.
            // Same (actual, expected) convention as TypeMismatch above: the RHS
            // is what the context expects, the LHS is what was found (RUE-133).
            (InferType::Array { .. }, _) | (_, InferType::Array { .. }) => {
                UnifyResult::TypeMismatch {
                    expected: self.render_for_error(&rhs_resolved),
                    found: self.render_for_error(&lhs_resolved),
                }
            }
        }
    }

    /// Prepare a type for inclusion in an error message: variables that stand
    /// for integer and float literals render as their established literal
    /// spellings rather than a bare `?N`. Recurses into array element types.
    /// Display only — the substitution is not modified.
    fn render_for_error(&self, ty: &InferType) -> InferType {
        match ty {
            InferType::Var(v) if self.int_literal_vars.contains(v) => InferType::IntLiteral,
            InferType::Var(v) if self.float_literal_vars.contains(v) => {
                InferType::Concrete(Type::COMPTIME_FLOAT)
            }
            InferType::Array { element, length } => InferType::Array {
                element: Box::new(self.render_for_error(element)),
                length: *length,
            },
            _ => ty.clone(),
        }
    }

    /// Rebind an integer-literal variable to a concrete contextual type.
    ///
    /// Contextual integer-to-float admission is the one place where a literal
    /// variable is intentionally allowed to acquire a non-integer type. The
    /// applied type must still be an unresolved variable (or a genuine
    /// `IntLiteral` binding); an already-concrete binding is left untouched so
    /// a later context reports the conflict instead of overwriting it. When a
    /// variable is chained to another variable, bind the applied
    /// representative so the whole equivalence class keeps one type.
    fn rebind_int_literal_to_concrete(&mut self, original: &InferType, concrete_ty: &Type) {
        if let InferType::Var(var) = original {
            let resolved = self.substitution.apply(original);
            let representative = match resolved {
                InferType::Var(rep)
                    if self.int_literal_vars.contains(var)
                        || self.int_literal_vars.contains(&rep) =>
                {
                    rep
                }
                InferType::Var(_) => return,
                // A direct variable-to-IntLiteral mapping has no separate
                // representative to preserve; retain the old variable slot.
                InferType::IntLiteral
                    if self.int_literal_vars.contains(var)
                        || self
                            .substitution
                            .get(*var)
                            .is_some_and(|bound| bound.is_int_literal()) =>
                {
                    *var
                }
                // In particular, never overwrite an established concrete
                // binding merely because its variable is marked as a literal.
                InferType::Concrete(_) | InferType::Array { .. } | InferType::IntLiteral => return,
            };
            self.substitution
                .insert(representative, InferType::Concrete(*concrete_ty));
        }
    }

    /// The mismatch for an integer literal that meets a type it cannot take.
    ///
    /// When the literal is the found side (`let b: bool = 5;`), the other
    /// type is what the context expects: "expected bool, found {integer}".
    /// When the literal sets the expectation (the first arm of
    /// `if c { 5 } else { false }`), the other type is what was found:
    /// "expected integer type, found bool".
    fn int_literal_mismatch(other: InferType, literal_side: VarSide) -> UnifyResult {
        match literal_side {
            VarSide::Found => UnifyResult::TypeMismatch {
                expected: other,
                found: InferType::IntLiteral,
            },
            VarSide::Expected => UnifyResult::IntLiteralNonInteger { found: other },
        }
    }

    /// The mismatch for a float literal (type `comptime_float`) that
    /// meets a type it cannot take, in the same direction as
    /// [`Unifier::int_literal_mismatch`].
    fn float_literal_mismatch(other: InferType, literal_side: VarSide) -> UnifyResult {
        let literal = InferType::Concrete(Type::COMPTIME_FLOAT);
        match literal_side {
            VarSide::Found => UnifyResult::TypeMismatch {
                expected: other,
                found: literal,
            },
            VarSide::Expected => UnifyResult::TypeMismatch {
                expected: literal,
                found: other,
            },
        }
    }

    /// The mismatch for a string literal that meets a type it cannot take,
    /// in the same direction as [`Unifier::int_literal_mismatch`]: found
    /// (`let b: bool = "x";`) reads "expected bool, found str", the literal's
    /// own type (3.7:44); setting the expectation (the first arm of
    /// `if c { "x" } else { false }`) reads "expected string type, found
    /// bool".
    fn string_literal_mismatch(other: InferType, literal_side: VarSide) -> UnifyResult {
        match literal_side {
            VarSide::Found => UnifyResult::StringLiteralMismatch { expected: other },
            VarSide::Expected => UnifyResult::StringLiteralNonString { found: other },
        }
    }

    /// Record that binding `var` to `other` joins an integer-literal class
    /// with a float-literal class. `side` is the constraint side `var` came
    /// from; `other` is on the opposite one. Only a join of two classes not
    /// already joined is recorded, so the first constraint that brought the
    /// literals together is the one a diagnostic names.
    fn note_literal_join(&mut self, var: TypeVarId, other: TypeVarId, side: VarSide) {
        let var_int = self.int_literal_vars.contains(&var);
        let var_float = self.float_literal_vars.contains(&var);
        let other_int = self.int_literal_vars.contains(&other);
        let other_float = self.float_literal_vars.contains(&other);
        let int_side = match (var_int, var_float, other_int, other_float) {
            (true, false, false, true) => side,
            (false, true, true, false) => match side {
                VarSide::Found => VarSide::Expected,
                VarSide::Expected => VarSide::Found,
            },
            _ => return,
        };
        self.pending_literal_joins.push((other, int_side));
    }

    /// Attribute the literal joins the last solved constraint made to its
    /// span.
    fn attribute_literal_joins(&mut self, span: Span) {
        let pending = std::mem::take(&mut self.pending_literal_joins);
        self.literal_joins
            .extend(pending.into_iter().map(|(rep, side)| (rep, side, span)));
    }

    /// The joins of an integer literal with a float literal that no float
    /// context resolved, keyed by the representative of the joined class;
    /// the first join of a class is the one kept.
    ///
    /// An integer literal takes a float type only from a contextual `f32` or
    /// `f64` expectation (3.12:11); joined with a float literal and left
    /// unresolved, the class defaults to `i32` and the float literal cannot
    /// take it. The join is the error, named at the constraint that made it
    /// and in that constraint's direction: "expected integer type, found
    /// comptime_float" when the integer literal set the expectation,
    /// "expected comptime_float, found {integer}" when the float literal did.
    ///
    /// Inference does not report it itself. Whether the join is legal
    /// depends on a context that may be broken (an unknown callee, a wrong
    /// arity, an unknown field), whose own diagnostic semantic analysis
    /// owns; so the join is handed to the float literal's materialization,
    /// which semantic analysis reaches only past those errors. Call this
    /// before literal defaulting, which resolves every class.
    pub(crate) fn unresolved_literal_joins(&self) -> AHashMap<TypeVarId, UnificationError> {
        let mut joins = AHashMap::new();
        for (rep, int_side, span) in &self.literal_joins {
            if let InferType::Var(class) = self.substitution.apply(&InferType::Var(*rep)) {
                joins.entry(class).or_insert_with(|| {
                    UnificationError::new(
                        Self::int_literal_mismatch(
                            InferType::Concrete(Type::COMPTIME_FLOAT),
                            *int_side,
                        ),
                        *span,
                    )
                });
            }
        }
        joins
    }

    /// Reject a literal class at a slot that cannot hold it, with `mismatch`
    /// the diagnostic to report. A class that met an erroneous sibling is
    /// left free instead: the sibling's own error is the root cause, and
    /// naming the literal (or the `<error>` type it would otherwise bind to)
    /// would hide it (RUE-2581, RUE-2669). The integer, float and string
    /// literal arms of [`Unifier::bind`] reject through here.
    fn reject_literal(&self, var: TypeVarId, mismatch: UnifyResult) -> UnifyResult {
        if self.error_joined_literal_vars.contains(&var) {
            return UnifyResult::Ok;
        }
        mismatch
    }

    /// Bind a type variable to a type.
    ///
    /// Performs the occurs check to prevent infinite types. `side` says which
    /// side of the `(found, expected)` constraint the variable came from, so
    /// a literal variable that cannot take `ty` reports the mismatch in the
    /// constraint's direction rather than always naming the literal as
    /// expected.
    fn bind(&mut self, var: TypeVarId, ty: &InferType, side: VarSide) -> UnifyResult {
        // If binding to itself, it's a no-op
        if let InferType::Var(id) = ty {
            if *id == var {
                return UnifyResult::Ok;
            }
        }

        // Occurs check: prevent infinite types
        if self.substitution.occurs_in(var, ty) {
            return UnifyResult::OccursCheck {
                var,
                ty: ty.clone(),
            };
        }

        if let InferType::Var(other) = ty {
            self.note_literal_join(var, *other, side);
        }

        // Integer-literal tracking: an integer literal can only become an
        // integer type. Rejecting the bind here (instead of letting the
        // literal's variable silently absorb a non-integer type) reports the
        // error at the constraint that introduced the conflict, with its
        // narrow span (RUE-133).
        if self.int_literal_vars.contains(&var) {
            match ty {
                // Chaining to another variable: that variable now also stands
                // for an integer literal, so propagate the marker.
                InferType::Var(other) => {
                    self.int_literal_vars.insert(*other);
                    if self.error_joined_literal_vars.contains(&var) {
                        self.error_joined_literal_vars.insert(*other);
                    }
                }
                InferType::Concrete(t) => {
                    if t.is_error() {
                        // Don't let an `<error>` type poison an integer
                        // literal. This binding arises when a live literal
                        // branch shares an if/match result variable with an
                        // erroneous (or comptime-untaken) sibling branch: the
                        // sibling's `<error>` would otherwise drag the literal
                        // to `<error>`, producing a bogus "literal out of range
                        // for '<error>'" (E0800) and swallowing the real error.
                        // Leave the literal free so it defaults to i32; the
                        // real error is reported at its own site, and a
                        // comptime-pruned untaken branch is never analyzed at
                        // all (RUE-231). Remember the join, so a non-integer
                        // slot does not report the literal in place of that
                        // real error either (RUE-2581).
                        self.error_joined_literal_vars.insert(var);
                        return UnifyResult::Ok;
                    }
                    if !t.is_integer() && !t.is_never() {
                        return self
                            .reject_literal(var, Self::int_literal_mismatch(ty.clone(), side));
                    }
                }
                // An integer literal is never an array. Binding the literal's
                // variable to one would type the literal itself as the array
                // and surface later as a bogus out-of-range literal (E0800).
                InferType::Array { .. } => {
                    return self.reject_literal(
                        var,
                        Self::int_literal_mismatch(self.render_for_error(ty), side),
                    );
                }
                // IntLiteral keeps the variable a literal.
                InferType::IntLiteral => {}
            }
        }

        if self.float_literal_vars.contains(&var) {
            match ty {
                InferType::Var(other) => {
                    self.float_literal_vars.insert(*other);
                    if self.error_joined_literal_vars.contains(&var) {
                        self.error_joined_literal_vars.insert(*other);
                    }
                }
                InferType::Concrete(t) if t.is_error() => {
                    // As for an integer literal: leave the class free and
                    // remember the join, so a slot that cannot hold a float
                    // does not report the literal (or `<error>`) in place of
                    // the sibling's real error (RUE-2669).
                    self.error_joined_literal_vars.insert(var);
                    return UnifyResult::Ok;
                }
                InferType::Concrete(t)
                    if t.is_float() || *t == Type::COMPTIME_FLOAT || t.is_never() => {}
                InferType::Concrete(_) | InferType::IntLiteral | InferType::Array { .. } => {
                    return self.reject_literal(
                        var,
                        Self::float_literal_mismatch(self.render_for_error(ty), side),
                    );
                }
            }
        } else if let InferType::Var(other) = ty
            && self.float_literal_vars.contains(other)
        {
            self.float_literal_vars.insert(var);
        }

        if self.string_literal_vars.contains(&var) {
            match ty {
                InferType::Var(other) => {
                    if self.int_literal_vars.contains(other) {
                        return Self::string_literal_mismatch(InferType::IntLiteral, side);
                    }
                    self.string_literal_vars.insert(*other);
                    if self.error_joined_literal_vars.contains(&var) {
                        self.error_joined_literal_vars.insert(*other);
                    }
                }
                InferType::Concrete(t) => {
                    if t.is_error() {
                        self.error_joined_literal_vars.insert(var);
                        return UnifyResult::Ok;
                    }
                    // `!` is not exempt: a string literal is a completing
                    // value, and only a diverging expression is accepted at
                    // `!` (3.4:3). Peer sites drop a concretely diverging
                    // operand, and if/match joins an arm that does not
                    // continue, before constraining, so `!` reaches here
                    // from a declaration — `let s: ! = "x"`, an argument at
                    // a `!` parameter — which rejects the literal as it does
                    // an integer one, but as a mismatch: a string literal
                    // has no value range to check (RUE-2559). It also
                    // reaches here from an if/match join with a continuing
                    // `!`-typed place arm (`let v = return 5`, a `!`
                    // parameter or field): that arm binds the join's result
                    // to `!`, so `if c { v } else { "x" }` is rejected — as
                    // the same join already rejects every other concrete
                    // type (`true`, `1`). Whether such an arm should coerce
                    // (3.4:4) is open (RUE-2561).
                    if !self.string_literal_types.contains(t) {
                        return self.reject_literal(
                            var,
                            Self::string_literal_mismatch(InferType::Concrete(*t), side),
                        );
                    }
                }
                InferType::IntLiteral => {
                    return self.reject_literal(
                        var,
                        Self::string_literal_mismatch(InferType::IntLiteral, side),
                    );
                }
                InferType::Array { .. } => {
                    return self.reject_literal(
                        var,
                        Self::string_literal_mismatch(self.render_for_error(ty), side),
                    );
                }
            }
        } else if let InferType::Var(other) = ty
            && self.string_literal_vars.contains(other)
        {
            if self.int_literal_vars.contains(&var) {
                // `var` is the integer literal and the string literal is on
                // the opposite side of the constraint.
                let string_side = match side {
                    VarSide::Found => VarSide::Expected,
                    VarSide::Expected => VarSide::Found,
                };
                return Self::string_literal_mismatch(InferType::IntLiteral, string_side);
            }
            self.string_literal_vars.insert(var);
        }

        self.substitution.insert(var, ty.clone());
        UnifyResult::Ok
    }

    /// Check that a type is signed.
    ///
    /// Returns an error if the type is a concrete unsigned integer.
    /// For type variables and IntLiterals, this check is deferred
    /// (the constraint would need to be stored and checked later).
    pub fn check_signed(&self, ty: &InferType) -> UnifyResult {
        let ty = self.substitution.apply(ty);
        match &ty {
            InferType::Concrete(concrete) => {
                if concrete.is_signed()
                    || concrete.is_float()
                    || concrete.is_error()
                    || concrete.is_never()
                {
                    UnifyResult::Ok
                } else if concrete.is_unsigned() {
                    UnifyResult::NotSigned { ty: *concrete }
                } else {
                    // Non-integer type - this will be caught elsewhere
                    UnifyResult::Ok
                }
            }
            // For variables and IntLiteral, assume OK for now
            // (IntLiteral defaults to i32 which is signed)
            InferType::Var(_) | InferType::IntLiteral => UnifyResult::Ok,
            // Arrays are not signed - error will be caught elsewhere
            InferType::Array { .. } => UnifyResult::Ok,
        }
    }

    /// Check that a type is an integer (signed or unsigned).
    ///
    /// Returns an error if the type is a concrete non-integer type.
    /// For type variables and IntLiterals, the check passes.
    pub fn check_integer(&self, ty: &InferType) -> UnifyResult {
        let ty = self.substitution.apply(ty);
        match &ty {
            InferType::Concrete(concrete) => {
                if concrete.is_integer() || concrete.is_error() || concrete.is_never() {
                    UnifyResult::Ok
                } else {
                    UnifyResult::NotInteger { ty: ty.clone() }
                }
            }
            // Type variables and IntLiteral are OK - they will be resolved to integers
            InferType::Var(_) | InferType::IntLiteral => UnifyResult::Ok,
            // Arrays are not integers - return error
            InferType::Array { .. } => UnifyResult::NotInteger {
                ty: self.render_for_error(&ty),
            },
        }
    }

    /// Check a value flowing into a `str` slot
    /// ([`Constraint::ViewSlot`]): only an integer literal is rejected, named
    /// `{integer}` with the slot as the expectation. A class that also holds
    /// a float or string literal is left alone, since its join has its own
    /// diagnostic, and so is one that met an erroneous sibling, whose own
    /// error is the root cause. The literal markers propagate to a class's
    /// root on every variable binding ([`Unifier::bind`]), so the root's
    /// markers decide the class in constant time.
    pub fn check_view_slot(&self, value: &InferType, slot: &InferType) -> UnifyResult {
        match self.substitution.apply(value) {
            InferType::IntLiteral => {}
            InferType::Var(root)
                if self.int_literal_vars.contains(&root)
                    && !self.float_literal_vars.contains(&root)
                    && !self.string_literal_vars.contains(&root)
                    && !self.error_joined_literal_vars.contains(&root) => {}
            _ => return UnifyResult::Ok,
        }
        Self::int_literal_mismatch(slot.clone(), VarSide::Found)
    }

    pub fn check_numeric(&self, ty: &InferType) -> UnifyResult {
        let ty = self.substitution.apply(ty);
        match &ty {
            InferType::Concrete(t)
                if t.is_integer() || t.is_float() || t.is_error() || t.is_never() =>
            {
                UnifyResult::Ok
            }
            InferType::Concrete(_) => UnifyResult::NotInteger { ty: ty.clone() },
            InferType::Var(_) | InferType::IntLiteral => UnifyResult::Ok,
            InferType::Array { .. } => UnifyResult::NotInteger {
                ty: self.render_for_error(&ty),
            },
        }
    }

    /// Check that a type is an unsigned integer.
    ///
    /// Returns an error if the type is a concrete signed integer or non-integer type.
    /// For type variables, the check is deferred.
    /// For IntLiteral, we allow it and it will be bound to u64 (the default unsigned type).
    pub fn check_unsigned(&self, ty: &InferType) -> UnifyResult {
        let ty = self.substitution.apply(ty);
        match &ty {
            InferType::Concrete(concrete) => {
                if concrete.is_unsigned() || concrete.is_error() || concrete.is_never() {
                    UnifyResult::Ok
                } else if concrete.is_signed() {
                    UnifyResult::NotUnsigned { ty: ty.clone() }
                } else {
                    // Non-integer type - report as not unsigned
                    UnifyResult::NotUnsigned { ty: ty.clone() }
                }
            }
            // Type variables - defer check (will be validated in sema)
            InferType::Var(_) => UnifyResult::Ok,
            // IntLiteral can be used as unsigned - it will be inferred to u64
            InferType::IntLiteral => UnifyResult::Ok,
            // Arrays are not unsigned integers
            InferType::Array { .. } => UnifyResult::NotUnsigned {
                ty: self.render_for_error(&ty),
            },
        }
    }

    /// Apply contextual equality's narrow implicit literal rule. Keeping this
    /// in one path is essential for deferred field assignments: a field's
    /// declared type is learned only after its base resolves, but it must
    /// admit exactly the same literal contexts as an eagerly known field.
    fn unify_contextual(
        &mut self,
        lhs: &InferType,
        rhs: &InferType,
        concrete_types_equal: &dyn Fn(Type, Type) -> bool,
    ) -> UnifyResult {
        let lhs_applied = self.substitution.apply(lhs);
        let rhs_applied = self.substitution.apply(rhs);
        let integer_literal = match lhs_applied {
            InferType::IntLiteral => true,
            InferType::Var(rep) => {
                self.int_literal_vars.contains(&rep)
                    || matches!(lhs, InferType::Var(var) if self.int_literal_vars.contains(var))
            }
            InferType::Concrete(_) | InferType::Array { .. } => false,
        };
        let expected_float = matches!(rhs_applied, InferType::Concrete(Type::F32 | Type::F64));
        if integer_literal && expected_float {
            let InferType::Concrete(expected) = rhs_applied else {
                unreachable!()
            };
            self.rebind_int_literal_to_concrete(lhs, &expected);
            return UnifyResult::Ok;
        }
        // An array's elements are each a value-context use of the one element
        // type (7.1:2), so an array expected at `[f32; N]` expects `f32` of
        // every element: the rule descends through array structure, and
        // `[1, 2]` at `[f32; 2]` types its literals `f32` exactly as
        // `let x: f32 = 1;` does (3.12:11). Lengths are checked first, with
        // the same (actual, expected) direction as `unify_with`.
        if let (
            InferType::Array {
                element: found_element,
                length: found_length,
            },
            InferType::Array {
                element: expected_element,
                length: expected_length,
            },
        ) = (&lhs_applied, &rhs_applied)
        {
            if found_length != expected_length {
                return UnifyResult::ArrayLengthMismatch {
                    expected: *expected_length,
                    found: *found_length,
                };
            }
            return self.unify_contextual(found_element, expected_element, concrete_types_equal);
        }
        self.unify_with(lhs, rhs, concrete_types_equal)
    }

    /// Unify two peer types (see [`Constraint::PeerEqual`]).
    ///
    /// `bind` lets an integer or string literal take `!`, so that an
    /// integer literal where a parameter or annotation declares `!` is
    /// range-checked there (E0800, RUE-2375). A peer is not such a
    /// declaration: the never coercion (3.4:3) re-types a diverging
    /// *expression*, and a peer whose type merely contains `!` as an array
    /// element is a completing value that no rule accepts at another array
    /// type (7.1:2a). So when the two sides are arrays whose elements pair an
    /// integer or string literal with `!`, at any nesting depth, the join is
    /// a mismatch of the two array types, in the constraint's (found,
    /// expected) direction (RUE-2559). A top-level `!` never reaches here:
    /// the peer sites drop it before constraining.
    fn unify_peer(
        &mut self,
        lhs: &InferType,
        rhs: &InferType,
        concrete_types_equal: &dyn Fn(Type, Type) -> bool,
    ) -> UnifyResult {
        let lhs_applied = self.substitution.apply(lhs);
        let rhs_applied = self.substitution.apply(rhs);
        if self.array_pairs_literal_with_never(&lhs_applied, &rhs_applied) {
            let expected = self.render_for_error(&rhs_applied);
            let found = self.render_for_error(&lhs_applied);
            let mut string_literals = Vec::new();
            self.collect_string_literal_vars(&expected, &mut string_literals);
            self.collect_string_literal_vars(&found, &mut string_literals);
            return UnifyResult::PeerArrayMismatch {
                expected,
                found,
                string_literals,
            };
        }
        self.unify_with(lhs, rhs, concrete_types_equal)
    }

    /// The string-literal variables in `ty`, which a peer mismatch names
    /// `{string}`: no context has typed the literal yet, and an annotation
    /// that will (`Str(2)`, `StrBuf`) must not read as `str`.
    fn collect_string_literal_vars(&self, ty: &InferType, out: &mut Vec<TypeVarId>) {
        match ty {
            InferType::Var(v) if self.string_literal_vars.contains(v) => out.push(*v),
            InferType::Array { element, .. } => self.collect_string_literal_vars(element, out),
            _ => {}
        }
    }

    /// Whether `lhs` and `rhs` are arrays of one length whose elements, at
    /// some depth, pair an integer or string literal with `!`. Both are already
    /// resolved through the substitution.
    fn array_pairs_literal_with_never(&self, lhs: &InferType, rhs: &InferType) -> bool {
        let (
            InferType::Array {
                element: lhs_element,
                length: lhs_length,
            },
            InferType::Array {
                element: rhs_element,
                length: rhs_length,
            },
        ) = (lhs, rhs)
        else {
            return false;
        };
        if lhs_length != rhs_length {
            return false;
        }
        let is_never = |ty: &InferType| matches!(ty, InferType::Concrete(t) if t.is_never());
        let is_literal = |ty: &InferType| match ty {
            InferType::IntLiteral => true,
            InferType::Var(var) => {
                self.int_literal_vars.contains(var) || self.string_literal_vars.contains(var)
            }
            InferType::Concrete(_) | InferType::Array { .. } => false,
        };
        (is_never(lhs_element) && is_literal(rhs_element))
            || (is_literal(lhs_element) && is_never(rhs_element))
            || self.array_pairs_literal_with_never(lhs_element, rhs_element)
    }

    fn register_string_context_types(
        &mut self,
        ty: &InferType,
        is_string_context_type: &dyn Fn(&InferType) -> bool,
    ) {
        match ty {
            InferType::Concrete(concrete) if is_string_context_type(ty) => {
                self.string_literal_types.insert(*concrete);
            }
            InferType::Array { element, .. } => {
                self.register_string_context_types(element, is_string_context_type)
            }
            _ => {}
        }
    }

    /// Solve a list of constraints, collecting any errors.
    ///
    /// This is the main entry point for Algorithm W. It solves equality and
    /// projection relationships before validating predicates, updating the
    /// substitution and collecting errors for reporting.
    ///
    /// On error, the unifier continues processing remaining constraints to catch
    /// as many errors as possible in one pass. Type variables involved in errors
    /// are bound to `Type::ERROR` for recovery.
    ///
    /// Returns a list of errors (empty if all constraints were satisfied).
    pub fn solve_constraints(&mut self, constraints: &[Constraint]) -> Vec<UnificationError> {
        self.solve_constraints_with(constraints, &|left, right| left == right)
    }

    /// Solve constraints with demand-driven semantic concrete-type equality.
    pub(crate) fn solve_constraints_with(
        &mut self,
        constraints: &[Constraint],
        concrete_types_equal: &dyn Fn(Type, Type) -> bool,
    ) -> Vec<UnificationError> {
        self.solve_constraints_with_projections(
            constraints,
            concrete_types_equal,
            &|_, _| None,
            &|_| None,
            &|_| false,
        )
    }

    /// Solve constraints with deferred field obligations and demand-driven
    /// semantic field lookup. Field projections whose base was unresolved
    /// during generation are revisited after ordinary equalities have joined
    /// their bases, then again until nested projections reach a fixed point.
    pub(crate) fn solve_constraints_with_projections(
        &mut self,
        constraints: &[Constraint],
        concrete_types_equal: &dyn Fn(Type, Type) -> bool,
        field_type: &dyn Fn(&InferType, Spur) -> Option<InferType>,
        index_element_type: &dyn Fn(&InferType) -> Option<InferType>,
        is_string_context_type: &dyn Fn(&InferType) -> bool,
    ) -> Vec<UnificationError> {
        let mut errors = Vec::new();
        let mut projections = Vec::new();
        let mut predicates = Vec::new();

        for constraint in constraints {
            match constraint {
                Constraint::FieldGet { .. }
                | Constraint::FieldSet { .. }
                | Constraint::IndexGet { .. }
                | Constraint::IndexSet { .. } => {
                    projections.push(constraint);
                    continue;
                }
                Constraint::Equal(lhs, rhs, span) => {
                    let result = self.unify_with(lhs, rhs, concrete_types_equal);
                    self.attribute_literal_joins(*span);
                    if !result.is_ok() {
                        // On error, try to bind any unbound type variables to Error
                        // for recovery
                        self.recover_from_error(lhs, rhs);
                        errors.push(UnificationError::new(result, *span));
                    }
                    continue;
                }
                Constraint::PeerEqual(lhs, rhs, span) => {
                    let result = self.unify_peer(lhs, rhs, concrete_types_equal);
                    self.attribute_literal_joins(*span);
                    if !result.is_ok() {
                        // On error, try to bind any unbound type variables to Error
                        // for recovery
                        self.recover_from_error(lhs, rhs);
                        errors.push(UnificationError::new(result, *span));
                    }
                    continue;
                }
                // Contextual admission is the integer-literal rule of spec
                // 3.12:11 and nothing else. A *concrete* `comptime_float` is
                // deliberately not admitted here: it carries no width, so
                // accepting it against `f32`/`f64` would leave the reference
                // typed `comptime_float` with no variable left to rebind, and
                // its materialization — the zero placeholder a genuine
                // comptime position uses — would reach codegen as the value
                // (RUE-1076). A width-less float in a float context is a type
                // error instead, which is why no source construct may name
                // `comptime_float` (spec 3.12:3).
                Constraint::ContextualEqual(lhs, rhs, span) => {
                    let result = self.unify_contextual(lhs, rhs, concrete_types_equal);
                    self.attribute_literal_joins(*span);
                    if !result.is_ok() {
                        self.recover_from_error(lhs, rhs);
                        errors.push(UnificationError::new(result, *span));
                    }
                    continue;
                }
                // An integer, numeric or unsigned check on a type that is
                // already an array can never succeed, whatever later
                // constraints bind. Report it in constraint order, so an
                // array operand of `a * 2` is named before the operand
                // equality blames the literal (RUE-2566). Every other check
                // waits for the projections below.
                Constraint::IsInteger(ty, span)
                | Constraint::IsNumeric(ty, span)
                | Constraint::IsUnsigned(ty, span)
                    if matches!(self.substitution.apply(ty), InferType::Array { .. }) =>
                {
                    let result = match constraint {
                        Constraint::IsUnsigned(..) => self.check_unsigned(ty),
                        Constraint::IsNumeric(..) => self.check_numeric(ty),
                        _ => self.check_integer(ty),
                    };
                    errors.push(UnificationError::new(result, *span));
                    continue;
                }
                Constraint::IsSigned(..)
                | Constraint::IsInteger(..)
                | Constraint::IsNumeric(..)
                | Constraint::IsUnsigned(..)
                | Constraint::ViewSlot(..) => {
                    predicates.push(constraint);
                    continue;
                }
            }
        }

        // Resolve field obligations after all ordinary equalities have had a
        // chance to settle their bases. A nested projection may make the base
        // of another obligation concrete, so keep applying newly available
        // obligations until no progress is possible.
        let mut pending = projections;
        loop {
            let mut next = Vec::new();
            let mut progress = false;
            for constraint in pending {
                let projected_type = match constraint {
                    Constraint::FieldGet { base, field, .. }
                    | Constraint::FieldSet { base, field, .. } => {
                        field_type(&self.substitution.apply(base), *field)
                    }
                    Constraint::IndexGet { base, .. } | Constraint::IndexSet { base, .. } => {
                        index_element_type(&self.substitution.apply(base))
                    }
                    _ => unreachable!(),
                };
                let Some(projected_type) = projected_type else {
                    next.push(constraint);
                    continue;
                };
                // A demanded field may first expose a generated Str(N),
                // including one nested inside a structural array type.
                self.register_string_context_types(&projected_type, is_string_context_type);
                progress = true;
                let (actual, expected) = match constraint {
                    Constraint::FieldGet { result, .. } | Constraint::IndexGet { result, .. } => {
                        // The declared projection is the actual type; a use
                        // such as an annotation constrains the result type.
                        (&projected_type, result)
                    }
                    Constraint::FieldSet { value, .. } | Constraint::IndexSet { value, .. } => {
                        (value, &projected_type)
                    }
                    _ => unreachable!(),
                };
                // A store into a field or an element expects the declared
                // type, so it admits the same literals as any other value
                // context (3.12:11): `a[0] = 1` into an `[f32; N]` as
                // `p.x = 1` into an `f32` field.
                let result = if matches!(
                    constraint,
                    Constraint::FieldSet { .. } | Constraint::IndexSet { .. }
                ) {
                    self.unify_contextual(actual, expected, concrete_types_equal)
                } else {
                    self.unify_with(actual, expected, concrete_types_equal)
                };
                self.attribute_literal_joins(constraint.span());
                if !result.is_ok() {
                    self.recover_from_error(actual, expected);
                    errors.push(UnificationError::new(result, constraint.span()));
                }
            }
            if !progress || next.is_empty() {
                // Unavailable projections remain the semantic pass's concern:
                // it diagnoses unknown fields and invalid bases using source
                // names. Staged inference can also legitimately lack a base
                // until canonical comptime selection supplies it.
                break;
            }
            pending = next;
        }

        // Predicates are checked last so a field obligation can constrain a
        // numeric/sign/unsigned variable before these checks inspect it.
        for constraint in predicates {
            let (result, span) = match constraint {
                Constraint::IsSigned(ty, span) => (self.check_signed(ty), *span),
                Constraint::IsInteger(ty, span) => (self.check_integer(ty), *span),
                Constraint::IsNumeric(ty, span) => (self.check_numeric(ty), *span),
                Constraint::ViewSlot(value, slot, span) => {
                    (self.check_view_slot(value, slot), *span)
                }
                Constraint::IsUnsigned(ty, span) => {
                    let applied = self.substitution.apply(ty);
                    match applied {
                        InferType::IntLiteral => {
                            if let InferType::Var(var) = ty {
                                self.substitution
                                    .insert(*var, InferType::Concrete(Type::U64));
                            }
                        }
                        InferType::Var(var) => {
                            self.substitution
                                .insert(var, InferType::Concrete(Type::U64));
                        }
                        _ => {}
                    }
                    (self.check_unsigned(ty), *span)
                }
                _ => unreachable!(),
            };
            if !result.is_ok() {
                errors.push(UnificationError::new(result, span));
            }
        }

        errors
    }

    /// Recover from a unification error by binding unbound type variables to Error.
    ///
    /// This allows type checking to continue after an error, catching more
    /// errors in a single pass.
    fn recover_from_error(&mut self, lhs: &InferType, rhs: &InferType) {
        if !self.recover_failures {
            return;
        }
        // Apply substitution first to find any unbound variables
        let lhs_applied = self.substitution.apply(lhs);
        let rhs_applied = self.substitution.apply(rhs);

        // Bind any unbound type variables to Error for recovery
        if let InferType::Var(var) = lhs_applied {
            self.substitution
                .insert(var, InferType::Concrete(Type::ERROR));
        }
        if let InferType::Var(var) = rhs_applied {
            self.substitution
                .insert(var, InferType::Concrete(Type::ERROR));
        }
    }

    /// Default all IntLiteral types bound to type variables to i32.
    ///
    /// Called at the end of unification for a function to resolve
    /// any unconstrained integer literals. This processes all type variables
    /// in the substitution that are bound to IntLiteral.
    /// Default unconstrained integer literal type variables to i32.
    ///
    /// Takes the list of type variables that were allocated for integer literals
    /// during constraint generation. Any that remain unbound (not constrained to
    /// a specific integer type) are defaulted to i32.
    pub fn default_int_literal_vars(&mut self, int_literal_vars: &[TypeVarId]) {
        for &var in int_literal_vars {
            // Check if this variable is already bound to a concrete type
            let resolved = self.substitution.apply(&InferType::Var(var));
            if let InferType::Var(rep) = resolved {
                // Still unbound - default to i32. Bind the *representative*
                // (the end of the substitution chain), not the literal's own
                // variable: unification may have chained the literal to
                // another variable (e.g. a binop result var for `-(3 + 4)`),
                // and binding only the literal var would overwrite that chain
                // and leave the result var unresolved as `<error>` (RUE-149).
                self.substitution
                    .insert(rep, InferType::Concrete(Type::I32));
            }
            // If it resolved to Concrete, it was already constrained - no action needed
        }
    }

    /// Default unconstrained variables to a caller-selected concrete type.
    ///
    /// As with integer-literal defaulting, bind the representative at the end
    /// of a variable chain so joined literals and expressions resolve through
    /// one canonical default without overwriting existing contextual bindings.
    pub fn default_unconstrained_vars(&mut self, vars: &[TypeVarId], default: Type) {
        for &var in vars {
            let resolved = self.substitution.apply(&InferType::Var(var));
            if let InferType::Var(rep) = resolved {
                self.substitution.insert(rep, InferType::Concrete(default));
            }
        }
    }

    /// Resolve a type to its final form after applying all substitutions.
    ///
    /// Follows the substitution chain and defaults IntLiteral to i32.
    /// For arrays, recursively resolves the element type.
    /// Returns the fully-resolved `InferType`.
    pub fn resolve_infer_type(&self, ty: &InferType) -> InferType {
        let resolved = self.substitution.apply(ty);
        match resolved {
            InferType::Concrete(_) => resolved,
            InferType::Var(_) => resolved, // Unbound variable stays as-is
            InferType::IntLiteral => InferType::Concrete(Type::I32), // Default to i32
            InferType::Array { element, length } => {
                let resolved_element = self.resolve_infer_type(&element);
                InferType::Array {
                    element: Box::new(resolved_element),
                    length,
                }
            }
        }
    }

    /// Resolve a type to its final concrete type.
    ///
    /// Follows the substitution chain and defaults IntLiteral to i32.
    /// Returns `None` if the type resolves to an unbound type variable or an array
    /// (arrays need to be handled separately to create ArrayTypeIds).
    pub fn resolve(&self, ty: &InferType) -> Option<Type> {
        let resolved = self.resolve_infer_type(ty);
        match resolved {
            InferType::Concrete(t) => Some(t),
            InferType::Var(_) => None,                // Unbound variable
            InferType::IntLiteral => Some(Type::I32), // Default to i32 (shouldn't happen after resolve_infer_type)
            InferType::Array { .. } => None,          // Arrays need special handling
        }
    }

    /// Resolve a type to its final concrete type, with error recovery.
    ///
    /// Like `resolve`, but returns `Type::ERROR` instead of `None` for
    /// unbound type variables. This allows compilation to continue
    /// with error recovery.
    ///
    /// Note: For arrays, this returns `Type::ERROR`. Use `resolve_infer_type`
    /// and handle `InferType::Array` explicitly to create proper ArrayTypeIds.
    pub fn resolve_or_error(&self, ty: &InferType) -> Type {
        self.resolve(ty).unwrap_or(Type::ERROR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_unify_same_concrete() {
        let mut unifier = Unifier::new();
        let result = unifier.unify(
            &InferType::Concrete(Type::I32),
            &InferType::Concrete(Type::I32),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_different_concrete() {
        let mut unifier = Unifier::new();
        let result = unifier.unify(
            &InferType::Concrete(Type::I32),
            &InferType::Concrete(Type::I64),
        );
        assert!(!result.is_ok());
        assert!(matches!(result, UnifyResult::TypeMismatch { .. }));
    }

    #[test]
    fn test_unify_var_with_concrete() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);

        let result = unifier.unify(&InferType::Var(v0), &InferType::Concrete(Type::BOOL));
        assert!(result.is_ok());

        // Variable should now be bound to Bool
        assert_eq!(
            unifier.substitution.apply(&InferType::Var(v0)),
            InferType::Concrete(Type::BOOL)
        );
    }

    #[test]
    fn test_unify_int_literal_with_integer() {
        let mut unifier = Unifier::new();
        let result = unifier.unify(&InferType::IntLiteral, &InferType::Concrete(Type::I64));
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_int_literal_with_non_integer() {
        let mut unifier = Unifier::new();
        // The literal is the found side: the context expects bool.
        let result = unifier.unify(&InferType::IntLiteral, &InferType::Concrete(Type::BOOL));
        assert_eq!(
            result,
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::BOOL),
                found: InferType::IntLiteral,
            }
        );
        // The literal sets the expectation: an integer type was expected.
        let result = unifier.unify(&InferType::Concrete(Type::BOOL), &InferType::IntLiteral);
        assert_eq!(
            result,
            UnifyResult::IntLiteralNonInteger {
                found: InferType::Concrete(Type::BOOL)
            }
        );
    }

    #[test]
    fn view_slot_rejects_only_a_class_still_an_untyped_integer_literal() {
        // The slot type only renders as the expectation; `str` itself needs a
        // type pool, so any concrete type stands in for it.
        let slot = InferType::Concrete(Type::BOOL);
        let lit = TypeVarId::new(0);
        let result = TypeVarId::new(1);
        let other = TypeVarId::new(2);
        let rejected = UnifyResult::TypeMismatch {
            expected: slot.clone(),
            found: InferType::IntLiteral,
        };

        // A literal joined through an `if` result variable: the class root
        // carries the marker, so the result is still a literal.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[lit]);
        assert!(
            unifier
                .unify(&InferType::Var(lit), &InferType::Var(result))
                .is_ok()
        );
        assert_eq!(
            unifier.check_view_slot(&InferType::Var(result), &slot),
            rejected
        );
        assert_eq!(
            unifier.check_view_slot(&InferType::Var(lit), &slot),
            rejected
        );
        // A plain variable is not a literal.
        assert!(
            unifier
                .check_view_slot(&InferType::Var(other), &slot)
                .is_ok()
        );

        // A literal another use typed keeps that type: not rejected here.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[lit]);
        assert!(
            unifier
                .unify(&InferType::Var(lit), &InferType::Concrete(Type::I64))
                .is_ok()
        );
        assert!(unifier.check_view_slot(&InferType::Var(lit), &slot).is_ok());

        // A literal whose class met an erroneous sibling stays free and is
        // not rejected, before or after the join chains on (RUE-2581).
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[lit]);
        assert!(
            unifier
                .unify(&InferType::Var(lit), &InferType::Concrete(Type::ERROR))
                .is_ok()
        );
        assert!(unifier.check_view_slot(&InferType::Var(lit), &slot).is_ok());
        assert!(
            unifier
                .unify(&InferType::Var(lit), &InferType::Var(result))
                .is_ok()
        );
        assert!(
            unifier
                .check_view_slot(&InferType::Var(result), &slot)
                .is_ok()
        );
        // The same class at a non-integer contextual slot is not rejected
        // either: the sibling's own error is the one to report.
        assert!(unifier.unify(&InferType::Var(result), &slot).is_ok());

        // A class joined with a float literal has its own join diagnostic.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[lit]);
        unifier.mark_float_literal_vars(&[other]);
        let _ = unifier.unify(&InferType::Var(lit), &InferType::Var(other));
        assert!(unifier.check_view_slot(&InferType::Var(lit), &slot).is_ok());
    }

    #[test]
    fn literal_variable_mismatch_follows_the_constraint_direction() {
        // `let b: bool = 5;` constrains (literal, bool): expected bool.
        let mut unifier = Unifier::new();
        let lit = TypeVarId::new(0);
        unifier.mark_int_literal_vars(&[lit]);
        assert_eq!(
            unifier.unify(&InferType::Var(lit), &InferType::Concrete(Type::BOOL)),
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::BOOL),
                found: InferType::IntLiteral,
            }
        );
        // `if c { 5 } else { false }`: the literal arm sets the expectation.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[lit]);
        assert_eq!(
            unifier.unify(&InferType::Concrete(Type::BOOL), &InferType::Var(lit)),
            UnifyResult::IntLiteralNonInteger {
                found: InferType::Concrete(Type::BOOL)
            }
        );
        // An integer literal never takes an array type.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[lit]);
        let array = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 2,
        };
        assert_eq!(
            unifier.unify(&InferType::Var(lit), &array),
            UnifyResult::TypeMismatch {
                expected: array.clone(),
                found: InferType::IntLiteral,
            }
        );
        // `let y: i64 = 1.5;`: the float literal is found, i64 expected.
        let mut unifier = Unifier::new();
        unifier.mark_float_literal_vars(&[lit]);
        assert_eq!(
            unifier.unify(&InferType::Var(lit), &InferType::Concrete(Type::I64)),
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::I64),
                found: InferType::Concrete(Type::COMPTIME_FLOAT),
            }
        );
        let mut unifier = Unifier::new();
        unifier.mark_float_literal_vars(&[lit]);
        assert_eq!(
            unifier.unify(&InferType::Concrete(Type::I64), &InferType::Var(lit)),
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::COMPTIME_FLOAT),
                found: InferType::Concrete(Type::I64),
            }
        );
    }

    #[test]
    fn array_mismatch_error_snapshot_preserves_literal_classes() {
        let float = TypeVarId::new(0);
        let representative = TypeVarId::new(1);
        let mut unifier = Unifier::new();
        unifier.mark_float_literal_vars(&[float]);

        // Literal metadata follows a variable chain into the representative.
        assert_eq!(
            unifier.unify(&InferType::Var(float), &InferType::Var(representative)),
            UnifyResult::Ok
        );
        let float_array = InferType::Array {
            element: Box::new(unifier.substitution.apply(&InferType::Var(representative))),
            length: 1,
        };
        let mismatch = unifier.unify(&float_array, &InferType::Concrete(Type::BOOL));
        assert_eq!(
            mismatch,
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::BOOL),
                found: InferType::Array {
                    element: Box::new(InferType::Concrete(Type::COMPTIME_FLOAT)),
                    length: 1,
                },
            }
        );
        assert_eq!(
            unifier.substitution.apply(&InferType::Var(representative)),
            InferType::Var(representative),
            "an array mismatch must leave the float representative unresolved"
        );

        // Normal defaulting later resolves the actual representative to f64,
        // while the already-captured diagnostic keeps the literal spelling.
        unifier.default_unconstrained_vars(&[float], Type::F64);
        assert_eq!(
            unifier.substitution.apply(&InferType::Var(representative)),
            InferType::Concrete(Type::F64)
        );
        assert_eq!(
            mismatch,
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::BOOL),
                found: InferType::Array {
                    element: Box::new(InferType::Concrete(Type::COMPTIME_FLOAT)),
                    length: 1,
                },
            },
            "later defaulting must not rewrite the saved error snapshot"
        );
    }

    #[test]
    fn array_mismatch_keeps_integer_precedence_for_joined_literal_classes() {
        let int = TypeVarId::new(0);
        let float = TypeVarId::new(1);
        let span = Span::new(3, 4);
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[int]);
        unifier.mark_float_literal_vars(&[float]);
        assert!(
            unifier
                .solve_constraints(&[Constraint::equal(
                    InferType::Var(float),
                    InferType::Var(int),
                    span,
                )])
                .is_empty()
        );

        let joined_class = unifier.substitution.apply(&InferType::Var(float));
        let mismatch = unifier.unify(
            &InferType::Array {
                element: Box::new(joined_class),
                length: 1,
            },
            &InferType::Concrete(Type::BOOL),
        );
        assert_eq!(
            mismatch,
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::BOOL),
                found: InferType::Array {
                    element: Box::new(InferType::IntLiteral),
                    length: 1,
                },
            },
            "the integer marker takes precedence in a joined literal class"
        );
        assert_eq!(
            unifier.substitution.apply(&InferType::Var(int)),
            InferType::Var(int),
            "the mismatch snapshot must not resolve the joined class"
        );
        let joins = unifier.unresolved_literal_joins();
        assert_eq!(joins.len(), 1);
        assert_eq!(joins[&int].span, span);
        assert_eq!(
            joins[&int].kind,
            UnifyResult::IntLiteralNonInteger {
                found: InferType::Concrete(Type::COMPTIME_FLOAT),
            }
        );

        // The join is judged before defaulting as usual; once the actual
        // representative defaults, it no longer appears unresolved.
        unifier.default_int_literal_vars(&[int]);
        assert_eq!(unifier.resolve(&InferType::Var(float)), Some(Type::I32));
        assert!(unifier.unresolved_literal_joins().is_empty());
    }

    #[test]
    fn string_literal_mismatch_follows_the_constraint_direction() {
        let lit = TypeVarId::new(0);
        let int = TypeVarId::new(1);
        // `let b: bool = "x";` constrains (literal, bool): expected bool.
        let mut unifier = Unifier::new();
        unifier.mark_string_literal_vars(&[lit], &[]);
        assert_eq!(
            unifier.unify(&InferType::Var(lit), &InferType::Concrete(Type::BOOL)),
            UnifyResult::StringLiteralMismatch {
                expected: InferType::Concrete(Type::BOOL),
            }
        );
        // `if c { "x" } else { false }`: the literal arm sets the expectation.
        let mut unifier = Unifier::new();
        unifier.mark_string_literal_vars(&[lit], &[]);
        assert_eq!(
            unifier.unify(&InferType::Concrete(Type::BOOL), &InferType::Var(lit)),
            UnifyResult::StringLiteralNonString {
                found: InferType::Concrete(Type::BOOL)
            }
        );
        // `if c { 5 } else { "x" }`: the integer literal sets the
        // expectation and the string literal is found.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[int]);
        unifier.mark_string_literal_vars(&[lit], &[]);
        assert_eq!(
            unifier.unify(&InferType::Var(lit), &InferType::Var(int)),
            UnifyResult::StringLiteralMismatch {
                expected: InferType::IntLiteral,
            }
        );
        // `if c { "x" } else { 5 }`: the string literal sets the expectation.
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[int]);
        unifier.mark_string_literal_vars(&[lit], &[]);
        assert_eq!(
            unifier.unify(&InferType::Var(int), &InferType::Var(lit)),
            UnifyResult::StringLiteralNonString {
                found: InferType::IntLiteral,
            }
        );
    }

    #[test]
    fn integer_check_on_an_array_is_reported_in_constraint_order() {
        // `a * 2` with `a: [i32; 2]`: (a, r), numeric(r), (2, r). The array
        // is named at the lhs before the literal is refused the array type.
        let mut unifier = Unifier::new();
        let result = TypeVarId::new(0);
        let literal = TypeVarId::new(1);
        unifier.mark_int_literal_vars(&[literal]);
        let array = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 2,
        };
        let constraints = vec![
            Constraint::equal(array.clone(), InferType::Var(result), Span::new(0, 1)),
            Constraint::is_numeric(InferType::Var(result), Span::new(0, 1)),
            Constraint::equal(
                InferType::Var(literal),
                InferType::Var(result),
                Span::new(4, 5),
            ),
        ];
        let errors = unifier.solve_constraints(&constraints);
        assert_eq!(errors[0].kind, UnifyResult::NotInteger { ty: array });
        assert_eq!(errors[0].span, Span::new(0, 1));
    }

    #[test]
    fn array_operand_names_the_array_in_integer_checks() {
        let unifier = Unifier::new();
        let array = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 2,
        };
        assert_eq!(
            unifier.check_numeric(&array),
            UnifyResult::NotInteger { ty: array.clone() }
        );
        assert_eq!(
            unifier.check_integer(&array),
            UnifyResult::NotInteger { ty: array.clone() }
        );
    }

    #[test]
    fn test_unify_two_int_literals() {
        let mut unifier = Unifier::new();
        let result = unifier.unify(&InferType::IntLiteral, &InferType::IntLiteral);
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_never_coerces() {
        let mut unifier = Unifier::new();
        let result = unifier.unify(
            &InferType::Concrete(Type::NEVER),
            &InferType::Concrete(Type::I32),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_error_coerces() {
        let mut unifier = Unifier::new();
        let result = unifier.unify(
            &InferType::Concrete(Type::ERROR),
            &InferType::Concrete(Type::BOOL),
        );
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_two_vars() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);

        let result = unifier.unify(&InferType::Var(v0), &InferType::Var(v1));
        assert!(result.is_ok());

        // One should be bound to the other
        // (implementation detail: v0 gets bound to v1)
    }

    #[test]
    fn test_unify_chain_resolution() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);

        // v0 = v1
        let result = unifier.unify(&InferType::Var(v0), &InferType::Var(v1));
        assert!(result.is_ok());

        // v1 = i64
        let result = unifier.unify(&InferType::Var(v1), &InferType::Concrete(Type::I64));
        assert!(result.is_ok());

        // v0 should now resolve to i64
        assert_eq!(
            unifier.substitution.apply(&InferType::Var(v0)),
            InferType::Concrete(Type::I64)
        );
    }

    #[test]
    fn test_resolve_concrete() {
        let unifier = Unifier::new();
        let ty = InferType::Concrete(Type::BOOL);
        assert_eq!(unifier.resolve(&ty), Some(Type::BOOL));
    }

    #[test]
    fn test_resolve_int_literal_defaults_to_i32() {
        let unifier = Unifier::new();
        let ty = InferType::IntLiteral;
        assert_eq!(unifier.resolve(&ty), Some(Type::I32));
    }

    #[test]
    fn test_resolve_unbound_var_returns_none() {
        let unifier = Unifier::new();
        let ty = InferType::Var(TypeVarId::new(0));
        assert_eq!(unifier.resolve(&ty), None);
    }

    #[test]
    fn test_resolve_bound_var() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        unifier
            .substitution
            .insert(v0, InferType::Concrete(Type::U8));

        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::U8));
    }

    #[test]
    fn test_check_signed_with_signed_type() {
        let unifier = Unifier::new();
        assert!(
            unifier
                .check_signed(&InferType::Concrete(Type::I32))
                .is_ok()
        );
        assert!(
            unifier
                .check_signed(&InferType::Concrete(Type::I64))
                .is_ok()
        );
        assert!(
            unifier
                .check_signed(&InferType::Concrete(Type::F32))
                .is_ok()
        );
        assert!(
            unifier
                .check_signed(&InferType::Concrete(Type::F64))
                .is_ok()
        );
    }

    #[test]
    fn test_check_signed_with_unsigned_type() {
        let unifier = Unifier::new();
        let result = unifier.check_signed(&InferType::Concrete(Type::U32));
        assert!(!result.is_ok());
        assert!(matches!(result, UnifyResult::NotSigned { ty: Type::U32 }));
    }

    #[test]
    fn test_check_signed_with_int_literal() {
        let unifier = Unifier::new();
        // IntLiteral defaults to i32 which is signed, so this is OK
        assert!(unifier.check_signed(&InferType::IntLiteral).is_ok());
    }

    #[test]
    fn test_unify_var_with_itself() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);

        // Unifying a variable with itself should succeed (no-op)
        let result = unifier.unify(&InferType::Var(v0), &InferType::Var(v0));
        assert!(result.is_ok());
    }

    #[test]
    fn test_occurs_check_prevents_infinite_type() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);

        // Bind v1 to v0
        unifier.substitution.insert(v1, InferType::Var(v0));

        // Now try to bind v0 to v1 - this would create a cycle
        let result = unifier.bind(v0, &InferType::Var(v1), VarSide::Found);
        assert!(matches!(result, UnifyResult::OccursCheck { .. }));
    }

    #[test]
    fn test_check_integer_with_integer_types() {
        let unifier = Unifier::new();
        assert!(
            unifier
                .check_integer(&InferType::Concrete(Type::I32))
                .is_ok()
        );
        assert!(
            unifier
                .check_integer(&InferType::Concrete(Type::I64))
                .is_ok()
        );
        assert!(
            unifier
                .check_integer(&InferType::Concrete(Type::U8))
                .is_ok()
        );
        assert!(
            unifier
                .check_integer(&InferType::Concrete(Type::U64))
                .is_ok()
        );
    }

    #[test]
    fn test_check_integer_with_non_integer_type() {
        let unifier = Unifier::new();
        let result = unifier.check_integer(&InferType::Concrete(Type::BOOL));
        assert!(!result.is_ok());
        assert!(matches!(
            result,
            UnifyResult::NotInteger {
                ty: InferType::Concrete(Type::BOOL)
            }
        ));
    }

    #[test]
    fn test_check_integer_with_int_literal() {
        let unifier = Unifier::new();
        // IntLiteral is OK - it will become an integer type
        assert!(unifier.check_integer(&InferType::IntLiteral).is_ok());
    }

    #[test]
    fn test_check_integer_with_type_variable() {
        let unifier = Unifier::new();
        // Type variable is OK - it might become an integer type
        assert!(
            unifier
                .check_integer(&InferType::Var(TypeVarId::new(0)))
                .is_ok()
        );
    }

    #[test]
    fn test_check_integer_with_error_type() {
        let unifier = Unifier::new();
        // Error type is OK - for error recovery
        assert!(
            unifier
                .check_integer(&InferType::Concrete(Type::ERROR))
                .is_ok()
        );
    }

    #[test]
    fn test_solve_constraints_empty() {
        let mut unifier = Unifier::new();
        let errors = unifier.solve_constraints(&[]);
        assert!(errors.is_empty());
    }

    #[test]
    fn test_solve_constraints_simple_equal() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let constraints = vec![Constraint::equal(
            InferType::Var(v0),
            InferType::Concrete(Type::I64),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I64));
    }

    #[test]
    fn test_solve_constraints_multiple_equal() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);
        let constraints = vec![
            Constraint::equal(InferType::Var(v0), InferType::Var(v1), Span::new(0, 5)),
            Constraint::equal(
                InferType::Var(v1),
                InferType::Concrete(Type::BOOL),
                Span::new(6, 10),
            ),
        ];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
        // Both variables should resolve to Bool
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::BOOL));
        assert_eq!(unifier.resolve(&InferType::Var(v1)), Some(Type::BOOL));
    }

    #[test]
    fn test_solve_constraints_type_mismatch() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::equal(
            InferType::Concrete(Type::I32),
            InferType::Concrete(Type::BOOL),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert_eq!(errors.len(), 1);
        assert!(matches!(errors[0].kind, UnifyResult::TypeMismatch { .. }));
        assert_eq!(errors[0].span, Span::new(0, 5));
    }

    #[test]
    fn test_solve_constraints_int_literal_unifies() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let constraints = vec![
            Constraint::equal(InferType::Var(v0), InferType::IntLiteral, Span::new(0, 5)),
            Constraint::equal(
                InferType::Var(v0),
                InferType::Concrete(Type::I64),
                Span::new(6, 10),
            ),
        ];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
        // Should resolve to i64 (IntLiteral takes the concrete integer type)
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I64));
    }

    #[test]
    fn test_solve_constraints_is_signed() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::is_signed(
            InferType::Concrete(Type::I32),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
    }

    #[test]
    fn test_solve_constraints_is_signed_fails_for_unsigned() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::is_signed(
            InferType::Concrete(Type::U32),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert_eq!(errors.len(), 1);
        assert!(matches!(
            errors[0].kind,
            UnifyResult::NotSigned { ty: Type::U32 }
        ));
    }

    #[test]
    fn test_solve_constraints_is_integer() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::is_integer(
            InferType::Concrete(Type::U8),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
    }

    #[test]
    fn test_solve_constraints_is_integer_fails_for_bool() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::is_integer(
            InferType::Concrete(Type::BOOL),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert_eq!(errors.len(), 1);
        assert!(matches!(
            errors[0].kind,
            UnifyResult::NotInteger {
                ty: InferType::Concrete(Type::BOOL)
            }
        ));
    }

    #[test]
    fn test_solve_constraints_multiple_errors() {
        let mut unifier = Unifier::new();
        let constraints = vec![
            Constraint::equal(
                InferType::Concrete(Type::I32),
                InferType::Concrete(Type::BOOL),
                Span::new(0, 5),
            ),
            Constraint::is_signed(InferType::Concrete(Type::U64), Span::new(10, 15)),
        ];
        let errors = unifier.solve_constraints(&constraints);
        // Should catch both errors in one pass
        assert_eq!(errors.len(), 2);
    }

    #[test]
    fn test_solve_constraints_error_recovery() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let constraints = vec![
            // This will fail: can't unify type variable with mismatched concretes
            Constraint::equal(
                InferType::Var(v0),
                InferType::Concrete(Type::I32),
                Span::new(0, 5),
            ),
            Constraint::equal(
                InferType::Var(v0),
                InferType::Concrete(Type::BOOL),
                Span::new(6, 10),
            ),
        ];
        let errors = unifier.solve_constraints(&constraints);
        // Should report the second constraint as an error (first succeeds)
        assert_eq!(errors.len(), 1);
        // v0 should still be usable (bound to i32 from first constraint)
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I32));
    }

    #[test]
    fn test_default_int_literal_vars() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);
        let v2 = TypeVarId::new(2);

        // v0 and v1 are int literal vars (unbound)
        // v2 is bound to Bool
        unifier
            .substitution
            .insert(v2, InferType::Concrete(Type::BOOL));

        // Track v0 and v1 as int literal vars
        let int_literal_vars = vec![v0, v1];

        unifier.default_int_literal_vars(&int_literal_vars);

        // v0 and v1 should now be i32
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I32));
        assert_eq!(unifier.resolve(&InferType::Var(v1)), Some(Type::I32));
        // v2 should still be Bool
        assert_eq!(unifier.resolve(&InferType::Var(v2)), Some(Type::BOOL));
    }

    #[test]
    fn test_default_int_literal_vars_chained() {
        // A literal var chained to another var (e.g. the result var of a
        // binop, as in `-(3 + 4)`) must default the *representative*, so the
        // chained var resolves to i32 too instead of staying unbound and
        // decaying to `<error>` (RUE-149).
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v2 = TypeVarId::new(2);

        // v0 (the literal) was unified with v2 (the binop result var).
        unifier.substitution.insert(v0, InferType::Var(v2));

        unifier.default_int_literal_vars(&[v0]);

        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I32));
        assert_eq!(unifier.resolve(&InferType::Var(v2)), Some(Type::I32));
    }

    #[test]
    fn float_literal_defaults_and_context_are_width_exact() {
        let literal = TypeVarId::new(0);
        let mut unifier = Unifier::new();
        unifier.mark_float_literal_vars(&[literal]);
        unifier.default_unconstrained_vars(&[literal], Type::F64);
        assert_eq!(unifier.resolve(&InferType::Var(literal)), Some(Type::F64));

        let contextual = TypeVarId::new(1);
        let mut unifier = Unifier::new();
        unifier.mark_float_literal_vars(&[contextual]);
        assert!(
            unifier
                .solve_constraints(&[Constraint::equal(
                    InferType::Var(contextual),
                    InferType::Concrete(Type::F32),
                    Span::new(0, 1),
                )])
                .is_empty()
        );
        assert_eq!(
            unifier.resolve(&InferType::Var(contextual)),
            Some(Type::F32)
        );
    }

    /// An integer-literal class joined with a float-literal class is judged
    /// after solving: left unresolved it is named at the joining constraint,
    /// in its direction, for the float literal of that class; resolved by a
    /// float context it is accepted (RUE-2573).
    #[test]
    fn unresolved_integer_float_literal_join_is_reported_in_constraint_direction() {
        let int = TypeVarId::new(0);
        let float = TypeVarId::new(1);
        let join = |found: TypeVarId, expected: TypeVarId| {
            let mut unifier = Unifier::new();
            unifier.mark_int_literal_vars(&[int]);
            unifier.mark_float_literal_vars(&[float]);
            let errors = unifier.solve_constraints(&[Constraint::equal(
                InferType::Var(found),
                InferType::Var(expected),
                Span::new(3, 4),
            )]);
            assert!(errors.is_empty());
            let joins = unifier.unresolved_literal_joins();
            assert_eq!(joins.len(), 1);
            let InferType::Var(class) = unifier.substitution.apply(&InferType::Var(float)) else {
                panic!("the joined class is unresolved");
            };
            joins[&class].clone()
        };

        let float_found = join(float, int);
        assert_eq!(float_found.span, Span::new(3, 4));
        assert_eq!(
            float_found.kind,
            UnifyResult::IntLiteralNonInteger {
                found: InferType::Concrete(Type::COMPTIME_FLOAT),
            }
        );

        let int_found = join(int, float);
        assert_eq!(
            int_found.kind,
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::COMPTIME_FLOAT),
                found: InferType::IntLiteral,
            }
        );
    }

    #[test]
    fn integer_float_literal_join_resolved_by_a_float_context_is_accepted() {
        let int = TypeVarId::new(0);
        let float = TypeVarId::new(1);
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[int]);
        unifier.mark_float_literal_vars(&[float]);
        let errors = unifier.solve_constraints(&[
            Constraint::equal(InferType::Var(float), InferType::Var(int), Span::new(0, 1)),
            Constraint::contextual(
                InferType::Var(int),
                InferType::Concrete(Type::F64),
                Span::new(1, 2),
            ),
        ]);
        assert!(errors.is_empty());
        assert!(unifier.unresolved_literal_joins().is_empty());
        assert_eq!(unifier.resolve(&InferType::Var(float)), Some(Type::F64));
    }

    fn float_array(element: InferType, length: u64) -> InferType {
        InferType::Array {
            element: Box::new(element),
            length,
        }
    }

    /// An array literal's element variable stands for every element (7.1:2),
    /// so a contextual `[f32; 2]` types the whole literal class `f32`, through
    /// nesting, while a length mismatch is still reported (RUE-2389).
    #[test]
    fn contextual_integer_literal_admission_descends_through_arrays() {
        let first = TypeVarId::new(0);
        let second = TypeVarId::new(1);
        let mut unifier = Unifier::new();
        unifier.mark_int_literal_vars(&[first, second]);
        let errors = unifier.solve_constraints(&[
            Constraint::equal(
                InferType::Var(second),
                InferType::Var(first),
                Span::new(0, 1),
            ),
            Constraint::contextual(
                float_array(float_array(InferType::Var(first), 2), 3),
                float_array(float_array(InferType::Concrete(Type::F32), 2), 3),
                Span::new(1, 2),
            ),
        ]);
        assert!(errors.is_empty(), "{errors:?}");
        for var in [first, second] {
            assert_eq!(unifier.resolve(&InferType::Var(var)), Some(Type::F32));
        }

        let mut mismatched = Unifier::new();
        let errors = mismatched.solve_constraints(&[Constraint::contextual(
            float_array(InferType::IntLiteral, 2),
            float_array(InferType::Concrete(Type::F64), 3),
            Span::new(0, 1),
        )]);
        assert_eq!(
            errors.first().map(|error| &error.kind),
            Some(&UnifyResult::ArrayLengthMismatch {
                expected: 3,
                found: 2,
            })
        );

        // A typed integer element is not a literal and does not convert.
        let mut typed = Unifier::new();
        assert!(
            !typed
                .solve_constraints(&[Constraint::contextual(
                    float_array(InferType::Concrete(Type::I32), 2),
                    float_array(InferType::Concrete(Type::F32), 2),
                    Span::new(0, 1),
                )])
                .is_empty()
        );
    }

    #[test]
    fn only_integer_literals_cross_the_implicit_integer_float_boundary() {
        let mut literal_unifier = Unifier::new();
        assert!(
            literal_unifier
                .solve_constraints(&[Constraint::contextual(
                    InferType::IntLiteral,
                    InferType::Concrete(Type::F32),
                    Span::new(0, 1),
                )])
                .is_empty()
        );
        assert!(
            !Unifier::new()
                .solve_constraints(&[Constraint::equal(
                    InferType::IntLiteral,
                    InferType::Concrete(Type::F32),
                    Span::new(0, 1),
                )])
                .is_empty()
        );

        for (lhs, rhs) in [(Type::I32, Type::F32), (Type::F32, Type::F64)] {
            let mut runtime_unifier = Unifier::new();
            assert!(
                !runtime_unifier
                    .solve_constraints(&[Constraint::equal(
                        InferType::Concrete(lhs),
                        InferType::Concrete(rhs),
                        Span::new(0, 1),
                    )])
                    .is_empty()
            );
        }

        // Once a literal class has acquired a concrete type, a later
        // contextual use is a conflict and must not overwrite that binding.
        for (first, second, expected, error_expected, error_found) in [
            (
                Constraint::equal(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::I32),
                    Span::new(0, 1),
                ),
                Constraint::contextual(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::F64),
                    Span::new(1, 2),
                ),
                Type::I32,
                Type::F64,
                Type::I32,
            ),
            (
                Constraint::contextual(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::F64),
                    Span::new(0, 1),
                ),
                Constraint::equal(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::I32),
                    Span::new(1, 2),
                ),
                Type::F64,
                Type::I32,
                Type::F64,
            ),
            (
                Constraint::contextual(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::F32),
                    Span::new(0, 1),
                ),
                Constraint::contextual(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::F64),
                    Span::new(1, 2),
                ),
                Type::F32,
                Type::F64,
                Type::F32,
            ),
            (
                Constraint::contextual(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::F64),
                    Span::new(0, 1),
                ),
                Constraint::contextual(
                    InferType::Var(TypeVarId::new(0)),
                    InferType::Concrete(Type::F32),
                    Span::new(1, 2),
                ),
                Type::F64,
                Type::F32,
                Type::F64,
            ),
        ] {
            let literal = TypeVarId::new(0);
            let alias = TypeVarId::new(1);
            let mut unifier = Unifier::new();
            unifier.mark_int_literal_vars(&[literal]);
            let errors = unifier.solve_constraints(&[
                Constraint::equal(
                    InferType::Var(literal),
                    InferType::Var(alias),
                    Span::new(10, 11),
                ),
                first,
                second,
            ]);
            assert_eq!(errors.len(), 1);
            assert_eq!(errors[0].span, Span::new(1, 2));
            assert!(matches!(
                errors[0].kind,
                UnifyResult::TypeMismatch {
                    expected: InferType::Concrete(expected),
                    found: InferType::Concrete(found),
                } if expected == error_expected && found == error_found
            ));
            assert_eq!(unifier.resolve(&InferType::Var(literal)), Some(expected));
            assert_eq!(unifier.resolve(&InferType::Var(alias)), Some(expected));
        }
    }

    #[test]
    fn test_resolve_or_error_with_bound_var() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        unifier
            .substitution
            .insert(v0, InferType::Concrete(Type::U8));
        assert_eq!(unifier.resolve_or_error(&InferType::Var(v0)), Type::U8);
    }

    #[test]
    fn test_resolve_or_error_with_unbound_var() {
        let unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        // Unbound variable should return Error
        assert_eq!(unifier.resolve_or_error(&InferType::Var(v0)), Type::ERROR);
    }

    #[test]
    fn test_resolve_or_error_with_int_literal() {
        let unifier = Unifier::new();
        // IntLiteral defaults to i32
        assert_eq!(unifier.resolve_or_error(&InferType::IntLiteral), Type::I32);
    }

    #[test]
    fn test_unification_error_message() {
        let error = UnificationError::new(
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::I32),
                found: InferType::Concrete(Type::BOOL),
            },
            Span::new(10, 20),
        );
        let msg = error.message();
        assert!(msg.contains("type mismatch"));
        assert!(msg.contains("i32"));
        assert!(msg.contains("bool"));
    }

    #[test]
    fn test_unification_error_int_literal_non_integer_message() {
        let error = UnificationError::new(
            UnifyResult::IntLiteralNonInteger {
                found: InferType::Concrete(Type::BOOL),
            },
            Span::new(0, 5),
        );
        let msg = error.message();
        assert!(msg.contains("integer literal"));
        assert!(msg.contains("bool"));
    }

    #[test]
    fn test_unification_error_not_signed_message() {
        let error =
            UnificationError::new(UnifyResult::NotSigned { ty: Type::U32 }, Span::new(0, 5));
        let msg = error.message();
        assert!(msg.contains("negate"));
        assert!(msg.contains("u32"));
    }

    #[test]
    fn test_unification_error_not_integer_message() {
        let error = UnificationError::new(
            UnifyResult::NotInteger {
                ty: InferType::Concrete(Type::BOOL),
            },
            Span::new(0, 5),
        );
        let msg = error.message();
        assert!(msg.contains("expected integer"));
        assert!(msg.contains("bool"));
    }

    #[test]
    fn test_solve_constraints_int_literal_with_non_integer() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::equal(
            InferType::IntLiteral,
            InferType::Concrete(Type::BOOL),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert_eq!(errors.len(), 1);
        assert_eq!(
            errors[0].kind,
            UnifyResult::TypeMismatch {
                expected: InferType::Concrete(Type::BOOL),
                found: InferType::IntLiteral,
            }
        );
    }

    #[test]
    fn test_solve_constraints_chain_resolution() {
        // Test: v0 = v1, v1 = v2, v2 = i64
        // All should resolve to i64
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);
        let v2 = TypeVarId::new(2);
        let constraints = vec![
            Constraint::equal(InferType::Var(v0), InferType::Var(v1), Span::new(0, 5)),
            Constraint::equal(InferType::Var(v1), InferType::Var(v2), Span::new(6, 10)),
            Constraint::equal(
                InferType::Var(v2),
                InferType::Concrete(Type::I64),
                Span::new(11, 15),
            ),
        ];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I64));
        assert_eq!(unifier.resolve(&InferType::Var(v1)), Some(Type::I64));
        assert_eq!(unifier.resolve(&InferType::Var(v2)), Some(Type::I64));

        // Contextual admission binds the applied representative, preserving
        // one width for every member of an unresolved literal class.
        for expected in [Type::F32, Type::F64] {
            let mut contextual_unifier = Unifier::new();
            let a = TypeVarId::new(0);
            let b = TypeVarId::new(1);
            contextual_unifier.mark_int_literal_vars(&[a]);
            let errors = contextual_unifier.solve_constraints(&[
                Constraint::equal(InferType::Var(a), InferType::Var(b), Span::new(0, 5)),
                Constraint::contextual(
                    InferType::Var(a),
                    InferType::Concrete(expected),
                    Span::new(6, 10),
                ),
            ]);
            assert!(errors.is_empty());
            assert_eq!(
                contextual_unifier.resolve(&InferType::Var(a)),
                Some(expected)
            );
            assert_eq!(
                contextual_unifier.resolve(&InferType::Var(b)),
                Some(expected)
            );
        }
    }

    #[test]
    fn deferred_field_obligations_follow_joined_and_nested_bases() {
        let base = TypeVarId::new(0);
        let first = TypeVarId::new(1);
        let nested = TypeVarId::new(2);
        let literal = TypeVarId::new(3);
        let field = Spur::default();
        let constraints = vec![
            Constraint::FieldGet {
                base: InferType::Var(base),
                field,
                result: InferType::Var(first),
                span: Span::new(0, 1),
            },
            Constraint::FieldGet {
                base: InferType::Var(first),
                field,
                result: InferType::Var(nested),
                span: Span::new(2, 3),
            },
            Constraint::equal(
                InferType::Var(base),
                InferType::Concrete(Type::I32),
                Span::new(4, 5),
            ),
            Constraint::equal(
                InferType::Var(nested),
                InferType::Var(literal),
                Span::new(6, 7),
            ),
        ];
        for reverse in [false, true] {
            let mut unifier = Unifier::new();
            unifier.mark_int_literal_vars(&[literal]);
            let mut ordered = constraints.clone();
            if reverse {
                ordered.reverse();
            }
            let errors = unifier.solve_constraints_with_projections(
                &ordered,
                &|left, right| left == right,
                &|base, _| {
                    matches!(base, InferType::Concrete(Type::I32 | Type::U64))
                        .then_some(InferType::Concrete(Type::U64))
                },
                &|_| None,
                &|_| false,
            );
            assert!(errors.is_empty());
            unifier.default_int_literal_vars(&[literal]);
            assert_eq!(
                unifier.substitution.apply(&InferType::Var(literal)),
                InferType::Concrete(Type::U64)
            );
        }
    }

    #[test]
    fn test_solve_constraints_reverse_chain() {
        // Test: v2 = i64, v1 = v2, v0 = v1
        // Should work in any order
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let v1 = TypeVarId::new(1);
        let v2 = TypeVarId::new(2);
        let constraints = vec![
            Constraint::equal(
                InferType::Var(v2),
                InferType::Concrete(Type::I64),
                Span::new(0, 5),
            ),
            Constraint::equal(InferType::Var(v1), InferType::Var(v2), Span::new(6, 10)),
            Constraint::equal(InferType::Var(v0), InferType::Var(v1), Span::new(11, 15)),
        ];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
        assert_eq!(unifier.resolve(&InferType::Var(v0)), Some(Type::I64));
        assert_eq!(unifier.resolve(&InferType::Var(v1)), Some(Type::I64));
        assert_eq!(unifier.resolve(&InferType::Var(v2)), Some(Type::I64));
    }

    // =========================================================================
    // Additional edge case tests
    // =========================================================================

    #[test]
    fn test_check_unsigned_with_unsigned_types() {
        let unifier = Unifier::new();
        assert!(
            unifier
                .check_unsigned(&InferType::Concrete(Type::U8))
                .is_ok()
        );
        assert!(
            unifier
                .check_unsigned(&InferType::Concrete(Type::U16))
                .is_ok()
        );
        assert!(
            unifier
                .check_unsigned(&InferType::Concrete(Type::U32))
                .is_ok()
        );
        assert!(
            unifier
                .check_unsigned(&InferType::Concrete(Type::U64))
                .is_ok()
        );
    }

    #[test]
    fn test_check_unsigned_with_signed_type() {
        let unifier = Unifier::new();
        let result = unifier.check_unsigned(&InferType::Concrete(Type::I32));
        assert!(!result.is_ok());
        assert!(matches!(
            result,
            UnifyResult::NotUnsigned {
                ty: InferType::Concrete(Type::I32)
            }
        ));
    }

    #[test]
    fn test_check_unsigned_with_int_literal() {
        let unifier = Unifier::new();
        // IntLiteral is OK - it will become an unsigned type if constrained
        assert!(unifier.check_unsigned(&InferType::IntLiteral).is_ok());
    }

    #[test]
    fn test_check_unsigned_with_non_integer_type() {
        let unifier = Unifier::new();
        let result = unifier.check_unsigned(&InferType::Concrete(Type::BOOL));
        assert!(!result.is_ok());
        assert!(matches!(
            result,
            UnifyResult::NotUnsigned {
                ty: InferType::Concrete(Type::BOOL)
            }
        ));
    }

    #[test]
    fn test_solve_constraints_is_unsigned() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::is_unsigned(
            InferType::Concrete(Type::U64),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert!(errors.is_empty());
    }

    #[test]
    fn test_solve_constraints_is_unsigned_fails_for_signed() {
        let mut unifier = Unifier::new();
        let constraints = vec![Constraint::is_unsigned(
            InferType::Concrete(Type::I32),
            Span::new(0, 5),
        )];
        let errors = unifier.solve_constraints(&constraints);
        assert_eq!(errors.len(), 1);
        assert!(matches!(
            errors[0].kind,
            UnifyResult::NotUnsigned {
                ty: InferType::Concrete(Type::I32)
            }
        ));
    }

    #[test]
    fn test_unify_array_same_element_same_length() {
        let mut unifier = Unifier::new();
        let arr1 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 5,
        };
        let arr2 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 5,
        };
        let result = unifier.unify(&arr1, &arr2);
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_array_different_length() {
        let mut unifier = Unifier::new();
        let arr1 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 3,
        };
        let arr2 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 5,
        };
        let result = unifier.unify(&arr1, &arr2);
        assert!(!result.is_ok());
        assert!(matches!(result, UnifyResult::ArrayLengthMismatch { .. }));
    }

    #[test]
    fn test_unify_array_different_element_type() {
        let mut unifier = Unifier::new();
        let arr1 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 3,
        };
        let arr2 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::BOOL)),
            length: 3,
        };
        let result = unifier.unify(&arr1, &arr2);
        assert!(!result.is_ok());
        assert!(matches!(result, UnifyResult::TypeMismatch { .. }));
    }

    #[test]
    fn test_unify_array_with_variable_element() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);
        let arr1 = InferType::Array {
            element: Box::new(InferType::Var(v0)),
            length: 3,
        };
        let arr2 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I64)),
            length: 3,
        };
        let result = unifier.unify(&arr1, &arr2);
        assert!(result.is_ok());

        // Variable should now be bound to I64
        assert_eq!(
            unifier.substitution.apply(&InferType::Var(v0)),
            InferType::Concrete(Type::I64)
        );
    }

    #[test]
    fn test_unify_array_with_int_literal_element() {
        let mut unifier = Unifier::new();
        let arr1 = InferType::Array {
            element: Box::new(InferType::IntLiteral),
            length: 3,
        };
        let arr2 = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 3,
        };
        let result = unifier.unify(&arr1, &arr2);
        assert!(result.is_ok());
    }

    #[test]
    fn test_unify_array_with_concrete() {
        let mut unifier = Unifier::new();
        let arr = InferType::Array {
            element: Box::new(InferType::Concrete(Type::I32)),
            length: 3,
        };
        let concrete = InferType::Concrete(Type::I32);
        let result = unifier.unify(&arr, &concrete);
        assert!(!result.is_ok());
        assert!(matches!(result, UnifyResult::TypeMismatch { .. }));
    }

    #[test]
    fn test_resolve_array_type() {
        let mut unifier = Unifier::new();
        let v0 = TypeVarId::new(0);

        // Bind v0 to array of I32
        unifier.substitution.insert(
            v0,
            InferType::Array {
                element: Box::new(InferType::Concrete(Type::I32)),
                length: 10,
            },
        );

        // resolve() returns None for arrays (they need special handling)
        let resolved = unifier.resolve(&InferType::Var(v0));
        assert!(resolved.is_none());

        // resolve_infer_type() should properly resolve arrays
        let resolved_infer = unifier.resolve_infer_type(&InferType::Var(v0));
        match resolved_infer {
            InferType::Array { element, length } => {
                assert_eq!(*element, InferType::Concrete(Type::I32));
                assert_eq!(length, 10);
            }
            _ => panic!("Expected InferType::Array, got {:?}", resolved_infer),
        }
    }

    #[test]
    fn test_unification_error_not_unsigned_message() {
        let error = UnificationError::new(
            UnifyResult::NotUnsigned {
                ty: InferType::Concrete(Type::I32),
            },
            Span::new(0, 5),
        );
        let msg = error.message();
        assert!(msg.contains("unsigned"));
        assert!(msg.contains("i32"));
    }

    #[test]
    fn test_unification_error_array_length_mismatch_message() {
        let error = UnificationError::new(
            UnifyResult::ArrayLengthMismatch {
                expected: 3,
                found: 5,
            },
            Span::new(0, 10),
        );
        let msg = error.message();
        assert!(msg.contains("3"));
        assert!(msg.contains("5"));
    }

    #[test]
    fn test_unification_error_occurs_check_message() {
        let error = UnificationError::new(
            UnifyResult::OccursCheck {
                var: TypeVarId::new(0),
                ty: InferType::Array {
                    element: Box::new(InferType::Var(TypeVarId::new(0))),
                    length: 3,
                },
            },
            Span::new(0, 5),
        );
        let msg = error.message();
        assert!(msg.contains("infinite") || msg.contains("occurs"));
    }
}
