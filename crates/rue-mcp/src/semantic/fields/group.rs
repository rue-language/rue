//! `extract-struct`: move some fields of a struct into a new struct, which
//! the old one holds in one field.
//!
//! The same data stays in the same values under a longer path, so a use is
//! `t.x` before and `t.at.x` after, and no value is built or copied that was
//! not. What can differ is when things happen: a literal that names other
//! fields between the ones that move evaluates them in another order, and
//! fields with destructors are dropped with the new struct. The first is
//! refused where it could show, and both are said.

use super::super::bodies::{Changes, Moved, around, is_function};
use super::super::introduce::{first_on_line, last_on_line};
use super::super::list_text::{comma_after, line_end};
use super::super::rewrite::{Decided, Rewrite, Sooner, sooner, unit_of};
use super::*;
use crate::edits::Introduced;

/// The edits that group the fields, as they are found.
struct Grouping<'a, 's> {
    structure: &'s Structure<'a>,
    /// The fields that move, by their position in the declaration.
    group: Vec<usize>,
    into: &'s str,
    field: &'s str,
    /// Whether the new struct is `@copy`.
    copied: bool,
    /// Whether it is `pub`, as the old one is.
    public: bool,
    out: Rewrite,
    /// Names given to the new struct's value, by the function they are in.
    bound: BTreeSet<(u32, u32, String)>,
    decisions: Vec<Value>,
    notes: BTreeSet<String>,
    may_change: bool,
}

/// Whether the element, with its comma, has its lines to itself.
fn alone(text: &str, element: &Element) -> bool {
    let after = comma_after(text, element.end).unwrap_or(element.end);
    first_on_line(text, element.start) && last_on_line(text, after)
}

/// The comment behind an element that shares its line with those before it,
/// with the space in front: it is about this one, the last of them.
fn behind(text: &str, element: &Element) -> Option<(u32, u32)> {
    let after = comma_after(text, element.end).unwrap_or(element.end);
    let end = line_end(text, after);
    let shared = !first_on_line(text, element.start) && last_on_line(text, after);
    (shared && !text[after as usize..end as usize].trim().is_empty()).then_some((after, end))
}

