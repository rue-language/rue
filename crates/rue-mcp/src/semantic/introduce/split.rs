//! `split-field`: give one of two kinds of value that share a field a field of
//! its own (ADR-0099 named refactorings).
//!
//! A token's `value` may be a number or the id of a name, by its kind. The
//! caller names something that holds only one of them, and the values are
//! followed from there as introduce-newtype follows them, with the field
//! itself, and whatever only leads into it, taken out: that is where the kinds
//! meet. A write or a read of the field moves when what it stores, or what it
//! goes into, is of that kind. A parameter that brings both kinds to the field
//! is split as the field is.
//!
//! The old field stays, so a use that is missed compiles and reads the wrong
//! one. Every use the compiler resolved must therefore be one the tool has
//! decided about, and what it cannot tell is refused, not left.

use super::super::fields::{
    Default as Filler, Home, Localised, SHOWN_SITES, Structure, Written, code, copies_freely,
    counted, is_analysed, label, layout_note, layout_uses, list_of, listed, only_a_value,
};
use super::super::list_text::{Element, List};
use super::super::signature::{arguments_of, parenthesised};
use super::kinds::{
    Choice, Fate, Flows, Given, Inflow, Kinds, MOVES, NONE, Outcome, Split, carried, holder, short,
};
use super::seeds::Seeds;
use super::*;
use crate::edits::{Expectation, Introduced, Probe};
use rue_lexer::TokenKind;

/// What becomes of a value that is put into the field, or into a parameter
/// that is split, and how the part for the new field is written.
enum Write {
    Moves,
    Stays,
    Both(String),
    Refused(String),
}

/// Whether reading `node` again gives the same and does nothing else.
fn is_place(node: SyntaxNode<'_>) -> bool {
    descendants(node)
        .iter()
        .all(|node| matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess))
}

/// The text of a field access with another field's name at its end.
fn other_field(node: SyntaxNode<'_>, field: &str) -> Option<String> {
    let mut node = node;
    while node.kind() == SyntaxKind::Paren {
        node = child_nodes(node).next()?;
    }
    let name = direct_tokens(node).filter(is_ident).last()?;
    let start = node.text_range().start;
    let before = &code(node)[..(name.text_range().start - start) as usize];
    Some(format!("{before}{field}"))
}

/// The name of the parameter that takes the other kind beside `slot`: the new
/// field's where the function does not use it yet.
fn parameter_name(
    function: SyntaxNode<'_>,
    parameter: &str,
    field: &str,
) -> Result<String, String> {
    let tokens = function.tokens().collect::<Vec<_>>();
    let used = |name: &str| {
        (0..tokens.len()).any(|index| {
            let member = index
                .checked_sub(1)
                .is_some_and(|before| tokens[before].kind() == TokenKind::Dot);
            let label = tokens[index].parent().kind() == SyntaxKind::FieldInit
                && tokens
                    .get(index + 1)
                    .is_some_and(|next| next.kind() == TokenKind::Colon);
            tokens[index].text() == name && !member && !label
        })
    };
    [field.to_owned(), format!("{field}_{parameter}")]
        .into_iter()
        .find(|name| !used(name))
        .ok_or_else(|| {
            format!(
                "`{parameter}` holds both kinds and is to be split, and the function already has a `{field}`; rename that first"
            )
        })
}

/// A use and why it goes where it does, by where it is.
type Row = (String, u32, String);

fn row(info: &FileInfo, node: SyntaxNode<'_>, what: &str) -> Row {
    let text = format!("{} `{}` {what}", label(info, node), short(code(node)));
    (info.path.clone(), node.text_range().start, text)
}

/// Why a read that only its use decides is asked about.
fn weak_conflict(what: &str, against: &str) -> String {
    format!(
        "only what is done with it says which field it takes ({}), but {against}; say which field it is with sites",
        what.trim_matches(['(', ')'])
    )
}

fn rows(mut rows: Vec<Row>) -> Value {
    rows.sort();
    listed(rows.into_iter().map(|(.., text)| text).collect())
}

fn argument<'m>(arguments: &'m Map<String, Value>, key: &str) -> Result<&'m str, Refusal> {
    let name = string_arg(arguments, key)?;
    if valid_identifier(name) && !matches!(name, "self" | "Self") {
        return Ok(name);
    }
    Err(Refusal::new(
        "bad-arguments",
        format!("{key}: `{name}` is not a field name"),
    ))
}

