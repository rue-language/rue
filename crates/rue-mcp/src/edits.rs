//! Checked multi-file edits: apply in a private overlay, analyse, and write
//! the caller's files only when no new diagnostics appear (ADR-0099 P5, P8).
//!
//! The overlay is a mirror of the program's own (non-standard-library) files
//! under a temporary directory, analysed by a host of its own. Both live
//! only for one check, so the directory is removed on every path out of
//! it. The caller's files are never touched by a dry run.

use crate::semantic::{
    Analysis, FileInfo, Program, Refusal, TextEdit, UnreachedError, analyse_once, display_path,
};
use rue_compiler::unstable::{BodyFacts, ResolvedType, ResolvedUseTarget};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// One file's edits: its physical path, display path, the text the edits were
/// computed against, and the edits.
pub(crate) type FileChange = (PathBuf, String, String, Vec<TextEdit>);

/// Apply sorted, non-overlapping `edits` to `text`.
pub(crate) fn apply(text: &str, edits: &[TextEdit]) -> Result<String, Refusal> {
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for edit in edits {
        let (start, end) = (edit.start as usize, edit.end as usize);
        if start < cursor || end < start || end > text.len() {
            return Err(Refusal::new(
                "overlapping-edits",
                format!("edit {start}..{end} overlaps an earlier edit or leaves the file"),
            ));
        }
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            return Err(Refusal::new(
                "bad-range",
                format!("{start}..{end} splits a character"),
            ));
        }
        out.push_str(&text[cursor..start]);
        out.push_str(&edit.text);
        cursor = end;
    }
    out.push_str(&text[cursor..]);
    Ok(out)
}

/// A zero-context unified diff of one file, which the edits may create.
fn diff(path: &str, old: &str, edits: &[TextEdit], new: bool) -> String {
    let line_starts = std::iter::once(0)
        .chain(old.match_indices('\n').map(|(index, _)| index + 1))
        .collect::<Vec<_>>();
    let line_of = |offset: usize| line_starts.partition_point(|start| *start <= offset) - 1;
    // Group edits whose lines touch into hunks.
    let mut hunks: Vec<(usize, usize, Vec<&TextEdit>)> = Vec::new();
    for edit in edits {
        let first = line_of(edit.start as usize);
        let last = line_of((edit.end as usize).max(edit.start as usize));
        match hunks.last_mut() {
            Some((_, hunk_last, members)) if first <= *hunk_last + 1 => {
                *hunk_last = (*hunk_last).max(last);
                members.push(edit);
            }
            _ => hunks.push((first, last, vec![edit])),
        }
    }
    let before = if new { "/dev/null" } else { path };
    let mut out = format!("--- {before}\n+++ {path}\n");
    let mut delta: isize = 0;
    for (first, last, members) in hunks {
        let begin = line_starts[first];
        let end = line_starts.get(last + 1).copied().unwrap_or(old.len());
        let old_text = &old[begin..end];
        let local = members
            .iter()
            .map(|edit| TextEdit {
                start: edit.start - begin as u32,
                end: edit.end - begin as u32,
                text: edit.text.clone(),
            })
            .collect::<Vec<_>>();
        let new_text = apply(old_text, &local).unwrap_or_default();
        let old_lines = old_text.lines().collect::<Vec<_>>();
        let new_lines = new_text.lines().collect::<Vec<_>>();
        let new_first = first as isize + delta;
        out.push_str(&format!(
            "@@ -{},{} +{},{} @@\n",
            first + 1,
            old_lines.len(),
            new_first + 1,
            new_lines.len()
        ));
        for line in &old_lines {
            out.push('-');
            out.push_str(line);
            out.push('\n');
        }
        for line in &new_lines {
            out.push('+');
            out.push_str(line);
            out.push('\n');
        }
        delta += new_lines.len() as isize - old_lines.len() as isize;
    }
    out
}

/// Diagnostics without their positions, so moved but unchanged diagnostics
/// do not count as new. The executable and test analyses share most bodies,
/// so a diagnostic both report counts once: the count is the larger of the
/// two, not their sum.
/// `path:line:col: E0000: message` -> `path: E0000: message`.
pub(crate) fn diagnostic_key(error: &str) -> String {
    match error.split_once(": ") {
        Some((location, rest)) => {
            let path = location.split(':').next().unwrap_or(location);
            format!("{path}: {rest}")
        }
        None => error.to_owned(),
    }
}

