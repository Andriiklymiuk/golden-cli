use std::fs;

use assert_cmd::Command;
use httpmock::prelude::*;
use predicates::prelude::*;
use tempfile::tempdir;

fn write(dir: &std::path::Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, body).unwrap();
}

#[test]
fn run_passes_with_exit_0_and_pretty_output() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"OK"}},"item":[
            {{"name":"ping","request":{{"method":"GET","url":"{}/ok"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/ok.json", &coll);

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("ping"))
        .stdout(predicate::str::contains("1 requests, 0 failed"));
}

#[test]
fn run_with_failed_request_exits_2() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/boom");
        then.status(500);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"Boom"}},"item":[
            {{"name":"boom","request":{{"method":"GET","url":"{}/boom"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/boom.json", &coll);

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run"])
        .assert()
        .code(2);
}

#[test]
fn run_no_collections_exits_2_with_message() {
    let ws = tempdir().unwrap();
    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no collections found"));
}

#[test]
fn run_writes_output_to_file() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"OK"}},"item":[
            {{"name":"ping","request":{{"method":"GET","url":"{}/ok"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/ok.json", &coll);
    let out = ws.path().join("report.txt");

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "--output", out.to_str().unwrap()])
        .assert()
        .success();
    let content = fs::read_to_string(&out).unwrap();
    assert!(
        content.contains("ping"),
        "file report missing request:\n{content}"
    );
}

#[test]
fn run_filter_limits_requests() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/a");
        then.status(200);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"C"}},"item":[
            {{"name":"keep","request":{{"method":"GET","url":"{base}/a"}}}},
            {{"name":"drop","request":{{"method":"GET","url":"{base}/zzz"}}}}
        ]}}"#,
        base = server.base_url()
    );
    write(ws.path(), "collections/c.json", &coll);

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "--filter", "keep"])
        .assert()
        .success()
        .stdout(predicate::str::contains("keep"))
        .stdout(predicate::str::contains("drop").not())
        .stdout(predicate::str::contains("1 requests"));
}

#[test]
fn run_with_junit_reporter_emits_xml() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"OK"}},"item":[
            {{"name":"ping","request":{{"method":"GET","url":"{}/ok"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/ok.json", &coll);

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "--reporter", "junit"])
        .assert()
        .success()
        .stdout(predicate::str::contains("<testsuites"));
}

#[test]
fn run_with_json_reporter_emits_parseable_json() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"OK"}},"item":[
            {{"name":"ping","request":{{"method":"GET","url":"{}/ok"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/ok.json", &coll);

    let assert = Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "--reporter", "json"])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let v: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["totals"]["requests"], 1);
}

#[test]
fn run_json_stream_emits_ordered_ndjson_across_iterations() {
    let server = MockServer::start();
    for p in ["/a", "/b"] {
        server.mock(|when, then| {
            when.path(p);
            then.status(200);
        });
    }
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"Stream"}},"item":[
            {{"name":"first","request":{{"method":"GET","url":"{base}/a"}}}},
            {{"name":"second","request":{{"method":"GET","url":"{base}/b"}}}}
        ]}}"#,
        base = server.base_url()
    );
    write(ws.path(), "collections/stream.json", &coll);

    let assert = Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "-n", "2", "--reporter", "json-stream"])
        .assert()
        .success();
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();

    // (a) every line is a standalone JSON object
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).expect("each line must parse as JSON standalone"))
        .collect();

    // (b) order is collection -> N request lines -> done
    assert_eq!(lines.len(), 6, "collection + 4 requests + done:\n{stdout}");
    assert_eq!(lines[0]["type"], "collection");
    assert_eq!(lines[0]["name"], "Stream");
    assert!(
        lines[0]["file"].as_str().unwrap().ends_with("stream.json"),
        "collection line carries the file path: {}",
        lines[0]
    );
    for line in &lines[1..5] {
        assert_eq!(line["type"], "request");
        assert_eq!(line["collection"], "Stream");
    }
    assert_eq!(lines[5]["type"], "done");

    // (c) request lines cover both iterations with correct 1-based numbers
    let seen: Vec<(i64, &str)> = lines[1..5]
        .iter()
        .map(|l| {
            (
                l["iteration"].as_i64().unwrap(),
                l["request"]["name"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![(1, "first"), (1, "second"), (2, "first"), (2, "second")]
    );
    for line in &lines[1..5] {
        assert_eq!(line["request"]["status"], 200);
        assert_eq!(line["request"]["method"], "GET");
    }

    // (d) done.result.totals matches the request lines seen
    assert_eq!(lines[5]["result"]["totals"]["requests"], 4);
    assert_eq!(lines[5]["result"]["totals"]["failed_requests"], 0);
    assert_eq!(
        lines[5]["result"]["collections"][0]["name"], "Stream",
        "done carries the full RunResult"
    );
}

#[test]
fn run_json_stream_rejects_other_reporters() {
    let ws = tempdir().unwrap();
    write(
        ws.path(),
        "collections/c.json",
        r#"{"info":{"name":"C"},"item":[]}"#,
    );
    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "-r", "json-stream", "-r", "json"])
        .assert()
        .code(2)
        .stdout(predicate::str::is_empty())
        .stderr(predicate::str::contains(
            "json-stream cannot be combined with other reporters",
        ));
}

