//! Emit the review format directly. Never parse an externally supplied plan.
use crate::ir::{Block, Capability, Data, Local, Op, Program};
use std::fmt::Write;

pub fn quote(text: &str) -> String {
    let mut s = String::from("\"");
    for c in text.chars() {
        match c {
            '"' | '\\' => {
                s.push('\\');
                s.push(c)
            }
            '\0'..='\x1f' => write!(&mut s, "\\u{:04x}", c as u32).unwrap(),
            c => s.push(c),
        }
    }
    s.push('"');
    s
}

fn array(items: impl Iterator<Item = String>) -> String {
    format!("[{}]", items.collect::<Vec<_>>().join(","))
}

fn local(v: &Local) -> String {
    format!("\"v{v}\"")
}

fn optional(id: &Option<Local>) -> String {
    id.as_ref().map(local).unwrap_or_else(|| "null".to_string())
}

fn block(body: &Block) -> String {
    use Op::*;
    array(body.iter().map(|op| {
        let (tag, args) = match op {
            Lit(d, n) => ("lit", vec![local(d), n.to_string()]),
            New(d) => ("new", vec![local(d)]),
            Copy(d, x) => ("copy", vec![local(d), local(x)]),
            Move(d, x) => ("move", vec![local(d), local(x)]),
            Pack(d, xs) => ("pack", vec![local(d), array(xs.iter().map(local))]),
            Variant(d, tag, x) => ("variant", vec![local(d), tag.to_string(), optional(x)]),
            Case(x, arms) => (
                "case",
                vec![
                    local(x),
                    array(arms.iter().map(|a| {
                        format!("[{},{},{}]", a.tag, optional(&a.binder), block(&a.body))
                    })),
                ],
            ),
            Get(d, x, k) => ("get", vec![local(d), local(x), quote(k)]),
            Len(d, x) => ("len", vec![local(d), local(x)]),
            At(d, x, i) => ("at", vec![local(d), local(x), local(i)]),
            Remove(d, x, i) => ("remove", vec![local(d), local(x), local(i)]),
            Bin(d, k, x, y) => ("bin", vec![local(d), quote(k), local(x), local(y)]),
            Call(d, k, xs, cap) => {
                let mut args = vec![local(d), quote(k), array(xs.iter().map(local))];
                if let Some(name) = cap {
                    args.push(quote(name));
                }
                ("call", args)
            }
            Set(x, y) => ("set", vec![local(x), local(y)]),
            Push(x, y) => ("push", vec![local(x), local(y)]),
            Put(x, i, y) => ("put", vec![local(x), local(i), local(y)]),
            Out(x, cap) => ("out", vec![local(x), quote(cap)]),
            Drop(x) => ("drop", vec![local(x)]),
            Ret(x) => ("ret", vec![local(x)]),
            If(x, a, b) => ("if", vec![local(x), block(a), block(b)]),
            For(x, lo, hi, b) => ("for", vec![local(x), local(lo), local(hi), block(b)]),
            Scope(b) => ("scope", vec![block(b)]),
        };
        format!("[\"{tag}\",{}]", args.join(","))
    }))
}

/// Keep source contracts in both the executable plan and the policy report.
pub fn header(f: &crate::ir::Function) -> String {
    let grants = array(f.grants.iter().map(|t| quote(t)));
    format!(
        r#""name":{},"module":{},"public":{},"no_panic":{},"using":{grants}"#,
        quote(&f.name),
        quote(&f.module),
        f.public,
        f.no_panic
    )
}

pub fn plan(program: &Program) -> String {
    let types = array(program.types.iter().map(|ty| match ty {
        Data::Enum(e) => {
            let variants = array(e.variants.iter().map(|(name, ty)| {
                let payload = ty
                    .as_deref()
                    .map(quote)
                    .unwrap_or_else(|| "null".to_string());
                format!("[{},{payload}]", quote(name))
            }));
            format!(r#"{{"name":{},"variants":{}}}"#, quote(&e.name), variants)
        }
        Data::Record(r) => {
            let fields = array(
                r.fields
                    .iter()
                    .map(|(k, t)| format!("[{},{}]", quote(k), quote(t))),
            );
            let invariants = array(
                r.invariants
                    .iter()
                    .map(|(x, op, y)| format!("[{},{},{}]", quote(x), quote(op), quote(y))),
            );
            format!(
                r#"{{"name":{},"fields":{},"invariants":{}}}"#,
                quote(&r.name),
                fields,
                invariants
            )
        }
    }));
    let ranges = array(
        program
            .ranges
            .iter()
            .map(|(k, a, b)| format!("[{},{a},{b}]", quote(k))),
    );
    let capabilities = array(program.capabilities.iter().map(|cap| match cap {
        Capability::Output(name) => format!(r#"[{},"output",null]"#, quote(name)),
        Capability::Query(name, provider) => {
            let target = provider
                .as_deref()
                .map(quote)
                .unwrap_or_else(|| "null".into());
            format!(r#"[{},"query",{target}]"#, quote(name))
        }
    }));
    let functions = array(program.functions.iter().map(|f| {
        let params = array(
            f.params
                .iter()
                .map(|(m, x, t)| format!("[{},{},{}]", quote(m), local(x), quote(t))),
        );
        let locals = f
            .locals
            .iter()
            .enumerate()
            .map(|(i, t)| format!("{}:{}", local(&i), quote(t)))
            .collect::<Vec<_>>()
            .join(",");
        format!(
            r#"{{{},"params":{},"result":{},"locals":{{{}}},"body":{}}}"#,
            header(f),
            params,
            quote(&f.result),
            locals,
            block(&f.body)
        )
    }));
    format!(
        r#"{{"types":{types},"ranges":{ranges},"capabilities":{capabilities},"functions":{functions},"entry":"main"}}"#
    )
}

#[test]
fn retain_capabilities_only_at_uses() {
    let module = crate::parse::parse(
        "test",
        r#"
        module App;
        capability Fees { fn price(t:u64)->u64 }
        capability Logs { fn emit!(t:u64) }
        capability Unused { fn price(t:u64)->u64 }
        pub fn identity(t:u64)->u64 { return t; }
        pub fn main!(using fees:Fees, using log:Logs)->u64 {
            log.emit!(fees.price(identity(7)));
            return 0;
        }
        "#,
    )
    .unwrap();
    let providers = std::collections::BTreeMap::from([("Fees".into(), "identity".into())]);
    let (program, _) = crate::check::lower_with_policy(&[module], &providers, true).unwrap();
    let text = plan(&program);
    assert!(text.contains(
        r#""capabilities":[["Fees","query","identity"],["Logs","output",null],["Unused","query",null]]"#
    ));
    assert!(text.contains(
        r#"["call","v1","identity",["v0"]],["call","v2","identity",["v1"],"Fees"],["out","v2","Logs"]"#
    ));
}