pub(crate) fn diagnostic_keys(
    analysis_rejected: &[(&'static str, Vec<String>)],
) -> BTreeMap<String, usize> {
    let mut keys: BTreeMap<String, usize> = BTreeMap::new();
    for (_, errors) in analysis_rejected {
        let mut selection: BTreeMap<String, usize> = BTreeMap::new();
        for error in errors {
            *selection.entry(diagnostic_key(error)).or_insert(0) += 1;
        }
        for (key, count) in selection {
            let entry = keys.entry(key).or_insert(0);
            *entry = (*entry).max(count);
        }
    }
    keys
}

/// The diagnostics of `after` that `before` has none of, or fewer, by their
/// keys, and how many more. The program compiles in spite of what is wrong in
/// a function that no root reaches, so such an error is not excused by one of
/// what they do, but it is by one of the same function before the edit: what
/// did not compile may be renamed, moved and rewritten and still not compile.
fn introduced(before: &Analysis, after: &Analysis) -> BTreeMap<String, usize> {
    let known = diagnostic_keys(&before.rejected);
    let mut more = diagnostic_keys(&after.rejected);
    for (key, count) in &mut more {
        *count = count.saturating_sub(known.get(key).copied().unwrap_or(0));
    }
    // What is wrong there shows only now that every function is analysed.
    if after.everywhere && !before.everywhere {
        more.retain(|_, count| *count > 0);
        return more;
    }
    // How many functions of each name have errors, whatever module they are in.
    let broken = |analysis: &Analysis| {
        let errors = analysis.unreached_errors.iter();
        let bodies = errors.filter_map(|error| error.body.clone());
        let mut broken: HashMap<_, usize> = HashMap::new();
        for body in bodies.collect::<BTreeSet<_>>() {
            *broken.entry((body.owner, body.name)).or_default() += 1;
        }
        broken
    };
    let (was_broken, is_broken) = (broken(before), broken(after));
    let excused = |error: &UnreachedError| {
        let name = error.body.as_ref();
        name.map(|body| (body.owner.clone(), body.name.clone()))
            .is_some_and(|name| is_broken[&name] <= was_broken.get(&name).copied().unwrap_or(0))
    };
    let message = |key: &str| {
        key.split_once(": ")
            .map_or(key, |(_, rest)| rest)
            .to_owned()
    };
    // The errors there were, by their messages, less those that are still
    // there: one that moved or whose function has another name is among the
    // rest, and the same mistake made once more is not.
    let mut left: HashMap<String, usize> = HashMap::new();
    for (key, count) in &known {
        *left.entry(message(key)).or_default() += count;
    }
    for error in &before.unreached_errors {
        *left
            .entry(message(&diagnostic_key(&error.text)))
            .or_default() += 1;
    }
    let mut still = |key: &str, count: usize| {
        let left = left.entry(message(key)).or_default();
        let found = count.min(*left);
        *left -= found;
        found
    };
    for (key, count) in diagnostic_keys(&after.rejected) {
        still(&key, count);
    }
    let errors = after.unreached_errors.iter();
    let (old, others): (Vec<_>, Vec<_>) = errors.partition(|error| excused(error));
    for error in old {
        still(&diagnostic_key(&error.text), 1);
    }
    let mut unreached: BTreeMap<String, usize> = BTreeMap::new();
    for error in others {
        let key = diagnostic_key(&error.text);
        if still(&key, 1) == 0 {
            *unreached.entry(key).or_default() += 1;
        }
    }
    for (key, count) in unreached {
        let known = more.entry(key).or_default();
        *known = (*known).max(count);
    }
    more.retain(|_, count| *count > 0);
    more
}

pub(crate) fn common_base(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut base = paths.first()?.parent()?.to_path_buf();
    for path in paths {
        while !path.starts_with(&base) {
            base = base.parent()?.to_path_buf();
        }
    }
    Some(base)
}

/// Set by a script, which works on a private copy of the program: an edit
/// is checked by writing it there and re-analysing the retained program,
/// not in a fresh overlay. Every editing step of a script commits, and a
/// refused step ends the script and discards the copy, so a checked edit
/// is never put back.
static IN_PLACE: AtomicBool = AtomicBool::new(false);

pub(crate) fn check_in_place(on: bool) {
    IN_PLACE.store(on, Ordering::SeqCst);
}

pub(crate) fn in_place() -> bool {
    IN_PLACE.load(Ordering::SeqCst)
}

/// The files created by checks in place, which a script's commit adds to the
/// real tree.
static CREATED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(crate) fn created_in_place() -> Vec<PathBuf> {
    CREATED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Set by a script whose edits are to be written, so that its steps answer as
/// a commit does. Otherwise a step lists its places, as a dry run.
static WRITING: AtomicBool = AtomicBool::new(false);

pub(crate) fn writing(on: bool) {
    WRITING.store(on, Ordering::SeqCst);
}

/// Whether the answer to an edit leaves out the places, which the dry run
/// lists: a commit's does, unless `verbose` or `diff` asks for them.
fn is_brief(arguments: &Map<String, Value>) -> bool {
    let set = |name| arguments.get(name) == Some(&json!(true));
    let commit = match in_place() {
        true => WRITING.load(Ordering::SeqCst),
        false => set("commit"),
    };
    commit && !set("verbose") && !set("diff")
}

/// What a tool did, without the places it did it at: each list of more than a
/// few of them is its count. What needs the caller's attention (`review`, `unverified`, new
/// diagnostics and the like) is not such a list and stays whole, and so does a
/// result that committed nothing.
pub(crate) fn receipt(mut result: Value, arguments: &Map<String, Value>) -> Value {
    const LISTS: &[&str] = &[
        "wrapped",
        "unwrapped",
        "kept",
        "moved",
        "stayed",
        "both",
        "fillers",
        "why",
        "already",
        "matched",
        "changed",
        "changes",
        "sites",
        "removedNames",
        "unreached",
    ];
    const SHORT: usize = 3;
    if result["committed"] != json!(true) || !is_brief(arguments) {
        return result;
    }
    let is_long = |list: &Value| match list {
        Value::Array(items) => items.len() > SHORT,
        Value::Object(fields) => fields
            .get("count")
            .and_then(Value::as_u64)
            .is_some_and(|count| count > SHORT as u64),
        _ => false,
    };
    let shorten = |list: &mut Value| match list {
        list if !is_long(list) => {}
        Value::Array(items) => *list = json!({"count": items.len()}),
        Value::Object(fields) => {
            fields
                .retain(|key, _| !matches!(key.as_str(), "sites" | "names" | "functions" | "more"));
        }
        _ => {}
    };
    let Some(fields) = result.as_object_mut() else {
        return result;
    };
    // `retyped` and `functions` count what these two list.
    fields.retain(|key, value| key != "retypedSlots" || !is_long(value));
    if fields.contains_key("functions") && fields.get("changed").is_some_and(is_long) {
        fields.remove("changed");
        fields.remove("moreChanged");
    }
    for (key, value) in fields.iter_mut() {
        if LISTS.contains(&key.as_str()) {
            shorten(value);
        }
    }
    for (holder, list) in [("imports", "added"), ("enum", "variants")] {
        if let Some(list) = fields.get_mut(holder).and_then(|it| it.get_mut(list)) {
            shorten(list);
        }
    }
    fields.remove("spread");
    // What to pass for a better edit is news only to a caller that made no
    // dry run of this one.
    if fields.get("reusedCheck") == Some(&json!(true)) {
        fields.remove("advice");
        fields.remove("alsoConsider");
        fields.remove("likelyAlso");
    }
    result
}

/// Set by a Rue codemod's runner for one read-only call when no file of the
/// private copy changed since the last call: the retained analysis is
/// current, and re-observing hundreds of files is skipped.
static SETTLED: AtomicBool = AtomicBool::new(false);

pub(crate) fn settled(on: bool) {
    SETTLED.store(on, Ordering::SeqCst);
}

pub(crate) fn is_settled() -> bool {
    in_place() && SETTLED.load(Ordering::SeqCst)
}

/// A file of the copy that something other than a check created, which a
/// commit adds to the real tree like one a check created.
pub(crate) fn note_created(path: &Path) {
    let mut created = CREATED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !created.iter().any(|known| known == path) {
        created.push(path.to_path_buf());
    }
}

/// A file a refused check in place created, removed again.
pub(crate) fn forget_created(path: &Path) {
    CREATED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .retain(|created| created != path);
}

/// The program's files that a check in place removed, which a script's commit
/// removes from the real tree.
static REMOVED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Those of them that no later step has written again.
pub(crate) fn removed_in_place() -> Vec<PathBuf> {
    let removed = REMOVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let gone = |path: &&PathBuf| path.symlink_metadata().is_err();
    removed.iter().filter(gone).cloned().collect()
}

/// Remove `path` from the script's copy. A file the script created is then
/// as if it never had been.
fn remove_in_place(path: &Path) -> std::io::Result<()> {
    let path = std::fs::canonicalize(path)?;
    std::fs::remove_file(&path)?;
    if created_in_place().contains(&path) {
        forget_created(&path);
        return Ok(());
    }
    let mut removed = REMOVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !removed.contains(&path) {
        removed.push(path);
    }
    Ok(())
}

/// Whether a check in place has removed the program's file `path`, which is
/// then not a new one when it is written again.
pub(crate) fn was_removed(path: &Path) -> bool {
    REMOVED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .iter()
        .any(|removed| removed == path)
}

/// Where a script's private copy of the program is, and what it copies.
static COPIED: Mutex<Option<(PathBuf, PathBuf)>> = Mutex::new(None);

pub(crate) fn copied(mirror: &Path, anchor: &Path) {
    *COPIED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) =
        Some((mirror.to_path_buf(), anchor.to_path_buf()));
}

/// The caller's own path for `path`, which in a script may be in the private
/// copy: the copy holds only the program's files, so what else exists is
/// asked of the real tree.
pub(crate) fn real_path(path: &Path) -> PathBuf {
    let copied = COPIED
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    copied
        .as_ref()
        .and_then(|(mirror, anchor)| Some(anchor.join(path.strip_prefix(mirror).ok()?)))
        .unwrap_or_else(|| path.to_path_buf())
}

/// Whether `physical`, which must not exist, may be created: its directory
/// exists under `project` and is not the standard library's.
fn may_create(physical: &Path, project: &Path) -> bool {
    let std_root =
        std::env::var_os("RUE_STD_PATH").and_then(|path| std::fs::canonicalize(path).ok());
    let free = |path: &Path| path.symlink_metadata().is_err();
    free(physical)
        && (was_removed(physical) || free(&real_path(physical)))
        && physical
            .parent()
            .and_then(|parent| std::fs::canonicalize(parent).ok())
            .is_some_and(|parent| {
                parent.starts_with(project)
                    && std_root.is_none_or(|std| !real_path(&parent).starts_with(std))
            })
}

/// Where `offset` in the original text lands after `edits`, or the edit it
/// falls inside.
enum Mapped {
    At(u32),
    /// Inside the edit at this index, which now starts at `start`.
    Inside(u32, usize),
}

fn map_offset(edits: &[TextEdit], offset: u32) -> Mapped {
    let mut delta: i64 = 0;
    for (index, edit) in edits.iter().enumerate() {
        if offset < edit.start {
            break;
        }
        let new_start = (edit.start as i64 + delta) as u32;
        if offset < edit.end || (offset == edit.start && edit.start == edit.end) {
            return Mapped::Inside(new_start, index);
        }
        delta += edit.text.len() as i64 - (edit.end - edit.start) as i64;
    }
    Mapped::At((offset as i64 + delta) as u32)
}

/// The top-level comma-separated elements of a list's text, as trimmed
/// byte ranges. Brackets nest; string literals and line comments are opaque.
fn list_segments(text: &str) -> Vec<(u32, u32)> {
    let bytes = text.as_bytes();
    let mut segments = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    let mut index = 0usize;
    let push = |from: usize, to: usize, segments: &mut Vec<(u32, u32)>| {
        let piece = &text[from..to];
        let leading = piece.len() - piece.trim_start().len();
        let trimmed = piece.trim();
        if !trimmed.is_empty() {
            let begin = from + leading;
            segments.push((begin as u32, (begin + trimmed.len()) as u32));
        }
    };
    while index < bytes.len() {
        match bytes[index] {
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            b'"' => {
                index += 1;
                while index < bytes.len() && bytes[index] != b'"' {
                    index += if bytes[index] == b'\\' { 2 } else { 1 };
                }
            }
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
            }
            b',' if depth == 0 => {
                push(start, index, &mut segments);
                start = index + 1;
            }
            _ => {}
        }
        index += 1;
    }
    push(start, text.len(), &mut segments);
    segments
}

/// Where a list rewrite moved the token at `relative` (an offset into the
/// original text): the same offset inside the new list's element with the
/// identical text, matching repeated elements in order. `None` when the
/// element was dropped or altered.
fn moved_offset(original: &str, new: &str, relative: u32) -> Option<u32> {
    let old_segments = list_segments(original);
    let new_segments = list_segments(new);
    let text =
        |source: &str, (start, end): (u32, u32)| source[start as usize..end as usize].to_owned();
    let position = old_segments
        .iter()
        .position(|&(start, end)| start <= relative && relative < end)?;
    let element = text(original, old_segments[position]);
    let rank = old_segments[..position]
        .iter()
        .filter(|&&segment| text(original, segment) == element)
        .count();
    let &(new_start, _) = new_segments
        .iter()
        .filter(|&&segment| text(new, segment) == element)
        .nth(rank)?;
    Some(new_start + (relative - old_segments[position].0))
}

fn is_identifier(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Positions, by the target they resolve to.
#[derive(Default)]
struct Groups<'a> {
    numbers: HashMap<&'a ResolvedUseTarget, usize>,
    groups: Vec<(&'a ResolvedUseTarget, Vec<(u32, u32)>)>,
}

impl<'a> Groups<'a> {
    /// Add a position of `target`, and return the target's number.
    fn add(&mut self, target: &'a ResolvedUseTarget, key: (u32, u32)) -> usize {
        let number = *self.numbers.entry(target).or_insert_with(|| {
            self.groups.push((target, Vec::new()));
            self.groups.len() - 1
        });
        self.groups[number].1.push(key);
        number
    }

    /// The groups by number, each position once and in order.
    fn sorted(mut self) -> Vec<(&'a ResolvedUseTarget, Vec<(u32, u32)>)> {
        for (_, keys) in &mut self.groups {
            keys.sort_unstable();
            keys.dedup();
        }
        self.groups
    }
}

/// The first pre-existing use whose meaning the edit changes, or `None`.
///
/// Uses are compared by identity, not by declaration name: each resolved
/// target of the unedited program owns a set of positions (its uses and its
/// declaration's name). Mapped into the edited program, that set must
/// resolve to one target there, and that target must claim no other
/// pre-existing position. A position that no longer resolves, a set that
/// splits, and two sets that merge (one name capturing another's uses) are
/// all refused. Positions are compared by path relative to the program
/// directory, so the overlay copy and the original line up. A token inside
/// an edit that rewrote more than one name (a moved argument list) has no
/// position to compare and is left to the compile check.
fn resolution_change(
    before: &Analysis,
    after: &Analysis,
    base: &Path,
    overlay_dir: &Path,
    edits_by_path: &BTreeMap<PathBuf, Vec<TextEdit>>,
    kept: &[Kept],
    relocated: &[Relocated],
) -> Option<Value> {
    // Where each edit that says so put the source text it kept.
    let mut moved: HashMap<(u32, u32), BTreeMap<u32, &Kept>> = HashMap::new();
    for kept in kept {
        moved
            .entry((kept.file, kept.edit_start))
            .or_default()
            .insert(kept.from, kept);
    }
    let relative = |physical: &Path, root: &Path| {
        let canonical = std::fs::canonicalize(physical).unwrap_or_else(|_| physical.to_path_buf());
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        canonical.strip_prefix(&root).ok().map(Path::to_path_buf)
    };
    let mut after_files = BTreeMap::new();
    for info in after.files.iter().filter(|info| !info.is_std) {
        if let Some(path) = relative(&info.physical, overlay_dir) {
            after_files.insert(path, info.file);
        }
    }
    let empty = Vec::new();
    // Each unedited file's counterpart and edits, resolved once per file.
    let files = before
        .files
        .iter()
        .filter(|info| !info.is_std)
        .filter_map(|info| {
            let rel = relative(&info.physical, base)?;
            let after_file = *after_files.get(&rel)?;
            let canonical =
                std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone());
            let edits = edits_by_path.get(&canonical).unwrap_or(&empty);
            Some((info.file, (info, after_file, edits)))
        })
        .collect::<HashMap<_, _>>();
    // Text moved to another file, by where it was.
    let pieces = relocated
        .iter()
        .map(|piece| ((piece.file, piece.from), piece))
        .collect::<BTreeMap<_, _>>();
    let carried = |file: u32, offset: u32| -> Option<(u32, u32)> {
        let (_, piece) = pieces.range((file, 0)..=(file, offset)).next_back()?;
        let within = offset - piece.from;
        if within >= piece.len {
            return None;
        }
        let after_file = *after_files.get(&relative(&piece.path, base)?)?;
        let start = edits_by_path
            .get(&piece.path)?
            .iter()
            .take_while(|edit| edit.start < piece.edit_start)
            .fold(piece.edit_start as i64, |at, edit| {
                at + edit.text.len() as i64 - (edit.end - edit.start) as i64
            });
        Some((after_file, start as u32 + piece.offset + within))
    };
    // Map a position of the unedited program to its key in the edited one.
    let locate = |file: u32, offset: u32| -> Option<(u32, u32)> {
        if let Some(key) = carried(file, offset) {
            return Some(key);
        }
        let &(info, after_file, edits) = files.get(&file)?;
        match map_offset(edits, offset) {
            Mapped::At(offset) => Some((after_file, offset)),
            // A renamed token: one name replaced by one name.
            Mapped::Inside(start, index) => {
                let edit = &edits[index];
                if let Some(pieces) = moved.get(&(file, edit.start)) {
                    let (_, piece) = pieces.range(..=offset).next_back()?;
                    let within = offset - piece.from;
                    return (within < piece.len)
                        .then_some((after_file, start + piece.offset + within));
                }
                let original = info.text().get(edit.start as usize..edit.end as usize)?;
                if is_identifier(original) && is_identifier(&edit.text) {
                    // A renamed token: one name replaced by one name.
                    return (edit.start == offset).then_some((after_file, start));
                }
                // A rewritten list keeps each element's text: follow the
                // token's element to where the edit moved it.
                moved_offset(original, &edit.text, offset - edit.start)
                    .map(|relative| (after_file, start + relative))
            }
        }
    };
    // A shorthand initializer an edit spelled out (`S { x }` to
    // `S { x: m.x }`): the field's name is the edit's first word.
    let spelled_out = |file: u32, offset: u32| -> Option<(u32, u32)> {
        let &(_, after_file, edits) = files.get(&file)?;
        let Mapped::Inside(start, index) = map_offset(edits, offset) else {
            return None;
        };
        let (name, _) = edits[index].text.split_once(": ")?;
        is_identifier(name).then_some((after_file, start))
    };
    // The same in text moved to another file, where the edit is part of the
    // text: `a` is now in `a: m.a`, and the field's name is what is in front.
    let carried_label = |file: u32, offset: u32| -> Option<(u32, u32)> {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let (after_file, at) = carried(file, offset)?;
        let source = &before.file(file)?.text()[offset as usize..];
        let name = &source[..source.find(|c| !word(c)).unwrap_or(source.len())];
        let text = &after.file(after_file)?.text()[..at as usize];
        let path = text.trim_end_matches(|c| word(c) || c == '.');
        let label = path.strip_suffix(": ")?.strip_suffix(name)?;
        (!label.ends_with(word)).then_some((after_file, label.len() as u32))
    };
    // Every target's positions in the unedited program, as edited-program
    // keys. A program has many uses and few targets, whose identities are
    // slow to compare, so each target stands as its number.
    let mut groups = Groups::default();
    let mut origin: HashMap<(u32, u32), (u32, u32)> = HashMap::new();
    let mut add = |target, file: u32, offset: u32, shorthand: bool| {
        let label = shorthand && matches!(target, &ResolvedUseTarget::Field { .. });
        let spelled = || spelled_out(file, offset).or_else(|| carried_label(file, offset));
        let spelled = label.then(spelled).flatten();
        if let Some(key) = spelled.or_else(|| locate(file, offset)) {
            groups.add(target, key);
            origin.entry(key).or_insert((file, offset));
        }
    };
    // A use under another name (an alias) resolves through that alias,
    // whose own uses are compared; its token never spells the target.
    for site in before.sites.iter().filter(|site| site.exact && site.named) {
        add(&site.target, site.file, site.start, site.shorthand);
    }
    for (target, (file, start, _)) in &before.declaration_names {
        add(target, *file, *start, false);
    }
    // The same in the edited program, keyed both ways.
    let mut after_targets: HashMap<(u32, u32), Vec<usize>> = HashMap::new();
    let mut after_groups = Groups::default();
    let positions = after
        .sites
        .iter()
        .filter(|site| site.exact && site.named)
        .map(|site| (&site.target, site.file, site.start))
        .chain(
            after
                .declaration_names
                .iter()
                .map(|(target, (file, start, _))| (target, *file, *start)),
        );
    for (target, file, start) in positions {
        if !origin.contains_key(&(file, start)) {
            continue;
        }
        let number = after_groups.add(target, (file, start));
        after_targets.entry((file, start)).or_default().push(number);
    }
    let mut groups = groups.sorted();
    groups.sort_by_key(|(target, _)| *target);
    let after_groups = after_groups.sorted();
    let describe = |key: &(u32, u32), why: &str| {
        let (file, offset) = origin.get(key)?;
        let info = before.file(*file)?;
        let (line, column) = info.line_col(*offset);
        Some(
            json!({"path": info.path, "line": line, "column": column, "problem": why, "text": info.line_text(line, column)}),
        )
    };
    // Code the edited program no longer analyses (a function whose only
    // call was in a dropped argument) records no resolution to compare; it
    // is unreachable now, so its uses are left out rather than reported as
    // no longer resolving.
    let analysed = after
        .resolved
        .bodies
        .iter()
        .map(|body| (body.file, body.start, body.end))
        .chain(
            after
                .resolved
                .declarations
                .iter()
                .filter(|declaration| declaration.analysed)
                .filter_map(|declaration| declaration.location),
        )
        .collect::<Vec<_>>();
    let in_analysed = |(file, offset): (u32, u32)| {
        analysed
            .iter()
            .any(|&(body_file, start, end)| body_file == file && start <= offset && offset < end)
    };
    for (_, keys) in &mut groups {
        keys.retain(|key| after_targets.contains_key(key) || in_analysed(*key));
    }
    for (_, keys) in groups.iter().filter(|(_, keys)| !keys.is_empty()) {
        if let Some(lost) = keys.iter().find(|key| !after_targets.contains_key(key)) {
            return describe(lost, "no longer resolves");
        }
        // One target there has these positions and no other.
        let same = after_targets[&keys[0]]
            .iter()
            .any(|number| after_groups[*number].1 == *keys);
        if !same {
            return describe(&keys[0], "now refers to a different declaration");
        }
    }
    None
}

/// A function the edit writes: its module, owner, name and handle.
pub(crate) type Touched = (std::sync::Arc<str>, Option<String>, String, String);

/// What the overlay check found: the diagnostics the edit introduces, the
/// probes' report, and the touched functions the analysis of the edited
/// program never reached (so the compiler did not type-check them), by handle.
type Checked = (Vec<String>, Value, Vec<String>);

/// Mirror the program's own files into a temporary overlay with `edited`
/// applied, analyse it, and return the diagnostics the edits introduce.
fn check_in_overlay(
    program: &mut Program,
    analysis: &Analysis,
    changes: &[FileChange],
    edited: &[(PathBuf, String, String)],
    removed: &[PathBuf],
    preserve_resolution: bool,
    captures: &[Value],
    probes: &[Probe],
    kept: &[Kept],
    relocated: &[Relocated],
    touched: &[Touched],
    typed: &[Typed],
) -> Result<Checked, Refusal> {
    let mut once = None;
    let user_files = analysis
        .files
        .iter()
        .filter(|info| !info.is_std)
        .map(|info| std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone()))
        .collect::<Vec<_>>();
    let root = std::fs::canonicalize(program.root_path())
        .unwrap_or_else(|_| program.root_path().to_path_buf());
    let mut all = user_files.clone();
    all.push(root.clone());
    let base = common_base(&all)
        .ok_or_else(|| Refusal::new("io", "no common directory for the program's files"))?;
    let edited_by_path = edited
        .iter()
        .map(|(physical, _, text)| {
            (
                std::fs::canonicalize(physical).unwrap_or_else(|_| physical.clone()),
                text.as_str(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    // The overlay holds the edited program; `_overlay` keeps it alive.
    let mut mirrored = false;
    let (_overlay, overlay_dir, check) = if in_place() {
        // A script's private copy: edit it where it is and re-analyse the
        // retained program, which reuses everything the edit leaves alone.
        for (physical, _, text) in edited {
            let new = !physical.exists() && !was_removed(physical);
            std::fs::write(physical, text)
                .map_err(|error| Refusal::new("io", error.to_string()))?;
            if new {
                CREATED
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .push(physical.clone());
            }
        }
        for physical in removed {
            remove_in_place(physical).map_err(|error| Refusal::new("io", error.to_string()))?;
        }
        let check = program.reanalyse(edited.len() + removed.len());
        (None, base.clone(), check)
    } else if let Some(check) = program.with_edits(
        &edited
            .iter()
            .zip(changes)
            .map(|((physical, _, text), (_, path, ..))| {
                (physical.clone(), path.clone(), text.clone())
            })
            .collect::<Vec<_>>(),
        removed,
    ) {
        mirrored = true;
        (None, base.clone(), check)
    } else {
        let overlay = tempfile::tempdir().map_err(|error| Refusal::new("io", error.to_string()))?;
        for (info, canonical) in analysis
            .files
            .iter()
            .filter(|info| !info.is_std)
            .zip(&user_files)
        {
            if removed.contains(&info.physical) {
                continue;
            }
            let relative = canonical.strip_prefix(&base).unwrap_or(canonical);
            let target = overlay.path().join(relative);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| Refusal::new("io", error.to_string()))?;
            }
            let text = edited_by_path
                .get(canonical)
                .copied()
                .unwrap_or(info.text());
            let current = std::fs::read_to_string(&target).ok();
            if current.as_deref() != Some(text) {
                std::fs::write(&target, text)
                    .map_err(|error| Refusal::new("io", error.to_string()))?;
            }
        }
        // Files the edit creates.
        for (canonical, text) in &edited_by_path {
            if !user_files.contains(canonical) {
                let target = overlay
                    .path()
                    .join(canonical.strip_prefix(&base).unwrap_or(canonical));
                let directory = target.parent().unwrap_or(overlay.path());
                std::fs::create_dir_all(directory)
                    .and_then(|()| std::fs::write(&target, text))
                    .map_err(|error| Refusal::new("io", error.to_string()))?;
            }
        }
        let overlay_root = overlay
            .path()
            .join(root.strip_prefix(&base).unwrap_or(&root));
        let check = analyse_once(&overlay_root.to_string_lossy());
        let check = check.map(|(program, analysis)| {
            once = Some(program);
            analysis
        });
        let overlay_dir = overlay.path().to_path_buf();
        (Some(overlay), overlay_dir, check)
    };
    if let Ok(after) = &check {
        crate::semantic::note_check_analysis(after);
    }
    // A retained program answers for the edit only if it has read it.
    let check = check.and_then(|after| {
        let read = |(physical, _, text): &(PathBuf, String, String)| {
            let mut files = after.files.iter();
            let file = files.find(|info| info.physical == *physical);
            file.is_none_or(|info| info.text() == text)
        };
        match edited.iter().find(|edited| !read(edited)) {
            Some((_, path, _)) => Err(Refusal::new(
                "not-checked",
                format!("the edited {path} was not analysed"),
            )),
            None => Ok(after),
        }
    });
    // A program the edit leaves unparseable is the edit's fault: report the
    // syntax errors of the edited files, with their locations.
    if check.is_err() {
        let errors = edited
            .iter()
            .zip(changes)
            .flat_map(|((_, _, text), (_, path, _, _))| syntax_errors(path, text))
            .collect::<Vec<_>>();
        if !errors.is_empty() {
            return Ok((errors, Value::Null, Vec::new()));
        }
    }
    let unreached = match &check {
        Ok(after) => touched
            .iter()
            .filter(|(module, owner, name, _)| {
                !after.analysed_declaration(module, owner.as_deref(), name)
            })
            .map(|(_, _, _, handle)| handle.clone())
            .collect::<Vec<_>>(),
        Err(_) => Vec::new(),
    };
    let introduced = match &check {
        Ok(after) => introduced(analysis, after),
        Err(refusal) => BTreeMap::from([(refusal.clone().into_value().to_string(), 1)]),
    };
    let overlay_prefix = overlay_dir.to_string_lossy().into_owned();
    let spelling = analysis
        .files
        .iter()
        .filter(|info| !info.is_std)
        .zip(&user_files)
        .map(|(info, canonical)| (canonical.clone(), info.path.clone()))
        .chain(
            changes
                .iter()
                .map(|(physical, path, ..)| (physical.clone(), path.clone())),
        )
        .collect::<BTreeMap<_, _>>();
    let root_dir = root
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| base.clone());
    // Diagnostics are compared without their line and column, which an
    // edit shifts, but reported with them, under the program's own paths.
    let located = match &check {
        Ok(after) => {
            let mut seen = BTreeSet::new();
            after
                .errors()
                .filter(|error| seen.insert(error.as_str()))
                .map(|error| {
                    // A mirror's analysis spells a file as the program's
                    // results do. An overlay's names it relative to its
                    // root's directory, or by its absolute overlay path.
                    let (path, tail) = error.split_once(':').unwrap_or((error, ""));
                    let mut spelled = spelling.iter().filter(|_| mirrored);
                    let known = spelled.find(|(_, spelled)| *spelled == path);
                    let real = match path.strip_prefix(overlay_prefix.as_str()) {
                        _ if known.is_some() => known.expect("checked").0.clone(),
                        Some(rest) => base.join(rest.trim_start_matches('/')),
                        None if Path::new(path).is_relative() => root_dir.join(path),
                        None => return error.clone(),
                    };
                    // Spelled as the program's own results spell the file.
                    let canonical = std::fs::canonicalize(&real).unwrap_or_else(|_| real.clone());
                    let spelled = spelling
                        .get(&canonical)
                        .cloned()
                        .unwrap_or_else(|| display_path(&real));
                    // In an edited file the position is in the edited text,
                    // which is not on disk: quote the line it names there.
                    let quoted = edited_by_path.get(&canonical).and_then(|text| {
                        let mut position = tail.split(':').map(str::parse::<usize>);
                        let line = position.next()?.ok()?;
                        let column = position.next().and_then(Result::ok).unwrap_or(1);
                        let source = text.lines().nth(line.checked_sub(1)?)?;
                        let source = crate::semantic::quoted(source, column);
                        Some(format!("{EDITED_TEXT_NOTE}{line} reads `{source}`)"))
                    });
                    format!("{spelled}:{tail}{}", quoted.unwrap_or_default())
                })
                .collect::<Vec<_>>()
        }
        Err(_) => Vec::new(),
    };
    let new_diagnostics = introduced
        .iter()
        .flat_map(|(key, &extra)| {
            let unlocated = key.replace(&overlay_prefix, "");
            let relative = unlocated.trim_start_matches('/');
            let mut matching = located
                .iter()
                .filter(|error| {
                    let core = error.split(EDITED_TEXT_NOTE).next().unwrap_or(error);
                    let located = diagnostic_key(core);
                    located == relative || located.ends_with(&format!("/{relative}"))
                })
                .cloned()
                .collect::<Vec<_>>();
            if matching.len() < extra {
                matching = vec![unlocated; extra];
            }
            matching
                .into_iter()
                .rev()
                .take(extra)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
        })
        .collect::<Vec<_>>();
    // An edit that breaks compilation is reported by its diagnostics; the
    // capture gate compares meanings only in a program that still compiles.
    if !new_diagnostics.is_empty() {
        return Ok((new_diagnostics, Value::Null, unreached));
    }
    let Ok(after) = &check else {
        return Ok((new_diagnostics, Value::Null, unreached));
    };
    let (probed, unexpected) =
        probe_resolutions(analysis, after, &base, &overlay_dir, changes, probes);
    if !unexpected.is_empty() {
        let count = unexpected.len();
        return Err(Refusal::new(
            "capture",
            format!("{count} inserted references resolve to something other than the declaration the tool added (a same-named local, parameter or binding is in scope); nothing was written"),
        )
        .with(json!({"count": count, "sites": unexpected.into_iter().take(20).collect::<Vec<_>>()})));
    }
    if !preserve_resolution {
        return Ok((new_diagnostics, probed, unreached));
    }
    // A rename or signature change must not change what any other name means:
    // every site resolved before the edit must resolve to the same
    // declaration after it (ADR-0099 Phase 4).
    if !captures.is_empty() {
        return Err(Refusal::new(
            "capture",
            "the edit binds a name that existing code may already use; nothing was written",
        )
        .with(capture_detail(captures)));
    }
    let edits_by_path = changes
        .iter()
        .map(|(physical, _, _, edits)| {
            let mut edits = edits.clone();
            edits.sort_by_key(|edit| edit.start);
            (
                std::fs::canonicalize(physical).unwrap_or_else(|_| physical.clone()),
                edits,
            )
        })
        .collect::<BTreeMap<_, _>>();
    if let Some(problem) = resolution_change(
        analysis,
        after,
        &base,
        &overlay_dir,
        &edits_by_path,
        kept,
        relocated,
    ) {
        return Err(Refusal::new(
            "capture",
            "the edit changes what an existing name refers to; nothing was written",
        )
        .with(problem));
    }
    if !typed.is_empty() {
        let program = once.as_mut().unwrap_or(program);
        Typed::check(typed, program, analysis, after, &edits_by_path)?;
    }
    Ok((new_diagnostics, probed, unreached))
}

/// A function whose code must stay of the types it is of, wherever the edit
/// leaves it: what an integer literal is comes from what is around it.
pub(crate) struct Typed {
    pub(crate) file: u32,
    pub(crate) body: (u32, u32),
    pub(crate) facts: Vec<BodyFacts>,
    /// Code that is meant to be of another type after the edit.
    pub(crate) other: HashSet<(u32, u32)>,
    /// For each offset where text is put around code from the inside out,
    /// where in that text the code around it may start or end.
    pub(crate) seams: BTreeMap<u32, Vec<u32>>,
}

/// Where the code of a function is after the edit.
struct Shifted<'a> {
    edits: &'a [TextEdit],
    seams: &'a BTreeMap<u32, Vec<u32>>,
}

