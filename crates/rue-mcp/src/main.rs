//! Local stdio MCP adapter for Rue's existing machine-readable authorities.
//!
//! The server deliberately does not embed a compiler pipeline, project loader,
//! diagnostic formatter, error registry, or specification parser. Compile
//! requests execute the real `rue --error-format json` driver; specification
//! queries execute `rue-spec --machine-index`; and explanations project the
//! compiler-owned `rue-error` records directly.

// The list of tools is one `json!`, which takes a step for each of them.
#![recursion_limit = "256"]

mod batch;
mod cli;
mod codemod;
mod commit;
mod edits;
mod pattern;
mod plans;
mod semantic;

use rue_error::{ErrorCode, VERSION, error_code_explanation, error_code_metadata};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Duration;

const PROTOCOL_VERSION: &str = "2026-07-28";
const SERVER_NAME: &str = "rue-mcp";
const PROTOCOL_VERSION_KEY: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES_KEY: &str = "io.modelcontextprotocol/clientCapabilities";
const CLIENT_INFO_KEY: &str = "io.modelcontextprotocol/clientInfo";
const SERVER_INFO_KEY: &str = "io.modelcontextprotocol/serverInfo";
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;
const SERVER_BUSY: i64 = -32000;
const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
const MAX_PRODUCER_STREAM_BYTES: usize = 8 * 1024 * 1024;
/// The compiler recurses through nested source on the stack it is called on.
/// A thread's default is a quarter of a main thread's, too little for the
/// nesting `rue` itself accepts, and an overflow would end the whole server.
const WORKER_STACK: usize = 64 * 1024 * 1024;
const MAX_IN_FLIGHT: usize = 8;
const MAX_CAPTURE_READERS: usize = MAX_IN_FLIGHT * 2;
const CACHE_TTL_MS: u64 = 3_600_000;

static ACTIVE_CAPTURE_READERS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

struct RequestControl {
    state: Mutex<RequestState>,
}

struct RequestState {
    child: Option<Child>,
    phase: RequestPhase,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestPhase {
    Open,
    Cancelled,
    ResponseClaimed,
}

type Requests = Arc<Mutex<HashMap<String, Arc<RequestControl>>>>;

/// A request's entry in the registry, which holds its id.
struct Registered {
    requests: Requests,
    key: String,
    control: Arc<RequestControl>,
}

impl Registered {
    /// Free the id, if this request still has it: once it is free, a later
    /// request may have the same one.
    fn release(&self) {
        let mut active = self.requests.lock().expect("request registry poisoned");
        if active
            .get(&self.key)
            .is_some_and(|control| Arc::ptr_eq(control, &self.control))
        {
            active.remove(&self.key);
        }
    }
}

thread_local! {
    /// The id of the request this worker thread is handling.
    static CURRENT_REQUEST: std::cell::RefCell<Option<Value>> = const { std::cell::RefCell::new(None) };
    /// That request's cancellation state.
    static CURRENT_CONTROL: std::cell::RefCell<Option<Arc<RequestControl>>> = const { std::cell::RefCell::new(None) };
}

/// Claim the current request's response before a tool writes the caller's
/// files: false when the request was already cancelled, in which case
/// nothing may be written. Once claimed, a later cancellation no longer
/// applies, and the response reports the write.
pub(crate) fn claim_current_request() -> bool {
    CURRENT_CONTROL.with(|current| {
        current
            .borrow()
            .as_ref()
            .is_none_or(|control| claim_response_for_dispatch(control))
    })
}

/// The workspace builds with `panic = "abort"`, so a panic in any request
/// ends the server. Before it does, answer the panicking request with an
/// error, so the client is not left waiting, and stop every in-flight
/// request's child process, so none outlives the server.
fn install_panic_hook(output: Output, requests: Requests) {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if semantic::in_background() {
            default(info);
            semantic::outlive_background_panic();
        }
        let message = info
            .payload()
            .downcast_ref::<&str>()
            .map(|text| (*text).to_owned())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "panic".to_owned());
        if let Some(id) = CURRENT_REQUEST.with(|current| current.borrow().clone())
            && let Ok(mut output) = output.try_lock()
        {
            let response = rpc_error(
                id,
                INTERNAL_ERROR,
                format!("rue-mcp panicked while handling this request and is exiting: {message}"),
            );
            let _ = serde_json::to_writer(&mut *output, &response);
            let _ = output.write_all(b"\n");
            let _ = output.flush();
        }
        // Never block here: the panicking thread may hold a request's
        // state lock, its own included.
        if let Ok(active) = requests.try_lock() {
            for control in active.values() {
                try_cancel_control(control);
            }
        }
        default(info);
        semantic::end();
    }));
}
type Output = Arc<Mutex<Box<dyn Write + Send>>>;

enum IncomingMessage {
    Eof,
    TooLarge,
    Bytes(Vec<u8>),
}

fn main() {
    // `rue-tool call|script|tools|help|primer`, or `rue-mcp <mode>`; with no
    // mode this is the MCP server.
    if let Some(status) = cli::run(env::args_os().collect()) {
        let _ = io::stdout().flush();
        semantic::end();
        std::process::exit(status);
    }
    commit::handle_signals();
    let output: Output = Arc::new(Mutex::new(Box::new(io::stdout())));
    let requests: Requests = Arc::new(Mutex::new(HashMap::new()));
    let shutting_down = Arc::new(AtomicBool::new(false));
    let mut workers = Vec::new();
    let mut input = io::stdin().lock();
    install_panic_hook(Arc::clone(&output), Arc::clone(&requests));
    if let Some(root) = root_option() {
        semantic::warm(&root);
    }

    loop {
        reap_finished(&mut workers);
        let bytes = match read_message(&mut input) {
            Ok(IncomingMessage::Eof) => break,
            Ok(IncomingMessage::TooLarge) => {
                write_response(
                    &output,
                    rpc_error(
                        Value::Null,
                        INVALID_REQUEST,
                        format!("MCP message exceeds {MAX_MESSAGE_BYTES} bytes"),
                    ),
                );
                continue;
            }
            Ok(IncomingMessage::Bytes(bytes)) => bytes,
            Err(error) => {
                write_response(
                    &output,
                    rpc_error(Value::Null, INTERNAL_ERROR, error.to_string()),
                );
                break;
            }
        };
        let message = match serde_json::from_slice::<Value>(&bytes) {
            Ok(request) => request,
            Err(error) => {
                write_response(&output, rpc_error(Value::Null, -32700, error.to_string()));
                continue;
            }
        };
        let Some(object) = message.as_object() else {
            write_response(
                &output,
                rpc_error(Value::Null, INVALID_REQUEST, "request must be an object"),
            );
            continue;
        };
        // JSON-RPC notifications never receive responses, including when
        // malformed. Only a fully valid cancellation may mutate request state.
        if object.get("id").is_none() && object.contains_key("method") {
            if object.get("method").and_then(Value::as_str) == Some("notifications/cancelled") {
                let _ = cancel_request(&message, &requests);
            }
            continue;
        }
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || !object.get("method").is_some_and(Value::is_string)
        {
            write_response(
                &output,
                rpc_error(
                    object.get("id").cloned().unwrap_or(Value::Null),
                    INVALID_REQUEST,
                    "malformed JSON-RPC request or notification",
                ),
            );
            continue;
        }

        let id = object.get("id").cloned().unwrap_or(Value::Null);
        if !valid_id(&id) {
            write_response(
                &output,
                rpc_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "id must be a string or number",
                ),
            );
            continue;
        }
        let key = id_key(&id);
        let control = Arc::new(RequestControl {
            state: Mutex::new(RequestState {
                child: None,
                phase: RequestPhase::Open,
            }),
        });
        // The registry is never locked while writing: a worker frees its id
        // with the output locked.
        let refused = {
            let mut active = requests.lock().expect("request registry poisoned");
            if active.contains_key(&key) {
                Some((INVALID_REQUEST, "duplicate in-flight request id"))
            } else if active.len() >= MAX_IN_FLIGHT {
                Some((SERVER_BUSY, "too many in-flight requests"))
            } else {
                active.insert(key.clone(), Arc::clone(&control));
                None
            }
        };
        if let Some((code, message)) = refused {
            write_response(&output, rpc_error(id, code, message));
            continue;
        }

        let output = Arc::clone(&output);
        let requests = Arc::clone(&requests);
        let shutting_down = Arc::clone(&shutting_down);
        let worker = thread::Builder::new().stack_size(WORKER_STACK);
        let worker = worker.spawn(move || {
            let id = message.get("id").cloned().unwrap_or(Value::Null);
            CURRENT_REQUEST.with(|current| *current.borrow_mut() = Some(id));
            CURRENT_CONTROL.with(|current| *current.borrow_mut() = Some(Arc::clone(&control)));
            let root = named_root(&message).map(str::to_owned);
            let registered = Registered {
                requests,
                key,
                control: Arc::clone(&control),
            };
            dispatch(
                message,
                output,
                control,
                Arc::clone(&shutting_down),
                &registered,
            );
            // One that was cancelled has no response.
            registered.release();
            // Analyse the program this call is about, unless the call has, so
            // that the next one finds the analysis ready.
            if let Some(root) = root.filter(|_| !shutting_down.load(Ordering::Relaxed)) {
                semantic::warm(&root);
            }
        });
        workers.push(worker.expect("a thread for a request"));
    }

    shutting_down.store(true, Ordering::Relaxed);
    for control in requests.lock().expect("request registry poisoned").values() {
        cancel_control(control);
    }
    for worker in workers {
        let _ = worker.join();
    }
    semantic::end();
}

fn read_message(reader: &mut impl BufRead) -> io::Result<IncomingMessage> {
    let mut bytes = Vec::new();
    let mut too_large = false;
    let mut saw_input = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if saw_input {
                Ok(if too_large {
                    IncomingMessage::TooLarge
                } else {
                    IncomingMessage::Bytes(bytes)
                })
            } else {
                Ok(IncomingMessage::Eof)
            };
        }
        saw_input = true;
        let consumed = available
            .iter()
            .position(|byte| *byte == b'\n')
            .map_or(available.len(), |index| index + 1);
        if !too_large {
            if bytes.len().saturating_add(consumed) > MAX_MESSAGE_BYTES {
                too_large = true;
                bytes.clear();
            } else {
                bytes.extend_from_slice(&available[..consumed]);
            }
        }
        let found_newline = available.get(consumed.wrapping_sub(1)) == Some(&b'\n');
        reader.consume(consumed);
        if found_newline {
            return Ok(if too_large {
                IncomingMessage::TooLarge
            } else {
                IncomingMessage::Bytes(bytes)
            });
        }
    }
}

fn reap_finished(workers: &mut Vec<thread::JoinHandle<()>>) {
    let mut index = 0;
    while index < workers.len() {
        if workers[index].is_finished() {
            let worker = workers.swap_remove(index);
            let _ = worker.join();
        } else {
            index += 1;
        }
    }
}

fn dispatch(
    request: Value,
    output: Output,
    control: Arc<RequestControl>,
    shutting_down: Arc<AtomicBool>,
    registered: &Registered,
) {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let response = match validate_request(&request) {
        Err(response) => response,
        Ok(method) => match method {
            "server/discover" => rpc_result(id, discover_result()),
            "tools/list" => rpc_result(id, tools_result()),
            "resources/list" => rpc_result(
                id,
                json!({"ttlMs": CACHE_TTL_MS, "cacheScope": "public", "resources": [{"uri": PRIMER_URI, "name": "rue-for-agents", "description": "Rue for agents who know Rust, and which tool fits which job.", "mimeType": "text/markdown"}]}),
            ),
            "resources/read" => {
                let uri = request.pointer("/params/uri").and_then(Value::as_str);
                if uri == Some(PRIMER_URI) {
                    rpc_result(
                        id,
                        json!({"ttlMs": CACHE_TTL_MS, "cacheScope": "public", "contents": [{"uri": PRIMER_URI, "mimeType": "text/markdown", "text": PRIMER}]}),
                    )
                } else {
                    rpc_error(id, INVALID_PARAMS, "unknown resource uri")
                }
            }
            "tools/call" => {
                // Debug builds only: lets the protocol test exercise the
                // panic hook.
                if cfg!(debug_assertions)
                    && env::var("RUE_MCP_TEST_PANIC_TOOL").ok().as_deref()
                        == request.pointer("/params/name").and_then(Value::as_str)
                {
                    panic!("RUE_MCP_TEST_PANIC_TOOL");
                }
                let result = call_tool(&request, id.clone(), &control, &shutting_down);
                // A cancelled request is no longer awaited by its sender. MCP
                // 2026-07-28 forbids any later response for that request.
                if result.is_null() {
                    return;
                }
                if result.get("jsonrpc").is_some() {
                    result
                } else {
                    rpc_result(id, result)
                }
            }
            _ => rpc_error(id, METHOD_NOT_FOUND, "method not found"),
        },
    };
    if claim_response_for_dispatch(&control) {
        // A client may use the id again as soon as it has read the response,
        // so it is free before there is any of that to read.
        write_response_after(&output, response, || registered.release());
    }
    // A signal that arrived during a commit ends the server now that the
    // commit has been reported.
    commit::end_if_signalled();
}

/// The root source a tool call names.
fn named_root(request: &Value) -> Option<&str> {
    if request["method"] != "tools/call" {
        return None;
    }
    request.pointer("/params/arguments/root")?.as_str()
}

fn validate_request(request: &Value) -> Result<&str, Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let Some(object) = request.as_object() else {
        return Err(rpc_error(id, INVALID_REQUEST, "request must be an object"));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(rpc_error(id, INVALID_REQUEST, "jsonrpc must be 2.0"));
    }
    if !valid_id(&id) {
        return Err(rpc_error(
            Value::Null,
            INVALID_REQUEST,
            "id must be a string or number",
        ));
    }
    let Some(method) = object.get("method").and_then(Value::as_str) else {
        return Err(rpc_error(id, INVALID_REQUEST, "method must be a string"));
    };
    let Some(params) = object.get("params").and_then(Value::as_object) else {
        return Err(rpc_error(id, INVALID_PARAMS, "params must be an object"));
    };
    let Some(meta) = params.get("_meta").and_then(Value::as_object) else {
        return Err(rpc_error(id, INVALID_PARAMS, "params._meta is required"));
    };
    let Some(requested_version) = meta.get(PROTOCOL_VERSION_KEY).and_then(Value::as_str) else {
        return Err(rpc_error(
            id,
            INVALID_PARAMS,
            format!("params._meta.{PROTOCOL_VERSION_KEY} must be a string"),
        ));
    };
    if requested_version != PROTOCOL_VERSION {
        return Err(rpc_error_data(
            id,
            UNSUPPORTED_PROTOCOL_VERSION,
            "unsupported MCP protocol version",
            json!({
            "supported": [PROTOCOL_VERSION],
            "requested": requested_version,
            }),
        ));
    }
    if let Err(error) = validate_request_metadata(meta) {
        return Err(rpc_error(id, INVALID_PARAMS, error));
    }
    if let Err(error) = validate_method_params(method, params) {
        return Err(rpc_error(id, INVALID_PARAMS, error));
    }
    Ok(method)
}

fn validate_request_metadata(meta: &Map<String, Value>) -> Result<(), String> {
    let capabilities = meta
        .get(CLIENT_CAPABILITIES_KEY)
        .and_then(Value::as_object)
        .ok_or_else(|| format!("params._meta.{CLIENT_CAPABILITIES_KEY} must be an object"))?;
    for name in [
        "elicitation",
        "experimental",
        "extensions",
        "roots",
        "sampling",
    ] {
        if capabilities
            .get(name)
            .is_some_and(|value| !value.is_object())
        {
            return Err(format!("client capability {name} must be an object"));
        }
    }
    for (capability, members) in [
        ("elicitation", &["form", "url"][..]),
        ("sampling", &["context", "tools"][..]),
    ] {
        if let Some(object) = capabilities.get(capability).and_then(Value::as_object) {
            for member in members {
                if object.get(*member).is_some_and(|value| !value.is_object()) {
                    return Err(format!(
                        "client capability {capability}.{member} must be an object"
                    ));
                }
            }
        }
    }
    for capability in ["experimental", "extensions"] {
        if let Some(object) = capabilities.get(capability).and_then(Value::as_object) {
            if object.values().any(|value| !value.is_object()) {
                return Err(format!(
                    "client capability {capability} values must be objects"
                ));
            }
        }
    }
    if let Some(client_info) = meta.get(CLIENT_INFO_KEY) {
        let Some(client_info) = client_info.as_object() else {
            return Err(format!("params._meta.{CLIENT_INFO_KEY} must be an object"));
        };
        if !client_info.get("name").is_some_and(Value::is_string)
            || !client_info.get("version").is_some_and(Value::is_string)
        {
            return Err(format!(
                "params._meta.{CLIENT_INFO_KEY} requires string name and version"
            ));
        }
        for field in ["description", "title", "websiteUrl"] {
            if client_info
                .get(field)
                .is_some_and(|value| !value.is_string())
            {
                return Err(format!(
                    "params._meta.{CLIENT_INFO_KEY}.{field} must be a string"
                ));
            }
        }
        if let Some(icons) = client_info.get("icons") {
            if !valid_icons(icons) {
                return Err(format!(
                    "params._meta.{CLIENT_INFO_KEY}.icons entries are invalid"
                ));
            }
        }
    }
    if meta
        .get("progressToken")
        .is_some_and(|token| !valid_id(token))
    {
        return Err("params._meta.progressToken must be a string or number".to_string());
    }
    if let Some(level) = meta.get("io.modelcontextprotocol/logLevel") {
        let valid = level.as_str().is_some_and(|level| {
            [
                "alert",
                "critical",
                "debug",
                "emergency",
                "error",
                "info",
                "notice",
                "warning",
            ]
            .contains(&level)
        });
        if !valid {
            return Err("params._meta.io.modelcontextprotocol/logLevel is invalid".to_string());
        }
    }
    Ok(())
}