#[test]
fn run_json_stream_failed_request_exits_2_and_streams() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/boom");
        then.status(500);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"Boom"}},"item":[
            {{"name":"boom","request":{{"method":"GET","url":"{}/boom"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/boom.json", &coll);

    let assert = Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "-r", "json-stream"])
        .assert()
        .code(2);
    let stdout = String::from_utf8(assert.get_output().stdout.clone()).unwrap();
    let lines: Vec<serde_json::Value> = stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines[1]["request"]["status"], 500);
    assert_eq!(lines[2]["result"]["totals"]["failed_requests"], 1);
}

#[test]
fn run_json_stream_writes_stream_to_output_file() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"OK"}},"item":[
            {{"name":"ping","request":{{"method":"GET","url":"{}/ok"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/ok.json", &coll);
    let out = ws.path().join("stream.ndjson");

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "-r", "json-stream", "-o", out.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicate::str::is_empty());
    let content = fs::read_to_string(&out).unwrap();
    let lines: Vec<serde_json::Value> = content
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0]["type"], "collection");
    assert_eq!(lines[1]["type"], "request");
    assert_eq!(lines[2]["type"], "done");
}

fn login_then_profile_workspace(server: &MockServer) -> tempfile::TempDir {
    server.mock(|when, then| {
        when.method(POST).path("/login");
        then.status(200).header("set-cookie", "sid=abc123; Path=/");
    });
    server.mock(|when, then| {
        when.method(GET).path("/me").header("cookie", "sid=abc123");
        then.status(200);
    });
    server.mock(|when, then| {
        when.method(GET).path("/me");
        then.status(401);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{"info":{{"name":"Session"}},"item":[
            {{"name":"login","request":{{"method":"POST","url":"{base}/login"}}}},
            {{"name":"profile","request":{{"method":"GET","url":"{base}/me"}}}}
        ]}}"#,
        base = server.base_url()
    );
    write(ws.path(), "collections/session.json", &coll);
    ws
}

#[test]
fn run_carries_a_login_cookie_to_the_next_request() {
    let server = MockServer::start();
    let ws = login_then_profile_workspace(&server);
    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run"])
        .assert()
        .success()
        .stdout(predicate::str::contains("2 requests, 0 failed"));
}

#[test]
fn run_no_cookies_keeps_the_cookie_out_of_the_next_request() {
    let server = MockServer::start();
    let ws = login_then_profile_workspace(&server);
    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .args(["run", "--no-cookies"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("2 requests, 1 failed"));
}

fn failing_workspace(server: &MockServer) -> tempfile::TempDir {
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200).body(r#"{"ok":true}"#);
    });
    server.mock(|when, then| {
        when.path("/secret");
        then.status(401)
            .header("content-type", "application/json")
            .body(r#"{"error":"token expired","token":"server-side-secret"}"#);
    });
    let ws = tempdir().unwrap();
    let coll = format!(
        r#"{{
  "info": {{ "name": "Shop" }},
  "item": [
    {{ "name": "get", "request": {{ "method": "GET", "url": "{base}/ok" }} }},
    {{
      "name": "Admin",
      "item": [
        {{ "name": "get", "request": {{ "method": "GET", "url": "{base}/ok" }} }},
        {{
          "name": "orders",
          "event": [{{ "listen": "test", "script": {{ "exec": ["pm.test('is 200', function () {{ pm.response.to.have.status(200); }});"] }} }}],
          "request": {{
            "method": "POST",
            "url": "{base}/secret",
            "header": [{{ "key": "Authorization", "value": "Bearer client-side-secret" }}],
            "body": {{ "mode": "raw", "raw": "{{\"password\":\"hunter2\",\"note\":\"hi\"}}" }}
          }}
        }}
      ]
    }}
  ]
}}"#,
        base = server.base_url()
    );
    write(ws.path(), "collections/shop.json", &coll);
    ws
}

fn golden_in(ws: &tempfile::TempDir) -> Command {
    let mut command = Command::cargo_bin("golden").unwrap();
    command
        .current_dir(ws.path())
        .env("GOLDEN_STATE_DIR", ws.path().join("state"));
    command
}

