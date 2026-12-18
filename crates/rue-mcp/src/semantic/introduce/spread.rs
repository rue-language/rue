//! Why a slot holds the values an introduce tool follows.
//!
//! The tools follow values from their seeds through every assignment-like
//! flow. When that takes in more than the caller meant, the list of slots
//! does not say which flow did it. This keeps, for each slot, the flow it was
//! first reached by, so a result can show the shortest chain back to a seed,
//! and which slots something of another kind goes into too.

use super::*;

/// One place where a slot's value goes into another, or is compared with it.
#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub(super) from: Slot,
    pub(super) to: Slot,
    /// The expression that reads `from`.
    pub(super) file: u32,
    pub(super) start: u32,
    pub(super) end: u32,
    pub(super) compared: bool,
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
    let mut edges = match walker.lists {
        Some(lists) => lists.shared(walker, files, flow),
        None => Vec::new(),
    };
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

/// Follow `edges` from `seeds`: the way values go and, where `also` says so,
/// from a slot back to where its value comes from or to what it is compared
/// with. `without` is never entered.
pub(super) fn reach(
    edges: &[Edge],
    seeds: &[Slot],
    also: &dyn Fn(&Edge) -> bool,
    without: Option<Slot>,
) -> Spread {
    let mut leaving: HashMap<Slot, Vec<usize>> = HashMap::new();
    for (index, edge) in edges.iter().enumerate() {
        leaving.entry(edge.from).or_default().push(index);
        leaving.entry(edge.to).or_default().push(index);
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
            if (edge.compared || edge.from != at) && !also(edge) {
                continue;
            }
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
pub(super) fn names(analysis: &Analysis, slot: Slot) -> Option<(&FileInfo, Vec<String>)> {
    let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
    let info = analysis.file(file)?;
    let token = info.tree()?.token_at_offset(start)?;
    let mut names = enclosing_items(token.parent());
    if matches!(slot, Slot::Decl(..) | Slot::Elem(..)) {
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
    let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
    let name = name(analysis, slot);
    match analysis.file(file) {
        Some(info) => format!("{name} ({}:{})", info.path, info.line_col(start).0),
        None => name,
    }
}

fn file_of(slot: Slot) -> u32 {
    let (Slot::Decl(file, _) | Slot::Ret(file, _) | Slot::Elem(file, _)) = slot;
    file
}

/// A slot's name with its file's, which `keep` takes: `pool.rue::Pool.len`.
pub(super) fn full_name(analysis: &Analysis, slot: Slot) -> String {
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
        // A list's elements go by its name.
        let elements = selected.iter().filter_map(|slot| match slot {
            Slot::Decl(file, start) => Some(Slot::Elem(*file, *start)),
            _ => None,
        });
        selected.extend(elements.collect::<Vec<_>>());
        let named = !selected.is_empty();
        selected.retain(|slot| !seeds.contains(slot));
        // A type that holds no slot, such as an enum, keeps nothing, which
        // the result says.
        let is_type = |info: &&FileInfo| {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            let types = nodes.into_iter().flatten();
            let mut types =
                types.filter(|node| matches!(node.kind(), SyntaxKind::Struct | SyntaxKind::Enum));
            types.any(|node| {
                let name = node.tokens().find(is_ident);
                name.is_some_and(|name| selector.selects(info, &[name.text().to_owned()]))
            })
        };
        if !named && files.iter().any(is_type) {
            kept.push((written.to_owned(), selected));
            continue;
        }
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
pub(super) fn declared(info: &FileInfo) -> Vec<Slot> {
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
    /// What `keep` may be for, as a question: the caller knows what a slot
    /// holds, and the flows only hint at it.
    pub(super) question: Option<String>,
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
    /// `mixed` are the slots that other values than those of `type_name` go
    /// into as well, with a name for each such value.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn report(
        &self,
        analysis: &Analysis,
        edges: &[Edge],
        seeds: &[Slot],
        causes: &BTreeSet<Slot>,
        keep: &[(String, BTreeSet<Slot>)],
        type_name: &str,
        mixed: &BTreeMap<Slot, Mixed>,
    ) -> Option<Report> {
        const CHAINS: usize = 12;
        const MODULES: usize = 12;
        const SUGGESTED: usize = 3;
        const VALUES: usize = 3;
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

        // The slots that something else goes into too, the clearest sign and
        // then the nearest first. One that only such values reach is one of
        // them, however far it is, so it is not asked about.
        let total = self.order.len();
        let mut asked = reached()
            .filter_map(|slot| Some((slot, mixed.get(&slot)?)))
            .collect::<Vec<_>>();
        asked.sort_by_key(|(_, mixed)| mixed.sign);
        asked.truncate(SUGGESTED);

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
        // Ready to pass as it is: what is kept already stays kept.
        let passed = |name: String| {
            let before = keep.iter().map(|(written, _)| written.clone());
            json!(before.chain([name]).collect::<Vec<_>>())
        };
        let via = |slot: Slot| self.hops(analysis, edges, slot).unwrap_or_default();
        let ask = |name: &str, keep: String| {
            format!(
                "keep it plain only if {name} is not a {type_name}: keep: {}",
                passed(keep)
            )
        };
        let questions = asked
            .iter()
            .map(|(slot, mixed)| {
                let name = full_name(analysis, *slot);
                let left = reach(edges, seeds, &|_| false, Some(*slot)).order.len();
                let more = match mixed.values.len().saturating_sub(VALUES) {
                    0 => String::new(),
                    more => format!(" and {more} more"),
                };
                let others = mixed.values[..mixed.values.len().min(VALUES)].join(", ");
                format!(
                    "{name} is reached via {} and also gets {others}{more}; {}, which leaves {left} of {total} slots",
                    via(*slot),
                    ask("it", name.clone()),
                )
            })
            .collect::<Vec<_>>();
        // What went wrong at a slot does not when it is kept, with the rest of
        // its type.
        let cause = explained.first().filter(|slot| causes.contains(slot));
        let question = cause
            .map(|slot| {
                let kept = with_its_type(analysis, *slot);
                let what = if kept.ends_with(".*") {
                    "what is in there"
                } else {
                    "it"
                };
                format!(
                    "that is at {}, reached via {}; {}",
                    full_name(analysis, *slot),
                    via(*slot),
                    ask(what, kept),
                )
            })
            .or_else(|| questions.first().cloned());
        if !questions.is_empty() {
            detail["mixed"] = json!(questions);
        }
        detail["hint"] = json!(
            "keep takes any name in `why`, or a glob over them (Pool.*, pool.rue::*): the slot stays plain, values are converted there and go no further"
        );
        let plural = if outside == 1 { "" } else { "s" };
        Some(Report {
            headline: (outside > 0).then(|| {
                format!(
                    "the type spreads to {outside} slot{plural} outside {home} (spread says why)"
                )
            }),
            question,
            detail,
        })
    }
}

/// What else goes into a slot that the new type reached.
#[derive(Default)]
pub(super) struct Mixed {
    /// How clear it is that this is another kind of value, 0 the clearest.
    sign: u8,
    /// `0` (lexer.rue:108), the clearest first.
    values: Vec<String>,
}

/// Whether a slot is a variable or a pattern's binding.
pub(super) fn is_variable(analysis: &Analysis, slot: Slot) -> bool {
    let Slot::Decl(file, start) = slot else {
        return false;
    };
    analysis
        .file(file)
        .and_then(FileInfo::tree)
        .and_then(|tree| tree.token_at_offset(start))
        .is_none_or(|token| !matches!(token.parent().kind(), SyntaxKind::Field | SyntaxKind::Param))
}

/// Slots that still hold the plain type though nothing but retyped slots
/// gets what they hold.
pub(super) struct Leftover<'a> {
    /// One that blocks nothing, and the edges it gives.
    pub(super) walker: &'a Walker<'a>,
    pub(super) files: &'a [&'a FileInfo],
    pub(super) edges: &'a [Edge],
    pub(super) family: &'a BTreeSet<Slot>,
    /// The expressions that became a constant's name.
    pub(super) replaced: &'a BTreeSet<(u32, u32, u32)>,
    /// Whether a read that goes into no slot says nothing of the value.
    pub(super) idle: &'a dyn Fn(SyntaxNode<'_>) -> bool,
}