impl Shifted<'_> {
    fn grown(edit: &TextEdit) -> i64 {
        edit.text.len() as i64 - i64::from(edit.end - edit.start)
    }

    /// Where the code that starts at an offset now does: the innermost place
    /// first.
    fn starts(&self, at: u32) -> Vec<u32> {
        let mut moved = i64::from(at);
        for edit in self.edits.iter().take_while(|edit| edit.start <= at) {
            if at < edit.end {
                return (at == edit.start)
                    .then_some(moved as u32)
                    .into_iter()
                    .collect();
            }
            moved += Self::grown(edit);
        }
        let inserted = self.inserted(at);
        let mut found = vec![moved as u32];
        found.extend(
            self.seams(at)
                .rev()
                .map(|seam| moved as u32 - inserted + seam),
        );
        found
    }

    /// Where the code that ends at one does.
    fn ends(&self, at: u32) -> Vec<u32> {
        let mut moved = i64::from(at);
        for edit in self.edits.iter().take_while(|edit| edit.start < at) {
            if at < edit.end {
                return Vec::new();
            }
            moved += Self::grown(edit);
        }
        let mut found = vec![moved as u32];
        found.extend(self.seams(at).map(|seam| moved as u32 + seam));
        found
    }

    fn inserted(&self, at: u32) -> u32 {
        let here = |edit: &&TextEdit| edit.start == at && edit.end == at;
        let here = self.edits.iter().filter(here);
        here.map(|edit| edit.text.len() as u32).sum()
    }

    fn seams(&self, at: u32) -> impl DoubleEndedIterator<Item = u32> + '_ {
        self.seams.get(&at).into_iter().flatten().copied()
    }
}

