//! `move`: take declarations to another module of the program, existing or
//! new, and write every use of them for where they are now (ADR-0099 named
//! refactorings).
//!
//! What a name means depends on the file it is written in, so three things
//! are rewritten: the uses of what moves, in the file it leaves and in every
//! other; the names inside what moves, which now mean the target's; and the
//! imports both need. Where each written path leads is read from the sources
//! (`paths`) and compared with what the compiler recorded, before and after.

use super::db::extent_start;
use super::fields::{Items, code, counted, label, listed, one_anchor, policy_argument};
use super::introduce::{item_removal, last_on_line, line_ending};
use super::paths::{
    Head, Paths, Use, directory, handle, kind_name, local_at, names_given, selected,
};
use super::visibility::{names, naming, place};
use super::*;
use crate::edits::{Kept, Relocated};
use rue_compiler::unstable::ResolvedDeclaration;
use rue_parser::syntax::SyntaxToken;

/// Stands for the target's file number when the move creates it.
const NEW_FILE: u32 = u32::MAX;

/// The module the declarations go to.
pub(super) struct Target<'a> {
    file: u32,
    pub(super) info: Option<&'a FileInfo>,
    /// Its real path, and as results spell it.
    pub(super) path: PathBuf,
    pub(super) shown: String,
    /// Its path as the compiler names modules; a new file's is its own path.
    logical: String,
    pub(super) directory: PathBuf,
}

/// `written` as the path of a module's file.
pub(super) fn module_file(written: &str) -> Result<&Path, Refusal> {
    let path = Path::new(written);
    let stem = path.file_stem().and_then(|stem| stem.to_str());
    if path.extension().is_none_or(|extension| extension != "rue") || stem.is_none() {
        return Err(Refusal::new(
            "bad-arguments",
            format!("to must name a module's file, as in `sub/routing.rue`, not `{written}`"),
        ));
    }
    Ok(path)
}

impl<'a> Target<'a> {
    pub(super) fn find(paths: &Paths<'a>, root: &Path, written: &str) -> Result<Self, Refusal> {
        let path = module_file(written)?;
        let project = std::fs::canonicalize(root)
            .ok()
            .and_then(|root| Some(root.parent()?.to_path_buf()))
            .ok_or_else(|| Refusal::new("io", "the root's directory cannot be read"))?;
        let outside = || {
            Refusal::new(
                "outside-project",
                format!(
                    "`{written}` is outside the root's directory or in the standard library; nothing was written"
                ),
            )
        };
        if let Some(info) = std::fs::canonicalize(path)
            .ok()
            .and_then(|path| paths.file_at(&path))
        {
            if !info.editable {
                return Err(outside());
            }
            return Ok(Self {
                file: info.file,
                info: Some(info),
                path: std::fs::canonicalize(&info.physical).unwrap_or_default(),
                shown: info.path.clone(),
                logical: info.logical.clone(),
                directory: directory(info).unwrap_or_default(),
            });
        }
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return Err(outside());
        };
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        // A script's copy holds only the directories of the program's files.
        let real = std::env::current_dir()
            .map(|cwd| crate::edits::real_path(&cwd.join(parent)))
            .unwrap_or_default();
        let Ok(real) = std::fs::canonicalize(&real) else {
            let mut refusal = Refusal::new(
                "no-such-directory",
                format!(
                    "the directory of `{written}` does not exist; a path is relative to the working directory, and move creates a file but no directory"
                ),
            );
            if let Some(shown) = beside_root(root, &project, path) {
                refusal = refusal.with(json!({"didYouMean": shown}));
            }
            return Err(refusal);
        };
        // A script may have moved it away, in its copy.
        let moved = std::fs::canonicalize(parent)
            .is_ok_and(|parent| crate::edits::was_removed(&parent.join(name)));
        if !moved && real.join(name).symlink_metadata().is_ok() {
            return Err(Refusal::new(
                "file-exists",
                format!(
                    "`{written}` exists but is not part of this program; import it first, or name another file"
                ),
            ));
        }
        if std::fs::canonicalize(parent).is_err() {
            // Only in a script's copy, which is thrown away.
            std::fs::create_dir_all(parent)
                .map_err(|error| Refusal::new("io", error.to_string()))?;
        }
        let directory = std::fs::canonicalize(parent).unwrap_or_default();
        let Ok(relative) = directory.strip_prefix(&project) else {
            return Err(match beside_root(root, &project, path) {
                Some(shown) => outside().with(json!({"didYouMean": shown})),
                None => outside(),
            });
        };
        let relative = relative.join(name);
        // Some file systems take names that differ in case for one.
        let spelled = relative.to_string_lossy().to_lowercase();
        if Path::new(&spelled) == Path::new("std/_std.rue") {
            return Err(Refusal::new(
                "outside-project",
                format!(
                    "`{written}` would be a standard library of the project's own, which every `@import(\"std\")` then means; nothing was written"
                ),
            ));
        }
        let path = directory.join(name);
        Ok(Self {
            file: NEW_FILE,
            info: None,
            shown: display_path(&root.parent().unwrap_or(Path::new("")).join(&relative)),
            logical: path.to_string_lossy().into_owned(),
            path,
            directory,
        })
    }
}

/// `path` as it would be written if it was meant from the root's directory,
/// when that has a place for it.
fn beside_root(root: &Path, project: &Path, path: &Path) -> Option<String> {
    let plain = path
        .components()
        .all(|part| matches!(part, std::path::Component::Normal(_)));
    let shown = display_path(&root.parent()?.join(path));
    (plain && project.join(path).parent()?.is_dir() && Path::new(&shown) != path).then_some(shown)
}

/// A moved stretch of a file: a declaration, or the destructor of a moved
/// type, with the comments that go with it.
struct Piece<'a> {
    info: &'a FileInfo,
    node: SyntaxNode<'a>,
    start: u32,
    end: u32,
}

/// An import, or an alias beside the imports, the move adds to a file.
struct Added {
    name: String,
    /// The module it imports, by its path, or what the alias names.
    means: String,
    /// What is written after `=`.
    value: String,
}

/// A declaration left behind that moved code uses from another directory.
type Private<'a> = BTreeMap<&'a ResolvedDefinitionId, &'a ResolvedDeclaration>;

struct Move<'a, 'p> {
    analysis: &'a Analysis,
    paths: &'p Paths<'a>,
    uses: &'p [Use<'a>],
    /// The imports each module declares, in the order of the analysis.
    imports: HashMap<&'a str, Vec<&'a ResolvedDeclaration>>,
    target: Target<'a>,
    moved: Vec<&'a ResolvedDeclaration>,
    pieces: Vec<Piece<'a>>,
    /// Names the caller chose for added imports: the module, as written, and
    /// the name.
    bindings: Vec<(String, String)>,
    added: BTreeMap<u32, Vec<Added>>,
    edits: BTreeMap<u32, Vec<TextEdit>>,
    kept: Vec<Kept>,
    /// Edits inside the pieces, by the file they come from.
    inner: BTreeMap<u32, Vec<TextEdit>>,
    /// Aliases in the target for what moves there, which it replaces.
    replaced: Vec<&'a ResolvedDeclaration>,
    private: Private<'a>,
    decisions: Vec<String>,
    /// Paths that no longer start with the import they did.
    dropped: BTreeSet<(u32, u32)>,
    /// Names of imports in what moves, which mean the target's own imports of
    /// the same modules now.
    rebound: BTreeMap<(u32, u32), u32>,
    /// Names of existing imports that paths now start with, by file.
    used: BTreeSet<(u32, String)>,
}