fn validate_method_params(method: &str, params: &Map<String, Value>) -> Result<(), String> {
    match method {
        "resources/read" => {
            if !params.get("uri").is_some_and(Value::is_string) {
                return Err("params.uri must be a string".to_string());
            }
        }
        "tools/list" => {
            if params
                .get("cursor")
                .is_some_and(|cursor| !cursor.is_string())
            {
                return Err("params.cursor must be a string".to_string());
            }
        }
        "tools/call" => {
            if !params.get("name").is_some_and(Value::is_string) {
                return Err("params.name must be a string".to_string());
            }
            if params
                .get("arguments")
                .is_some_and(|arguments| !arguments.is_object())
            {
                return Err("params.arguments must be an object".to_string());
            }
            if params
                .get("requestState")
                .is_some_and(|state| !state.is_string())
            {
                return Err("params.requestState must be a string".to_string());
            }
            if let Some(responses) = params.get("inputResponses") {
                let Some(responses) = responses.as_object() else {
                    return Err("params.inputResponses must be an object".to_string());
                };
                if responses
                    .values()
                    .any(|response| !valid_input_response(response))
                {
                    return Err(
                        "params.inputResponses values must be valid MCP input results".to_string(),
                    );
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn valid_input_response(response: &Value) -> bool {
    let Some(response) = response.as_object() else {
        return false;
    };
    let create_message = response.get("content").is_some_and(valid_sampling_content)
        && response.get("model").is_some_and(Value::is_string)
        && matches!(
            response.get("role").and_then(Value::as_str),
            Some("assistant" | "user")
        )
        && response
            .get("stopReason")
            .is_none_or(|value| value.is_string())
        && response.get("_meta").is_none_or(Value::is_object);
    let roots = response.get("roots").is_some_and(|roots| {
        roots.as_array().is_some_and(|roots| {
            roots.iter().all(|root| {
                root.as_object().is_some_and(|root| {
                    root.get("uri").is_some_and(valid_root_uri)
                        && root.get("name").is_none_or(Value::is_string)
                        && root.get("_meta").is_none_or(Value::is_object)
                })
            })
        })
    });
    let elicitation = matches!(
        response.get("action").and_then(Value::as_str),
        Some("accept" | "cancel" | "decline")
    ) && response.get("content").is_none_or(|content| {
        content.as_object().is_some_and(|content| {
            content.values().all(|value| {
                value.is_string()
                    || value.is_number()
                    || value.is_boolean()
                    || value
                        .as_array()
                        .is_some_and(|items| items.iter().all(Value::is_string))
            })
        })
    });
    create_message || roots || elicitation
}

fn valid_sampling_content(content: &Value) -> bool {
    if let Some(items) = content.as_array() {
        return items.iter().all(valid_sampling_content_block);
    }
    valid_sampling_content_block(content)
}

fn valid_sampling_content_block(content: &Value) -> bool {
    let Some(content) = content.as_object() else {
        return false;
    };
    if content.get("_meta").is_some_and(|value| !value.is_object()) {
        return false;
    }
    match content.get("type").and_then(Value::as_str) {
        Some("text") => {
            content.get("text").is_some_and(Value::is_string)
                && content.get("annotations").is_none_or(valid_annotations)
        }
        Some("image" | "audio") => {
            content.get("data").is_some_and(Value::is_string)
                && content.get("mimeType").is_some_and(Value::is_string)
                && content.get("annotations").is_none_or(valid_annotations)
        }
        Some("tool_use") => {
            content.get("id").is_some_and(Value::is_string)
                && content.get("name").is_some_and(Value::is_string)
                && content.get("input").is_some_and(Value::is_object)
        }
        Some("tool_result") => {
            content.get("toolUseId").is_some_and(Value::is_string)
                && content.get("isError").is_none_or(Value::is_boolean)
                && content.get("content").is_some_and(|items| {
                    items
                        .as_array()
                        .is_some_and(|items| items.iter().all(valid_tool_result_content))
                })
        }
        _ => false,
    }
}

fn valid_tool_result_content(content: &Value) -> bool {
    if valid_basic_content(content) {
        return true;
    }
    let Some(content) = content.as_object() else {
        return false;
    };
    if content.get("_meta").is_some_and(|value| !value.is_object())
        || content
            .get("annotations")
            .is_some_and(|value| !valid_annotations(value))
    {
        return false;
    }
    match content.get("type").and_then(Value::as_str) {
        Some("resource_link") => {
            content.get("name").is_some_and(Value::is_string)
                && content.get("uri").is_some_and(valid_uri)
                && content.get("title").is_none_or(Value::is_string)
                && content.get("description").is_none_or(Value::is_string)
                && content.get("mimeType").is_none_or(Value::is_string)
                && content.get("icons").is_none_or(valid_icons)
                && content.get("size").is_none_or(Value::is_number)
        }
        Some("resource") => content.get("resource").is_some_and(valid_resource_contents),
        _ => false,
    }
}

fn valid_basic_content(content: &Value) -> bool {
    let Some(content) = content.as_object() else {
        return false;
    };
    if content.get("_meta").is_some_and(|value| !value.is_object())
        || content
            .get("annotations")
            .is_some_and(|value| !valid_annotations(value))
    {
        return false;
    }
    match content.get("type").and_then(Value::as_str) {
        Some("text") => content.get("text").is_some_and(Value::is_string),
        Some("image" | "audio") => {
            content.get("data").is_some_and(Value::is_string)
                && content.get("mimeType").is_some_and(Value::is_string)
        }
        _ => false,
    }
}

fn valid_resource_contents(resource: &Value) -> bool {
    resource.as_object().is_some_and(|resource| {
        resource.get("uri").is_some_and(valid_uri)
            && resource.get("mimeType").is_none_or(Value::is_string)
            && resource.get("_meta").is_none_or(Value::is_object)
            && (resource.get("text").is_some_and(Value::is_string)
                || resource.get("blob").is_some_and(Value::is_string))
    })
}

fn valid_icons(icons: &Value) -> bool {
    icons.as_array().is_some_and(|icons| {
        icons.iter().all(|icon| {
            icon.as_object().is_some_and(|icon| {
                icon.get("src").is_some_and(valid_uri)
                    && icon.get("mimeType").is_none_or(Value::is_string)
                    && icon.get("sizes").is_none_or(|sizes| {
                        sizes
                            .as_array()
                            .is_some_and(|sizes| sizes.iter().all(Value::is_string))
                    })
                    && matches!(
                        icon.get("theme").map(Value::as_str),
                        None | Some(Some("dark" | "light"))
                    )
            })
        })
    })
}

fn valid_uri(uri: &Value) -> bool {
    uri.as_str().is_some_and(valid_uri_str)
}

fn valid_uri_str(uri: &str) -> bool {
    let Some((scheme, remainder)) = uri.split_once(':') else {
        return false;
    };
    let _ = remainder;
    matches!(scheme.as_bytes().first(), Some(b'a'..=b'z' | b'A'..=b'Z'))
        && scheme
            .bytes()
            .skip(1)
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'))
        && !uri.bytes().any(|byte| byte.is_ascii_whitespace())
}

fn valid_root_uri(uri: &Value) -> bool {
    uri.as_str()
        .is_some_and(|uri| uri.starts_with("file://") && valid_uri_str(uri))
}

fn valid_annotations(annotations: &Value) -> bool {
    annotations.as_object().is_some_and(|annotations| {
        annotations.get("audience").is_none_or(|audience| {
            audience.as_array().is_some_and(|audience| {
                audience
                    .iter()
                    .all(|role| matches!(role.as_str(), Some("assistant" | "user")))
            })
        }) && annotations.get("lastModified").is_none_or(Value::is_string)
            && annotations.get("priority").is_none_or(|priority| {
                priority
                    .as_f64()
                    .is_some_and(|priority| (0.0..=1.0).contains(&priority))
            })
    })
}

/// What an agent needs before its first call.
const INSTRUCTIONS: &str = "Rue tools. Read `primer` once before writing Rue: it differs from Rust (`.` not `::`). Rename, change a signature or add a field with rename / change-signature / add-field, not text edits. Before a change: impact, not grep. Similar sites: find, then rewrite, with $holes. Constant family to enum: introduce-enum. Primitive to a named type: introduce-newtype. Read declarations with outline and show, not files; change them with edit, op patch if small. Tools only check; `commit` the plan, or pass commit: true. Use newDiagnostics, not compile-and-fix. Batch in one `script`. help {tool}: full docs.";

fn discover_result() -> Value {
    json!({
        "resultType": "complete",
        "supportedVersions": [PROTOCOL_VERSION],
        "capabilities": {"tools": {}, "resources": {}},
        "instructions": INSTRUCTIONS,
        "ttlMs": CACHE_TTL_MS,
        "cacheScope": "public",
    })
}

/// The Rue primer for agents (docs/process/rue-for-agents.md).
const PRIMER: &str = include_str!("rue_for_agents.md");

/// The resource URI the primer is served under.
const PRIMER_URI: &str = "rue://primer";

/// The root source of the program to analyse as the server starts, where it
/// is told one: `--root PATH`, or else the variable `RUE_MCP_ROOT`.
fn root_option() -> Option<String> {
    let arguments = env::args_os().collect::<Vec<_>>();
    let option = arguments
        .windows(2)
        .find(|pair| pair[0] == "--root")
        .map(|pair| pair[1].clone());
    option
        .or_else(|| env::var_os("RUE_MCP_ROOT"))?
        .into_string()
        .ok()
        .filter(|root| !root.is_empty())
}

/// Whether the server exposes one `rue` tool with an `op` argument instead
/// of one tool per operation (`--surface single`), for comparing the two.
fn single_surface() -> bool {
    static SINGLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    // `--surface` configures the server; a command-line mode has none.
    if cli::active() {
        return false;
    }
    *SINGLE.get_or_init(|| {
        // `args_os`: a non-UTF-8 argument must not panic.
        let arguments = env::args_os().collect::<Vec<_>>();
        arguments
            .windows(2)
            .any(|pair| pair[0] == "--surface" && pair[1] == "single")
            || arguments
                .iter()
                .any(|argument| argument == "--surface=single")
    })
}

/// One terse line per tool for the default list, saying when to use it;
/// `help` returns the long description and the fully described schema.
const SHORT_DESCRIPTIONS: &[(&str, &str)] = &[
    ("compile", "Compile root .rue to an executable."),
    ("check", "Diagnostics of root .rue."),
    ("explain-error", "Explain an E-code."),
    (
        "definition",
        "The declaration of a name, or of path+line+column.",
    ),
    ("references", "Every use of a name, or of path+line+column."),
    (
        "impact",
        "Before a change: names' source and uses by role, and tests.",
    ),
    ("rename", "Rename everywhere (name, or path+line+column)."),
    (
        "change-signature",
        "Reorder, add or drop parameters, and fix every call.",
    ),
    (
        "add-field",
        "Add a struct field, with its value in every literal.",
    ),
    ("remove-field", "Remove a field nothing reads."),
    (
        "add-variant",
        "Add an enum variant, with an arm in every match.",
    ),
    ("remove-variant", "Remove a variant nothing builds."),
    ("set-visibility", "Make declarations pub or private."),
    (
        "move",
        "Move declarations to another module, fixing uses and imports.",
    ),
    ("move-file", "Rename or move a .rue file, fixing imports."),
    (
        "extract-function",
        "Move statements or an expression into a new function.",
    ),
    (
        "inline-function",
        "Put a function's body at its calls, and remove it.",
    ),
    ("extract-variable", "Name an expression."),
    ("inline-variable", "Put a variable's value at its uses."),
    (
        "change-return-type",
        "Change a return type, values (wrap: W { v: $value }) and calls (call: $call.v).",
    ),
    (
        "extract-struct",
        "Move fields into a new struct in one field.",
    ),
    (
        "inline-struct",
        "Put a struct's fields in place of its field.",
    ),
    ("convert-to-method", "Make f(x, a) be x.f(a)."),
    ("convert-to-function", "Make x.m(a) be m(x, a)."),
    ("outline", "Find declarations by name or module."),
    ("show", "Read declarations, not files."),
    (
        "edit",
        "Change declarations. This and every tool with commit only checks unless commit: true.",
    ),
    ("find", "Search code by shape, with $holes."),
    ("rewrite", "Replace what a pattern finds, by template."),
    ("introduce-enum", "Turn integer constants into an enum."),
    ("introduce-newtype", "Give a primitive value a named type."),
    (
        "split-field",
        "Split a field that holds two kinds of value.",
    ),
    ("commit", "Write what a dry run checked, by its plan."),
    ("script", "Many calls in one; its edits are all or nothing."),
    ("error-metadata", "All error codes (large)."),
    ("spec", "Spec rules by section, specId, errorCode or query."),
    (
        "primer",
        "Rue for Rust users, and which tool fits. Read it first.",
    ),
    ("help", "Full docs of one tool, or every tool's usage."),
];

/// How a target is named.
const NAME_FORMS: &str = "f, T.method, T.field, E.Variant or file.rue::f";

/// How change-signature names the function it changes.
const FUNCTION_FORMS: &str = "f, T.method, file.rue::f, a glob *_x.rue::f, or a list";

/// The tool whose listed schema says how a target is named, which the others
/// name in the same forms.
const NAMING_TOOL: &str = "show";

/// How the listed schema writes the arguments that are lists of objects: one
/// line each, where their schemas take a fifth of the list.
const SHAPES: &[(&str, &str)] = &[
    (
        "changes",
        "[{name, params: [names kept, in order, or {name, type, default}], remove?: [names]}]",
    ),
    ("sites", "[{in: f, value}]"),
    (
        "ops",
        "[{op: patch, handle, old, new}], or replace: handle, source; replace-body: handle, body; insert: after or module, source; delete: handle",
    ),
    ("rules", "[{pattern, template?}]"),
    ("steps", "[{tool, ...its arguments}]"),
];

/// The listed form of a schema: types, required keys, enums and the argument
/// shapes only. The other prose, the range and length bounds and the
/// closed-object markers stay in the detailed schema, which `help` returns
/// and the server validates every call against.
fn without_detail(schema: &Value, naming: bool) -> Value {
    const DETAIL: &[&str] = &[
        "description",
        "minimum",
        "maximum",
        "minLength",
        "minItems",
        "pattern",
        "uniqueItems",
        "additionalProperties",
        "examples",
    ];
    // One or a list: the list form stands for both.
    if let Some(list) = schema["anyOf"]
        .as_array()
        .and_then(|forms| forms.iter().find(|form| form["type"] == "array"))
    {
        return without_detail(list, naming);
    }
    match schema {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, value)| {
                    let hint = naming && key.as_str() == "description" && *value == NAME_FORMS;
                    hint || !DETAIL.contains(&key.as_str())
                })
                .map(|(key, value)| {
                    // The keys of a `properties` map are property names, not
                    // keywords: keep every one, whatever it is called.
                    let value = match (key.as_str(), value) {
                        ("properties", Value::Object(properties)) => Value::Object(
                            properties
                                .iter()
                                .map(|(name, property)| {
                                    let shape = SHAPES.iter().find(|(shaped, _)| shaped == name);
                                    let property = match shape {
                                        Some((_, shape)) => json!({"type": "array", "items": {}, "description": shape}),
                                        None => without_detail(property, naming),
                                    };
                                    (name.clone(), property)
                                })
                                .collect(),
                        ),
                        _ => without_detail(value, naming),
                    };
                    (key.clone(), value)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// Tools the list leaves out, which are served and which `help` documents:
/// `spec` and `explain-error` answer the same questions in less.
const UNLISTED_TOOLS: &[&str] = &["error-metadata"];

/// Options most calls never need. The listed schema leaves them out, so the
/// list stays small; the server still accepts and validates them, and `help`
/// documents them.
const UNLISTED_OPTIONS: &[&str] = &[
    "after",
    "before",
    "bind",
    "copies",
    "role",
    "path",
    "line",
    "column",
    "in",
    "kind",
    "terse",
    "exclude",
    "form",
    "lines",
    "makePub",
    "paths",
    "placeholder",
    "offset",
    "field",
    "keep",
    "fallback",
    "variants",
    "query",
    "diff",
    "allowUnchecked",
    "allowUnreached",
    "allowDropChange",
    "allowTypeChange",
    "includeStd",
    "unverified",
    "with",
    "verbose",
    "limit",
    "full",
    "sourceManifest",
    "preview",
    "target",
    "optimization",
];

fn listed_schema(schema: &Value, naming: bool) -> Value {
    let mut listed = without_detail(schema, naming);
    if let Some(Value::Object(properties)) = listed.get_mut("properties") {
        // An optional argument here may be a required one there.
        let required = schema["required"].as_array();
        properties.retain(|name, _| {
            !UNLISTED_OPTIONS.contains(&name.as_str())
                || required.is_some_and(|required| required.iter().any(|key| key == name))
        });
    }
    listed
}

/// Annotations without the hints that equal MCP's defaults (not read-only,
/// destructive, not idempotent, open-world), which say nothing when sent.
fn without_default_hints(annotations: &Value) -> Value {
    const DEFAULTS: &[(&str, bool)] = &[
        ("readOnlyHint", false),
        ("destructiveHint", true),
        ("idempotentHint", false),
        ("openWorldHint", true),
    ];
    // The destructive and idempotent hints mean nothing for a read-only tool.
    let read_only = annotations["readOnlyHint"] == json!(true);
    match annotations {
        Value::Object(object) => Value::Object(
            object
                .iter()
                .filter(|(key, value)| {
                    let default = DEFAULTS
                        .iter()
                        .any(|(name, default)| key.as_str() == *name && **value == json!(default));
                    let moot =
                        read_only && matches!(key.as_str(), "destructiveHint" | "idempotentHint");
                    !default && !moot
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn tools_result() -> Value {
    let detailed = detailed_tools();
    let tools = detailed["tools"].as_array().cloned().unwrap_or_default();
    if single_surface() {
        let ops = tools
            .iter()
            .filter_map(|tool| tool["name"].as_str())
            .collect::<Vec<_>>();
        return json!({"ttlMs": CACHE_TTL_MS, "cacheScope": "public", "tools": [tool(
            "rue",
            "All Rue operations: {op, ...that op's arguments}. op help with {tool} documents one; op primer teaches Rue.",
            json!({
                "type": "object",
                "properties": {"op": {"enum": ops}},
                "required": ["op"],
                "additionalProperties": true
            }),
        )]});
    }
    let compact = tools
        .into_iter()
        .filter(|entry| !UNLISTED_TOOLS.iter().any(|name| entry["name"] == *name))
        .map(|mut entry| {
            let name = entry["name"].as_str().unwrap_or_default().to_owned();
            if let Some((_, short)) = SHORT_DESCRIPTIONS.iter().find(|(tool, _)| *tool == name) {
                entry["description"] = json!(short);
            }
            entry["inputSchema"] = listed_schema(&entry["inputSchema"], name == NAMING_TOOL);
            entry["annotations"] = without_default_hints(&entry["annotations"]);
            entry
        })
        .collect::<Vec<_>>();
    json!({"ttlMs": CACHE_TTL_MS, "cacheScope": "public", "tools": compact})
}

/// Every tool with its long description and fully described schema.
fn detailed_tools() -> Value {
    json!({"ttlMs": CACHE_TTL_MS, "cacheScope": "public", "tools": [
        tool("compile", "Compile a single Rue root module with the canonical filesystem driver.", compile_schema(true)),
        tool("check", "Check a single Rue root module without retaining an executable.", compile_schema(false)),
        tool("explain-error", "Return the compiler-owned explanation for an E-code.", json!({
            "type": "object", "properties": {"code": {"type": "string", "pattern": "^E[0-9]{4}$"}}, "required": ["code"], "additionalProperties": false
        })),
        tool("definition", "Jump to the declaration a name resolves to. Use instead of grep to find where something is defined. Example: {root, name: \"Type::method\"}.", program_schema(&[])),
        tool("references", "Find every use of a function, method, field, variant, local or parameter across all modules, including ones grep would confuse (same-named locals, fields, strings). Covers type names, enum variants and match arms; use before changing a type or enum. One call returns all sites grouped by file, each with its role: a field that += changes is update, one of which a part is assigned part, one lent inout (which may write it) inout. Example: {root, name: \"Scenario.demands\"}.", program_schema(&[
            ("limit", json!({"type": "integer", "description": "Default 200."})),
            ("verbose", json!({"type": "boolean", "description": "Include source lines."})),
        ])),
        tool("impact", "What a change to a declaration would touch, in one call instead of searches and reads: for each name its source, its uses by role, each with the line it is on, and the tests that reach it. A struct: literals (with the value one copies its fields from), functions that take, return or hold it, and reads and writes per field. An enum: matches (and whether one has an arm for the rest), builds and arms per variant. A function or method: callers, calls, and where it is a value. A field: writes (+= is a read too; a place lent inout is marked may write), reads, inits. A constant: uses. Each group has count, files and its first rows (8 by default); role with offset and limit pages one group. Rows marked not checked are in code the compiler cannot check; unverified lists names the compiler could not resolve. Read-only. Example: {root, name: [\"Entity\", \"physics.rue::step\", \"World.tick\"]}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": one_or_more("f, T, T.method, T.field, E.Variant, a constant or file.rue::f, or a list of up to 20."),
                "role": {"enum": semantic::IMPACT_ROLES, "description": "Only this group of uses."},
                "offset": {"type": "integer", "minimum": 0, "description": "With role: the row to start at, as next says."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Rows of each group. Default 8, or 40 with role."}
            },
            "required": ["root", "name"],
            "additionalProperties": false
        })),
        tool("rename", "Rename a function, method, field, struct, enum, variant, local, parameter or module binding everywhere in one call. Covers type names, enum variants and match arms; use before changing a type or enum. Named constants and match-pattern bindings are refused. A field, method or variant rename reports same-named member-position tokens the compiler records no resolution for under possibleCaptures, with a behaviour note. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: \"old\", newName: \"new\", commit: true}.", program_schema(&[
            ("newName", json!({"type": "string"})),
            ("commit", json!({"type": "boolean"})),
            ("allowUnchecked", json!({"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."})),
            ("diff", json!({"type": "boolean", "description": "Return the diff, not just changed lines."})),
            ("unverified", json!({"enum": ["refuse", "include", "skip"], "description": "For tokens spelled like the old name that the compiler cannot resolve: refuse (default), rename them too, or leave them."})),
        ])),
        tool("change-signature", "Change function parameters and update every call site in one call: reorder, drop, or add with a default argument. name takes several functions, as a list or a glob over handles such as *_rules.rue::evaluate, changed together with one check. An added parameter's default is one Rue expression written as in the function's module and evaluated at each call; other modules reach its names through their import of that module, and a name that module does not declare means what each caller means by it. mode passes it as borrow or inout. sites gives some calls another value by where they are written: {in: \"suite.rue::run\", value: \"settings\"}. behaviour notes values evaluated at each call, and arguments with side effects that move or are dropped, and starts with a BEHAVIOUR CHANGE where destructors run differently. Refused: needs-decision (a name that does not reach a call, or means something else there; a removed by-value parameter with a destructor, which allowDropChange: true accepts), function-reference, unverified-sites, capture. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, changes: [{name: \"routing.rue::path_weight\", params: [\"scenario\", \"mode\", \"path\", \"now\"]}], commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "changes": {"type": "array", "items": {"type": "object", "properties": {
                    "name": one_or_more(FUNCTION_FORMS),
                    "params": {"type": "array", "description": "New order: existing names, or {name, type, default} to add", "items": {"anyOf": [
                        {"type": "string"},
                        {"type": "object", "properties": {
                            "name": {"type": "string"},
                            "type": {"type": "string", "description": "Written as in the function's module."},
                            "mode": {"enum": ["borrow", "inout"], "description": "How it is passed; the calls are written to match. By value without it."},
                            "default": {"type": "string", "description": "What each call passes: a Rue expression written as in the function's module, without borrow or inout."},
                            "sites": sites("calls")
                        }, "required": ["name", "type", "default"], "additionalProperties": false}
                    ]}},
                    "remove": {"type": "array", "items": {"type": "string"}, "description": "Parameters to drop (omitting one without this is refused)."}
                }, "required": ["name", "params"], "additionalProperties": false}},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Calls in code the compiler cannot check: generic functions nothing calls, ones with errors. Default refuse; include changes those whose written name leads to the function and lists the rest; skip leaves all of them, where they no longer compile."},
                "allowDropChange": {"type": "boolean", "description": "Remove a by-value parameter whose type has or holds a destructor (drop fn), although that changes whether or when it runs."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "changes"],
            "additionalProperties": false
        })),
        tool("add-field", "Add a field to a struct and give every literal of it a value, in one call: each literal the compiler resolves to the struct, by its name, an alias or Self, in functions, methods and tests, gets field: default, in declaration order when the literal follows it. default is one Rue expression, written as in the struct's own module; other modules reach its names through their import of that module. It is evaluated at each literal, so use a literal or a call of a named constant. sites gives some literals another value by where they are written: {in: \"Vehicle.new\" or \"tests.rue::*\", value}. A literal that is clearly a copy of another value (every field, or all but a quarter of six or more, from that one value) copies the new field from it too (f: x.f) when its type can be copied; behaviour says so first, sites.carriedAt lists them, and copies: \"default\" gives them the default instead. Others that copy half of the fields get the default and are listed in sites.maybeCopies; copies: \"carry\" carries it there too. Functions that read every field (equality, hashing, printing) are in review as well: they compile but may need the new field. A type with a destructor (drop fn) is reported first in behaviour as a BEHAVIOUR CHANGE. Refused: needs-decision (a name that does not reach a site, or means something else there), not-copy, name-taken, unverified-sites. Dry run by default; commit: true writes only if it compiles cleanly. Fields have no visibility of their own. Example: {root, type: \"Vehicle\", field: \"fuel\", fieldType: \"u64\", default: \"0\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "type": {"type": "string", "description": "The struct: T or file.rue::T."},
                "field": {"type": "string", "description": "The new field's name."},
                "fieldType": {"type": "string", "description": "Its type, written as in the struct's module."},
                "default": {"type": "string", "description": "The value every literal gets: a Rue expression written as in the struct's module."},
                "after": {"type": "string", "description": "The field to put it after. Default last."},
                "before": {"type": "string", "description": "Or the field to put it before."},
                "sites": sites("literals"),
                "copies": {"enum": ["default", "carry"], "description": "Which literals that copy another value field by field copy the new field too. Left out: those that are clearly copies, if the new field's type can be copied. carry: those copying half of the fields, whatever the type. default: none."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Literals in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include changes them too; skip leaves them, where they no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "type", "field", "fieldType", "default"],
            "additionalProperties": false
        })),
        tool("remove-field", "Remove a struct's field and its initializer in every literal. Refused with still-read while anything reads or writes the field, listing where, and with needs-decision when an initializer does more than give a value (a call, arithmetic that can panic) or the field's type has or holds a destructor (drop fn), which would no longer run or run at another time: allowDropChange: true accepts that. Comparisons of whole values are listed in review. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, field: \"Vehicle.fuel\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "field": {"type": "string", "description": "T.field or file.rue::T.field."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Literals and uses of the name in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include removes the initializers there; skip leaves that code alone, where it no longer compiles."},
                "allowDropChange": {"type": "boolean", "description": "Remove a field whose type has or holds a destructor (drop fn), although that changes whether or when it runs."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "field"],
            "additionalProperties": false
        })),
        tool("add-variant", "Add a variant to an enum and an arm in every match that needs one, in one call: each match that names the enum's variants and has no arm for all other values, in functions, methods and tests, also where the enum is nested in another variant's payload. The arm goes in declaration order when the arms follow it, and is spelled as its neighbours are. default is what every new arm gives, one Rue expression written as in the enum's own module; sites gives some matches another value by where they are written: {in: \"Shape.area\" or \"tests.rue::*\", value}. Without default, the matches no sites entry selects are refused as needs-decision, which lists them. bind names the payload's values for use in the values given; the rest are written _. A match with an arm for all other values, such as _, compiles as it is and takes the new variant there: it is listed in review, and gets its own arm when sites selects it. Comparisons with a variant of the enum are in review too. Refused: needs-decision, name-taken, not-an-enum, unverified-sites. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, type: \"Shape\", variant: \"Square(i32)\", bind: [\"side\"], default: \"side * side\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "type": {"type": "string", "description": "The enum: E or file.rue::E."},
                "variant": {"type": "string", "description": "The new variant, Name or Name(T, U), its types written as in the enum's module."},
                "bind": {"type": "array", "items": {"type": "string"}, "description": "A name for each value of its payload, which default and sites values may use."},
                "default": {"type": "string", "description": "What each new arm gives: a Rue expression written as in the enum's module."},
                "after": {"type": "string", "description": "The variant to put it after. Default last."},
                "before": {"type": "string", "description": "Or the variant to put it before."},
                "sites": sites("matches"),
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Matches in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include changes them too; skip leaves them, where they no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "type", "variant"],
            "additionalProperties": false
        })),
        tool("remove-variant", "Remove an enum's variant and every match arm whose pattern names it, at any depth; the removed arms are listed in review. Refused with still-built while anything uses the variant as a value, == included, listing where: change that first, in the same script if you like. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, variant: \"Shape.Square\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "variant": {"type": "string", "description": "E.Variant or file.rue::E.Variant."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Arms and uses of the name in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include removes the arms there; skip leaves that code alone, where it no longer compiles."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "variant"],
            "additionalProperties": false
        })),
        tool("set-visibility", "Make functions, types and constants pub, or private. In Rue a private item can be used by every file of its own directory, so pub: false is refused with still-used-outside, listing where, only while another directory uses it. Methods, fields and variants have no visibility of their own and go with their type. already lists what was in that state. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: \"geometry/*.rue::clip_*\", pub: false, commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": one_or_more("f, T, file.rue::f, or a glob such as file.rue::f_*, or a list of them. A glob selects functions, types and constants; main and an import are selected by name."),
                "pub": {"type": "boolean", "description": "true for pub, false for private."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "skip"], "description": "With pub: false, uses from other directories in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; skip leaves that code alone, where it no longer compiles."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name", "pub"],
            "additionalProperties": false
        })),
        tool("move", "Move functions, types and constants to another module of the program, existing or new: a type goes with its methods and its drop fn, everything with its comments, in the order it was written. Every use is written for the new place, in the old file, the other files and the tests, and so are the names inside what moves; the imports both need are added, and those now unused are listed in imports.nowUnused, not removed. What another directory uses becomes pub (Rue's private is per directory). Refused, with the sites: needs-pub when what moves uses something private to another directory (makePub: true makes that pub), needs-decision when a local or another name is in the way (bindings names an import), name-taken, not-movable (an import, main), unverified-sites, file-exists, outside-project. Imports may be cyclic in Rue; a new cycle is mentioned. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: [\"route_cost\", \"Route\"], to: \"src/routing.rue\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": one_or_more("f, T, file.rue::f, or a glob such as file.rue::route_*, or a list of them. A glob selects functions, types and constants."),
                "to": {"type": "string", "description": "The module's file, relative to the working directory like every path. A file that does not exist is created, in a directory that does."},
                "with": {"type": "array", "items": {"type": "string"}, "minItems": 1, "description": "More declarations to take along, such as the private helpers a result suggests."},
                "makePub": {"type": "boolean", "description": "Make pub what the moved code uses and could not reach from the new directory."},
                "bindings": {"type": "object", "additionalProperties": {"type": "string"}, "examples": [{"routing.rue": "r"}], "description": "Names for added imports, by module: {\"routing.rue\": \"r\"}. Default the file's name."},
                "after": {"type": "string", "description": "The declaration of the target to put them after. Default last, before any tests."},
                "before": {"type": "string", "description": "Or the declaration to put them before."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Uses in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include changes them too; skip leaves them, where they no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name", "to"],
            "additionalProperties": false
        })),
        tool("move-file", "Rename a module's file, or move it to another directory of the project, and write every @import for it. Every import in the files the program reads changes (others are listed in notImported), and when the directory does, so do the file's own relative imports. The names the imports are bound to stay. Rue's private is per directory: needs-pub lists what is private and would no longer be shared, and makePub: true makes it pub. Refused: not-movable (the program's root, a symbolic link), not-in-program, file-exists, no-such-directory (none is created), outside-project. Only imports are rewritten: a build file or a document that names the file is not. Dry run by default; commit: true writes the new file, then removes the old one, only if it compiles cleanly. Example: {root, from: \"src/model.rue\", to: \"src/world/model.rue\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "from": {"type": "string", "description": "The file, relative to the working directory like every path."},
                "to": {"type": "string", "description": "Where it goes: a file that does not exist, in a directory that does."},
                "makePub": {"type": "boolean", "description": "Make pub what the file and the directory it leaves use of each other."},
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "from", "to"],
            "additionalProperties": false
        })),
        tool("extract-function", "Move statements, or one expression, of a function, method or test into a new function beside it, and call that. The code moves as it is written, comments included. The locals it uses become parameters, passed by what the compiler recorded of each use: by value when it is moved or is a plain number or bool, borrow when it is only read, inout when it is changed. A local it declares and the rest uses becomes the result. With self, Self or a type function's parameters in it, the new function is a method of the same type. behaviour notes locals with a destructor that are now dropped earlier. Refused, with the sites: nothing-selected, not-a-whole-part, leaves-function (a return, ?, break or continue that would leave the new function instead), several-results, not-a-value (a place that is written to or lent), name-taken, needs-decision (a type the tool cannot write: give it in types), not-analysed (the compiler cannot check the function). To put it in another module, follow with move in a script. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, in: \"Router.route\", from: \"let mut best\", to: \"best = cost;\", name: \"cheapest\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "in": {"type": "string", "description": "The function it is in: f, T.method (Box.get too, where fn Box returns the type), file.rue::f, test name or file.rue::test name."},
                "snippet": {"type": "string", "description": "The statements or the expression, as written, found once in the code; whitespace differences are tolerated, and comments and strings do not count. Or give from and to, or lines."},
                "from": {"type": "string", "description": "With to: a snippet, found once, in which the first statement starts."},
                "to": {"type": "string", "description": "The first snippet at or after from's in which the last statement ends."},
                "lines": {"type": "array", "items": {"type": "integer", "minimum": 1}, "description": "Or [first, last]: the file's line numbers of whole statements."},
                "name": {"type": "string", "description": "The new function's name."},
                "pub": {"type": "boolean", "description": "Make it pub."},
                "types": {"type": "object", "additionalProperties": {"type": "string"}, "examples": [{"x": "T"}], "description": "Types the tool cannot write, by local, and result for the result: {\"x\": \"T\"}."},
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "in", "name"],
            "additionalProperties": false
        })),
        tool("inline-function", "Put a function's or method's body where it is called, and remove the function when no call is left and it is not pub (another program may call it; keep: false removes that too). Arguments are evaluated once and in order: a name or constant goes where the parameter was, in parentheses where they are needed, and one that computes or has effects becomes a let. A call that is a whole statement becomes the body's statements, unless one of their names is in use there or the body owns something with a destructor, which keeps its braces so that it is dropped when it was; any other call becomes an expression or a block. Names of the function's module are reached through the file's import of it. sites rows say what each call became. Refused: recursive, function-reference (it is used as a value, or keep: false and a constant is another name for it), leaves-function (a return or ? in the body, where the call is not what its caller returns), capture (a local hides a name the body uses), needs-import, not-supported, not-analysed, unverified-sites. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: \"routing.rue::clamp\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": {"type": "string", "description": "The function: f, T.method or file.rue::f."},
                "sites": one_or_more("Only the calls inside these: f, T.method, test NAME, file.rue, or a glob such as file.rue::*, or a list of them. The function stays while calls are left."),
                "keep": {"type": "boolean", "description": "true keeps the function even when no call is left; false removes it even if it is pub. By default a pub one stays, and keptBecause says why."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Calls in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include inlines them too; skip leaves them and the function."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name"],
            "additionalProperties": false
        })),
        tool("extract-variable", "Give an expression of a function, method or test a name: a let before its statement, and the name where the expression was. all: true does so for every place in the function that is written the same, where the value is the same: where nothing that it reads may change between the first place and that one, as the calls in between show, and left says of every other place why it was left as it was. The let goes into the smallest block around them; in a match arm without a block it gets one. The type is written only where the expression does not say it, such as for a number that is not an i32. Refused, with the site: not-an-expression, not-a-value (a place that is written to or lent, or no value), not-always-evaluated (after && or in an else if, when evaluating it first could trap or do something), evaluated-again (in the condition of a loop that changes it), order (something before it in its statement and it affect each other), name-taken, needs-decision (give the type), ambiguous (give line, or all), not-analysed. behaviour notes a trap that now comes first, or a destructor that now runs at the end of the block. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, in: \"Router.route\", snippet: \"self.costs.get_or(i, 0)\", name: \"cost\", all: true, commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "in": {"type": "string", "description": "The function it is in: f, T.method (Box.get too, where fn Box returns the type), file.rue::f, test name or file.rue::test name."},
                "snippet": {"type": "string", "description": "The expression, as written; whitespace differences are tolerated."},
                "name": {"type": "string", "description": "The variable's name."},
                "all": {"type": "boolean", "description": "Every place that is written the same and has the same value, not just the one."},
                "line": {"type": "integer", "minimum": 1, "description": "The file's line number, when the snippet is in the function more than once; with all, the first to look at."},
                "type": {"type": "string", "description": "The variable's type, when the tool cannot write it."},
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "in", "snippet", "name"],
            "additionalProperties": false
        })),
        tool("inline-variable", "Put the value of a let where its variable is used, in parentheses where they are needed, and remove the let. A value that does something, moves what it reads or has a destructor must be used once, always, and with nothing before the use that affects it; any other value may be used any number of times, while nothing that it reads may have changed, as the calls in between show. A value that nothing uses is removed, or kept as a statement when it does something, calls what may trap or has a destructor. Refused, with the site: assigned (the variable gets another value or is lent inout), used-again, evaluated-again (its use is in a loop), not-always-evaluated, order (something in between may change it), capture (a name in the value means something else there), needs-type (a value whose type only the let gives), not-a-place (a method borrows it), ambiguous (several lets of that name: give line), not-supported, not-analysed. behaviour notes a trap that now comes later, and a destructor that runs earlier. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, in: \"Router.route\", name: \"cost\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "in": {"type": "string", "description": "The function it is in: f, T.method (Box.get too, where fn Box returns the type), file.rue::f, test name or file.rue::test name."},
                "name": {"type": "string", "description": "The variable."},
                "line": {"type": "integer", "minimum": 1, "description": "The file's line number of its let, when the function has several."},
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "in", "name"],
            "additionalProperties": false
        })),
        tool("change-return-type", "Give functions another return type and rewrite every value they return and every call. type is the new type. wrap is put around each returned value, which is $value: each return, and the end of the body through if, match and blocks. A function that returned nothing returns wrap of () where it ended, and its wrap needs no $value. call is put around each call, which is $call; sites gives some calls other text. Without wrap or call the values or the calls stay as they are, and newDiagnostics says which no longer fit. wrap, call and type are written as in the function's own module; a call in another module gets model.default() for default(). name takes several functions or a glob, all changed together and checked once. A call in a returned value gets both, one inside the other. Refused, with the site: type-change (a number beside a value or a call would be of another type; allowTypeChange: true allows it), needs-decision (a name in wrap or call does not reach, or a local hides it), function-reference (used as a value), unverified-sites, conflicting-calls, not-supported. behaviour says how many ? still return early without wrap. Dry run by default. Example: {root, name: \"parse_port\", type: \"Parsed\", wrap: \"Parsed { value: $value, ok: true }\", call: \"$call.value\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": one_or_more(FUNCTION_FORMS),
                "type": {"type": "string", "description": "The new return type, as written in the function's module. () for none."},
                "wrap": {"type": "string", "description": "An expression with one $value, for each value returned: Wrapped { value: $value }."},
                "call": {"type": "string", "description": "An expression with one $call, for each call: $call.value, or unwrap($call)."},
                "sites": {"type": "array", "description": "Other text for some calls.", "items": {
                    "type": "object",
                    "properties": {
                        "in": {"type": "string", "description": "Where the calls are: f, T.method, test name, file.rue, or a glob."},
                        "value": {"type": "string", "description": "As call, written as it is at that call: $call? or $call."}
                    },
                    "required": ["in", "value"],
                    "additionalProperties": false
                }},
                "allowTypeChange": {"type": "boolean", "description": "Numbers beside the values and the calls may become of another type."},
                "unverified": {"type": "string", "enum": ["refuse", "include", "skip"], "description": "Calls in code the compiler did not resolve. Default refuse."},
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name", "type"],
            "additionalProperties": false
        })),
        tool("extract-struct", "Move some fields of a struct into a new struct, which the old one holds in one field, and change every place that uses them, in one call: t.x becomes t.name.x wherever it is read, written or lent; a literal gets name: Into { .. } around those fields; a copy of all of them from one variable, or a field of one, becomes name: t.name when the new struct is @copy; a struct pattern takes the new field and a second let takes that apart. The new struct is declared in front of the old one with the fields' comments, pub if the old one is, and @copy if the old one is or all it holds can be copied. Other files name it as they name the old one, through their import. Fields that are apart in a literal are put next to each other: refused as needs-decision where evaluating one sooner could show. behaviour says when destructors run in another order and when code measures the layout. Refused: needs-decision, name-taken, unknown-field, unverified-sites, not-supported (@repr). Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, type: \"Body\", fields: [\"x\", \"y\"], into: \"Point\", name: \"at\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "type": {"type": "string", "description": "The struct: T or file.rue::T."},
                "fields": {"type": "array", "items": {"type": "string"}, "description": "The fields to move, in any order; they keep that of the declaration."},
                "into": {"type": "string", "description": "The new struct's name."},
                "name": {"type": "string", "description": "The name of the one field that holds it."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Uses in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include changes them too; skip leaves them, where they no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "type", "fields", "into", "name"],
            "additionalProperties": false
        })),
        tool("inline-struct", "Replace a field that holds a struct with that struct's own fields, the reverse of extract-struct, and change every place that uses it, in one call: t.at.x becomes t.x wherever it is read, written or lent; a literal's at: Point { x: 1, y: 2 } becomes x: 1, y: 2, and at: p becomes x: p.x, y: p.y when the struct is @copy; a pattern's at: _ becomes x: _, y: _. Where the value is used whole, one is built from the fields if the struct is @copy. The fields are declared where the one was, in their order, so nothing is evaluated or dropped in another order. The inner struct stays declared. Refused: needs-decision, which lists the places that use the value whole and cannot build one; name-taken (both structs have a field of one name), not-a-struct, other-module (a type that the outer struct's file cannot name), unverified-sites, not-supported (@repr, a destructor of its own, linear). Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, field: \"Body.at\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "field": {"type": "string", "description": "The field: T.field or file.rue::T.field."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Uses in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include changes them too; skip leaves them, where they no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "field"],
            "additionalProperties": false
        })),
        tool("convert-to-method", "Make a function with a parameter of a struct type a method of that struct, and rewrite every call: f(borrow x, a) becomes x.f(a). The parameter becomes self, borrow self or inout self, and its uses in the body self. self says which parameter; left out, the first of a struct type. The function moves to the end of the struct with its doc comment; the struct has to be in the same module (move the function there first, in one script). Constants that only give the function another name are removed. Refused as needs-decision, which lists the calls: where a lent argument is no place, as a method's receiver must be, or the argument would be evaluated before others that could tell. Refused too: comptime-parameter (a type parameter), function-reference (used as a value), name-taken, not-a-struct, other-module, unverified-sites. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: \"area\", self: \"shape\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": {"type": "string", "description": "The function: f or file.rue::f."},
                "self": {"type": "string", "description": "The parameter that becomes self. Default the first of a struct type."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Calls in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include changes those whose written name leads to the function and lists the rest; skip leaves all of them."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name"],
            "additionalProperties": false
        })),
        tool("convert-to-function", "Make a method a function of its struct's module, and rewrite every call: x.m(a) becomes m(borrow x, a), with the mode that the method takes self in. The function is put after the struct with the method's doc comment, and is pub if the struct is; other files call it through their import of the module, or get an import of it. self names its first parameter (default the struct's name in lower case), newName the function. Refused: not-a-method (no self), name-taken, needs-decision (a local of that name at a call, or generic code that calls methods of other types there too), unverified-sites. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: \"Shape.area\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": {"type": "string", "description": "The method: T.m or file.rue::T.m."},
                "self": {"type": "string", "description": "The name of the parameter that self becomes. Default the struct's name in lower case, shape for Shape."},
                "newName": {"type": "string", "description": "The function's name, where the method's does not do."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "Calls of methods of this name in functions the compiler cannot check: generic ones nothing calls, ones with errors. Default refuse; include and skip leave those whose receiver's type is not known."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name"],
            "additionalProperties": false
        })),
        tool("outline", "The program as a map: every declaration (functions, structs, enums, consts, fields, variants, methods) as a row of handle, kind and one-line signature, grouped by module. It lists what is written, without type-checking it: check says whether the program compiles. Use instead of reading files to find what to change; handles work in show, edit, definition, references and rename. A whole program is large: filter by name, kind or module, or pass terse for handles only, grouped by kind (without a filter it leaves out fields, variants and imports and counts them in omitted). Without a filter, a program whose outline is over 8 KB is summed up: names with their lines by module and kind, and where that is too much as well, kinds counted in omitted or per module; terse: false gives rows to 24 KB. Example: {root, name: \"route\", kind: \"fn\", terse: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "module": {"type": "string", "description": "Only this module: a path or path suffix."},
                "name": {"type": "string", "description": "Only names (Type.method included) that contain this, case ignored; with * or ?, that match it whole. A module in front, pool.rue::Pool.*, looks only there."},
                "kind": {"enum": ["fn", "method", "assoc", "type", "struct", "enum", "const", "field", "variant", "mod"], "description": "Only this kind, as the rows name it; fn covers method and assoc too, type struct and enum; mod is an import."},
                "terse": {"type": "boolean", "description": "Handles only, grouped by module and kind."},
                "references": {"type": "boolean", "description": "Add a use count per row."},
                "includeStd": {"type": "boolean", "description": "Include standard-library declarations."},
                "limit": {"type": "integer", "description": "Rows returned. Default 2000."},
                "offset": {"type": "integer", "description": "Rows skipped, for the rest of a cut one."}
            },
            "required": ["root"],
            "additionalProperties": false
        })),
        tool("show", "Read declarations by handle, several in one call: exact source, form: \"dense\" for comment-free tokens or form: \"signature\" for the header alone, with the use count and the declarations a function calls. lines: [first, last] reads part of one declaration by file line number. Long results end in truncated and more, which say how to read on. Use instead of reading files. Example: {root, handles: [\"Router.route\", \"Scenario\"]}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "handles": {"type": "array", "items": {"type": "string", "description": NAME_FORMS}, "minItems": 1, "description": "Handles from outline."},
                "form": {"enum": ["source", "dense", "signature"], "description": "Default source."},
                "lines": {"type": "array", "items": {"type": "integer", "minimum": 1}, "description": "[first, last] file line numbers, for one handle."},
                "includeStd": {"type": "boolean", "description": "Allow standard-library declarations."}
            },
            "required": ["root", "handles"],
            "additionalProperties": false
        })),
        tool("edit", "Change the program by declaration handle, no paths or line numbers: patch, replace, replace-body, insert and delete in one transaction. patch is the cheapest for a small change: it replaces old, a snippet found once in the declaration (or count times), with new, or puts new after or before a snippet; whitespace differences are tolerated and all of a transaction's snippets are found in the text before it. Leads with behaviour (unchanged or may-change) and one change per declaration (added, removed, signature, body, layout-only). Dry run by default; commit: true writes only if it compiles cleanly. Delete is refused while uses remain. Renames go through rename. splice replaces bytes start..end of path, which must read old (offsets from references or find), for edits a program computes. Example: {root, ops: [{op: \"patch\", handle: \"Router.cost\", old: \"a + b\", new: \"a - b\"}, {op: \"replace-body\", handle: \"Router.route\", body: \"{ 0 }\"}, {op: \"insert\", after: \"Router.route\", source: \"fn reset(mutate self) {}\"}], commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "ops": {"type": "array", "minItems": 1, "items": {"type": "object", "properties": {
                    "op": {"enum": ["patch", "replace", "replace-body", "insert", "delete", "splice"]},
                    "handle": {"type": "string"},
                    "old": {"type": "string", "description": "patch: the snippet to replace, whole tokens, as show prints it. splice: the exact text at start..end."},
                    "path": {"type": "string", "description": "splice: the file, as tools print it."},
                    "start": {"type": "integer", "minimum": 0, "description": "splice: first byte offset."},
                    "end": {"type": "integer", "minimum": 0, "description": "splice: byte offset past the end."},
                    "new": {"type": "string", "description": "patch: the text to put there. Empty removes old."},
                    "before": {"type": "string", "description": "patch: the snippet to put new before, instead of old."},
                    "count": {"type": "integer", "minimum": 1, "description": "patch: how many matches to change. Default 1."},
                    "source": {"type": "string", "description": "replace: one declaration of the same kind and name. insert: one or more declarations."},
                    "body": {"type": "string", "description": "replace-body: the block, braces included."},
                    "after": {"type": "string", "description": "insert: the handle of the declaration to follow (a method stays in its type). patch: the snippet to put new after, instead of old."},
                    "module": {"type": "string", "description": "insert: append to this module instead."}
                }, "required": ["op"], "additionalProperties": false}},
                "commit": {"type": "boolean"},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."},
                "unverified": {"enum": ["refuse", "include", "skip"], "description": "delete: same-named tokens the compiler cannot resolve. Default refuse; include counts them as uses; skip ignores them."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "allowUnreached": {"type": "boolean", "description": "Commit although edited functions could not be type-checked: generic ones nothing calls, ones that had errors."}
            },
            "required": ["root", "ops"],
            "additionalProperties": false
        })),
        tool("find", "Structural search: find every expression matching a Rue pattern with $holes, ignoring strings, comments and layout. Example: {root, rules: [{pattern: \"$s.locations.get_or($i, model.empty_location())\"}]}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "rules": {"type": "array", "items": {"type": "object", "properties": {"pattern": {"type": "string"}}, "required": ["pattern"], "additionalProperties": false}},
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Only files whose path ends with one of these, compared by whole path components."},
                "exclude": {"type": "array", "items": {"type": "string"}, "description": "Skip files whose path ends with one of these, compared by whole path components."},
                "in": one_or_more("Only code inside these: f, T, T.method, test NAME, file.rue, or a glob such as system_*.rue::evaluate."),
                "limit": {"type": "integer", "description": "Default 50."}
            },
            "required": ["root", "rules"],
            "additionalProperties": false
        })),
        tool("rewrite", "Rewrite every match of one or more $hole patterns with a template in one call, e.g. migrate an API call shape across all modules. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, rules: [{pattern: \"$s.locations.get_or($i, model.empty_location())\", template: \"model.location_at(borrow $s, $i)\"}], exclude: [\"model.rue\"], commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "rules": {"type": "array", "items": {"type": "object", "properties": {"pattern": {"type": "string"}, "template": {"type": "string"}}, "required": ["pattern", "template"], "additionalProperties": false}},
                "paths": {"type": "array", "items": {"type": "string"}, "description": "Only files whose path ends with one of these, compared by whole path components."},
                "exclude": {"type": "array", "items": {"type": "string"}, "description": "Skip files whose path ends with one of these, compared by whole path components."},
                "in": one_or_more("Only code inside these: f, T, T.method, test NAME, file.rue, or a glob such as system_*.rue::evaluate."),
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "rules"],
            "additionalProperties": false
        })),
        tool("introduce-enum", "Turn a family of integer constant functions (fn MODE_COST() -> u64 { 1 }) into an enum in one call: declares the enum where the first constant is, replaces each constant call with its variant, retypes every local, parameter, field and result the values flow into (followed through resolved uses, not text), turns if-chains testing one place against the constants into matches, and removes the constants. A value used as a number (arithmetic, ordering, indexing, an intrinsic) or a value of unknown origin flowing in is refused as needsDecision, listed with the reason; a literal that equals a constant's value becomes its variant, and placeholder names a new variant for the one value that matches none (keeps behaviour) or an existing variant to merge it into (a requested behaviour change, flagged behaviourChanged, not checked). Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, prefix: \"MODE_\", name: \"Mode\", placeholder: \"Unset\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": {"type": "string", "description": "The enum's name."},
                "constants": {"type": "array", "items": {"type": "string"}, "description": "The constant functions, by name (f or file.rue::f); or give prefix."},
                "prefix": {"type": "string", "minLength": 1, "description": "Every editable function whose name starts with this, e.g. MODE_."},
                "variants": {"type": "array", "items": {"type": "string"}, "description": "Variant names in constant order; by default the constant name without the common prefix, in CamelCase (KIND_HEADLINE becomes Headline)."},
                "placeholder": {"type": "string", "description": "For the value that flows into the family but equals no constant (a placeholder default): a new variant name adds a variant and keeps behaviour; an existing variant merges the value into it, a requested behaviour change the tool does not check (reported as behaviourChanged)."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "skip"], "description": "Places that may use what is retyped in functions the compiler cannot analyse: a generic nothing calls, or one with errors. Default refuse; skip leaves them, where they may no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name"],
            "additionalProperties": false
        })),
        tool("introduce-newtype", "Wrap a primitive in a named single-field @copy struct (struct Name { value: u64 }) and retype every slot its values flow into from the seeds, in one call. Seeds are fields (T.field), functions (their result) or parameters (f(param)); values are followed through resolved uses (let, assignment, argument, field initializer, return); a list whose elements are all such values gets the type for them. A plain value flowing in is wrapped (Name { value: x }); a wrapped value used as a number, compared with a plain value, or passed where a plain value is expected is unwrapped (x.value), so behaviour never changes; slots the tool cannot retype (std, outside the root, other types, main's result) stay plain. When the type goes further than you meant, spread says how it got to each slot and keep stops it there; advice asks about a slot that something of another kind goes into too; if that is a field, split-field gives each kind its own first. constants in advice is ready to pass; alsoConsider lists slots left plain that hold only such values. likelyAlso lists parameters that get such values only through a cast, where the retyping stops: add those that hold one to seeds. The result lists retyped slots and wrap and unwrap sites. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, name: \"StrId\", field: \"raw\", seeds: [\"Pool.intern\", \"Location.id\"], commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "name": {"type": "string", "description": "The new type's name."},
                "seeds": {"type": "array", "items": {"type": "string"}, "description": "T.field, f (its result) or f(param): the slots that should hold the new type; all written as the same primitive. A glob takes every parameter and result of that type whose name fits: Pool.* (all of Pool's), Pool.*(id), pool.rue::*; *.name takes fields; seeded in the result says what each took, and keep leaves some out."},
                "field": {"type": "string", "description": "The wrapped field's name; default value."},
                "constants": {"type": "object", "additionalProperties": {"type": "string"}, "examples": [{"18446744073709551615": "NO_STR"}], "description": "Values to name, each with its name: {\"0\": \"NONE\"} declares const NONE: Name beside the type and writes it wherever a 0 would be wrapped or compared, as a literal or through a constant."},
                "fallback": {"type": "string", "examples": ["NO_STR"], "description": "One of the names in constants, written also for any other constant that is there only for want of a value: the default of ids.get_or(i, 0), the other arm of if found { id } else { 0 }, or what a variable starts as. What is found there changes; fallbacks lists the places."},
                "keep": {"type": "array", "items": {"type": "string"}, "examples": [["Pool.*", "Entry.value"]], "description": "Slots that stay the plain type: T.field, f (its result), f(x) (a parameter or variable), a type or file.rue for all in it, or a glob (Pool.*, file.rue::*). The spread stops there, and values are wrapped or unwrapped where they cross."},
                "commit": {"type": "boolean"},
                "unverified": {"enum": ["refuse", "skip"], "description": "Places that may use what is retyped in functions the compiler cannot analyse: a generic nothing calls, or one with errors. Default refuse; skip leaves them, where they may no longer compile."},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "name", "seeds"],
            "additionalProperties": false
        })),
        tool("split-field", "Split a field that holds two kinds of value (Token.value: a number, or the id of a name) in two, and move every use of one kind to the new field, in one call. seeds name what holds only the kind that moves, as in introduce-newtype: T.field, f (its result) or f(param). Values are followed from them both ways through assignments, arguments, initializers, returns and ==; through @intCast and lists too; a write or a read of the field moves when the value comes from there or goes there, and a constant says nothing and stays; one in another arm of a value that moves is written as default (fillers). A field beside it that tells the kinds apart (kind) is found from the writes and decides the reads under if t.kind == INT or a match on it; tags in the result says which field each of its values is for. A parameter that brings both kinds to the field is split too, and each call passes a value for one and a filler for the other. default is what the new field gets where the value stays, rest what the old one gets where it moves. moved and stayed list each use with its reason, why the chain back to a seed. behaviour says whether the tag proves that every read takes the field that was written, or MAY CHANGE, with the reads to look at in unproven. Refused: needs-decision, which changes no file, lists each use that cannot be given to one field, and has sites to fill in and pass back; nothing-moves, one-kind, unverified-sites, not-copy. To give the kind a type next: introduce-newtype with seeds [T.into]. Dry run by default; commit: true writes only if it compiles cleanly. Example: {root, type: \"Token\", field: \"value\", into: \"name\", seeds: [\"Pool.intern\", \"Pool.text(id)\"], default: \"NO_NAME\", rest: \"0\", commit: true}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "type": {"type": "string", "description": "The struct."},
                "field": {"type": "string", "description": "Its field that holds both kinds."},
                "into": {"type": "string", "description": "The new field's name."},
                "seeds": {"type": "array", "items": {"type": "string"}, "minItems": 1, "examples": [["Pool.intern", "Pool.text(id)"]], "description": "What holds only the kind of value that moves: T.field, f (its result) or f(param), or a glob of these, as in introduce-newtype: Pool.*(id)."},
                "default": {"type": "string", "description": "A constant expression or a constant's name, as written in the struct's module: the new field's value where the old one keeps its own."},
                "rest": {"type": "string", "description": "The old field's value where its own moves. Default: the same as default."},
                "constants": {"type": "object", "additionalProperties": {"type": "string"}, "examples": [{"18446744073709551615": "NO_NAME"}], "description": "Names to declare beside the struct and write for default or rest, each by its value."},
                "keep": {"type": "array", "items": {"type": "string"}, "description": "Slots that the values are not followed through, as in introduce-newtype."},
                "sites": {"type": "array", "items": {"type": "object", "properties": {"in": {"type": "string", "description": "f, T.method, file.rue or a glob."}, "line": {"type": "integer", "minimum": 1, "description": "Only the uses on this line."}, "column": {"type": "integer", "minimum": 1, "description": "With line: only the use that starts there."}, "lines": {"type": "array", "items": {"type": "integer", "minimum": 1}, "minItems": 2, "maxItems": 2, "description": "Only the uses on these lines, [first, last]."}, "value": {"type": "string", "description": "The field, the old or the new, that the uses there take."}}, "required": ["in", "value"], "additionalProperties": false}, "description": "Uses to decide otherwise than by where the values go; the last that matches counts. needs-decision has these entries to fill in."},
                "commit": {"type": "boolean"},
                "allowUnchecked": {"type": "boolean", "description": "Commit even when the program already has errors, so the check is partial."},
                "diff": {"type": "boolean", "description": "Return the diff, not just changed lines."}
            },
            "required": ["root", "type", "field", "into", "seeds", "default"],
            "additionalProperties": false
        })),
        tool("commit", "Write what a dry run checked, without repeating the call. Every dry run that would be written (a tool's, or a script's) gives a short plan; commit {root, plan} writes exactly that, at once, since nothing is checked again. Refused as stale, with the files, when any source of the program or its standard library changed since, and as no-such-plan when the plan was written already or is not among the 8 newest of the program, kept while the server runs, or for a day after a rue-tool call: then repeat the call itself with commit: true. Example: {root, plan: \"p3k8x2qa\"}.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file."},
                "plan": {"type": "string", "examples": ["p3k8x2qa"], "description": "The plan of a dry run's result."}
            },
            "required": ["root", "plan"],
            "additionalProperties": false
        })),
        tool("script", "Run many tool calls on one program in one call: several outline filters, shows, references and finds together, or reads and edits in order. Example: {root, steps: [{tool: \"outline\", name: \"Route\"}, {tool: \"references\", name: \"Scenario.demands\"}]}. Each step's own result comes back under steps. If no step edits, a failed step does not stop the others. With an editing step the script is all or nothing: steps run in order on a private copy, each sees the edits before it, a failed step ends the script, and the files are written once, only with commit: true. Results over 24 KB together are cut, longest first; a cut step has `truncated`, and …cut marks what is left out. Not for compile.", json!({
            "type": "object",
            "properties": {
                "root": {"type": "string", "description": "The program's root .rue file, for every step."},
                "steps": {"type": "array", "minItems": 1, "items": {"type": "object", "properties": {"tool": {"type": "string"}}, "required": ["tool"]}, "description": "Each {tool, ...that tool's arguments}, without root or commit."},
                "commit": {"type": "boolean"}
            },
            "required": ["root", "steps"],
            "additionalProperties": false
        })),
        tool("error-metadata", "Return the compiler-owned public error-code inventory.", json!({"type": "object", "properties": {}, "additionalProperties": false})),
        tool("spec", "Look up Rue specification rules and error codes. With no arguments returns a short index of sections and error codes; filter by section, specId, errorCode or query (words in a title) for detail; filters intersect.", json!({
            "type": "object",
            "properties": {
                "section": {"type": "string", "minLength": 1, "description": "e.g. \"4.2\"."},
                "specId": {"type": "string", "minLength": 1, "description": "e.g. \"4.2:1\"."},
                "errorCode": {"type": "string", "pattern": "^E[0-9]{4}$"},
                "query": {"type": "string", "minLength": 1, "description": "Words in an error's code, name or title, or a rule's title; case-insensitive."},
                "full": {"type": "boolean", "description": "The complete index, in pages."},
                "offset": {"type": "integer", "minimum": 0, "description": "Continue a paged answer."}
            },
            "additionalProperties": false
        })),
        tool("primer", "Rue for agents who know Rust: what differs (`.` not `::`, enum and match forms, moves, @copy, linear, borrow and inout, comptime generics, imports, tests) and which rue-mcp tool fits which job. Read it once before writing Rue; also served as the resource rue://primer.", json!({
            "type": "object", "properties": {}, "additionalProperties": false
        })),
        tool("help", "The long description and the fully documented argument schema of one tool.", json!({
            "type": "object",
            "properties": {"tool": {"type": "string", "description": "A tool name from tools/list; without it, every tool with a one-line usage."}},
            "additionalProperties": false
        })),
    ]})
}

