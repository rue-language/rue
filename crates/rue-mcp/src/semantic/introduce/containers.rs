//! The elements of lists.
//!
//! A list of names, `fn_names: ArrayBuf(u64)`, holds values as a field does,
//! so its elements are a slot too, [`Slot::Elem`]. Which arguments of a method
//! are elements and which results are is read off the type function that
//! declares the list: those written as its type parameter. A list is followed
//! while it is only called so, built, or handed to another list of the same
//! elements; what happens to it otherwise is not known.

use super::super::fields::{Items, code, path_of};
use super::spread::Edge;
use super::*;
use rue_compiler::unstable::ResolvedDeclaration;
use rue_lexer::TokenKind;

/// What a method of a list takes or gives at one place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part {
    Element,
    /// A list of the same elements.
    List,
    /// Nothing to do with the elements.
    Apart,
    /// Something made of elements, such as an `Option` of one.
    Other,
}

struct Method {
    /// Without `self`.
    parameters: Vec<Part>,
    result: Part,
}

type Methods = std::rc::Rc<HashMap<String, Method>>;

/// Where the type of a list is written.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Mention {
    pub(super) file: u32,
    /// The alias, as a declaration and the name's range, or the element type.
    pub(super) alias: Option<ResolvedDefinitionId>,
    pub(super) start: u32,
    pub(super) end: u32,
}

#[derive(Clone)]
pub(super) struct Container {
    methods: Methods,
    /// The element type as written.
    pub(super) element: String,
    /// The type where it is written, at the declaration or where the list
    /// that it starts as is built.
    written: Option<Mention>,
    is_declared: bool,
    /// Where the alias that names the type writes the element's.
    pub(super) within: Option<(u32, u32, u32)>,
}

/// The lists that the slots of a program hold, by the slot.
#[derive(Default)]
pub(super) struct Containers {
    lists: HashMap<Slot, Container>,
    /// What builds a list, by its range, with where it names the type.
    built: HashMap<(u32, u32, u32), Mention>,
}

/// How many names are followed to a list's type.
const STEPS: usize = 6;

/// Reads lists' types off the source.
struct Types<'a> {
    items: &'a Items<'a>,
    methods: std::cell::RefCell<HashMap<ResolvedDefinitionId, Option<Methods>>>,
}

impl<'a> Types<'a> {
    /// The methods of the lists that the type function `declaration` makes,
    /// if it makes them of one type.
    fn methods(&self, declaration: &ResolvedDeclaration) -> Option<Methods> {
        if let Some(known) = self.methods.borrow().get(&declaration.id) {
            return known.clone();
        }
        let found = self.read(declaration).map(std::rc::Rc::new);
        let mut methods = self.methods.borrow_mut();
        methods.insert(declaration.id.clone(), found.clone());
        found
    }

