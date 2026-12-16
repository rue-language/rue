//! What each written path of a program names.
//!
//! A module-level name in Rue means the declaration of its own file, unless a
//! local hides it, and a `.` after a module goes to a member of that module
//! (spec 10.3:8, 10.4). So where a path leads is a fact of the sources, in
//! code the compiler did not analyse too, and the tools that depend on who
//! uses a declaration, and from where, read it here.

use super::fields::Items;
use super::*;
use rue_compiler::unstable::ResolvedDeclaration;
use rue_lexer::TokenKind;
use rue_parser::syntax::SyntaxToken;
use std::collections::HashSet;

/// Where a path starts.
#[derive(Clone, Copy)]
pub(super) enum Head<'a> {
    /// A name its module declares.
    Name(&'a ResolvedDeclaration),
    /// A local that is a module: `let m = @import("m.rue");`.
    Local,
    /// `@import("m.rue")` itself, and where its path is written.
    Import(SyntaxToken<'a>),
}

/// A written path that leads to a module-level declaration.
pub(super) struct Use<'a> {
    pub(super) info: &'a FileInfo,
    pub(super) head: Head<'a>,
    /// The path's first token.
    pub(super) first: SyntaxToken<'a>,
    /// The declaration it leads to, by its name there. `None` for an import
    /// that nothing follows.
    pub(super) end: Option<(&'a ResolvedDeclaration, SyntaxToken<'a>)>,
    /// The module bindings on the way, the head included.
    pub(super) through: Vec<&'a ResolvedDeclaration>,
    /// Whether the one name is also a field's label: `P { LIMIT }`.
    pub(super) shorthand: bool,
    /// Whether the compiler checked the code around it.
    pub(super) checked: bool,
}

impl Use<'_> {
    pub(super) fn start(&self) -> u32 {
        self.first.text_range().start
    }
}

/// What binds a name around some place.
pub(super) struct Binder<'t> {
    pub(super) name: SyntaxToken<'t>,
    /// The value of a plain `let name = value;`.
    value: Option<SyntaxNode<'t>>,
}

/// The local or parameter that `name` is where `node` is written, if it is
/// one there: a `let` counts after its statement and in its own block only.
pub(super) fn local_at<'t>(node: SyntaxNode<'t>, name: &str) -> Option<Binder<'t>> {
    let named = |token: &SyntaxToken<'_>| token.text() == name;
    let mut inner = node;
    while let Some(around) = inner.parent() {
        let at = inner.text_range().start;
        match around.kind() {
            SyntaxKind::Block => {
                let bound = child_nodes(around)
                    .take_while(|statement| statement.text_range().start < at)
                    .filter_map(|statement| find_kind(statement, &[SyntaxKind::Let]))
                    .filter_map(|statement| {
                        let pattern = child_nodes(statement)
                            .find(|child| child.kind() == SyntaxKind::LetPattern)?;
                        let name = introduce::bound_names(pattern).into_iter().find(named)?;
                        let plain = !child_nodes(pattern).any(|_| true);
                        Some(Binder {
                            name,
                            value: child_nodes(statement).last().filter(|_| plain),
                        })
                    })
                    .last();
                if bound.is_some() {
                    return bound;
                }
            }
            SyntaxKind::MatchArm => {
                let pattern = child_nodes(around).next().filter(|first| *first != inner);
                let mut names = pattern.map(introduce::bound_names).unwrap_or_default();
                names.retain(named);
                if let Some(name) = names.pop() {
                    return Some(Binder { name, value: None });
                }
            }
            SyntaxKind::For if inner.kind() == SyntaxKind::Block => {
                if let Some(name) = introduce::bound_names(around).into_iter().find(named) {
                    return Some(Binder { name, value: None });
                }
            }
            SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::ExternFn => {
                let name = child_nodes(around)
                    .filter(|child| child.kind() == SyntaxKind::Param && *child != inner)
                    .filter_map(|param| direct_tokens(param).find(is_ident))
                    .find(named);
                if let Some(name) = name {
                    return Some(Binder { name, value: None });
                }
            }
            _ => {}
        }
        inner = around;
    }
    None
}

