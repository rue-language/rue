//! Names for the values a new type gives a meaning of their own.
//!
//! A number that stands for "none" is written at many places, and wrapping
//! each one spells it out again in the new type. With `constants` the tool
//! declares the value once, as a constant of the new type, and writes its
//! name at every place that holds that value or is compared with it. What a
//! place holds is judged by value, so a literal, a named constant and a
//! function that returns only a literal are the same.

use super::fields::{Items, code, path_of};
use super::*;

/// A value that can be read off the source.
pub(super) struct Known {
    /// As [`written_value`] gives it.
    pub(super) value: String,
    /// The constant or function the source names it by.
    pub(super) by: Option<ResolvedDefinitionId>,
}

/// The value `node` has wherever it is evaluated: a literal's, or that of the
/// constant or the function without parameters it names.
pub(super) fn known(
    items: &Items<'_>,
    info: &FileInfo,
    node: SyntaxNode<'_>,
    steps: usize,
) -> Option<Known> {
    let steps = steps.checked_sub(1)?;
    let path = match node.kind() {
        SyntaxKind::Paren => return known(items, info, child_nodes(node).next()?, steps),
        SyntaxKind::Literal | SyntaxKind::Unary => {
            return Some(Known {
                value: match integer_value(node) {
                    Some(value) => value.to_string(),
                    None => written_value(code(node))?,
                },
                by: None,
            });
        }
        SyntaxKind::Path | SyntaxKind::FieldAccess => path_of(node)?,
        SyntaxKind::Call | SyntaxKind::MethodCall => {
            let list = child_nodes(node).find(|child| child.kind() == SyntaxKind::ArgList)?;
            if child_nodes(list).next().is_some() {
                return None;
            }
            let end = list.text_range().start;
            node.tokens()
                .take_while(|token| token.text_range().start < end)
                .filter(|token| token.kind() != rue_lexer::TokenKind::Dot)
                .map(|token| is_ident(&token).then(|| token.text()))
                .collect::<Option<Vec<_>>>()?
        }
        _ => return None,
    };
    if super::paths::local_at(node, path.first()?).is_some() {
        return None;
    }
    let (declaration, rest) = items.path(&info.logical, &path)?;
    let called = matches!(node.kind(), SyntaxKind::Call | SyntaxKind::MethodCall);
    let holder = analysis_file(items, declaration)?;
    let value = match declaration.id.kind {
        "const" if rest.is_empty() && !called => child_nodes(items.node(declaration)?).last(),
        "function" if rest.is_empty() && called => only_value(items.node(declaration)?),
        _ => None,
    }?;
    let found = known(items, holder, value, steps)?;
    Some(Known {
        value: found.value,
        by: Some(declaration.id.clone()),
    })
}

/// [`known`], and the value of arithmetic with such values, when no step of it
/// leaves the range of `ty`.
pub(super) fn worked_out(
    items: &Items<'_>,
    info: &FileInfo,
    node: SyntaxNode<'_>,
    ty: &str,
) -> Option<String> {
    let mut sides = child_nodes(node);
    match node.kind() {
        SyntaxKind::Paren => return worked_out(items, info, sides.next()?, ty),
        SyntaxKind::Binary => {}
        _ => return known(items, info, node, STEPS).map(|known| known.value),
    }
    let mut side = || {
        worked_out(items, info, sides.next()?, ty)?
            .parse::<i128>()
            .ok()
    };
    let (left, right) = (side()?, side()?);
    let value = match operator(node).as_deref()? {
        "+" => left.checked_add(right),
        "-" => left.checked_sub(right),
        "*" => left.checked_mul(right),
        "/" => left.checked_div(right),
        "%" => left.checked_rem(right),
        _ => None,
    }?;
    let (least, most) = match ty {
        "u8" => (0, u8::MAX as i128),
        "u16" => (0, u16::MAX as i128),
        "u32" => (0, u32::MAX as i128),
        "u64" | "usize" => (0, u64::MAX as i128),
        "i8" => (i8::MIN as i128, i8::MAX as i128),
        "i16" => (i16::MIN as i128, i16::MAX as i128),
        "i32" => (i32::MIN as i128, i32::MAX as i128),
        "i64" | "isize" => (i64::MIN as i128, i64::MAX as i128),
        _ => return None,
    };
    (least..=most).contains(&value).then(|| value.to_string())
}

fn analysis_file<'a>(
    items: &Items<'a>,
    declaration: &rue_compiler::unstable::ResolvedDeclaration,
) -> Option<&'a FileInfo> {
    items.analysis.file(declaration.location?.0)
}