impl Typed {
    /// Refuse an edit after which some code of `all` is of another type.
    fn check(
        all: &[Self],
        program: &mut Program,
        before: &Analysis,
        after: &Analysis,
        edits_by_path: &BTreeMap<PathBuf, Vec<TextEdit>>,
    ) -> Result<(), Refusal> {
        struct Now<'a> {
            typed: &'a Typed,
            was: &'a FileInfo,
            now: &'a FileInfo,
            shifted: Shifted<'a>,
            body: (u32, u32),
        }
        let none = Vec::new();
        let mut found = Vec::new();
        let mut places = Vec::new();
        for typed in all {
            let Some(info) = before.file(typed.file) else {
                continue;
            };
            let canonical =
                std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone());
            let shifted = Shifted {
                edits: edits_by_path.get(&canonical).unwrap_or(&none),
                seams: &typed.seams,
            };
            let mut files = after.files.iter();
            let Some(now) = files.find(|file| file.logical == info.logical) else {
                continue;
            };
            let from = shifted.starts(typed.body.0).first().copied();
            let to = shifted.ends(typed.body.1).first().copied();
            let (Some(from), Some(to)) = (from, to) else {
                continue;
            };
            // A body without statements is recorded from its value.
            let token = now.tree().and_then(|tree| {
                let first = tree.token_at_offset(from)?;
                let mut tokens = first.parent().tokens();
                tokens.find(|token| from < token.text_range().start)
            });
            let inner = token.map_or(from, |token| token.text_range().start);
            places.push((now.file, inner));
            found.push(Now {
                typed,
                was: info,
                now,
                shifted,
                body: (from, to),
            });
        }
        if places.is_empty() {
            return Ok(());
        }
        let facts = program.body_facts(after, &places)?;
        for one in found {
            let own = facts.iter().filter(|facts| {
                facts.file == one.now.file && one.body.0 <= facts.start && facts.end <= one.body.1
            });
            let own = own.collect::<Vec<_>>();
            one.typed
                .compare(one.was, one.now.text(), &one.shifted, &own)?;
        }
        Ok(())
    }

    fn compare(
        &self,
        info: &FileInfo,
        text: &str,
        shifted: &Shifted<'_>,
        facts: &[&BodyFacts],
    ) -> Result<(), Refusal> {
        type Pick = fn(&BodyFacts) -> &Vec<(u32, u32, u32)>;
        let picks: [Pick; 2] = [|facts| &facts.expressions, |facts| &facts.locals];
        for pick in picks {
            let types = |all: &[&BodyFacts]| {
                let mut found: HashMap<(u32, u32), Vec<ResolvedType>> = HashMap::new();
                for facts in all {
                    // The last of several is the outermost.
                    let last = pick(facts).iter();
                    let last = last.map(|(start, end, ty)| ((*start, *end), *ty));
                    for (range, ty) in last.collect::<BTreeMap<_, _>>() {
                        let ty = &facts.types[ty as usize].ty;
                        let types = found.entry(range).or_default();
                        if !types.contains(ty) {
                            types.push(ty.clone());
                        }
                    }
                }
                found
            };
            let was = self.facts.iter().collect::<Vec<_>>();
            let (was, is) = (types(&was), types(facts));
            let was = was.into_iter().collect::<BTreeMap<_, _>>();
            for ((from, to), was) in was {
                // Nothing is written where a body ends without a value.
                if from == to || self.other.contains(&(from, to)) {
                    continue;
                }
                let (starts, ends) = (shifted.starts(from), shifted.ends(to));
                let ranges = starts
                    .iter()
                    .flat_map(|start| ends.iter().map(move |end| (*start, *end)));
                let now = ranges.into_iter().find_map(|(start, end)| {
                    // Parentheses are not recorded.
                    let inner = || {
                        let new = text.get(start as usize..end as usize)?;
                        let bare = new.starts_with('(') && new.ends_with(')');
                        bare.then(|| is.get(&(start + 1, end - 1))).flatten()
                    };
                    Some(((start, end), is.get(&(start, end)).or_else(inner)?))
                });
                let Some(((start, end), is)) = now else {
                    continue;
                };
                // A number alone is the same one, whatever it is of.
                let new = text.get(start as usize..end as usize).unwrap_or("");
                if new
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || byte == b'_')
                {
                    continue;
                }
                if is.iter().any(|ty| !was.contains(ty)) {
                    let (line, column) = info.line_col(from);
                    let name = |types: &[ResolvedType]| match types {
                        [ResolvedType::Builtin(name)] => format!("a `{name}`"),
                        _ => "another type".to_owned(),
                    };
                    let shown = info.text()[from as usize..to as usize].lines().next();
                    return Err(Refusal::new(
                        "type-change",
                        format!(
                            "`{}` would be {}, where it was {}: a number's type comes from the code around it. Write the type where it is declared first",
                            shown.unwrap_or(""),
                            name(is),
                            name(&was)
                        ),
                    )
                    .with(json!([[info.path, [line, column, info.line_text(line, column)]]])));
                }
            }
        }
        Ok(())
    }
}

