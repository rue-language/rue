//! The programs the server retains, one per root, and their analyses.
//!
//! A program is read where it is and analysed in a private copy, the
//! *mirror*. An edit is checked by writing the edited files there and
//! analysing again, so the compiler reuses every body the edit leaves alone,
//! and once the edit is committed that analysis is the program's: the next
//! call finds it ready. Nothing a mirror holds is ever written back.
//!
//! The two have separate locks. What needs only the program's text
//! ([`with_sources`]) does not wait for an analysis that is running.
//!
//! A few programs cannot be laid out elsewhere: those that reach a file
//! through a symbolic link, or have a standard library of their own. They
//! are analysed where they are, and each edit is checked in a fresh copy. So
//! is a script's program, which is a private copy already.

use super::*;
use rue_compiler::unstable::{BodyFacts, import_target, module_declarations};
use rue_driver::{WatchInput, watch_inputs_changed};
use std::path::Component;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{MutexGuard, TryLockError};
use std::time::Duration;

/// What is kept for a root. Each has its own lock, so that work on one
/// program never waits for another's.
type Kept<T> = Arc<Mutex<Option<T>>>;

/// What is kept for the roots last asked for, by their paths, the latest
/// last.
type ByRoot<T> = OnceLock<Mutex<Vec<(PathBuf, Kept<T>)>>>;

/// How many roots something is kept for. A program holds the threads of a
/// compiler and its memory for as long as it is kept, and a process can have
/// only so many: without a limit every analysis failed after some 900 roots.
const ROOTS: usize = 8;

/// Retained programs. A request holds its program's lock for its whole run:
/// a compiler session is not shareable between threads.
static PROGRAMS: ByRoot<Program> = OnceLock::new();

fn of_root<T>(all: &ByRoot<T>, root: &Path) -> Kept<T> {
    let all = all.get_or_init(Mutex::default);
    let mut all = all.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let known = all.iter().position(|(path, _)| path == root);
    let own = match known {
        Some(index) => all.remove(index),
        None => (root.to_path_buf(), Kept::default()),
    };
    let kept = Arc::clone(&own.1);
    all.push(own);
    // One that a request is at work on stays.
    let idle = |(_, kept): &(PathBuf, Kept<T>)| Arc::strong_count(kept) == 1;
    let mut gone = Vec::new();
    while all.len() > ROOTS
        && let Some(index) = all.iter().position(idle)
    {
        gone.push(all.remove(index));
    }
    drop(all);
    kept
}

/// The root whose background analysis panicked, in which case it holds that
/// root's locks for good.
static CRASHED: OnceLock<PathBuf> = OnceLock::new();

