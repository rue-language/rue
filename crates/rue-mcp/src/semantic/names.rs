//! Names written the way Rue code names things in another module.
//!
//! The tools print and take `model.rue::NONE`. Code writes `model.NONE`,
//! through an import, and so do many callers. [`canonical`] puts the first
//! form for the second in the arguments of a call, before the tool sees them,
//! so that every tool takes both.

use super::db::{glob, name_matches};
use super::program::Sources;
use super::*;

/// Where each tool takes the names of declarations: a path through objects
/// and lists. Not here is what names a field of the type given beside it, a
/// new declaration, or a type as code writes it.
const PLACES: &[(&str, &[&str])] = &[
    ("definition", &["name"]),
    ("references", &["name"]),
    ("impact", &["name"]),
    ("rename", &["name"]),
    (
        "change-signature",
        &["changes.name", "changes.params.sites.in"],
    ),
    ("add-field", &["type", "sites.in"]),
    ("remove-field", &["field"]),
    ("add-variant", &["type", "sites.in"]),
    ("remove-variant", &["variant"]),
    ("set-visibility", &["name"]),
    ("move", &["name", "with", "after", "before"]),
    ("extract-function", &["in"]),
    ("inline-function", &["name", "sites"]),
    ("extract-variable", &["in"]),
    ("inline-variable", &["in"]),
    ("change-return-type", &["name", "sites.in"]),
    ("extract-struct", &["type"]),
    ("inline-struct", &["field"]),
    ("convert-to-method", &["name"]),
    ("convert-to-function", &["name"]),
    ("outline", &["name"]),
    ("show", &["handles"]),
    ("edit", &["ops.handle", "ops.after"]),
    ("find", &["in"]),
    ("rewrite", &["in"]),
    ("introduce-enum", &["constants"]),
    ("introduce-newtype", &["seeds", "keep"]),
    ("split-field", &["type", "seeds", "keep", "sites.in"]),
];

/// Imports followed through one name; more are a cycle.
const DEPTH: usize = 16;

/// `arguments` of `tool` with the names that lead through a module written
/// `file.rue::name`. A name that does not is left for the tool to refuse.
pub(crate) fn canonical(
    tool: &str,
    mut arguments: Map<String, Value>,
) -> Result<Map<String, Value>, Refusal> {
    let Some((_, places)) = PLACES.iter().find(|(name, _)| *name == tool) else {
        return Ok(arguments);
    };
    let Some(root) = arguments.get("root").and_then(Value::as_str) else {
        return Ok(arguments);
    };
    let root = root.to_owned();
    let mut value = Value::Object(std::mem::take(&mut arguments));
    let mut written = Vec::new();
    for place in *places {
        names_at(&mut value, place, &mut |name| {
            if through(name).is_some() {
                written.push(name.clone());
            }
        });
    }
    if !written.is_empty() {
        let found = with_sources(&root, |sources, _| {
            let mut found = HashMap::new();
            for name in written {
                if let Some(canonical) = resolve(sources, &name, tool == "outline")? {
                    found.insert(name, canonical);
                }
            }
            Ok(found)
        });
        let found = match found {
            Err(refusal) if refusal.reason == AMBIGUOUS => return Err(refusal),
            // The tool says what is wrong with the program.
            found => found.unwrap_or_default(),
        };
        for place in *places {
            names_at(&mut value, place, &mut |name| {
                if let Some(canonical) = found.get(name) {
                    name.clone_from(canonical);
                }
            });
        }
    }
    match value {
        Value::Object(arguments) => Ok(arguments),
        _ => unreachable!("it was made an object"),
    }
}

const AMBIGUOUS: &str = "ambiguous";

/// Each string at `place` in `value`, or in a list there.
fn names_at(value: &mut Value, place: &str, work: &mut dyn FnMut(&mut String)) {
    match value {
        Value::Array(items) => {
            for item in items {
                names_at(item, place, work);
            }
        }
        Value::Object(object) => {
            let (key, rest) = place.split_once('.').unwrap_or((place, ""));
            // `after` of another operation is source text.
            let text = key == "after" && object.get("op").is_some_and(|op| op != "insert");
            if let Some(value) = object.get_mut(key).filter(|_| !place.is_empty() && !text) {
                names_at(value, rest, work);
            }
        }
        Value::String(name) if place.is_empty() => work(name),
        _ => {}
    }
}