/// Source text an edit keeps: `len` bytes at `from` in the unedited `file`
/// are at `offset` of the text of the edit that starts at `edit_start`. A
/// name in the edit's range that no such text holds is gone.
pub(crate) struct Kept {
    pub(crate) file: u32,
    pub(crate) from: u32,
    pub(crate) len: u32,
    pub(crate) edit_start: u32,
    pub(crate) offset: u32,
}

/// Source text an edit moves to another file: `len` bytes at `from` in the
/// unedited `file` are at `offset` of the text of the one edit of `path`
/// that starts at `edit_start`.
pub(crate) struct Relocated {
    pub(crate) file: u32,
    pub(crate) from: u32,
    pub(crate) len: u32,
    /// The destination's real path.
    pub(crate) path: PathBuf,
    pub(crate) edit_start: u32,
    pub(crate) offset: u32,
}

/// Text a tool inserted at a call site whose resolution it wants reported:
/// `len` bytes at `offset` into the edit that started at `edit_start` in
/// the unedited `file`, grouped under `label`.
pub(crate) struct Probe {
    pub(crate) file: u32,
    pub(crate) edit_start: u32,
    pub(crate) offset: u32,
    pub(crate) len: u32,
    pub(crate) label: String,
    /// What the inserted text must resolve to, when the tool knows: the
    /// check refuses as `capture` when it resolves to something else.
    pub(crate) expect: Option<Expectation>,
}

pub(crate) struct Expectation {
    pub(crate) target: ResolvedUseTarget,
    /// Refuse when the compiler records no resolution in the text at all.
    pub(crate) required: bool,
}

