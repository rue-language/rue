//! Finding a snippet inside one declaration's text, for the `patch` op of
//! `edit`, and splicing its replacement in.
//!
//! A snippet is looked for as written and, failing that, by its tokens and
//! comments with any whitespace between them, so a wrong indentation or line
//! break still finds its place. Either way a match never begins or ends
//! inside a name, number or operator: `x` is not found in `max`, nor `=` in
//! `==`. Inside a string literal or comment it may match whole words.

use super::db::{
    blanks_at, break_len, code_follows, end_of_line, eol_of, line_start, space_wanted,
};
use super::*;

/// Lines a refusal lists, and how much of each.
const SHOWN_LINES: usize = 10;
const SHOWN_COLUMNS: usize = 120;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Token,
    Text,
    Comment,
}

/// A token, string literal or comment and where it is.
#[derive(Clone, Copy)]
struct Element {
    start: usize,
    end: usize,
    kind: Kind,
}

/// The tokens and comments of `text`, or None when it does not lex.
fn elements(text: &str) -> Option<Vec<Element>> {
    let (tokens, _) = rue_lexer::Lexer::new(text).tokenize().ok()?;
    let mut out = Vec::new();
    let mut cursor = 0;
    let comments = |from: usize, to: usize, out: &mut Vec<Element>| {
        let mut at = from;
        while let Some(found) = text[at..to].find("//") {
            let start = at + found;
            let line = text[start..to].split(['\n', '\r']).next().unwrap_or("");
            out.push(Element {
                start,
                end: start + line.trim_end().len(),
                kind: Kind::Comment,
            });
            at = start + line.len();
        }
    };
    for token in tokens {
        let (start, end) = (token.span.start as usize, token.span.end as usize);
        if start >= end {
            continue;
        }
        comments(cursor, start, &mut out);
        let kind = if text[start..].starts_with('"') {
            Kind::Text
        } else {
            Kind::Token
        };
        out.push(Element { start, end, kind });
        cursor = end;
    }
    comments(cursor, text.len(), &mut out);
    Some(out)
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The element `offset` is strictly inside, if any.
fn inside(elements: &[Element], offset: usize) -> Option<&Element> {
    let after = elements.partition_point(|element| element.end <= offset);
    elements
        .get(after)
        .filter(|element| element.start < offset && offset < element.end)
}

/// Whether a match may begin or end at `offset`.
fn boundary(text: &str, elements: &[Element], offset: usize) -> bool {
    let before = text[..offset].chars().next_back();
    let after = text[offset..].chars().next();
    if before.is_some_and(is_word) && after.is_some_and(is_word) {
        return false;
    }
    match inside(elements, offset) {
        None => true,
        Some(element) if element.kind == Kind::Token => false,
        // Not between a backslash and what it escapes, nor the two slashes.
        Some(element) if element.kind == Kind::Text => before != Some('\\'),
        Some(element) => offset >= element.start + 2,
    }
}

/// Where `snippet` occurs in `text` as written.
fn exact(text: &str, elements: &[Element], snippet: &str) -> Vec<(usize, usize)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find(snippet) {
        let (start, end) = (from + at, from + at + snippet.len());
        if boundary(text, elements, start) && boundary(text, elements, end) {
            found.push((start, end));
        }
        from = start + snippet.chars().next().map_or(1, char::len_utf8);
    }
    found
}

/// Where the tokens and comments of `snippet` occur in `text`, whatever the
/// whitespace between them.
fn by_tokens(text: &str, elements: &[Element], snippet: &str) -> Vec<(usize, usize)> {
    let Some(wanted) = self::elements(snippet).filter(|wanted| !wanted.is_empty()) else {
        return Vec::new();
    };
    windows(text, elements, snippet, &wanted)
}

/// Where `wanted`, elements of `snippet`, follow each other in `elements`.
fn windows(
    text: &str,
    elements: &[Element],
    snippet: &str,
    wanted: &[Element],
) -> Vec<(usize, usize)> {
    elements
        .windows(wanted.len())
        .filter(|window| {
            window.iter().zip(wanted).all(|(here, there)| {
                here.kind == there.kind
                    && text[here.start..here.end] == snippet[there.start..there.end]
            })
        })
        .map(|window| (window[0].start, window[window.len() - 1].end))
        .collect()
}

