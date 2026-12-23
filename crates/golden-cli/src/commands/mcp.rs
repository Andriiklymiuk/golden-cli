//! `golden mcp`: a Model Context Protocol server on stdio, so an agent can list,
//! run and send the collections without a shell. Each tool call runs this same
//! binary as a child process, so results match the CLI exactly.

use std::io::{self, BufRead, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use serde_json::{json, Value};

const PROTOCOL_VERSION: &str = "2025-06-18";
const SAFE_METHODS: [&str; 3] = ["GET", "HEAD", "OPTIONS"];
const CHILD_OUTPUT_CAP: usize = 16 * 1024 * 1024;
const RESULT_CAP: usize = 60_000;
const DEFAULT_BODY_CAP: usize = 20_000;
const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 30_000;
const DEFAULT_MAX_SECONDS: u64 = 600;
const FAILURE_BODY_CAP: usize = 2_000;
const MAX_LOAD_USERS: u64 = 64;

struct Server {
    read_only: bool,
    collections: Vec<String>,
}

struct ToolOutput {
    text: String,
    /// What golden wrote to stderr: warnings and hints that are not part of the report.
    notes: String,
    is_error: bool,
}

impl ToolOutput {
    fn with_notes(self) -> String {
        match (self.text.is_empty(), self.notes.is_empty()) {
            (_, true) => self.text,
            (true, false) => self.notes,
            (false, false) => format!("{}\n{}", self.text, self.notes),
        }
    }
}

fn fail(text: impl Into<String>) -> ToolOutput {
    ToolOutput {
        text: text.into(),
        notes: String::new(),
        is_error: true,
    }
}

fn string_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
}

fn flag(args: &Value, key: &str) -> bool {
    args.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn list_arg(args: &Value, key: &str) -> Vec<String> {
    match args.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        Some(Value::String(s)) if !s.is_empty() => vec![s.clone()],
        _ => Vec::new(),
    }
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": { "type": "object", "properties": properties, "required": required },
    })
}

/// Keeps at most `CHILD_OUTPUT_CAP` bytes and drops the rest, so a huge
/// response cannot grow the server's memory.
fn read_capped(mut reader: impl Read) -> String {
    let mut kept: Vec<u8> = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let room = CHILD_OUTPUT_CAP.saturating_sub(kept.len());
                kept.extend_from_slice(&buf[..n.min(room)]);
            }
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

fn truncate(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut end = cap;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{}\n[truncated: {} of {} bytes shown]",
        &text[..end],
        end,
        text.len()
    )
}

fn mask_headers(headers: &mut Value) {
    if let Some(list) = headers.as_array_mut() {
        for h in list {
            let sensitive = h
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(golden_core::curl::is_sensitive_header);
            if sensitive {
                h["value"] = Value::String("***".into());
            }
        }
    }
}

/// Totals, one row per request, and detail only where something failed or logged.
fn compact_run(report: &Value) -> Value {
    let mut requests = Vec::new();
    for collection in report["collections"].as_array().into_iter().flatten() {
        for iteration in collection["iterations"].as_array().into_iter().flatten() {
            for r in iteration["requests"].as_array().into_iter().flatten() {
                let assertions = r["assertions"].as_array().cloned().unwrap_or_default();
                let failed: Vec<Value> = assertions
                    .iter()
                    .filter(|a| a["passed"] == false)
                    .map(|a| json!({ "name": a["name"], "error": a["error"] }))
                    .collect();
                let mut row = json!({
                    "collection": collection["name"],
                    "id": r["id"],
                    "name": r["name"],
                    "method": r["method"],
                    "status": r["status"],
                    "time_ms": r["time_ms"],
                    "assertions": format!("{}/{} passed", assertions.len() - failed.len(), assertions.len()),
                });
                if iteration["index"].as_u64().unwrap_or(1) > 1 {
                    row["iteration"] = iteration["index"].clone();
                }
                if !failed.is_empty() {
                    row["failed"] = Value::Array(failed);
                    row["url"] = r["url"].clone();
                }
                if !r["error"].is_null() {
                    row["error"] = r["error"].clone();
                    row["url"] = r["url"].clone();
                }
                if r["logs"].as_array().is_some_and(|l| !l.is_empty()) {
                    row["logs"] = r["logs"].clone();
                }
                if !r["snapshot"].is_null() {
                    row["snapshot"] = r["snapshot"].clone();
                }
                if r["passed"] == false {
                    explain_failure(&mut row, r, &collection["file"]);
                }
                requests.push(row);
            }
        }
    }
    json!({ "totals": report["totals"], "requests": requests })
}

