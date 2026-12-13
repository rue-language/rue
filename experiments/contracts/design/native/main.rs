//! Standalone compiler for the experimental ownership dialect.
mod ast;
mod check;
mod elf;
mod ir;
mod json;
mod kernel;
mod parse;
mod runtime {
    include!(concat!(env!("RUE_RUNTIME"), "/runtime.rs"));
}
mod x64;

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
    process::ExitCode,
};

const USAGE:&str="usage: ruec check|plan|policy|build [--implicit] [--provide Cap=provider] [--kernel NAME=FILE] [-o OUTPUT] MODULE.ruex ...";

fn install(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // Never clobber a source or an existing executable. A partial write is
    // not executable, even if a device fills up while writing.
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    let result = file
        .write_all(bytes)
        .and_then(|()| file.set_permissions(fs::Permissions::from_mode(0o700)));
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn compile() -> Result<(), String> {
    let mut args = env::args().skip(1);
    let cmd = args.next().ok_or(USAGE)?;
    if cmd == "--help" {
        println!("{USAGE}");
        return Ok(());
    }
    let mut output = None;
    let mut binding = None;
    let mut providers = BTreeMap::new();
    let mut files = vec![];
    let mut explicit = true;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-o" if output.is_none() => output = Some(args.next().ok_or(USAGE)?),
            "--kernel" if cmd == "build" && binding.is_none() => {
                binding = Some(args.next().ok_or(USAGE)?)
            }
            "--provide" => {
                let spec = args.next().ok_or(USAGE)?;
                let (name, f) = spec.split_once('=').ok_or(USAGE)?;
                if name.is_empty()
                    || f.is_empty()
                    || providers.insert(name.to_string(), f.to_string()).is_some()
                {
                    return Err(format!("invalid or repeated provider {spec}"));
                }
            }
            "--implicit" if explicit => explicit = false,
            _ if arg.starts_with('-') => return Err(USAGE.into()),
            _ => files.push(arg),
        }
    }
    if files.is_empty()
        || (cmd == "build") != output.is_some()
        || !matches!(cmd.as_str(), "plan" | "check" | "policy" | "build")
    {
        return Err(USAGE.into());
    }
    let modules = files
        .iter()
        .map(|file| {
            let source = fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            parse::parse(file, &source)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (program, policy) = check::lower_with_policy(&modules, &providers, explicit)?;
    match cmd.as_str() {
        "build" => {
            let bound = binding
                .as_deref()
                .map(|spec| kernel::bind(spec, &modules, &program))
                .transpose()?;
            let entry = bound.as_ref().map_or(0, |k| k.bytes.len());
            let bytes = elf::image(&x64::emit(&program, bound.as_ref())?, entry)?;
            let path = output.unwrap();
            install(Path::new(&path), &bytes).map_err(|e| format!("{path}: {e}"))?;
        }
        "plan" => println!("{}", json::plan(&program)),
        "policy" => println!("{policy}"),
        "check" => println!(
            "checked {} modules and {} functions",
            modules.len(),
            program.functions.len()
        ),
        _ => unreachable!(),
    }
    Ok(())
}
fn main() -> ExitCode {
    match compile() {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("ruec: {message}");
            ExitCode::FAILURE
        }
    }
}