/// The declarations a path goes through after its first name, which are
/// reached in other modules.
pub(super) fn beyond_head<'a>(found: &Use<'a>) -> Vec<&'a ResolvedDeclaration> {
    let mut reached = found.through.clone();
    reached.extend(found.end.map(|(end, _)| end));
    if matches!(found.head, Head::Name(_)) {
        reached.remove(0);
    }
    reached
}

/// The value of `const name = value;`, when that is all it is.
fn plain_value(node: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    let mut children = child_nodes(node);
    let value = children.next()?;
    (node.kind() == SyntaxKind::Const && children.next().is_none()).then_some(value)
}

/// The path to `to` from `from`, a directory, with `/` between its parts.
fn relative_path(from: &Path, to: &Path) -> Option<String> {
    let common = from.ancestors().find(|ancestor| to.starts_with(ancestor))?;
    let ups = from.strip_prefix(common).ok()?.components().count();
    let down = to.strip_prefix(common).ok()?;
    let parts = std::iter::repeat_n("..".to_owned(), ups)
        .chain(
            down.components()
                .map(|part| part.as_os_str().to_string_lossy().into_owned()),
        )
        .collect::<Vec<_>>();
    Some(parts.join("/"))
}

/// The directory a facade `geo/_geo.rue` stands for.
fn fronted(path: &Path) -> Option<&Path> {
    let directory = path.parent()?;
    let name = directory.file_name()?.to_str()?;
    (path.file_name()?.to_str()? == format!("_{name}.rue")).then_some(directory)
}

/// What `@import` is given in a file of the directory `from` to name `path`.
pub(super) fn import_path(from: &Path, path: &Path) -> Option<String> {
    match fronted(path) {
        // From inside the directory, `..` would not say its name.
        Some(directory) if !from.starts_with(directory) => relative_path(from, directory),
        _ => relative_path(from, path),
    }
}

