//! Why a slot holds the values an introduce tool follows.
//!
//! The tools follow values from their seeds through every assignment-like
//! flow. When that takes in more than the caller meant, the list of slots
//! does not say which flow did it. This keeps, for each slot, the flow it was
//! first reached by, so a result can show the shortest chain back to a seed,
//! and which slot to keep plain to stop it.

use super::*;

/// One place where a slot's value goes into another, or is compared with it.
pub(super) struct Edge {
    pub(super) from: Slot,
    pub(super) to: Slot,
    /// The expression that reads `from`.
    pub(super) file: u32,
    pub(super) start: u32,
    pub(super) end: u32,
    compared: bool,
}

/// The expressions that `node`'s value is one of: itself, or the values of
/// its branches and tails.
pub(super) fn values<'t>(node: SyntaxNode<'t>) -> Vec<SyntaxNode<'t>> {
    let each = |nodes: Vec<SyntaxNode<'t>>| nodes.into_iter().flat_map(values).collect();
    match node.kind() {
        SyntaxKind::Paren => each(child_nodes(node).take(1).collect()),
        SyntaxKind::Block => each(block_tail(node).into_iter().collect()),
        SyntaxKind::If => each(child_nodes(node).skip(1).collect()),
        SyntaxKind::Match => each(
            child_nodes(node)
                .filter(|child| child.kind() == SyntaxKind::MatchArm)
                .filter_map(|arm| child_nodes(arm).last())
                .collect(),
        ),
        // `return`, `break` and `continue` produce no value.
        SyntaxKind::Jump => Vec::new(),
        _ => vec![node],
    }
}

/// The variable that a shorthand initializer (`T { x }`) reads and the field
/// it fills, which are one token.
pub(super) fn shorthand(
    walker: &Walker<'_>,
    file: u32,
    node: SyntaxNode<'_>,
) -> Option<(Option<Slot>, Option<Slot>)> {
    if node.kind() != SyntaxKind::FieldInit || node.tokens().count() != 1 {
        return None;
    }
    let (start, _) = first_ident(node)?;
    let here = || {
        let sites = walker.analysis.sites.iter();
        sites.filter(move |site| site.file == file && site.start == start)
    };
    let field = here()
        .filter(|site| matches!(site.target, ResolvedUseTarget::Field { .. }))
        .find_map(|site| walker.slot_of_target(&site.target));
    let variable = here()
        .filter(|site| {
            matches!(
                site.target,
                ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. }
            )
        })
        .find_map(|site| walker.slot_of_target(&site.target));
    Some((variable, field))
}

