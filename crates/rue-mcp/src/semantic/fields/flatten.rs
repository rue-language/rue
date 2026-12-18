//! `inline-struct`: put the fields of a struct in the place of the one field
//! that holds it, which is what `extract-struct` does the other way round.
//!
//! The same data stays in the same values under a shorter path, in the same
//! order: fields are dropped in the order of their declaration, and those of
//! the inner struct where that was. So a use `t.at.x` is `t.x`, and what is
//! left to decide is where the inner value is used whole, since there is no
//! such value any more. One that can be copied is built there; anything else
//! is the caller's to change first.

use super::super::bodies::is_place;
use super::super::introduce::first_on_line;
use super::super::list_text::{comma_after, line_end};
use super::super::paths::is_use;
use super::super::rewrite::{Decided, Rewrite};
use super::group::{comments_around, offsets};
use super::*;
use crate::edits::Introduced;

struct Flattening<'a, 's> {
    structure: &'s Structure<'a>,
    inner: &'s Structure<'a>,
    /// The position of the field in the outer struct, and its name.
    index: usize,
    field: &'a str,
    /// Whether the inner struct is `@copy`.
    copied: bool,
    /// Whether it is `pub`.
    public: bool,
    out: Rewrite,
    /// Uses `u.at` that are the field's value in another literal.
    copies: BTreeSet<(u32, u32)>,
    decisions: Vec<Value>,
}

