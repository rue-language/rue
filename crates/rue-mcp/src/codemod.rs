//! `rue-tool run`: a codemod written in Rue.
//!
//! The codemod is an ordinary Rue program. It is compiled against the
//! toolchain's `codemod` module (`@import("codemod")`, staged beside it; not
//! part of std) and run as a native process that is a typed client of the
//! same tools agents call. It sends one request per line on its standard
//! output, marked by a leading record separator (0x1E), and reads the answer
//! on its standard input; every other line it prints is its own output and
//! goes to our standard error.
//!
//! The program it changes is a private copy, as for `rue-tool script`: each
//! editing call is checked and lands in the copy, so later calls see it, and
//! the changed files reach the real tree once, at the end, only if the
//! codemod exits 0 and `--commit` was given. Files the codemod wrote itself,
//! rather than through a tool, are checked once at the end.
//!
//! Answers are rows of tab-separated fields, one row per line, so that a Rue
//! program reads them with `@read_line` and no JSON parser: a status line
//! `ok N` or `refused N`, then N rows. A field escapes backslash, tab,
//! newline and carriage return as `\\`, `\t`, `\n` and `\r`. What a row holds
//! depends on the view the request asks for (see `rows`).

use crate::cli::{self, OK, REFUSED, Ran, Session, Step, Tally, io_refusal, print_line, usage};
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

/// The toolchain module a codemod imports as `@import("codemod")`.
const LIBRARY: &[(&str, &str)] = &[("codemod/_codemod.rue", include_str!("codemod/_codemod.rue"))];

/// Annotated refactorings, written out by `codemod-lib` beside the module.
const EXAMPLES: &[(&str, &str)] = &[
    (
        "examples/rename_family.rue",
        include_str!("codemod/examples/rename_family.rue"),
    ),
    (
        "examples/encapsulate_field.rue",
        include_str!("codemod/examples/encapsulate_field.rue"),
    ),
    (
        "examples/remove_dead_code.rue",
        include_str!("codemod/examples/remove_dead_code.rue"),
    ),
];

/// Marks a request line.
const REQUEST: u8 = 0x1e;

/// Files of the codemod's directory staged for its compile, at most.
const MAX_STAGED_FILES: usize = 4000;

/// The codemod's own output lines the result keeps, at most; all of it goes
/// to standard error as it comes.
const KEPT_OUTPUT: usize = 40;

/// Directories never staged.
const SKIPPED_DIRECTORIES: &[&str] = &["buck-out", "target", "node_modules"];

/// Editing or refused calls the result lists; `calls` counts them all.
const SHOWN_STEPS: usize = 30;

const RUN_USAGE: &str = "usage: rue-tool run SCRIPT.rue --root R [--commit] [-- ARGS...]";

pub(crate) fn write_library(flags: &[String]) -> i32 {
    let [directory] = flags else {
        return usage("codemod-lib takes one directory");
    };
    let directory = Path::new(directory);
    for (path, text) in LIBRARY.iter().chain(EXAMPLES) {
        let target = directory.join(path);
        let written = target
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::write(&target, text));
        if let Err(error) = written {
            return usage(&format!("writing {}: {error}", target.display()));
        }
    }
    print_line(
        &format!(
            "wrote the codemod module and {} examples under {}",
            EXAMPLES.len(),
            directory.display()
        ),
        OK,
    )
}

struct Flags {
    script: String,
    root: String,
    commit: bool,
    arguments: Vec<String>,
}

fn parse_flags(flags: &[String]) -> Result<Flags, String> {
    let mut script = None;
    let mut root = None;
    let mut commit = false;
    let mut arguments = Vec::new();
    let mut index = 0;
    while index < flags.len() {
        let flag = flags[index].as_str();
        index += 1;
        match flag {
            "--" => {
                arguments.extend(flags[index..].iter().cloned());
                break;
            }
            "--commit" => commit = true,
            "--root" => match flags.get(index) {
                Some(value) => {
                    root = Some(value.clone());
                    index += 1;
                }
                None => return Err("--root needs a value".to_owned()),
            },
            "--help" | "-h" => return Err(String::new()),
            _ if flag.starts_with("--root=") => root = Some(flag["--root=".len()..].to_owned()),
            _ if flag.starts_with("--") => return Err(format!("unknown run flag `{flag}`")),
            _ if script.is_none() => script = Some(flag.to_owned()),
            _ => return Err("run takes one script; pass its own arguments after --".to_owned()),
        }
    }
    let script = script.ok_or("run needs the codemod's .rue file")?;
    if !script.ends_with(".rue") {
        return Err("the codemod must be a .rue file".to_owned());
    }
    let root = root.ok_or("give the program's root with --root")?;
    Ok(Flags {
        script,
        root,
        commit,
        arguments,
    })
}

