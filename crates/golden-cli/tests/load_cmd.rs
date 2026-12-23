use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::tempdir;

/// Answers after a pause, remembers the most requests held at once, and fails `/fail`.
struct SlowServer {
    base_url: String,
    most_at_once: Arc<AtomicUsize>,
    connections: Arc<AtomicUsize>,
}

fn slow_server(pause: Duration) -> SlowServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let in_flight = Arc::new(AtomicUsize::new(0));
    let most_at_once = Arc::new(AtomicUsize::new(0));
    let connections = Arc::new(AtomicUsize::new(0));
    let (most, opened) = (most_at_once.clone(), connections.clone());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            opened.fetch_add(1, Ordering::SeqCst);
            let (in_flight, most) = (in_flight.clone(), most.clone());
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut buffer = [0u8; 4096];
                while let Ok(read) = stream.read(&mut buffer) {
                    if read == 0 {
                        break;
                    }
                    let now = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(pause);
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    let failing = buffer[..read].starts_with(b"GET /fail");
                    let status = if failing {
                        "500 Internal Server Error"
                    } else {
                        "200 OK"
                    };
                    let reply = format!("HTTP/1.1 {status}\r\nContent-Length: 2\r\n\r\nok");
                    if stream.write_all(reply.as_bytes()).is_err() {
                        break;
                    }
                }
            });
        }
    });
    SlowServer {
        base_url,
        most_at_once,
        connections,
    }
}

const STATUS_IS_200: &str = r#""event":[{"listen":"test","script":{"exec":["pm.test('is 200', function () { pm.response.to.have.status(200); });"]}}],"#;

fn workspace(first_url: &str, second_url: &str) -> tempfile::TempDir {
    let ws = tempdir().unwrap();
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    let collection = format!(
        r#"{{"info":{{"name":"Shop"}},"item":[
            {{"name":"list",{STATUS_IS_200}"request":{{"method":"GET","url":"{first_url}"}}}},
            {{"name":"detail",{STATUS_IS_200}"request":{{"method":"GET","url":"{second_url}"}}}}
        ]}}"#
    );
    fs::write(ws.path().join("collections/shop.json"), collection).unwrap();
    ws
}

fn golden_in(ws: &tempfile::TempDir) -> Command {
    let mut command = Command::cargo_bin("golden").unwrap();
    command.current_dir(ws.path());
    command
}

fn json_report(ws: &tempfile::TempDir, args: &[&str]) -> (i32, serde_json::Value, String) {
    let output = golden_in(ws)
        .arg("load")
        .args(args)
        .args(["--reporter", "json"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let report = serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|e| panic!("{e}: {}\n{stderr}", String::from_utf8_lossy(&output.stdout)));
    (output.status.code().unwrap(), report, stderr)
}

#[test]
fn load_runs_the_users_side_by_side_for_the_duration_and_reports_latency() {
    let server = slow_server(Duration::from_millis(30));
    let ws = workspace(
        &format!("{}/list", server.base_url),
        &format!("{}/detail", server.base_url),
    );

    let (code, report, stderr) = json_report(&ws, &["--users", "4", "--duration", "1s"]);

    assert_eq!(code, 0, "{stderr}");
    assert_eq!(report["users"], 4);
    let requests = report["totals"]["requests"].as_u64().unwrap();
    assert!((40..=140).contains(&requests), "{requests} requests");
    assert_eq!(report["totals"]["errors"], 0);
    assert_eq!(report["totals"]["failed_checks"], 0);
    assert!(report["totals"]["throughput_rps"].as_f64().unwrap() > 30.0);
    let duration_ms = report["duration_ms"].as_u64().unwrap();
    assert!((900..=1600).contains(&duration_ms), "{duration_ms} ms");

    let rows = report["requests"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["id"], "list");
    assert_eq!(rows[1]["name"], "detail");
    let latency = &rows[0]["latency_ms"];
    for field in ["min", "mean", "p50", "p90", "p95", "p99", "max"] {
        let value = latency[field].as_f64().unwrap();
        assert!((25.0..500.0).contains(&value), "{field} = {value}");
    }
    assert!(rows[0]["statuses"]["200"].as_u64().unwrap() > 10);

    assert!(server.most_at_once.load(Ordering::SeqCst) >= 3);
    assert_eq!(
        server.connections.load(Ordering::SeqCst),
        4,
        "each user keeps one connection for the whole run"
    );
}

#[test]
fn load_prints_the_plan_first_and_a_table_at_the_end() {
    let server = slow_server(Duration::from_millis(10));
    let ws = workspace(
        &format!("{}/list", server.base_url),
        &format!("{}/detail", server.base_url),
    );

    let output = golden_in(&ws)
        .args(["load", "--users", "2", "--duration", "500ms"])
        .output()
        .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stderr.contains("2 users for 500ms"), "{stderr}");
    assert!(stderr.contains("127.0.0.1"), "{stderr}");
    assert!(stderr.contains("2 requests per pass"), "{stderr}");
    for column in [
        "request", "count", "req/s", "p50", "p95", "p99", "max", "errors",
    ] {
        assert!(stdout.contains(column), "no {column} column in:\n{stdout}");
    }
    assert!(
        stdout.contains("list") && stdout.contains("detail") && stdout.contains("all requests"),
        "{stdout}"
    );
    assert!(output.status.success());
}