/// The comments above the element and behind it, where it has its lines to
/// itself.
pub(super) fn comments(text: &str, element: &Element) -> Vec<String> {
    if !alone(text, element) {
        return Vec::new();
    }
    let after = comma_after(text, element.end).unwrap_or(element.end);
    let behind = &text[after as usize..line_end(text, after) as usize];
    text[element.extent as usize..element.start as usize]
        .lines()
        .chain([behind])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The comments above an element that has its lines to itself, and the one
/// behind it when it is the last on its line, which stays behind it.
pub(super) fn comments_around(text: &str, element: &Element) -> (Vec<String>, Option<String>) {
    let after = comma_after(text, element.end).unwrap_or(element.end);
    let tail = text[after as usize..line_end(text, after) as usize].trim();
    let behind = (last_on_line(text, after) && tail.starts_with("//")).then(|| tail.to_owned());
    if !alone(text, element) {
        return (Vec::new(), behind);
    }
    let above = text[element.extent as usize..element.start as usize].lines();
    let above = above.map(str::trim).filter(|line| !line.is_empty());
    (above.map(str::to_owned).collect(), behind)
}

/// The start of the line `offset` is on.
fn line_start(text: &str, offset: u32) -> u32 {
    text[..offset as usize]
        .rfind('\n')
        .map_or(0, |index| index as u32 + 1)
}

/// The edits that put `new` where the first of the elements at `positions`
/// is, with the comments of that line, and take the others out.
fn replaced(list: &List<'_>, positions: &[usize], new: &str) -> Vec<TextEdit> {
    let Some((first, rest)) = positions.split_first() else {
        return Vec::new();
    };
    let element = list.elements[*first];
    let comma = comma_after(list.text, element.end);
    let mut edit = if alone(list.text, &element) {
        TextEdit {
            start: element.extent,
            end: line_end(list.text, comma.unwrap_or(element.end)),
            text: format!("{new}{}", if comma.is_some() { "," } else { "" }),
        }
    } else {
        TextEdit {
            start: element.start,
            end: element.end,
            text: new.to_owned(),
        }
    };
    let mut edits = Vec::new();
    for gone in list.remove_all(rest) {
        if gone.start >= edit.end || gone.end <= edit.start {
            edits.push(gone);
        } else if gone.end <= edit.end {
            // The comma in front of the last element.
            edit.text = edit.text.trim_end_matches(',').to_owned();
        } else {
            edit.end = gone.end;
        }
    }
    edits.insert(0, edit);
    edits
}

impl<'a> Grouping<'a, '_> {
    fn names(&self) -> Vec<&'a str> {
        let fields = &self.structure.fields;
        self.group.iter().map(|index| fields[*index]).collect()
    }

    /// Where the elements of `node` are that name a field that moves.
    fn positions(&self, node: SyntaxNode<'a>, kind: SyntaxKind) -> Vec<usize> {
        let names = self.names();
        let written = element_names(node, kind).into_iter().enumerate();
        written
            .filter(|(_, name)| names.contains(name))
            .map(|(index, _)| index)
            .collect()
    }

    /// The element as it goes on a line of its own, with the comments that are
    /// its own and a comma.
    fn carried(&mut self, info: &FileInfo, element: &Element, indent: &str) -> Moved {
        let text = info.text();
        if !alone(text, element) {
            let mut moved = self.out.take(info, (element.start, element.end), indent);
            moved.text.push(',');
            return moved;
        }
        if let Some(comma) = comma_after(text, element.end) {
            let range = (element.extent, line_end(text, comma));
            return self.out.take(info, range, indent);
        }
        let mut moved = self.out.take(info, (element.extent, element.end), indent);
        let end = line_end(text, element.end);
        moved.text.push(',');
        moved
            .text
            .push_str(&text[element.end as usize..end as usize]);
        moved
    }

    // --- The declarations -----------------------------------------------------

    /// Declare the new struct in front of the old one, and its field in that.
    /// Returns the declaration's first line.
    fn declare(&mut self) -> Result<String, Refusal> {
        let structure = self.structure;
        let (info, node) = (structure.info, structure.node);
        let text = info.text();
        let list = list_of(text, node, SyntaxKind::Field)
            .ok_or_else(|| Refusal::new("no-tree", "the struct's fields have no braces"))?;
        let start = node.text_range().start;
        let at = extent_start(node);
        let eol = line_ending(text, start);
        let base = line_indent(text, start);
        let unit = unit_of(text);
        // `Self` is the old struct.
        let mut changes = Changes::new();
        for token in node
            .tokens()
            .filter(|token| token.kind() == TokenKind::SelfType)
        {
            let range = token.text_range();
            changes.insert(range.start, (range.end, structure.name().to_owned()));
        }
        let on_lines = first_on_line(text, start);
        let mut head = String::new();
        if self.copied {
            head.push_str("@copy");
            head.push_str(if on_lines { eol } else { " " });
            head.push_str(if on_lines { &base } else { "" });
        }
        if self.public {
            head.push_str("pub ");
        }
        head.push_str(&format!("struct {} {{", self.into));
        let shown = head.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut moved = Moved {
            text: head,
            ..Moved::default()
        };
        let elements = self.group.iter().map(|index| list.elements[*index]);
        let elements = elements.collect::<Vec<_>>();
        let own = |element: &Element| alone(text, element) || behind(text, element).is_some();
        let lines = on_lines && elements.iter().any(own);
        for (index, element) in elements.iter().enumerate() {
            if !lines {
                moved.text.push_str(if index == 0 { " " } else { ", " });
                moved.add(text, (element.start, element.end), "", &changes);
                continue;
            }
            let indent = format!("{base}{unit}");
            moved.text.push_str(eol);
            moved.text.push_str(&indent);
            if alone(text, element) {
                let after = comma_after(text, element.end).unwrap_or(element.end);
                let range = (element.extent, line_end(text, after));
                moved.add(text, range, &indent, &changes);
            } else if let Some((_, end)) = behind(text, element) {
                moved.add(text, (element.start, end), &indent, &changes);
            } else {
                moved.add(text, (element.start, element.end), &indent, &changes);
                moved.text.push(',');
            }
        }
        if lines {
            moved.text.push_str(eol);
            moved.text.push_str(&base);
            moved.text.push('}');
        } else {
            moved.text.push_str(" }");
        }
        if on_lines {
            moved.text.push_str(&format!("{eol}{eol}{base}"));
        } else {
            moved.text.push(' ');
        }
        self.out.moved(info, at, 0, &moved.pieces);
        self.out.insert(info.file, at, moved.text);
        let mut edits = replaced(
            &list,
            &self.group,
            &format!("{}: {}", self.field, self.into),
        );
        self.out.gone(info, edits[0].start);
        for (start, end) in elements.iter().filter_map(|element| behind(text, element)) {
            let gone = |edit: &TextEdit| edit.start < end && start < edit.end;
            if lines && !edits.iter().any(gone) {
                edits.push(TextEdit {
                    start,
                    end,
                    text: String::new(),
                });
            }
        }
        self.out.edits.entry(info.file).or_default().extend(edits);
        Ok(shown)
    }

    /// The new struct as `node`, a literal or pattern of the old one, can
    /// name it.
    fn reach(&mut self, info: &'a FileInfo, node: SyntaxNode<'a>) -> Decided<String> {
        let structure = self.structure;
        let items = &structure.items;
        let path = head_path(node).unwrap_or_default();
        // `model.T`, where that module declares it.
        if info.file != structure.info.file
            && let [prefix @ .., _] = path.as_slice()
            && !prefix.is_empty()
            && let Some((found, [])) = items.path(&info.logical, &path)
            && found.id == structure.id
        {
            return Ok(format!("{}.{}", prefix.join("."), self.into));
        }
        let name = (self.into, self.public);
        self.out.reach(items, structure.info, name, info, node)
    }

    // --- Uses -------------------------------------------------------------------

    /// `t.x` is `t.at.x`: the new name goes with the `.` in front of the old.
    fn reads(&mut self, info: &FileInfo, start: u32) -> bool {
        let dot = info.tree().and_then(|tree| {
            let token = tree.token_at_offset(start)?;
            previous_token(tree, token).filter(|before| before.kind() == TokenKind::Dot)
        });
        let Some(dot) = dot else { return false };
        self.out.insert(
            info.file,
            dot.text_range().start,
            format!(".{}", self.field),
        );
        true
    }

    // --- Literals ---------------------------------------------------------------

    /// The value `base` of `x: base.x, y: base.y`, when every field that moves
    /// is copied so and the new struct can be copied whole.
    fn whole(
        &self,
        sites: &HashMap<(u32, u32), Vec<&Site>>,
        info: &FileInfo,
        inits: &[SyntaxNode<'a>],
    ) -> Option<&'a str> {
        if !self.copied || inits.len() != self.group.len() {
            return None;
        }
        let mut base = None;
        for init in inits {
            let name = init.tokens().find(is_ident)?;
            let value = child_nodes(*init).last()?;
            let field = direct_tokens(value).filter(is_ident).last()?;
            let from = child_nodes(value).next()?;
            let of_struct = sites
                .get(&(info.file, field.text_range().start))?
                .iter()
                .all(|site| {
                    matches!(&site.target, ResolvedUseTarget::Field { owner, .. } if *owner == self.structure.id)
                });
            let simple = descendants(from)
                .iter()
                .all(|node| matches!(node.kind(), SyntaxKind::Path | SyntaxKind::FieldAccess));
            if value.kind() != SyntaxKind::FieldAccess
                || name.text() != field.text()
                || !of_struct
                || !simple
                || *base.get_or_insert(code(from)) != code(from)
            {
                return None;
            }
        }
        let (first, last) = (inits.first()?, inits.last()?);
        let text = &info.text()[first.text_range().start as usize..last.text_range().end as usize];
        // A comment between them would be lost.
        (!text.contains("//")).then_some(base?)
    }

    /// Group the fields of a literal. Returns whether they are copied whole.
    fn literal(
        &mut self,
        program: &mut Program,
        sites: &HashMap<(u32, u32), Vec<&Site>>,
        place: &Place<'a>,
    ) -> Result<Decided<bool>, Refusal> {
        let (info, node) = (place.info, place.node);
        let text = info.text();
        let list = list_of(text, node, SyntaxKind::FieldInit)
            .ok_or_else(|| Refusal::new("no-tree", "a literal has no braces"))?;
        let positions = self.positions(node, SyntaxKind::FieldInit);
        let Some(&first) = positions.first() else {
            return Ok(Ok(false));
        };
        let inits = child_nodes(node)
            .filter(|child| child.kind() == SyntaxKind::FieldInit)
            .collect::<Vec<_>>();
        // Those next to each other stay where they are; the others join them.
        let run = positions
            .iter()
            .enumerate()
            .take_while(|(index, at)| **at == first + index)
            .count();
        let last = first + run - 1;
        let others = &positions[run..];
        if others.is_empty()
            && let Some(base) = self.whole(sites, info, &inits[first..=last])
        {
            let (start, end) = (list.elements[first].start, list.elements[last].end);
            let new = format!("{}: {base}.{}", self.field, self.field);
            if let Some(edits) = self.out.edits.get_mut(&info.file) {
                edits.retain(|edit| edit.start < start || end < edit.end);
            }
            self.out.gone(info, start);
            self.out.push(
                info.file,
                TextEdit {
                    start,
                    end,
                    text: new,
                },
            );
            return Ok(Ok(true));
        }
        if !others.is_empty() {
            let moved = others.iter().map(|at| inits[*at]).collect::<Vec<_>>();
            let passed = (last + 1..inits.len())
                .filter(|at| !others.contains(at))
                .map(|at| inits[at])
                .collect::<Vec<_>>();
            let items = &self.structure.items;
            match sooner(program, items, info, &moved, &passed)? {
                Sooner::Nothing => {}
                Sooner::Trap(notes) => {
                    self.may_change = true;
                    self.notes.extend(notes);
                }
                Sooner::Order(reason) => return Ok(Err(reason)),
            }
        }
        let into = match self.reach(info, node) {
            Ok(into) => into,
            Err(reason) => return Ok(Err(reason)),
        };
        let open = format!("{}: {into} {{", self.field);
        let elements = &list.elements[first..=last];
        let (front, back) = (elements[0], elements[elements.len() - 1]);
        let indent = line_indent(text, front.start);
        let comma = comma_after(text, back.end);
        let on_lines = !indent.is_empty() && elements.iter().all(|element| alone(text, element));
        if on_lines {
            let eol = line_ending(text, front.start);
            let unit = unit_of(text);
            let from = line_start(text, front.extent);
            let until = line_end(text, comma.unwrap_or(back.end));
            // In front of what edits of the code inside put there.
            let mut inside = vec![TextEdit {
                start: from,
                end: from,
                text: format!("{indent}{open}{eol}{unit}"),
            }];
            let tree = info.tree();
            for (index, _) in text[from as usize..until as usize].match_indices('\n') {
                let at = from + index as u32 + 1;
                let blank = text[at as usize..line_end(text, at) as usize]
                    .trim()
                    .is_empty();
                // A line inside a string is part of it.
                let within = tree
                    .and_then(|tree| tree.token_at_offset(at))
                    .is_some_and(|token| {
                        let range = token.text_range();
                        range.start < at && at < range.end
                    });
                if !blank && !within {
                    inside.push(TextEdit {
                        start: at,
                        end: at,
                        text: unit.to_owned(),
                    });
                }
            }
            let mut closing = String::new();
            let mut pieces = Vec::new();
            for at in others {
                let element = list.elements[*at];
                let deeper = format!("{indent}{unit}");
                closing.push_str(eol);
                closing.push_str(&deeper);
                let moved = self.carried(info, &element, &deeper);
                pieces.push((closing.len(), moved.pieces));
                closing.push_str(&moved.text);
            }
            closing.push_str(&format!("{eol}{indent}}}"));
            closing.push_str(if comma.is_some() { "," } else { "" });
            for (offset, pieces) in pieces {
                self.out.moved(info, until, offset, &pieces);
            }
            inside.push(TextEdit {
                start: until,
                end: until,
                text: closing,
            });
            self.out
                .edits
                .entry(info.file)
                .or_default()
                .splice(0..0, inside);
        } else if others
            .iter()
            .any(|at| !comments(text, &list.elements[*at]).is_empty())
        {
            // A comment ends its line.
            let eol = line_ending(text, front.start);
            let deeper = format!("{indent}{}", unit_of(text));
            let mut closing = String::from(",");
            for at in others {
                closing.push_str(eol);
                closing.push_str(&deeper);
                let moved = self.carried(info, &list.elements[*at], &deeper);
                self.out.moved(info, back.end, closing.len(), &moved.pieces);
                closing.push_str(&moved.text);
            }
            closing.push_str(&format!("{eol}{indent}}}"));
            self.out.before(info, front.start, &open);
            self.out.insert(info.file, back.end, closing);
        } else {
            let mut closing = String::new();
            for at in others {
                let element = list.elements[*at];
                closing.push_str(", ");
                let moved = self.out.take(info, (element.start, element.end), &indent);
                self.out.moved(info, back.end, closing.len(), &moved.pieces);
                closing.push_str(&moved.text);
            }
            closing.push_str(" }");
            self.out.before(info, front.start, &open);
            self.out.insert(info.file, back.end, closing);
        }
        for edit in list.remove_all(others) {
            self.out.push(info.file, edit);
        }
        Ok(Ok(false))
    }

    // --- Patterns ---------------------------------------------------------------

    /// A name for the new struct's value that nothing in the function has.
    fn local(&mut self, info: &FileInfo, node: SyntaxNode<'a>) -> String {
        let scope = std::iter::successors(Some(node), |node| node.parent())
            .filter(|node| is_function(node.kind()))
            .last()
            .unwrap_or(node);
        let start = scope.text_range().start;
        let taken = scope
            .tokens()
            .filter(is_ident)
            .map(|token| token.text())
            .collect::<HashSet<_>>();
        let names = std::iter::once(self.field.to_owned())
            .chain((2..).map(|number| format!("{}_{number}", self.field)));
        let mut names = names.filter(|name| {
            !taken.contains(name.as_str())
                && !self.bound.contains(&(info.file, start, name.clone()))
        });
        let name = names.next().expect("there is always another number");
        self.bound.insert((info.file, start, name.clone()));
        name
    }

    /// Take the new struct out of a pattern, and take that apart after it.
    fn pattern(&mut self, place: &Place<'a>, drops: &[bool]) -> Result<Decided<()>, Refusal> {
        let (info, node) = (place.info, place.node);
        let text = info.text();
        let kind = SyntaxKind::StructPatternField;
        let list = list_of(text, node, kind)
            .ok_or_else(|| Refusal::new("no-tree", "a pattern has no braces"))?;
        let positions = self.positions(node, kind);
        if positions.is_empty() {
            return Ok(Ok(()));
        }
        let elements = child_nodes(node)
            .filter(|child| child.kind() == kind)
            .collect::<Vec<_>>();
        let discards = |at: &usize| {
            let mut tokens = elements[*at].tokens();
            tokens.any(|token| token.kind() == TokenKind::Underscore)
        };
        let holder = around(node, |kind| {
            matches!(kind, SyntaxKind::Let | SyntaxKind::MatchArm)
        });
        let Some(holder) = holder else {
            return Ok(Err(
                "this pattern is neither in a `let` nor in a match arm".to_owned()
            ));
        };
        // The fields are taken in the order they are written in.
        let dropping = |at: &usize| {
            let names = element_names(node, kind);
            let index = self
                .structure
                .fields
                .iter()
                .position(|field| *field == names[*at]);
            index.is_some_and(|index| drops[index])
        };
        let before = (0..elements.len()).filter(dropping).collect::<Vec<_>>();
        let all_gone = positions.iter().all(discards);
        let mut after = (0..elements.len())
            .filter(|at| !positions.contains(at))
            .collect::<Vec<_>>();
        if all_gone {
            let at = after.partition_point(|at| *at < positions[0]);
            after.splice(at..at, positions.iter().copied());
        } else {
            after.extend(&positions);
        }
        after.retain(dropping);
        if before != after {
            self.may_change = true;
            self.notes.insert(format!(
                "MAY CHANGE: {}: values with destructors that the pattern takes apart are dropped in another order",
                label(info, node)
            ));
        }
        let commented = positions
            .iter()
            .any(|at| !comments(text, &list.elements[*at]).is_empty());
        if all_gone {
            let first = &list.elements[positions[0]];
            let mut new = String::new();
            if alone(text, first) {
                let next = format!(
                    "{}{}",
                    line_ending(text, first.start),
                    line_indent(text, first.start)
                );
                for at in &positions {
                    for comment in comments(text, &list.elements[*at]) {
                        new.push_str(&comment);
                        new.push_str(&next);
                    }
                }
            }
            new.push_str(&format!("{}: _", self.field));
            let edits = replaced(&list, &positions, &new);
            self.out.gone(info, edits[0].start);
            self.out.edits.entry(info.file).or_default().extend(edits);
            return Ok(Ok(()));
        }
        let into = match self.reach(info, node) {
            Ok(into) => into,
            Err(reason) => return Ok(Err(reason)),
        };
        let name = self.local(info, node);
        // Where the second `let` goes, and what is around it there.
        let range = holder.text_range();
        let mut base = line_indent(text, range.start);
        let (at, front, behind) = if holder.kind() == SyntaxKind::Let {
            let after = info
                .tree()
                .and_then(|tree| next_token(tree, holder.last_token()))
                .filter(|next| next.kind() == TokenKind::Semi);
            let end = after.map_or(range.end, |semi| semi.text_range().end);
            let lines = first_on_line(text, range.start) && last_on_line(text, end);
            let front = if lines {
                format!(
                    "{}{}",
                    line_ending(text, end),
                    line_indent(text, range.start)
                )
            } else {
                " ".to_owned()
            };
            // After a comment that is on the line.
            let end = if lines { line_end(text, end) } else { end };
            (end, front, None)
        } else {
            let body = child_nodes(holder)
                .last()
                .ok_or_else(|| Refusal::new("no-tree", "a match arm has no value"))?;
            if body.kind() == SyntaxKind::Block {
                let open = body.text_range().start + 1;
                let first = child_nodes(body).next();
                let front = match first {
                    Some(first) if first_on_line(text, first.text_range().start) => {
                        base = line_indent(text, first.text_range().start);
                        format!("{}{base}", line_ending(text, open))
                    }
                    _ => " ".to_owned(),
                };
                (open, front, None)
            } else {
                let arrow = direct_tokens(holder)
                    .find(|token| token.kind() == TokenKind::FatArrow)
                    .ok_or_else(|| Refusal::new("no-tree", "a match arm has no `=>`"))?;
                let end = arrow.text_range().end;
                if end == body.text_range().start {
                    return Ok(Err(
                        "there is no space between `=>` and the arm's value".to_owned()
                    ));
                }
                (end, " { ".to_owned(), Some(body.text_range().end))
            }
        };
        let mut second = format!("{front}let {into} {{");
        let eol = line_ending(text, range.start);
        for (index, position) in positions.iter().enumerate() {
            let element = list.elements[*position];
            let moved = if commented {
                let deeper = format!("{base}{}", unit_of(text));
                second.push_str(eol);
                second.push_str(&deeper);
                self.carried(info, &element, &deeper)
            } else {
                second.push_str(if index == 0 { " " } else { ", " });
                self.out.take(info, (element.start, element.end), "")
            };
            self.out.moved(info, at, second.len(), &moved.pieces);
            second.push_str(&moved.text);
        }
        if commented {
            second.push_str(&format!("{eol}{base}"));
        } else {
            second.push(' ');
        }
        second.push_str(&format!("}} = {name};"));
        self.out.insert(info.file, at, second);
        if let Some(end) = behind {
            self.out.insert(info.file, end, " }".to_owned());
        }
        let field = if name == self.field {
            name
        } else {
            format!("{}: {name}", self.field)
        };
        let edits = replaced(&list, &positions, &field);
        self.out.gone(info, edits[0].start);
        self.out.edits.entry(info.file).or_default().extend(edits);
        Ok(Ok(()))
    }
}