    fn read(&self, declaration: &ResolvedDeclaration) -> Option<HashMap<String, Method>> {
        if declaration.id.kind != "function" {
            return None;
        }
        let function = self.items.node(declaration)?;
        let mut parameters =
            child_nodes(function).filter(|child| child.kind() == SyntaxKind::Param);
        let parameter = parameters.next()?;
        if parameters.next().is_some()
            || !parameter
                .tokens()
                .any(|token| token.kind() == TokenKind::Comptime)
        {
            return None;
        }
        let element = parameter.tokens().find(is_ident)?.text();
        let part = |ty: Option<SyntaxNode<'_>>| {
            let Some(ty) = ty else { return Part::Apart };
            match code(ty) {
                text if text == element => Part::Element,
                "Self" => Part::List,
                _ if ty
                    .tokens()
                    .any(|token| matches!(token.text(), "Self") || token.text() == element) =>
                {
                    Part::Other
                }
                _ => Part::Apart,
            }
        };
        let type_of =
            |node: SyntaxNode<'a>| child_nodes(node).find(|child| child.kind() == SyntaxKind::Type);
        let methods = descendants(function)
            .into_iter()
            .filter(|node| node.kind() == SyntaxKind::Method)
            .filter_map(|node| {
                let name = direct_tokens(node).find(is_ident)?.text().to_owned();
                let parameters = child_nodes(node)
                    .filter(|child| child.kind() == SyntaxKind::Param)
                    .filter(|param| type_of(*param).is_some())
                    .map(|param| part(type_of(param)))
                    .collect();
                let result = part(type_of(node));
                Some((name, Method { parameters, result }))
            })
            .collect::<HashMap<_, _>>();
        (!methods.is_empty()).then_some(methods)
    }

    /// The names written before the argument list of a type or a call.
    fn callee<'t>(node: SyntaxNode<'t>, end: u32) -> Option<Vec<&'t str>> {
        node.tokens()
            .take_while(|token| token.text_range().start < end)
            .filter(|token| token.kind() != TokenKind::Dot)
            .map(|token| is_ident(&token).then(|| token.text()))
            .collect()
    }

    /// The list that `node`, a type or an expression that names one, is.
    fn named(&self, info: &FileInfo, node: SyntaxNode<'_>, steps: usize) -> Option<Container> {
        let steps = steps.checked_sub(1)?;
        let open = node
            .tokens()
            .find(|token| token.kind() == TokenKind::LParen)
            .map(|token| token.text_range().start);
        let Some(open) = open else {
            let path = path_of(node)?;
            if super::super::paths::local_at(node, path.first()?).is_some() {
                return None;
            }
            let (alias, rest) = self.items.path(&info.logical, &path)?;
            if alias.id.kind != "const" || !rest.is_empty() {
                return None;
            }
            let holder = self.items.analysis.file(alias.location?.0)?;
            let value = child_nodes(self.items.node(alias)?).last()?;
            let found = self.named(holder, value, steps)?;
            let (start, end) = last_ident(node)?;
            let within = found.written.as_ref();
            let within = within.filter(|mention| mention.alias.is_none());
            return Some(Container {
                within: within.map(|mention| (mention.file, mention.start, mention.end)),
                written: Some(Mention {
                    file: info.file,
                    alias: Some(alias.id.clone()),
                    start,
                    end,
                }),
                is_declared: true,
                ..found
            });
        };
        let path = Self::callee(node, open)?;
        if super::super::paths::local_at(node, path.first()?).is_some() {
            return None;
        }
        let declaration = self.function(&info.logical, &path, steps)?;
        let methods = self.methods(declaration)?;
        let list = child_nodes(node).find(|child| child.kind() == SyntaxKind::ArgList);
        let mut arguments = child_nodes(list.unwrap_or(node))
            .filter(|child| list.is_some() || child.kind() == SyntaxKind::Type);
        let element = arguments.next()?;
        if arguments.next().is_some() {
            return None;
        }
        let range = element.text_range();
        Some(Container {
            methods,
            element: code(element).to_owned(),
            within: None,
            written: Some(Mention {
                file: info.file,
                alias: None,
                start: range.start,
                end: range.end,
            }),
            is_declared: true,
        })
    }

    /// The type function that `path` names in `module`, past other names for
    /// it: `const ArrayBuf = std.arraybuf.ArrayBuf;`.
    fn function(
        &self,
        module: &str,
        path: &[&str],
        steps: usize,
    ) -> Option<&'a ResolvedDeclaration> {
        let (declaration, rest) = self.items.path(module, path)?;
        if !rest.is_empty() {
            return None;
        }
        if declaration.id.kind != "const" {
            return Some(declaration);
        }
        let value = child_nodes(self.items.node(declaration)?).last()?;
        self.function(
            &declaration.id.module,
            &path_of(value)?,
            steps.checked_sub(1)?,
        )
    }

    /// The list that `node`, `Names.new()` say, makes without any element.
    fn built(&self, info: &FileInfo, node: SyntaxNode<'_>) -> Option<Container> {
        if !matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall) {
            return None;
        }
        let name = name_before(node, is_arg_list)?;
        let name = &info.text()[name.0 as usize..name.1 as usize];
        let ty = child_nodes(node).next()?;
        // `Names.new()` is a call of the path `Names.new`.
        let ty = match ty.kind() {
            SyntaxKind::FieldAccess if node.kind() == SyntaxKind::Call => child_nodes(ty).next()?,
            _ => ty,
        };
        let list = self.named(info, ty, STEPS)?;
        let method = list.methods.get(name)?;
        let empty = method.result == Part::List
            && method.parameters.iter().all(|part| *part == Part::Apart);
        empty.then_some(list)
    }
}

