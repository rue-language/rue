//! The edits of a tool that moves code and gives it new names, as it finds
//! them: what is written, where source text went, and how a file reaches a
//! declaration that the edit makes.

use super::bodies::{Changes, Facts, Moved, around, is_function};
use super::effects::{Judge, Swap};
use super::fields::{Items, code, first_line, label, only_a_value};
use super::introduce::{import_binding, last_on_line, line_ending};
use super::list_text::line_end;
use super::moves::import_path;
use super::paths::{directory, local_at};
use super::*;
use crate::edits::{ApplyOptions, Kept, Relocated};

/// What a tool does at a place, or why its caller has to decide there.
pub(super) type Decided<T> = Result<T, String>;

#[derive(Default)]
pub(super) struct Rewrite {
    pub(super) edits: BTreeMap<u32, Vec<TextEdit>>,
    kept: Vec<Kept>,
    relocated: Vec<Relocated>,
    /// The names that files import for themselves now, each with its line.
    imported: BTreeMap<(u32, String), String>,
}

impl Rewrite {
    pub(super) fn push(&mut self, file: u32, edit: TextEdit) {
        self.edits.entry(file).or_default().push(edit);
    }

    pub(super) fn insert(&mut self, file: u32, at: u32, text: String) {
        let edit = TextEdit {
            start: at,
            end: at,
            text,
        };
        self.push(file, edit);
    }

    /// Say that `pieces` of `info` are now in the edit of it at `start`, from
    /// `offset` of its text on.
    pub(super) fn moved(
        &mut self,
        info: &FileInfo,
        start: u32,
        offset: usize,
        pieces: &[(u32, u32, u32)],
    ) {
        let path = std::fs::canonicalize(&info.physical).unwrap_or_else(|_| info.physical.clone());
        self.relocated
            .extend(pieces.iter().map(|(from, len, at)| Relocated {
                file: info.file,
                from: *from,
                len: *len,
                path: path.clone(),
                edit_start: start,
                offset: offset as u32 + at,
            }));
    }

    /// Say that no name in the text that the edit at `start` replaces is kept
    /// but for what [`Self::moved`] says.
    pub(super) fn gone(&mut self, info: &FileInfo, start: u32) {
        self.kept.push(Kept {
            file: info.file,
            from: start,
            len: 0,
            edit_start: start,
            offset: 0,
        });
    }

    /// Write `words` in front of the code that starts with the token at
    /// `start`, inside the space before it.
    pub(super) fn before(&mut self, info: &FileInfo, start: u32, words: &str) {
        if info.text()[..start as usize].ends_with(' ') {
            self.insert(info.file, start - 1, format!(" {words}"));
            return;
        }
        // The token is inside the edit then, so say where it goes.
        let text = format!(" {words} ");
        let token = info.tree().and_then(|tree| tree.token_at_offset(start));
        self.kept.push(Kept {
            file: info.file,
            from: start,
            len: token.map_or(1, |token| token.text_range().len() as u32),
            edit_start: start,
            offset: text.len() as u32,
        });
        self.insert(info.file, start, text);
    }

    /// The source from `start` to `end` as it is in its new place, with the
    /// edits already made in it, which it takes along.
    pub(super) fn take(
        &mut self,
        info: &FileInfo,
        (start, end): (u32, u32),
        indent: &str,
    ) -> Moved {
        let mut inside = Vec::new();
        if let Some(edits) = self.edits.get_mut(&info.file) {
            edits.retain(|edit| {
                let here = start <= edit.start && edit.end <= end;
                if here {
                    inside.push(edit.clone());
                }
                !here
            });
        }
        inside.sort_by_key(|edit| (edit.start, edit.end));
        let mut changes = Changes::new();
        // Where each edit's text starts in what is written at its place.
        let mut within = BTreeMap::new();
        for edit in inside {
            let change = changes
                .entry(edit.start)
                .or_insert((edit.end, String::new()));
            if edit.end > edit.start || !within.contains_key(&edit.start) {
                within.insert(edit.start, change.1.len() as u32);
            }
            change.0 = change.0.max(edit.end);
            change.1.push_str(&edit.text);
        }
        let mut moved = Moved::default();
        moved.add(info.text(), (start, end), indent, &changes);
        // What those edits moved or kept is now in this text.
        let place = |edit_start: u32| {
            let at = moved.changed.get(&edit_start)?;
            Some(at + within.get(&edit_start)?)
        };
        let mut carried = Vec::new();
        self.relocated.retain(|piece| {
            let at = (piece.file == info.file)
                .then(|| place(piece.edit_start))
                .flatten();
            carried.extend(at.map(|at| (piece.from, piece.len, at + piece.offset)));
            at.is_none()
        });
        self.kept.retain(|kept| {
            let at = (kept.file == info.file)
                .then(|| place(kept.edit_start))
                .flatten();
            carried.extend(at.map(|at| (kept.from, kept.len, at + kept.offset)));
            at.is_none()
        });
        carried.retain(|(_, len, _)| *len > 0);
        moved.pieces.extend(carried);
        moved
    }