/// Lock `mutex`, which is `root`'s. Panics when the background analysis did
/// while it held it: the request would meet the same panic in its own
/// analysis.
fn lock<'a, T>(mutex: &'a Mutex<T>, root: &Path) -> MutexGuard<'a, T> {
    loop {
        match mutex.try_lock() {
            Ok(guard) => return guard,
            Err(TryLockError::Poisoned(poisoned)) => return poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => {}
        }
        assert!(
            CRASHED.get().is_none_or(|crashed| crashed != root),
            "the analysis of the program panicked"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

pub(crate) struct Program {
    /// The root file, as the loader names it.
    root: PathBuf,
    engine: Engine,
    /// Where its mirror would be laid out, if there is nowhere to put one.
    unplaced: Option<Layout>,
    analysis: Option<Arc<Analysis>>,
    /// What [`Self::analysis`] was last found to be of.
    followed: Option<Arc<Sources>>,
    /// The program as the last edit checked in the mirror leaves it.
    edited: Option<Arc<Analysis>>,
    /// What the last analysis in the mirror read outside it: the standard
    /// library.
    outside: Vec<WatchInput>,
    /// The last edit set checked and the new diagnostics it found, so a
    /// commit of the same edits to unchanged files need not check them again.
    pub(crate) last_check: Option<(u64, Vec<String>, Value)>,
}

/// Where a program is analysed.
enum Engine {
    InPlace(Box<FilesystemCompilerHost>),
    Mirror(Box<Mirror>),
}

impl Program {
    pub(crate) fn root_path(&self) -> &Path {
        &self.root
    }
}

// --- The sources on disk ---------------------------------------------------

/// The files of a program as they are on disk, parsed and not analysed. The
/// standard library's are only those its files import.
pub(crate) struct Sources {
    root: PathBuf,
    pub(crate) files: Vec<FileInfo>,
    /// What the files' imports resolved to.
    imports: rue_compiler::ImportDiscoveryView,
    declarations: OnceLock<(Vec<Declared>, Bindings)>,
}

/// The module that each constant that stands for one does, by the module and
/// the name of the constant.
type Bindings = HashMap<(String, String), String>;

/// A declaration of a program that is not analysed: its file, by position,
/// its identity, and its source range.
type Declared = (usize, ResolvedDefinitionId, (u32, u32));

/// What a constant's initialiser names: a module, or a constant of one.
enum Bound {
    Import(String),
    Path(Vec<String>),
}

impl Sources {
    /// The program's declarations, each with its file and source range.
    pub(super) fn declarations(
        &self,
    ) -> impl Iterator<Item = (&FileInfo, &ResolvedDefinitionId, (u32, u32))> {
        self.declared()
            .0
            .iter()
            .map(|(file, id, range)| (&self.files[*file], id, *range))
    }

    fn declared(&self) -> &(Vec<Declared>, Bindings) {
        self.declarations.get_or_init(|| self.find_declarations())
    }

    /// The module that the constant `name` of `module` stands for.
    pub(super) fn imported(&self, module: &str, name: &str) -> Option<&str> {
        let key = (module.to_owned(), name.to_owned());
        self.declared().1.get(&key).map(String::as_str)
    }

    pub(super) fn root(&self) -> &Path {
        &self.root
    }

    fn find_declarations(&self) -> (Vec<Declared>, Bindings) {
        let mut bindings = Bindings::new();
        let mut declared = Vec::new();
        let mut constants = HashMap::new();
        for (index, info) in self.files.iter().enumerate() {
            for (id, range) in module_declarations(&info.module) {
                if id.kind == "const"
                    && let Some(bound) = info.tree().and_then(|tree| bound(tree, range))
                {
                    let key = (id.module.to_string(), id.name.to_string());
                    constants.insert(key, (index, bound));
                }
                declared.push((index, id, range));
            }
        }
        for (_, id, _) in &mut declared {
            if id.kind == "const"
                && let Some(target) = self.binds(&constants, &id.module, &id.name, 0)
            {
                bindings.insert((id.module.to_string(), id.name.to_string()), target);
                id.kind = "module";
            }
        }
        (declared, bindings)
    }

    /// The module that the constant `name` of `module` stands for, directly
    /// or through other constants.
    fn binds(
        &self,
        constants: &HashMap<(String, String), (usize, Bound)>,
        module: &str,
        name: &str,
        depth: usize,
    ) -> Option<String> {
        // Deeper is a cycle, which is an error.
        if depth > 32 {
            return None;
        }
        let (file, bound) = constants.get(&(module.to_owned(), name.to_owned()))?;
        match bound {
            Bound::Import(specifier) => {
                let importer = &self.files[*file].module;
                import_target(&self.imports, importer, specifier).map(str::to_owned)
            }
            Bound::Path(names) => names.iter().try_fold(module.to_owned(), |module, name| {
                self.binds(constants, &module, name, depth + 1)
            }),
        }
    }
}

/// What the initialiser of the constant at `range` names, if it is an import
/// or a path.
fn bound(tree: &SyntaxTree, range: (u32, u32)) -> Option<Bound> {
    let (node, ..) = declaration_name(tree, range.0, range.1)?;
    let tokens = node
        .tokens()
        .skip_while(|token| token.text() != "=")
        .skip(1)
        .map(|token| token.text())
        .take_while(|text| *text != ";")
        .collect::<Vec<_>>();
    if let Some(call) = tokens.concat().strip_prefix("@import(") {
        let specifier = call.strip_suffix(')')?.trim_end_matches(',');
        let specifier = specifier.strip_prefix('"')?.strip_suffix('"')?;
        return Some(Bound::Import(specifier.to_owned()));
    }
    let names = tokens.iter().step_by(2);
    let path = tokens.len() % 2 == 1
        && names.clone().all(|name| valid_identifier(name))
        && tokens.iter().skip(1).step_by(2).all(|dot| *dot == ".");
    path.then(|| Bound::Path(names.map(|name| (*name).to_owned()).collect()))
}

/// How a program's files sit, when a copy can be laid out the same.
#[derive(Clone, PartialEq, Eq)]
struct Layout {
    /// The directory that holds every file of the program.
    base: PathBuf,
    /// The root, relative to it.
    root: PathBuf,
}

/// A host that reads a program on disk, what it last read, and the files it
/// read and looked for then.
struct Reader {
    host: FilesystemCompilerHost,
    last: Option<(Arc<Sources>, Vec<WatchInput>)>,
}

fn canonical_root(root: &str) -> Result<PathBuf, Refusal> {
    std::fs::canonicalize(root).map_err(|error| Refusal::new("io", format!("{root}: {error}")))
}

/// The program at `root` as it is on disk now, and whether this is the first
/// time it is read.
fn read_sources(root: &str) -> Result<(Arc<Sources>, bool), Refusal> {
    static READERS: ByRoot<Reader> = OnceLock::new();
    let key = canonical_root(root)?;
    let reader = of_root(&READERS, &key);
    let mut reader = lock(&reader, &key);
    let cold = reader.is_none();
    if cold {
        let host = open_host(root)?;
        *reader = Some(Reader { host, last: None });
    }
    let Reader { host, last } = reader.as_mut().expect("present");
    // Looking whether a file changed is much quicker than reading again.
    if let Some((sources, inputs)) = last
        && !watch_inputs_changed(inputs)
    {
        return Ok((Arc::clone(sources), cold));
    }
    *last = None;
    if !cold {
        host.reobserve().map_err(load_refusal)?;
    }
    refuse_open_imports(host)?;
    let sources = Arc::new(Sources {
        root: host.root_path().to_path_buf(),
        files: files_of(host, None)?,
        imports: host.discovery_revision().clone(),
        declarations: OnceLock::new(),
    });
    *last = Some((Arc::clone(&sources), host.watch_inputs()));
    Ok((sources, cold))
}

pub(super) fn revision_of(host: &FilesystemCompilerHost) -> Option<rue_compiler::SourceRevision> {
    host.syntax().map(|syntax| syntax.source_revision().clone())
}

/// Run `work` on the parsed files of the program at `root`, which it does
/// not analyse.
pub(crate) fn with_sources<T>(
    root: &str,
    work: impl FnOnce(&Sources, Timing) -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    refuse_if_checking()?;
    let started = Instant::now();
    let (sources, cold) = read_sources(root)?;
    let timing = Timing {
        started,
        cold,
        reused: true,
        ready: Instant::now(),
    };
    work(&sources, timing)
}

/// `path` without its `.` and `..` components, by name alone.
fn plain(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    out
}

/// How the program's files can be laid out elsewhere. None when a copy would
/// not be the same program: a file is reached through a link, or the project
/// holds a standard library.
fn layout(root: &Path, files: &[FileInfo]) -> Option<Layout> {
    let directory = std::fs::canonicalize(root.parent()?).ok()?;
    let real_root = std::fs::canonicalize(root).ok()?;
    if directory.join(root.file_name()?) != real_root
        || directory.join("std").symlink_metadata().is_ok()
    {
        return None;
    }
    let mut real = vec![real_root.clone()];
    for info in files.iter().filter(|info| !info.is_std) {
        let canonical = std::fs::canonicalize(&info.physical).ok()?;
        let written = match info.physical.strip_prefix(root.parent()?) {
            Ok(relative) => plain(&directory.join(relative)),
            Err(_) => plain(&info.physical),
        };
        if written != canonical {
            return None;
        }
        real.push(canonical);
    }
    let base = crate::edits::common_base(&real)?;
    let std_root =
        std::env::var_os("RUE_STD_PATH").and_then(|path| std::fs::canonicalize(path).ok());
    if std_root.is_some_and(|std| std.starts_with(&base) || base.starts_with(&std)) {
        return None;
    }
    let root = real_root.strip_prefix(&base).ok()?.to_path_buf();
    Some(Layout { base, root })
}

// --- The mirror --------------------------------------------------------------

/// The files a mirror should hold: each by its path under the program's base
/// directory, with its real path, its path as results spell it, and its text.
type Wanted<'a> = BTreeMap<PathBuf, (PathBuf, String, &'a str)>;

struct Mirror {
    layout: Layout,
    tree: PathBuf,
    host: Option<FilesystemCompilerHost>,
    held: BTreeSet<PathBuf>,
    _directory: tempfile::TempDir,
}

/// The mirrors' directories, removed when the process ends; none once it
/// does. One is made, and a file in one written, only under this lock, so
/// nothing comes after the removal.
static DIRECTORIES: Mutex<Option<Vec<PathBuf>>> = Mutex::new(Some(Vec::new()));

fn directories() -> MutexGuard<'static, Option<Vec<PathBuf>>> {
    DIRECTORIES
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Do `work` on the mirrors' directories, unless the process is ending.
fn unless_ending<T>(
    work: impl FnOnce(&mut Vec<PathBuf>) -> std::io::Result<T>,
) -> Result<T, Refusal> {
    match directories().as_mut() {
        Some(directories) => work(directories).map_err(io),
        None => Err(Refusal::new("io", "the server is ending")),
    }
}

/// Remove the mirrors, whatever is running: the process ends.
pub(crate) fn end() {
    for directory in directories().take().into_iter().flatten() {
        let _ = std::fs::remove_dir_all(directory);
    }
}

fn io(error: std::io::Error) -> Refusal {
    Refusal::new("io", error.to_string())
}

impl Mirror {
    fn new(layout: Layout) -> Result<Self, Refusal> {
        let directory = unless_ending(|directories| {
            let directory = crate::batch::private_directory("rue-mcp-program-")?;
            directories.push(directory.path().to_path_buf());
            Ok(directory)
        })?;
        Ok(Self {
            layout,
            tree: std::fs::canonicalize(directory.path()).map_err(io)?,
            host: None,
            held: BTreeSet::new(),
            _directory: directory,
        })
    }

    /// Make the mirror hold `wanted` and nothing else, and the compiler, when
    /// it has read it before, see that.
    fn hold(&mut self, wanted: &Wanted<'_>) -> Result<(), Refusal> {
        let changed = self.write(wanted)?;
        if better_fresh(changed, wanted.len()) {
            self.host = None;
        }
        match &mut self.host {
            Some(host) => host.reobserve().map_err(load_refusal),
            None => {
                let root = self.tree.join(&self.layout.root);
                self.host = Some(open_host(&root.to_string_lossy())?);
                Ok(())
            }
        }
    }

    /// Write what `wanted` has otherwise, and count the files.
    fn write(&mut self, wanted: &Wanted<'_>) -> Result<usize, Refusal> {
        let mut changed = 0;
        for gone in self.held.iter().filter(|path| !wanted.contains_key(*path)) {
            std::fs::remove_file(self.tree.join(gone)).map_err(io)?;
            changed += 1;
        }
        self.held.retain(|path| wanted.contains_key(path));
        for (path, (_, _, text)) in wanted {
            let target = self.tree.join(path);
            if self.held.contains(path)
                && std::fs::read(&target).is_ok_and(|bytes| bytes == text.as_bytes())
            {
                continue;
            }
            unless_ending(|_| {
                std::fs::create_dir_all(target.parent().unwrap_or(&self.tree))?;
                std::fs::write(&target, text)
            })?;
            self.held.insert(path.clone());
            changed += 1;
        }
        Ok(changed)
    }

    /// Analyse `wanted`, with every path in the outcome the real one.
    fn analyse(&mut self, wanted: &Wanted<'_>) -> Result<Analysis, Refusal> {
        let outcome = self.hold(wanted);
        let tree = self.tree.clone();
        let place = |physical: &Path| placed(wanted, &tree, physical);
        outcome
            .and_then(|()| analyse(self.host.as_mut().expect("opened"), Some(&place)))
            .map_err(|refusal| self.outward(refusal))
    }

    /// `refusal` with the mirror's paths as the real ones.
    fn outward(&self, mut refusal: Refusal) -> Refusal {
        fn each(value: &mut Value, change: &dyn Fn(&str) -> String) {
            match value {
                Value::String(text) => *text = change(text),
                Value::Array(items) => items.iter_mut().for_each(|item| each(item, change)),
                Value::Object(fields) => fields.values_mut().for_each(|field| each(field, change)),
                _ => {}
            }
        }
        let (tree, base) = (
            self.tree.to_string_lossy(),
            self.layout.base.to_string_lossy(),
        );
        let change = |text: &str| text.replace(&*tree, &base);
        each(&mut refusal.detail, &change);
        refusal.message = change(&refusal.message);
        refusal
    }
}

impl Drop for Mirror {
    fn drop(&mut self) {
        if let Some(directories) = directories().as_mut() {
            directories.retain(|directory| directory != self._directory.path());
        }
    }
}

/// Where the file at `physical` of the mirror `tree`, which holds `wanted`,
/// really is, and how results spell that.
fn placed(wanted: &Wanted<'_>, tree: &Path, physical: &Path) -> Option<(PathBuf, String)> {
    let (real, shown, _) = wanted.get(&plain(physical.strip_prefix(tree).ok()?))?;
    Some((real.clone(), shown.clone()))
}

/// `files` as a mirror of `base` holds them, with their texts changed to
/// those of `edited`: real path, path as results spell it, text. Those of
/// `removed`, by their real paths, are left out.
fn wanted<'a>(
    files: &'a [FileInfo],
    edited: &'a [(PathBuf, String, String)],
    removed: &[PathBuf],
    base: &Path,
) -> Wanted<'a> {
    let real = |physical: &Path| {
        std::fs::canonicalize(physical)
            .ok()
            .or_else(|| {
                // A file the edit creates, in a directory that is there.
                let directory = std::fs::canonicalize(physical.parent()?).ok()?;
                Some(directory.join(physical.file_name()?))
            })
            .and_then(|path| path.strip_prefix(base).ok().map(Path::to_path_buf))
    };
    let mut wanted = files
        .iter()
        .filter(|info| !info.is_std)
        .filter_map(|info| {
            let entry = (info.physical.clone(), info.path.clone(), info.text());
            Some((real(&info.physical)?, entry))
        })
        .collect::<Wanted<'a>>();
    for (physical, shown, text) in edited {
        if let Some(path) = real(physical) {
            let new = || (physical.clone(), shown.clone(), "");
            wanted.entry(path).or_insert_with(new).2 = text;
        }
    }
    for path in removed.iter().filter_map(|path| real(path)) {
        wanted.remove(&path);
    }
    wanted
}