pub(crate) fn run(flags: &[String]) -> i32 {
    let started = Instant::now();
    let flags = match parse_flags(flags) {
        Ok(flags) => flags,
        Err(message) if message.is_empty() => return print_line(RUN_USAGE, OK),
        Err(message) => return usage(&format!("{message}\n{RUN_USAGE}")),
    };
    let report =
        |value: &Value| print_line(&serde_json::to_string(value).unwrap_or_default(), REFUSED);

    // Compile first: a codemod that does not compile costs no copy.
    let stage = match tempfile::Builder::new().prefix("rue-codemod-").tempdir() {
        Ok(stage) => stage,
        Err(error) => return report(&io_refusal(error)),
    };
    let binary = match compile(&flags.script, stage.path()) {
        Ok(binary) => binary,
        Err(refusal) => return report(&refusal),
    };

    let Ok(cwd) = std::env::current_dir() else {
        return usage("the working directory is unreadable");
    };
    let session = match Session::open(&flags.root, cwd) {
        Ok(session) => session,
        Err(refusal) => return report(&refusal),
    };
    crate::pattern::full_holes(true);

    let mut child = match Command::new(&binary)
        .args(&flags.arguments)
        .env("RUE_TOOL_ROOT", &session.step_root)
        .env("RUE_TOOL_COMMIT", if flags.commit { "1" } else { "0" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            let _ = session.end(false, false, false);
            return report(&io_refusal(format!("starting the codemod: {error}")));
        }
    };
    // A signal ends the codemod and removes its build with the copy.
    let _ended_on_signal = crate::commit::end_on_signal(child.id(), stage.path());
    let mut to_codemod = child.stdin.take().expect("piped");
    let from_codemod = BufReader::new(child.stdout.take().expect("piped"));

    let mut tally = Tally::default();
    // The copy's files after the last call: a read whose files are the same
    // reuses the retained analysis without re-observing them.
    let mut last_seen = None;
    let mut steps = Vec::new();
    let mut step_count = 0usize;
    let mut refused_count = 0usize;
    let mut output = Vec::new();
    let mut output_count = 0usize;
    let mut protocol_error: Option<String> = None;
    // The copy as the last checked edit left it: what differs from it at the
    // end, the codemod wrote itself.
    let mut checked: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    for line in from_codemod.split(b'\n') {
        let Ok(mut line) = line else { break };
        if line.last() == Some(&b'\r') {
            line.pop();
        }
        // A request starts at its marker, which need not start the line:
        // output the codemod `print`ed without a newline comes before it.
        let marker = line.iter().position(|byte| *byte == REQUEST);
        let shown = &line[..marker.unwrap_or(line.len())];
        if marker.is_none() || !shown.is_empty() {
            output_count += 1;
            let text = String::from_utf8_lossy(shown).into_owned();
            let _ = writeln!(std::io::stderr(), "{}", session.outward(&text));
            if output.len() < KEPT_OUTPUT {
                output.push(session.outward(&text));
            }
        }
        let Some(marker) = marker else { continue };
        let line = line[marker..].to_vec();
        step_count += 1;
        let now = session.fingerprint();
        crate::edits::settled(last_seen.as_ref() == Some(&now));
        // A refused edit was checked in the copy and put back: the retained
        // analysis saw it, so the next call must look again.
        let mut stale = false;
        let answer = match answer(&session, &line[1..], step_count, &mut tally) {
            Ok((ran, step, answer)) => {
                stale = step.edits() && !ran.ok;
                if !ran.ok {
                    refused_count += 1;
                }
                if ran.ok && step.edits() {
                    match session.changed() {
                        Ok(now) => checked = now,
                        Err(refusal) => {
                            protocol_error = Some(refusal["message"].to_string());
                        }
                    }
                }
                // Reads that succeed are only counted: a codemod makes many.
                if (!ran.ok || step.edits()) && steps.len() < SHOWN_STEPS {
                    let mut entry =
                        json!({"call": step_count, "tool": step.tool, "ok": ran.ok, "ms": ran.ms});
                    if let (Some(entry), Some(report)) =
                        (entry.as_object_mut(), ran.report.as_object())
                    {
                        if !ran.ok || step.edits() {
                            entry.extend(report.clone());
                        }
                    }
                    steps.push(entry);
                }
                answer
            }
            Err(message) => {
                refused_count += 1;
                encode(
                    "refused",
                    &[vec![
                        "bad-request".to_owned(),
                        message.clone(),
                        String::new(),
                    ]],
                )
            }
        };
        crate::edits::settled(false);
        last_seen = (!stale).then(|| session.fingerprint());
        if to_codemod
            .write_all(answer.as_bytes())
            .and_then(|()| to_codemod.flush())
            .is_err()
        {
            break;
        }
    }
    drop(to_codemod);
    let status = child.wait();
    crate::pattern::full_holes(false);
    let exit_code = status.as_ref().ok().and_then(|status| status.code());
    let mut succeeded = exit_code == Some(0) && protocol_error.is_none();

    // What the codemod wrote itself was never checked: check it now.
    let mut unchecked_writes = None;
    let mut final_check = None;
    if succeeded {
        // Sources the codemod created itself and the program now imports:
        // part of the change, so the check and the commit include them.
        if let Err(refusal) = session.adopt_new_sources() {
            succeeded = false;
            final_check = Some(refusal);
        }
    }
    if succeeded {
        match session.changed() {
            Ok(now) if now != checked => {
                let written = now
                    .iter()
                    .filter(|(path, bytes)| {
                        !checked
                            .iter()
                            .any(|(known, old)| known == path && old == bytes)
                    })
                    .map(|(path, _)| crate::semantic::display_path(path))
                    .collect::<Vec<_>>();
                let mut arguments = Map::new();
                arguments.insert("root".to_owned(), json!(session.step_root));
                let check = cli::dispatch("check", arguments);
                let clean = matches!(&check, Ok(value) if value["success"] == json!(true));
                if !clean {
                    succeeded = false;
                    final_check = Some(match check {
                        Ok(value) => json!({
                            "message": "files the codemod wrote itself do not compile; nothing was written",
                            "diagnostics": value["diagnostics"].as_array().map(|list| list.iter().take(cli::SHOWN_DIAGNOSTICS).cloned().collect::<Vec<_>>()),
                        }),
                        Err(message) => json!({"message": message}),
                    });
                }
                if clean {
                    tally.may_change(
                        "the codemod changed files itself, not through a tool: the program compiles, but nothing checked what that change does",
                    );
                }
                unchecked_writes = Some(written);
            }
            Ok(_) => {}
            Err(refusal) => {
                succeeded = false;
                final_check = Some(refusal);
            }
        }
    }

    let ended = match session.end(succeeded, flags.commit, false) {
        Ok(ended) => ended,
        Err(refusal) => return report(&refusal),
    };
    let mut result = json!({
        "ok": ended.committed || (succeeded && !flags.commit),
        "committed": ended.committed,
        "exitCode": exit_code,
        "calls": step_count,
        "steps": steps,
        "files": ended.files_value(),
        "time": {"ms": started.elapsed().as_millis()},
    });
    if refused_count > 0 {
        result["refusedCalls"] = json!(refused_count);
    }
    if steps.len() == SHOWN_STEPS {
        result["stepsShown"] = json!(SHOWN_STEPS);
    }
    if output_count > 0 {
        result["output"] = json!(output);
        if output_count > output.len() {
            result["moreOutput"] = json!(output_count - output.len());
        }
    }
    if let Some(written) = unchecked_writes {
        result["writtenDirectly"] = json!(written);
    }
    if let Some(check) = final_check {
        result["check"] = check;
    }
    if let Some(error) = &protocol_error {
        result["protocolError"] = json!(error);
    }
    tally.annotate(&mut result);
    result["message"] = json!(match (&ended.commit_refusal, succeeded, flags.commit) {
        (Some(_), _, _) => "the codemod succeeded, but the commit was refused",
        (None, false, _) if exit_code != Some(0) =>
            "the codemod did not exit 0; nothing was written",
        (None, false, _) => "the codemod failed; nothing was written",
        (None, true, false) =>
            "dry run: the codemod succeeded and nothing was written; run again with --commit to write",
        (None, true, true) => "the codemod succeeded and the changed files were written",
    });
    ended.offer(&mut result);
    if let Some(refusal) = ended.commit_refusal.clone() {
        result["commit"] = refusal;
    }
    let text = ended.session_outward(&serde_json::to_string(&result).unwrap_or_default());
    let status = if result["ok"] == json!(true) {
        OK
    } else {
        REFUSED
    };
    let status = print_line(&text, status);
    crate::commit::end_if_signalled();
    status
}

