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