/// Whether a compiler that has analysed a program of `files` files does better
/// to start over than to take in that `changed` of them are others now. What
/// it keeps costs more to bring up to date, a file, than to make again: on
/// 803 files it took 1.5 s for 20 of them, 2.2 s for 60, 4.2 s for 150 and 12 s
/// for 678, and 2.8 s afresh.
fn better_fresh(changed: usize, files: usize) -> bool {
    const FEW: usize = 16;
    changed > FEW && changed * 10 > files
}

/// Whether `analysis` is of these files as they are.
fn is_of(analysis: &Analysis, files: &[FileInfo]) -> bool {
    let own = |files: &[FileInfo]| {
        files
            .iter()
            .filter(|info| !info.is_std)
            .map(|info| (info.physical.clone(), (info.path.clone(), info.editable)))
            .collect::<BTreeMap<_, _>>()
    };
    let text = |files: &'_ [FileInfo], path: &Path| {
        files
            .iter()
            .find(|info| info.physical == path)
            .map(|info| info.text().to_owned())
    };
    let known = own(&analysis.files);
    known == own(files)
        && known
            .keys()
            .all(|path| text(&analysis.files, path) == text(files, path))
}

// --- Analysed programs ---------------------------------------------------------

/// What tools are refused with while only their arguments are checked.
const ARGUMENTS_CHECKED: &str = "arguments-checked";