/// `@offset_of(T, x)` of a field that moves, which is then two offsets.
pub(super) fn offsets<'a>(structure: &Structure<'a>, names: &[&str]) -> Vec<Place<'a>> {
    let mut found = Vec::new();
    for info in structure.analysis.files.iter().filter(|info| !info.is_std) {
        let Some(tree) = info.tree() else { continue };
        for node in descendants(tree.root()) {
            if node.kind() != SyntaxKind::Intrinsic {
                continue;
            }
            let tokens = node.tokens().collect::<Vec<_>>();
            let comma = tokens
                .iter()
                .position(|token| token.kind() == TokenKind::Comma);
            let measures = tokens
                .iter()
                .take(2)
                .any(|token| token.text().trim_start_matches('@') == "offset_of");
            let field = comma.and_then(|comma| tokens.get(comma + 1));
            if measures && field.is_some_and(|field| names.contains(&field.text())) {
                let open = tokens
                    .iter()
                    .position(|token| token.kind() == TokenKind::LParen)
                    .unwrap_or(0);
                let path = tokens[open + 1..comma.unwrap_or(open + 1)]
                    .iter()
                    .filter(|token| token.kind() != TokenKind::Dot)
                    .map(|token| token.text())
                    .collect::<Vec<_>>();
                let at = node.text_range().start;
                let spelled = structure.items.spelled(info, at, &path, &structure.id);
                if spelled != Spelled::Other || path == ["Self"] {
                    found.push(Place {
                        info,
                        node,
                        analysed: true,
                    });
                }
            }
        }
    }
    found
}

