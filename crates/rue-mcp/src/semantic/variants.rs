//! `add-variant` and `remove-variant`: change an enum's variants and every
//! `match` that names them (ADR-0099 named refactorings).
//!
//! A new variant needs an arm in each `match` that covers the enum by naming
//! its variants, at whatever depth of the patterns it is named. A `match`
//! with an arm for every other value, such as `_`, compiles without one, and
//! gives the new variant to that arm: those are listed, since only a reader
//! can tell whether it belongs there.
//!
//! The compiler records the variant of an arm's outermost pattern. A nested
//! one, and any pattern in code it did not analyse, is found by its written
//! path, as the field tools find a literal.

use super::db::{Snippet, parse_snippet};
use super::fields::{
    Default, Home, Items, Localised, SHOWN_SITES, Spelled, Written, code, counted, diagnostics_of,
    file_changes, first_line, is_analysed, label, layout_note, layout_uses, list_of, listed,
    parse_sites, policy_argument, without_own_module,
};
use super::introduce::{descendants, exact_sites, shadowing_binding};
use super::owned::{Owned, is_linear};
use super::*;
use rue_lexer::TokenKind;

// --- Patterns ----------------------------------------------------------------------

/// A pattern as far as the variants in it go.
enum Pat<'a> {
    /// `_`, a name or a struct pattern.
    Any,
    Variant {
        /// What the path before the variant names.
        names: Spelled,
        /// Where the variant's name is.
        at: u32,
        /// The path before it, with its last `.`.
        head: &'a str,
        name: &'a str,
        elements: Vec<Pat<'a>>,
    },
    /// A literal.
    Other,
}

/// A pattern that a `match` needs, or has, for the new variant: the
/// positions beside it take anything.
enum Shape<'a> {
    Any,
    New {
        head: &'a str,
    },
    Variant {
        head: &'a str,
        name: &'a str,
        elements: Vec<Shape<'a>>,
    },
}

impl Shape<'_> {
    /// As it is written, where `new` is the new variant's own pattern.
    fn written(&self, new: &str) -> String {
        match self {
            Shape::Any => "_".to_owned(),
            Shape::New { head } => format!("{head}{new}"),
            Shape::Variant {
                head,
                name,
                elements,
            } => {
                let elements = elements
                    .iter()
                    .map(|element| element.written(new))
                    .collect::<Vec<_>>();
                format!("{head}{name}({})", elements.join(", "))
            }
        }
    }

    /// The variants around the new one: the same for every arm that tells
    /// apart the same values.
    fn key(&self) -> String {
        match self {
            Shape::Any => "_".to_owned(),
            Shape::New { .. } => "*".to_owned(),
            Shape::Variant { name, elements, .. } => {
                let elements = elements.iter().map(Shape::key).collect::<Vec<_>>();
                format!("{name}({})", elements.join(","))
            }
        }
    }
}

/// One place where a pattern names a variant of the enum.
struct Named<'a> {
    /// The pattern with the new variant there.
    shape: Shape<'a>,
    /// The variant it names, and where.
    name: &'a str,
    at: u32,
    /// Whether the pattern's other positions take anything, so that the new
    /// variant needs one arm only.
    alone: bool,
}

impl<'a> Pat<'a> {
    /// Whether it takes every value that `shape` does.
    fn covers(&self, shape: &Shape<'_>) -> bool {
        match (self, shape) {
            (Pat::Any, _) => true,
            (
                Pat::Variant { name, elements, .. },
                Shape::Variant {
                    name: other,
                    elements: others,
                    ..
                },
            ) => {
                // Without a list, a variant's pattern takes any payload.
                name == other
                    && elements
                        .iter()
                        .zip(others)
                        .all(|(element, other)| element.covers(other))
            }
            _ => false,
        }
    }

    /// Whether it takes some value that `shape` does, where it takes any
    /// variant at the new one's position.
    fn overlaps(&self, shape: &Shape<'_>) -> bool {
        match (self, shape) {
            (Pat::Any, _) | (_, Shape::Any) => true,
            (
                Pat::Variant { name, elements, .. },
                Shape::Variant {
                    name: other,
                    elements: others,
                    ..
                },
            ) => {
                name == other
                    && elements
                        .iter()
                        .zip(others)
                        .all(|(element, other)| element.overlaps(other))
            }
            _ => false,
        }
    }

