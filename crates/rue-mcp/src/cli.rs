//! Command-line modes: drive every program-aware tool from a shell.
//!
//! `rue-tool call <tool> --flag value ...` runs one tool, `rue-tool script`
//! runs a JSON Lines script of tool calls atomically, and `tools`, `help`
//! and `primer` print what the MCP server would. The flags come from the
//! same tool table and argument schemas the server validates against, and
//! each call goes through the server's own dispatch, so the two surfaces
//! cannot drift apart. With no mode, `rue-mcp` stays the MCP server.

use crate::batch::{self, SHOWN_STEPS};
use crate::{PRIMER, RequestControl, RequestPhase, RequestState, call_tool, detailed_tools};
use serde_json::{Map, Value, json};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Exit statuses: the tool ran, the tool refused, the command was wrong, or
/// the result could not be written to stdout (a full disk).
pub(crate) const OK: i32 = 0;
pub(crate) const REFUSED: i32 = 1;
pub(crate) const USAGE: i32 = 2;
const UNPRINTED: i32 = 3;

/// Files a script result names; the rest are counted.
const SHOWN_FILES: usize = 50;

/// New diagnostics a script result lists; the rest are counted.
pub(crate) const SHOWN_DIAGNOSTICS: usize = 20;

/// The largest script accepted, in bytes.
const MAX_SCRIPT_BYTES: usize = 4 * 1024 * 1024;

const USAGE_TEXT: &str = "usage: rue-tool call <tool> [--root R] [--key value ...] [--json '{...}' | --json -] [--commit]
       rue-tool <tool> ...            (the same as call; <tool> --help for its flags)
       rue-tool script [FILE|-] [--root R] [--commit] [--results]
       rue-tool run SCRIPT.rue --root R [--commit] [-- ARGS...]
       rue-tool tools | help <tool> | primer
A script runs every tool but compile and commit. One with an editing step
works on a private copy of the program, writes the files it changed only if
every step succeeds and --commit is given, and sums up each step, or with
--results gives its result. One that only reads gives every step's result.
`run` compiles a codemod written in Rue against the toolchain's `codemod`
module and runs it on a private copy of the program: a dry run, unless
--commit is given and the codemod exits 0. `rue-tool codemod-lib DIR`
writes that module out, to read or to vendor.";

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
        "run" => crate::codemod::run(&strings),
        "tools" if strings.is_empty() => tools(),
        "help" => match strings.as_slice() {
            [tool] => help(tool),
            _ => usage("help needs one tool name"),
        },
        "primer" if strings.is_empty() => print(PRIMER, OK),
        "codemod-lib" => crate::codemod::write_library(&strings),
        "-h" | "--help" => print_line(USAGE_TEXT, OK),
        tool if tool_names().iter().any(|name| name == tool) => call(tool, &strings),
        other => usage(&format!("unknown mode or tool `{other}`")),
    })
}

/// Print a result and return the exit status: `status`, also when the reader
/// has gone away, since what the tool did stands whether or not its result is
/// read. Never panics, as `println!` would.
pub(crate) fn print(text: &str, status: i32) -> i32 {
    let mut out = std::io::stdout().lock();
    match out.write_all(text.as_bytes()).and_then(|()| out.flush()) {
        Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
            warn(&format!(
                "writing the result: {error}; the tool itself finished with status {status}"
            ));
            UNPRINTED
        }
        _ => status,
    }
}

pub(crate) fn print_line(text: &str, status: i32) -> i32 {
    print(&format!("{text}\n"), status)
}

/// A message on stderr, if anything still reads it.
pub(crate) fn warn(message: &str) {
    let _ = writeln!(std::io::stderr(), "rue-tool: {message}");
}