/// Where the request is defined, why golden thinks it failed, and what the server answered.
fn explain_failure(row: &mut Value, request: &Value, file: &Value) {
    if let (Some(file), Some(line)) = (file.as_str(), request["line"].as_u64()) {
        row["at"] = json!(format!("{file}:{line}"));
    }
    let failure = &request["failure"];
    if let Some(hint) = failure["hint"].as_str() {
        row["hint"] = json!(hint);
    }
    if let Some(body) = failure["response"]["body"].as_str() {
        row["response"] = json!({
            "status": failure["response"]["status"],
            "body": truncate(body, FAILURE_BODY_CAP),
        });
    }
}

fn note_lines(notes: &str) -> Vec<&str> {
    notes
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect()
}

/// Body as text cut at `body_cap`, credential headers masked.
fn readable_send(report: &Value, body_cap: usize) -> Value {
    let mut out = report.clone();
    mask_headers(&mut out["request"]["headers"]);
    if let Some(response) = out.get_mut("response").filter(|r| r.is_object()) {
        mask_headers(&mut response["headers"]);
        if let Some(obj) = response.as_object_mut() {
            obj.remove("cookies");
            let encoded = obj.remove("body_base64");
            obj.remove("body_truncated");
            let bytes = encoded
                .as_ref()
                .and_then(Value::as_str)
                .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b).ok())
                .unwrap_or_default();
            let body = match String::from_utf8(bytes) {
                Ok(text) => truncate(&text, body_cap),
                Err(e) => format!("[binary body, {} bytes]", e.as_bytes().len()),
            };
            obj.insert("body".into(), Value::String(body));
        }
    }
    out
}

fn reshape(out: ToolOutput, shape: impl Fn(&Value) -> Value) -> ToolOutput {
    if out.is_error {
        return out;
    }
    let Ok(report) = serde_json::from_str::<Value>(&out.text) else {
        return out;
    };
    let mut shaped = shape(&report);
    let notes = note_lines(&out.notes);
    if !notes.is_empty() && shaped.is_object() {
        shaped["notes"] = json!(notes);
    }
    ToolOutput {
        text: serde_json::to_string_pretty(&shaped).unwrap_or(out.text),
        notes: String::new(),
        is_error: false,
    }
}

