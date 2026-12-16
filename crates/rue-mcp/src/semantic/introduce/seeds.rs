//! The slots that `seeds` names, for introduce-newtype and split-field.
//!
//! A seed names one slot, as `keep` does: `T.field`, `f` (its result) or
//! `f(param)`. A glob over those names (`Pool.*`, `pool.rue::*(id)`) takes
//! every parameter and result it matches that is written as the type the
//! other seeds have; what it took is in the result, since a glob may take a
//! count with the ids.

use super::super::fields::counted as counted_as;
use super::kinds::{Flows, carried, user};
use super::newtype::{WRAPPABLE, written_type};
use super::*;

/// Resolve one seed: `T.field`, `f` (its result) or `f(param)`.
fn seed_slot(
    analysis: &Analysis,
    walker: &Walker<'_>,
    lists: &containers::Containers,
    seed: &str,
) -> Result<Slot, Refusal> {
    let (name, param) = match seed.strip_suffix(')').and_then(|rest| rest.split_once('(')) {
        Some((function, param)) => (function, Some(param.trim())),
        None => (seed, None),
    };
    let mut selector = Map::new();
    selector.insert("name".to_owned(), json!(name));
    let target = select_target(&selector, analysis)?;
    refuse_foreign_target(&target, analysis)?;
    match (&target, param) {
        (ResolvedUseTarget::Field { .. }, None) => walker.slot_of_target(&target),
        (ResolvedUseTarget::Definition(id), None)
            if matches!(id.kind, "function" | "method" | "associated-function") =>
        {
            walker.slot_of_target(&target)
        }
        (ResolvedUseTarget::Definition(_), Some(param)) => {
            callee_params_named(analysis, &target, param)
        }
        _ => None,
    }
    .map(|slot| lists.elements(slot).unwrap_or(slot))
    .ok_or_else(|| {
        Refusal::new(
            "bad-seed",
            format!("`{seed}` is not a field (T.field), a function (its result) or a parameter (f(param)); a glob takes many at once (Pool.*, Pool.*(id))"),
        )
    })
}

/// The slot of parameter `param` of the function `target`.
fn callee_params_named(
    analysis: &Analysis,
    target: &ResolvedUseTarget,
    param: &str,
) -> Option<Slot> {
    let ResolvedUseTarget::Definition(id) = target else {
        return None;
    };
    let (file, start, end) = analysis
        .resolved
        .declarations
        .iter()
        .find(|declaration| declaration.id == *id)?
        .location?;
    let info = analysis.file(file)?;
    let tree = info.tree()?;
    let node = node_at(tree, start, end).or_else(|| tree.covering_node(start..end))?;
    let node = find_kind(node, &[SyntaxKind::Function, SyntaxKind::Method])?;
    child_nodes(node)
        .filter(|child| child.kind() == SyntaxKind::Param)
        .filter_map(|param| param.tokens().find(is_ident))
        .find(|token| token.text() == param)
        .map(|token| Slot::Decl(file, token.text_range().start))
}

/// What `seeds` names.
pub(super) struct Seeds {
    /// Every one, those named one by one first.
    pub(super) slots: Vec<Slot>,
    /// The seeds that name one slot.
    pub(super) single: Vec<(String, Slot)>,
    /// What each glob took that nothing before it named.
    pub(super) globs: Vec<(String, Vec<Slot>)>,
    /// The slots that each selector of `keep` names.
    pub(super) keep: Vec<(String, BTreeSet<Slot>)>,
}

fn is_glob(seed: &str) -> bool {
    seed.contains(['*', '?'])
}

/// Whether `T.*` is all that is asked for, which is not its fields: those of
/// the old type are as often counts as they are what the parameters are.
fn passes_fields(glob: &str) -> bool {
    glob == "*" || [".*", ":*"].iter().any(|end| glob.ends_with(end))
}

