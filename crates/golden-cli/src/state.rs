//! State of the last `golden run`, kept outside the repo so a run never dirties the working tree.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use golden_core::result::RunResult;
use serde::{Deserialize, Serialize};

pub const ENV_STATE_DIR: &str = "GOLDEN_STATE_DIR";

#[derive(Debug, Default, Serialize, Deserialize)]
struct LastRun {
    failed: Vec<FailedRequest>,
}

#[derive(Debug, Serialize, Deserialize)]
struct FailedRequest {
    file: String,
    id: String,
}

fn base_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os(ENV_STATE_DIR) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = std::env::var_os("XDG_STATE_HOME") {
        return Some(PathBuf::from(dir).join("golden"));
    }
    if cfg!(windows) {
        return std::env::var_os("LOCALAPPDATA").map(|dir| PathBuf::from(dir).join("golden"));
    }
    std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state/golden"))
}

fn last_run_path(workspace: &Path) -> Option<PathBuf> {
    let canonical = std::fs::canonicalize(workspace).unwrap_or_else(|_| workspace.to_path_buf());
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    canonical.hash(&mut hasher);
    Some(
        base_dir()?
            .join(format!("{:016x}", hasher.finish()))
            .join("last-run.json"),
    )
}

/// Only the files of this run are replaced, so running one file does not forget the failures of another.
pub fn record_last_run(workspace: &Path, files_run: &[String], result: &RunResult) {
    let Some(path) = last_run_path(workspace) else {
        return;
    };
    let mut failed: Vec<FailedRequest> = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| serde_json::from_str::<LastRun>(&text).ok())
        .map(|last| last.failed)
        .unwrap_or_default();
    failed.retain(|entry| !files_run.contains(&entry.file));
    for collection in &result.collections {
        let Some(file) = &collection.file else {
            continue;
        };
        for iteration in &collection.iterations {
            for request in &iteration.requests {
                let known = failed
                    .iter()
                    .any(|f: &FailedRequest| &f.file == file && f.id == request.id);
                if !request.passed() && !known {
                    failed.push(FailedRequest {
                        file: file.clone(),
                        id: request.id.clone(),
                    });
                }
            }
        }
    }
    let Ok(text) = serde_json::to_string(&LastRun { failed }) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, text);
}

/// `None` when no run was recorded for this folder.
pub fn last_failed(workspace: &Path) -> Option<HashMap<String, HashSet<String>>> {
    let text = std::fs::read_to_string(last_run_path(workspace)?).ok()?;
    let last: LastRun = serde_json::from_str(&text).ok()?;
    let mut by_file: HashMap<String, HashSet<String>> = HashMap::new();
    for entry in last.failed {
        by_file.entry(entry.file).or_default().insert(entry.id);
    }
    Some(by_file)
}