impl<'a, 'p> Move<'a, 'p> {
    fn items(&self) -> &Items<'a> {
        &self.paths.items
    }

    fn moves(&self, declaration: &ResolvedDeclaration) -> bool {
        self.moved.iter().any(|moved| moved.id == declaration.id)
    }

    /// The moved piece around `offset` of `file`.
    fn piece(&self, file: u32, offset: u32) -> Option<&Piece<'a>> {
        self.pieces
            .iter()
            .find(|piece| piece.info.file == file && piece.start <= offset && offset < piece.end)
    }

    fn file_info(&self, file: u32) -> Option<&'a FileInfo> {
        self.analysis.file(file)
    }

    fn file_of(&self, declaration: &ResolvedDeclaration) -> Option<&'a FileInfo> {
        declaration
            .location
            .and_then(|(file, ..)| self.analysis.file(file))
    }

    fn directory_of(&self, file: u32) -> PathBuf {
        self.file_info(file)
            .and_then(directory)
            .unwrap_or_else(|| self.target.directory.clone())
    }

    /// What `name` is at the top level of `file` before the move.
    fn declared(&self, file: u32, name: &str) -> Option<&'a ResolvedDeclaration> {
        self.items().get(&self.file_info(file)?.logical, name)
    }

    /// Why `name` cannot be a new top-level name of `file`.
    fn taken(&self, file: u32, name: &str) -> Option<String> {
        if !valid_identifier(name) {
            return Some(format!("`{name}` is not an identifier"));
        }
        let declares = self.declared(file, name).is_some()
            || (file == self.target.file && self.moved.iter().any(|moved| *moved.id.name == *name))
            || self
                .added
                .get(&file)
                .is_some_and(|added| added.iter().any(|added| added.name == name));
        if declares {
            return Some(format!("`{name}` is already a name there"));
        }
        let info = self.file_info(file);
        let unresolved = info.and_then(|info| self.paths.undeclared(info, name, None));
        let carried = (file == self.target.file)
            .then(|| {
                self.pieces.iter().find_map(|piece| {
                    self.paths
                        .undeclared(piece.info, name, Some((piece.start, piece.end)))
                })
            })
            .flatten();
        unresolved.or(carried).map(|at| {
            format!(
                "`{name}` already means something else in {}",
                label(at.0, at.1.parent())
            )
        })
    }

    /// The name the caller chose for the module at `path`.
    fn chosen(&self, path: &Path) -> Option<&str> {
        let path = path.to_string_lossy();
        self.bindings
            .iter()
            .find(|(module, _)| path_ends_with(&path, module))
            .map(|(_, name)| name.as_str())
    }

    /// The name under which `file` imports the module `module`, at `path`,
    /// adding the import if it has none.
    fn import(&mut self, file: u32, module: &str, path: &Path) -> Result<String, String> {
        let chosen = self.chosen(path).map(str::to_owned);
        let fits = |name: &str| chosen.as_deref().is_none_or(|chosen| chosen == name);
        let known = self.existing(file, module, None, &fits).or_else(|| {
            self.added
                .get(&file)?
                .iter()
                .find(|added| added.means == module && fits(&added.name))
                .map(|added| added.name.clone())
        });
        if let Some(name) = known {
            self.used.insert((file, name.clone()));
            return Ok(name);
        }
        let stem = fronted(path)
            .and_then(Path::file_name)
            .or(path.file_stem())
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        let name = chosen.unwrap_or_else(|| stem.to_owned());
        let shown = display_path(path);
        if let Some(why) = self.taken(file, &name) {
            return Err(format!(
                "it needs an import of {shown}, and {why}; choose its name with bindings: {{\"{}\": name}}",
                path.file_name().unwrap_or_default().to_string_lossy()
            ));
        }
        let written = import_path(&self.directory_of(file), path)
            .ok_or_else(|| format!("no path leads from it to {shown}"))?;
        self.added.entry(file).or_default().push(Added {
            name: name.clone(),
            means: module.to_owned(),
            value: format!("@import(\"{written}\")"),
        });
        Ok(name)
    }

    /// A module-level name of `file` for the module `module`: `preferred` if
    /// that is one, or the first written.
    fn existing(
        &self,
        file: u32,
        module: &str,
        preferred: Option<&str>,
        fits: &dyn Fn(&str) -> bool,
    ) -> Option<String> {
        let here = &self.file_info(file)?.logical;
        let mut names = self
            .imports
            .get(here.as_str())?
            .iter()
            .filter(|declaration| {
                declaration.imports.as_deref() == Some(module) && fits(&declaration.id.name)
            })
            .collect::<Vec<_>>();
        names.sort_by_key(|declaration| {
            (
                preferred != Some(&*declaration.id.name),
                declaration.location,
            )
        });
        Some(names.first()?.id.name.to_string())
    }

    /// The path that starts at `offset` of `file`.
    fn use_at(&self, file: u32, offset: u32) -> Option<&'p Use<'a>> {
        self.uses
            .iter()
            .find(|found| found.info.file == file && found.start() == offset)
    }

    /// What `declaration` is another name for: `const StrBuf = std.StrBuf;`
    /// or an import, with the path its value is.
    fn alias(&self, declaration: &ResolvedDeclaration) -> Option<&'p Use<'a>> {
        let value = plain_value(self.items().node(declaration)?)?;
        let found = self.use_at(declaration.location?.0, value.text_range().start)?;
        let whole = match (&found.end, found.head) {
            (Some((_, last)), _) => last.text_range().end == value.text_range().end,
            (None, Head::Import(_)) => true,
            _ => false,
        };
        let through_module = match found.head {
            Head::Import(_) => true,
            Head::Name(head) => head.imports.is_some(),
            Head::Local => false,
        };
        (whole && through_module).then_some(found)
    }

    /// What an alias or an import means, for telling two apart.
    fn meaning(&self, declaration: &ResolvedDeclaration) -> Option<String> {
        if let Some(module) = &declaration.imports {
            return Some(module.to_string());
        }
        let found = self.alias(declaration)?;
        let (end, _) = found.end.as_ref()?;
        Some(format!("{}::{}", end.id.module, end.id.name))
    }

    /// The target's name for what `declaration`, an import or alias of a
    /// file something leaves, means: one it has, or a copy of it.
    fn copy(&mut self, declaration: &'a ResolvedDeclaration) -> Result<String, String> {
        let target = self.target.file;
        let name = &*declaration.id.name;
        let means = self
            .meaning(declaration)
            .ok_or_else(|| format!("`{name}` is not a plain import"))?;
        // Another name for what is the target's own, or will be.
        if declaration.imports.is_none()
            && let Some((end, _)) = self.alias(declaration).and_then(|found| found.end)
            && (self.moves(end) || *end.id.module == *self.target.logical)
        {
            return Ok(end.id.name.to_string());
        }
        let own = self
            .declared(target, name)
            .filter(|_| declaration.imports.is_none());
        if own.and_then(|own| self.meaning(own)).as_ref() == Some(&means) {
            return Ok(name.to_owned());
        }
        let module = declaration.imports.as_deref();
        if let Some(module) = module
            && let Some(existing) = self.existing(target, module, Some(name), &|_| true)
        {
            self.used.insert((target, existing.clone()));
            return Ok(existing);
        }
        let known = self.added.get(&target).and_then(|added| {
            added
                .iter()
                .find(|added| added.means == means && (module.is_some() || added.name == name))
        });
        if let Some(known) = known {
            return Ok(known.name.clone());
        }
        let chosen = module
            .and_then(|module| {
                let info = self
                    .analysis
                    .files
                    .iter()
                    .find(|info| info.logical == module)?;
                self.chosen(&info.physical)
            })
            .unwrap_or(name)
            .to_owned();
        if let Some(why) = self.taken(target, &chosen) {
            return Err(format!(
                "it uses the import `{name}`, and in {} {why}",
                self.target.shown
            ));
        }
        let value = plain_value(self.items().node(declaration).ok_or("it has no text")?)
            .ok_or_else(|| format!("`{name}` is not a plain import"))?;
        let file = declaration.location.map_or(0, |(file, ..)| file);
        let start = value.text_range().start;
        let found = self.use_at(file, start).ok_or("its import has no path")?;
        let written = code(value);
        for named in beyond_head(found) {
            self.reach(named);
        }
        let value = match found.head {
            Head::Name(head) => {
                let head = self.copy(head)?;
                format!("{head}{}", &written[found.first.text().len()..])
            }
            Head::Import(path) => {
                let at = (path.text_range().start - start) as usize;
                let string = self
                    .rebased(found.info, path)
                    .unwrap_or(path.text().to_owned());
                format!(
                    "{}{string}{}",
                    &written[..at],
                    &written[at + path.text().len()..]
                )
            }
            Head::Local => return Err(format!("`{name}` is not a plain import")),
        };
        self.added.entry(target).or_default().push(Added {
            name: chosen.clone(),
            means,
            value,
        });
        Ok(chosen)
    }

    /// The string of an `@import` of `info`, as it is written in the target.
    fn rebased(&self, info: &FileInfo, path: SyntaxToken<'_>) -> Option<String> {
        if directory(info).as_ref() == Some(&self.target.directory) {
            return None;
        }
        let module = self.paths.imported(info, path.text())?;
        let real = std::fs::canonicalize(&module.physical).ok()?;
        Some(format!(
            "\"{}\"",
            import_path(&self.target.directory, &real)?
        ))
    }

    fn decide(&mut self, found: &Use<'_>, why: &str) {
        self.decisions.push(format!("{}: {why}", place(found)));
    }

    /// Put `prefix` where the path `found` starts, in place of what comes
    /// before its name, `name`.
    fn requalify(&mut self, found: &Use<'a>, name: SyntaxToken<'a>, prefix: &str) {
        let (start, end) = (found.start(), name.text_range().start);
        let text = found.info.text();
        if text[start as usize..end as usize].contains("//") {
            return self.decide(found, "a comment is inside the path; move it out first");
        }
        // `[T; N]`, or `[value; N]`, whose length has no node of its own.
        let length = std::iter::successors(Some(name.parent()), |node| node.parent()).any(|node| {
            node.kind() == SyntaxKind::ArrayLength
                || (node.kind() == SyntaxKind::ArrayLit
                    && direct_tokens(node).any(|token| {
                        token.kind() == rue_lexer::TokenKind::Semi
                            && token.text_range().start < name.text_range().start
                    }))
        });
        if length && !prefix.is_empty() {
            return self.decide(
                found,
                "an array's length can only be written with names of its own file; move what has the array along, or leave the constant",
            );
        }
        // The name a path now starts with must mean the module's.
        let first = prefix.split('.').next().filter(|first| !first.is_empty());
        let first = first.unwrap_or(name.text());
        if let Some(binder) = local_at(found.first.parent(), first) {
            let (line, _) = found.info.line_col(binder.name.text_range().start);
            return self.decide(
                found,
                &format!("the local `{first}` of line {line} would hide the module's `{first}`; rename the local, or choose another name for the import with bindings"),
            );
        }
        let label = if found.shorthand && !prefix.is_empty() {
            format!("{}: ", name.text())
        } else {
            String::new()
        };
        let mut replacement = format!("{label}{prefix}");
        if start == end && replacement.is_empty() {
            return;
        }
        let file = found.info.file;
        let mut replaced = end;
        if self.piece(file, start).is_none() && start == end {
            // The name keeps its meaning, which the check compares.
            self.kept.push(Kept {
                file,
                from: start,
                len: name.text().len() as u32,
                edit_start: start,
                offset: replacement.len() as u32,
            });
            replacement.push_str(name.text());
            replaced = name.text_range().end;
        }
        self.edit(file, start, replaced, replacement);
        self.dropped.insert((file, start));
    }

    /// An edit of a file, or of the text a piece takes along.
    fn edit(&mut self, file: u32, start: u32, end: u32, text: String) {
        let edits = if self.piece(file, start).is_some() {
            &mut self.inner
        } else {
            &mut self.edits
        };
        edits
            .entry(file)
            .or_default()
            .push(TextEdit { start, end, text });
    }

    /// A use, outside what moves, of something that moves.
    fn outside(&mut self, found: &Use<'a>, name: SyntaxToken<'a>) {
        let file = found.info.file;
        if file == self.target.file {
            return self.requalify(found, name, "");
        }
        // `@import("old.rue").f`: only the path changes.
        if let (Head::Import(path), true) = (found.head, found.through.is_empty()) {
            match import_path(&self.directory_of(file), &self.target.path) {
                Some(written) => {
                    let range = path.text_range();
                    self.edit(file, range.start, range.end, format!("\"{written}\""));
                }
                None => self.decide(found, "no path leads from it to the target"),
            }
            return;
        }
        let (module, path) = (self.target.logical.clone(), self.target.path.clone());
        match self.import(file, &module, &path) {
            Ok(binding) => self.requalify(found, name, &format!("{binding}.")),
            Err(why) => self.decide(found, &why),
        }
    }

    /// A path written inside what moves.
    fn inside(&mut self, found: &Use<'a>) {
        if let Some((end, name)) = found.end {
            if self.moves(end) {
                return self.requalify(found, name, "");
            }
            if *end.id.module == *self.target.logical {
                return self.requalify(found, name, "");
            }
        }
        // What lies in other modules must be in reach of the target's
        // directory. The head is a name of the file it leaves.
        for declaration in beyond_head(found) {
            self.reach(declaration);
        }
        match found.head {
            Head::Local => {}
            Head::Import(path) => {
                if let Some(written) = self.rebased(found.info, path) {
                    let range = path.text_range();
                    self.edit(found.info.file, range.start, range.end, written);
                }
            }
            Head::Name(head) => {
                let alias = head.imports.is_some() || self.alias(head).is_some();
                if head.imports.is_some() {
                    let range = found.first.text_range();
                    self.rebound
                        .insert((found.info.file, range.start), range.end);
                }
                let named = if alias {
                    self.copy(head)
                } else {
                    Err(String::new())
                };
                match named {
                    Ok(name) if name == *head.id.name => {
                        // Only a local in front of the module's name matters,
                        // and there was none.
                    }
                    Ok(name) => {
                        let range = found.first.text_range();
                        let label = if found.shorthand {
                            format!("{}: ", head.id.name)
                        } else {
                            String::new()
                        };
                        if local_at(found.first.parent(), &name).is_some() {
                            return self.decide(
                                found,
                                &format!("a local `{name}` would hide the target's import of that name; rename the local first"),
                            );
                        }
                        self.edit(
                            found.info.file,
                            range.start,
                            range.end,
                            format!("{label}{name}"),
                        );
                    }
                    Err(why) if head.imports.is_some() => self.decide(found, &why),
                    Err(_) => self.left_behind(found, head),
                }
            }
        }
    }

    /// A use, inside what moves, of something its old file keeps.
    fn left_behind(&mut self, found: &Use<'a>, head: &'a ResolvedDeclaration) {
        let Some(info) = self.file_of(head) else {
            return;
        };
        self.reach(head);
        let path = std::fs::canonicalize(&info.physical).unwrap_or_default();
        match self.import(self.target.file, &info.logical, &path) {
            Ok(binding) => self.requalify(found, found.first, &format!("{binding}.")),
            Err(why) => self.decide(found, &why),
        }
    }

    /// Note `declaration`, which the target uses, if it is private to
    /// another directory.
    fn reach(&mut self, declaration: &'a ResolvedDeclaration) {
        let Some(info) = self.file_of(declaration) else {
            return;
        };
        if !info.is_std
            && !declaration.is_public
            && directory(info).as_ref() != Some(&self.target.directory)
        {
            self.private.insert(&declaration.id, declaration);
        }
    }

    /// Put `pub` before a declaration.
    fn publish(&mut self, declaration: &ResolvedDeclaration) {
        let first = self
            .items()
            .node(declaration)
            .and_then(|node| direct_tokens(node).next());
        if let (Some(first), Some((file, ..))) = (first, declaration.location) {
            let start = first.text_range().start;
            self.edit(file, start, start, "pub ".to_owned());
        }
    }
}