impl Seeds {
    /// `ty` is the type that a glob takes; without it, that of the first seed
    /// that names one slot or, when all are globs, the one integer type that
    /// they match. `fits` says whether a glob may take a slot.
    pub(super) fn find(
        walker: &Walker<'_>,
        lists: &containers::Containers,
        files: &[&FileInfo],
        arguments: &Map<String, Value>,
        seeds: &[String],
        ty: Option<&str>,
        fits: impl Fn(Slot) -> bool,
    ) -> Result<Self, Refusal> {
        let analysis = walker.analysis;
        let mut single = Vec::new();
        for seed in seeds.iter().filter(|seed| !is_glob(seed)) {
            single.push((seed.clone(), seed_slot(analysis, walker, lists, seed)?));
        }
        let mut slots = single.iter().map(|(_, slot)| *slot).collect::<Vec<_>>();
        let keep = spread::kept(analysis, files, arguments, &slots)?;
        let mut globs = Vec::new();
        if single.len() < seeds.len() {
            let declared = files.iter().flat_map(|info| spread::declared(info));
            let mut declared = declared
                .filter(|slot| fits(*slot) && is_open(analysis, *slot))
                .filter_map(|slot| Some((slot, written_type(analysis, lists, slot)?)))
                .collect::<Vec<_>>();
            declared.sort_by_key(|(slot, _)| {
                let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) =
                    slot;
                (*file, *start)
            });
            for seed in seeds.iter().filter(|seed| is_glob(seed)) {
                let selector = SiteSelector::parse(seed)?;
                let matched = declared.iter().filter(|(slot, _)| {
                    !(is_field(analysis, *slot) && passes_fields(seed))
                        && spread::names(analysis, *slot)
                            .is_some_and(|(info, names)| selector.selects(info, &names))
                });
                globs.push((seed.clone(), matched.cloned().collect::<Vec<_>>()));
            }
            let first = slots
                .first()
                .and_then(|slot| written_type(analysis, lists, *slot));
            let ty = match ty.map(str::to_owned).or(first) {
                Some(ty) => ty,
                None => only_integer(&globs)?,
            };
            for (seed, matched) in &mut globs {
                let others = matched.len();
                matched.retain(|(_, written)| *written == ty);
                if matched.is_empty() {
                    return Err(Refusal::new(
                        "bad-seed",
                        format!(
                            "`{seed}` matches no parameter or result that is written {ty} ({others} of other types); write it as keep's names are: Pool.* for all of a type, Pool.*(id) for the parameters called id, pool.rue::* for a module"
                        ),
                    ));
                }
                matched.retain(|(slot, _)| !keep.iter().any(|(_, kept)| kept.contains(slot)));
                if matched.is_empty() {
                    return Err(Refusal::new(
                        "bad-seed",
                        format!("keep names everything that `{seed}` matches; leave one out"),
                    ));
                }
                matched.retain(|(slot, _)| !slots.contains(slot));
                slots.extend(matched.iter().map(|(slot, _)| *slot));
            }
        }
        let only = |(slot, _): (Slot, String)| slot;
        let globs = globs
            .into_iter()
            .map(|(seed, matched)| (seed, matched.into_iter().map(only).collect()))
            .collect();
        Ok(Self {
            slots,
            single,
            globs,
            keep,
        })
    }

    /// What each glob took, by name.
    pub(super) fn report(&self, analysis: &Analysis, result: &mut Value) {
        const SHOWN: usize = 40;
        for (seed, slots) in &self.globs {
            let names = slots.iter().map(|slot| spread::name(analysis, *slot));
            let mut names = names.take(SHOWN).collect::<Vec<_>>();
            if slots.len() > SHOWN {
                names.push(format!("{} more", slots.len() - SHOWN));
            }
            result["seeded"][seed] = json!(names.join(", "));
        }
    }
}

impl Seeds {
    /// What to keep out of the globs: what is counted with, as `counted`
    /// says, is seldom what the ids beside it are.
    pub(super) fn numbers(
        &self,
        analysis: &Analysis,
        name: &str,
        counted: &BTreeMap<Slot, (u32, u32)>,
    ) -> Option<String> {
        const SHOWN: usize = 12;
        let slots = self.globs.iter().flat_map(|(_, slots)| slots);
        let found = slots.filter_map(|slot| Some((*slot, *counted.get(slot)?)));
        let found = found.collect::<Vec<_>>();
        let ((slot, (file, start)), rest) = found.split_first()?;
        let info = analysis.file(*file)?;
        let names = found.iter().take(SHOWN);
        let names = names.map(|(slot, _)| spread::name(analysis, *slot));
        Some(format!(
            "the globs in seeds took {} that the program calculates with or orders, {} at {}:{}{}; unless they are {name}s too, pass keep: {}",
            counted_as(found.len(), "slot"),
            spread::name(analysis, *slot),
            info.path,
            info.line_col(*start).0,
            if rest.is_empty() { "" } else { " for one" },
            json!(names.collect::<Vec<_>>()),
        ))
    }
}