pub(crate) fn split_field_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let type_name = string_arg(arguments, "type")?;
    let old = argument(arguments, "field")?;
    let new = argument(arguments, "into")?;
    let seeds = arguments.get("seeds").and_then(Value::as_array);
    let seeds = seeds
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if seeds.is_empty() {
        return Err(Refusal::new(
            "bad-arguments",
            format!(
                "seeds must name what holds only the kind of value that `{new}` is for: T.field, f (its result) or f(param)"
            ),
        ));
    }
    let default = string_arg(arguments, "default")?;
    let rest = match arguments.get("rest") {
        None => default,
        Some(_) => string_arg(arguments, "rest")?,
    };
    let fillers = [
        Written::parse("default", default)?,
        Written::parse("rest", rest)?,
    ];
    let mut choices = Vec::new();
    for (index, site) in arguments
        .get("sites")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        let text = |key: &str| site.get(key).and_then(Value::as_str).unwrap_or_default();
        let moves = match text("value") {
            name if name == new => true,
            name if name == old => false,
            other => {
                return Err(Refusal::new(
                    "bad-arguments",
                    format!(
                        "sites[{index}].value is the field that the uses there take, \"{old}\" or \"{new}\", not `{other}`"
                    ),
                ));
            }
        };
        choices.push(Choice {
            selector: SiteSelector::parse(text("in"))?,
            lines: lines_of(index, site)?,
            column: column_of(index, site)?,
            moves,
            used: Default::default(),
        });
    }

    with_program(root, |program, analysis, timing| {
        let structure = Structure::find(analysis, type_name)?;
        let name = structure.id.name.to_string();
        let unknown_field = || {
            Refusal::new("unknown-field", format!("`{name}` has no field `{old}`"))
                .with(json!({"fields": structure.fields}))
        };
        let index = structure
            .fields
            .iter()
            .position(|field| *field == old)
            .ok_or_else(unknown_field)?;
        if structure.fields.contains(&new) {
            return Err(Refusal::new(
                "name-taken",
                format!("`{name}` already has a field `{new}`"),
            ));
        }
        let declared = child_nodes(structure.node)
            .filter(|child| child.kind() == SyntaxKind::Field)
            .nth(index)
            .ok_or_else(unknown_field)?;
        let written_type = child_nodes(declared)
            .find(|child| child.kind() == SyntaxKind::Type)
            .ok_or_else(unknown_field)?;
        let field_type = code(written_type).to_owned();
        if !copies_freely(&structure.items, &structure.info.logical, written_type, 8) {
            return Err(Refusal::new(
                "not-copy",
                format!(
                    "`{name}.{old}` is a `{field_type}`, which is moved, not copied: each value of it is in one place already, so move its uses with add-field and edit"
                ),
            ));
        }
        // The constants to declare, by the value that each names.
        let mut named = super::constants::wanted(arguments, &field_type)?;
        let items = &structure.items;
        let module = &structure.info.logical;
        let value_of = |written: &Written| {
            constants::worked_out(items, structure.info, written.node()?, &field_type)
        };
        for (what, filler) in ["default", "rest"].iter().zip(&fillers) {
            let plain = filler.node().is_some_and(|node| {
                only_a_value(items, module, node, false) || value_of(filler).is_some()
            });
            let declared = named.iter().any(|constant| constant.name == filler.text);
            if !plain && !declared {
                return Err(Refusal::new(
                    "bad-arguments",
                    format!(
                        "{what} is written at every place that has no value for a field, so it must be a constant: a literal, arithmetic that fits a {field_type}, a constant's name or a call of a function that only returns one, not `{}`. constants: {{\"0\": \"NONE\"}} declares a name for a value",
                        filler.text
                    ),
                ));
            }
        }
        for constant in &named {
            if items.get(module, &constant.name).is_some() {
                return Err(Refusal::new(
                    "name-taken",
                    format!(
                        "constants: {} already declares `{}`; pass that name as default or rest",
                        structure.info.path, constant.name
                    ),
                ));
            }
        }
        // The name to declare for a filler, by its value or by itself.
        let name_of = |written: &Written| {
            let value = value_of(written);
            named.iter().position(|constant| {
                constant.name == written.text || Some(&constant.value) == value.as_ref()
            })
        };
        let names = [name_of(&fillers[0]), name_of(&fillers[1])];
        for (index, choice) in choices.iter().enumerate() {
            if !choice.selector.names_something(analysis) {
                return Err(Refusal::new(
                    "no-such-site",
                    format!(
                        "sites[{index}]: nothing is called `{}`",
                        choice.selector.written()
                    ),
                ));
            }
        }
        // What the compiler did not resolve cannot be followed.
        let (places, _) = structure.choose("refuse").map_err(|mut refusal| {
            refusal.message = format!(
                "code the compiler could not check, such as a generic function nothing calls or one with errors, builds or takes apart a `{name}`; call, fix or delete it first. Nothing was changed"
            );
            refusal
        })?;

        // --- The kinds ---------------------------------------------------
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
        let lists = super::containers::Containers::find(&structure.items, &files);
        let walker = Walker {
            analysis,
            sites: exact_sites(analysis),
            decls,
            constants: &[],
            blocked: None,
            wide_fields: wide_field_sites(analysis),
            lists: Some(&lists),
        };
        let target = ResolvedUseTarget::Field {
            owner: structure.id.clone(),
            index: index as u32,
        };
        let field = walker.slot_of_target(&target).ok_or_else(unknown_field)?;
        let found = Seeds::find(
            &walker,
            &lists,
            &files,
            arguments,
            &seeds,
            Some(&field_type),
            |slot| slot != field,
        )?;
        if let Some((seed, _)) = found.single.iter().find(|(_, slot)| *slot == field) {
            return Err(Refusal::new(
                "bad-seed",
                format!(
                    "`{seed}` is the field to split, which holds both kinds; name something that holds only what `{new}` is for"
                ),
            ));
        }
        let seed_slots = &found.slots;
        let keep = &found.keep;
        let kept = keep
            .iter()
            .flat_map(|(_, slots)| slots.iter().copied())
            .collect::<BTreeSet<_>>();
        let mut flow = Flow::new();
        build_flow(&walker, &files, &mut flow, false);
        let direct = spread::edges(&walker, &files, &flow, false);
        let only_field = BTreeSet::from([field]);
        let nothing = BTreeSet::new();
        let constant = |info: &FileInfo, node: SyntaxNode<'_>| {
            constants::known(items, info, node, constants::STEPS).is_some()
        };
        let editable = |slot: Slot| {
            let (Slot::Decl(file, _) | Slot::Ret(file, _) | Slot::Elem(file, _)) = slot;
            analysis.file(file).is_some_and(|info| info.editable)
        };
        let mut through = spread::Leftover {
            walker: &walker,
            files: &files,
            edges: &direct,
            family: &only_field,
            replaced: &nothing,
            idle: &|_| false,
        }
        .leading(
            &|slot| editable(slot) && !seed_slots.contains(&slot) && !kept.contains(&slot),
            &constant,
        );
        through.remove(&field);
        let flows = Flows::find(&walker, items, &files, &flow);
        let filler = |at: usize| match names[at] {
            Some(name) => Some(named[name].value.clone()),
            None => value_of(&fillers[at]),
        };
        let filler_values = [filler(0), filler(1)];
        // A function that stands for a constant (`NONE()`) is called where
        // either kind is missing, so it joins nothing.
        let neutral = |slot| spread::returns_constant(analysis, slot, &constant);
        let given = Given {
            field,
            seeds: seed_slots,
            kept: &kept,
            neutral: &neutral,
            ty: &field_type,
            fillers: filler_values.clone(),
            through,
            choices,
        };
        let split = Split::solved(&flows, given);
        let reach = spread::reach(
            &flows.edges,
            seed_slots,
            &|edge| split.kin.contains(&edge.from) && split.kin.contains(&edge.to),
            None,
        );

        // --- The parameters that bring both kinds --------------------------
        let mut decisions = Vec::new();
        let mut decide = |info: &FileInfo, node: SyntaxNode<'_>, reason: String| {
            let range = node.text_range();
            decisions.push(Decision {
                file: info.file,
                start: range.start,
                end: range.end,
                reason,
            });
        };
        // The name of each one's second parameter.
        let mut parameters: BTreeMap<Slot, String> = BTreeMap::new();
        for slot in &split.through {
            if !split.of_slot(*slot).is_mixed() {
                continue;
            }
            let inflows = flows.inflows.get(slot).map_or(&[][..], Vec::as_slice);
            let Some((info, node)) = holder(analysis, *slot) else {
                continue;
            };
            let own = spread::name(analysis, *slot);
            let of = |wanted: fn(Kinds) -> bool| {
                let found = inflows
                    .iter()
                    .find(|inflow| wanted(split.of_inflow(inflow)));
                found.map_or_else(String::new, |inflow| {
                    let line = inflow.info.line_col(inflow.node.text_range().start).0;
                    let shown = short(code(inflow.node));
                    format!("`{shown}` ({}:{line})", inflow.info.path)
                })
            };
            if node.kind() != SyntaxKind::Param {
                let what = match node.kind() {
                    SyntaxKind::Field => "split that field first, or name it in keep",
                    SyntaxKind::Function | SyntaxKind::Method => "make it a function for each kind",
                    _ => "use a variable for each kind",
                };
                decide(
                    info,
                    node,
                    format!(
                        "`{own}` holds both kinds before they go into `{name}.{old}`: {} and {}; {what}",
                        of(|kinds| kinds.moves),
                        of(|kinds| kinds.stays),
                    ),
                );
                continue;
            }
            let plain = node.tokens().next().is_some_and(|first| is_ident(&first));
            let parameter = node.tokens().find(is_ident).map(|token| token.text());
            let function = enclosing_function(node);
            let (Some(parameter), Some(function), true) = (parameter, function, plain) else {
                decide(
                    info,
                    node,
                    "this parameter holds both kinds, and one that is lent or known at compile time cannot be split".to_owned(),
                );
                continue;
            };
            match parameter_name(function, parameter, new) {
                Ok(name) => {
                    parameters.insert(*slot, name);
                }
                Err(reason) => decide(info, node, reason),
            }
        }
        // How a read of both is written for the new field.
        let renamed = |value: SyntaxNode<'_>, slot: Slot| {
            if slot == field {
                return other_field(value, new)
                    .filter(|_| is_place(value))
                    .ok_or_else(|| {
                        "a copy of both kinds, which would be evaluated once for each; put what it reads from in a variable first".to_owned()
                    });
            }
            parameters
                .get(&slot)
                .cloned()
                .ok_or_else(|| format!("`{}` holds both kinds", spread::name(analysis, slot)))
        };

        let write = of_inflows(|inflow| match split.outcome(inflow) {
            Outcome::Moves => Write::Moves,
            Outcome::Stays => Write::Stays,
            Outcome::Refused(reason) => Write::Refused(reason),
            Outcome::Both(value, slot) => match renamed(value, slot) {
                Ok(text) => Write::Both(text),
                Err(reason) => Write::Refused(reason),
            },
        });

        // --- Writing the fillers --------------------------------------------
        let default_value = filler_values[0].clone();
        let texts = [0, 1].map(|at| match names[at] {
            Some(name) => named[name].name.clone(),
            None => fillers[at].text.clone(),
        });
        let [default, rest] = fillers;
        let home = Home {
            items,
            info: structure.info,
            open: false,
        };
        let mut fillers = [Filler::new(default), Filler::new(rest)];
        // The filler for the new field (0) or for the old one as it is written
        // at `offset` of `info`.
        let mut filler_at = |at: usize, info: &FileInfo, offset: u32| {
            let Some(index) = names[at] else {
                return fillers[at].at(home, info, offset);
            };
            let name = &named[index].name;
            let binding = match info.file == structure.info.file {
                true => None,
                false => {
                    let binding = import_binding(analysis, info.file, &structure.info.physical);
                    Some(binding.ok_or_else(|| {
                        format!(
                            "`{name}` will be declared in {}, which this file does not import",
                            structure.info.path
                        )
                    })?)
                }
            };
            let head = binding.as_ref().unwrap_or(name);
            let hidden = info
                .tree()
                .and_then(|tree| shadowing_binding(tree, offset, head));
            let taken = binding.is_none() && items.get(&info.logical, name).is_some();
            if hidden.is_some() || taken {
                return Err(format!("`{head}` means something else here"));
            }
            let text = match &binding {
                Some(binding) => format!("{binding}.{name}"),
                None => name.clone(),
            };
            named[index].wrapped += 1;
            Ok(Localised::verbatim(&text))
        };
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let probes = std::cell::RefCell::new(Vec::new());
        let edit = |start: u32, end: u32, text: &str| TextEdit {
            start,
            end,
            text: text.to_owned(),
        };
        // Read or write the new field where the old one was. The `.` is part of
        // the edit: the name is not renamed, it means something else now.
        let reads = std::cell::RefCell::new(Vec::new());
        let member = |info: &FileInfo, name: std::ops::Range<u32>| {
            let before = info.text()[..name.start as usize].trim_end_matches(|c| c != '.');
            let dot = before.len().saturating_sub(1) as u32;
            let gap = &info.text()[dot as usize..name.start as usize];
            reads.borrow_mut().push(Probe {
                file: info.file,
                edit_start: dot,
                offset: gap.len() as u32,
                len: new.len() as u32,
                label: new.to_owned(),
                expect: Some(Expectation {
                    target: ResolvedUseTarget::Field {
                        owner: structure.id.clone(),
                        index: index as u32 + 1,
                    },
                    required: false,
                }),
            });
            edit(dot, name.end, &format!("{gap}{new}"))
        };
        // Put `value`, after `label`, at `at` of a list.
        let insert =
            |info: &FileInfo, list: &List<'_>, at: usize, label: &str, value: &Localised| {
                let text = format!("{label}{}", value.text);
                let inserted = list.insert(at, &text);
                for edit in &inserted {
                    let Some(found) = edit.text.find(&text) else {
                        continue;
                    };
                    let at = (found + label.len()) as u32;
                    probes
                        .borrow_mut()
                        .extend(names_of(info, edit.start, at, value));
                }
                inserted
            };

        // --- Declarations ----------------------------------------------------
        let no_list = || Refusal::new("no-tree", "a list of the program has no brackets");
        let fields = list_of(structure.info.text(), structure.node, SyntaxKind::Field)
            .ok_or_else(no_list)?;
        edits
            .entry(structure.info.file)
            .or_default()
            .extend(fields.insert(index + 1, &format!("{new}: {field_type}")));
        let mut introduced = vec![Introduced {
            name: new.to_owned(),
            scope: files
                .iter()
                .map(|info| (info.file, 0, info.text().len() as u32))
                .collect(),
            member: true,
        }];
        for (slot, parameter) in &parameters {
            let (info, node) = holder(analysis, *slot).ok_or_else(no_list)?;
            let function = enclosing_function(node).ok_or_else(no_list)?;
            let list = listed_elements(info, parenthesised(function)).ok_or_else(no_list)?;
            let at = position(&list, node).ok_or_else(no_list)?;
            let ty = child_nodes(node)
                .find(|child| child.kind() == SyntaxKind::Type)
                .map_or(field_type.as_str(), code);
            edits
                .entry(info.file)
                .or_default()
                .extend(list.insert(at + 1, &format!("{parameter}: {ty}")));
            let range = function.text_range();
            introduced.push(Introduced {
                name: parameter.clone(),
                scope: vec![(info.file, range.start, range.end)],
                member: false,
            });
        }

        // --- Writes ------------------------------------------------------------
        let mut moved = Vec::new();
        let mut stayed = Vec::new();
        // Constants that stay, by what is said of them in each function.
        let mut plain: BTreeMap<(String, String), Vec<Row>> = BTreeMap::new();
        let mut stays = |inflow: &Inflow<'_>, node: SyntaxNode<'_>, what: &str| {
            let of = enclosing_items(node).pop().unwrap_or_default();
            let of = format!("{}:{of}", inflow.info.path);
            // One that is no constant is alone under its place.
            let alone = match split.of_inflow(inflow) == NONE {
                true => String::new(),
                false => node.text_range().start.to_string(),
            };
            let group = plain.entry((of, format!("{what}{alone}"))).or_default();
            group.push(row(inflow.info, node, what));
        };
        let mut both = Vec::new();
        // The places that now give one of the fields something else than the
        // value that was there.
        let mut unlike = [0usize; 2];
        let mut assigned = 0usize;
        // Reads of the field that a write of both already renames or repeats.
        let mut copied: BTreeSet<(u32, u32)> = BTreeSet::new();
        // Names of the field that are decided about, by where they start.
        let mut seen: BTreeSet<(u32, u32)> = BTreeSet::new();
        seen.insert(match field {
            Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start) => {
                (file, start)
            }
        });
        let source = |inflow: &Inflow<'_>| {
            let of = |slot: Slot| format!("from {}", spread::name(analysis, slot));
            match inflow.shorthand {
                Some(slot) => of(slot),
                None => carried(inflow.node)
                    .into_iter()
                    .filter(|value| split.of_one(inflow.info, *value) == MOVES)
                    .find_map(|value| flows.read(inflow.info, value))
                    .map_or_else(|| "as sites says".to_owned(), of),
            }
        };
        // What a filler that replaces `inflow` changes.
        let differs = |inflow: &Inflow<'_>| {
            let value = constants::known(items, inflow.info, inflow.node, constants::STEPS);
            value.is_none_or(|known| Some(known.value) != default_value)
        };
        for place in &places {
            let kind = SyntaxKind::FieldInit;
            if place.node.kind() == SyntaxKind::StructPattern {
                decide(
                    place.info,
                    place.node,
                    format!("this pattern takes the fields out; read `{old}` from the value"),
                );
                continue;
            }
            let list = list_of(place.info.text(), place.node, kind).ok_or_else(no_list)?;
            let element = child_nodes(place.node)
                .filter(|child| child.kind() == kind)
                .enumerate()
                .find(|(_, child)| {
                    first_ident(*child).is_some_and(|(start, end)| {
                        &place.info.text()[start as usize..end as usize] == old
                    })
                });
            let Some((at, node)) = element else {
                decide(
                    place.info,
                    place.node,
                    format!("this does not say what `{old}` is"),
                );
                continue;
            };
            let (start, end) = first_ident(node).ok_or_else(no_list)?;
            seen.insert((place.info.file, start));
            let shorthand = spread::shorthand(&walker, place.info.file, node);
            let inflow = Inflow {
                info: place.info,
                node: child_nodes(node).last().unwrap_or(node),
                shorthand: shorthand.and_then(|(variable, _)| variable),
            };
            let write = write(&inflow);
            let file = edits.entry(place.info.file).or_default();
            match write {
                Write::Moves => match filler_at(1, place.info, place.start()) {
                    Ok(filler) => {
                        let filled = format!("{old}: ");
                        // One edit, since the one token is two names.
                        if shorthand.is_some() {
                            let text = format!("{old}: {}, {new}: {old}", filler.text);
                            file.push(edit(start, end, &text));
                        } else {
                            let label = place.info.text()[end as usize..].find(':');
                            let colon = end + label.unwrap_or_default() as u32 + 1;
                            let gap = &place.info.text()[end as usize..colon as usize];
                            file.extend(insert(place.info, &list, at, &filled, &filler));
                            file.push(edit(start, colon, &format!("{new}{gap}")));
                        }
                        unlike[0] += 1;
                        moved.push(row(place.info, node, &source(&inflow)));
                    }
                    Err(reason) => decide(place.info, node, reason),
                },
                Write::Stays => match filler_at(0, place.info, place.start()) {
                    Ok(filler) => {
                        file.extend(insert(
                            place.info,
                            &list,
                            at + 1,
                            &format!("{new}: "),
                            &filler,
                        ));
                        unlike[1] += usize::from(differs(&inflow));
                        let what = format!("and {new} is {}", filler.text);
                        stays(&inflow, node, &what);
                    }
                    Err(reason) => decide(place.info, node, reason),
                },
                Write::Both(text) => {
                    let value = Localised::verbatim(&text);
                    file.extend(insert(
                        place.info,
                        &list,
                        at + 1,
                        &format!("{new}: "),
                        &value,
                    ));
                    copied.insert(place_of(place.info, inflow.node));
                    both.push(row(place.info, node, &format!("and {new} is {text}")));
                }
                Write::Refused(reason) => decide(place.info, node, reason),
            }
        }
        for info in &files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                match node.kind() {
                    SyntaxKind::Assign if operator(node).as_deref() == Some("=") => {
                        let mut children = child_nodes(node);
                        let (Some(place), Some(value)) = (children.next(), children.next()) else {
                            continue;
                        };
                        let slot = flows.read(info, place);
                        if slot.is_some_and(|slot| parameters.contains_key(&slot)) {
                            decide(info, node, "a parameter that holds both kinds is assigned here; assign to a variable of its own".to_owned());
                        }
                        if slot != Some(field) {
                            continue;
                        }
                        let Some(written) = direct_tokens(place).filter(is_ident).last() else {
                            continue;
                        };
                        let range = written.text_range();
                        seen.insert((info.file, range.start));
                        let inflow = Inflow {
                            info,
                            node: value,
                            shorthand: None,
                        };
                        let file = edits.entry(info.file).or_default();
                        match write(&inflow) {
                            Write::Moves => {
                                assigned += 1;
                                file.push(member(info, range));
                                moved.push(row(info, node, &source(&inflow)));
                            }
                            Write::Stays => {
                                assigned += 1;
                                stayed.push(row(info, node, "(an assignment)"));
                            }
                            Write::Both(text) => match other_field(place, new) {
                                Some(other) if is_place(place) => {
                                    let end = value.text_range().end;
                                    file.push(edit(end, end, &format!("; {other} = {text}")));
                                    copied.insert(place_of(info, value));
                                    both.push(row(info, node, "both are copied"));
                                }
                                _ => decide(info, node, "both kinds are assigned to a place that would be evaluated once for each".to_owned()),
                            },
                            Write::Refused(reason) => decide(info, node, reason),
                        }
                    }
                    SyntaxKind::Call | SyntaxKind::MethodCall if !parameters.is_empty() => {
                        let filled = walker
                            .callee(info.file, node)
                            .and_then(|target| callee_params(analysis, target))
                            .unwrap_or_default();
                        if !filled.iter().any(|slot| parameters.contains_key(slot)) {
                            continue;
                        }
                        let values = child_nodes(node)
                            .find(|child| child.kind() == SyntaxKind::ArgList)
                            .map(|list| child_nodes(list).collect::<Vec<_>>())
                            .unwrap_or_default();
                        let list = listed_elements(info, arguments_of(node)).ok_or_else(no_list)?;
                        if values.len() != filled.len() {
                            decide(info, node, "a call that the tool cannot match with the parameters, one of which is to be split".to_owned());
                            continue;
                        }
                        for (slot, value) in filled.iter().zip(values) {
                            if !parameters.contains_key(slot) {
                                continue;
                            }
                            let at = position(&list, value).ok_or_else(no_list)?;
                            let inflow = Inflow {
                                info,
                                node: value,
                                shorthand: None,
                            };
                            let file = edits.entry(info.file).or_default();
                            let start = node.text_range().start;
                            let into = spread::name(analysis, *slot);
                            match write(&inflow) {
                                Write::Moves => match filler_at(1, info, start) {
                                    Ok(filler) => {
                                        file.extend(insert(info, &list, at, "", &filler));
                                        unlike[0] += 1;
                                        moved.push(row(
                                            info,
                                            value,
                                            &format!("{}, to {into}", source(&inflow)),
                                        ));
                                    }
                                    Err(reason) => decide(info, node, reason),
                                },
                                Write::Stays => match filler_at(0, info, start) {
                                    Ok(filler) => {
                                        file.extend(insert(info, &list, at + 1, "", &filler));
                                        unlike[1] += usize::from(differs(&inflow));
                                        let what =
                                            format!("to {into}, and {new} is {}", filler.text);
                                        stays(&inflow, value, &what);
                                    }
                                    Err(reason) => decide(info, node, reason),
                                },
                                Write::Both(text) => {
                                    let value_text = Localised::verbatim(&text);
                                    file.extend(insert(info, &list, at + 1, "", &value_text));
                                    copied.insert(place_of(info, value));
                                    both.push(row(
                                        info,
                                        value,
                                        &format!("to {into}, and {new} is {text}"),
                                    ));
                                }
                                Write::Refused(reason) => decide(info, value, reason),
                            }
                        }
                    }
                    _ => {}
                }
            }
        }

        // The constants beside values that moved, such as the other arm of an
        // `if`, which nothing but the new field gets.
        let mut filled_in = Vec::new();
        for (info, node) in split.fillers.values() {
            let range = node.text_range();
            match filler_at(0, info, range.start) {
                Ok(filler) => {
                    unlike[1] += 1;
                    filled_in.push(row(info, *node, &format!("is {}", filler.text)));
                    let names = names_of(info, range.start, 0, &filler);
                    probes.borrow_mut().extend(names);
                    let edits = edits.entry(info.file).or_default();
                    edits.push(edit(range.start, range.end, &filler.text));
                }
                Err(reason) => decide(info, *node, reason),
            }
        }

        let uses_of = named.iter().map(|constant| constant.wrapped);
        let declared = named
            .iter()
            .zip(uses_of.collect::<Vec<_>>())
            .filter(|(_, uses)| *uses > 0)
            .map(|(constant, _)| constant)
            .collect::<Vec<_>>();
        if !declared.is_empty() {
            let text = structure.info.text();
            let range = structure.node.text_range();
            let at = doc_start(text, range.start);
            let end = line_ending(text, at);
            let indent = line_indent(text, at);
            // As public as the struct: whoever builds one needs the name.
            let visible = match items.declaration(&structure.id) {
                Some(declaration) if declaration.is_public => "pub ",
                _ => "",
            };
            let lines = declared.iter().map(|constant| {
                format!(
                    "{visible}const {}: {field_type} = {};{end}{end}{indent}",
                    constant.name, constant.value
                )
            });
            edits.entry(structure.info.file).or_default().push(edit(
                at,
                at,
                &lines.collect::<String>(),
            ));
        }

        // --- Reads ---------------------------------------------------------------
        let alike = plain.values().map(|group| group.len() - 1).sum::<usize>();
        stayed.extend(plain.into_iter().map(|((_, what), mut group)| {
            group.sort();
            let count = group.len();
            let (path, start, text) = group.swap_remove(0);
            if count == 1 {
                return (path, start, text);
            }
            let first = text.split('`').next().unwrap_or_default().to_owned();
            (
                path,
                start,
                format!("{first}and on: {count} constants {what}"),
            )
        }));
        let mut why = BTreeSet::new();
        // The reads that take one field, and whether that is the new one.
        let mut reads_of = Vec::new();
        for info in &files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                // A parameter's only uses are those that were split with it.
                if node.kind() == SyntaxKind::Path
                    && let Some(slot) = flows.read(info, node)
                    && parameters.contains_key(&slot)
                    && !copied.contains(&place_of(info, node))
                {
                    decide(
                        info,
                        node,
                        format!(
                            "`{}` holds both kinds, and is used here for something else than to fill `{name}.{old}`",
                            spread::name(analysis, slot)
                        ),
                    );
                }
                if node.kind() != SyntaxKind::FieldAccess {
                    continue;
                }
                let Some(written) = direct_tokens(node).filter(is_ident).last() else {
                    continue;
                };
                let range = written.text_range();
                if written.text() != old || seen.contains(&(info.file, range.start)) {
                    continue;
                }
                let chosen = split.chosen(info, node);
                match flows.read(info, node) {
                    Some(slot) if slot == field => {}
                    Some(_) => continue,
                    None => {
                        // Another type's field, or nothing that was resolved.
                        let known = walker.sites.get(&(info.file, range.start));
                        if known.is_some_and(|sites| sites.iter().all(|site| site.target != target))
                        {
                            continue;
                        }
                        if chosen.is_none() && !is_analysed(analysis, info, node) {
                            continue;
                        }
                        if chosen.is_none() {
                            decide(
                                info,
                                node,
                                format!(
                                    "the compiler does not say whether this is `{name}.{old}`; say which field it is with sites, or put what it reads from in a variable"
                                ),
                            );
                            continue;
                        }
                    }
                }
                seen.extend([(info.file, range.start), place_of(info, node)]);
                if copied.contains(&place_of(info, node)) {
                    continue;
                }
                let verdict = split.verdict(info, node);
                // What the tag was asked for with is no proof: it is weak.
                let asked = verdict.is_none();
                let tagged = verdict.or_else(|| {
                    let (moves, what) = split.asked(info, node)?;
                    let used = used(&split, info, node).ok();
                    // What is done with it has the last word.
                    (used.is_none_or(|used| used.is_some() == moves)).then_some((moves, what))
                });
                let asked = asked && tagged.is_some();
                // Decided only by how it is used, or by what was asked for.
                let mut weak = false;
                let moves = match (chosen, tagged) {
                    (Some(moves), _) => {
                        (if moves { &mut moved } else { &mut stayed }).push(row(
                            info,
                            node,
                            "as sites says",
                        ));
                        moves
                    }
                    // It goes on to the field, or to a split parameter, and
                    // is decided about there.
                    (None, _) if goes_on(&split, info, node) => continue,
                    (None, Some((moves, what))) => {
                        weak |= asked;
                        (if moves { &mut moved } else { &mut stayed }).push(row(
                            info,
                            node,
                            &format!("where {what}"),
                        ));
                        moves
                    }
                    (None, None) => match used(&split, info, node) {
                        Err(reason) => {
                            decide(info, node, reason);
                            continue;
                        }
                        Ok(Some((slot, what))) => {
                            why.insert(slot);
                            let into = spread::name(analysis, slot);
                            moved.push(row(info, node, &format!("{what} {into}")));
                            true
                        }
                        Ok(None) => {
                            let what = split.fate_of(info, node).number.unwrap_or_default();
                            if let Some(against) = split.conflict(info, node, false) {
                                decide(info, node, weak_conflict(&what, &against));
                                continue;
                            }
                            weak = true;
                            let what = match what.starts_with(['i', 'c']) {
                                true => what,
                                false => format!("({what})"),
                            };
                            stayed.push(row(info, node, &what));
                            false
                        }
                    },
                };
                reads_of.push((info, node, moves, weak, chosen.is_some()));
                if moves {
                    edits
                        .entry(info.file)
                        .or_default()
                        .push(member(info, range));
                }
            }
        }
        let unused = split
            .choices
            .iter()
            .position(|choice| choice.lines.is_some() && !choice.used.get());
        if let Some(index) = unused {
            let choice = &split.choices[index];
            let (first, last) = choice.lines.unwrap_or_default();
            return Err(Refusal::new(
                "no-such-site",
                format!(
                    "sites[{index}]: `{}` does not use `{name}.{old}` on line{}; no file was changed, so the lines are those of the files as they are",
                    choice.selector.written(),
                    match (choice.column, first == last) {
                        (Some(column), _) => format!(" {first}, column {column}"),
                        (None, true) => format!(" {first}"),
                        (None, false) => format!("s {first} to {last}"),
                    }
                ),
            ));
        }
        // The old field stays, so a use that was missed would still compile.
        for site in analysis.sites.iter().filter(|site| site.target == target) {
            let Some(info) = analysis.file(site.file).filter(|info| info.editable) else {
                continue;
            };
            let within = |(file, start): &(u32, u32)| {
                *file == site.file && (site.start..site.end).contains(start)
            };
            let decided = || decisions_cover(&decisions, site);
            if !seen.iter().any(within) && !decided() {
                let node = info
                    .tree()
                    .and_then(|tree| tree.covering_node(site.start..site.end));
                let (line, _) = info.line_col(site.start);
                return Err(Refusal::new(
                    "inexact-site",
                    format!(
                        "the compiler reports a use of `{name}.{old}` at {}:{line} that the tool cannot place: `{}`",
                        info.path,
                        node.map_or_else(String::new, |node| short(code(node)))
                    ),
                ));
            }
        }
        let touched = parameters.keys().copied().chain([field]).collect();
        let mut hidden = undecided(analysis, &touched);
        // A read there that `sites` decides about is decided.
        hidden.retain(|(file, start, ..)| !seen.contains(&(*file, *start)));
        if !hidden.is_empty() {
            for (.., what) in &mut hidden {
                *what = what
                    .replace("is retyped", "is split")
                    .replace("retyped", "split");
            }
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "{} in functions the compiler cannot analyse may use `{name}.{old}`: a generic function that nothing calls, or one that has errors. Nothing was changed. Call, fix or delete the function first, or say with sites which field its reads take",
                    super::counted(hidden.len())
                ),
            )
            .with(undecided_rows(analysis, &hidden)));
        }

        if !decisions.is_empty() {
            decisions.sort_by_key(|decision| (decision.file, decision.start));
            decisions.dedup_by_key(|decision| (decision.file, decision.start, decision.end));
            let count = decisions.len();
            let (sites, _, more) = grouped_decisions(analysis, &decisions, SHOWN_SITES);
            let uses = analysis.sites.iter().filter(|site| site.target == target);
            let uses = uses.map(|site| (site.file, site.start)).collect();
            let (mut skeleton, cut) =
                skeleton(analysis, &decisions, uses, &format!("{old} or {new}"));
            if cut > 0 {
                skeleton.push(json!(format!("and {}", counted(cut, "more line"))));
            }
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "{count} {} the tool cannot give to one field. No file was changed: answer all in one retry with `sites` below, setting each value to \"{old}\" or \"{new}\", or change the code first",
                    if count == 1 { "site" } else { "sites" }
                ),
            )
            .with(json!({
                "needsDecision": sites,
                "count": count,
                "more": more,
                "sites": skeleton,
            })));
        }
        // The chains that say what the reads have to do with the seeds.
        let chains = {
            // The furthest first: that is where another kind may have joined.
            let order = reach.order.iter().rev().copied();
            order
                .filter(|slot| why.contains(slot))
                .filter_map(|slot| {
                    let hops = reach.hops(analysis, &flows.edges, slot)?;
                    Some(format!("{} {hops}", spread::name(analysis, slot)))
                })
                .take(CHAINS)
                .collect::<Vec<_>>()
        };
        if moved.is_empty() || stayed.is_empty() {
            let (reason, message) = if moved.is_empty() {
                (
                    "nothing-moves",
                    format!(
                        "no use of `{name}.{old}` gives its value to, or takes one from, what holds the values of {}; name other seeds, such as what a read of it goes into",
                        seeds.join(", ")
                    ),
                )
            } else {
                (
                    "one-kind",
                    format!(
                        "every use of `{name}.{old}` is of the kind of {} (why says how), so there is nothing to split: rename the field, or pass keep: [slots] where values of another kind join them",
                        seeds.join(", ")
                    ),
                )
            };
            return Err(Refusal::new(reason, message).with(json!({
                "moved": rows(moved),
                "stayed": rows(stayed),
                "why": chains,
            })));
        }
        // --- What it does -----------------------------------------------------------
        let sites = &walker.sites;
        let comparing = structure.comparisons(sites);
        let measuring = layout_uses(items, &structure.id);
        let measured = measuring.len();
        let mut behaviour = vec![format!(
            "`{name}.{new}` takes the values of the kind of {}, `{old}` keeps the others: {} moved, {} stayed, {} on both",
            seeds.join(", "),
            counted(moved.len(), "use"),
            stayed.len() + alike,
            both.len()
        )];
        let [emptied, filled] = unlike;
        // The reads that may find the other field written: those that only
        // how they are used decides first, then those no tag proves. What
        // sites says is proof enough.
        let mut weakly = Vec::new();
        let mut unproven = Vec::new();
        for (info, node, moves, weak, chosen) in &reads_of {
            if *chosen || split.proof(info, *node, *moves).is_some() {
                continue;
            }
            let now = if *moves { new } else { old };
            match weak {
                true => weakly.push(row(
                    info,
                    *node,
                    &format!("now {now}, on weak evidence alone"),
                )),
                false => unproven.push(row(info, *node, &format!("now {now}"))),
            }
        }
        weakly.sort();
        unproven.sort();
        let weak = weakly.len();
        weakly.extend(unproven);
        let unproven = weakly;
        let by = reads_of
            .iter()
            .filter_map(|(info, node, moves, ..)| split.proof(info, *node, *moves))
            .map(|tag| format!("`{}`", tag.name))
            .collect::<BTreeSet<_>>();
        let mut by = by.into_iter().collect::<Vec<_>>();
        if reads_of.iter().any(|(.., chosen)| *chosen) {
            by.push("sites".to_owned());
        }
        let by = by.join(" or ");
        let written_apart = emptied + filled + assigned > 0;
        if written_apart && unproven.is_empty() && !reads_of.is_empty() {
            behaviour.push(format!(
                "each read takes the field that was written, as {by} says at every write and around every read"
            ));
        } else if written_apart && !unproven.is_empty() {
            behaviour[0].push_str(&format!(
                "; {} unproven (see unproven)",
                counted(unproven.len(), "use")
            ));
            behaviour.push(format!(
                "MAY CHANGE: {} of {} not proven{} to take the field that was written{} (see unproven, listed first). If one does not, `{new}` gives it `{}` ({}) and `{old}` gives `{}` ({})",
                unproven.len(),
                match reads_of.len() {
                    1 => "1 read is".to_owned(),
                    count => format!("{count} reads are"),
                },
                match by.is_empty() {
                    true => String::new(),
                    false => format!(" by {by}"),
                },
                match weak {
                    0 => String::new(),
                    weak => format!(
                        "; {weak} of them only on weak evidence: what is done with the value, such as counting with it, or the tag it was asked for with"
                    ),
                },
                texts[0],
                counted(filled, "write"),
                texts[1],
                counted(emptied, "write"),
            ));
        } else if emptied + filled > 0 {
            behaviour.push(format!(
                "MAY CHANGE: a `{name}` has one of the two values now. Where `{old}` was written and `{new}` is read, the read gets `{}` ({}); the other way round it gets `{}` ({}). Check that code reads only the field that fits the `{name}` it has",
                texts[0],
                counted(filled, "write"),
                texts[1],
                counted(emptied, "write"),
            ));
        }
        if assigned > 0 && !unproven.is_empty() {
            behaviour.push(format!(
                "MAY CHANGE: {} as it was",
                match assigned {
                    1 => "1 assignment changes one field and leaves the other".to_owned(),
                    _ => format!("{assigned} assignments change one field and leave the other"),
                }
            ));
        }
        if !comparing.is_empty() {
            behaviour.push(format!(
                "`==` on `{name}` compares both fields; {} to check (see review)",
                counted(comparing.len(), "comparison")
            ));
        }
        if measured > 0 {
            behaviour.push(layout_note(measured));
        }
        behaviour.extend(structure.beyond());

        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.introduced = introduced;
        options.probes = probes.into_inner();
        options.probes.extend(reads.into_inner());
        let changes = super::super::fields::file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let may_change = written_apart && !unproven.is_empty() || measured > 0;
        let mut stayed = rows(stayed);
        if alike > 0 {
            stayed["count"] = json!(stayed["count"].as_u64().unwrap_or_default() + alike as u64);
        }
        let mut result = json!({
            "field": format!("{name}.{new}"),
            "behaviour": behaviour,
            "behaviourMayChange": may_change,
            "moved": rows(moved),
            "stayed": stayed,
        });
        if !both.is_empty() {
            result["both"] = rows(both);
        }
        if !filled_in.is_empty() {
            result["fillers"] = rows(filled_in);
        }
        if written_apart && !unproven.is_empty() {
            result["unproven"] = listed(unproven.into_iter().map(|(.., text)| text).collect());
            if weak > 0 {
                result["unproven"]["byUse"] = json!(weak);
            }
        }
        if !split.tags.is_empty() {
            result["tags"] = split.tag_table(old, new);
        }
        if !declared.is_empty() {
            let names = declared.iter().map(|constant| constant.name.clone());
            result["constants"] = names.collect();
        }
        if !chains.is_empty() {
            result["why"] = json!(chains);
        }
        if !parameters.is_empty() {
            let names = parameters.iter().map(|(slot, parameter)| {
                let own = spread::name(analysis, *slot);
                let function = own.split('(').next().unwrap_or(&own).to_owned();
                format!("{function}({parameter})")
            });
            result["parameters"] = names.collect();
        }
        let mut review = comparing;
        review.extend(measuring);
        if !review.is_empty() {
            result["review"] = listed(review);
        }
        for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
            result[key] = value;
        }
        found.report(analysis, &mut result);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

