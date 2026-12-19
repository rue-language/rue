//! Control-flow expression semantic analysis.
//!
//! This module owns branch, loop, match, try, return, and block analysis.
//! The methods operate directly on the shared body-analysis engine state so
//! control-flow lowering does not introduce a peer analysis context.

use super::ordinary_engine::{OrdinaryBodyAnalysisHost, OrdinaryBodyEngine};
use ahash::{AHashMap, AHashSet};
use rue_builtins::IntrinsicName;
use std::sync::Arc;

use lasso::Spur;
use rue_error::{CompileError, CompileResult, CompileWarning, ErrorKind, OptionExt, WarningKind};
use rue_rir::{InstData, InstRef, RirPattern, RirPatternView};
use rue_span::Span;

use super::analysis::FirstClassStrSite;
use super::anon_structs::TrustedTryProducer;
use super::context::{
    AnalysisContext, AnalysisResult, ConstValue, DivergenceKind, DivergenceKinds, LocalVar,
};
use super::ownership_state::{LoopEdgeStates, VariableMoveState, union_move_maps};
use crate::Node;
use crate::declaration_validation::{
    AccessorExitForm, AccessorMethodLink, AccessorYieldRootForm, accessor_method_link_error,
    accessor_yield_root_error,
};
use crate::inst::{
    Air, AirArgMode, AirCallArg, AirInst, AirInstData, AirPattern, AirPlaceBase, AirProjection,
    AirRef,
};
use crate::scope::ScopedContext;
use crate::types::{Type, TypeKind};

/// Statement recovery may replace a failed leaf with an ERROR placeholder.
/// Control-flow expressions need their edge facts preserved instead, so a
/// failure at one of these roots remains fatal and cannot become fallthrough.
struct StatementRecoveryFacts {
    safe: bool,
    reads_poison: bool,
}

fn statement_recovery_facts(
    rir: &rue_rir::Rir,
    root: InstRef,
    ctx: &AnalysisContext<'_>,
) -> StatementRecoveryFacts {
    let mut facts = StatementRecoveryFacts {
        safe: true,
        reads_poison: false,
    };
    let mut pending = vec![root];
    let mut visited = AHashSet::new();
    while let Some(instruction) = pending.pop() {
        if !visited.insert(instruction) {
            continue;
        }
        let data = &rir.get(instruction).data;
        if matches!(
            data,
            InstData::Try { .. }
                | InstData::Branch { .. }
                | InstData::Loop { .. }
                | InstData::InfiniteLoop { .. }
                | InstData::Match { .. }
                | InstData::Ret(_)
                | InstData::Break { .. }
                | InstData::Continue
            | InstData::Yield(_)
            | InstData::Block { .. }
            // These expressions may consume a linear operand before a later
            // operand fails. Recovering them would restore the checkpoint and
            // then let the enclosing scope report a fabricated drop; stop at
            // the statement boundary until ownership facts are trustworthy.
            | InstData::Call { .. }
            | InstData::MethodCall { .. }
            | InstData::Intrinsic { .. }
            | InstData::InternalIntrinsic { .. }
            | InstData::StructInit { .. }
            | InstData::ArrayInit { .. }
            | InstData::ArrayRepeat { .. }
            | InstData::Assign { .. }
            | InstData::PlaceSet { .. }
            | InstData::FieldSet { .. }
            | InstData::IndexSet { .. }
        ) {
            facts.safe = false;
        }
        if let InstData::VarRef { name, .. } = data
            && ctx
                .locals
                .get(name)
                .map_or_else(|| ctx.has_param(*name), |local| !local.ty.is_error())
        {
            // A failed expression may consume a local before it discovers a
            // later error, or it may fail before reaching that local. In
            // either order a rollback would make the enclosing linearity
            // check observe fabricated fallthrough. Unknown names and
            // already-poisoned locals remain eligible for diagnostic recovery.
            facts.safe = false;
        }
        if let InstData::VarRef { name, .. } = data
            && ctx
                .locals
                .get(name)
                .is_some_and(|local| local.ty.is_error())
        {
            facts.reads_poison = true;
        }
        rir.child_instructions(instruction, &mut pending);
    }
    facts
}

/// Whether a statement reads one of `names`, or a poisoned local not named
/// in `rebound` (bound after the stop, or poisoned only by recovery), by the
/// name forms the poison model tracks: a variable read or assignment, or a
/// call through a local.
fn statement_reads_names(
    rir: &rue_rir::Rir,
    root: InstRef,
    names: &AHashSet<Spur>,
    rebound: &AHashSet<Spur>,
    ctx: &AnalysisContext<'_>,
) -> bool {
    let mut pending = vec![root];
    let mut visited = AHashSet::new();
    while let Some(instruction) = pending.pop() {
        if !visited.insert(instruction) {
            continue;
        }
        let name = match &rir.get(instruction).data {
            InstData::VarRef { name, .. }
            | InstData::Assign { name, .. }
            | InstData::Call { name, .. } => Some(*name),
            _ => None,
        };
        if let Some(name) = name
            && (names.contains(&name)
                || (!rebound.contains(&name)
                    && ctx
                        .locals
                        .get(&name)
                        .is_some_and(|local| local.ty.is_error())))
        {
            return true;
        }
        rir.child_instructions(instruction, &mut pending);
    }
    false
}

/// The poisoned locals a statement reads or assigns.
fn poisoned_uses(rir: &rue_rir::Rir, root: InstRef, ctx: &AnalysisContext<'_>) -> AHashSet<Spur> {
    let mut names = AHashSet::new();
    let mut pending = vec![root];
    let mut visited = AHashSet::new();
    while let Some(instruction) = pending.pop() {
        if !visited.insert(instruction) {
            continue;
        }
        if let InstData::VarRef { name, .. } | InstData::Assign { name, .. } =
            &rir.get(instruction).data
            && ctx
                .locals
                .get(name)
                .is_some_and(|local| local.ty.is_error())
        {
            names.insert(*name);
        }
        rir.child_instructions(instruction, &mut pending);
    }
    names
}

/// The failure kind a test body's `?` reports (ADR-0083 §1).
const TEST_FAILURE_KIND: &str = "unhandled_error";
/// The failure message a test body's `?` reports.
const TEST_FAILURE_MESSAGE: &str = "unhandled error";

/// One payload position of a variant group's pattern matrix: what one arm
/// requires of one occurrence (RUE-2080).
#[derive(Clone)]
enum MatrixPattern {
    /// A binder, a `_`, or a position of the bare-path form `E.A`: the arm
    /// accepts every value here and binds it.
    Wildcard,
    /// A nested variant pattern, with one entry per payload position of the
    /// variant it names.
    Constructor {
        enum_id: crate::types::EnumId,
        variant_index: u32,
        fields: Vec<MatrixPattern>,
    },
}

/// One projection step from the match's scrutinee to a payload occurrence.
#[derive(Clone, Copy)]
struct PayloadStep {
    enum_id: crate::types::EnumId,
    variant_index: u32,
    field: u32,
    field_type: Type,
}

/// One arm of a variant group: the matrix row it contributes and the body the
/// group's decision tree runs when that row wins.
struct GroupRow {
    /// One entry per payload position of the group's variant.
    fields: Vec<MatrixPattern>,
    span: Span,
    /// An earlier `_` arm already covered this one and the match's own arm
    /// walk reported it, so the group must not report it a second time.
    already_unreachable: bool,
    /// The source-order arm whose analyzed body the selector chooses.
    arm_index: usize,
}

/// The arms that match one variant of the scrutinee, at least one of which
/// decomposes one of that variant's payload positions.
///
/// The group compiles to a decision tree over its rows and that variant's
/// payload occurrences (RUE-2080): the tree tests one occurrence at a time and
/// yields the source ordinal of the arm that wins, and one flat dispatch on
/// that ordinal runs the arm. Naming the arm instead of inlining it is what lets several
/// paths through the tree reach one arm — the join a multi-column matrix needs
/// — while every arm keeps exactly one analyzed body.
///
/// Every occurrence the tree tests and every occurrence an arm binds is
/// projected out of the scrutinee where it is used, and each projection has
/// exactly that one use. AIR lowering emits an instruction where its first use
/// demands it and reuses that value afterwards, so a projection shared between
/// two branches of the tree — or between the tree and an arm the flat dispatch
/// runs after it — would be emitted in a block that does not dominate its
/// other use. One projection per use is what keeps the shape correct without
/// materializing anything the arm that runs does not need.
struct VariantGroup {
    enum_id: crate::types::EnumId,
    variant_index: u32,
    /// `R.Err` as the group's first arm spelled it, for the missing-pattern
    /// and unreachable-pattern diagnostics.
    head: String,
    /// Span of the group's first arm.
    span: Span,
    /// The group's arms, in source order.
    rows: Vec<GroupRow>,
}

/// One node of a variant group's decision tree.
enum DispatchNode {
    /// The arm at this index of the group's rows matches.
    Row(usize),
    /// Test one occurrence's discriminant.
    Test {
        /// Projection from the match's scrutinee to the tested value.
        path: Vec<PayloadStep>,
        /// The enum that occurrence holds.
        enum_id: crate::types::EnumId,
        cases: Vec<(u32, DispatchNode)>,
        /// The branch every variant no case names takes.
        default: Option<Box<DispatchNode>>,
    },
}

/// One arm of the match's own arm list.
enum RootArm {
    Direct(AirPattern, usize),
    /// The dispatch of the variant group at this index.
    Group(usize),
}

/// One level of a placed arm: a pattern and the value it is matched against.
enum ArmLevel<'p> {
    /// A variant test and the payload it binds.
    Variant {
        pattern: &'p RirPattern,
        /// The value this level's pattern is matched against: the match's
        /// scrutinee at the outermost level, and the payload field the parent
        /// level decomposes below that.
        scrutinee: AirRef,
        enum_id: crate::types::EnumId,
        variant_index: u32,
        /// The payload positions a nested pattern occupies. A level of its own
        /// follows for each, so this level binds nothing there.
        nested: Vec<u32>,
    },
    /// A struct pattern (spec 4.7:42, RUE-2175). It is irrefutable, so it
    /// tests nothing: it binds the value it is matched against — the match's
    /// scrutinee, or the payload field the parent level decomposes — to the
    /// pattern's hidden local, and the arm body's leading `let`s read the
    /// fields out of that local (5.1:21).
    Struct {
        pattern: &'p RirPattern,
        scrutinee: AirRef,
        /// The struct type the head names, which is also the value's type.
        ty: Type,
    },
}

impl ArmLevel<'_> {
    /// The value this level is matched against.
    fn scrutinee(&self) -> AirRef {
        match self {
            ArmLevel::Variant { scrutinee, .. } | ArmLevel::Struct { scrutinee, .. } => *scrutinee,
        }
    }

    /// Whether a level of its own follows for some position of this level.
    fn decomposes(&self) -> bool {
        match self {
            ArmLevel::Variant { nested, .. } => !nested.is_empty(),
            ArmLevel::Struct { .. } => false,
        }
    }

    /// The variant this level tests, when it is a variant level.
    fn variant(&self) -> Option<(crate::types::EnumId, u32)> {
        match self {
            ArmLevel::Variant {
                enum_id,
                variant_index,
                ..
            } => Some((*enum_id, *variant_index)),
            ArmLevel::Struct { .. } => None,
        }
    }
}

/// Where one arm lands in the match's dispatch, and what it must bind to get
/// there.
struct ArmPlacement<'p> {
    /// The arm's own pattern and everything nested inside it, outermost
    /// first: pre-order, so scope exit drops the innermost bindings first.
    levels: Vec<ArmLevel<'p>>,
    /// The variant group the arm joins, or `None` when no arm decomposes this
    /// variant's payload and the arm is an ordinary arm of the match.
    group: Option<usize>,
    /// The matrix row the arm contributes to that group.
    fields: Vec<MatrixPattern>,
}

/// The bookkeeping one group's decision tree keeps while it is built.
struct GroupDispatch<'g> {
    group: &'g VariantGroup,
    /// Rows the tree reaches; a row it cannot reach is unreachable (4.7:20).
    reached: Vec<bool>,
    /// For an unreachable row, the earlier row that covers it.
    shadowed_by: Vec<Option<Span>>,
}

/// A missing-pattern witness under construction: the group's payload
/// positions, where a `Hole` is a column the matrix still carries.
#[derive(Clone)]
enum Witness {
    Hole,
    Wildcard,
    Constructor {
        enum_id: crate::types::EnumId,
        variant_index: u32,
        fields: Vec<Witness>,
    },
}

/// Which variants of the scrutinee some arm decomposes, by variant name.
///
/// This reads pattern *syntax* alone, before any arm is analyzed, because a
/// later arm can be the one that introduces the nesting: `R.Err(e)` followed
/// by `R.Err(E.A(b))` must join the same group. A match's scrutinee type is
/// fixed, so a variant name identifies the variant.
fn decomposed_variants(patterns: &[&RirPattern]) -> AHashSet<Spur> {
    patterns
        .iter()
        .filter_map(|pattern| match pattern {
            // A struct pattern in a payload position (RUE-2175) is
            // irrefutable, so it discriminates nothing: only a nested
            // *variant* pattern opens a group.
            RirPattern::Path {
                variant, elements, ..
            } => elements
                .iter()
                .any(|element| {
                    matches!(
                        element,
                        rue_rir::RirPatternElement::Nested(RirPattern::Path { .. })
                    )
                })
                .then_some(*variant),
            _ => None,
        })
        .collect()
}

/// The witness shape of one matrix entry, for spelling an arm's own pattern.
fn matrix_witness(pattern: &MatrixPattern) -> Witness {
    match pattern {
        MatrixPattern::Wildcard => Witness::Wildcard,
        MatrixPattern::Constructor {
            enum_id,
            variant_index,
            fields,
        } => Witness::Constructor {
            enum_id: *enum_id,
            variant_index: *variant_index,
            fields: fields.iter().map(matrix_witness).collect(),
        },
    }
}

/// Fill the `index`-th open hole of a witness. Holes are numbered in the order
/// the matrix numbers its columns: left to right, a decomposed position's own
/// positions in place of it.
fn fill_witness_hole(slots: &[Witness], index: usize, filling: Witness) -> Vec<Witness> {
    fn fill(slots: &mut [Witness], seen: &mut usize, index: usize, filling: &Witness) -> bool {
        for slot in slots.iter_mut() {
            match slot {
                Witness::Hole => {
                    if *seen == index {
                        *slot = filling.clone();
                        return true;
                    }
                    *seen += 1;
                }
                Witness::Constructor { fields, .. } => {
                    if fill(fields, seen, index, filling) {
                        return true;
                    }
                }
                Witness::Wildcard => {}
            }
        }
        false
    }
    let mut filled = slots.to_vec();
    fill(&mut filled, &mut 0, index, &filling);
    filled
}

