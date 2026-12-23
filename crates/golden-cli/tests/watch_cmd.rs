use std::fs;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use httpmock::prelude::*;
use tempfile::tempdir;

/// A running `golden run --watch`, with stdout and stderr merged into one stream of lines.
struct Watching {
    child: Child,
    lines: Receiver<String>,
    seen: Vec<String>,
}

impl Watching {
    fn start(workspace: &Path, extra: &[&str]) -> Watching {
        let mut child = Command::new(assert_cmd::cargo::cargo_bin("golden"))
            .current_dir(workspace)
            .env("GOLDEN_STATE_DIR", workspace.join("state"))
            .env_remove("CI")
            .args(["run", "--watch"])
            .args(extra)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (sender, lines) = channel();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let stderr = BufReader::new(child.stderr.take().unwrap());
        let to_channel = sender.clone();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = to_channel.send(line);
            }
        });
        std::thread::spawn(move || {
            for line in stderr.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        Watching {
            child,
            lines,
            seen: Vec::new(),
        }
    }

    fn wait_for(&mut self, wanted: &str) {
        self.wait_for_all(&[wanted]);
    }

    /// In any order: the two pipes are read by two threads, so their lines can swap places.
    fn wait_for_all(&mut self, wanted: &[&str]) {
        let mut missing: Vec<&str> = wanted.to_vec();
        let deadline = Instant::now() + Duration::from_secs(30);
        while !missing.is_empty() {
            let left = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or_default();
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    missing.retain(|text| !line.contains(text));
                    self.seen.push(line);
                }
                Err(_) => panic!("never saw {missing:?} in:\n{}", self.seen.join("\n")),
            }
        }
    }

    fn arrives(&mut self, wanted: &str, within: Duration) -> bool {
        let deadline = Instant::now() + within;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) => {
                    let found = line.contains(wanted);
                    self.seen.push(line);
                    if found {
                        return true;
                    }
                }
                Err(_) => return false,
            }
        }
        false
    }
}

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn collection(base_url: &str, names: &[&str]) -> String {
    let items: Vec<String> = names
        .iter()
        .map(|name| {
            format!(r#"{{"name":"{name}","request":{{"method":"GET","url":"{base_url}/{{{{route}}}}"}}}}"#)
        })
        .collect();
    format!(
        r#"{{"info":{{"name":"Shop"}},"variable":[{{"key":"route","value":"ok"}}],"item":[{}]}}"#,
        items.join(",")
    )
}

fn workspace(server: &MockServer) -> tempfile::TempDir {
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200).body("fine");
    });
    server.mock(|when, then| {
        when.path("/gone");
        then.status(404);
    });
    let ws = tempdir().unwrap();
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    fs::write(
        ws.path().join("collections/shop.json"),
        collection(&server.base_url(), &["ping"]),
    )
    .unwrap();
    ws
}

const WAITING: &str = "watching";

#[test]
fn watch_runs_again_when_the_collection_changes() {
    let server = MockServer::start();
    let ws = workspace(&server);
    let mut watching = Watching::start(ws.path(), &[]);
    watching.wait_for_all(&["1 requests, 0 failed", WAITING]);

    fs::write(
        ws.path().join("collections/shop.json"),
        collection(&server.base_url(), &["ping", "pong"]),
    )
    .unwrap();

    watching.wait_for_all(&["collections/shop.json", "2 requests, 0 failed", WAITING]);
}

#[test]
fn watch_runs_again_when_an_env_file_changes() {
    let server = MockServer::start();
    let ws = workspace(&server);
    let mut watching = Watching::start(ws.path(), &[]);
    watching.wait_for_all(&["1 requests, 0 failed", WAITING]);

    fs::write(ws.path().join(".env"), "route=gone\n").unwrap();

    watching.wait_for("1 requests, 1 failed");
}

#[test]
fn watch_ignores_files_the_run_does_not_read() {
    let server = MockServer::start();
    let ws = workspace(&server);
    let mut watching = Watching::start(ws.path(), &["--snapshot"]);
    watching.wait_for_all(&["1 requests, 0 failed", WAITING]);

    fs::write(ws.path().join("notes.txt"), "not part of the run").unwrap();
    fs::write(ws.path().join("collections/readme.md"), "docs").unwrap();
    assert!(
        !watching.arrives("requests,", Duration::from_millis(1500)),
        "ran again for a file it does not read:\n{}",
        watching.seen.join("\n")
    );
    assert!(ws
        .path()
        .join("collections/__snapshots__/shop.snap.json")
        .exists());
}

#[test]
fn watch_keeps_going_after_a_broken_collection_and_recovers() {
    let server = MockServer::start();
    let ws = workspace(&server);
    let mut watching = Watching::start(ws.path(), &[]);
    watching.wait_for_all(&["1 requests, 0 failed", WAITING]);

    fs::write(ws.path().join("collections/shop.json"), "{ not json").unwrap();
    watching.wait_for_all(&["shop.json", WAITING]);

    fs::write(
        ws.path().join("collections/shop.json"),
        collection(&server.base_url(), &["ping", "pong", "peng"]),
    )
    .unwrap();
    watching.wait_for("3 requests, 0 failed");
}
