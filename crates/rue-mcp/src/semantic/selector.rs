//! Choosing some of a tool's sites by where they are written.
//!
//! A tool that changes every construction or call of something can be told to
//! treat some of them differently: `{in: "tests.rue::*", value: "1"}`. `in`
//! is the handle, or a glob over handles, of what the site is written inside:
//! a function, method, type, constant, test (`test its name`) or module.

use super::db::{glob, module_selects};
use super::*;

/// What a test's name is written after.
const TEST: &str = "test ";

/// One `in` selector.
pub(crate) struct SiteSelector {
    written: String,
    /// The module part, as a path ending or a glob over as many trailing
    /// components as it has.
    module: Option<String>,
    /// The declaration part, with `::` written `.`; `None` takes the module
    /// whole.
    item: Option<String>,
}

impl SiteSelector {
    pub(crate) fn parse(written: &str) -> Result<Self, Refusal> {
        let written = written.trim();
        let (module, item) = match written.rsplit_once(".rue::") {
            Some((module, item)) => (Some(format!("{module}.rue")), Some(item)),
            None if written.ends_with(".rue") => (Some(written.to_owned()), None),
            None => (None, Some(written)),
        };
        if item.is_some_and(str::is_empty) {
            return Err(Refusal::new(
                "bad-arguments",
                format!(
                    "`{written}` selects nothing: write f, T.method, test NAME, file.rue or a glob such as file.rue::*"
                ),
            ));
        }
        Ok(Self {
            written: written.to_owned(),
            module,
            item: item.map(|item| item.replace("::", ".")),
        })
    }

    pub(crate) fn written(&self) -> &str {
        &self.written
    }

    /// Whether an editable file of the program holds something it names.
    pub(crate) fn names_something(&self, analysis: &Analysis) -> bool {
        analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .any(|info| match &self.item {
                None => self.selects(info, &[]),
                Some(_) => info.tree().is_some_and(|tree| {
                    super::introduce::descendants(tree.root())
                        .into_iter()
                        .any(|node| {
                            declared_name(node).is_some()
                                && self.selects(info, &enclosing_items(node))
                        })
                }),
            })
    }

    /// Whether it names modules and no declaration in them.
    pub(crate) fn whole_module(&self) -> bool {
        self.item.is_none()
    }

    /// Whether a site in `info` written inside `items` (outermost first, as
    /// [`enclosing_items`] gives them) is selected. Naming a type selects the
    /// sites in its methods.
    pub(crate) fn selects(&self, info: &FileInfo, items: &[String]) -> bool {
        let module = self.module.as_deref().is_none_or(|module| {
            [info.path.as_str(), info.logical.as_str()]
                .iter()
                .any(|path| module_selects(module, path))
        });
        module
            && self.item.as_deref().is_none_or(|item| {
                item == "*"
                    || items
                        .iter()
                        // A test is selected as one: `t*` is not every test.
                        .filter(|name| !name.starts_with(TEST) || item.starts_with(TEST))
                        .any(|name| glob(item, &name.replace("::", ".")))
            })
    }
}

/// The declarations `node` is written inside, outermost first, each with the
/// names of those around it: `Vehicle`, `Vehicle.new`. A test goes by `test`
/// and its name, which is free text and may be a function's too.
pub(crate) fn enclosing_items(node: SyntaxNode<'_>) -> Vec<String> {
    let mut names = Vec::new();
    let mut current = Some(node);
    while let Some(node) = current {
        names.extend(declared_name(node));
        current = node.parent();
    }
    names.reverse();
    (1..=names.len())
        .map(|count| names[..count].join("."))
        .collect()
}

/// The name of the declaration `node` is, when it is one.
fn declared_name(node: SyntaxNode<'_>) -> Option<String> {
    match node.kind() {
        SyntaxKind::Function
        | SyntaxKind::Method
        | SyntaxKind::Struct
        | SyntaxKind::Enum
        | SyntaxKind::DropFn
        | SyntaxKind::Const => direct_tokens(node)
            .find(is_ident)
            .map(|token| token.text().to_owned()),
        SyntaxKind::Test => direct_tokens(node)
            .find(|token| token.text().starts_with('"'))
            .map(|token| format!("{TEST}{}", token.text().trim_matches('"'))),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_whole_names() {
        assert!(glob("Vehicle.*", "Vehicle.new"));
        assert!(glob("*_tests", "text_tests"));
        assert!(glob("a?c", "abc"));
        assert!(!glob("Vehicle", "Vehicle.new"));
        assert!(!glob("new", "Vehicle.new"));
        assert!(!glob("vehicle.*", "Vehicle.new"));
        assert!(glob(r"a\*b", "a*b") && !glob(r"a\*b", "axb"));
        assert!(glob(r"a\?*", "a?b") && !glob(r"a\?*", "axb"));
        assert!(glob(r"a\\*", r"a\b") && glob(r"a\b", r"a\b"));
    }

    #[test]
    fn module_parts_match_path_endings() {
        assert!(module_selects("tests.rue", "src/tests.rue"));
        assert!(!module_selects("tests.rue", "src/my_tests.rue"));
        assert!(module_selects("*_tests.rue", "src/my_tests.rue"));
        assert!(!module_selects("*_tests.rue", "src/tests.rue"));
        assert!(!module_selects("a/b/*.rue", "b/c.rue"));
    }

    #[test]
    fn a_selector_must_select_something() {
        assert!(SiteSelector::parse("tests.rue::").is_err());
        assert!(SiteSelector::parse("").is_err());
        assert!(SiteSelector::parse("tests.rue").is_ok());
    }
}
