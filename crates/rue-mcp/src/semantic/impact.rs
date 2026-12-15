//! `impact`: what a change to a declaration would touch, in one call.
//!
//! For each name: its source, and its uses by what they do with it (a
//! struct's literals, a field's writers, a function's callers), one source
//! line each, with the tests that reach it. Everything comes from the
//! analysis the other tools share; nothing is checked again.

use super::db::{Catalog, Decl};
use super::fields::{Structure, counted};
use super::paths::{Head, Paths, names_given};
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
            if let Some(info) = self.analysis.file(site.file).filter(|info| !info.is_std) {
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
            let Some(kind) = kinds.iter().position(|(role, _)| *role == site.role) else {
                continue;
            };
            if owner == id {
                counts.entry(*index).or_insert_with(|| vec![0; kinds.len()])[kind] += 1;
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
        let (line, _) = info.line_col(decl.start);
        entry.insert("at".into(), json!(format!("{}:{line}", info.path)));
        let source = &info.text()[decl.extent as usize..decl.end as usize];
        let kept = db::whole_lines(source, most.min(*room));
        *room -= kept;
        entry.insert("source".into(), json!(&source[..kept]));
        if kept < source.len() {
            let (first, _) = info.line_col(decl.extent + kept as u32);
            let (last, _) = info.line_col(decl.end);
            entry.insert(
                "sourceMore".into(),
                json!(format!("lines {first} to {last}: show")),
            );
        }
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

/// A use the compiler did not check, in a function no root reaches.
const UNCHECKED: &str = "not checked";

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

/// `row` as a result shows it: where it is, and the line it is on.
fn written(row: &Row<'_>) -> (String, String) {
    let (line, column) = row.info.line_col(row.at);
    let token = row
        .info
        .tree()
        .and_then(|tree| tree.token_at_offset(row.at));
    let item = token.and_then(|token| enclosing_items(token.parent()).pop());
    let place = match item {
        Some(item) => format!("{}:{line} {item}", row.info.path),
        None => format!("{}:{line}", row.info.path),
    };
    let mut text = row.info.line_quoted(line, column, LINE);
    if let Some(note) = &row.note {
        text.push_str(&format!(" [{note}]"));
    }
    (place, text)
}

/// `rows` as far as `limit` and `room` go: from `offset` one by one, or with
/// no offset one for all those on the same text.
fn group(rows: &[&Row<'_>], offset: Option<usize>, limit: usize, room: &mut usize) -> Value {
    let files = rows
        .iter()
        .map(|row| row.info.file)
        .collect::<BTreeSet<_>>();
    // Each first row, its text and how many more have it.
    let mut lines: Vec<(String, String, usize)> = Vec::new();
    match offset {
        Some(offset) => {
            let wanted = rows.iter().skip(offset).take(limit);
            lines.extend(wanted.map(|row| {
                let (place, text) = written(row);
                (place, text, 0)
            }));
        }
        None => {
            let mut known = HashMap::new();
            for row in rows {
                let (place, text) = written(row);
                match known.get(&text) {
                    Some(index) => {
                        let line: &mut (String, String, usize) = &mut lines[*index];
                        line.2 += 1;
                    }
                    None => {
                        known.insert(text.clone(), lines.len());
                        lines.push((place, text, 0));
                    }
                }
            }
        }
    }
    let mut shown = Vec::new();
    let mut covered = 0;
    for (place, text, alike) in lines.into_iter().take(limit) {
        let mut line = format!("{place}: {text}");
        if alike > 0 {
            line.push_str(&format!(" (+{alike} alike)"));
        }
        if line.len() > *room {
            *room = 0;
            break;
        }
        *room -= line.len();
        covered += 1 + alike;
        shown.push(line);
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
        let mut targets = Vec::new();
        for name in &names {
            // Reading changes nothing, so a name that means a few things is
            // answered for each.
            let mut meant = named_candidates(name, analysis);
            meant.retain(|target| analysis.declaration_names.contains_key(target));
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
        let all = targets.clone();
        targets.retain(|target| same(target).is_none_or(|named| !all.contains(&named)));
        if targets.is_empty() && refusals.len() == 1 {
            return Err(refusals.remove(0).1);
        }
        let program = Program::new(analysis);
        let mut room = ROOM;
        let most = if targets.len() > 1 {
            SOURCE_OF_MANY
        } else {
            SOURCE
        };
        let mut shown = Vec::new();
        let mut left = Vec::new();
        let mut paged = false;
        for target in &targets {
            let Some(decl) = program.catalog.of_target(target) else {
                continue;
            };
            if room < most {
                left.push(program.catalog.handle(decl));
                continue;
            }
            let found = program.uses(target);
            let mut entry =
                Map::from_iter([("name".to_owned(), json!(program.catalog.handle(decl)))]);
            if role.is_none() {
                entry.extend(program.describe(decl, most, &mut room));
                insert_names(&mut entry, "alsoNamed", found.names.clone());
            }
            let mut unused = true;
            for group_role in ROLES {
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
                let only = matches!(target, ResolvedUseTarget::Definition(_))
                    && role.is_none()
                    && COUNTED.contains(group_role);
                let value = if only {
                    json!({"count": rows.len()})
                } else {
                    group(&rows, role.map(|_| offset), limit, &mut room)
                };
                paged |= only || value.get("more").is_some();
                entry.insert((*group_role).to_owned(), value);
            }
            if role.is_none() {
                // `main` is called by whoever runs the program.
                if unused && !(decl.kind == "fn" && decl.name == "main") {
                    entry.insert("unused".into(), json!(true));
                }
                let mut from = found
                    .rows
                    .values()
                    .filter_map(|row| program.owner(row.info.file, row.at))
                    .collect::<BTreeSet<_>>();
                if let ResolvedUseTarget::Definition(id) = target {
                    from.insert(id);
                }
                let tests = program.tests(from);
                if !tests.is_empty() {
                    let mut value = json!({
                        "count": tests.len(),
                        "nearest": tests.iter().take(limit).collect::<Vec<_>>(),
                    });
                    if tests.len() > limit {
                        value["more"] = json!(tests.len() - limit);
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