/// The names that `fields` lists.
fn listed_fields(arguments: &Map<String, Value>) -> Result<Vec<&str>, Refusal> {
    let bad = || Refusal::new("bad-arguments", "fields must list the names of one or more");
    let written = arguments.get("fields").and_then(Value::as_array);
    let written = written.filter(|names| !names.is_empty()).ok_or_else(bad)?;
    let mut names = Vec::new();
    for name in written {
        let name = name.as_str().ok_or_else(bad)?;
        if names.contains(&name) {
            return Err(Refusal::new(
                "bad-arguments",
                format!("fields names `{name}` twice"),
            ));
        }
        names.push(name);
    }
    Ok(names)
}

/// Where the fields `written` are in the declaration, in its order.
fn chosen(written: &[&str], structure: &Structure<'_>) -> Result<Vec<usize>, Refusal> {
    let mut group = Vec::new();
    for name in written {
        let found = structure.fields.iter().position(|field| field == name);
        group.push(found.ok_or_else(|| {
            Refusal::new(
                "unknown-field",
                format!("`{}` has no field `{name}`", structure.name()),
            )
            .with(json!({"fields": structure.fields}))
        })?);
    }
    group.sort_unstable();
    Ok(group)
}

pub(crate) fn extract_struct_tool(arguments: &Map<String, Value>) -> ToolResult {
    let root = string_arg(arguments, "root")?;
    let type_name = string_arg(arguments, "type")?;
    let into = string_arg(arguments, "into")?;
    let field = string_arg(arguments, "name")?;
    let policy = policy_argument(arguments)?;
    let written = listed_fields(arguments)?;
    for (what, name) in [("into", into), ("name", field)] {
        if !valid_identifier(name) || matches!(name, "Self" | "self") {
            return Err(Refusal::new(
                "bad-name",
                format!("{what}: `{name}` is not an identifier"),
            ));
        }
    }
    with_program(root, |program, analysis, timing| {
        let structure = Structure::find(analysis, type_name)?;
        let name = structure.name().to_owned();
        let group = chosen(&written, &structure)?;
        let moves = |index: usize| group.contains(&index);
        let names = group
            .iter()
            .map(|index| structure.fields[*index])
            .collect::<Vec<_>>();
        if let Some(index) = structure.fields.iter().position(|known| *known == field)
            && !moves(index)
        {
            return Err(Refusal::new(
                "name-taken",
                format!("`{name}` already has a field `{field}`"),
            ));
        }
        let home = structure.info;
        if structure.items.get(&home.logical, into).is_some() {
            return Err(Refusal::new(
                "name-taken",
                format!("{} already declares `{into}`", home.path),
            ));
        }
        let laid_out = child_nodes(structure.node)
            .filter(|child| child.kind() == SyntaxKind::Directive)
            .any(|directive| code(directive).trim_start_matches('@').starts_with("repr"));
        if laid_out {
            return Err(Refusal::new(
                "not-supported",
                format!(
                    "`{name}` has a layout of its own (@repr), which a struct inside it can change"
                ),
            ));
        }
        let (places, left) = structure.choose(policy)?;
        let sites = exact_sites(analysis);

        // What of it can be copied, and what dropping it runs.
        let declaration = structure
            .items
            .declaration(&structure.id)
            .ok_or_else(|| Refusal::new("no-declaration-site", "the struct has no text"))?;
        let types = child_nodes(structure.node)
            .filter(|child| child.kind() == SyntaxKind::Field)
            .map(|field| child_nodes(field).find(|child| child.kind() == SyntaxKind::Type))
            .collect::<Vec<_>>();
        let freely = |index: usize| {
            types[index]
                .is_some_and(|written| copies_freely(&structure.items, &home.logical, written, 8))
        };
        let drops = types
            .iter()
            .enumerate()
            .map(|(index, written)| {
                written.is_none_or(|written| {
                    let slot = ResolvedTypeSlot::Field(index as u32);
                    let owned = Owned::declared(&structure.items, declaration, slot, written);
                    !owned.is_known() || owned.destructor(&structure.items).is_some()
                })
            })
            .collect::<Vec<_>>();
        let mut plan = Grouping {
            structure: &structure,
            group: group.clone(),
            into,
            field,
            copied: is_copy(structure.node) || group.iter().all(|index| freely(*index)),
            public: declaration.is_public,
            out: Rewrite::default(),
            bound: BTreeSet::new(),
            decisions: Vec::new(),
            notes: BTreeSet::new(),
            may_change: false,
        };
        let decide = |info: &FileInfo, at: u32, node: SyntaxNode<'_>, reason: String| {
            let (line, column) = info.line_col(at);
            json!({"site": label(info, node), "line": line, "column": column, "reason": reason})
        };

        // The fields' uses, the literals' and patterns' own names aside.
        let own = |info: &FileInfo, start: u32| {
            let token = info.tree().and_then(|tree| tree.token_at_offset(start));
            token.is_some_and(|token| {
                matches!(
                    token.parent().kind(),
                    SyntaxKind::FieldInit | SyntaxKind::StructPatternField
                )
            })
        };
        let mut uses = BTreeSet::new();
        let mut unverified = Vec::new();
        for index in &group {
            let target = ResolvedUseTarget::Field {
                owner: structure.id.clone(),
                index: *index as u32,
            };
            let references = collect_references(analysis, target);
            for site in references.sites.iter().chain(&references.aliased) {
                let Some(info) = analysis.file(site.file) else {
                    continue;
                };
                // A use in the instances of generic code is several sites.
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
                    plan.decisions.push(decide(
                        info,
                        site.start,
                        node,
                        "generic code reads a field of this name of other types too".to_owned(),
                    ));
                } else if !own(info, site.start) && (!site.exact || !plan.reads(info, site.start)) {
                    return Err(Refusal::new(
                        "inexact-site",
                        "the compiler reports a use of a field whose name the tool cannot find",
                    )
                    .with(json!({"site": label(info, node)})));
                }
            }
            for (file, start, _, _) in references.unverified {
                let Some(info) = analysis.file(file) else {
                    continue;
                };
                if !own(info, start) {
                    unverified.push((info, start));
                }
            }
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
                    "a name of one of the fields has {} in code the compiler does not check, which may read it; pass unverified: \"include\" to change them as if they did, or \"skip\" to leave them",
                    counted(unverified.len(), "other use")
                ),
            )
            .with(rows(&unverified)));
        }
        let mut count = uses.len();
        if policy == "include" {
            let mut included = unverified.clone();
            included.retain(|(info, start)| plan.reads(info, *start));
            count += included.len();
            unverified.retain(|one| {
                !included
                    .iter()
                    .any(|other| (other.0.file, other.1) == (one.0.file, one.1))
            });
        }

        for place in offsets(&structure, &names) {
            plan.decisions.push(decide(
                place.info,
                place.start(),
                place.node,
                format!(
                    "the offset of a field that moves is that of `{field}` and its own in `{into}` together"
                ),
            ));
        }
        let (mut literals, mut patterns): (Vec<_>, Vec<_>) = places
            .iter()
            .partition(|place| place.node.kind() == SyntaxKind::StructLit);
        // One inside another first, so that a value that moves has its edits.
        literals.sort_by_key(|place: &Place<'_>| std::cmp::Reverse(place.start()));
        patterns.sort_by_key(|place: &Place<'_>| std::cmp::Reverse(place.start()));
        let mut whole = 0usize;
        for place in &literals {
            match plan.literal(program, &sites, place)? {
                Ok(copied) => whole += usize::from(copied),
                Err(reason) => {
                    let (start, _) = head_range(place.node);
                    let row = decide(place.info, start, place.node, reason);
                    plan.decisions.push(row);
                }
            }
        }
        for place in &patterns {
            if let Err(reason) = plan.pattern(place, &drops)? {
                let row = decide(place.info, place.start(), place.node, reason);
                plan.decisions.push(row);
            }
        }
        if !plan.decisions.is_empty() {
            let count = plan.decisions.len();
            plan.decisions.truncate(SHOWN_SITES);
            return Err(Refusal::new(
                "needs-decision",
                format!(
                    "the fields cannot be grouped at {}: {}; change that first; nothing was written",
                    counted(count, "site"),
                    first_reason(&plan.decisions)
                ),
            )
            .with(json!({"count": count, "sites": plan.decisions})));
        }
        let shown = plan.declare()?;
        plan.out.keeps_comments(analysis)?;
        let imported = plan.out.import(analysis);

        let mut behaviour = vec![format!(
            "`{name}.{field}` now holds {}; every use of them goes through it, so the same data is read and written",
            names
                .iter()
                .map(|name| format!("`{name}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )];
        if plan.copied && !is_copy(structure.node) {
            behaviour.push(format!(
                "`{into}` is @copy, since all it holds can be copied"
            ));
        }
        let first = group[0];
        let order = (0..drops.len()).filter(|index| drops[*index]);
        let mut now = (0..drops.len())
            .filter(|index| !moves(*index))
            .collect::<Vec<_>>();
        let at = now.partition_point(|index| *index < first);
        now.splice(at..at, group.iter().copied());
        now.retain(|index| drops[*index]);
        if !order.eq(now.iter().copied()) {
            plan.may_change = true;
            behaviour.push(format!(
                "MAY CHANGE: a `{name}` now drops its fields with destructors in the order {}",
                now.iter()
                    .map(|index| format!("`{}`", structure.fields[*index]))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let review = layout_uses(&structure.items, &structure.id);
        if !review.is_empty() {
            behaviour.push(format!("MAY CHANGE: {}", layout_note(review.len())));
        }
        let mut program_files = analysis.files.iter().filter(|info| !info.is_std);
        if program_files.any(|info| info.text().contains("@assert_")) {
            // Spec 6.7:15: a struct is shown with its fields.
            behaviour.push(format!(
                "a test that fails on an @assert_eq or @assert_ne of a `{name}` prints the fields inside `{field}`"
            ));
        }
        behaviour.extend(std::mem::take(&mut plan.notes));
        behaviour.extend(structure.beyond());

        let everywhere = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .map(|info| (info.file, 0, info.text().len() as u32))
            .collect();
        let named = std::iter::once(home.file)
            .chain(imported.into_iter().map(|(file, _)| file))
            .map(|file| (file, 0, u32::MAX))
            .collect();
        let mut options = crate::edits::ApplyOptions::from_arguments(arguments, true);
        options.introduced = vec![
            Introduced {
                name: field.to_owned(),
                scope: everywhere,
                member: true,
            },
            Introduced {
                name: into.to_owned(),
                scope: named,
                member: false,
            },
        ];
        let changes = file_changes(analysis, plan.out.finish(&mut options));
        let outcome = crate::edits::check_and_apply(program, analysis, changes, options)?;
        let mut sites = json!({
            "uses": count,
            "literals": literals.len(),
            "patterns": patterns.len(),
        });
        if whole > 0 {
            sites["copiedWhole"] = json!(whole);
        }
        let mut result = json!({
            "declared": format!("{shown} {} }}", names.join(", ")),
            "field": format!("{name}.{field}"),
            "behaviour": behaviour,
            "behaviourChanged": false,
            "behaviourMayChange": plan.may_change || !review.is_empty(),
            "sites": sites,
        });
        if !unverified.is_empty() {
            result["unverified"] = rows(&unverified);
        }
        finish(&mut result, review, &left, &structure, outcome);
        result["time"] = timing.value(analysis);
        Ok(result)
    })
}