thread_local! {
    static CHECKING_ARGUMENTS: Cell<bool> = const { Cell::new(false) };
}

fn refuse_if_checking() -> Result<(), Refusal> {
    if CHECKING_ARGUMENTS.get() {
        return Err(Refusal::new(
            ARGUMENTS_CHECKED,
            "the arguments are well formed",
        ));
    }
    Ok(())
}

/// Why `tool` refuses `arguments` whatever the program: every tool checks
/// what it can of them before it asks for the program.
pub(crate) fn bad_arguments(
    tool: fn(&Map<String, Value>) -> ToolResult,
    arguments: &Map<String, Value>,
) -> Option<Refusal> {
    CHECKING_ARGUMENTS.set(true);
    let outcome = tool(arguments);
    CHECKING_ARGUMENTS.set(false);
    outcome
        .err()
        .filter(|refusal| refusal.reason != ARGUMENTS_CHECKED)
}

/// Run `work` against the retained program for `root`, reading its files
/// again first and analysing only when they changed.
pub(crate) fn with_program<T>(
    root: &str,
    work: impl FnOnce(&mut Program, &Arc<Analysis>, Timing) -> Result<T, Refusal>,
) -> Result<T, Refusal> {
    refuse_if_checking()?;
    let started = Instant::now();
    let key = canonical_root(root)?;
    let program = of_root(&PROGRAMS, &key);
    let mut program = lock(&program, &key);
    // A script's program is a private copy already.
    let sources = if crate::edits::in_place() {
        None
    } else {
        Some(read_sources(root)?.0)
    };
    let layout = sources
        .as_ref()
        .and_then(|sources| layout(&sources.root, &sources.files));
    let fits = program
        .as_ref()
        .is_some_and(|program| match (&program.engine, &layout) {
            (Engine::Mirror(mirror), Some(layout)) => mirror.layout == *layout,
            (Engine::InPlace(_), layout) => program.unplaced == *layout,
            (Engine::Mirror(_), None) => false,
        });
    if !fits {
        *program = None;
        // Reading a program works where no directory can be created.
        let mirror = layout.clone().and_then(|layout| Mirror::new(layout).ok());
        let unplaced = layout.filter(|_| mirror.is_none());
        let (path, engine) = match (&sources, mirror) {
            (Some(sources), Some(mirror)) => {
                (sources.root.clone(), Engine::Mirror(Box::new(mirror)))
            }
            _ => {
                let host = open_host(root)?;
                let path = host.root_path().to_path_buf();
                (path, Engine::InPlace(Box::new(host)))
            }
        };
        *program = Some(Program {
            root: path,
            engine,
            unplaced,
            analysis: None,
            followed: None,
            edited: None,
            outside: Vec::new(),
            last_check: None,
        });
    }
    let program = program.as_mut().expect("present");
    let reused = match &sources {
        Some(sources) if matches!(program.engine, Engine::Mirror(_)) => program.follow(sources)?,
        _ => program.follow_in_place(fits && !crate::edits::is_settled(), sources.as_deref())?,
    };
    let analysis = program.analysis.clone().expect("analysed");
    let timing = Timing {
        started,
        cold: !fits,
        reused,
        ready: Instant::now(),
    };
    SPENT.set(None);
    work(program, &analysis, timing)
}