/// For each probe label: at how many sites it was inserted, at how many its
/// names resolve to different declarations than at the first site, and at
/// how many they resolve to nothing the compiler records.
fn probe_resolutions(
    before: &Analysis,
    after: &Analysis,
    base: &Path,
    overlay_dir: &Path,
    changes: &[FileChange],
    probes: &[Probe],
) -> (Value, Vec<Value>) {
    if probes.is_empty() {
        return (Value::Null, Vec::new());
    }
    let mut unexpected = Vec::new();
    let relative = |physical: &Path, root: &Path| {
        let canonical = std::fs::canonicalize(physical).unwrap_or_else(|_| physical.to_path_buf());
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        canonical.strip_prefix(&root).ok().map(Path::to_path_buf)
    };
    let after_files = after
        .files
        .iter()
        .filter_map(|info| Some((relative(&info.physical, overlay_dir)?, info.file)))
        .collect::<BTreeMap<_, _>>();
    // Each probed file's counterpart and how far its edits move what follows
    // them, and the edited program's sites, looked up once.
    let mut probed_files = HashMap::new();
    for probe in probes {
        probed_files.entry(probe.file).or_insert_with(|| {
            let info = before.file(probe.file)?;
            let after_file = *after_files.get(&relative(&info.physical, base)?)?;
            let canonical =
                std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone());
            let mut shifts = changes
                .iter()
                .filter(|(physical, path, ..)| {
                    *path == info.path
                        || std::fs::canonicalize(physical).is_ok_and(|path| path == canonical)
                })
                .flat_map(|(.., edits)| edits)
                .map(|edit| {
                    let delta = edit.text.len() as i64 - (edit.end - edit.start) as i64;
                    (edit.start, delta)
                })
                .collect::<Vec<_>>();
            shifts.sort_by_key(|(start, _)| *start);
            let mut total = 0;
            for (_, delta) in &mut shifts {
                total += *delta;
                *delta = total;
            }
            Some((info, after_file, shifts))
        });
    }
    let mut sites = after
        .sites
        .iter()
        .filter(|site| site.exact)
        .collect::<Vec<_>>();
    sites.sort_by_key(|site| (site.file, site.start));
    let mut grouped: BTreeMap<&str, Vec<BTreeSet<String>>> = BTreeMap::new();
    for probe in probes {
        let Some((info, after_file, shifts)) = &probed_files[&probe.file] else {
            continue;
        };
        let earlier = shifts.partition_point(|(start, _)| *start < probe.edit_start);
        let delta = earlier.checked_sub(1).map_or(0, |index| shifts[index].1);
        let low = (probe.edit_start as i64 + delta) as u32 + probe.offset;
        let high = low + probe.len;
        let from = sites.partition_point(|site| (site.file, site.start) < (*after_file, low));
        let found = sites[from..]
            .iter()
            .take_while(|site| site.file == *after_file && site.start < high)
            .filter(|site| site.end <= high)
            .map(|site| &site.target)
            // The compiler's own local for a temporary (`T.new().a`) has no
            // declaration, and is not what a name means.
            .filter(|target| {
                !matches!(target, ResolvedUseTarget::Local { .. })
                    || after.declaration_names.contains_key(*target)
            })
            .collect::<Vec<_>>();
        if let Some(expect) = &probe.expect
            && (if found.is_empty() {
                expect.required
            } else {
                !found.contains(&&expect.target)
            })
        {
            let (line, column) = info.line_col(probe.edit_start);
            unexpected.push(json!({
                "path": info.path,
                "line": line,
                "column": column,
                "inserted": probe.label,
                "resolvesTo": found.iter().map(|target| format!("{target:?}")).collect::<Vec<_>>(),
            }));
        }
        // Each caller's own locals and parameters count as one meaning.
        let targets = found
            .iter()
            .map(|target| match target {
                ResolvedUseTarget::Local { .. } | ResolvedUseTarget::Param { .. } => {
                    "a local".to_owned()
                }
                _ => format!("{target:?}"),
            })
            .collect::<BTreeSet<_>>();
        grouped.entry(&probe.label).or_default().push(targets);
    }
    let summary = Value::Object(
        grouped
            .into_iter()
            .map(|(label, sites)| {
                let first = sites.first().cloned().unwrap_or_default();
                let differ = sites.iter().filter(|targets| **targets != first).count();
                let unrecorded = sites.iter().filter(|targets| targets.is_empty()).count();
                (
                    label.to_owned(),
                    json!({"sites": sites.len(), "differ": differ, "unrecorded": unrecorded}),
                )
            })
            .collect(),
    );
    (summary, unexpected)
}

/// `path:line:column: E0000: message` for each syntax error in `text`.
fn syntax_errors(path: &str, text: &str) -> Vec<String> {
    let Ok((tokens, interner)) = rue_lexer::Lexer::new(text).tokenize() else {
        return vec![format!("{path}: the edited file does not lex")];
    };
    let Err(errors) = rue_parser::Parser::new(tokens, interner).parse() else {
        return Vec::new();
    };
    errors
        .iter()
        .take(10)
        .map(|error| {
            let offset = error
                .span()
                .map_or(0, |span| span.start as usize)
                .min(text.len());
            let line = text[..offset].matches('\n').count() + 1;
            let column = offset - text[..offset].rfind('\n').map_or(0, |at| at + 1) + 1;
            format!("{path}:{line}:{column}: {}: {error}", error.kind.code())
        })
        .collect()
}

/// A name an edit binds, and the source ranges (file, start, end, in the
/// unedited program) where a use of it could be written.
pub(crate) struct Introduced {
    pub(crate) name: String,
    pub(crate) scope: Vec<(u32, u32, u32)>,
    /// A member name (a field, method or variant), reachable only through
    /// a receiver or a path, never as a bare identifier.
    pub(crate) member: bool,
}

/// Whether `token` is written where a member name goes: after `.`, or as a
/// field label in a struct literal or pattern (`Metric { digest: 1 }`, a
/// shorthand `Metric { digest }`). The binder after a label in a pattern
/// (`Metric { value: digest }`) is a local, not a member name.
fn member_position(
    tree: &rue_parser::syntax::SyntaxTree,
    token: &rue_parser::syntax::SyntaxToken<'_>,
) -> bool {
    use rue_parser::syntax::SyntaxKind;
    let after_dot = token
        .full_range()
        .start
        .checked_sub(1)
        .and_then(|offset| tree.token_at_offset(offset))
        .is_some_and(|previous| previous.kind() == rue_lexer::TokenKind::Dot);
    let parent = token.parent();
    if !matches!(
        parent.kind(),
        SyntaxKind::FieldInit | SyntaxKind::StructPatternField
    ) {
        return after_dot;
    }
    let labelled = tree
        .token_at_offset(token.text_range().end)
        .is_some_and(|next| next.kind() == rue_lexer::TokenKind::Colon);
    let shorthand = !parent
        .tokens()
        .any(|other| other.kind() == rue_lexer::TokenKind::Colon);
    after_dot || labelled || shorthand
}

/// Same-named tokens a new binding could capture: for a local, parameter
/// or item, bare tokens in scope; for a member, tokens in member position.
struct Unknowable {
    /// Rows for tokens the binding would capture if their meaning is what
    /// their spelling suggests: refused as capture.
    captures: Vec<Value>,
    /// Member-position tokens with no recorded meaning, so whose receiver
    /// type is not known: a member of a different type cannot capture
    /// them, and one of the renamed member's own type captures only code
    /// that was already a latent error. Reported, never refused.
    possible: Vec<(u32, u32, u32)>,
}

/// Pre-existing tokens spelled like a name the edit binds, inside that
/// binding's scope, that had no resolved meaning before the edit (a named
/// constant's use, a pattern binding, a body that could not be analysed). The gate
/// cannot tell whether the new binding captures them, so the edit is refused.
fn unknowable_tokens(
    analysis: &Analysis,
    introduced: &[Introduced],
    changes: &[FileChange],
) -> Unknowable {
    let known = analysis
        .sites
        .iter()
        .filter(|site| site.exact)
        .map(|site| (site.file, site.start))
        .chain(
            analysis
                .declaration_names
                .values()
                .map(|(file, start, _)| (*file, *start)),
        )
        .collect::<BTreeSet<_>>();
    let by_path = analysis
        .files
        .iter()
        .filter_map(|info| Some((std::fs::canonicalize(&info.physical).ok()?, info.file)))
        .collect::<BTreeMap<_, _>>();
    let edited = changes
        .iter()
        .filter_map(|(physical, _, _, edits)| {
            let file = by_path.get(&std::fs::canonicalize(physical).ok()?)?;
            Some((*file, edits))
        })
        .collect::<BTreeMap<_, _>>();
    let mut captures = Vec::new();
    let mut possible = Vec::new();
    let mut values = None;
    for introduced in introduced {
        for &(file, low, high) in &introduced.scope {
            let Some(info) = analysis.file(file) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            for token in tree.root().tokens() {
                let range = token.text_range();
                if !crate::semantic::is_ident(&token)
                    || token.text() != introduced.name
                    || range.start < low
                    || range.end > high
                    || known.contains(&(file, range.start))
                    // A renamed token is replaced; a token inside a rewritten
                    // list (a moved argument) is preserved and still checked.
                    || edited.get(&file).is_some_and(|edits| {
                        edits.iter().any(|edit| {
                            edit.start <= range.start
                                && range.end <= edit.end
                                && is_identifier(&edit.text)
                                && info
                                    .text()
                                    .get(edit.start as usize..edit.end as usize)
                                    .is_some_and(is_identifier)
                        })
                    })
                {
                    continue;
                }
                // A member name is resolved through its receiver's type, so
                // it can never capture a bare identifier.
                let member_token = member_position(tree, &token);
                if introduced.member && !member_token {
                    continue;
                }
                if !introduced.member && member_token {
                    let values =
                        values.get_or_insert_with(|| crate::semantic::Values::new(analysis));
                    if values.has_member(info, token) {
                        continue;
                    }
                }
                if introduced.member {
                    possible.push((file, range.start, range.end));
                } else {
                    let (line, column) = info.line_col(range.start);
                    captures.push(json!({"path": info.path, "line": line, "column": column, "text": info.line_text(line, column)}));
                }
            }
        }
    }
    Unknowable { captures, possible }
}

fn capture_detail(rows: &[Value]) -> Value {
    json!({
        "problem": "a token spelled like the new binding has no resolved meaning to compare, so the binding could capture it",
        "count": rows.len(),
        "tokens": rows.iter().take(10).collect::<Vec<_>>(),
    })
}

/// `detail` with the unchecked member accesses added, when there are any.
fn with_possible(mut detail: Value, possible: &Option<Value>) -> Value {
    if let Some(possible) = possible {
        detail["possibleCaptures"] = possible.clone();
    }
    detail
}

/// Files whose changed lines an edit result lists unless `diff: true`.
const SHOWN_FILES: usize = 5;

/// Introduces the quoted edited line after a diagnostic in an edited file.
const EDITED_TEXT_NOTE: &str = " (in the edited text, line ";

/// New diagnostics a result lists; `moreDiagnostics` counts the rest.
const SHOWN_DIAGNOSTICS: usize = 20;

fn diagnostic_fields(diagnostics: &[String]) -> Vec<(&'static str, Value)> {
    let mut fields = vec![(
        "newDiagnostics",
        json!(
            diagnostics
                .iter()
                .take(SHOWN_DIAGNOSTICS)
                .collect::<Vec<_>>()
        ),
    )];
    if diagnostics.len() > SHOWN_DIAGNOSTICS {
        fields.push((
            "moreDiagnostics",
            json!(diagnostics.len() - SHOWN_DIAGNOSTICS),
        ));
    }
    fields
}

/// Changed lines listed per file; `moreLines` counts the rest.
const LINES_PER_FILE: usize = 50;

/// Largest `diff: true` diff, in bytes, before it is cut.
const DIFF_BYTES: usize = 24_000;

/// Further files an edit result names, without their lines.
const NAMED_FILES: usize = 50;

