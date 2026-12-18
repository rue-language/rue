//! `introduce-newtype`: wrap a primitive in a named single-field struct and
//! retype the slots that hold it (ADR-0099 named refactorings).
//!
//! The values are followed with introduce-enum's slot union-find, joined
//! only through assignment-like flow (let, assignment, argument, field
//! initializer, return); a comparison or arithmetic between a wrapped value
//! and a plain one unwraps instead of pulling the plain slot in. At the
//! family's edge the tool wraps a plain value flowing in
//! (`Name { value: x }`) and unwraps one used as a number or passed where a
//! plain value is expected (`x.value`). Both keep the exact value, and `==`
//! on a single-field struct compares that field, so the edit never changes
//! what the program does; a slot it cannot retype is never joined.

use super::super::fields::counted as counted_as;
use super::constants::StandIn;
use super::seeds::Seeds;
use super::*;

/// The primitive types a newtype can wrap.
pub(super) const WRAPPABLE: &[&str] = &[
    "u8", "u16", "u32", "u64", "usize", "i8", "i16", "i32", "i64", "isize", "bool", "f32", "f64",
];

/// Where a value flowing into the family must be wrapped: the value itself,
/// or each branch of it, unless it is already a wrapped value.
fn wrap_points(
    node: SyntaxNode<'_>,
    wrapped: &dyn Fn(SyntaxNode<'_>) -> bool,
) -> Vec<(u32, u32, bool)> {
    spread::values(node)
        .into_iter()
        .filter(|value| !wrapped(*value))
        .map(|value| {
            let range = value.text_range();
            (range.start, range.end, value.kind() == SyntaxKind::Literal)
        })
        .collect()
}

/// The binding and path of an import of `target` that `file` can add: the
/// target's file name, when nothing at the file's top level has that name.
fn addable_import(analysis: &Analysis, file: u32, target: &Path) -> Option<(String, String)> {
    let binding = target.file_stem()?.to_str()?.to_owned();
    if !valid_identifier(&binding) {
        return None;
    }
    let module = analysis
        .resolved
        .modules
        .iter()
        .find(|module| module.file == file)?
        .logical_path
        .clone();
    if analysis.resolved.declarations.iter().any(|declaration| {
        declaration.id.module == module
            && declaration.id.owner.is_none()
            && *declaration.id.name == *binding
    }) {
        return None;
    }
    let from = std::fs::canonicalize(analysis.file(file)?.physical.parent()?).ok()?;
    let to = std::fs::canonicalize(target).ok()?;
    let common = from.ancestors().find(|ancestor| to.starts_with(ancestor))?;
    let ups = from.strip_prefix(common).ok()?.components().count();
    let down = to.strip_prefix(common).ok()?;
    let mut path = "../".repeat(ups);
    path.push_str(&down.to_string_lossy());
    Some((binding, path))
}

/// A function that is passed as a value keeps its signature: the parameter
/// it is passed to says what it must be. Refused with what to keep.
fn refuse_function_values(
    analysis: &Analysis,
    decls: &HashMap<&ResolvedUseTarget, (u32, u32)>,
    family: &BTreeSet<Slot>,
) -> Result<(), Refusal> {
    // The function that each retyped parameter or result belongs to.
    let owner = |slot: Slot| -> Option<(u32, u32)> {
        match slot {
            Slot::Ret(file, start) => Some((file, start)),
            Slot::Decl(file, start) => {
                let token = analysis.file(file)?.tree()?.token_at_offset(start)?;
                if token.parent().kind() != SyntaxKind::Param {
                    return None;
                }
                let function = enclosing_function(token.parent())?;
                let name = direct_tokens(function).find(is_ident)?;
                Some((file, name.text_range().start))
            }
            Slot::Elem(..) => None,
        }
    };
    let mut owned: BTreeMap<(u32, u32), Vec<Slot>> = BTreeMap::new();
    for slot in family {
        if let Some(function) = owner(*slot) {
            owned.entry(function).or_default().push(*slot);
        }
    }
    let mut keep = Vec::new();
    let mut places = Vec::new();
    let sites = analysis.sites.iter().filter(|site| site.role == "fnref");
    for site in sites {
        let Some(slots) = decls.get(&site.target).and_then(|at| owned.get(at)) else {
            continue;
        };
        if let Some(info) = analysis.file(site.file) {
            places.push(format!("{}:{}", info.path, info.line_col(site.start).0));
        }
        keep.extend(slots.iter().map(|slot| spread::name(analysis, *slot)));
    }
    let Some(place) = places.first() else {
        return Ok(());
    };
    keep.sort();
    keep.dedup();
    Err(Refusal::new(
        "function-value",
        format!(
            "{} passed as a value (at {place}), so its signature must stay; pass keep: {} and the values are unwrapped where they go in",
            match keep.as_slice() {
                [one] => format!("`{}` is a function that is", one.split('(').next().unwrap_or(one)),
                _ => "functions that the type would reach are".to_owned(),
            },
            json!(keep),
        ),
    )
    .with(json!({"keep": keep, "places": places.into_iter().take(10).collect::<Vec<_>>()})))
}

/// The call that `node` is an argument of.
fn called_with(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let list = node.parent()?;
    list.parent().filter(|_| list.kind() == SyntaxKind::ArgList)
}

/// The written type of a slot, as text.
pub(super) fn written_type(
    analysis: &Analysis,
    lists: &containers::Containers,
    slot: Slot,
) -> Option<String> {
    if let (Slot::Elem(..), Some(list)) = (slot, lists.get(slot)) {
        return Some(list.element.clone());
    }
    let (Slot::Decl(file, _) | Slot::Ret(file, _) | Slot::Elem(file, _)) = slot;
    let tree = analysis.file(file)?.tree()?;
    slot_type(tree, slot).map(|ty| ty.to_text().trim().to_owned())
}

/// The function named `main` at the top of a file.
fn is_main(analysis: &Analysis, slot: Slot) -> bool {
    let Slot::Ret(file, start) = slot else {
        return false;
    };
    analysis.file(file).is_some_and(|info| {
        info.text()[start as usize..].starts_with("main")
            && !info.text()[start as usize + 4..]
                .starts_with(|c: char| c.is_alphanumeric() || c == '_')
    })
}

fn site_label(analysis: &Analysis, file: u32, start: u32, end: u32, reason: &str) -> String {
    let Some(info) = analysis.file(file) else {
        return String::new();
    };
    let (line, column) = info.line_col(start);
    let text = info.text()[start as usize..end as usize].replace('\n', " ");
    let text = if text.chars().count() > 40 {
        format!("{}…", text.chars().take(40).collect::<String>())
    } else {
        text
    };
    let reason = match reason {
        "" => String::new(),
        reason => format!(" ({reason})"),
    };
    format!("{}:{line}:{column} `{text}`{reason}", info.path)
}

fn bounded(mut labels: Vec<String>) -> Value {
    const SHOWN: usize = 20;
    let count = labels.len();
    labels.truncate(SHOWN);
    json!({"count": count, "sites": labels, "more": count.saturating_sub(SHOWN)})
}

/// What the tool writes into the source.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Inserted {
    /// The new type, as a slot's type or the head of a construction.
    Type,
    /// A read of its field.
    Field,
    /// One of `constants`, by its place among them.
    Constant(usize),
    /// A list of the new type, by its place among those declared.
    List(usize),
    /// The type (true) or its field (false) at this many bytes into the
    /// text that replaces a shorthand initializer.
    Shorthand(bool, u32),
}