/// The edges of `flow`, those of shorthand initializers and, with `compared`,
/// those of `==` and `!=`.
pub(super) fn edges(
    walker: &Walker<'_>,
    files: &[&FileInfo],
    flow: &Flow,
    compared: bool,
) -> Vec<Edge> {
    let slots = |file: u32, node: SyntaxNode<'_>| {
        walker
            .leaves(file, node)
            .into_iter()
            .filter_map(|leaf| match leaf {
                Leaf::Slot(slot) => Some(slot),
                Leaf::Seed(index) => {
                    let constant =
                        ResolvedUseTarget::Definition(walker.constants[index].id.clone());
                    let (file, start) = walker.decls.get(&constant)?;
                    Some(Slot::Ret(*file, *start))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let edge = |file: u32, value: SyntaxNode<'_>, from: Slot, to: Slot, compared: bool| {
        let range = value.text_range();
        Edge {
            from,
            to,
            file,
            start: range.start,
            end: range.end,
            compared,
        }
    };
    let mut edges = Vec::new();
    for (file, range, target) in &flow.flows {
        let node = walker
            .analysis
            .file(*file)
            .and_then(FileInfo::tree)
            .and_then(|tree| node_at(tree, range.start, range.end));
        for value in node.into_iter().flat_map(values) {
            let from = slots(*file, value).into_iter();
            edges.extend(from.map(|from| edge(*file, value, from, *target, false)));
        }
    }
    for info in files {
        let Some(tree) = info.tree() else { continue };
        for node in descendants(tree.root()) {
            if let Some((Some(variable), Some(field))) = shorthand(walker, info.file, node) {
                edges.push(edge(info.file, node, variable, field, false));
            }
            if compared
                && node.kind() == SyntaxKind::Binary
                && matches!(operator(node).as_deref(), Some("==" | "!="))
            {
                let sides = child_nodes(node)
                    .map(|side| slots(info.file, side))
                    .collect::<Vec<_>>();
                if let [left, right] = sides.as_slice() {
                    for (left, right) in left
                        .iter()
                        .flat_map(|left| right.iter().map(move |right| (*left, *right)))
                    {
                        edges.push(edge(info.file, node, left, right, true));
                    }
                }
            }
        }
    }
    edges
}

/// The slots that values reach from the seeds.
pub(super) struct Spread {
    /// The edge each slot but a seed was first reached by, and the slot at
    /// its other end.
    via: HashMap<Slot, (usize, Slot)>,
    /// The seeds, then the others, nearest first.
    pub(super) order: Vec<Slot>,
}

/// Follow `edges` from `seeds`: the way values go or, with `both_ways`, also
/// back to where they come from. `without` is never entered.
pub(super) fn reach(
    edges: &[Edge],
    seeds: &[Slot],
    both_ways: bool,
    without: Option<Slot>,
) -> Spread {
    let mut leaving: HashMap<Slot, Vec<usize>> = HashMap::new();
    for (index, edge) in edges.iter().enumerate() {
        leaving.entry(edge.from).or_default().push(index);
        if both_ways {
            leaving.entry(edge.to).or_default().push(index);
        }
    }
    let mut seen = without.into_iter().collect::<BTreeSet<_>>();
    let mut spread = Spread {
        via: HashMap::new(),
        order: seeds
            .iter()
            .copied()
            .filter(|seed| seen.insert(*seed))
            .collect(),
    };
    let mut next = 0;
    while let Some(at) = spread.order.get(next).copied() {
        next += 1;
        for index in leaving.get(&at).into_iter().flatten() {
            let edge = &edges[*index];
            let other = if edge.from == at { edge.to } else { edge.from };
            if seen.insert(other) {
                spread.via.insert(other, (*index, at));
                spread.order.push(other);
            }
        }
    }
    spread
}

/// The names that select a slot, outermost first, its own last. That is how a
/// seed is written: `T.field`, `T.f` for a result and `T.f(x)` for a
/// parameter or a variable. Naming a type or a test selects what is in it; a
/// function's name is its result.
fn names(analysis: &Analysis, slot: Slot) -> Option<(&FileInfo, Vec<String>)> {
    let (Slot::Decl(file, start) | Slot::Ret(file, start)) = slot;
    let info = analysis.file(file)?;
    let token = info.tree()?.token_at_offset(start)?;
    let mut names = enclosing_items(token.parent());
    if matches!(slot, Slot::Decl(..)) {
        let owner = names.last().cloned().unwrap_or_default();
        if token.parent().kind() == SyntaxKind::Field {
            names.push(format!("{owner}.{}", token.text()));
        } else {
            if enclosing_function(token.parent()).is_some() {
                names.pop();
            }
            names.push(format!("{owner}({})", token.text()));
        }
    }
    Some((info, names))
}

/// A slot's own name.
pub(super) fn name(analysis: &Analysis, slot: Slot) -> String {
    names(analysis, slot)
        .and_then(|(_, mut names)| names.pop())
        .unwrap_or_default()
}

/// A slot's name and place: `Entry.value (value.rue:3)`.
fn label(analysis: &Analysis, slot: Slot) -> String {
    let (Slot::Decl(file, start) | Slot::Ret(file, start)) = slot;
    let name = name(analysis, slot);
    match analysis.file(file) {
        Some(info) => format!("{name} ({}:{})", info.path, info.line_col(start).0),
        None => name,
    }
}

fn file_of(slot: Slot) -> u32 {
    let (Slot::Decl(file, _) | Slot::Ret(file, _)) = slot;
    file
}

/// A slot's name with its file's, which `keep` takes: `pool.rue::Pool.len`.
fn full_name(analysis: &Analysis, slot: Slot) -> String {
    let info = analysis.file(file_of(slot));
    let path = info.map_or("", |info| info.path.as_str());
    let file = path.rsplit('/').next().unwrap_or(path);
    format!("{file}::{}", name(analysis, slot))
}

/// A glob over the type that a slot is in (`pool.rue::Pool.*`), or the slot's
/// own name where it is in none.
fn with_its_type(analysis: &Analysis, slot: Slot) -> String {
    let own = full_name(analysis, slot);
    let written = names(analysis, slot).map(|(_, names)| names);
    let outer = written.filter(|names| names.len() > 1).map(|names| {
        let within = own.len() - names.last().map_or(0, String::len);
        (names[0].clone(), within)
    });
    match outer {
        Some((outer, within)) if own[within..].starts_with(&format!("{outer}.")) => {
            format!("{}{outer}.*", &own[..within])
        }
        _ => own,
    }
}

/// The slots each selector of `keep` names. The seeds are never among them:
/// a glob passes over them, and a name that is only theirs is refused.
pub(super) fn kept(
    analysis: &Analysis,
    files: &[&FileInfo],
    arguments: &Map<String, Value>,
    seeds: &[Slot],
) -> Result<Vec<(String, BTreeSet<Slot>)>, Refusal> {
    let wanted = arguments.get("keep").and_then(Value::as_array);
    let wanted = wanted.into_iter().flatten().filter_map(Value::as_str);
    let mut slots = Vec::new();
    let mut kept = Vec::new();
    for written in wanted {
        let selector = SiteSelector::parse(written)?;
        if slots.is_empty() {
            slots = files.iter().flat_map(|info| declared(info)).collect();
        }
        let mut selected = slots
            .iter()
            .copied()
            .filter(|slot| {
                names(analysis, *slot).is_some_and(|(info, names)| selector.selects(info, &names))
            })
            .collect::<BTreeSet<_>>();
        let named = !selected.is_empty();
        selected.retain(|slot| !seeds.contains(slot));
        if selected.is_empty() {
            return Err(Refusal::new(
                "bad-arguments",
                if named {
                    format!("keep: `{written}` is a seed, which holds the new type; leave one out")
                } else {
                    format!(
                        "keep: nothing is called `{written}`; name a field (T.field), a result (f), a parameter or a variable (f(x)), a type or a module, or a glob over them (Pool.*, pool.rue::*)"
                    )
                },
            ));
        }
        kept.push((written.to_owned(), selected));
    }
    Ok(kept)
}

/// Every slot that a file declares.
fn declared(info: &FileInfo) -> Vec<Slot> {
    let mut slots = Vec::new();
    let nodes = info.tree().map(|tree| descendants(tree.root()));
    for node in nodes.into_iter().flatten() {
        match node.kind() {
            SyntaxKind::Field | SyntaxKind::Param => {
                slots.extend(first_ident(node).map(|(start, _)| Slot::Decl(info.file, start)));
            }
            SyntaxKind::Function | SyntaxKind::Method => {
                let name = direct_tokens(node).find(is_ident);
                slots.extend(name.map(|name| Slot::Ret(info.file, name.text_range().start)));
            }
            SyntaxKind::LetPattern | SyntaxKind::Pattern => {
                let names = bound_names(node).into_iter();
                slots.extend(names.map(|name| Slot::Decl(info.file, name.text_range().start)));
            }
            _ => {}
        }
    }
    slots
}

/// `path:line text`, the text cut to one short line.
fn place(analysis: &Analysis, edge: &Edge) -> String {
    const SHOWN: usize = 32;
    let Some(info) = analysis.file(edge.file) else {
        return String::new();
    };
    let written = &info.text()[edge.start as usize..edge.end as usize];
    let written = written.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut text = written.chars().take(SHOWN).collect::<String>();
    if text.len() < written.len() {
        text.push('…');
    }
    format!("{}:{} {text}", info.path, info.line_col(edge.start).0)
}

/// What a report says about a spread.
pub(super) struct Report {
    /// How far it goes, when it leaves the seeds' modules.
    pub(super) headline: Option<String>,
    pub(super) detail: Value,
}

impl Spread {
    /// How `slot` was reached, from it back to a seed:
    /// `<- links.rue:6 e.value <- Entry.value <- main.rue:8 id <- add_value`.
    /// Between two places is the slot that the value is in there, as `keep`
    /// takes it, unless it is a variable. `<-` is a value that comes in, `->`
    /// one that goes out, `==` a comparison.
    pub(super) fn hops(&self, analysis: &Analysis, edges: &[Edge], slot: Slot) -> Option<String> {
        const ENDS: usize = 3;
        let mut hops = Vec::new();
        let mut at = slot;
        while let Some((index, before)) = self.via.get(&at) {
            let edge = &edges[*index];
            let link = match edge.compared {
                true => "==",
                false if edge.to == at => "<-",
                false => "->",
            };
            at = *before;
            let mut hop = format!("{link} {}", place(analysis, edge));
            if !self.via.contains_key(&at) || !is_variable(analysis, at) {
                hop.push_str(&format!(" {link} {}", name(analysis, at)));
            }
            hops.push(hop);
        }
        if hops.is_empty() {
            return None;
        }
        if hops.len() > 2 * ENDS + 1 {
            let left_out = hops.len() - 2 * ENDS;
            hops.splice(ENDS..hops.len() - ENDS, [format!("… {left_out} more …")]);
        }
        Some(hops.join(" "))
    }

    /// Where the spread goes outside the seeds' modules, and why `causes`
    /// and the slots out there are in it; nothing when there is neither.
    pub(super) fn report(
        &self,
        analysis: &Analysis,
        edges: &[Edge],
        seeds: &[Slot],
        causes: &BTreeSet<Slot>,
    ) -> Option<Report> {
        const CHAINS: usize = 12;
        const MODULES: usize = 12;
        const TRIED: usize = 40;
        const SUGGESTED: usize = 3;
        let path = |file: u32| analysis.file(file).map_or("", |info| info.path.as_str());
        let homes = seeds
            .iter()
            .map(|seed| file_of(*seed))
            .collect::<BTreeSet<_>>();
        let abroad = |slot: &Slot| !homes.contains(&file_of(*slot));
        let reached = || {
            let order = self.order.iter().copied();
            order.filter(|slot| self.via.contains_key(slot))
        };
        let outside = reached().filter(abroad).count();
        // The causes, then those outside, each nearest first.
        let mut explained = reached()
            .filter(|slot| causes.contains(slot))
            .collect::<Vec<_>>();
        explained.extend(reached().filter(|slot| abroad(slot) && !causes.contains(slot)));
        if explained.is_empty() {
            return None;
        }
        let chains = explained
            .iter()
            .take(CHAINS)
            .filter_map(|slot| {
                let hops = self.hops(analysis, edges, *slot)?;
                Some(format!("{} {hops}", label(analysis, *slot)))
            })
            .collect::<Vec<_>>();

        let mut modules: BTreeMap<&str, usize> = BTreeMap::new();
        for slot in &self.order {
            *modules.entry(path(file_of(*slot))).or_default() += 1;
        }
        let mut modules = modules.into_iter().collect::<Vec<_>>();
        modules.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
        let others = modules.split_off(modules.len().min(MODULES));
        let mut slots = modules
            .into_iter()
            .map(|(path, count)| (path.to_owned(), json!(count)))
            .collect::<Map<_, _>>();
        if !others.is_empty() {
            let count = others.iter().map(|(_, count)| count).sum::<usize>();
            slots.insert(format!("{} other files", others.len()), json!(count));
        }

        // The slots that, kept plain, would hold back the most others. A
        // variable is left out: a field, parameter or result says more.
        let total = self.order.len();
        let mut stops = reached()
            .filter(|slot| !is_variable(analysis, *slot))
            .take(TRIED)
            .map(|slot| (reach(edges, seeds, false, Some(slot)).order.len(), slot))
            .filter(|(left, _)| left + 1 < total)
            .collect::<Vec<_>>();
        stops.sort_by_key(|(left, _)| *left);
        stops.truncate(SUGGESTED);

        let home = match homes.len() {
            1 => homes.first().map_or("", |home| path(*home)),
            _ => "the seeds' modules",
        };
        let mut detail = json!({
            "outside": outside,
            "slots": slots,
            "why": chains,
            "more": explained.len().saturating_sub(CHAINS),
        });
        // What went wrong at a slot does not when it is kept, with the rest of
        // its type; else the one that would hold back the most.
        let example = match explained.first() {
            Some(cause) if causes.contains(cause) => with_its_type(analysis, *cause),
            first => {
                let best = stops.first().map(|(_, slot)| *slot);
                best.or(first.copied())
                    .map(|slot| full_name(analysis, slot))
                    .unwrap_or_default()
            }
        };
        if !stops.is_empty() {
            detail["stops"] = stops
                .iter()
                .map(|(left, slot)| {
                    format!(
                        "{} leaves {left} of {total} slots",
                        full_name(analysis, *slot)
                    )
                })
                .collect();
        }
        detail["hint"] = json!(format!(
            "keep: [\"{example}\"] holds a slot at the plain type: values are converted there and go no further. So does any name in `why`; globs work (Pool.*, pool.rue::*)"
        ));
        let plural = if outside == 1 { "" } else { "s" };
        Some(Report {
            headline: (outside > 0)
                .then(|| format!("the type spreads to {outside} slot{plural} outside {home} (detail.spread says why; `keep` stops it)")),
            detail,
        })
    }
}

/// Whether a slot is a variable or a pattern's binding.
fn is_variable(analysis: &Analysis, slot: Slot) -> bool {
    let Slot::Decl(file, start) = slot else {
        return false;
    };
    analysis
        .file(file)
        .and_then(FileInfo::tree)
        .and_then(|tree| tree.token_at_offset(start))
        .is_none_or(|token| !matches!(token.parent().kind(), SyntaxKind::Field | SyntaxKind::Param))
}