// --- Text ------------------------------------------------------------------------

/// Text being put together, and where source text kept in it came from.
#[derive(Default)]
struct Carried {
    text: String,
    /// File, offset there, length, offset here.
    spans: Vec<(u32, u32, u32, u32)>,
}

impl Carried {
    /// `piece` with `edits` applied, its lines ended with `ending`.
    fn push(&mut self, piece: &Piece<'_>, edits: &[&TextEdit], ending: &str) {
        let mut at = piece.start;
        for edit in edits {
            self.source(piece.info, at, edit.start, ending);
            self.text.push_str(&edit.text);
            at = edit.end;
        }
        self.source(piece.info, at, piece.end, ending);
    }

    fn source(&mut self, info: &FileInfo, start: u32, end: u32, ending: &str) {
        let mut at = start;
        for line in info.text()[start as usize..end as usize].split_inclusive('\n') {
            let kept = line.trim_end_matches(['\r', '\n']);
            self.spans
                .push((info.file, at, kept.len() as u32, self.text.len() as u32));
            self.text.push_str(kept);
            if line.ends_with('\n') {
                self.text.push_str(ending);
            }
            at += line.len() as u32;
        }
    }

    fn append(&mut self, other: Carried) {
        let by = self.text.len() as u32;
        self.text.push_str(&other.text);
        self.spans.extend(
            other
                .spans
                .iter()
                .map(|(file, from, len, at)| (*file, *from, *len, at + by)),
        );
    }
}

/// The end of `offset`'s line, its line break and the `\r` before it left out.
fn line_end(text: &str, offset: u32) -> u32 {
    let rest = &text[offset as usize..];
    let line = rest.split('\n').next().unwrap_or("");
    offset + line.trim_end_matches('\r').len() as u32
}

/// Whether `new` may stand on the line next to `anchor`'s, after or before it:
/// both are one-line items of a kind with no comment between them, and
/// constants, or the file has another such item next to `anchor`.
fn tight(
    text: &str,
    items: &[SyntaxNode<'_>],
    anchor: SyntaxNode<'_>,
    new: SyntaxNode<'_>,
    after: bool,
) -> bool {
    let alike = |node: &SyntaxNode<'_>| !code(*node).contains('\n') && node.kind() == new.kind();
    let import = |node: SyntaxNode<'_>| code(node).contains("@import(");
    let beside = || {
        items.windows(2).any(|pair| {
            let between = pair[0].text_range().end as usize..pair[1].text_range().start as usize;
            pair.contains(&anchor)
                && pair.iter().all(alike)
                && text[between].matches('\n').count() == 1
        })
    };
    let lower = if after { new } else { anchor };
    alike(&anchor)
        && alike(&new)
        && extent_start(lower) == lower.text_range().start
        && match new.kind() {
            SyntaxKind::Const => !import(anchor) && !import(new),
            _ => beside(),
        }
}

/// What each module reaches by its imports.
struct Reach<'e> {
    edges: &'e BTreeSet<(u32, u32)>,
    known: HashMap<u32, BTreeSet<u32>>,
}

impl<'e> Reach<'e> {
    fn new(edges: &'e BTreeSet<(u32, u32)>) -> Self {
        Self {
            edges,
            known: HashMap::new(),
        }
    }

    /// Whether imports lead from `from` to `to`.
    fn leads(&mut self, from: u32, to: u32) -> bool {
        let edges = self.edges;
        let reached = self.known.entry(from).or_insert_with(|| {
            let mut reached = BTreeSet::from([from]);
            let mut open = vec![from];
            while let Some(at) = open.pop() {
                for (_, next) in edges.range((at, 0)..=(at, u32::MAX)) {
                    if reached.insert(*next) {
                        open.push(*next);
                    }
                }
            }
            reached
        });
        reached.contains(&to)
    }
}

