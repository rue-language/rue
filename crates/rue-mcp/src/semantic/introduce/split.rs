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
use super::newtype::seed_slot;
use super::*;
use crate::edits::{Expectation, Introduced, Probe};
use rue_lexer::TokenKind;

/// What is known of the kinds of the values that a slot or an expression has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Kinds {
    /// The kind that gets the new field.
    moves: bool,
    /// Any other.
    stays: bool,
    /// Something that is not followed, such as an element of a list.
    unsure: bool,
}

const NONE: Kinds = Kinds {
    moves: false,
    stays: false,
    unsure: false,
};
const MOVES: Kinds = Kinds {
    moves: true,
    ..NONE
};
const STAYS: Kinds = Kinds {
    stays: true,
    ..NONE
};
const BOTH: Kinds = Kinds {
    moves: true,
    ..STAYS
};
const UNSURE: Kinds = Kinds {
    unsure: true,
    ..NONE
};

impl Kinds {
    fn with(self, other: Self) -> Self {
        Self {
            moves: self.moves || other.moves,
            stays: self.stays || other.stays,
            unsure: self.unsure || other.unsure,
        }
    }

    fn is_mixed(self) -> bool {
        self.moves && self.stays
    }
}

/// A value that goes into a slot: the expression and, for a shorthand
/// initializer, whose one token is a field's name too, the variable it reads.
#[derive(Clone, Copy)]
struct Inflow<'a> {
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    shorthand: Option<Slot>,
}

/// The caller's choice of the field for the uses in some place.
struct Choice {
    selector: SiteSelector,
    moves: bool,
}

/// What the two fields are called and which slots hold which kind.
struct Split<'a> {
    walker: &'a Walker<'a>,
    items: &'a super::super::fields::Items<'a>,
    field: Slot,
    seeds: &'a [Slot],
    /// The field's type.
    ty: &'a str,
    /// Where each value goes, by its place.
    goes: HashMap<(u32, u32, u32), Vec<Slot>>,
    /// The slots that hold only the kind that moves.
    kin: BTreeSet<Slot>,
    /// The slots whose values only go to the field, and what comes into each.
    through: BTreeMap<Slot, Vec<Inflow<'a>>>,
    kinds: BTreeMap<Slot, Kinds>,
    choices: Vec<Choice>,
}

/// What becomes of a value that is put into the field, or into a parameter
/// that is split.
enum Write {
    Moves,
    Stays,
    /// It holds both, and this is how the part for the new field is written.
    Both(String),
    Refused(String),
}

impl<'a> Split<'a> {
    fn chosen(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<bool> {
        let items = enclosing_items(node);
        let mut choices = self.choices.iter().rev();
        choices
            .find(|choice| choice.selector.selects(info, &items))
            .map(|choice| choice.moves)
    }

    fn is_constant(&self, info: &FileInfo, node: SyntaxNode<'_>) -> bool {
        constants::known(self.items, info, node, constants::STEPS).is_some()
    }

    fn of_slot(&self, slot: Slot) -> Kinds {
        if slot == self.field {
            BOTH
        } else if self.kin.contains(&slot) {
            MOVES
        } else if self.through.contains_key(&slot) {
            self.kinds.get(&slot).copied().unwrap_or_default()
        } else {
            STAYS
        }
    }

    /// The slot that one value is read from, if it is.
    fn read(&self, info: &FileInfo, value: SyntaxNode<'_>) -> Option<Slot> {
        match self.walker.leaves(info.file, value).as_slice() {
            [Leaf::Slot(slot)] => Some(*slot),
            _ => None,
        }
    }

    /// The kinds of one value. A constant says nothing: either kind may have
    /// one.
    fn of_one(&self, info: &FileInfo, value: SyntaxNode<'_>) -> Kinds {
        if self.is_constant(info, value) {
            return NONE;
        }
        match self.read(info, value) {
            Some(slot) => self.of_slot(slot),
            // A call that is not followed, or what it returns a part of.
            None if matches!(
                value.kind(),
                SyntaxKind::Call
                    | SyntaxKind::MethodCall
                    | SyntaxKind::FieldAccess
                    | SyntaxKind::Index
                    | SyntaxKind::Path
            ) =>
            {
                UNSURE
            }
            None => STAYS,
        }
    }

    fn of_inflow(&self, inflow: &Inflow<'_>) -> Kinds {
        match inflow.shorthand {
            Some(slot) => self.of_slot(slot),
            None => spread::values(inflow.node)
                .into_iter()
                .map(|value| self.of_one(inflow.info, value))
                .fold(NONE, Kinds::with),
        }
    }

    /// Work out what the slots that only lead to the field hold. Each only
    /// ever gains a kind, so this ends.
    fn settle(&mut self) {
        loop {
            let mut changed = false;
            for (slot, inflows) in &self.through {
                let known = self.kinds.get(slot).copied().unwrap_or_default();
                let choice = |inflow: &Inflow<'_>| {
                    let chosen = is_parameter(self.walker.analysis, *slot)
                        .then(|| self.chosen(inflow.info, inflow.node));
                    match chosen.flatten() {
                        Some(true) => MOVES,
                        Some(false) => STAYS,
                        None => self.of_inflow(inflow),
                    }
                };
                let found = inflows.iter().map(choice).fold(known, Kinds::with);
                if found != known {
                    self.kinds.insert(*slot, found);
                    changed = true;
                }
            }
            if !changed {
                return;
            }
        }
    }