/// Chains listed in a result.
const CHAINS: usize = 6;

fn place_of(info: &FileInfo, node: SyntaxNode<'_>) -> (u32, u32) {
    (info.file, node.text_range().start)
}

fn decisions_cover(decisions: &[Decision], site: &Site) -> bool {
    decisions.iter().any(|decision| {
        decision.file == site.file && decision.start <= site.start && site.end <= decision.end
    })
}

/// What the functions and structs that `value` names must be, where it is at
/// `offset` of the text of the edit at `edit_start`.
fn names_of(info: &FileInfo, edit_start: u32, offset: u32, value: &Localised) -> Vec<Probe> {
    let names = value.names.iter();
    let names = names.filter(|(.., id)| matches!(id.kind, "function" | "struct"));
    let probe = |(at, len, id): &(usize, usize, ResolvedDefinitionId)| Probe {
        file: info.file,
        edit_start,
        offset: offset + *at as u32,
        len: *len as u32,
        label: id.name.to_string(),
        expect: Some(Expectation {
            target: ResolvedUseTarget::Definition(id.clone()),
            required: false,
        }),
    };
    names.map(probe).collect()
}

/// A parenthesised list, for edits.
fn listed_elements(info: &FileInfo, found: Option<(u32, u32, Vec<Element>)>) -> Option<List<'_>> {
    let (open, close, elements) = found?;
    Some(List {
        text: info.text(),
        open,
        close,
        elements,
    })
}