/// A string or a list of them.
fn one_or_more(description: &str) -> Value {
    json!({
        "anyOf": [{"type": "string"}, {"type": "array", "items": {"type": "string"}, "minItems": 1}],
        "description": description
    })
}

/// Values for some of the places a tool writes one, by where they are.
fn sites(what: &str) -> Value {
    json!({
        "type": "array",
        "items": {"type": "object", "properties": {
            "in": {"type": "string", "description": format!("What the {what} are written in: f, T, T.method, test NAME, file.rue, or a glob such as *_tests.rue::*.")},
            "value": {"type": "string", "description": "Their value, written as at that site."}
        }, "required": ["in", "value"], "additionalProperties": false},
        "description": format!("Other values for some {what}; a later entry wins.")
    })
}

/// Input schema of the program-aware tools: a root, a selection by position
/// or by name, and `extra` properties.
fn program_schema(extra: &[(&str, Value)]) -> Value {
    let mut properties = Map::from_iter([
        (
            "root".to_string(),
            json!({"type": "string", "description": "The program's root .rue file."}),
        ),
        (
            "name".to_string(),
            json!({"type": "string", "description": NAME_FORMS}),
        ),
        (
            "path".to_string(),
            json!({"type": "string", "description": "Or select by position: file plus line/column or offset."}),
        ),
        (
            "line".to_string(),
            json!({"type": "integer", "minimum": 1, "maximum": u32::MAX}),
        ),
        (
            "column".to_string(),
            json!({"type": "integer", "minimum": 1, "maximum": u32::MAX}),
        ),
        (
            "offset".to_string(),
            json!({"type": "integer", "minimum": 0, "maximum": u32::MAX}),
        ),
    ]);
    let mut required = vec![json!("root")];
    for (key, schema) in extra {
        properties.insert((*key).to_string(), schema.clone());
        if *key == "newName" {
            required.push(json!("newName"));
        }
    }
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn program_tool(id: &Value, name: &str, arguments: Map<String, Value>, run: ProgramRun) -> Value {
    if let Err(message) = validate_arguments(name, &arguments) {
        return rpc_error(id.clone(), INVALID_PARAMS, message);
    }
    let named = semantic::canonical(name, arguments.clone());
    match named.and_then(|arguments| run(&arguments)) {
        Ok(value) => tool_success(edits::fitted(edits::receipt(value, &arguments))),
        Err(refusal) => tool_result(edits::fitted(refusal.into_value()), false),
    }
}

fn tool(name: &str, description: &str, mut input_schema: Value) -> Value {
    // The single-surface `rue` tool routes every operation, the editing ones
    // included, so it carries the editing tools' hints.
    let edits_source = matches!(
        name,
        "rename"
            | "change-signature"
            | "add-field"
            | "remove-field"
            | "add-variant"
            | "remove-variant"
            | "set-visibility"
            | "move"
            | "move-file"
            | "extract-function"
            | "inline-function"
            | "extract-variable"
            | "inline-variable"
            | "change-return-type"
            | "extract-struct"
            | "inline-struct"
            | "convert-to-method"
            | "convert-to-function"
            | "rewrite"
            | "introduce-enum"
            | "introduce-newtype"
            | "split-field"
            | "rue"
            | "edit"
            | "commit"
            | "script"
    );
    // A script's steps take it themselves.
    if edits_source && !matches!(name, "rue" | "commit" | "script") {
        input_schema["properties"]["verbose"] = json!({"type": "boolean", "description": "With commit: list the changed places again, as the dry run does, not only how many."});
    }
    json!({
        "name": name,
        "description": description,
        "inputSchema": input_schema,
        "annotations": {
            "readOnlyHint": !matches!(name, "compile" | "rename" | "change-signature" | "add-field" | "remove-field" | "add-variant" | "remove-variant" | "set-visibility" | "move" | "move-file" | "extract-function" | "inline-function" | "extract-variable" | "inline-variable" | "change-return-type" | "extract-struct" | "inline-struct" | "convert-to-method" | "convert-to-function" | "rewrite" | "introduce-enum" | "introduce-newtype" | "split-field" | "rue" | "edit" | "commit" | "script"),
            // The source-editing tools overwrite the program's files, and a
            // second identical call edits the already-edited program.
            "destructiveHint": edits_source,
            "idempotentHint": !edits_source,
            "openWorldHint": false
        }
    })
}

fn compile_schema(with_output: bool) -> Value {
    let mut properties = Map::from_iter([
        (
            "root".to_string(),
            json!({"type": "string", "minLength": 1, "description": "Path to the single root .rue source."}),
        ),
        (
            "sourceManifest".to_string(),
            json!({"type": "string", "minLength": 1, "description": "Optional line-oriented manifest bounding source reads."}),
        ),
        (
            "target".to_string(),
            json!({"type": "string", "minLength": 1}),
        ),
        (
            "optimization".to_string(),
            json!({"type": "integer", "minimum": 0, "maximum": 3}),
        ),
        (
            "preview".to_string(),
            json!({"type": "array", "items": {"type": "string", "minLength": 1}, "uniqueItems": true}),
        ),
    ]);
    if with_output {
        properties.insert(
            "output".to_string(),
            json!({"type": "string", "minLength": 1, "description": "New executable destination path; existing paths are never replaced."}),
        );
    }
    let mut required = vec![Value::String("root".to_string())];
    if with_output {
        required.push(Value::String("output".to_string()));
    }
    json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false})
}

