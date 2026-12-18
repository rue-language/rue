//! Writing what a dry run checked, by its id.
//!
//! A dry run that a commit would write keeps its plan: the new text of each
//! file, the files to remove, and what every source it was checked against
//! held. `commit {root, plan}` writes that when no source changed since, so
//! the caller need not repeat the call and nothing is checked again.
//!
//! The server holds its plans in memory, and they go with it. One
//! `rue-tool` call after another shares them as files in a directory that
//! only this user can open; where it cannot be used, a dry run has no plan. A
//! script that the server runs leaves its own in the directory it is given,
//! from which the server takes it.

use crate::semantic::{Refusal, ToolResult, display_path, string_arg, with_sources};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Duration;

/// Where a script of the server's is to leave its plan.
pub(crate) const DIRECTORY: &str = "RUE_TOOL_PLANS";

/// How many plans of a program are kept.
const KEPT: usize = 8;

/// How long a plan is kept at most.
const AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a plan's id is.
const ID_LENGTH: usize = 8;

/// The largest plan kept, in bytes.
const LARGEST: usize = 32 * 1024 * 1024;

/// Files a refusal or a result names; the rest are counted.
const SHOWN: usize = 10;

/// What a dry run checked.
pub(crate) struct Plan {
    pub(crate) root: PathBuf,
    /// Each file to write, with its new text.
    pub(crate) changes: Vec<(PathBuf, String)>,
    pub(crate) removed: Vec<PathBuf>,
    /// The program's sources, and what each held.
    pub(crate) sources: Vec<(PathBuf, u64)>,
    /// Those of the standard library.
    pub(crate) library: Vec<(PathBuf, u64)>,
}

/// What stands for a source's text.
pub(crate) fn digest(text: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    text.hash(&mut hasher);
    hasher.finish()
}

/// The directory of the plans of command-line calls, as this process first
/// found it: a script moves its own temporary directory later.
pub(crate) fn directory() -> &'static Path {
    static FOUND: OnceLock<PathBuf> = OnceLock::new();
    FOUND.get_or_init(|| {
        let given = std::env::var_os(DIRECTORY).filter(|given| !given.is_empty());
        given.map_or_else(
            || std::env::temp_dir().join(format!("rue-tool-plans-{}", user())),
            PathBuf::from,
        )
    })
}

#[cfg(unix)]
fn user() -> u32 {
    // SAFETY: it only returns a number.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn user() -> u32 {
    0
}

/// Whether the directory is there, made if need be, and no one else's.
fn is_private(directory: &Path) -> bool {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let _ = builder.create(directory);
    let Ok(metadata) = directory.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != user() || metadata.mode() & 0o077 != 0 {
            return false;
        }
    }
    metadata.is_dir()
}

/// `path` from the top, its links kept.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

/// What the names of a program's plans start with.
fn prefix(root: &Path) -> String {
    format!("{:016x}-", digest(root.as_os_str().as_encoded_bytes()))
}

/// The id of a plan: a few letters and digits that stand for its contents.
fn id_of(text: &str) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghjkmnpqrstvwxyz";
    let mut rest = digest(text.as_bytes());
    let mut id = String::from("p");
    for _ in 0..7 {
        id.push(char::from(DIGITS[(rest % 32) as usize]));
        rest /= 32;
    }
    id
}

/// The plans of the server, by the prefix of their program, oldest first.
static HELD: Mutex<BTreeMap<String, Vec<(String, String)>>> = Mutex::new(BTreeMap::new());

fn held() -> MutexGuard<'static, BTreeMap<String, Vec<(String, String)>>> {
    HELD.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Keep the newest plans of a program in memory.
fn hold(prefix: &str, id: String, text: String) {
    let mut held = held();
    let own = held.entry(prefix.to_owned()).or_default();
    own.retain(|(known, _)| *known != id);
    own.push((id, text));
    let extra = own.len().saturating_sub(KEPT);
    own.drain(..extra);
    // Those of other programs go first where they take too much room.
    let size =
        |plans: &Vec<(String, String)>| plans.iter().map(|(_, text)| text.len()).sum::<usize>();
    if held.values().map(size).sum::<usize>() > 2 * LARGEST {
        held.retain(|known, _| known == prefix);
    }
}

/// Take the plan that a script of the server's left in `directory`.
pub(crate) fn adopt(directory: &Path) {
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Some((program, id)) = name.split_once('-')
            && let Ok(text) = std::fs::read_to_string(entry.path())
            && id_of(&text) == id
        {
            hold(&format!("{program}-"), id.to_owned(), text);
        }
    }
}