    /// Each place in it that names a variant of the enum.
    fn named(&self) -> Vec<Named<'a>> {
        let Pat::Variant {
            names,
            at,
            head,
            name,
            elements,
        } = self
        else {
            return Vec::new();
        };
        let mut found = Vec::new();
        if *names == Spelled::This {
            found.push(Named {
                shape: Shape::New { head },
                name,
                at: *at,
                alone: true,
            });
        }
        for (index, element) in elements.iter().enumerate() {
            for mut inner in element.named() {
                let others = elements
                    .iter()
                    .enumerate()
                    .filter(|(other, _)| *other != index);
                inner.alone &= others
                    .clone()
                    .all(|(_, element)| matches!(element, Pat::Any));
                let mut shapes = others.map(|_| Shape::Any).collect::<Vec<_>>();
                shapes.insert(index, inner.shape);
                inner.shape = Shape::Variant {
                    head,
                    name,
                    elements: shapes,
                };
                found.push(inner);
            }
        }
        found
    }

    /// Whether a path in it may name the enum and may not.
    fn unknown(&self) -> bool {
        match self {
            Pat::Variant {
                names, elements, ..
            } => *names == Spelled::Unknown || elements.iter().any(Pat::unknown),
            _ => false,
        }
    }
}

// --- The enum and its matches --------------------------------------------------------

struct Arm<'a> {
    node: SyntaxNode<'a>,
    pattern: Pat<'a>,
}

/// A `match` with an arm that names a variant of the enum.
struct Match<'a> {
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    analysed: bool,
    arms: Vec<Arm<'a>>,
    /// Whether an arm's pattern may name another type instead.
    unknown: bool,
}

impl Match<'_> {
    fn label(&self) -> String {
        label(self.info, self.node)
    }

    fn decision(&self, reason: String) -> Value {
        let (line, column) = self.info.line_col(self.node.text_range().start);
        json!({"site": self.label(), "line": line, "column": column, "reason": reason})
    }
}

struct Enumeration<'a> {
    analysis: &'a Analysis,
    items: Items<'a>,
    id: ResolvedDefinitionId,
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    variants: Vec<&'a str>,
    matches: Vec<Match<'a>>,
}

