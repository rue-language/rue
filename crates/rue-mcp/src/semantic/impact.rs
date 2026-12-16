//! `impact`: what a change to a declaration would touch, in one call.
//!
//! For each name: its source, and its uses by what they do with it (a
//! struct's literals, a field's writers, a function's callers), one source
//! line each, with the tests that reach it. Everything comes from the
//! analysis the other tools share; nothing is checked again.

use super::db::{Catalog, Decl};
use super::fields::{Structure, counted};
use super::paths::{Head, Paths, names_given};
use super::writes::Writes;
use super::*;
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;
use std::collections::VecDeque;

/// Names one call takes.
const NAMES: usize = 20;
/// Declarations one name may mean before it has to be qualified.
const MEANT: usize = 4;
/// Rows of each group, unless `limit` says.
const ROWS: usize = 8;
/// The most rows `limit` may ask for.
const MOST_ROWS: usize = 200;
/// Bytes of rows and source in one result.
const ROOM: usize = 20_000;
/// Bytes of one declaration's source: less when several names share a call.
const SOURCE: usize = 1_200;
const SOURCE_OF_MANY: usize = 500;
/// Characters of a source line a row quotes.
const LINE: usize = 100;
/// Fields, variants, methods or callees listed.
const MEMBERS: usize = 40;
/// Places given for the rows that are on the same line of source as another.
const ALIKE: usize = 3;

/// What a use does with the declaration: the groups of a result, in the order
/// they are shown.
pub(crate) const ROLES: &[&str] = &[
    "literals",
    "builds",
    "matches",
    "patterns",
    "writes",
    "reads",
    "inits",
    "callers",
    "values",
    "uses",
    "takes",
    "returns",
    "holds",
    "members",
    "mentions",
    "unverified",
    "tests",
];

/// Groups that only their counts stand for until `role` asks for them: the
/// table of fields or variants has them one by one.
const COUNTED: &[&str] = &["reads", "inits", "builds", "patterns"];

/// One use.
struct Row<'a> {
    info: &'a FileInfo,
    at: u32,
    role: &'static str,
    note: Option<String>,
}

/// The uses of one declaration, at most one row per place and role.
#[derive(Default)]
struct Found<'a> {
    rows: BTreeMap<(&'static str, u32, u32), Row<'a>>,
    /// Constants that are other names for it.
    names: Vec<String>,
}

impl<'a> Found<'a> {
    fn add(&mut self, info: &'a FileInfo, at: u32, role: &'static str, note: Option<String>) {
        self.rows.entry((role, info.file, at)).or_insert(Row {
            info,
            at,
            role,
            note,
        });
    }
}

/// What every name of a call is looked up in.
struct Program<'a> {
    analysis: &'a Analysis,
    catalog: Catalog,
    paths: Paths<'a>,
    /// Every written path to a module-level declaration, by that declaration.
    written: HashMap<&'a ResolvedDefinitionId, Vec<Written<'a>>>,
    by_place: HashMap<(u32, u32), Vec<&'a Site>>,
    writes: Writes<'a>,
    /// Each file's checked bodies by start, with their owners.
    bodies: HashMap<u32, Vec<(u32, u32, &'a ResolvedDefinitionId)>>,
    /// Who calls each function, or names it as a value.
    callers: HashMap<&'a ResolvedDefinitionId, BTreeSet<&'a ResolvedDefinitionId>>,
}

#[derive(Clone, Copy)]
struct Written<'a> {
    info: &'a FileInfo,
    token: SyntaxToken<'a>,
    checked: bool,
}

impl<'a> Program<'a> {
    fn new(analysis: &'a Analysis) -> Self {
        let paths = Paths::new(analysis);
        let mut written: HashMap<_, Vec<Written<'a>>> = HashMap::new();
        for found in paths.uses() {
            if let Some((declared, token)) = found.end {
                written.entry(&declared.id).or_default().push(Written {
                    info: found.info,
                    token,
                    checked: found.checked,
                });
            }
            // A module binding is used by what is reached through it.
            if let Head::Name(declared) = found.head
                && found.end.is_none_or(|(end, _)| end.id != declared.id)
            {
                written.entry(&declared.id).or_default().push(Written {
                    info: found.info,
                    token: found.first,
                    checked: found.checked,
                });
            }
        }
        let mut by_place: HashMap<(u32, u32), Vec<&Site>> = HashMap::new();
        for site in &analysis.sites {
            by_place
                .entry((site.file, site.start))
                .or_default()
                .push(site);
        }
        let mut bodies: HashMap<u32, Vec<_>> = HashMap::new();
        for body in &analysis.resolved.bodies {
            if let Some(owner) = &body.owner {
                let of_file = bodies.entry(body.file).or_default();
                of_file.push((body.start, body.end, owner));
            }
        }
        for of_file in bodies.values_mut() {
            of_file.sort();
            of_file.dedup();
        }
        let mut program = Self {
            analysis,
            catalog: Catalog::build(analysis),
            paths,
            written,
            by_place,
            writes: Writes::new(analysis),
            bodies,
            callers: HashMap::new(),
        };
        let mut callers: HashMap<_, BTreeSet<_>> = HashMap::new();
        for site in &analysis.sites {
            if let ResolvedUseTarget::Definition(id) = &site.target
                && matches!(site.role, "call" | "fnref")
                && let Some(owner) = program.owner(site.file, site.start)
            {
                callers.entry(id).or_default().insert(owner);
            }
        }
        program.callers = callers;
        program
    }