/// Compile the codemod: its directory's Rue files and the `codemod` module
/// staged together, so its own relative imports resolve as they would in
/// place.
fn compile(script: &str, stage: &Path) -> Result<PathBuf, Value> {
    let script_path =
        std::fs::canonicalize(script).map_err(|error| io_refusal(format!("{script}: {error}")))?;
    let directory = script_path.parent().unwrap_or(Path::new("/")).to_path_buf();
    let sources = stage.join("src");
    let mut staged = 0usize;
    stage_directory(&directory, &sources, &mut staged)?;
    for (path, text) in LIBRARY {
        let target = sources.join(path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(io_refusal)?;
        }
        std::fs::write(&target, text).map_err(io_refusal)?;
    }
    let root = sources.join(script_path.file_name().unwrap_or_default());
    let output = stage.join("codemod");
    let compiler = std::env::var("RUE_BINARY").map_err(|_| {
        json!({"refused": "io", "message": "RUE_BINARY is not set; run rue-tool through Buck or set it to the rue compiler"})
    })?;
    let ran = Command::new(compiler)
        .arg("--linker")
        .arg("internal")
        .arg("-o")
        .arg(&output)
        .arg(&root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| io_refusal(format!("running the compiler: {error}")))?;
    if !ran.status.success() {
        let mut text = String::from_utf8_lossy(&ran.stderr).into_owned();
        text.push_str(&String::from_utf8_lossy(&ran.stdout));
        // The compiler names files from the codemod's directory; name them
        // as the caller would, from the working directory.
        let shown = std::env::current_dir()
            .ok()
            .and_then(|cwd| std::fs::canonicalize(cwd).ok())
            .and_then(|cwd| directory.strip_prefix(&cwd).ok().map(Path::to_path_buf))
            .unwrap_or_else(|| directory.clone());
        let mut prefix = shown.to_string_lossy().into_owned();
        if !prefix.is_empty() {
            prefix.push('/');
        }
        let text = text
            .replace(
                &format!("{}/", sources.to_string_lossy()),
                &format!("{}/", directory.to_string_lossy()),
            )
            .replace(" --> ", &format!(" --> {prefix}"));
        return Err(json!({
            "ok": false,
            "refused": "codemod-does-not-compile",
            "message": "the codemod does not compile; nothing ran",
            "diagnostics": text.trim_end(),
        }));
    }
    Ok(output)
}