impl<'a> Flattening<'a, '_> {
    fn decide(&mut self, info: &FileInfo, node: SyntaxNode<'_>, reason: String) {
        let (line, column) = info.line_col(node.text_range().start);
        self.decisions.push(
            json!({"site": label(info, node), "line": line, "column": column, "reason": reason}),
        );
    }

    fn replace(&mut self, info: &FileInfo, (start, end): (u32, u32), text: String) {
        self.out.gone(info, start);
        self.out.push(info.file, TextEdit { start, end, text });
    }

    /// `x: v.x, y: v.y` for the value `v`, by name.
    fn each(&self, value: &str) -> String {
        let fields = self.inner.fields.iter();
        fields
            .map(|name| format!("{name}: {value}.{name}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Change the use of the field whose name is at `start`. False where that
    /// is no field access.
    fn used(&mut self, info: &'a FileInfo, start: u32) -> bool {
        let Some(tree) = info.tree() else {
            return false;
        };
        let found = tree.token_at_offset(start).and_then(|name| {
            let dot = previous_token(tree, name).filter(|dot| dot.kind() == TokenKind::Dot)?;
            let access = name.parent();
            (access.kind() == SyntaxKind::FieldAccess).then_some((dot, access))
        });
        let Some((dot, access)) = found else {
            return false;
        };
        let outer = access.parent();
        // `t.at.x` is `t.x`.
        if let Some(outer) = outer.filter(|outer| {
            outer.kind() == SyntaxKind::FieldAccess && child_nodes(*outer).next() == Some(access)
        }) && let Some(name) = direct_tokens(outer).filter(is_ident).last()
        {
            // The name goes too: it named a field of the inner struct.
            let range = (dot.text_range().start, name.text_range().end);
            self.replace(info, range, format!(".{}", name.text()));
            return true;
        }
        // The value of the field in a literal of the same struct is changed
        // with that.
        let into = outer.filter(|outer| outer.kind() == SyntaxKind::FieldInit);
        if into.is_some_and(|init| self.is_own(info, init)) {
            self.copies.insert((info.file, start));
            return true;
        }
        let base = child_nodes(access).next();
        let taken = outer.is_some_and(|outer| match outer.kind() {
            SyntaxKind::Let
            | SyntaxKind::FieldInit
            | SyntaxKind::Block
            | SyntaxKind::ArrayLit
            | SyntaxKind::Jump
            | SyntaxKind::MatchArm
            | SyntaxKind::Binary => true,
            SyntaxKind::Assign => child_nodes(outer).next() != Some(access),
            // `b.at.len()`, a method that does not change its value.
            SyntaxKind::MethodCall => {
                child_nodes(outer).next() == Some(access) && self.reads_only(outer)
            }
            SyntaxKind::Intrinsic | SyntaxKind::ArgList => {
                previous_token(tree, access.first_token()).is_none_or(|before| {
                    !matches!(before.kind(), TokenKind::Borrow | TokenKind::Inout)
                })
            }
            _ => false,
        });
        let whole = format!("`{}`", first_line(code(access)));
        let repeats = base.is_none_or(can_repeat);
        let Some(base) = base.filter(|base| taken && self.copied && can_repeat(*base)) else {
            let reason = if self.copied && taken && !repeats {
                format!(
                    "{whole} would be evaluated once for each field here; give what it is read from a name first, with extract-variable"
                )
            } else if self.copied {
                format!(
                    "{whole} is used here as one `{}` that stays where it is, and there is none any more; use its fields",
                    self.inner.name()
                )
            } else {
                format!(
                    "{whole} is used whole here, and a `{}` cannot be copied, so there is none to build; use its fields",
                    self.inner.name()
                )
            };
            self.decide(info, access, reason);
            return true;
        };
        match self.reach(info, access) {
            Ok(path) => {
                let range = access.text_range();
                let mut text = format!("{path} {{ {} }}", self.each(code(base)));
                // In a condition its brace would start the block, and a
                // method is called on the whole.
                if outer.is_some_and(|outer| {
                    matches!(outer.kind(), SyntaxKind::Binary | SyntaxKind::MethodCall)
                }) {
                    text = format!("({text})");
                }
                self.replace(info, (range.start, range.end), text);
            }
            Err(reason) => self.decide(info, access, reason),
        }
        true
    }

    /// Whether the method that `call` calls on the inner struct takes `self`
    /// by value, so a value built for it changes nothing.
    fn reads_only(&self, call: SyntaxNode<'_>) -> bool {
        let Some((start, end)) = name_before(call, is_arg_list) else {
            return false;
        };
        let Some(text) = call.text_range().contains(&start).then(|| {
            let range = call.text_range();
            let at = (start - range.start) as usize..(end - range.start) as usize;
            code(call)[at].to_owned()
        }) else {
            return false;
        };
        let methods = descendants(self.inner.node).into_iter();
        let mut methods = methods.filter(|node| node.kind() == SyntaxKind::Method);
        let Some(method) = methods.find(|method| {
            direct_tokens(*method)
                .find(is_ident)
                .is_some_and(|name| name.text() == text)
        }) else {
            return false;
        };
        // The first parameter's tokens.
        let mut tokens = method
            .tokens()
            .skip_while(|token| token.kind() != TokenKind::LParen);
        let receiver = tokens
            .by_ref()
            .skip(1)
            .take_while(|token| !matches!(token.kind(), TokenKind::Comma | TokenKind::RParen))
            .map(|token| token.kind())
            .collect::<Vec<_>>();
        // One that borrows it needs a place, not a value built for it.
        receiver == [TokenKind::SelfValue]
    }

    /// Whether `init` is the field in a literal of the outer struct.
    fn is_own(&self, info: &FileInfo, init: SyntaxNode<'_>) -> bool {
        let named = init.tokens().find(is_ident);
        named.is_some_and(|name| name.text() == self.field)
            && init.parent().is_some_and(|literal| {
                let start = literal.text_range().start;
                let mut literals = self.structure.literals.iter();
                literals.any(|place| place.info.file == info.file && place.start() == start)
            })
    }

    fn reach(&mut self, info: &'a FileInfo, node: SyntaxNode<'a>) -> Decided<String> {
        let name = (self.inner.name(), self.public);
        self.out
            .reach(&self.structure.items, self.inner.info, name, info, node)
    }

    /// Put the fields in the place of the one in a literal.
    fn literal(&mut self, place: &Place<'a>) {
        let (info, text) = (place.info, place.info.text());
        let init = child_nodes(place.node)
            .filter(|child| child.kind() == SyntaxKind::FieldInit)
            .find(|child| {
                let name = child.tokens().find(is_ident);
                name.is_some_and(|name| name.text() == self.field)
            });
        let Some(init) = init else { return };
        let range = init.text_range();
        let value = child_nodes(init).last();
        let built = value.filter(|value| {
            let start = value.text_range().start;
            let mut literals = self.inner.literals.iter();
            literals.any(|place| place.info.file == info.file && place.start() == start)
        });
        if let Some(list) = built.and_then(|built| list_of(text, built, SyntaxKind::FieldInit)) {
            // That of the field's line, or where it shares a line with what
            // is before it, that of the next line one starts.
            let own_line = list.elements.iter().map(|element| element.start);
            let own_line = own_line
                .into_iter()
                .find(|start| first_on_line(text, *start));
            let indent = match own_line {
                Some(start) if !first_on_line(text, range.start) => line_indent(text, start),
                _ => line_indent(text, range.start),
            };
            let next = format!("{}{indent}", line_ending(text, range.start));
            let around = list
                .elements
                .iter()
                .map(|element| comments_around(text, element));
            let mut around = around.collect::<Vec<_>>();
            let lines = list
                .elements
                .iter()
                .any(|element| first_on_line(text, element.start))
                || around
                    .iter()
                    .any(|(above, behind)| !above.is_empty() || behind.is_some());
            let end = behind_list(text, range.end, &mut around);
            let mut new = String::new();
            let mut pieces = Vec::new();
            let mut before = None;
            for (index, element) in list.elements.iter().enumerate() {
                if index > 0 {
                    new.push(',');
                    if let Some(comment) = before.take() {
                        new.push(' ');
                        new.push_str(comment);
                    }
                    new.push_str(if lines { &next } else { " " });
                }
                for comment in &around[index].0 {
                    new.push_str(comment);
                    new.push_str(&next);
                }
                before = around[index].1.as_deref();
                let mut moved = self.out.take(info, (element.start, element.end), &indent);
                // The label names another field now.
                let label = info
                    .tree()
                    .and_then(|tree| tree.token_at_offset(element.start));
                if let Some(label) = label.map(|label| label.text_range()) {
                    moved.without(&[(label.start, label.end)]);
                }
                pieces.push((new.len(), moved.pieces));
                new.push_str(&moved.text);
            }
            if let Some(comment) = before {
                new.push_str(", ");
                new.push_str(comment);
            }
            for (offset, pieces) in pieces {
                self.out.moved(info, range.start, offset, &pieces);
            }
            self.replace(info, (range.start, end), new);
            return;
        }
        // `at: p` is `x: p.x, y: p.y`, if `p` is only named and can be copied.
        let simple = value.is_none_or(|value| {
            descendants(value)
                .iter()
                .all(|node| matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess))
        });
        if !self.copied || !simple {
            let fields = self.inner.fields.join(", ");
            let reason = format!(
                "its `{}` is not written here as a literal of `{name}`; take it apart first, as in `let {name} {{ {fields} }} = ..;`, and write `{}: {name} {{ {fields} }}`",
                self.field,
                self.field,
                name = self.inner.name(),
            );
            self.decide(info, init, reason);
            return;
        }
        let base = match value {
            None => self.field.to_owned(),
            Some(value) => {
                // That of another value of the outer struct: `at: u.at`.
                let own = direct_tokens(value).filter(is_ident).last();
                let own = own.is_some_and(|name| {
                    let start = name.text_range().start;
                    self.copies.contains(&(info.file, start))
                });
                let of = child_nodes(value).next().filter(|_| own);
                code(of.unwrap_or(value)).to_owned()
            }
        };
        let new = self.each(&base);
        self.replace(info, (range.start, range.end), new);
    }

    /// `at: _` is `x: _, y: _`.
    fn pattern(&mut self, place: &Place<'a>) {
        let element = child_nodes(place.node)
            .filter(|child| child.kind() == SyntaxKind::StructPatternField)
            .find(|child| {
                let name = child.tokens().find(is_ident);
                name.is_some_and(|name| name.text() == self.field)
            });
        let Some(element) = element else { return };
        let discards = element
            .tokens()
            .any(|token| token.kind() == TokenKind::Underscore);
        if !discards {
            let reason = format!(
                "this pattern takes `{}` out whole, and there is no such value any more; use the fields of a variable in its place",
                self.field
            );
            self.decide(place.info, element, reason);
            return;
        }
        let range = element.text_range();
        let fields = self.inner.fields.iter().map(|name| format!("{name}: _"));
        let new = fields.collect::<Vec<_>>().join(", ");
        self.replace(place.info, (range.start, range.end), new);
    }

    /// Declare the inner struct's fields in the place of the field.
    fn declare(&mut self) -> Result<String, Refusal> {
        let (info, inner) = (self.structure.info, self.inner);
        let braces = || Refusal::new("no-tree", "a struct's fields have no braces");
        let text = info.text();
        let list = list_of(text, self.structure.node, SyntaxKind::Field).ok_or_else(braces)?;
        let own = list.elements[self.index];
        let source = inner.info.text();
        let fields = list_of(source, inner.node, SyntaxKind::Field).ok_or_else(braces)?;
        let mut changes = super::super::bodies::Changes::new();
        for token in inner.node.tokens() {
            if token.kind() == TokenKind::SelfType {
                let range = token.text_range();
                changes.insert(range.start, (range.end, inner.name().to_owned()));
            }
        }
        let indent = line_indent(text, own.start);
        let next = format!("{}{indent}", line_ending(text, own.start));
        let around = fields
            .elements
            .iter()
            .map(|element| comments_around(source, element));
        let mut around = around.collect::<Vec<_>>();
        let lines = first_on_line(text, own.start)
            || around
                .iter()
                .any(|(above, behind)| !above.is_empty() || behind.is_some());
        let end = behind_list(text, own.end, &mut around);
        let mut new = super::super::bodies::Moved::default();
        let mut shown = Vec::new();
        let mut before = None;
        for (index, element) in fields.elements.iter().enumerate() {
            if index > 0 {
                new.text.push(',');
                if let Some(comment) = before.take() {
                    new.text.push(' ');
                    new.text.push_str(comment);
                }
                new.text.push_str(if lines { &next } else { " " });
            }
            for comment in &around[index].0 {
                new.text.push_str(comment);
                new.text.push_str(&next);
            }
            before = around[index].1.as_deref();
            let from = new.text.len();
            new.add(source, (element.start, element.end), &indent, &changes);
            shown.push(
                new.text[from..]
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" "),
            );
        }
        if let Some(comment) = before {
            new.text.push_str(", ");
            new.text.push_str(comment);
        }
        self.replace(info, (own.start, end), new.text);
        Ok(shown.join(", "))
    }
}

