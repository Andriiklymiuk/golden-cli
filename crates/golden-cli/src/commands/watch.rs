//! `golden run --watch`: run, then run again whenever a file the run reads changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::Duration;

use notify::{EventKind, RecursiveMode, Watcher};

use crate::cli::RunArgs;
use crate::discovery::{discover, env_paths, expand_paths, file_label};
use crate::exit::FATAL;

/// One save often arrives as several events; the run starts once they stop.
const QUIET_PERIOD: Duration = Duration::from_millis(200);
const DEFAULT_ROOTS: [&str; 3] = ["collections", ".retriever", ".golden"];

pub fn execute(args: &RunArgs, collections_override: &[String]) -> i32 {
    let workspace = match std::env::current_dir().and_then(|dir| dir.canonicalize()) {
        Ok(dir) => dir,
        Err(e) => {
            eprintln!("golden: cannot read current dir: {e}");
            return FATAL;
        }
    };
    let (sender, events) = channel();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if let Ok(event) = event {
            let _ = sender.send(event);
        }
    });
    let mut watcher = match watcher {
        Ok(watcher) => watcher,
        Err(e) => {
            eprintln!("golden: cannot watch for changes: {e}");
            return FATAL;
        }
    };

    let mut watched: HashSet<PathBuf> = HashSet::new();
    loop {
        let inputs = RunInputs::find(&workspace, args, collections_override);
        for folder in &inputs.folders {
            if !watched.contains(folder)
                && watcher.watch(folder, RecursiveMode::NonRecursive).is_ok()
            {
                watched.insert(folder.clone());
            }
        }
        if watched.is_empty() {
            eprintln!("golden: found no folder to watch");
            return FATAL;
        }

        super::run::execute_once(args, collections_override);
        eprintln!(
            "golden: watching for changes to collections, data and .env files. Ctrl-C stops."
        );
        let Some(changed) = wait_for_change(&events, &inputs) else {
            eprintln!("golden: the file watcher stopped");
            return FATAL;
        };
        let names: Vec<String> = changed
            .iter()
            .map(|path| file_label(&workspace, path))
            .collect();
        eprintln!("\ngolden: changed: {}. Running again.", names.join(", "));
    }
}

fn wait_for_change(events: &Receiver<notify::Event>, inputs: &RunInputs) -> Option<Vec<PathBuf>> {
    let mut changed: Vec<PathBuf> = Vec::new();
    loop {
        let event = if changed.is_empty() {
            events.recv().ok()?
        } else {
            match events.recv_timeout(QUIET_PERIOD) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => return Some(changed),
                Err(RecvTimeoutError::Disconnected) => return None,
            }
        };
        if matches!(event.kind, EventKind::Access(_)) {
            continue;
        }
        for path in event.paths {
            if let Some(path) = inputs.changed_input(&path) {
                if !changed.contains(&path) {
                    changed.push(path);
                }
            }
        }
    }
}

/// The content, not the modification time: some file systems only keep whole seconds.
type Fingerprint = Option<u64>;

fn fingerprint(path: &Path) -> Fingerprint {
    use std::hash::{Hash, Hasher};
    let content = std::fs::read(path).ok()?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    Some(hasher.finish())
}

/// The files one run reads, and what each looked like when the run began.
struct RunInputs {
    folders: Vec<PathBuf>,
    collection_folders: HashSet<PathBuf>,
    env_folders: HashSet<PathBuf>,
    data_file: Option<PathBuf>,
    output_file: Option<PathBuf>,
    seen: HashMap<PathBuf, Fingerprint>,
}

impl RunInputs {
    fn find(workspace: &Path, args: &RunArgs, collections_override: &[String]) -> RunInputs {
        let files = if args.paths.is_empty() {
            discover(workspace, collections_override, env_paths())
        } else {
            expand_paths(workspace, &args.paths)
        };
        let mut collection_folders: HashSet<PathBuf> = files
            .iter()
            .filter_map(|file| file.parent())
            .filter_map(|folder| folder.canonicalize().ok())
            .collect();
        if args.paths.is_empty() {
            let roots = DEFAULT_ROOTS
                .iter()
                .map(|root| root.to_string())
                .chain(collections_override.iter().cloned());
            collection_folders
                .extend(roots.filter_map(|root| workspace.join(root).canonicalize().ok()));
        }
        let mut env_folders = collection_folders.clone();
        env_folders.insert(workspace.to_path_buf());

        let resolved = |path: &String| {
            let path = workspace.join(path);
            let folder = path.parent()?.canonicalize().ok()?;
            Some(folder.join(path.file_name()?))
        };
        let data_file = args.data.as_ref().and_then(resolved);
        let mut folders: Vec<PathBuf> = env_folders.iter().cloned().collect();
        if let Some(data_folder) = data_file.as_ref().and_then(|file| file.parent()) {
            if !env_folders.contains(data_folder) {
                folders.push(data_folder.to_path_buf());
            }
        }
        folders.sort();
        let mut inputs = RunInputs {
            folders,
            collection_folders,
            env_folders,
            data_file,
            output_file: args.output.as_ref().and_then(resolved),
            seen: HashMap::new(),
        };
        let present: Vec<PathBuf> = inputs
            .folders
            .iter()
            .filter_map(|folder| std::fs::read_dir(folder).ok())
            .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
            .filter(|path| inputs.is_input(path))
            .collect();
        for path in present {
            let state = fingerprint(&path);
            inputs.seen.insert(path, state);
        }
        inputs
    }

    fn is_input(&self, path: &Path) -> bool {
        if Some(path) == self.output_file.as_deref() {
            return false;
        }
        if Some(path) == self.data_file.as_deref() {
            return true;
        }
        let (Some(folder), Some(name)) = (
            path.parent(),
            path.file_name().and_then(|name| name.to_str()),
        ) else {
            return false;
        };
        (name.starts_with(".env") && self.env_folders.contains(folder))
            || (name.ends_with(".json") && self.collection_folders.contains(folder))
    }

    /// The watcher also reports files that were only touched, or written before it started.
    fn changed_input(&self, reported: &Path) -> Option<PathBuf> {
        let folder = reported.parent()?.canonicalize().ok()?;
        let path = folder.join(reported.file_name()?);
        if !self.is_input(&path) {
            return None;
        }
        let now = fingerprint(&path);
        let before = self.seen.get(&path).copied().unwrap_or(None);
        (now != before).then_some(path)
    }
}