/// Keep a plan as a file, with the newest of its program and none too old.
fn save(directory: &Path, prefix: &str, id: &str, text: &str) -> Option<()> {
    if !is_private(directory) {
        return None;
    }
    let mut file = tempfile::NamedTempFile::new_in(directory).ok()?;
    file.write_all(text.as_bytes()).ok()?;
    file.persist(directory.join(format!("{prefix}{id}"))).ok()?;
    let mut own = Vec::new();
    for entry in std::fs::read_dir(directory).into_iter().flatten().flatten() {
        let Some(at) = entry.metadata().ok().and_then(|it| it.modified().ok()) else {
            continue;
        };
        if at.elapsed().is_ok_and(|age| age > AGE) {
            let _ = std::fs::remove_file(entry.path());
        } else if entry.file_name().to_string_lossy().starts_with(prefix) {
            own.push((at, entry.path()));
        }
    }
    own.sort();
    let extra = own.len().saturating_sub(KEPT);
    for (_, path) in own.into_iter().take(extra) {
        let _ = std::fs::remove_file(path);
    }
    Some(())
}

fn find(prefix: &str, id: &str) -> Option<String> {
    let text = if crate::cli::active() {
        let directory = directory();
        let file = directory.join(format!("{prefix}{id}"));
        std::fs::read_to_string(file)
            .ok()
            .filter(|_| is_private(directory))
    } else {
        let held = held();
        let own = held.get(prefix)?;
        let found = own.iter().find(|(known, _)| known == id);
        found.map(|(_, text)| text.clone())
    };
    text.filter(|text| id_of(text) == id)
}

fn forget(prefix: &str, id: &str) {
    if crate::cli::active() {
        let _ = std::fs::remove_file(directory().join(format!("{prefix}{id}")));
    } else if let Some(own) = held().get_mut(prefix) {
        own.retain(|(known, _)| known != id);
    }
}

impl Plan {
    /// Keep the plan, and say what it is called. None when it cannot be kept.
    pub(crate) fn keep(&self) -> Option<String> {
        let spelled = |path: &Path| absolute(path).to_str().map(str::to_owned);
        let hashed = |files: &[(PathBuf, u64)]| {
            let rows = files.iter();
            rows.map(|(path, digest)| Some(json!([spelled(path)?, digest])))
                .collect::<Option<Vec<_>>>()
        };
        let changes = self.changes.iter();
        let changes = changes
            .map(|(path, text)| Some(json!([spelled(path)?, text])))
            .collect::<Option<Vec<_>>>()?;
        let removed = self.removed.iter().map(|path| spelled(path));
        let removed = removed.collect::<Option<Vec<_>>>()?;
        let text = json!({
            "root": self.root.to_str()?,
            "changes": changes,
            "removed": removed,
            "sources": hashed(&self.sources)?,
            "library": hashed(&self.library)?,
        })
        .to_string();
        if text.len() > LARGEST {
            return None;
        }
        let id = id_of(&text);
        let prefix = prefix(&self.root);
        if crate::cli::active() {
            save(directory(), &prefix, &id, &text)?;
        } else {
            hold(&prefix, id.clone(), text);
        }
        Some(id)
    }
}