impl Server {
    fn tools(&self) -> Value {
        let cwd = json!({ "type": "string", "description": "Project directory to run in. Default: where the server started." });
        let env = json!({ "type": "string", "description": "Env file path, or a name that resolves to .env.<name>." });
        let timeout = json!({ "type": "integer", "description": "Per-request timeout in milliseconds. Default 30000." });
        let writes = if self.read_only {
            " This server is read-only: only GET, HEAD and OPTIONS requests are sent."
        } else {
            ""
        };
        json!([
            tool(
                "list_collections",
                "List the Postman collections in the project with their folders and requests.",
                json!({
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Collection files or directories. Default: every discovered collection." },
                    "filter": { "type": "string", "description": "Glob on request and folder names. With a `/` it matches the folder path too, for example `Users/*`." },
                    "json": { "type": "boolean", "description": "Return JSON with each request's id, folder path, method, URL and line in the file, instead of the text tree." },
                    "cwd": cwd,
                }),
                &[],
            ),
            tool(
                "run_collections",
                &format!("Run collections with their pre-request and test scripts. Returns totals and one row per request. A failed row also has the failed tests, `at` (file:line of the request), a hint when golden has one, and the response status and body. `notes` holds golden's warnings.{writes}"),
                json!({
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Collection files or directories. Default: every discovered collection." },
                    "env": env,
                    "filter": { "type": "string", "description": "Glob on request and folder names. With a `/` it matches the folder path too, for example `Users/*`." },
                    "methods": { "type": "array", "items": { "type": "string" }, "description": "Only requests with these HTTP methods, for example [\"GET\"]." },
                    "failed_only": { "type": "boolean", "description": "Run only the requests that failed the last time these collections ran. Use it after a fix." },
                    "changed_since": { "type": "string", "description": "Run only the requests whose definition changed since this git ref (for example HEAD or origin/main), plus the requests they need variables from." },
                    "snapshots": { "type": "string", "enum": ["check", "update"], "description": "check: compare each response with the saved snapshot and save the ones that have none. update: accept the responses as the new snapshots." },
                    "snapshot_ignore": { "type": "array", "items": { "type": "string" }, "description": "Response fields a snapshot ignores, for example [\"updatedAt\", \"items.*.price\"]." },
                    "parallel": { "type": "integer", "minimum": 1, "description": "Run this many collection files at the same time. Default 1." },
                    "iterations": { "type": "integer", "minimum": 1 },
                    "bail": { "type": "boolean", "description": "Stop on the first failure." },
                    "verbose": { "type": "boolean", "description": "Return the full report (every assertion) instead of the compact one." },
                    "max_seconds": { "type": "integer", "minimum": 1, "description": "Stop the whole run after this many seconds. Default 600." },
                    "timeout_ms": timeout,
                    "cwd": cwd,
                }),
                &[],
            ),
            tool(
                "send_request",
                &format!("Send one request through the script pipeline. Returns the request, the response (body as text, cut at max_body_bytes) and the test results. Credential headers are masked.{writes}"),
                json!({
                    "collection": { "type": "string", "description": "Collection name (info.name), file stem or file path." },
                    "request": { "type": "string", "description": "Request name, or Folder/Request." },
                    "env": env,
                    "index": { "type": "integer", "minimum": 1, "description": "Which one, when several requests share the name." },
                    "max_body_bytes": { "type": "integer", "minimum": 0, "description": "Cut the response body after this many bytes. Default 20000." },
                    "timeout_ms": timeout,
                    "cwd": cwd,
                }),
                &["collection", "request"],
            ),
            tool(
                "request_curl",
                "Return the curl command of one request, with credentials masked.",
                json!({
                    "collection": { "type": "string" },
                    "request": { "type": "string" },
                    "index": { "type": "integer", "minimum": 1 },
                    "cwd": cwd,
                }),
                &["collection", "request"],
            ),
            tool(
                "check_setup",
                "Check the project before a run: which collection files are valid, which variables have no value, and what to do about each problem. Sends nothing.",
                json!({ "cwd": cwd }),
                &[],
            ),
            tool(
                "load_test",
                &format!("Run collections with several users at the same time for a set time. Returns throughput and latency percentiles (ms) for each request and for all of them. Only hosts on this machine or a private network get load; for any other host the user must run `golden load --target <host>` in a terminal.{writes}"),
                json!({
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Collection files or directories. Default: every discovered collection." },
                    "users": { "type": "integer", "minimum": 1, "maximum": MAX_LOAD_USERS, "description": "Users running the collection at the same time. Default 1." },
                    "duration": { "type": "string", "description": "How long to run: 10s, 2m, 500ms. Default 10s. Keep it under max_seconds." },
                    "ramp_up": { "type": "string", "description": "Start the users one after another over this time." },
                    "max_p95_ms": { "type": "number", "description": "Report a failed limit when the 95th percentile latency is above this." },
                    "max_error_rate": { "type": "number", "description": "Report a failed limit when more than this percent of the requests fail." },
                    "env": env,
                    "filter": { "type": "string", "description": "Glob on request and folder names." },
                    "methods": { "type": "array", "items": { "type": "string" }, "description": "Only requests with these HTTP methods." },
                    "max_seconds": { "type": "integer", "minimum": 1, "description": "Stop the whole call after this many seconds. Default 600." },
                    "timeout_ms": timeout,
                    "cwd": cwd,
                }),
                &[],
            ),
        ])
    }

