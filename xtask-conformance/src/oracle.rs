//! Run a collection through newman (Node oracle) and extract the normalized run.
//! Requires `newman` available on PATH or via `npx newman` (the extension depends
//! on newman ^6.2.1).

use std::path::Path;
use std::process::Command;

use crate::normalize::{NormRequest, NormRun};

/// Invoke newman with the JSON reporter, parse its report, return the normalized run.
/// `base_url`, when set, becomes the `baseUrl` variable of an offline fixture.
pub fn run_newman(collection_path: &Path, base_url: Option<&str>) -> Result<NormRun, String> {
    let out_path = std::env::temp_dir().join(format!(
        "newman-{}.json",
        collection_path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("run")
    ));
    let _ = std::fs::remove_file(&out_path);
    let mut command = Command::new("npx");
    command.args([
        "--yes",
        "newman",
        "run",
        collection_path.to_str().ok_or("bad path")?,
        "--reporters",
        "json",
        "--reporter-json-export",
        out_path.to_str().ok_or("bad out path")?,
    ]);
    if let Some(base_url) = base_url {
        command.args(["--env-var", &format!("baseUrl={base_url}")]);
    }
    // newman exits non-zero when assertions fail; the report is read regardless.
    command
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map_err(|e| format!("failed to spawn newman: {e}"))?;

    let raw = std::fs::read_to_string(&out_path)
        .map_err(|e| format!("newman report missing ({}): {e}", out_path.display()))?;
    let report: serde_json::Value =
        serde_json::from_str(&raw).map_err(|e| format!("bad newman json: {e}"))?;
    parse_report(&report)
}

/// Parse newman's JSON report into NormRun. newman v6 shape:
/// run.executions[] = { item.name, response.code, assertions[]{ assertion, error? } }.
pub fn parse_report(report: &serde_json::Value) -> Result<NormRun, String> {
    let execs = report
        .get("run")
        .and_then(|r| r.get("executions"))
        .and_then(|e| e.as_array())
        .ok_or("no run.executions in newman report")?;
    let mut requests = Vec::new();
    let mut previous_execution: Option<&str> = None;
    for ex in execs {
        // The reference lists an item once more for every pm.sendRequest it makes.
        let execution = ex
            .get("cursor")
            .and_then(|c| c.get("execution"))
            .and_then(|e| e.as_str());
        if execution.is_some() && execution == previous_execution {
            continue;
        }
        previous_execution = execution;
        let name = ex
            .get("item")
            .and_then(|i| i.get("name"))
            .and_then(|n| n.as_str())
            .unwrap_or("")
            .to_string();
        let status = ex
            .get("response")
            .and_then(|r| r.get("code"))
            .and_then(|c| c.as_u64())
            .map(|c| c as u16);
        let mut assertions = Vec::new();
        if let Some(arr) = ex.get("assertions").and_then(|a| a.as_array()) {
            for a in arr {
                let aname = a
                    .get("assertion")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                // newman marks a failure by presence of an `error` object.
                let passed = a.get("error").map(|e| e.is_null()).unwrap_or(true);
                let skipped = a.get("skipped").and_then(|s| s.as_bool()).unwrap_or(false);
                assertions.push((crate::normalize::assertion_label(&aname, skipped), passed));
            }
        }
        let script_failed = script_failed(report, &name);
        requests.push(NormRequest {
            name,
            status,
            assertions,
            script_failed,
        });
    }
    Ok(NormRun { requests })
}

/// A failure newman reports for a request outside any assertion: the script threw.
fn script_failed(report: &serde_json::Value, request_name: &str) -> bool {
    report
        .get("run")
        .and_then(|r| r.get("failures"))
        .and_then(|f| f.as_array())
        .is_some_and(|failures| {
            failures.iter().any(|failure| {
                let from_request = failure
                    .get("source")
                    .and_then(|s| s.get("name"))
                    .and_then(|n| n.as_str())
                    == Some(request_name);
                let at = failure.get("at").and_then(|a| a.as_str()).unwrap_or("");
                from_request && at.ends_with("script") && !at.starts_with("assertion")
            })
        })
}