    /// The function or test whose checked body holds `at`.
    fn owner(&self, file: u32, at: u32) -> Option<&'a ResolvedDefinitionId> {
        let bodies = self.bodies.get(&file)?;
        let after = bodies.partition_point(|(start, ..)| *start <= at);
        bodies[..after]
            .iter()
            .rev()
            .find(|(_, end, _)| at < *end)
            .map(|(.., owner)| *owner)
    }

    /// The tests that reach one of `from` through calls the compiler
    /// resolved, those that do so in the fewest steps first.
    fn tests(&self, from: BTreeSet<&'a ResolvedDefinitionId>) -> Vec<String> {
        let mut seen = from.clone();
        let mut queue = from.into_iter().collect::<VecDeque<_>>();
        let mut tests = Vec::new();
        while let Some(id) = queue.pop_front() {
            if id.kind == "test" {
                let module = id.module.trim_start_matches('\0');
                tests.push(format!("{module}::test {}", id.name));
                continue;
            }
            for caller in self.callers.get(id).into_iter().flatten() {
                if seen.insert(caller) {
                    queue.push_back(caller);
                }
            }
        }
        tests
    }

    /// The uses of `target`.
    fn uses(&self, target: &'a ResolvedUseTarget) -> Found<'a> {
        let mut found = Found::default();
        match target {
            ResolvedUseTarget::Definition(id) if id.owner.is_none() => {
                self.by_path(id, &mut found);
            }
            ResolvedUseTarget::Definition(_)
            | ResolvedUseTarget::Field { .. }
            | ResolvedUseTarget::Variant { .. } => self.by_target(target, &mut found),
            ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. } => {}
        }
        found
    }

    /// Those of a module-level declaration, which its name and the constants
    /// that are other names for it lead to.
    fn by_path(&self, id: &'a ResolvedDefinitionId, found: &mut Found<'a>) {
        let structure = (id.kind == "struct")
            .then(|| Structure::of(self.analysis, id.clone()).ok())
            .flatten();
        if let Some(structure) = &structure {
            for place in structure.literals.iter().chain(&structure.patterns) {
                let literal = place.node.kind() == SyntaxKind::StructLit;
                let copied = structure.copied(&self.by_place, place).filter(|_| literal);
                let note = copied
                    .map(|copied| {
                        let fields = counted(copied.reads.len(), "field");
                        format!("copies {fields} of {}", copied.base)
                    })
                    .or_else(|| (!place.analysed).then(|| UNCHECKED.to_owned()));
                let role = if literal { "literals" } else { "patterns" };
                found.add(place.info, place.start(), role, note);
            }
        }
        self.by_self(id, found);
        let mut seen = BTreeSet::from([id]);
        let mut queue = VecDeque::from([id]);
        while let Some(named) = queue.pop_front() {
            for use_ in self.written.get(named).into_iter().flatten() {
                if let Some(alias) = self.renamed(use_) {
                    if seen.insert(alias) {
                        let decl = self
                            .catalog
                            .of_target(&ResolvedUseTarget::Definition(alias.clone()));
                        found
                            .names
                            .extend(decl.map(|decl| self.catalog.handle(decl)));
                        queue.push_back(alias);
                    }
                    continue;
                }
                let Some(role) = role_of(id.kind, use_.token, use_.info) else {
                    continue;
                };
                // Those came with the structure, `Self { .. }` included.
                if structure.is_some() && matches!(role, "literals" | "patterns") {
                    continue;
                }
                let note = (!use_.checked).then(|| UNCHECKED.to_owned());
                found.add(use_.info, use_.token.text_range().start, role, note);
            }
        }
        if id.kind == "enum" {
            self.matches(id, found);
        }
    }

    /// What the type `id` is written `Self` for, but for literals and
    /// patterns.
    fn by_self(&self, id: &ResolvedDefinitionId, found: &mut Found<'a>) {
        if !matches!(id.kind, "struct" | "enum") {
            return;
        }
        let items = &self.paths.items;
        let Some(declaration) = items.declaration(id) else {
            return;
        };
        let file = declaration
            .location
            .and_then(|(file, ..)| self.analysis.file(file));
        let (Some(node), Some(info)) = (items.node(declaration), file) else {
            return;
        };
        for token in node.tokens() {
            let nearest =
                std::iter::successors(Some(token.parent()), |node| node.parent()).find(|node| {
                    matches!(
                        node.kind(),
                        SyntaxKind::Struct | SyntaxKind::Enum | SyntaxKind::TypeLit
                    )
                });
            if token.kind() != TokenKind::SelfType || nearest != Some(node) {
                continue;
            }
            let role = role_of(id.kind, token, info)
                .filter(|role| !matches!(*role, "literals" | "patterns"));
            let checked = fields::is_analysed(self.analysis, info, token.parent())
                || matches!(role, Some("takes" | "returns" | "holds"));
            if let Some(role) = role {
                let note = (!checked).then(|| UNCHECKED.to_owned());
                found.add(info, token.text_range().start, role, note);
            }
        }
    }

    /// The uses of a member of a type that a function builds: the compiler
    /// records none, so those of its name that it resolved to nothing else.
    fn by_name(&self, member: SyntaxNode<'a>) -> Found<'a> {
        let mut found = Found::default();
        let Some(name) = direct_tokens(member).find(is_ident) else {
            return found;
        };
        for info in self.analysis.files.iter().filter(|info| info.editable) {
            let Some(tree) = info.tree() else { continue };
            for token in tree.root().tokens() {
                if !is_ident(&token) || token.text() != name.text() {
                    continue;
                }
                let at = token.text_range().start;
                let is = |token: Option<SyntaxToken<'_>>, kind: TokenKind| {
                    token.is_some_and(|token| token.kind() == kind)
                };
                let called = is(next_token(tree, token), TokenKind::LParen);
                let reached = is(previous_token(tree, token), TokenKind::Dot);
                let given = token.parent().kind() == SyntaxKind::FieldInit;
                let possible = match member.kind() {
                    SyntaxKind::Method => reached && called,
                    _ => reached && !called || given,
                };
                let resolved = self.by_place.get(&(info.file, at));
                if possible && !resolved.is_some_and(|sites| sites.iter().any(|site| site.exact)) {
                    found.add(info, at, "unverified", None);
                }
            }
        }
        found
    }

    /// The constant that `use_` is the whole value of: another name for what
    /// it names.
    fn renamed(&self, use_: &Written<'a>) -> Option<&'a ResolvedDefinitionId> {
        let end = use_.token.text_range().end;
        let constant = std::iter::successors(Some(use_.token.parent()), |node| node.parent())
            .find(|node| node.kind() == SyntaxKind::Const)?;
        let value = child_nodes(constant).last()?;
        if fields::path_of(value).is_none() || value.text_range().end != end {
            return None;
        }
        let name = direct_tokens(constant).find(is_ident)?;
        let declared = self.paths.items.get(&use_.info.logical, name.text())?;
        (declared.id.kind == "const").then_some(&declared.id)
    }

    /// The matches on the enum `id`: those with an arm for a variant of it.
    fn matches(&self, id: &ResolvedDefinitionId, found: &mut Found<'a>) {
        for site in &self.analysis.sites {
            let ResolvedUseTarget::Variant { owner, .. } = &site.target else {
                continue;
            };
            let Some(info) = self.analysis.file(site.file).filter(|_| owner == id) else {
                continue;
            };
            match site.role {
                "construct" => found.add(info, site.start, "builds", None),
                "pattern" => {
                    let token = info
                        .tree()
                        .and_then(|tree| tree.token_at_offset(site.start));
                    let whole = token.and_then(|token| {
                        std::iter::successors(Some(token.parent()), |node| node.parent())
                            .find(|node| node.kind() == SyntaxKind::Match)
                    });
                    if let Some(whole) = whole {
                        let note = rest_arm(whole).then(|| "has an arm for the rest".to_owned());
                        found.add(info, whole.text_range().start, "matches", note);
                    }
                }
                _ => {}
            }
        }
    }

    /// Those of a member, which only the compiler can tell apart, and the
    /// names that may be it in code it did not check.
    fn by_target(&self, target: &'a ResolvedUseTarget, found: &mut Found<'a>) {
        let references = collect_references(self.analysis, target.clone());
        for site in references.sites.iter().chain(&references.aliased) {
            let role = match (site.role, target) {
                ("call", _) => "callers",
                ("fnref", _) => "values",
                ("read", _) => "reads",
                ("write", _) => "writes",
                ("init", _) => "inits",
                ("construct", _) => "builds",
                ("pattern", ResolvedUseTarget::Variant { .. }) => "matches",
                ("pattern", _) => "patterns",
                _ => "mentions",
            };
            let Some(info) = self.analysis.file(site.file).filter(|info| !info.is_std) else {
                continue;
            };
            let written = self.writes.of(site);
            if let Some(written) = written {
                let note = written.note().map(str::to_owned);
                found.add(info, site.start, "writes", note);
            }
            if written.is_none_or(|written| written.reads()) {
                found.add(info, site.start, role, None);
            }
        }
        for (file, start, _, reason) in &references.unverified {
            if let Some(info) = self.analysis.file(*file) {
                let role = if *reason == "pattern" {
                    "patterns"
                } else {
                    "unverified"
                };
                found.add(info, *start, role, None);
            }
        }
    }

    /// How often each field or variant is used: what a type's result has in
    /// place of every read.
    fn members(&self, id: &ResolvedDefinitionId) -> Option<(&'static str, Value)> {
        let (key, kinds): (_, &[(&str, &str)]) = match id.kind {
            "struct" => ("fields", &[("read", "read"), ("write", "write")]),
            "enum" => ("variants", &[("construct", "build"), ("pattern", "arm")]),
            _ => return None,
        };
        let mut counts: BTreeMap<u32, Vec<usize>> = BTreeMap::new();
        for site in &self.analysis.sites {
            let (ResolvedUseTarget::Field { owner, index }
            | ResolvedUseTarget::Variant { owner, index }) = &site.target
            else {
                continue;
            };
            if owner != id {
                continue;
            }
            let written = self.writes.of(site);
            let read = written.is_none_or(|written| written.reads());
            for (kind, (role, _)) in kinds.iter().enumerate() {
                if *role == site.role && read || *role == "write" && written.is_some() {
                    counts.entry(*index).or_insert_with(|| vec![0; kinds.len()])[kind] += 1;
                }
            }
        }
        let mut table = Map::new();
        for decl in &self.catalog.decls {
            let (ResolvedUseTarget::Field { owner, index }
            | ResolvedUseTarget::Variant { owner, index }) = &decl.target
            else {
                continue;
            };
            if owner != id {
                continue;
            }
            if table.len() == MEMBERS {
                table.insert("..".into(), json!("more: name one as T.member"));
                break;
            }
            let used = counts.get(index).map_or_else(String::new, |counts| {
                let parts = counts.iter().zip(kinds).filter(|(count, _)| **count > 0);
                parts
                    .map(|(count, (_, name))| counted(*count, name))
                    .collect::<Vec<_>>()
                    .join(", ")
            });
            table.insert(decl.name.clone(), json!(used));
        }
        Some((key, json!(table)))
    }

    /// What `decl` is, what it holds or calls, and its source.
    fn describe(&self, decl: &Decl, most: usize, room: &mut usize) -> Map<String, Value> {
        let mut entry = Map::new();
        entry.insert("kind".into(), json!(decl.kind));
        let Some(info) = self.analysis.file(decl.file) else {
            return entry;
        };
        entry.insert("at".into(), json!(at(info, decl.start)));
        source(&mut entry, info, decl.extent..decl.end, most, room);
        let ResolvedUseTarget::Definition(id) = &decl.target else {
            return entry;
        };
        if let Some((key, table)) = self.members(id) {
            entry.insert(key.into(), table);
            let methods = self.catalog.decls.iter().filter(|other| {
                matches!(other.kind, "method" | "assoc")
                    && other.module == decl.module
                    && other.owner.as_deref() == Some(&*decl.name)
            });
            let methods = methods.map(|method| method.name.clone()).collect();
            insert_names(&mut entry, "methods", methods);
        }
        if matches!(decl.kind, "fn" | "method" | "assoc") {
            let called = self
                .analysis
                .sites
                .iter()
                .filter(|site| {
                    site.file == decl.file
                        && decl.start <= site.start
                        && site.end <= decl.end
                        && matches!(site.role, "call" | "fnref")
                })
                .filter_map(|site| self.catalog.of_target(&site.target))
                .filter(|callee| !callee.std)
                .map(|callee| self.catalog.handle(callee))
                .collect::<BTreeSet<_>>();
            insert_names(&mut entry, "calls", called.into_iter().collect());
        }
        entry
    }
}