fn stage_directory(from: &Path, to: &Path, staged: &mut usize) -> Result<(), Value> {
    std::fs::create_dir_all(to).map_err(io_refusal)?;
    let entries = std::fs::read_dir(from).map_err(io_refusal)?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_text = name.to_string_lossy();
        if name_text.starts_with('.') {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            // The toolchain's module always wins over a same-named directory.
            if SKIPPED_DIRECTORIES.contains(&name_text.as_ref()) || name_text == "codemod" {
                continue;
            }
            stage_directory(&path, &to.join(&name), staged)?;
        } else if kind.is_file() && name_text.ends_with(".rue") {
            *staged += 1;
            if *staged > MAX_STAGED_FILES {
                return Err(json!({
                    "refused": "codemod-directory-too-large",
                    "message": format!("the codemod's directory holds more than {MAX_STAGED_FILES} .rue files; put the codemod in a directory of its own"),
                }));
            }
            std::fs::copy(&path, to.join(&name)).map_err(io_refusal)?;
        }
    }
    Ok(())
}

/// Answer one request: run its tool on the copy and encode the result in
/// the view it asks for.
fn answer(
    session: &Session,
    request: &[u8],
    position: usize,
    tally: &mut Tally,
) -> Result<(Ran, Step, String), String> {
    let request: Value = serde_json::from_slice(request)
        .map_err(|error| format!("a request is one JSON object: {error}"))?;
    let Value::Object(mut request) = request else {
        return Err("a request is one JSON object".to_owned());
    };
    let view = match request.remove("view") {
        None => "json".to_owned(),
        Some(Value::String(view)) => view,
        Some(_) => return Err("view must be a string".to_owned()),
    };
    if !["json", "sites", "handles", "text", "outcome"].contains(&view.as_str()) {
        return Err(format!(
            "view must be json, sites, handles, text or outcome, not `{view}`"
        ));
    }
    let tool = request.remove("tool").ok_or("the request needs \"tool\"")?;
    let mut arguments = match request.remove("arguments") {
        None => Map::new(),
        Some(Value::Object(arguments)) => arguments,
        Some(_) => return Err("arguments must be an object".to_owned()),
    };
    if let Some(key) = request.keys().next() {
        return Err(format!(
            "a request takes tool, arguments and view, not `{key}`"
        ));
    }
    arguments.insert("tool".to_owned(), tool);
    let mut step = cli::step(arguments, position, Some(&session.step_root))?;
    // The views need every row, not a page.
    match (view.as_str(), step.tool.as_str()) {
        ("sites", "references" | "find") => {
            step.arguments
                .entry("limit".to_owned())
                .or_insert(json!(u32::MAX));
        }
        ("handles", "outline") => {
            step.arguments.remove("terse");
            step.arguments.insert("references".to_owned(), json!(true));
            step.arguments
                .entry("limit".to_owned())
                .or_insert(json!(u32::MAX));
        }
        _ => {}
    }
    session.localise(&mut step.arguments);
    if let Some(refusal) = crate::bad_arguments(&step.tool, &step.arguments) {
        let ran = Ran {
            ok: false,
            ms: 0,
            report: json!({"refusal": cli::summary(&refusal)}),
            outcome: Ok(refusal),
            new_diagnostics: Vec::new(),
        };
        let text = encode_outcome(session, &ran, &view);
        return Ok((ran, step, text));
    }
    // A refused edit is checked in the copy and left there; the codemod goes
    // on, so put the copy back as it was.
    if step.edits() {
        crate::edits::settled(false);
    }
    let before = if step.edits() {
        Some(
            session
                .state()
                .map_err(|refusal| refusal["message"].to_string())?,
        )
    } else {
        None
    };
    let ran = cli::run_step(&step, tally);
    if !ran.ok
        && let Some(before) = before
    {
        session
            .restore(&before)
            .map_err(|refusal| refusal["message"].to_string())?;
    }
    let text = encode_outcome(session, &ran, &view);
    Ok((ran, step, text))
}

