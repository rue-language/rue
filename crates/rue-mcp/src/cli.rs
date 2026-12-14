//! Command-line modes: drive every program-aware tool from a shell.
//!
//! `rue-tool call <tool> --flag value ...` runs one tool, `rue-tool script`
//! runs a JSON Lines script of tool calls atomically, and `tools`, `help`
//! and `primer` print what the MCP server would. The flags come from the
//! same tool table and argument schemas the server validates against, and
//! each call goes through the server's own dispatch, so the two surfaces
//! cannot drift apart. With no mode, `rue-mcp` stays the MCP server.

use crate::{PRIMER, RequestControl, RequestPhase, RequestState, call_tool, detailed_tools};
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Exit statuses: the tool ran, the tool refused, or the command was wrong.
const OK: i32 = 0;
const REFUSED: i32 = 1;
const USAGE: i32 = 2;

/// Steps a script result lists; the rest are counted.
const SHOWN_STEPS: usize = 50;

/// Files a script result names; the rest are counted.
const SHOWN_FILES: usize = 50;

/// New diagnostics a script result lists; the rest are counted.
const SHOWN_DIAGNOSTICS: usize = 20;

/// The largest script accepted, in bytes.
const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;

const USAGE_TEXT: &str = "usage: rue-tool call <tool> [--root R] [--key value ...] [--json '{...}' | --json -] [--commit]
       rue-tool <tool> ...            (the same as call; <tool> --help for its flags)
       rue-tool script [FILE|-] [--root R] [--commit]
       rue-tool tools | help <tool> | primer
A script runs every tool but compile, on a private copy of the program,
and writes the files it changed only if every step succeeds and --commit
is given.";

/// Set once a command-line mode runs: the server's own options, such as
/// `--surface`, then mean nothing.
static ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) fn active() -> bool {
    ACTIVE.load(Ordering::SeqCst)
}

/// Run a command-line mode, or return None when the arguments ask for the
/// MCP server: no arguments, or only server options such as `--surface`.
pub(crate) fn run(arguments: Vec<OsString>) -> Option<i32> {
    let program = arguments
        .first()
        .and_then(|program| Path::new(program).file_name())
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned();
    let rest = &arguments[arguments.len().min(1)..];
    let as_tool = Path::new(&program)
        .file_stem()
        .is_some_and(|stem| stem == "rue-tool");
    let first = rest.first().map(|first| first.to_str());
    let mode = match first {
        None if as_tool => return Some(usage("a mode is needed")),
        None => return None,
        Some(None) => return Some(usage("arguments must be UTF-8")),
        Some(Some(first)) => first.to_owned(),
    };
    // The server's own options leave it a server.
    if !as_tool && mode.starts_with("--") {
        return None;
    }
    ACTIVE.store(true, Ordering::SeqCst);
    let mut strings = Vec::new();
    for argument in &rest[1..] {
        match argument.to_str() {
            Some(text) => strings.push(text.to_owned()),
            None => return Some(usage("arguments must be UTF-8")),
        }
    }
    Some(match mode.as_str() {
        "call" => match strings.split_first() {
            Some((tool, flags)) => call(tool, flags),
            None => usage("call needs a tool name"),
        },
        "script" => script(&strings),
        "tools" if strings.is_empty() => tools(),
        "help" => match strings.as_slice() {
            [tool] => help(tool),
            _ => usage("help needs one tool name"),
        },
        "primer" if strings.is_empty() => {
            print!("{PRIMER}");
            OK
        }
        "-h" | "--help" => {
            println!("{USAGE_TEXT}");
            OK
        }
        tool if tool_names().iter().any(|name| name == tool) => call(tool, &strings),
        other => usage(&format!("unknown mode or tool `{other}`")),
    })
}

fn usage(message: &str) -> i32 {
    eprintln!("rue-tool: {message}\n{USAGE_TEXT}");
    USAGE
}