#[test]
fn load_refuses_a_host_that_is_not_local_until_it_is_named() {
    let ws = workspace("http://192.0.2.1:9/list", "http://192.0.2.1:9/detail");

    golden_in(&ws)
        .args(["load", "--users", "1", "--duration", "200ms"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("192.0.2.1"))
        .stderr(predicate::str::contains("--target 192.0.2.1"));

    let (code, report, stderr) = json_report(
        &ws,
        &[
            "--users",
            "1",
            "--duration",
            "300ms",
            "--timeout",
            "100",
            "--target",
            "192.0.2.1",
        ],
    );
    assert_eq!(code, 1, "{stderr}");
    assert!(report["totals"]["errors"].as_u64().unwrap() >= 1);
}

#[test]
fn load_fails_when_a_check_fails() {
    let server = slow_server(Duration::from_millis(5));
    let ws = workspace(
        &format!("{}/list", server.base_url),
        &format!("{}/fail", server.base_url),
    );

    let (code, report, _) = json_report(&ws, &["--users", "2", "--duration", "300ms"]);

    assert_eq!(code, 1);
    assert!(report["totals"]["failed_checks"].as_u64().unwrap() >= 1);
    assert_eq!(report["requests"][0]["failed_checks"], 0);
    assert!(report["requests"][1]["statuses"]["500"].as_u64().unwrap() >= 1);
}

#[test]
fn load_fails_when_a_limit_is_passed_and_says_which() {
    let server = slow_server(Duration::from_millis(30));
    let ws = workspace(
        &format!("{}/list", server.base_url),
        &format!("{}/detail", server.base_url),
    );

    let (code, report, stderr) = json_report(
        &ws,
        &["--users", "2", "--duration", "400ms", "--max-p95", "5"],
    );

    assert_eq!(code, 1);
    assert!(
        stderr.contains("p95") && stderr.contains("limit of 5 ms"),
        "{stderr}"
    );
    assert_eq!(report["limits"][0]["limit"], "max-p95");
    assert_eq!(report["limits"][0]["passed"], false);

    let (code, report, _) = json_report(
        &ws,
        &[
            "--users",
            "2",
            "--duration",
            "400ms",
            "--max-p95",
            "5000",
            "--max-error-rate",
            "1",
        ],
    );
    assert_eq!(code, 0);
    assert_eq!(report["limits"].as_array().unwrap().len(), 2);
}

#[test]
fn load_explains_a_bad_duration_or_user_count() {
    let server = slow_server(Duration::from_millis(1));
    let ws = workspace(
        &format!("{}/a", server.base_url),
        &format!("{}/b", server.base_url),
    );

    golden_in(&ws)
        .args(["load", "--users", "1", "--duration", "soon"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("'soon'"))
        .stderr(predicate::str::contains("30s"));
    golden_in(&ws)
        .args(["load", "--users", "0", "--duration", "1s"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--users"));
}
