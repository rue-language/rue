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
use std::io::{Read, Write};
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
       rue-tool <tool> ...            (the same as call)
       rue-tool script [FILE|-] [--root R] [--commit]
       rue-tool tools | help <tool> | primer";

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
    let as_tool = program.starts_with("rue-tool") || program.starts_with("rue_tool");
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

/// The files a script may change, with their bytes before it ran. A
/// failing script, a dry run, a panic and an interrupt all put them back.
static SNAPSHOT: Mutex<Vec<(PathBuf, Vec<u8>)>> = Mutex::new(Vec::new());

/// Set by SIGINT and SIGTERM: stop before the next step and restore.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    INTERRUPTED.store(true, Ordering::SeqCst);
}

/// Write `bytes` to `path` through a temporary file and a rename, so a
/// reader never sees a half-written file.
fn put_back(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let directory = path.parent().unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(bytes)?;
    temporary.persist(path).map_err(|error| error.error)?;
    Ok(())
}

/// Put every snapshot file whose bytes changed back as it was; the paths
/// that could not be restored.
fn restore(snapshot: &[(PathBuf, Vec<u8>)]) -> Vec<String> {
    let mut failed = Vec::new();
    for (path, bytes) in snapshot {
        if std::fs::read(path).ok().as_deref() != Some(bytes.as_slice())
            && put_back(path, bytes).is_err()
        {
            failed.push(path.display().to_string());
        }
    }
    failed
}

fn install_restoring_hooks() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        // The workspace aborts on panic: restore before it does.
        if let Ok(snapshot) = SNAPSHOT.try_lock() {
            restore(&snapshot);
        }
        default(info);
    }));
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as libc::sighandler_t);
    }
}

/// One script line: its tool and arguments.
struct Step {
    line: usize,
    tool: String,
    arguments: Map<String, Value>,
}

fn parse_script(text: &str, root: Option<&str>) -> Result<Vec<Step>, String> {
    let names = tool_names();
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
        if object.contains_key("commit") {
            return Err(format!(
                "line {number}: a step cannot commit; the script commits as a whole with --commit"
            ));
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
                _ => field.clone(),
            };
            out.insert((*key).to_owned(), field);
        }
    }
    if let Some(Value::Array(diagnostics)) = value.get("newDiagnostics") {
        out.insert("newDiagnostics".to_owned(), json!(diagnostics.len()));
    }
    Value::Object(out)
}

/// The program's diagnostics, keyed without positions, and its editable
/// files.
fn state(
    root: &str,
) -> Result<
    (
        std::collections::BTreeMap<String, usize>,
        Vec<String>,
        Vec<PathBuf>,
    ),
    String,