impl<'a> Enumeration<'a> {
    fn find(analysis: &'a Analysis, name: &str) -> Result<Self, Refusal> {
        let items = Items::new(analysis);
        let target = items.select(name, "enum")?;
        let ResolvedUseTarget::Definition(id) = &target else {
            return Err(Refusal::new(
                "not-an-enum",
                format!("`{name}` is a field or variant; name the enum"),
            ));
        };
        if id.kind != "enum" {
            let why = match id.kind {
                "function" => {
                    "; an enum that a function returns has no declaration of its own: change the function with edit"
                }
                "struct" => "; add-field and remove-field change a struct",
                _ => "",
            };
            return Err(Refusal::new(
                "not-an-enum",
                format!("`{name}` is a {}, not an enum{why}", id.kind),
            ));
        }
        let id = id.clone();
        refuse_foreign_target(&ResolvedUseTarget::Definition(id.clone()), analysis)?;
        let gone = || Refusal::new("no-declaration-site", format!("`{name}` has no text"));
        let declaration = items.declaration(&id).ok_or_else(gone)?;
        let node = items
            .node(declaration)
            .filter(|node| node.kind() == SyntaxKind::Enum)
            .ok_or_else(gone)?;
        let info = declaration
            .location
            .and_then(|(file, ..)| analysis.file(file))
            .ok_or_else(gone)?;
        let variants = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::Variant)
            .filter_map(|child| child.tokens().find(is_ident))
            .map(|token| token.text())
            .collect();
        let mut found = Self {
            analysis,
            items,
            id,
            info,
            node,
            variants,
            matches: Vec::new(),
        };
        found.find_matches();
        Ok(found)
    }

    fn name(&self) -> &str {
        &self.id.name
    }

    fn find_matches(&mut self) {
        let sites = exact_sites(self.analysis);
        let mut matches = Vec::new();
        for info in self.analysis.files.iter().filter(|info| !info.is_std) {
            let Some(tree) = info.tree() else { continue };
            for node in descendants(tree.root()) {
                if node.kind() != SyntaxKind::Match {
                    continue;
                }
                let arms = child_nodes(node)
                    .filter(|child| child.kind() == SyntaxKind::MatchArm)
                    .filter_map(|arm| {
                        let pattern = child_nodes(arm).next()?;
                        Some(Arm {
                            node: arm,
                            pattern: self.pattern(&sites, info, pattern),
                        })
                    })
                    .collect::<Vec<_>>();
                // An enum without variants leaves nothing for an arm to name.
                let unknown = arms.iter().any(|arm| arm.pattern.unknown())
                    || (arms.is_empty() && self.variants.is_empty());
                if unknown || arms.iter().any(|arm| !arm.pattern.named().is_empty()) {
                    matches.push(Match {
                        info,
                        node,
                        analysed: is_analysed(self.analysis, info, node),
                        arms,
                        unknown,
                    });
                }
            }
        }
        matches.sort_by_key(|found| (&found.info.path, found.node.text_range().start));
        self.matches = matches;
    }

    /// `node`, a pattern or one position of a pattern's payload.
    fn pattern(
        &self,
        sites: &HashMap<(u32, u32), Vec<&Site>>,
        info: &'a FileInfo,
        node: SyntaxNode<'a>,
    ) -> Pat<'a> {
        let elements = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::PatternElement)
            .collect::<Vec<_>>();
        let end = elements
            .first()
            .map_or(node.text_range().end, |element| element.text_range().start);
        // A struct pattern has names and `_` for its fields, nothing else.
        if child_nodes(node).any(|child| child.kind() == SyntaxKind::StructPattern) {
            return Pat::Any;
        }
        let tokens = node
            .tokens()
            .take_while(|token| token.text_range().start < end)
            .collect::<Vec<_>>();
        // The variant is the last name after a `.`; a `(` before it belongs
        // to a type function's call, `Result(i32, E).Ok`.
        let mut depth = 0;
        let mut dot = None;
        for (index, token) in tokens.iter().enumerate() {
            match token.kind() {
                TokenKind::LParen => depth += 1,
                TokenKind::RParen => depth -= 1,
                TokenKind::Dot if depth == 0 => dot = Some(index),
                _ => {}
            }
        }
        let Some((dot, variant)) = dot.and_then(|dot| Some((dot, tokens.get(dot + 1)?))) else {
            return match tokens.as_slice() {
                [only] if is_ident(only) || only.kind() == TokenKind::Underscore => Pat::Any,
                _ => Pat::Other,
            };
        };
        let start = node.text_range().start;
        let at = variant.text_range().start;
        let path = tokens[..dot]
            .iter()
            .filter(|token| token.kind() != TokenKind::Dot)
            .map(|token| is_ident(token).then(|| token.text()))
            .collect::<Option<Vec<_>>>();
        let recorded = sites.get(&(info.file, at)).and_then(|sites| {
            sites.iter().find_map(|site| match &site.target {
                ResolvedUseTarget::Variant { owner, .. } => Some(*owner == self.id),
                _ => None,
            })
        });
        let names = match (recorded, path) {
            (Some(true), _) => Spelled::This,
            (Some(false), _) | (None, None) => Spelled::Other,
            (None, Some(path)) => self.items.spelled(info, start, &path, &self.id),
        };
        Pat::Variant {
            names,
            at,
            head: &code(node)[..(at - start) as usize],
            name: variant.text(),
            elements: elements
                .into_iter()
                .map(|element| self.pattern(sites, info, element))
                .collect(),
        }
    }

    /// Whether the name at `at` follows the path of another enum, as in
    /// `Other.A`.
    fn names_another(&self, file: u32, at: u32) -> bool {
        let Some((info, tree)) = self
            .analysis
            .file(file)
            .and_then(|info| Some((info, info.tree()?)))
        else {
            return false;
        };
        let before = &info.text()[..at as usize];
        let start = before
            .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.')
            .len();
        let Some(path) = before[start..].strip_suffix('.') else {
            return false;
        };
        let path = path.split('.').collect::<Vec<_>>();
        match self.items.path(&info.logical, &path) {
            Some((declaration, [])) => {
                shadowing_binding(tree, at, path[0]).is_none()
                    && self
                        .items
                        .nominal(declaration, "enum")
                        .is_some_and(|named| *named != self.id)
            }
            _ => false,
        }
    }

    /// Whether `policy` lets a tool change `found`.
    fn changes(policy: &str, found: &Match<'_>) -> bool {
        !found.unknown && (found.analysed || policy == "include")
    }

    /// Refuse `matches`, which need a change in code the compiler did not
    /// check, unless `policy` says what to do with them.
    fn check_policy(&self, policy: &str, matches: &[&Match<'_>]) -> Result<(), Refusal> {
        if policy != "refuse" || matches.is_empty() {
            return Ok(());
        }
        Err(Refusal::new(
            "unverified-sites",
            format!(
                "code the compiler did not check, since no root reaches it or the program has errors, matches a `{}` at {}; pass unverified: \"include\" to change that too, or \"skip\" to leave it, where it no longer compiles",
                self.name(),
                counted(matches.len(), "site")
            ),
        )
        .with(listed(matches.iter().map(|found| found.label()).collect())))
    }

    /// `==` and `!=` with a variant of the enum: a value the new variant
    /// makes them see is different from each.
    fn comparisons(&self) -> Vec<String> {
        let mut rows = BTreeMap::new();
        for site in &self.analysis.sites {
            let ResolvedUseTarget::Variant { owner, index } = &site.target else {
                continue;
            };
            if *owner != self.id || site.role != "construct" {
                continue;
            }
            let Some(info) = self.analysis.file(site.file) else {
                continue;
            };
            let token = info
                .tree()
                .and_then(|tree| tree.token_at_offset(site.start));
            let mut node = token.map(|token| token.parent());
            while let Some(inner) = node {
                if !matches!(
                    inner.kind(),
                    SyntaxKind::Path
                        | SyntaxKind::FieldAccess
                        | SyntaxKind::Call
                        | SyntaxKind::MethodCall
                        | SyntaxKind::Paren
                ) {
                    break;
                }
                node = inner.parent();
            }
            let sign = node
                .filter(|node| node.kind() == SyntaxKind::Binary)
                .and_then(|node| {
                    direct_tokens(node)
                        .find(|token| matches!(token.kind(), TokenKind::EqEq | TokenKind::BangEq))
                });
            if let (Some(node), Some(sign)) = (node, sign) {
                rows.insert(
                    (&info.path, site.start),
                    format!(
                        "{}: `{}` with `{}.{}`",
                        label(info, node),
                        sign.text(),
                        self.name(),
                        self.variants.get(*index as usize).unwrap_or(&"")
                    ),
                );
            }
        }
        rows.into_values().collect()
    }

    fn beyond(&self) -> Option<String> {
        self.items
            .declaration(&self.id)
            .is_some_and(|declaration| declaration.is_public)
            .then(|| {
                format!(
                    "Only this program was checked; other programs importing {} were not.",
                    self.info.path
                )
            })
    }
}