fn encode_outcome(session: &Session, ran: &Ran, view: &str) -> String {
    let value = match &ran.outcome {
        Ok(value) => value.clone(),
        Err(message) => json!({"refused": "bad-arguments", "message": message}),
    };
    let compact =
        |value: &Value| session.outward(&serde_json::to_string(value).unwrap_or_default());
    if !ran.ok {
        let kind = value["refused"]
            .as_str()
            .unwrap_or(if ran.new_diagnostics.is_empty() {
                "refused"
            } else {
                "new-diagnostics"
            })
            .to_owned();
        let message = value["message"].as_str().unwrap_or_default().to_owned();
        return encode("refused", &[vec![kind, message, compact(&value)]]);
    }
    let rows = match view {
        "sites" => site_rows(&value),
        "handles" => handle_rows(&value),
        "text" => text_rows(&value),
        "outcome" => vec![vec![
            value["message"].as_str().unwrap_or_default().to_owned(),
            value["files"]["count"]
                .as_u64()
                .or_else(|| value["files"].as_u64())
                .unwrap_or_default()
                .to_string(),
            compact(&value),
        ]],
        _ => vec![vec![compact(&value)]],
    };
    let rows = rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .map(|field| session.outward(&field))
                .collect()
        })
        .collect::<Vec<Vec<String>>>();
    encode("ok", &rows)
}