impl Program {
    /// Make the analysis that of `sources`, the program as it is now. True
    /// when one was at hand.
    fn follow(&mut self, sources: &Arc<Sources>) -> Result<bool, Refusal> {
        let files = &sources.files;
        let is = |analysis: &Option<Arc<Analysis>>| {
            let analysis = analysis.as_ref();
            analysis.is_some_and(|analysis| is_of(analysis, files))
        };
        let known = self.followed.as_ref();
        let known = known.is_some_and(|known| Arc::ptr_eq(known, sources));
        let current = known && self.analysis.is_some() || is(&self.analysis);
        if !current {
            let edited = self.edited.take();
            self.analysis = if is(&edited) { edited } else { None };
        }
        self.followed = Some(Arc::clone(sources));
        if self.analysis.is_some() && !watch_inputs_changed(&self.outside) {
            return Ok(true);
        }
        (self.analysis, self.edited) = (None, None);
        self.analysis = Some(self.analyse_mirrored(files, &[], &[])?);
        Ok(false)
    }

    fn analyse_mirrored(
        &mut self,
        files: &[FileInfo],
        edited: &[(PathBuf, String, String)],
        removed: &[PathBuf],
    ) -> Result<Arc<Analysis>, Refusal> {
        let Engine::Mirror(mirror) = &mut self.engine else {
            unreachable!("only a mirror holds edited files");
        };
        let base = mirror.layout.base.clone();
        let analysis = mirror.analyse(&wanted(files, edited, removed, &base))?;
        let host = mirror.host.as_ref().expect("opened");
        let inputs = host.watch_inputs().into_iter();
        self.outside = inputs
            .filter(|input| !input.requested_path().starts_with(&mirror.tree))
            .collect();
        Ok(Arc::new(analysis))
    }