> {
    crate::semantic::with_program(root, |_, analysis, _| {
        let keys = crate::edits::diagnostic_keys(&analysis.rejected);
        let located = analysis
            .rejected
            .iter()
            .flat_map(|(_, errors)| errors.iter().cloned())
            .collect::<Vec<_>>();
        let files = analysis
            .files
            .iter()
            .filter(|info| info.editable)
            .map(|info| info.physical.clone())
            .collect::<Vec<_>>();
        Ok((keys, located, files))
    })
    .map_err(|refusal| refusal.into_value().to_string())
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
    let steps = match parse_script(&text, root.as_deref()) {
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

    let (before, _, editable) = match state(&root) {
        Ok(state) => state,
        Err(message) => {
            println!("{message}");
            return REFUSED;
        }
    };
    {
        let mut snapshot = SNAPSHOT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *snapshot = editable
            .iter()
            .filter_map(|path| Some((path.clone(), std::fs::read(path).ok()?)))
            .collect();
    }
    install_restoring_hooks();

    // Each step commits, so the next one sees its edits; the snapshot puts
    // everything back unless the whole script succeeds and is committed.
    let mut reports = Vec::new();
    let mut failed: Option<usize> = None;
    let mut behaviour: Vec<String> = Vec::new();
    let mut changed_behaviour = false;
    for (position, step) in steps.iter().enumerate() {
        if INTERRUPTED.load(Ordering::SeqCst) {
            failed = Some(position);
            reports.push(json!({"step": position, "line": step.line, "tool": step.tool, "ok": false, "refusal": {"refused": "interrupted", "message": "the script was interrupted"}}));
            break;
        }
        let mut arguments = step.arguments.clone();
        // The editing tools take commit; the others only read.
        if schema(&step.tool).is_some_and(|schema| schema["properties"].get("commit").is_some()) {
            arguments.insert("commit".to_owned(), json!(true));
        }
        let step_started = Instant::now();
        let outcome = dispatch(&step.tool, arguments);
        let step_ms = step_started.elapsed().as_millis();
        let (ok, report) = match &outcome {
            Ok(value) if !refused(value) && !value_has_new_diagnostics(value) => {
                (true, json!({"summary": summary(value)}))
            }
            Ok(value) => (false, json!({"refusal": summary(value)})),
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

    // The final state against the starting one.
    let mut new_diagnostics = Vec::new();
    if failed.is_none() {
        match state(&root) {
            Ok((after, located, _)) => {
                for (key, count) in &after {
                    let extra = count.saturating_sub(before.get(key).copied().unwrap_or(0));
                    if extra > 0 {
                        let matching = located
                            .iter()
                            .filter(|error| crate::edits::diagnostic_key(error) == *key)
                            .take(extra)
                            .cloned()
                            .collect::<Vec<_>>();
                        new_diagnostics.extend(if matching.is_empty() {
                            vec![key.clone(); extra]
                        } else {
                            matching
                        });
                    }
                }
            }
            Err(message) => new_diagnostics.push(message),
        }
        // Debug builds only: lets the protocol test reach the rollback on a
        // final check, which each step's own check otherwise pre-empts.
        if cfg!(debug_assertions) && std::env::var_os("RUE_MCP_TEST_SCRIPT_DIAGNOSTIC").is_some() {
            new_diagnostics.push("test: a diagnostic the final check found".to_owned());
        }
    }

    let snapshot = SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    let changed = snapshot
        .iter()
        .filter(|(path, bytes)| std::fs::read(path).ok().as_deref() != Some(bytes.as_slice()))
        .map(|(path, _)| crate::semantic::display_path(path))
        .collect::<Vec<_>>();
    let succeeded = failed.is_none() && new_diagnostics.is_empty();
    let keep = succeeded && commit && !INTERRUPTED.load(Ordering::SeqCst);
    let mut not_restored = Vec::new();
    if !keep {
        not_restored = restore(&snapshot);
    }
    // Nothing is restored after this point.
    SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clear();

    // A behaviour change is listed first.
    behaviour.sort_by_key(|note| !note.starts_with("BEHAVIOUR CHANGE"));
    let step_count = reports.len();
    reports.truncate(SHOWN_STEPS);
    let mut result = json!({
        "ok": succeeded,
        "committed": keep,
        "steps": reports,
        "failedStep": failed,
        "files": {
            "count": changed.len(),
            "names": changed.iter().take(SHOWN_FILES).collect::<Vec<_>>(),
        },
        "newDiagnostics": new_diagnostics.iter().take(SHOWN_DIAGNOSTICS).collect::<Vec<_>>(),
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
    if new_diagnostics.len() > SHOWN_DIAGNOSTICS {
        result["moreDiagnostics"] = json!(new_diagnostics.len() - SHOWN_DIAGNOSTICS);
    }
    if !succeeded {
        result["message"] = json!(if failed.is_some() {
            "a step failed; every file is as it was before the script"
        } else {
            "the script's edits introduce diagnostics; every file is as it was before the script"
        });
    } else if !commit {
        result["message"] = json!(
            "dry run: every step succeeded and every file is as it was; run again with --commit to write"
        );
    }
    if !not_restored.is_empty() {
        result["notRestored"] = json!(not_restored);
    }
    println!("{}", serde_json::to_string(&result).unwrap_or_default());
    if succeeded { OK } else { REFUSED }
}

fn value_has_new_diagnostics(value: &Value) -> bool {
    value["newDiagnostics"]
        .as_array()
        .is_some_and(|diagnostics| !diagnostics.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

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