/// Which element of `list` holds `node`.
fn position(list: &List<'_>, node: SyntaxNode<'_>) -> Option<usize> {
    let range = node.text_range();
    list.elements
        .iter()
        .position(|element| element.start <= range.start && range.end <= element.end)
}

/// The first and the last line that `site`, the one at `index` of `sites`, is
/// for.
fn lines_of(index: usize, site: &Value) -> Result<Option<(u32, u32)>, Refusal> {
    let bad = || {
        Refusal::new(
            "bad-arguments",
            format!(
                "sites[{index}]: line is a line number, and lines the first and the last, [3, 9]"
            ),
        )
    };
    let number = |value: &Value| {
        let line = value.as_u64().and_then(|line| u32::try_from(line).ok());
        line.filter(|line| *line > 0).ok_or_else(bad)
    };
    match (site.get("line"), site.get("lines")) {
        (None, None) => Ok(None),
        (Some(line), None) => {
            let line = number(line)?;
            Ok(Some((line, line)))
        }
        (None, Some(lines)) => match lines.as_array().map(Vec::as_slice) {
            Some([first, last]) => {
                let lines = (number(first)?, number(last)?);
                (lines.0 <= lines.1).then_some(Some(lines)).ok_or_else(bad)
            }
            _ => Err(bad()),
        },
        (Some(_), Some(_)) => Err(bad()),
    }
}