/// The matches a tool leaves as they are, for a result.
fn untouched(left: &[&Match<'_>]) -> Option<Value> {
    if left.is_empty() {
        return None;
    }
    let mut affected = listed(left.iter().map(|found| found.label()).collect());
    affected["note"] = json!(
        "matches in code the compiler did not check, left as they are; they no longer compile if something comes to use them"
    );
    let ambiguous = left.iter().filter(|found| found.unknown).count();
    if ambiguous > 0 {
        affected["ambiguous"] = json!(ambiguous);
    }
    Some(affected)
}

// --- add-variant -----------------------------------------------------------------------

/// A variant given as an argument, `Blob(Str, i32)`, parsed on its own.
struct NewVariant {
    text: String,
    name: String,
    holder: Snippet,
}

impl NewVariant {
    fn parse(text: &str) -> Result<Self, Refusal> {
        let text = text.trim();
        let bad = || {
            Refusal::new(
                "bad-arguments",
                format!("variant must be one variant, `Name` or `Name(T, U)`, not `{text}`"),
            )
        };
        let holder = parse_snippet(&format!("enum E {{ {text} }}"), false)
            .map_err(|refusal| bad().with(refusal.into_value()))?;
        let node = Self::node(&holder)
            .filter(|node| code(*node) == text)
            .ok_or_else(bad)?;
        let name = node
            .tokens()
            .find(is_ident)
            .map(|token| token.text().to_owned())
            .ok_or_else(bad)?;
        // `Name(T,)` is `Name(T)`, as the enum's other variants are written.
        let last = node.tokens().collect::<Vec<_>>();
        if let [.., comma, close] = last.as_slice()
            && comma.kind() == TokenKind::Comma
        {
            let start = node.text_range().start;
            let at = |offset: u32| (offset - start) as usize;
            let short = format!(
                "{}{}",
                &text[..at(comma.text_range().start)],
                &text[at(close.text_range().start)..]
            );
            return Self::parse(&short);
        }
        Ok(Self {
            text: text.to_owned(),
            name,
            holder,
        })
    }

    /// The first variant, which is all of the text when there is one only.
    fn node(holder: &Snippet) -> Option<SyntaxNode<'_>> {
        child_nodes(child_nodes(holder.tree().root()).next()?).next()
    }

    /// Its payload's types.
    fn payload(&self) -> Vec<SyntaxNode<'_>> {
        Self::node(&self.holder)
            .into_iter()
            .flat_map(child_nodes)
            .filter(|child| child.kind() == SyntaxKind::Type)
            .collect()
    }

    /// Its pattern, binding the names of `bind` that `value` uses.
    fn pattern(&self, bind: &[String], value: &Written) -> String {
        let used = value
            .free_names()
            .into_iter()
            .map(|(_, name, _)| name)
            .collect::<BTreeSet<_>>();
        let elements = (0..self.payload().len())
            .map(|index| match bind.get(index) {
                Some(name) if used.contains(name.as_str()) => name,
                _ => "_",
            })
            .collect::<Vec<_>>();
        if elements.is_empty() {
            return self.name.clone();
        }
        format!("{}({})", self.name, elements.join(", "))
    }
}

