//! Adding an element to, and removing one from, a comma-separated list in
//! braces, in the list's own layout: one element to a line or several.

use super::introduce::{first_on_line, last_on_line, line_ending, line_indent};
use super::*;

/// A list as it is written: where its braces are and each element's range.
pub(super) struct List<'a> {
    pub(super) text: &'a str,
    /// Just after the opening brace.
    pub(super) open: u32,
    /// At the closing brace.
    pub(super) close: u32,
    pub(super) elements: Vec<Element>,
}

#[derive(Clone, Copy)]
pub(super) struct Element {
    pub(super) start: u32,
    pub(super) end: u32,
    /// Start of the comments directly above the element.
    pub(super) extent: u32,
}

/// The comma after `end`, past whitespace and comments: the offset just
/// after it.
pub(super) fn comma_after(text: &str, end: u32) -> Option<u32> {
    let mut at = end as usize;
    loop {
        let rest = &text[at..];
        let trimmed = rest.trim_start();
        at += rest.len() - trimmed.len();
        if trimmed.starts_with(',') {
            return Some(at as u32 + 1);
        }
        if !trimmed.starts_with("//") {
            return None;
        }
        at += trimmed.find('\n').unwrap_or(trimmed.len());
    }
}

/// The end of the line `offset` is on, before its line break.
pub(super) fn line_end(text: &str, offset: u32) -> u32 {
    let rest = &text[offset as usize..];
    let line = rest.find('\n').map_or(rest, |index| &rest[..index]);
    offset + line.trim_end_matches('\r').len() as u32
}