impl<'a> Move<'a, '_> {
    /// The lines an added import or alias is written as.
    fn added_lines(&self, file: u32, ending: &str) -> Option<String> {
        let added = self.added.get(&file).filter(|added| !added.is_empty())?;
        let (imports, aliases): (Vec<_>, Vec<_>) = added
            .iter()
            .partition(|added| added.value.starts_with("@import(") && added.value.ends_with(')'));
        let lines = imports
            .iter()
            .chain(&aliases)
            .map(|added| format!("const {} = {};", added.name, added.value))
            .collect::<Vec<_>>();
        Some(lines.join(ending))
    }

    /// Where `info` takes its added imports, and the text that goes there:
    /// after its last import, or before its first item.
    fn import_edit(&self, info: &FileInfo) -> Option<(u32, String)> {
        let text = info.text();
        let ending = line_ending(text, 0);
        let lines = self.added_lines(info.file, ending)?;
        let items = child_nodes(info.tree()?.root()).collect::<Vec<_>>();
        let last = items.iter().rfind(|item| {
            direct_tokens(**item).find(is_ident).is_some_and(|name| {
                item.kind() == SyntaxKind::Const
                    && self
                        .declared(info.file, name.text())
                        .is_some_and(|declared| declared.imports.is_some())
            })
        });
        if let Some(last) = last {
            let end = last.text_range().end;
            return Some(if last_on_line(text, end) {
                (line_end(text, end), format!("{ending}{lines}"))
            } else {
                (end, format!(" {}", lines.replace(ending, " ")))
            });
        }
        let first = items
            .first()
            .map_or(text.len() as u32, |item| extent_start(*item));
        Some((first, format!("{lines}{ending}{ending}")))
    }

    /// What moves, as it is written in the target.
    fn body(&self, ending: &str) -> Carried {
        let mut body = Carried::default();
        let mut before: Option<&Piece<'_>> = None;
        for piece in &self.pieces {
            if let Some(before) = before {
                let tight = before.info.file == piece.info.file && before.end <= piece.start && {
                    let between = &piece.info.text()[before.end as usize..piece.start as usize];
                    between.trim().is_empty() && between.matches('\n').count() == 1
                };
                body.text.push_str(ending);
                if !tight {
                    body.text.push_str(ending);
                }
            }
            let mut edits = self
                .inner
                .get(&piece.info.file)
                .into_iter()
                .flatten()
                .filter(|edit| piece.start <= edit.start && edit.start < piece.end)
                .collect::<Vec<_>>();
            edits.sort_by_key(|edit| (edit.start, edit.end));
            body.push(piece, &edits, ending);
            before = Some(piece);
        }
        body
    }

    /// The edit of the target: its added imports and what moves there, in
    /// place after or before `anchor`, or after the last item that is not a
    /// test.
    fn arrival(&self, anchor: Option<(SyntaxNode<'a>, bool)>) -> Vec<(TextEdit, Carried)> {
        let first = &self.pieces[0];
        let (text, tree) = match self.target.info {
            Some(info) => (info.text(), info.tree()),
            None => ("", None),
        };
        // A new file's lines end as those of the file the first item leaves.
        let ending = line_ending(
            if text.is_empty() {
                first.info.text()
            } else {
                text
            },
            0,
        );
        let mut body = self.body(ending);
        let is_replaced = |item: &SyntaxNode<'_>| {
            self.replaced
                .iter()
                .any(|alias| self.items().node(alias) == Some(*item))
        };
        let items = tree
            .map(|tree| {
                child_nodes(tree.root())
                    .filter(|item| !is_replaced(item))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let last = items
            .iter()
            .rfind(|item| item.kind() != SyntaxKind::Test)
            .copied();
        let anchor = anchor
            .or(last.map(|last| (last, true)))
            .or(items.first().map(|first| (*first, false)));
        let imports = match self.target.info {
            Some(info) if anchor.is_some() => self.import_edit(info),
            _ => self
                .added_lines(self.target.file, ending)
                .map(|lines| (text.len() as u32, format!("{lines}{ending}{ending}"))),
        };
        let mut placed = Carried::default();
        let blank = format!("{ending}{ending}");
        let at = match anchor {
            None => {
                if !text.is_empty() && !text.ends_with('\n') {
                    placed.text.push_str(ending);
                }
                if !text.trim().is_empty() {
                    placed.text.push_str(ending);
                }
                body.text.push_str(ending);
                text.len() as u32
            }
            Some((anchor, after)) => {
                let last = &self.pieces[self.pieces.len() - 1];
                let beside = if after { first } else { last };
                let tight = tight(text, &items, anchor, beside.node, after);
                let gap = if tight { ending } else { &blank };
                let end = anchor.text_range().end;
                match (after, last_on_line(text, end)) {
                    (true, true) => {
                        placed.text.push_str(gap);
                        let at = line_end(text, end);
                        // What follows keeps its distance.
                        let next = text[at as usize..].trim_start_matches('\r');
                        let close = next.strip_prefix('\n').is_some_and(|next| {
                            let line = next.split('\n').next().unwrap_or("");
                            !line.trim().is_empty()
                        });
                        if close && !tight {
                            body.text.push_str(ending);
                        }
                        at
                    }
                    (true, false) => {
                        placed.text.push_str(&blank);
                        body.text.push_str(&blank);
                        end
                    }
                    (false, _) => {
                        body.text.push_str(gap);
                        extent_start(anchor)
                    }
                }
            }
        };
        let lead = std::mem::take(&mut placed.text);
        let edit = |at: u32, carried: Carried| {
            (
                TextEdit {
                    start: at,
                    end: at,
                    text: carried.text.clone(),
                },
                carried,
            )
        };
        let mut edits = Vec::new();
        match imports {
            // Both at one place: the imports go first, in one edit. At the
            // end of a file without items, what leads goes before both.
            Some((place, lines)) if place == at => {
                if anchor.is_none() {
                    placed.text = format!("{lead}{lines}");
                } else {
                    placed.text = format!("{lines}{lead}");
                }
            }
            Some((place, lines)) => {
                placed.text = lead;
                edits.push(edit(
                    place,
                    Carried {
                        text: lines,
                        spans: Vec::new(),
                    },
                ));
            }
            None => placed.text = lead,
        }
        placed.append(body);
        edits.push(edit(at, placed));
        edits
    }

    /// Where the pieces were: gone, with the space they leave closed.
    fn departures(&self) -> Vec<(u32, TextEdit)> {
        let mut runs: Vec<(&FileInfo, u32, u32)> = Vec::new();
        for piece in &self.pieces {
            match runs.last_mut() {
                Some((info, _, end))
                    if info.file == piece.info.file
                        && info.text()[*end as usize..piece.start as usize]
                            .trim()
                            .is_empty() =>
                {
                    *end = piece.end;
                }
                _ => runs.push((piece.info, piece.start, piece.end)),
            }
        }
        for alias in &self.replaced {
            if let (Some(node), Some(info)) = (self.items().node(alias), self.file_of(alias)) {
                runs.push((info, extent_start(node), node.text_range().end));
            }
        }
        runs.into_iter()
            .map(|(info, start, end)| {
                let (start, end) = item_removal(info.text(), (start, end));
                let text = String::new();
                (info.file, TextEdit { start, end, text })
            })
            .collect()
    }

    // --- What to say ---------------------------------------------------------------

    /// Private declarations of the files left that only what moves uses.
    fn companions(&self) -> Vec<&'a ResolvedDeclaration> {
        let mut found: Vec<&ResolvedDeclaration> = Vec::new();
        loop {
            let within = |at: &Use<'_>| {
                self.piece(at.info.file, at.start()).is_some()
                    || found.iter().any(|declaration| {
                        declaration.location.is_some_and(|(file, start, end)| {
                            file == at.info.file && start <= at.start() && at.start() < end
                        })
                    })
            };
            let next = self
                .analysis
                .resolved
                .declarations
                .iter()
                .find(|declaration| {
                    let own = |at: &Use<'_>| {
                        declaration.location.is_some_and(|(file, start, end)| {
                            file == at.info.file && start <= at.start() && at.start() < end
                        })
                    };
                    let mut uses = self
                        .uses
                        .iter()
                        .filter(|at| at.end.is_some_and(|(end, _)| end.id == declaration.id))
                        .filter(|at| !own(at))
                        .peekable();
                    declaration.id.owner.is_none()
                        && matches!(
                            declaration.id.kind,
                            "function" | "struct" | "enum" | "const"
                        )
                        && !declaration.is_public
                        && &*declaration.id.name != "main"
                        && declaration.location.is_some_and(|(file, ..)| {
                            self.pieces.iter().any(|piece| piece.info.file == file)
                        })
                        && !self.moves(declaration)
                        && !found.iter().any(|known| known.id == declaration.id)
                        && self.alias(declaration).is_none()
                        && uses.peek().is_some()
                        && uses.all(within)
                });
            match next {
                Some(next) => found.push(next),
                None => break,
            }
        }
        found.sort_by_key(|declaration| declaration.location);
        found
    }

    /// Imports nothing uses any more, as `path: name`.
    fn unused_imports(&self) -> Vec<String> {
        // A large program has thousands of imports and a hundred times as
        // many uses.
        let mut starting: HashMap<&ResolvedDefinitionId, Vec<&Use<'_>>> = HashMap::new();
        for found in self.uses {
            let head = match found.head {
                Head::Name(head) => Some(head),
                _ => None,
            };
            let through = found.through.iter().copied();
            for named in head.into_iter().chain(through) {
                if named.imports.is_some() {
                    starting.entry(&named.id).or_default().push(found);
                }
            }
        }
        let mut unused = Vec::new();
        for declaration in &self.analysis.resolved.declarations {
            let Some(info) = self.file_of(declaration).filter(|info| info.editable) else {
                continue;
            };
            if declaration.imports.is_none()
                || declaration.is_public
                || self
                    .used
                    .contains(&(info.file, declaration.id.name.to_string()))
            {
                continue;
            }
            let Some(uses) = starting.get(&declaration.id) else {
                continue;
            };
            let gone = |found: &Use<'_>| {
                let at = (found.info.file, found.start());
                self.dropped.contains(&at)
                    || self.piece(at.0, at.1).is_some()
                    || self.replaced.iter().any(|alias| {
                        alias.location.is_some_and(|(file, start, end)| {
                            file == at.0 && start <= at.1 && at.1 < end
                        })
                    })
            };
            if uses.iter().copied().all(gone) {
                unused.push(format!("{}: {}", info.path, declaration.id.name));
            }
        }
        unused.sort();
        unused
    }

    /// Modules that now import each other and did not, each pair once.
    fn cycles(&self) -> Vec<String> {
        let path = |file: u32| match self.file_info(file) {
            Some(info) => info.path.clone(),
            None => self.target.shown.clone(),
        };
        let mut before: BTreeSet<(u32, u32)> = BTreeSet::new();
        let mut new: BTreeSet<(u32, u32)> = BTreeSet::new();
        for found in self.uses {
            let Head::Import(string) = found.head else {
                continue;
            };
            let Some(to) = self.paths.imported(found.info, string.text()) else {
                continue;
            };
            before.insert((found.info.file, to.file));
            if self.piece(found.info.file, found.start()).is_some() {
                new.insert((self.target.file, to.file));
            }
        }
        for (file, added) in &self.added {
            for added in added {
                let to = if added.means == self.target.logical {
                    Some(self.target.file)
                } else {
                    let info = self
                        .analysis
                        .files
                        .iter()
                        .find(|info| info.logical == added.means);
                    info.filter(|info| !info.is_std).map(|info| info.file)
                };
                new.extend(to.map(|to| (*file, to)));
            }
        }
        // Inline imports of the old file that now name the target.
        for found in self.uses {
            let moved = found.end.is_some_and(|(end, _)| self.moves(end));
            if moved
                && matches!(found.head, Head::Import(_))
                && self.piece(found.info.file, found.start()).is_none()
                && found.info.file != self.target.file
            {
                new.insert((found.info.file, self.target.file));
            }
        }
        let after = before.union(&new).copied().collect::<BTreeSet<_>>();
        // Most of the new edges lead to the target, so what it reaches is
        // looked for once. A cycle that was there is one from either end.
        let (mut now, mut then) = (Reach::new(&after), Reach::new(&before));
        new.iter()
            .filter(|(a, b)| a != b && now.leads(*b, *a))
            .filter(|(a, b)| !(then.leads(*b, *a) && then.leads(*a, *b)))
            .map(|(a, b)| {
                if path(*a) < path(*b) {
                    (*a, *b)
                } else {
                    (*b, *a)
                }
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|(a, b)| format!("{} and {}", path(a), path(b)))
            .collect()
    }
}