/// Where values go between the family and the slots `keep` holds plain, and
/// the selectors at which nothing had to stop.
fn boundary(
    analysis: &Analysis,
    edges: &[spread::Edge],
    family: &BTreeSet<Slot>,
    keep: &[(String, BTreeSet<Slot>)],
) -> Value {
    let kept = |slot: &Slot| keep.iter().any(|(_, slots)| slots.contains(slot));
    let mut sites = BTreeMap::new();
    for edge in edges {
        let crossing = if family.contains(&edge.from) && kept(&edge.to) {
            format!("unwrapped into {}", spread::name(analysis, edge.to))
        } else if kept(&edge.from) && family.contains(&edge.to) {
            format!("wrapped from {}", spread::name(analysis, edge.from))
        } else {
            continue;
        };
        sites.insert(
            (edge.file, edge.start, edge.end),
            site_label(analysis, edge.file, edge.start, edge.end, &crossing),
        );
    }
    let mut result = bounded(sites.into_values().collect());
    let idle = keep
        .iter()
        .filter(|(_, slots)| {
            !edges
                .iter()
                .any(|edge| family.contains(&edge.from) && slots.contains(&edge.to))
        })
        .map(|(written, _)| written.as_str())
        .collect::<Vec<_>>();
    if !idle.is_empty() {
        result["stoppedNothing"] = json!(idle);
    }
    result
}

/// An alias for a list of the new type, beside one for a list of the plain.
struct NewList {
    old: ResolvedDefinitionId,
    name: String,
    /// How many places name it instead of the old one.
    uses: usize,
}

impl NewList {
    /// Declare it after the old one, or in its place when nothing else in the
    /// program can name that.
    fn declare(
        &self,
        items: &fields::Items<'_>,
        lists: &containers::Containers,
        edits: &mut BTreeMap<u32, Vec<TextEdit>>,
        spelling: &mut dyn FnMut(u32, (u32, u32)) -> Option<String>,
    ) {
        let declaration = items.declaration(&self.old);
        let element = lists.element_of(&self.old);
        let (Some(declaration), Some((file, start, end))) = (declaration, element) else {
            return;
        };
        let (Some(node), Some(info)) = (items.node(declaration), items.analysis.file(file)) else {
            return;
        };
        let Some(spelled) = spelling(file, (start, end)) else {
            return;
        };
        let Some((name_start, name_end)) = first_ident(node) else {
            return;
        };
        let nodes = info.tree().map(|tree| tree.root().tokens());
        let named = nodes.into_iter().flatten();
        let named = named
            .filter(|token| token.text() == &*self.old.name)
            .count();
        let text = info.text();
        let list = edits.entry(file).or_default();
        if !declaration.is_public && named == self.uses + 1 {
            list.push(TextEdit {
                start: name_start - 1,
                end: name_end,
                text: format!(" {}", self.name),
            });
            list.push(TextEdit {
                start,
                end,
                text: spelled,
            });
            return;
        }
        let range = node.text_range();
        let at = |offset: u32| (offset - range.start) as usize;
        let written = &text[range.start as usize..range.end as usize];
        let declared = format!(
            "{}{}{}{}{}{}",
            line_ending(text, range.end),
            &written[..at(name_start)],
            self.name,
            &written[at(name_end)..at(start)],
            spelled,
            &written[at(end)..],
        );
        list.push(TextEdit {
            start: range.end,
            end: range.end,
            text: declared,
        });
    }
}

