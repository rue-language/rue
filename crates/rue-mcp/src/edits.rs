//! Checked multi-file edits: apply in a private overlay, analyse, and write
//! the caller's files only when no new diagnostics appear (ADR-0099 P5, P8).
//!
//! The overlay is a mirror of the program's own (non-standard-library) files
//! under a temporary directory, analysed by a host of its own. Both live
//! only for one check, so the directory is removed on every path out of
//! it. The caller's files are never touched by a dry run.

use crate::semantic::{Analysis, Program, Refusal, TextEdit, analyse, open_host};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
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

/// A zero-context unified diff of one file.
fn diff(path: &str, old: &str, edits: &[TextEdit]) -> String {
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
    let mut out = format!("--- {path}\n+++ {path}\n");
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
/// do not count as new.
/// Diagnostics without their positions, so moved but unchanged diagnostics
/// do not count as new. The executable and test analyses share most bodies,
/// so a diagnostic both report counts once: the count is the larger of the
/// two, not their sum.
fn diagnostic_keys(analysis_rejected: &[(&'static str, Vec<String>)]) -> BTreeMap<String, usize> {
    let mut keys: BTreeMap<String, usize> = BTreeMap::new();
    for (_, errors) in analysis_rejected {
        let mut selection: BTreeMap<String, usize> = BTreeMap::new();
        for error in errors {
            // `path:line:col: E0000: message` -> `path: E0000: message`.
            let key = match error.split_once(": ") {
                Some((location, rest)) => {
                    let path = location.split(':').next().unwrap_or(location);
                    format!("{path}: {rest}")
                }
                None => error.clone(),
            };
            *selection.entry(key).or_insert(0) += 1;
        }
        for (key, count) in selection {
            let entry = keys.entry(key).or_insert(0);
            *entry = (*entry).max(count);
        }
    }
    keys
}

fn common_base(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut base = paths.first()?.parent()?.to_path_buf();
    for path in paths {
        while !path.starts_with(&base) {
            base = base.parent()?.to_path_buf();
        }
    }
    Some(base)
}

/// Write `contents` to `path` through a temporary file in the same directory
/// and a rename, so a reader never sees a partial file.
fn write_replacing(path: &Path, contents: &str) -> std::io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    std::io::Write::write_all(&mut temporary, contents.as_bytes())?;
    temporary.as_file().sync_all()?;
    if let Ok(metadata) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(temporary.path(), metadata.permissions());
    }
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Where `offset` in the original text lands after `edits`, or the edit it
/// falls inside.
enum Mapped {
    At(u32),
    Inside(u32, u32),
}

fn map_offset(edits: &[TextEdit], offset: u32) -> Mapped {
    let mut delta: i64 = 0;
    for edit in edits {
        if offset < edit.start {
            break;
        }
        let new_start = (edit.start as i64 + delta) as u32;
        let new_end = new_start + edit.text.len() as u32;
        if offset < edit.end || (offset == edit.start && edit.start == edit.end) {
            return Mapped::Inside(new_start, new_end);
        }
        delta += edit.text.len() as i64 - (edit.end - edit.start) as i64;
    }
    Mapped::At((offset as i64 + delta) as u32)
}

/// The first resolved site whose declaration differs after the edit, or
/// `None` when every site of the user's files still resolves the same way.
/// Positions are compared by path relative to the program directory, so the
/// overlay copy and the original line up.
fn resolution_change(
    before: &Analysis,
    after: &Analysis,
    base: &Path,
    overlay_dir: &Path,
    edits_by_path: &BTreeMap<PathBuf, Vec<TextEdit>>,
) -> Option<Value> {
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
    // Declaration of each site in the edited program, by file and start.
    // One token can carry two sites (a shorthand field initialiser is also a
    // read of the local), so each position keeps every declaration.
    let mut after_sites: BTreeMap<(u32, u32), Vec<Option<(u32, u32)>>> = BTreeMap::new();
    for site in after.sites.iter().filter(|site| site.exact) {
        let declaration = after
            .declaration_names
            .get(&site.target)
            .map(|(file, start, _)| (*file, *start));
        after_sites
            .entry((site.file, site.start))
            .or_default()
            .push(declaration);
    }
    let empty = Vec::new();
    // Map a position of the original program into the edited one.
    let locate = |file: u32, offset: u32| -> Option<(u32, Mapped)> {
        let info = before.file(file)?;
        let rel = relative(&info.physical, base)?;
        let after_file = *after_files.get(&rel)?;
        let canonical =
            std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone());
        let edits = edits_by_path.get(&canonical).unwrap_or(&empty);
        Some((after_file, map_offset(edits, offset)))
    };
    let describe = |file: u32, offset: u32, why: &str| {
        let info = before.file(file)?;
        let (line, column) = info.line_col(offset);
        Some(
            json!({"path": info.path, "line": line, "column": column, "problem": why, "text": info.line_text(line).trim()}),
        )
    };
    for site in before.sites.iter().filter(|site| site.exact) {
        if before.file(site.file).is_none_or(|info| info.is_std) {
            continue;
        }
        let Some(&(decl_file, decl_start, _)) = before.declaration_names.get(&site.target) else {
            continue;
        };
        let Some((after_file, at)) = locate(site.file, site.start) else {
            continue;
        };
        let expected = match locate(decl_file, decl_start) {
            Some((file, Mapped::At(offset))) => Some((file, offset, offset)),
            Some((file, Mapped::Inside(start, end))) => Some((file, start, end)),
            // A declaration outside the user's files (std) does not move.
            None => None,
        };
        let resolves_as_expected = |declaration: &Option<(u32, u32)>| match (declaration, expected)
        {
            (Some((file, start)), Some((expected_file, low, high))) => {
                *file == expected_file && low <= *start && *start <= high
            }
            // A standard-library declaration: compare by the unchanged target.
            (Some(_), None) | (None, _) => true,
        };
        match at {
            Mapped::At(offset) => match after_sites.get(&(after_file, offset)) {
                Some(declarations) if declarations.iter().any(resolves_as_expected) => {}
                Some(_) => {
                    return describe(
                        site.file,
                        site.start,
                        "now refers to a different declaration",
                    );
                }
                None => return describe(site.file, site.start, "no longer resolves"),
            },
            Mapped::Inside(low, high) => {
                let found = after_sites
                    .range((after_file, low)..(after_file, high))
                    .any(|(_, declarations)| declarations.iter().any(resolves_as_expected));
                if !found {
                    return describe(
                        site.file,
                        site.start,
                        "the edited name refers to a different declaration",
                    );
                }
            }
        }
    }
    None
}

/// Mirror the program's own files into a temporary overlay with `edited`
/// applied, analyse it, and return the diagnostics the edits introduce.
fn check_in_overlay(
    program: &Program,
    analysis: &Analysis,
    changes: &[FileChange],
    edited: &[(PathBuf, String, String)],
    preserve_resolution: bool,
    introduced: &[Introduced],
) -> Result<Vec<String>, Refusal> {
    let user_files = analysis
        .files
        .iter()
        .filter(|info| !info.is_std)
        .map(|info| std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone()))
        .collect::<Vec<_>>();
    let root = std::fs::canonicalize(program.host.root_path())
        .unwrap_or_else(|_| program.host.root_path().to_path_buf());
    let mut all = user_files.clone();
    all.push(root.clone());
    let base = common_base(&all)
        .ok_or_else(|| Refusal::new("io", "no common directory for the program's files"))?;
    let overlay = tempfile::tempdir().map_err(|error| Refusal::new("io", error.to_string()))?;
    let edited_by_path = edited
        .iter()
        .map(|(physical, _, text)| {
            (
                std::fs::canonicalize(physical).unwrap_or_else(|_| physical.clone()),
                text.as_str(),
            )
        })
        .collect::<BTreeMap<_, _>>();
    for (info, canonical) in analysis
        .files
        .iter()
        .filter(|info| !info.is_std)
        .zip(&user_files)
    {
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
            std::fs::write(&target, text).map_err(|error| Refusal::new("io", error.to_string()))?;
        }
    }
    let overlay_root = overlay
        .path()
        .join(root.strip_prefix(&base).unwrap_or(&root));
    let mut host = open_host(&overlay_root.to_string_lossy())?;
    let check = analyse(&mut host);
    let overlay_dir = overlay.path().to_path_buf();
    // A rename or signature change must not change what any other name means:
    // every site resolved before the edit must resolve to the same
    // declaration after it (ADR-0099 Phase 4).
    if preserve_resolution
        && check.is_ok()
        && let Some(problem) = unknowable_tokens(analysis, introduced, changes)
    {
        return Err(Refusal::new(
            "capture",
            "the edit binds a name that existing code may already use; nothing was written",
        )
        .with(problem));
    }
    if preserve_resolution && let Ok(after) = &check {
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
        if let Some(problem) =
            resolution_change(analysis, after, &base, &overlay_dir, &edits_by_path)
        {
            return Err(Refusal::new(
                "capture",
                "the edit changes what an existing name refers to; nothing was written",
            )
            .with(problem));
        }
    }
    let after = match check {
        Ok(after) => diagnostic_keys(&after.rejected),
        Err(refusal) => {
            let mut keys = BTreeMap::new();
            keys.insert(refusal.into_value().to_string(), 1);
            keys
        }
    };
    let before = diagnostic_keys(&analysis.rejected);
    let overlay_prefix = overlay.path().to_string_lossy().into_owned();
    let new_diagnostics = after
        .iter()
        .flat_map(|(key, count)| {
            let extra = count.saturating_sub(before.get(key).copied().unwrap_or(0));
            std::iter::repeat_n(key.replace(&overlay_prefix, ""), extra)
        })
        .collect::<Vec<_>>();
    Ok(new_diagnostics)
}