// --- The tool --------------------------------------------------------------------

/// The names the caller gives to added imports: `{"routing.rue": "r"}`.
fn bindings(arguments: &Map<String, Value>) -> Result<Vec<(String, String)>, Refusal> {
    let bad = || {
        Refusal::new(
            "bad-arguments",
            "bindings must give a name to modules, as in {\"routing.rue\": \"r\"}",
        )
    };
    match arguments.get("bindings") {
        None => Ok(Vec::new()),
        Some(Value::Object(object)) => object
            .iter()
            .map(|(module, name)| {
                let name = name.as_str().filter(|name| valid_identifier(name));
                Ok((module.clone(), name.ok_or_else(bad)?.to_owned()))
            })
            .collect(),
        Some(_) => Err(bad()),
    }
}

/// The declaration that `after` or `before` names, and which it is.
fn anchored<'a>(
    items: &Items<'a>,
    arguments: &Map<String, Value>,
    target: &Target<'a>,
) -> Result<Option<(SyntaxNode<'a>, bool)>, Refusal> {
    let (key, after) = match (arguments.get("after"), arguments.get("before")) {
        (None, None) => return Ok(None),
        (Some(_), _) => ("after", true),
        (None, Some(_)) => ("before", false),
    };
    let found = selected(items, arguments, key)?;
    let [found] = found.as_slice() else {
        return Err(Refusal::new(
            "bad-arguments",
            format!("{key} must name one declaration"),
        ));
    };
    let there = found.location.is_some_and(|(file, ..)| file == target.file);
    let node = items.node(found).filter(|_| there).ok_or_else(|| {
        Refusal::new(
            "no-such-item",
            format!(
                "{key}: `{}` is not declared in {}",
                found.id.name, target.shown
            ),
        )
    })?;
    Ok(Some((node, after)))
}

/// The stretches of text that make up the declaration `node` of `info`: the
/// item and, for a type, its destructor.
fn pieces_of<'a>(info: &'a FileInfo, node: SyntaxNode<'a>) -> Vec<Piece<'a>> {
    let name = direct_tokens(node).find(is_ident).map(|token| token.text());
    let destructors = info
        .tree()
        .into_iter()
        .flat_map(|tree| child_nodes(tree.root()))
        .filter(|item| {
            item.kind() == SyntaxKind::DropFn
                && matches!(node.kind(), SyntaxKind::Struct | SyntaxKind::Enum)
                && direct_tokens(*item)
                    .find(is_ident)
                    .map(|token| token.text())
                    == name
        });
    std::iter::once(node)
        .chain(destructors)
        .map(|node| {
            let text = info.text();
            let end = node.text_range().end;
            Piece {
                info,
                node,
                start: extent_start(node),
                end: if last_on_line(text, end) {
                    // A comment after it on its line.
                    let line = line_end(text, end);
                    end + text[end as usize..line as usize].trim_end().len() as u32
                } else {
                    end
                },
            }
        })
        .collect()
}