/// What an edit result shows of the change. An edit across a large program
/// touches hundreds of files: by default this is the changed lines of the
/// first few files and the names of the next ones, and `diff: true` returns
/// the full diff instead.
fn change_summary(
    full_diff: bool,
    changed_lines: BTreeMap<String, Vec<usize>>,
    diffs: &[String],
    diagnostics: &[String],
) -> Vec<(&'static str, Value)> {
    if full_diff {
        let diff = diffs.concat();
        if diff.len() <= DIFF_BYTES {
            return vec![("diff", json!(diff))];
        }
        return cut_diff(&diff, DIFF_BYTES);
    }
    let more = changed_lines.len().saturating_sub(SHOWN_FILES);
    // Files with a new diagnostic come first, so their lines are shown.
    let diagnosed = diagnostics
        .iter()
        .filter_map(|diagnostic| diagnostic.split_once(':').map(|(path, _)| path))
        .collect::<BTreeSet<_>>();
    let (mut ordered, rest): (Vec<_>, Vec<_>) = changed_lines
        .into_iter()
        .partition(|(path, _)| diagnosed.contains(path.as_str()));
    ordered.extend(rest);
    let mut files = ordered.into_iter();
    let mut more_lines = 0usize;
    let first = files
        .by_ref()
        .take(SHOWN_FILES)
        .map(|(path, mut lines)| {
            more_lines += lines.len().saturating_sub(LINES_PER_FILE);
            lines.truncate(LINES_PER_FILE);
            (path, lines)
        })
        .collect::<BTreeMap<_, _>>();
    let mut summary = vec![("lines", json!(first))];
    if more_lines > 0 {
        summary.push(("moreLines", json!(more_lines)));
    }
    if more > 0 {
        let names = files
            .take(NAMED_FILES)
            .map(|(path, _)| path)
            .collect::<Vec<_>>();
        summary.push(("moreFiles", json!({"count": more, "names": names})));
    }
    summary
}

/// `diff` cut at the last line that ends within `room`, and how much is left.
fn cut_diff(diff: &str, room: usize) -> Vec<(&'static str, Value)> {
    let end = diff.floor_char_boundary(room);
    let cut = diff[..end].rfind('\n').map_or(0, |index| index + 1);
    vec![
        ("diff", json!(&diff[..cut])),
        (
            "diffTruncated",
            json!({"shownBytes": cut, "totalBytes": diff.len(), "hint": "narrow the edit (paths, exclude) to see the rest"}),
        ),
    ]
}

/// `result` with no more of its diff than fits with the rest of it.
pub(crate) fn fitted(mut result: Value) -> Value {
    let excess = result.to_string().len().saturating_sub(DIFF_BYTES);
    let holder = match result.get("diff") {
        None if result["detail"].is_object() => &mut result["detail"],
        _ => &mut result,
    };
    let Some(diff) = holder["diff"].as_str().filter(|_| excess > 0) else {
        return result;
    };
    // What says how much is left takes room as well.
    let mut excess = excess + 200;
    let mut room = diff.len();
    for line in diff.split_inclusive('\n').rev() {
        if excess == 0 {
            break;
        }
        room -= line.len();
        excess = excess.saturating_sub(json!(line).to_string().len() - 2);
    }
    let total = holder["diffTruncated"]["totalBytes"].clone();
    for (key, value) in cut_diff(diff, room) {
        holder[key] = value;
    }
    if !total.is_null() {
        holder["diffTruncated"]["totalBytes"] = total;
    }
    result
}

/// How a writing tool's edits are checked and applied.
pub(crate) struct ApplyOptions {
    pub(crate) commit: bool,
    pub(crate) full_diff: bool,
    /// Answer with how many places changed in each file, not which.
    pub(crate) brief: bool,
    /// Commit even though the program already had errors, so that the
    /// check covered only part of it.
    pub(crate) allow_unchecked: bool,
    /// Commit although some edited functions could not be
    /// type-checked (`edit` only).
    pub(crate) allow_unreached: bool,
    /// Refuse an edit that changes what an existing name refers to.
    pub(crate) preserve_resolution: bool,
    /// Names the edit binds, checked for capture of unresolved tokens.
    pub(crate) introduced: Vec<Introduced>,
    /// Inserted text whose resolution across sites is reported.
    pub(crate) probes: Vec<Probe>,
    /// Where edits that rewrite a list put the source text they keep.
    pub(crate) kept: Vec<Kept>,
    /// Source text the edits move to another file.
    pub(crate) relocated: Vec<Relocated>,
    /// Files of the program the edit removes, by their paths in the analysis.
    pub(crate) removed: Vec<PathBuf>,
    /// Functions the edit writes. After the check, those the compiler could not
    /// type-check are reported as `unchecked`, and block a commit
    /// unless `allow_unreached`.
    pub(crate) touched: Vec<Touched>,
    /// Refuse a dry run as well when the edit brings new diagnostics.
    pub(crate) clean: bool,
    /// Refuse an edit that changes the type of code it leaves in a function.
    pub(crate) typed: Vec<Typed>,
}

impl ApplyOptions {
    pub(crate) fn from_arguments(
        arguments: &Map<String, Value>,
        preserve_resolution: bool,
    ) -> Self {
        let flag = |name| {
            arguments
                .get(name)
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        Self {
            commit: flag("commit"),
            full_diff: flag("diff"),
            brief: is_brief(arguments),
            allow_unchecked: flag("allowUnchecked"),
            allow_unreached: flag("allowUnreached"),
            preserve_resolution,
            introduced: Vec::new(),
            probes: Vec::new(),
            kept: Vec::new(),
            relocated: Vec::new(),
            removed: Vec::new(),
            touched: Vec::new(),
            clean: false,
            typed: Vec::new(),
        }
    }
}

/// Check `changes` in the overlay and, with `commit`, write them when the
/// check finds no new diagnostics and no file changed since `analysis`.
pub(crate) fn check_and_apply(
    program: &mut Program,
    analysis: &Analysis,
    changes: Vec<FileChange>,
    options: ApplyOptions,
) -> Result<Vec<(&'static str, Value)>, Refusal> {
    let in_place = in_place();
    let ApplyOptions {
        commit,
        full_diff,
        brief,
        allow_unchecked,
        allow_unreached,
        preserve_resolution,
        introduced,
        probes,
        kept,
        relocated,
        removed,
        touched,
        clean,
        typed,
    } = options;
    let started = Instant::now();
    // Every tool funnels its writes through here, so this is where the
    // standard library and files outside the root's directory are protected.
    let editable = analysis
        .files
        .iter()
        .filter(|info| info.editable)
        .filter_map(|info| std::fs::canonicalize(&info.physical).ok())
        .collect::<BTreeSet<_>>();
    let project = std::fs::canonicalize(program.root_path())
        .ok()
        .and_then(|root| Some(root.parent()?.to_path_buf()));
    for (physical, path, original, _) in &changes {
        let allowed = match std::fs::canonicalize(physical) {
            Ok(canonical) => editable.contains(&canonical),
            Err(_) => {
                original.is_empty()
                    && project
                        .as_ref()
                        .is_some_and(|project| may_create(physical, project))
            }
        };
        if !allowed {
            return Err(Refusal::new(
                "outside-project",
                "the edit would change a file outside the root's directory or in the standard library; nothing was written",
            )
            .with(json!({"path": path})));
        }
    }
    let mut edited = Vec::new();
    let mut diffs = Vec::new();
    let mut changed_lines: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut edit_count = 0;
    let mut per_file: BTreeMap<String, usize> = BTreeMap::new();
    for (physical, path, original, edits) in &changes {
        let mut edits = edits.clone();
        edits.sort_by_key(|edit| (edit.start, edit.end));
        let new_text = apply(original, &edits)?;
        edit_count += edits.len();
        per_file.insert(path.clone(), edits.len());
        diffs.push(diff(path, original, &edits, !physical.exists()));
        let mut lines = edits
            .iter()
            .map(|edit| original[..edit.start as usize].matches('\n').count() + 1)
            .collect::<Vec<_>>();
        lines.dedup();
        changed_lines.insert(path.clone(), lines);
        edited.push((physical.clone(), original.clone(), new_text));
    }

    // A commit of exactly the edits the last dry run checked reuses that
    // check only if every source the check read still reads the same: the
    // analysis was re-observed from disk for this call, so its source
    // revision (every module and its content, the standard library
    // included) and every program file's text are part of the key.
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        preserve_resolution.hash(&mut hasher);
        analysis.source_revision().hash(&mut hasher);
        for info in &analysis.files {
            (&info.physical, info.text()).hash(&mut hasher);
            // What is on disk now, so a file deleted or replaced since the
            // dry run is noticed even when the session still holds its text.
            std::fs::metadata(&info.physical)
                .ok()
                .map(|metadata| (metadata.len(), metadata.modified().ok()))
                .hash(&mut hasher);
        }
        for introduced in &introduced {
            (&introduced.name, &introduced.scope, introduced.member).hash(&mut hasher);
        }
        // The unreached gate depends on which declarations the caller says it
        // touched, so a check cached by a tool that names none (`rewrite`)
        // must not stand in for an `edit` producing the same text.
        touched.hash(&mut hasher);
        removed.hash(&mut hasher);
        typed.len().hash(&mut hasher);
        for probe in &probes {
            (
                probe.file,
                probe.edit_start,
                probe.offset,
                probe.len,
                &probe.label,
                // What it must mean decides whether the check passes.
                probe
                    .expect
                    .as_ref()
                    .map(|expect| (&expect.target, expect.required)),
            )
                .hash(&mut hasher);
        }
        for (physical, _, original, edits) in &changes {
            physical.hash(&mut hasher);
            original.hash(&mut hasher);
            for edit in edits {
                (edit.start, edit.end, &edit.text).hash(&mut hasher);
            }
        }
        hasher.finish()
    };
    // Tokens a new binding could capture. A member rename's unchecked
    // member accesses are reported with the result, never refused.
    let unknowable = if preserve_resolution {
        unknowable_tokens(analysis, &introduced, &changes)
    } else {
        Unknowable {
            captures: Vec::new(),
            possible: Vec::new(),
        }
    };
    let possible = (!unknowable.possible.is_empty()).then(|| {
        let (sites, count, _) = crate::semantic::grouped(
            analysis,
            unknowable
                .possible
                .iter()
                .map(|&(file, start, end)| (file, start, end, "unchecked".to_owned())),
            10,
            false,
        );
        json!({"count": count, "sites": sites})
    });
    let reused = commit
        && !in_place
        && program
            .last_check
            .as_ref()
            .is_some_and(|(last, ..)| *last == key);
    // The cached value holds what the probes reported and the unreached list.
    let (new_diagnostics, probed, not_checked) = if reused {
        let (_, diagnostics, cached) = program.last_check.take().expect("checked");
        let unreached = cached["unreached"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|handle| handle.as_str().map(str::to_owned))
            .collect();
        (diagnostics, cached["probed"].clone(), unreached)
    } else {
        program.last_check = None;
        check_in_overlay(
            program,
            analysis,
            &changes,
            &edited,
            &removed,
            preserve_resolution,
            &unknowable.captures,
            &probes,
            &kept,
            &relocated,
            &touched,
            &typed,
        )?
    };
    if !commit && !in_place {
        let cached = json!({"probed": probed, "unreached": not_checked});
        program.last_check = Some((key, new_diagnostics.clone(), cached));
    }
    let check = started.elapsed();
    let check_ms = check.as_millis();
    crate::semantic::note_check(check);