    /// How `node`, in `info`, names `name`, which `home` declares after the
    /// edit: plainly there, and elsewhere through the file's import of the
    /// module or, without one, an import of the name that the file gets.
    pub(super) fn reach(
        &mut self,
        items: &Items<'_>,
        home: &FileInfo,
        (name, public): (&str, bool),
        info: &FileInfo,
        node: SyntaxNode<'_>,
    ) -> Decided<String> {
        let free = |name: &str| match local_at(node, name) {
            Some(binder) => {
                let (line, _) = info.line_col(binder.name.text_range().start);
                Err(format!(
                    "`{name}` is the local declared on line {line} here"
                ))
            }
            None => Ok(()),
        };
        if info.file == home.file {
            free(name)?;
            return Ok(name.to_owned());
        }
        // Private is per directory (spec 10.3:2).
        if !public && directory(info) != directory(home) {
            return Err(format!(
                "`{name}` is private to the directory of {}",
                home.path
            ));
        }
        if let Some(binding) = import_binding(items.analysis, info.file, &home.physical) {
            free(&binding)?;
            return Ok(format!("{binding}.{name}"));
        }
        free(name)?;
        let key = (info.file, name.to_owned());
        if self.imported.contains_key(&key) {
            return Ok(name.to_owned());
        }
        if items.get(&info.logical, name).is_some() {
            return Err(format!(
                "this file already has a declaration named `{name}`, and does not import {}",
                home.path
            ));
        }
        let real = std::fs::canonicalize(&home.physical).ok();
        let path = directory(info).zip(real);
        let path = path.and_then(|(from, real)| import_path(&from, &real));
        let path = path.ok_or_else(|| format!("no path leads from this file to {}", home.path))?;
        let line = format!("const {name} = @import(\"{path}\").{name};");
        self.imported.insert(key, line);
        Ok(name.to_owned())
    }

    /// Write the imports that [`Self::reach`] added, after the last import of
    /// each file, and return the files with the names they got.
    pub(super) fn import(&mut self, analysis: &Analysis) -> Vec<(u32, String)> {
        let mut lines: BTreeMap<u32, Vec<String>> = BTreeMap::new();
        let mut names = Vec::new();
        for ((file, name), line) in std::mem::take(&mut self.imported) {
            lines.entry(file).or_default().push(line);
            names.push((file, name));
        }
        for (file, lines) in lines {
            let Some(info) = analysis.file(file) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            let text = info.text();
            let eol = line_ending(text, 0);
            let imports = child_nodes(tree.root())
                .filter(|item| item.kind() == SyntaxKind::Const && code(*item).contains("@import("))
                .last();
            match imports.map(|item| item.text_range().end) {
                Some(end) if last_on_line(text, end) => {
                    let lines = lines.join(eol);
                    self.insert(file, line_end(text, end), format!("{eol}{lines}"));
                }
                Some(end) => self.insert(file, end, format!(" {}", lines.join(" "))),
                None => {
                    let first = child_nodes(tree.root()).next();
                    let at = first.map_or(0, super::db::extent_start);
                    self.before_item(info, at, &lines.join(eol), eol);
                }
            }
        }
        names
    }

