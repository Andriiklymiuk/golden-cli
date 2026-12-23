use std::fs;

use assert_cmd::Command;
use httpmock::prelude::*;
use serde_json::{json, Value};
use tempfile::tempdir;

fn serve(dir: &std::path::Path, extra: &[&str], messages: &[Value]) -> Vec<Value> {
    let input: String = messages.iter().map(|m| format!("{m}\n")).collect();
    let out = Command::cargo_bin("golden")
        .unwrap()
        .current_dir(dir)
        .env("GOLDEN_STATE_DIR", dir.join(".state"))
        .env_remove("CI")
        .arg("mcp")
        .args(extra)
        .write_stdin(input)
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call",
        "params": { "name": name, "arguments": arguments } })
}

fn text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"].as_str().unwrap()
}

fn workspace(base: &str) -> tempfile::TempDir {
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"Shop"}},
            "auth":{{"type":"bearer","bearer":[{{"key":"token","value":"s3cret"}}]}},
            "item":[
            {{"name":"list","request":{{"method":"GET","url":"{base}/items"}},
              "event":[{{"listen":"test","script":{{"exec":[
                "pm.test('ok', function () {{ pm.response.to.have.status(200); }});"]}}}}]}},
            {{"name":"create","request":{{"method":"POST","url":"{base}/items"}}}}
        ]}}"#
    );
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    fs::write(ws.path().join("collections/shop.json"), coll).unwrap();
    ws
}

#[test]
fn mcp_lists_runs_and_sends_over_stdio() {
    let server = MockServer::start();
    let listed = server.mock(|when, then| {
        when.method(GET).path("/items");
        then.status(200).body("[1,2,3]");
    });
    let created = server.mock(|when, then| {
        when.method(POST).path("/items");
        then.status(201).body("{}");
    });
    let ws = workspace(&server.base_url());

    let replies = serve(
        ws.path(),
        &[],
        &[
            json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {} }),
            json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            call(2, "list_collections", json!({})),
            call(3, "run_collections", json!({})),
            call(
                4,
                "send_request",
                json!({ "collection": "Shop", "request": "list" }),
            ),
        ],
    );

    assert_eq!(replies.len(), 4, "a notification gets no reply");
    assert_eq!(replies[0]["result"]["serverInfo"]["name"], "golden");
    assert!(text(&replies[1]).contains("list") && text(&replies[1]).contains("create"));

    let run: Value = serde_json::from_str(text(&replies[2])).unwrap();
    assert_eq!(run["totals"]["requests"], 2);
    assert_eq!(run["requests"][0]["assertions"], "1/1 passed");

    let sent: Value = serde_json::from_str(text(&replies[3])).unwrap();
    assert_eq!(sent["response"]["body"], "[1,2,3]");
    assert_eq!(sent["request"]["headers"][0]["value"], "***");
    assert!(!text(&replies[3]).contains("s3cret"));

    listed.assert_hits(2);
    created.assert_hits(1);
}

#[test]
fn mcp_read_only_never_sends_a_write() {
    let server = MockServer::start();
    let listed = server.mock(|when, then| {
        when.method(GET).path("/items");
        then.status(200).body("[]");
    });
    let created = server.mock(|when, then| {
        when.method(POST).path("/items");
        then.status(201).body("{}");
    });
    let ws = workspace(&server.base_url());

    let replies = serve(
        ws.path(),
        &["--read-only"],
        &[
            call(1, "run_collections", json!({})),
            call(
                2,
                "send_request",
                json!({ "collection": "Shop", "request": "create" }),
            ),
            call(3, "run_collections", json!({ "methods": ["DELETE"] })),
        ],
    );

    let run: Value = serde_json::from_str(text(&replies[0])).unwrap();
    assert_eq!(run["totals"]["requests"], 1);
    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(text(&replies[1]).contains("POST requests are not allowed"));
    assert_eq!(replies[2]["result"]["isError"], true);

    listed.assert_hits(1);
    created.assert_hits(0);
}

#[test]
fn mcp_survives_bad_input() {
    let ws = tempdir().unwrap();
    let out = Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .arg("mcp")
        .write_stdin("not json\n\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n")
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let lines: Vec<Value> = String::from_utf8(out)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[0]["error"]["code"], -32700);
    assert_eq!(lines[1]["id"], 9);
}

fn checked_workspace(base: &str) -> tempfile::TempDir {
    let ws = tempdir().unwrap();
    let test = |name: &str, status: u16| {
        format!(
            r#""event":[{{"listen":"test","script":{{"exec":[
                "pm.test('{name}', function () {{ pm.response.to.have.status({status}); }});"]}}}}]"#
        )
    };
    let coll = format!(
        r#"{{"info":{{"name":"Shop"}},"item":[
            {{"name":"Items","item":[
              {{"name":"list","request":{{"method":"GET","url":"{base}/items"}},{}}},
              {{"name":"broken","request":{{"method":"GET","url":"{base}/broken"}},{}}}
            ]}},
            {{"name":"create","request":{{"method":"POST","url":"{base}/items"}}}}
        ]}}"#,
        test("lists", 200),
        test("works", 200),
    );
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    fs::write(ws.path().join("collections/shop.json"), coll).unwrap();
    ws
}

fn shop_server() -> MockServer {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/items");
        then.status(200)
            .header("content-type", "application/json")
            .body(r#"{"items":[1,2,3]}"#);
    });
    server.mock(|when, then| {
        when.method(GET).path("/broken");
        then.status(503).body("the stock service is down");
    });
    server.mock(|when, then| {
        when.method(POST).path("/items");
        then.status(201).body("{}");
    });
    server
}

