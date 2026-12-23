//! newman-vs-golden conformance diff harness.
//!
//! Usage: cargo run -p xtask-conformance
//! Runs every fixture through newman (oracle) and golden-core, diffs status,
//! script errors and assertion names/pass-fail, prints divergences, exits
//! non-zero if any fixture diverges. `fixtures/*.json` call public hosts;
//! `fixtures/local/*.json` call the loopback server through `{{baseUrl}}`.
//! Set GOLDEN_CONFORMANCE_OFFLINE=1 to run the local fixtures only.

mod diff;
mod local_server;
mod normalize;
mod oracle;

use std::path::{Path, PathBuf};

use golden_core::env::VarScopes;
use golden_core::http::HttpConfig;
use golden_core::model::Collection;
use golden_core::runner;

fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("json") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

struct Fixture {
    path: PathBuf,
    local: bool,
}

fn list_fixtures(include_public: bool) -> Vec<Fixture> {
    let mut out = Vec::new();
    if include_public {
        out.extend(
            json_files(&fixtures_dir())
                .into_iter()
                .map(|path| Fixture { path, local: false }),
        );
    }
    out.extend(
        json_files(&fixtures_dir().join("local"))
            .into_iter()
            .map(|path| Fixture { path, local: true }),
    );
    out
}

fn run_golden(path: &Path, base_url: Option<&str>) -> Result<normalize::NormRun, String> {
    let raw = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let coll: Collection = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let mut scopes = VarScopes::default();
    for v in &coll.variable {
        if !v.key.is_empty() {
            scopes.set(v.key.clone(), v.value.clone());
        }
    }
    if let Some(base_url) = base_url {
        scopes.set("baseUrl".to_string(), base_url.to_string());
    }
    let result = runner::run(&coll, &scopes, 1, &HttpConfig::default());
    Ok(normalize::from_golden(&result))
}

fn main() {
    let offline = std::env::var_os("GOLDEN_CONFORMANCE_OFFLINE").is_some();
    let fixtures = list_fixtures(!offline);
    if fixtures.is_empty() {
        eprintln!("no fixtures found in {}", fixtures_dir().display());
        std::process::exit(2);
    }
    let server = match local_server::start() {
        Ok(server) => server,
        Err(e) => {
            eprintln!("cannot start the local server: {e}");
            std::process::exit(2);
        }
    };

    let mut all_divergences = Vec::new();
    for fixture in &fixtures {
        let path = &fixture.path;
        let base_url = fixture.local.then_some(server.base_url.as_str());
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("?")
            .to_string();
        let golden = match run_golden(path, base_url) {
            Ok(g) => g,
            Err(e) => {
                all_divergences.push(diff::Divergence {
                    fixture: name.clone(),
                    detail: format!("golden error: {e}"),
                });
                continue;
            }
        };
        let oracle = match oracle::run_newman(path, base_url) {
            Ok(o) => o,
            Err(e) => {
                all_divergences.push(diff::Divergence {
                    fixture: name.clone(),
                    detail: format!("oracle error: {e}"),
                });
                continue;
            }
        };
        let mut d = diff::diff(&name, &oracle, &golden);
        if d.is_empty() {
            println!("PASS  {name}  ({} requests)", golden.requests.len());
        } else {
            println!("DIVERGE  {name}");
            all_divergences.append(&mut d);
        }
    }

    println!("\n=== conformance summary ===");
    if all_divergences.is_empty() {
        println!("zero divergences across {} fixtures", fixtures.len());
    } else {
        for div in &all_divergences {
            println!("[{}] {}", div.fixture, div.detail);
        }
        println!("{} divergence(s)", all_divergences.len());
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_fixtures_pass_on_golden_without_the_reference_runner() {
        let server = local_server::start().expect("local server starts");
        let fixtures = list_fixtures(false);
        assert!(!fixtures.is_empty(), "no local fixtures found");
        for fixture in fixtures {
            let run = run_golden(&fixture.path, Some(&server.base_url)).expect("fixture runs");
            assert!(!run.requests.is_empty(), "{:?} ran nothing", fixture.path);
            for request in &run.requests {
                assert!(!request.script_failed, "script error in '{}'", request.name);
                assert!(
                    !request.assertions.is_empty() || request.name == "setNextRequest skip",
                    "'{}' asserted nothing",
                    request.name
                );
                for (assertion, passed) in &request.assertions {
                    assert!(passed, "'{}' failed '{assertion}'", request.name);
                }
            }
            assert!(
                run.requests.iter().all(|r| r.name != "SKIPPED"),
                "setNextRequest did not skip"
            );
        }
    }
}