    /// The program with the texts of `edited` in place of its files': real
    /// path, path as results spell it, text; and without the files `removed`.
    /// None when the program has no mirror to hold it.
    pub(crate) fn with_edits(
        &mut self,
        edited: &[(PathBuf, String, String)],
        removed: &[PathBuf],
    ) -> Option<Result<Arc<Analysis>, Refusal>> {
        if !matches!(self.engine, Engine::Mirror(_)) {
            return None;
        }
        let now = self.analysis.clone()?;
        self.edited = None;
        let outcome = self.analyse_mirrored(&now.files, edited, removed);
        self.edited = outcome.as_ref().ok().cloned();
        Some(outcome)
    }

    /// Have the compiler hold the program of `analysis`, which is the
    /// program's own or that of the edit last checked.
    fn hold(&mut self, analysis: &Analysis) -> Result<(), Refusal> {
        match &mut self.engine {
            Engine::InPlace(host) => host.reobserve().map_err(load_refusal),
            // A dry run leaves the mirror with the edit it checked.
            Engine::Mirror(mirror) => {
                let base = mirror.layout.base.clone();
                mirror.hold(&wanted(&analysis.files, &[], &[], &base))
            }
        }
    }

    /// The compiler's facts about the analysed bodies around `places`, each a
    /// file of `analysis` and an offset. `analysis` is the program's own.
    pub(crate) fn body_facts(
        &mut self,
        analysis: &Analysis,
        places: &[(u32, u32)],
    ) -> Result<Vec<BodyFacts>, Refusal> {
        self.hold(analysis)?;
        let held = self.edited.as_deref();
        if matches!(self.engine, Engine::Mirror(_))
            && !held.is_some_and(|held| std::ptr::eq(held, analysis))
        {
            self.edited = None;
        }
        let host = match &mut self.engine {
            Engine::InPlace(host) => host.as_mut(),
            Engine::Mirror(mirror) => mirror.host.as_mut().expect("opened"),
        };
        let ids = |host: &FilesystemCompilerHost| {
            let modules = host.syntax().map(|syntax| {
                let modules = syntax.modules();
                modules
                    .map(|module| (module.path().to_owned(), module.file_id().0))
                    .collect::<HashMap<_, _>>()
            });
            modules.unwrap_or_default()
        };
        // Files are known by their paths: their numbers are the revision's.
        let now = ids(host);
        let places = places
            .iter()
            .filter_map(|(file, at)| Some((*now.get(analysis.file(*file)?.module.path())?, *at)))
            .collect::<Vec<_>>();
        let options = CompileOptions::default();
        let selections: &[&[RootSelection]] = if analysis.everywhere {
            &[&[]]
        } else {
            &[&[RootSelection::Executable], &[RootSelection::Tests]]
        };
        let mut facts: Vec<BodyFacts> = Vec::new();
        for selection in selections {
            let found = host.unstable_body_facts(&options, selection, &places);
            for found in found.unwrap_or_default() {
                if !facts.contains(&found) {
                    facts.push(found);
                }
            }
        }
        let was = now.iter().filter_map(|(path, id)| {
            let info = analysis.files.iter();
            let mut info = info.filter(|info| info.module.path() == path);
            Some((*id, info.next()?.file))
        });
        let was = was.collect::<HashMap<_, _>>();
        facts.retain(|facts| was.contains_key(&facts.file));
        for facts in &mut facts {
            facts.file = was[&facts.file];
        }
        Ok(facts)
    }