pub(crate) fn move_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let to = string_arg(arguments, "to")?;
    let policy = policy_argument(arguments)?;
    let chosen_names = bindings(arguments)?;
    let make_public = arguments.get("makePub") == Some(&json!(true));
    module_file(to)?;
    names_given(arguments, "name")?;
    for key in ["with", "after", "before"] {
        if arguments.contains_key(key) {
            names_given(arguments, key)?;
        }
    }
    one_anchor(arguments)?;

    with_program(root, |program, analysis, timing| {
        let paths = Paths::new(analysis);
        let items = &paths.items;
        let target = Target::find(&paths, Path::new(root), to)?;
        let mut moved = selected(items, arguments, "name")?;
        if arguments.contains_key("with") {
            moved.extend(selected(items, arguments, "with")?);
            moved.sort_by_key(|declaration| declaration.location);
            moved.dedup_by(|a, b| a.id == b.id);
        }
        let anchor = anchored(items, arguments, &target)?;
        let (there, moved): (Vec<_>, Vec<_>) = moved
            .into_iter()
            .partition(|declaration| *declaration.id.module == *target.logical);
        let already = there
            .iter()
            .map(|declaration| handle(items, &declaration.id))
            .collect::<Vec<_>>();
        if moved.is_empty() {
            let mut result = json!({
                "moved": [],
                "to": target.shown,
                "already": names(already),
                "note": "nothing to move: every one is declared there",
                "behaviourChanged": false,
            });
            result["time"] = timing.value(analysis);
            return Ok(result);
        }
        let mut pieces = Vec::new();
        let root_file = std::fs::canonicalize(root).ok();
        for declaration in &moved {
            let name = handle(items, &declaration.id);
            let place = declaration
                .location
                .and_then(|(file, ..)| analysis.file(file))
                .zip(items.node(declaration));
            let Some((info, node)) = place else {
                return Err(Refusal::new(
                    "no-declaration-site",
                    format!("`{name}` has no text"),
                ));
            };
            let why = if declaration.imports.is_some() {
                Some("is an import, which every file has its own of")
            } else if &*declaration.id.name == "main"
                && std::fs::canonicalize(&info.physical).ok() == root_file
            {
                Some("is where the program starts, which must be in the root file")
            } else {
                None
            };
            if let Some(why) = why {
                return Err(Refusal::new("not-movable", format!("`{name}` {why}")));
            }
            pieces.extend(pieces_of(info, node));
        }
        pieces.sort_by_key(|piece| (piece.info.file, piece.start));

        let uses = paths.uses();
        let mut imports: HashMap<&str, Vec<&ResolvedDeclaration>> = HashMap::new();
        for declaration in &analysis.resolved.declarations {
            if declaration.imports.is_some() {
                let module = &*declaration.id.module;
                imports.entry(module).or_default().push(declaration);
            }
        }
        let mut plan = Move {
            analysis,
            paths: &paths,
            uses: &uses,
            imports,
            target,
            moved,
            pieces,
            bindings: chosen_names,
            added: BTreeMap::new(),
            edits: BTreeMap::new(),
            kept: Vec::new(),
            inner: BTreeMap::new(),
            replaced: Vec::new(),
            private: BTreeMap::new(),
            decisions: Vec::new(),
            dropped: BTreeSet::new(),
            rebound: BTreeMap::new(),
            used: BTreeSet::new(),
        };
        plan.check_names()?;
        plan.check_bindings()?;
        plan.check_covered()?;

        // Uses elsewhere, then the paths in what moves.
        let mut left = Vec::new();
        let mut public = BTreeSet::new();
        let mut rewritten = 0usize;
        for found in &uses {
            if plan.piece(found.info.file, found.start()).is_some() {
                plan.inside(found);
                continue;
            }
            let Some((end, name)) = found.end.filter(|(end, _)| plan.moves(end)) else {
                continue;
            };
            let in_alias = plan.replaced.iter().any(|alias| {
                alias.location.is_some_and(|(file, start, end)| {
                    file == found.info.file && start <= found.start() && found.start() < end
                })
            });
            if in_alias {
                continue;
            }
            if directory(found.info).as_ref() != Some(&plan.target.directory) {
                public.insert(&end.id);
            }
            if !found.checked && policy != "include" {
                left.push(found);
                if policy == "skip" {
                    continue;
                }
            }
            plan.outside(found, name);
            rewritten += 1;
        }
        plan.check_carried();
        if policy == "refuse" && !left.is_empty() {
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "code the compiler could not check, such as a generic function nothing calls or one with errors, uses what moves at {}; pass unverified: \"include\" to change that too, or \"skip\" to leave it, where it no longer compiles",
                    counted(left.len(), "site")
                ),
            )
            .with(listed(left.iter().map(|found| place(found)).collect())));
        }
        if !plan.decisions.is_empty() {
            let decisions = std::mem::take(&mut plan.decisions);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "{} cannot be written for {} without a choice; nothing was written",
                    counted(decisions.len(), "use"),
                    plan.target.shown
                ),
            )
            .with(listed(decisions)));
        }
        let companions = plan
            .companions()
            .into_iter()
            .map(|declaration| handle(items, &declaration.id))
            .collect::<Vec<_>>();

        // What must be pub now.
        let mut made_public = Vec::new();
        let private = std::mem::take(&mut plan.private);
        if !private.is_empty() {
            let shown = private
                .keys()
                .map(|id| handle(items, id))
                .collect::<Vec<_>>();
            let foreign = private
                .values()
                .any(|declaration| plan.file_of(declaration).is_none_or(|info| !info.editable));
            if !make_public || foreign {
                let mut detail = json!({"private": names(shown.clone())});
                if !companions.is_empty() {
                    detail["with"] = names(companions);
                }
                return Err(Refusal::new(
                    "needs-pub",
                    format!(
                        "what moves uses {}, private to another directory; {}; nothing was written",
                        naming(shown.iter().map(String::as_str)),
                        if foreign {
                            "one of them is outside the root's directory, which this tool does not change"
                        } else {
                            "makePub: true makes them pub, or move them along with with: [..]"
                        }
                    ),
                )
                .with(detail));
            }
            for declaration in private.values() {
                plan.publish(declaration);
            }
            made_public.extend(shown);
        }
        for alias in plan.replaced.clone() {
            if alias.is_public {
                let end = plan.alias(alias).and_then(|found| found.end);
                public.extend(end.map(|(end, _)| &end.id));
            }
        }
        for declaration in plan.moved.clone() {
            if public.contains(&declaration.id) && !declaration.is_public {
                plan.publish(declaration);
                made_public.push(declaration.id.name.to_string());
            }
        }

        // A file that nothing imports is not part of the program.
        let mut review = Vec::new();
        let target_module = plan.target.logical.clone();
        let reached = plan.target.info.is_some()
            || plan
                .added
                .values()
                .flatten()
                .any(|added| added.means == target_module)
            || uses.iter().any(|found| {
                matches!(found.head, Head::Import(_))
                    && found.end.is_some_and(|(end, _)| plan.moves(end))
                    && found.through.is_empty()
                    && plan.piece(found.info.file, found.start()).is_none()
                    && !left.iter().any(|left| {
                        left.start() == found.start() && left.info.file == found.info.file
                    })
            });
        if !reached {
            let from = plan.pieces[0].info;
            let path = plan.target.path.clone();
            let name = plan
                .import(from.file, &target_module, &path)
                .map_err(|why| {
                    Refusal::new(
                        "needs-decision",
                        format!(
                            "nothing else uses what moves, so {} must import the new file: {why}",
                            from.path
                        ),
                    )
                })?;
            review.push(format!(
                "{}: imports `{name}` only to keep {} in the program",
                from.path, plan.target.shown
            ));
        }

        for alias in &plan.replaced {
            review.push(format!(
                "{}: the alias `{}` there is replaced by what moved",
                plan.target.shown, alias.id.name
            ));
        }
        if !companions.is_empty() {
            review.push(format!(
                "only what moved uses {}; with: [..] takes them along",
                naming(companions.iter().map(String::as_str))
            ));
        }
        let unreached = plan
            .moved
            .iter()
            .filter(|declaration| declaration.id.kind == "function" && !declaration.analysed)
            .map(|declaration| &*declaration.id.name)
            .collect::<Vec<_>>();
        if !unreached.is_empty() {
            review.push(format!(
                "the compiler can check neither the old body nor the new one of {}: generic and called by nothing, or with errors",
                naming(unreached.into_iter())
            ));
        }

        let added = plan
            .added
            .iter()
            .flat_map(|(file, added)| {
                let shown = plan
                    .file_info(*file)
                    .map_or(&plan.target.shown, |info| &info.path);
                added
                    .iter()
                    .map(move |added| format!("{shown}: const {} = {};", added.name, added.value))
            })
            .collect::<Vec<_>>();
        let unused = plan.unused_imports();
        let mut behaviour = vec![
            "results stay the same: the same declarations run, and every name the compiler resolved still means what it did".to_owned(),
            "only file names and lines change, in diagnostics and in a failed test's report".to_owned(),
        ];
        let cycles = plan.cycles();
        if !cycles.is_empty() {
            behaviour.push(format!(
                "{} now import each other, directly or through others, which Rue allows (spec 10.2:4)",
                cycles.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
            ));
        }
        let sources = plan
            .pieces
            .iter()
            .map(|piece| piece.info.path.as_str())
            .collect::<BTreeSet<_>>();
        if plan.moved.iter().any(|declaration| declaration.is_public) {
            behaviour.push(format!(
                "Only this program was checked; other programs importing {} were not.",
                sources
                    .iter()
                    .take(3)
                    .copied()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }

        // The edits of each file.
        let mut edits = std::mem::take(&mut plan.edits);
        for (file, edit) in plan.departures() {
            edits.entry(file).or_default().push(edit);
        }
        for file in plan.added.keys().filter(|file| **file != plan.target.file) {
            let edit = plan
                .file_info(*file)
                .and_then(|info| plan.import_edit(info));
            edits
                .entry(*file)
                .or_default()
                .extend(edit.map(|(at, text)| TextEdit {
                    start: at,
                    end: at,
                    text,
                }));
        }
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        let mut arriving = Vec::new();
        for (edit, carried) in plan.arrival(anchor) {
            for (file, from, len, offset) in carried.spans {
                let mut at = from;
                let names = plan.rebound.range((file, from)..(file, from + len));
                let names = names.map(|((_, start), end)| (*start, *end));
                for (start, end) in names.chain([(from + len, from + len)]) {
                    options.relocated.push(Relocated {
                        file,
                        from: at,
                        len: start - at,
                        path: plan.target.path.clone(),
                        edit_start: edit.start,
                        offset: offset + (at - from),
                    });
                    at = end;
                }
            }
            arriving.push(edit);
        }
        options.kept = std::mem::take(&mut plan.kept);
        let created = plan.target.info.is_none();
        if !created {
            edits
                .entry(plan.target.file)
                .or_default()
                .append(&mut arriving);
        }
        let mut changes = fields::file_changes(analysis, edits);
        if created {
            changes.push((
                plan.target.path.clone(),
                plan.target.shown.clone(),
                String::new(),
                arriving,
            ));
        }

        let moved_names = plan
            .moved
            .iter()
            .map(|declaration| {
                let what = kind_name(&declaration.id);
                format!("{what} {}", handle(items, &declaration.id))
            })
            .collect();
        let mut result = json!({
            "moved": names(moved_names),
            "to": plan.target.shown,
            "uses": rewritten,
            "imports": {"added": names(added), "nowUnused": names(unused)},
            "behaviour": behaviour,
            "behaviourChanged": false,
        });
        if created {
            result["created"] = json!([plan.target.shown]);
        }
        if !already.is_empty() {
            result["already"] = names(already);
        }
        if !made_public.is_empty() {
            result["madePub"] = names(made_public);
        }
        if !review.is_empty() {
            result["review"] = listed(review);
        }
        if !left.is_empty() {
            result["unverified"] = listed(left.iter().map(|found| place(found)).collect());
        }
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        for (key, value) in outcome {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

impl<'a> Move<'a, '_> {
    /// Refuse a name the target has already, unless it is another name for
    /// what moves, which then takes its place.
    fn check_names(&mut self) -> Result<(), Refusal> {
        let mut taken = Vec::new();
        let mut seen = BTreeSet::new();
        for declaration in self.moved.clone() {
            let name = &*declaration.id.name;
            if !seen.insert(name) {
                taken.push(format!(
                    "`{name}` is the name of two declarations that move"
                ));
                continue;
            }
            if let Some(known) = self.declared(self.target.file, name) {
                let alias = self.alias(known).and_then(|found| found.end);
                let same = || {
                    let meaning = self.meaning(known);
                    meaning.is_some() && meaning == self.meaning(declaration)
                };
                if alias.is_some_and(|(end, _)| end.id == declaration.id) || same() {
                    self.replaced.push(known);
                } else {
                    taken.push(format!("`{name}` is a {} there", kind_name(&known.id)));
                }
                continue;
            }
            let used = self
                .target
                .info
                .and_then(|info| self.paths.undeclared(info, name, None));
            if let Some((info, token)) = used {
                taken.push(format!(
                    "`{name}` already means something else in {}",
                    label(info, token.parent())
                ));
            }
        }
        if taken.is_empty() {
            return Ok(());
        }
        Err(Refusal::new(
            "name-taken",
            format!(
                "{} cannot take {}: {}; rename first, in the same script if you like",
                self.target.shown,
                counted(taken.len(), "name"),
                taken.iter().take(3).cloned().collect::<Vec<_>>().join("; ")
            ),
        )
        .with(listed(taken)))
    }

    /// Each name in `bindings` must be for a module of the program.
    fn check_bindings(&self) -> Result<(), Refusal> {
        let unknown = self.bindings.iter().find(|(module, _)| {
            !path_ends_with(&self.target.path.to_string_lossy(), module)
                && !self
                    .analysis
                    .files
                    .iter()
                    .any(|info| path_ends_with(&info.physical.to_string_lossy(), module))
        });
        match unknown {
            Some((module, _)) => Err(Refusal::new(
                "not-in-program",
                format!("bindings: `{module}` is neither the target nor a module of the program"),
            )),
            None => Ok(()),
        }
    }

    /// Every use the compiler recorded must be one the paths found.
    fn check_covered(&self) -> Result<(), Refusal> {
        let known = self
            .uses
            .iter()
            .filter_map(|found| Some((found.info.file, found.end?.1.text_range().start)))
            .collect::<BTreeSet<_>>();
        let missed = self
            .analysis
            .sites
            .iter()
            .filter(|site| {
                matches!(&site.target, ResolvedUseTarget::Definition(id)
                    if self.moved.iter().any(|moved| moved.id == *id))
            })
            .filter(|site| site.exact && site.named && !known.contains(&(site.file, site.start)))
            .filter_map(|site| {
                let info = self.analysis.file(site.file)?;
                let token = info.tree()?.token_at_offset(site.start)?;
                Some(label(info, token.parent()))
            })
            .collect::<Vec<_>>();
        if missed.is_empty() {
            return Ok(());
        }
        Err(Refusal::new(
            "inexact-site",
            "the compiler reports uses of what moves that the tool cannot follow in the text; nothing was written",
        )
        .with(listed(missed)))
    }

    /// A name in what moves that its old file does not declare is the
    /// language's own, and the target must not declare it.
    fn check_carried(&mut self) {
        let mut decisions = Vec::new();
        for piece in &self.pieces {
            for token in self
                .paths
                .undeclared_names(piece.info, (piece.start, piece.end))
            {
                let name = token.text();
                let added = self
                    .added
                    .get(&self.target.file)
                    .is_some_and(|added| added.iter().any(|added| added.name == name));
                if self.declared(self.target.file, name).is_none() && !added {
                    continue;
                }
                let why = format!("`{name}` is something else in {}", self.target.shown);
                decisions.push(format!("{}: {why}", label(piece.info, token.parent())));
            }
        }
        self.decisions.extend(decisions);
    }
}