/// What a dry run's result says of its plan, to be read last: the keys of a
/// result are sorted.
pub(crate) fn offered(id: &str) -> [(&'static str, Value); 2] {
    [
        ("plan", json!(id)),
        (
            "writeIt",
            json!(format!(
                "commit {{root, plan: \"{id}\"}} writes exactly this; do not repeat the call"
            )),
        ),
    ]
}

fn unknown(id: &str, root: &str) -> Refusal {
    Refusal::new(
        "no-such-plan",
        format!(
            "no plan `{id}` is kept for {root}: the {KEPT} newest of a program are, each until it is written. Repeat the call with commit: true"
        ),
    )
}

/// The rows of `key`, each a path and a value.
fn rows<'a>(plan: &'a Value, key: &str) -> Vec<(PathBuf, &'a Value)> {
    let rows = plan[key].as_array().into_iter().flatten();
    rows.filter_map(|row| Some((PathBuf::from(row[0].as_str()?), &row[1])))
        .collect()
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Write what a dry run checked.
pub(crate) fn commit_tool(arguments: &Map<String, Value>) -> ToolResult {
    let given = string_arg(arguments, "root")?;
    let id = string_arg(arguments, "plan")?;
    if id.is_empty() || id.len() > ID_LENGTH || !id.bytes().all(|byte| byte.is_ascii_alphanumeric())
    {
        let shown = id.chars().take(ID_LENGTH).collect::<String>();
        let cut = if shown.len() < id.len() { "…" } else { "" };
        return Err(Refusal::new(
            "bad-arguments",
            format!("`{shown}{cut}` is no plan: pass the id that a dry run gave as `plan`"),
        ));
    }
    with_sources(given, |sources, timing| {
        let root = canonical(Path::new(given));
        let program = prefix(&root);
        let text = find(&program, id).ok_or_else(|| unknown(id, given))?;
        let plan: Value = serde_json::from_str(&text).map_err(|_| unknown(id, given))?;
        if plan["root"].as_str() != root.to_str() {
            return Err(unknown(id, given));
        }

        // What it was checked against: the same files, holding the same.
        let known = rows(&plan, "sources");
        let mut stale = BTreeSet::new();
        let mut held = Vec::new();
        for (path, digested) in &known {
            match std::fs::read(path) {
                Ok(bytes) if json!(digest(&bytes)) == **digested => held.push((path, bytes)),
                _ => {
                    stale.insert(path.clone());
                }
            }
        }
        for (path, digested) in rows(&plan, "library") {
            if !std::fs::read(&path).is_ok_and(|bytes| json!(digest(&bytes)) == *digested) {
                stale.insert(path);
            }
        }
        // The standard library in use is the one it was checked with: the
        // same files, holding the same.
        let library = rows(&plan, "library").into_iter();
        let then = library
            .map(|(path, digested)| (canonical(&path), digested.as_u64()))
            .collect::<BTreeSet<_>>();
        let library = sources.files.iter().filter(|info| info.is_std);
        let now = library
            .map(|info| {
                (
                    canonical(&info.physical),
                    Some(digest(info.text().as_bytes())),
                )
            })
            .collect::<BTreeSet<_>>();
        if stale.is_empty() && then != now {
            return Err(Refusal::new(
                "stale",
                "the standard library in use is not the one the dry run was checked with (RUE_STD_PATH); nothing was written. Repeat the call itself",
            )
            .with(json!({"count": 0, "files": [], "library": true})));
        }
        let before = known.iter().map(|(path, _)| canonical(path));
        let before = before.collect::<BTreeSet<_>>();
        let now = sources.files.iter().filter(|info| !info.is_std);
        let now = now
            .map(|info| canonical(&info.physical))
            .collect::<BTreeSet<_>>();
        stale.extend(now.symmetric_difference(&before).cloned());
        if !stale.is_empty() {
            let names = stale.iter().map(|path| display_path(path));
            let names = names.take(SHOWN).collect::<Vec<_>>();
            return Err(Refusal::new(
                "stale",
                format!(
                    "{} changed since the dry run; nothing was written. Repeat the call itself",
                    match names.as_slice() {
                        [name] => name.clone(),
                        _ => format!("{} files", stale.len()),
                    }
                ),
            )
            .with(json!({"count": stale.len(), "files": names})));
        }

        let directory = root.parent().unwrap_or(Path::new("."));
        let changes = rows(&plan, "changes");
        let removed = plan["removed"].as_array().into_iter().flatten();
        let removed = removed
            .filter_map(Value::as_str)
            .map(Path::new)
            .collect::<Vec<_>>();
        let within = |path: &Path| {
            let place = path.parent().map(canonical);
            canonical(path).starts_with(directory)
                && place.is_some_and(|place| place.starts_with(directory))
        };
        let written = changes.iter().map(|(path, _)| path.as_path());
        if !written.chain(removed.iter().copied()).all(within) {
            return Err(Refusal::new(
                "outside-project",
                "the plan would change a file outside the root's directory; nothing was written",
            ));
        }
        let replacements = changes
            .iter()
            .filter_map(|(path, text)| Some((path.as_path(), text.as_str()?.as_bytes())))
            .collect::<Vec<_>>();
        let held = held
            .iter()
            .map(|(path, bytes)| (path.as_path(), bytes.as_slice()))
            .collect::<Vec<_>>();
        crate::commit::commit_files(
            directory,
            &replacements,
            &removed,
            &held,
            &crate::claim_current_request,
            &crate::commit::signalled,
        )?;
        forget(&program, id);

        let files = changes.iter().map(|(path, _)| display_path(path));
        let mut result = json!({
            "committed": true,
            "plan": id,
            "files": changes.len() + removed.len(),
            "written": files.take(SHOWN).collect::<Vec<_>>(),
            "ms": timing.started.elapsed().as_millis(),
        });
        if changes.len() > SHOWN {
            result["more"] = json!(changes.len() - SHOWN);
        }
        if !removed.is_empty() {
            let removed = removed.iter().map(|path| display_path(path));
            result["removed"] = json!(removed.take(SHOWN).collect::<Vec<_>>());
        }
        Ok(result)
    })
}
