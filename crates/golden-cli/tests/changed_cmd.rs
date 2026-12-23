use std::fs;
use std::path::Path;
use std::process::Command as Process;

use assert_cmd::Command;
use httpmock::prelude::*;
use tempfile::tempdir;

fn git(dir: &Path, args: &[&str]) {
    let output = Process::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "user.name=golden",
            "-c",
            "user.email=golden@example.invalid",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn commit_all(dir: &Path) {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-q", "-m", "save"]);
}

/// `login` stores a token; `profile` sends it; `Shop` is a folder with its own script.
fn shop(base: &str, profile_path: &str, list_path: &str, folder_script: &str) -> String {
    format!(
        r#"{{
  "info": {{ "name": "Shop" }},
  "item": [
    {{ "name": "login", "request": {{ "method": "POST", "url": "{base}/login" }},
      "event": [{{ "listen": "test", "script": {{ "exec": ["pm.collectionVariables.set('token', pm.response.json().token);"] }} }}] }},
    {{ "name": "profile", "request": {{ "method": "GET", "url": "{base}/{profile_path}",
      "header": [{{ "key": "Authorization", "value": "Bearer {{{{token}}}}" }}] }} }},
    {{ "name": "health", "request": {{ "method": "GET", "url": "{base}/ok" }} }},
    {{ "name": "Shop",
      "event": [{{ "listen": "prerequest", "script": {{ "exec": ["{folder_script}"] }} }}],
      "item": [
        {{ "name": "list", "request": {{ "method": "GET", "url": "{base}/{list_path}" }} }},
        {{ "name": "count", "request": {{ "method": "GET", "url": "{base}/ok" }} }}
      ] }}
  ]
}}"#
    )
}

struct Repo {
    dir: tempfile::TempDir,
    base: String,
    _server: MockServer,
}

impl Repo {
    fn new() -> Repo {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/login");
            then.status(200).body(r#"{"token":"abc"}"#);
        });
        server.mock(|when, then| {
            when.path_contains("/ok");
            then.status(200);
        });
        let dir = tempdir().unwrap();
        fs::create_dir_all(dir.path().join("collections")).unwrap();
        let repo = Repo {
            base: server.base_url(),
            dir,
            _server: server,
        };
        git(repo.dir.path(), &["init", "-q"]);
        repo.write("ok", "ok", "");
        fs::write(repo.dir.path().join(".gitignore"), "state/\n").unwrap();
        commit_all(repo.dir.path());
        repo
    }

    fn write(&self, profile_path: &str, list_path: &str, folder_script: &str) {
        fs::write(
            self.dir.path().join("collections/shop.json"),
            shop(&self.base, profile_path, list_path, folder_script),
        )
        .unwrap();
    }

    fn run(&self, extra: &[&str]) -> Outcome {
        let output = Command::cargo_bin("golden")
            .unwrap()
            .current_dir(self.dir.path())
            .env("GOLDEN_STATE_DIR", self.dir.path().join("state"))
            .args(["run", "--reporter", "json"])
            .args(extra)
            .output()
            .unwrap();
        let report: serde_json::Value =
            serde_json::from_slice(&output.stdout).unwrap_or(serde_json::Value::Null);
        let ids = report["collections"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| {
                c["iterations"][0]["requests"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();
        Outcome {
            code: output.status.code().unwrap(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            ids,
        }
    }
}

struct Outcome {
    code: i32,
    stderr: String,
    ids: Vec<String>,
}

#[test]
fn changed_runs_only_the_edited_request_and_says_what_it_skipped() {
    let repo = Repo::new();
    repo.write("ok", "ok?page=2", "");

    let outcome = repo.run(&["--changed"]);

    assert_eq!(outcome.code, 0, "{}", outcome.stderr);
    assert_eq!(outcome.ids, ["Shop/list"]);
    assert!(
        outcome
            .stderr
            .contains("1 of 5 requests changed since HEAD in collections/shop.json"),
        "{}",
        outcome.stderr
    );
    assert!(outcome.stderr.contains("4 skipped"), "{}", outcome.stderr);
}

#[test]
fn changed_compares_with_the_ref_it_is_given() {
    let repo = Repo::new();
    repo.write("ok", "ok?page=2", "");
    commit_all(repo.dir.path());
    repo.write("ok?v=2", "ok?page=2", "");

    assert_eq!(repo.run(&["--changed"]).ids, ["login", "profile"]);
    assert_eq!(
        repo.run(&["--changed=HEAD~1"]).ids,
        ["login", "profile", "Shop/list"]
    );
}

#[test]
fn changed_also_runs_the_request_that_sets_a_variable_the_changed_one_uses() {
    let repo = Repo::new();
    repo.write("ok?v=2", "ok", "");

    let outcome = repo.run(&["--changed"]);

    assert_eq!(outcome.ids, ["login", "profile"]);
    assert!(
        outcome.stderr.contains("login") && outcome.stderr.contains("`token`"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn a_changed_folder_script_runs_every_request_in_that_folder() {
    let repo = Repo::new();
    repo.write("ok", "ok", "console.log('hi');");

    assert_eq!(repo.run(&["--changed"]).ids, ["Shop/list", "Shop/count"]);
}

#[test]
fn nothing_changed_runs_nothing_and_passes() {
    let repo = Repo::new();

    let outcome = repo.run(&["--changed"]);

    assert_eq!(outcome.code, 0);
    assert!(outcome.ids.is_empty());
    assert!(
        outcome.stderr.contains("no request changed since HEAD"),
        "{}",
        outcome.stderr
    );
}

#[test]
fn a_collection_file_git_has_never_seen_runs_whole() {
    let repo = Repo::new();
    fs::write(
        repo.dir.path().join("collections/new.json"),
        format!(
            r#"{{"info":{{"name":"New"}},"item":[
                {{"name":"a","request":{{"method":"GET","url":"{base}/ok"}}}},
                {{"name":"b","request":{{"method":"GET","url":"{base}/ok"}}}}
            ]}}"#,
            base = repo.base
        ),
    )
    .unwrap();

    assert_eq!(repo.run(&["--changed"]).ids, ["a", "b"]);
}

#[test]
fn changed_outside_a_git_repository_says_so() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("collections")).unwrap();
    fs::write(
        dir.path().join("collections/a.json"),
        r#"{"info":{"name":"A"},"item":[]}"#,
    )
    .unwrap();

    Command::cargo_bin("golden")
        .unwrap()
        .current_dir(dir.path())
        .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
        .args(["run", "--changed"])
        .assert()
        .code(2)
        .stderr(predicates::str::contains(
            "--changed needs a git repository",
        ));
}

#[test]
fn changed_with_a_ref_git_does_not_know_says_so() {
    let repo = Repo::new();

    let outcome = repo.run(&["--changed=no-such-branch"]);

    assert_eq!(outcome.code, 2);
    assert!(
        outcome
            .stderr
            .contains("git does not know 'no-such-branch'"),
        "{}",
        outcome.stderr
    );
}