    fn golden(&self, args: &Value, cli: Vec<String>) -> ToolOutput {
        let exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return fail(format!("cannot locate the golden binary: {e}")),
        };
        let mut command = Command::new(exe);
        command.args(&cli);
        for root in &self.collections {
            command.arg("--collections").arg(root);
        }
        if let Some(dir) = string_arg(args, "cwd") {
            let dir = PathBuf::from(dir);
            if !dir.is_dir() {
                return fail(format!("cwd is not a directory: {}", dir.display()));
            }
            command.current_dir(dir);
        }
        command
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let max_seconds = args
            .get("max_seconds")
            .and_then(Value::as_u64)
            .filter(|s| *s > 0)
            .unwrap_or(DEFAULT_MAX_SECONDS);
        let mut child = match command.spawn() {
            Ok(c) => c,
            Err(e) => return fail(format!("cannot start golden: {e}")),
        };
        let out_reader = child
            .stdout
            .take()
            .map(|r| std::thread::spawn(|| read_capped(r)));
        let err_reader = child
            .stderr
            .take()
            .map(|r| std::thread::spawn(|| read_capped(r)));
        let deadline = Instant::now() + Duration::from_secs(max_seconds);
        let mut timed_out = false;
        let code = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status.code().unwrap_or(-1),
                Ok(None) if Instant::now() >= deadline => {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break -1;
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                Err(_) => break -1,
            }
        };
        let join = |h: Option<std::thread::JoinHandle<String>>| {
            h.and_then(|h| h.join().ok()).unwrap_or_default()
        };
        let stdout = join(out_reader).trim().to_string();
        let stderr = join(err_reader).trim().to_string();
        if timed_out {
            return fail(format!(
                "golden did not finish in {max_seconds}s and was stopped. Narrow the run with paths, filter or methods, or raise max_seconds."
            ));
        }
        let is_error = code != 0 && code != 1;
        if stdout.is_empty() && stderr.is_empty() {
            return ToolOutput {
                text: format!("golden exited with code {code} and no output"),
                notes: String::new(),
                is_error,
            };
        }
        // Exit 1 is "an assertion failed": a valid report, not a tool error.
        ToolOutput {
            text: stdout,
            notes: stderr,
            is_error,
        }
    }

    fn request_method(&self, args: &Value) -> Result<String, ToolOutput> {
        let out = self.curl(args, false);
        if out.is_error {
            return Err(out);
        }
        out.text
            .lines()
            .next()
            .and_then(|l| l.strip_prefix("curl -X "))
            .map(|rest| rest.split_whitespace().next().unwrap_or("").to_uppercase())
            .filter(|m| !m.is_empty())
            .ok_or_else(|| fail("could not read the request method"))
    }

    fn curl(&self, args: &Value, mask: bool) -> ToolOutput {
        let (Some(collection), Some(request)) =
            (string_arg(args, "collection"), string_arg(args, "request"))
        else {
            return fail("collection and request are required");
        };
        let mut cli = vec![
            "curl".to_string(),
            collection.to_string(),
            request.to_string(),
        ];
        if mask {
            cli.push("--mask".into());
        }
        if let Some(index) = args.get("index").and_then(Value::as_u64) {
            cli.extend(["--index".into(), index.to_string()]);
        }
        self.golden(args, cli)
    }

    /// The `--method` flags of a run; a read-only server sends safe methods only.
    fn allowed_methods(&self, args: &Value) -> Result<Vec<String>, ToolOutput> {
        let mut methods: Vec<String> = list_arg(args, "methods")
            .iter()
            .map(|m| m.to_uppercase())
            .collect();
        if self.read_only {
            if methods.is_empty() {
                methods = SAFE_METHODS.iter().map(|m| m.to_string()).collect();
            } else if let Some(bad) = methods.iter().find(|m| !SAFE_METHODS.contains(&m.as_str())) {
                return Err(fail(format!(
                    "read-only server: {bad} requests are not allowed"
                )));
            }
        }
        Ok(methods
            .into_iter()
            .flat_map(|method| ["--method".to_string(), method])
            .collect())
    }

    fn load_test(&self, args: &Value) -> ToolOutput {
        let mut cli = vec!["load".to_string()];
        cli.extend(list_arg(args, "paths"));
        cli.extend(["--reporter".into(), "json".into()]);
        let users = args.get("users").and_then(Value::as_u64).unwrap_or(1);
        if users > MAX_LOAD_USERS {
            return fail(format!(
                "load_test runs at most {MAX_LOAD_USERS} users. For more, the user runs `golden load --users {users}` in a terminal."
            ));
        }
        cli.extend(["--users".into(), users.max(1).to_string()]);
        for (key, flag) in [
            ("duration", "--duration"),
            ("ramp_up", "--ramp-up"),
            ("env", "--env"),
            ("filter", "--filter"),
        ] {
            if let Some(value) = string_arg(args, key) {
                cli.extend([flag.to_string(), value.to_string()]);
            }
        }
        for (key, flag) in [
            ("max_p95_ms", "--max-p95"),
            ("max_error_rate", "--max-error-rate"),
        ] {
            if let Some(value) = args.get(key).and_then(Value::as_f64) {
                cli.extend([flag.to_string(), value.to_string()]);
            }
        }
        match self.allowed_methods(args) {
            Ok(methods) => cli.extend(methods),
            Err(refused) => return refused,
        }
        let timeout = args
            .get("timeout_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS);
        cli.extend(["--timeout".into(), timeout.to_string()]);
        let mut out = self.golden(args, cli);
        if out.is_error && out.notes.contains("--target") {
            out.notes.push_str(
                "\nload_test cannot name a target. The user runs that command in a terminal.",
            );
        }
        reshape(out, Value::clone)
    }

    fn call(&self, name: &str, args: &Value) -> ToolOutput {
        match name {
            "list_collections" => {
                let mut cli = vec!["list".to_string()];
                cli.extend(list_arg(args, "paths"));
                if let Some(filter) = string_arg(args, "filter") {
                    cli.extend(["--filter".into(), filter.into()]);
                }
                if flag(args, "json") {
                    cli.push("--json".into());
                }
                self.golden(args, cli)
            }
            "check_setup" => self.golden(args, vec!["doctor".into(), "--json".into()]),
            "load_test" => self.load_test(args),
            "run_collections" => {
                let mut cli = vec!["run".to_string()];
                cli.extend(list_arg(args, "paths"));
                cli.extend(["--reporter".into(), "json".into()]);
                if let Some(env) = string_arg(args, "env") {
                    cli.extend(["--env".into(), env.into()]);
                }
                if let Some(filter) = string_arg(args, "filter") {
                    cli.extend(["--filter".into(), filter.into()]);
                }
                match self.allowed_methods(args) {
                    Ok(methods) => cli.extend(methods),
                    Err(refused) => return refused,
                }
                if flag(args, "failed_only") {
                    cli.push("--failed".into());
                }
                if let Some(reference) = string_arg(args, "changed_since") {
                    cli.push(format!("--changed={reference}"));
                }
                match string_arg(args, "snapshots") {
                    None => {}
                    Some("check") => cli.push("--snapshot".into()),
                    Some("update") => cli.push("--update-snapshots".into()),
                    Some(other) => {
                        return fail(format!(
                            "snapshots is \"check\" or \"update\", not \"{other}\""
                        ))
                    }
                }
                for field in list_arg(args, "snapshot_ignore") {
                    cli.extend(["--snapshot-ignore".into(), field]);
                }
                if let Some(n) = args.get("parallel").and_then(Value::as_u64) {
                    cli.extend(["--parallel".into(), n.max(1).to_string()]);
                }
                if let Some(n) = args.get("iterations").and_then(Value::as_u64) {
                    cli.extend(["--iterations".into(), n.to_string()]);
                }
                if flag(args, "bail") {
                    cli.push("--bail".into());
                }
                let timeout = args
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS);
                cli.extend(["--timeout".into(), timeout.to_string()]);
                let out = self.golden(args, cli);
                if flag(args, "verbose") {
                    out
                } else {
                    reshape(out, compact_run)
                }
            }
            "send_request" => {
                let (Some(collection), Some(request)) =
                    (string_arg(args, "collection"), string_arg(args, "request"))
                else {
                    return fail("collection and request are required");
                };
                if self.read_only {
                    match self.request_method(args) {
                        Ok(method) if SAFE_METHODS.contains(&method.as_str()) => {}
                        Ok(method) => {
                            return fail(format!(
                                "read-only server: {method} requests are not allowed"
                            ))
                        }
                        Err(out) => return out,
                    }
                }
                let mut cli = vec![
                    "send".to_string(),
                    collection.to_string(),
                    request.to_string(),
                    "--reporter".into(),
                    "json".into(),
                ];
                if let Some(env) = string_arg(args, "env") {
                    cli.extend(["--env".into(), env.into()]);
                }
                if let Some(index) = args.get("index").and_then(Value::as_u64) {
                    cli.extend(["--index".into(), index.to_string()]);
                }
                let timeout = args
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS);
                cli.extend(["--timeout".into(), timeout.to_string()]);
                let body_cap = args
                    .get("max_body_bytes")
                    .and_then(Value::as_u64)
                    .map(|n| n as usize)
                    .unwrap_or(DEFAULT_BODY_CAP);
                reshape(self.golden(args, cli), |report| {
                    readable_send(report, body_cap)
                })
            }
            "request_curl" => self.curl(args, true),
            other => fail(format!("unknown tool: {other}")),
        }
    }

    /// One JSON-RPC message in, the reply out. `None` for a notification.
    fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").cloned().filter(|v| !v.is_null())?;
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        let result = match method {
            "initialize" => json!({
                "protocolVersion": params
                    .get("protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or(PROTOCOL_VERSION),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "golden", "version": env!("CARGO_PKG_VERSION") },
                "instructions": "Runs the Postman v2.1 collections in this project. Start with list_collections; check_setup says what is missing when a run cannot start. run_collections returns totals and one row per request: a failed row carries the failed tests, where the request is defined (file:line) and what the server answered. After a fix, run_collections with failed_only reruns only what failed. A request with status >= 400 fails only when it has no tests.",
            }),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": self.tools() }),
            "tools/call" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let args = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let out = self.call(name, &args);
                let is_error = out.is_error;
                json!({
                    "content": [{ "type": "text", "text": truncate(&out.with_notes(), RESULT_CAP) }],
                    "isError": is_error,
                })
            }
            _ => {
                return Some(json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": format!("method not found: {method}") },
                }))
            }
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }
}