/// Tells the members of values from those of modules, by what is written.
///
/// `m.len` is an item where `m` is a module, under whatever name a local or a
/// `comptime` parameter gives it, and a field or method where `m` is a value.
/// In code that the compiler did not analyse nothing else says which.
pub(crate) struct Values<'a> {
    items: Items<'a>,
    sites: HashMap<(u32, u32), Vec<&'a Site>>,
}

impl<'a> Values<'a> {
    pub(crate) fn new(analysis: &'a Analysis) -> Self {
        Self {
            items: Items::new(analysis),
            sites: introduce::exact_sites(analysis),
        }
    }

    /// Whether `token` is written behind the `.` of what certainly is a value.
    pub(crate) fn has_member(&self, info: &FileInfo, token: SyntaxToken<'_>) -> bool {
        let Some(tree) = info.tree() else {
            return false;
        };
        let before = |token: SyntaxToken<'_>| {
            let dot = previous_token(tree, token).filter(|dot| dot.kind() == TokenKind::Dot)?;
            previous_token(tree, dot).map(|before| before.text_range().start)
        };
        let Some(mut start) = before(token) else {
            return false;
        };
        // All of `a.b.c` is a value when `a` is one.
        loop {
            let Some(first) = tree.token_at_offset(start) else {
                return false;
            };
            if first.kind() == TokenKind::SelfValue {
                return true;
            }
            if !is_ident(&first) {
                return false;
            }
            match before(first) {
                Some(at) => start = at,
                None => return self.names_value(info, first, 0),
            }
        }
    }

    /// Whether the local that `name` is holds a value, and not a module or a
    /// type. A name that is no local may be anything.
    fn names_value(&self, info: &FileInfo, name: SyntaxToken<'_>, steps: usize) -> bool {
        let Some(local) = local_at(name.parent(), name.text()) else {
            return false;
        };
        let holder = local.name.parent();
        match holder.kind() {
            SyntaxKind::Param => !super::bodies::is_comptime(holder),
            SyntaxKind::LetPattern
            | SyntaxKind::StructPatternField
            | SyntaxKind::PatternElement => match local.value {
                Some(value) => {
                    let written = value.parent().and_then(super::bodies::written_type);
                    match written {
                        Some(ty) => super::fields::code(ty) != "type",
                        None => steps < 64 && self.is_value(info, value, steps + 1),
                    }
                }
                // What a struct is taken apart into; the name of a match arm
                // or a loop may be anything.
                None => super::bodies::around(holder, |kind| {
                    matches!(
                        kind,
                        SyntaxKind::Let | SyntaxKind::MatchArm | SyntaxKind::For
                    )
                })
                .is_some_and(|around| around.kind() == SyntaxKind::Let),
            },
            _ => false,
        }
    }

    fn is_value(&self, info: &FileInfo, node: SyntaxNode<'_>, steps: usize) -> bool {
        match node.kind() {
            SyntaxKind::Literal
            | SyntaxKind::StructLit
            | SyntaxKind::ArrayLit
            | SyntaxKind::Unary
            | SyntaxKind::Binary => true,
            SyntaxKind::Paren | SyntaxKind::FieldAccess | SyntaxKind::Index => child_nodes(node)
                .next()
                .is_some_and(|inner| self.is_value(info, inner, steps)),
            SyntaxKind::Path => {
                let first = node.first_token();
                first.kind() == TokenKind::SelfValue
                    || is_ident(&first) && self.names_value(info, first, steps)
            }
            // A function may give a type, or a module in one.
            SyntaxKind::Call | SyntaxKind::MethodCall => {
                let called = name_before(node, is_arg_list)
                    .and_then(|(start, _)| self.sites.get(&(info.file, start)));
                let mut called = called.into_iter().flatten().peekable();
                called.peek().is_some()
                    && called.all(|site| {
                        let ResolvedUseTarget::Definition(id) = &site.target else {
                            return false;
                        };
                        let declaration = self.items.declaration(id);
                        declaration
                            .and_then(|declaration| self.items.node(declaration))
                            .is_some_and(|function| {
                                super::bodies::is_function(function.kind())
                                    && super::bodies::written_type(function)
                                        .is_none_or(|ty| super::fields::code(ty) != "type")
                            })
                    })
            }
            _ => false,
        }
    }
}