    /// Whether what is done with the value of `node`, which goes into no slot,
    /// leaves open which kind it is: it is shown, handed to code that is not
    /// followed, or compared with a value that stands for none or that is not
    /// known either.
    fn says_nothing(&self, info: &FileInfo, node: SyntaxNode<'_>) -> bool {
        let Some((parent, child)) = consumer(node) else {
            return true;
        };
        if parent.kind() != SyntaxKind::Binary {
            return is_shown(node) || matches!(parent.kind(), SyntaxKind::ArrayLit);
        }
        if !matches!(operator(parent).as_deref(), Some("==" | "!=")) {
            return false;
        }
        let other = child_nodes(parent).find(|side| *side != child);
        other.is_some_and(|other| {
            match constants::known(self.items, info, other, constants::STEPS) {
                Some(known) => {
                    known.value == "0" || constants::stands_for_none(self.ty, &known.value)
                }
                None => self.of_one(info, other) == UNSURE,
            }
        })
    }

    /// Whether `slot` is a variable and nothing done with it says which kind
    /// it holds. `steps` bounds the variables that it goes on to.
    fn is_vague(&self, slot: Slot, steps: usize) -> bool {
        let Some((info, name)) = holder(self.walker.analysis, slot) else {
            return false;
        };
        let around = std::iter::successors(Some(name), |node| node.parent()).find(|node| {
            matches!(
                node.kind(),
                SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::Test | SyntaxKind::DropFn
            )
        });
        let (SyntaxKind::LetPattern, Some(around), Some(steps)) =
            (name.kind(), around, steps.checked_sub(1))
        else {
            return false;
        };
        descendants(around)
            .into_iter()
            .filter(|node| node.kind() == SyntaxKind::Path && self.read(info, *node) == Some(slot))
            .all(|node| {
                let range = node.text_range();
                match self.goes.get(&(info.file, range.start, range.end)) {
                    Some(into) => into.iter().all(|slot| self.is_vague(*slot, steps)),
                    None => self.says_nothing(info, node),
                }
            })
    }

