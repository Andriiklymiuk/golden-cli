//! `golden run --changed`: narrow a run to the requests that differ from a git ref.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use golden_core::changed::{select, Selection};
use serde_json::Value;

use crate::discovery::file_label;

/// For each collection file with something to run, the ids of its requests to run.
pub fn requests_to_run(
    workspace: &Path,
    reference: &str,
    files: &[PathBuf],
) -> Result<HashMap<String, HashSet<String>>, String> {
    let repository = Repository::open(workspace, reference)?;
    let mut to_run = HashMap::new();
    for file in files {
        let label = file_label(workspace, file);
        let text = std::fs::read_to_string(file).map_err(|e| format!("{label}: {e}"))?;
        let now: Value = serde_json::from_str(&text).map_err(|e| format!("{label}: {e}"))?;
        let before = repository
            .earlier_version(file)
            .and_then(|text| serde_json::from_str::<Value>(&text).ok());
        let selection = select(before.as_ref(), &now);
        describe(&selection, &label, reference, before.is_none());
        let ids = selection.ids();
        if !ids.is_empty() {
            to_run.insert(label, ids);
        }
    }
    Ok(to_run)
}

fn describe(selection: &Selection, label: &str, reference: &str, is_new: bool) {
    if selection.changed.is_empty() {
        return;
    }
    if is_new {
        eprintln!(
            "golden: {label} is new since {reference}: running all {} requests.",
            selection.total
        );
        return;
    }
    let selected = selection.changed.len() + selection.needed.len();
    eprintln!(
        "golden: {} of {} requests changed since {reference} in {label}, {} skipped.",
        selection.changed.len(),
        selection.total,
        selection.total - selected
    );
    for needed in &selection.needed {
        eprintln!(
            "golden: also running {}: it sets `{}`, which {} uses.",
            needed.id, needed.variable, needed.by
        );
    }
}

struct Repository {
    top: PathBuf,
    reference: String,
}

impl Repository {
    fn open(workspace: &Path, reference: &str) -> Result<Repository, String> {
        if reference.is_empty() || reference.starts_with('-') {
            return Err(format!("--changed: '{reference}' is not a git ref"));
        }
        let top = git(workspace, &["rev-parse", "--show-toplevel"]).ok_or_else(|| {
            format!(
                "--changed needs a git repository, and {} is not inside one (or git is not installed). Run without --changed.",
                workspace.display()
            )
        })?;
        let commit = format!("{reference}^{{commit}}");
        if git(workspace, &["rev-parse", "--verify", "--quiet", &commit]).is_none() {
            return Err(format!(
                "--changed: git does not know '{reference}'. Give a branch, a tag or a commit, like `--changed=origin/main`. In CI, fetch it first: `git fetch origin main`."
            ));
        }
        Ok(Repository {
            top: PathBuf::from(top.trim_end()),
            reference: reference.to_string(),
        })
    }

    /// `None` when the file did not exist at the ref.
    fn earlier_version(&self, file: &Path) -> Option<String> {
        let top = self.top.canonicalize().ok()?;
        let file = file.canonicalize().ok()?;
        let inside = file.strip_prefix(&top).ok()?;
        let spec = format!(
            "{}:{}",
            self.reference,
            inside.to_string_lossy().replace('\\', "/")
        );
        git(&self.top, &["show", &spec])
    }
}

fn git(folder: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .current_dir(folder)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).to_string())
}