fn json_report(ws: &tempfile::TempDir, args: &[&str]) -> serde_json::Value {
    let output = golden_in(ws).args(args).output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "not json ({e}): {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn json_report_tells_same_named_requests_apart() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    let report = json_report(&ws, &["run", "--reporter", "json"]);
    let collection = &report["collections"][0];
    assert_eq!(collection["file"], "collections/shop.json");
    let requests = collection["iterations"][0]["requests"].as_array().unwrap();
    assert_eq!(requests[0]["id"], "get");
    assert_eq!(requests[1]["id"], "Admin/get");
    assert_eq!(requests[2]["id"], "Admin/orders");
    assert_eq!(requests[1]["path"], serde_json::json!(["Admin"]));
    assert_eq!(requests[0]["line"], 4);
    assert_eq!(requests[2]["line"], 9);
    assert_eq!(requests[0]["passed"], true);
    assert_eq!(requests[2]["passed"], false);
}

#[test]
fn json_report_explains_a_failure_and_hides_secrets() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    let report = json_report(&ws, &["run", "--reporter", "json"]);
    let requests = report["collections"][0]["iterations"][0]["requests"]
        .as_array()
        .unwrap();
    assert!(
        requests[0].get("failure").is_none(),
        "passing request carries detail"
    );

    let failure = &requests[2]["failure"];
    assert_eq!(failure["response"]["status"], 401);
    assert_eq!(failure["response"]["status_text"], "Unauthorized");
    let response_body = failure["response"]["body"].as_str().unwrap();
    assert!(response_body.contains("token expired"), "{response_body}");
    assert!(
        !response_body.contains("server-side-secret"),
        "{response_body}"
    );
    assert_eq!(failure["request"]["method"], "POST");
    let sent = failure["request"].to_string();
    assert!(!sent.contains("client-side-secret"), "{sent}");
    assert!(!sent.contains("hunter2"), "{sent}");
    assert!(sent.contains("hi"), "{sent}");
    let hint = failure["hint"].as_str().unwrap();
    assert!(hint.contains("401"), "{hint}");
}

#[test]
fn pretty_report_points_at_the_failed_request() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    golden_in(&ws)
        .args(["run"])
        .assert()
        .code(1)
        .stdout(predicate::str::contains("collections/shop.json:9"))
        .stdout(predicate::str::contains("token expired"))
        .stdout(predicate::str::contains("hint:"));
}

#[test]
fn failed_flag_reruns_only_what_failed_last_time() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    golden_in(&ws).args(["run"]).assert().code(1);

    let report = json_report(&ws, &["run", "--failed", "--reporter", "json"]);
    assert_eq!(report["totals"]["requests"], 1);
    assert_eq!(
        report["collections"][0]["iterations"][0]["requests"][0]["id"],
        "Admin/orders"
    );
}

#[test]
fn failed_flag_with_nothing_recorded_says_so_and_runs_nothing() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    golden_in(&ws)
        .args(["run", "--failed"])
        .assert()
        .success()
        .stderr(predicate::str::contains("no failed requests recorded"));

    golden_in(&ws)
        .args(["run", "--filter", "get"])
        .assert()
        .success();
    golden_in(&ws)
        .args(["run", "--failed"])
        .assert()
        .success()
        .stderr(predicate::str::contains("last run had no failures"));
}

#[test]
fn failed_flag_with_nothing_to_run_still_writes_a_machine_report() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    let report = json_report(&ws, &["run", "--failed", "--reporter", "json"]);
    assert_eq!(report["totals"]["requests"], 0);
    assert_eq!(report["collections"], serde_json::json!([]));

    let stream = golden_in(&ws)
        .args(["run", "--failed", "--reporter", "json-stream"])
        .output()
        .unwrap();
    let last_line = String::from_utf8_lossy(&stream.stdout)
        .lines()
        .last()
        .unwrap_or("")
        .to_string();
    let done: serde_json::Value = serde_json::from_str(&last_line).unwrap();
    assert_eq!(done["type"], "done");
}

#[test]
fn failed_flag_remembers_each_file_from_its_own_last_run() {
    let server = MockServer::start();
    let ws = failing_workspace(&server);
    let passing = format!(
        r#"{{"info":{{"name":"Fine"}},"item":[
            {{"name":"ping","request":{{"method":"GET","url":"{}/ok"}}}}
        ]}}"#,
        server.base_url()
    );
    write(ws.path(), "collections/fine.json", &passing);

    golden_in(&ws)
        .args(["run", "collections/shop.json"])
        .assert()
        .code(1);
    golden_in(&ws)
        .args(["run", "collections/fine.json"])
        .assert()
        .success();

    let report = json_report(&ws, &["run", "--failed", "--reporter", "json"]);
    assert_eq!(report["totals"]["requests"], 1);
    assert_eq!(report["collections"][0]["file"], "collections/shop.json");

    let only_fine = json_report(
        &ws,
        &[
            "run",
            "collections/fine.json",
            "--failed",
            "--reporter",
            "json",
        ],
    );
    assert_eq!(only_fine["totals"]["requests"], 0);
}