#[cfg(test)]
thread_local! {
    /// Loop-body passes run on this thread, for the nesting-cost test.
    pub(crate) static LOOP_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The move states one pass over a loop body reaches at the loop's own
/// edges: its back edge (the fall-through joined with the `continue` states,
/// `None` when no path returns to the loop head) and its exit (the join over
/// the reachable exits, `None` when none is reachable).
struct LoopPassEdges {
    backedge: Option<AHashMap<Spur, VariableMoveState>>,
    exit: Option<AHashMap<Spur, VariableMoveState>>,
}

/// One pass over a while loop's condition and body.
struct WhileLoopPass {
    cond_result: AnalysisResult,
    cond_divergence: DivergenceKinds,
    body_result: AnalysisResult,
    body_divergence: DivergenceKinds,
    edges: LoopPassEdges,
}

/// One pass over an infinite loop's body.
struct InfiniteLoopPass {
    body_result: AnalysisResult,
    body_divergence: DivergenceKinds,
    /// A `break` targeting the loop exists, reachable or not (4.8:21).
    has_break: bool,
    edges: LoopPassEdges,
}

/// The back-edge state of one pass: the body's fall-through state when it
/// continues, joined with the `continue` states — a continue re-enters the
/// loop exactly like falling off the body's end (RUE-1293).
fn reachable_backedge_moves(
    body_continues: bool,
    fallthrough: &AHashMap<Spur, VariableMoveState>,
    continue_moves: Option<AHashMap<Spur, VariableMoveState>>,
) -> Option<AHashMap<Spur, VariableMoveState>> {
    let fallthrough = body_continues.then(|| fallthrough.clone());
    match (fallthrough, continue_moves) {
        (Some(fallthrough), Some(continues)) => Some(union_move_maps(&fallthrough, &continues)),
        (fallthrough, continues) => fallthrough.or(continues),
    }
}

/// The number of move paths a state tracks: one whole-variable path per
/// variable plus each partially moved field path. Bounds the loop-head
/// fixpoint iteration.
fn tracked_move_paths(moves: &AHashMap<Spur, VariableMoveState>) -> usize {
    moves
        .values()
        .map(|state| 1 + state.partial_moves.len())
        .sum()
}

/// The spans of the moves a loop's settled exit state carries that its exit
/// state from the entry pass does not: moves made on one iteration that a
/// later iteration's exit leaves unrestored. A use after the loop that
/// reports one of them gets a note saying so (RUE-2354).
fn record_later_iteration_exit_moves(
    spans: &mut AHashSet<Span>,
    first_exit: Option<&AHashMap<Spur, VariableMoveState>>,
    settled_exit: &AHashMap<Spur, VariableMoveState>,
) {
    let default = VariableMoveState::default();
    for (symbol, settled) in settled_exit {
        let first = first_exit
            .and_then(|exit| exit.get(symbol))
            .unwrap_or(&default);
        if let Some(span) = settled.full_move
            && first.full_move.is_none()
        {
            spans.insert(span);
        }
        for (path, span) in &settled.partial_moves {
            if first.is_path_moved(path).is_none() {
                spans.insert(*span);
            }
        }
    }
}

/// The note for a use after a loop of a value that one of the loop's
/// later-iteration exits leaves moved.
pub(crate) const LATER_ITERATION_EXIT_NOTE: &str =
    "the loop can exit on a later iteration, after this move";

/// Add [`LATER_ITERATION_EXIT_NOTE`] to a use-after-move error whose move is
/// one of `spans`, once.
pub(crate) fn with_later_iteration_exit_note(
    spans: &AHashSet<Span>,
    error: CompileError,
) -> CompileError {
    if !matches!(error.kind, ErrorKind::UseAfterMove(_)) {
        return error;
    }
    let diagnostic = error.diagnostic();
    let moved_here = diagnostic
        .labels
        .iter()
        .any(|label| label.message == "value moved here" && spans.contains(&label.span));
    if !moved_here
        || diagnostic
            .notes
            .iter()
            .any(|note| note.0 == LATER_ITERATION_EXIT_NOTE)
    {
        return error;
    }
    error.with_note(LATER_ITERATION_EXIT_NOTE)
}

/// Mark an error found at a loop-head state that differs from the loop's
/// entry state. A nested loop's recheck inside an enclosing loop's recheck
/// reports the same cause, so the note is added once.
fn with_previous_iteration_note(error: CompileError) -> CompileError {
    const NOTE: &str = "value was moved in a previous iteration of the loop";
    if error.diagnostic().notes.iter().any(|note| note.0 == NOTE) {
        error
    } else {
        error.with_note(NOTE)
    }
}

impl<H: OrdinaryBodyAnalysisHost> OrdinaryBodyEngine<'_, H> {
    /// Discard edge snapshots collected while analyzing code after a
    /// diverging child expression. Keep syntactic `break` classification for
    /// loop typing, but only retain moves from edges reachable at this
    /// sequencing boundary (spec 4.8:21; RUE-1615).
    pub(super) fn restore_reachable_loop_edges(
        ctx: &mut AnalysisContext,
        reachable_edges: &[LoopEdgeStates],
    ) {
        assert_eq!(reachable_edges.len(), ctx.ownership.loop_break_stack.len());
        let mut restored = reachable_edges.to_vec();
        for (reachable, analyzed) in restored.iter_mut().zip(&ctx.ownership.loop_break_stack) {
            reachable.broke |= analyzed.broke;
        }
        ctx.ownership.loop_break_stack = restored;
    }

    /// Analyze a control flow instruction.
    ///
    /// Handles: Branch, Loop, InfiniteLoop, Match, Break, Continue, Ret, Block
    pub(crate) fn analyze_control_flow(
        &mut self,
        air: &mut Air,
        inst_ref: InstRef,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        let inst = {
            let source = self.body_rir_ref().get(inst_ref);
            rue_rir::Inst {
                data: source.data.clone(),
                span: source.span,
            }
        };

        match &inst.data {
            InstData::Branch {
                cond,
                then_block,
                else_block,
            } => self.analyze_branch(
                air,
                inst_ref,
                *cond,
                *then_block,
                *else_block,
                inst.span,
                ctx,
            ),

            InstData::Loop { cond, body } => {
                self.analyze_while_loop(air, *cond, *body, inst.span, ctx)
            }

            InstData::InfiniteLoop { body, iter_borrow } => {
                self.analyze_infinite_loop(air, *body, *iter_borrow, inst.span, ctx)
            }

            InstData::Match { scrutinee, arms } => {
                self.analyze_match(air, inst_ref, *scrutinee, arms, inst.span, ctx)
            }

            InstData::Try { operand } => self.analyze_try(air, *operand, inst.span, ctx),

            InstData::Break { value } => {
                // Validate that we're inside a loop
                if ctx.loop_depth == 0 {
                    return Err(CompileError::new(ErrorKind::BreakOutsideLoop, inst.span));
                }

                // Break does not carry a value (spec 4.8:21)
                if value.is_some() {
                    return Err(CompileError::new(ErrorKind::BreakWithValue, inst.span));
                }

                // The break unwinds the scopes between here and the loop:
                // those scopes end AT this edge and their live bindings are
                // dropped here (spec 4.8:21), so a linear value they hold
                // must already be consumed in the state in force at the edge
                // (RUE-1614). The enclosing joins exclude this diverging arm,
                // so no scope-exit check ever observes this state.
                if let Some(record) = ctx.ownership.loop_break_stack.last() {
                    self.check_linear_values_at_exit_edge(ctx, record.first_unwound_frame, false)?;
                }
                ctx.divergence_kinds.insert(DivergenceKind::Exit);

                // Record the break against the innermost enclosing loop: it
                // is now `()`-typed instead of `!` (spec 4.8:17), and the
                // move state in force HERE is one of the loop's exit states —
                // union-merged with the other breaks' states, it becomes the
                // ownership state after the loop (RUE-1293; formal core §5.7,
                // (Loop-Break): Σ_exit = join over the at-break states).
                let break_depth = ctx.ownership.moved_scope_stack.len();
                let break_moves = ctx.ownership.moved_vars.clone();
                if let Some(record) = ctx.ownership.loop_break_stack.last_mut() {
                    record.record_break(&break_moves, break_depth);
                }

                // Break has the never type - it diverges
                let air_ref = air.add_inst(AirInst {
                    data: AirInstData::Break,
                    ty: Type::NEVER,
                    span: inst.span,
                });
                Ok(AnalysisResult::diverged(air_ref, Type::NEVER))
            }

            InstData::Continue => {
                // Validate that we're inside a loop
                if ctx.loop_depth == 0 {
                    return Err(CompileError::new(ErrorKind::ContinueOutsideLoop, inst.span));
                }

                // The continue unwinds the scopes between here and the loop
                // head: this iteration's bindings in those scopes end AT this
                // edge and are dropped here, so a linear value they hold must
                // already be consumed in the state in force at the edge
                // (RUE-1614), exactly as at a break.
                if let Some(record) = ctx.ownership.loop_break_stack.last() {
                    self.check_linear_values_at_exit_edge(ctx, record.first_unwound_frame, false)?;
                }
                ctx.divergence_kinds.insert(DivergenceKind::Exit);

                // The move state in force HERE rides the back edge into the
                // next iteration: record it so the loop's back-edge recheck
                // is seeded with it — the branch joins exclude this diverging
                // arm, so without the record a move on a continue path would
                // vanish and the next iteration could re-use the value
                // (RUE-1293, the continue-edge variant).
                let continue_depth = ctx.ownership.moved_scope_stack.len();
                let continue_moves = ctx.ownership.moved_vars.clone();
                if let Some(record) = ctx.ownership.loop_break_stack.last_mut() {
                    record.record_continue(&continue_moves, continue_depth);
                }

                // Continue has the never type - it diverges
                let air_ref = air.add_inst(AirInst {
                    data: AirInstData::Continue,
                    ty: Type::NEVER,
                    span: inst.span,
                });
                Ok(AnalysisResult::diverged(air_ref, Type::NEVER))
            }

            InstData::Ret(inner) => {
                self.analyze_return(air, inner.as_ref().copied(), inst.span, ctx)
            }

            InstData::Yield(operand) => self.analyze_yield(air, *operand, inst_ref, inst.span, ctx),

            InstData::Block { instructions } => {
                self.analyze_block(air, instructions, inst.span, ctx)
            }

            _ => Err(CompileError::new(
                ErrorKind::InternalError(format!(
                    "analyze_control_flow called with non-control-flow instruction: {:?}",
                    inst.data
                )),
                inst.span,
            )),
        }
    }

    /// Analyze a branch (if-else) expression.
    fn analyze_branch(
        &mut self,
        air: &mut Air,
        branch_inst: InstRef,
        cond: InstRef,
        then_block: InstRef,
        else_block: Option<InstRef>,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        // Keep divergence classification local to this branch. A condition
        // or arm may contain an explicit panic, but an if with a continuing
        // alternative itself continues and must not leak that arm's
        // exemption into its enclosing expression.
        let prior_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        // Comptime-known branch selection (RUE-166, spec 4.14:17): inside a
        // body with comptime value parameters in scope (a value-specialized
        // function or an anonymous-struct method capturing comptime values),
        // an `if` whose condition is compile-time evaluable selects its
        // branch during analysis — only the taken branch is analyzed and
        // emitted. This is what lets comptime recursion terminate: in
        // `fact(comptime n: i32)`, the body specialized for n == 1 must not
        // analyze the `fact(n - 1)` call in the dead else-branch, or
        // specialization would recurse until the depth cap.
        if let Some(crate::sema::ComptimeSelection::Branch { taken }) =
            ctx.comptime_selections.get(&branch_inst)
        {
            let taken_block = if *taken { Some(then_block) } else { else_block };
            return match taken_block {
                Some(block) => {
                    ctx.push_scope();
                    let boundary = ctx.ownership.enter_full_expression();
                    let result = self.analyze_join_arm(air, branch_inst, block, ctx);
                    let loans = ctx.ownership.nested_expression_loans(&boundary);
                    ctx.ownership.exit_full_expression(boundary);
                    let result = result?;
                    let branch_divergence = ctx.divergence_kinds;
                    ctx.pop_scope();
                    ctx.divergence_kinds = prior_divergence.union(branch_divergence);
                    // With an `else`, the selected branch is this `if`'s
                    // value, so loans surviving its tail belong to the
                    // enclosing full expression (RUE-1678), exactly as on
                    // the ordinary two-armed path below.
                    self.readmit_arm_accessor_loans(
                        ctx,
                        loans,
                        else_block.is_some() && result.continues,
                    )?;
                    // An `if` without `else` is unit-typed, so its (taken)
                    // then-branch must still be unit (spec 4.6:5).
                    if else_block.is_none()
                        && result.ty != Type::UNIT
                        && !result.ty.is_never()
                        && !result.ty.is_error()
                    {
                        return Err(CompileError::new(
                            ErrorKind::TypeMismatch {
                                expected: "()".to_string(),
                                found: self.format_type_name(result.ty),
                            },
                            self.body_rir_ref().get(block).span,
                        )
                        .with_help(
                            "if expressions without else must have unit type; \
                                 consider adding an else branch or making the body return ()",
                        ));
                    }
                    Ok(result)
                }
                // `if false { ... }` with no else: nothing runs; the
                // expression is unit.
                None => {
                    let air_ref = air.add_inst(AirInst {
                        data: AirInstData::UnitConst,
                        ty: Type::UNIT,
                        span,
                    });
                    Ok(AnalysisResult::new(air_ref, Type::UNIT))
                }
            };
        }

        // Condition must be bool
        let boundary = ctx.ownership.enter_full_expression();
        let cond_result = ctx.with_expected_type(None, |ctx| self.analyze_inst(air, cond, ctx));
        ctx.ownership.exit_full_expression(boundary);
        let cond_result = cond_result?;
        self.require_operand_type(
            Type::BOOL,
            cond_result.ty,
            self.body_rir_ref().get(cond).span,
        )?;
        let cond_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        let reachable_edges_after_condition = ctx.ownership.loop_break_stack.clone();

        if let Some(else_b) = else_block {
            // Save move state before entering branches.
            let saved_moves = ctx.ownership.moved_vars.clone();

            // Analyze then branch with its own scope. Loans surviving the
            // arm's tail are harvested before its boundary closes and belong
            // to the enclosing full expression once both arms are analyzed
            // (ADR-0062 6.6:10, RUE-1678).
            ctx.push_scope();
            let boundary = ctx.ownership.enter_full_expression();
            let then_result = self.analyze_join_arm(air, branch_inst, then_block, ctx);
            let then_loans = ctx.ownership.nested_expression_loans(&boundary);
            ctx.ownership.exit_full_expression(boundary);
            let then_result = then_result?;
            let mut then_divergence = ctx.divergence_kinds;
            ctx.divergence_kinds = DivergenceKinds::NONE;
            let then_type = then_result.ty;
            let then_continues = then_result.continues;
            let then_span = self.body_rir_ref().get(then_block).span;
            if then_divergence.has_other()
                && (then_continues
                    || !matches!(
                        self.body_rir_ref().get(then_block).data,
                        InstData::Block { .. }
                    ))
            {
                self.check_linear_values_at_unchecked_divergence(ctx)?;
                then_divergence = then_divergence.without_other();
                ctx.divergence_kinds = ctx.divergence_kinds.without_other();
            }
            ctx.pop_scope();

            // Capture then-branch's move state
            let then_moves = ctx.ownership.moved_vars.clone();

            // Restore to saved state before analyzing else branch
            ctx.ownership.moved_vars = saved_moves;

            // Analyze else branch with its own scope
            ctx.push_scope();
            let boundary = ctx.ownership.enter_full_expression();
            let else_result = self.analyze_join_arm(air, branch_inst, else_b, ctx);
            let else_loans = ctx.ownership.nested_expression_loans(&boundary);
            ctx.ownership.exit_full_expression(boundary);
            let else_result = else_result?;
            let mut else_divergence = ctx.divergence_kinds;
            ctx.divergence_kinds = DivergenceKinds::NONE;
            let else_type = else_result.ty;
            let else_continues = else_result.continues;
            let else_span = self.body_rir_ref().get(else_b).span;
            if else_divergence.has_other()
                && (else_continues
                    || !matches!(self.body_rir_ref().get(else_b).data, InstData::Block { .. }))
            {
                self.check_linear_values_at_unchecked_divergence(ctx)?;
                else_divergence = else_divergence.without_other();
                ctx.divergence_kinds = ctx.divergence_kinds.without_other();
            }
            ctx.pop_scope();

            // Both arms are analyzed, so one arm's loan cannot be mistaken for
            // a conflicting sibling of the other arm's accessor call. Readmit
            // the loans that survived each arm's tail (RUE-1678).
            self.readmit_arm_accessor_loans(
                ctx,
                then_loans,
                cond_result.continues && then_continues,
            )?;
            self.readmit_arm_accessor_loans(
                ctx,
                else_loans,
                cond_result.continues && else_continues,
            )?;

            // Capture else-branch's move state
            let else_moves = ctx.ownership.moved_vars.clone();

            if !cond_result.continues {
                Self::restore_reachable_loop_edges(ctx, &reachable_edges_after_condition);
            }

            // Merge move states from both branches.
            ctx.ownership.merge_branch_moves(
                then_moves,
                else_moves,
                !then_continues,
                !else_continues,
                then_divergence,
                else_divergence,
            );

            // Compute the unified result type using never type coercion
            let result_type = match (then_continues, else_continues) {
                (false, false) => Type::NEVER,
                (false, true) => else_type,
                (true, false) => then_type,
                // A completing branch whose value has type `!` (a read of a
                // `!`-typed binding) coerces to its sibling's type
                // (Sub-Never, 3.4:3-4) (RUE-2610).
                (true, true) if then_type.is_never() => else_type,
                (true, true) if else_type.is_never() => then_type,
                (true, true) => {
                    // Neither diverges - types must match exactly
                    if !self.types_equivalent(then_type, else_type)
                        && !then_type.is_error()
                        && !else_type.is_error()
                    {
                        return Err(CompileError::new(
                            ErrorKind::TypeMismatch {
                                expected: self.format_type_name(then_type),
                                found: self.format_type_name(else_type),
                            },
                            else_span,
                        )
                        .with_label(
                            format!("this is of type `{}`", self.format_type_name(then_type)),
                            then_span,
                        )
                        .with_note("if and else branches must have compatible types"));
                    }
                    then_type
                }
            };

            let air_ref = air.add_inst(AirInst {
                data: AirInstData::Branch {
                    cond: cond_result.air_ref,
                    then_value: then_result.air_ref,
                    else_value: Some(else_result.air_ref),
                },
                ty: result_type,
                span,
            });
            // Preserve every reachable terminating alternative. In
            // particular, a continuing arm can still have an internal panic
            // or return edge, and a later sibling must not erase it.
            let branch_divergence = if cond_result.continues {
                cond_divergence
                    .union(then_divergence)
                    .union(else_divergence)
            } else {
                cond_divergence
            };
            ctx.divergence_kinds = prior_divergence.union(branch_divergence);
            Ok(AnalysisResult::with_continues(
                air_ref,
                result_type,
                cond_result.continues && (then_result.continues || else_result.continues),
            ))
        } else {
            // No else branch - result is Unit
            // The then branch must have unit type (spec 4.6:5)

            // Save move state before entering then-branch.
            let saved_moves = ctx.ownership.moved_vars.clone();

            ctx.push_scope();
            let boundary = ctx.ownership.enter_full_expression();
            let then_result = self.analyze_inst(air, then_block, ctx);
            ctx.ownership.exit_full_expression(boundary);
            let then_result = then_result?;
            let then_divergence = ctx.divergence_kinds;
            ctx.divergence_kinds = DivergenceKinds::NONE;
            ctx.pop_scope();

            // Check that the then branch has unit type (or Never/Error). A
            // continuing branch whose value has type `!` coerces to `()`
            // (3.4:4), as it does at an `if`/`else` join (RUE-2610).
            let then_type = then_result.ty;
            if then_type != Type::UNIT
                && then_result.continues
                && !then_type.is_error()
                && !then_type.is_never()
            {
                return Err(CompileError::new(
                    ErrorKind::TypeMismatch {
                        expected: "()".to_string(),
                        found: self.format_type_name(then_type),
                    },
                    self.body_rir_ref().get(then_block).span,
                )
                .with_help(
                    "if expressions without else must have unit type; \
                     consider adding an else branch or making the body return ()",
                ));
            }

            // Capture then-branch's move state
            let then_moves = ctx.ownership.moved_vars.clone();

            if !cond_result.continues {
                Self::restore_reachable_loop_edges(ctx, &reachable_edges_after_condition);
            }

            // For if-without-else:
            if !then_result.continues {
                // Then-branch diverges - code after if only runs if cond was false
                ctx.ownership.moved_vars = saved_moves;
            } else {
                // Then-branch doesn't diverge - merge moves (union semantics).
                ctx.ownership.merge_branch_moves(
                    then_moves,
                    saved_moves,
                    false, // then doesn't diverge
                    false, // "else" (empty) doesn't diverge
                    then_divergence,
                    DivergenceKinds::NONE,
                );
            }

            let air_ref = air.add_inst(AirInst {
                data: AirInstData::Branch {
                    cond: cond_result.air_ref,
                    then_value: then_result.air_ref,
                    else_value: None,
                },
                ty: Type::UNIT,
                span,
            });
            let branch_divergence = if cond_result.continues {
                cond_divergence.union(then_divergence)
            } else {
                cond_divergence
            };
            ctx.divergence_kinds = prior_divergence.union(branch_divergence);
            Ok(AnalysisResult::with_continues(
                air_ref,
                Type::UNIT,
                cond_result.continues,
            ))
        }
    }

    /// Analyze a while loop.
    ///
    /// A `while c { b }` is `loop { if !c { break; } b }` (formal core §2):
    /// its condition and body are typed at the loop-head state, and its exits
    /// are the condition-false edge and the body's breaks, read off the pass
    /// at that state (see [`Self::settle_loop_head`]).
    fn analyze_while_loop(
        &mut self,
        air: &mut Air,
        cond: InstRef,
        body: InstRef,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        let (node, entry, head) = self.enter_loop_head(body, ctx);
        let pass = self.run_loop_pass(node, |this| {
            this.analyze_while_loop_pass(air, cond, body, ctx)
        })?;

        // A while loop discards its body's result value on every iteration;
        // discarding a value that carries a linear value would implicitly
        // drop it (RUE-176).
        self.reject_discarded_linear_value(pass.body_result.ty, body)?;

        let exit_moves =
            self.settle_loop_head(node, air, ctx, entry, head, pass.edges, |this, air, ctx| {
                Ok(this.analyze_while_loop_pass(air, cond, body, ctx)?.edges)
            })?;
        if let Some(exit_moves) = exit_moves {
            ctx.ownership.moved_vars = exit_moves;
        }

        let WhileLoopPass {
            cond_result,
            cond_divergence,
            body_result,
            body_divergence,
            ..
        } = pass;
        let air_ref = air.add_inst(AirInst {
            data: AirInstData::Loop {
                cond: cond_result.air_ref,
                body: body_result.air_ref,
            },
            ty: Type::UNIT,
            span,
        });
        let mut loop_divergence = cond_divergence;
        if cond_result.continues {
            loop_divergence = loop_divergence.union(body_divergence);
        }
        if !cond_result.continues && loop_divergence.is_empty() {
            loop_divergence.insert(DivergenceKind::Other);
        }
        ctx.divergence_kinds = loop_divergence;
        Ok(AnalysisResult::with_continues(
            air_ref,
            Type::UNIT,
            cond_result.continues,
        ))
    }

    /// One pass over a while loop's condition and body, starting from the
    /// move state in `ctx` (the entry state on the pass whose AIR is kept, a
    /// loop-head state on a recheck).
    fn analyze_while_loop_pass(
        &mut self,
        air: &mut Air,
        cond: InstRef,
        body: InstRef,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<WhileLoopPass> {
        // While loop: condition must be bool, result is Unit
        let boundary = ctx.ownership.enter_full_expression();
        let cond_result = self.analyze_inst(air, cond, ctx);
        ctx.ownership.exit_full_expression(boundary);
        let cond_result = cond_result?;
        self.require_operand_type(
            Type::BOOL,
            cond_result.ty,
            self.body_rir_ref().get(cond).span,
        )?;
        let cond_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        // The condition-false path exits the while before its body runs.
        // Keep its ownership state separate from the body's fall-through:
        // a body that always diverges must not overwrite this exit with an
        // arbitrary state from one diverging arm. Evaluated at the loop-head
        // state, it covers the condition-false exit of every iteration,
        // including the zero-iteration one.
        let moves_after_condition = ctx.ownership.moved_vars.clone();
        let reachable_edges_after_condition = ctx.ownership.loop_break_stack.clone();

        // Analyze body with its own scope. The loop_break_stack entry makes
        // breaks inside the body target this while loop, not an outer loop;
        // the flag itself is unused because a while loop is always `()`.
        ctx.push_scope();
        ctx.loop_depth += 1;
        ctx.ownership
            .loop_break_stack
            .push(LoopEdgeStates::entered_at(ctx.scope_stack.len() - 1));
        let boundary = ctx.ownership.enter_full_expression();
        let body_result = self.analyze_inst(air, body, ctx);
        ctx.ownership.exit_full_expression(boundary);
        let body_result = body_result?;
        let body_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        ctx.loop_depth -= 1;
        // pop_scope replays this scope's RUE-522 restoration onto the
        // break-site snapshots still on the stack, so the record popped
        // afterwards describes the post-loop scope view.
        ctx.pop_scope();
        let edge_record = ctx.ownership.loop_break_stack.pop().unwrap_or_default();
        if !cond_result.continues {
            Self::restore_reachable_loop_edges(ctx, &reachable_edges_after_condition);
        }
        let (break_moves, continue_moves) = edge_record.merged_moves();
        // Only a condition that can complete and a body path that reaches
        // either its fall-through or an explicit continue can return to the
        // loop head. Break-only paths end at the loop exit and must not make
        // the back edge reject a move that runs at most once (RUE-1615).
        let backedge = if cond_result.continues {
            reachable_backedge_moves(
                body_result.continues,
                &ctx.ownership.moved_vars,
                continue_moves,
            )
        } else {
            None
        };
        // A while loop's exits are its condition-false edge and its breaks.
        // Join only reachable contributors: the post-body state is not an
        // exit (it re-enters the condition), while a move on a break path
        // remains visible after the loop (RUE-1293).
        let mut exit_moves = moves_after_condition;
        if cond_result.continues
            && let Some(break_moves) = &break_moves
        {
            exit_moves = union_move_maps(&exit_moves, break_moves);
        }
        Ok(WhileLoopPass {
            cond_result,
            cond_divergence,
            body_result,
            body_divergence,
            edges: LoopPassEdges {
                backedge,
                exit: Some(exit_moves),
            },
        })
    }

    /// Analyze an infinite loop.
    fn analyze_infinite_loop(
        &mut self,
        air: &mut Air,
        body: InstRef,
        iter_borrow: Option<Spur>,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        // Infinite loop: `loop { body }` - type `()` if the body contains a
        // break targeting this loop (the loop can exit), `!` otherwise
        // (spec 4.8:17 / 4.8:21).
        let (node, entry, head) = self.enter_loop_head(body, ctx);
        let pass = self.run_loop_pass(node, |this| {
            this.analyze_infinite_loop_pass(air, body, iter_borrow, ctx)
        })?;
        // Loop classification is purely syntactic (spec 4.8:21): a loop
        // containing a targeting `break` is unit-typed even when that break
        // is unreachable.
        let has_break = pass.has_break;
        // `has_break` is syntactic and controls the loop's static type even
        // for an unreachable break (4.8:21). Only a reachable break snapshot
        // makes this loop continue to its enclosing context; an inner loop
        // whose reachable paths all return must not create an outer phantom
        // back edge (RUE-1615). Reachability does not depend on the move
        // state, so every pass agrees on it.
        let has_reachable_break = pass.edges.exit.is_some();

        // The loop discards its body's result value on every iteration;
        // discarding a value that carries a linear value would implicitly
        // drop it (RUE-176).
        self.reject_discarded_linear_value(pass.body_result.ty, body)?;

        // An infinite loop's only exits are its breaks, so the union of the
        // at-break states, read at the loop-head state, IS the exit ownership
        // state (RUE-1293, RUE-2354; formal core §5.7, (Loop-Break)). A
        // breakless loop is `!`-typed and the code after it unreachable; its
        // state is left as the fall-through, which nothing can observe.
        let exit_moves =
            self.settle_loop_head(node, air, ctx, entry, head, pass.edges, |this, air, ctx| {
                Ok(this
                    .analyze_infinite_loop_pass(air, body, iter_borrow, ctx)?
                    .edges)
            })?;
        if let Some(exit_moves) = exit_moves {
            ctx.ownership.moved_vars = exit_moves;
        }

        let InfiniteLoopPass {
            body_result,
            body_divergence,
            ..
        } = pass;
        let loop_ty = if has_break { Type::UNIT } else { Type::NEVER };
        let air_ref = air.add_inst(AirInst {
            data: AirInstData::InfiniteLoop {
                body: body_result.air_ref,
            },
            ty: loop_ty,
            span,
        });
        let mut loop_divergence = body_divergence;
        if !has_reachable_break && (body_result.continues || loop_divergence.is_empty()) {
            // A continuing body reaches the loop back-edge, which is an
            // ordinary non-panic divergence even when another body path
            // explicitly panics. A body with only exempt panic provenance
            // retains that provenance and does not acquire a generic edge.
            loop_divergence.insert(DivergenceKind::Other);
        }
        ctx.divergence_kinds = loop_divergence;
        Ok(AnalysisResult::with_continues(
            air_ref,
            loop_ty,
            has_reachable_break,
        ))
    }

    /// One pass over an infinite loop's body, starting from the move state in
    /// `ctx` (the entry state on the pass whose AIR is kept, a loop-head
    /// state on a recheck).
    fn analyze_infinite_loop_pass(
        &mut self,
        air: &mut Air,
        body: InstRef,
        iter_borrow: Option<Spur>,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<InfiniteLoopPass> {
        ctx.push_scope();
        ctx.loop_depth += 1;
        ctx.ownership
            .loop_break_stack
            .push(LoopEdgeStates::entered_at(ctx.scope_stack.len() - 1));
        // A `for` over a named variable borrows it (shared) for the body's
        // duration (spec 4.8:26, RUE-233): record the borrow so a mutation of
        // the iterated collection inside the body is rejected (E0428).
        if let Some(var) = iter_borrow {
            ctx.ownership.iter_borrows.push(var);
        }
        let boundary = ctx.ownership.enter_full_expression();
        let body_result = self.analyze_inst(air, body, ctx);
        ctx.ownership.exit_full_expression(boundary);
        let body_result = body_result?;
        let body_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        if iter_borrow.is_some() {
            ctx.ownership.iter_borrows.pop();
        }
        ctx.loop_depth -= 1;
        // pop_scope replays this scope's RUE-522 restoration onto the
        // break-site snapshots still on the stack (see analyze_while_loop_pass).
        ctx.pop_scope();
        let edge_record = ctx.ownership.loop_break_stack.pop().unwrap_or_default();
        let has_break = edge_record.broke;
        let (break_moves, continue_moves) = edge_record.merged_moves();
        // A break-only body has no path back to the loop head. Its move state
        // belongs exclusively to the exit join, not to a phantom iteration
        // (RUE-1615). Explicit continue edges remain real back edges even when
        // every other body path diverges.
        let backedge = reachable_backedge_moves(
            body_result.continues,
            &ctx.ownership.moved_vars,
            continue_moves,
        );
        Ok(InfiniteLoopPass {
            body_result,
            body_divergence,
            has_break,
            edges: LoopPassEdges {
                backedge,
                exit: break_moves,
            },
        })
    }

    /// Compute a loop's loop-head state and return the exit state read at it
    /// (spec 3.8:79 / 3.8:80; formal core §5.7, `head(Σ, e)` and
    /// (Loop-Break)).
    ///
    /// The head state is the entry state joined with the states at the
    /// body's reachable back edges, to a fixpoint: a value an earlier
    /// iteration moved and did not restore is moved at the head of every
    /// later one. `first` is the edges of the pass the caller already ran
    /// from `head` — the entry state, or a lower bound of the loop-head state
    /// (see [`Self::enter_loop_head`]) — and whose AIR it keeps. While the
    /// head keeps growing, the loop is re-analysed from it by `pass` against
    /// a scratch fork of `ctx` and a rolled-back `Air`. Such a pass exists
    /// for its checks and its edges only: a use of a value moved by a
    /// previous iteration errors there, and its exit states are the loop's,
    /// because a `break` taken on a later iteration sees the moves earlier
    /// iterations made (RUE-2354). A loop whose back edge adds nothing to
    /// the state its first pass started from — the common case — takes no
    /// further pass.
    ///
    /// Terminates: each step joins the head with a back-edge state, which
    /// only adds moved paths or clears must-move facts, over the finitely
    /// many paths the head tracks. Records the settled head for `node`.
    #[allow(clippy::too_many_arguments)]
    fn settle_loop_head<'a>(
        &mut self,
        node: usize,
        air: &mut Air,
        ctx: &mut AnalysisContext<'a>,
        entry: AHashMap<Spur, VariableMoveState>,
        mut head: AHashMap<Spur, VariableMoveState>,
        first: LoopPassEdges,
        mut pass: impl FnMut(
            &mut Self,
            &mut Air,
            &mut AnalysisContext<'a>,
        ) -> CompileResult<LoopPassEdges>,
    ) -> CompileResult<Option<AHashMap<Spur, VariableMoveState>>> {
        let first_exit = first.exit.clone();
        let mut edges = first;
        let mut rechecks = 0usize;
        while let Some(backedge) = &edges.backedge {
            let next = union_move_maps(&head, backedge);
            if next == head {
                break;
            }
            head = next;
            rechecks += 1;
            // Every step that changes the head adds a moved path or clears
            // a must-move fact, at most two per tracked path.
            let bound = 2 * tracked_move_paths(&head) + 1;
            if rechecks > bound {
                return Err(CompileError::without_span(ErrorKind::InternalError(
                    format!("loop-head state did not settle within {bound} rechecks"),
                )));
            }
            let checkpoint = air.checkpoint();
            let mut scratch_ctx = ctx.fork_for_loop_recheck();
            scratch_ctx.ownership.moved_vars = head.clone();
            let recovered_before = self.body_analysis_recovered_errors_mut().len();
            self.loop_recheck_depth += 1;
            let result = self.run_loop_pass(node, |this| pass(this, air, &mut scratch_ctx));
            self.loop_recheck_depth -= 1;
            air.rollback(checkpoint);
            for error in &mut self.body_analysis_recovered_errors_mut()[recovered_before..] {
                *error = with_previous_iteration_note(error.clone());
            }
            edges = result.map_err(with_previous_iteration_note)?;
            // The pass's own edges are in `edges`, but a `break` or
            // `continue` in a while condition targets an ENCLOSING loop, and
            // the recheck recorded its later-iteration state on that loop's
            // record in the fork. Carry those records back, or the enclosing
            // loop's exit and back-edge joins would see only the edge's
            // first-iteration state (RUE-2354).
            let rechecked_edges = std::mem::take(&mut scratch_ctx.ownership.loop_break_stack);
            if rechecked_edges.len() != ctx.ownership.loop_break_stack.len() {
                return Err(CompileError::without_span(ErrorKind::InternalError(
                    "a loop recheck changed the enclosing loop stack's depth".to_string(),
                )));
            }
            for (edges, rechecked) in ctx
                .ownership
                .loop_break_stack
                .iter_mut()
                .zip(rechecked_edges)
            {
                edges.absorb(rechecked);
            }
        }
        if rechecks > 0
            && self.loop_recheck_depth == 0
            && let Some(exit) = &edges.exit
        {
            record_later_iteration_exit_moves(
                &mut self.later_iteration_exit_moves,
                first_exit.as_ref(),
                exit,
            );
        }
        self.loop_head_hints.record(node, entry, head);
        Ok(edges.exit)
    }

    /// Note on a use-after-move error that its move is left unrestored by a
    /// loop's later-iteration exit (see `record_later_iteration_exit_moves`).
    pub(crate) fn note_later_iteration_exit(&self, error: CompileError) -> CompileError {
        if self.later_iteration_exit_moves.is_empty() {
            error
        } else {
            with_later_iteration_exit_note(&self.later_iteration_exit_moves, error)
        }
    }

    /// Start a loop's analysis: its node in the loop nest's settled heads,
    /// its entry state, and the state its first pass starts from. That is
    /// the entry state, unless an earlier pass of an enclosing loop settled
    /// this loop from an entry at or below this one; then it is that head
    /// joined with the entry, a lower bound of this loop-head state, and
    /// `ctx` is moved to it. A loop is revisited only by a non-first pass of
    /// its parent, and every such pass is a recheck whose AIR is discarded,
    /// so the kept AIR always comes from a pass at the entry state.
    fn enter_loop_head(
        &mut self,
        body: InstRef,
        ctx: &mut AnalysisContext,
    ) -> (
        usize,
        AHashMap<Spur, VariableMoveState>,
        AHashMap<Spur, VariableMoveState>,
    ) {
        // The RIR's address names it only while it is alive. That holds for
        // the whole nest: the body's RIR (and any inlined accessor's) outlives
        // the analysis of the outermost loop, and the hints are cleared when
        // the next outermost loop starts.
        let rir = std::ptr::from_ref(self.body_rir_ref()) as usize;
        let node = self.loop_head_hints.enter((body, rir));
        let entry = ctx.ownership.moved_vars.clone();
        let head = match self.loop_head_hints.seed(node, &entry) {
            Some(seed) => {
                ctx.ownership.moved_vars = seed.clone();
                seed
            }
            None => entry.clone(),
        };
        (node, entry, head)
    }

    /// Run one pass over the body of the loop at `node`, numbering the loops
    /// it analyses as that node's children.
    fn run_loop_pass<T>(
        &mut self,
        node: usize,
        pass: impl FnOnce(&mut Self) -> CompileResult<T>,
    ) -> CompileResult<T> {
        self.loop_head_hints.begin_pass(node);
        #[cfg(test)]
        LOOP_PASSES.with(|passes| passes.set(passes.get() + 1));
        let result = pass(self);
        self.loop_head_hints.end_pass();
        result
    }

    /// Validate an integer pattern literal against the scrutinee type and
    /// return the value it compares as at runtime (the scrutinee-typed value,
    /// held as an i64 bit pattern).
    ///
    /// Mirrors the `let`-binding literal checks (RUE-74): out-of-range
    /// literals are E0800 (`LiteralOutOfRange`) and negative literals on
    /// unsigned scrutinees are E0801 (`CannotNegate`) instead of
    /// silently wrapping into a different (or unmatchable) value.
    fn check_pattern_int(
        &self,
        value: u64,
        negative: bool,
        scrutinee_type: Type,
        span: Span,
    ) -> CompileResult<i64> {
        let ty_name = self.format_type_name(scrutinee_type);
        if negative && scrutinee_type.is_unsigned() {
            return Err(
                CompileError::new(ErrorKind::CannotNegate(ty_name), span).with_note(
                    "unsigned values are never negative, so this pattern could never match",
                ),
            );
        }
        let denoted = pattern_int_denoted(value, negative);
        if !scrutinee_type
            .integer_semantics()
            .is_some_and(|integer| integer.fits_i128(denoted))
        {
            return Err(CompileError::new(
                ErrorKind::LiteralOutOfRange {
                    value: denoted,
                    ty: ty_name,
                },
                span,
            ));
        }
        Ok(denoted as i64)
    }

    /// Emit unreachable-pattern warnings (spec 4.7:20) for a `match` that the
    /// comptime-selection path is about to prune to its single selected arm.
    /// Pruning returns that arm's body without running the normal per-arm loop
    /// in [`Self::analyze_match`], which is where these warnings are otherwise
    /// produced; without this a comptime-specialized match silently accepts
    /// unreachable arms that a structurally identical ordinary match rejects
    /// (RUE-555). Only the wildcard / integer / boolean pattern shapes a
    /// prunable match can contain are inspected — an enum pattern makes the
    /// match non-prunable, so it takes the normal path — and no arm *body* is
    /// analyzed, honoring 4.14:19. `scrutinee_type` is the HM-resolved type,
    /// used only to canonicalize integer patterns for duplicate detection;
    /// every pattern was already range-checked by the caller, so the
    /// `check_pattern_int` below never errors here.
    ///
    /// The warning shapes and messages mirror the normal per-arm loop exactly,
    /// so a pruned match and an ordinary match report identical diagnostics.
    fn warn_unreachable_pruned_arms<'r>(
        &self,
        arms: impl Iterator<Item = (RirPatternView<'r>, InstRef)>,
        scrutinee_type: Type,
        ctx: &mut AnalysisContext,
    ) {
        let mut wildcard_span: Option<Span> = None;
        let mut bool_true_span: Option<Span> = None;
        let mut bool_false_span: Option<Span> = None;
        let mut seen_ints: AHashMap<i64, Span> = AHashMap::new();
        for (pattern, _) in arms {
            let pattern_span = pattern.span();

            // Any arm after a wildcard is unreachable.
            if let Some(first_wildcard_span) = wildcard_span {
                let pat_str = match &pattern {
                    RirPatternView::Wildcard(_) => "_".to_string(),
                    RirPatternView::Int {
                        value, negative, ..
                    } => {
                        if *negative {
                            format!("-{}", value)
                        } else {
                            value.to_string()
                        }
                    }
                    RirPatternView::Bool(b, _) => b.to_string(),
                    RirPatternView::Path {
                        type_name, variant, ..
                    } => format!(
                        "{}.{}",
                        self.body_interner().resolve(&*type_name),
                        self.body_interner().resolve(&*variant)
                    ),
                    // A struct pattern's match is never prunable (its
                    // scrutinee is a struct), so this spelling is nominal.
                    RirPatternView::Struct { fields, .. } => format!(
                        "{{ {} }}",
                        fields
                            .values()
                            .map(|field| self.body_interner().resolve(&field).to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                };
                ctx.warnings.push(
                    CompileWarning::new(WarningKind::UnreachablePattern(pat_str), pattern_span)
                        .with_label("previous wildcard pattern here", first_wildcard_span)
                        .with_note(
                            "this pattern will never be matched because the wildcard pattern above matches everything",
                        ),
                );
                continue;
            }

            match &pattern {
                RirPatternView::Wildcard(_) => {
                    // A `_` after both booleans are already covered is
                    // unreachable. An integer scrutinee is never fully covered
                    // by literals, and enum patterns can't reach this path.
                    if scrutinee_type == Type::BOOL
                        && bool_true_span.is_some()
                        && bool_false_span.is_some()
                    {
                        ctx.warnings.push(
                            CompileWarning::new(
                                WarningKind::UnreachablePattern("_".to_string()),
                                pattern_span,
                            )
                            .with_note(
                                "this pattern will never be matched because the arms above already cover every possible value",
                            ),
                        );
                    }
                    wildcard_span = Some(pattern_span);
                }
                RirPatternView::Int {
                    value, negative, ..
                } => {
                    // Every pattern already passed the caller's range check, so
                    // this only recomputes the canonical value for dedup.
                    let Ok(n) =
                        self.check_pattern_int(*value, *negative, scrutinee_type, pattern_span)
                    else {
                        continue;
                    };
                    if let Some(first_span) = seen_ints.get(&n) {
                        let pat_str = if *negative {
                            format!("-{}", value)
                        } else {
                            value.to_string()
                        };
                        ctx.warnings.push(
                            CompileWarning::new(
                                WarningKind::UnreachablePattern(pat_str),
                                pattern_span,
                            )
                            .with_label("first occurrence of this pattern", *first_span)
                            .with_note(
                                "this pattern will never be matched because an earlier arm already matches the same value",
                            ),
                        );
                    } else {
                        seen_ints.insert(n, pattern_span);
                    }
                }
                RirPatternView::Bool(b, _) => {
                    let first_span_opt = if *b {
                        &mut bool_true_span
                    } else {
                        &mut bool_false_span
                    };
                    if let Some(first_span) = *first_span_opt {
                        ctx.warnings.push(
                            CompileWarning::new(
                                WarningKind::UnreachablePattern(b.to_string()),
                                pattern_span,
                            )
                            .with_label("first occurrence of this pattern", first_span)
                            .with_note(
                                "this pattern will never be matched because an earlier arm already matches the same value",
                            ),
                        );
                    } else {
                        *first_span_opt = Some(pattern_span);
                    }
                }
                // Enum and struct patterns can't appear in a prunable match
                // (they set `prunable = false` in the caller), so there's
                // nothing to do.
                RirPatternView::Path { .. } | RirPatternView::Struct { .. } => {}
            }
        }
    }

    /// The type a diverging (`!`-typed) `match` scrutinee coerces to: the one
    /// its first typed pattern asks for. An integer literal pattern takes the
    /// literal default `i32` (3.1:14), `true`/`false` ask for `bool`, a
    /// variant path for its enum, and a struct pattern for its struct. Arms of
    /// only wildcards ask for nothing, and the scrutinee stays `!`.
    ///
    /// The integer case picks the literal default on purpose: no arm fixes a
    /// width, so the patterns are checked as they would be against an
    /// unannotated integer scrutinee, and a pattern outside `i32` is E0800.
    /// This is a sema-side reading of the patterns, not a second inference:
    /// the scrutinee never produces a value, so the choice only decides how
    /// the dead arms are checked.
    fn diverging_scrutinee_type(
        &mut self,
        arms: &rue_rir::RirMatchArmsRange,
        expected_enum: Option<Type>,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<Option<Type>> {
        enum Asked {
            Int,
            Bool,
            Enum,
            Struct(rue_rir::RirTypeSyntaxRef),
        }
        let asked = self
            .body_rir_ref()
            .match_arms(arms)
            .iter()
            .find_map(|(pattern, _)| match pattern {
                RirPatternView::Wildcard(_) => None,
                RirPatternView::Int { .. } => Some(Asked::Int),
                RirPatternView::Bool(..) => Some(Asked::Bool),
                RirPatternView::Path { .. } => Some(Asked::Enum),
                RirPatternView::Struct { ty, .. } => Some(Asked::Struct(ty)),
            });
        Ok(match asked {
            None => None,
            Some(Asked::Int) => Some(Type::I32),
            Some(Asked::Bool) => Some(Type::BOOL),
            Some(Asked::Enum) => expected_enum,
            Some(Asked::Struct(ty)) => Some(self.resolve_rir_type_with_ctx(ty, span, ctx)?),
        })
    }

    /// Analyze a match expression.
    fn analyze_match(
        &mut self,
        air: &mut Air,
        match_inst: InstRef,
        scrutinee: InstRef,
        arms: &rue_rir::RirMatchArmsRange,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        let prior_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        // Comptime-known arm selection (RUE-191, spec 4.14:19): inside a body
        // with comptime value parameters in scope, a `match` whose scrutinee
        // is compile-time evaluable selects its arm during analysis — only
        // the matching arm's body is analyzed and emitted, exactly like
        // comptime-known `if` conditions (analyze_branch above). This is what
        // lets comptime recursion written with `match` terminate instead of
        // hitting the specialization depth cap, and keeps statically-dead
        // arms from being analyzed (they may only be legal for other
        // specializations). Rue match arms have no guards, so whether a
        // pattern matches is decidable from the pattern alone. Any
        // pattern/value shape this selection doesn't understand (enum
        // patterns, mismatched pattern types) falls back to analyzing all
        // arms, as does a comptime value no arm matches (the normal path
        // then reports non-exhaustiveness).
        if let Some(crate::sema::ComptimeSelection::Match { arm: selected_arm }) =
            ctx.comptime_selections.get(&match_inst)
            && let Some(selected) =
                crate::sema::comptime::prunable_match_body(self.body_rir_ref(), arms, *selected_arm)
        {
            // These scans only read pattern shapes, so they iterate the
            // borrowed RIR view; nothing here needs the owned patterns the
            // old per-arm materialization allocated (RUE-1661).
            let arm_views = self.body_rir_ref().match_arms(arms);
            // Pattern *legality* is independent of arm *selection*.
            // Spec 4.14:19 exempts only the analysis of unselected arm
            // *bodies* (and reaffirms exhaustiveness) — it does NOT
            // exempt the per-pattern legality rules of 4.7. So before
            // pruning we still range-check every integer pattern
            // against the scrutinee's declared type, exactly as the
            // normal path below does via check_pattern_int: E0800 for
            // an out-of-range literal (4.7:23) and E0801 for a negative
            // pattern on an unsigned scrutinee (4.7:24). The comptime
            // value substituted for the scrutinee mistypes as i32 at
            // AIR emission (a known limitation), so we take the
            // scrutinee's true type from Hindley-Milner inference
            // (RUE-215).
            let scrutinee_type = Self::get_resolved_type(ctx, scrutinee, span, "match scrutinee")?;
            // Validate every scalar pattern before pruning. The selected
            // body is exempt from analysis, but a malformed later pattern
            // remains a source error (for example `0 => ..., true => ...`
            // on an integer scrutinee).
            for (pattern, _) in arm_views.iter() {
                match &pattern {
                    RirPatternView::Int {
                        value: magnitude,
                        negative,
                        ..
                    } if scrutinee_type.is_integer() => {
                        self.check_pattern_int(
                            *magnitude,
                            *negative,
                            scrutinee_type,
                            pattern.span(),
                        )?;
                    }
                    RirPatternView::Int { .. } => {
                        return Err(CompileError::new(
                            ErrorKind::TypeMismatch {
                                expected: self.format_type_name(scrutinee_type),
                                found: "integer".to_string(),
                            },
                            pattern.span(),
                        ));
                    }
                    RirPatternView::Bool(_, _) if scrutinee_type != Type::BOOL => {
                        return Err(CompileError::new(
                            ErrorKind::TypeMismatch {
                                expected: self.format_type_name(scrutinee_type),
                                found: "bool".to_string(),
                            },
                            pattern.span(),
                        ));
                    }
                    _ => {}
                }
            }
            // Unreachable-pattern diagnostics (spec 4.7:20) are a
            // property of the pattern *set*, not of which arm the
            // comptime value selects, so they must still fire even
            // though we prune to a single body below (RUE-555). The
            // normal per-arm loop that would otherwise emit them is
            // skipped by the early return, so run them here. Only
            // pattern shapes are inspected — no arm body is analyzed,
            // honoring 4.14:19.
            self.warn_unreachable_pruned_arms(arm_views.iter(), scrutinee_type, ctx);
            ctx.push_scope();
            let boundary = ctx.ownership.enter_full_expression();
            let result = self.analyze_join_arm(air, match_inst, selected, ctx);
            let loans = ctx.ownership.nested_expression_loans(&boundary);
            ctx.ownership.exit_full_expression(boundary);
            let result = result?;
            let selected_divergence = ctx.divergence_kinds;
            ctx.pop_scope();
            ctx.divergence_kinds = prior_divergence.union(selected_divergence);
            // The selected arm is this `match`'s value, so loans
            // surviving its tail belong to the enclosing full
            // expression (RUE-1678).
            self.readmit_arm_accessor_loans(ctx, loans, result.continues)?;
            return Ok(result);
        }

        // Derive the expected scrutinee type from the arm patterns, so a
        // fallible-intrinsic scrutinee can validate the pattern's `Option(T)`
        // against its exact registry-installed result (`match @read_line() {
        // Option::Some(l) => .., Option::None => .. }`, RUE-6). Context does not
        // select the intrinsic nominal. Resolution errors are ignored — pattern
        // legality is checked on the normal path below.
        // Only the path patterns' type names (Copy symbols) feed this probe,
        // so collect exactly those instead of cloning every arm's pattern
        // (RUE-1661). The resolver needs `&mut self`, so the RIR view cannot
        // stay borrowed across it.
        let path_pattern_type_names = self
            .body_rir_ref()
            .match_arms(arms)
            .iter()
            .filter_map(|(pattern, _)| match pattern {
                RirPatternView::Path { type_name, .. } => Some(type_name),
                _ => None,
            })
            .collect::<Vec<_>>();
        let expected_scrutinee = path_pattern_type_names.into_iter().find_map(|type_name| {
            self.resolve_type_with_ctx(type_name, span, ctx)
                .ok()
                .filter(|ty| ty.is_enum())
        });
        // Analyze the scrutinee under only the pattern-derived contract. The
        // match expression's own result expectation belongs to its arms.
        let boundary = ctx.ownership.enter_full_expression();
        let scrutinee_result = ctx.with_expected_type(expected_scrutinee, |ctx| {
            self.analyze_inst(air, scrutinee, ctx)
        });
        ctx.ownership.exit_full_expression(boundary);
        let scrutinee_result = scrutinee_result?;
        let scrutinee_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        // A diverging scrutinee (`match return 6 { 0 => .., _ => .. }`) has
        // type `!`, which coerces to the type the patterns ask for (spec
        // 3.4:4). Check the arms against that type, so the patterns and arm
        // bodies are analyzed as they would be for a value of that type.
        let scrutinee_type = if scrutinee_result.ty.is_never() {
            self.diverging_scrutinee_type(arms, expected_scrutinee, span, ctx)?
                .unwrap_or(Type::NEVER)
        } else {
            scrutinee_result.ty
        };
        let reachable_edges_after_scrutinee = ctx.ownership.loop_break_stack.clone();

        // Validate that we can match on this type: integers, booleans, enums,
        // and — when some arm is a struct pattern (4.7:42, RUE-2175) — the
        // struct that pattern destructures. A struct scrutinee with no struct
        // pattern to bind it stays what it always was, an invalid match type.
        let has_struct_pattern_arm = self
            .body_rir_ref()
            .match_arms(arms)
            .iter()
            .any(|(pattern, _)| matches!(pattern, RirPatternView::Struct { .. }));
        let matchable = scrutinee_type.coerces_into(|ty| {
            ty.is_integer()
                || *ty == Type::BOOL
                || ty.is_enum()
                || (ty.is_struct() && has_struct_pattern_arm)
        });
        if !matchable {
            return Err(CompileError::new(
                ErrorKind::InvalidMatchType(self.format_type_name(scrutinee_type)),
                span,
            ));
        }

        // The one owned materialization this match needs (RUE-1661): the
        // per-arm loop below alternates pattern reads with `analyze_inst`
        // calls that take `&mut self`, so the patterns must outlive the RIR
        // borrow, and AIR lowering consumes their owned binding lists.
        let arms = self
            .body_rir_ref()
            .match_arms(arms)
            .iter()
            .map(|(pattern, body)| (pattern.to_owned(), body))
            .collect::<Vec<_>>();
        // An empty match is only legal on a zero-variant (uninhabited) enum,
        // where zero arms vacuously satisfy exhaustiveness because the type
        // has no values (spec 4.7:26, RUE-169). The match can never be
        // reached with a value, so its type is `!` (spec 4.7:27).
        if arms.is_empty() {
            let is_uninhabited_enum = match scrutinee_type.try_kind() {
                Some(TypeKind::Enum(id)) => self.body_type_pool().enum_def(id).variant_count() == 0,
                _ => false,
            };
            if !is_uninhabited_enum {
                return Err(CompileError::new(ErrorKind::EmptyMatch, span));
            }
            let air_ref = air.add_match(scrutinee_result.air_ref, &[], Type::NEVER, span)?;
            return Ok(AnalysisResult::diverged(air_ref, Type::NEVER));
        }

        // An arm may decompose a payload position with a nested variant
        // pattern (RUE-2053), in any number of positions (RUE-2080). The arms
        // that match such a variant form a group compiled to a decision tree
        // over that variant's payload occurrences. Which variants have a group
        // is read from pattern syntax before any arm is analyzed, because the
        // arm that introduces the nesting may come after an arm that merely
        // binds that payload.
        let arm_patterns: Vec<&RirPattern> = arms.iter().map(|(pattern, _)| pattern).collect();
        let decomposed = decomposed_variants(&arm_patterns);
        let mut groups: Vec<VariantGroup> = Vec::new();

        // Track patterns for exhaustiveness checking and duplicate detection
        let mut wildcard_span: Option<Span> = None;
        let mut wildcard_arm_index: Option<usize> = None;
        // A struct pattern arm (4.7:42) is irrefutable like `_`: every arm
        // after it is unreachable, and it makes the match exhaustive. The
        // first irrefutable arm of either kind is the one a later arm's
        // warning points at, with the wording for its kind.
        let mut first_irrefutable: Option<(Span, &'static str, &'static str)> = None;
        let mut wildcard_outer_uncovered = false;
        let mut bool_true_span: Option<Span> = None;
        let mut bool_false_span: Option<Span> = None;
        let mut seen_ints: AHashMap<i64, Span> = AHashMap::new();
        // Maps each covered enum-variant index to the span of its first arm, so a
        // second arm matching the same variant can be reported as unreachable
        // (mirroring seen_ints / bool_*_span). The map's len() still drives the
        // exhaustiveness check below, identically to the former HashSet.
        let mut covered_variants: AHashMap<u32, Span> = AHashMap::new();
        let mut pattern_enum_id: Option<crate::types::EnumId> = None;

        // Analyze each arm (each arm gets its own scope)
        let mut air_arms: Vec<RootArm> = Vec::new();
        let mut arm_bodies: Vec<AirRef> = Vec::with_capacity(arms.len());
        let mut result_type: Option<Type> = None;
        let mut result_continues: Option<bool> = None;
        let mut arm_divergence_kinds: Vec<DivergenceKinds> = Vec::with_capacity(arms.len());

        // Move state before any arm runs (after the scrutinee, whose moves
        // happen on every path). Arms are alternatives, not a sequence:
        // each is analyzed from this state and the per-arm results are
        // merged after the loop (see merge_arm_moves).
        let moves_before_arms = ctx.ownership.moved_vars.clone();
        let mut arm_move_states = Vec::with_capacity(arms.len());
        // Accessor loans harvested from each arm before its nested
        // full-expression boundary closed. Arms are alternatives, so these are
        // readmitted only once every arm has been analyzed (RUE-1678).
        let mut arm_accessor_loans = Vec::with_capacity(arms.len());

        for (arm_index, (pattern, body)) in arms.iter().enumerate() {
            let pattern_span = pattern.span();

            // If we've seen an irrefutable pattern — a wildcard, or a struct
            // pattern (4.7:42) — everything after is unreachable (4.7:18).
            if let Some((first_irrefutable_span, label, note)) = first_irrefutable {
                let pat_str = match &pattern {
                    RirPattern::Wildcard(_) => "_".to_string(),
                    RirPattern::Int {
                        value, negative, ..
                    } => {
                        if *negative {
                            format!("-{}", value)
                        } else {
                            value.to_string()
                        }
                    }
                    RirPattern::Bool(b, _) => b.to_string(),
                    RirPattern::Path {
                        type_name, variant, ..
                    } => {
                        format!(
                            "{}.{}",
                            self.body_interner().resolve(&*type_name),
                            self.body_interner().resolve(&*variant)
                        )
                    }
                    RirPattern::Struct { ty, fields, .. } => {
                        self.spell_struct_pattern(*ty, fields, pattern_span, ctx)
                    }
                };
                ctx.warnings.push(
                    CompileWarning::new(WarningKind::UnreachablePattern(pat_str), pattern_span)
                        .with_label(label, first_irrefutable_span)
                        .with_note(note),
                );
            }

            // Validate pattern against scrutinee type and check for duplicates
            match &pattern {
                RirPattern::Wildcard(_) => {
                    // A `_` arm after the preceding arms already cover every
                    // value (both bools, or every enum variant) is unreachable
                    // (spec 4.7:17 / 4.7:20, RUE-168).
                    if wildcard_span.is_none() {
                        let fully_covered = if scrutinee_type == Type::BOOL {
                            bool_true_span.is_some() && bool_false_span.is_some()
                        } else if let Some(enum_id) = pattern_enum_id {
                            let def = self.body_type_pool().enum_def(enum_id);
                            let external_non_exhaustive =
                                def.is_non_exhaustive && def.file_id != ctx.current_file_id;
                            !external_non_exhaustive
                                && covered_variants.len() == def.variant_count()
                        } else {
                            false
                        };
                        if fully_covered && decomposed.is_empty() {
                            ctx.warnings.push(
                                CompileWarning::new(
                                    WarningKind::UnreachablePattern("_".to_string()),
                                    pattern_span,
                                )
                                .with_note(
                                    "this pattern will never be matched because the arms above already cover every possible value",
                                ),
                            );
                        }
                        if !decomposed.is_empty() {
                            wildcard_outer_uncovered = match pattern_enum_id.or_else(|| {
                                scrutinee_type.try_kind().and_then(|kind| match kind {
                                    TypeKind::Enum(id) => Some(id),
                                    _ => None,
                                })
                            }) {
                                Some(enum_id) => {
                                    let def = self.body_type_pool().enum_def(enum_id);
                                    let external_non_exhaustive =
                                        def.is_non_exhaustive && def.file_id != ctx.current_file_id;
                                    external_non_exhaustive
                                        || covered_variants.len() < def.variant_count()
                                }
                                None => true,
                            };
                        }
                        wildcard_span = Some(pattern_span);
                        wildcard_arm_index = Some(arm_index);
                    }
                    first_irrefutable.get_or_insert((
                        pattern_span,
                        "previous wildcard pattern here",
                        "this pattern will never be matched because the wildcard pattern above matches everything",
                    ));
                }
                RirPattern::Int {
                    value, negative, ..
                } => {
                    if !scrutinee_type.is_integer() {
                        return Err(CompileError::new(
                            ErrorKind::TypeMismatch {
                                expected: self.format_type_name(scrutinee_type),
                                found: "integer".to_string(),
                            },
                            pattern_span,
                        ));
                    }
                    // Range-check the literal against the scrutinee type
                    // (E0800/E0801, like `let` bindings) and get the value it
                    // compares as at runtime. Previously the literal wrapped to
                    // i64 untyped, so e.g. `4294967296` on a u32 scrutinee
                    // truncated and matched 0 (RUE-74).
                    let n =
                        self.check_pattern_int(*value, *negative, scrutinee_type, pattern_span)?;
                    // Check for duplicate integer pattern
                    if let Some(first_span) = seen_ints.get(&n) {
                        if wildcard_span.is_none() {
                            let pat_str = if *negative {
                                format!("-{}", value)
                            } else {
                                value.to_string()
                            };
                            ctx.warnings.push(
                                CompileWarning::new(
                                    WarningKind::UnreachablePattern(pat_str),
                                    pattern_span,
                                )
                                .with_label("first occurrence of this pattern", *first_span)
                                .with_note(
                                    "this pattern will never be matched because an earlier arm already matches the same value",
                                ),
                            );
                        }
                    } else {
                        seen_ints.insert(n, pattern_span);
                    }
                }
                RirPattern::Bool(b, _) => {
                    if scrutinee_type != Type::BOOL {
                        return Err(CompileError::new(
                            ErrorKind::TypeMismatch {
                                expected: self.format_type_name(scrutinee_type),
                                found: "bool".to_string(),
                            },
                            pattern_span,
                        ));
                    }
                    // Check for duplicate boolean pattern
                    let (first_span_opt, is_true) = if *b {
                        (&mut bool_true_span, true)
                    } else {
                        (&mut bool_false_span, false)
                    };
                    if let Some(first_span) = *first_span_opt {
                        if wildcard_span.is_none() {
                            ctx.warnings.push(
                                CompileWarning::new(
                                    WarningKind::UnreachablePattern(is_true.to_string()),
                                    pattern_span,
                                )
                                .with_label("first occurrence of this pattern", first_span)
                                .with_note(
                                    "this pattern will never be matched because an earlier arm already matches the same value",
                                ),
                            );
                        }
                    } else {
                        *first_span_opt = Some(pattern_span);
                    }
                }
                // A variant pattern's legality is checked level by level as it
                // is placed, immediately below.
                RirPattern::Path { .. } => {}
                // A struct pattern's head and field list are checked when it
                // is placed, immediately below. It is irrefutable (4.7:42).
                RirPattern::Struct { .. } => {
                    first_irrefutable.get_or_insert((
                        pattern_span,
                        "previous struct pattern here",
                        "this pattern will never be matched because the struct pattern above matches every value",
                    ));
                }
            }

            // A variant pattern is placed in the match's dispatch: at the
            // match's own arm list, or — when this or another arm decomposes
            // one of the variant's payload positions (RUE-2080) — in that
            // variant's group. The walk validates every level it passes
            // through.
            let placement = match &pattern {
                RirPattern::Struct { .. } => {
                    let mut levels = Vec::new();
                    self.resolve_struct_pattern_level(
                        pattern,
                        scrutinee_result.air_ref,
                        scrutinee_type,
                        ctx,
                        &mut levels,
                    )?;
                    Some(ArmPlacement {
                        levels,
                        group: None,
                        fields: Vec::new(),
                    })
                }
                RirPattern::Path { .. } => {
                    let placement = self.place_match_arm(
                        air,
                        pattern,
                        scrutinee_result.air_ref,
                        scrutinee_type,
                        &decomposed,
                        &mut groups,
                        &mut air_arms,
                        ctx,
                    )?;
                    let (enum_id, root_variant) = placement.levels[0]
                        .variant()
                        .expect("a placed variant pattern's first level tests its variant");
                    pattern_enum_id = Some(enum_id);
                    // The outermost variant is covered by this arm's group,
                    // whether or not the arm discriminates its payload further.
                    // A second arm naming a variant that no arm discriminates
                    // further is unreachable, exactly as a repeated integer or
                    // boolean pattern is; when the variant *is* discriminated,
                    // reachability is decided over the group's matrix instead.
                    if let Some(first_span) = covered_variants.get(&root_variant)
                        && placement.group.is_none()
                        && wildcard_span.is_none()
                    {
                        let pat_str = match &pattern {
                            RirPattern::Path {
                                type_name, variant, ..
                            } => format!(
                                "{}.{}",
                                self.body_interner().resolve(type_name),
                                self.body_interner().resolve(variant)
                            ),
                            _ => String::new(),
                        };
                        ctx.warnings.push(
                            CompileWarning::new(
                                WarningKind::UnreachablePattern(pat_str),
                                pattern_span,
                            )
                            .with_label("first occurrence of this pattern", *first_span)
                            .with_note(
                                "this pattern will never be matched because an earlier arm already matches the same value",
                            ),
                        );
                    }
                    covered_variants.entry(root_variant).or_insert(pattern_span);
                    Some(placement)
                }
                _ => None,
            };

            // Each arm gets its own scope and starts from the pre-match
            // move state (only one arm executes at runtime).
            ctx.ownership.moved_vars = moves_before_arms.clone();
            ctx.push_scope();

            // Materialize tuple-variant payload bindings (RUE-221) into fresh
            // locals before the body, so the body's references resolve to them.
            // The enclosing match dispatched on the discriminant, so in this
            // arm the payload is read (move mode) via `EnumPayloadGet`. A
            // nested arm binds every level of its pattern, outermost first, so
            // scope-exit drops them innermost first.
            let mut binding_stmts = Vec::new();
            // The values no binding accounts for: a level that binds nothing
            // and decomposes nothing still consumed the value it matched.
            let mut undrained: Vec<AirRef> = Vec::new();
            if let Some(placement) = &placement {
                for level in &placement.levels {
                    let level_stmts = self.materialize_match_bindings(air, level, ctx)?;
                    if level_stmts.is_empty() && !level.decomposes() {
                        undrained.push(level.scrutinee());
                    }
                    binding_stmts.extend(level_stmts);
                }
            } else if scrutinee_type.is_enum() || scrutinee_type.is_struct() {
                // A `_` arm over a struct scrutinee (4.7:42) consumes the
                // value exactly as one over an enum does.
                undrained.push(scrutinee_result.air_ref);
            }

            // RUE-238: an arm that extracts NO payload — a wildcard `_` arm,
            // or an arm matching a discriminant-only variant — still
            // *consumes* the scrutinee (the match marked it moved; see the
            // `mark_moved` in the emitted AIR), so its active-variant payload
            // would leak. Emit a drop of the whole matched value; for an
            // enum this lowers to the variant-dispatched drop glue
            // (`__rue_drop_E`), which drops exactly the active variant's
            // payload (a no-op when that variant carries nothing droppable).
            //
            // An arm on a payload-carrying variant must NOT also drop the
            // value it matched, or its moved-out fields would be dropped
            // twice. An empty binding list is precisely that guard: since
            // RUE-1592 `materialize_match_bindings` moves out EVERY payload
            // position of such a variant — named, `_`-discarded, or covered by
            // the bare-path form `E.A` — so those levels are never empty and
            // account for the whole payload themselves, each field dropped at
            // the arm's end in reverse declaration order. A level that binds
            // nothing because a nested pattern decomposes every position is
            // accounted for by the levels of those positions instead
            // (RUE-2080), so the guard applies to the levels that decompose
            // nothing.
            for value in undrained {
                let drop_ref = air.add_inst(AirInst {
                    data: AirInstData::Drop { value },
                    ty: Type::UNIT,
                    span: pattern_span,
                });
                binding_stmts.push(drop_ref.as_u32());
            }

            // Analyze arm body
            let boundary = ctx.ownership.enter_full_expression();
            let body_result = self.analyze_join_arm(air, match_inst, *body, ctx);
            let body_loans = ctx.ownership.nested_expression_loans(&boundary);
            ctx.ownership.exit_full_expression(boundary);
            let body_result = body_result?;
            let mut body_divergence = ctx.divergence_kinds;
            ctx.divergence_kinds = DivergenceKinds::NONE;
            let body_type = body_result.ty;
            arm_accessor_loans.push((*body, body_loans, body_result.continues));

            // Payload bindings are ordinary locals living in the ARM scope,
            // not in the body's own block scope, so the block-exit
            // must-consume check never sees them (RUE-1603). Enforce the
            // linear obligation here, exactly as `analyze_block` does before
            // its pop: unconditionally (a diverging body discharges the
            // obligation only by actually consuming the value on that path),
            // per arm (this arm's own move state, before it is harvested
            // below). Unnameable positions (RUE-1592) are registered in no
            // scope and were already rejected up front when linear (E0486),
            // so this visits exactly the named bindings.
            if body_result.continues {
                self.check_unconsumed_linear_values(ctx)?;
            } else if body_divergence.has_other()
                && !matches!(self.body_rir_ref().get(*body).data, InstData::Block { .. })
            {
                // A value-position arm has no nested block whose edge check
                // can see the match's enclosing bindings. Validate an
                // unchecked generic divergence against every live scope at
                // this arm edge; block-shaped arms already perform that walk
                // at their own terminal edge.
                self.check_linear_values_at_unchecked_divergence(ctx)?;
                body_divergence = body_divergence.without_other();
                ctx.divergence_kinds = ctx.divergence_kinds.without_other();
            }
            arm_divergence_kinds.push(body_divergence);

            ctx.pop_scope();
            arm_move_states.push((
                std::mem::take(&mut ctx.ownership.moved_vars),
                !body_result.continues,
                body_divergence,
            ));

            // Update result type (handle Never type coercion)
            result_type = Some(match result_type {
                None => body_type,
                Some(prev) => {
                    if !result_continues.unwrap_or(true) {
                        body_type
                    } else if !body_result.continues || body_type.is_never() {
                        // A completing arm whose value has type `!` (a read
                        // of a `!`-typed binding) coerces to the other arms'
                        // type (Sub-Never, 3.4:3-4) (RUE-2610).
                        prev
                    } else if prev.is_never() {
                        body_type
                    } else if !self.types_equivalent(prev, body_type)
                        && !prev.is_error()
                        && !body_type.is_error()
                    {
                        // Point at the offending arm's body, not the whole match.
                        return Err(self.type_mismatch_error(
                            prev,
                            body_type,
                            self.body_rir_ref().get(*body).span,
                        ));
                    } else {
                        prev
                    }
                }
            });
            result_continues = Some(result_continues.unwrap_or(false) || body_result.continues);

            // If the pattern bound payload data, wrap the body so the binding
            // Alloc statements run before it (RUE-221).
            let arm_body_ref = if binding_stmts.is_empty() {
                body_result.air_ref
            } else {
                let statements: Vec<_> = binding_stmts
                    .iter()
                    .copied()
                    .map(AirRef::from_raw)
                    .collect();
                air.add_block(&statements, body_result.air_ref, body_type, pattern_span)?
            };
            arm_bodies.push(arm_body_ref);

            // The arm joins its variant's group, whose decision tree names it
            // by index, or takes an arm slot of the match itself. A variant
            // pattern already resolved its enum and variant while it was
            // placed, so nothing is resolved a second time here.
            match placement.as_ref().and_then(|placement| placement.group) {
                Some(group) => {
                    let placement = placement.expect("a grouped arm was placed");
                    groups[group].rows.push(GroupRow {
                        fields: placement.fields,
                        span: pattern_span,
                        already_unreachable: wildcard_span.is_some(),
                        arm_index,
                    });
                }
                None => {
                    let air_pattern = match &pattern {
                        RirPattern::Wildcard(_) => AirPattern::Wildcard,
                        RirPattern::Int {
                            value, negative, ..
                        } => {
                            // Already range-checked above.
                            AirPattern::Int(pattern_int_denoted(*value, *negative) as i64)
                        }
                        RirPattern::Bool(b, _) => AirPattern::Bool(*b),
                        // Irrefutable: the arm's bindings do all the work.
                        RirPattern::Struct { .. } => AirPattern::Wildcard,
                        RirPattern::Path { .. } => {
                            let (enum_id, variant_index) = placement
                                .as_ref()
                                .and_then(|placement| placement.levels.first())
                                .and_then(ArmLevel::variant)
                                .ok_or_else(|| {
                                    CompileError::new(
                                        ErrorKind::InternalError(
                                            "variant pattern was not placed".to_string(),
                                        ),
                                        pattern_span,
                                    )
                                })?;
                            AirPattern::EnumVariant {
                                enum_id,
                                variant_index,
                            }
                        }
                    };
                    air_arms.push(RootArm::Direct(air_pattern, arm_index));
                }
            }
        }

        // Every arm is analyzed, so one arm's loan cannot be mistaken for a
        // conflicting sibling of a later arm's accessor call. Readmit the
        // loans that survived each arm's tail (ADR-0062 6.6:10, RUE-1678).
        for (_, loans, body_continues) in arm_accessor_loans {
            self.readmit_arm_accessor_loans(
                ctx,
                loans,
                scrutinee_result.continues && body_continues,
            )?;
        }

        // Join the arms' move states (union of non-diverging arms;
        // `full_move_on_all_paths` intersects for the linear must-consume
        // check). Matches are exhaustive, so the arms cover every path.
        let continues = result_continues.unwrap_or(true);
        if !scrutinee_result.continues {
            Self::restore_reachable_loop_edges(ctx, &reachable_edges_after_scrutinee);
        }
        ctx.ownership.merge_arm_moves(arm_move_states);

        // Exhaustiveness checking. A struct pattern arm is irrefutable
        // (4.7:42), so it covers the scrutinee as a wildcard does.
        let has_wildcard = first_irrefutable.is_some();
        let bool_true_covered = bool_true_span.is_some();
        let bool_false_covered = bool_false_span.is_some();
        let is_exhaustive = if scrutinee_type == Type::BOOL {
            has_wildcard || (bool_true_covered && bool_false_covered)
        } else if let Some(enum_id) = pattern_enum_id {
            let enum_def = self.body_type_pool().enum_def(enum_id);
            let external_non_exhaustive =
                enum_def.is_non_exhaustive && enum_def.file_id != ctx.current_file_id;
            has_wildcard
                || (!external_non_exhaustive && covered_variants.len() == enum_def.variant_count())
        } else {
            // For integers, must have wildcard
            has_wildcard
        };

        if !is_exhaustive {
            // Name what's missing: the enum definition is in scope here, so list
            // the uncovered variants instead of just "not exhaustive" (RUE-133).
            let enum_def = pattern_enum_id
                .or_else(|| match scrutinee_type.try_kind() {
                    Some(TypeKind::Enum(id)) => Some(id),
                    _ => None,
                })
                .map(|id| self.body_type_pool().enum_def(id));
            return Err(super::analysis::non_exhaustive_match_error(
                span,
                scrutinee_type,
                enum_def.as_deref().map(|entry| &**entry),
                |i| covered_variants.contains_key(&i),
                bool_true_covered,
                bool_false_covered,
            ));
        }

        let final_type = result_type.unwrap_or(Type::UNIT);

        // A root wildcard covers every payload combination of every grouped
        // variant. Add it to each group's matrix after all arms have been
        // analyzed, since groups are discovered from the complete pattern set
        // and the wildcard may precede their first source arm. The body is
        // selected by arm ordinal below, so this row does not duplicate the
        // analyzed body in AIR.
        if let Some(wildcard_arm_index) = wildcard_arm_index {
            let wildcard_span = wildcard_span.expect("wildcard arm has a span");
            for group in &mut groups {
                let payload_len = self
                    .body_type_pool()
                    .enum_def(group.enum_id)
                    .variant_payload(group.variant_index as usize)
                    .len();
                group.rows.push(GroupRow {
                    fields: vec![MatrixPattern::Wildcard; payload_len],
                    span: wildcard_span,
                    // This row can be shadowed for one outer variant while
                    // the root `_` remains reachable through another.
                    already_unreachable: true,
                    arm_index: wildcard_arm_index,
                });
            }
        }

        // Each variant group's decision tree is built now that every arm has
        // been placed: it decides exhaustiveness over the group's whole matrix
        // (4.7:39) and which of its arms it can reach (4.7:20). Group rows are
        // sorted by their original arm ordinal, including the synthetic root
        // wildcard row above.
        let mut group_dispatch: Vec<AirRef> = Vec::with_capacity(groups.len());
        let mut wildcard_reached_in_group = false;
        for group in &groups {
            let payload = self
                .body_type_pool()
                .enum_def(group.enum_id)
                .variant_payload(group.variant_index as usize)
                .to_vec();
            // The matrix starts one column per payload position of the group's
            // variant, each an occurrence one projection away from the
            // scrutinee, and one witness hole per column.
            let columns: Vec<Vec<PayloadStep>> = payload
                .iter()
                .copied()
                .enumerate()
                .map(|(field, field_type)| {
                    vec![PayloadStep {
                        enum_id: group.enum_id,
                        variant_index: group.variant_index,
                        field: field as u32,
                        field_type,
                    }]
                })
                .collect();
            let witness = vec![Witness::Hole; payload.len()];
            let mut rows: Vec<(usize, Vec<MatrixPattern>)> = group
                .rows
                .iter()
                .enumerate()
                .map(|(index, row)| (index, row.fields.clone()))
                .collect();
            rows.sort_by_key(|(index, _)| group.rows[*index].arm_index);
            let mut state = GroupDispatch {
                group,
                reached: vec![false; group.rows.len()],
                shadowed_by: vec![None; group.rows.len()],
            };
            let tree =
                self.compile_group_matrix(&mut state, &rows, &columns, &witness, ctx, span)?;
            if let Some(wildcard_arm_index) = wildcard_arm_index
                && group
                    .rows
                    .iter()
                    .position(|row| row.arm_index == wildcard_arm_index)
                    .is_some_and(|index| state.reached[index])
            {
                wildcard_reached_in_group = true;
            }
            for (index, row) in group.rows.iter().enumerate() {
                if state.reached[index] || row.already_unreachable {
                    continue;
                }
                let spelled = self.spell_witness(
                    &group.head,
                    &row.fields.iter().map(matrix_witness).collect::<Vec<_>>(),
                );
                let mut warning =
                    CompileWarning::new(WarningKind::UnreachablePattern(spelled), row.span);
                if let Some(first_span) = state.shadowed_by[index] {
                    warning = warning.with_label("first occurrence of this pattern", first_span);
                }
                ctx.warnings.push(warning.with_note(
                    "this pattern will never be matched because an earlier arm already \
                     matches the same value",
                ));
            }
            group_dispatch.push(Self::emit_group_selector(
                air,
                group,
                &tree,
                scrutinee_result.air_ref,
            )?);
        }

        // A root wildcard can be reachable through a partially covered group
        // even when every outer variant has appeared. Defer its one warning
        // until those matrices have contributed their reachability facts.
        if !decomposed.is_empty()
            && !wildcard_outer_uncovered
            && !wildcard_reached_in_group
            && let Some(wildcard_span) = wildcard_span
        {
            ctx.warnings.push(CompileWarning::new(
                WarningKind::UnreachablePattern("_".to_string()),
                wildcard_span,
            ).with_note(
                "this pattern will never be matched because the arms above already cover every possible value",
            ));
        }

        let air_ref = if scrutinee_type.is_struct() {
            // Every arm over a struct scrutinee is irrefutable (a struct
            // pattern or `_`), so the first arm always runs: there is no
            // discriminant to switch on, and the arm's block — its bindings
            // followed by its body — is the match's value. Later arms were
            // analyzed for their diagnostics and reported unreachable above.
            arm_bodies[0]
        } else if groups.is_empty() {
            let body_arms: Vec<(AirPattern, AirRef)> = air_arms
                .iter()
                .map(|arm| match arm {
                    RootArm::Direct(pattern, arm_index) => {
                        (pattern.clone(), arm_bodies[*arm_index])
                    }
                    RootArm::Group(_) => unreachable!("a group requires nested patterns"),
                })
                .collect();
            air.add_match(scrutinee_result.air_ref, &body_arms, final_type, span)?
        } else {
            let selector_arms: Vec<(AirPattern, AirRef)> = air_arms
                .iter()
                .map(|arm| match arm {
                    RootArm::Direct(pattern, arm_index) => {
                        let selector = air.add_inst(AirInst {
                            data: AirInstData::Const(*arm_index as u64),
                            ty: Type::I32,
                            span,
                        });
                        (pattern.clone(), selector)
                    }
                    RootArm::Group(index) => (
                        AirPattern::EnumVariant {
                            enum_id: groups[*index].enum_id,
                            variant_index: groups[*index].variant_index,
                        },
                        group_dispatch[*index],
                    ),
                })
                .collect();
            let selector =
                air.add_match(scrutinee_result.air_ref, &selector_arms, Type::I32, span)?;
            let body_arms: Vec<(AirPattern, AirRef)> = arm_bodies
                .iter()
                .enumerate()
                .map(|(arm_index, body)| (AirPattern::Int(arm_index as i64), *body))
                .collect();
            air.add_match(selector, &body_arms, final_type, span)?
        };
        let match_divergence = if scrutinee_result.continues {
            arm_divergence_kinds
                .iter()
                .copied()
                .fold(scrutinee_divergence, DivergenceKinds::union)
        } else {
            scrutinee_divergence
        };
        ctx.divergence_kinds = prior_divergence.union(match_divergence);
        Ok(AnalysisResult::with_continues(
            air_ref,
            final_type,
            scrutinee_result.continues && continues,
        ))
    }

    /// If `enum_id` names an `Option`-shaped enum — exactly two variants, a
    /// single-payload `Some(T)` and an empty `None` — return
    /// `(some_index, none_index, payload_type)`. Used by the `?` operator to
    /// recognise the in-scope library `Option` by structure and name
    /// (RUE-6, ADR-0038), rather than as a privileged builtin.
    fn option_enum_shape(&self, enum_id: crate::types::EnumId) -> Option<(u32, u32, Type)> {
        let def = self.body_type_pool().enum_def(enum_id);
        if def.variant_count() != 2 {
            return None;
        }
        let some_idx = def.find_variant("Some")?;
        let none_idx = def.find_variant("None")?;
        let some_payload = def.variant_payload(some_idx);
        let none_payload = def.variant_payload(none_idx);
        if some_payload.len() == 1 && none_payload.is_empty() {
            Some((some_idx as u32, none_idx as u32, some_payload[0]))
        } else {
            None
        }
    }

    /// Recognize a `Result`-shaped enum (`Ok(T)` / `Err(E)`) by variant name and
    /// payload arity, mirroring [`Self::option_enum_shape`] (ADR-0038). Returns
    /// `(ok_idx, err_idx, ok_payload_ty, err_payload_ty)`.
    fn result_enum_shape(&self, enum_id: crate::types::EnumId) -> Option<(u32, u32, Type, Type)> {
        let def = self.body_type_pool().enum_def(enum_id);
        if def.variant_count() != 2 {
            return None;
        }
        let ok_idx = def.find_variant("Ok")?;
        let err_idx = def.find_variant("Err")?;
        let ok_payload = def.variant_payload(ok_idx);
        let err_payload = def.variant_payload(err_idx);
        if ok_payload.len() == 1 && err_payload.len() == 1 {
            Some((ok_idx as u32, err_idx as u32, ok_payload[0], err_payload[0]))
        } else {
            None
        }
    }

    /// Analyze the `?` operator (RUE-6, ADR-0038, RUE-1112).
    ///
    /// `operand?` requires `operand` to be an exact specialization of a trusted
    /// std producer (`std/option.rue::Option` or `std/result.rue::Result`) and
    /// the enclosing function to return an exact specialization of the *same*
    /// trusted producer (an `Option` success payload may differ; a `Result`
    /// keeps the exact error type). Legality is producer identity, not shape: a
    /// same-shape user lookalike gets no `?` behavior. For the Option form it
    /// evaluates to `T` on `Some(v)` and early-returns the enclosing function's
    /// `None`; this is the desugaring `match operand { Some(v) => v, None =>
    /// return None }`, built directly against the resolved enum types (so no
    /// source type name is needed): a two-arm discriminant `Match` whose failure
    /// arm returns.
    fn analyze_try(
        &mut self,
        air: &mut Air,
        operand: InstRef,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        // A `?` early return is a non-diverging exit that bypasses an
        // accessor body's single trailing `yield` (ADR-0062 phase 1).
        if ctx.accessor_trailing_yield.is_some() {
            return Err(CompileError::new(
                crate::declaration_validation::accessor_exit_error(AccessorExitForm::Try),
                span,
            ));
        }
        let return_type = ctx.return_type;

        // Analyze the operand first, then dispatch on ITS shape (Option vs
        // Result); the enclosing return type must match (ADR-0038).
        //
        // A BARE fallible-intrinsic operand — `@read_line()?` / `@parse_i64(s)?`
        // — is special: the intrinsic needs its exact `Option` return type and
        // the `?` site cannot supply it as an `expected_type` (RUE-318), so we
        // clear `expected_type` and set `try_operand` so the intrinsic uses its
        // exact registry-installed fixed-payload result. A non-intrinsic operand
        // ignores both flags — its type is resolved independently.
        let prev_expected = ctx.expected_type.take();
        let prev_try_operand = ctx.try_operand;
        ctx.try_operand = true;
        let operand_outcome = self.analyze_inst(air, operand, ctx);
        ctx.expected_type = prev_expected;
        ctx.try_operand = prev_try_operand;
        let operand_result = operand_outcome?;
        let operand_ty = operand_result.ty;

        if operand_ty.is_error() || return_type.is_error() {
            return Ok(AnalysisResult::new(operand_result.air_ref, Type::ERROR));
        }

        // RUE-1112: `?` legality is exact trusted-producer identity, not shape.
        // The operand must be an exact specialization of the trusted
        // std `Option` or `Result`; a same-shape user lookalike is an ordinary
        // enum with no `?` behavior. `trusted_try_producer` compares the
        // operand's producer key against the well-known trusted identity and
        // never materializes std to reject a lookalike. The
        // `option_enum_shape`/`result_enum_shape` helpers survive only to read
        // the confirmed-trusted producer's own `Some(T)`/`None` or
        // `Ok(T)`/`Err(E)` layout.
        let non_option = |sema: &Self| {
            CompileError::new(
                ErrorKind::QuestionOnNonOption {
                    found: sema.format_type_name(operand_ty),
                },
                span,
            )
        };
        let trusted_producer = self.trusted_try_producer(operand_ty);

        // The `?` failure arm is an early `return` (4.15): it ends every open
        // scope, dropping their live bindings and the by-value parameters at
        // this edge, so a linear value any of them holds must already be
        // consumed in the state in force HERE, after the operand's own
        // consumptions (RUE-1614) — exactly as at an explicit `return`. The
        // check runs only for a genuine try (a trusted Option/Result operand;
        // a lookalike reports E0504 instead) whose operand actually reaches
        // this edge.
        //
        // In a test body the failure arm is a trap, not a return (ADR-0083 §1,
        // spec 6.7:9): no scope ends, nothing is dropped, and the process is
        // gone before any obligation could be observed. That is the same edge
        // `@panic` produces, so it records the same divergence and is exempt
        // from the exit-edge check for the same reason.
        if trusted_producer.is_some() && operand_result.continues {
            if ctx.is_test_body {
                ctx.divergence_kinds.insert(DivergenceKind::Panic);
            } else {
                self.check_linear_values_at_exit_edge(ctx, 0, true)?;
                ctx.divergence_kinds.insert(DivergenceKind::Exit);
            }
        }

        match trusted_producer {
            Some(TrustedTryProducer::Option) => {
                let operand_enum_id = operand_ty
                    .as_enum()
                    .expect("a trusted Option producer is an enum type");
                let Some((some_idx, none_idx, payload_ty)) =
                    self.option_enum_shape(operand_enum_id)
                else {
                    return Err(non_option(self));
                };
                // A test body reports and traps instead of propagating
                // (ADR-0083 §1), so it never looks at the enclosing return
                // type: no `None` of an enclosing `Option` is constructed, and
                // 4.15:4 has nothing to constrain.
                if ctx.is_test_body {
                    return self.build_test_try_desugar(
                        air,
                        operand_result.air_ref,
                        operand_enum_id,
                        some_idx,
                        none_idx,
                        payload_ty,
                        None,
                        span,
                        ctx,
                    );
                }
                // The enclosing function must return an exact std `Option`
                // specialization too; the success payload may differ (4.15:4).
                let ret_shape = return_type.as_enum().and_then(|rid| {
                    (self.trusted_try_producer(return_type) == Some(TrustedTryProducer::Option))
                        .then(|| self.option_enum_shape(rid).map(|(_, n, _)| (rid, n)))
                        .flatten()
                });
                let (ret_enum_id, ret_none_idx) = match ret_shape {
                    Some(s) => s,
                    None => {
                        return Err(CompileError::new(
                            ErrorKind::QuestionOutsideOptionFn {
                                return_type: self.format_type_name(return_type),
                            },
                            span,
                        ));
                    }
                };
                self.build_try_desugar(
                    air,
                    operand_result.air_ref,
                    operand_enum_id,
                    some_idx,
                    none_idx,
                    payload_ty,
                    return_type,
                    ret_enum_id,
                    ret_none_idx,
                    None,
                    span,
                )
            }
            Some(TrustedTryProducer::Result) => {
                let operand_enum_id = operand_ty
                    .as_enum()
                    .expect("a trusted Result producer is an enum type");
                let Some((ok_idx, err_idx, ok_ty, err_ty)) =
                    self.result_enum_shape(operand_enum_id)
                else {
                    return Err(non_option(self));
                };
                // As for `Option`: no enclosing `Err` is constructed in a test
                // body, so the identical-error-type rule of 4.15:4 never
                // applies and each `?` site may carry its own error type.
                if ctx.is_test_body {
                    return self.build_test_try_desugar(
                        air,
                        operand_result.air_ref,
                        operand_enum_id,
                        ok_idx,
                        err_idx,
                        ok_ty,
                        Some(err_ty),
                        span,
                        ctx,
                    );
                }
                // The enclosing function must return an exact std `Result`
                // specialization; the error type must match exactly (ADR-0038,
                // no conversion).
                let ret_shape = return_type.as_enum().and_then(|rid| {
                    (self.trusted_try_producer(return_type) == Some(TrustedTryProducer::Result))
                        .then(|| {
                            self.result_enum_shape(rid)
                                .map(|(_, e, _, et)| (rid, e, et))
                        })
                        .flatten()
                });
                let (ret_enum_id, ret_err_idx, ret_err_ty) = match ret_shape {
                    Some(s) => s,
                    None => {
                        return Err(CompileError::new(
                            ErrorKind::QuestionOutsideResultFn {
                                return_type: self.format_type_name(return_type),
                            },
                            span,
                        ));
                    }
                };
                if !self.types_equivalent(err_ty, ret_err_ty) {
                    return Err(CompileError::new(
                        ErrorKind::QuestionErrTypeMismatch {
                            operand_err: self.format_type_name(err_ty),
                            fn_err: self.format_type_name(ret_err_ty),
                        },
                        span,
                    ));
                }
                self.build_try_desugar(
                    air,
                    operand_result.air_ref,
                    operand_enum_id,
                    ok_idx,
                    err_idx,
                    ok_ty,
                    return_type,
                    ret_enum_id,
                    ret_err_idx,
                    Some(err_ty),
                    span,
                )
            }
            // A non-enum operand, or a same-shape user lookalike: no `?`
            // behavior (4.15:3, E0504).
            None => Err(non_option(self)),
        }
    }

    /// Build the test-body form of the `?` desugaring (ADR-0083 §1, spec 6.7).
    ///
    /// The success arm is the ordinary one. The failure arm reports and traps
    /// instead of returning: it renders the error, constructs the caller-owned
    /// `?` report, and calls the terminal failure helper, which writes one `unhandled_error`
    /// frame on the ADR-0083 §5.1 channel and aborts.
    ///
    /// Everything the record carries is materialized before its borrow: the
    /// rendered payload, the kind, and the message. This keeps evaluation
    /// traps attached to their own source rather than a caller's report.
    #[allow(clippy::too_many_arguments)]
    fn build_test_try_desugar(
        &mut self,
        air: &mut Air,
        scrutinee: AirRef,
        operand_enum_id: crate::types::EnumId,
        success_idx: u32,
        fail_idx: u32,
        success_payload_ty: Type,
        fail_err_ty: Option<Type>,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        let success_body = air.add_inst(AirInst {
            data: AirInstData::EnumPayloadGet {
                base: scrutinee,
                enum_id: operand_enum_id,
                variant_index: success_idx,
                field_index: 0,
            },
            ty: success_payload_ty,
            span,
        });

        let str_ty = self.get_or_create_str_struct(span)?;
        let payload = match fail_err_ty {
            None => {
                // `Option`'s failure carries nothing, so its whole rendering is
                // the constant `None` and no printer is synthesized for it.
                self.synthesized_string(air, ctx, "None", str_ty, span)
            }
            Some(err_ty) => {
                let error = air.add_inst(AirInst {
                    data: AirInstData::EnumPayloadGet {
                        base: scrutinee,
                        enum_id: operand_enum_id,
                        variant_index: fail_idx,
                        field_index: 0,
                    },
                    ty: err_ty,
                    span,
                });
                let printer = self.structural_printer_symbol(err_ty, span, ctx)?;
                air.add_call(
                    None,
                    printer,
                    &[AirCallArg {
                        value: error,
                        mode: AirArgMode::Normal,
                    }],
                    str_ty,
                    span,
                )?
            }
        };

        let kind = self.synthesized_string(air, ctx, TEST_FAILURE_KIND, str_ty, span);
        let message = self.synthesized_string(air, ctx, TEST_FAILURE_MESSAGE, str_ty, span);
        let (descriptor, mut prefix) =
            self.build_failure_report(air, ctx, kind, message, payload, str_ty, span)?;
        let report = self.runtime_channel_borrow_call(
            air,
            crate::RuntimeCallKind::TestFail,
            &[descriptor],
            Type::NEVER,
            span,
        )?;
        prefix.extend([payload, kind, message]);
        let fail_body = air.add_block(&prefix, report, Type::NEVER, span)?;

        let air_arms = [
            (
                AirPattern::EnumVariant {
                    enum_id: operand_enum_id,
                    variant_index: success_idx,
                },
                success_body,
            ),
            (
                AirPattern::EnumVariant {
                    enum_id: operand_enum_id,
                    variant_index: fail_idx,
                },
                fail_body,
            ),
        ];
        let air_ref = air.add_match(scrutinee, &air_arms, success_payload_ty, span)?;
        Ok(AnalysisResult::new(air_ref, success_payload_ty))
    }

    pub(in crate::sema) fn runtime_channel_borrow_call(
        &mut self,
        air: &mut Air,
        runtime: crate::RuntimeCallKind,
        args: &[AirRef],
        ty: Type,
        span: Span,
    ) -> CompileResult<AirRef> {
        let name = self.intern_body_symbol(runtime.helper().helper().symbol)?;
        let args = args
            .iter()
            .enumerate()
            .map(|(index, value)| AirCallArg {
                value: *value,
                mode: if index == 0 {
                    AirArgMode::Borrow
                } else {
                    AirArgMode::Normal
                },
            })
            .collect::<Vec<_>>();
        Ok(air.add_call(Some(runtime), name, &args, ty, span)?)
    }

    /// Build the caller-owned source-location words carried by a failure record.
    ///
    /// Every producer of an ADR-0083 §5.1 report that names a site reaches
    /// this: a test body's `?` failure arm and the assertion family. The panic
    /// helpers use `build_failure_site_inputs` directly because their runtime
    /// ABI receives the static text and packed position as ordinary values.
    /// The bounds checks are not among them. Each is a bare
    /// condition with no call beside it — the slice check is a `BoundsCheck`
    /// intrinsic, the fixed-array check is lowered below AIR, and `s[i]`'s is
    /// inside the runtime helper itself — and building a site for any of them
    /// costs the passing path, so `__rue_bounds_check` states its class and
    /// leaves the location empty.
    ///
    /// The words are materialized before the terminal call and borrowed for its
    /// duration, so evaluation traps cannot observe another caller's state.
    ///
    /// A site the host cannot resolve is materialized as the empty file at 0:0
    /// rather than reported as a compile error: the ABI accepts an absent location,
    /// and a report that cannot name its line is still a better failure than no
    /// report. The runner answers an empty location from the test declaration's
    /// header.
    pub(in crate::sema) fn build_failure_site(
        &mut self,
        air: &mut Air,
        ctx: &mut AnalysisContext,
        str_ty: Type,
        span: Span,
    ) -> CompileResult<(AirRef, Vec<AirRef>)> {
        let (file, position) = self.build_failure_site_inputs(air, ctx, str_ty, span);
        let (file, mut prefix) = self.materialize_borrow_argument(air, file, str_ty, span, ctx)?;
        let ptr = self.project_addressable_component(
            air,
            file,
            str_ty,
            AirProjection::Field {
                struct_id: str_ty.as_struct().expect("str is a synthetic struct"),
                field_index: 0,
            },
            self.body_type_pool()
                .struct_def(str_ty.as_struct().unwrap())
                .fields[0]
                .ty,
            span,
        )?;
        let len = self.project_addressable_component(
            air,
            file,
            str_ty,
            AirProjection::Field {
                struct_id: str_ty.as_struct().unwrap(),
                field_index: 1,
            },
            Type::U64,
            span,
        )?;
        let ptr = air.add_intrinsic(
            crate::IntrinsicOperation::PtrToInt,
            self.known_symbols()
                .intrinsic(rue_builtins::IntrinsicName::PtrToInt),
            &[ptr],
            Type::U64,
            span,
        )?;
        let site_ty = Type::new_array(
            self.get_or_create_array_type(Type::U64, rue_runtime_abi::FAILURE_SITE_SLOTS as u64),
        );
        let site = air.add_array_init(&[ptr, len, position], site_ty, span)?;
        let (site, site_prefix) =
            self.materialize_borrow_argument(air, site, site_ty, span, ctx)?;
        prefix.extend(site_prefix);
        Ok((site, prefix))
    }

    /// Build the static source inputs for a panic helper. The file is a
    /// compiler-authored text constant and the packed position is a host-side
    /// constant, so the panic ABI can pass them directly in registers without
    /// materializing a borrowed FailureSite temporary in the caller frame.
    pub(in crate::sema) fn build_failure_site_inputs(
        &mut self,
        air: &mut Air,
        ctx: &mut AnalysisContext,
        str_ty: Type,
        span: Span,
    ) -> (AirRef, AirRef) {
        let (path, line, column) = self
            .body_source_coordinate(span)
            .unwrap_or_else(|| (Arc::from(""), 0, 0));
        let file = self.synthesized_string(air, ctx, &path, str_ty, span);
        let position = air.add_inst(AirInst {
            data: AirInstData::Const((u64::from(line) << 32) | u64::from(column)),
            ty: Type::U64,
            span,
        });
        (file, position)
    }

    /// Build the canonical nine-word caller-owned failure descriptor. The
    /// descriptor is an ordinary fixed array in AIR; only its final call mode
    /// is borrowed, so both cfg backends consume the same materialized layout.
    pub(in crate::sema) fn build_failure_report(
        &mut self,
        air: &mut Air,
        ctx: &mut AnalysisContext,
        kind: AirRef,
        first: AirRef,
        second: AirRef,
        str_ty: Type,
        span: Span,
    ) -> CompileResult<(AirRef, Vec<AirRef>)> {
        let (site, mut prefix) = self.build_failure_site(air, ctx, str_ty, span)?;
        let (kind, kind_prefix) = self.materialize_borrow_argument(air, kind, str_ty, span, ctx)?;
        let (first, first_prefix) =
            self.materialize_borrow_argument(air, first, str_ty, span, ctx)?;
        let (second, second_prefix) =
            self.materialize_borrow_argument(air, second, str_ty, span, ctx)?;
        prefix.extend(kind_prefix);
        prefix.extend(first_prefix);
        prefix.extend(second_prefix);
        let site_ty = air.get(site).ty;
        let site_id = site_ty.as_array().expect("failure site is an array");
        let (site_elem, _) = self.body_type_pool().array_def(site_id);
        let index = |air: &mut Air, n| {
            air.add_inst(AirInst {
                data: AirInstData::Const(n),
                ty: Type::U64,
                span,
            })
        };
        let project = |this: &mut Self, air: &mut Air, base, n| {
            let index_ref = index(air, n);
            this.project_addressable_component(
                air,
                base,
                site_ty,
                AirProjection::Index {
                    array_type: site_ty,
                    index: index_ref,
                },
                site_elem,
                span,
            )
        };
        let site_words = [
            project(self, air, site, 0)?,
            project(self, air, site, 1)?,
            project(self, air, site, 2)?,
        ];
        let ptr_word = |this: &mut Self, air: &mut Air, value| -> CompileResult<AirRef> {
            let ptr = this.project_addressable_component(
                air,
                value,
                str_ty,
                AirProjection::Field {
                    struct_id: str_ty.as_struct().expect("str is a synthetic struct"),
                    field_index: 0,
                },
                this.body_type_pool()
                    .struct_def(str_ty.as_struct().unwrap())
                    .fields[0]
                    .ty,
                span,
            )?;
            Ok(air.add_intrinsic(
                crate::IntrinsicOperation::PtrToInt,
                this.known_symbols()
                    .intrinsic(rue_builtins::IntrinsicName::PtrToInt),
                &[ptr],
                Type::U64,
                span,
            )?)
        };
        let len_word = |this: &mut Self, air: &mut Air, value| {
            this.project_addressable_component(
                air,
                value,
                str_ty,
                AirProjection::Field {
                    struct_id: str_ty.as_struct().expect("str is a synthetic struct"),
                    field_index: 1,
                },
                Type::U64,
                span,
            )
        };
        let mut words = Vec::with_capacity(9);
        words.extend(site_words);
        words.extend([ptr_word(self, air, kind)?, len_word(self, air, kind)?]);
        words.extend([ptr_word(self, air, first)?, len_word(self, air, first)?]);
        words.extend([ptr_word(self, air, second)?, len_word(self, air, second)?]);
        let report_ty = Type::new_array(
            self.get_or_create_array_type(Type::U64, rue_runtime_abi::FAILURE_REPORT_SLOTS as u64),
        );
        let report = air.add_array_init(&words, report_ty, span)?;
        let (report, report_prefix) =
            self.materialize_borrow_argument(air, report, report_ty, span, ctx)?;
        prefix.extend(report_prefix);
        Ok((report, prefix))
    }

    /// Materialize one compiler-authored `str` run in this body.
    pub(in crate::sema) fn synthesized_string(
        &mut self,
        air: &mut Air,
        ctx: &mut AnalysisContext,
        content: &str,
        str_ty: Type,
        span: Span,
    ) -> AirRef {
        let id = ctx.add_synthesized_string(content);
        air.add_inst(AirInst {
            data: AirInstData::StringConst(id),
            ty: str_ty,
            span,
        })
    }

    /// The body-local call symbol naming `value_ty`'s structural printer.
    ///
    /// The identity is the rendered type alone, so a second site on the same
    /// type reuses this symbol and the request synthesizes one printer for both
    /// (ADR-0083 §1). Sites are `?` failure arms and the operands of
    /// `@assert_eq`/`@assert_ne` (Phase 2.5) alike: both render a value the
    /// same way, so both name the same instance.
    pub(in crate::sema) fn structural_printer_symbol(
        &mut self,
        value_ty: Type,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<Spur> {
        if let Some(symbol) = ctx.error_printer_symbols.get(&value_ty) {
            return Ok(*symbol);
        }
        let owner = self.canonical_type_instance(value_ty).map_err(|failure| {
            CompileError::new(
                ErrorKind::InternalError(format!(
                    "a structural printer could not name its value type: {failure:?}"
                )),
                span,
            )
        })?;
        let ordinal = ctx.error_printer_symbols.len();
        let symbol = self.intern_body_symbol(format!("__rue_error_printer#{ordinal}"))?;
        self.register_synthesized_callable(
            symbol,
            crate::FunctionInstanceKey::ErrorPrinter(Node::new(owner)),
        );
        ctx.error_printer_symbols.insert(value_ty, symbol);
        Ok(symbol)
    }

    /// Build the `match`-desugaring shared by the `?` operator's Option and
    /// Result forms: a two-arm discriminant match whose success arm reads the
    /// payload out and whose failure arm early-`return`s.
    ///
    /// `fail_err_ty` distinguishes the two: `None` is the Option case (the
    /// failure arm drops the scrutinee and returns the nullary `None`);
    /// `Some(err_ty)` is the Result case (the failure arm moves the error
    /// payload out and returns `Err(e)`).
    #[allow(clippy::too_many_arguments)]
    fn build_try_desugar(
        &mut self,
        air: &mut Air,
        scrutinee: AirRef,
        operand_enum_id: crate::types::EnumId,
        success_idx: u32,
        fail_idx: u32,
        success_payload_ty: Type,
        return_type: Type,
        ret_enum_id: crate::types::EnumId,
        ret_fail_idx: u32,
        fail_err_ty: Option<Type>,
        span: Span,
    ) -> CompileResult<AnalysisResult> {
        // Success arm (`Some(v)` / `Ok(v)`): read the payload out; it is the
        // whole `?`-expression's value (RUE-221).
        let success_body = air.add_inst(AirInst {
            data: AirInstData::EnumPayloadGet {
                base: scrutinee,
                enum_id: operand_enum_id,
                variant_index: success_idx,
                field_index: 0,
            },
            ty: success_payload_ty,
            span,
        });

        // Failure arm: build the early `return`. Only a genuine side effect
        // belongs in the block's statement list: a block statement's own result
        // is a temporary the block drops at the end of the statement (RUE-65,
        // RUE-66), so naming a value there that the return expression still
        // consumes would drop it and then hand the dropped value to the
        // constructor (RUE-2051).
        let (fail_stmt, fail_ret_value) = match fail_err_ty {
            None => {
                // Option `None`: drop the scrutinee (nullary variant, no-op glue)
                // and return the enclosing `None`.
                let drop_scrutinee = air.add_inst(AirInst {
                    data: AirInstData::Drop { value: scrutinee },
                    ty: Type::UNIT,
                    span,
                });
                let none_ctor =
                    air.add_enum_variant(ret_enum_id, ret_fail_idx, &[], return_type, span)?;
                (Some(drop_scrutinee), none_ctor)
            }
            Some(err_ty) => {
                // Result `Err(e)`: move the error payload out of the scrutinee
                // and return `Err(e)` of the enclosing function's Result type.
                let err_val = air.add_inst(AirInst {
                    data: AirInstData::EnumPayloadGet {
                        base: scrutinee,
                        enum_id: operand_enum_id,
                        variant_index: fail_idx,
                        field_index: 0,
                    },
                    ty: err_ty,
                    span,
                });
                let err_ctor =
                    air.add_enum_variant(ret_enum_id, ret_fail_idx, &[err_val], return_type, span)?;
                // `err_val` is the constructor's operand, not a statement: the
                // `Err` it builds owns the payload and carries it out of the
                // function.
                (None, err_ctor)
            }
        };
        let ret = air.add_inst(AirInst {
            data: AirInstData::Ret(Some(fail_ret_value)),
            ty: Type::NEVER,
            span,
        });
        let fail_body = air.add_block(fail_stmt.as_slice(), ret, Type::NEVER, span)?;

        // Encode the two arms and emit the dispatching match. Its value type is
        // the success payload (the failure arm diverges).
        let air_arms = [
            (
                AirPattern::EnumVariant {
                    enum_id: operand_enum_id,
                    variant_index: success_idx,
                },
                success_body,
            ),
            (
                AirPattern::EnumVariant {
                    enum_id: operand_enum_id,
                    variant_index: fail_idx,
                },
                fail_body,
            ),
        ];
        let air_ref = air.add_match(scrutinee, &air_arms, success_payload_ty, span)?;
        Ok(AnalysisResult::new(air_ref, success_payload_ty))
    }

    /// Resolve the enum a `RirPattern::Path` names — through a module
    /// (`m.Enum.Variant`, whose visibility is checked as E0706 by
    /// `resolve_enum_through_module`) or unqualified / comptime-bound
    /// (`Enum.Variant`, or `O.Variant` where `O` is a bound comptime type,
    /// RUE-6). Returns `(enum_id, privacy_handled)`: `privacy_handled` is true
    /// when visibility has already been enforced (module path) or does not apply
    /// (a comptime-bound type arrived through a binding, not by naming the
    /// enum), so a caller runs the E0706 visibility check only when it is
    /// false. `None` means the unqualified name is not an enum — the caller
    /// supplies the not-found diagnostic it wants (a user error at the legality
    /// check, an internal error during lowering).
    ///
    /// This is the single chokepoint every pattern-enum consumer funnels
    /// through. `resolve_variant_pattern` is its one caller inside match
    /// analysis, and every level of a pattern — the arm's own head and the
    /// nested payload patterns below it (RUE-2053) — resolves through that one
    /// call, so legality, AIR lowering and payload materialization all read
    /// the same answer. Folding the head forms here also made the inline
    /// type-constructor pattern head (`Result(i32, i32).Ok(v)`, RUE-596) a
    /// localized change: only this method comptime-evaluates a
    /// constructor-call head.
    fn resolve_pattern_enum(
        &mut self,
        module: Option<InstRef>,
        ctor_head: Option<InstRef>,
        type_name: Spur,
        ctx: &AnalysisContext,
        span: Span,
    ) -> CompileResult<Option<(crate::types::EnumId, bool)>> {
        // Inline type-constructor pattern head `F(args).Variant(..)` (RUE-596,
        // spec 4.14:23): comptime-evaluate the constructor call to a concrete
        // type (no AIR emitted) and take its enum. The head arrived through a
        // call, not by naming the enum, so it is privacy-exempt — reported as
        // `privacy_handled = true`, exactly like a comptime binding.
        if let Some(head_ref) = ctor_head {
            // Unlike the inference prepass, this is the authoritative pattern
            // resolver. Preserve hard source diagnostics from comptime call
            // reduction (including exact argument-mode errors) instead of
            // degrading them into an unrelated unknown-enum failure.
            let mut env = super::comptime_eval::ComptimeEnv::for_analysis(ctx);
            return Ok(match self.eval_const_expr(head_ref, &mut env)? {
                Some(ConstValue::Type(ty)) => ty.as_enum().map(|id| (id, true)),
                _ => None,
            });
        }
        if let Some(module_ref) = module {
            let enum_id = self.resolve_enum_through_module(module_ref, type_name, span, ctx)?;
            Ok(Some((enum_id, true)))
        } else {
            Ok(self.resolve_enum_type_name(type_name, ctx))
        }
    }

    /// Resolve one variant pattern against the value it is matched on: the
    /// enum it names, that enum's agreement with the scrutinee type, and the
    /// variant index. This is the per-level legality check shared by a match's
    /// own arms and by every nested payload pattern (RUE-2053).
    fn resolve_variant_pattern(
        &mut self,
        pattern: &RirPattern,
        scrutinee_type: Type,
        ctx: &AnalysisContext,
    ) -> CompileResult<(crate::types::EnumId, u32)> {
        let RirPattern::Path {
            module,
            ctor_head,
            type_name,
            variant,
            span,
            ..
        } = pattern
        else {
            return Err(CompileError::new(
                ErrorKind::InternalError("variant pattern expected".to_string()),
                pattern.span(),
            ));
        };
        let pattern_span = *span;
        // Look up the enum type — through a module, unqualified /
        // comptime-bound, or an inline type-constructor head — via the shared
        // pattern-enum chokepoint.
        let (enum_id, privacy_handled) = self
            .resolve_pattern_enum(*module, *ctor_head, *type_name, ctx, pattern_span)?
            .ok_or_compile_error(
                ErrorKind::UnknownEnumType(self.body_interner().resolve(&*type_name).to_string()),
                pattern_span,
            )?;
        // Privacy (E0706, RUE-185): a match pattern names the enum, so a
        // private enum from another directory cannot be matched on — privacy
        // is uniform across item kinds and positions (spec 10.3:1, 10.3:7).
        // Skipped when the name arrived through a module (already enforced on
        // the way in) or a comptime binding (exempt); both are reported as
        // `privacy_handled`.
        if !privacy_handled {
            let def = self.body_type_pool().enum_def(enum_id);
            self.check_item_visibility(
                crate::PrivateItemKind::Enum,
                self.body_interner().resolve(&*type_name),
                def.file_id,
                def.is_pub,
                pattern_span,
            )?;
        }
        // Check that the matched value's type is this pattern's enum type.
        if !self.types_equivalent(scrutinee_type, Type::new_enum(enum_id)) {
            return Err(CompileError::new(
                ErrorKind::TypeMismatch {
                    expected: self.format_type_name(scrutinee_type),
                    found: self.format_type_name(Type::new_enum(enum_id)),
                },
                pattern_span,
            ));
        }
        let enum_def = self.body_type_pool().enum_def(enum_id);
        let variant_name = self.body_interner().resolve(&*variant);
        let variant_index = enum_def.find_variant(variant_name).ok_or_compile_error(
            ErrorKind::UnknownVariant {
                enum_name: self.format_type_name(Type::new_enum(enum_id)),
                variant_name: variant_name.to_string(),
            },
            pattern_span,
        )?;
        Ok((enum_id, variant_index as u32))
    }

    /// Place one arm's variant pattern in the match's dispatch: at the match's
    /// own arm list, or — when this or another arm decomposes one of the
    /// variant's payload positions (RUE-2080) — in that variant's group.
    ///
    /// Every level of the pattern is resolved and validated as it is walked,
    /// so an arm's placement and its legality come from a single pass.
    #[allow(clippy::too_many_arguments)]
    fn place_match_arm<'p>(
        &mut self,
        air: &mut Air,
        pattern: &'p RirPattern,
        scrutinee: AirRef,
        scrutinee_type: Type,
        decomposed: &AHashSet<Spur>,
        groups: &mut Vec<VariantGroup>,
        root_arms: &mut Vec<RootArm>,
        ctx: &AnalysisContext,
    ) -> CompileResult<ArmPlacement<'p>> {
        let mut levels = Vec::new();
        let row =
            self.resolve_pattern_level(air, pattern, scrutinee, scrutinee_type, ctx, &mut levels)?;
        let MatrixPattern::Constructor {
            enum_id,
            variant_index,
            fields,
        } = row
        else {
            unreachable!("a path pattern resolves to a constructor")
        };
        let RirPattern::Path {
            type_name,
            variant,
            span,
            ..
        } = pattern
        else {
            unreachable!("resolve_pattern_level accepts only path patterns")
        };
        let group = decomposed.contains(variant).then(|| {
            match groups
                .iter()
                .position(|group| group.variant_index == variant_index)
            {
                Some(index) => index,
                None => {
                    let index = groups.len();
                    groups.push(VariantGroup {
                        enum_id,
                        variant_index,
                        head: format!(
                            "{}.{}",
                            self.body_interner().resolve(type_name),
                            self.body_interner().resolve(variant)
                        ),
                        span: *span,
                        rows: Vec::new(),
                    });
                    // The group takes the arm slot where its first arm stood,
                    // so the match's dispatch keeps source order.
                    root_arms.push(RootArm::Group(index));
                    index
                }
            }
        });
        Ok(ArmPlacement {
            levels,
            group,
            fields,
        })
    }

    /// Resolve one variant pattern and everything nested inside it, recording
    /// one level per pattern (pre-order, outermost first) and returning the
    /// matrix entry the pattern contributes.
    ///
    /// A nested position's own value is projected out here, once, and becomes
    /// the scrutinee of the level that matches it; the arm binds from that
    /// projection whatever the group's decision tree tested to reach the arm.
    fn resolve_pattern_level<'p>(
        &mut self,
        air: &mut Air,
        pattern: &'p RirPattern,
        scrutinee: AirRef,
        scrutinee_type: Type,
        ctx: &AnalysisContext,
        levels: &mut Vec<ArmLevel<'p>>,
    ) -> CompileResult<MatrixPattern> {
        let (enum_id, variant_index) =
            self.resolve_variant_pattern(pattern, scrutinee_type, ctx)?;
        let RirPattern::Path { elements, span, .. } = pattern else {
            unreachable!("resolve_variant_pattern accepts only path patterns")
        };
        let payload = self
            .body_type_pool()
            .enum_def(enum_id)
            .variant_payload(variant_index as usize)
            .to_vec();
        let nested: Vec<u32> = elements
            .iter()
            .enumerate()
            .filter_map(|(index, element)| {
                matches!(element, rue_rir::RirPatternElement::Nested(_)).then_some(index as u32)
            })
            .collect();
        levels.push(ArmLevel::Variant {
            pattern,
            scrutinee,
            enum_id,
            variant_index,
            nested,
        });
        // A pattern whose position count disagrees with the variant's arity is
        // rejected where its bindings are materialized (E0207), which runs
        // before any row reaches the matrix; the row built here covers exactly
        // the variant's own positions.
        let mut fields = Vec::with_capacity(payload.len());
        for (index, field_type) in payload.iter().copied().enumerate() {
            let Some(rue_rir::RirPatternElement::Nested(inner)) = elements.get(index) else {
                fields.push(MatrixPattern::Wildcard);
                continue;
            };
            // A struct pattern over the position (4.7:42, RUE-2175) binds the
            // whole field and discriminates nothing: its level projects the
            // field out and its row entry is a wildcard.
            if let RirPattern::Struct { .. } = inner {
                let value = air.add_inst(AirInst {
                    data: AirInstData::EnumPayloadGet {
                        base: scrutinee,
                        enum_id,
                        variant_index,
                        field_index: index as u32,
                    },
                    ty: field_type,
                    span: inner.span(),
                });
                self.resolve_struct_pattern_level(inner, value, field_type, ctx, levels)?;
                fields.push(MatrixPattern::Wildcard);
                continue;
            }
            if field_type.as_enum().is_none() {
                return Err(CompileError::new(
                    ErrorKind::InvalidMatchType(self.format_type_name(field_type)),
                    *span,
                ));
            }
            let value = air.add_inst(AirInst {
                data: AirInstData::EnumPayloadGet {
                    base: scrutinee,
                    enum_id,
                    variant_index,
                    field_index: index as u32,
                },
                ty: field_type,
                span: *span,
            });
            fields.push(self.resolve_pattern_level(air, inner, value, field_type, ctx, levels)?);
        }
        Ok(MatrixPattern::Constructor {
            enum_id,
            variant_index,
            fields,
        })
    }

    /// Resolve one struct pattern (spec 4.7:42, RUE-2175) against the value
    /// it is matched on and record its level. The checks are the ones a let
    /// statement's struct pattern makes (5.1:19, 5.1:20): the preview gate,
    /// a head that names a struct type (E0213) and names the value's own
    /// type (E0206), and a field list naming every declared field exactly
    /// once (E0400, E0401, E0402). The field reads themselves are the arm
    /// body's leading `let`s, analyzed with the body.
    fn resolve_struct_pattern_level<'p>(
        &mut self,
        pattern: &'p RirPattern,
        scrutinee: AirRef,
        scrutinee_type: Type,
        ctx: &AnalysisContext,
        levels: &mut Vec<ArmLevel<'p>>,
    ) -> CompileResult<()> {
        let RirPattern::Struct {
            ty, fields, span, ..
        } = pattern
        else {
            unreachable!("resolve_struct_pattern_level accepts only struct patterns")
        };
        let span = *span;
        self.require_preview(
            rue_error::PreviewFeature::StructPatterns,
            "struct patterns",
            span,
        )?;
        let head = self.resolve_rir_type_with_ctx(*ty, span, ctx)?;
        let Some(struct_id) = head.as_struct() else {
            return Err(CompileError::new(
                ErrorKind::StructPatternNotStruct {
                    type_name: self.format_type_name(head),
                },
                span,
            )
            .with_help("a struct pattern names the fields of a struct type"));
        };
        if !self.types_equivalent(scrutinee_type, head) {
            return Err(CompileError::new(
                ErrorKind::TypeMismatch {
                    expected: self.format_type_name(head),
                    found: self.format_type_name(scrutinee_type),
                },
                span,
            )
            .with_help("the pattern head must name the matched value's own struct type"));
        }
        self.check_struct_pattern_fields(struct_id, fields.iter().copied(), span)?;
        levels.push(ArmLevel::Struct {
            pattern,
            scrutinee,
            ty: head,
        });
        Ok(())
    }

    /// Spell a struct pattern for a diagnostic: `Point { x, y }`.
    fn spell_struct_pattern(
        &mut self,
        ty: rue_rir::RirTypeSyntaxRef,
        fields: &[Spur],
        span: Span,
        ctx: &AnalysisContext,
    ) -> String {
        let head = match self.resolve_rir_type_with_ctx(ty, span, ctx) {
            Ok(head) => self.format_type_name(head),
            Err(_) => "_".to_string(),
        };
        let fields: Vec<&str> = fields
            .iter()
            .map(|field| self.body_interner().resolve(field))
            .collect();
        format!("{head} {{ {} }}", fields.join(", "))
    }

    /// Compile one variant group's pattern matrix into a decision tree
    /// (RUE-2080, Maranget): test the leftmost occurrence the first row
    /// constrains, and recurse on the matrix specialized by each constructor
    /// that occurrence is given.
    ///
    /// `rows` is never empty. A constructor's case keeps at least the row that
    /// named the constructor, and the default branch is built only when some
    /// row is a wildcard at the tested occurrence.
    fn compile_group_matrix(
        &self,
        state: &mut GroupDispatch<'_>,
        rows: &[(usize, Vec<MatrixPattern>)],
        columns: &[Vec<PayloadStep>],
        witness: &[Witness],
        ctx: &AnalysisContext,
        match_span: Span,
    ) -> CompileResult<DispatchNode> {
        let (first, first_patterns) = &rows[0];
        let Some(column) = first_patterns
            .iter()
            .position(|pattern| matches!(pattern, MatrixPattern::Constructor { .. }))
        else {
            // Nothing this row requires is left to test, so it matches every
            // value that reaches here and covers the rows below it.
            state.reached[*first] = true;
            let covering = state.group.rows[*first].span;
            for (row, _) in &rows[1..] {
                state.shadowed_by[*row].get_or_insert(covering);
            }
            return Ok(DispatchNode::Row(*first));
        };
        let MatrixPattern::Constructor { enum_id, .. } = first_patterns[column] else {
            unreachable!("the chosen column holds a constructor")
        };
        let def = self.body_type_pool().enum_def(enum_id);
        let external_non_exhaustive = def.is_non_exhaustive && def.file_id != ctx.current_file_id;

        // The constructors some row names at this occurrence, in the order the
        // arms name them, so the dispatch keeps source order.
        let mut tested: Vec<u32> = Vec::new();
        let mut has_wildcard_row = false;
        for (_, patterns) in rows {
            match &patterns[column] {
                MatrixPattern::Constructor { variant_index, .. } => {
                    if !tested.contains(variant_index) {
                        tested.push(*variant_index);
                    }
                }
                MatrixPattern::Wildcard => has_wildcard_row = true,
            }
        }
        let complete = !external_non_exhaustive && tested.len() == def.variant_count();
        if !complete && !has_wildcard_row {
            // No row covers the variants left over at this occurrence, so the
            // match is not exhaustive (4.7:39). Each missing pattern is spelled
            // in full: the arms' shared head, this occurrence holding one
            // uncovered variant, and `_` everywhere the matrix left open.
            let missing: Vec<String> = (0..def.variant_count() as u32)
                .filter(|variant| !tested.contains(variant))
                .map(|variant| {
                    let arity = def.variant_payload(variant as usize).len();
                    let filled = fill_witness_hole(
                        witness,
                        column,
                        Witness::Constructor {
                            enum_id,
                            variant_index: variant,
                            fields: vec![Witness::Wildcard; arity],
                        },
                    );
                    self.spell_witness(&state.group.head, &filled)
                })
                .collect();
            let error = CompileError::new(ErrorKind::NonExhaustiveMatch, match_span)
                .with_label("this payload pattern is not exhaustive", state.group.span);
            return Err(if missing.is_empty() {
                error
            } else {
                error.with_help(format!("missing patterns: {}", missing.join(", ")))
            });
        }

        let mut cases = Vec::with_capacity(tested.len());
        for variant in tested.iter().copied() {
            let payload = def.variant_payload(variant as usize).to_vec();
            // Testing this occurrence replaces its column with one column per
            // payload position of the constructor it now holds.
            let mut case_columns = Vec::with_capacity(columns.len() + payload.len());
            case_columns.extend_from_slice(&columns[..column]);
            for (field, field_type) in payload.iter().copied().enumerate() {
                let mut path = columns[column].clone();
                path.push(PayloadStep {
                    enum_id,
                    variant_index: variant,
                    field: field as u32,
                    field_type,
                });
                case_columns.push(path);
            }
            case_columns.extend_from_slice(&columns[column + 1..]);
            let case_witness = fill_witness_hole(
                witness,
                column,
                Witness::Constructor {
                    enum_id,
                    variant_index: variant,
                    fields: vec![Witness::Hole; payload.len()],
                },
            );
            let mut case_rows = Vec::with_capacity(rows.len());
            for (row, patterns) in rows {
                let expanded = match &patterns[column] {
                    MatrixPattern::Constructor {
                        variant_index,
                        fields,
                        ..
                    } => {
                        if *variant_index != variant {
                            continue;
                        }
                        fields.clone()
                    }
                    // A row that binds this occurrence accepts every
                    // constructor it can hold, and requires nothing of the
                    // positions the test opened up.
                    MatrixPattern::Wildcard => vec![MatrixPattern::Wildcard; payload.len()],
                };
                let mut case_patterns = Vec::with_capacity(patterns.len() + payload.len());
                case_patterns.extend_from_slice(&patterns[..column]);
                case_patterns.extend(expanded);
                case_patterns.extend_from_slice(&patterns[column + 1..]);
                case_rows.push((*row, case_patterns));
            }
            cases.push((
                variant,
                self.compile_group_matrix(
                    state,
                    &case_rows,
                    &case_columns,
                    &case_witness,
                    ctx,
                    match_span,
                )?,
            ));
        }

        let default = if complete {
            None
        } else {
            // Every variant no case names is left to the rows that bind this
            // occurrence rather than testing it.
            let default_columns: Vec<Vec<PayloadStep>> = columns[..column]
                .iter()
                .chain(&columns[column + 1..])
                .cloned()
                .collect();
            let default_witness = fill_witness_hole(witness, column, Witness::Wildcard);
            let default_rows: Vec<(usize, Vec<MatrixPattern>)> = rows
                .iter()
                .filter(|(_, patterns)| matches!(patterns[column], MatrixPattern::Wildcard))
                .map(|(row, patterns)| {
                    (
                        *row,
                        patterns[..column]
                            .iter()
                            .chain(&patterns[column + 1..])
                            .cloned()
                            .collect(),
                    )
                })
                .collect();
            Some(Box::new(self.compile_group_matrix(
                state,
                &default_rows,
                &default_columns,
                &default_witness,
                ctx,
                match_span,
            )?))
        };

        Ok(DispatchNode::Test {
            path: columns[column].clone(),
            enum_id,
            cases,
            default,
        })
    }

    /// Spell one witness as source: the group's shared head and its payload
    /// positions, with `_` for every position the witness leaves open.
    fn spell_witness(&self, head: &str, slots: &[Witness]) -> String {
        let positions: Vec<String> = slots
            .iter()
            .map(|slot| self.spell_witness_slot(slot))
            .collect();
        format!("{head}({})", positions.join(", "))
    }

    /// Spell one payload position of a witness.
    fn spell_witness_slot(&self, slot: &Witness) -> String {
        match slot {
            Witness::Hole | Witness::Wildcard => "_".to_string(),
            Witness::Constructor {
                enum_id,
                variant_index,
                fields,
            } => {
                let def = self.body_type_pool().enum_def(*enum_id);
                let name = format!(
                    "{}.{}",
                    self.format_type_name(Type::new_enum(*enum_id)),
                    def.variants[*variant_index as usize].as_ref()
                );
                if fields.is_empty() {
                    name
                } else {
                    let positions: Vec<String> = fields
                        .iter()
                        .map(|field| self.spell_witness_slot(field))
                        .collect();
                    format!("{name}({})", positions.join(", "))
                }
            }
        }
    }

    /// Assemble one variant group's selector. The decision tree yields the
    /// source-order arm ordinal; one flat body dispatch is emitted for the
    /// whole match after all group selectors have been combined.
    fn emit_group_selector(
        air: &mut Air,
        group: &VariantGroup,
        tree: &DispatchNode,
        scrutinee: AirRef,
    ) -> CompileResult<AirRef> {
        Self::emit_dispatch_node(air, group, tree, scrutinee)
    }

    /// Emit one node of a group's decision tree, as a match on the occurrence
    /// it tests whose arms are the sub-trees, or the source ordinal of the arm a leaf
    /// selects.
    fn emit_dispatch_node(
        air: &mut Air,
        group: &VariantGroup,
        node: &DispatchNode,
        scrutinee: AirRef,
    ) -> CompileResult<AirRef> {
        match node {
            DispatchNode::Row(index) => Ok(air.add_inst(AirInst {
                data: AirInstData::Const(group.rows[*index].arm_index as u64),
                ty: Type::I32,
                span: group.rows[*index].span,
            })),
            DispatchNode::Test {
                path,
                enum_id,
                cases,
                default,
            } => {
                // The tested occurrence is projected out of the scrutinee at
                // the node that tests it, and only there: every path reaching
                // this node established the variants the projection walks
                // through, and the projection dominates its one use.
                let occurrence = path.iter().fold(scrutinee, |base, step| {
                    air.add_inst(AirInst {
                        data: AirInstData::EnumPayloadGet {
                            base,
                            enum_id: step.enum_id,
                            variant_index: step.variant_index,
                            field_index: step.field,
                        },
                        ty: step.field_type,
                        span: group.span,
                    })
                });
                let mut arms = Vec::with_capacity(cases.len() + 1);
                for (variant_index, case) in cases {
                    let body = Self::emit_dispatch_node(air, group, case, scrutinee)?;
                    arms.push((
                        AirPattern::EnumVariant {
                            enum_id: *enum_id,
                            variant_index: *variant_index,
                        },
                        body,
                    ));
                }
                if let Some(default) = default {
                    let body = Self::emit_dispatch_node(air, group, default, scrutinee)?;
                    arms.push((AirPattern::Wildcard, body));
                }
                Ok(air.add_match(occurrence, &arms, Type::I32, group.span)?)
            }
        }
    }

    /// Materialize the payload bindings of a tuple-variant match pattern
    /// (`Circle(r)`) into fresh locals in the current (arm) scope, returning
    /// the AIR statement refs (StorageLive + Alloc per binding) that must run
    /// before the arm body (RUE-221, ADR-0038).
    ///
    /// EVERY payload position of a payload-carrying variant is materialized,
    /// including the ones that bind no source name (RUE-1592, ratified
    /// 2026-08-22). A `_` position — and every position of the all-wildcard
    /// *bare* variant pattern `E.A` (spec 4.7:30's bare-path carve-out) —
    /// becomes a fresh **unnameable** binding, exactly as the formal core's §2
    /// elaboration note states: it is registered in no scope, so nothing can
    /// name or consume it, but it owns a real frame slot and is therefore
    /// dropped by the ordinary §5.6 scope-exit machinery at the ARM'S END,
    /// interleaved with its named siblings in reverse declaration order.
    /// A linear such field can never discharge its must-consume obligation,
    /// so it is rejected here (E0486).
    ///
    /// Returns an empty vector only for a pattern that is not a path pattern,
    /// or for a discriminant-only variant (no payload to materialize) — the
    /// two cases where the caller's whole-scrutinee drop still applies.
    ///
    /// The level carries the enum and variant `place_match_arm` already
    /// resolved for it, so nothing is resolved twice, along with the payload
    /// positions a nested pattern decomposes (RUE-2053, RUE-2080): those bind
    /// nothing here, because the level that matches each of them binds its own
    /// positions instead.
    fn materialize_match_bindings(
        &mut self,
        air: &mut Air,
        level: &ArmLevel<'_>,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<Vec<u32>> {
        let (pattern, enum_id, variant_index, nested_positions, scrutinee_ref) = match level {
            ArmLevel::Variant {
                pattern,
                scrutinee,
                enum_id,
                variant_index,
                nested,
            } => (*pattern, *enum_id, *variant_index, nested, *scrutinee),
            // A struct pattern (4.7:42) binds the matched value to its hidden
            // local — the temporary a let statement's struct pattern binds
            // (5.1:21) — and the arm body's leading `let`s move or copy each
            // field out of it. Whatever the local still owns at the arm's end
            // is dropped then, so the value is fully accounted for and the
            // caller's whole-scrutinee drop must not run.
            ArmLevel::Struct {
                pattern,
                scrutinee,
                ty,
            } => {
                let RirPattern::Struct { local, span, .. } = pattern else {
                    unreachable!("a struct level holds a struct pattern")
                };
                let (local, span) = (*local, *span);
                let (slot, storage_live, alloc) =
                    self.allocate_local_storage(air, *scrutinee, *ty, span, ctx)?;
                ctx.insert_local(
                    local,
                    LocalVar {
                        slot,
                        ty: *ty,
                        is_mut: false,
                        span,
                        // Nothing can name the local, and a pattern over a
                        // field-less struct reads nothing from it.
                        allow_unused: true,
                    },
                );
                self.record_linear_pattern_temporary(local, *ty, ctx);
                return Ok(vec![storage_live.as_u32(), alloc.as_u32()]);
            }
        };
        let RirPattern::Path {
            variant,
            elements,
            span,
            ..
        } = pattern
        else {
            return Ok(Vec::new());
        };
        let pattern_span = *span;
        let def = self.body_type_pool().enum_def(enum_id);
        let variant_name = self.body_interner().resolve(&*variant).to_string();
        let enum_name = self.format_type_name(Type::new_enum(enum_id));
        let payload = def.variant_payload(variant_index as usize).to_vec();

        // The bare-path carve-out (spec 4.7:30, RUE-1592): a payload-carrying
        // variant written with no binding list at all (`E.A`) IS the
        // all-wildcard form `E.A(_, …, _)`, so it is exempt from the arity
        // rule rather than being an arity error. Every other pattern must
        // supply exactly as many binding positions as the variant's arity —
        // `E.A(x, y)` on an arity-1 variant stays E0207.
        let bare_path = elements.is_empty();
        if !bare_path && elements.len() != payload.len() {
            return Err(CompileError::new(
                ErrorKind::WrongArgumentCount {
                    expected: payload.len(),
                    found: elements.len(),
                },
                pattern_span,
            ));
        }

        // A discriminant-only variant has nothing to materialize. The caller's
        // whole-scrutinee drop (the RUE-238 guard) covers such an arm, exactly
        // as it covers a bare `_` arm.
        if payload.is_empty() {
            return Ok(Vec::new());
        }

        // Every payload binding must be a fresh name (spec 4.7:30). Reusing an
        // identifier — `Rect(w, w)` — silently shadows the earlier binding and
        // discards its value, so reject it (E0484, analogous to Rust E0416)
        // rather than losing a field (RUE-269). The `_` discard (RUE-601) is
        // exempt: it binds nothing, so any number may repeat (`Rect(_, _)`).
        let binders = |elements: &[rue_rir::RirPatternElement]| -> Vec<Option<Spur>> {
            elements
                .iter()
                .map(|element| match element {
                    rue_rir::RirPatternElement::Binding(name) => Some(*name),
                    rue_rir::RirPatternElement::Nested(_) => None,
                })
                .collect()
        };
        let binders = binders(elements);
        for (i, name) in binders.iter().enumerate() {
            let Some(name) = name else {
                continue;
            };
            if self.body_interner().resolve(name) == "_" {
                continue;
            }
            if binders
                .iter()
                .take(i)
                .any(|existing| existing.as_ref() == Some(name))
            {
                return Err(CompileError::new(
                    ErrorKind::DuplicatePatternBinding {
                        name: self.body_interner().resolve(name).to_string(),
                    },
                    pattern_span,
                ));
            }
        }

        // Every payload position — named, `_`-discarded, or covered by the
        // bare-path form — is moved out of the scrutinee into its own frame
        // slot, so the arm's binding statements always suppress the
        // whole-scrutinee drop (the RUE-238 guard at the call site) and the
        // payload is accounted for field by field. An enum's drop glue is
        // exactly "drop the active variant's payload" (6.3:20), so the two
        // accountings coincide; what differs is *when* and in what order,
        // which is the RUE-1592 ruling below.
        let mut stmts: Vec<u32> = Vec::with_capacity(payload.len() * 2);
        for (i, field_ty) in payload.iter().copied().enumerate() {
            // A position a nested pattern occupies is accounted for by the
            // level that matches it (RUE-2053): that level binds the field's
            // own positions, so nothing is bound or dropped here.
            if nested_positions.contains(&(i as u32)) {
                continue;
            }
            // The source name at this position, or `None` when the position
            // binds nothing: an explicit `_` discard (RUE-601), or any
            // position of the bare-path all-wildcard form `E.A` (RUE-1592).
            let binding_name = if bare_path {
                None
            } else {
                let name = binders[i];
                name.filter(|name| self.body_interner().resolve(name) != "_")
            };

            // A non-binding position is a fresh UNNAMEABLE binding (formal
            // core §2; RUE-1592, ratified 2026-08-22) — not an eager
            // extract-and-drop (the pre-RUE-1592 behavior), and not a leak
            // into the scrutinee's own drop. It owns a slot like any other
            // binding, so §5.6 drops it at the ARM'S END in reverse
            // declaration order, interleaved with its named siblings.
            //
            // Nothing can name it, so a LINEAR field here could never
            // discharge its must-consume obligation (3.8:52). Rather than let
            // the ordinary machinery report an unnameable binding, reject the
            // position up front with a diagnostic that names the variant and
            // the position (E0486) and points at the escape hatches.
            if binding_name.is_none() && self.type_requires_consumption(field_ty) {
                let position = format!("field {i} of `{enum_name}.{variant_name}`");
                let err = CompileError::new(
                    ErrorKind::LinearPayloadDiscarded {
                        position,
                        type_name: self.format_type_name(field_ty),
                    },
                    pattern_span,
                )
                .with_help(if bare_path {
                    "bind the payload — `Enum.Variant(x, ...)` — and consume each linear field, \
                     or `@drop` it"
                } else {
                    "replace `_` with a name and consume the value, or `@drop` it"
                });
                return Err(self.attach_infectious_linear_note(err, field_ty));
            }

            // Read the payload field out of the value this level matched.
            let get_ref = air.add_inst(AirInst {
                data: AirInstData::EnumPayloadGet {
                    base: scrutinee_ref,
                    enum_id,
                    variant_index,
                    field_index: i as u32,
                },
                ty: field_ty,
                span: pattern_span,
            });

            // Allocate the binding through the canonical local-storage owner,
            // then register the match arm's source-level name in this scope.
            // An unnameable binding skips only that registration: it is in no
            // scope, so no expression can refer to it, while its slot still
            // participates in scope-exit drop elaboration.
            let (slot, storage_live, alloc) =
                self.allocate_local_storage(air, get_ref, field_ty, pattern_span, ctx)?;
            if let Some(binding_name) = binding_name {
                ctx.insert_local(
                    binding_name,
                    LocalVar {
                        slot,
                        ty: field_ty,
                        is_mut: false,
                        span: pattern_span,
                        allow_unused: false,
                    },
                );
            }

            stmts.push(storage_live.as_u32());
            stmts.push(alloc.as_u32());
        }

        Ok(stmts)
    }

    /// Analyze a return statement.
    /// Analyze a `yield` — the exit form of a place-returning accessor body
    /// (ADR-0062). Outside an accessor body it is E0256; inside one, only the
    /// body's single trailing `yield` is legal (E0254 otherwise). The
    /// trailing `yield` of an *inlined* accessor body never reaches this
    /// dispatch — call-site expansion consumes it directly as a place — so
    /// this arm covers the standalone compilation of the accessor itself,
    /// where the yielded place is validated and the exit lowers to an
    /// unreachable trap (every real call site inlines the body; no
    /// out-of-line accessor is ever invoked, which is what keeps this
    /// construct free of any new call shape or ABI).
    fn analyze_yield(
        &mut self,
        air: &mut Air,
        operand: InstRef,
        inst_ref: InstRef,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        let Some(trailing) = ctx.accessor_trailing_yield else {
            return Err(CompileError::new(ErrorKind::YieldOutsideAccessor, span));
        };
        if trailing != inst_ref {
            return Err(CompileError::new(
                crate::declaration_validation::accessor_exit_error(AccessorExitForm::SecondYield),
                span,
            ));
        }

        // Trusted std accessors may yield the checked pointer-to-place bridge.
        // Analyze the checked expression normally (so checked-depth and all
        // pointer rules remain authoritative), then retain its pointer value
        // as an indirect AIR place base. Mandatory accessor splicing embeds
        // that ordinary place in the caller CFG; no accessor ABI is involved.
        let bridge = match &self.body_rir_ref().get(operand).data {
            InstData::Checked { expr, .. } => matches!(
                &self.body_rir_ref().get(*expr).data,
                InstData::Intrinsic { name, .. } if *name == self.known_symbols().intrinsic(IntrinsicName::Place)
            ),
            _ => false,
        };
        if bridge {
            let pointer = self.analyze_inst(air, operand, ctx)?;
            let pointee = if let Some(id) = pointer.ty.as_ptr_const() {
                self.body_type_pool().ptr_const_def(id)
            } else if let Some(id) = pointer.ty.as_ptr_mut() {
                self.body_type_pool().ptr_mut_def(id)
            } else {
                return Err(CompileError::new(
                    accessor_yield_root_error(&AccessorYieldRootForm::Value),
                    span,
                ));
            };
            let place = air.make_place(AirPlaceBase::Indirect(pointer.air_ref), pointee, [])?;
            let read = air.add_inst(crate::AirInst {
                data: crate::AirInstData::PlaceRead { place },
                ty: pointee,
                span,
            });
            if !ctx.return_type.is_error() && !self.types_compatible(pointee, ctx.return_type) {
                return Err(CompileError::new(
                    ErrorKind::TypeMismatch {
                        expected: self.format_type_name(ctx.return_type),
                        found: self.format_type_name(pointee),
                    },
                    span,
                ));
            }
            return Ok(AnalysisResult::new(read, pointee));
        }

        // The yielded place must be a projection chain rooted at the receiver
        // parameter (E0255). Checked syntactically before the operand is read
        // so a local or temporary is named as such rather than surfacing as a
        // downstream ownership error.
        self.check_yield_rooted_at_receiver(operand, ctx)?;

        // Preserve the yielded receiver projection as the accessor CFG's
        // distinguished return operand. The mandatory CFG splice consumes
        // this `PlaceRead` as a place descriptor before codegen; no accessor
        // return ABI exists (RUE-1208).
        let trace = self.try_trace_place(operand, air, ctx)?.ok_or_else(|| {
            CompileError::new(
                accessor_yield_root_error(&AccessorYieldRootForm::Value),
                span,
            )
        })?;
        // Naming an element is not reading it, but the element must exist:
        // every constant `Index` projection of the yielded place is bounds
        // checked here, as it is on every other traced place path. The yield
        // operand does not go through the expression index path, so without
        // this a constant out-of-range index in an accessor's yield place
        // compiled and trapped at run time (7.1:9, RUE-2263).
        self.check_traced_const_index_bounds(&trace, ctx)?;

        let ty = trace.result_type();
        let place = Self::build_place_ref(air, &trace)?;
        let read = AnalysisResult::new(
            air.add_inst(crate::AirInst {
                data: crate::AirInstData::PlaceRead { place },
                ty,
                span,
            }),
            ty,
        );
        if !ctx.return_type.is_error()
            && !read.ty.is_error()
            && !self.types_compatible(read.ty, ctx.return_type)
        {
            return Err(CompileError::new(
                ErrorKind::TypeMismatch {
                    expected: self.format_type_name(ctx.return_type),
                    found: self.format_type_name(read.ty),
                },
                span,
            ));
        }

        Ok(read)
    }

    /// Walk a yield operand's projection chain to its root and require that
    /// root to be the receiver parameter `self` (ADR-0062, E0255). A nested
    /// method-call link is legal only when it is itself an accessor.
    fn check_yield_rooted_at_receiver(
        &mut self,
        operand: InstRef,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<()> {
        let self_sym = self.intern_body_symbol("self")?;
        let mut current = operand;
        loop {
            let inst = self.body_rir_ref().get(current);
            let span = inst.span;
            match &inst.data {
                InstData::VarRef { name, .. } => {
                    if *name == self_sym {
                        return Ok(());
                    }
                    let root =
                        AccessorYieldRootForm::Named(Arc::from(self.body_interner().resolve(name)));
                    return Err(CompileError::new(accessor_yield_root_error(&root), span));
                }
                InstData::FieldGet { base, .. } => current = *base,
                InstData::IndexGet { base, .. } => current = *base,
                InstData::MethodCall {
                    receiver, method, ..
                } => {
                    // The demanded path holds the receiver's resolved type, so
                    // it decides every link: an unresolvable callee here is a
                    // plain method as far as 6.6:7 is concerned, since a
                    // legal link has to name an accessor.
                    let resolved_method = ctx
                        .resolved_type_of(*receiver)
                        .and_then(|ty| ty.as_struct())
                        .and_then(|struct_id| {
                            self.call_facts().call_method_info(struct_id, *method)
                        });
                    let is_accessor = resolved_method
                        .is_some_and(|info| info.returns_borrow || info.returns_inout);
                    let link = if is_accessor {
                        AccessorMethodLink::Accessor
                    } else {
                        AccessorMethodLink::PlainMethod
                    };
                    if let Some(kind) = accessor_method_link_error(link) {
                        return Err(CompileError::new(kind, span));
                    }
                    current = *receiver;
                }
                _ => {
                    return Err(CompileError::new(
                        accessor_yield_root_error(&AccessorYieldRootForm::Value),
                        span,
                    ));
                }
            }
        }
    }

    fn analyze_return(
        &mut self,
        air: &mut Air,
        inner: Option<InstRef>,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        // An accessor body has exactly one exit form — its trailing `yield`
        // (ADR-0062 phase 1); an early `return` would be a non-diverging exit
        // that bypasses it.
        if ctx.accessor_trailing_yield.is_some() {
            return Err(CompileError::new(
                crate::declaration_validation::accessor_exit_error(AccessorExitForm::Return),
                span,
            ));
        }
        let (inner_air_ref, edge_reachable) = if let Some(inner) = inner {
            // Explicit return with value. A `str`-returning function
            // (ADR-0043 Phase 3, RUE-324) supplies `str` as the expected type so
            // a string-literal `return "..."` materializes as a static-backed,
            // first-class `str` (it cannot dangle, so returning it is sound).
            let ret_ty = ctx.return_type;
            let inner_result = if self.is_str_like(ret_ty) {
                let prev_expected = ctx.expected_type.replace(ret_ty);
                let r = self.analyze_inst(air, inner, ctx);
                ctx.expected_type = prev_expected;
                r?
            } else {
                self.analyze_inst(air, inner, ctx)?
            };
            let inner_ty = inner_result.ty;

            // Two-types model (ADR-0043, RUE-386): an explicit `return <expr>;`
            // in a `str`-returning function must return a first-class `str`,
            // not a buffer or a borrowed view (which would dangle after its
            // storage is dropped). Checked before the generic type-mismatch so
            // the targeted E0495/E0497 wins over E0206.
            if self.is_str_struct(ctx.return_type) {
                self.reject_non_first_class_str(
                    inner,
                    inner_ty,
                    FirstClassStrSite::Return,
                    span,
                    ctx,
                )?;
            }

            // An accessor result is a second-class borrowed place scoped to
            // its full expression (ADR-0062); returning it would let the
            // loan escape the receiver access that justifies it.
            self.reject_accessor_result_escape(
                inner,
                super::analysis::AccessorEscapeSite::Return,
                span,
                ctx,
            )?;

            // Type check: returned value must match function's return type.
            self.require_operand_slot_type(
                ctx.return_type,
                inner_ty,
                inner_result.continues,
                span,
            )?;
            (Some(inner_result.air_ref), inner_result.continues)
        } else {
            // `return;` without expression - only valid for unit-returning functions
            if ctx.return_type != Type::UNIT && !ctx.return_type.is_error() {
                return Err(CompileError::new(
                    ErrorKind::TypeMismatch {
                        expected: self.format_type_name(ctx.return_type),
                        found: "()".to_string(),
                    },
                    span,
                ));
            }
            (None, true)
        };

        // The return ends every open scope: their live bindings — and the
        // by-value parameters — are dropped at this edge (spec 4.9:7), so a
        // linear value any of them holds must already be consumed in the
        // state in force HERE, after the operand's own consumptions
        // (RUE-1614). The enclosing joins exclude this diverging arm, so no
        // scope-exit check ever observes this state; without the edge check a
        // conditional return leaked the value into the return path's unwind
        // drops. An operand that itself diverges never reaches this edge, so
        // its obligation sites report instead (no double-report).
        if edge_reachable {
            self.check_linear_values_at_exit_edge(ctx, 0, true)?;
            ctx.divergence_kinds.insert(DivergenceKind::Exit);
        }

        let air_ref = air.add_inst(AirInst {
            data: AirInstData::Ret(inner_air_ref),
            ty: Type::NEVER, // Return expressions have Never type
            span,
        });
        Ok(AnalysisResult::diverged(air_ref, Type::NEVER))
    }

    /// Retain a failed statement only for diagnostic recovery. A failed or
    /// dependent binding still shadows its predecessor, but owns no AIR value.
    fn recover_statement_placeholder(
        &mut self,
        air: &mut Air,
        inst_ref: InstRef,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        let inst = self.body_rir_ref().get(inst_ref);
        let span = inst.span;
        let failed_binding = match &inst.data {
            InstData::Alloc {
                name: Some(name),
                is_mut,
                ..
            } => Some((*name, *is_mut)),
            _ => None,
        };
        if let Some((name, is_mut)) = failed_binding {
            let slot = self.reserve_local_frame_slots(&mut ctx.next_slot, 1, span)?;
            ctx.poison_failed_binding(name, slot, is_mut, span);
        }
        let air_ref = air.add_inst(AirInst {
            data: AirInstData::UnitConst,
            ty: Type::ERROR,
            span,
        });
        Ok(AnalysisResult::new(air_ref, Type::ERROR))
    }

    /// The error a failed top-level body statement stops the body with.
    /// `recovery_poisoned_names` are the bindings poisoned so far only
    /// because inference recovery decided their types.
    ///
    /// Body-wide inference has already typed the statements after it, so
    /// their inference failures are independent of the stop unless they read
    /// a binding the stopped statement, or a later failed statement, would
    /// have poisoned. Those independent failures follow the stopping error in
    /// the recovery ledger, which then owns the error as its terminal entry.
    /// Only a source diagnostic is ordered this way. Cancellation, resource,
    /// input, publication and internal failures keep their authority as the
    /// body's first error.
    fn stop_body_statement(
        &mut self,
        error: CompileError,
        stopped: &[InstRef],
        recovery_poisoned_names: &AHashSet<Spur>,
        ctx: &AnalysisContext,
    ) -> CompileError {
        let Some((&stopped_statement, later)) = stopped.split_first() else {
            return error;
        };
        if ctx.statement_recovery_depth != 1
            || ctx.inference_statement_errors.is_empty()
            || !super::ordinary_engine::is_source_diagnostic(&error)
        {
            return error;
        }
        let bound_name =
            |engine: &Self, statement: InstRef| match engine.body_rir_ref().get(statement).data {
                InstData::Alloc { name, .. } => name,
                _ => None,
            };
        let mut tainted = AHashSet::new();
        // A binding poisoned only because inference recovery decided its
        // type is not a failed binding: the failure that decided it is
        // reported at its own statement, as `analyze_block` treats it.
        let mut rebound = recovery_poisoned_names.clone();
        tainted.extend(bound_name(self, stopped_statement));
        let mut trailing = Vec::new();
        for &statement in later {
            let failures = ctx.inference_statement_errors.failures.get(&statement);
            let reads_tainted =
                statement_reads_names(self.body_rir_ref(), statement, &tainted, &rebound, ctx);
            if let Some(failures) = failures
                && !reads_tainted
            {
                trailing.extend(failures.iter().cloned());
            }
            if let Some(name) = bound_name(self, statement) {
                rebound.insert(name);
                if reads_tainted || failures.is_some() {
                    tainted.insert(name);
                } else {
                    tainted.remove(&name);
                }
            }
        }
        let recovered_errors = self.body_analysis_recovered_errors_mut();
        if trailing.is_empty()
            || recovered_errors.len() + 1 + trailing.len()
                > super::ordinary_engine::BODY_ANALYSIS_DIAGNOSTIC_BUDGET
        {
            return error;
        }
        recovered_errors.push(error.clone());
        recovered_errors.extend(trailing);
        error
    }

    /// The source-first recovered inference failure the recovery ledger does
    /// not hold yet, or the source-first failure when it holds them all.
    fn first_unreported_inference_failure(&mut self, ctx: &AnalysisContext) -> CompileError {
        let mut failures = ctx
            .inference_statement_errors
            .failures
            .values()
            .flatten()
            .collect::<Vec<_>>();
        failures.sort_by_key(|error| error.span().map(|span| span.start));
        let recovered_errors = self.body_analysis_recovered_errors_mut();
        failures
            .iter()
            .find(|error| !recovered_errors.contains(error))
            .or(failures.first())
            .map(|error| (*error).clone())
            .expect("a poisoned statement implies a recovered inference failure")
    }

    /// Analyze a block expression.
    fn analyze_block(
        &mut self,
        air: &mut Air,
        instructions: &rue_rir::RirBlockInstsRange,
        span: Span,
        ctx: &mut AnalysisContext,
    ) -> CompileResult<AnalysisResult> {
        ctx.statement_recovery_depth = ctx.statement_recovery_depth.saturating_add(1);
        let prior_divergence = ctx.divergence_kinds;
        ctx.divergence_kinds = DivergenceKinds::NONE;
        // Get the instruction refs from extra data
        let inst_refs = self.body_rir_ref().block_insts(instructions).to_vec();
        // Push a new scope for this block.
        ctx.push_scope();

        // Process all instructions in the block
        let mut statements = Vec::new();
        let mut last_result: Option<AnalysisResult> = None;
        let mut diverged = false;
        let mut reachable_divergence = DivergenceKinds::NONE;
        let mut diverged_context: Option<AnalysisContext> = None;
        // Top-level bindings poisoned only because inference recovery
        // decided their types.
        let mut recovery_poisoned_names = AHashSet::new();
        let num_insts = inst_refs.len();
        for (i, inst_ref) in inst_refs.iter().copied().enumerate() {
            let is_last = i == num_insts - 1;
            // Statement recovery runs over the types body-wide inference
            // resolved. Inference failures it recovered from are attributed
            // to the top-level statements containing them and reported below
            // in place of analyzing those statements.
            // Each statement is its own sequencing boundary. Clear the
            // transient edge classification so a dead suffix cannot change
            // the kind captured at the first reachable divergence.
            ctx.divergence_kinds = DivergenceKinds::NONE;
            let recovery_facts = (self.body_analysis_error_recovery()
                && ctx.statement_recovery_depth == 1)
                .then(|| statement_recovery_facts(self.body_rir_ref(), inst_ref, ctx));
            // ERROR locals preserve failed bindings, not inferred values. Do
            // not pass their reads to ordinary consumers, which legitimately
            // require resolved types. A safe dependent statement can retain a
            // placeholder; control flow or ownership effects instead end this
            // recovery attempt with the diagnostic that owns the poison.
            //
            // A binding poisoned only because inference recovery decided its
            // type owns no diagnostic; the failure that decided it does. A
            // statement with inference failures is silenced by the failed
            // bindings it reads or assigns, and by no other poison.
            let inference_failures = (ctx.statement_recovery_depth == 1)
                .then(|| ctx.inference_statement_errors.failures.get(&inst_ref))
                .flatten();
            let reads_poison = match inference_failures {
                Some(_) => !poisoned_uses(self.body_rir_ref(), inst_ref, ctx)
                    .is_subset(&recovery_poisoned_names),
                None => recovery_facts
                    .as_ref()
                    .is_some_and(|facts| facts.reads_poison),
            };
            // This statement's binding, whatever becomes of it, shadows a
            // recovery-poisoned binding of the same name.
            if ctx.statement_recovery_depth == 1
                && let InstData::Alloc {
                    name: Some(name), ..
                } = self.body_rir_ref().get(inst_ref).data
            {
                recovery_poisoned_names.remove(&name);
            }
            if reads_poison
                && let Some(error) = match self.body_analysis_recovered_errors_mut().first() {
                    Some(error) => Some(error.clone()),
                    None if !ctx.inference_statement_errors.is_empty() => {
                        Some(self.first_unreported_inference_failure(ctx))
                    }
                    None => None,
                }
            {
                if !recovery_facts.as_ref().expect("recovery facts").safe {
                    return Err(error);
                }
                let result = self.recover_statement_placeholder(air, inst_ref, ctx)?;
                if is_last {
                    last_result = Some(result);
                } else {
                    statements.push(result.air_ref);
                }
                continue;
            }
            // A statement inference failed in is reported with inference's
            // diagnostics and poisoned like any failed statement: its types
            // carry the unifier's ERROR recovery, which no semantic consumer
            // may read. A statement whose types that recovery decided is
            // poisoned silently; its cause is reported at its own statement.
            // A statement recovery cannot represent stops the body at its
            // first failure, or at the first failure still unreported.
            let representable = recovery_facts.as_ref().is_some_and(|facts| facts.safe)
                && !matches!(
                    self.body_rir_ref().get(inst_ref).data,
                    rue_rir::InstData::Ret(_)
                        | rue_rir::InstData::Break { .. }
                        | rue_rir::InstData::Continue
                );
            if ctx.statement_recovery_depth == 1
                && ctx.inference_statement_errors.poisoned.contains(&inst_ref)
            {
                if !representable {
                    return Err(self.first_unreported_inference_failure(ctx));
                }
                let result = self.recover_statement_placeholder(air, inst_ref, ctx)?;
                if let InstData::Alloc {
                    name: Some(name), ..
                } = self.body_rir_ref().get(inst_ref).data
                {
                    recovery_poisoned_names.insert(name);
                }
                if is_last {
                    last_result = Some(result);
                } else {
                    statements.push(result.air_ref);
                }
                continue;
            }
            if let Some(failures) = inference_failures {
                let first = failures
                    .first()
                    .cloned()
                    .expect("an attributed statement has an inference failure");
                if !representable {
                    return Err(self.stop_body_statement(
                        first,
                        &inst_refs[i..],
                        &recovery_poisoned_names,
                        ctx,
                    ));
                }
                let recovered_errors = self.body_analysis_recovered_errors_mut();
                if recovered_errors.len() + failures.len()
                    > super::ordinary_engine::BODY_ANALYSIS_DIAGNOSTIC_BUDGET
                {
                    return Err(CompileError::without_span(
                        ErrorKind::CompilerResourceLimit(format!(
                            "body analysis exceeded the recovery diagnostic limit of {}",
                            super::ordinary_engine::BODY_ANALYSIS_DIAGNOSTIC_BUDGET
                        )),
                    ));
                }
                recovered_errors.extend(failures.iter().cloned());
                let result = self.recover_statement_placeholder(air, inst_ref, ctx)?;
                if is_last {
                    last_result = Some(result);
                } else {
                    statements.push(result.air_ref);
                }
                continue;
            }
            // Only a statement recovery can represent is rolled back, so only
            // it pays for a checkpoint. Cloning the context costs as much as
            // the locals bound so far; a checkpoint per statement made a
            // recovering body quadratic in its length.
            let recovery_checkpoint = representable.then(|| (air.checkpoint(), ctx.clone()));
            // Each non-tail statement is a nested full expression. Enclosing
            // accessor loans remain active through it, but completed reads and
            // exclusive uses belong to the enclosing expression and must not
            // enter the child. The tail expression remains part of the
            // enclosing full expression and therefore needs no boundary.
            let boundary = (!is_last).then(|| ctx.ownership.enter_full_expression());
            let outcome = if is_last {
                self.analyze_inst(air, inst_ref, ctx)
            } else {
                ctx.with_expected_type(None, |ctx| self.analyze_inst(air, inst_ref, ctx))
            };
            if let Some(boundary) = boundary {
                ctx.ownership.exit_full_expression(boundary);
            }
            let result = match outcome {
                Ok(result) => result,
                Err(error) if representable && self.body_analysis_error_is_recoverable(&error) => {
                    // A failed return/break/continue cannot be represented by
                    // a continuing ERROR value: doing so would invent a
                    // fallthrough edge and make later ownership checks
                    // authoritative. Those control-flow statements remain
                    // fatal and are handled by the next match arm.
                    let (air_checkpoint, ctx_checkpoint) = recovery_checkpoint
                        .expect("body-analysis recovery checkpoint must accompany recovery mode");
                    air.rollback(air_checkpoint);
                    *ctx = ctx_checkpoint;
                    let recovered_errors = self.body_analysis_recovered_errors_mut();
                    if recovered_errors.len()
                        >= super::ordinary_engine::BODY_ANALYSIS_DIAGNOSTIC_BUDGET
                    {
                        return Err(CompileError::without_span(
                            ErrorKind::CompilerResourceLimit(format!(
                                "body analysis exceeded the recovery diagnostic limit of {}",
                                super::ordinary_engine::BODY_ANALYSIS_DIAGNOSTIC_BUDGET
                            )),
                        ));
                    }
                    recovered_errors.push(error);
                    self.recover_statement_placeholder(air, inst_ref, ctx)?
                }
                Err(error) => {
                    return Err(self.stop_body_statement(
                        error,
                        &inst_refs[i..],
                        &recovery_poisoned_names,
                        ctx,
                    ));
                }
            };

            let mut statement_divergence = ctx.divergence_kinds;
            if !diverged && !result.continues && statement_divergence.has_other() {
                // Validate the generic edge before any enclosing join can
                // replace its ownership state, then keep only provenance that
                // still needs downstream handling. A checked generic edge is
                // not allowed to contaminate a later explicit panic path.
                self.check_linear_values_at_unchecked_divergence(ctx)?;
                statement_divergence = statement_divergence.without_other();
                ctx.divergence_kinds = ctx.divergence_kinds.without_other();
            }
            if !diverged {
                reachable_divergence = reachable_divergence.union(statement_divergence);
            }

            if is_last {
                last_result = Some(result);
                if !result.continues && !diverged {
                    diverged = true;
                    diverged_context = Some(ctx.clone());
                }
            } else {
                // A non-final statement's value is discarded. Discarding a
                // value that carries a linear value would implicitly drop it
                // (`make_linear();` — RUE-176), which linearity forbids.
                self.reject_discarded_linear_value(result.ty, inst_ref)?;
                statements.push(result.air_ref);
                // The remaining instructions are still analyzed above so
                // unreachable-code diagnostics and ordinary semantic errors
                // remain intact. Once a statement diverges, however, no tail
                // reaches the block exit: its outgoing ownership state is
                // bottom and its synthesized block type is Never, even when
                // the parser supplied a synthetic unit tail.
                if !result.continues && !diverged {
                    diverged = true;
                    diverged_context = Some(ctx.clone());
                }
            }
        }

        // Instructions after a diverging statement are analyzed for
        // diagnostics, but their moves belong to no reachable path. Restore
        // the state at the divergence before the block's scope checks and
        // enclosing joins observe it.
        // Check live obligations against the snapshot, while retaining the
        // current context for dead-suffix diagnostics and append-only data.
        let reachable_moves = diverged_context
            .as_ref()
            .map(|reachable| reachable.ownership.moved_vars.clone());
        if diverged_context.is_some() {
            // Unchecked divergent edges were validated at the edge, while an
            // explicit panic edge has no scope-exit obligation. Keep only the
            // reachable ownership snapshot for the enclosing join.
        } else {
            self.check_unconsumed_linear_values(ctx)?;
        }

        // Check for unused variables before popping scope
        self.check_unused_locals_in_current_scope(ctx);

        if let Some(moves) = reachable_moves {
            ctx.ownership.moved_vars = moves;
        }
        if let Some(reachable_context) = diverged_context.as_ref() {
            // Dead suffixes are still analyzed for diagnostics, but their
            // break/continue snapshots cannot reach the enclosing join. Keep
            // the snapshots from the first reachable divergence while
            // preserving `broke` from the full analysis: loop typing is
            // syntactic even when a break occurs only in unreachable code
            // (4.8:21).
            assert_eq!(
                reachable_context.ownership.loop_break_stack.len(),
                ctx.ownership.loop_break_stack.len()
            );
            let mut reachable_edges = reachable_context.ownership.loop_break_stack.clone();
            for (reachable, analyzed) in reachable_edges
                .iter_mut()
                .zip(&ctx.ownership.loop_break_stack)
            {
                reachable.broke |= analyzed.broke;
            }
            ctx.ownership.loop_break_stack = reachable_edges;
        }
        // Pop scope to remove block-scoped variables. The reachable move
        // state is restored first so this frame removes dead locals and
        // restores any shadowed outer bindings normally.
        ctx.pop_scope();
        // Handle empty blocks - they evaluate to Unit
        let last = match last_result {
            Some(result) => result,
            None => {
                // Empty block: create a UnitConst
                let air_ref = air.add_inst(AirInst {
                    data: AirInstData::UnitConst,
                    ty: Type::UNIT,
                    span,
                });
                AnalysisResult::new(air_ref, Type::UNIT)
            }
        };

        ctx.statement_recovery_depth = ctx
            .statement_recovery_depth
            .checked_sub(1)
            .expect("semantic block recovery depth underflow");
        ctx.divergence_kinds = prior_divergence.union(reachable_divergence);

        // Only create a Block instruction if there are statements;
        // otherwise just return the value directly (optimization)
        if statements.is_empty() {
            Ok(if diverged && last.continues {
                AnalysisResult::diverged(last.air_ref, Type::NEVER)
            } else {
                last
            })
        } else {
            let ty = if diverged { Type::NEVER } else { last.ty };
            let air_ref = air.add_block(&statements, last.air_ref, ty, span)?;
            Ok(AnalysisResult::with_continues(air_ref, ty, !diverged))
        }
    }
}

/// The value an integer pattern denotes: the magnitude its literal spells,
/// negated when the pattern is written with a leading `-`. The magnitude is
/// carried unsigned so `-9223372036854775808` names `i64::MIN` without the
/// operand itself having to be representable; the i128 arithmetic is what
/// makes that exact rather than a wrapping trick.
fn pattern_int_denoted(value: u64, negative: bool) -> i128 {
    let magnitude = i128::from(value);
    if negative { -magnitude } else { magnitude }
}

#[cfg(test)]
mod pattern_materialization_tests {
    /// RUE-1661: `analyze_match` materializes owned patterns exactly once —
    /// the per-arm loop whose AIR lowering consumes owned binding lists. The
    /// comptime-selection scans, the pruned-arm warning pass, and the
    /// expected-scrutinee probe all iterate the borrowed `RirPatternView`,
    /// so a reintroduced whole-arm clone fails here.
    #[test]
    fn analyze_match_materializes_patterns_once() {
        let production = include_str!("control_flow.rs")
            .split_once("mod pattern_materialization_tests")
            .expect("this test module marks the end of production code")
            .0;
        assert_eq!(
            production.matches("pattern.to_owned()").count(),
            1,
            "only the per-arm analysis loop may materialize owned patterns"
        );
        let probe = production
            .split_once("let path_pattern_type_names")
            .expect("expected-scrutinee probe exists")
            .1;
        assert!(
            probe
                .split_once("let expected_scrutinee")
                .expect("probe feeds the expected-scrutinee resolution")
                .0
                .contains("RirPatternView::Path { type_name, .. }"),
            "the expected-scrutinee probe reads type names through the view"
        );
    }
}

#[cfg(test)]
mod loop_head_tests {
    use super::*;

    /// A nested loop's recheck runs inside its enclosing loop's recheck, and
    /// both mark the errors they find; the note is still added once.
    #[test]
    fn previous_iteration_note_is_added_once() {
        let error = CompileError::new(ErrorKind::UseAfterMove("d".into()), Span::new(0, 1));
        let error = with_previous_iteration_note(with_previous_iteration_note(error));
        assert_eq!(error.diagnostic().notes.len(), 1);
    }

    /// The later-iteration note goes on a use after move whose move is a
    /// recorded later-iteration exit move, once, and nowhere else.
    #[test]
    fn later_iteration_exit_note_marks_recorded_moves_once() {
        let moved = Span::new(4, 5);
        let mut spans = AHashSet::new();
        spans.insert(moved);
        let error = CompileError::new(ErrorKind::UseAfterMove("d".into()), Span::new(8, 9))
            .with_label("value moved here", moved);
        let error =
            with_later_iteration_exit_note(&spans, with_later_iteration_exit_note(&spans, error));
        assert_eq!(error.diagnostic().notes.len(), 1);
        let elsewhere = CompileError::new(ErrorKind::UseAfterMove("d".into()), Span::new(8, 9))
            .with_label("value moved here", Span::new(1, 2));
        assert!(
            with_later_iteration_exit_note(&spans, elsewhere)
                .diagnostic()
                .notes
                .is_empty()
        );
    }

    /// The fixpoint bound counts a variable's whole path and each of its
    /// partially moved field paths.
    #[test]
    fn tracked_move_paths_counts_whole_and_field_paths() {
        let mut interner = lasso::Rodeo::default();
        let (s, a, b) = (
            interner.get_or_intern("s"),
            interner.get_or_intern("a"),
            interner.get_or_intern("b"),
        );
        let mut moves = AHashMap::new();
        let state: &mut VariableMoveState = moves.entry(s).or_default();
        state.mark_path_moved(&[a], Span::new(0, 1));
        state.mark_path_moved(&[b], Span::new(1, 2));
        assert_eq!(tracked_move_paths(&moves), 3);
    }

    /// The back edge joins the fall-through with the continue states, and is
    /// absent when neither reaches the loop head.
    #[test]
    fn reachable_backedge_moves_joins_fallthrough_and_continues() {
        let mut interner = lasso::Rodeo::default();
        let d = interner.get_or_intern("d");
        let mut moved = AHashMap::new();
        moved
            .entry(d)
            .or_insert_with(VariableMoveState::default)
            .mark_path_moved(&[], Span::new(0, 1));
        let owned = AHashMap::new();
        assert!(reachable_backedge_moves(false, &owned, None).is_none());
        assert_eq!(
            reachable_backedge_moves(false, &owned, Some(moved.clone())),
            Some(moved.clone())
        );
        let joined = reachable_backedge_moves(true, &owned, Some(moved)).expect("back edge");
        let state = joined.get(&d).expect("moved on the continue edge");
        assert!(state.full_move.is_some());
        assert!(!state.full_move_on_all_paths);
    }
}