/// Whether `user` calculates with the value it uses, or orders it.
pub(super) fn is_counted(user: SyntaxNode<'_>) -> bool {
    match user.kind() {
        SyntaxKind::Binary => !matches!(
            operator(user).as_deref(),
            Some("==" | "!=" | "&&" | "||") | None
        ),
        SyntaxKind::Assign => operator(user).as_deref() != Some("="),
        SyntaxKind::Unary | SyntaxKind::Index => true,
        _ => false,
    }
}

/// What more may hold the new type's values: the family reaches it only
/// through conversions, which the retyping stops at.
pub(super) struct Likely {
    /// Every slot that the family's values go to, conversions or not.
    pub(super) reached: BTreeSet<Slot>,
    /// A line for each parameter that gets nothing else.
    pub(super) rows: BTreeMap<Slot, String>,
    /// The slots of `rows`, the likeliest first.
    order: Vec<Slot>,
}

impl Likely {
    pub(super) fn find(
        flows: &Flows<'_>,
        family: &BTreeSet<Slot>,
        kept: &BTreeSet<Slot>,
        plain: &dyn Fn(Slot) -> bool,
        constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> bool,
    ) -> Self {
        let walker = flows.walker;
        let analysis = walker.analysis;
        // What is kept plain is where the new type ends.
        let stops = |edge: &&spread::Edge| kept.contains(&edge.from) || kept.contains(&edge.to);
        let edges = flows.edges.iter().filter(|edge| !edge.compared);
        let edges = edges.filter(|edge| !stops(edge));
        let edges = edges.copied().collect::<Vec<_>>();
        let from = family.iter().copied().collect::<Vec<_>>();
        let reached = spread::reach(&edges, &from, &|_| false, None).order;
        let reached = reached.into_iter().collect::<BTreeSet<_>>();
        // Where the other ids go that each type's own functions give.
        let own = flows.files.iter().flat_map(|info| spread::declared(info));
        let own = own.filter(|slot| matches!(slot, Slot::Ret(..)) && plain(*slot));
        let mut given: BTreeMap<String, Vec<Slot>> = BTreeMap::new();
        for slot in own.filter(|slot| !family.contains(slot)) {
            if let Some(owner) = owner(analysis, slot) {
                given.entry(owner).or_default().push(slot);
            }
        }
        let given = given
            .into_iter()
            .map(|(owner, slots)| {
                let order = spread::reach(&edges, &slots, &|_| false, None).order;
                (owner, order.into_iter().collect::<BTreeSet<_>>())
            })
            .collect::<BTreeMap<_, _>>();
        let homes = family.iter().filter_map(|slot| owner(analysis, *slot));
        let homes = homes.collect::<BTreeSet<_>>();
        let mut rows = Vec::new();
        for slot in reached.difference(family) {
            if !matches!(slot, Slot::Decl(..))
                || parent_kind(analysis, *slot) != Some(SyntaxKind::Param)
                || !plain(*slot)
            {
                continue;
            }
            let mut counts = flows.reads.get(slot).into_iter().flatten();
            if counts.any(|(_, node)| user(*node).is_some_and(|(user, _)| is_counted(user))) {
                continue;
            }
            let inflows = flows.inflows.get(slot).into_iter().flatten();
            let values = inflows.flat_map(|inflow| {
                let values = carried(inflow.node).into_iter();
                values.map(move |value| (inflow.info, value, inflow.node))
            });
            let mut shown = None;
            let all = values
                .filter(|(info, value, _)| !constant(info, *value))
                .all(|(info, value, whole)| {
                    let leaves = walker.leaves(info.file, value);
                    let [Leaf::Slot(from)] = leaves.as_slice() else {
                        return false;
                    };
                    shown.get_or_insert((info, whole, *from));
                    reached.contains(from)
                });
            let Some((info, whole, from)) = shown.filter(|_| all) else {
                continue;
            };
            // `heap.get(@intCast(value.data))`, where a heap's own ids go into
            // `data` as well: that is what it takes.
            let owner = owner(analysis, *slot);
            let others = owner.as_ref().filter(|owner| !homes.contains(*owner));
            let others = others.and_then(|owner| given.get(owner));
            if others.is_some_and(|others| others.contains(&from)) {
                continue;
            }
            let rank = (
                !owner.is_some_and(|owner| homes.contains(&owner)),
                whole == carried(whole)[0],
            );
            let range = whole.text_range();
            let written = &info.text()[range.start as usize..range.end as usize];
            let written = written.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut text = written.chars().take(48).collect::<String>();
            if text.len() < written.len() {
                text.push('…');
            }
            let row = format!(
                "{} gets `{text}` ({}:{}); what is retyped goes into {}",
                spread::full_name(analysis, *slot),
                info.path,
                info.line_col(range.start).0,
                spread::name(analysis, from),
            );
            rows.push((rank, *slot, row));
        }
        // Those of the seeds' types first, then those that a conversion feeds.
        rows.sort_by_key(|(rank, ..)| *rank);
        Self {
            reached,
            order: rows.iter().map(|(_, slot, _)| *slot).collect(),
            rows: rows.into_iter().map(|(_, slot, row)| (slot, row)).collect(),
        }
    }