/// Whether `token` is a name written to say what something means, not to
/// declare, bind or label it.
pub(super) fn is_use(tree: &SyntaxTree, token: SyntaxToken<'_>) -> bool {
    if !matches!(token.kind(), TokenKind::Ident(_))
        || previous_token(tree, token).is_some_and(|before| before.kind() == TokenKind::Dot)
    {
        return false;
    }
    let parent = token.parent();
    let next = next_token(tree, token).map(|token| token.kind());
    match parent.kind() {
        SyntaxKind::Directive
        | SyntaxKind::Function
        | SyntaxKind::ExternBlock
        | SyntaxKind::ExternFn
        | SyntaxKind::Struct
        | SyntaxKind::Enum
        | SyntaxKind::Variant
        | SyntaxKind::AssocType
        | SyntaxKind::DropFn
        | SyntaxKind::Const
        | SyntaxKind::Test
        | SyntaxKind::Method
        | SyntaxKind::Param
        | SyntaxKind::Field
        | SyntaxKind::Interface
        | SyntaxKind::InterfaceRequirement
        | SyntaxKind::For
        | SyntaxKind::StructPatternField => false,
        // A field's name, or with no value the value too.
        SyntaxKind::FieldInit => next != Some(TokenKind::Colon),
        SyntaxKind::LetPattern | SyntaxKind::Pattern | SyntaxKind::PatternElement => matches!(
            next,
            Some(TokenKind::Dot | TokenKind::LBrace | TokenKind::LParen)
        ),
        // `@name(`
        SyntaxKind::Intrinsic => {
            previous_token(tree, token).is_none_or(|before| before.kind() != TokenKind::At)
        }
        _ => true,
    }
}

/// The path `@import("path")` is given, when `node` is one.
fn import_path<'t>(node: SyntaxNode<'t>) -> Option<SyntaxToken<'t>> {
    if node.kind() != SyntaxKind::Intrinsic {
        return None;
    }
    let mut tokens = node.tokens().filter(|token| token.kind() != TokenKind::At);
    let name = tokens.next()?;
    (name.text().trim_start_matches('@') == "import")
        .then(|| tokens.find(|token| token.text().starts_with('"')))
        .flatten()
}

/// The program's written paths.
pub(super) struct Paths<'a> {
    pub(super) items: Items<'a>,
    /// Each module's file by its real path.
    files: HashMap<PathBuf, &'a FileInfo>,
    /// What each string of an `@import` names, by the file it is in: to look
    /// is slow, and the same imports are asked for again and again.
    imports: RefCell<HashMap<(u32, String), Option<&'a FileInfo>>>,
}

impl<'a> Paths<'a> {
    pub(super) fn new(analysis: &'a Analysis) -> Self {
        let files = analysis
            .files
            .iter()
            .filter_map(|info| Some((std::fs::canonicalize(&info.physical).ok()?, info)))
            .collect();
        Self {
            items: Items::new(analysis),
            files,
            imports: RefCell::default(),
        }
    }

