//! Checked multi-file edits: apply in a private overlay, analyse, and write
//! the caller's files only when no new diagnostics appear (ADR-0099 P5, P8).
//!
//! The overlay is a mirror of the program's own (non-standard-library) files
//! under a temporary directory, with its own retained compiler host, so a
//! second check of the same program is incremental. The caller's files are
//! never touched by a dry run.

use crate::semantic::{Analysis, Overlay, Program, Refusal, TextEdit, analyse, open_host};
use serde_json::{Value, json};
use std::collections::BTreeMap;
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

/// Check `changes` in the overlay and, with `commit`, write them when the
/// check finds no new diagnostics and no file changed since `analysis`.
pub(crate) fn check_and_apply(
    program: &mut Program,
    analysis: &Analysis,
    changes: Vec<FileChange>,
    commit: bool,
    full_diff: bool,
) -> Result<Vec<(&'static str, Value)>, Refusal> {
    let started = Instant::now();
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

    // Mirror the program's own files into the overlay, with the edits.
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
    if program
        .overlay
        .as_ref()
        .is_some_and(|overlay| overlay.source_base != base)
    {
        program.overlay = None;
    }
    if program.overlay.is_none() {
        program.overlay = Some(Overlay {
            dir: tempfile::tempdir().map_err(|error| Refusal::new("io", error.to_string()))?,
            source_base: base.clone(),
            host: None,
        });
    }
    let overlay = program.overlay.as_mut().expect("overlay");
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
        let target = overlay.dir.path().join(relative);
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
        .dir
        .path()
        .join(root.strip_prefix(&base).unwrap_or(&root));
    let check = match overlay.host.as_mut() {
        Some(host) => host
            .reobserve()
            .map_err(|error| Refusal::new("load-failed", format!("{error:?}")))
            .and_then(|()| analyse(host)),
        None => {
            let root_text = overlay_root.to_string_lossy().into_owned();
            let mut host = open_host(&root_text)?;
            let result = analyse(&mut host);
            overlay.host = Some(host);
            result
        }
    };
    let after = match check {
        Ok(after) => diagnostic_keys(&after.rejected),
        Err(refusal) => {
            let mut keys = BTreeMap::new();
            keys.insert(refusal.into_value().to_string(), 1);
            keys
        }
    };
    let before = diagnostic_keys(&analysis.rejected);
    let overlay_prefix = overlay.dir.path().to_string_lossy().into_owned();
    let new_diagnostics = after
        .iter()
        .flat_map(|(key, count)| {
            let extra = count.saturating_sub(before.get(key).copied().unwrap_or(0));
            std::iter::repeat_n(key.replace(&overlay_prefix, ""), extra)
        })
        .collect::<Vec<_>>();
    let check_ms = started.elapsed().as_millis();
    // A retained overlay host would keep a second copy of the program's
    // analysis alive between calls; renames re-analyse nearly everything
    // anyway, so dropping it costs little and halves resident memory.
    program.overlay = None;

    let mut committed = false;
    if commit {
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
        ("committed", json!(committed)),
        // The full diff costs tokens in proportion to the change; by default
        // only the changed lines are listed, and `diff: true` adds the diff.
        if full_diff {
            ("diff", json!(diffs.concat()))
        } else {
            ("lines", json!(changed_lines))
        },
        ("checkMs", json!(check_ms)),
    ])
}