/// The one expression that the body of `function`, which takes nothing, is.
fn only_value(function: SyntaxNode<'_>) -> Option<SyntaxNode<'_>> {
    if child_nodes(function).any(|child| child.kind() == SyntaxKind::Param) {
        return None;
    }
    let body = child_nodes(function).find(|child| child.kind() == SyntaxKind::Block)?;
    (child_nodes(body).count() == 1)
        .then(|| block_tail(body))
        .flatten()
}

/// The value a literal's text, with a `-` or without, is: one spelling for
/// every way to write a number.
pub(super) fn written_value(text: &str) -> Option<String> {
    let text = text.trim();
    if matches!(text, "true" | "false") {
        return Some(text.to_owned());
    }
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest.trim_start()),
        None => ("", text),
    };
    let digits = digits.replace('_', "").to_ascii_lowercase();
    let based = |prefix, base| {
        let digits = digits.strip_prefix(prefix)?;
        u128::from_str_radix(digits, base).ok()
    };
    let number = digits
        .parse::<u128>()
        .ok()
        .or_else(|| based("0x", 16))
        .or_else(|| based("0b", 2))
        .or_else(|| based("0o", 8));
    match number {
        Some(0) => Some("0".to_owned()),
        Some(number) => Some(format!("{sign}{number}")),
        None => (digits.starts_with(|c: char| c.is_ascii_digit()) && digits.contains('.'))
            .then(|| format!("{sign}{digits}")),
    }
}

/// A constant of the new type that the caller asked for.
pub(super) struct Wanted {
    pub(super) value: String,
    pub(super) name: String,
    pub(super) wrapped: usize,
    pub(super) compared: usize,
}

/// `constants`: each value's name.
pub(super) fn wanted(arguments: &Map<String, Value>, ty: &str) -> Result<Vec<Wanted>, Refusal> {
    let bad = |message: String| Refusal::new("bad-arguments", message);
    let mut wanted: Vec<Wanted> = Vec::new();
    let given = arguments.get("constants").and_then(Value::as_object);
    for (written, name) in given.into_iter().flatten() {
        let Some(name) = name.as_str() else {
            return Err(bad(format!(
                "constants: the value {written} is given {name}, which is no name; each value is given the name of its constant, a string, as in {{\"{written}\": \"NONE\"}}"
            )));
        };
        let value = written_value(written)
            .filter(|value| match ty {
                "bool" => matches!(value.as_str(), "true" | "false"),
                "f32" | "f64" => value.starts_with(|c: char| c == '-' || c.is_ascii_digit()),
                _ => value.parse::<i128>().is_ok(),
            })
            .ok_or_else(|| {
                bad(format!(
                    "constants: `{written}` is not a {ty}; each key is a value and what it holds is its name, as in {{\"0\": \"NONE\"}}"
                ))
            })?;
        if !valid_identifier(name) || matches!(name, "Self" | "self") {
            return Err(Refusal::new(
                "bad-name",
                format!("constants: `{name}` is not an identifier"),
            ));
        }
        if let Some(other) = wanted
            .iter()
            .find(|other| other.value == value || other.name == name)
        {
            return Err(bad(format!(
                "constants: `{}` and `{name}` are given the same name or the same value",
                other.name
            )));
        }
        wanted.push(Wanted {
            value,
            name: name.to_owned(),
            wrapped: 0,
            compared: 0,
        });
    }
    Ok(wanted)
}

/// Where one value, which has no name in the new type, is written.
#[derive(Default)]
pub(super) struct Repeat {
    pub(super) wrapped: usize,
    pub(super) compared: usize,
    /// What already names it, and at how many of those places.
    pub(super) by: BTreeMap<String, usize>,
}

/// What to pass to name the values that are wrapped over and over.
pub(super) fn advice(
    items: &Items<'_>,
    home: &str,
    type_name: &str,
    ty: &str,
    repeats: &BTreeMap<String, Repeat>,
) -> Vec<String> {
    const OFTEN: usize = 3;
    const SHOWN: usize = 3;
    let mut often = repeats
        .iter()
        .filter(|(_, repeat)| repeat.wrapped >= OFTEN)
        .collect::<Vec<_>>();
    often.sort_by_key(|(_, repeat)| std::cmp::Reverse(repeat.wrapped + repeat.compared));
    often
        .into_iter()
        .take(SHOWN)
        .map(|(value, repeat)| {
            // A name that only a few of the places use, or that no place
            // does, may hold the value for another reason: many things are 0.
            let places = repeat.wrapped + repeat.compared;
            let mut by = repeat.by.iter().max_by_key(|(_, uses)| **uses);
            by = by.filter(|(_, uses)| **uses * 2 >= places);
            let mut by = by.map(|(handle, _)| handle.clone());
            if by.is_none() && stands_for_none(ty, value) {
                let found = named(items, value);
                by = found.first().filter(|_| found.len() == 1).cloned();
            }
            let compared = match repeat.compared {
                0 => String::new(),
                count => format!(" and compared at {count}"),
            };
            let already = match &by {
                Some(handle) => format!(" ({handle} holds that value now)"),
                None => String::new(),
            };
            let known = by
                .as_ref()
                .and_then(|handle| handle.rsplit("::").next())
                .filter(|name| items.get(home, name).is_none());
            let name = known.map_or_else(|| suggested(type_name, ty, value), str::to_owned);
            format!(
                "{value} is wrapped at {} sites{compared}{already}; pass constants: {{\"{value}\": \"{name}\"}} to declare it once and use its name there",
                repeat.wrapped
            )
        })
        .collect()
}

/// A constant that is only there for want of a value of the new type.
pub(super) struct StandIn {
    pub(super) value: String,
    /// Where it is, and its text.
    pub(super) label: String,
}