/// The names for the payload that arms may use.
fn binders(arguments: &Map<String, Value>, variant: &NewVariant) -> Result<Vec<String>, Refusal> {
    let names = arguments
        .get("bind")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect::<Vec<_>>();
    let bad = |message: String| Err(Refusal::new("bad-arguments", message));
    if let Some(name) = names.iter().find(|name| !valid_identifier(name)) {
        return bad(format!("bind: `{name}` is not a name"));
    }
    let arity = variant.payload().len();
    if !names.is_empty() && names.len() != arity {
        return bad(format!(
            "bind names {}, and `{}` has {}",
            counted(names.len(), "value"),
            variant.text,
            counted(arity, "value")
        ));
    }
    if names.iter().collect::<BTreeSet<_>>().len() != names.len() {
        return bad("bind gives one name twice".to_owned());
    }
    Ok(names)
}

/// Where the new variant goes among the declared ones.
fn declared_position(
    arguments: &Map<String, Value>,
    enumeration: &Enumeration<'_>,
) -> Result<usize, Refusal> {
    let anchor = |key: &str| {
        let Some(name) = arguments.get(key).and_then(Value::as_str) else {
            return Ok(None);
        };
        let found = enumeration
            .variants
            .iter()
            .position(|variant| *variant == name);
        found.map(Some).ok_or_else(|| {
            Refusal::new(
                "unknown-variant",
                format!("{key}: `{}` has no variant `{name}`", enumeration.name()),
            )
            .with(json!({"variants": enumeration.variants}))
        })
    };
    match (anchor("after")?, anchor("before")?) {
        (Some(_), Some(_)) => Err(Refusal::new(
            "bad-arguments",
            "give after or before, not both",
        )),
        (Some(after), None) => Ok(after + 1),
        (None, Some(before)) => Ok(before),
        (None, None) => Ok(enumeration.variants.len()),
    }
}

/// What a `match` needs for the new variant in one group of its arms.
struct Need<'m, 'a> {
    named: Named<'a>,
    /// The arm that takes the new variant already.
    covering: Option<&'m Arm<'a>>,
    /// The group's arms, with the index of the variant each names.
    arms: Vec<(usize, Option<usize>)>,
}

/// The patterns the new variant needs in `found`, one for each set of
/// variants around it.
fn needs<'m, 'a>(found: &'m Match<'a>, variants: &[&str]) -> Vec<Need<'m, 'a>> {
    let mut needs: BTreeMap<String, Need<'m, 'a>> = BTreeMap::new();
    for (index, arm) in found.arms.iter().enumerate() {
        for named in arm.pattern.named() {
            let declared = variants.iter().position(|variant| *variant == named.name);
            let need = needs.entry(named.shape.key()).or_insert_with(|| Need {
                covering: found
                    .arms
                    .iter()
                    .find(|arm| arm.pattern.covers(&named.shape)),
                arms: Vec::new(),
                named: Named {
                    alone: true,
                    ..named
                },
            });
            need.arms.push((index, declared));
        }
    }
    // One arm of the group that also tells apart what is beside the variant
    // is enough to need one for each such value.
    for arm in &found.arms {
        for named in arm.pattern.named() {
            if let Some(need) = needs.get_mut(&named.shape.key()) {
                need.named.alone &= named.alone;
            }
        }
    }
    needs.into_values().collect()
}