/// A name an edit binds, and the source ranges (file, start, end, in the
/// unedited program) where a use of it could be written.
pub(crate) struct Introduced {
    pub(crate) name: String,
    pub(crate) scope: Vec<(u32, u32, u32)>,
}

/// Pre-existing tokens spelled like a name the edit binds, inside that
/// binding's scope, that had no resolved meaning before the edit (a named
/// constant's use, a pattern binding, a body no root analyses). The gate
/// cannot tell whether the new binding captures them, so the edit is refused.
fn unknowable_tokens(
    analysis: &Analysis,
    introduced: &[Introduced],
    changes: &[FileChange],
) -> Option<Value> {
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
    let edited = changes
        .iter()
        .filter_map(|(physical, _, _, edits)| {
            let canonical = std::fs::canonicalize(physical).ok()?;
            let info = analysis.files.iter().find(|info| {
                std::fs::canonicalize(&info.physical).is_ok_and(|path| path == canonical)
            })?;
            Some((info.file, edits))
        })
        .collect::<BTreeMap<_, _>>();
    let mut rows = Vec::new();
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
                    || edited.get(&file).is_some_and(|edits| {
                        edits
                            .iter()
                            .any(|edit| edit.start <= range.start && range.end <= edit.end)
                    })
                {
                    continue;
                }
                let (line, column) = info.line_col(range.start);
                rows.push(json!({"path": info.path, "line": line, "column": column, "text": info.line_text(line).trim()}));
            }
        }
    }
    (!rows.is_empty()).then(|| {
        json!({
            "problem": "a token spelled like the new binding has no resolved meaning to compare, so the binding could capture it",
            "count": rows.len(),
            "tokens": rows.into_iter().take(10).collect::<Vec<_>>(),
        })
    })
}