/// A use the compiler did not check, in a generic function nothing calls or
/// one with errors.
const UNCHECKED: &str = "not checked";

/// Said of a member of a type that a function builds.
const BUILT: &str = "a function builds its type, and the compiler records no uses of such members: unverified has those of its name that are nothing else's";

fn insert_names(entry: &mut Map<String, Value>, key: &str, names: Vec<String>) {
    if names.is_empty() {
        return;
    }
    let more = names.len().saturating_sub(MEMBERS);
    let mut shown = names.into_iter().take(MEMBERS).collect::<Vec<_>>();
    if more > 0 {
        shown.push(format!("{more} more"));
    }
    entry.insert(key.into(), json!(shown));
}

/// Whether a match has an arm that takes whatever the others leave.
fn rest_arm(whole: SyntaxNode<'_>) -> bool {
    child_nodes(whole)
        .filter(|child| child.kind() == SyntaxKind::MatchArm)
        .filter_map(|arm| child_nodes(arm).next())
        .any(|pattern| {
            let text = fields::code(pattern);
            text.chars().all(|ch| ch.is_alphanumeric() || ch == '_')
                && !text.starts_with(|ch: char| ch.is_ascii_digit())
                && !matches!(text, "true" | "false")
        })
}

/// What the path that ends in `token`, which names a `kind`, is written for.
/// `None` for the enum of a variant, which is the variant's use.
fn role_of(kind: &str, token: SyntaxToken<'_>, info: &FileInfo) -> Option<&'static str> {
    let tree = info.tree()?;
    let next = next_token(tree, token);
    let next_is = |kind: TokenKind| next.is_some_and(|next| next.kind() == kind);
    let around = || std::iter::successors(Some(token.parent()), |node| node.parent());
    match kind {
        "function" => {
            return Some(if next_is(TokenKind::LParen) {
                "callers"
            } else {
                "values"
            });
        }
        "struct" | "enum" => {}
        _ => return Some("uses"),
    }
    // In a type: whose it is. A body's own types are of no interest to callers.
    let written = around().take_while(|node| node.kind() != SyntaxKind::Block);
    let outer = written
        .skip_while(|node| node.kind() != SyntaxKind::Type)
        .find(|node| node.kind() != SyntaxKind::Type);
    if let Some(outer) = outer {
        return Some(match outer.kind() {
            SyntaxKind::Param => "takes",
            SyntaxKind::Field | SyntaxKind::Variant => "holds",
            SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::ExternFn => "returns",
            _ => "mentions",
        });
    }
    if next_is(TokenKind::LBrace)
        && let Some(node) = around().find(|node| {
            matches!(
                node.kind(),
                SyntaxKind::StructLit | SyntaxKind::StructPattern
            )
        })
        && child_nodes(node).all(|child| child.text_range().start != token.text_range().start)
    {
        return Some(if node.kind() == SyntaxKind::StructLit {
            "literals"
        } else {
            "patterns"
        });
    }
    if next_is(TokenKind::Dot) {
        return (kind == "struct").then_some("members");
    }
    Some("mentions")
}

/// `path:line`.
fn at(info: &FileInfo, offset: u32) -> String {
    format!("{}:{}", info.path, info.line_col(offset).0)
}

/// Give `entry` the source of what is at `range`.
fn source(
    entry: &mut Map<String, Value>,
    info: &FileInfo,
    range: std::ops::Range<u32>,
    most: usize,
    room: &mut usize,
) {
    let source = &info.text()[range.start as usize..range.end as usize];
    let kept = db::whole_lines(source, most.min(*room));
    *room -= kept;
    entry.insert("source".into(), json!(&source[..kept]));
    if kept < source.len() {
        let (first, _) = info.line_col(range.start + kept as u32);
        let (last, _) = info.line_col(range.end);
        entry.insert(
            "sourceMore".into(),
            json!(format!("lines {first} to {last}: show")),
        );
    }
}

/// A row as a result shows it: where it is, the line it is on, and where the
/// others on the same text are.
struct Line<'a> {
    path: &'a str,
    line: u32,
    item: String,
    text: String,
    /// Uses on this line.
    times: usize,
    /// All uses that it stands for.
    uses: usize,
    alike: Vec<String>,
}