    /// [`Self::follow`] for a program analysed where it is. `open` is false
    /// when it was opened just now. `sources` is the program as it is, where
    /// it can have become another one with the same text: a file moved behind
    /// a link is no longer the project's.
    fn follow_in_place(&mut self, open: bool, sources: Option<&Sources>) -> Result<bool, Refusal> {
        let Engine::InPlace(host) = &mut self.engine else {
            unreachable!("a mirrored program's files are read first");
        };
        if open {
            host.reobserve().map_err(load_refusal)?;
        }
        // While an import finds no file the revision stays the last one that
        // was whole, and so would its analysis.
        refuse_open_imports(host)?;
        let revision = revision_of(host);
        let at_hand = self.analysis.as_ref().is_some_and(|analysis| {
            revision.is_some()
                && analysis.revision == revision
                && sources.is_none_or(|sources| is_of(analysis, &sources.files))
        });
        if !at_hand {
            self.analysis = Some(Arc::new(analyse(host, None)?));
        }
        Ok(at_hand)
    }

    /// Read again the files of a script's private copy, `changed` of which an
    /// edit has changed, and analyse them as they are now.
    pub(crate) fn reanalyse(&mut self, changed: usize) -> Result<Arc<Analysis>, Refusal> {
        let files = self.analysis.as_ref().map_or(0, |analysis| {
            let own = analysis.files.iter().filter(|info| !info.is_std);
            own.count()
        });
        let fresh = better_fresh(changed, files);
        if fresh {
            self.engine = Engine::InPlace(Box::new(open_host(&self.root.to_string_lossy())?));
        }
        self.follow_in_place(!fresh, None)?;
        Ok(self.analysis.clone().expect("analysed"))
    }
}

/// The program at `root`, analysed where it is and not retained.
pub(crate) fn analyse_once(root: &str) -> Result<(Program, Arc<Analysis>), Refusal> {
    let mut host = open_host(root)?;
    let analysis = Arc::new(analyse(&mut host, None)?);
    let program = Program {
        root: host.root_path().to_path_buf(),
        engine: Engine::InPlace(Box::new(host)),
        unplaced: None,
        analysis: Some(Arc::clone(&analysis)),
        followed: None,
        edited: None,
        outside: Vec::new(),
        last_check: None,
    };
    Ok((program, analysis))
}