    pub(super) fn file_at(&self, path: &Path) -> Option<&'a FileInfo> {
        self.files.get(path).copied()
    }

    /// The module that `written`, the string of an `@import` in `info`, names.
    /// The standard library is not looked for.
    pub(super) fn imported(&self, info: &FileInfo, written: &str) -> Option<&'a FileInfo> {
        let key = (info.file, written.trim_matches('"').to_owned());
        // Not a path, whatever directory is there.
        if key.1 == "std" {
            return None;
        }
        if let Some(known) = self.imports.borrow().get(&key) {
            return *known;
        }
        let found = self.find_import(info, &key.1);
        self.imports.borrow_mut().insert(key, found);
        found
    }

    fn find_import(&self, info: &FileInfo, written: &str) -> Option<&'a FileInfo> {
        let from = std::fs::canonicalize(info.physical.parent()?).ok()?;
        let path = if written.ends_with(".rue") {
            from.join(written)
        } else {
            let name = Path::new(written).file_name()?.to_str()?;
            from.join(written).join(format!("_{name}.rue"))
        };
        self.file_at(&std::fs::canonicalize(path).ok()?)
    }

    /// The logical path of the module that `value`, written in `info`, is.
    fn module_of(&self, info: &'a FileInfo, value: SyntaxNode<'a>, depth: u32) -> Option<&'a str> {
        if let Some(path) = import_path(value) {
            return Some(&self.imported(info, path.text())?.logical);
        }
        let path = fields::path_of(value)?;
        let mut rest = path.as_slice();
        let mut module = match local_at(value, path[0]) {
            Some(binder) if depth > 0 => {
                rest = &rest[1..];
                self.module_of(info, binder.value?, depth - 1)?
            }
            Some(_) => return None,
            None => &info.logical,
        };
        for name in rest {
            module = self.items.get(module, name)?.imports.as_deref()?;
        }
        Some(module)
    }

    /// Every path written in the program's own files that leads to a
    /// module-level declaration.
    pub(super) fn uses(&self) -> Vec<Use<'a>> {
        let analysis = self.items.analysis;
        let mut uses = Vec::new();
        for info in analysis.files.iter().filter(|info| !info.is_std) {
            let Some(tree) = info.tree() else { continue };
            let bodies = analysis
                .resolved
                .bodies
                .iter()
                .filter(|body| body.file == info.file)
                .map(|body| (body.start, body.end))
                .collect::<Vec<_>>();
            let nodes = introduce::descendants(tree.root());
            // Locals that are modules, by name: few files have any.
            let modules = nodes
                .iter()
                .filter(|node| node.kind() == SyntaxKind::Let)
                .filter_map(|statement| {
                    let value = child_nodes(*statement).last()?;
                    self.module_of(info, value, MODULE_CHAIN)?;
                    direct_names(*statement)
                })
                .flatten()
                .collect::<HashSet<_>>();
            for token in tree.root().tokens() {
                if !is_use(tree, token) {
                    continue;
                }
                let declared = self.items.get(&info.logical, token.text());
                if declared.is_none() && !modules.contains(token.text()) {
                    continue;
                }
                let (head, module) = match local_at(token.parent(), token.text()) {
                    Some(binder) => {
                        let module = binder
                            .value
                            .and_then(|value| self.module_of(info, value, MODULE_CHAIN));
                        match module {
                            Some(module) => (Head::Local, Some(module)),
                            None => continue,
                        }
                    }
                    None => match declared {
                        Some(declared) => (Head::Name(declared), declared.imports.as_deref()),
                        None => continue,
                    },
                };
                uses.extend(self.follow(info, tree, &bodies, head, token, token, module));
            }
            for node in nodes {
                let Some(path) = import_path(node) else {
                    continue;
                };
                let module = self
                    .imported(info, path.text())
                    .map(|info| info.logical.as_str());
                let (first, last) = (node.first_token(), node.last_token());
                uses.extend(self.follow(
                    info,
                    tree,
                    &bodies,
                    Head::Import(path),
                    first,
                    last,
                    module,
                ));
            }
        }
        uses
    }

    /// The names used in `range` of `info` that are neither locals nor
    /// declared in the file: the language's own, or an interface's, whose
    /// meaning a declaration of that name would take over.
    pub(super) fn undeclared_names(
        &self,
        info: &'a FileInfo,
        range: (u32, u32),
    ) -> Vec<SyntaxToken<'a>> {
        self.undeclared_where(info, range, |_| true)
    }

    /// Those of them that `wanted`, which is asked first, accepts.
    fn undeclared_where(
        &self,
        info: &'a FileInfo,
        (start, end): (u32, u32),
        wanted: impl Fn(&str) -> bool,
    ) -> Vec<SyntaxToken<'a>> {
        let Some(tree) = info.tree() else {
            return Vec::new();
        };
        tree.root()
            .tokens()
            .skip_while(|token| token.text_range().start < start)
            .take_while(|token| token.text_range().start < end)
            .filter(|token| {
                wanted(token.text())
                    && is_use(tree, *token)
                    && self.items.get(&info.logical, token.text()).is_none()
                    && local_at(token.parent(), token.text()).is_none()
            })
            .collect()
    }

    /// The first of them called `name`, in the whole file or in `range`.
    pub(super) fn undeclared(
        &self,
        info: &'a FileInfo,
        name: &str,
        range: Option<(u32, u32)>,
    ) -> Option<(&'a FileInfo, SyntaxToken<'a>)> {
        self.undeclared_where(info, range.unwrap_or((0, u32::MAX)), |text| text == name)
            .into_iter()
            .next()
            .map(|token| (info, token))
    }

    /// The path whose head is `first` to `last` and means `module`, if a
    /// module.
    fn follow(
        &self,
        info: &'a FileInfo,
        tree: &'a SyntaxTree,
        bodies: &[(u32, u32)],
        head: Head<'a>,
        first: SyntaxToken<'a>,
        last: SyntaxToken<'a>,
        module: Option<&'a str>,
    ) -> Option<Use<'a>> {
        let mut end = None;
        let mut through = Vec::new();
        if let Head::Name(declared) = head {
            end = Some((declared, first));
        }
        let (mut module, mut token) = (module, last);
        while let Some(inside) = module {
            let name = next_token(tree, token)
                .filter(|dot| dot.kind() == TokenKind::Dot)
                .and_then(|dot| next_token(tree, dot));
            let Some(member) = name.and_then(|name| self.items.get(inside, name.text())) else {
                break;
            };
            through.extend(end.map(|(binding, _)| binding));
            token = name.expect("a member has a name");
            end = Some((member, token));
            module = member.imports.as_deref();
        }
        if end.is_none() && matches!(head, Head::Local) {
            return None;
        }
        let at = first.text_range().start;
        let parent = first.parent();
        Some(Use {
            info,
            head,
            first,
            end,
            through,
            shorthand: parent.kind() == SyntaxKind::FieldInit
                && direct_tokens(parent).count() == 1
                && !child_nodes(parent).any(|_| true),
            checked: !in_body(parent) || bodies.iter().any(|(from, to)| *from <= at && at < *to),
        })
    }
}