impl List<'_> {
    /// The edits that put `new` at position `at`.
    pub(super) fn insert(&self, at: usize, new: &str) -> Vec<TextEdit> {
        let text = self.text;
        let insertion = |offset: u32, text: String| TextEdit {
            start: offset,
            end: offset,
            text,
        };
        let Some(previous) = at.checked_sub(1) else {
            return vec![self.insert_first(new)];
        };
        let previous = self.elements[previous];
        let comma = comma_after(text, previous.end);
        let after = comma.unwrap_or(previous.end);
        if !(first_on_line(text, previous.start) && last_on_line(text, after)) {
            return vec![insertion(previous.end, format!(", {new}"))];
        }
        // One element to a line: the new one gets its own, after any comment
        // that ends the previous one's.
        let eol = line_ending(text, after);
        let indent = line_indent(text, previous.start);
        let end = line_end(text, after);
        let tail = if comma.is_some() { "," } else { "" };
        match comma {
            None if end != previous.end => vec![
                insertion(previous.end, ",".to_owned()),
                insertion(end, format!("{eol}{indent}{new}{tail}")),
            ],
            None => vec![insertion(end, format!(",{eol}{indent}{new}"))],
            Some(_) => vec![insertion(end, format!("{eol}{indent}{new}{tail}"))],
        }
    }

    fn insert_first(&self, new: &str) -> TextEdit {
        let text = self.text;
        if let Some(first) = self.elements.first() {
            let after = comma_after(text, first.end).unwrap_or(first.end);
            let (offset, text) = if first_on_line(text, first.start) && last_on_line(text, after) {
                let eol = line_ending(text, first.start);
                let indent = line_indent(text, first.start);
                (first.extent, format!("{new},{eol}{indent}"))
            } else {
                (first.start, format!("{new}, "))
            };
            return TextEdit {
                start: offset,
                end: offset,
                text,
            };
        }
        let inner = &text[self.open as usize..self.close as usize];
        if inner.trim().is_empty() && !inner.contains('\n') {
            return TextEdit {
                start: self.open,
                end: self.close,
                text: format!(" {new} "),
            };
        }
        let insertion = if last_on_line(text, self.open) {
            let eol = line_ending(text, self.open);
            let indent = line_indent(text, self.open);
            let unit = if super::db::uses_tabs(text) {
                "\t"
            } else {
                "    "
            };
            format!("{eol}{indent}{unit}{new},")
        } else {
            format!(" {new},")
        };
        TextEdit {
            start: self.open,
            end: self.open,
            text: insertion,
        }
    }

    /// The edits that take the elements at `positions` out.
    pub(super) fn remove_all(&self, positions: &[usize]) -> Vec<TextEdit> {
        // Neighbours go as one element, so that no two edits meet.
        let mut elements: Vec<Element> = Vec::new();
        let mut gone = Vec::new();
        let mut before = false;
        for (index, element) in self.elements.iter().enumerate() {
            let removed = positions.contains(&index);
            match elements.last_mut() {
                Some(last) if removed && before => last.end = element.end,
                _ => {
                    if removed {
                        gone.push(elements.len());
                    }
                    elements.push(*element);
                }
            }
            before = removed;
        }
        let merged = List { elements, ..*self };
        gone.into_iter().flat_map(|at| merged.remove(at)).collect()
    }

    /// The edits that take element `at` out, with its comma, its line when it
    /// has one, and the comments attached to that line.
    pub(super) fn remove(&self, at: usize) -> Vec<TextEdit> {
        let text = self.text;
        let element = self.elements[at];
        let comma = comma_after(text, element.end);
        let after = comma.unwrap_or(element.end);
        let first = first_on_line(text, element.start);
        let mut edits = Vec::new();
        let (start, end) = if first && last_on_line(text, after) {
            let start = text[..element.extent as usize]
                .rfind('\n')
                .map_or(0, |index| index as u32 + 1);
            let end = text[after as usize..]
                .find('\n')
                .map_or(text.len() as u32, |index| after + index as u32 + 1);
            // A list without a comma at its end stays one.
            if let (None, Some(previous)) = (comma, at.checked_sub(1))
                && let Some(comma) = comma_after(text, self.elements[previous].end)
            {
                edits.push(TextEdit {
                    start: comma - 1,
                    end: comma,
                    text: String::new(),
                });
            }
            (start, end)
        } else if let (true, Some(next)) = (first || at == 0, self.elements.get(at + 1)) {
            (element.start, next.extent)
        } else if let Some(previous) = at.checked_sub(1) {
            (self.elements[previous].end, element.end)
        } else if text[self.open as usize..element.start as usize]
            .trim()
            .is_empty()
            && text[after as usize..self.close as usize].trim().is_empty()
        {
            (self.open, self.close)
        } else {
            let rest = &text[after as usize..];
            let space = rest.len() - rest.trim_start_matches([' ', '\t']).len();
            (element.start, after + space as u32)
        };
        edits.push(TextEdit {
            start,
            end,
            text: String::new(),
        });
        edits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The braces of `text`, whose elements are the names in `names`.
    fn list<'a>(text: &'a str, names: &[&str]) -> List<'a> {
        let elements = names
            .iter()
            .map(|name| {
                let start = text.find(name).unwrap() as u32;
                Element {
                    start,
                    end: start + name.len() as u32,
                    extent: start,
                }
            })
            .collect();
        List {
            text,
            open: text.find('{').unwrap() as u32 + 1,
            close: text.rfind('}').unwrap() as u32,
            elements,
        }
    }

    fn inserted(text: &str, names: &[&str], at: usize) -> String {
        let edits = list(text, names).insert(at, "N");
        crate::edits::apply(text, &edits).unwrap()
    }

    fn removed(text: &str, names: &[&str], at: usize) -> String {
        let edits = list(text, names).remove(at);
        crate::edits::apply(text, &edits).unwrap()
    }

    #[test]
    fn an_element_joins_the_line_of_the_one_before_it() {
        assert_eq!(inserted("{ a, b }", &["a", "b"], 2), "{ a, b, N }");
        assert_eq!(inserted("{ a, b, }", &["a", "b"], 2), "{ a, b, N, }");
        assert_eq!(inserted("{ a, b }", &["a", "b"], 1), "{ a, N, b }");
        assert_eq!(inserted("{ a, b }", &["a", "b"], 0), "{ N, a, b }");
        assert_eq!(
            inserted("{\n  a, b,\n  c, d,\n}", &["a", "b", "c", "d"], 4),
            "{\n  a, b,\n  c, d, N,\n}"
        );
    }

    #[test]
    fn an_element_gets_a_line_where_others_have_one() {
        assert_eq!(
            inserted("{\n  a, // c\n  b,\n}", &["a", "b"], 1),
            "{\n  a, // c\n  N,\n  b,\n}"
        );
        assert_eq!(
            inserted("{\n  a,\n  b\n}", &["a", "b"], 2),
            "{\n  a,\n  b,\n  N\n}"
        );
        assert_eq!(
            inserted("{\r\n  b // c\r\n}", &["b"], 1),
            "{\r\n  b, // c\r\n  N\r\n}"
        );
        assert_eq!(inserted("{\n  a,\n}", &["a"], 0), "{\n  N,\n  a,\n}");
    }

    #[test]
    fn an_empty_list_takes_a_first_element() {
        assert_eq!(inserted("{}", &[], 0), "{ N }");
        assert_eq!(inserted("{ }", &[], 0), "{ N }");
        assert_eq!(inserted("  {\n  }", &[], 0), "  {\n      N,\n  }");
        assert_eq!(inserted("{ fn m }", &[], 0), "{ N, fn m }");
    }

    #[test]
    fn an_element_leaves_with_its_comma_and_line() {
        assert_eq!(removed("{ a, b, c }", &["a", "b", "c"], 0), "{ b, c }");
        assert_eq!(removed("{ a, b, c }", &["a", "b", "c"], 1), "{ a, c }");
        assert_eq!(removed("{ a, b, c }", &["a", "b", "c"], 2), "{ a, b }");
        assert_eq!(removed("{ a, }", &["a"], 0), "{}");
        assert_eq!(
            removed("{\n  a, // c\n  b,\n}", &["a", "b"], 0),
            "{\n  b,\n}"
        );
        assert_eq!(
            removed("{\n  a, b,\n  c, d,\n}", &["a", "b", "c", "d"], 1),
            "{\n  a,\n  c, d,\n}"
        );
        assert_eq!(
            removed("{\n  a, b,\n  c, d,\n}", &["a", "b", "c", "d"], 2),
            "{\n  a, b,\n  d,\n}"
        );
        assert_eq!(removed("{ a, // c\n  b }", &["a", "b"], 0), "{ b }");
        assert_eq!(removed("{ a, fn m }", &["a"], 0), "{ fn m }");
    }

    #[test]
    fn the_comments_of_the_next_element_stay() {
        let text = "{ a, // a\n  // of x\n  x }";
        let mut list = list(text, &["a", "x }"]);
        list.elements[1].extent = text.find("// of x").unwrap() as u32;
        let left = crate::edits::apply(text, &list.remove(0)).unwrap();
        assert_eq!(left, "{ // of x\n  x }");
    }

    #[test]
    fn adding_and_removing_an_element_changes_nothing() {
        for text in [
            "{\n  a,\n  b\n}",
            "{\r\n  a,\r\n  b // c\r\n}",
            "{\n  a,\n  b,\n}",
            "{ a, b }",
        ] {
            let added = inserted(text, &["a", "b"], 2);
            assert_eq!(removed(&added, &["a", "b", "N"], 2), text);
        }
    }
}