thread_local! {
    /// The root this thread analyses in the background.
    static IN_BACKGROUND: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

/// Whether this thread analyses in the background.
pub(crate) fn in_background() -> bool {
    IN_BACKGROUND.with_borrow(Option::is_some)
}

/// Keep the process from ending with a panic of the background analysis,
/// which no request has asked for yet: the thread stays in its panic, with
/// its locks, and the first request that needs them panics.
pub(crate) fn outlive_background_panic() -> ! {
    if let Some(root) = IN_BACKGROUND.take() {
        let _ = CRASHED.set(root);
    }
    loop {
        std::thread::park();
    }
}

/// Analyse the program at `root` in the background, if nothing else is at
/// work on one, so that the next call which needs the analysis finds it.
pub(crate) fn warm(root: &str) {
    static WARMING: AtomicBool = AtomicBool::new(false);
    if WARMING.swap(true, Ordering::SeqCst) {
        return;
    }
    let root = root.to_owned();
    let thread = std::thread::Builder::new().stack_size(crate::WORKER_STACK);
    let started = thread.spawn(move || {
        // What is wrong with the program is for the call that asks for it.
        if let Ok(key) = canonical_root(&root) {
            IN_BACKGROUND.set(Some(key));
            let _ = with_program(&root, |_, _, _| Ok(()));
        }
        WARMING.store(false, Ordering::SeqCst);
    });
    if started.is_err() {
        WARMING.store(false, Ordering::SeqCst);
    }
}

/// The files the program at `root` reads, the root included, as absolute
/// paths: found by loading its sources, without analysing them. The
/// standard library is acquired only by analysis, so it is not listed. A
/// source reached through a symbolic link is refused: a copy of the program
/// laid out by real paths would not reach it.
pub(crate) fn program_sources(root: &str) -> Result<Vec<PathBuf>, Refusal> {
    let host = open_host(root)?;
    let linked = |path: &Path| {
        path.symlink_metadata()
            .is_ok_and(|metadata| metadata.file_type().is_symlink())
    };
    let refuse = |path: &Path| {
        Refusal::new(
            "symlinked-source",
            format!(
                "{} is reached through a symbolic link, which a script's copy of the program cannot reproduce",
                display_path(path)
            ),
        )
    };
    if linked(Path::new(root)) || linked(host.root_path()) {
        return Err(refuse(Path::new(root)));
    }
    let root_path = std::fs::canonicalize(host.root_path())
        .map_err(|error| Refusal::new("io", format!("{root}: {error}")))?;
    let root_dir = root_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let syntax = host
        .syntax()
        .ok_or_else(|| Refusal::new("not-parsed", "no published syntax for the program"))?;
    let mut sources = vec![root_path];
    for module in syntax.modules() {
        let physical = PathBuf::from(module.path());
        let physical = if physical.is_absolute() {
            physical
        } else if root_dir.join(&physical).exists() {
            root_dir.join(&physical)
        } else {
            host.resolve_path(&physical)
        };
        let Ok(canonical) = std::fs::canonicalize(&physical) else {
            continue;
        };
        // A link anywhere between the root's directory and the file.
        if linked(&physical)
            || physical
                .ancestors()
                .skip(1)
                .take_while(|ancestor| ancestor.starts_with(&root_dir) && *ancestor != root_dir)
                .any(linked)
        {
            return Err(refuse(&physical));
        }
        if !sources.contains(&canonical) {
            sources.push(canonical);
        }
    }
    Ok(sources)
}

/// What checking and writing an edit took.
#[derive(Clone, Copy, Default)]
struct Spent {
    check: Duration,
    /// The part of `check` that was the analysis of the edited program.
    analysis_ms: u128,
    write: Duration,
}

thread_local! {
    /// Of the edit this thread's call has checked, if it has.
    static SPENT: Cell<Option<Spent>> = const { Cell::new(None) };
}

fn spend(change: impl FnOnce(&mut Spent)) {
    let mut spent = SPENT.get().unwrap_or_default();
    change(&mut spent);
    SPENT.set(Some(spent));
}

/// The check of an edit took this long.
pub(crate) fn note_check(took: Duration) {
    spend(|spent| spent.check += took);
}

/// `analysis` was made to check an edit.
pub(crate) fn note_check_analysis(analysis: &Analysis) {
    spend(|spent| spent.analysis_ms += analysis.analysed_ms);
}

/// Writing an edit's files took this long.
pub(crate) fn note_write(took: Duration) {
    spend(|spent| spent.write += took);
}

#[derive(Clone, Copy)]
pub(crate) struct Timing {
    pub(crate) started: Instant,
    cold: bool,
    reused: bool,
    /// When the program was read and analysed, and the tool's own work began.
    ready: Instant,
}

impl Timing {
    /// Of an edit, also where the time went: `phases` add up to `ms`, but
    /// for rounding.
    pub(crate) fn value(&self, analysis: &Analysis) -> Value {
        let analysis_ms = if self.reused { 0 } else { analysis.analysed_ms };
        let now = Instant::now();
        let mut time = self.with(now, analysis_ms);
        if let Some(spent) = SPENT.get() {
            let before = self.ready.duration_since(self.started).as_millis();
            let own = now.duration_since(self.ready);
            time["phases"] = json!({
                // Waiting for a background analysis counts as reading.
                "read": before.saturating_sub(analysis_ms),
                "analysis": analysis_ms,
                "plan": own.saturating_sub(spent.check + spent.write).as_millis(),
                "check": spent.check.as_millis(),
                "write": spent.write.as_millis(),
            });
            time["checkAnalysisMs"] = json!(spent.analysis_ms);
        }
        time
    }

    /// For a call that needs no analysis.
    pub(crate) fn unanalysed(&self) -> Value {
        self.with(Instant::now(), 0)
    }

    fn with(&self, now: Instant, analysis_ms: u128) -> Value {
        json!({"ms": now.duration_since(self.started).as_millis(), "analysisMs": analysis_ms, "cold": self.cold, "reusedAnalysis": self.reused})
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[should_panic(expected = "the analysis of the program panicked")]
    fn a_background_panic_is_the_next_requests() {
        static HELD: Mutex<()> = Mutex::new(());
        let (held, waits) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            IN_BACKGROUND.set(Some(PathBuf::from("a.rue")));
            let _guard = lock(&HELD, Path::new("a.rue"));
            held.send(()).unwrap();
            outlive_background_panic();
        });
        waits.recv().unwrap();
        drop(lock(&HELD, Path::new("a.rue")));
    }

    /// The mirrors of one process are removed once, when it ends: after that,
    /// what the background still does leaves nothing.
    #[test]
    fn only_a_wide_edit_starts_the_compiler_afresh() {
        assert!(better_fresh(678, 803) && better_fresh(81, 803) && better_fresh(17, 17));
        assert!(!better_fresh(80, 803) && !better_fresh(16, 16) && !better_fresh(0, 0));
    }

    #[test]
    fn nothing_is_written_once_the_server_ends() {
        let layout = || Layout {
            base: PathBuf::from("/"),
            root: PathBuf::from("a.rue"),
        };
        let mut mirror = Mirror::new(layout()).ok().expect("a mirror");
        let tree = mirror.tree.clone();
        assert!(tree.is_dir());
        end();
        assert!(!tree.exists());
        let file = (PathBuf::from("/a.rue"), "a.rue".to_string(), "fn main() {}");
        let wanted = Wanted::from([(PathBuf::from("a.rue"), file)]);
        assert!(mirror.hold(&wanted).is_err());
        assert!(!tree.exists());
        assert!(Mirror::new(layout()).is_err());
    }
}