fn tool_names() -> Vec<String> {
    detailed_tools()["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect()
}

/// The schema of one tool's arguments, as the server validates them.
fn schema(tool: &str) -> Option<Value> {
    detailed_tools()["tools"]
        .as_array()?
        .iter()
        .find(|entry| entry["name"] == tool)
        .map(|entry| entry["inputSchema"].clone())
}

/// `new-name` names the argument `newName`.
fn camel(flag: &str) -> String {
    let mut out = String::new();
    let mut upper = false;
    for c in flag.chars() {
        if c == '-' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

/// A flag's text as the value its schema asks for. A value that does not
/// parse stays a string, so the server's validation refuses it with the
/// same message an MCP client gets.
fn typed(property: &Value, text: &str) -> Value {
    match property.get("type").and_then(Value::as_str) {
        Some("string") => json!(text),
        Some("integer") => text
            .parse::<i64>()
            .map(|number| json!(number))
            .unwrap_or_else(|_| json!(text)),
        Some("boolean") => match text {
            "true" => json!(true),
            "false" => json!(false),
            _ => json!(text),
        },
        _ if property.get("enum").is_some() => json!(text),
        // Objects, alternatives and untyped values are written as JSON.
        _ => serde_json::from_str(text).unwrap_or_else(|_| json!(text)),
    }
}

/// The argument object for `tool` from command-line flags.
fn arguments(tool: &str, flags: &[String]) -> Result<Map<String, Value>, String> {
    let schema = schema(tool).ok_or_else(|| format!("no tool named `{tool}`"))?;
    let properties = schema["properties"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    let mut out = Map::new();
    let mut index = 0;
    while index < flags.len() {
        let flag = &flags[index];
        index += 1;
        let Some(body) = flag.strip_prefix("--") else {
            return Err(format!(
                "unexpected argument `{flag}`; flags are --name value"
            ));
        };
        if body.is_empty() {
            return Err("an empty flag `--`".to_owned());
        }
        let (name, inline) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value.to_owned())),
            None => (body, None),
        };
        if name == "json" {
            let text = match inline {
                Some(text) => text,
                None => {
                    let next = flags.get(index).ok_or("--json needs a value")?;
                    index += 1;
                    next.clone()
                }
            };
            let text = if text == "-" {
                let mut buffer = String::new();
                std::io::stdin()
                    .take(MAX_SCRIPT_BYTES as u64 + 1)
                    .read_to_string(&mut buffer)
                    .map_err(|error| format!("reading --json from stdin: {error}"))?;
                buffer
            } else {
                text
            };
            match serde_json::from_str::<Value>(&text) {
                Ok(Value::Object(object)) => out.extend(object),
                Ok(_) => return Err("--json must be a JSON object".to_owned()),
                Err(error) => return Err(format!("--json is not JSON: {error}")),
            }
            continue;
        }
        let key = camel(name);
        let property = properties.get(&key).cloned().unwrap_or(Value::Null);
        let boolean = property.get("type").and_then(Value::as_str) == Some("boolean");
        let text = match inline {
            Some(text) => text,
            // A boolean flag alone is true.
            None if boolean => "true".to_owned(),
            None => {
                let next = flags
                    .get(index)
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                index += 1;
                next.clone()
            }
        };
        if property.get("type").and_then(Value::as_str) == Some("array") {
            let item = typed(&property["items"], &text);
            match out.entry(key).or_insert_with(|| json!([])) {
                Value::Array(items) => items.push(item),
                _ => return Err(format!("--{name} is given both as a list and as a value")),
            }
        } else if out.insert(key, typed(&property, &text)).is_some() {
            return Err(format!("--{name} is given twice"));
        }
    }
    Ok(out)
}

/// Run one tool through the server's dispatch: the tool result, or the
/// protocol error's message.
fn dispatch(tool: &str, arguments: Map<String, Value>) -> Result<Value, String> {
    let request = json!({
        "jsonrpc": "2.0",
        "id": "cli",
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments},
    });
    let control = Arc::new(RequestControl {
        state: Mutex::new(RequestState {
            child: None,
            phase: RequestPhase::Open,
        }),
    });
    let response = call_tool(&request, json!("cli"), &control, &AtomicBool::new(false));
    if let Some(error) = response.get("error") {
        return Err(error["message"].as_str().unwrap_or("error").to_owned());
    }
    // `call_tool` returns the tool result itself; the server wraps it.
    let result = response.get("result").unwrap_or(&response);
    let text = result["content"][0]["text"].as_str().unwrap_or("null");
    let mut value = serde_json::from_str::<Value>(text).unwrap_or_else(|_| json!(text));
    if result["isError"] == json!(true) && value.get("error").is_none() {
        value = json!({"error": value});
    }
    if result["isError"] == json!(true) {
        value["isError"] = json!(true);
    }
    Ok(value)
}