fn call_tool(
    request: &Value,
    id: Value,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Value {
    let Some(params) = request.get("params").and_then(Value::as_object) else {
        return rpc_error(id, INVALID_PARAMS, "params must be an object");
    };
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return rpc_error(id, INVALID_PARAMS, "params.name must be a string");
    };
    let arguments = match params.get("arguments") {
        None => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => return rpc_error(id, INVALID_PARAMS, "params.arguments must be an object"),
    };
    if name == "rue" && single_surface() {
        let Some(op) = arguments
            .get("op")
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            return rpc_error(
                id,
                INVALID_PARAMS,
                "op must be a string naming an operation; see {op: \"help\"} for the list",
            );
        };
        if !is_tool(&op) {
            return rpc_error(
                id,
                INVALID_PARAMS,
                format!("unknown op: {op}; see {{op: \"help\"}} for the list"),
            );
        }
        let mut rest = arguments;
        rest.remove("op");
        let mut forwarded = request.clone();
        forwarded["params"]["name"] = json!(op);
        forwarded["params"]["arguments"] = Value::Object(rest);
        forwarded[FORWARDED_KEY] = json!(true);
        return call_tool(&forwarded, id, control, shutting_down);
    }
    // The single surface lists one tool, and only that one is callable, so
    // the two surfaces an eval compares offer exactly what they list.
    if single_surface() && request["params"]["name"] != "rue" && !is_forwarded(request) {
        return rpc_error(
            id,
            INVALID_PARAMS,
            format!(
                "unknown tool: {name}; this server has one tool, rue: call it with {{op: \"{name}\", ...}}"
            ),
        );
    }
    let mut response = dispatch_tool(name, id, arguments, control, shutting_down);
    // Point an agent that got the arguments wrong at the documentation.
    if response["error"]["code"] == INVALID_PARAMS
        && let Some(message) = response["error"]["message"].as_str()
    {
        let pointer = match (single_surface(), is_tool(name)) {
            (true, true) => format!("see {{op: \"help\", tool: \"{name}\"}}"),
            (true, false) => "see {op: \"help\"} for the list".to_owned(),
            (false, true) => format!("see help {name}"),
            (false, false) => "see help for the list".to_owned(),
        };
        response["error"]["message"] = json!(format!("{message}; {pointer}"));
    }
    response
}