impl<'a> Line<'a> {
    fn of(row: &Row<'a>) -> Self {
        let (line, column) = row.info.line_col(row.at);
        let token = row
            .info
            .tree()
            .and_then(|tree| tree.token_at_offset(row.at));
        let item = token.and_then(|token| enclosing_items(token.parent()).pop());
        let mut text = row.info.line_quoted(line, column, LINE);
        if let Some(note) = &row.note {
            text.push_str(&format!(" [{note}]"));
        }
        Self {
            path: &row.info.path,
            line,
            item: item.unwrap_or_default(),
            text,
            times: 1,
            uses: 1,
            alike: Vec::new(),
        }
    }

    /// Where it is, as far as that differs from `first`.
    fn place(&self, first: Option<&Self>) -> String {
        let path = match first {
            Some(first) if first.path == self.path => "",
            _ => self.path,
        };
        if self.item.is_empty() || first.is_some_and(|first| first.item == self.item) {
            format!("{path}:{}", self.line)
        } else {
            format!("{path}:{} {}", self.line, self.item)
        }
    }

    fn shown(&self) -> String {
        let mut shown = format!("{}: {}", self.place(None), self.text);
        if self.times > 1 {
            shown.push_str(&format!(" ({} times)", self.times));
        }
        if !self.alike.is_empty() {
            let places = &self.alike[..self.alike.len().min(ALIKE)];
            shown.push_str(&format!(" (also {}", places.join(", ")));
            if self.alike.len() > ALIKE {
                shown.push_str(&format!(" and {} more", self.alike.len() - ALIKE));
            }
            shown.push(')');
        }
        shown
    }
}

