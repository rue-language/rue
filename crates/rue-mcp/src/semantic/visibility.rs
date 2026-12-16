//! `set-visibility`: make declarations `pub` or private (ADR-0099 named
//! refactorings).
//!
//! Visibility is per directory, not per file (spec 10.3): a private item can
//! be used in every file of its directory. So `pub` may go when every use is
//! in that directory, and putting it changes nothing that compiles.

use super::fields::{counted, label, listed, policy_argument};
use super::paths::{Paths, Use, directory, handle, names_given, selected};
use super::*;
use rue_lexer::TokenKind;

pub(crate) fn set_visibility_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let public = arguments
        .get("pub")
        .and_then(Value::as_bool)
        .ok_or_else(|| Refusal::new("bad-arguments", "pub must be true or false"))?;
    let policy = policy_argument(arguments)?;
    names_given(arguments, "name")?;

    with_program(root, |program, analysis, timing| {
        let paths = Paths::new(analysis);
        let items = &paths.items;
        let chosen = selected(items, arguments, "name")?;
        let mut edits: BTreeMap<u32, Vec<TextEdit>> = BTreeMap::new();
        let (mut changed, mut already) = (Vec::new(), Vec::new());
        for declaration in chosen {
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
            // After the directives, if any.
            let first = direct_tokens(node).next().expect("an item has a keyword");
            let written = first.kind() == TokenKind::Pub;
            if written == public {
                already.push(name);
                continue;
            }
            let start = first.text_range().start;
            let end = if written {
                let after = &info.text()[first.text_range().end as usize..];
                let space = after.len() - after.trim_start().len();
                first.text_range().end + space as u32
            } else {
                start
            };
            edits.entry(info.file).or_default().push(TextEdit {
                start,
                end,
                text: if public { "pub " } else { "" }.to_owned(),
            });
            changed.push((declaration, info, name));
        }

        let uses = if public { Vec::new() } else { paths.uses() };
        let mut left = Vec::new();
        if !public {
            let mut outside = Vec::new();
            for found in &uses {
                for (declaration, info, name) in &changed {
                    let named = found
                        .through
                        .iter()
                        .chain(found.end.iter().map(|(end, _)| end))
                        .any(|named| named.id == declaration.id);
                    if named && directory(found.info) != directory(info) {
                        let row = (name.as_str(), found);
                        if found.checked {
                            outside.push(row);
                        } else {
                            left.push(row);
                        }
                    }
                }
            }
            let rows = |uses: &[(&str, &Use<'_>)]| {
                listed(
                    uses.iter()
                        .map(|(name, found)| format!("{}: {name}", place(found)))
                        .collect(),
                )
            };
            if !outside.is_empty() {
                return Err(Refusal::new(
                    "still-used-outside",
                    format!(
                        "other directories use {} in {}, where a private item is out of reach (spec 10.3:3); nothing was written",
                        naming(outside.iter().map(|(name, _)| *name)),
                        counted(outside.len(), "place"),
                    ),
                )
                .with(rows(&outside)));
            }
            if !left.is_empty() && policy == "refuse" {
                return Err(Refusal::new(
                    "unverified-sites",
                    format!(
                        "code the compiler could not check, such as a generic function nothing calls or one with errors, uses {} from other directories at {}; pass unverified: \"skip\" to make it private anyway, where that code no longer compiles",
                        naming(left.iter().map(|(name, _)| *name)),
                        counted(left.len(), "site"),
                    ),
                )
                .with(rows(&left)));
            }
            left.sort_by_key(|(_, found)| (found.info.file, found.start()));
        }
        let left = left
            .iter()
            .map(|(name, found)| format!("{}: {name}", place(found)))
            .collect::<Vec<_>>();

        let mut result = json!({
            "pub": public,
            "changed": names(changed.iter().map(|(_, _, name)| name.clone()).collect()),
            "behaviourChanged": false,
        });
        if !already.is_empty() {
            result["already"] = names(already);
        }
        if changed.is_empty() {
            result["note"] = json!(format!(
                "nothing to change: {} already",
                if public {
                    "every one is pub"
                } else {
                    "every one is private"
                }
            ));
            result["time"] = timing.value(analysis);
            return Ok(result);
        }
        let mut behaviour = vec![if public {
            "visibility only decides which code compiles, and pub allows more: results stay the same"
        } else {
            "visibility only decides which code compiles: results stay the same"
        }
        .to_owned()];
        if !public {
            behaviour.push("files in the same directory can still use them: a private item belongs to its directory, not its file".to_owned());
            behaviour.push(format!(
                "Only this program was checked; other programs importing {} were not.",
                naming_files(changed.iter().map(|(_, info, _)| info.path.as_str()))
            ));
        }
        result["behaviour"] = json!(behaviour);
        if !left.is_empty() {
            result["unverified"] = listed(left);
        }
        let changes = fields::file_changes(analysis, edits);
        let options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        for (key, value) in outcome {
            result[key] = value;
        }
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}

/// `path:line item` of a use.
pub(super) fn place(found: &Use<'_>) -> String {
    label(found.info, found.first.parent())
}

/// Names a message or a list shows before it counts the rest.
const SHOWN_NAMES: usize = 50;

/// Names as a result shows them: all of them, or the first and a count.
pub(super) fn names(mut names: Vec<String>) -> Value {
    let count = names.len();
    if count <= SHOWN_NAMES {
        return json!(names);
    }
    names.truncate(SHOWN_NAMES);
    json!({"count": count, "names": names, "more": count - SHOWN_NAMES})
}

/// `` `a`, `b` and 3 more ``, each name once.
pub(super) fn naming<'n>(names: impl Iterator<Item = &'n str>) -> String {
    let distinct = names.collect::<BTreeSet<_>>();
    let shown = distinct
        .iter()
        .take(3)
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>();
    match distinct.len() - shown.len() {
        0 => shown.join(", "),
        more => format!("{} and {more} more", shown.join(", ")),
    }
}

fn naming_files<'n>(paths: impl Iterator<Item = &'n str>) -> String {
    naming(paths).replace('`', "")
}