/// How a writing tool's edits are checked and applied.
pub(crate) struct ApplyOptions {
    pub(crate) commit: bool,
    pub(crate) full_diff: bool,
    /// Commit even though the program already had errors, so that the
    /// check covered only part of it.
    pub(crate) allow_unchecked: bool,
    /// Refuse an edit that changes what an existing name refers to.
    pub(crate) preserve_resolution: bool,
    /// Names the edit binds, checked for capture of unresolved tokens.
    pub(crate) introduced: Vec<Introduced>,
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
            allow_unchecked: flag("allowUnchecked"),
            preserve_resolution,
            introduced: Vec::new(),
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
    let ApplyOptions {
        commit,
        full_diff,
        allow_unchecked,
        preserve_resolution,
        introduced,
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
    for (physical, path, _, _) in &changes {
        if !std::fs::canonicalize(physical).is_ok_and(|canonical| editable.contains(&canonical)) {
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
    for (physical, path, original, edits) in &changes {
        let mut edits = edits.clone();
        edits.sort_by_key(|edit| (edit.start, edit.end));
        let new_text = apply(original, &edits)?;
        edit_count += edits.len();
        diffs.push(diff(path, original, &edits));
        let mut lines = edits
            .iter()
            .map(|edit| original[..edit.start as usize].matches('\n').count() + 1)
            .collect::<Vec<_>>();
        lines.dedup();
        changed_lines.insert(path.clone(), lines);
        edited.push((physical.clone(), original.clone(), new_text));
    }

    // A commit of exactly the edits the last dry run checked, to files that
    // still read as they did then, reuses that check.
    let key = {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        preserve_resolution.hash(&mut hasher);
        for (physical, _, original, edits) in &changes {
            physical.hash(&mut hasher);
            original.hash(&mut hasher);
            for edit in edits {
                (edit.start, edit.end, &edit.text).hash(&mut hasher);
            }
        }
        hasher.finish()
    };
    let reused = commit
        && program
            .last_check
            .as_ref()
            .is_some_and(|(last, _)| *last == key);
    let new_diagnostics = if reused {
        program.last_check.take().expect("checked").1
    } else {
        program.last_check = None;
        check_in_overlay(
            program,
            analysis,
            &changes,
            &edited,
            preserve_resolution,
            &introduced,
        )?
    };
    if !commit {
        program.last_check = Some((key, new_diagnostics.clone()));
    }
    let check_ms = started.elapsed().as_millis();

    // When a root does not analyse, its errors can hide what the edit
    // breaks: the check is partial, and committing on it must be explicit.
    let checked = if analysis.rejected.is_empty() {
        "full"
    } else {
        "partial"
    };
    let mut committed = false;
    if commit {
        if checked == "partial" && !allow_unchecked {
            return Err(Refusal::new(
                "baseline-errors",
                "the program already has errors, so the check could not cover all of it; fix them or pass allowUnchecked: true; nothing was written",
            )
            .with(json!({
                "rejected": analysis.rejected.iter().map(|(roots, errors)| json!({"roots": roots, "errors": errors})).collect::<Vec<_>>(),
                "newDiagnostics": new_diagnostics,
            })));
        }
        if !new_diagnostics.is_empty() {
            return Err(Refusal::new(
                "new-diagnostics",
                "the change introduces diagnostics; nothing was written",
            )
            .with(json!({"newDiagnostics": new_diagnostics, "diff": diffs})));
        }
        for (physical, original, _) in &edited {
            let current = std::fs::read_to_string(physical)
                .map_err(|error| Refusal::new("io", error.to_string()))?;
            if current != *original {
                return Err(Refusal::new(
                    "stale",
                    format!(
                        "{} changed since it was analysed; nothing was written",
                        physical.display()
                    ),
                ));
            }
        }
        if !crate::claim_current_request() {
            return Err(Refusal::new(
                "cancelled",
                "the request was cancelled; nothing was written",
            ));
        }
        for (physical, _, text) in &edited {
            write_replacing(physical, text)
                .map_err(|error| Refusal::new("io", format!("{}: {error}", physical.display())))?;
        }
        committed = true;
    }
    Ok(vec![
        ("files", json!(edited.len())),
        ("edits", json!(edit_count)),
        ("newDiagnostics", json!(new_diagnostics)),
        ("checked", json!(checked)),
        ("committed", json!(committed)),
        // The full diff costs tokens in proportion to the change; by default
        // only the changed lines are listed, and `diff: true` adds the diff.
        if full_diff {
            ("diff", json!(diffs.concat()))
        } else {
            ("lines", json!(changed_lines))
        },
        ("checkMs", json!(check_ms)),
        ("reusedCheck", json!(reused)),
    ])
}