/// The column an entry of `sites` is for, which is one of its line.
fn column_of(index: usize, site: &Value) -> Result<Option<u32>, Refusal> {
    let Some(column) = site.get("column") else {
        return Ok(None);
    };
    let column = column
        .as_u64()
        .and_then(|column| u32::try_from(column).ok());
    match column.filter(|column| *column > 0 && site.get("line").is_some()) {
        Some(column) => Ok(Some(column)),
        None => Err(Refusal::new(
            "bad-arguments",
            format!("sites[{index}]: column says which use of its line an entry is for"),
        )),
    }
}

/// Whether a value read from the field only goes back into it, or into a
/// parameter that leads there.
fn goes_on(split: &Split<'_>, info: &FileInfo, node: SyntaxNode<'_>) -> bool {
    let into = split.flows.into(info, node);
    into.is_some_and(|into| {
        into.iter()
            .all(|slot| *slot == split.field || split.through.contains(slot))
    })
}

/// What the uses of a value read from the field say: the slot of the kind
/// that moves that it goes into, with how, or nothing for the other kind; or
/// why they do not say it.
fn used<'a>(
    split: &Split<'a>,
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
) -> Result<Option<(Slot, &'static str)>, String> {
    let analysis = split.flows.walker.analysis;
    let Fate {
        kin, number, open, ..
    } = split.fate_of(info, node);
    let into = split.flows.into(info, node);
    let chain = |slot: Slot| {
        let into = into.map_or(&[][..], Vec::as_slice);
        let onward = spread::reach(&split.flows.edges, into, &|_| false, None);
        let hops = onward.hops(analysis, &split.flows.edges, slot);
        format!(
            "{}{}",
            spread::name(analysis, slot),
            hops.map_or_else(String::new, |hops| format!(" {hops}"))
        )
    };
    let ask = "say which field it is with sites";
    match (kin, number, open) {
        (Some(kin), None, None) => Ok(Some(kin)),
        (None, Some(_), None) => Ok(None),
        (Some((slot, _)), other, open) => Err(format!(
            "its value goes to something of that kind, {}, and to others ({}); {ask}",
            chain(slot),
            other.or(open).unwrap_or_default(),
        )),
        (None, Some(number), Some(open)) => Err(format!(
            "its value is a number in one place ({number}) and {open} in another; {ask}"
        )),
        (None, None, open) => Err(match (into, open) {
            (Some(into), Some(open))
                if open.starts_with(&format!("goes into {},", spread::name(analysis, into[0]))) =>
            {
                format!("{open}, so nothing says which kind this is; {ask}")
            }
            (Some(into), open) => format!(
                "goes into `{}`, and nothing done with that says which kind of value it is{}; {ask}",
                spread::name(analysis, into[0]),
                open.map_or_else(String::new, |open| format!(" (it {open})")),
            ),
            (None, Some(open)) => {
                format!("nothing here says which kind of value this is: it {open}; {ask}")
            }
            (None, None) => format!("nothing here says which kind of value this is; {ask}"),
        }),
    }
}