fn parsed(reply: &Value) -> Value {
    serde_json::from_str(text(reply)).unwrap_or_else(|e| panic!("{e}: {}", text(reply)))
}

#[test]
fn mcp_offers_every_tool() {
    let ws = tempdir().unwrap();
    let replies = serve(
        ws.path(),
        &[],
        &[json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list" })],
    );
    let names: Vec<&str> = replies[0]["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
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
}

#[test]
fn mcp_run_explains_a_failure_and_reruns_only_what_failed() {
    let server = shop_server();
    let ws = checked_workspace(&server.base_url());

    let replies = serve(
        ws.path(),
        &[],
        &[
            call(1, "run_collections", json!({})),
            call(2, "run_collections", json!({ "failed_only": true })),
        ],
    );

    let run = parsed(&replies[0]);
    assert_eq!(run["totals"]["requests"], 3);
    assert_eq!(run["requests"][0]["id"], "Items/list");
    assert!(
        run["requests"][0].get("response").is_none(),
        "no detail for a pass"
    );
    let broken = &run["requests"][1];
    assert_eq!(broken["id"], "Items/broken");
    assert_eq!(broken["failed"][0]["name"], "works");
    assert_eq!(broken["response"]["status"], 503);
    assert_eq!(broken["response"]["body"], "the stock service is down");
    assert_eq!(broken["at"], "collections/shop.json:5");

    let rerun = parsed(&replies[1]);
    assert_eq!(rerun["totals"]["requests"], 1);
    assert_eq!(rerun["requests"][0]["id"], "Items/broken");
}

#[test]
fn mcp_run_checks_snapshots_and_passes_the_notes_on() {
    let server = shop_server();
    let ws = checked_workspace(&server.base_url());

    let replies = serve(
        ws.path(),
        &[],
        &[
            call(
                1,
                "run_collections",
                json!({ "filter": "list", "snapshots": "check" }),
            ),
            call(
                2,
                "run_collections",
                json!({ "filter": "list", "snapshots": "check" }),
            ),
            call(
                3,
                "run_collections",
                json!({ "filter": "nothing-has-this-name" }),
            ),
        ],
    );

    let first = parsed(&replies[0]);
    assert_eq!(first["requests"][0]["snapshot"], "written");
    assert!(first["notes"].to_string().contains("snapshot"), "{first}");
    assert_eq!(parsed(&replies[1])["requests"][0]["snapshot"], "matched");
    assert!(ws
        .path()
        .join("collections/__snapshots__/shop.snap.json")
        .exists());

    let none = parsed(&replies[2]);
    assert_eq!(none["totals"]["requests"], 0);
    assert!(
        none["notes"].to_string().contains("nothing-has-this-name"),
        "{none}"
    );
}

#[test]
fn mcp_run_takes_parallel_and_changed_since() {
    let server = shop_server();
    let ws = checked_workspace(&server.base_url());

    let replies = serve(
        ws.path(),
        &[],
        &[
            call(1, "run_collections", json!({ "parallel": 4 })),
            call(2, "run_collections", json!({ "changed_since": "HEAD" })),
        ],
    );

    assert_eq!(parsed(&replies[0])["totals"]["requests"], 3);
    assert_eq!(replies[1]["result"]["isError"], true);
    assert!(
        text(&replies[1]).contains("git repository"),
        "{}",
        text(&replies[1])
    );
}

#[test]
fn mcp_lists_ids_and_checks_the_setup() {
    let server = shop_server();
    let ws = checked_workspace(&server.base_url());

    let replies = serve(
        ws.path(),
        &[],
        &[
            call(1, "list_collections", json!({ "json": true })),
            call(2, "check_setup", json!({})),
        ],
    );

    let listed = parsed(&replies[0]);
    assert_eq!(
        listed["collections"][0]["requests"][1]["id"],
        "Items/broken"
    );
    assert_eq!(listed["collections"][0]["requests"][1]["line"], 5);
    let setup = parsed(&replies[1]);
    assert_eq!(setup["ok"], true);
    assert_eq!(setup["collections"][0]["valid"], true);
}

#[test]
fn mcp_load_test_reports_latency_and_stays_local_and_read_only() {
    let server = MockServer::start();
    let listed = server.mock(|when, then| {
        when.method(GET).path("/items");
        then.status(200).body("[]");
    });
    let created = server.mock(|when, then| {
        when.method(POST).path("/items");
        then.status(201).body("{}");
    });
    let ws = workspace(&server.base_url());
    let replies = serve(
        ws.path(),
        &["--read-only"],
        &[call(
            1,
            "load_test",
            json!({ "users": 2, "duration": "300ms" }),
        )],
    );

    let report = parsed(&replies[0]);
    assert_eq!(report["users"], 2);
    assert!(report["totals"]["requests"].as_u64().unwrap() >= 2);
    assert!(report["totals"]["latency_ms"]["p95"].is_number());
    assert_eq!(report["requests"].as_array().unwrap().len(), 1);
    assert!(listed.hits() >= 2);
    created.assert_hits(0);

    let remote = workspace("http://192.0.2.1:9");
    let replies = serve(
        remote.path(),
        &[],
        &[call(
            1,
            "load_test",
            json!({ "users": 1, "duration": "200ms" }),
        )],
    );
    assert_eq!(replies[0]["result"]["isError"], true);
    assert!(
        text(&replies[0]).contains("Nothing was sent"),
        "{}",
        text(&replies[0])
    );
    assert!(
        text(&replies[0]).contains("in a terminal"),
        "{}",
        text(&replies[0])
    );
}