fn refused(value: &Value) -> bool {
    value.get("refused").is_some() || value.get("isError") == Some(&json!(true))
}

fn call(tool: &str, flags: &[String]) -> i32 {
    if matches!(flags, [flag] if flag == "--help" || flag == "-h") {
        return help(tool);
    }
    let arguments = match arguments(tool, flags) {
        Ok(arguments) => arguments,
        Err(message) => return usage(&message),
    };
    match dispatch(tool, arguments) {
        Ok(mut value) => {
            let status = if refused(&value) { REFUSED } else { OK };
            if let Some(object) = value.as_object_mut() {
                object.remove("isError");
            }
            println!("{}", serde_json::to_string(&value).unwrap_or_default());
            status
        }
        Err(message) => {
            eprintln!("rue-tool: {message}");
            USAGE
        }
    }
}

fn tools() -> i32 {
    match dispatch("help", Map::new()) {
        Ok(value) => {
            for (name, line) in value["tools"].as_object().into_iter().flatten() {
                println!("{name:<18} {}", line.as_str().unwrap_or_default());
            }
            OK
        }
        Err(message) => usage(&message),
    }
}

fn help(tool: &str) -> i32 {
    let mut arguments = Map::new();
    arguments.insert("tool".to_owned(), json!(tool));
    match dispatch("help", arguments) {
        Ok(value) if refused(&value) => {
            eprintln!("rue-tool: no tool named `{tool}`");
            USAGE
        }
        Ok(value) => {
            println!("{}", serde_json::to_string(&value).unwrap_or_default());
            OK
        }
        Err(message) => usage(&message),
    }
}

// --- Scripts -----------------------------------------------------------

/// Tools a script refuses: `compile` writes a binary outside the program.
const NOT_IN_SCRIPTS: &[&str] = &["compile"];

/// Arguments a script refuses: files the script's copy does not hold.
const NOT_IN_SCRIPT_ARGUMENTS: &[&str] = &["sourceManifest", "output"];

/// One script line: its tool and arguments.
struct Step {
    line: usize,
    tool: String,
    arguments: Map<String, Value>,
}

fn parse_script(text: &str, root: Option<&str>) -> Result<Vec<Step>, String> {
    let names = tool_names();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut steps = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let number = index + 1;
        let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(trimmed) else {
            return Err(format!("line {number}: each step is one JSON object"));
        };
        let Some(Value::String(tool)) = object.remove("tool") else {
            return Err(format!("line {number}: the step needs \"tool\""));
        };
        if !names.contains(&tool) {
            return Err(format!("line {number}: no tool named `{tool}`"));
        }
        if NOT_IN_SCRIPTS.contains(&tool.as_str()) {
            return Err(format!(
                "line {number}: `{tool}` writes outside the program, so a script cannot run it; run it after the script"
            ));
        }
        if object.contains_key("commit") {
            return Err(format!(
                "line {number}: a step cannot commit; the script commits as a whole with --commit"
            ));
        }
        if let Some(key) = NOT_IN_SCRIPT_ARGUMENTS
            .iter()
            .find(|key| object.contains_key(**key))
        {
            return Err(format!("line {number}: a script cannot pass `{key}`"));
        }
        if let Some(root) = root {
            object
                .entry("root".to_owned())
                .or_insert_with(|| json!(root));
        }
        steps.push(Step {
            line: number,
            tool,
            arguments: object,
        });
    }
    if steps.is_empty() {
        return Err("the script has no steps".to_owned());
    }
    Ok(steps)
}

/// The fields of a step's result a script reports: counts and notes, not
/// the bounded lists each tool already prints when called alone.
fn summary(value: &Value) -> Value {
    const KEPT: &[&str] = &[
        "refused",
        "message",
        "files",
        "edits",
        "retyped",
        "matches",
        "count",
        "moreFiles",
        "behaviourChanged",
        "error",
    ];
    let mut out = Map::new();
    for key in KEPT {
        if let Some(field) = value.get(*key) {
            let field = match (*key, field) {
                ("moreFiles", files) => json!(files["count"]),
                // `find` lists its matches; the count stands for them.
                ("matches", matches) if !matches.is_number() => continue,
                _ => field.clone(),
            };
            out.insert((*key).to_owned(), field);
        }
    }
    let diagnostics = new_diagnostics(value);
    if !diagnostics.is_empty() {
        out.insert("newDiagnostics".to_owned(), json!(diagnostics.len()));
    }
    Value::Object(out)
}