/// Where the text that takes the place of the element ending at `end` ends.
/// The comment behind the last element that goes there stays behind it, after
/// the comma of the list it goes into, when nothing else is behind that; or
/// else it goes above it.
fn behind_list(text: &str, end: u32, around: &mut [(Vec<String>, Option<String>)]) -> u32 {
    let Some((above, behind)) = around.last_mut() else {
        return end;
    };
    if behind.is_none() {
        return end;
    }
    if let Some(comma) = comma_after(text, end)
        && text[comma as usize..line_end(text, comma) as usize]
            .trim()
            .is_empty()
        && !text[end as usize..comma as usize].contains('\n')
    {
        return comma;
    }
    above.extend(behind.take());
    end
}

/// Whether the place `node` may be named more than once: nothing in it does
/// more than read.
fn can_repeat(node: SyntaxNode<'_>) -> bool {
    let reads = |node: &SyntaxNode<'_>| {
        matches!(
            node.kind(),
            SyntaxKind::Path
                | SyntaxKind::FieldAccess
                | SyntaxKind::Index
                | SyntaxKind::Paren
                | SyntaxKind::Literal
        )
    };
    is_place(node) && descendants(node).iter().all(reads)
}

/// Whether the program declares a destructor of the struct itself.
fn has_destructor(structure: &Structure<'_>) -> bool {
    let files = structure.analysis.files.iter();
    files.filter(|info| !info.is_std).any(|info| {
        let items = info
            .tree()
            .into_iter()
            .flat_map(|tree| child_nodes(tree.root()));
        items
            .filter(|item| item.kind() == SyntaxKind::DropFn)
            .filter_map(|item| item.tokens().find(is_ident))
            .filter_map(|name| structure.items.get(&info.logical, name.text()))
            .any(|declared| structure.items.structure(declared) == Some(&structure.id))
    })
}

