use std::fs;

use assert_cmd::Command;
use httpmock::prelude::*;
use tempfile::tempdir;

const SNAPSHOT_FILE: &str = "collections/__snapshots__/shop.snap.json";

fn workspace(server: &MockServer) -> tempfile::TempDir {
    let ws = tempdir().unwrap();
    let dir = ws.path().join("collections");
    fs::create_dir_all(&dir).unwrap();
    let collection = format!(
        r#"{{"info":{{"name":"Shop"}},"item":[
            {{"name":"Users","item":[
                {{"name":"profile","request":{{"method":"GET","url":"{}/profile"}}}}
            ]}}
        ]}}"#,
        server.base_url()
    );
    fs::write(dir.join("shop.json"), collection).unwrap();
    ws
}

fn golden_in(ws: &tempfile::TempDir) -> Command {
    let mut command = Command::cargo_bin("golden").unwrap();
    command
        .current_dir(ws.path())
        .env("GOLDEN_STATE_DIR", ws.path().join("state"))
        .env_remove("CI");
    command
}

struct Run {
    code: i32,
    stderr: String,
    report: serde_json::Value,
}

impl Run {
    fn request(&self) -> &serde_json::Value {
        &self.report["collections"][0]["iterations"][0]["requests"][0]
    }

    fn snapshot_error(&self) -> String {
        self.request()["assertions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["name"].as_str().unwrap().starts_with("snapshot"))
            .and_then(|a| a["error"].as_str())
            .unwrap_or_default()
            .to_string()
    }
}

fn run(ws: &tempfile::TempDir, extra: &[&str]) -> Run {
    run_with(golden_in(ws), extra)
}

fn run_with(mut command: Command, extra: &[&str]) -> Run {
    let output = command
        .args(["run", "--reporter", "json"])
        .args(extra)
        .output()
        .unwrap();
    Run {
        code: output.status.code().unwrap(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
        report: serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&output.stdout))),
    }
}

fn respond<'a>(server: &'a MockServer, status: u16, body: &str) -> httpmock::Mock<'a> {
    let body = body.to_string();
    server.mock(move |when, then| {
        when.path("/profile");
        then.status(status)
            .header("content-type", "application/json; charset=utf-8")
            .body(body.clone());
    })
}

#[test]
fn the_first_run_writes_a_snapshot_and_the_next_run_matches_it() {
    let server = MockServer::start();
    respond(&server, 200, r#"{"name":"Ann","roles":["admin"]}"#);
    let ws = workspace(&server);

    let first = run(&ws, &["--snapshot"]);
    assert_eq!(first.code, 0, "{}", first.stderr);
    assert_eq!(first.request()["snapshot"], "written");
    let saved: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(ws.path().join(SNAPSHOT_FILE)).unwrap()).unwrap();
    let entry = &saved["requests"]["Users/profile"];
    assert_eq!(entry["status"], 200);
    assert_eq!(entry["content_type"], "application/json");
    assert_eq!(entry["json"]["roles"][0], "admin");

    let second = run(&ws, &["--snapshot"]);
    assert_eq!(second.code, 0, "{}", second.stderr);
    assert_eq!(second.request()["snapshot"], "matched");
    assert_eq!(second.report["totals"]["assertions"], 1);
    assert_eq!(second.report["totals"]["failed_assertions"], 0);
}