/// Marks a request the single surface's `rue` tool forwarded to an op. It
/// is set on the server's own copy, never read from the client.
const FORWARDED_KEY: &str = "rue-mcp/forwarded";

fn is_forwarded(request: &Value) -> bool {
    request[FORWARDED_KEY] == json!(true)
}

fn is_tool(name: &str) -> bool {
    detailed_tools()["tools"]
        .as_array()
        .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == name))
}

fn dispatch_tool(
    name: &str,
    id: Value,
    arguments: Map<String, Value>,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Value {
    let arguments = decoded(name, arguments);
    match name {
        "primer" => match validate_arguments(name, &arguments) {
            Ok(()) => text_result(PRIMER),
            Err(message) => rpc_error(id, INVALID_PARAMS, message),
        },
        "help" => help_tool(&id, &arguments),
        "compile" => compile_tool(&id, arguments, true, control, shutting_down),
        "check" => compile_tool(&id, arguments, false, control, shutting_down),
        "explain-error" => explain_tool(&id, arguments),
        "script" => batch::script_tool(&id, &arguments, control, shutting_down),
        "error-metadata" => error_metadata_tool(&id, arguments),
        "spec" => spec_index_tool(&id, arguments, control, shutting_down),
        _ => match program_run(name) {
            Some(run) => program_tool(&id, name, arguments, run),
            None => rpc_error(id, INVALID_PARAMS, format!("unknown tool: {name}")),
        },
    }
}

type ProgramRun = fn(&Map<String, Value>) -> semantic::ToolResult;

/// The tools that work on an analysed program.
fn program_run(name: &str) -> Option<ProgramRun> {
    Some(match name {
        "definition" => semantic::definition_tool,
        "references" => semantic::references_tool,
        "impact" => semantic::impact_tool,
        "rename" => semantic::rename_tool,
        "change-signature" => semantic::change_signature_tool,
        "add-field" => semantic::add_field_tool,
        "remove-field" => semantic::remove_field_tool,
        "add-variant" => semantic::add_variant_tool,
        "remove-variant" => semantic::remove_variant_tool,
        "set-visibility" => semantic::set_visibility_tool,
        "move" => semantic::move_tool,
        "move-file" => semantic::move_file_tool,
        "extract-function" => semantic::extract_function_tool,
        "inline-function" => semantic::inline_function_tool,
        "extract-variable" => semantic::extract_variable_tool,
        "inline-variable" => semantic::inline_variable_tool,
        "change-return-type" => semantic::change_return_type_tool,
        "extract-struct" => semantic::extract_struct_tool,
        "inline-struct" => semantic::inline_struct_tool,
        "convert-to-method" => semantic::convert_to_method_tool,
        "convert-to-function" => semantic::convert_to_function_tool,
        "find" => pattern::find_tool,
        "rewrite" => pattern::rewrite_tool,
        "introduce-enum" => semantic::introduce_enum_tool,
        "introduce-newtype" => semantic::introduce_newtype_tool,
        "split-field" => semantic::split_field_tool,
        "outline" => semantic::outline_tool,
        "show" => semantic::show_tool,
        "edit" => semantic::edit_tool,
        "commit" => plans::commit_tool,
        _ => return None,
    })
}

/// Why `name` refuses `arguments` whatever the program.
pub(crate) fn bad_arguments(name: &str, arguments: &Map<String, Value>) -> Option<Value> {
    semantic::bad_arguments(program_run(name)?, arguments).map(semantic::Refusal::into_value)
}

fn compile_tool(
    id: &Value,
    arguments: Map<String, Value>,
    compile: bool,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Value {
    let allowed = if compile {
        &[
            "root",
            "output",
            "sourceManifest",
            "target",
            "optimization",
            "preview",
        ][..]
    } else {
        &[
            "root",
            "sourceManifest",
            "target",
            "optimization",
            "preview",
        ][..]
    };
    if let Err(error) = reject_unknown(&arguments, allowed) {
        return rpc_error(id.clone(), INVALID_PARAMS, error);
    }
    let root = match required_string(&arguments, "root") {
        Ok(value) => value,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    if option_like_path(root) {
        return rpc_error(
            id.clone(),
            INVALID_PARAMS,
            "root must not be an option-like relative path",
        );
    }
    let requested_output = if compile {
        let output = match required_string(&arguments, "output") {
            Ok(value) => value,
            Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
        };
        if option_like_path(output) {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "output must not be an option-like relative path",
            );
        }
        Some(PathBuf::from(output))
    } else {
        None
    };
    let temporary = match commit::temporary("rue-mcp-build-") {
        Ok(directory) => directory,
        Err(error) => return tool_error(format!("failed to create build directory: {error}")),
    };
    let producer_output = temporary.path().join("program");
    let binary = match producer_env("RUE_BINARY") {
        Ok(binary) => binary,
        Err(error) => return tool_error(error),
    };
    let mut command = Command::new(binary);
    command
        .arg("--error-format")
        .arg("json")
        .arg("--linker")
        .arg("internal")
        .arg("-o")
        .arg(&producer_output);
    let manifest = match optional_string(&arguments, "sourceManifest") {
        Ok(value) => value,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    if let Some(manifest) = manifest {
        if option_like_path(manifest) {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "sourceManifest must not be an option-like relative path",
            );
        }
        command.arg("--source-manifest").arg(manifest);
    }
    let target = match optional_string(&arguments, "target") {
        Ok(value) => value,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    if let Some(target) = target {
        if target.starts_with('-') {
            return rpc_error(id.clone(), INVALID_PARAMS, "target must not be option-like");
        }
        command.arg("--target").arg(target);
    }
    if let Some(level) = arguments.get("optimization").and_then(Value::as_u64) {
        if level > 3 {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "optimization must be an integer from 0 through 3",
            );
        }
        command.arg(format!("-O{level}"));
    } else if arguments.contains_key("optimization") {
        return rpc_error(
            id.clone(),
            INVALID_PARAMS,
            "optimization must be an integer from 0 through 3",
        );
    }
    if let Some(previews) = arguments.get("preview") {
        let Some(previews) = previews.as_array() else {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "preview must be an array of unique non-empty strings",
            );
        };
        let mut unique = HashSet::new();
        for preview in previews {
            let Some(preview) = preview
                .as_str()
                .filter(|preview| !preview.is_empty() && !preview.starts_with('-'))
            else {
                return rpc_error(
                    id.clone(),
                    INVALID_PARAMS,
                    "preview must be an array of unique non-empty strings",
                );
            };
            if !unique.insert(preview) {
                return rpc_error(
                    id.clone(),
                    INVALID_PARAMS,
                    "preview must be an array of unique non-empty strings",
                );
            }
            command.arg("--preview").arg(preview);
        }
    }
    command.arg(root);
    let output = match run_command(command, control, shutting_down) {
        Ok(output) => output,
        Err(CommandError::Cancelled) => return Value::Null,
        Err(CommandError::Message(error)) => return tool_error(error),
        Err(CommandError::OutputLimit) => {
            return tool_error(format!(
                "canonical producer exceeded the {MAX_PRODUCER_STREAM_BYTES}-byte stream limit"
            ));
        }
    };
    let producer_succeeded = output.status.success();
    if producer_succeeded && !producer_output.is_file() {
        return tool_error("compiler reported success without creating its output artifact");
    }
    let result = match compiler_result(
        output,
        requested_output
            .as_deref()
            .map(|path| path.to_string_lossy().into_owned()),
    ) {
        Ok(result) => result,
        Err(CommandError::Message(error)) => return tool_error(error),
        Err(CommandError::Cancelled | CommandError::OutputLimit) => {
            return tool_error("compiler result became unavailable");
        }
    };
    if producer_succeeded {
        if let Some(requested_output) = requested_output.as_deref() {
            let staged = match stage_output(&producer_output, requested_output) {
                Ok(staged) => staged,
                Err(error) => return tool_error(error),
            };
            match commit_publication(control, || persist_output(staged, requested_output)) {
                Ok(()) => {}
                Err(CommandError::Cancelled) => return Value::Null,
                Err(CommandError::Message(error)) => return tool_error(error),
                Err(CommandError::OutputLimit) => {
                    return tool_error("publication failed with an invalid internal state");
                }
            }
        }
    }
    tool_success(result)
}

fn compiler_result(
    output: std::process::Output,
    output_path: Option<String>,
) -> Result<Value, CommandError> {
    let stderr = String::from_utf8(output.stderr)
        .map_err(|_| CommandError::Message("compiler stderr was not UTF-8".to_string()))?;
    let mut diagnostics = Vec::new();
    for line in stderr.lines().filter(|line| !line.is_empty()) {
        let batch: Value = serde_json::from_str(line).map_err(|_| {
            CommandError::Message("compiler violated its --error-format json contract".to_string())
        })?;
        let Some(batch) = batch.as_array() else {
            return Err(CommandError::Message(
                "compiler diagnostic batch was not an array".to_string(),
            ));
        };
        diagnostics.extend(batch.iter().cloned());
    }
    Ok(json!({
        "success": output.status.success(),
        "exitCode": output.status.code(),
        "output": output_path,
        "diagnosticSchema": "docs/process/diagnostics.md",
        "diagnostics": diagnostics,
    }))
}

fn explain_tool(id: &Value, arguments: Map<String, Value>) -> Value {
    if let Err(error) = reject_unknown(&arguments, &["code"]) {
        return rpc_error(id.clone(), INVALID_PARAMS, error);
    }
    let code = match required_string(&arguments, "code")
        .and_then(|code| code.parse::<ErrorCode>().map_err(|error| error.to_string()))
    {
        Ok(code) => code,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    let Some(explanation) = error_code_explanation(code) else {
        return tool_error(format!(
            "no compiler-owned explanation is available for {code}"
        ));
    };
    tool_success(json!({
        "code": explanation.metadata.code.to_string(),
        "name": explanation.metadata.name,
        "title": explanation.metadata.title,
        "sourcePath": explanation.metadata.source_path,
        "explanation": explanation.explanation,
        "likelyCause": explanation.likely_cause,
        "examples": explanation.examples.iter().map(|example| json!({"title": example.title, "source": example.source})).collect::<Vec<_>>(),
        "references": explanation.references.iter().map(|reference| json!({"title": reference.title, "path": reference.path, "rule": reference.rule})).collect::<Vec<_>>(),
    }))
}

fn error_metadata_tool(id: &Value, arguments: Map<String, Value>) -> Value {
    if let Err(error) = reject_unknown(&arguments, &[]) {
        return rpc_error(id.clone(), INVALID_PARAMS, error);
    }
    tool_success(json!({
        "errors": error_code_metadata().iter().map(|entry| json!({
            "code": entry.code.to_string(), "name": entry.name, "title": entry.title, "sourcePath": entry.source_path
        })).collect::<Vec<_>>()
    }))
}

fn spec_index_tool(
    id: &Value,
    arguments: Map<String, Value>,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Value {
    if let Err(error) = reject_unknown(
        &arguments,
        &["specId", "errorCode", "section", "query", "full", "offset"],
    ) {
        return rpc_error(id.clone(), INVALID_PARAMS, error);
    }
    let spec_id = match optional_string(&arguments, "specId") {
        Ok(value) => value,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    let error_code = match optional_string(&arguments, "errorCode") {
        Ok(value) => value,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    let section = match optional_string(&arguments, "section") {
        Ok(value) => value,
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    let query = match optional_string(&arguments, "query") {
        Ok(Some(value)) if value.trim().is_empty() => {
            return rpc_error(id.clone(), INVALID_PARAMS, "query must contain a word");
        }
        Ok(value) => value.map(str::to_lowercase),
        Err(error) => return rpc_error(id.clone(), INVALID_PARAMS, error),
    };
    let full = match arguments.get("full") {
        None => false,
        Some(Value::Bool(full)) => *full,
        Some(_) => return rpc_error(id.clone(), INVALID_PARAMS, "full must be a boolean"),
    };
    let offset = match arguments.get("offset") {
        None => 0,
        Some(value) => match value.as_u64() {
            Some(offset) => offset as usize,
            None => {
                return rpc_error(
                    id.clone(),
                    INVALID_PARAMS,
                    "offset must be a non-negative integer",
                );
            }
        },
    };
    if let Some(code) = error_code {
        if !valid_error_code_spelling(code) {
            return rpc_error(
                id.clone(),
                INVALID_PARAMS,
                "errorCode must match E followed by four decimal digits",
            );
        }
    }
    let binary = match producer_env("RUE_SPEC_BINARY") {
        Ok(binary) => binary,
        Err(error) => return tool_error(error),
    };
    let mut command = Command::new(binary);
    command.arg("--machine-index");
    let output = match run_command(command, control, shutting_down) {
        Ok(output) => output,
        Err(CommandError::Cancelled) => return Value::Null,
        Err(CommandError::Message(error)) => return tool_error(error),
        Err(CommandError::OutputLimit) => {
            return tool_error(format!(
                "canonical producer exceeded the {MAX_PRODUCER_STREAM_BYTES}-byte stream limit"
            ));
        }
    };
    if !output.status.success() {
        return tool_error("canonical machine-index producer failed");
    }
    let index: Value = match serde_json::from_slice(&output.stdout) {
        Ok(index) => index,
        Err(_) => return tool_error("canonical machine-index producer returned invalid JSON"),
    };
    let Some(index_object) = index.as_object() else {
        return tool_error("canonical machine-index producer returned a non-object");
    };
    if index_object.get("schema_version").and_then(Value::as_u64) != Some(1) {
        return tool_error("unsupported canonical machine-index schema version");
    }
    if let Some(code) = error_code
        && filtered_array(index_object, "errors", |entry| {
            entry.get("code").and_then(Value::as_str) == Some(code)
        })
        .is_empty()
    {
        return tool_error(format!(
            "no error code {code}; spec with no arguments lists every code"
        ));
    }
    // The complete index is about half a megabyte, more than a client can
    // usefully take in one result; without a filter, answer with a short
    // index that says how to ask for detail. An offset continues a page of
    // the full index, so it is never dropped in favour of the short one.
    if spec_id.is_none()
        && error_code.is_none()
        && section.is_none()
        && query.is_none()
        && !full
        && !arguments.contains_key("offset")
    {
        return tool_success(spec_short_index(index_object));
    }
    // A query matches an error's code, name and title, or a rule's id and
    // title, when every word of it appears there, in any case.
    let matches_query = |entry: &Value, keys: &[&str]| {
        query.as_deref().is_none_or(|query| {
            let text = keys
                .iter()
                .filter_map(|key| entry.get(*key).and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        })
    };
    // A section names its own rules (`4.2:`) and its subsections' (`4.2.`),
    // so `4` selects all of chapter 4.
    let in_section = |rule: &str| {
        section.is_none_or(|section| {
            rule.strip_prefix(section)
                .is_some_and(|rest| rest.starts_with(':') || rest.starts_with('.'))
        })
    };
    // The errors the code and the query select.
    let errors = filtered_array(index_object, "errors", |entry| {
        error_code.is_none_or(|wanted| entry.get("code").and_then(Value::as_str) == Some(wanted))
            && matches_query(entry, &["code", "name", "title"])
    });
    let error_codes = errors
        .iter()
        .filter_map(|entry| entry.get("code").and_then(Value::as_str))
        .collect::<HashSet<_>>();
    // An error code or a query selects the rules related to the errors it
    // matched (a query also selects rules by their own title); a section or
    // specId then narrows those, so the filters intersect.
    let selects_errors = error_code.is_some() || query.is_some();
    let related_rules = filtered_array(index_object, "error_spec_relationships", |entry| {
        entry
            .get("error_code")
            .and_then(Value::as_str)
            .is_some_and(|code| error_codes.contains(code))
    })
    .iter()
    .filter_map(|entry| {
        entry
            .get("spec_id")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
    .collect::<HashSet<_>>();
    let rules = filtered_array(index_object, "spec_rules", |entry| {
        let rule = entry.get("id").and_then(Value::as_str);
        spec_id.is_none_or(|id| rule == Some(id))
            && rule.is_some_and(in_section)
            && (!selects_errors
                || rule.is_some_and(|rule| related_rules.contains(rule))
                || (error_code.is_none()
                    && query.is_some()
                    && matches_query(entry, &["id", "title"])))
    });
    let rule_filter = spec_id.is_some() || section.is_some();
    let rule_ids = rules
        .iter()
        .filter_map(|rule| rule.get("id").and_then(Value::as_str))
        .collect::<HashSet<_>>();
    // The relationships between the selected errors and rules.
    let relationships = filtered_array(index_object, "error_spec_relationships", |entry| {
        let code = entry.get("error_code").and_then(Value::as_str);
        let rule = entry.get("spec_id").and_then(Value::as_str);
        (!selects_errors || code.is_some_and(|code| error_codes.contains(code)))
            && (!(selects_errors || rule_filter)
                || rule.is_some_and(|rule| rule_ids.contains(rule)))
    });
    // A rule filter narrows the errors to the codes its rules relate to.
    let related_codes = relationships
        .iter()
        .filter_map(|entry| entry.get("error_code").and_then(Value::as_str))
        .collect::<HashSet<_>>();
    let errors = errors
        .into_iter()
        .filter(|entry| {
            !rule_filter
                || entry
                    .get("code")
                    .and_then(Value::as_str)
                    .is_some_and(|code| related_codes.contains(code))
        })
        .collect::<Vec<_>>();
    let total = errors.len() + rules.len() + relationships.len();
    let mut page = spec_page(errors, rules, relationships, offset);
    if total == 0 {
        page["note"] =
            json!("nothing matches every filter given; filters combine, so drop one to widen");
    } else if offset >= total {
        page["note"] = json!(format!(
            "offset {offset} is past the end: the answer has {total} entries"
        ));
    }
    tool_success(page)
}

/// Largest `spec` result, in bytes of JSON: about 2,000 tokens.
const SPEC_PAGE_BYTES: usize = 7_000;

/// One page of a `spec` answer: the entries from `offset` on (errors, then
/// rules, then relationships) that fit in [`SPEC_PAGE_BYTES`], with where
/// to continue, so a broad query can never return tens of kilobytes at once.
fn spec_page(
    errors: Vec<Value>,
    rules: Vec<Value>,
    relationships: Vec<Value>,
    offset: usize,
) -> Value {
    let total = errors.len() + rules.len() + relationships.len();
    let entries = errors
        .into_iter()
        .map(|entry| ("errors", entry))
        .chain(rules.into_iter().map(|entry| ("spec_rules", entry)))
        .chain(
            relationships
                .into_iter()
                .map(|entry| ("error_spec_relationships", entry)),
        )
        .skip(offset);
    let mut page = json!({"schema_version": 1, "errors": [], "spec_rules": [], "error_spec_relationships": []});
    let mut used = 0;
    let mut taken = 0;
    for (key, entry) in entries {
        let size = serde_json::to_string(&entry).map_or(0, |text| text.len());
        if taken > 0 && used + size > SPEC_PAGE_BYTES {
            break;
        }
        used += size;
        taken += 1;
        page[key].as_array_mut().expect("page arrays").push(entry);
    }
    if offset + taken < total {
        page["next"] = json!({
            "offset": offset + taken,
            "remaining": total - offset - taken,
            "hint": "narrow with section, specId, errorCode or query, or pass this offset for the next page",
        });
    }
    page
}

/// Sections (`X.Y`, with the first rule's title and a rule count) and error
/// codes with titles, plus how to ask for detail.
fn spec_short_index(index: &Map<String, Value>) -> Value {
    let mut sections: Vec<(String, String, usize)> = Vec::new();
    for rule in index
        .get("spec_rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(id) = rule.get("id").and_then(Value::as_str) else {
            continue;
        };
        let section = id.split(':').next().unwrap_or(id).to_owned();
        match sections.last_mut() {
            Some((last, _, count)) if *last == section => *count += 1,
            _ => sections.push((
                section,
                rule.get("title")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
                1,
            )),
        }
    }
    let errors = index
        .get("errors")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|error| error.get("code")?.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    json!({
        "usage": "Pass section (\"4\" or \"4.2\"), specId (\"4.2:1\"), errorCode (\"E0206\": its title and related rules) or query (words in an error's or rule's title); filters combine. full: true for everything. Answers are paged: pass next.offset to continue.",
        "sections": sections
            .into_iter()
            .map(|(section, title, count)| format!("{section} {title} ({count})"))
            .collect::<Vec<_>>(),
        "errors": errors,
    })
}

fn filtered_array<F: Fn(&Value) -> bool>(
    object: &Map<String, Value>,
    key: &str,
    predicate: F,
) -> Vec<Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| predicate(entry))
        .cloned()
        .collect()
}

#[derive(Debug)]
enum CommandError {
    Cancelled,
    Message(String),
    OutputLimit,
}

fn run_command(
    mut command: Command,
    control: &Arc<RequestControl>,
    shutting_down: &AtomicBool,
) -> Result<std::process::Output, CommandError> {
    if shutting_down.load(Ordering::Relaxed) {
        cancel_control(control);
    }
    if is_cancelled(control) {
        return Err(CommandError::Cancelled);
    }
    if ACTIVE_CAPTURE_READERS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |active| {
            (active + 2 <= MAX_CAPTURE_READERS).then_some(active + 2)
        })
        .is_err()
    {
        return Err(CommandError::Message(
            "producer capture-reader limit is exhausted".to_string(),
        ));
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_process_group(&mut command);
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            ACTIVE_CAPTURE_READERS.fetch_sub(2, Ordering::AcqRel);
            return Err(CommandError::Message(format!(
                "failed to start canonical producer: {error}"
            )));
        }
    };
    let running = commit::compiler(child.id());
    let stdout = child.stdout.take().expect("piped producer stdout missing");
    let stderr = child.stderr.take().expect("piped producer stderr missing");
    let (limit_sender, limit_receiver) = mpsc::channel();
    let stdout_receiver = capture_stream(stdout, limit_sender.clone());
    let stderr_receiver = capture_stream(stderr, limit_sender);
    {
        let mut state = control.state.lock().expect("request state poisoned");
        state.child = Some(child);
        if shutting_down.load(Ordering::Relaxed) {
            state.phase = RequestPhase::Cancelled;
        }
        if state.phase == RequestPhase::Cancelled {
            terminate_running_child(&mut state);
        }
    }
    let mut output_limit = false;
    let status_result = loop {
        if shutting_down.load(Ordering::Relaxed) {
            cancel_control(control);
        }
        if limit_receiver.try_recv().is_ok() {
            output_limit = true;
            terminate_control(control);
        }
        let status =
            match poll_and_reap_child(&mut control.state.lock().expect("request state poisoned")) {
                Ok(status) => status,
                Err(error) => {
                    break Err(CommandError::Message(format!(
                        "failed to wait for canonical producer: {error}"
                    )));
                }
            };
        if let Some(status) = status {
            break Ok(status);
        }
        thread::sleep(Duration::from_millis(10));
    };
    drop(running);
    let stdout = receive_capture(stdout_receiver)?;
    let stderr = receive_capture(stderr_receiver)?;
    output_limit |= stdout.exceeded || stderr.exceeded;
    if is_cancelled(control) {
        Err(CommandError::Cancelled)
    } else if output_limit {
        Err(CommandError::OutputLimit)
    } else {
        let status = status_result?;
        Ok(std::process::Output {
            status,
            stdout: stdout.bytes,
            stderr: stderr.bytes,
        })
    }
}

struct Capture {
    bytes: Vec<u8>,
    exceeded: bool,
}

fn capture_stream(
    mut stream: impl Read + Send + 'static,
    limit_sender: mpsc::Sender<()>,
) -> mpsc::Receiver<io::Result<Capture>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        struct ReaderPermit;
        impl Drop for ReaderPermit {
            fn drop(&mut self) {
                ACTIVE_CAPTURE_READERS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _permit = ReaderPermit;
        // Allocate the complete retention budget once so geometric Vec growth
        // cannot overshoot it. The only additional reader storage is `chunk`.
        let mut bytes = Vec::with_capacity(MAX_PRODUCER_STREAM_BYTES);
        let mut chunk = [0_u8; 8192];
        let mut exceeded = false;
        let result = loop {
            match stream.read(&mut chunk) {
                Ok(0) => break Ok(Capture { bytes, exceeded }),
                Ok(count) => {
                    let remaining = MAX_PRODUCER_STREAM_BYTES.saturating_sub(bytes.len());
                    bytes.extend_from_slice(&chunk[..count.min(remaining)]);
                    if count > remaining && !exceeded {
                        exceeded = true;
                        let _ = limit_sender.send(());
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => break Err(error),
            }
        };
        let _ = sender.send(result);
    });
    receiver
}

fn receive_capture(receiver: mpsc::Receiver<io::Result<Capture>>) -> Result<Capture, CommandError> {
    receiver
        .recv_timeout(Duration::from_secs(2))
        .map_err(|_| {
            CommandError::Message(
                "producer output remained open after direct-child cleanup".to_string(),
            )
        })?
        .map_err(|error| CommandError::Message(format!("failed to read producer output: {error}")))
}

fn cancel_request(request: &Value, requests: &Requests) -> Result<(), &'static str> {
    let Some(object) = request.as_object() else {
        return Err("cancellation notification must be an object");
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || object.get("id").is_some()
        || object.get("method").and_then(Value::as_str) != Some("notifications/cancelled")
    {
        return Err("malformed cancellation notification");
    }
    let Some(params) = object.get("params").and_then(Value::as_object) else {
        return Err("cancellation params must be an object");
    };
    let Some(request_id) = params.get("requestId").filter(|id| valid_id(id)) else {
        return Err("cancellation requestId must be a string or number");
    };
    if params
        .get("reason")
        .is_some_and(|reason| !reason.is_string())
        || params.get("_meta").is_some_and(|meta| !meta.is_object())
    {
        return Err("cancellation reason and _meta have invalid types");
    }
    if let Some(control) = requests
        .lock()
        .expect("request registry poisoned")
        .get(&id_key(request_id))
        .cloned()
    {
        cancel_control(&control);
    }
    Ok(())
}

fn cancel_control(control: &RequestControl) {
    let mut state = control.state.lock().expect("request state poisoned");
    if state.phase == RequestPhase::Open {
        state.phase = RequestPhase::Cancelled;
        terminate_running_child(&mut state);
    }
}

/// [`cancel_control`] without waiting for a lock another holder owns.
fn try_cancel_control(control: &RequestControl) {
    if let Ok(mut state) = control.state.try_lock()
        && state.phase == RequestPhase::Open
    {
        state.phase = RequestPhase::Cancelled;
        terminate_running_child(&mut state);
    }
}

fn terminate_control(control: &RequestControl) {
    terminate_running_child(&mut control.state.lock().expect("request state poisoned"));
}

fn terminate_running_child(state: &mut RequestState) {
    if let Some(child) = state.child.as_mut() {
        terminate_child(child);
    }
}

fn is_cancelled(control: &RequestControl) -> bool {
    control.state.lock().expect("request state poisoned").phase == RequestPhase::Cancelled
}

fn claim_response_for_dispatch(control: &RequestControl) -> bool {
    let mut state = control.state.lock().expect("request state poisoned");
    match state.phase {
        RequestPhase::Open => {
            state.phase = RequestPhase::ResponseClaimed;
            true
        }
        RequestPhase::ResponseClaimed => true,
        RequestPhase::Cancelled => false,
    }
}

fn commit_publication<T>(
    control: &RequestControl,
    publish: impl FnOnce() -> Result<T, String>,
) -> Result<T, CommandError> {
    let mut state = control.state.lock().expect("request state poisoned");
    if state.phase != RequestPhase::Open {
        return Err(CommandError::Cancelled);
    }
    // Staging has already completed. Keep the cancellation/side-effect
    // boundary to the single atomic no-clobber persistence operation.
    let result = publish().map_err(CommandError::Message);
    state.phase = RequestPhase::ResponseClaimed;
    result
}

#[cfg(unix)]
fn configure_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn configure_process_group(_command: &mut Command) {}

#[cfg(unix)]
fn poll_and_reap_child(state: &mut RequestState) -> io::Result<Option<ExitStatus>> {
    let Some(child) = state.child.as_mut() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "producer child is not running",
        ));
    };
    let pid = child.id().min(i32::MAX as u32) as libc::pid_t;
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    loop {
        // SAFETY: `info` is writable siginfo_t storage and `pid` names this
        // still-unreaped child. WNOWAIT retains the zombie, reserving its PID
        // while the process group it led is terminated.
        let result = unsafe {
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                info.as_mut_ptr(),
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        };
        if result == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            terminate_child(child);
            let _ = child.wait();
            state.child = None;
            return Err(error);
        }
    }
    // SAFETY: waitid initialized the zeroed structure on success. A zero pid
    // with WNOHANG means the child has not exited.
    let info = unsafe { info.assume_init() };
    if unsafe { info.si_pid() } == 0 {
        return Ok(None);
    }
    terminate_child(child);
    let status = child.wait();
    state.child = None;
    status.map(Some)
}

#[cfg(not(unix))]
fn poll_and_reap_child(state: &mut RequestState) -> io::Result<Option<ExitStatus>> {
    let Some(child) = state.child.as_mut() else {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "producer child is not running",
        ));
    };
    match child.try_wait() {
        Ok(Some(status)) => {
            // try_wait reaped the direct child. Clear it while holding the
            // cancellation state lock, before its PID can be reused.
            state.child = None;
            Ok(Some(status))
        }
        Ok(None) => Ok(None),
        Err(error) => {
            terminate_child(child);
            let _ = child.wait();
            state.child = None;
            Err(error)
        }
    }
}