/// `rows` as far as `limit` and `room` go: from `offset` one by one, or with
/// no offset one for all those on the same text.
fn group(rows: &[&Row<'_>], offset: Option<usize>, limit: usize, room: &mut usize) -> Value {
    let files = rows
        .iter()
        .map(|row| row.info.file)
        .collect::<BTreeSet<_>>();
    let mut lines: Vec<Line<'_>> = Vec::new();
    match offset {
        Some(offset) => lines.extend(
            rows.iter()
                .skip(offset)
                .take(limit)
                .map(|row| Line::of(row)),
        ),
        None => {
            let mut known = HashMap::new();
            for row in rows {
                let line = Line::of(row);
                match known.get(&line.text) {
                    Some(index) => {
                        let first: &mut Line<'_> = &mut lines[*index];
                        let place = line.place(Some(first));
                        first.uses += 1;
                        if (first.path, first.line) == (line.path, line.line) {
                            first.times += 1;
                        } else if first.alike.last() != Some(&place) {
                            first.alike.push(place);
                        }
                    }
                    None => {
                        known.insert(line.text.clone(), lines.len());
                        lines.push(line);
                    }
                }
            }
        }
    }
    let mut shown = Vec::new();
    let mut covered = 0;
    for line in lines.into_iter().take(limit) {
        let written = line.shown();
        if written.len() > *room {
            *room = 0;
            break;
        }
        *room -= written.len();
        covered += line.uses;
        shown.push(written);
    }
    let start = offset.unwrap_or(0);
    let left = rows.len().saturating_sub(start + covered);
    let mut value = json!({"count": rows.len(), "files": files.len(), "rows": shown});
    if left > 0 {
        value["more"] = json!(left);
        if offset.is_some() {
            value["next"] = json!(start + covered);
        }
    }
    value
}

/// What a name stands for.
enum Meant<'a> {
    Declared(ResolvedUseTarget),
    /// Another name for a type whose own entry is in the same result.
    Same(ResolvedUseTarget, ResolvedUseTarget),
    /// A method or field of a type that a function builds, and its name.
    Built(&'a FileInfo, SyntaxNode<'a>, String),
}