    /// What becomes of a value put into the field or a split parameter.
    /// `renamed` is how a read of a slot that holds both is written for the
    /// new field.
    fn write(
        &self,
        inflow: &Inflow<'_>,
        renamed: &dyn Fn(&FileInfo, SyntaxNode<'_>, Slot) -> Result<String, String>,
    ) -> Write {
        match self.chosen(inflow.info, inflow.node) {
            Some(true) => return Write::Moves,
            Some(false) => return Write::Stays,
            None => {}
        }
        match self.of_inflow(inflow) {
            MOVES => return Write::Moves,
            NONE | STAYS => return Write::Stays,
            kinds if kinds.unsure => {
                return Write::Refused(
                    "nothing says which kind of value this is; say which field it is for with sites"
                        .to_owned(),
                );
            }
            _ => {}
        }
        let whole = match inflow.shorthand {
            Some(slot) => Some((inflow.node, slot)),
            None => match spread::values(inflow.node).as_slice() {
                [value] => self.read(inflow.info, *value).map(|slot| (*value, slot)),
                _ => None,
            },
        };
        if let Some((value, slot)) = whole {
            return match renamed(inflow.info, value, slot) {
                Ok(text) => Write::Both(text),
                Err(reason) => Write::Refused(reason),
            };
        }
        let values = spread::values(inflow.node);
        let one = |wanted: fn(Kinds) -> bool| {
            let found = values
                .iter()
                .find(|value| wanted(self.of_one(inflow.info, **value)));
            found.map_or_else(String::new, |value| short(code(*value)))
        };
        Write::Refused(format!(
            "this is of either kind, `{}` or `{}`; write each in its own branch",
            one(|kinds| kinds.moves),
            one(|kinds| kinds.stays),
        ))
    }
}

fn is_parameter(analysis: &Analysis, slot: Slot) -> bool {
    holder(analysis, slot).is_some_and(|(_, node)| node.kind() == SyntaxKind::Param)
}

/// The node that a slot's name is written in.
fn holder(analysis: &Analysis, slot: Slot) -> Option<(&FileInfo, SyntaxNode<'_>)> {
    let (Slot::Decl(file, start) | Slot::Ret(file, start) | Slot::Elem(file, start)) = slot;
    let info = analysis.file(file)?;
    Some((info, info.tree()?.token_at_offset(start)?.parent()))
}

fn short(text: &str) -> String {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > 40 {
        return text.chars().take(40).collect::<String>() + "…";
    }
    text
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
            moves,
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
        for (what, filler) in ["default", "rest"].iter().zip(&fillers) {
            let plain = filler.node().is_some_and(|node| {
                only_a_value(&structure.items, &structure.info.logical, node, false)
            });
            if !plain {
                return Err(Refusal::new(
                    "bad-arguments",
                    format!(
                        "{what} is written at every place that has no value for a field, so it must be a constant: a literal, a constant's name or a call of a function that only returns one, not `{}`",
                        filler.text
                    ),
                ));
            }
        }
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
        let mut seed_slots = Vec::new();
        for seed in &seeds {
            let slot = seed_slot(analysis, &walker, &lists, seed)?;
            if slot == field {
                return Err(Refusal::new(
                    "bad-seed",
                    format!(
                        "`{seed}` is the field to split, which holds both kinds; name something that holds only what `{new}` is for"
                    ),
                ));
            }
            seed_slots.push(slot);
        }
        let keep = spread::kept(analysis, &files, arguments, &seed_slots)?;
        let kept = keep
            .iter()
            .flat_map(|(_, slots)| slots.iter().copied())
            .collect::<BTreeSet<_>>();
        let mut flow = Flow::new();
        build_flow(&walker, &files, &mut flow, false);
        let direct = spread::edges(&walker, &files, &flow, false);
        let only_field = BTreeSet::from([field]);
        let nothing = BTreeSet::new();
        let items = &structure.items;
        let constant = |info: &FileInfo, node: SyntaxNode<'_>| {
            constants::known(items, info, node, constants::STEPS).is_some()
        };
        let editable = |slot: Slot| {
            let (Slot::Decl(file, _) | Slot::Ret(file, _) | Slot::Elem(file, _)) = slot;
            analysis.file(file).is_some_and(|info| info.editable)
        };
        let leading = spread::Leftover {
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
        let apart = |slot: &Slot| *slot == field || leading.contains(slot) || kept.contains(slot);
        let mut edges = spread::edges(&walker, &files, &flow, true);
        // A function that stands for a constant (`NONE()`) is called where
        // either kind is missing, so it joins nothing.
        let returns_constant = |slot: Slot| spread::returns_constant(analysis, slot, &constant);
        let joins = |slot: Slot| !apart(&slot) && !returns_constant(slot);
        edges.retain(|edge| joins(edge.from) && joins(edge.to));
        // The kind is what the seeds' values go into or are compared with,
        // and whatever gives what it holds to nothing else. What gives it to
        // something else too, as a transaction's number that is also the
        // subject of an error message, is not known to be.
        let mut origins = seed_slots.clone();
        let kin = loop {
            let found = spread::reach(&edges, &origins, &|edge| edge.compared, None);
            let found = found.order.into_iter().collect::<BTreeSet<_>>();
            let like = |info: &FileInfo, node: SyntaxNode<'_>| {
                constant(info, node)
                    || matches!(walker.leaves(info.file, node).as_slice(), [Leaf::Slot(slot)] if found.contains(slot))
            };
            let fed = spread::Leftover {
                walker: &walker,
                files: &files,
                edges: &direct,
                family: &found,
                replaced: &nothing,
                idle: &is_shown,
            }
            .leading(
                &|slot| editable(slot) && !apart(&slot) && !returns_constant(slot),
                &like,
            );
            if fed.len() == found.len() {
                break found;
            }
            origins.extend(fed.difference(&found));
        };
        let reach = spread::reach(
            &edges,
            &seed_slots,
            &|edge| kin.contains(&edge.from) && kin.contains(&edge.to),
            None,
        );
        let mut through = leading
            .iter()
            .filter(|slot| **slot != field)
            .map(|slot| (*slot, Vec::new()))
            .collect::<BTreeMap<_, Vec<Inflow<'_>>>>();
        // Where each value goes, by its place.
        let mut goes: HashMap<(u32, u32, u32), Vec<Slot>> = HashMap::new();
        for (file, range, into) in &flow.flows {
            let Some(info) = analysis.file(*file) else {
                continue;
            };
            let node = info
                .tree()
                .and_then(|tree| node_at(tree, range.start, range.end));
            let Some(node) = node else { continue };
            for value in spread::values(node) {
                let range = value.text_range();
                let at = (*file, range.start, range.end);
                goes.entry(at).or_default().push(*into);
            }
            if let Some(inflows) = through.get_mut(into) {
                inflows.push(Inflow {
                    info,
                    node,
                    shorthand: None,
                });
            }
        }
        for info in &files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                if let Some((variable, Some(into))) = spread::shorthand(&walker, info.file, node)
                    && let Some(inflows) = through.get_mut(&into)
                {
                    inflows.push(Inflow {
                        info,
                        node,
                        shorthand: variable,
                    });
                }
            }
        }
        let mut split = Split {
            walker: &walker,
            items,
            field,
            seeds: &seed_slots,
            ty: &field_type,
            goes,
            kin,
            through,
            kinds: BTreeMap::new(),
            choices,
        };
        split.settle();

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
        for (slot, inflows) in &split.through {
            if !split.of_slot(*slot).is_mixed() {
                continue;
            }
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
        let renamed = |_: &FileInfo, value: SyntaxNode<'_>, slot: Slot| {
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

        // --- Writing the fillers --------------------------------------------
        let [default, rest] = fillers;
        let default_value = default
            .node()
            .and_then(|node| constants::known(items, structure.info, node, constants::STEPS))
            .map(|known| known.value);
        let home = Home {
            items,
            info: structure.info,
            open: false,
        };
        let mut default = Filler::new(default);
        let mut rest = Filler::new(rest);
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut probes: Vec<Probe> = Vec::new();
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
        let mut insert =
            |info: &FileInfo, list: &List<'_>, at: usize, label: &str, value: &Localised| {
                let text = format!("{label}{}", value.text);
                let inserted = list.insert(at, &text);
                for edit in &inserted {
                    let Some(found) = edit.text.find(&text) else {
                        continue;
                    };
                    for (offset, len, id) in &value.names {
                        if matches!(id.kind, "function" | "struct") {
                            probes.push(Probe {
                                file: info.file,
                                edit_start: edit.start,
                                offset: (found + label.len() + offset) as u32,
                                len: *len as u32,
                                label: id.name.to_string(),
                                expect: Some(Expectation {
                                    target: ResolvedUseTarget::Definition(id.clone()),
                                    required: false,
                                }),
                            });
                        }
                    }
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
                None => spread::values(inflow.node)
                    .into_iter()
                    .filter(|value| split.of_one(inflow.info, *value) == MOVES)
                    .find_map(|value| split.read(inflow.info, value))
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
            let write = split.write(&inflow, &renamed);
            let file = edits.entry(place.info.file).or_default();
            match write {
                Write::Moves => match rest.at(home, place.info, place.start()) {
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
                Write::Stays => match default.at(home, place.info, place.start()) {
                    Ok(filler) => {
                        file.extend(insert(
                            place.info,
                            &list,
                            at + 1,
                            &format!("{new}: "),
                            &filler,
                        ));
                        unlike[1] += usize::from(differs(&inflow));
                        stayed.push(row(
                            place.info,
                            node,
                            &format!("and {new} is {}", filler.text),
                        ));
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
                        let slot = split.read(info, place);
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
                        match split.write(&inflow, &renamed) {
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
                            match split.write(&inflow, &renamed) {
                                Write::Moves => match rest.at(home, info, start) {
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
                                Write::Stays => match default.at(home, info, start) {
                                    Ok(filler) => {
                                        file.extend(insert(info, &list, at + 1, "", &filler));
                                        unlike[1] += usize::from(differs(&inflow));
                                        stayed.push(row(
                                            info,
                                            value,
                                            &format!("to {into}, and {new} is {}", filler.text),
                                        ));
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

        // --- Reads ---------------------------------------------------------------
        let mut why = BTreeSet::new();
        for info in &files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                // A parameter's only uses are those that were split with it.
                if node.kind() == SyntaxKind::Path
                    && let Some(slot) = split.read(info, node)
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
                match split.read(info, node) {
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
                let used = use_of(&split, &edges, info, node);
                let moves = match (chosen, used) {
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
                    (None, Use::Onward) => continue,
                    (None, Use::Unclear(reason)) => {
                        decide(info, node, reason);
                        continue;
                    }
                    (None, Use::Kin(slot, what)) => {
                        why.insert(slot);
                        moved.push(row(
                            info,
                            node,
                            &format!("{what} {}", spread::name(analysis, slot)),
                        ));
                        true
                    }
                    (None, Use::Other(what)) => {
                        stayed.push(row(info, node, &what));
                        false
                    }
                };
                if moves {
                    edits
                        .entry(info.file)
                        .or_default()
                        .push(member(info, range));
                }
            }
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
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "{count} {} the tool cannot give to one field; change them first, or say which field the uses in a function take with sites: [{{in, value: \"{new}\"}}]; nothing was changed",
                    if count == 1 { "site" } else { "sites" }
                ),
            )
            .with(json!({"needsDecision": sites, "count": count, "more": more})));
        }
        // The chains that say what the reads have to do with the seeds.
        let chains = {
            // The furthest first: that is where another kind may have joined.
            let order = reach.order.iter().rev().copied();
            order
                .filter(|slot| why.contains(slot))
                .filter_map(|slot| {
                    let hops = reach.hops(analysis, &edges, slot)?;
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
            stayed.len(),
            both.len()
        )];
        let [emptied, filled] = unlike;
        if emptied + filled > 0 {
            behaviour.push(format!(
                "MAY CHANGE: a `{name}` has one of the two values now. Where `{old}` was written and `{new}` is read, the read gets `{}` ({}); the other way round it gets `{}` ({}). Check that code reads only the field that fits the `{name}` it has",
                default.written.text,
                counted(filled, "write"),
                rest.written.text,
                counted(emptied, "write"),
            ));
        }
        if assigned > 0 {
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
        probes.extend(reads.into_inner());
        options.probes = probes;
        let changes = super::super::fields::file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let may_change = emptied + filled + assigned + measured > 0;
        let mut result = json!({
            "field": format!("{name}.{new}"),
            "behaviour": behaviour,
            "behaviourMayChange": may_change,
            "moved": rows(moved),
            "stayed": rows(stayed),
        });
        if !both.is_empty() {
            result["both"] = rows(both);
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

/// What becomes of a value that is read from the field.
enum Use {
    /// It goes into, or is compared with, a slot of the kind that moves.
    Kin(Slot, &'static str),
    Other(String),
    /// It goes back into the field, by a way that is decided about itself.
    Onward,
    Unclear(String),
}

fn use_of(split: &Split<'_>, edges: &[spread::Edge], info: &FileInfo, node: SyntaxNode<'_>) -> Use {
    let analysis = split.walker.analysis;
    let range = node.text_range();
    let into = split.goes.get(&(info.file, range.start, range.end));
    if let Some(into) = into {
        if into
            .iter()
            .all(|slot| *slot == split.field || split.through.contains_key(slot))
        {
            return Use::Onward;
        }
        if let Some(slot) = into.iter().find(|slot| split.kin.contains(slot)) {
            return Use::Kin(*slot, "into");
        }
        let onward = spread::reach(edges, into, &|_| false, None);
        if let Some(met) = onward.order.iter().find(|slot| split.kin.contains(slot)) {
            let stop = if split.seeds.contains(met) {
                String::new()
            } else {
                let name = spread::full_name(analysis, *met);
                format!(", or stop there with keep: [\"{name}\"]")
            };
            return Use::Unclear(format!(
                "its value goes to something of that kind, {} {}, and to others; say which field it is with sites{stop}",
                spread::name(analysis, *met),
                onward.hops(analysis, edges, *met).unwrap_or_default(),
            ));
        }
        if into.iter().all(|slot| split.is_vague(*slot, 4)) {
            return Use::Unclear(format!(
                "goes into `{}`, and nothing done with that says which kind of value it is; say which field it is with sites",
                spread::name(analysis, into[0]),
            ));
        }
        let names = into.iter().map(|slot| spread::name(analysis, *slot));
        return Use::Other(format!("into {}", names.collect::<Vec<_>>().join(", ")));
    }
    let Some((parent, child)) = consumer(node) else {
        return Use::Other(String::new());
    };
    if parent.kind() == SyntaxKind::Binary
        && matches!(operator(parent).as_deref(), Some("==" | "!="))
        && let Some(other) = child_nodes(parent).find(|side| *side != child)
    {
        let slots = split.walker.leaves(info.file, other);
        let slots = slots.into_iter().filter_map(|leaf| match leaf {
            Leaf::Slot(slot) => Some(slot),
            _ => None,
        });
        let slots = slots.collect::<Vec<_>>();
        if slots.contains(&split.field) {
            return Use::Unclear(
                "compares the field of two values, of either kind; say which with sites".to_owned(),
            );
        }
        if let Some(slot) = slots.iter().find(|slot| split.kin.contains(slot)) {
            return Use::Kin(*slot, "compared with");
        }
        if !split.says_nothing(info, node) {
            return Use::Other(format!("compared with `{}`", short(code(other))));
        }
    }
    if split.says_nothing(info, node) {
        return Use::Unclear(
            "nothing here says which kind of value this is; say which field it is with sites"
                .to_owned(),
        );
    }
    let what = numeric_use(parent, child);
    Use::Other(format!("({})", what.unwrap_or_default()))
}

/// Whether a value is only printed or handed to code that is not followed,
/// which either kind may be.
fn is_shown(node: SyntaxNode<'_>) -> bool {
    consumer(node).is_some_and(|(parent, _)| match parent.kind() {
        SyntaxKind::ArgList | SyntaxKind::ExprStatement => {
            let call = parent.parent();
            call.is_none_or(|call| call.kind() != SyntaxKind::Intrinsic || is_print(call))
        }
        SyntaxKind::Intrinsic => is_print(parent),
        _ => false,
    })
}

fn is_print(intrinsic: SyntaxNode<'_>) -> bool {
    let name = intrinsic.tokens().take(2);
    name.map(|token| token.text().trim_start_matches('@').to_owned())
        .any(|name| matches!(name.as_str(), "dbg" | "to_string"))
}
