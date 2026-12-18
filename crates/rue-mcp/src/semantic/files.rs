//! `move-file`: give a module's file another name or directory, and write
//! every `@import` for where it is now (ADR-0099 named refactorings).
//!
//! A module has no name but its path, so what changes is the strings of
//! imports: those of the file, in every other, and its own, which are read
//! from its directory. Privacy goes by directory too, so a file that leaves
//! its directory may need some of what it shares with it to be `pub`.

use super::moves::{Target, beyond_head, import_path};
use super::paths::{Head, Paths, directory, handle};
use super::visibility::{names, naming};
use super::*;
use crate::edits::Relocated;
use rue_compiler::unstable::ResolvedDeclaration;

/// The `.rue` files under the root's directory that the program does not
/// read and whose text imports `moved`, as `path:line`: a test file that
/// nothing imports, say. They are found by their text alone.
fn unimported_importers(analysis: &Analysis, root: &Path, moved: &Path) -> Vec<String> {
    const LOOKED_AT: usize = 5000;
    let Some(top) = std::fs::canonicalize(root)
        .ok()
        .and_then(|root| root.parent().map(Path::to_path_buf))
    else {
        return Vec::new();
    };
    let Ok(moved) = std::fs::canonicalize(moved) else {
        return Vec::new();
    };
    let read = analysis.files.iter();
    let read = read
        .filter_map(|info| std::fs::canonicalize(&info.physical).ok())
        .collect::<BTreeSet<_>>();
    let mut found = Vec::new();
    let mut left = vec![top.clone()];
    let mut looked = 0;
    while let Some(directory) = left.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        let mut entries = entries
            .flatten()
            .map(|entry| entry.path())
            .collect::<Vec<_>>();
        entries.sort();
        for path in entries {
            looked += 1;
            if looked > LOOKED_AT {
                return found;
            }
            let hidden = path
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with('.') || name == "buck-out");
            let Ok(kind) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if hidden || kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                left.push(path);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rue") || read.contains(&path) {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let lines = text.lines().enumerate().filter_map(|(index, line)| {
                let rest = &line[line.find("@import(\"")? + 9..];
                let written = &rest[..rest.find('"')?];
                let candidates = [
                    directory.join(written),
                    directory.join(written).join(format!(
                        "_{}.rue",
                        Path::new(written)
                            .file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                    )),
                ];
                let hits = candidates.iter().any(|candidate| {
                    std::fs::canonicalize(candidate).ok().as_ref() == Some(&moved)
                });
                hits.then_some(index + 1)
            });
            if let Some(line) = lines.into_iter().next() {
                found.push(format!("{}:{line}", display_path(&path)));
            }
        }
    }
    found
}

