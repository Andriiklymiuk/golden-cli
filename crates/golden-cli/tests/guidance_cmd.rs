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

fn golden_in(ws: &tempfile::TempDir) -> Command {
    let mut command = Command::cargo_bin("golden").unwrap();
    command
        .current_dir(ws.path())
        .env("GOLDEN_STATE_DIR", ws.path().join("state"));
    command
}

fn shop_workspace(base: &str) -> tempfile::TempDir {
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
        {{ "name": "orders", "request": {{ "method": "POST", "url": "{{{{apiHost}}}}/orders" }} }}
      ]
    }}
  ]
}}"#
    );
    write(ws.path(), "collections/shop.json", &coll);
    write(
        ws.path(),
        ".env.staging",
        "apiHost=https://staging.example.test\n",
    );
    ws
}

fn ok_server() -> MockServer {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.path("/ok");
        then.status(200);
    });
    server
}

fn stdout_json(command: &mut Command) -> serde_json::Value {
    let output = command.output().unwrap();
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "not json ({e}): {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

#[test]
fn help_states_the_exit_codes_and_shows_examples() {
    for args in [vec!["--help"], vec!["run", "--help"]] {
        Command::cargo_bin("golden")
            .unwrap()
            .args(&args)
            .assert()
            .success()
            .stdout(predicate::str::contains("Exit codes:"))
            .stdout(predicate::str::contains(
                "0  every request was sent and every test passed",
            ))
            .stdout(predicate::str::contains("1  at least one test failed"))
            .stdout(predicate::str::contains("2  "))
            .stdout(predicate::str::contains("Examples:"))
            .stdout(predicate::str::contains("golden run --reporter json"));
    }
}

#[test]
fn list_json_gives_every_request_with_its_address_and_line() {
    let ws = shop_workspace("http://127.0.0.1:1");
    let listed = stdout_json(golden_in(&ws).args(["list", "--json"]));
    let collection = &listed["collections"][0];
    assert_eq!(collection["name"], "Shop");
    assert_eq!(collection["file"], "collections/shop.json");
    let requests = collection["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1]["id"], "Admin/get");
    assert_eq!(requests[1]["name"], "get");
    assert_eq!(requests[1]["method"], "GET");
    assert_eq!(requests[1]["path"], serde_json::json!(["Admin"]));
    assert_eq!(requests[1]["line"], 8);
    assert_eq!(requests[2]["url"], "{{apiHost}}/orders");
}

#[test]
fn doctor_json_reports_each_file_and_what_is_missing() {
    let ws = shop_workspace("http://127.0.0.1:1");
    let report = stdout_json(golden_in(&ws).args(["doctor", "--json"]));
    assert_eq!(report["ok"], true);
    assert_eq!(report["problems"], 0);
    assert_eq!(report["warnings"], 1);
    let file = &report["collections"][0];
    assert_eq!(file["file"], "collections/shop.json");
    assert_eq!(file["valid"], true);
    assert_eq!(file["unresolved"], serde_json::json!(["apiHost"]));

    write(ws.path(), "collections/broken.json", "{ not json");
    let broken = golden_in(&ws).args(["doctor", "--json"]).output().unwrap();
    assert_eq!(broken.status.code(), Some(1));
    let report: serde_json::Value = serde_json::from_slice(&broken.stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["problems"], 1);
}

#[test]
fn filter_with_a_slash_matches_the_folder_path() {
    let server = ok_server();
    let ws = shop_workspace(&server.base_url());
    let in_folder =
        stdout_json(golden_in(&ws).args(["run", "--filter", "Admin/get", "--reporter", "json"]));
    assert_eq!(in_folder["totals"]["requests"], 1);
    assert_eq!(
        in_folder["collections"][0]["iterations"][0]["requests"][0]["id"],
        "Admin/get"
    );

    let listed = stdout_json(golden_in(&ws).args(["list", "--json", "--filter", "Admin/*"]));
    assert_eq!(
        listed["collections"][0]["requests"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    let by_name =
        stdout_json(golden_in(&ws).args(["run", "--filter", "get", "--reporter", "json"]));
    assert_eq!(by_name["totals"]["requests"], 2);
}

#[test]
fn a_filter_that_matches_nothing_warns_and_keeps_its_exit_code() {
    let ws = shop_workspace("http://127.0.0.1:1");
    golden_in(&ws)
        .args(["run", "--filter", "nothing-like-this"])
        .assert()
        .success()
        .stderr(predicate::str::contains(
            "--filter 'nothing-like-this' matched no request",
        ))
        .stderr(predicate::str::contains("golden list"));
}

#[test]
fn an_unknown_env_name_warns_and_names_the_ones_that_exist() {
    let server = ok_server();
    let ws = shop_workspace(&server.base_url());
    golden_in(&ws)
        .args(["run", "--filter", "get", "--env", "stagin"])
        .assert()
        .success()
        .stderr(predicate::str::contains("--env 'stagin' was not found"))
        .stderr(predicate::str::contains("staging"));

    golden_in(&ws)
        .args(["run", "--filter", "get", "--env", "staging"])
        .assert()
        .success()
        .stderr(predicate::str::contains("was not found").not());
}

#[test]
fn a_path_that_does_not_exist_is_named() {
    let ws = shop_workspace("http://127.0.0.1:1");
    golden_in(&ws)
        .args(["run", "nope/"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("'nope/' does not exist"))
        .stderr(predicate::str::contains("no collections found"));
}

#[test]
fn no_collections_says_how_to_start() {
    let ws = tempdir().unwrap();
    golden_in(&ws)
        .args(["run"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("no collections found"))
        .stderr(predicate::str::contains("golden init"));
}

#[test]
fn a_url_with_an_unset_variable_names_the_variable() {
    let ws = shop_workspace("http://127.0.0.1:1");
    let report =
        stdout_json(golden_in(&ws).args(["run", "--filter", "orders", "--reporter", "json"]));
    let error = report["collections"][0]["iterations"][0]["requests"][0]["error"]
        .as_str()
        .unwrap();
    assert!(error.contains("`apiHost` has no value"), "{error}");
    assert!(!error.contains("builder error"), "{error}");
}