#[cfg(unix)]
fn terminate_child(child: &mut Child) {
    let process_group = child.id().min(i32::MAX as u32) as i32;
    // SAFETY: a negative, positive child pid addresses only the process group
    // created for this producer. SIGKILL requires no shared memory contract.
    unsafe {
        libc::kill(-process_group, libc::SIGKILL);
    }
    let _ = child.kill();
}

#[cfg(not(unix))]
fn terminate_child(child: &mut Child) {
    // Rust's portable API terminates the direct producer. Rue MCP does not
    // claim descendant-tree cleanup on non-Unix hosts.
    let _ = child.kill();
}

fn producer_env(name: &str) -> Result<String, String> {
    env::var(name)
        .map_err(|_| format!("{name} is not set; run //crates/rue-mcp:server through Buck"))
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_number()
}

fn option_like_path(value: &str) -> bool {
    value.starts_with('-') && Path::new(value).is_relative()
}

fn valid_error_code_spelling(code: &str) -> bool {
    let bytes = code.as_bytes();
    bytes.len() == 5 && bytes[0] == b'E' && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn stage_output(source: &Path, destination: &Path) -> Result<tempfile::NamedTempFile, String> {
    stage_output_with(source, destination, || {})
}

fn stage_output_with(
    source: &Path,
    destination: &Path,
    staging_started: impl FnOnce(),
) -> Result<tempfile::NamedTempFile, String> {
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut source_file =
        File::open(source).map_err(|error| format!("failed to open compiler output: {error}"))?;
    let mut staged = tempfile::Builder::new()
        .prefix(".rue-mcp-publish-")
        .tempfile_in(parent)
        .map_err(|error| format!("failed to stage output in its destination directory: {error}"))?;
    staging_started();
    io::copy(&mut source_file, staged.as_file_mut())
        .map_err(|error| format!("failed to stage compiler output: {error}"))?;
    let permissions = fs::metadata(source)
        .map_err(|error| format!("failed to inspect compiler output: {error}"))?
        .permissions();
    fs::set_permissions(staged.path(), permissions)
        .map_err(|error| format!("failed to preserve compiler output permissions: {error}"))?;
    staged
        .as_file_mut()
        .sync_all()
        .map_err(|error| format!("failed to flush staged compiler output: {error}"))?;
    Ok(staged)
}

fn persist_output(staged: tempfile::NamedTempFile, destination: &Path) -> Result<(), String> {
    staged.persist_noclobber(destination).map_err(|error| {
        format!(
            "refusing to replace or reuse output destination {}: {}",
            destination.display(),
            error.error
        )
    })?;
    Ok(())
}

/// Check a program tool's arguments against its published input schema:
/// types, enums, integer bounds, required keys and unknown keys, nested
/// through arrays and objects.
fn validate_arguments(tool: &str, arguments: &Map<String, Value>) -> Result<(), String> {
    let tools = detailed_tools();
    let schema = tools["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|candidate| candidate["name"] == tool))
        .map(|tool| tool["inputSchema"].clone())
        .ok_or_else(|| format!("unknown tool: {tool}"))?;
    validate_value(&Value::Object(arguments.clone()), &schema, "arguments")
}

/// `arguments` of `tool` with the values that were sent as their JSON text.
/// A client that does not know an argument's type sends one so:
/// `bindings: "{\"a.rue\": \"a\"}"`, `diff: "true"`.
pub(crate) fn decoded(tool: &str, arguments: Map<String, Value>) -> Map<String, Value> {
    // Most calls hold nothing to look at.
    let plain = |value: &Value| match value {
        Value::String(text) => json_text(text).is_none() && scalar_text(text).is_none(),
        Value::Array(_) | Value::Object(_) => false,
        _ => true,
    };
    if arguments.values().all(plain) {
        return arguments;
    }
    let tools = detailed_tools();
    let mut tools = tools["tools"].as_array().into_iter().flatten();
    let Some(entry) = tools.find(|candidate| candidate["name"] == tool) else {
        return arguments;
    };
    let mut arguments = Value::Object(arguments);
    decode(&mut arguments, &entry["inputSchema"]);
    match arguments {
        Value::Object(arguments) => arguments,
        _ => unreachable!("an object stays one"),
    }
}

/// The list or object that `text` is the JSON of.
fn json_text(text: &str) -> Option<Value> {
    text.trim_start()
        .starts_with(['[', '{'])
        .then(|| serde_json::from_str(text).ok())
        .flatten()
}

/// The boolean or the decimal integer that `text` is.
fn scalar_text(text: &str) -> Option<Value> {
    match text {
        "true" => return Some(json!(true)),
        "false" => return Some(json!(false)),
        _ => {}
    }
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let signed = text.parse::<i64>().ok().map(Value::from);
    signed.or_else(|| text.parse::<u64>().ok().map(Value::from))
}

/// Put the list, object, boolean or integer where `value` holds its text and
/// `schema` takes it. A text that is none of these, or of another kind,
/// stays, and the validation refuses it. Where the schema takes text too,
/// only a list or an object is read from it: `"true"` and `"3"` are text.
fn decode(value: &mut Value, schema: &Value) {
    let forms = match schema.get("anyOf").and_then(Value::as_array) {
        Some(forms) => forms.as_slice(),
        None => std::slice::from_ref(schema),
    };
    let form = |kind: &str| forms.iter().find(|form| form["type"] == kind);
    if let Value::String(text) = value {
        match json_text(text) {
            Some(list @ Value::Array(_)) if form("array").is_some() => *value = list,
            Some(object @ Value::Object(_)) if form("object").is_some() => *value = object,
            _ => {
                match scalar_text(text).filter(|_| form("string").is_none()) {
                    Some(flag @ Value::Bool(_)) if form("boolean").is_some() => *value = flag,
                    Some(number @ Value::Number(_)) if form("integer").is_some() => *value = number,
                    _ => {}
                }
                return;
            }
        }
    }
    match value {
        Value::Array(items) => {
            if let Some(schema) = form("array").and_then(|form| form.get("items")) {
                items.iter_mut().for_each(|item| decode(item, schema));
            }
        }
        Value::Object(fields) => {
            let properties = form("object").and_then(|form| form.get("properties"));
            for (key, field) in fields {
                if let Some(schema) = properties.and_then(|properties| properties.get(key)) {
                    decode(field, schema);
                }
            }
        }
        _ => {}
    }
}

/// How the list or object that `schema` takes at `at` is written.
fn shape(schema: &Value, at: &str) -> String {
    let key = at.rsplit('.').next().unwrap_or(at);
    if let Some((_, shape)) = SHAPES.iter().find(|(shaped, _)| *shaped == key) {
        return (*shape).to_owned();
    }
    if let Some(example) = schema["examples"].get(0) {
        return example.to_string();
    }
    match schema["type"].as_str() {
        Some("array") => format!("[{}, ...]", shape(&schema["items"], "")),
        Some("object") => match schema["properties"].as_object() {
            Some(properties) => {
                let required = schema["required"].as_array();
                let needed = |key: &String| {
                    required.is_some_and(|required| required.iter().any(|one| one == key))
                };
                let mut keys = properties
                    .keys()
                    .map(|key| format!("{key}{}", if needed(key) { "" } else { "?" }))
                    .collect::<Vec<_>>();
                if schema["additionalProperties"] != json!(false) {
                    keys.push("...".to_owned());
                }
                format!("{{{}}}", keys.join(", "))
            }
            None => "{...}".to_owned(),
        },
        Some("integer") => "1".to_owned(),
        _ => "\"a\"".to_owned(),
    }
}

fn validate_value(value: &Value, schema: &Value, at: &str) -> Result<(), String> {
    if let Some(alternatives) = schema.get("anyOf").and_then(Value::as_array) {
        // The first alternative of the value's JSON type explains a miss.
        let mut first_error = None;
        for alternative in alternatives {
            match validate_value(value, alternative, at) {
                Ok(()) => return Ok(()),
                Err(error) => {
                    let same_kind = match alternative.get("type").and_then(Value::as_str) {
                        Some("object") => value.is_object(),
                        Some("string") => value.is_string(),
                        _ => false,
                    };
                    if same_kind || first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        return Err(first_error.unwrap_or_else(|| format!("{at} matches none of its forms")));
    }
    if let Some(choices) = schema.get("enum").and_then(Value::as_array)
        && !choices.contains(value)
    {
        return Err(format!(
            "{at} must be one of {}",
            Value::Array(choices.clone())
        ));
    }
    let Some(kind) = schema.get("type").and_then(Value::as_str) else {
        return Ok(());
    };
    match kind {
        "string" if value.is_string() => Ok(()),
        "boolean" if value.is_boolean() => Ok(()),
        "boolean" => Err(format!("{at} must be a boolean: true or false")),
        "integer" => {
            let Some(number) = value
                .as_i64()
                .map(i128::from)
                .or(value.as_u64().map(i128::from))
            else {
                return Err(format!("{at} must be an integer, such as 1"));
            };
            let bound = |key| schema.get(key).and_then(Value::as_u64).map(i128::from);
            if bound("minimum").is_some_and(|minimum| number < minimum)
                || bound("maximum").is_some_and(|maximum| number > maximum)
            {
                let range = match (bound("minimum"), bound("maximum")) {
                    (Some(minimum), Some(maximum)) => format!("from {minimum} to {maximum}"),
                    (Some(minimum), None) => format!("at least {minimum}"),
                    (_, maximum) => format!("at most {}", maximum.unwrap_or_default()),
                };
                return Err(format!("{at} must be {range}"));
            }
            Ok(())
        }
        "array" => {
            let items = value
                .as_array()
                .ok_or_else(|| format!("{at} must be an array: {}", shape(schema, at)))?;
            if let Some(item) = schema.get("items") {
                for (index, element) in items.iter().enumerate() {
                    validate_value(element, item, &format!("{at}[{index}]"))?;
                }
            }
            Ok(())
        }
        "object" => {
            let object = value
                .as_object()
                .ok_or_else(|| format!("{at} must be an object: {}", shape(schema, at)))?;
            let properties = schema.get("properties").and_then(Value::as_object);
            for required in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !object.contains_key(required) {
                    return Err(format!("{at}.{required} is required"));
                }
            }
            for (key, element) in object {
                match properties.and_then(|properties| properties.get(key)) {
                    Some(property) => validate_value(element, property, &format!("{at}.{key}"))?,
                    None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                        return Err(if at == "arguments" {
                            format!("unknown argument: {key}")
                        } else {
                            format!("unknown argument: {at}.{key}")
                        });
                    }
                    None => {}
                }
            }
            Ok(())
        }
        _ => Err(format!("{at} must be a {kind}")),
    }
}

fn reject_unknown(arguments: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    if let Some(key) = arguments
        .keys()
        .find(|key| !allowed.contains(&key.as_str()))
    {
        Err(format!("unknown argument: {key}"))
    } else {
        Ok(())
    }
}

fn required_string<'a>(arguments: &'a Map<String, Value>, key: &str) -> Result<&'a str, String> {
    arguments
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{key} must be a non-empty string"))
}

fn optional_string<'a>(
    arguments: &'a Map<String, Value>,
    key: &str,
) -> Result<Option<&'a str>, String> {
    match arguments.get(key) {
        None => Ok(None),
        Some(Value::String(value)) if !value.is_empty() => Ok(Some(value)),
        Some(_) => Err(format!("{key} must be a non-empty string")),
    }
}