/// One declaration's text and where its first line is in the file.
pub(super) struct Scope<'a> {
    /// The whole file.
    pub(super) file: &'a str,
    /// The declaration's range in it, leading comments included.
    pub(super) start: usize,
    pub(super) end: usize,
}

/// A change to the file: the range it replaces and the new text.
pub(super) type Splice = (usize, usize, String);

/// How many of a patch's matches are code, and how many are words of a string
/// or comment.
#[derive(Clone, Copy, Default)]
pub(super) struct Matched {
    pub(super) code: usize,
    pub(super) strings: usize,
    pub(super) comments: usize,
}

/// What to do where the snippet is found.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Place {
    Replace,
    After,
    Before,
}

fn width(line: &str) -> usize {
    line.len() - line.trim_start_matches([' ', '\t']).len()
}

fn shown(line: &str) -> String {
    let line = line.trim();
    if line.chars().count() > SHOWN_COLUMNS {
        line.chars().take(SHOWN_COLUMNS).collect::<String>() + "..."
    } else {
        line.to_owned()
    }
}

impl Scope<'_> {
    fn text(&self) -> &str {
        &self.file[self.start..self.end]
    }

    /// The declaration's tokens and comments, at their places in the file.
    fn elements(&self) -> Vec<Element> {
        let mut all = elements(self.text()).unwrap_or_default();
        for element in &mut all {
            element.start += self.start;
            element.end += self.start;
        }
        all
    }

    /// The file line number of `offset` in the file.
    fn line(&self, offset: usize) -> usize {
        let before = &self.file[..offset];
        1 + before.matches('\n').count()
            + before
                .match_indices('\r')
                .filter(|(at, _)| !self.file[at + 1..].starts_with('\n'))
                .count()
    }

    /// The text of the line `offset` is on.
    fn line_text(&self, offset: usize) -> &str {
        self.file[line_start(self.file, offset as u32)..]
            .split(['\n', '\r'])
            .next()
            .unwrap_or("")
    }

    /// Find `snippet`, which must occur once, or `count` times, and splice
    /// `new` in its place, after it or before it.
    pub(super) fn patch(
        &self,
        snippet: &str,
        new: &str,
        place: Place,
        count: Option<usize>,
    ) -> Result<(Vec<Splice>, Matched), Refusal> {
        let (snippet, new) = (super::db::normalised(snippet), super::db::normalised(new));
        let all = self.elements();
        let (matches, verbatim) = self.locate(&all, &snippet, count)?;
        let mut matched = Matched::default();
        for (start, end) in &matches {
            let around = all
                .iter()
                .find(|element| element.start <= *start && *end <= element.end);
            match around.map(|element| (element.kind, (element.start, element.end))) {
                Some((Kind::Comment, _)) => matched.comments += 1,
                // A whole literal is code; some of its words are not.
                Some((Kind::Text, whole)) if whole != (*start, *end) => matched.strings += 1,
                _ => matched.code += 1,
            }
        }
        let splices = matches
            .into_iter()
            .map(|(start, end)| match place {
                Place::Replace => Ok(self.replaced(&all, start, end, &snippet, &new, verbatim)),
                _ => self.inserted(&all, start, end, &new, place),
            })
            .collect::<Result<_, _>>()?;
        Ok((splices, matched))
    }

    /// Where the code `snippet` is, which must occur once. Words of a comment
    /// or a string are not code, and comments left out of the snippet are no
    /// difference.
    pub(super) fn one(&self, snippet: &str) -> Result<(usize, usize), Refusal> {
        let found = self.code(snippet)?;
        if let [one] = found.as_slice() {
            return Ok(*one);
        }
        let lines = found
            .iter()
            .take(SHOWN_LINES)
            .map(|(start, _)| json!([self.line(*start), shown(self.line_text(*start))]))
            .collect::<Vec<_>>();
        Err(Refusal::new(
            "ambiguous",
            format!(
                "the snippet matches {} times; give more of the code around it, or lines",
                found.len()
            ),
        )
        .with(json!({"matches": found.len(), "lines": lines})))
    }

    /// Where the code `snippet` occurs first.
    pub(super) fn first(&self, snippet: &str) -> Result<(usize, usize), Refusal> {
        Ok(self.code(snippet)?[0])
    }

    /// Every place the code `snippet` is at, of which there is one at least.
    pub(super) fn code(&self, snippet: &str) -> Result<Vec<(usize, usize)>, Refusal> {
        let snippet = super::db::normalised(snippet);
        let (all, text) = (elements(self.text()).unwrap_or_default(), self.text());
        let mut found = by_tokens(text, &all, &snippet);
        if found.is_empty() {
            let code = |text: &str| {
                let mut all = elements(text).unwrap_or_default();
                all.retain(|element| element.kind != Kind::Comment);
                all
            };
            let (here, there) = (code(text), code(&snippet));
            if !there.is_empty() {
                found = windows(text, &here, &snippet, &there);
            }
        }
        if found.is_empty() {
            let refusal = Refusal::new(
                "no-match",
                "the snippet is not in the code of the declaration; copy it from show",
            );
            return Err(match self.nearest(snippet.trim()) {
                Some(nearest) => refusal.with(json!({"nearest": nearest})),
                None => refusal,
            });
        }
        let at = |(start, end): (usize, usize)| (self.start + start, self.start + end);
        Ok(found.into_iter().map(at).collect())
    }

    /// The matches in the file, and whether they are as written.
    fn locate(
        &self,
        all: &[Element],
        snippet: &str,
        count: Option<usize>,
    ) -> Result<(Vec<(usize, usize)>, bool), Refusal> {
        let elements = all
            .iter()
            .map(|element| Element {
                start: element.start - self.start,
                end: element.end - self.start,
                kind: element.kind,
            })
            .collect::<Vec<_>>();
        let text = self.text();
        let wanted = count.unwrap_or(1);
        let written = exact(text, &elements, &snippet.replace('\n', eol_of(self.file)));
        let loose = by_tokens(text, &elements, snippet);
        let (found, verbatim) = if written.len() == wanted {
            (written, true)
        } else if loose.len() == wanted && (written.is_empty() || count.is_some()) {
            (loose, false)
        } else if written.is_empty() {
            (loose, false)
        } else {
            (written, true)
        };
        if found.is_empty() {
            let inside = text.contains(snippet.trim());
            let message = if inside {
                "the snippet occurs only inside longer names or operators; give whole tokens"
            } else {
                "the snippet is not in the declaration; copy it from show"
            };
            let refusal = Refusal::new("no-match", message);
            return Err(match self.nearest(snippet).filter(|_| !inside) {
                Some(nearest) => refusal.with(json!({"nearest": nearest})),
                None => refusal,
            });
        }
        let overlapping = found.windows(2).any(|pair| pair[1].0 < pair[0].1);
        if found.len() != wanted || overlapping {
            let lines = found
                .iter()
                .take(SHOWN_LINES)
                .map(|(start, _)| {
                    let at = self.start + start;
                    json!([self.line(at), shown(self.line_text(at))])
                })
                .collect::<Vec<_>>();
            let message = match count {
                _ if overlapping && found.len() == wanted => {
                    "the snippet's matches overlap; add context".to_owned()
                }
                Some(wanted) => format!("the snippet matches {} times, not {wanted}", found.len()),
                None => format!(
                    "the snippet matches {} times; add context, or pass count: {} to change every one",
                    found.len(),
                    found.len()
                ),
            };
            return Err(Refusal::new("ambiguous", message)
                .with(json!({"matches": found.len(), "lines": lines})));
        }
        Ok((
            found
                .into_iter()
                .map(|(start, end)| (self.start + start, self.start + end))
                .collect(),
            verbatim,
        ))
    }

    fn replaced(
        &self,
        all: &[Element],
        start: usize,
        end: usize,
        snippet: &str,
        new: &str,
        verbatim: bool,
    ) -> Splice {
        let file = self.file;
        if new.trim().is_empty() {
            return self.removed(all, start, end);
        }
        let tabs = super::db::uses_tabs(file);
        // The first line that has text, and its indentation.
        let first = start + file[start..end].len() - file[start..end].trim_start().len();
        let base = width(self.line_text(first));
        let piece = if verbatim && snippet.trim().contains('\n') {
            new.to_owned()
        } else {
            let new = if verbatim { new } else { new.trim() };
            let new = if tabs { tabbed(new) } else { new.to_owned() };
            let delta = self
                .moved_by(start, snippet, tabs)
                .unwrap_or_else(|| frame(&new, base));
            shifted(&new, delta, tabs)
        };
        self.joined(all, start, end, piece)
    }

    /// How much deeper the file has the snippet's second line than the
    /// snippet has, for one of several lines.
    fn moved_by(&self, start: usize, snippet: &str, tabs: bool) -> Option<isize> {
        let later = snippet
            .trim()
            .split('\n')
            .skip(1)
            .find(|line| !line.trim().is_empty())?;
        // The same line in the file: the first after the match's own that
        // begins with the same text.
        let word = later.trim();
        let here = self.file[start..self.end]
            .split(['\n', '\r'])
            .skip(1)
            .find(|line| line.trim() == word)?;
        let later = if tabs {
            tabbed(later)
        } else {
            later.to_owned()
        };
        Some(width(here) as isize - width(&later) as isize)
    }

    /// Take a match out, with its line when nothing else is on it.
    fn removed(&self, all: &[Element], start: usize, end: usize) -> Splice {
        let file = self.file;
        let line = line_start(file, start as u32);
        let leads = file[line..start].trim().is_empty();
        let rest = end + blanks_at(file, end);
        let ends = rest == file.len() || break_len(file, rest) > 0;
        // Where the line after the match starts, when the match ends its own.
        let next = if leads && end > start && line_start(file, end as u32) == end {
            Some(end)
        } else if leads && ends {
            Some(rest + break_len(file, rest))
        } else {
            None
        };
        let (start, end) = match next {
            // The declaration begins on this line, after an indentation that
            // is not its own: the next line takes that indentation over.
            Some(next) if line < self.start => (start, next + blanks_at(file, next)),
            Some(next) => (line, next),
            // It ended its line: the blanks before it go too.
            None if ends => (line + file[line..start].trim_end().len(), end),
            None if inside(all, start).is_none() && inside(all, end).is_none() => {
                return self.joined(all, start, end, String::new());
            }
            None => (start, end),
        };
        // Never past the declaration's own text.
        let start = start.max(self.start);
        (start, end.clamp(start, self.end.max(start)), String::new())
    }

    /// `piece` in place of `start..end`, kept apart from the tokens on either
    /// side, and broken off from code a trailing comment would swallow.
    fn joined(&self, all: &[Element], start: usize, mut end: usize, mut piece: String) -> Splice {
        let file = self.file;
        let before = if inside(all, start).is_none() {
            &file[..start]
        } else {
            ""
        };
        let after = if inside(all, end).is_none() {
            &file[end..]
        } else {
            ""
        };
        if piece.is_empty() {
            if space_wanted(before, after) {
                piece.push(' ');
            } else if before.ends_with([' ', '\t']) {
                // One of the two spaces goes with it, if the second is the
                // declaration's.
                end += blanks_at(file, end).min(self.end.saturating_sub(end));
            }
            return (start, end, piece);
        }
        if space_wanted(before, &piece) {
            piece.insert(0, ' ');
        }
        if space_wanted(&piece, after) {
            piece.push(' ');
        }
        let comment = elements(&piece).map_or(piece.contains("//"), |elements| {
            elements
                .last()
                .is_some_and(|last| last.kind == Kind::Comment)
        });
        let last_line_open = !piece.ends_with('\n');
        if comment && last_line_open && !after.is_empty() && code_follows(file, end as u32) {
            let indent = &self.line_text(start)[..width(self.line_text(start))];
            piece.push('\n');
            piece.push_str(indent);
            end += blanks_at(file, end);
        }
        (start, end, piece.replace('\n', eol_of(file)))
    }

    /// `new` on lines of its own after or before the match when the match
    /// reaches that end of its line, else beside it.
    fn inserted(
        &self,
        all: &[Element],
        start: usize,
        end: usize,
        new: &str,
        place: Place,
    ) -> Result<Splice, Refusal> {
        let file = self.file;
        let tabs = super::db::uses_tabs(file);
        // Beside a string or comment, never inside it, and beside the text
        // of the match, not its whitespace.
        let matched = &file[start..end];
        let (from, to) = (
            start + matched.len() - matched.trim_start().len(),
            start + matched.trim_end().len(),
        );
        let (first, last) = (start, end);
        let start = inside(all, from).map_or(from, |element| element.start);
        let end = inside(all, to).map_or(to, |element| element.end);
        let at = if place == Place::After { end } else { start };
        let line = self.line_text(at);
        let mut indent = line[..width(line)].to_owned();
        // One level deeper inside a bracket the match opens or precedes.
        let opens = place == Place::After && file[..end].ends_with(['{', '(', '[']);
        let closes = place == Place::Before && file[start..].starts_with(['}', ')', ']']);
        if opens || closes {
            indent.push_str(if tabs { "\t" } else { "    " });
        }
        let written = new;
        let new = if tabs { tabbed(new) } else { new.to_owned() };
        let new = new.trim_matches('\n').trim_end();
        let lead = width(new);
        let body = shifted(new, frame(new, indent.len()), tabs)[lead..].to_owned();
        let own_line = file[line_start(file, start as u32)..start]
            .trim()
            .is_empty();
        // What follows the declaration's end, or shares a line with its start,
        // belongs to its neighbours.
        if (place == Place::After && end >= self.end)
            || (place == Place::Before && start <= self.start && !own_line)
        {
            return Err(Refusal::new(
                "bad-rewrite",
                "the new text would be outside the declaration; add a declaration with insert",
            ));
        }
        if place == Place::After && !code_follows(file, end as u32) {
            let at = end_of_line(file, end as u32).min(self.end);
            let text = format!("\n{indent}{body}").replace('\n', eol_of(file));
            Ok((at, at, text))
        } else if place == Place::Before && own_line {
            // The match's own line already has its indentation.
            let outer = &line[..width(line)];
            let deeper = &indent[outer.len()..];
            let text = format!("{deeper}{body}\n{outer}");
            Ok((at, at, text.replace('\n', eol_of(file))))
        } else if !written.contains('\n') {
            // Within a line, exactly the text given, where the snippet ends
            // or starts: the caller writes the spaces.
            let at = match place {
                Place::After => last.max(end),
                _ => first.min(start),
            };
            Ok(self.joined(all, at, at, written.to_owned()))
        } else {
            let tight =
                |c: Option<char>, set: &str| c.is_none_or(|c| c.is_whitespace() || set.contains(c));
            let mut piece = body;
            if !tight(file[..at].chars().next_back(), "([") {
                piece.insert(0, ' ');
            }
            if !tight(file[at..].chars().next(), ")],;.") {
                piece.push(' ');
            }
            Ok(self.joined(all, at, at, piece))
        }
    }

    /// The place most like `snippet`, for a refusal: the file line and text
    /// of the first line that differs, and the snippet's line.
    fn nearest(&self, snippet: &str) -> Option<Value> {
        /// Snippet lines compared, and characters of each line.
        const LINES: usize = 40;
        const COLUMNS: usize = 200;
        let pairs = |line: &str| {
            let chars = line.trim().chars().take(COLUMNS).collect::<Vec<_>>();
            let mut pairs = chars
                .windows(2)
                .map(|pair| (pair[0], pair[1]))
                .collect::<Vec<_>>();
            pairs.sort_unstable();
            pairs
        };
        let alike = |a: &[(char, char)], b: &[(char, char)]| {
            let (mut i, mut j, mut both) = (0, 0, 0);
            while i < a.len() && j < b.len() {
                match a[i].cmp(&b[j]) {
                    std::cmp::Ordering::Less => i += 1,
                    std::cmp::Ordering::Greater => j += 1,
                    std::cmp::Ordering::Equal => (i, j, both) = (i + 1, j + 1, both + 1),
                }
            }
            2.0 * both as f64 / (a.len() + b.len()).max(1) as f64
        };
        let wanted = snippet.trim().split('\n').take(LINES).collect::<Vec<_>>();
        let wanted_pairs = wanted.iter().map(|line| pairs(line)).collect::<Vec<_>>();
        let text = super::db::normalised(self.text());
        let lines = text.split('\n').collect::<Vec<_>>();
        let line_pairs = lines.iter().map(|line| pairs(line)).collect::<Vec<_>>();
        let (score, at) = (0..lines.len())
            .map(|at| {
                let total = wanted_pairs
                    .iter()
                    .zip(&line_pairs[at..])
                    .map(|(a, b)| alike(a, b))
                    .sum::<f64>();
                (total / wanted.len() as f64, at)
            })
            .max_by(|a, b| a.0.total_cmp(&b.0).then(b.1.cmp(&a.1)))?;
        if score < 0.3 {
            return None;
        }
        let differs = wanted
            .iter()
            .zip(&lines[at..])
            .position(|(a, b)| a.trim() != b.trim())
            .unwrap_or(0);
        let first = self.line(self.start);
        Some(json!({
            "line": first + at + differs,
            "text": shown(lines[at + differs]),
            "snippet": shown(wanted[differs]),
        }))
    }
}