/// The first component of `name` and the rest, if the first may be a module:
/// types start with a capital.
fn through(name: &str) -> Option<(&str, &str)> {
    let end = name.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))?;
    let (head, rest) = name.split_at(end);
    let rest = rest.strip_prefix("::").or_else(|| rest.strip_prefix('.'))?;
    let module = head.starts_with(|c: char| c.is_ascii_lowercase() || c == '_');
    // `model.rue` and `model.rue::f` are canonical.
    let file = rest == "rue" || rest.starts_with("rue::");
    (module && !file && !rest.is_empty()).then_some((head, rest))
}

/// The name of one declaration at the front of `rest`.
fn first(rest: &str) -> &str {
    &rest[..rest.find(['.', ':', '(']).unwrap_or(rest.len())]
}

/// `name`, which leads through a module, in the form the tools print; none
/// if it leads nowhere, or if it names a member of a type (`model.two` for
/// the method `two` of a type `model`), as it did before modules could be
/// named: the tool finds that itself.
///
/// `sub.model.NONE` leads through the file `sub/model.rue` when no module
/// `sub` holds `model`.
fn resolve(sources: &Sources, name: &str, loose: bool) -> Result<Option<String>, Refusal> {
    let Some((head, rest)) = through(name) else {
        return Ok(None);
    };
    if is_member(sources, head, rest) {
        return Ok(None);
    }
    let root = sources
        .files
        .iter()
        .find(|info| info.physical == sources.root());
    let imported = root.and_then(|root| sources.imported(&root.logical, head));
    let files = |file: &str| {
        let files = sources.files.iter();
        let files = files.filter(|info| info.editable && path_ends_with(&info.logical, file));
        files.map(|info| info.logical.as_str()).collect::<Vec<_>>()
    };
    let mut modules = files(&format!("{head}.rue"));
    modules.extend(imported);
    modules.sort_unstable();
    modules.dedup();
    let mut found = BTreeSet::new();
    for module in modules {
        found.extend(inside(sources, module, rest, loose, 0));
    }
    // A directory and a file in it.
    let stem = first(rest);
    let further = rest[stem.len()..].strip_prefix('.');
    if let (true, Some(further)) = (found.is_empty(), further) {
        for module in files(&format!("{head}/{stem}.rue")) {
            found.extend(inside(sources, module, further, loose, 0));
        }
    }
    if found.len() > 1 {
        let found = found.into_iter().collect::<Vec<_>>();
        return Err(Refusal::new(
            AMBIGUOUS,
            format!(
                "`{name}` may be any of {}; write the one you mean",
                found.join(", ")
            ),
        )
        .with(json!(found)));
    }
    Ok(found.pop_first())
}

/// Whether `rest` names a member of a type of the program called `head`.
fn is_member(sources: &Sources, head: &str, rest: &str) -> bool {
    let member = first(rest);
    sources.declarations().any(|(info, id, (start, end))| {
        let text = || &info.text()[start as usize..end as usize];
        let holds = match id.kind {
            "struct" | "enum" => true,
            "function" => text()
                .split('{')
                .next()
                .is_some_and(|header| header.trim_end().ends_with("-> type")),
            _ => false,
        };
        let words = || text().split(|c: char| !(c.is_alphanumeric() || c == '_'));
        info.editable
            && id.owner.is_none()
            && &*id.name == head
            && holds
            && (member.contains(['*', '?']) || words().any(|word| word == member))
    })
}

/// What `rest` names in `module`, directly or through what that imports.
fn inside(
    sources: &Sources,
    module: &str,
    rest: &str,
    loose: bool,
    depth: usize,
) -> Option<String> {
    let name = first(rest);
    let further = rest[name.len()..]
        .strip_prefix("::")
        .or_else(|| rest[name.len()..].strip_prefix('.'));
    if let (Some(further), Some(target)) = (further, sources.imported(module, name))
        && depth < DEPTH
    {
        return inside(sources, target, further, loose, depth + 1);
    }
    let declared = sources.declarations().any(|(_, id, _)| {
        let same = match loose {
            true => name_matches(name, &id.name),
            false => glob(name, &id.name),
        };
        &*id.module == module && id.owner.is_none() && id.kind != "test" && same
    });
    // The standard library's logical paths start with a NUL byte.
    declared.then(|| format!("{}::{rest}", module.trim_start_matches('\0')))
}