    // When a root does not analyse, its errors can hide what the edit
    // breaks: the check is partial, and committing on it must be explicit.
    let checked = if analysis.rejected.is_empty() && not_checked.is_empty() {
        "full"
    } else {
        "partial"
    };
    let mut partial_because = Vec::new();
    if !analysis.rejected.is_empty() {
        partial_because.push("baseline-errors");
    }
    if !not_checked.is_empty() {
        partial_because.push("unreached");
    }
    let mut committed = false;
    let broken = || {
        Refusal::new(
            "new-diagnostics",
            "the change introduces diagnostics; nothing was written",
        )
        .with(with_possible(
            Value::Object(
                diagnostic_fields(&new_diagnostics)
                    .into_iter()
                    .chain(change_summary(
                        full_diff,
                        changed_lines.clone(),
                        &diffs,
                        &new_diagnostics,
                    ))
                    .map(|(key, value)| (key.to_owned(), value))
                    .collect(),
            ),
            &possible,
        ))
    };
    if clean && !commit && !new_diagnostics.is_empty() {
        return Err(broken());
    }
    if commit {
        if !analysis.rejected.is_empty() && !allow_unchecked {
            let unreached_note = if not_checked.is_empty() {
                String::new()
            } else {
                format!(
                    "; some edited functions could also not be type-checked ({}), which needs allowUnreached: true as well",
                    not_checked.join(", ")
                )
            };
            return Err(Refusal::new(
                "baseline-errors",
                format!("the program already has errors, so the check could not cover all of it; fix them or pass allowUnchecked: true{unreached_note}; nothing was written"),
            )
            .with(with_possible(json!({
                "unchecked": not_checked,
                "rejected": analysis.rejected.iter().map(|(roots, errors)| json!({"roots": roots, "errors": errors})).collect::<Vec<_>>(),
                "newDiagnostics": new_diagnostics.iter().take(SHOWN_DIAGNOSTICS).collect::<Vec<_>>(),
                "moreDiagnostics": new_diagnostics.len().saturating_sub(SHOWN_DIAGNOSTICS),
            }), &possible)));
        }
        if !new_diagnostics.is_empty() {
            return Err(broken());
        }
        if !not_checked.is_empty() && !allow_unreached {
            return Err(Refusal::new(
                "unreached",
                "some edited functions could not be type-checked, as generic ones that nothing calls and ones that had errors already; nothing was written. Pass allowUnreached: true to write them anyway",
            )
            .with(Value::Object(
                change_summary(true, changed_lines, &diffs, &new_diagnostics)
                    .into_iter()
                    .chain([("unchecked", json!(not_checked))])
                    .map(|(key, value)| (key.to_owned(), value))
                    .collect(),
            )));
        }
        // In place, the check already wrote the edits to the script's private
        // copy.
        if !in_place {
            let writing = Instant::now();
            let root = std::fs::canonicalize(program.root_path())
                .unwrap_or_else(|_| program.root_path().to_path_buf());
            // The check's verdict rests on every file of the program, not
            // only on those it edits.
            let sources = analysis
                .files
                .iter()
                .filter(|info| !info.is_std)
                .map(|info| (info.physical.as_path(), info.text().as_bytes()))
                .collect::<Vec<_>>();
            let replacements = edited
                .iter()
                .map(|(physical, _, text)| (physical.as_path(), text.as_bytes()))
                .collect::<Vec<_>>();
            crate::commit::commit_files(
                root.parent().unwrap_or(Path::new(".")),
                &replacements,
                &removed.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
                &sources,
                &crate::claim_current_request,
                &crate::commit::signalled,
            )?;
            crate::semantic::note_write(writing.elapsed());
        }
        committed = true;
    }
    let mut outcome = vec![
        ("files", json!(edited.len())),
        ("edits", json!(edit_count)),
        (
            "newDiagnostics",
            json!(
                new_diagnostics
                    .iter()
                    .take(SHOWN_DIAGNOSTICS)
                    .collect::<Vec<_>>()
            ),
        ),
        ("checked", json!(checked)),
        ("committed", json!(committed)),
        ("checkMs", json!(check_ms)),
        ("reusedCheck", json!(reused)),
    ];
    // A commit of this would be written, so its plan can be.
    let writable = new_diagnostics.is_empty()
        && (allow_unchecked || analysis.rejected.is_empty())
        && (allow_unreached || not_checked.is_empty());
    let changes = !edited.is_empty() || !removed.is_empty();
    if !commit && !in_place && writable && changes {
        let held = |std: bool| {
            let files = analysis.files.iter();
            let files = files.filter(move |info| info.is_std == std);
            files
                .map(|info| {
                    let digest = crate::plans::digest(info.text().as_bytes());
                    (info.physical.clone(), digest)
                })
                .collect::<Vec<_>>()
        };
        let plan = crate::plans::Plan {
            root: std::fs::canonicalize(program.root_path())
                .unwrap_or_else(|_| program.root_path().to_path_buf()),
            changes: edited
                .iter()
                .map(|(physical, _, text)| (physical.clone(), text.clone()))
                .collect(),
            removed: removed.clone(),
            sources: held(false),
            library: held(true),
        };
        if let Some(id) = plan.keep() {
            outcome.extend(crate::plans::offered(&id));
        }
    }
    if new_diagnostics.len() > SHOWN_DIAGNOSTICS {
        outcome.push((
            "moreDiagnostics",
            json!(new_diagnostics.len() - SHOWN_DIAGNOSTICS),
        ));
    }
    if brief && committed {
        const COUNTED_FILES: usize = 10;
        let more = per_file.len().saturating_sub(COUNTED_FILES);
        let counts = per_file.into_iter().take(COUNTED_FILES);
        outcome.push(("editsPerFile", json!(counts.collect::<BTreeMap<_, _>>())));
        if more > 0 {
            outcome.push(("moreFiles", json!({"count": more})));
        }
    } else {
        outcome.extend(change_summary(
            full_diff,
            changed_lines,
            &diffs,
            &new_diagnostics,
        ));
    }
    if !probed.is_null() {
        outcome.push(("probed", probed));
    }
    if let Some(possible) = possible {
        outcome.push(("possibleCaptures", possible));
    }
    if !not_checked.is_empty() {
        outcome.push(("unchecked", json!(not_checked)));
    }
    if checked == "partial" {
        outcome.push(("partialBecause", json!(partial_because)));
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_created_only_in_a_directory_of_the_project() {
        let base = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(base.path()).unwrap();
        let project = base.join("project");
        std::fs::create_dir_all(project.join("sub")).unwrap();
        std::fs::write(project.join("there.rue"), "").unwrap();
        for (path, allowed) in [
            ("project/new.rue", true),
            ("project/sub/new.rue", true),
            ("project/there.rue", false),
            ("project/none/new.rue", false),
            ("project/../new.rue", false),
            ("new.rue", false),
        ] {
            assert_eq!(may_create(&base.join(path), &project), allowed, "{path}");
        }
    }

    #[test]
    fn change_summary_names_a_bounded_number_of_further_files() {
        let changed = (0..80)
            .map(|i| (format!("m{i:02}.rue"), vec![1]))
            .collect::<BTreeMap<_, _>>();
        let summary = change_summary(false, changed.clone(), &[], &[])
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        assert_eq!(summary["lines"].as_object().unwrap().len(), SHOWN_FILES);
        assert_eq!(summary["moreFiles"]["count"], 80 - SHOWN_FILES);
        let names = summary["moreFiles"]["names"].as_array().unwrap();
        assert_eq!(names.len(), NAMED_FILES);
        assert_eq!(names[0], "m05.rue");
        let diffed = change_summary(true, changed, &["a".to_owned(), "b".to_owned()], &[]);
        assert_eq!(diffed, vec![("diff", json!("ab"))]);
    }

    #[test]
    fn change_summary_bounds_one_large_file_and_a_large_diff() {
        let changed = BTreeMap::from([("big.rue".to_owned(), (1..=120).collect::<Vec<_>>())]);
        let summary = change_summary(false, changed.clone(), &[], &[])
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        assert_eq!(
            summary["lines"]["big.rue"].as_array().unwrap().len(),
            LINES_PER_FILE
        );
        assert_eq!(summary["moreLines"], 120 - LINES_PER_FILE);
        let line = format!("{}\n", "x".repeat(99));
        let diff = vec![line.repeat(DIFF_BYTES / 100 + 50)];
        let summary = change_summary(true, changed, &diff, &[])
            .into_iter()
            .collect::<BTreeMap<_, _>>();
        let shown = summary["diff"].as_str().unwrap();
        assert!(shown.len() <= DIFF_BYTES && shown.ends_with('\n'));
        assert_eq!(summary["diffTruncated"]["totalBytes"], diff[0].len());
    }
}
