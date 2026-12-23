use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::tempdir;

/// Answers every request after a pause and remembers the most requests it held at once.
struct SlowServer {
    base_url: String,
    most_at_once: Arc<AtomicUsize>,
}

fn slow_server(pause: Duration) -> SlowServer {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let in_flight = Arc::new(AtomicUsize::new(0));
    let most_at_once = Arc::new(AtomicUsize::new(0));
    let most = most_at_once.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let in_flight = in_flight.clone();
            let most = most.clone();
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
    }
}

fn workspace(base_url: &str, names: &[(&str, &str)]) -> tempfile::TempDir {
    let ws = tempdir().unwrap();
    let dir = ws.path().join("collections");
    fs::create_dir_all(&dir).unwrap();
    for (name, path) in names {
        let collection = format!(
            r#"{{"info":{{"name":"{name}"}},"item":[
                {{"name":"first","request":{{"method":"GET","url":"{base_url}{path}"}}}},
                {{"name":"second","request":{{"method":"GET","url":"{base_url}{path}"}}}}
            ]}}"#
        );
        fs::write(dir.join(format!("{name}.json")), collection).unwrap();
    }
    ws
}

fn golden_in(ws: &tempfile::TempDir) -> Command {
    let mut command = Command::cargo_bin("golden").unwrap();
    command
        .current_dir(ws.path())
        .env("GOLDEN_STATE_DIR", ws.path().join("state"));
    command
}

const FOUR: [(&str, &str); 4] = [("a", "/ok"), ("b", "/ok"), ("c", "/ok"), ("d", "/ok")];

#[test]
fn collections_run_one_at_a_time_by_default() {
    let server = slow_server(Duration::from_millis(60));
    let ws = workspace(&server.base_url, &FOUR);
    golden_in(&ws)
        .args([
            "run",
            "collections/a.json",
            "collections/b.json",
            "collections/c.json",
            "collections/d.json",
        ])
        .assert()
        .success();
    assert_eq!(server.most_at_once.load(Ordering::SeqCst), 1);
}

#[test]
fn parallel_runs_collections_side_by_side_and_reports_them_in_file_order() {
    let server = slow_server(Duration::from_millis(150));
    let ws = workspace(&server.base_url, &FOUR);
    let output = golden_in(&ws)
        .args([
            "run",
            "collections/a.json",
            "collections/b.json",
            "collections/c.json",
            "collections/d.json",
            "--parallel",
            "4",
            "--reporter",
            "json",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        server.most_at_once.load(Ordering::SeqCst) >= 2,
        "requests never overlapped"
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let names: Vec<&str> = report["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["a", "b", "c", "d"]);
    assert_eq!(report["totals"]["requests"], 8);
    assert_eq!(report["totals"]["failed_requests"], 0);
}

#[test]
fn parallel_pretty_output_keeps_each_collection_together_and_in_order() {
    let server = slow_server(Duration::from_millis(40));
    let ws = workspace(&server.base_url, &FOUR);
    let output = golden_in(&ws)
        .args([
            "run",
            "collections/a.json",
            "collections/b.json",
            "collections/c.json",
            "collections/d.json",
            "--parallel",
            "4",
        ])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let shape: Vec<String> = lines
        .iter()
        .take(12)
        .map(|line| {
            line.split_whitespace()
                .take(3)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert_eq!(
        shape,
        [
            "a",
            "✓ GET first",
            "✓ GET second",
            "b",
            "✓ GET first",
            "✓ GET second",
            "c",
            "✓ GET first",
            "✓ GET second",
            "d",
            "✓ GET first",
            "✓ GET second",
        ],
        "{text}"
    );
    assert!(text.contains("8 requests, 0 failed"), "{text}");
}

#[test]
fn parallel_keeps_the_exit_code_of_a_failing_collection() {
    let server = slow_server(Duration::from_millis(20));
    let ws = workspace(
        &server.base_url,
        &[("a", "/ok"), ("b", "/fail"), ("c", "/ok")],
    );
    golden_in(&ws)
        .args(["run", "--parallel", "3"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("6 requests, 2 failed"));
}

#[test]
fn parallel_zero_is_refused() {
    let server = slow_server(Duration::from_millis(1));
    let ws = workspace(&server.base_url, &[("a", "/ok")]);
    golden_in(&ws)
        .args(["run", "--parallel", "0"])
        .assert()
        .failure()
        .stderr(predicate::str::contains("--parallel"));
}
