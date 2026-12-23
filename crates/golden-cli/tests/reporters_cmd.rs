use std::fs;

use assert_cmd::Command;
use httpmock::prelude::*;
use tempfile::tempdir;

fn shop() -> (MockServer, tempfile::TempDir) {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/items");
        then.status(200).body(r#"{"items":[1,2,3]}"#);
    });
    server.mock(|when, then| {
        when.method(GET).path("/broken");
        then.status(503)
            .body("the stock | service is down\n```\nsecond line");
    });
    let base = server.base_url();
    let test = |name: &str| {
        format!(
            r#""event":[{{"listen":"test","script":{{"exec":["pm.test('{name}', function () {{ pm.response.to.have.status(200); }});"]}}}}]"#
        )
    };
    let collection = format!(
        r#"{{"info":{{"name":"Shop"}},"item":[
  {{"name":"Items","item":[
    {{"name":"list","request":{{"method":"GET","url":"{base}/items"}},{}}},
    {{"name":"broken","request":{{"method":"GET","url":"{base}/broken"}},{}}}
  ]}}
]}}"#,
        test("lists"),
        test("stock, is: up"),
    );
    let ws = tempdir().unwrap();
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    fs::write(ws.path().join("collections/shop.json"), collection).unwrap();
    (server, ws)
}

fn golden(ws: &tempfile::TempDir, args: &[&str]) -> (i32, String) {
    let output = Command::cargo_bin("golden")
        .unwrap()
        .current_dir(ws.path())
        .env("GOLDEN_STATE_DIR", ws.path().join(".state"))
        .env("NO_COLOR", "1")
        .args(args)
        .output()
        .unwrap();
    (
        output.status.code().unwrap(),
        String::from_utf8_lossy(&output.stdout).to_string(),
    )
}

#[test]
fn pretty_stays_on_the_screen_when_a_file_takes_another_format() {
    let (_server, ws) = shop();

    let (code, stdout) = golden(
        &ws,
        &[
            "run",
            "--reporter",
            "pretty",
            "--reporter",
            "junit",
            "--output",
            "results.xml",
        ],
    );

    assert_eq!(code, 1);
    assert!(stdout.contains("2 assertions, 1 failed"), "{stdout}");
    let file = fs::read_to_string(ws.path().join("results.xml")).unwrap();
    assert!(file.starts_with("<?xml"), "{file}");
    assert!(!file.contains("2 assertions, 1 failed"), "{file}");
}

#[test]
fn one_reporter_with_an_output_file_still_writes_to_the_file() {
    let (_server, ws) = shop();

    let (_, stdout) = golden(
        &ws,
        &["run", "--reporter", "pretty", "--output", "report.txt"],
    );

    assert_eq!(stdout, "");
    let file = fs::read_to_string(ws.path().join("report.txt")).unwrap();
    assert!(file.contains("2 assertions, 1 failed"), "{file}");
}

#[test]
fn markdown_gives_totals_and_explains_each_failure() {
    let (server, ws) = shop();

    let (code, report) = golden(&ws, &["run", "--reporter", "markdown"]);

    assert_eq!(code, 1);
    assert!(
        report.starts_with("### 1 of 2 requests failed\n"),
        "{report}"
    );
    assert!(
        report.contains("| Collection | Requests | Failed | Tests | Failed tests |"),
        "{report}"
    );
    assert!(report.contains("| Shop | 2 | 1 | 2 | 1 |"), "{report}");
    assert!(
        report.contains(&format!(
            "#### `Items/broken` GET {}/broken → 503",
            server.base_url()
        )),
        "{report}"
    );
    assert!(report.contains("`collections/shop.json:4`"), "{report}");
    assert!(report.contains("- **stock, is: up**: "), "{report}");
    assert!(
        report.contains("<details><summary>Response 503</summary>"),
        "{report}"
    );
    assert!(report.contains("the stock | service is down"), "{report}");
    assert!(
        !report.contains("\n```\nsecond line"),
        "a fence in the body must not end the block:\n{report}"
    );
    assert!(
        !report.contains("Items/list"),
        "a passed request needs no section:\n{report}"
    );
}

#[test]
fn markdown_of_a_green_run_is_short() {
    let (_server, ws) = shop();

    let (code, report) = golden(&ws, &["run", "--filter", "list", "--reporter", "markdown"]);

    assert_eq!(code, 0);
    assert!(report.starts_with("### 1 request passed\n"), "{report}");
    assert!(!report.contains("####"), "{report}");
}

#[test]
fn annotations_point_at_the_file_and_line_of_each_failed_test() {
    let (_server, ws) = shop();

    let (code, stdout) = golden(
        &ws,
        &[
            "run",
            "--reporter",
            "annotations",
            "--reporter",
            "junit",
            "--output",
            "results.xml",
        ],
    );

    assert_eq!(code, 1);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 1, "{stdout}");
    assert!(
        lines[0].starts_with(
            "::error file=collections/shop.json,line=4,title=Items/broken%3A stock%2C is%3A up::"
        ),
        "{stdout}"
    );
    assert!(lines[0].contains("503"), "{stdout}");
    assert!(fs::read_to_string(ws.path().join("results.xml"))
        .unwrap()
        .starts_with("<?xml"));
}

#[test]
fn html_is_one_file_with_totals_rows_and_escaped_failure_detail() {
    let server = MockServer::start();
    server.mock(|when, then| {
        when.method(GET).path("/items");
        then.status(200).body("[]");
    });
    server.mock(|when, then| {
        when.method(GET).path("/broken");
        then.status(500).body("<script>alert('x')</script> & more");
    });
    let base = server.base_url();
    let ws = tempdir().unwrap();
    fs::create_dir_all(ws.path().join("collections")).unwrap();
    fs::write(
        ws.path().join("collections/shop.json"),
        format!(
            r#"{{"info":{{"name":"Shop <b>"}},"item":[
  {{"name":"list","request":{{"method":"GET","url":"{base}/items"}}}},
  {{"name":"broken","request":{{"method":"GET","url":"{base}/broken"}},
    "event":[{{"listen":"test","script":{{"exec":["pm.test('is <ok>', function () {{ pm.response.to.have.status(200); }});"]}}}}]}}
]}}"#
        ),
    )
    .unwrap();

    let (code, _) = golden(
        &ws,
        &["run", "--reporter", "html", "--output", "report.html"],
    );

    assert_eq!(code, 1);
    let html = fs::read_to_string(ws.path().join("report.html")).unwrap();
    assert!(html.starts_with("<!doctype html>"), "{html}");
    assert!(
        html.contains("<title>golden: 1 of 2 requests failed</title>"),
        "{html}"
    );
    assert!(html.contains("Shop &lt;b&gt;"), "{html}");
    assert!(html.contains("is &lt;ok&gt;"), "{html}");
    assert!(
        html.contains("&lt;script&gt;alert(&#39;x&#39;)&lt;/script&gt; &amp; more"),
        "{html}"
    );
    assert!(
        !html.contains("<script"),
        "the report runs no script and must not carry one from a response"
    );
    assert!(html.contains("collections/shop.json:3"), "{html}");
    assert!(!html.contains("http://") || html.contains(&base), "{html}");
    assert!(
        html.contains("class=\"pass\"") && html.contains("class=\"fail\""),
        "{html}"
    );
    assert!(
        !html.contains("src=") && !html.contains("href="),
        "one file, nothing to load"
    );
}