/// The directory `info`'s file is in, which is what visibility goes by.
pub(super) fn directory(info: &FileInfo) -> Option<PathBuf> {
    std::fs::canonicalize(info.physical.parent()?).ok()
}

/// How many locals that name one another in turn are followed.
const MODULE_CHAIN: u32 = 8;

/// The names a `let` binds.
fn direct_names<'t>(statement: SyntaxNode<'t>) -> Option<Vec<&'t str>> {
    let pattern = child_nodes(statement).find(|child| child.kind() == SyntaxKind::LetPattern)?;
    let names = introduce::bound_names(pattern);
    Some(names.into_iter().map(|name| name.text()).collect())
}

/// Whether `node` is in the body of a function, method, destructor or test,
/// which the compiler checks only when something calls it. Signatures and
/// constants it always checks.
fn in_body(node: SyntaxNode<'_>) -> bool {
    let mut inner = node;
    while let Some(around) = inner.parent() {
        let item = matches!(
            around.kind(),
            SyntaxKind::Function | SyntaxKind::Method | SyntaxKind::Test | SyntaxKind::DropFn
        );
        if item && inner.kind() == SyntaxKind::Block {
            return true;
        }
        inner = around;
    }
    false
}

// --- Choosing declarations -----------------------------------------------------

/// `name`, or `module.rue::name` where several modules declare it.
pub(super) fn handle(items: &Items<'_>, id: &ResolvedDefinitionId) -> String {
    let shared = items
        .analysis
        .files
        .iter()
        .filter(|info| info.editable && info.logical != *id.module)
        .any(|info| items.get(&info.logical, &id.name).is_some());
    if shared {
        format!("{}::{}", id.module.trim_start_matches('\0'), id.name)
    } else {
        id.name.to_string()
    }
}

/// What a declaration is called in a message.
pub(super) fn kind_name(id: &ResolvedDefinitionId) -> &'static str {
    match id.kind {
        "module" => "module binding",
        "associated-function" => "associated function",
        "const" => "constant",
        kind => kind,
    }
}

/// The handles and globs the argument `key` gives, which are well formed.
pub(super) fn names_given<'n>(
    arguments: &'n Map<String, Value>,
    key: &str,
) -> Result<Vec<&'n str>, Refusal> {
    let bad = || {
        Refusal::new(
            "bad-arguments",
            format!("{key} must be a handle or a list of handles"),
        )
    };
    let names: Vec<&str> = match arguments.get(key) {
        Some(Value::String(one)) => vec![one.as_str()],
        Some(Value::Array(list)) if !list.is_empty() => list
            .iter()
            .map(|one| one.as_str().ok_or_else(bad))
            .collect::<Result<_, _>>()?,
        _ => return Err(bad()),
    };
    for name in &names {
        item_glob(name, "name declarations in them", "f*")?;
    }
    Ok(names)
}