/// `edges` without those into the elements of a list that something else than
/// the new type's values goes into as well, with a place for each such list.
fn only_whole_lists(
    walker: &Walker<'_>,
    flow: &Flow,
    mut edges: Vec<spread::Edge>,
    seeds: &[Slot],
    constant: &dyn Fn(&FileInfo, SyntaxNode<'_>) -> bool,
) -> (Vec<spread::Edge>, BTreeMap<Slot, String>) {
    let analysis = walker.analysis;
    let is_elements = |slot: &Slot| matches!(slot, Slot::Elem(..));
    let mut whole = seeds
        .iter()
        .copied()
        .filter(is_elements)
        .collect::<BTreeSet<_>>();
    loop {
        let blocked = |slot: &Slot| is_elements(slot) && !whole.contains(slot);
        let open = edges
            .iter()
            .filter(|edge| !blocked(&edge.from) && !blocked(&edge.to));
        let open = open.copied().collect::<Vec<_>>();
        let family = spread::reach(&open, seeds, &|_| false, None);
        let family = family.order.into_iter().collect::<BTreeSet<_>>();
        let mut foreign = BTreeMap::new();
        let mut found = false;
        let entered = edges
            .iter()
            .filter(|edge| blocked(&edge.to) && family.contains(&edge.from))
            .map(|edge| edge.to)
            .collect::<BTreeSet<_>>();
        for slot in entered {
            // The lists that share its elements.
            let shared = |edge: &spread::Edge| is_elements(&edge.from) && is_elements(&edge.to);
            let sharing = edges.iter().filter(|edge| shared(edge));
            let sharing = sharing.copied().collect::<Vec<_>>();
            let group = spread::reach(&sharing, &[slot], &|_| false, None).order;
            let other = flow
                .flows
                .iter()
                .filter(|(.., target)| group.contains(target))
                .find_map(|(file, range, _)| {
                    let info = analysis.file(*file)?;
                    let node = node_at(info.tree()?, range.start, range.end)?;
                    spread::values(node).into_iter().find_map(|value| {
                        let fits = constant(info, value)
                            || matches!(walker.leaves(*file, value).as_slice(), [Leaf::Slot(from)] if family.contains(from) || group.contains(from));
                        let at = value.text_range();
                        (!fits).then(|| {
                            format!("it also gets {}", site_label(analysis, *file, at.start, at.end, "not such a value"))
                        })
                    })
                });
            match other {
                Some(other) => {
                    foreign.insert(slot, other);
                }
                None => {
                    found = true;
                    whole.extend(group);
                }
            }
        }
        if !found {
            edges.retain(|edge| {
                !foreign.contains_key(&edge.to) && {
                    let blocked = |slot: &Slot| is_elements(slot) && !whole.contains(slot);
                    !blocked(&edge.to) && !blocked(&edge.from)
                }
            });
            return (edges, foreign);
        }
    }
}

pub(crate) fn introduce_newtype_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let type_name = string_arg(arguments, "name")?.to_owned();
    if !valid_identifier(&type_name) || matches!(type_name.as_str(), "Self" | "self") {
        return Err(Refusal::new(
            "bad-name",
            format!("`{type_name}` is not an identifier"),
        ));
    }
    let field = arguments
        .get("field")
        .and_then(Value::as_str)
        .unwrap_or("value")
        .to_owned();
    if !valid_identifier(&field) {
        return Err(Refusal::new(
            "bad-name",
            format!("field `{field}` is not an identifier"),
        ));
    }
    let seeds = arguments
        .get("seeds")
        .and_then(Value::as_array)
        .map(|seeds| {
            seeds
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if seeds.is_empty() {
        return Err(Refusal::new(
            "bad-arguments",
            "name the seeds: fields (T.field), functions (their result) or parameters (f(param)) that should hold the new type",
        ));
    }
    let skip = leaves_unverified(arguments)?;
    with_program(root, |program, analysis, timing| {
        let files = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .collect::<Vec<_>>();
        let decls = analysis
            .declaration_names
            .iter()
            .map(|(target, (file, start, _))| (target, (*file, *start)))
            .collect::<HashMap<_, _>>();
        let sites = exact_sites(analysis);
        let items = fields::Items::new(analysis);
        let lists = containers::Containers::find(&items, &files);
        // Seeds are resolved with a walker that blocks nothing.
        let plain = Walker {
            analysis,
            sites: sites.clone(),
            decls: decls.clone(),
            constants: &[],
            blocked: None,
            wide_fields: wide_field_sites(analysis),
            lists: Some(&lists),
        };
        let found = Seeds::find(&plain, &lists, &files, arguments, &seeds, None, |slot| {
            !is_main(analysis, slot)
        })?;
        let seed_slots = &found.slots;
        let keep = &found.keep;
        if let Some((seed, _)) = found
            .single
            .iter()
            .find(|(_, slot)| is_main(analysis, *slot))
        {
            return Err(Refusal::new(
                "bad-seed",
                format!(
                    "`{seed}` is main's result, the exit code, which must stay a plain integer"
                ),
            ));
        }
        let wrapped = written_type(analysis, &lists, seed_slots[0]).unwrap_or_default();
        for (seed, slot) in &found.single {
            let ty = written_type(analysis, &lists, *slot).unwrap_or_default();
            if !WRAPPABLE.contains(&ty.as_str()) || ty != wrapped {
                return Err(Refusal::new(
                    "bad-seed",
                    format!(
                        "`{seed}` is declared as `{ty}`; every seed must be written as the same primitive type ({})",
                        WRAPPABLE.join(", ")
                    ),
                ));
            }
        }
        let (home, seed_start) = match seed_slots[0] {
            Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start) => {
                (file, start)
            }
        };
        let home_info = analysis.file(home).expect("file of a seed");
        let home_module = analysis
            .resolved
            .modules
            .iter()
            .find(|module| module.file == home)
            .map(|module| module.logical_path.clone())
            .unwrap_or_default();
        if analysis.resolved.declarations.iter().any(|declaration| {
            declaration.id.module == home_module
                && declaration.id.owner.is_none()
                && *declaration.id.name == *type_name
        }) {
            return Err(Refusal::new(
                "name-taken",
                format!("`{type_name}` is already declared in {}", home_info.path),
            ));
        }

        let mut named = constants::wanted(arguments, &wrapped)?;
        for constant in &named {
            if constant.name == type_name || items.get(&home_info.logical, &constant.name).is_some()
            {
                return Err(Refusal::new(
                    "name-taken",
                    format!(
                        "constants: `{}` is already declared in {}; choose another name",
                        constant.name, home_info.path
                    ),
                ));
            }
        }

        let fallback = match arguments.get("fallback").and_then(Value::as_str) {
            None => None,
            Some(name) => {
                let found = named.iter().position(|constant| constant.name == name);
                Some(found.ok_or_else(|| {
                    Refusal::new(
                        "bad-arguments",
                        format!("fallback: `{name}` is none of the names in constants"),
                    )
                })?)
            }
        };

        // --- Value flow --------------------------------------------------
        // Only a slot the tool can retype joins: editable, written as the
        // wrapped type (or an unannotated local), and not main's result,
        // which is the exit code.
        // The same flows with nothing kept out, for what is left plain.
        let around = std::cell::OnceCell::new();
        let around = || {
            around.get_or_init(|| {
                let mut flow = Flow::new();
                build_flow(&plain, &files, &mut flow, false);
                let edges = spread::edges(&plain, &files, &flow, false);
                (flow, edges)
            })
        };
        let unknown = std::cell::OnceCell::new();
        let unknown = || {
            unknown.get_or_init(|| {
                let (flow, edges) = around();
                lists.unknown(&plain, &files, flow, edges)
            })
        };
        let joinable = |slot: Slot| {
            if let Slot::Elem(..) = slot {
                return lists.get(slot).is_some_and(|list| list.element == wrapped)
                    && lists.retypable(analysis, slot)
                    && !unknown().contains_key(&slot);
            }
            let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
            let Some(info) = analysis.file(file) else {
                return false;
            };
            if !info.editable || is_main(analysis, slot) {
                return false;
            }
            let Some(tree) = info.tree() else {
                return false;
            };
            match slot_type(tree, slot) {
                Some(ty) => ty.to_text().trim() == wrapped,
                None => {
                    matches!(slot, Slot::Decl(..))
                        && tree
                            .token_at_offset(start)
                            .is_some_and(|token| token.parent().kind() == SyntaxKind::LetPattern)
                }
            }
        };
        let kept = keep
            .iter()
            .flat_map(|(_, slots)| slots.iter().copied())
            .collect::<BTreeSet<_>>();
        let blocked =
            |slot: Slot| kept.contains(&slot) || !joinable(slot) && lists.elements(slot).is_none();
        let walker = Walker {
            analysis,
            sites,
            decls,
            constants: &[],
            blocked: Some(&blocked),
            wide_fields: wide_field_sites(analysis),
            lists: Some(&lists),
        };
        let mut flow = Flow::new();
        build_flow(&walker, &files, &mut flow, false);
        // Follow values forward only: a slot joins when a wrapped value
        // flows into it. A plain value flowing into the family is wrapped
        // where it enters rather than pulling its source in, so a helper's
        // unrelated callers and a function's other numbers stay plain.
        let edges = spread::edges(&walker, &files, &flow, false);
        let constant = |info: &FileInfo, node: SyntaxNode<'_>| {
            constants::known(&items, info, node, constants::STEPS).map(|known| known.value)
        };
        // A list is retyped only when nothing else goes into it: the elements
        // that are wrapped one by one would each have to be told apart.
        let (edges, mixed_lists) =
            only_whole_lists(&walker, &flow, edges, seed_slots, &|info, node| {
                constant(info, node).is_some()
            });
        let spread = spread::reach(&edges, seed_slots, &|_| false, None);
        let family_slots = spread.order.iter().copied().collect::<BTreeSet<_>>();
        refuse_function_values(analysis, &walker.decls, &family_slots)?;
        let retypable = |slot: Slot| !kept.contains(&slot) && joinable(slot);
        // Where the family's values go when conversions are followed too.
        let likely = std::cell::OnceCell::new();
        let likely = || {
            likely.get_or_init(|| {
                let flows = kinds::Flows::find(&plain, &items, &files, &around().0);
                seeds::Likely::find(&flows, &family_slots, &kept, &retypable, &|info, node| {
                    constant(info, node).is_some()
                })
            })
        };
        let chosen = named
            .iter()
            .map(|constant| constant.value.clone())
            .collect::<Vec<_>>();
        let mixed = || {
            let (flow, edges) = around();
            // What a list gives where it has nothing is no element of it.
            let defaults = |file: u32, range: &std::ops::Range<u32>| {
                let tree = analysis.file(file).and_then(FileInfo::tree);
                let node = tree.and_then(|tree| node_at(tree, range.start, range.end));
                node.and_then(called_with)
                    .is_some_and(|call| lists.read(&plain, file, call).is_some())
            };
            let flows = flow.flows.iter();
            let flows = flows
                .filter(|(file, range, _)| !defaults(*file, range))
                .cloned()
                .collect::<Vec<_>>();
            let mut often: BTreeMap<String, usize> = BTreeMap::new();
            let mut seeded = BTreeSet::new();
            for (file, range, target) in &flows {
                let info = analysis
                    .file(*file)
                    .filter(|_| family_slots.contains(target));
                let node = info
                    .and_then(FileInfo::tree)
                    .and_then(|tree| node_at(tree, range.start, range.end));
                for value in node.into_iter().flat_map(spread::values) {
                    if let Some(value) = info.and_then(|info| constant(info, value)) {
                        if seed_slots.contains(target) {
                            seeded.insert(value.clone());
                        }
                        *often.entry(value).or_default() += 1;
                    }
                }
            }
            let most = often.iter().max_by_key(|(_, count)| **count);
            let ordinary = |value: &str| {
                most.is_some_and(|(most, _)| most == value)
                    || seeded.contains(value)
                    || chosen.iter().any(|chosen| chosen == value)
                    || constants::stands_for_none(&wrapped, value)
            };
            let leftover = spread::Leftover {
                walker: &plain,
                files: &files,
                edges,
                family: &family_slots,
                replaced: &BTreeSet::new(),
                idle: &|_| false,
            };
            leftover.mixed(&flows, &retypable, &constant, &ordinary, &|slot| {
                likely().reached.contains(&slot)
            })
        };
        // A refusal that a slot far from the seeds caused says first how the
        // type got there, since that is what the caller can change.
        let explained = |mut refusal: Refusal, causes: &BTreeSet<Slot>| {
            let mixed = mixed();
            if let Some(report) = spread.report(
                analysis, &edges, seed_slots, causes, keep, &type_name, &mixed,
            ) {
                let said = [report.headline, Some(refusal.message), report.question];
                refusal.message = said.into_iter().flatten().collect::<Vec<_>>().join("; ");
                if refusal.detail.is_null() {
                    refusal.detail = json!({});
                }
                if let Value::Object(detail) = &mut refusal.detail {
                    detail.insert("spread".to_owned(), report.detail);
                }
            }
            refusal
        };
        // The slot for whose sake each place is edited, or must be decided.
        let mut sake: BTreeMap<(u32, u32), Slot> = BTreeMap::new();
        let family_value = |file: u32, node: SyntaxNode<'_>| matches!(walker.leaves(file, node).as_slice(), [Leaf::Slot(slot)] if family_slots.contains(slot));

        // --- Spelling and decisions --------------------------------------
        let mut decisions: Vec<Decision> = Vec::new();
        let mut spellings: HashMap<u32, Option<String>> = HashMap::new();
        let mut added_imports: BTreeMap<u32, (String, String)> = BTreeMap::new();
        let mut spelling = |file: u32, decisions: &mut Vec<Decision>, at: (u32, u32)| {
            let spelled = spellings
                .entry(file)
                .or_insert_with(|| {
                    if file == home {
                        return Some(type_name.clone());
                    }
                    if let Some(binding) = import_binding(analysis, file, &home_info.physical) {
                        return Some(format!("{binding}.{type_name}"));
                    }
                    // Adding the import is safe when its binding names
                    // nothing else at the file's top level.
                    let (binding, path) = addable_import(analysis, file, &home_info.physical)?;
                    let spelled = format!("{binding}.{type_name}");
                    added_imports.insert(file, (binding, path));
                    Some(spelled)
                })
                .clone();
            if spelled.is_none() {
                decisions.push(Decision {
                    file,
                    start: at.0,
                    end: at.1,
                    reason: format!("this file does not import {}, where the new type is declared, and its file name is already a name here; add the import first", home_info.path),
                });
            }
            spelled
        };
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut inserted: Vec<(u32, u32, String, Inserted)> = Vec::new();
        let mut mentions = BTreeSet::new();
        for slot in &family_slots {
            let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) =
                *slot;
            let Some(tree) = analysis.file(file).and_then(FileInfo::tree) else {
                continue;
            };
            sake.insert((file, start), *slot);
            if matches!(slot, Slot::Elem(..)) {
                mentions.extend(lists.mentions(analysis, &flow, *slot));
                continue;
            }
            if let Some(ty) = slot_type(tree, *slot)
                && let Some(spelled) = spelling(file, &mut decisions, (start, start))
            {
                let range = ty.text_range();
                sake.insert((file, range.start), *slot);
                inserted.push((file, range.start, spelled.clone(), Inserted::Type));
                edits.entry(file).or_default().push(TextEdit {
                    start: range.start,
                    end: range.end,
                    text: spelled,
                });
            }
        }
        let mut new_lists: Vec<NewList> = Vec::new();
        for mention in mentions {
            let Some(alias) = &mention.alias else {
                if let Some(spelled) =
                    spelling(mention.file, &mut decisions, (mention.start, mention.end))
                {
                    inserted.push((mention.file, mention.start, spelled.clone(), Inserted::Type));
                    edits.entry(mention.file).or_default().push(TextEdit {
                        start: mention.start,
                        end: mention.end,
                        text: spelled,
                    });
                }
                continue;
            };
            let known = new_lists.iter().position(|list| list.old == *alias);
            let index = match known {
                Some(index) => index,
                None => {
                    let free = [format!("{type_name}s"), format!("{type_name}List")];
                    let free = free.into_iter().find(|name| {
                        items.get(&alias.module, name).is_none()
                            && !named.iter().any(|constant| constant.name == *name)
                    });
                    new_lists.push(NewList {
                        old: alias.clone(),
                        name: free.unwrap_or_else(|| format!("{type_name}Elements")),
                        uses: 0,
                    });
                    new_lists.len() - 1
                }
            };
            new_lists[index].uses += 1;
            let name = new_lists[index].name.clone();
            inserted.push((
                mention.file,
                mention.start,
                name.clone(),
                Inserted::List(index),
            ));
            // With the character before it, since this is no renaming: the
            // name means something else now.
            let text = analysis.file(mention.file).map_or("", FileInfo::text);
            let from = mention.start - 1;
            edits.entry(mention.file).or_default().push(TextEdit {
                start: from,
                end: mention.end,
                text: format!("{}{name}", &text[from as usize..mention.start as usize]),
            });
        }
        for list in &new_lists {
            list.declare(&items, &lists, &mut edits, &mut |file, at| {
                spelling(file, &mut decisions, at)
            });
        }
        // Unwraps go before wraps so that, where both insert at one offset,
        // `.value` lands inside the construction.
        let mut unwrapped = Vec::new();
        // Where a retyped slot is used as a number, the first place of each.
        let mut counted_at = BTreeMap::new();
        // Values with a name that retyped ones are compared with.
        let mut compared: BTreeMap<(u32, u32, u32), constants::Known> = BTreeMap::new();
        for info in &files {
            let Some(tree) = info.tree() else { continue };
            let file = info.file;
            for node in descendants(tree.root()) {
                // A shorthand initializer's one token is both the field and
                // a read of the variable. With both retyped it stays right.
                if let Some((variable, holder)) = spread::shorthand(&plain, file, node) {
                    let retyped =
                        |slot: &Option<Slot>| slot.filter(|slot| family_slots.contains(slot));
                    let range = node.text_range();
                    let name = &info.text()[range.start as usize..range.end as usize];
                    // `id` is written `id: Id { value: id }`, or `id: id.value`.
                    let written = match (retyped(&variable), retyped(&holder)) {
                        (None, Some(slot)) => {
                            sake.insert((file, range.start), slot);
                            spelling(file, &mut decisions, (range.start, range.end)).map(
                                |spelled| {
                                    let label = format!("{name}: ");
                                    let at = label.len() as u32;
                                    let text = format!("{label}{spelled} {{ {field}: {name} }}");
                                    (text, spelled, Inserted::Shorthand(true, at))
                                },
                            )
                        }
                        (Some(slot), None) => {
                            sake.insert((file, range.start), slot);
                            let at = (name.len() * 2 + 3) as u32;
                            let text = format!("{name}: {name}.{field}");
                            Some((text, field.to_string(), Inserted::Shorthand(false, at)))
                        }
                        _ => None,
                    };
                    if let Some((text, probe, what)) = written {
                        inserted.push((file, range.start, probe, what));
                        edits.entry(file).or_default().push(TextEdit {
                            start: range.start,
                            end: range.end,
                            text,
                        });
                    }
                }
                if !matches!(
                    node.kind(),
                    SyntaxKind::Path
                        | SyntaxKind::FieldAccess
                        | SyntaxKind::Call
                        | SyntaxKind::MethodCall
                ) || !family_value(file, node)
                {
                    continue;
                }
                // `a.b` is judged as a whole, not by its base.
                if let Some(parent) = node.parent()
                    && parent.kind() == SyntaxKind::FieldAccess
                    && child_nodes(parent).next() == Some(node)
                {
                    continue;
                }
                let Some((parent, child)) = consumer(node) else {
                    continue;
                };
                let into_family = |place: Option<SyntaxNode<'_>>| {
                    place.is_some_and(|place| family_value(file, place))
                };
                let returns_family = |function: Option<SyntaxNode<'_>>| {
                    function
                        .and_then(|function| name_before(function, |child| matches!(child, SyntaxElement::Token(token) if token.kind() == rue_lexer::TokenKind::LParen)))
                        .is_some_and(|(start, _)| family_slots.contains(&Slot::Ret(file, start)))
                };
                if seeds::is_counted(parent)
                    && let [Leaf::Slot(slot)] = walker.leaves(file, node).as_slice()
                {
                    let range = node.text_range();
                    counted_at.entry(*slot).or_insert((file, range.start));
                }
                let reason = match parent.kind() {
                    SyntaxKind::ExprStatement => None,
                    SyntaxKind::Let => {
                        let local = child_nodes(parent)
                            .find(|child| child.kind() == SyntaxKind::LetPattern)
                            .and_then(first_ident)
                            .map(|(start, _)| Slot::Decl(file, start));
                        (!local.is_some_and(|slot| family_slots.contains(&slot)))
                            .then(|| "stored in a variable that keeps the plain type".to_owned())
                    }
                    SyntaxKind::Assign => {
                        let place = child_nodes(parent).next();
                        let plain_assign = operator(parent).as_deref() == Some("=");
                        if place == Some(child) {
                            (!plain_assign).then(|| {
                                format!("updated with `{}`", operator(parent).unwrap_or_default())
                            })
                        } else if plain_assign && into_family(place) {
                            None
                        } else {
                            Some("stored into a place that keeps the plain type".to_owned())
                        }
                    }
                    SyntaxKind::FieldInit => {
                        let field = first_ident(parent)
                            .and_then(|name| walker.field_site(file, name.0))
                            .and_then(|site| plain.slot_of_target(&site.target));
                        (!field.is_some_and(|slot| family_slots.contains(&slot)))
                            .then(|| "initializes a field that keeps the plain type".to_owned())
                    }
                    SyntaxKind::ArgList => {
                        let followed = parent
                            .parent()
                            .and_then(|call| walker.parameters(file, call))
                            .and_then(|params| {
                                let position = child_nodes(parent).position(|arg| arg == child)?;
                                params.get(position).copied()?
                            })
                            .is_some_and(|param| family_slots.contains(&param));
                        (!followed).then(|| "passed where a plain value is expected".to_owned())
                    }
                    SyntaxKind::Function | SyntaxKind::Method => (!returns_family(Some(parent)))
                        .then(|| "returned as a plain value".to_owned()),
                    SyntaxKind::Jump => (!returns_family(enclosing_function(parent)))
                        .then(|| "returned as a plain value".to_owned()),
                    SyntaxKind::Binary
                        if matches!(operator(parent).as_deref(), Some("==" | "!=")) =>
                    {
                        // The other side is wrapped when every value it can
                        // be is (an `if` of two wrapped values, say).
                        let other = child_nodes(parent).find(|side| *side != child);
                        let wrapped_side = |node: SyntaxNode<'_>| {
                            let leaves = walker.leaves(file, node);
                            !leaves.is_empty()
                                && leaves.iter().all(|leaf| matches!(leaf, Leaf::Slot(slot) if family_slots.contains(slot)))
                        };
                        let known = other.filter(|_| wrapped_side(child)).and_then(|other| {
                            Some((
                                other,
                                constants::known(&items, info, other, constants::STEPS)?,
                            ))
                        });
                        let mut has_name = false;
                        if let Some((other, known)) = known {
                            has_name = named.iter().any(|constant| constant.value == known.value);
                            let range = other.text_range();
                            compared.insert((file, range.start, range.end), known);
                        }
                        (!has_name && !other.is_some_and(wrapped_side))
                            .then(|| "compared with a plain value".to_owned())
                    }
                    _ => Some(
                        numeric_use(parent, child)
                            .unwrap_or_else(|| "used as a plain value".to_owned()),
                    ),
                };
                if let Some(reason) = reason {
                    let range = node.text_range();
                    unwrapped.push(site_label(analysis, file, range.start, range.end, &reason));
                    inserted.push((file, range.end, format!(".{field}"), Inserted::Field));
                    edits.entry(file).or_default().push(TextEdit {
                        start: range.end,
                        end: range.end,
                        text: format!(".{field}"),
                    });
                }
            }
        }
        // A plain value flowing into the family is wrapped where it enters:
        // each branch of a value that is not already wrapped.
        let mut wrapped_sites = Vec::new();
        let mut points = BTreeSet::new();
        // Those of them that are there for want of another value: the default
        // of `names.get_or(i, 0)`, or the other arm of an `if`.
        let mut standing = BTreeSet::new();
        // The variables that something else than a constant goes into.
        let mut filled = BTreeSet::new();
        for (file, range, target) in &flow.flows {
            let info = analysis.file(*file);
            let node = info
                .and_then(FileInfo::tree)
                .and_then(|tree| node_at(tree, range.start, range.end));
            let mut values = node.into_iter().flat_map(spread::values);
            if matches!(target, Slot::Decl(..))
                && spread::is_variable(analysis, *target)
                && values.any(|value| info.is_some_and(|info| constant(info, value).is_none()))
            {
                filled.insert(*target);
            }
        }
        for (file, range, target) in &flow.flows {
            if !family_slots.contains(target) {
                continue;
            }
            let Some(tree) = analysis.file(*file).and_then(FileInfo::tree) else {
                continue;
            };
            let Some(node) = node_at(tree, range.start, range.end) else {
                continue;
            };
            // A place passed `inout` cannot be wrapped: the callee's writes
            // would go to a temporary. A `borrow` of a wrapped temporary
            // reads the same value.
            let text = analysis.file(*file).map(FileInfo::text).unwrap_or_default();
            let before = text[..range.start as usize].trim_end();
            if node
                .parent()
                .is_some_and(|parent| parent.kind() == SyntaxKind::ArgList)
                && before.ends_with("inout")
                && !family_value(*file, node)
            {
                sake.insert((*file, range.start), *target);
                let source = match plain.leaves(*file, node).as_slice() {
                    [Leaf::Slot(slot)] if kept.contains(slot) => {
                        Some(spread::name(analysis, *slot))
                    }
                    _ => None,
                };
                decisions.push(Decision {
                    file: *file,
                    start: range.start,
                    end: range.end,
                    reason: match source {
                        Some(source) => format!(
                            "`{source}`, which is kept plain, is passed inout to a retyped parameter, which cannot be converted; keep `{}` too",
                            spread::name(analysis, *target)
                        ),
                        None => format!("a plain variable is passed inout to a retyped parameter; make it {type_name} or seed it"),
                    },
                });
                continue;
            }
            let is_constant = |value: SyntaxNode<'_>| {
                let info = analysis.file(*file);
                info.is_some_and(|info| constant(info, value).is_some())
            };
            let for_want = filled.contains(target)
                || called_with(node).is_some_and(|call| lists.read(&walker, *file, call).is_some())
                || !spread::values(node).into_iter().all(is_constant);
            for (start, end, literal) in wrap_points(node, &|value| family_value(*file, value)) {
                if for_want {
                    standing.insert((*file, start, end));
                }
                sake.insert((*file, start), *target);
                points.insert((*file, start, end, literal));
            }
        }
        // Inside a generic function every specialization shares one body,
        // which the tool cannot follow per specialization.
        for (file, start, end, _) in &points {
            let generic = analysis
                .file(*file)
                .and_then(FileInfo::tree)
                .and_then(|tree| tree.token_at_offset(*start))
                .and_then(|token| enclosing_function(token.parent()))
                .is_some_and(|function| {
                    child_nodes(function)
                        .filter(|child| child.kind() == SyntaxKind::Param)
                        .any(|param| {
                            param
                                .tokens()
                                .any(|token| token.kind() == rue_lexer::TokenKind::Comptime)
                        })
                });
            if generic {
                decisions.push(Decision {
                    file: *file,
                    start: *start,
                    end: *end,
                    reason: "a value to wrap inside a generic function, whose body every specialization shares; the tool cannot follow it per specialization".to_owned(),
                });
            }
        }
        // A value with a name in the new type is written as that name, where
        // it is wrapped and where it is compared; the others are counted.
        let mut replaced = BTreeSet::new();
        let mut repeats: BTreeMap<String, constants::Repeat> = BTreeMap::new();
        let held = points.iter().filter_map(|(file, start, end, _)| {
            let info = analysis.file(*file)?;
            let node = node_at(info.tree()?, *start, *end)?;
            let known = constants::known(&items, info, node, constants::STEPS)?;
            Some(((*file, *start, *end), known, true))
        });
        let held = held.collect::<Vec<_>>();
        let against = compared.into_iter().map(|(at, known)| (at, known, false));
        let mut stand_ins = Vec::new();
        // Named values written into slots that only the spread reached: a
        // count there takes the name as well, which the caller may not want.
        let mut far: BTreeMap<Slot, (String, String)> = BTreeMap::new();
        for ((file, start, end), known, wraps) in held.into_iter().chain(against) {
            let found = named
                .iter()
                .position(|constant| constant.value == known.value);
            let stands = wraps && standing.contains(&(file, start, end));
            // What stands for none already is no stand-in for it.
            let stands = stands && !constants::stands_for_none(&wrapped, &known.value);
            if found.is_none() && stands {
                stand_ins.push(StandIn {
                    value: known.value.clone(),
                    label: site_label(analysis, file, start, end, ""),
                });
            }
            let Some(index) = found.or(fallback.filter(|_| stands)) else {
                if stands {
                    continue;
                }
                let repeat = repeats.entry(known.value).or_default();
                *(if wraps {
                    &mut repeat.wrapped
                } else {
                    &mut repeat.compared
                }) += 1;
                let by = known
                    .by
                    .and_then(|id| constants::place(&items, items.declaration(&id)?));
                if let Some(by) = by {
                    *repeat.by.entry(by).or_default() += 1;
                }
                continue;
            };
            let Some(spelled) = spelling(file, &mut decisions, (start, end)) else {
                continue;
            };
            let constant = &mut named[index];
            let slot = sake.get(&(file, start)).copied();
            if let Some(slot) = slot.filter(|slot| wraps && !seed_slots.contains(slot))
                && found.is_some()
                && !constants::stands_for_none(&wrapped, &known.value)
            {
                far.entry(slot).or_insert_with(|| {
                    let label = site_label(analysis, file, start, end, "");
                    (constant.name.clone(), label)
                });
            }
            *(if wraps {
                &mut constant.wrapped
            } else {
                &mut constant.compared
            }) += 1;
            let text = format!(
                "{}{}",
                &spelled[..spelled.len() - type_name.len()],
                constant.name
            );
            replaced.insert((file, start, end));
            inserted.push((file, start, text.clone(), Inserted::Constant(index)));
            edits
                .entry(file)
                .or_default()
                .push(TextEdit { start, end, text });
        }
        for (file, start, end, literal) in points {
            if replaced.contains(&(file, start, end)) {
                continue;
            }
            let Some(spelled) = spelling(file, &mut decisions, (start, end)) else {
                continue;
            };
            wrapped_sites.push(site_label(
                analysis,
                file,
                start,
                end,
                if literal {
                    "a literal"
                } else {
                    "a plain value"
                },
            ));
            let prefix = format!("{spelled} {{ {field}: ");
            inserted.push((file, start, prefix.clone(), Inserted::Type));
            let list = edits.entry(file).or_default();
            list.push(TextEdit {
                start,
                end: start,
                text: prefix,
            });
            list.push(TextEdit {
                start: end,
                end,
                text: " }".to_owned(),
            });
        }
        // Declaring the type in the program's root would make the other
        // files that need it import the root.
        let root_is_home = std::fs::canonicalize(program.root_path()).ok()
            == std::fs::canonicalize(&home_info.physical).ok();
        if root_is_home
            && let Some((file, offset, ..)) = inserted.iter().find(|(file, ..)| *file != home)
        {
            decisions.push(Decision {
                file: *file,
                start: *offset,
                end: *offset,
                reason: format!("this file would need the new type, which would be declared in the program root {}; seed a slot declared in a library module instead, or move the seed's item out of the root first", home_info.path),
            });
        }
        if !decisions.is_empty() {
            decisions.sort_by_key(|decision| (decision.file, decision.start));
            decisions.dedup_by_key(|decision| (decision.file, decision.start, decision.end));
            let count = decisions.len();
            let (sites, _, more) = grouped_decisions(analysis, &decisions, 20);
            let causes = decisions
                .iter()
                .filter_map(|decision| sake.get(&(decision.file, decision.start)).copied())
                .collect();
            let refusal = Refusal::new(
                "needs-decision",
                format!("{count} sites need a change the tool will not guess; nothing was changed"),
            )
            .with(json!({"needsDecision": sites, "count": count, "more": more}));
            return Err(explained(refusal, &causes));
        }

        let undecided = undecided(analysis, &family_slots);
        if !skip {
            let causes = BTreeSet::new();
            refuse_undecided(analysis, &undecided)
                .map_err(|refusal| explained(refusal, &causes))?;
        }

        // --- Imports and the declaration ----------------------------------
        let import_count = added_imports.len();
        for (file, (binding, path)) in std::mem::take(&mut added_imports) {
            let Some(info) = analysis.file(file) else {
                continue;
            };
            let text = info.text();
            let last_import = info.tree().and_then(|tree| {
                child_nodes(tree.root())
                    .filter(|item| {
                        item.kind() == SyntaxKind::Const && item.to_text().contains("@import(")
                    })
                    .last()
                    .map(|item| item.text_range().end)
            });
            let edit = match last_import {
                Some(end) => TextEdit {
                    start: end,
                    end,
                    text: format!(
                        "{}const {binding} = @import(\"{path}\");",
                        line_ending(text, end)
                    ),
                },
                None => TextEdit {
                    start: 0,
                    end: 0,
                    text: format!(
                        "const {binding} = @import(\"{path}\");{nl}{nl}",
                        nl = line_ending(text, 0)
                    ),
                },
            };
            edits.entry(file).or_default().push(edit);
        }
        let home_text = home_info.text();
        let item = home_info
            .tree()
            .and_then(|tree| tree.token_at_offset(seed_start))
            .map(|token| {
                let mut node = token.parent();
                while let Some(parent) = node.parent() {
                    if parent.kind() == SyntaxKind::Root {
                        break;
                    }
                    node = parent;
                }
                node.text_range().start
            })
            .unwrap_or(0);
        // Above the item's line and the comment lines (`//` or `///`) directly
        // above it, so a comment stays with the item it describes.
        let mut at = home_text[..item as usize]
            .rfind('\n')
            .map_or(0, |index| index + 1);
        let item_line = at;
        while at > 0 {
            let previous = home_text[..at - 1].rfind('\n').map_or(0, |index| index + 1);
            if !home_text[previous..at].trim_start().starts_with("//") {
                break;
            }
            at = previous;
        }
        // A comment block that opens the file (a licence header) stays at
        // the top: the type goes after it, before the item.
        if at == 0 && item_line > 0 {
            at = item_line;
        }
        let at = at as u32;
        let nl = line_ending(home_text, at);
        let indent = line_indent(home_text, at);
        // Public when any inserted type, construction or field read is in
        // another file, or the seed's item is public.
        let public = inserted.iter().any(|(file, ..)| *file != home)
            || home_text[item as usize..].starts_with("pub");
        let visible = if public { "pub " } else { "" };
        let mut declaration = format!(
            "{indent}@copy{nl}{indent}{visible}struct {type_name} {{{nl}{indent}    {field}: {wrapped},{nl}{indent}}}{nl}{nl}"
        );
        let used = |constant: &&constants::Wanted| constant.wrapped + constant.compared > 0;
        for constant in named.iter().filter(used) {
            declaration.push_str(&format!(
                "{indent}{visible}const {}: {type_name} = {type_name} {{ {field}: {} }};{nl}{nl}",
                constant.name, constant.value
            ));
        }
        edits.entry(home).or_default().push(TextEdit {
            start: at,
            end: at,
            text: declaration,
        });

        // --- Capture -----------------------------------------------------
        let mut shadowed = Vec::new();
        let mut causes = BTreeSet::new();
        for (file, offset, text, what) in &inserted {
            if matches!(what, Inserted::Field | Inserted::Shorthand(false, _)) {
                continue;
            }
            let Some(info) = analysis.file(*file) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            let head = text.split(['.', ' ']).next().unwrap_or_default();
            if let Some((start, name)) = shadowing_binding(tree, *offset, head) {
                let (line, column) = info.line_col(start);
                causes.extend(sake.get(&(*file, *offset)).copied());
                shadowed.push(
                    json!({"path": info.path, "line": line, "column": column, "binding": name}),
                );
            }
        }
        let skip_binding_check =
            cfg!(debug_assertions) && std::env::var_os("RUE_MCP_TEST_SKIP_BINDING_CHECK").is_some();
        if !shadowed.is_empty() && !skip_binding_check {
            shadowed.sort_by_key(|site| site.to_string());
            shadowed.dedup();
            let refusal = Refusal::new(
                "name-taken",
                format!(
                    "a local, parameter or binding named `{}`, which an inserted reference to {type_name} starts with, is in scope where the tool would write it, and would capture it; rename it first or choose another name",
                    shadowed[0]["binding"].as_str().unwrap_or_default()
                ),
            )
            .with(json!({"count": shadowed.len(), "sites": shadowed.into_iter().take(20).collect::<Vec<_>>()}));
            return Err(explained(refusal, &causes));
        }
        let struct_id = ResolvedDefinitionId {
            module: home_module.clone(),
            kind: "struct",
            owner: None,
            name: Arc::from(type_name.as_str()),
        };
        let probes = inserted
            .iter()
            .map(|(file, offset, text, what)| crate::edits::Probe {
                file: *file,
                edit_start: offset - u32::from(matches!(what, Inserted::List(_))),
                offset: match what {
                    Inserted::List(_) => 1,
                    Inserted::Shorthand(_, at) => *at,
                    _ => 0,
                },
                len: text.len() as u32,
                label: text.clone(),
                expect: Some(crate::edits::Expectation {
                    target: match what {
                        Inserted::Type | Inserted::Shorthand(true, _) => {
                            ResolvedUseTarget::Definition(struct_id.clone())
                        }
                        Inserted::Field | Inserted::Shorthand(false, _) => {
                            ResolvedUseTarget::Field {
                                owner: struct_id.clone(),
                                index: 0,
                            }
                        }
                        Inserted::List(index) => {
                            let list = &new_lists[*index];
                            ResolvedUseTarget::Definition(ResolvedDefinitionId {
                                name: Arc::from(list.name.as_str()),
                                ..list.old.clone()
                            })
                        }
                        Inserted::Constant(index) => {
                            ResolvedUseTarget::Definition(ResolvedDefinitionId {
                                kind: "const",
                                name: Arc::from(named[*index].name.as_str()),
                                ..struct_id.clone()
                            })
                        }
                    },
                    // A written type records a resolution only in an analysed
                    // declaration, and a field read on a temporary
                    // (`mk().a.id.value`) is not recorded either; a read that
                    // is recorded must be the new field.
                    required: *what == Inserted::Type && text.contains('{'),
                }),
            })
            .collect::<Vec<_>>();

        let changes = edits
            .into_iter()
            .filter(|(_, list)| !list.is_empty())
            .map(|(file, list)| {
                let info = analysis.file(file).expect("file of an edit");
                (
                    info.physical.clone(),
                    info.path.clone(),
                    info.text().to_owned(),
                    list,
                )
            })
            .collect::<Vec<_>>();
        let edited = inserted.iter().map(|(file, at, ..)| (*file, *at));
        let unreached = unreached_changed(analysis, &edited.collect::<Vec<_>>());
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, false);
        options.probes = probes;
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options).map_err(
            |refusal| match refusal.reason {
                // What the edited program does not compile for, or means
                // otherwise, may be a slot the type should not have reached.
                "new-diagnostics" | "capture" | "type-change" => {
                    explained(refusal, &BTreeSet::new())
                }
                _ => refusal,
            },
        )?;

        let mut behaviour = vec![format!(
            "{} plain values are wrapped where they enter and {} unwrapped where a plain {wrapped} is needed; both keep the exact value, and == on {type_name} compares its one field, so the program behaves as before",
            wrapped_sites.len(),
            unwrapped.len()
        )];
        if !replaced.is_empty() {
            behaviour.push(format!(
                "{} are written as a constant of the same value",
                counted(replaced.len())
            ));
        }
        let written_anew = fallback.filter(|_| !stand_ins.is_empty());
        if let Some(index) = written_anew {
            let values = stand_ins.iter().map(|one| one.value.as_str());
            let values = values.collect::<BTreeSet<_>>();
            behaviour.push(format!(
                "MAY CHANGE: where there is no {type_name}, {} now give {}, not {} (see fallbacks)",
                counted(stand_ins.len()),
                named[index].name,
                values.into_iter().collect::<Vec<_>>().join(" or ")
            ));
        }
        if import_count > 0 {
            behaviour.push(format!(
                "added an import of {} to {import_count} files that use the new type but did not import its module",
                home_info.path
            ));
        }
        if visible_beyond_reachable(analysis, &family_slots) {
            behaviour.push(not_checked(analysis, &home_info.path));
        }
        let mut result = json!({
            "type": {"name": type_name, "module": home_info.path, "field": field, "wraps": wrapped, "public": public},
            "retyped": family_slots.len(),
            "retypedSlots": retyped_slots(analysis, &family_slots),
            "wrapped": bounded(wrapped_sites),
            "unwrapped": bounded(unwrapped),
            "behaviour": behaviour,
        });
        if written_anew.is_some() {
            result["behaviourMayChange"] = json!(true);
            let labels = stand_ins.iter().map(|one| one.label.clone());
            result["fallbacks"] = bounded(labels.collect());
        }
        outside_the_roots(&mut result, analysis, &undecided, unreached);
        found.report(analysis, &mut result);
        // What to pass to get a better edit. The keys of a result are sorted,
        // so it comes before all else.
        let mut advice = Vec::new();
        if keep.is_empty()
            && let Some((slot, (name, label))) = far.iter().next()
        {
            let slots = far.keys().map(|slot| spread::name(analysis, *slot));
            let slots = slots.take(8).collect::<Vec<_>>();
            advice.push(format!(
                "{name} is written into {} that only the spread reached, not a seed, such as {} at {label}: if one holds a count or another number rather than a {type_name}, pass keep with it ({})",
                counted_as(far.len(), "slot"),
                spread::name(analysis, *slot),
                json!(slots),
            ));
        }
        let mixed = mixed();
        let causes = BTreeSet::new();
        if let Some(report) = spread.report(
            analysis, &edges, seed_slots, &causes, keep, &type_name, &mixed,
        ) {
            // Once something is kept, how far it goes is the caller's choice.
            advice.extend(report.question.filter(|_| keep.is_empty()));
            result["spread"] = report.detail;
        }
        let advises_keep = !advice.is_empty();
        advice.extend(found.numbers(analysis, &type_name, &counted_at));
        let leftover = spread::Leftover {
            walker: &plain,
            files: &files,
            edges: &around().1,
            family: &family_slots,
            replaced: &replaced,
            idle: &|_| false,
        };
        let known = |info: &FileInfo, node: SyntaxNode<'_>| constant(info, node).is_some();
        let rows = &likely().rows;
        if !rows.is_empty() {
            let joined = leftover.leading(&retypable, &known);
            advice.push(format!(
                "{} may hold a {type_name} too (likelyAlso says why): add each that does to seeds",
                counted_as(rows.len(), "parameter")
            ));
            result["likelyAlso"] = json!(likely().listed(&joined));
        }
        advice.extend(constants::advice(
            &items,
            &home_info.logical,
            &type_name,
            &wrapped,
            &repeats,
        ));
        if fallback.is_none() && !stand_ins.is_empty() {
            advice.extend(constants::fallback_advice(
                &type_name, &wrapped, &named, &stand_ins,
            ));
        }
        if !advice.is_empty() {
            result["advice"] = json!(advice);
        }
        if !named.is_empty() {
            let rows = named.iter().map(|constant| {
                let mut row = json!({
                    "name": constant.name,
                    "value": constant.value,
                    "wrapped": constant.wrapped,
                    "compared": constant.compared,
                });
                if !used(&constant) {
                    row["note"] = json!(
                        "not declared: no retyped slot gets this value or is compared with it"
                    );
                }
                row
            });
            result["constants"] = rows.collect();
        }
        // While the type goes further than it should, what feeds it there is
        // no slot to retype too.
        if !advises_keep {
            let (_, plain_edges) = around();
            let rows = leftover.rows(&retypable, &known, rows);
            if !rows.is_empty() {
                result["alsoConsider"] = json!(rows);
            }
            let lists = mixed_lists.iter().map(|(slot, foreign)| {
                format!(
                    "{}: its elements stay {wrapped}; {foreign}",
                    spread::full_name(analysis, *slot)
                )
            });
            let untold = around().1.iter().filter(|edge| {
                family_slots.contains(&edge.from) && unknown().contains_key(&edge.to)
            });
            let untold = untold.map(|edge| edge.to).collect::<BTreeSet<_>>();
            let untold = untold.into_iter().map(|slot| {
                let (file, start) = unknown()[&slot];
                let info = analysis.file(file);
                let place = info.map_or_else(String::new, |info| {
                    format!("{}:{}", info.path, info.line_col(start).0)
                });
                format!(
                    "{}: its elements stay {wrapped}; what becomes of it at {place} is not followed",
                    spread::full_name(analysis, slot)
                )
            });
            let lists = lists.chain(untold).collect::<Vec<_>>();
            if !lists.is_empty() {
                result["lists"] = json!(lists);
            }
            if !keep.is_empty() {
                result["kept"] = boundary(analysis, plain_edges, &family_slots, keep);
            }
        }
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