/// A tool result that is plain text rather than JSON (the primer).
fn text_result(text: &str) -> Value {
    json!({"content": [{"type": "text", "text": text}], "isError": false})
}

fn help_tool(id: &Value, arguments: &Map<String, Value>) -> Value {
    if let Err(message) = validate_arguments("help", arguments) {
        return rpc_error(id.clone(), INVALID_PARAMS, message);
    }
    let tools = detailed_tools();
    let Some(wanted) = arguments.get("tool").and_then(Value::as_str) else {
        // One line per tool: its required arguments, then what it does.
        let usage = tools["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                let name = entry["name"].as_str()?;
                let short = SHORT_DESCRIPTIONS
                    .iter()
                    .find(|(tool, _)| *tool == name)
                    .map_or("", |(_, short)| short);
                let required = entry["inputSchema"]["required"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                Some((name.to_owned(), json!(format!("({required}) {short}"))))
            })
            .collect::<Map<_, _>>();
        return tool_success(json!({"tools": usage}));
    };
    match tools["tools"]
        .as_array()
        .and_then(|tools| tools.iter().find(|tool| tool["name"] == wanted))
    {
        Some(entry) => tool_success(json!({
            "tool": wanted,
            "description": entry["description"],
            "inputSchema": entry["inputSchema"],
        })),
        None => tool_error(format!("no tool named `{wanted}`")),
    }
}