pub(crate) fn add_variant_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let type_name = string_arg(arguments, "type")?;
    let variant = NewVariant::parse(string_arg(arguments, "variant")?)?;
    let policy = policy_argument(arguments)?;
    let bind = binders(arguments, &variant)?;
    let default = match arguments.get("default") {
        None => None,
        Some(_) => Some(Written::parse(
            "default",
            string_arg(arguments, "default")?,
        )?),
    };
    let selected = parse_sites("sites", arguments.get("sites"))?;

    with_program(root, |program, analysis, timing| {
        let enumeration = Enumeration::find(analysis, type_name)?;
        let name = enumeration.name().to_owned();
        let new = format!("{name}.{}", variant.name);
        if enumeration.variants.contains(&variant.name.as_str()) {
            return Err(Refusal::new(
                "name-taken",
                format!("`{name}` already has a variant `{}`", variant.name),
            ));
        }
        let at = declared_position(arguments, &enumeration)?;
        let home = Home {
            items: &enumeration.items,
            info: enumeration.info,
            open: false,
        };
        let mut localised = default
            .map(|default| without_own_module(home, default))
            .transpose()?
            .map(|default| Default::new(default).binding(bind.clone()));

        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let declared = list_of(
            enumeration.info.text(),
            enumeration.node,
            SyntaxKind::Variant,
        )
        .ok_or_else(|| Refusal::new("no-tree", "the enum's variants have no braces"))?;
        edits
            .entry(enumeration.info.file)
            .or_default()
            .extend(declared.insert(at, &variant.text));

        let mut decisions = Vec::new();
        let mut review = Vec::new();
        let mut probes = Vec::new();
        let mut matched = vec![0usize; selected.len()];
        let (mut arms, mut chosen_arms, mut covered) = (0usize, 0usize, 0usize);
        let mut unchecked = Vec::new();
        let mut left = Vec::new();
        for found in &enumeration.matches {
            let items = enclosing_items(found.node);
            let mut chosen = None;
            for (index, (selector, value)) in selected.iter().enumerate() {
                if selector.selects(found.info, &items) {
                    matched[index] += 1;
                    chosen = Some(value);
                }
            }
            let needed = needs(found, &enumeration.variants);
            if !Enumeration::changes(policy, found) {
                // One whose arms take the new variant still compiles.
                if found.unknown || needed.iter().any(|need| need.covering.is_none()) {
                    left.push(found);
                }
                if !found.unknown && needed.iter().any(|need| need.covering.is_none()) {
                    unchecked.push(found);
                }
                continue;
            }
            let list = list_of(found.info.text(), found.node, SyntaxKind::MatchArm)
                .ok_or_else(|| Refusal::new("no-tree", "a match has no braces"))?;
            for need in needed {
                let shown = need.named.shape.written(&variant.name);
                let last = need.arms.last().map_or(0, |(index, _)| index + 1);
                // In declaration order where the arms follow it, and before
                // an arm that would take the variant.
                let position = match need.covering {
                    Some(covering) => found
                        .arms
                        .iter()
                        .position(|arm| arm.node == covering.node)
                        .unwrap_or(last),
                    None => {
                        let order = need
                            .arms
                            .iter()
                            .map(|(_, declared)| *declared)
                            .collect::<Option<Vec<_>>>();
                        match order {
                            Some(order) if order.is_sorted() => {
                                match order.partition_point(|index| *index < at) {
                                    0 => need.arms[0].0,
                                    before => need.arms[before - 1].0 + 1,
                                }
                            }
                            _ => last,
                        }
                    }
                };
                // `P.Two(E.A, x)` before an arm for `P.Two(_, E.New)`.
                let partial = found.arms[..position]
                    .iter()
                    .filter(|arm| arm.pattern.overlaps(&need.named.shape))
                    .filter_map(|arm| child_nodes(arm.node).next())
                    .map(|taking| {
                        format!(
                            "{}: some `{shown}` take its `{}` arm",
                            found.label(),
                            first_line(code(taking))
                        )
                    })
                    .collect::<Vec<_>>();
                if let (Some(covering), None) = (need.covering, chosen) {
                    review.extend(partial);
                    covered += 1;
                    let taking = child_nodes(covering.node).next().map_or("_", code);
                    review.push(format!(
                        "{}: `{shown}` takes its `{taking}` arm",
                        found.label()
                    ));
                    continue;
                }
                if chosen.is_none() && !need.named.alone {
                    decisions.push(found.decision(format!(
                        "its arms tell apart the other values around `{shown}` too; a value given for this match makes one arm for all of them"
                    )));
                    continue;
                }
                let beside = list
                    .elements
                    .first()
                    .map_or(found.node.text_range().start, |element| element.start);
                let (value, written) = match (chosen, &mut localised) {
                    (Some(value), _) => {
                        chosen_arms += 1;
                        (Localised::verbatim(&value.text), value)
                    }
                    (None, Some(default)) => {
                        match default.at(home, found.info, found.node.text_range().start) {
                            Ok(value) => (value, &default.written),
                            Err(reason) => {
                                decisions.push(found.decision(reason));
                                continue;
                            }
                        }
                    }
                    (None, None) => {
                        decisions.push(found.decision(format!("what `{shown}` gives here")));
                        continue;
                    }
                };
                let value = value.laid_out(found.info.text(), beside);
                let pattern = need.named.shape.written(&variant.pattern(&bind, written));
                let arm = format!("{pattern} => {}", value.text);
                let inserted = list.insert(position, &arm);
                for edit in &inserted {
                    let Some(start) = edit.text.find(&arm) else {
                        continue;
                    };
                    for (offset, len, id) in &value.names {
                        // As for a field's default: a use of a module or a
                        // constant is not recorded.
                        if matches!(id.kind, "function" | "struct") {
                            probes.push(crate::edits::Probe {
                                file: found.info.file,
                                edit_start: edit.start,
                                offset: (start + pattern.len() + 4 + offset) as u32,
                                len: *len as u32,
                                label: id.name.to_string(),
                                expect: Some(crate::edits::Expectation {
                                    target: ResolvedUseTarget::Definition(id.clone()),
                                    required: false,
                                }),
                            });
                        }
                    }
                }
                arms += 1;
                review.extend(partial);
                edits.entry(found.info.file).or_default().extend(inserted);
            }
        }
        if let Some(index) = matched.iter().position(|count| *count == 0) {
            let known = enumeration.matches.iter().map(Match::label).collect();
            return Err(Refusal::new(
                "no-such-site",
                format!(
                    "sites[{index}]: no match that names a variant of `{name}` is written in `{}`",
                    selected[index].0.written()
                ),
            )
            .with(json!({"matches": listed(known)})));
        }
        enumeration.check_policy(policy, &unchecked)?;
        if !decisions.is_empty() {
            let count = decisions.len();
            decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "this call does not say what the arm for `{new}` is at {}; give each a value with sites: [{{in, value}}], written as it is there{}; nothing was written",
                    counted(count, "place"),
                    if localised.is_none() { ", or all of them one with default" } else { "" }
                ),
            )
            .with(json!({"count": count, "sites": decisions})));
        }

        let comparing = enumeration.comparisons();
        let comparisons = comparing.len();
        review.extend(comparing);
        let measuring = layout_uses(&enumeration.items, &enumeration.id);
        let measured = measuring.len();
        review.extend(measuring);
        let unbuilt = format!("no existing code builds `{new}`");
        let mut behaviour = vec![match measured {
            0 => format!("{unbuilt}, so results stay the same until some does"),
            _ => format!("{unbuilt}; {}", layout_note(measured)),
        }];
        if covered > 0 {
            behaviour.push(format!(
                "once some does, {} it to an arm for all other values (see review); sites: [{{in, value}}] gives one its own arm instead",
                if covered == 1 { "1 match gives".to_owned() } else { format!("{covered} matches give") }
            ));
        }
        if comparisons > 0 {
            behaviour.push(format!(
                "{} with a variant of `{name}` will find `{new}` different (see review)",
                counted(comparisons, "comparison")
            ));
        }
        let module = &enumeration.info.logical;
        let linear = variant.payload().into_iter().find_map(|written| {
            Owned::of(&enumeration.items, module, written).linear(&enumeration.items)
        });
        if let Some(linear) = linear
            && !is_linear(enumeration.node)
        {
            behaviour.push(format!(
                "`{linear}` is linear, so a `{name}` is now linear too: every owner must consume it, not drop it"
            ));
        }
        behaviour.extend(enumeration.beyond());

        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.introduced = vec![crate::edits::Introduced {
            name: variant.name.clone(),
            scope: analysis
                .files
                .iter()
                .filter(|info| info.editable)
                .map(|info| (info.file, 0, info.text().len() as u32))
                .collect(),
            member: true,
        }];
        options.probes = probes;
        let changes = file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options);
        if diagnostics_of(&outcome).iter().any(|diagnostic| {
            ["E0201", "E0202", "E0706", "E0707"]
                .iter()
                .any(|code| diagnostic.contains(code))
        }) {
            return Err(Refusal::new(
                "needs-decision",
                "a name in a value or a payload type does not resolve where it was put; write default and the types as in the enum's own module, name the payload with bind, or give those matches a value with sites: [{in, value}]; nothing was written",
            )
            .with(json!({"newDiagnostics": diagnostics_of(&outcome)})));
        }
        let mut sites = json!({"arms": arms, "covered": covered, "review": review.len()});
        if chosen_arms > 0 {
            sites["selected"] = json!(chosen_arms);
        }
        let mut result = json!({
            "variant": new,
            "behaviour": behaviour,
            "behaviourChanged": false,
            "behaviourMayChange": measured > 0,
            "sites": sites,
        });
        finish(&mut result, review, &left, outcome?);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