/// A name in a field's type that means something else, or nothing, in the
/// module of `outer`.
fn unreachable_name<'a>(outer: &Structure<'a>, inner: &Structure<'a>) -> Option<&'a str> {
    if outer.info.file == inner.info.file {
        return None;
    }
    let tree = inner.info.tree()?;
    let items = &outer.items;
    child_nodes(inner.node)
        .filter(|child| child.kind() == SyntaxKind::Field)
        .filter_map(|field| child_nodes(field).find(|child| child.kind() == SyntaxKind::Type))
        .flat_map(|written| written.tokens())
        .filter(|token| is_use(tree, *token))
        .find(|token| {
            let there = items.get(&inner.info.logical, token.text());
            let here = items.get(&outer.info.logical, token.text());
            match (there, here) {
                (None, None) => false,
                (Some(there), Some(here)) => !items.same_meaning(there, here),
                _ => true,
            }
        })
        .map(|token| token.text())
}

pub(crate) fn inline_struct_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let written = string_arg(arguments, "field")?;
    let policy = policy_argument(arguments)?;
    with_program(root, |program, analysis, timing| {
        let target = select_by_name(written, analysis)?;
        let ResolvedUseTarget::Field { owner, index } = &target else {
            return Err(Refusal::new(
                "not-a-field",
                format!("`{written}` is not a field; write T.field"),
            ));
        };
        let structure = Structure::of(analysis, owner.clone())?;
        let name = structure.name().to_owned();
        let index = *index as usize;
        let gone = || Refusal::new("no-declaration-site", "the field has no text");
        let field = *structure.fields.get(index).ok_or_else(gone)?;
        let ty = child_nodes(structure.node)
            .filter(|child| child.kind() == SyntaxKind::Field)
            .nth(index)
            .and_then(|field| child_nodes(field).find(|child| child.kind() == SyntaxKind::Type))
            .ok_or_else(gone)?;
        let home = structure.info;
        let held = path_of(ty)
            .and_then(|path| match structure.items.path(&home.logical, &path)? {
                (found, []) => structure.items.structure(found),
                _ => None,
            })
            .ok_or_else(|| {
                Refusal::new(
                    "not-a-struct",
                    format!(
                        "`{name}.{field}` is of the type `{}`, which is not a struct that the program declares",
                        code(ty)
                    ),
                )
            })?;
        let inner = Structure::of(analysis, held.clone())?;
        let held = inner.name().to_owned();
        let unsupported = |why: String| Err(Refusal::new("not-supported", why));
        if inner.fields.is_empty() {
            return unsupported(format!(
                "`{held}` has no fields; remove-field takes `{field}` out"
            ));
        }
        for one in [&structure, &inner] {
            let laid_out = child_nodes(one.node)
                .filter(|child| child.kind() == SyntaxKind::Directive)
                .any(|directive| code(directive).trim_start_matches('@').starts_with("repr"));
            if laid_out {
                return unsupported(format!(
                    "`{}` has a layout of its own (@repr), which this can change",
                    one.name()
                ));
            }
        }
        if has_destructor(&inner) {
            return unsupported(format!(
                "`{held}` has a destructor, which would not run any more"
            ));
        }
        if is_linear(inner.node) && !is_linear(structure.node) {
            return unsupported(format!(
                "`{held}` is linear and `{name}` is not declared so, and may then be dropped where it was not"
            ));
        }
        let clash = inner.fields.iter().find(|inner| {
            let mut own = structure.fields.iter();
            own.any(|own| own == *inner && *own != field)
        });
        if let Some(clash) = clash {
            return Err(Refusal::new(
                "name-taken",
                format!("both `{name}` and `{held}` have a field `{clash}`; rename one first"),
            ));
        }
        if let Some(unknown) = unreachable_name(&structure, &inner) {
            return Err(Refusal::new(
                "other-module",
                format!(
                    "a field of `{held}` is of a type that names `{unknown}`, which {} does not declare or means something else by; import it there under that name first",
                    home.path
                ),
            ));
        }
        let (places, left) = structure.choose(policy)?;
        let sites = exact_sites(analysis);
        let public = inner
            .items
            .declaration(&inner.id)
            .is_some_and(|declaration| declaration.is_public);
        let mut plan = Flattening {
            structure: &structure,
            inner: &inner,
            index,
            field,
            copied: is_copy(inner.node),
            public,
            out: Rewrite::default(),
            copies: BTreeSet::new(),
            decisions: Vec::new(),
        };

        // The uses, the literals' and patterns' own names aside.
        let own = |info: &FileInfo, start: u32| {
            let token = info.tree().and_then(|tree| tree.token_at_offset(start));
            token.is_some_and(|token| {
                matches!(
                    token.parent().kind(),
                    SyntaxKind::FieldInit | SyntaxKind::StructPatternField
                )
            })
        };
        let references = collect_references(analysis, target.clone());
        let mut uses = BTreeSet::new();
        for site in references.sites.iter().chain(&references.aliased) {
            let Some(info) = analysis.file(site.file) else {
                continue;
            };
            if !uses.insert((site.file, site.start)) {
                continue;
            }
            let node = info
                .tree()
                .and_then(|tree| tree.covering_node(site.start..site.end))
                .unwrap_or(structure.node);
            let others = sites.get(&(site.file, site.start));
            let shared = others.into_iter().flatten().any(|other| {
                matches!(&other.target, ResolvedUseTarget::Field { owner, .. } if *owner != structure.id)
            });
            if shared {
                let reason = "generic code reads a field of this name of other types too";
                plan.decide(info, node, reason.to_owned());
            } else if !own(info, site.start) && (!site.exact || !plan.used(info, site.start)) {
                return Err(Refusal::new(
                    "inexact-site",
                    "the compiler reports a use of the field whose name the tool cannot find",
                )
                .with(json!({"site": label(info, node)})));
            }
        }
        let mut unverified = Vec::new();
        for (file, start, _, _) in references.unverified {
            let info = analysis.file(file).filter(|info| !own(info, start));
            unverified.extend(info.map(|info| (info, start)));
        }
        unverified.sort_by_key(|(info, start)| (&info.path, *start));
        let rows = |sites: &[(&FileInfo, u32)]| {
            let labels = sites.iter().filter_map(|(info, start)| {
                let node = info.tree()?.token_at_offset(*start)?.parent();
                Some(label(info, node))
            });
            listed(labels.collect())
        };
        if !unverified.is_empty() && policy == "refuse" {
            return Err(Refusal::new(
                "unverified-sites",
                format!(
                    "the name `{field}` has {} in code the compiler does not check, which may read it; pass unverified: \"include\" to change them as if they did, or \"skip\" to leave them",
                    counted(unverified.len(), "other use")
                ),
            )
            .with(rows(&unverified)));
        }
        let mut count = uses.len();
        if policy == "include" {
            let before = unverified.len();
            unverified.retain(|(info, start)| !plan.used(info, *start));
            count += before - unverified.len();
        }
        for place in offsets(&structure, &[field]) {
            let reason = format!("there is no field `{field}` any more to take the offset of");
            plan.decide(place.info, place.node, reason);
        }
        // One inside another first, so that a value that moves has its edits.
        let mut places = places;
        places.sort_by_key(|place| std::cmp::Reverse(place.start()));
        for place in &places {
            if place.node.kind() == SyntaxKind::StructLit {
                plan.literal(place);
            } else {
                plan.pattern(place);
            }
        }
        if !plan.decisions.is_empty() {
            let count = plan.decisions.len();
            plan.decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "`{name}.{field}` cannot go at {}: {}; change that first; nothing was written",
                    counted(count, "site"),
                    first_reason(&plan.decisions)
                ),
            )
            .with(json!({"count": count, "sites": plan.decisions})));
        }
        let declared = plan.declare()?;
        plan.out.keeps_comments(analysis)?;
        let imported = plan.out.import(analysis);

        let mut behaviour = vec![format!(
            "`{name}` holds the fields of `{held}` itself, where `{field}` was, so the same data is read, written and dropped in the same order"
        )];
        let review = layout_uses(&structure.items, &structure.id);
        if !review.is_empty() {
            behaviour.push(format!("MAY CHANGE: {}", layout_note(review.len())));
        }
        let mut program_files = analysis.files.iter().filter(|info| !info.is_std);
        if program_files.any(|info| info.text().contains("@assert_")) {
            behaviour.push(format!(
                "a test that fails on an @assert_eq or @assert_ne of a `{name}` prints the fields without `{field}` around them"
            ));
        }
        behaviour.push(format!(
            "`{held}` is still declared; if nothing else uses it, edit can delete it"
        ));
        behaviour.extend(structure.beyond());

        let everywhere = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .map(|info| (info.file, 0, info.text().len() as u32))
            .collect::<Vec<_>>();
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.clean = true;
        let members = inner.fields.iter().map(|name| Introduced {
            name: (*name).to_owned(),
            scope: everywhere.clone(),
            member: true,
        });
        let names = imported.into_iter().map(|(file, name)| Introduced {
            name,
            scope: vec![(file, 0, u32::MAX)],
            member: false,
        });
        options.introduced = members.chain(names).collect();
        let changes = file_changes(analysis, plan.out.finish(&mut options));
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let patterns = places
            .iter()
            .filter(|place| place.node.kind() != SyntaxKind::StructLit)
            .count();
        let mut result = json!({
            "removed": format!("{name}.{field}"),
            "fields": declared,
            "behaviour": behaviour,
            "behaviourChanged": false,
            "behaviourMayChange": !review.is_empty(),
            "sites": {
                "uses": count,
                "literals": places.len() - patterns,
                "patterns": patterns,
            },
        });
        if !unverified.is_empty() {
            result["unverified"] = rows(&unverified);
        }
        finish(&mut result, review, &left, &structure, outcome);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