    /// The rows to show. All that those of `joined` hold goes into retyped
    /// slots, which says the same from the other side.
    pub(super) fn listed(&self, joined: &BTreeSet<Slot>) -> Vec<String> {
        const SHOWN: usize = 8;
        let rows = self.order.iter().take(SHOWN).map(|slot| {
            let also = if joined.contains(slot) {
                ", and all its uses do too"
            } else {
                ""
            };
            format!("{}{also}", self.rows[slot])
        });
        let mut rows = rows.collect::<Vec<_>>();
        if self.order.len() > SHOWN {
            rows.push(format!("{} more", self.order.len() - SHOWN));
        }
        rows
    }
}

/// The one integer type among what the globs matched.
fn only_integer(globs: &[(String, Vec<(Slot, String)>)]) -> Result<String, Refusal> {
    let mut types: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, ty) in globs.iter().flat_map(|(_, matched)| matched) {
        if WRAPPABLE.contains(&ty.as_str()) && !matches!(ty.as_str(), "bool" | "f32" | "f64") {
            *types.entry(ty).or_default() += 1;
        }
    }
    if let [ty] = types.keys().collect::<Vec<_>>().as_slice() {
        return Ok((**ty).to_owned());
    }
    let found = types.iter().map(|(ty, count)| format!("{count} of {ty}"));
    let found = found.collect::<Vec<_>>().join(", ");
    Err(Refusal::new(
        "bad-seed",
        match found.as_str() {
            "" => "the seeds match no parameter or result of an integer type".to_owned(),
            found => format!(
                "the seeds match parameters and results of several types: {found}; name one by itself first (Pool.find), and the globs take only those of its type"
            ),
        },
    ))
}

/// The type that a slot's function is in, with its file's number.
fn owner(analysis: &Analysis, slot: Slot) -> Option<String> {
    let (info, names) = spread::names(analysis, slot)?;
    (names.len() > 1).then(|| format!("{}:{}", info.file, names[0]))
}

fn is_field(analysis: &Analysis, slot: Slot) -> bool {
    parent_kind(analysis, slot) == Some(SyntaxKind::Field)
}

fn parent_kind(analysis: &Analysis, slot: Slot) -> Option<SyntaxKind> {
    let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
    let token = analysis.file(file)?.tree()?.token_at_offset(start)?;
    Some(token.parent().kind())
}

/// Whether a glob may take a slot: a field, or a parameter or result of a
/// function that is not generic, whose one body stands for many types.
fn is_open(analysis: &Analysis, slot: Slot) -> bool {
    if is_field(analysis, slot) {
        return true;
    }
    if spread::is_variable(analysis, slot) && !matches!(slot, Slot::Ret(..)) {
        return false;
    }
    let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
    let token = analysis
        .file(file)
        .and_then(FileInfo::tree)
        .and_then(|tree| tree.token_at_offset(start));
    // A result is named in its function itself.
    let function = token.and_then(|token| match token.parent() {
        node if matches!(slot, Slot::Ret(..)) => Some(node),
        node => enclosing_function(node),
    });
    function.is_some_and(|function| {
        child_nodes(function)
            .filter(|child| child.kind() == SyntaxKind::Param)
            .flat_map(|param| param.tokens())
            .all(|token| token.kind() != rue_lexer::TokenKind::Comptime)
    })
}