/// One row per site of `references` or match of `find`: path, line, column,
/// start and end byte offsets, the site's text, and for `find` its holes
/// as `name`, `text` pairs joined by 0x1F; for `references`, how the site
/// uses the name, and first the declaration's name, marked `definition`.
fn site_rows(value: &Value) -> Vec<Vec<String>> {
    let (groups, find) = match (value["sites"].as_object(), value["matches"].as_object()) {
        (Some(sites), _) => (sites, false),
        (None, Some(matches)) => (matches, true),
        _ => return Vec::new(),
    };
    let mut rows = Vec::new();
    // A reference's declaration comes first, marked `definition`, so a
    // codemod renaming by hand changes it with its uses.
    let definition = &value["definition"];
    if !find && let Some(path) = definition["path"].as_str() {
        let number = |key: &str| definition[key].as_u64().unwrap_or(0);
        let text = std::fs::read(path).unwrap_or_default();
        let (start, end) = (number("start") as usize, number("end") as usize);
        rows.push(vec![
            path.to_owned(),
            number("line").to_string(),
            number("column").to_string(),
            start.to_string(),
            end.to_string(),
            text.get(start..end.max(start))
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default(),
            "definition".to_owned(),
        ]);
    }
    for (path, list) in groups {
        let text = std::fs::read(path).unwrap_or_default();
        for site in list.as_array().into_iter().flatten() {
            let Some(site) = site.as_array() else {
                continue;
            };
            let number = |index: usize| site.get(index).and_then(Value::as_u64).unwrap_or(0);
            let (start, end) = (number(2) as usize, number(3) as usize);
            let slice = text
                .get(start..end.max(start))
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default();
            let extra = if find {
                site.last()
                    .and_then(Value::as_object)
                    .map(|holes| {
                        holes
                            .iter()
                            .flat_map(|(name, text)| {
                                [name.clone(), text.as_str().unwrap_or_default().to_owned()]
                            })
                            .collect::<Vec<_>>()
                            .join("\u{1f}")
                    })
                    .unwrap_or_default()
            } else {
                site.get(4)
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned()
            };
            rows.push(vec![
                path.clone(),
                number(0).to_string(),
                number(1).to_string(),
                start.to_string(),
                end.to_string(),
                slice,
                extra,
            ]);
        }
    }
    rows
}

/// One row per declaration `outline` lists: handle, kind, module,
/// signature, and how many uses the compiler resolved to it.
fn handle_rows(value: &Value) -> Vec<Vec<String>> {
    let columns = value["columns"]
        .as_array()
        .map(|columns| columns.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let column = |row: &[Value], name: &str| {
        columns
            .iter()
            .position(|column| *column == name)
            .and_then(|index| row.get(index))
            .map(|value| match value {
                Value::String(text) => text.clone(),
                Value::Null => String::new(),
                other => other.to_string(),
            })
            .unwrap_or_default()
    };
    let mut rows = Vec::new();
    for (module, list) in value["modules"].as_object().into_iter().flatten() {
        for row in list.as_array().into_iter().flatten() {
            let Some(row) = row.as_array() else { continue };
            rows.push(vec![
                column(row, "handle"),
                column(row, "kind"),
                module.clone(),
                column(row, "signature"),
                column(row, "uses"),
            ]);
        }
    }
    rows
}

/// One row per declaration `show` read: handle, source and location.
fn text_rows(value: &Value) -> Vec<Vec<String>> {
    value["declarations"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|declaration| {
            vec![
                declaration["handle"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                declaration["source"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                declaration["at"].as_str().unwrap_or_default().to_owned(),
            ]
        })
        .collect()
}

fn escape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    for c in field.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn encode(status: &str, rows: &[Vec<String>]) -> String {
    let mut out = format!("{status} {}\n", rows.len());
    for row in rows {
        let fields = row.iter().map(|field| escape(field)).collect::<Vec<_>>();
        out.push_str(&fields.join("\t"));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_escape_what_would_split_them() {
        let text = encode(
            "ok",
            &[vec![
                "a\tb".to_owned(),
                "line\nnext\\".to_owned(),
                String::new(),
            ]],
        );
        assert_eq!(text, "ok 1\na\\tb\tline\\nnext\\\\\t\n");
    }

    #[test]
    fn flags_take_the_script_root_and_its_own_arguments() {
        let flags = parse_flags(&[
            "m.rue".to_owned(),
            "--root".to_owned(),
            "main.rue".to_owned(),
            "--".to_owned(),
            "--commit".to_owned(),
        ])
        .unwrap();
        assert_eq!(flags.script, "m.rue");
        assert_eq!(flags.root, "main.rue");
        assert!(!flags.commit);
        assert_eq!(flags.arguments, ["--commit"]);
        assert!(parse_flags(&["m.txt".to_owned(), "--root=r.rue".to_owned()]).is_err());
        assert!(parse_flags(&["m.rue".to_owned()]).is_err());
    }
}