fn tool_success(structured: Value) -> Value {
    tool_result(structured, false)
}

fn tool_error(message: impl Into<String>) -> Value {
    tool_result(json!({"error": message.into()}), true)
}

/// A tool result as one compact JSON text block. The tools declare no
/// output schema, so `structuredContent` is optional, and sending it too would
/// pay for the result twice: clients differ on which of the two copies they
/// hand the model, but every client shows text content.
fn tool_result(structured: Value, is_error: bool) -> Value {
    let text = serde_json::to_string(&structured).expect("JSON value always serializes");
    json!({"content": [{"type": "text", "text": text}], "isError": is_error})
}

fn rpc_result(id: Value, result: Value) -> Value {
    let mut result = result;
    if let Value::Object(object) = &mut result {
        object.insert(
            "resultType".to_string(),
            Value::String("complete".to_string()),
        );
        object.insert("_meta".to_string(), server_meta());
    }
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn rpc_error(id: Value, code: i64, message: impl Into<String>) -> Value {
    let mut response = Map::from_iter([
        ("jsonrpc".to_string(), Value::String("2.0".to_string())),
        (
            "error".to_string(),
            json!({"code": code, "message": message.into()}),
        ),
    ]);
    // Result._meta is the only 2026-07-28 serverInfo carrier. The final
    // JSONRPCErrorResponse schema has no metadata field.
    if valid_id(&id) {
        response.insert("id".to_string(), id);
    }
    Value::Object(response)
}

fn rpc_error_data(id: Value, code: i64, message: impl Into<String>, data: Value) -> Value {
    let mut response = rpc_error(id, code, message);
    response["error"]["data"] = data;
    response
}

fn server_meta() -> Value {
    json!({SERVER_INFO_KEY: {"name": SERVER_NAME, "version": VERSION}})
}

fn id_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| "null".to_string())
}

fn write_response(output: &Output, response: Value) {
    write_response_after(output, response, || {});
}

/// Write `response` once `first` has run, with no other response in between.
fn write_response_after(output: &Output, response: Value, first: impl FnOnce()) {
    let mut output = output.lock().expect("stdout lock poisoned");
    first();
    let _ = serde_json::to_writer(&mut *output, &response);
    let _ = output.write_all(b"\n");
    let _ = output.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(method: &str, params: Value) -> Value {
        let mut params = params.as_object().cloned().unwrap_or_default();
        params.insert(
            "_meta".to_string(),
            json!({
                PROTOCOL_VERSION_KEY: PROTOCOL_VERSION,
                CLIENT_CAPABILITIES_KEY: {},
            }),
        );
        json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params})
    }

    fn control() -> RequestControl {
        RequestControl {
            state: Mutex::new(RequestState {
                child: None,
                phase: RequestPhase::Open,
            }),
        }
    }

    #[test]
    fn current_protocol_discovery_and_tools_are_deterministic() {
        let discover = request("server/discover", json!({}));
        assert_eq!(validate_request(&discover).unwrap(), "server/discover");
        assert_eq!(
            discover_result()["supportedVersions"],
            json!([PROTOCOL_VERSION])
        );
        let tools = tools_result()["tools"].as_array().unwrap().clone();
        assert_eq!(
            tools
                .iter()
                .map(|tool| tool["name"].as_str().unwrap())
                .collect::<Vec<_>>(),
            [
                "compile",
                "check",
                "explain-error",
                "definition",
                "references",
                "impact",
                "rename",
                "change-signature",
                "add-field",
                "remove-field",
                "add-variant",
                "remove-variant",
                "set-visibility",
                "move",
                "move-file",
                "extract-function",
                "inline-function",
                "extract-variable",
                "inline-variable",
                "change-return-type",
                "extract-struct",
                "inline-struct",
                "convert-to-method",
                "convert-to-function",
                "outline",
                "show",
                "edit",
                "find",
                "rewrite",
                "introduce-enum",
                "introduce-newtype",
                "split-field",
                "commit",
                "script",
                "spec",
                "primer",
                "help"
            ]
        );
        // The default list is compact: it is re-sent to the model on every
        // turn. Long prose lives in `help` and the primer.
        let listed = serde_json::to_string(&tools).unwrap();
        assert!(
            listed.len() <= 12_110,
            "tools/list is {} bytes",
            listed.len()
        );
        assert!(!listed.contains("\"description\":\"Rename a function"));
    }

    /// Output that notes whether an id was still taken when some of a
    /// response could be read.
    struct Watched {
        requests: Requests,
        taken: Arc<AtomicBool>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl Write for Watched {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if !self.requests.lock().unwrap().is_empty() {
                self.taken.store(true, Ordering::Relaxed);
            }
            self.written.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn an_id_is_free_before_any_of_its_response_can_be_read() {
        let call = |name: &str, arguments: Value| {
            request("tools/call", json!({"name": name, "arguments": arguments}))
        };
        let mut no_version = request("tools/list", json!({}));
        no_version["params"]["_meta"] = json!({});
        let root = "/nowhere/main.rue";
        for (message, expected) in [
            (request("server/discover", json!({})), "supportedVersions"),
            (request("tools/list", json!({})), "\"tools\""),
            (
                request("resources/read", json!({"uri": "x"})),
                "unknown resource",
            ),
            (request("nothing", json!({})), "method not found"),
            (no_version, "must be a string"),
            (call("help", json!({"tool": "show"})), "\"result\""),
            (call("nothing", json!({})), "unknown tool"),
            (call("show", json!({"root": root})), "\"error\""),
            (
                call("show", json!({"root": root, "handles": ["f"]})),
                "\"result\"",
            ),
            (
                call("add-variant", json!({"root": root, "value": 0})),
                "\"error\"",
            ),
        ] {
            let requests: Requests = Arc::new(Mutex::new(HashMap::new()));
            let control = Arc::new(control());
            let key = id_key(&message["id"]);
            requests
                .lock()
                .unwrap()
                .insert(key.clone(), Arc::clone(&control));
            let registered = Registered {
                requests: Arc::clone(&requests),
                key: key.clone(),
                control: Arc::clone(&control),
            };
            let (taken, written) = (Arc::default(), Arc::default());
            let output: Output = Arc::new(Mutex::new(Box::new(Watched {
                requests: Arc::clone(&requests),
                taken: Arc::clone(&taken),
                written: Arc::clone(&written),
            })));
            dispatch(message, output, control, Arc::default(), &registered);
            let written = String::from_utf8(written.lock().unwrap().clone()).unwrap();
            assert!(written.contains(expected), "{expected}: {written}");
            assert!(!taken.load(Ordering::Relaxed), "{written}");

            // What ends the first leaves a second with its id alone.
            let second = Arc::new(super::tests::control());
            requests.lock().unwrap().insert(key, second);
            registered.release();
            assert_eq!(requests.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn malformed_and_old_protocol_requests_are_rejected_without_panicking() {
        let response = validate_request(&json!([])).unwrap_err();
        assert_eq!(response["error"]["code"], INVALID_REQUEST);
        assert!(response.get("_meta").is_none());
        assert!(response.get("id").is_none());
        let mut old = request("tools/list", json!({}));
        old["params"]["_meta"][PROTOCOL_VERSION_KEY] = json!("2025-11-25");
        let response = validate_request(&old).unwrap_err();
        assert_eq!(response["error"]["code"], UNSUPPORTED_PROTOCOL_VERSION);
    }

    #[test]
    fn cancellation_and_response_claim_have_one_winner() {
        let cancelled = control();
        cancel_control(&cancelled);
        assert!(!claim_response_for_dispatch(&cancelled));

        let responding = control();
        assert!(claim_response_for_dispatch(&responding));
        cancel_control(&responding);
        assert_eq!(
            responding.state.lock().unwrap().phase,
            RequestPhase::ResponseClaimed
        );
        assert!(claim_response_for_dispatch(&responding));
    }

    #[test]
    fn cancellation_during_staging_prevents_publication() {
        use std::sync::Barrier;

        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("producer-output");
        let destination = directory.path().join("published-output");
        fs::write(&source, b"program").unwrap();
        let request_control = Arc::new(control());
        let staging_started = Arc::new(Barrier::new(2));
        let staging_released = Arc::new(Barrier::new(2));
        let worker = {
            let control = Arc::clone(&request_control);
            let staging_started = Arc::clone(&staging_started);
            let staging_released = Arc::clone(&staging_released);
            let source = source.clone();
            let destination = destination.clone();
            thread::spawn(move || {
                let staged = stage_output_with(&source, &destination, || {
                    staging_started.wait();
                    staging_released.wait();
                })
                .unwrap();
                commit_publication(&control, || persist_output(staged, &destination))
            })
        };
        staging_started.wait();
        cancel_control(&request_control);
        staging_released.wait();
        assert!(matches!(
            worker.join().unwrap(),
            Err(CommandError::Cancelled)
        ));
        assert!(!destination.exists());
    }

    #[test]
    fn final_persist_and_cancellation_have_one_ordered_winner() {
        use std::sync::Barrier;

        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("producer-output");
        let destination = directory.path().join("published-output");
        fs::write(&source, b"program").unwrap();
        let staged = stage_output(&source, &destination).unwrap();
        let request_control = Arc::new(control());
        let commit_locked = Arc::new(Barrier::new(2));
        let commit_released = Arc::new(Barrier::new(2));
        let worker = {
            let control = Arc::clone(&request_control);
            let destination = destination.clone();
            let commit_locked = Arc::clone(&commit_locked);
            let commit_released = Arc::clone(&commit_released);
            thread::spawn(move || {
                commit_publication(&control, || {
                    commit_locked.wait();
                    commit_released.wait();
                    persist_output(staged, &destination)
                })
            })
        };
        commit_locked.wait();
        let cancellation_started = Arc::new(Barrier::new(2));
        let canceller = {
            let control = Arc::clone(&request_control);
            let cancellation_started = Arc::clone(&cancellation_started);
            thread::spawn(move || {
                cancellation_started.wait();
                cancel_control(&control);
            })
        };
        cancellation_started.wait();
        commit_released.wait();
        assert!(worker.join().unwrap().is_ok());
        canceller.join().unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"program");
        assert!(claim_response_for_dispatch(&request_control));

        let occupied = directory.path().join("occupied");
        fs::write(&occupied, b"existing").unwrap();
        let staged = stage_output(&source, &occupied).unwrap();
        let failed = control();
        assert!(matches!(
            commit_publication(&failed, || persist_output(staged, &occupied)),
            Err(CommandError::Message(_))
        ));
        assert!(claim_response_for_dispatch(&failed));
        assert_eq!(fs::read(&occupied).unwrap(), b"existing");
    }

    #[test]
    fn current_request_metadata_and_method_shapes_are_validated() {
        let mut valid = request("tools/list", json!({"cursor": "next", "extension": true}));
        valid["params"]["_meta"][CLIENT_INFO_KEY] =
            json!({"name": "test", "version": "1", "extension": true});
        valid["params"]["_meta"][CLIENT_CAPABILITIES_KEY] =
            json!({"roots": {}, "custom.example/capability": true});
        valid["params"]["_meta"]["progressToken"] = json!(3.5);
        assert_eq!(validate_request(&valid).unwrap(), "tools/list");

        let mut valid_call = request(
            "tools/call",
            json!({
                "name": "error-metadata",
                "inputResponses": {
                    "roots": {"roots": [{"uri": "file:///workspace", "extension": true}]},
                    "elicitation": {"action": "accept", "content": {"answer": "yes", "score": 1.5}},
                    "sampling": {
                        "content": {
                            "type": "tool_result",
                            "toolUseId": "call-1",
                            "content": [
                                {
                                    "type": "resource_link",
                                    "name": "source",
                                    "title": "Source",
                                    "uri": "file:///workspace/main.rue",
                                    "description": "root module",
                                    "mimeType": "text/plain",
                                    "size": 12.5,
                                    "icons": [{"src": "data:image/png;base64,AA==", "theme": "light"}],
                                    "annotations": {"priority": 0.5},
                                    "_meta": {"example/key": true}
                                },
                                {
                                    "type": "resource",
                                    "resource": {
                                        "uri": "file:///workspace/main.rue",
                                        "mimeType": "text/plain",
                                        "text": "fn main() {}",
                                        "_meta": {"example/key": true}
                                    }
                                }
                            ]
                        },
                        "model": "m",
                        "role": "assistant"
                    }
                }
            }),
        );
        valid_call["params"]["_meta"][CLIENT_INFO_KEY] = json!({
            "name": "test",
            "version": "1",
            "icons": [{"src": "data:image/png;base64,AA==", "sizes": ["16x16"], "theme": "dark", "extension": true}]
        });
        assert_eq!(validate_request(&valid_call).unwrap(), "tools/call");

        valid["params"]["cursor"] = json!(3);
        assert_eq!(
            validate_request(&valid).unwrap_err()["error"]["code"],
            INVALID_PARAMS
        );
        let mut invalid_capability = request("server/discover", json!({}));
        invalid_capability["params"]["_meta"][CLIENT_CAPABILITIES_KEY] =
            json!({"sampling": {"tools": true}});
        assert_eq!(
            validate_request(&invalid_capability).unwrap_err()["error"]["code"],
            INVALID_PARAMS
        );
        let mut invalid_response = request(
            "tools/call",
            json!({"name": "error-metadata", "inputResponses": {"bad": {}}}),
        );
        assert_eq!(
            validate_request(&invalid_response).unwrap_err()["error"]["code"],
            INVALID_PARAMS
        );
        for bad in [
            json!({"roots": [{"uri": "https://example.com"}]}),
            json!({"roots": [{"uri": "file:///workspace", "_meta": 7}]}),
            json!({
                "content": {
                    "type": "tool_result",
                    "toolUseId": "call-1",
                    "content": [{"type": "resource", "resource": {"uri": "file:///x", "text": "x", "_meta": 7}}]
                },
                "model": "m",
                "role": "assistant"
            }),
            json!({
                "content": {
                    "type": "tool_result",
                    "toolUseId": "call-1",
                    "content": [{"type": "resource_link", "name": "x", "uri": "file:///x", "icons": [{"src": 7}]}]
                },
                "model": "m",
                "role": "assistant"
            }),
        ] {
            let invalid = request(
                "tools/call",
                json!({"name": "error-metadata", "inputResponses": {"bad": bad}}),
            );
            assert_eq!(
                validate_request(&invalid).unwrap_err()["error"]["code"],
                INVALID_PARAMS
            );
        }
        invalid_response["params"]
            .as_object_mut()
            .unwrap()
            .remove("inputResponses");
        invalid_response["params"]["_meta"][CLIENT_INFO_KEY] =
            json!({"name": "test", "version": "1", "icons": [{}]});
        assert_eq!(
            validate_request(&invalid_response).unwrap_err()["error"]["code"],
            INVALID_PARAMS
        );
    }

    #[test]
    fn tool_results_are_one_compact_json_text_block() {
        let result = explain_tool(
            &json!(7),
            Map::from_iter([("code".to_string(), json!("E0201"))]),
        );
        assert_eq!(result["isError"], false);
        assert!(result.get("structuredContent").is_none());
        let text: Value =
            serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(text["code"], "E0201");
    }

    #[test]
    fn compiler_json_batches_are_flattened_without_changing_diagnostics() {
        let expected = json!({"code":"E0201","helps":[],"message":"undefined variable","notes":[],"severity":"error","spans":[],"suggestions":[]});
        let output = std::process::Output {
            status: success_status(),
            stdout: Vec::new(),
            stderr: format!("[{}]\n", serde_json::to_string(&expected).unwrap()).into_bytes(),
        };
        let result = compiler_result(output, None).unwrap();
        assert_eq!(result["diagnostics"], json!([expected]));
    }

    #[cfg(unix)]
    fn success_status() -> std::process::ExitStatus {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(0)
    }

    #[cfg(windows)]
    fn success_status() -> std::process::ExitStatus {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(0)
    }

    #[test]
    fn source_guards_pin_canonical_authorities() {
        let source = include_str!("main.rs");
        assert!(source.contains("error_code_metadata()"));
        assert!(source.contains("error_code_explanation(code)"));
        assert!(source.contains(".arg(\"--error-format\")"));
        assert!(source.contains(".arg(\"--linker\")"));
        assert!(source.contains("command.arg(\"--source-manifest\")"));
        assert!(source.contains("command.arg(\"--machine-index\")"));
        assert!(!source.contains(concat!("FilesystemCompilerHost", "::open")));
    }
}