/// Serve MCP over stdin/stdout until stdin closes. Returns the exit code.
pub fn execute(read_only: bool, collections: &[String]) -> i32 {
    let server = Server {
        read_only,
        collections: collections.to_vec(),
    };
    let stdin = io::stdin();
    let mut stdout = io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => server.handle(&message),
            Err(e) => Some(json!({
                "jsonrpc": "2.0",
                "id": null,
                "error": { "code": -32700, "message": format!("parse error: {e}") },
            })),
        };
        if let Some(reply) = reply {
            if writeln!(stdout, "{reply}")
                .and_then(|_| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server(read_only: bool) -> Server {
        Server {
            read_only,
            collections: Vec::new(),
        }
    }

    #[test]
    fn initialize_echoes_protocol_and_names_the_server() {
        let reply = server(false)
            .handle(&json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" } }))
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2024-11-05");
        assert_eq!(reply["result"]["serverInfo"]["name"], "golden");
        assert!(reply["result"]["capabilities"]["tools"].is_object());
    }

    #[test]
    fn notifications_get_no_reply_and_unknown_methods_error() {
        let s = server(false);
        assert!(s
            .handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
            .is_none());
        let reply = s
            .handle(&json!({ "jsonrpc": "2.0", "id": 7, "method": "nope" }))
            .unwrap();
        assert_eq!(reply["error"]["code"], -32601);
        assert_eq!(reply["id"], 7);
    }

    #[test]
    fn lists_every_tool_with_a_schema() {
        let reply = server(false)
            .handle(&json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
            .unwrap();
        let tools = reply["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            [
                "list_collections",
                "run_collections",
                "send_request",
                "request_curl",
                "check_setup",
                "load_test"
            ]
        );
        assert!(tools.iter().all(|t| t["inputSchema"]["type"] == "object"));
    }

    #[test]
    fn read_only_refuses_write_methods_before_running_anything() {
        let out = server(true).call("run_collections", &json!({ "methods": ["GET", "post"] }));
        assert!(out.is_error);
        assert!(
            out.text.contains("POST requests are not allowed"),
            "{}",
            out.text
        );
    }

    #[test]
    fn compact_run_keeps_detail_only_for_failures() {
        let report = json!({
            "collections": [{ "name": "C", "iterations": [{ "index": 1, "requests": [
                { "name": "ok", "method": "GET", "url": "http://x/ok", "status": 200, "time_ms": 3,
                  "assertions": [{ "name": "a", "passed": true, "error": null }], "error": null },
                { "name": "bad", "method": "GET", "url": "http://x/bad", "status": 500, "time_ms": 4,
                  "assertions": [{ "name": "b", "passed": false, "error": "boom" }], "error": null,
                  "logs": ["hello"] }
            ] }] }],
            "totals": { "requests": 2, "failed_assertions": 1 }
        });
        let compact = compact_run(&report);
        assert_eq!(compact["totals"]["requests"], 2);
        let rows = compact["requests"].as_array().unwrap();
        assert_eq!(rows[0]["assertions"], "1/1 passed");
        assert!(rows[0].get("failed").is_none() && rows[0].get("url").is_none());
        assert_eq!(rows[1]["failed"][0]["error"], "boom");
        assert_eq!(rows[1]["url"], "http://x/bad");
        assert_eq!(rows[1]["logs"][0], "hello");
    }

    #[test]
    fn readable_send_decodes_cuts_and_masks() {
        let body = base64::engine::general_purpose::STANDARD.encode("0123456789");
        let report = json!({
            "request": { "name": "r", "headers": [
                { "key": "Authorization", "value": "Bearer secret" }, { "key": "Accept", "value": "*/*" }] },
            "response": { "status": 200, "headers": [{ "key": "Set-Cookie", "value": "sid=1" }],
                "cookies": [], "body_base64": body, "body_truncated": false },
            "tests": [], "error": null
        });
        let out = readable_send(&report, 4);
        assert_eq!(out["request"]["headers"][0]["value"], "***");
        assert_eq!(out["request"]["headers"][1]["value"], "*/*");
        assert_eq!(out["response"]["headers"][0]["value"], "***");
        assert!(out["response"].get("body_base64").is_none());
        let text = out["response"]["body"].as_str().unwrap();
        assert!(
            text.starts_with("0123\n[truncated: 4 of 10 bytes shown]"),
            "{text}"
        );
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        assert_eq!(truncate("abc", 10), "abc");
        assert!(truncate("ééé", 3).starts_with("é\n[truncated"));
    }

    #[test]
    fn unknown_tool_and_missing_arguments_are_tool_errors() {
        let s = server(false);
        assert!(s.call("nope", &json!({})).is_error);
        let out = s.call("send_request", &json!({ "collection": "x" }));
        assert!(out.is_error);
        assert!(out.text.contains("required"));
    }
}