/// A step's new diagnostics, from its result or its refusal.
fn new_diagnostics(value: &Value) -> Vec<Value> {
    [&value["newDiagnostics"], &value["detail"]["newDiagnostics"]]
        .into_iter()
        .find_map(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// The program copied into a private directory. Its files sit where they
/// sit around the working directory, and the script runs inside the copy,
/// so every path a step names or reports is spelled as in the real tree.
/// Nothing is written to the real tree until the whole script commits.
struct Copy {
    _directory: tempfile::TempDir,
    /// The directory, holding the working directory and every source, that
    /// the copy reproduces.
    anchor: PathBuf,
    /// The anchor's place in the copy.
    mirror: PathBuf,
    /// The working directory in the copy.
    working: PathBuf,
    /// Each source: its real path, its copy's path, and its bytes as copied.
    files: Vec<(PathBuf, PathBuf, Vec<u8>)>,
}

fn io_refusal(error: impl std::fmt::Display) -> Value {
    json!({"refused": "io", "message": error.to_string()})
}

fn copy_program(root: &str, cwd: &Path) -> Result<Copy, Value> {
    let sources = crate::semantic::program_sources(root).map_err(|refusal| refusal.into_value())?;
    let mut anchor = std::fs::canonicalize(cwd).map_err(io_refusal)?;
    for source in &sources {
        while !source.starts_with(&anchor) {
            anchor = anchor
                .parent()
                .ok_or_else(|| {
                    io_refusal("no directory holds both the working directory and the program")
                })?
                .to_path_buf();
        }
    }
    let directory = tempfile::tempdir().map_err(io_refusal)?;
    let mirror = std::fs::canonicalize(directory.path())
        .map_err(io_refusal)?
        .join("tree");
    let mut files = Vec::new();
    for source in sources {
        let copied = mirror.join(source.strip_prefix(&anchor).unwrap_or(&source));
        if let Some(parent) = copied.parent() {
            std::fs::create_dir_all(parent).map_err(io_refusal)?;
        }
        let bytes = std::fs::read(&source).map_err(io_refusal)?;
        std::fs::write(&copied, &bytes).map_err(io_refusal)?;
        files.push((source, copied, bytes));
    }
    let working = mirror.join(
        std::fs::canonicalize(cwd)
            .map_err(io_refusal)?
            .strip_prefix(&anchor)
            .unwrap_or(Path::new("")),
    );
    std::fs::create_dir_all(&working).map_err(io_refusal)?;
    Ok(Copy {
        _directory: directory,
        anchor,
        mirror,
        working,
        files,
    })
}

impl Copy {
    /// An absolute path argument under the anchor, as the copy's path.
    fn inward(&self, value: &mut Value) {
        match value {
            Value::String(text) if Path::new(text.as_str()).is_absolute() => {
                let path =
                    std::fs::canonicalize(text.as_str()).unwrap_or_else(|_| PathBuf::from(&*text));
                if let Ok(relative) = path.strip_prefix(&self.anchor) {
                    *text = self.mirror.join(relative).to_string_lossy().into_owned();
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.inward(item)),
            _ => {}
        }
    }

    /// Text that names the copy's files, naming the real ones instead.
    fn outward(&self, text: &str) -> String {
        let mut anchor = self.anchor.to_string_lossy().into_owned();
        if !anchor.ends_with('/') {
            anchor.push('/');
        }
        text.replace(&format!("{}/", self.mirror.to_string_lossy()), &anchor)
    }

    /// The real files the script changed, with their new bytes.
    fn changed(&self) -> Result<Vec<(&Path, Vec<u8>)>, Value> {
        let mut changed = Vec::new();
        for (real, copied, before) in &self.files {
            let now = std::fs::read(copied).map_err(io_refusal)?;
            if now != *before {
                changed.push((real.as_path(), now));
            }
        }
        Ok(changed)
    }

    /// Sources whose real file no longer holds what the script copied.
    fn stale(&self) -> Vec<String> {
        self.files
            .iter()
            .filter(|(real, _, before)| std::fs::read(real).ok().as_ref() != Some(before))
            .map(|(real, _, _)| crate::semantic::display_path(real))
            .collect()
    }

    /// Write the changed files to the real tree: refused, writing nothing, if
    /// any source changed on disk since the script copied it. Every new file
    /// is prepared before the first rename, so an interruption can only
    /// fall between renames, each of which replaces one file whole.
    fn commit(&self, root_dir: &Path) -> Result<Vec<String>, Value> {
        let changed = self.changed()?;
        let stale = |stale: Vec<String>| {
            json!({
                "refused": "stale",
                "message": "files changed on disk while the script ran; nothing was written",
                "detail": {"count": stale.len(), "files": stale.iter().take(SHOWN_FILES).collect::<Vec<_>>()},
            })
        };
        let before = self.stale();
        if !before.is_empty() {
            return Err(stale(before));
        }
        let std_root =
            std::env::var_os("RUE_STD_PATH").and_then(|path| std::fs::canonicalize(path).ok());
        if let Some((real, _)) = changed.iter().find(|(real, _)| {
            !real.starts_with(root_dir)
                || std_root.as_ref().is_some_and(|std| real.starts_with(std))
        }) {
            return Err(json!({
                "refused": "outside-project",
                "message": "the script would change a file outside the root's directory or in the standard library; nothing was written",
                "detail": {"path": crate::semantic::display_path(real)},
            }));
        }
        let mut prepared = Vec::new();
        for (real, bytes) in &changed {
            prepared.push((
                *real,
                crate::edits::prepare_replacement(real, bytes)
                    .map_err(|error| io_refusal(format!("{}: {error}", real.display())))?,
            ));
        }
        let after = self.stale();
        if !after.is_empty() {
            return Err(stale(after));
        }
        let mut written = Vec::new();
        let total = prepared.len();
        for (real, temporary) in prepared {
            if let Err(error) = temporary.persist(real) {
                return Err(json!({
                    "refused": "io",
                    "message": format!("{}: {}; {} of {total} files were written", real.display(), error.error, written.len()),
                    "detail": {"written": written.iter().take(SHOWN_FILES).collect::<Vec<_>>()},
                }));
            }
            written.push(crate::semantic::display_path(real));
        }
        Ok(written)
    }
}

fn script(flags: &[String]) -> i32 {
    let started = Instant::now();
    let mut source: Option<String> = None;
    let mut root: Option<String> = None;
    let mut commit = false;
    let mut index = 0;
    while index < flags.len() {
        let flag = flags[index].as_str();
        index += 1;
        match flag {
            "--commit" => commit = true,
            "--root" => match flags.get(index) {
                Some(value) => {
                    root = Some(value.clone());
                    index += 1;
                }
                None => return usage("--root needs a value"),
            },
            "--help" | "-h" => {
                println!("{USAGE_TEXT}");
                return OK;
            }
            _ if flag.starts_with("--root=") => root = Some(flag["--root=".len()..].to_owned()),
            _ if flag.starts_with("--") => return usage(&format!("unknown script flag `{flag}`")),
            _ if source.is_none() => source = Some(flag.to_owned()),
            _ => return usage("script takes one file"),
        }
    }
    let mut text = Vec::new();
    let read = match source.as_deref() {
        None | Some("-") => std::io::stdin()
            .take(MAX_SCRIPT_BYTES as u64 + 1)
            .read_to_end(&mut text),
        Some(path) => std::fs::File::open(path).and_then(|file| {
            file.take(MAX_SCRIPT_BYTES as u64 + 1)
                .read_to_end(&mut text)
        }),
    };
    if let Err(error) = read {
        return usage(&format!("reading the script: {error}"));
    }
    if text.len() > MAX_SCRIPT_BYTES {
        return usage(&format!("the script exceeds {MAX_SCRIPT_BYTES} bytes"));
    }
    let Ok(text) = String::from_utf8(text) else {
        return usage("the script must be UTF-8");
    };
    let mut steps = match parse_script(&text, root.as_deref()) {
        Ok(steps) => steps,
        Err(message) => return usage(&message),
    };
    // One program per script: every step works on the same root.
    let roots = steps
        .iter()
        .filter_map(|step| step.arguments.get("root").and_then(Value::as_str))
        .collect::<std::collections::BTreeSet<_>>();
    let root = match roots.into_iter().collect::<Vec<_>>().as_slice() {
        [root] => (*root).to_owned(),
        [] => return usage("give the program's root with --root or in the steps"),
        _ => return usage("every step must use the same root"),
    };
    if steps
        .iter()
        .any(|step| step.arguments.get("root").is_none())
    {
        return usage("give the program's root with --root or in every step");
    }
    let report = |value: &Value| {
        println!("{}", serde_json::to_string(value).unwrap_or_default());
        REFUSED
    };
    let Ok(cwd) = std::env::current_dir() else {
        return usage("the working directory is unreadable");
    };
    let root_path = match std::fs::canonicalize(&root) {
        Ok(path) => path,
        Err(error) => return report(&io_refusal(format!("{root}: {error}"))),
    };
    let root_dir = root_path
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let copy = match copy_program(&root, &cwd) {
        Ok(copy) => copy,
        Err(refusal) => return report(&refusal),
    };
    let copied_root = copy
        .mirror
        .join(root_path.strip_prefix(&copy.anchor).unwrap_or(&root_path))
        .to_string_lossy()
        .into_owned();
    for step in &mut steps {
        step.arguments.insert("root".to_owned(), json!(copied_root));
        for (key, value) in step.arguments.iter_mut() {
            if key != "root" {
                copy.inward(value);
            }
        }
    }
    // A relative standard-library path must survive the change of directory.
    if let Some(std_path) = std::env::var_os("RUE_STD_PATH")
        && Path::new(&std_path).is_relative()
    {
        // SAFETY: the command line is single-threaded until a tool runs.
        unsafe { std::env::set_var("RUE_STD_PATH", cwd.join(std_path)) };
    }
    if let Err(error) = std::env::set_current_dir(&copy.working) {
        return report(&io_refusal(error));
    }
    crate::edits::check_in_place(true);

    // Each editing step commits to the copy, so the next one sees its
    // edits; its own check compares the diagnostics with the state before
    // it, so a script whose steps all pass adds none to the start's.
    let mut reports = Vec::new();
    let mut failed: Option<usize> = None;
    let mut failed_diagnostics = Vec::new();
    let mut behaviour: Vec<String> = Vec::new();
    let mut changed_behaviour = false;
    for (position, step) in steps.iter().enumerate() {
        let mut arguments = step.arguments.clone();
        // The editing tools take commit; the others only read.
        if schema(&step.tool).is_some_and(|schema| schema["properties"].get("commit").is_some()) {
            arguments.insert("commit".to_owned(), json!(true));
        }
        let step_started = Instant::now();
        let outcome = dispatch(&step.tool, arguments);
        let step_ms = step_started.elapsed().as_millis();
        let (ok, report) = match &outcome {
            Ok(value) if !refused(value) && new_diagnostics(value).is_empty() => {
                (true, json!({"summary": summary(value)}))
            }
            Ok(value) => {
                failed_diagnostics = new_diagnostics(value);
                (false, json!({"refusal": summary(value)}))
            }
            Err(message) => (
                false,
                json!({"refusal": {"refused": "bad-arguments", "message": message}}),
            ),
        };
        if let Ok(value) = &outcome {
            for note in value["behaviour"].as_array().into_iter().flatten() {
                if let Some(note) = note.as_str()
                    && !behaviour.iter().any(|known| known == note)
                {
                    behaviour.push(note.to_owned());
                }
            }
            changed_behaviour |= value["behaviourChanged"] == json!(true);
        }
        let mut entry = json!({"step": position, "line": step.line, "tool": step.tool, "ok": ok, "ms": step_ms});
        if let (Some(entry), Some(report)) = (entry.as_object_mut(), report.as_object()) {
            entry.extend(report.clone());
        }
        reports.push(entry);
        if !ok {
            failed = Some(position);
            break;
        }
    }
    crate::edits::check_in_place(false);
    let _ = std::env::set_current_dir(&cwd);

    let changed = match copy.changed() {
        // A failed script changes nothing.
        Ok(_) if failed.is_some() => Vec::new(),
        Ok(changed) => {
            let mut names = changed
                .iter()
                .map(|(real, _)| crate::semantic::display_path(real))
                .collect::<Vec<_>>();
            names.sort();
            names
        }
        Err(refusal) => return report(&refusal),
    };
    let succeeded = failed.is_none();
    let mut commit_refusal = None;
    if succeeded && commit {
        if let Err(refusal) = copy.commit(&root_dir) {
            commit_refusal = Some(refusal);
        }
    }
    let committed = succeeded && commit && commit_refusal.is_none();

    // A behaviour change is listed first.
    behaviour.sort_by_key(|note| !note.starts_with("BEHAVIOUR CHANGE"));
    let step_count = reports.len();
    reports.truncate(SHOWN_STEPS);
    let mut result = json!({
        "ok": committed || (succeeded && !commit),
        "committed": committed,
        "steps": reports,
        "failedStep": failed,
        "files": {
            "count": changed.len(),
            "names": changed.iter().take(SHOWN_FILES).collect::<Vec<_>>(),
        },
        "newDiagnostics": failed_diagnostics.iter().take(SHOWN_DIAGNOSTICS).collect::<Vec<_>>(),
        "time": {"ms": started.elapsed().as_millis()},
    });
    if changed_behaviour {
        result["behaviourChanged"] = json!(true);
    }
    if !behaviour.is_empty() {
        result["behaviour"] = json!(behaviour);
    }
    if step_count > SHOWN_STEPS {
        result["moreSteps"] = json!(step_count - SHOWN_STEPS);
    }
    if failed_diagnostics.len() > SHOWN_DIAGNOSTICS {
        result["moreDiagnostics"] = json!(failed_diagnostics.len() - SHOWN_DIAGNOSTICS);
    }
    result["message"] = json!(match (&commit_refusal, failed, commit) {
        (Some(_), _, _) => "every step succeeded, but the commit was refused",
        (None, Some(_), _) => "a step failed; nothing was written",
        (None, None, false) =>
            "dry run: every step succeeded and nothing was written; run again with --commit to write",
        (None, None, true) => "every step succeeded and the changed files were written",
    });
    if let Some(refusal) = commit_refusal {
        result["commit"] = refusal;
    }
    let text = copy.outward(&serde_json::to_string(&result).unwrap_or_default());
    println!("{text}");
    if result["ok"] == json!(true) {
        OK
    } else {
        REFUSED
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_writes_nothing_outside_the_root_directory() {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let (app, other) = (base.join("app"), base.join("other"));
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let outside = other.join("x.rue");
        std::fs::write(&outside, "x").unwrap();
        let copied = tempfile::tempdir().unwrap();
        let mirror = std::fs::canonicalize(copied.path()).unwrap();
        let copy_of_outside = mirror.join("other/x.rue");
        std::fs::create_dir_all(copy_of_outside.parent().unwrap()).unwrap();
        std::fs::write(&copy_of_outside, "changed").unwrap();
        let copy = Copy {
            _directory: copied,
            anchor: base.clone(),
            mirror: mirror.clone(),
            working: mirror,
            files: vec![(outside.clone(), copy_of_outside, b"x".to_vec())],
        };
        let refusal = copy.commit(&app).unwrap_err();
        assert_eq!(refusal["refused"], "outside-project");
        assert_eq!(std::fs::read(&outside).unwrap(), b"x");
    }

    #[test]
    fn flags_follow_the_schema() {
        let flags = [
            "--root",
            "main.rue",
            "--new-name",
            "b",
            "--name=a",
            "--commit",
        ]
        .map(str::to_owned);
        let parsed = arguments("rename", &flags).unwrap();
        assert_eq!(parsed["newName"], "b");
        assert_eq!(parsed["name"], "a");
        assert_eq!(parsed["commit"], true);
        let flags = [
            "--root",
            "m.rue",
            "--exclude",
            "a.rue",
            "--exclude",
            "b.rue",
        ]
        .map(str::to_owned);
        assert_eq!(
            arguments("rewrite", &flags).unwrap()["exclude"],
            json!(["a.rue", "b.rue"])
        );
        // Malformed input is a usage error, never a panic.
        for bad in [
            vec!["--"],
            vec!["--name"],
            vec!["loose"],
            vec!["--json", "[1]"],
            vec!["--json", "{"],
            vec!["--name", "a", "--name", "b"],
        ] {
            let bad = bad.into_iter().map(str::to_owned).collect::<Vec<_>>();
            assert!(arguments("rename", &bad).is_err(), "{bad:?}");
        }
        assert!(arguments("no-such-tool", &[]).is_err());
        let huge = ["--name".to_owned(), "x".repeat(1 << 20)];
        assert!(arguments("rename", &huge).is_ok());
    }
}
