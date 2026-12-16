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
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        for (key, value) in outcome {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