    /// Refuse edits that would lose a comment: one that is in the text they
    /// replace has to be in what they write.
    pub(super) fn keeps_comments(&self, analysis: &Analysis) -> Result<(), Refusal> {
        let mut gone = Vec::new();
        // What the edits write, all together: a comment may move from one
        // place to another.
        let mut written = String::new();
        for (file, edits) in &self.edits {
            let Some(info) = analysis.file(*file) else {
                continue;
            };
            let Some(tree) = info.tree() else { continue };
            let text = info.text();
            let mut edits = edits.clone();
            edits.sort_by_key(|edit| (edit.start, edit.end));
            for edit in &edits {
                let mut at = edit.start;
                while let Some(found) = text[at as usize..edit.end as usize].find("//") {
                    let start = at + found as u32;
                    // Two slashes in a string are none.
                    let inside = tree
                        .token_at_offset(start)
                        .filter(|token| token.text_range().contains(&start));
                    at = match inside {
                        Some(token) => token.text_range().end,
                        None => {
                            let end = line_end(text, start);
                            let comment = text[start as usize..end as usize].trim_end();
                            gone.push((info, start, comment));
                            end
                        }
                    }
                    .min(edit.end);
                }
            }
            for edit in &edits {
                written.push_str(&edit.text);
                written.push('\n');
            }
            crate::edits::apply(text, &edits)?;
        }
        let taken = |comment: &str| gone.iter().filter(|(.., known)| *known == comment).count();
        let lost = gone
            .iter()
            .copied()
            .find(|(_, _, comment)| written.matches(comment).count() < taken(comment));
        let Some((info, start, comment)) = lost else {
            return Ok(());
        };
        let (line, column) = info.line_col(start);
        Err(Refusal::new(
            "needs-decision",
            format!(
                "the comment `{}` in {}:{line} has no place in the new code; move it to a line of its own outside of this code, or take it out, first; nothing was written",
                first_line(comment),
                info.path
            ),
        )
        .with(json!([info.path, [line, column, info.line_text(line, column)]])))
    }

    fn before_item(&mut self, info: &FileInfo, at: u32, lines: &str, eol: &str) {
        self.insert(info.file, at, format!("{lines}{eol}{eol}"));
    }

    /// The edits, and the rest given to `options`.
    pub(super) fn finish(self, options: &mut ApplyOptions) -> BTreeMap<u32, Vec<TextEdit>> {
        options.kept = self.kept;
        options.relocated = self.relocated;
        self.edits
    }
}

/// One step of indentation, as the file has it.
pub(super) fn unit_of(text: &str) -> &'static str {
    if super::db::uses_tabs(text) {
        "\t"
    } else {
        "    "
    }
}

/// What it changes to evaluate some code before other code that came first.
pub(super) enum Sooner {
    Nothing,
    /// What has happened, or which trap comes first, when the program stops;
    /// what to say of each.
    Trap(Vec<String>),
    /// It can show, as the reason says.
    Order(String),
}

/// What changes when each of `moved` is evaluated before those of `passed`
/// that are written in front of it, all in one function of `info`.
pub(super) fn sooner<'a>(
    program: &mut Program,
    items: &Items<'a>,
    info: &'a FileInfo,
    moved: &[SyntaxNode<'a>],
    passed: &[SyntaxNode<'a>],
) -> Result<Sooner, Refusal> {
    // Nothing but a value, or, with `places`, what is read from a place.
    let calm = |node: SyntaxNode<'a>, places: bool| {
        let value = match node.kind() {
            SyntaxKind::FieldInit => child_nodes(node).last(),
            _ => Some(node),
        };
        value.map_or(places, |value| {
            only_a_value(items, &info.logical, value, places)
        })
    };
    let mut pairs = Vec::new();
    for one in moved {
        for other in passed {
            let behind = other.text_range().start > one.text_range().start;
            let free =
                calm(*one, false) || calm(*other, false) || calm(*one, true) && calm(*other, true);
            if !behind && !free {
                pairs.push((*one, *other));
            }
        }
    }
    let Some(first) = pairs.first() else {
        return Ok(Sooner::Nothing);
    };
    let shown = |(one, other): (SyntaxNode<'_>, SyntaxNode<'_>)| {
        format!(
            "`{}` would be evaluated before `{}`, which can change what either does; give one a `let` of its own first",
            first_line(code(one)),
            first_line(code(other))
        )
    };
    let Some(function) = around(first.0, is_function) else {
        return Ok(Sooner::Order(shown(*first)));
    };
    let facts = Facts::of(program, items.analysis, info, function)?;
    if facts.is_empty() {
        return Ok(Sooner::Order(shown(*first)));
    }
    let nodes = pairs
        .iter()
        .flat_map(|(one, other)| [*one, *other])
        .collect::<Vec<_>>();
    let judge = Judge::new(program, items.analysis, info, &facts, &nodes)?;
    let mut traps = Vec::new();
    for (one, other) in pairs {
        let does = |node| judge.of(info, &facts, &[node]);
        match does(one).swap(&does(other)) {
            Swap::Nothing => {}
            swap @ (Swap::Trap | Swap::Traps) => traps.push(format!(
                "MAY CHANGE: {}: `{}` is now evaluated before `{}`, {}",
                label(info, one),
                first_line(code(one)),
                first_line(code(other)),
                swap.if_stopped()
            )),
            Swap::Order => return Ok(Sooner::Order(shown((one, other)))),
        }
    }
    Ok(if traps.is_empty() {
        Sooner::Nothing
    } else {
        Sooner::Trap(traps)
    })
}