/// Leading runs of four spaces as tabs, for a file indented with tabs.
fn tabbed(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            let spaces = line.len() - line.trim_start_matches(' ').len();
            "\t".repeat(spaces / 4) + &line[spaces / 4 * 4..]
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How far the lines of `new` after its first must move to sit under a line
/// indented by `base`: text written flush left moves to it, and text that
/// already has the file's indentation stays.
fn frame(new: &str, base: usize) -> isize {
    let lead = width(new);
    let least = new
        .split('\n')
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(width)
        .min()
        .unwrap_or(base);
    if lead > 0 {
        base as isize - lead as isize
    } else if least >= base {
        0
    } else {
        base as isize
    }
}

/// `text` with every line but the first moved by `delta` columns.
fn shifted(text: &str, delta: isize, tabs: bool) -> String {
    let fill = if tabs { "\t" } else { " " };
    let mut lines = text.split('\n');
    let mut out = lines.next().unwrap_or("").to_owned();
    for line in lines {
        out.push('\n');
        if line.trim().is_empty() {
            continue;
        }
        if delta > 0 {
            out.push_str(&fill.repeat(delta as usize));
            out.push_str(line);
        } else {
            out.push_str(&line[width(line).min(delta.unsigned_abs())..]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "const A: i32 = 1;\n\nfn f(max: i32) -> i32 {\n    let x = 1 + max; // the sum\n    if x == 3 {\n        return x;\n    }\n    println(\"say \\\"hi\\\" to x\");\n    x\n}\n";

    /// `file` after one patch of its `fn`, or the refusal's reason.
    fn patched(file: &str, old: &str, new: &str, place: Place, count: Option<usize>) -> String {
        let start = file.find("fn").unwrap();
        let scope = Scope {
            file,
            start,
            end: file.trim_end().len(),
        };
        match scope.patch(old, new, place, count) {
            Err(refusal) => refusal.reason.to_owned(),
            Ok((splices, _)) => {
                let edits = splices
                    .into_iter()
                    .map(|(start, end, text)| TextEdit {
                        start: start as u32,
                        end: end as u32,
                        text,
                    })
                    .collect::<Vec<_>>();
                crate::edits::apply(file, &edits).unwrap()
            }
        }
    }

    fn replaced(old: &str, new: &str) -> String {
        patched(FILE, old, new, Place::Replace, None)
    }

    #[test]
    fn a_match_never_splits_a_token() {
        for old in [
            "ma",          // in `max`
            "= 3",         // in `== 3`
            "1 + m",       // ends in `max`
            "/ the",       // between the slashes
            "\"hi\\\" to", // begins between a backslash and its quote
            "const A",     // outside the declaration
            "su",          // in a comment's word
            "sa",          // in a string's word
            "fn f(max: i32) -> i32 { x }",
        ] {
            assert_eq!(replaced(old, "y"), "no-match", "{old}");
        }
        assert!(replaced("say", "tell").contains("(\"tell \\\"hi"));
        assert!(replaced("the sum", "a sum").contains("// a sum\n"));
        assert!(replaced("== 3", ">= 3").contains("if x >= 3 {"));
    }

    #[test]
    fn whitespace_may_differ_but_tokens_and_comments_may_not() {
        let expected = FILE
            .replace("return x;", "return 4;")
            .replace("x == 3", "x == 4");
        // Flush left, as `show` prints it, and on one line.
        let flush = "if x == 4 {\n    return 4;\n}";
        assert_eq!(replaced("if x==3 {\n    return x;\n}", flush), expected);
        assert_eq!(replaced("if x == 3 { return x; }", flush), expected);
        let deep = "    if x == 4 {\n        return 4;\n    }";
        assert_eq!(
            replaced("    if x == 3 {\n        return x;\n    }", deep),
            expected
        );
        // A comment between the tokens is never dropped unseen.
        assert_eq!(replaced("max; if x == 3", "max; if x == 4"), "no-match");
        assert!(
            replaced("max; // the sum\nif x == 3", "max; if x == 4").contains("max; if x == 4 {")
        );
    }

    #[test]
    fn a_snippet_matches_once_or_as_often_as_counted() {
        assert_eq!(replaced("x", "y"), "ambiguous");
        let count = |count| patched(FILE, "x", "y", Place::Replace, Some(count));
        assert_eq!(count(2), "ambiguous");
        // The variable four times, and the word in the string.
        let text = count(5);
        assert!(
            text.contains("let y = 1 + max;") && text.contains("to y"),
            "{text}"
        );
        // Overlapping matches have no one meaning.
        let nested = "fn g() { { { } } }\n";
        assert_eq!(
            patched(nested, "} }", "}}", Place::Replace, Some(2)),
            "ambiguous"
        );
    }

    #[test]
    fn the_new_text_fits_its_place() {
        // Flush-left text moves to its line's indentation, in the file's
        // own line ending and indentation.
        assert!(
            replaced("return x;", "while true {\n    return x;\n}")
                .contains("\n        while true {\n            return x;\n        }\n")
        );
        let windows = FILE.replace('\n', "\r\n").replace("    ", "\t");
        let text = patched(
            &windows,
            "if x == 3 {\n    return x;\n}",
            "loop {\n    break;\n}",
            Place::Replace,
            None,
        );
        assert!(
            text.contains("\r\n\tloop {\r\n\t\tbreak;\r\n\t}\r\n"),
            "{text:?}"
        );
        // Tokens stay apart, and a comment swallows nothing.
        assert!(replaced("1 +", "").contains("let x = max;"));
        assert!(replaced("==", "").contains("if x 3"));
        let tight = "fn g() -> i32 { f(a+b) }\n";
        assert_eq!(
            patched(tight, "+", "", Place::Replace, None),
            "fn g() -> i32 { f(a b) }\n"
        );
        assert_eq!(
            patched(tight, "b", "c // c", Place::Replace, None),
            "fn g() -> i32 { f(a+c // c\n) }\n"
        );
        // Removing all of a line removes the line.
        assert_eq!(
            replaced("return x;", ""),
            FILE.replace("        return x;\n", "")
        );
        assert_eq!(replaced("// the sum", ""), FILE.replace(" // the sum", ""));
    }

    #[test]
    fn text_goes_after_or_before_a_snippet() {
        let at = |snippet, new, place| patched(FILE, snippet, new, place, None);
        let two = "let y = 2;\nlet z = y;";
        assert_eq!(
            at("let x = 1 + max;", two, Place::After),
            FILE.replace("sum\n", "sum\n    let y = 2;\n    let z = y;\n")
        );
        assert_eq!(
            at("if x == 3 {", two, Place::After),
            FILE.replace("3 {\n", "3 {\n        let y = 2;\n        let z = y;\n")
        );
        assert_eq!(
            at("if x == 3", two, Place::Before),
            FILE.replace("    if x", "    let y = 2;\n    let z = y;\n    if x")
        );
        // Beside the snippet when its line goes on, outside strings and comments.
        assert!(at("f(", "a: i32, ", Place::After).contains("fn f(a: i32, max: i32)"));
        assert!(at("say", " + a", Place::After).contains("to x\" + a);"));
        // Exactly what is given, unless two words would run together.
        assert!(at("max: i32", ", b: i32", Place::After).contains("fn f(max: i32, b: i32)"));
        assert!(at("max: i32", "b: i32, ", Place::Before).contains("fn f(b: i32, max: i32)"));
        assert!(at("return", "max +", Place::After).contains("return max + x;"));
        assert!(at("the sum", "let y = 1;", Place::After).contains("// the sum\n    let y = 1;\n"));
    }

    /// Patch the method `m` of `file`, whose text starts at `first` and ends
    /// at `last`.
    fn method(file: &str, first: &str, last: &str, old: &str, new: &str, place: Place) -> String {
        let scope = Scope {
            file,
            start: file.find(first).unwrap(),
            end: file.find(last).unwrap() + last.len(),
        };
        match scope.patch(old, new, place, None) {
            Err(refusal) => refusal.reason.to_owned(),
            Ok((splices, _)) => {
                for (start, end, _) in &splices {
                    assert!(scope.start <= *start && start <= end && *end <= scope.end);
                }
                let edits = splices
                    .into_iter()
                    .map(|(start, end, text)| TextEdit {
                        start: start as u32,
                        end: end as u32,
                        text,
                    })
                    .collect::<Vec<_>>();
                crate::edits::apply(file, &edits).unwrap()
            }
        }
    }

    #[test]
    fn a_patch_stays_inside_an_indented_declaration() {
        let file =
            "struct S {\n    // lead\n    // more\n    fn m() {\n        a();\n    } // tail\n}\n";
        let at = |old, new, place| method(file, "// lead", "a();\n    }", old, new, place);
        // Its first line goes, and the next one keeps the indentation.
        for old in ["// lead", "// lead\n", "    // lead\n"] {
            assert_eq!(
                at(old, "", Place::Replace),
                file.replace("    // lead\n", ""),
                "{old:?}"
            );
        }
        assert_eq!(
            at("a();", "", Place::Replace),
            file.replace("        a();\n", "")
        );
        // Its last line; whether a declaration is left is checked later.
        assert_eq!(
            at("a();\n    }", "", Place::Replace),
            file.replace("        a();\n    }", "        ")
        );
        assert_eq!(
            at("}", "", Place::Replace),
            file.replace("    } // tail", "     // tail")
        );
        // The line break after it is not part of it.
        let plain = file.replace(" // tail", "");
        assert_eq!(
            method(&plain, "// lead", "a();\n    }", "}", "", Place::Replace),
            plain.replace("    }\n", "\n")
        );
        let windows = file.replace('\n', "\r\n");
        assert_eq!(
            method(
                &windows,
                "// lead",
                "a();\r\n    }",
                "// lead",
                "",
                Place::Replace
            ),
            windows.replace("    // lead\r\n", "")
        );
        // Nothing goes behind its end, nor in front of it on its line.
        assert_eq!(at("}", "// after", Place::After), "bad-rewrite");
        assert_eq!(
            at("// lead", "// first", Place::Before),
            file.replace("// lead", "// first\n    // lead")
        );
        let beside = "const A = 1; const B = 2;\n";
        assert_eq!(
            method(beside, "const B", "2;", "const B", "// b", Place::Before),
            "bad-rewrite"
        );
        assert_eq!(
            method(beside, "const B", "2;", "const B", "", Place::Replace),
            "const A = 1; = 2;\n"
        );
    }

    #[test]
    fn matches_in_strings_and_comments_are_counted_apart() {
        let file = "fn f() { a(1); b(\"a 1\", \"1\"); } // 1\n";
        let scope = Scope {
            file,
            start: 0,
            end: file.trim_end().len(),
        };
        let count = |old: &str, count| {
            let (_, matched) = scope.patch(old, "2", Place::Replace, Some(count)).unwrap();
            (matched.code, matched.strings, matched.comments)
        };
        assert_eq!(count("1", 4), (1, 2, 1));
        assert_eq!(count("\"1\"", 1), (1, 0, 0));
    }

    #[test]
    fn a_miss_names_the_nearest_line() {
        let scope = Scope {
            file: FILE,
            start: FILE.find("fn").unwrap(),
            end: FILE.len(),
        };
        let nearest = |old: &str| scope.nearest(old);
        assert_eq!(nearest("let x = 1 + mix;").unwrap()["line"], 4);
        // The first line that differs, of several.
        let near = nearest("if x == 3 {\n    return y;\n}").unwrap();
        assert_eq!(
            (near["line"].as_u64(), near["text"].as_str()),
            (Some(6), Some("return x;"))
        );
        assert_eq!(near["snippet"], "return y;");
        assert!(nearest("zzzz qqqq").is_none());
        let long = scope.nearest(&"let x = 1 + max; ".repeat(1000));
        assert!(long.is_none_or(|near| near.to_string().len() < 600));
    }
}