/// What `name` means as `F.member` of a type that the function `F` builds.
fn built<'a>(analysis: &'a Analysis, name: &str) -> Vec<Meant<'a>> {
    let (module, rest) = match name.rsplit_once(".rue::") {
        Some((module, rest)) => (Some(format!("{module}.rue")), rest),
        None => (None, name),
    };
    let Some((owner, member)) = rest.rsplit_once('.') else {
        return Vec::new();
    };
    let found = extract::built_members(analysis, module.as_deref(), owner, member);
    let several = found.len() > 1;
    found
        .into_iter()
        .map(|(info, node)| {
            let name = match several {
                true => format!("{}::{rest}", info.path),
                false => rest.to_owned(),
            };
            Meant::Built(info, node, name)
        })
        .collect()
}

/// A count argument from 0 to `most`.
fn number(
    arguments: &Map<String, Value>,
    key: &str,
    default: usize,
    least: usize,
) -> Result<usize, Refusal> {
    match arguments.get(key) {
        None => Ok(default),
        Some(value) => value
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .filter(|value| *value >= least)
            .ok_or_else(|| {
                Refusal::new(
                    "bad-arguments",
                    format!("{key} must be a whole number from {least}"),
                )
            }),
    }
}

pub(crate) fn impact_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let names = names_given(arguments, "name")?;
    if names.len() > NAMES {
        return Err(Refusal::new(
            "bad-arguments",
            format!("{} names; a call takes {NAMES}", names.len()),
        ));
    }
    if let Some(name) = names.iter().find(|name| name.contains(['*', '?'])) {
        return Err(Refusal::new(
            "bad-arguments",
            format!("`{name}` is a pattern; list the names it stands for with outline first"),
        ));
    }
    let role = match arguments.get("role").and_then(Value::as_str) {
        None => None,
        Some(wanted) => Some(*ROLES.iter().find(|role| **role == wanted).ok_or_else(|| {
            Refusal::new(
                "bad-arguments",
                format!("role must be one of {}, not `{wanted}`", ROLES.join(", ")),
            )
        })?),
    };
    let offset = number(arguments, "offset", 0, 0)?;
    if offset > 0 && role.is_none() {
        return Err(Refusal::new(
            "bad-arguments",
            "offset pages one group: say which with role",
        ));
    }
    let default = if role.is_some() { 5 * ROWS } else { ROWS };
    let limit = number(arguments, "limit", default, 1)?.min(MOST_ROWS);
    with_program(root, |_, analysis, timing| {
        let mut refusals = Vec::new();
        let mut targets: Vec<ResolvedUseTarget> = Vec::new();
        let mut members = Vec::new();
        for name in &names {
            // Reading changes nothing, so a name that means a few things is
            // answered for each.
            let mut meant = named_candidates(name, analysis);
            meant.retain(|target| analysis.declaration_names.contains_key(target));
            if meant.is_empty() {
                let found = built(analysis, name);
                if (1..=MEANT).contains(&found.len()) {
                    members.extend(found);
                    continue;
                }
            }
            if !(1..=MEANT).contains(&meant.len()) {
                let refusal = match select_by_name(name, analysis) {
                    Err(refusal) => refusal,
                    Ok(_) => Refusal::new(
                        "no-declaration-site",
                        format!("`{name}` has no text the tools can address"),
                    ),
                };
                refusals.push((*name, refusal));
                continue;
            }
            for target in meant {
                if !targets.contains(&target) {
                    targets.push(target);
                }
            }
        }
        // Another name for a type beside that type says the same again.
        let items = fields::Items::new(analysis);
        let same = |target: &ResolvedUseTarget| {
            let ResolvedUseTarget::Definition(id) = target else {
                return None;
            };
            let declaration = items.declaration(id).filter(|_| id.kind == "const")?;
            let named = ["struct", "enum"]
                .iter()
                .find_map(|kind| items.nominal(declaration, kind))?;
            Some(ResolvedUseTarget::Definition(named.clone()))
        };
        let meant = targets
            .iter()
            .map(|target| match same(target) {
                Some(named) if targets.contains(&named) => Meant::Same(target.clone(), named),
                _ => Meant::Declared(target.clone()),
            })
            .chain(members)
            .collect::<Vec<_>>();
        if meant.is_empty() && refusals.len() == 1 {
            return Err(refusals.remove(0).1);
        }
        let program = Program::new(analysis);
        let mut room = ROOM;
        let whole = |meant: &&Meant<'_>| !matches!(meant, Meant::Same(..));
        let most = if meant.iter().filter(whole).count() > 1 {
            SOURCE_OF_MANY
        } else {
            SOURCE
        };
        let mut shown = Vec::new();
        let mut left = Vec::new();
        let mut paged = false;
        for meant in &meant {
            let of = |target| program.catalog.of_target(target);
            let (name, decl) = match meant {
                Meant::Built(_, _, name) => (name.clone(), None),
                Meant::Declared(target) | Meant::Same(target, _) => {
                    let Some(decl) = of(target) else { continue };
                    (program.catalog.handle(decl), Some(decl))
                }
            };
            if room < most {
                left.push(name);
                continue;
            }
            let mut entry = Map::from_iter([("name".to_owned(), json!(name))]);
            let found = match meant {
                Meant::Declared(target) => program.uses(target),
                Meant::Built(_, node, _) => program.by_name(*node),
                Meant::Same(_, named) => {
                    let place = decl.and_then(|decl| Some((analysis.file(decl.file)?, decl.start)));
                    entry.extend(place.map(|(info, start)| ("at".into(), json!(at(info, start)))));
                    let named = of(named).map(|named| program.catalog.handle(named));
                    entry.insert("sameAs".into(), json!(named));
                    shown.push(json!(entry));
                    continue;
                }
            };
            if role.is_none() {
                if let Some(decl) = decl {
                    entry.extend(program.describe(decl, most, &mut room));
                }
                if let Meant::Built(info, node, _) = meant {
                    let kind = match node.kind() {
                        SyntaxKind::Method => "method",
                        _ => "field",
                    };
                    let range = node.text_range();
                    entry.insert("kind".into(), json!(kind));
                    entry.insert("at".into(), json!(at(info, range.start)));
                    source(&mut entry, info, range, most, &mut room);
                }
                insert_names(&mut entry, "alsoNamed", found.names.clone());
            }
            if matches!(meant, Meant::Built(..)) {
                entry.insert("note".into(), json!(BUILT));
            }
            let mut unused = true;
            for group_role in ROLES.iter().filter(|role| **role != "tests") {
                if role.is_some_and(|role| role != *group_role) {
                    continue;
                }
                let mut rows = found
                    .rows
                    .values()
                    .filter(|row| row.role == *group_role)
                    .collect::<Vec<_>>();
                // The program's code before its tests.
                rows.sort_by_key(|row| {
                    let token = row
                        .info
                        .tree()
                        .and_then(|tree| tree.token_at_offset(row.at));
                    let test = token.is_some_and(|token| {
                        std::iter::successors(Some(token.parent()), |node| node.parent())
                            .any(|node| node.kind() == SyntaxKind::Test)
                    });
                    (test, &row.info.path, row.at)
                });
                if rows.is_empty() && role.is_none() {
                    continue;
                }
                unused = false;
                // A type's reads are in its table; a member's are its result.
                let only = matches!(meant, Meant::Declared(ResolvedUseTarget::Definition(_)))
                    && role.is_none()
                    && COUNTED.contains(group_role);
                let value = if only {
                    json!({"count": rows.len()})
                } else {
                    group(&rows, role.map(|_| offset), limit, &mut room)
                };
                let cut = |row: &Value| row.as_str().is_some_and(|row| row.ends_with(" more)"));
                let cut = value["rows"]
                    .as_array()
                    .is_some_and(|rows| rows.iter().any(cut));
                paged |= only || cut || value.get("more").is_some();
                entry.insert((*group_role).to_owned(), value);
            }
            // Who uses the member of a built type is not known.
            let known = !matches!(meant, Meant::Built(..));
            // `main` is called by whoever runs the program.
            let main = decl.is_some_and(|decl| decl.kind == "fn" && decl.name == "main");
            if known && role.is_none() && unused && !main {
                entry.insert("unused".into(), json!(true));
            }
            if known && role.is_none_or(|role| role == "tests") {
                let mut from = found
                    .rows
                    .values()
                    .filter_map(|row| program.owner(row.info.file, row.at))
                    .collect::<BTreeSet<_>>();
                if let Meant::Declared(ResolvedUseTarget::Definition(id)) = meant {
                    from.insert(id);
                }
                let tests = program.tests(from);
                if !tests.is_empty() || role.is_some() {
                    let mut nearest = Vec::new();
                    for test in tests.iter().skip(offset).take(limit) {
                        if test.len() > room {
                            room = 0;
                            break;
                        }
                        room -= test.len();
                        nearest.push(test);
                    }
                    let next = offset + nearest.len();
                    let mut value = json!({"count": tests.len(), "nearest": nearest});
                    if tests.len() > next {
                        value["more"] = json!(tests.len() - next);
                        if role.is_some() {
                            value["next"] = json!(next);
                        }
                        paged = true;
                    }
                    entry.insert("tests".into(), value);
                }
            }
            shown.push(json!(entry));
        }
        let mut result = Map::from_iter([("names".to_owned(), json!(shown))]);
        if !refusals.is_empty() {
            let rows = refusals
                .into_iter()
                .map(|(name, refusal)| {
                    let mut value = refusal.into_value();
                    value["name"] = json!(name);
                    value
                })
                .collect::<Vec<_>>();
            result.insert("notShown".into(), json!(rows));
        }
        if !left.is_empty() {
            result.insert("more".into(), json!({"count": left.len(), "names": left}));
        }
        if paged {
            result.insert(
                "hint".into(),
                json!("role: \"<group>\" gives one group whole, with limit and offset"),
            );
        }
        if !analysis.rejected.is_empty() {
            result.insert(
                "warning".into(),
                json!("the program has compile errors, so uses in code the compiler could not check are missing or marked; see check"),
            );
        }
        result.insert("time".into(), timing.value(analysis));
        Ok(Value::Object(result))
    })
}