/// `sites` for what is left to decide, to be filled in, and how many are left
/// out: one for each line, but by columns where a line has more of `uses`, the
/// uses of the field.
fn skeleton(
    analysis: &Analysis,
    decisions: &[Decision],
    uses: Vec<(u32, u32)>,
    value: &str,
) -> (Vec<Value>, usize) {
    const SHOWN: usize = 40;
    let line_of = |(file, start): (u32, u32)| Some((file, analysis.file(file)?.line_col(start).0));
    let mut crowd: BTreeMap<_, usize> = BTreeMap::new();
    for line in uses.into_iter().filter_map(line_of) {
        *crowd.entry(line).or_default() += 1;
    }
    let mut sites = BTreeMap::new();
    for decision in decisions {
        let Some(info) = analysis.file(decision.file) else {
            continue;
        };
        let node = info
            .tree()
            .and_then(|tree| tree.covering_node(decision.start..decision.end));
        let own = node.and_then(|node| enclosing_items(node).pop());
        let within = match own {
            Some(own) => format!("{}::{own}", info.path),
            None => info.path.clone(),
        };
        let (line, column) = info.line_col(decision.start);
        let mut site = json!({"in": within, "line": line, "value": value});
        let column = crowd
            .get(&(decision.file, line))
            .filter(|uses| **uses > 1)
            .map(|_| column);
        if let Some(column) = column {
            site["column"] = json!(column);
        }
        sites.insert((decision.file, line, column), site);
    }
    let cut = sites.len().saturating_sub(SHOWN);
    (sites.into_values().take(SHOWN).collect(), cut)
}

/// `each` for the inflows of one program, which a closure alone would be asked
/// to take of any.
fn of_inflows<'a, T, F: Fn(&Inflow<'a>) -> T>(each: F) -> F {
    each
}