/// `name` as a glob over declarations, when it is one. One that takes
/// modules whole is refused, saying `instead`, as in `module::example`.
pub(super) fn item_glob(
    name: &str,
    instead: &str,
    example: &str,
) -> Result<Option<SiteSelector>, Refusal> {
    if !name.contains(['*', '?']) {
        return Ok(None);
    }
    let selector = SiteSelector::parse(name)?;
    if selector.whole_module() {
        return Err(Refusal::new(
            "bad-arguments",
            format!("`{name}` names modules; {instead}, as in `{name}::{example}`"),
        ));
    }
    Ok(Some(selector))
}

/// The module-level declarations that `name`, a handle, a glob over handles
/// or a list of either, selects, in the order of their files and text. A
/// glob leaves out `main` and module bindings, which are selected by name.
pub(super) fn selected<'a>(
    items: &Items<'a>,
    arguments: &Map<String, Value>,
    key: &str,
) -> Result<Vec<&'a ResolvedDeclaration>, Refusal> {
    let analysis = items.analysis;
    let mut found: Vec<&ResolvedDeclaration> = Vec::new();
    for name in names_given(arguments, key)? {
        if let Some(selector) = item_glob(name, "name declarations in them", "f*")? {
            found.extend(matching(items, name, &selector)?);
            continue;
        }
        let target = select_by_name(name, analysis)
            .map_err(|refusal| interface(analysis, name).unwrap_or(refusal))?;
        refuse_foreign_target(&target, analysis)?;
        let declaration = match &target {
            ResolvedUseTarget::Definition(id) => items
                .get(&id.module, &id.name)
                .filter(|_| id.owner.is_none()),
            _ => None,
        };
        found.push(declaration.ok_or_else(|| {
            let what = match &target {
                ResolvedUseTarget::Definition(id) => kind_name(id),
                ResolvedUseTarget::Field { .. } => "field",
                _ => "variant",
            };
            let article = if what.starts_with('a') { "an" } else { "a" };
            Refusal::new(
                "not-a-module-item",
                format!("`{name}` is {article} {what}, which has no visibility or module of its own in Rue: it goes with its type; name the type"),
            )
        })?);
    }
    found.sort_by_key(|declaration| declaration.location);
    found.dedup_by(|a, b| a.id == b.id);
    Ok(found)
}

/// What a glob over handles selects.
fn matching<'a>(
    items: &Items<'a>,
    name: &str,
    selector: &SiteSelector,
) -> Result<Vec<&'a ResolvedDeclaration>, Refusal> {
    let analysis = items.analysis;
    let found = analysis
        .resolved
        .declarations
        .iter()
        .filter(|declaration| {
            let id = &declaration.id;
            id.owner.is_none()
                && matches!(id.kind, "function" | "struct" | "enum" | "const")
                && &*id.name != "main"
                && declaration
                    .location
                    .and_then(|(file, ..)| analysis.file(file))
                    .is_some_and(|info| {
                        info.editable && selector.selects(info, &[id.name.to_string()])
                    })
        })
        .collect::<Vec<_>>();
    if found.is_empty() {
        return Err(Refusal::new(
            "not-found",
            format!("no function, type or constant of the program matches `{name}`"),
        ));
    }
    Ok(found)
}

/// The refusal for the name of an interface, which the compiler does not
/// list as a declaration.
fn interface(analysis: &Analysis, name: &str) -> Option<Refusal> {
    let last = name.rsplit("::").next()?;
    analysis
        .files
        .iter()
        .filter(|info| info.editable)
        .filter_map(|info| info.tree())
        .flat_map(|tree| child_nodes(tree.root()))
        .any(|item| {
            item.kind() == SyntaxKind::Interface
                && direct_tokens(item)
                    .find(is_ident)
                    .is_some_and(|token| token.text() == last)
        })
        .then(|| {
            Refusal::new(
                "not-supported",
                format!("`{name}` is an interface, which this tool does not change; use edit"),
            )
        })
}