#[test]
fn a_changed_response_fails_and_names_each_changed_field() {
    let server = MockServer::start();
    let mut original = respond(
        &server,
        200,
        r#"{"name":"Ann","role":"admin","tags":["a","b"]}"#,
    );
    let ws = workspace(&server);
    run(&ws, &["--snapshot"]);

    original.delete();
    respond(&server, 200, r#"{"name":"Bob","tags":["a"],"plan":"free"}"#);
    let changed = run(&ws, &["--snapshot"]);

    assert_eq!(changed.code, 1);
    assert_eq!(changed.request()["snapshot"], "mismatch");
    assert_eq!(changed.request()["passed"], false);
    let error = changed.snapshot_error();
    assert!(
        error.contains(r#"body.name: expected "Ann", got "Bob""#),
        "{error}"
    );
    assert!(error.contains("body.role: missing"), "{error}");
    assert!(error.contains("body.plan: not in the snapshot"), "{error}");
    assert!(
        error.contains("body.tags: expected 2 items, got 1"),
        "{error}"
    );
    assert!(
        changed.stderr.contains("--update-snapshots"),
        "{}",
        changed.stderr
    );
}

#[test]
fn a_changed_status_is_reported() {
    let server = MockServer::start();
    let mut original = respond(&server, 200, r#"{"ok":true}"#);
    let ws = workspace(&server);
    run(&ws, &["--snapshot"]);

    original.delete();
    respond(&server, 500, r#"{"ok":true}"#);
    let changed = run(&ws, &["--snapshot"]);

    assert_eq!(changed.code, 1);
    assert!(
        changed
            .snapshot_error()
            .contains("status: expected 200, got 500"),
        "{}",
        changed.snapshot_error()
    );
}

#[test]
fn update_snapshots_accepts_the_new_response() {
    let server = MockServer::start();
    let mut original = respond(&server, 200, r#"{"name":"Ann"}"#);
    let ws = workspace(&server);
    run(&ws, &["--snapshot"]);
    original.delete();
    respond(&server, 200, r#"{"name":"Bob"}"#);

    let updated = run(&ws, &["--update-snapshots"]);
    assert_eq!(updated.code, 0, "{}", updated.stderr);
    assert_eq!(updated.request()["snapshot"], "updated");

    let after = run(&ws, &["--snapshot"]);
    assert_eq!(after.code, 0);
    assert_eq!(after.request()["snapshot"], "matched");
}

#[test]
fn values_that_change_on_every_call_are_matched_by_kind() {
    let server = MockServer::start();
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let mut original = respond(
        &server,
        200,
        &format!(
            r#"{{"id":"3f2b8c1e-9a4d-4e21-b6f0-1c2d3e4f5a6b","createdAt":"2026-12-23T10:15:30.123Z","issued":{now},"name":"Ann"}}"#
        ),
    );
    let ws = workspace(&server);
    run(&ws, &["--snapshot"]);
    let saved = fs::read_to_string(ws.path().join(SNAPSHOT_FILE)).unwrap();
    assert!(
        saved.contains("<uuid>") && saved.contains("<date-time>") && saved.contains("<timestamp>"),
        "{saved}"
    );

    original.delete();
    let mut second = respond(
        &server,
        200,
        &format!(
            r#"{{"id":"0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d","createdAt":"2027-01-02T03:04:05Z","issued":{},"name":"Ann"}}"#,
            now + 77
        ),
    );
    let next = run(&ws, &["--snapshot"]);
    assert_eq!(next.code, 0, "{}", next.snapshot_error());

    second.delete();
    respond(
        &server,
        200,
        r#"{"id":"not-an-id","createdAt":"2027-01-02T03:04:05Z","issued":1,"name":"Ann"}"#,
    );
    let broken = run(&ws, &["--snapshot"]);
    assert_eq!(broken.code, 1);
    assert!(
        broken
            .snapshot_error()
            .contains(r#"body.id: expected a UUID, got "not-an-id""#),
        "{}",
        broken.snapshot_error()
    );
}

#[test]
fn an_ignored_field_is_matched_by_type_and_stays_ignored_after_an_update() {
    let server = MockServer::start();
    let mut original = respond(
        &server,
        200,
        r#"{"visits":3,"items":[{"stock":5,"sku":"a"}]}"#,
    );
    let ws = workspace(&server);
    run(
        &ws,
        &["--snapshot", "--snapshot-ignore", "visits,items.*.stock"],
    );

    original.delete();
    let mut second = respond(
        &server,
        200,
        r#"{"visits":9,"items":[{"stock":0,"sku":"a"}]}"#,
    );
    assert_eq!(run(&ws, &["--snapshot"]).code, 0);

    assert_eq!(run(&ws, &["--update-snapshots"]).code, 0);
    second.delete();
    let mut third = respond(
        &server,
        200,
        r#"{"visits":12,"items":[{"stock":2,"sku":"a"}]}"#,
    );
    assert_eq!(run(&ws, &["--snapshot"]).code, 0);

    third.delete();
    respond(
        &server,
        200,
        r#"{"visits":"many","items":[{"stock":2,"sku":"a"}]}"#,
    );
    let wrong_type = run(&ws, &["--snapshot"]);
    assert_eq!(wrong_type.code, 1);
    assert!(
        wrong_type
            .snapshot_error()
            .contains(r#"body.visits: expected a number, got "many""#),
        "{}",
        wrong_type.snapshot_error()
    );
}

#[test]
fn ci_never_writes_a_missing_snapshot() {
    let server = MockServer::start();
    respond(&server, 200, r#"{"name":"Ann"}"#);
    let ws = workspace(&server);

    let mut command = golden_in(&ws);
    command.env("CI", "true");
    let in_ci = run_with(command, &["--snapshot"]);

    assert_eq!(in_ci.code, 1);
    assert_eq!(in_ci.request()["snapshot"], "missing");
    assert!(
        in_ci.snapshot_error().contains("golden run --snapshot"),
        "{}",
        in_ci.snapshot_error()
    );
    assert!(!ws.path().join(SNAPSHOT_FILE).exists());
}

#[test]
fn a_plain_run_neither_reads_nor_writes_snapshots() {
    let server = MockServer::start();
    let mut original = respond(&server, 200, r#"{"name":"Ann"}"#);
    let ws = workspace(&server);

    let plain = run(&ws, &[]);
    assert_eq!(plain.code, 0);
    assert!(plain.request().get("snapshot").is_none());
    assert!(!ws.path().join("collections/__snapshots__").exists());

    run(&ws, &["--snapshot"]);
    original.delete();
    respond(&server, 200, r#"{"name":"Bob"}"#);
    let still_plain = run(&ws, &[]);
    assert_eq!(still_plain.code, 0);
    assert_eq!(still_plain.report["totals"]["assertions"], 0);
    assert_eq!(
        still_plain.report["collections"].as_array().unwrap().len(),
        1
    );
}

#[test]
fn a_text_body_is_compared_line_by_line() {
    let server = MockServer::start();
    let mut original = server.mock(|when, then| {
        when.path("/profile");
        then.status(200)
            .header("content-type", "text/plain")
            .body("alpha\nbeta\n");
    });
    let ws = workspace(&server);
    run(&ws, &["--snapshot"]);

    original.delete();
    server.mock(|when, then| {
        when.path("/profile");
        then.status(200)
            .header("content-type", "text/plain")
            .body("alpha\ngamma\n");
    });
    let changed = run(&ws, &["--snapshot"]);
    assert_eq!(changed.code, 1);
    assert!(
        changed
            .snapshot_error()
            .contains(r#"body line 2: expected "beta", got "gamma""#),
        "{}",
        changed.snapshot_error()
    );
}

#[test]
fn pretty_output_shows_the_difference_under_the_request() {
    let server = MockServer::start();
    let mut original = respond(&server, 200, r#"{"name":"Ann"}"#);
    let ws = workspace(&server);
    run(&ws, &["--snapshot"]);
    original.delete();
    respond(&server, 200, r#"{"name":"Bob"}"#);

    let output = golden_in(&ws).args(["run", "--snapshot"]).output().unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(text.contains("✗ snapshot"), "{text}");
    assert!(
        text.contains(r#"body.name: expected "Ann", got "Bob""#),
        "{text}"
    );
}
