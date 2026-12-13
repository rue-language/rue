//! Bind one leaf from the independent Rue producer to a checked function.
//! Re-encode from the *actual program's* IR before accepting any bytes.
//! No instruction, argument, extra effect or unreachable trailer is ignored.
//! Lean separately validates the canonical source and the function bytes.
use crate::ast::{Kind, Module};
use crate::ir::{Local, Op, Program};
use std::fs;

pub struct Kernel<'a> {
    pub name: &'a str,
    pub bytes: Vec<u8>,
}

fn reg(index: Local) -> Option<u8> {
    [7, 6, 2, 1].get(index).copied()
}

// Accepted trees have four word parameters, no calls, no memory effects,
// and a return on every leaf. Subtraction needs a checked no_panic function.
fn encode(ops: &[Op], out: &mut Vec<u8>) -> Option<()> {
    use Op::*;
    match ops {
        [Ret(x)] => out.extend([0x48, 0x89, 0xc0 + 8 * reg(*x)?, 0xc3]),
        [Lit(x, n), Ret(y)] if x == y => out.extend([0xb8, u8::try_from(*n).ok()?, 0, 0, 0, 0xc3]),
        [Bin(d, k, x, y), Ret(v)] if d == v && k == "-" => out.extend([
            0x48,
            0x89,
            0xc0 + 8 * reg(*x)?,
            0x48,
            0x29,
            0xc0 + 8 * reg(*y)?,
            0xc3,
        ]),
        [Bin(d, k, x, y), If(v, left, right)] if d == v => {
            let jcc = match k.as_str() {
                "<" => 0x73,
                "<=" => 0x77,
                ">" => 0x76,
                ">=" => 0x72,
                "==" => 0x75,
                "!=" => 0x74,
                _ => return None,
            };
            out.extend([0x48, 0x39, 0xc0 + reg(*x)? + 8 * reg(*y)?, jcc, 0]);
            let start = out.len();
            encode(left, out)?;
            out[start - 1] = i8::try_from(out.len() - start).ok()? as u8;
            encode(right, out)?;
        }
        _ => return None,
    }
    Some(())
}

pub fn bind<'a>(
    spec: &'a str,
    modules: &[Module],
    program: &Program,
) -> Result<Kernel<'a>, String> {
    let (name, path) = spec.split_once('=').ok_or("expected --kernel NAME=FILE")?;
    let f = program
        .functions
        .iter()
        .find(|f| f.name == name)
        .ok_or_else(|| format!("unknown kernel {name}"))?;
    let safe = modules
        .iter()
        .flat_map(|m| &m.decls)
        .any(|d| matches!(&d.kind,Kind::Fn(decl) if decl.name==name && decl.safe && !decl.bang));
    if !safe
        || f.params.len() != 4
        || f.params
            .iter()
            .enumerate()
            .any(|(i, (mode, id, ty))| *id != i || mode != "value" || ty != "u64")
        || f.result != "u64"
    {
        return Err("kernel requires four u64 values and a pure u64 no_panic result".into());
    }
    let mut expected = vec![];
    encode(&f.body, &mut expected).ok_or("kernel is outside the supported decision grammar")?;
    let bytes = fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    if bytes != expected {
        return Err(format!(
            "{path}: bytes differ from the checked body of {name}"
        ));
    }
    Ok(Kernel { name, bytes })
}