pub(crate) fn usage(message: &str) -> i32 {
    warn(&format!("{message}\n{USAGE_TEXT}"));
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
            // A boolean flag alone is true; `--terse false` says otherwise.
            None if boolean => match flags.get(index).map(String::as_str) {
                Some(given @ ("true" | "false")) => {
                    index += 1;
                    given.to_owned()
                }
                _ => "true".to_owned(),
            },
            None => {
                let next = flags
                    .get(index)
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                index += 1;
                next.clone()
            }
        };
        if property.get("type").and_then(Value::as_str) == Some("array") {
            // One item, or the whole list as JSON.
            let given = match crate::json_text(&text) {
                Some(Value::Array(list)) => list,
                _ => vec![typed(&property["items"], &text)],
            };
            match out.entry(key).or_insert_with(|| json!([])) {
                Value::Array(items) => items.extend(given),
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
pub(crate) fn dispatch(tool: &str, arguments: Map<String, Value>) -> Result<Value, String> {
    dispatch_with(tool, arguments, &open_control(), &AtomicBool::new(false))
}

fn open_control() -> Arc<RequestControl> {
    Arc::new(RequestControl {
        state: Mutex::new(RequestState {
            child: None,
            phase: RequestPhase::Open,
        }),
    })
}

/// [`dispatch`], as part of a request that can be cancelled.
pub(crate) fn dispatch_with(
    tool: &str,
    arguments: Map<String, Value>,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Result<Value, String> {
    let request = json!({
        "jsonrpc": "2.0",
        "id": "cli",
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments},
        // A step of the single surface's `script` op names its tool.
        crate::FORWARDED_KEY: true,
    });
    let response = call_tool(&request, json!("cli"), control, shutting_down);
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

pub(crate) fn refused(value: &Value) -> bool {
    value.get("refused").is_some() || value.get("isError") == Some(&json!(true))
}

/// Whether a dry run shows that the commit would be refused: the edited
/// program does not compile.
fn would_be_refused(value: &Value) -> bool {
    value.get("committed") == Some(&json!(false)) && !new_diagnostics(value).is_empty()
}

fn call(tool: &str, flags: &[String]) -> i32 {
    if matches!(flags, [flag] if flag == "--help" || flag == "-h") {
        return help(tool);
    }
    let arguments = match arguments(tool, flags) {
        Ok(arguments) => arguments,
        Err(message) => return usage(&message),
    };
    crate::commit::handle_signals();
    match dispatch(tool, arguments) {
        Ok(mut value) => {
            let status = if refused(&value) || would_be_refused(&value) {
                REFUSED
            } else {
                OK
            };
            if let Some(object) = value.as_object_mut() {
                object.remove("isError");
            }
            let status = print_line(&serde_json::to_string(&value).unwrap_or_default(), status);
            // A signal that arrived during a commit ends the process now.
            crate::commit::end_if_signalled();
            status
        }
        Err(message) => {
            warn(&message);
            USAGE
        }
    }
}

fn tools() -> i32 {
    match dispatch("help", Map::new()) {
        Ok(value) => {
            let mut lines = String::new();
            for (name, line) in value["tools"].as_object().into_iter().flatten() {
                lines.push_str(&format!(
                    "{name:<18} {}\n",
                    line.as_str().unwrap_or_default()
                ));
            }
            print(&lines, OK)
        }
        Err(message) => usage(&message),
    }
}

fn help(tool: &str) -> i32 {
    let mut arguments = Map::new();
    arguments.insert("tool".to_owned(), json!(tool));
    match dispatch("help", arguments) {
        Ok(value) if refused(&value) => {
            warn(&format!("no tool named `{tool}`"));
            USAGE
        }
        Ok(value) => print_line(&serde_json::to_string(&value).unwrap_or_default(), OK),
        Err(message) => usage(&message),
    }
}

// --- Scripts -----------------------------------------------------------

/// Tools a script refuses, and why.
const NOT_IN_SCRIPTS: &[(&str, &str)] = &[
    (
        "compile",
        "`compile` writes outside the program, so a script cannot run it; run it after the script",
    ),
    ("script", "a script cannot run another"),
    (
        "commit",
        "a script commits as a whole, with commit: true, or by the plan that its dry run gives",
    ),
];

/// Arguments a script refuses: files the script's copy does not hold.
const NOT_IN_SCRIPT_ARGUMENTS: &[&str] = &["sourceManifest", "output"];

/// One script step: its tool and arguments.
pub(crate) struct Step {
    /// Its line in the script, from 1.
    pub(crate) line: usize,
    pub(crate) tool: String,
    pub(crate) arguments: Map<String, Value>,
}

impl Step {
    /// Whether the step edits the program: its tool takes `commit`, as every
    /// tool that writes sources does and no other.
    pub(crate) fn edits(&self) -> bool {
        takes(&self.tool, "commit")
    }
}

/// Whether `tool` has an argument named `key`.
fn takes(tool: &str, key: &str) -> bool {
    schema(tool).is_some_and(|schema| schema["properties"].get(key).is_some())
}

/// The step `object` describes, on the program `root` unless it names one.
pub(crate) fn step(
    mut object: Map<String, Value>,
    line: usize,
    root: Option<&str>,
) -> Result<Step, String> {
    let Some(Value::String(tool)) = object.remove("tool") else {
        return Err("the step needs \"tool\"".to_owned());
    };
    if !tool_names().contains(&tool) {
        return Err(format!("no tool named `{tool}`"));
    }
    if let Some((_, why)) = NOT_IN_SCRIPTS.iter().find(|(name, _)| *name == tool) {
        return Err((*why).to_owned());
    }
    if object.contains_key("commit") {
        return Err("a step cannot commit; the script commits as a whole".to_owned());
    }
    if let Some(key) = NOT_IN_SCRIPT_ARGUMENTS
        .iter()
        .find(|key| object.contains_key(**key))
    {
        return Err(format!("a script cannot pass `{key}`"));
    }
    if let Some(root) = root.filter(|_| takes(&tool, "root")) {
        object
            .entry("root".to_owned())
            .or_insert_with(|| json!(root));
    }
    // What checks a step before it runs sees the arguments the tool gets.
    let arguments = crate::decoded(&tool, object);
    Ok(Step {
        line,
        tool,
        arguments,
    })
}

fn parse_script(text: &str, root: Option<&str>) -> Result<Vec<Step>, String> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut steps = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let number = index + 1;
        let Ok(Value::Object(object)) = serde_json::from_str::<Value>(trimmed) else {
            return Err(format!("line {number}: each step is one JSON object"));
        };
        steps.push(
            step(object, number, root).map_err(|message| format!("line {number}: {message}"))?,
        );
    }
    if steps.is_empty() {
        return Err("the script has no steps".to_owned());
    }
    Ok(steps)
}

/// The fields of a step's result a script reports: counts and notes, not
/// the bounded lists each tool already prints when called alone.
pub(crate) fn summary(value: &Value) -> Value {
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
        "behaviourMayChange",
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
pub(crate) fn new_diagnostics(value: &Value) -> Vec<Value> {
    [&value["newDiagnostics"], &value["detail"]["newDiagnostics"]]
        .into_iter()
        .find_map(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

/// Arguments that name files, at any depth (`ops[].module` included).
const PATH_ARGUMENTS: &[&str] = &["path", "paths", "exclude", "module", "from", "to"];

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

/// The real path of `path`, or where it would be created.
fn canonical(path: &Path) -> PathBuf {
    let beside = || {
        let parent = std::fs::canonicalize(path.parent()?).ok()?;
        Some(parent.join(path.file_name()?))
    };
    std::fs::canonicalize(path)
        .ok()
        .or_else(beside)
        .unwrap_or_else(|| path.to_path_buf())
}

pub(crate) fn io_refusal(error: impl std::fmt::Display) -> Value {
    json!({"refused": "io", "message": error.to_string()})
}

fn copy_program(root: &str, cwd: &Path, directory: tempfile::TempDir) -> Result<Copy, Value> {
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
    /// Absolute paths in a file-naming argument, at any depth, as the
    /// copy's paths.
    fn inward(&self, key: Option<&str>, value: &mut Value) {
        match value {
            Value::String(text)
                if key.is_some_and(|key| PATH_ARGUMENTS.contains(&key))
                    && Path::new(text.as_str()).is_absolute() =>
            {
                let path = canonical(Path::new(text.as_str()));
                if let Ok(relative) = path.strip_prefix(&self.anchor) {
                    *text = self.mirror.join(relative).to_string_lossy().into_owned();
                }
            }
            Value::Array(items) => items.iter_mut().for_each(|item| self.inward(key, item)),
            Value::Object(fields) => {
                for (key, field) in fields.iter_mut() {
                    self.inward(Some(key), field);
                }
            }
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

    /// Each real file as the tools spell it, which depends on how the root
    /// was given: read from the copy's analysis, with the working directory
    /// in the copy.
    fn spellings(&self, root: &str) -> std::collections::BTreeMap<PathBuf, String> {
        let by_copy = crate::semantic::with_program(root, |_, analysis, _| {
            Ok(analysis
                .files
                .iter()
                .filter_map(|info| {
                    Some((
                        std::fs::canonicalize(&info.physical).ok()?,
                        info.path.clone(),
                    ))
                })
                .collect::<std::collections::BTreeMap<_, _>>())
        })
        .unwrap_or_default();
        let created = self.created();
        self.files
            .iter()
            .map(|(real, copied, _)| (real, copied))
            .chain(created.iter().map(|(real, copied)| (real, copied)))
            .filter_map(|(real, copied)| Some((real.clone(), self.outward(by_copy.get(copied)?))))
            .collect()
    }

    /// The files the script created: where each goes, and where its copy is.
    fn created(&self) -> Vec<(PathBuf, PathBuf)> {
        crate::edits::created_in_place()
            .into_iter()
            .filter_map(|copied| {
                let relative = copied.strip_prefix(&self.mirror).ok()?;
                Some((self.anchor.join(relative), copied))
            })
            .collect()
    }

    /// The program's files the script removed: each real one, and its copy.
    fn removed(&self) -> Vec<(&Path, &Path)> {
        let removed = crate::edits::removed_in_place();
        self.files
            .iter()
            .filter(|(_, copied, _)| removed.contains(copied))
            .map(|(real, copied, _)| (real.as_path(), copied.as_path()))
            .collect()
    }

    /// Every file of the copy, by size and modification time: what changes
    /// when anything writes one.
    fn fingerprint(&self) -> Vec<(u64, Option<std::time::SystemTime>)> {
        self.files
            .iter()
            .map(|(_, copied, _)| copied.clone())
            .chain(self.created().into_iter().map(|(_, copied)| copied))
            .map(|copied| match std::fs::metadata(&copied) {
                Ok(metadata) => (metadata.len(), metadata.modified().ok()),
                Err(_) => (u64::MAX, None),
            })
            .collect()
    }

    /// Every file of the copy, with its bytes now: what `restore` puts back.
    fn state(&self) -> Result<Vec<(PathBuf, Vec<u8>)>, Value> {
        let mut state = Vec::new();
        let removed = crate::edits::removed_in_place();
        for (_, copied, _) in &self.files {
            if removed.contains(copied) {
                continue;
            }
            state.push((copied.clone(), std::fs::read(copied).map_err(io_refusal)?));
        }
        for (_, copied) in self.created() {
            state.push((copied.clone(), std::fs::read(&copied).map_err(io_refusal)?));
        }
        Ok(state)
    }

    /// Put the copy back as `state` holds it: a refused check in place
    /// leaves its edit in the copy, which a codemod goes on working on.
    fn restore(&self, state: &[(PathBuf, Vec<u8>)]) -> Result<(), Value> {
        for (copied, bytes) in state {
            if std::fs::read(copied).ok().as_ref() != Some(bytes) {
                std::fs::write(copied, bytes).map_err(io_refusal)?;
            }
            // One the script had created, if the step removed it.
            if !self.files.iter().any(|(_, known, _)| known == copied) {
                crate::edits::note_created(copied);
            }
        }
        // One an earlier step had removed, if this one wrote it again.
        for (_, copied, _) in &self.files {
            if copied.exists() && !state.iter().any(|(known, _)| known == copied) {
                std::fs::remove_file(copied).map_err(io_refusal)?;
            }
        }
        for (_, copied) in self.created() {
            if !state.iter().any(|(known, _)| *known == copied) {
                std::fs::remove_file(&copied).map_err(io_refusal)?;
                crate::edits::forget_created(&copied);
            }
        }
        Ok(())
    }

    /// The real files the script changed, with their new bytes.
    fn changed(&self) -> Result<Vec<(PathBuf, Vec<u8>)>, Value> {
        let mut changed = Vec::new();
        let removed = crate::edits::removed_in_place();
        for (real, copied, before) in &self.files {
            if removed.contains(copied) {
                continue;
            }
            let now = std::fs::read(copied).map_err(io_refusal)?;
            if now != *before {
                changed.push((real.clone(), now));
            }
        }
        for (real, copied) in self.created() {
            changed.push((real, std::fs::read(copied).map_err(io_refusal)?));
        }
        Ok(changed)
    }

    /// Write the changed files to the real tree: refused, writing nothing,
    /// if any source changed on disk since the script copied it.
    fn commit(
        &self,
        root_dir: &Path,
        claim: &dyn Fn() -> bool,
        interrupted: &dyn Fn() -> bool,
    ) -> Result<(), Value> {
        let changed = self.changed()?;
        let removed = self.removed();
        let removed = removed.iter().map(|(real, _)| *real).collect::<Vec<_>>();
        let std_root =
            std::env::var_os("RUE_STD_PATH").and_then(|path| std::fs::canonicalize(path).ok());
        let touched = changed.iter().map(|(real, _)| real.as_path());
        if let Some(real) = touched.chain(removed.iter().copied()).find(|real| {
            !real.starts_with(root_dir)
                || std_root.as_ref().is_some_and(|std| real.starts_with(std))
        }) {
            return Err(json!({
                "refused": "outside-project",
                "message": "the script would change a file outside the root's directory or in the standard library; nothing was written",
                "detail": {"path": crate::semantic::display_path(real)},
            }));
        }
        let changed = changed
            .iter()
            .map(|(real, bytes)| (real.as_path(), bytes.as_slice()))
            .collect::<Vec<_>>();
        let sources = self
            .files
            .iter()
            .map(|(real, _, before)| (real.as_path(), before.as_slice()))
            .collect::<Vec<_>>();
        crate::commit::commit_files(root_dir, &changed, &removed, &sources, claim, interrupted)
            .map_err(|refusal| refusal.into_value())
    }
}

fn script(flags: &[String]) -> i32 {
    let started = Instant::now();
    let mut source: Option<String> = None;
    let mut root: Option<String> = None;
    let mut commit = false;
    let mut results = false;
    // Set by the server, which answers before anything is written.
    let mut confirm = false;
    let mut index = 0;
    while index < flags.len() {
        let flag = flags[index].as_str();
        index += 1;
        match flag {
            "--commit" => commit = true,
            "--results" => results = true,
            "--confirm" => confirm = true,
            "--root" => match flags.get(index) {
                Some(value) => {
                    root = Some(value.clone());
                    index += 1;
                }
                None => return usage("--root needs a value"),
            },
            "--help" | "-h" => {
                return print_line(USAGE_TEXT, OK);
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
        [root, others @ ..] if others.iter().all(|other| batch::same_file(root, other)) => {
            (*root).to_owned()
        }
        [] => return usage("give the program's root with --root or in the steps"),
        _ => return usage("every step must use the same root"),
    };
    if steps
        .iter()
        .any(|step| step.arguments.get("root").is_none() && takes(&step.tool, "root"))
    {
        return usage("give the program's root with --root or in every step");
    }
    if !steps.iter().any(Step::edits) {
        // Nothing can be written, so the steps read the program where it is.
        crate::commit::handle_signals();
        let result = batch::read(&steps, commit, &open_control(), &AtomicBool::new(false));
        let result = result.unwrap_or_default();
        let status = if result["ok"] == json!(true) {
            OK
        } else {
            REFUSED
        };
        return print_line(&serde_json::to_string(&result).unwrap_or_default(), status);
    }
    let report =
        |value: &Value| print_line(&serde_json::to_string(value).unwrap_or_default(), REFUSED);
    // A step whose arguments no program makes good fails before any step runs.
    let bad = steps.iter().enumerate().find_map(|(position, step)| {
        let refusal = crate::bad_arguments(&step.tool, &step.arguments)?;
        Some((position, step, refusal))
    });
    if let Some((position, step, refusal)) = bad {
        let entry = if results {
            batch::report(position, step, false, Ok(refusal))
        } else {
            json!({"step": position, "line": step.line, "tool": step.tool, "ok": false, "ms": 0, "refusal": summary(&refusal)})
        };
        return report(&json!({
            "ok": false,
            "committed": false,
            "steps": [entry],
            "failed": batch::failures(&[position]),
            "files": {"count": 0, "names": []},
            "newDiagnostics": [],
            "time": {"ms": started.elapsed().as_millis()},
            "message": "a step's arguments are wrong; no step ran and nothing was written",
        }));
    }
    let Ok(cwd) = std::env::current_dir() else {
        return usage("the working directory is unreadable");
    };
    let session = match Session::open(&root, cwd) {
        Ok(session) => session,
        Err(refusal) => return report(&refusal),
    };
    for step in &mut steps {
        session.localise(&mut step.arguments);
    }

    // Each editing step commits to the copy, so the next one sees its
    // edits; its own check compares the errors with the state before it,
    // so a script whose steps all pass adds none to the start's.
    crate::edits::writing(commit);
    let mut reports = Vec::new();
    let mut failed: Option<usize> = None;
    let mut failed_diagnostics = Vec::new();
    let mut tally = Tally::default();
    for (position, step) in steps.iter().enumerate() {
        let ran = run_step(step, &mut tally);
        if !ran.ok {
            failed_diagnostics = ran.new_diagnostics.clone();
        }
        let ok = ran.ok;
        let mut entry =
            json!({"step": position, "line": step.line, "tool": step.tool, "ok": ok, "ms": ran.ms});
        if let (Some(entry), Some(report)) = (entry.as_object_mut(), ran.report.as_object()) {
            entry.extend(report.clone());
        }
        if results {
            entry = batch::report(position, step, ok, ran.outcome);
        }
        // Past the listed steps, only the one that failed.
        if reports.len() < SHOWN_STEPS || !ok {
            reports.push(entry);
        }
        if !ok {
            failed = Some(position);
            break;
        }
    }
    let ended = match session.end(failed.is_none(), commit, confirm) {
        Ok(ended) => ended,
        Err(refusal) => return report(&refusal),
    };
    let succeeded = failed.is_none();
    let step_count = failed.map_or(steps.len(), |failed| failed + 1);
    let shown_steps = reports.len();
    let mut result = json!({
        "ok": ended.committed || (succeeded && !commit),
        "committed": ended.committed,
        "steps": reports,
        "files": ended.files_value(),
        "newDiagnostics": failed_diagnostics.iter().take(SHOWN_DIAGNOSTICS).collect::<Vec<_>>(),
        "time": {"ms": started.elapsed().as_millis()},
    });
    if let Some(failed) = failed {
        result["failed"] = batch::failures(&[failed]);
    }
    tally.annotate(&mut result);
    if step_count > shown_steps {
        result["moreSteps"] = json!(step_count - shown_steps);
    }
    if failed_diagnostics.len() > SHOWN_DIAGNOSTICS {
        result["moreDiagnostics"] = json!(failed_diagnostics.len() - SHOWN_DIAGNOSTICS);
    }
    result["message"] = json!(match (&ended.commit_refusal, failed, commit) {
        (Some(_), _, _) => "every step succeeded, but the commit was refused",
        (None, Some(_), _) => "a step failed; nothing was written",
        (None, None, false) =>
            "dry run: every step succeeded and nothing was written; run again with commit to write",
        (None, None, true) => "every step succeeded and the changed files were written",
    });
    if let Some(refusal) = ended.commit_refusal.clone() {
        result["commit"] = refusal;
    }
    ended.offer(&mut result);
    let mut text = ended.session_outward(&serde_json::to_string(&result).unwrap_or_default());
    if results && let Ok(mut result) = serde_json::from_str::<Value>(&text) {
        // Cut once the paths are the real ones, which differ in length.
        batch::fit_steps(&mut result);
        text = serde_json::to_string(&result).unwrap_or_default();
    }
    let status = if result["ok"] == json!(true) {
        OK
    } else {
        REFUSED
    };
    let status = print_line(&text, status);
    // A signal that arrived during the commit ends the process now.
    crate::commit::end_if_signalled();
    status
}

/// A program copied for a script or a Rue codemod, with the working
/// directory moved into the copy: every step works on the copy, and nothing
/// reaches the real tree until `end` commits.
pub(crate) struct Session {
    copy: Copy,
    /// The working directory to return to.
    cwd: PathBuf,
    /// The root as given.
    root: String,
    /// The real directory of the root.
    root_dir: PathBuf,
    /// The root as the steps name it: in the copy.
    pub(crate) step_root: String,
}

impl Session {
    pub(crate) fn open(root: &str, cwd: PathBuf) -> Result<Session, Value> {
        let root_path =
            std::fs::canonicalize(root).map_err(|error| io_refusal(format!("{root}: {error}")))?;
        let root_dir = root_path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default();
        crate::plans::directory();
        let directory = tempfile::tempdir().map_err(io_refusal)?;
        // The steps' own temporary files (a `check` build) go inside the copy,
        // so that removing the copy removes them too.
        let temporary = directory.path().join("tmp");
        std::fs::create_dir(&temporary).map_err(io_refusal)?;
        // SAFETY: no other thread runs yet.
        unsafe { std::env::set_var("TMPDIR", &temporary) };
        // A relative standard-library path must survive the change of directory.
        if let Some(std_path) = std::env::var_os("RUE_STD_PATH")
            && Path::new(&std_path).is_relative()
        {
            // SAFETY: no other thread runs yet.
            unsafe { std::env::set_var("RUE_STD_PATH", cwd.join(std_path)) };
        }
        crate::commit::remove_on_signal(directory.path());
        crate::commit::handle_signals();
        let copy = copy_program(root, &cwd, directory)?;
        // A relative root names the copy's from inside it, spelled as given, so
        // the tools spell every path as a single call would.
        let step_root = if Path::new(root).is_absolute() {
            copy.mirror
                .join(root_path.strip_prefix(&copy.anchor).unwrap_or(&root_path))
                .to_string_lossy()
                .into_owned()
        } else {
            root.to_owned()
        };
        std::env::set_current_dir(&copy.working).map_err(io_refusal)?;
        crate::edits::check_in_place(true);
        crate::edits::copied(&copy.mirror, &copy.anchor);
        Ok(Session {
            copy,
            cwd,
            root: root.to_owned(),
            root_dir,
            step_root,
        })
    }

    /// A step's arguments, naming the copy: its root, and every absolute
    /// path in a file-naming argument.
    pub(crate) fn localise(&self, arguments: &mut Map<String, Value>) {
        if arguments.contains_key("root") {
            arguments.insert("root".to_owned(), json!(self.step_root));
        }
        for (key, value) in arguments.iter_mut() {
            if key != "root" {
                self.copy.inward(Some(key), value);
            }
        }
    }

    /// Text that names the copy's files, naming the real ones instead.
    pub(crate) fn outward(&self, text: &str) -> String {
        self.copy.outward(text)
    }

    /// Count as created the copy's sources that the program imports now but
    /// that no tool created: files the codemod wrote itself.
    pub(crate) fn adopt_new_sources(&self) -> Result<(), Value> {
        let sources = crate::semantic::program_sources(&self.step_root)
            .map_err(|refusal| refusal.into_value())?;
        let known = self
            .copy
            .files
            .iter()
            .map(|(_, copied, _)| copied.clone())
            .chain(self.copy.created().into_iter().map(|(_, copied)| copied))
            .collect::<Vec<_>>();
        for source in sources {
            let source = std::fs::canonicalize(&source).unwrap_or(source);
            if source.starts_with(&self.copy.mirror) && !known.contains(&source) {
                crate::edits::note_created(&source);
            }
        }
        Ok(())
    }

    /// Every file of the copy by size and modification time.
    pub(crate) fn fingerprint(&self) -> Vec<(u64, Option<std::time::SystemTime>)> {
        self.copy.fingerprint()
    }

    /// Every file of the copy and its bytes, to `restore` later.
    pub(crate) fn state(&self) -> Result<Vec<(PathBuf, Vec<u8>)>, Value> {
        self.copy.state()
    }

    pub(crate) fn restore(&self, state: &[(PathBuf, Vec<u8>)]) -> Result<(), Value> {
        self.copy.restore(state)
    }

    /// The copy's files that differ from the real ones, with their bytes.
    pub(crate) fn changed(&self) -> Result<Vec<(PathBuf, Vec<u8>)>, Value> {
        self.copy.changed()
    }

    /// Keep what the steps changed, for a later commit.
    fn plan(&self) -> Option<String> {
        let copy = &self.copy;
        let changes = copy.changed().ok()?.into_iter();
        let changes = changes.map(|(real, bytes)| Some((real, String::from_utf8(bytes).ok()?)));
        let digest = |bytes: &[u8]| crate::plans::digest(bytes);
        let library = crate::semantic::with_program(&self.step_root, |_, analysis, _| {
            let library = analysis.files.iter().filter(|info| info.is_std);
            Ok(library
                .map(|info| (canonical(&info.physical), digest(info.text().as_bytes())))
                .collect::<Vec<_>>())
        });
        let library = library.ok()?;
        // The copy holds the standard library where the program names it.
        let own = |real: &PathBuf| !library.iter().any(|(path, _)| path == real);
        let sources = copy.files.iter().filter(|(real, ..)| own(real));
        let sources = sources.map(|(real, _, before)| (real.clone(), digest(before)));
        let sources = sources.collect();
        crate::plans::Plan {
            root: std::fs::canonicalize(self.cwd.join(&self.root)).ok()?,
            changes: changes.collect::<Option<_>>()?,
            removed: copy
                .removed()
                .iter()
                .map(|(real, _)| real.to_path_buf())
                .collect(),
            sources,
            library,
        }
        .keep()
    }

    /// Leave the copy: name the files the steps changed and, when they all
    /// `succeeded` and `commit` is asked for, write them.
    pub(crate) fn end(self, succeeded: bool, commit: bool, confirm: bool) -> Result<Ended, Value> {
        // Read while the copy is still analysed in place: afterwards the
        // retained program would not fit it, and would be analysed again.
        let spelled = if succeeded && self.copy.changed().is_ok_and(|changed| !changed.is_empty()) {
            self.copy.spellings(&self.step_root)
        } else {
            Default::default()
        };
        let plan = (succeeded && !commit && !spelled.is_empty())
            .then(|| self.plan())
            .flatten();
        crate::edits::check_in_place(false);
        let _ = std::env::set_current_dir(&self.cwd);
        let changed = match self.copy.changed() {
            // A failed script changes nothing.
            Ok(_) if !succeeded => Vec::new(),
            Ok(changed) => {
                let removed = self.copy.removed();
                let removed = removed.iter().map(|(real, _)| real.to_path_buf());
                let mut names = changed
                    .into_iter()
                    .map(|(real, _)| real)
                    .chain(removed)
                    .map(|real| {
                        let real = &real;
                        // Under an absolute root, as that root was written: the
                        // copy knows only its real path.
                        let given = Path::new(&self.root)
                            .parent()
                            .filter(|parent| parent.is_absolute())
                            .zip(real.strip_prefix(&self.root_dir).ok())
                            .map(|(parent, relative)| {
                                crate::semantic::display_path(&parent.join(relative))
                            });
                        given
                            .or_else(|| spelled.get(real).cloned())
                            .unwrap_or_else(|| crate::semantic::display_path(real))
                    })
                    .collect::<Vec<_>>();
                names.sort();
                names
            }
            Err(refusal) => return Err(refusal),
        };
        let mut commit_refusal = None;
        if succeeded && commit {
            let claim = || !confirm || batch::confirmed();
            if let Err(refusal) =
                self.copy
                    .commit(&self.root_dir, &claim, &crate::commit::signalled)
            {
                commit_refusal = Some(refusal);
            }
        }
        let committed = succeeded && commit && commit_refusal.is_none();
        Ok(Ended {
            committed,
            changed,
            commit_refusal,
            plan,
            session: self,
        })
    }
}

/// What a session left behind.
pub(crate) struct Ended {
    pub(crate) committed: bool,
    /// The changed files, as the tools spell them.
    pub(crate) changed: Vec<String>,
    pub(crate) commit_refusal: Option<Value>,
    /// What a dry run's changes can be committed by.
    plan: Option<String>,
    session: Session,
}

impl Ended {
    pub(crate) fn files_value(&self) -> Value {
        json!({
            "count": self.changed.len(),
            "names": self.changed.iter().take(SHOWN_FILES).collect::<Vec<_>>(),
        })
    }

    /// Say in `result` how to write what the dry run did.
    pub(crate) fn offer(&self, result: &mut Value) {
        let Some(id) = &self.plan else { return };
        for (key, value) in crate::plans::offered(id) {
            result[key] = value;
        }
        // `writeIt` says it better.
        if let Some(message) = result["message"].as_str()
            && let Some((message, _)) = message.split_once("; run again with")
        {
            result["message"] = json!(message);
        }
    }

    pub(crate) fn session_outward(&self, text: &str) -> String {
        self.session.outward(text)
    }
}

/// What the editing steps said about behaviour, gathered.
#[derive(Default)]
pub(crate) struct Tally {
    behaviour: Vec<String>,
    changed_behaviour: bool,
    may_change: bool,
}

impl Tally {
    pub(crate) fn note(&mut self, value: &Value) {
        for note in value["behaviour"].as_array().into_iter().flatten() {
            if let Some(note) = note.as_str()
                && !self.behaviour.iter().any(|known| known == note)
            {
                self.behaviour.push(note.to_owned());
            }
        }
        self.changed_behaviour |= value["behaviourChanged"] == json!(true);
        self.may_change |= value["behaviourMayChange"] == json!(true);
        // `edit` says it in one word.
        if value["behaviour"] == json!("may-change") {
            self.may_change(
                "an edit changed tokens, not only layout: it compiles, but nothing checked what it does",
            );
        }
    }

    pub(crate) fn may_change(&mut self, note: &str) {
        self.may_change = true;
        if !self.behaviour.iter().any(|known| known == note) {
            self.behaviour.push(note.to_owned());
        }
    }

    pub(crate) fn annotate(mut self, result: &mut Value) {
        if self.changed_behaviour {
            result["behaviourChanged"] = json!(true);
        }
        if self.may_change {
            result["behaviourMayChange"] = json!(true);
        }
        // A behaviour change is listed first.
        self.behaviour
            .sort_by_key(|note| !note.starts_with("BEHAVIOUR CHANGE"));
        if !self.behaviour.is_empty() {
            result["behaviour"] = json!(self.behaviour);
        }
    }
}

/// One step run on a session's copy.
pub(crate) struct Ran {
    pub(crate) ok: bool,
    pub(crate) ms: u128,
    pub(crate) outcome: Result<Value, String>,
    /// `summary` or `refusal`, for a script's report.
    pub(crate) report: Value,
    pub(crate) new_diagnostics: Vec<Value>,
}

/// Run `step` on the copy; an editing step commits to the copy only if it
/// succeeds, so the next step sees its edits.
pub(crate) fn run_step(step: &Step, tally: &mut Tally) -> Ran {
    let mut arguments = step.arguments.clone();
    if step.edits() {
        arguments.insert("commit".to_owned(), json!(true));
    }
    let step_started = Instant::now();
    let outcome = dispatch(&step.tool, arguments);
    let ms = step_started.elapsed().as_millis();
    let mut new = Vec::new();
    let (ok, report) = match &outcome {
        Ok(value) if !refused(value) && new_diagnostics(value).is_empty() => {
            (true, json!({"summary": summary(value)}))
        }
        Ok(value) => {
            new = new_diagnostics(value);
            (false, json!({"refusal": summary(value)}))
        }
        Err(message) => (
            false,
            json!({"refusal": {"refused": "bad-arguments", "message": message}}),
        ),
    };
    if let Ok(value) = &outcome {
        tally.note(value);
    }
    Ran {
        ok,
        ms,
        outcome,
        report,
        new_diagnostics: new,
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
        let refusal = copy.commit(&app, &|| true, &|| false).unwrap_err();
        assert_eq!(refusal["refused"], "outside-project");
        assert_eq!(std::fs::read(&outside).unwrap(), b"x");
    }

    /// A copy of three files in `app`, each changed from "old" to "new".
    fn changed_copy(base: &Path) -> (PathBuf, Copy) {
        let app = base.join("app");
        std::fs::create_dir_all(&app).unwrap();
        let copied = tempfile::tempdir().unwrap();
        let mirror = std::fs::canonicalize(copied.path()).unwrap();
        std::fs::create_dir_all(mirror.join("app")).unwrap();
        let mut files = Vec::new();
        for name in ["a.rue", "b.rue", "c.rue"] {
            std::fs::write(app.join(name), "old").unwrap();
            std::fs::write(mirror.join("app").join(name), "new").unwrap();
            files.push((
                app.join(name),
                mirror.join("app").join(name),
                b"old".to_vec(),
            ));
        }
        let copy = Copy {
            _directory: copied,
            anchor: base.to_path_buf(),
            mirror: mirror.clone(),
            working: mirror,
            files,
        };
        (app, copy)
    }

    #[test]
    fn an_interrupted_commit_removes_what_it_prepared() {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let (app, copy) = changed_copy(&base);
        // Interrupted after two of the three files are prepared.
        let calls = std::cell::Cell::new(0);
        let interrupted = || {
            calls.set(calls.get() + 1);
            calls.get() >= 3
        };
        let refusal = copy.commit(&app, &|| true, &interrupted).unwrap_err();
        assert_eq!(refusal["refused"], "interrupted");
        let mut names = std::fs::read_dir(&app)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        names.sort();
        assert_eq!(names, ["a.rue", "b.rue", "c.rue"]);
        for name in &names {
            assert_eq!(std::fs::read(app.join(name)).unwrap(), b"old");
        }
        copy.commit(&app, &|| true, &|| false).unwrap();
        assert_eq!(std::fs::read(app.join("c.rue")).unwrap(), b"new");
    }

    #[test]
    fn a_commit_sweeps_what_a_killed_commit_left() {
        let directory = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(directory.path()).unwrap();
        let (app, copy) = changed_copy(&base);
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let dead = child.id();
        child.wait().unwrap();
        let live = std::process::id();
        let minutes_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        // Each name, whether it is two minutes old, and whether it is swept.
        let files = [
            (format!(".rue-tool-{dead}-aB3dE9.rue-tool-tmp"), true, true),
            (
                format!(".rue-tool-{dead}-fresh0.rue-tool-tmp"),
                false,
                false,
            ),
            (format!(".rue-tool-{live}-aB3dE9.rue-tool-tmp"), true, false),
            (format!(".rue-tool-{dead}-notes.txt"), true, false),
            (format!(".rue-tool-{dead}-notes1"), true, false),
            (
                format!(".rue-tool-{dead}-my-notes.rue-tool-tmp"),
                true,
                false,
            ),
            (
                format!("x.rue-tool-{dead}-aB3dE9.rue-tool-tmp"),
                true,
                false,
            ),
        ];
        for (name, old, _) in &files {
            let file = std::fs::File::create(app.join(name)).unwrap();
            if *old {
                file.set_modified(minutes_ago).unwrap();
            }
        }
        copy.commit(&app, &|| true, &|| false).unwrap();
        for (name, _, swept) in &files {
            assert_eq!(!app.join(name).exists(), *swept, "{name}");
        }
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
        // A list may also be given whole.
        let flags = ["--exclude", r#"["a.rue", "b.rue"]"#, "--exclude=c.rue"].map(str::to_owned);
        assert_eq!(
            arguments("rewrite", &flags).unwrap()["exclude"],
            json!(["a.rue", "b.rue", "c.rue"])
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