/// The parts of a result both tools share.
fn finish(
    result: &mut Value,
    review: Vec<String>,
    left: &[&Match<'_>],
    outcome: Vec<(&'static str, Value)>,
) {
    if !review.is_empty() {
        result["review"] = listed(review);
    }
    if let Some(affected) = untouched(left) {
        result["possiblyAffected"] = affected;
    }
    for (key, value) in outcome.into_iter().filter(|(key, _)| *key != "probed") {
        result[key] = value;
    }
}

// --- remove-variant ----------------------------------------------------------------------

pub(crate) fn remove_variant_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "variant")?;
    let policy = policy_argument(arguments)?;
    with_program(root, |program, analysis, timing| {
        let target = select_by_name(written, analysis)?;
        let ResolvedUseTarget::Variant { owner, index } = &target else {
            return Err(Refusal::new(
                "not-a-variant",
                format!("`{written}` is not a variant; write E.Variant"),
            ));
        };
        let enumeration = Enumeration::find(
            analysis,
            &format!("{}::{}", owner.module.trim_start_matches('\0'), owner.name),
        )?;
        let at = *index as usize;
        let variant = *enumeration
            .variants
            .get(at)
            .ok_or_else(|| Refusal::new("no-declaration-site", "the variant has no text"))?;
        let name = enumeration.name().to_owned();
        let gone = format!("{name}.{variant}");
        let references = collect_references(analysis, target.clone());

        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut own = BTreeSet::new();
        let mut review = Vec::new();
        let mut arms = 0usize;
        let mut left = Vec::new();
        for found in &enumeration.matches {
            let mut removed = Vec::new();
            for (position, arm) in found.arms.iter().enumerate() {
                let names = arm.pattern.named();
                let mut here = names
                    .iter()
                    .filter(|named| named.name == variant)
                    .peekable();
                if here.peek().is_some() {
                    removed.push(position);
                    own.extend(here.map(|named| (found.info.file, named.at)));
                }
            }
            if removed.is_empty() && !found.unknown {
                continue;
            }
            if !Enumeration::changes(policy, found) {
                left.push(found);
                continue;
            }
            let list = list_of(found.info.text(), found.node, SyntaxKind::MatchArm)
                .ok_or_else(|| Refusal::new("no-tree", "a match has no braces"))?;
            edits
                .entry(found.info.file)
                .or_default()
                .extend(list.remove_all(&removed));
            arms += removed.len();
            for position in &removed {
                let text = first_line(code(found.arms[*position].node));
                review.push(format!("{}: removed `{text}`", found.label()));
            }
        }

        let rows = |sites: Vec<(u32, u32, u32, &'static str)>| {
            let labels = sites
                .iter()
                .filter_map(|(file, start, _, role)| {
                    let info = analysis.file(*file)?;
                    let node = info.tree()?.token_at_offset(*start)?.parent();
                    Some(format!("{}: {role}", label(info, node)))
                })
                .collect();
            listed(labels)
        };
        let built = references
            .sites
            .iter()
            .chain(&references.aliased)
            .filter(|site| site.role == "construct")
            .map(|site| (site.file, site.start, site.end, site.role))
            .collect::<Vec<_>>();
        if !built.is_empty() {
            return Err(Refusal::new(
                "still-built",
                format!(
                    "`{gone}` is still used as a value in {}; change that first, in the same script if you like",
                    counted(built.len(), "place")
                ),
            )
            .with(rows(built)));
        }
        let unchecked = left
            .iter()
            .copied()
            .filter(|found| !found.unknown)
            .collect::<Vec<_>>();
        enumeration.check_policy(policy, &unchecked)?;
        let unverified = references
            .unverified
            .iter()
            .filter(|(file, start, ..)| {
                !own.contains(&(*file, *start)) && !enumeration.names_another(*file, *start)
            })
            .copied()
            .collect::<Vec<_>>();
        if !unverified.is_empty() && policy != "skip" {
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "the name `{variant}` has {} in code the compiler does not check, which may build this variant; pass unverified: \"skip\" to remove it anyway",
                    counted(unverified.len(), "other use")
                ),
            )
            .with(rows(unverified)));
        }
        let declared = list_of(
            enumeration.info.text(),
            enumeration.node,
            SyntaxKind::Variant,
        )
        .ok_or_else(|| Refusal::new("no-tree", "the enum's variants have no braces"))?;
        edits
            .entry(enumeration.info.file)
            .or_default()
            .extend(declared.remove(at));

        let measuring = layout_uses(&enumeration.items, &enumeration.id);
        let measured = measuring.len();
        review.extend(measuring);
        let never = format!(
            "nothing in this program builds `{gone}`, so the {} removed never ran",
            counted(arms, "arm")
        );
        let mut behaviour = vec![match measured {
            0 => format!("{never} and results stay the same"),
            _ => format!("{never}; {}", layout_note(measured)),
        }];
        if enumeration.variants.len() == 1 {
            behaviour.push(format!(
                "`{name}` has no variants left: it is still a type, but no value of it can be built"
            ));
        }
        let payload = child_nodes(enumeration.node)
            .filter(|child| child.kind() == SyntaxKind::Variant)
            .nth(at)
            .into_iter()
            .flat_map(child_nodes)
            .filter(|child| child.kind() == SyntaxKind::Type);
        let module = &enumeration.info.logical;
        let linear = payload.into_iter().find_map(|written| {
            Owned::of(&enumeration.items, module, written).linear(&enumeration.items)
        });
        if let Some(linear) = linear
            && !is_linear(enumeration.node)
        {
            behaviour.push(format!(
                "`{linear}` is linear, so without `{variant}` a `{name}` may be dropped instead of consumed, unless another variant holds a linear type"
            ));
        }
        behaviour.extend(enumeration.beyond());
        let options = crate::edits::ApplyOptions::from_arguments(arguments, false);
        let changes = file_changes(analysis, edits);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let mut result = json!({
            "variant": gone,
            "behaviour": behaviour,
            "behaviourChanged": false,
            "behaviourMayChange": measured > 0,
            "sites": {"arms": arms, "review": review.len()},
        });
        if !unverified.is_empty() {
            result["unverified"] = rows(unverified);
        }
        finish(&mut result, review, &left, outcome);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