/// Whether the element type of `list` is written where it can be changed, or
/// beside an alias that a new one can be declared after.
fn is_writable(analysis: &Analysis, list: &Container) -> bool {
    let Some(Mention { alias: Some(_), .. }) = list.written else {
        return true;
    };
    let holder = list.within.and_then(|(file, ..)| analysis.file(file));
    holder.is_some_and(|info| info.editable)
}

impl Containers {
    /// The lists of `files`: fields, parameters and variables whose type is
    /// written as one, or that start as one.
    pub(super) fn find(items: &Items<'_>, files: &[&FileInfo]) -> Self {
        let types = Types {
            items,
            methods: std::cell::RefCell::default(),
        };
        let mut found = Self::default();
        for info in files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                if let Some(list) = types.built(info, node)
                    && is_writable(items.analysis, &list)
                    && let Some(mention) = list.written.clone()
                {
                    let range = node.text_range();
                    found
                        .built
                        .insert((info.file, range.start, range.end), mention);
                }
                let name = match node.kind() {
                    SyntaxKind::Field | SyntaxKind::Param => first_ident(node),
                    SyntaxKind::Let => child_nodes(node)
                        .find(|child| child.kind() == SyntaxKind::LetPattern)
                        .and_then(first_ident),
                    _ => continue,
                };
                let Some((start, _)) = name else { continue };
                let written = child_nodes(node).find(|child| child.kind() == SyntaxKind::Type);
                let list = match written {
                    Some(ty) => types.named(info, ty, STEPS),
                    None if node.kind() == SyntaxKind::Let => child_nodes(node)
                        .last()
                        .and_then(|value| types.built(info, value))
                        .map(|list| Container {
                            is_declared: false,
                            ..list
                        }),
                    None => None,
                };
                if let Some(list) = list {
                    found.lists.insert(Slot::Decl(info.file, start), list);
                }
            }
        }
        found
    }

    pub(super) fn get(&self, slot: Slot) -> Option<&Container> {
        match slot {
            Slot::Elem(file, start) => self.lists.get(&Slot::Decl(file, start)),
            _ => self.lists.get(&slot),
        }
    }

    /// The slot of the elements of the list in `slot`.
    pub(super) fn elements(&self, slot: Slot) -> Option<Slot> {
        match slot {
            Slot::Decl(file, start) if self.lists.contains_key(&slot) => {
                Some(Slot::Elem(file, start))
            }
            _ => None,
        }
    }

    /// The list a method call is on, and the method.
    fn called<'s>(
        &'s self,
        walker: &Walker<'_>,
        file: u32,
        node: SyntaxNode<'_>,
    ) -> Option<(Slot, &'s Method)> {
        if node.kind() != SyntaxKind::MethodCall || self.lists.is_empty() {
            return None;
        }
        let slot = walker.written_slot(file, child_nodes(node).next()?)?;
        let list = self.lists.get(&slot)?;
        let (start, end) = name_before(node, is_arg_list)?;
        let name = &walker.analysis.file(file)?.text()[start as usize..end as usize];
        Some((self.elements(slot)?, list.methods.get(name)?))
    }

    /// The elements' slot, when a call of a list's method gives one of them.
    pub(super) fn read(
        &self,
        walker: &Walker<'_>,
        file: u32,
        node: SyntaxNode<'_>,
    ) -> Option<Slot> {
        let (slot, method) = self.called(walker, file, node)?;
        (method.result == Part::Element).then_some(slot)
    }

    /// The slot that each argument of a call of a list's method goes into.
    pub(super) fn parameters(
        &self,
        walker: &Walker<'_>,
        file: u32,
        node: SyntaxNode<'_>,
    ) -> Option<Vec<Option<Slot>>> {
        let (slot, method) = self.called(walker, file, node)?;
        let into = |part: &Part| (*part == Part::Element).then_some(slot);
        Some(method.parameters.iter().map(into).collect())
    }

    /// Whether `argument` only says which element a list's method is for, as
    /// an index does: it is not put in the list.
    pub(super) fn is_index(
        &self,
        walker: &Walker<'_>,
        file: u32,
        call: SyntaxNode<'_>,
        argument: SyntaxNode<'_>,
    ) -> bool {
        let list = child_nodes(call).find(|child| child.kind() == SyntaxKind::ArgList);
        let at = list.and_then(|list| child_nodes(list).position(|one| one == argument));
        let method = self.called(walker, file, call);
        let part = at
            .zip(method)
            .and_then(|(at, (_, method))| method.parameters.get(at));
        part == Some(&Part::Apart)
    }

    /// Two edges between the elements of each two lists of which one is put
    /// into the other, since they are the same elements.
    pub(super) fn shared(
        &self,
        walker: &Walker<'_>,
        files: &[&FileInfo],
        flow: &Flow,
    ) -> Vec<Edge> {
        let mut edges = Vec::new();
        let mut both = |file: u32, value: SyntaxNode<'_>, into: Slot| {
            let from = walker.written_slot(file, value);
            let from = from.and_then(|slot| self.elements(slot));
            if let (Some(from), Some(to)) = (from, self.elements(into))
                && walker.joins(from)
                && walker.joins(to)
            {
                let range = value.text_range();
                for (from, to) in [(from, to), (to, from)] {
                    edges.push(Edge {
                        from,
                        to,
                        file,
                        start: range.start,
                        end: range.end,
                        compared: false,
                    });
                }
            }
        };
        for (file, range, target) in &flow.flows {
            let tree = walker.analysis.file(*file).and_then(FileInfo::tree);
            let node = tree.and_then(|tree| node_at(tree, range.start, range.end));
            for value in node.into_iter().flat_map(spread::values) {
                both(*file, value, *target);
            }
        }
        for info in files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                let Some((Slot::Elem(file, start), method)) = self.called(walker, info.file, node)
                else {
                    continue;
                };
                let arguments = child_nodes(node)
                    .find(|child| child.kind() == SyntaxKind::ArgList)
                    .into_iter()
                    .flat_map(child_nodes);
                for (argument, part) in arguments.zip(&method.parameters) {
                    if *part == Part::List {
                        both(info.file, argument, Slot::Decl(file, start));
                    }
                }
            }
        }
        edges
    }

    /// Whether two slots hold lists whose elements are written as one type. A
    /// generic function's `ArrayBuf(T)` is not one with an `ArrayBuf(u64)`.
    fn is_alike(&self, one: Slot, other: Slot) -> bool {
        match (self.get(one), self.get(other)) {
            (Some(one), Some(other)) => one.element == other.element,
            _ => false,
        }
    }

    /// The lists something is done with that this does not follow, with the
    /// place; `shared` are the edges between lists.
    pub(super) fn unknown(
        &self,
        walker: &Walker<'_>,
        files: &[&FileInfo],
        flow: &Flow,
        shared: &[Edge],
    ) -> BTreeMap<Slot, (u32, u32)> {
        let mut unknown: BTreeMap<Slot, (u32, u32)> = BTreeMap::new();
        let mut followed: HashMap<(u32, u32, u32), Vec<Slot>> = HashMap::new();
        for (file, range, target) in &flow.flows {
            let tree = walker.analysis.file(*file).and_then(FileInfo::tree);
            let node = tree.and_then(|tree| node_at(tree, range.start, range.end));
            for value in node.into_iter().flat_map(spread::values) {
                let range = value.text_range();
                let at = (*file, range.start, range.end);
                followed.entry(at).or_default().push(*target);
                let Some(elements) = self.elements(*target) else {
                    continue;
                };
                let from = walker.written_slot(*file, value);
                let known = self.built.contains_key(&at)
                    || from.is_some_and(|slot| self.is_alike(slot, *target));
                if !known {
                    unknown.entry(elements).or_insert((at.0, at.1));
                }
            }
        }
        for info in files {
            let nodes = info.tree().map(|tree| descendants(tree.root()));
            for node in nodes.into_iter().flatten() {
                // A pattern that takes the list out, a shorthand initializer.
                if matches!(
                    node.kind(),
                    SyntaxKind::FieldInit | SyntaxKind::StructPatternField
                ) && let Some((start, _)) = first_ident(node)
                    && (node.kind() == SyntaxKind::StructPatternField || node.tokens().count() == 1)
                {
                    for site in walker.sites.get(&(info.file, start)).into_iter().flatten() {
                        let slot = walker.slot_of_target(&site.target);
                        if let Some(elements) = slot.and_then(|slot| self.elements(slot)) {
                            unknown.entry(elements).or_insert((info.file, start));
                        }
                    }
                }
                if !matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess) {
                    continue;
                }
                let Some(elements) = walker
                    .written_slot(info.file, node)
                    .and_then(|slot| self.elements(slot))
                else {
                    continue;
                };
                let Some((parent, child)) = consumer(node) else {
                    continue;
                };
                let range = node.text_range();
                let at = (info.file, range.start, range.end);
                let into_lists = || {
                    followed
                        .get(&at)
                        .is_some_and(|into| into.iter().all(|slot| self.is_alike(*slot, elements)))
                };
                let fine = match parent.kind() {
                    SyntaxKind::MethodCall if child_nodes(parent).next() == Some(child) => {
                        let method = self.called(walker, info.file, parent);
                        // `let _ = names.pop();`
                        let dropped = consumer(parent).is_some_and(|(parent, _)| {
                            parent.kind() == SyntaxKind::ExprStatement
                                || parent.kind() == SyntaxKind::Let
                                    && child_nodes(parent)
                                        .next()
                                        .is_some_and(|pattern| code(pattern) == "_")
                        });
                        method.is_some_and(|(_, method)| {
                            (dropped || !matches!(method.result, Part::Other | Part::List))
                                && !method.parameters.contains(&Part::Other)
                        })
                    }
                    // One that takes another list of the same elements.
                    SyntaxKind::ArgList
                        if parent
                            .parent()
                            .and_then(|call| self.called(walker, info.file, call))
                            .is_some_and(|(_, method)| {
                                let at = child_nodes(parent).position(|one| one == child);
                                at.and_then(|at| method.parameters.get(at)) == Some(&Part::List)
                            }) =>
                    {
                        true
                    }
                    SyntaxKind::Assign if child_nodes(parent).next() == Some(child) => true,
                    _ => into_lists(),
                };
                if !fine {
                    unknown.entry(elements).or_insert((at.0, at.1));
                }
            }
        }
        // What is not known of one is not of those it shares elements with.
        loop {
            let found = shared
                .iter()
                .filter(|edge| !unknown.contains_key(&edge.to))
                .find_map(|edge| Some((edge.to, *unknown.get(&edge.from)?)));
            let Some((slot, place)) = found else {
                return unknown;
            };
            unknown.insert(slot, place);
        }
    }

    /// Whether the tools can write the element type of the list in `slot`
    /// anew: in place, or by an alias of its own beside the one it has.
    pub(super) fn retypable(&self, analysis: &Analysis, slot: Slot) -> bool {
        self.get(slot)
            .is_some_and(|list| is_writable(analysis, list))
    }

    /// Where `alias` writes the element type.
    pub(super) fn element_of(&self, alias: &ResolvedDefinitionId) -> Option<(u32, u32, u32)> {
        self.lists.values().find_map(|list| {
            let named = list.written.as_ref()?.alias.as_ref()? == alias;
            list.within.filter(|_| named)
        })
    }

    /// Where the type of the list in `slot` is written: at its declaration and
    /// wherever one is built for it.
    pub(super) fn mentions(&self, analysis: &Analysis, flow: &Flow, slot: Slot) -> Vec<Mention> {
        let Slot::Elem(file, start) = slot else {
            return Vec::new();
        };
        let list = Slot::Decl(file, start);
        let mut mentions = self
            .lists
            .get(&list)
            .filter(|list| list.is_declared)
            .and_then(|list| list.written.clone())
            .into_iter()
            .collect::<Vec<_>>();
        for (file, range, _) in flow.flows.iter().filter(|(.., target)| *target == list) {
            let tree = analysis.file(*file).and_then(FileInfo::tree);
            let node = tree.and_then(|tree| node_at(tree, range.start, range.end));
            for value in node.into_iter().flat_map(spread::values) {
                let range = value.text_range();
                mentions.extend(self.built.get(&(*file, range.start, range.end)).cloned());
            }
        }
        mentions
    }
}