/// What becomes of a slot's value where it is read.
enum Read {
    Into(Vec<Slot>),
    /// Compared with a value that could be wrapped as well.
    Compared,
    Elsewhere,
}

/// The slots outside the family whose value is read: what becomes of it at
/// each place, at how many a constant was written instead, and which slots,
/// with those of the family, give what they hold only to one another.
struct Reads {
    reads: BTreeMap<Slot, Vec<Read>>,
    gone: BTreeMap<Slot, usize>,
    joined: BTreeSet<Slot>,
}

impl Leftover<'_> {
    /// What else than its values goes into each slot of the family.
    /// `constant` gives the value of an expression that is a constant, and
    /// `ordinary` whether the type's own slots hold that value, so that it
    /// says nothing. `reached` says whether the family's values go to a slot
    /// through conversions, so that converting what it holds says nothing
    /// either: it may be one of them.
    pub(super) fn mixed(
        &self,
        flows: &[(u32, std::ops::Range<u32>, Slot)],
        plain: &dyn Fn(Slot) -> bool,
        constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> Option<String>,
        ordinary: &dyn Fn(&str) -> bool,
        reached: &dyn Fn(Slot) -> bool,
    ) -> BTreeMap<Slot, Mixed> {
        let analysis = self.walker.analysis;
        let is_constant = |info: &FileInfo, node: SyntaxNode<'_>| constant(info, node).is_some();
        let joined = self.reads(plain, &is_constant).joined;
        // The expressions whose value each slot gets.
        let mut inflow: BTreeMap<Slot, Vec<(&FileInfo, SyntaxNode<'_>)>> = BTreeMap::new();
        for (file, range, target) in flows {
            let Some(info) = analysis.file(*file) else {
                continue;
            };
            let node = info
                .tree()
                .and_then(|tree| node_at(tree, range.start, range.end));
            let values = node.into_iter().flat_map(values);
            let values = values.map(|value| (info, value));
            inflow.entry(*target).or_default().extend(values);
        }
        let shown = |info: &FileInfo, value: SyntaxNode<'_>| {
            let range = value.text_range();
            let written = &info.text()[range.start as usize..range.end as usize];
            let written = written.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut text = written.chars().take(32).collect::<String>();
            if text.len() < written.len() {
                text.push('…');
            }
            format!("`{text}` ({}:{})", info.path, info.line_col(range.start).0)
        };
        // What `value` says of its kind, with where that was seen.
        fn kind<'a>(
            (info, value): (&'a FileInfo, SyntaxNode<'a>),
            sign_of: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> Result<Option<u8>, Slot>,
            inflow: &BTreeMap<Slot, Vec<(&'a FileInfo, SyntaxNode<'a>)>>,
            joined: &BTreeSet<Slot>,
            family: &BTreeSet<Slot>,
            seen: &mut BTreeSet<Slot>,
        ) -> Option<(u8, (&'a FileInfo, SyntaxNode<'a>))> {
            match sign_of(info, value) {
                Ok(sign) => sign.map(|sign| (sign, (info, value))),
                Err(slot) if family.contains(&slot) || !seen.insert(slot) => None,
                Err(slot) => {
                    let values = inflow.get(&slot).into_iter().flatten();
                    let before = values
                        .filter_map(|value| kind(*value, sign_of, inflow, joined, family, seen))
                        .min_by_key(|(sign, _)| *sign);
                    // One used for other things too is unlike those that
                    // only lead here.
                    before.or((!joined.contains(&slot)).then_some((2, (info, value))))
                }
            }
        }
        let sign_of = |info: &FileInfo, value: SyntaxNode<'_>| {
            if let Some(value) = constant(info, value) {
                return Ok((!ordinary(&value)).then_some(1));
            }
            let leaves = self.walker.leaves(info.file, value);
            let inside = kinds::carried(value);
            let back = |inner: &SyntaxNode<'_>| matches!(self.walker.leaves(info.file, *inner).as_slice(), [Leaf::Slot(slot)] if reached(*slot));
            match leaves.as_slice() {
                [Leaf::Slot(slot)] => Err(*slot),
                _ if inside.iter().all(back) => Ok(None),
                // A number that is worked out is no name of something; what
                // another function makes may be anything.
                _ => Ok(
                    matches!(value.kind(), SyntaxKind::Binary | SyntaxKind::Intrinsic).then_some(0),
                ),
            }
        };
        let mut found: BTreeMap<Slot, Vec<(u8, String)>> = BTreeMap::new();
        for (target, values) in &inflow {
            if !self.family.contains(target) {
                continue;
            }
            for value in values {
                let mut seen = BTreeSet::new();
                let Some((sign, from)) =
                    kind(*value, &sign_of, &inflow, &joined, self.family, &mut seen)
                else {
                    continue;
                };
                let mut text = shown(value.0, value.1);
                if from.1 != value.1 || from.0.file != value.0.file {
                    text.push_str(&format!(" from {}", shown(from.0, from.1)));
                }
                found.entry(*target).or_default().push((sign, text));
            }
        }
        found
            .into_iter()
            .map(|(slot, mut values)| {
                values.sort_by_key(|(sign, _)| *sign);
                let mixed = Mixed {
                    sign: values[0].0,
                    values: values.into_iter().map(|(_, value)| value).collect(),
                };
                (slot, mixed)
            })
            .collect()
    }

    /// A line for each, the most used first. `plain` says whether a slot
    /// could be retyped, `constant` whether an expression is a constant, and
    /// `told` has those that another list names.
    pub(super) fn rows(
        &self,
        plain: &dyn Fn(Slot) -> bool,
        constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> bool,
        told: &BTreeMap<Slot, String>,
    ) -> Vec<String> {
        const SHOWN: usize = 8;
        let analysis = self.walker.analysis;
        let Reads {
            reads,
            gone,
            joined,
        } = self.reads(plain, constant);
        let mut rows = reads
            .iter()
            .filter(|(slot, _)| !is_variable(analysis, **slot) && !told.contains_key(slot))
            .filter_map(|(slot, reads)| {
                let name = full_name(analysis, *slot);
                let uses = reads.len();
                let each = match uses {
                    1 => "its one use".to_owned(),
                    _ => format!("each of its {uses} uses"),
                };
                if gone.get(slot) == Some(&uses) {
                    return Some((
                        uses,
                        format!("{name}: {each} is now a constant; nothing else uses it"),
                    ));
                }
                // A constant is not one kind of value more than another.
                if !joined.contains(slot) || returns_constant(analysis, *slot, constant) {
                    return None;
                }
                Some((
                    uses,
                    format!(
                        "{name}: {each} goes into a retyped slot; add it to seeds to retype it too"
                    ),
                ))
            })
            .collect::<Vec<_>>();
        rows.sort_by_key(|(uses, _)| std::cmp::Reverse(*uses));
        let more = rows.len().saturating_sub(SHOWN);
        let mut rows = rows
            .into_iter()
            .take(SHOWN)
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        if more > 0 {
            rows.push(format!("{more} more"));
        }
        rows
    }

    /// The slots whose values go nowhere but to the family, and the family.
    pub(super) fn leading(
        &self,
        plain: &dyn Fn(Slot) -> bool,
        constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> bool,
    ) -> BTreeSet<Slot> {
        self.reads(plain, constant).joined
    }

    fn reads(
        &self,
        plain: &dyn Fn(Slot) -> bool,
        constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> bool,
    ) -> Reads {
        let mut into: HashMap<(u32, u32, u32), Vec<Slot>> = HashMap::new();
        for edge in self.edges {
            let at = (edge.file, edge.start, edge.end);
            into.entry(at).or_default().push(edge.to);
        }
        let mut reads: BTreeMap<Slot, Vec<Read>> = BTreeMap::new();
        let mut gone: BTreeMap<Slot, usize> = BTreeMap::new();
        for info in self.files {
            let Some(tree) = info.tree() else { continue };
            for node in descendants(tree.root()) {
                let Some(slot) = self.read(info.file, node) else {
                    continue;
                };
                if self.family.contains(&slot) {
                    continue;
                }
                let range = node.text_range();
                let at = (info.file, range.start, range.end);
                if self.replaced.contains(&at) {
                    *gone.entry(slot).or_default() += 1;
                }
                let read = match into.get(&at) {
                    Some(slots) => Read::Into(slots.clone()),
                    None if against_constant(node, &|other| constant(info, other))
                        || (self.idle)(node) =>
                    {
                        Read::Compared
                    }
                    None => Read::Elsewhere,
                };
                reads.entry(slot).or_default().push(read);
            }
        }
        // A slot joins when all it holds goes to those that did, so one that
        // only feeds another leftover is one too.
        reads.retain(|slot, _| plain(*slot));
        let mut joined = self.family.clone();
        loop {
            let found = reads
                .iter()
                .filter(|(slot, _)| !joined.contains(slot))
                .filter(|(_, reads)| {
                    let fits = |read: &Read| match read {
                        Read::Into(slots) => slots.iter().all(|slot| joined.contains(slot)),
                        Read::Compared => true,
                        Read::Elsewhere => false,
                    };
                    reads.iter().all(fits) && reads.iter().any(|read| matches!(read, Read::Into(_)))
                })
                .map(|(slot, _)| *slot)
                .collect::<Vec<_>>();
            if found.is_empty() {
                break;
            }
            joined.extend(found);
        }
        Reads {
            reads,
            gone,
            joined,
        }
    }

    /// The slot whose value `node`, as a whole, reads.
    fn read(&self, file: u32, node: SyntaxNode<'_>) -> Option<Slot> {
        if let Some((variable, _)) = shorthand(self.walker, file, node) {
            return variable;
        }
        if !matches!(
            node.kind(),
            SyntaxKind::Path | SyntaxKind::FieldAccess | SyntaxKind::Call | SyntaxKind::MethodCall
        ) {
            return None;
        }
        let parent = node.parent()?;
        let first = || child_nodes(parent).next() == Some(node);
        let part = match parent.kind() {
            SyntaxKind::FieldAccess => first(),
            SyntaxKind::Assign => first() && operator(parent).as_deref() == Some("="),
            // A shorthand initializer is read as one.
            SyntaxKind::FieldInit => parent.tokens().count() == 1,
            _ => false,
        };
        match self.walker.leaves(file, node).as_slice() {
            [Leaf::Slot(slot)] if !part => Some(*slot),
            _ => None,
        }
    }
}

/// Whether `node` is compared, by `==` or `!=`, with a constant.
fn against_constant(node: SyntaxNode<'_>, constant: &dyn Fn(SyntaxNode<'_>) -> bool) -> bool {
    consumer(node).is_some_and(|(parent, child)| {
        parent.kind() == SyntaxKind::Binary
            && matches!(operator(parent).as_deref(), Some("==" | "!="))
            && child_nodes(parent)
                .find(|side| *side != child)
                .is_some_and(constant)
    })
}

/// Whether `slot` is the result of a function that returns only a constant.
pub(super) fn returns_constant(
    analysis: &Analysis,
    slot: Slot,
    constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> bool,
) -> bool {
    let Slot::Ret(file, start) = slot else {
        return false;
    };
    let info = analysis.file(file);
    let body = info
        .and_then(FileInfo::tree)
        .and_then(|tree| tree.token_at_offset(start))
        .and_then(|token| {
            child_nodes(token.parent()).find(|child| child.kind() == SyntaxKind::Block)
        });
    match (info, body.and_then(block_tail)) {
        (Some(info), Some(tail)) => constant(info, tail),
        _ => false,
    }
}
