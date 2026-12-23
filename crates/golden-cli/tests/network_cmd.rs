use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use assert_cmd::Command;
use predicates::prelude::*;
use tempfile::tempdir;

/// Drops the first `drops` connections without an answer, then answers 200.
fn flaky_server(drops: usize) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/ok",
        listener.local_addr().unwrap().port()
    );
    let seen = Arc::new(AtomicUsize::new(0));
    let counter = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let attempt = counter.fetch_add(1, Ordering::SeqCst);
            let mut stream = stream;
            let mut buffer = [0u8; 2048];
            let _ = stream.read(&mut buffer);
            if attempt >= drops {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        }
    });
    (url, seen)
}

fn workspace(url: &str) -> tempfile::TempDir {
    let ws = tempdir().unwrap();
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    fs::write(
        ws.path().join("collections/shop.json"),
        format!(r#"{{"info":{{"name":"Shop"}},"item":[{{"name":"ok","request":{{"method":"GET","url":"{url}"}}}}]}}"#),
    )
    .unwrap();
    ws
}

fn golden_in(ws: &tempfile::TempDir) -> Command {
    let mut command = Command::cargo_bin("golden").unwrap();
    command
        .current_dir(ws.path())
        .env("GOLDEN_STATE_DIR", ws.path().join(".state"));
    command
}

#[test]
fn a_dropped_connection_fails_the_run_without_retry() {
    let (url, seen) = flaky_server(1);
    let ws = workspace(&url);

    golden_in(&ws).args(["run"]).assert().code(2);

    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn retry_sends_a_dropped_request_again_and_says_so() {
    let (url, seen) = flaky_server(2);
    let ws = workspace(&url);

    golden_in(&ws)
        .args(["run", "--retry", "2"])
        .assert()
        .success()
        .stdout(predicate::str::contains("1 requests, 0 failed"))
        .stderr(predicate::str::contains("2 retries"));

    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[test]
fn retry_gives_up_after_the_given_number_of_tries() {
    let (url, seen) = flaky_server(9);
    let ws = workspace(&url);

    golden_in(&ws)
        .args(["run", "--retry", "1"])
        .assert()
        .code(2);

    assert_eq!(seen.load(Ordering::SeqCst), 2);
}

#[test]
fn retry_does_not_repeat_a_request_the_server_answered() {
    let (url, seen) = flaky_server(0);
    let ws = workspace(&url.replace("/ok", "/missing"));

    golden_in(&ws)
        .args(["run", "--retry", "3"])
        .assert()
        .success();

    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[test]
fn a_host_that_never_answers_fails_within_the_connect_timeout() {
    let ws = workspace("http://192.0.2.1:9/ok");
    let started = Instant::now();

    golden_in(&ws)
        .args(["run", "--connect-timeout", "400"])
        .assert()
        .code(2)
        .stdout(predicate::str::contains("1 requests, 1 failed"));

    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn send_takes_retry_too() {
    let (url, seen) = flaky_server(1);
    let ws = workspace(&url);

    golden_in(&ws)
        .args(["send", "Shop", "ok", "--retry", "1"])
        .assert()
        .success();

    assert_eq!(seen.load(Ordering::SeqCst), 2);
}