pub(crate) fn move_file_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let from = string_arg(arguments, "from")?;
    let to = string_arg(arguments, "to")?;
    let make_public = arguments.get("makePub") == Some(&json!(true));
    super::moves::module_file(to)?;

    with_program(root, |program, analysis, timing| {
        let paths = Paths::new(analysis);
        let found = std::fs::canonicalize(from).ok();
        let Some(info) = found.and_then(|path| paths.file_at(&path)) else {
            return Err(Refusal::new(
                "not-in-program",
                format!(
                    "`{from}` is not a file of this program; a path is relative to the working directory"
                ),
            ));
        };
        if !info.editable {
            return Err(Refusal::new(
                "outside-project",
                format!(
                    "`{from}` is outside the root's directory or in the standard library; nothing was written"
                ),
            ));
        }
        if std::fs::canonicalize(root).ok() == std::fs::canonicalize(&info.physical).ok() {
            return Err(Refusal::new(
                "not-movable",
                format!("`{from}` is the program's root, which its other files are found from"),
            ));
        }
        if std::fs::symlink_metadata(from).is_ok_and(|found| found.is_symlink()) {
            return Err(Refusal::new(
                "not-movable",
                format!("`{from}` is a symbolic link; move the file that it leads to"),
            ));
        }
        let target = Target::find(&paths, Path::new(root), to)?;
        if target.info.is_some() {
            return Err(Refusal::new(
                "file-exists",
                format!(
                    "`{to}` is a file of this program already; move takes declarations there, with name: \"{from}::*\""
                ),
            ));
        }

        // Where a file's imports are read from, after the move.
        let there = |file: &FileInfo| {
            if file.file == info.file {
                Some(target.directory.clone())
            } else {
                directory(file)
            }
        };
        let leaves = directory(info).as_ref() != Some(&target.directory);
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let mut rewritten = 0usize;
        let mut private: BTreeMap<&ResolvedDefinitionId, &ResolvedDeclaration> = BTreeMap::new();
        for found in &paths.uses() {
            let own = found.info.file == info.file;
            if let Head::Import(path) = found.head
                && let Some(module) = paths.imported(found.info, path.text())
            {
                let to_it = module.file == info.file;
                if to_it || own && leaves {
                    let real = if to_it {
                        Some(target.path.clone())
                    } else {
                        std::fs::canonicalize(&module.physical).ok()
                    };
                    let written = there(found.info)
                        .zip(real)
                        .and_then(|(directory, real)| import_path(&directory, &real))
                        .ok_or_else(|| {
                            Refusal::new(
                                "outside-project",
                                format!("no path leads from {} to the file", found.info.path),
                            )
                        })?;
                    let range = path.text_range();
                    edits.entry(found.info.file).or_default().push(TextEdit {
                        start: range.start,
                        end: range.end,
                        text: format!("\"{written}\""),
                    });
                    rewritten += usize::from(to_it);
                }
            }
            if !leaves {
                continue;
            }
            for declaration in beyond_head(found) {
                let Some(holder) = declaration
                    .location
                    .and_then(|(file, ..)| analysis.file(file))
                else {
                    continue;
                };
                let between = own != (holder.file == info.file);
                if between && !holder.is_std && !declaration.is_public {
                    private.insert(&declaration.id, declaration);
                }
            }
        }

        let items = &paths.items;
        let mut made_public = Vec::new();
        if !private.is_empty() {
            let shown = private
                .keys()
                .map(|id| handle(items, id))
                .collect::<Vec<_>>();
            let foreign = private.values().any(|declaration| {
                let file = declaration
                    .location
                    .and_then(|(file, ..)| analysis.file(file));
                file.is_none_or(|file| !file.editable)
            });
            if !make_public || foreign {
                return Err(Refusal::new(
                    "needs-pub",
                    format!(
                        "{} {} private to a directory that the file and what uses it would no longer share; {}; nothing was written",
                        naming(shown.iter().map(String::as_str)),
                        if shown.len() == 1 { "is" } else { "are" },
                        if foreign {
                            "one of them is outside the root's directory, which this tool does not change"
                        } else {
                            "makePub: true makes them pub"
                        }
                    ),
                )
                .with(json!({"private": names(shown)})));
            }
            for declaration in private.values() {
                let first = items
                    .node(declaration)
                    .and_then(|node| direct_tokens(node).next());
                if let (Some(first), Some((file, ..))) = (first, declaration.location) {
                    let start = first.text_range().start;
                    edits.entry(file).or_default().push(TextEdit {
                        start,
                        end: start,
                        text: "pub ".to_owned(),
                    });
                }
            }
            made_public = shown;
        }

        // The file itself: the old text with its edits is a new file's.
        let mut own = edits.remove(&info.file).unwrap_or_default();
        own.sort_by_key(|edit| (edit.start, edit.end));
        let text = crate::edits::apply(info.text(), &own)?;
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        let (mut at, mut offset) = (0, 0);
        let end = info.text().len() as u32;
        let kept = own
            .iter()
            .map(|edit| (edit.start, edit.end, edit.text.len() as u32))
            .chain([(end, end, 0)]);
        for (start, next, written) in kept {
            options.relocated.push(Relocated {
                file: info.file,
                from: at,
                len: start - at,
                path: target.path.clone(),
                edit_start: 0,
                offset,
            });
            offset += start - at + written;
            at = next;
        }
        options.removed = vec![info.physical.clone()];
        let mut changes = super::fields::file_changes(analysis, edits);
        changes.push((
            target.path.clone(),
            target.shown.clone(),
            String::new(),
            vec![TextEdit {
                start: 0,
                end: 0,
                text,
            }],
        ));

        let mut behaviour = vec![
            "results stay the same: the same declarations run, and every name the compiler resolved still means what it did".to_owned(),
            "only file names change, in diagnostics and in a failed test's report".to_owned(),
            format!(
                "Only this program was changed; other programs importing {} were not, nor was anything else that names the file, such as a build file.",
                info.path
            ),
        ];
        let fronts = |path: &Path| {
            let name = path.parent().and_then(Path::file_name);
            let stem = path.file_stem();
            name.zip(stem).is_some_and(|(name, stem)| {
                stem.to_string_lossy() == format!("_{}", name.to_string_lossy())
            })
        };
        if fronts(&info.physical) {
            behaviour.push(format!(
                "{} stood for its directory, whose other files stay where they are",
                info.path
            ));
        }
        let mut result = json!({
            "moved": info.path,
            "to": target.shown,
            "imports": rewritten,
            "behaviour": behaviour,
            "behaviourChanged": false,
        });
        if !made_public.is_empty() {
            result["madePub"] = names(made_public);
        }
        let others = unimported_importers(analysis, Path::new(root), &info.physical);
        if !others.is_empty() {
            const SHOWN: usize = 20;
            result["behaviour"].as_array_mut().into_iter().for_each(|lines| {
                lines.push(json!(format!(
                    "{} under the root's directory that this program does not import still import {} and were not changed (notImported lists them)",
                    super::fields::counted(others.len(), ".rue file"),
                    info.path
                )));
            });
            let shown = others.iter().take(SHOWN).cloned().collect::<Vec<_>>();
            result["notImported"] = json!({"count": others.len(), "files": shown});
        }
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        for (key, value) in outcome {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