/// How to write one name for "none" where other constants stand in for it.
pub(super) fn fallback_advice(
    type_name: &str,
    ty: &str,
    named: &[Wanted],
    found: &[StandIn],
) -> Option<String> {
    const SHOWN: usize = 5;
    if matches!(ty, "bool" | "f32" | "f64") {
        return None;
    }
    let none = named
        .iter()
        .find(|constant| stands_for_none(ty, &constant.value));
    let (constants, name, value) = match none {
        Some(constant) => (String::new(), constant.name.clone(), constant.value.clone()),
        None => {
            let value = largest(ty);
            let name = suggested(type_name, ty, &value);
            (
                format!("constants: {{\"{value}\": \"{name}\"}} and "),
                name,
                value,
            )
        }
    };
    let overflows = match value == largest(ty) && !value.starts_with('-') {
        true => ", so adding to it overflows",
        false => "",
    };
    let sites = found.iter().take(SHOWN).map(|one| one.label.as_str());
    let sites = sites.collect::<Vec<_>>().join(", ");
    let more = match found.len().saturating_sub(SHOWN) {
        0 => String::new(),
        more => format!(" and {more} more"),
    };
    Some(format!(
        "{} only where there is no {type_name}, as the default of get_or or the other arm of an if: {sites}{more}; pass {constants}fallback: \"{name}\" to write that instead, which changes what is found there: arithmetic on those values sees {value}{overflows}",
        match found.len() {
            1 => "a constant is wrapped".to_owned(),
            count => format!("{count} constants are wrapped"),
        }
    ))
}

/// `model.rue::NONE`.
pub(super) fn place(
    items: &Items<'_>,
    declaration: &rue_compiler::unstable::ResolvedDeclaration,
) -> Option<String> {
    let path = &analysis_file(items, declaration)?.path;
    let file = path.rsplit('/').next().unwrap_or(path);
    Some(format!("{file}::{}", declaration.id.name))
}

/// The constants and functions of the program that hold `value`.
fn named(items: &Items<'_>, value: &str) -> BTreeSet<String> {
    let declarations = items.analysis.resolved.declarations.iter();
    declarations
        .filter(|declaration| declaration.id.owner.is_none())
        .filter_map(|declaration| {
            let info = analysis_file(items, declaration).filter(|info| info.editable)?;
            let node = items.node(declaration)?;
            let written = match declaration.id.kind {
                "const" => child_nodes(node).last(),
                "function" => only_value(node),
                _ => None,
            }?;
            let found = known(items, info, written, STEPS)?;
            (found.value == value).then(|| place(items, declaration))?
        })
        .collect()
}

/// How many names are followed to a value.
pub(super) const STEPS: usize = 8;

/// Whether `value` is one that a program uses for no value: -1, or the
/// largest there is.
pub(super) fn stands_for_none(ty: &str, value: &str) -> bool {
    value == "-1" || value == largest(ty)
}

/// The value of `ty` that stands for none: the largest, or -1.
fn largest(ty: &str) -> String {
    match ty {
        "u8" => u8::MAX.to_string(),
        "u16" => u16::MAX.to_string(),
        "u32" => u32::MAX.to_string(),
        signed if signed.starts_with('i') => "-1".to_owned(),
        _ => u64::MAX.to_string(),
    }
}

/// `NO_STR_ID` for the value that stands for none, else `STR_ID_7`.
fn suggested(type_name: &str, ty: &str, value: &str) -> String {
    let mut upper = String::new();
    let mut lower_before = false;
    for c in type_name.chars() {
        if c.is_uppercase() && lower_before {
            upper.push('_');
        }
        lower_before = c.is_lowercase() || c.is_ascii_digit();
        upper.extend(c.to_uppercase());
    }
    if stands_for_none(ty, value) {
        return format!("NO_{upper}");
    }
    let tail = value.replace('-', "MINUS_").replace('.', "_");
    format!("{upper}_{}", tail.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_spelling_for_each_value() {
        for (text, value) in [
            ("18_446_744_073_709_551_615", "18446744073709551615"),
            ("0xFFFF_FFFF_FFFF_FFFF", "18446744073709551615"),
            ("0b101", "5"),
            ("007", "7"),
            ("- 1", "-1"),
            ("-0", "0"),
            ("true", "true"),
            ("1.5", "1.5"),
        ] {
            assert_eq!(written_value(text).as_deref(), Some(value), "{text}");
        }
        for text in ["", "-", "x", "!0", "!true", "\"a\"", "0xg", "1 + 2"] {
            assert_eq!(written_value(text), None, "{text}");
        }
    }

    #[test]
    fn a_name_for_a_value_that_has_none() {
        assert_eq!(
            suggested("StrId", "u64", "18446744073709551615"),
            "NO_STR_ID"
        );
        assert_eq!(suggested("Port", "u16", "65535"), "NO_PORT");
        assert_eq!(suggested("Port", "u32", "65535"), "PORT_65535");
        assert_eq!(suggested("Level", "i32", "-7"), "LEVEL_MINUS_7");
    }
}
