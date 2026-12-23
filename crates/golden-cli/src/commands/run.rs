//! `golden run`: discover collections, resolve env, run via golden_core, emit
//! reports through the requested reporters, and return an exit code.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use golden_core::env::resolve;
use golden_core::http::HttpConfig;
use golden_core::result::{RequestResult, RunResult, Totals};
use golden_core::runner::{run_with_events, run_with_options, RequestEventHandler};
use golden_core::snapshot::{SnapshotMode, SnapshotOutcome, SnapshotStore};

use crate::cli::{ReporterKind, RunArgs};
use crate::discovery::{
    discover, env_paths, expand_paths, file_label, missing_paths, report_no_collections,
};
use crate::exit::{code_for_result, FATAL};
use crate::filter::{prune_collection, retain_ids, Filter};
use crate::load::{load, Loaded};
use crate::reporter::{default_if_empty, json_stream, pretty, reporter_for, writes_to_console};
use crate::state;

struct RunContext<'a> {
    args: &'a RunArgs,
    workspace: PathBuf,
    filter: Filter,
    cfg: HttpConfig,
    data: Vec<HashMap<String, String>>,
    only_failed: Option<HashMap<String, HashSet<String>>>,
    env_warned: AtomicBool,
    snapshots: HashMap<PathBuf, std::sync::Arc<SnapshotStore>>,
    snapshot_errors: Mutex<Vec<String>>,
}

/// Execute the run command. Returns the process exit code.
pub fn execute(args: &RunArgs, collections_override: &[String]) -> i32 {
    if args.watch {
        return super::watch::execute(args, collections_override);
    }
    execute_once(args, collections_override)
}

pub(crate) fn execute_once(args: &RunArgs, collections_override: &[String]) -> i32 {
    let workspace = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("golden: cannot read current dir: {e}");
            return FATAL;
        }
    };

    let only_failed = if args.failed {
        let recorded = state::last_failed(&workspace);
        match recorded {
            Some(failed) if !failed.is_empty() => Some(failed),
            nothing_to_run => {
                eprintln!(
                    "golden: {}",
                    if nothing_to_run.is_none() {
                        "no failed requests recorded for this folder. Run `golden run` first."
                    } else {
                        "the last run had no failures. Nothing to run again."
                    }
                );
                return report_empty_run(args);
            }
        }
    } else {
        None
    };

    let mut files = if args.paths.is_empty() {
        discover(&workspace, collections_override, env_paths())
    } else {
        expand_paths(&workspace, &args.paths)
    };
    let only_failed = match &args.changed {
        None => only_failed,
        Some(reference) => {
            let changed = match crate::changed::requests_to_run(&workspace, reference, &files) {
                Ok(changed) => changed,
                Err(e) => {
                    eprintln!("golden: {e}");
                    return FATAL;
                }
            };
            if changed.is_empty() && !files.is_empty() {
                eprintln!("golden: no request changed since {reference}. Nothing to run.");
                return report_empty_run(args);
            }
            Some(match only_failed {
                None => changed,
                Some(failed) => changed
                    .into_iter()
                    .filter_map(|(file, ids)| {
                        let both: HashSet<String> =
                            ids.intersection(failed.get(&file)?).cloned().collect();
                        (!both.is_empty()).then_some((file, both))
                    })
                    .collect(),
            })
        }
    };
    if let Some(failed) = &only_failed {
        let found_any = !files.is_empty();
        files.retain(|file| failed.contains_key(&file_label(&workspace, file)));
        if found_any && files.is_empty() {
            eprintln!(
                "golden: nothing failed the last time these collections ran. Nothing to run again."
            );
            return report_empty_run(args);
        }
    }

    if files.is_empty() {
        report_no_collections(&workspace, &args.paths);
        return FATAL;
    }
    for path in missing_paths(&workspace, &args.paths) {
        eprintln!("golden: warning: '{path}' does not exist, skipping it");
    }

    let filter = match Filter::new(args.filter.as_deref()) {
        Ok(f) => f.with_methods(&args.method),
        Err(e) => {
            eprintln!("golden: invalid --filter glob: {e}");
            return FATAL;
        }
    };

    let cfg = HttpConfig {
        insecure: args.insecure,
        timeout_ms: args.timeout,
        no_cookies: args.no_cookies,
        retries: args.retry,
        connect_timeout_ms: args.connect_timeout,
        ..HttpConfig::default()
    };

    let data = match &args.data {
        Some(path) => match std::fs::read_to_string(path) {
            Ok(text) => match golden_core::data::parse_data(&text) {
                Ok(rows) => rows,
                Err(e) => {
                    eprintln!("golden: {e}");
                    return FATAL;
                }
            },
            Err(e) => {
                eprintln!("golden: cannot read data file '{path}': {e}");
                return FATAL;
            }
        },
        None => Vec::new(),
    };

    let snapshots = match open_snapshots(args, &workspace, &files) {
        Ok(snapshots) => snapshots,
        Err(e) => {
            eprintln!("golden: {e}");
            return FATAL;
        }
    };

    let context = RunContext {
        args,
        workspace,
        filter,
        cfg,
        data,
        only_failed,
        env_warned: AtomicBool::new(false),
        snapshots,
        snapshot_errors: Mutex::new(Vec::new()),
    };

    // json-stream owns the whole output stream (NDJSON), so it cannot be
    // combined with other reporters writing to the same destination.
    let kinds = default_if_empty(&args.reporter);
    let streaming = kinds.contains(&ReporterKind::JsonStream);
    if streaming && kinds.len() > 1 {
        eprintln!("golden: --reporter json-stream cannot be combined with other reporters");
        return FATAL;
    }
    let live_pretty = kinds == [ReporterKind::Pretty] && args.output.is_none();
    let outcome = if args.parallel > 1 && files.len() > 1 {
        let style = if streaming {
            ParallelOutput::Stream
        } else if live_pretty {
            ParallelOutput::Pretty
        } else {
            ParallelOutput::Collected
        };
        execute_parallel(&context, &files, style)
    } else if streaming {
        execute_stream(&context, &files)
    } else if live_pretty {
        execute_pretty_live(&context, &files)
    } else {
        execute_collected(&context, &files)
    };
    match outcome {
        Ok(result) => {
            if result.totals.requests == 0 && context.filter.is_set() {
                warn_nothing_matched(args);
            }
            let files_run: Vec<String> = files
                .iter()
                .map(|file| file_label(&context.workspace, file))
                .collect();
            state::record_last_run(&context.workspace, &files_run, &result);
            report_snapshots(&result);
            report_retries(&context.cfg);
            let snapshot_errors = context
                .snapshot_errors
                .lock()
                .map(|errors| errors.clone())
                .unwrap_or_default();
            if !snapshot_errors.is_empty() {
                for error in &snapshot_errors {
                    eprintln!("golden: {error}");
                }
                return FATAL;
            }
            code_for_result(&result)
        }
        Err(code) => code,
    }
}

fn warn_nothing_matched(args: &RunArgs) {
    let mut given = Vec::new();
    if let Some(glob) = &args.filter {
        given.push(format!("--filter '{glob}'"));
    }
    if !args.method.is_empty() {
        given.push(format!("--method {}", args.method.join(",")));
    }
    eprintln!(
        "golden: warning: {} matched no request, so nothing ran. `golden list` shows every name; a glob with `/` matches the folder path, like 'Users/*'.",
        given.join(" with ")
    );
}

/// A machine reader still gets a well-formed, empty report when nothing ran.
fn report_empty_run(args: &RunArgs) -> i32 {
    let kinds = default_if_empty(&args.reporter);
    if kinds == [ReporterKind::Pretty] && args.output.is_none() {
        return 0;
    }
    let empty = RunResult::default();
    let written = if kinds.contains(&ReporterKind::JsonStream) {
        match &args.output {
            Some(path) => File::create(path)
                .and_then(|mut file| write_line(&mut file, &json_stream::done_line(&empty))),
            None => write_line(&mut io::stdout(), &json_stream::done_line(&empty)),
        }
    } else {
        emit(args, &empty)
    };
    match written {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("golden: failed to write report: {e}");
            FATAL
        }
    }
}

fn execute_collected(context: &RunContext<'_>, files: &[PathBuf]) -> Result<RunResult, i32> {
    let args = context.args;
    let mut merged = RunResult::default();
    for file in files {
        let loaded = match load(file) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("golden: {e}");
                return Err(FATAL);
            }
        };
        let single = run_one(context, loaded, None);
        let bail_now =
            args.bail && (single.totals.failed_assertions > 0 || single.totals.failed_requests > 0);
        accumulate_result(&mut merged, single);
        if bail_now {
            break;
        }
    }

    if let Err(e) = emit(args, &merged) {
        eprintln!("golden: failed to write report: {e}");
        return Err(FATAL);
    }
    Ok(merged)
}

/// Pretty report on stdout, written request by request so a long run shows
/// progress instead of one block at the end.
fn execute_pretty_live(context: &RunContext<'_>, files: &[PathBuf]) -> Result<RunResult, i32> {
    let args = context.args;
    let color = supports_color();
    let multi = if context.data.is_empty() {
        args.iterations > 1
    } else {
        context.data.len() > 1
    };
    let mut out = io::stdout();
    let mut merged = RunResult::default();
    let mut write_err: Option<io::Error> = None;
    for file in files {
        let loaded = match load(file) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("golden: {e}");
                return Err(FATAL);
            }
        };
        if let Err(e) =
            pretty::write_collection_header(&mut out, &loaded.collection.info.name, color)
        {
            write_err = Some(e);
        }
        let label = file_label(&context.workspace, file);
        let mut last_iteration = 0u32;
        let mut on_request = |rr: &RequestResult, iteration: u32, _completed: usize| {
            if write_err.is_some() {
                return;
            }
            let mut step = || -> io::Result<()> {
                if multi && iteration != last_iteration {
                    pretty::write_iteration_header(&mut out, iteration)?;
                }
                pretty::write_request(&mut out, rr, Some(&label), color, multi)?;
                out.flush()
            };
            if let Err(e) = step() {
                write_err = Some(e);
            }
            last_iteration = iteration;
        };
        let single = run_one(context, loaded, Some(&mut on_request));
        for collection in &single.collections {
            if let Err(e) = pretty::write_collection_footer(&mut out, collection) {
                write_err = Some(e);
            }
        }
        let bail_now =
            args.bail && (single.totals.failed_assertions > 0 || single.totals.failed_requests > 0);
        accumulate_result(&mut merged, single);
        if bail_now {
            break;
        }
    }
    if write_err.is_none() {
        write_err = pretty::write_summary(&mut out, &merged, color).err();
    }
    if let Some(e) = write_err {
        eprintln!("golden: failed to write report: {e}");
        return Err(FATAL);
    }
    Ok(merged)
}

/// The `--reporter json-stream` run loop: NDJSON events (collection start,
/// each request as it completes, one terminal `done` with the merged result)
/// written to stdout (or to `--output`), flushed after every line so
/// consumers see live progress. Exit codes match the json reporter.
fn execute_stream(context: &RunContext<'_>, files: &[PathBuf]) -> Result<RunResult, i32> {
    let args = context.args;
    let mut out: Box<dyn Write> = match &args.output {
        Some(path) => match File::create(path) {
            Ok(f) => Box::new(f),
            Err(e) => {
                eprintln!("golden: cannot create output file '{path}': {e}");
                return Err(FATAL);
            }
        },
        None => Box::new(io::stdout()),
    };

    let mut merged = RunResult::default();
    for file in files {
        let loaded = match load(file) {
            Ok(l) => l,
            Err(e) => {
                eprintln!("golden: {e}");
                return Err(FATAL);
            }
        };
        let coll_name = loaded.collection.info.name.clone();
        if let Err(e) = write_line(&mut out, &json_stream::collection_line(&coll_name, file)) {
            eprintln!("golden: failed to write report: {e}");
            return Err(FATAL);
        }
        let mut emit_err: Option<io::Error> = None;
        let mut on_request = |rr: &RequestResult, iteration: u32, _completed: usize| {
            if emit_err.is_some() {
                return;
            }
            if let Err(e) = write_line(
                &mut out,
                &json_stream::request_line(&coll_name, iteration, rr),
            ) {
                emit_err = Some(e);
            }
        };
        let single = run_one(context, loaded, Some(&mut on_request));
        if let Some(e) = emit_err {
            eprintln!("golden: failed to write report: {e}");
            return Err(FATAL);
        }
        let bail_now =
            args.bail && (single.totals.failed_assertions > 0 || single.totals.failed_requests > 0);
        accumulate_result(&mut merged, single);
        if bail_now {
            break;
        }
    }

    if let Err(e) = write_line(&mut out, &json_stream::done_line(&merged)) {
        eprintln!("golden: failed to write report: {e}");
        return Err(FATAL);
    }

    Ok(merged)
}

#[derive(Clone, Copy, PartialEq)]
enum ParallelOutput {
    /// Each collection's text is held back and printed whole, in file order.
    Pretty,
    /// Request events are written as they happen; each names its file.
    Stream,
    Collected,
}

struct FinishedCollection {
    index: usize,
    text: Vec<u8>,
    result: RunResult,
}

fn execute_parallel(
    context: &RunContext<'_>,
    files: &[PathBuf],
    style: ParallelOutput,
) -> Result<RunResult, i32> {
    let args = context.args;
    let mut queue = Vec::with_capacity(files.len());
    for file in files {
        match load(file) {
            Ok(loaded) => queue.push(Mutex::new(Some(loaded))),
            Err(e) => {
                eprintln!("golden: {e}");
                return Err(FATAL);
            }
        }
    }

    let stream_out: Option<Mutex<Box<dyn Write + Send>>> = if style == ParallelOutput::Stream {
        let sink: Box<dyn Write + Send> = match &args.output {
            Some(path) => match File::create(path) {
                Ok(file) => Box::new(file),
                Err(e) => {
                    eprintln!("golden: cannot create output file '{path}': {e}");
                    return Err(FATAL);
                }
            },
            None => Box::new(io::stdout()),
        };
        Some(Mutex::new(sink))
    } else {
        None
    };

    let color = supports_color();
    let multi = if context.data.is_empty() {
        args.iterations > 1
    } else {
        context.data.len() > 1
    };
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let started = std::time::Instant::now();
    let workers = (args.parallel as usize).min(files.len());
    let (finished_tx, finished_rx) = std::sync::mpsc::channel::<FinishedCollection>();

    let mut merged = RunResult::default();
    let mut write_err: Option<io::Error> = None;
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let finished_tx = finished_tx.clone();
            let (queue, next, stop, stream_out) = (&queue, &next, &stop, &stream_out);
            scope.spawn(move || loop {
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let index = next.fetch_add(1, Ordering::SeqCst);
                let Some(slot) = queue.get(index) else {
                    return;
                };
                let Some(loaded) = slot.lock().ok().and_then(|mut slot| slot.take()) else {
                    return;
                };
                let finished = run_for_parallel(
                    context,
                    loaded,
                    index,
                    style,
                    stream_out.as_ref(),
                    color,
                    multi,
                );
                let failed = finished.result.totals.failed_assertions > 0
                    || finished.result.totals.failed_requests > 0;
                if args.bail && failed {
                    stop.store(true, Ordering::SeqCst);
                }
                if finished_tx.send(finished).is_err() {
                    return;
                }
            });
        }
        drop(finished_tx);

        let mut waiting: std::collections::BTreeMap<usize, FinishedCollection> =
            std::collections::BTreeMap::new();
        let mut next_to_report = 0usize;
        let mut out = io::stdout();
        let mut report = |finished: FinishedCollection, merged: &mut RunResult| {
            if write_err.is_none() && !finished.text.is_empty() {
                write_err = out
                    .write_all(&finished.text)
                    .and_then(|_| out.flush())
                    .err();
            }
            accumulate_result(merged, finished.result);
        };
        for finished in finished_rx {
            waiting.insert(finished.index, finished);
            while let Some(ready) = waiting.remove(&next_to_report) {
                report(ready, &mut merged);
                next_to_report += 1;
            }
        }
        // With --bail some files never ran, so what is left has gaps in its numbering.
        for (_, leftover) in waiting {
            report(leftover, &mut merged);
        }
    });

    let finish = || -> io::Result<()> {
        if let Some(e) = write_err {
            return Err(e);
        }
        match style {
            ParallelOutput::Pretty => {
                let mut out = io::stdout();
                pretty::write_summary(&mut out, &merged, color)?;
                writeln!(
                    out,
                    "{workers} collections at a time, {:.1}s wall time",
                    started.elapsed().as_secs_f64()
                )
            }
            ParallelOutput::Stream => match &stream_out {
                Some(sink) => {
                    let mut sink = sink.lock().map_err(|_| io::Error::other("output lock"))?;
                    write_line(&mut **sink, &json_stream::done_line(&merged))
                }
                None => Ok(()),
            },
            ParallelOutput::Collected => emit(args, &merged),
        }
    };
    if let Err(e) = finish() {
        eprintln!("golden: failed to write report: {e}");
        return Err(FATAL);
    }
    Ok(merged)
}

fn run_for_parallel(
    context: &RunContext<'_>,
    loaded: Loaded,
    index: usize,
    style: ParallelOutput,
    stream_out: Option<&Mutex<Box<dyn Write + Send>>>,
    color: bool,
    multi: bool,
) -> FinishedCollection {
    let name = loaded.collection.info.name.clone();
    let file = loaded.path.clone();
    let label = file_label(&context.workspace, &file);
    let mut text: Vec<u8> = Vec::new();
    let result = match style {
        ParallelOutput::Collected => run_one(context, loaded, None),
        ParallelOutput::Pretty => {
            let _ = pretty::write_collection_header(&mut text, &name, color);
            let mut last_iteration = 0u32;
            let mut on_request = |rr: &RequestResult, iteration: u32, _completed: usize| {
                if multi && iteration != last_iteration {
                    let _ = pretty::write_iteration_header(&mut text, iteration);
                }
                let _ = pretty::write_request(&mut text, rr, Some(&label), color, multi);
                last_iteration = iteration;
            };
            let result = run_one(context, loaded, Some(&mut on_request));
            for collection in &result.collections {
                let _ = pretty::write_collection_footer(&mut text, collection);
            }
            result
        }
        ParallelOutput::Stream => {
            let write = |line: String| {
                if let Some(mut sink) = stream_out.and_then(|sink| sink.lock().ok()) {
                    let _ = write_line(&mut **sink, &line);
                }
            };
            write(json_stream::collection_line(&name, &file));
            let mut on_request = |rr: &RequestResult, iteration: u32, _completed: usize| {
                write(json_stream::request_line_in_file(
                    &name, &file, iteration, rr,
                ));
            };
            run_one(context, loaded, Some(&mut on_request))
        }
    };
    FinishedCollection {
        index,
        text,
        result,
    }
}

/// Write one NDJSON line and flush, so consumers see it immediately.
fn write_line(out: &mut dyn Write, line: &str) -> io::Result<()> {
    writeln!(out, "{line}")?;
    out.flush()
}

fn run_one(
    context: &RunContext<'_>,
    mut loaded: Loaded,
    on_request: Option<RequestEventHandler<'_>>,
) -> RunResult {
    let label = file_label(&context.workspace, &loaded.path);
    prune_collection(&mut loaded.collection, &context.filter);
    if let Some(ids) = context.only_failed.as_ref().and_then(|f| f.get(&label)) {
        retain_ids(&mut loaded.collection, ids);
    }

    // Resolve env relative to the loaded file's workspace/collections-root.
    // `--env` (a path/name) is honored by setting GOLDEN-style override: if it
    // points at a readable file, its parsed vars overlay the resolved scope.
    let mut scopes = resolve(
        &loaded.workspace,
        &loaded.collections_root,
        &loaded.collection.variable,
    );
    if let Some(env_sel) = context.args.env.as_deref() {
        let found = apply_env_override(&loaded.workspace, env_sel, &mut scopes);
        if !found && !context.env_warned.swap(true, Ordering::SeqCst) {
            warn_env_not_found(&loaded.workspace, env_sel);
        }
    }

    let iterations = context.args.iterations;
    let mut cfg = context.cfg.clone();
    cfg.snapshots = context.snapshots.get(&loaded.path).cloned();
    let mut result = match on_request {
        Some(cb) => run_with_events(
            &loaded.collection,
            &scopes,
            iterations,
            &cfg,
            None,
            &context.data,
            Some(cb),
        ),
        None => run_with_options(
            &loaded.collection,
            &scopes,
            iterations,
            &cfg,
            false,
            &context.data,
        ),
    };
    if let Some(snapshots) = &cfg.snapshots {
        let whole_collection_ran =
            !context.filter.is_set() && context.only_failed.is_none() && !context.args.bail;
        if let Err(e) = snapshots.save(whole_collection_ran) {
            if let Ok(mut errors) = context.snapshot_errors.lock() {
                errors.push(e);
            }
        }
    }
    for collection in &mut result.collections {
        collection.file = Some(label.clone());
    }
    result
}

fn snapshot_mode(args: &RunArgs) -> Option<SnapshotMode> {
    if args.update_snapshots {
        return Some(SnapshotMode::Update);
    }
    if !args.snapshot {
        return None;
    }
    let in_ci = std::env::var("CI")
        .map(|value| !matches!(value.trim(), "" | "0" | "false"))
        .unwrap_or(false);
    Some(if in_ci {
        SnapshotMode::Verify
    } else {
        SnapshotMode::Record
    })
}

fn snapshot_file(collection_file: &Path) -> PathBuf {
    let stem = collection_file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("collection");
    collection_file
        .parent()
        .unwrap_or(Path::new("."))
        .join("__snapshots__")
        .join(format!("{stem}.snap.json"))
}

fn open_snapshots(
    args: &RunArgs,
    workspace: &Path,
    files: &[PathBuf],
) -> Result<HashMap<PathBuf, std::sync::Arc<SnapshotStore>>, String> {
    let Some(mode) = snapshot_mode(args) else {
        return Ok(HashMap::new());
    };
    files
        .iter()
        .map(|file| {
            let path = snapshot_file(file);
            let label = file_label(workspace, &path);
            SnapshotStore::open(path, label, mode, &args.snapshot_ignore)
                .map(|store| (file.clone(), std::sync::Arc::new(store)))
        })
        .collect()
}

fn report_retries(cfg: &HttpConfig) {
    let repeated = cfg.retried.load(std::sync::atomic::Ordering::Relaxed);
    if repeated > 0 {
        eprintln!(
            "golden: {repeated} {} after a request got no answer.",
            if repeated == 1 { "retry" } else { "retries" }
        );
    }
}

fn report_snapshots(result: &RunResult) {
    let mut counts: Vec<(SnapshotOutcome, usize)> = [
        SnapshotOutcome::Matched,
        SnapshotOutcome::Written,
        SnapshotOutcome::Updated,
        SnapshotOutcome::Mismatch,
        SnapshotOutcome::Missing,
    ]
    .into_iter()
    .map(|outcome| (outcome, 0))
    .collect();
    for request in result
        .collections
        .iter()
        .flat_map(|collection| &collection.iterations)
        .flat_map(|iteration| &iteration.requests)
    {
        if let Some(count) = counts
            .iter_mut()
            .find(|(outcome, _)| Some(*outcome) == request.snapshot)
        {
            count.1 += 1;
        }
    }
    let count_of = |wanted: SnapshotOutcome| {
        counts
            .iter()
            .find(|(outcome, _)| *outcome == wanted)
            .map_or(0, |(_, count)| *count)
    };
    let parts: Vec<String> = counts
        .iter()
        .filter(|(_, count)| *count > 0)
        .map(|(outcome, count)| {
            let word = match outcome {
                SnapshotOutcome::Mismatch => "changed",
                other => other.as_str(),
            };
            format!("{count} {word}")
        })
        .collect();
    if parts.is_empty() {
        return;
    }
    let mut line = format!("golden: snapshots: {}.", parts.join(", "));
    if count_of(SnapshotOutcome::Mismatch) > 0 {
        line.push_str(
            " If the change is intended, accept it with `golden run --update-snapshots`. For a field that is never the same twice, add `--snapshot-ignore <field>` to that command.",
        );
    }
    if count_of(SnapshotOutcome::Written) > 0 {
        line.push_str(" Commit the new files under __snapshots__/.");
    }
    eprintln!("{line}");
}

pub(crate) fn warn_env_not_found(workspace: &Path, selected: &str) {
    let mut names: Vec<String> = std::fs::read_dir(workspace)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter_map(|file| file.strip_prefix(".env.").map(str::to_string))
                .filter(|name| !name.is_empty() && name != "example")
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    let known = if names.is_empty() {
        format!("There is no .env.<name> file in {}.", workspace.display())
    } else {
        format!("Found here: {}.", names.join(", "))
    };
    eprintln!(
        "golden: warning: --env '{selected}' was not found (looked for that path and for {}), so the run uses the default variables. {known}",
        workspace.join(format!(".env.{selected}")).display()
    );
}

/// Overlay a selected .env (path or name) onto the resolved scopes.
/// A path that exists is read directly; a bare name resolves to
/// `<workspace>/.env.<name>`.
pub(crate) fn apply_env_override(
    workspace: &Path,
    sel: &str,
    scopes: &mut golden_core::env::VarScopes,
) -> bool {
    let candidate = {
        let direct = Path::new(sel);
        if direct.is_file() {
            direct.to_path_buf()
        } else {
            workspace.join(format!(".env.{sel}"))
        }
    };
    let Ok(content) = std::fs::read_to_string(&candidate) else {
        return false;
    };
    for (k, v) in golden_core::env::parse_env(&content) {
        if !v.is_empty() {
            scopes.set(k, v);
        }
    }
    true
}

fn accumulate_result(into: &mut RunResult, mut from: RunResult) {
    into.collections.append(&mut from.collections);
    accumulate_totals(&mut into.totals, &from.totals);
}

fn accumulate_totals(into: &mut Totals, from: &Totals) {
    into.requests += from.requests;
    into.failed_requests += from.failed_requests;
    into.assertions += from.assertions;
    into.failed_assertions += from.failed_assertions;
    into.total_ms += from.total_ms;
}

fn emit(args: &RunArgs, result: &RunResult) -> io::Result<()> {
    let kinds = default_if_empty(&args.reporter);
    match &args.output {
        Some(path) => {
            let (console, to_file): (Vec<&ReporterKind>, Vec<&ReporterKind>) =
                kinds.iter().partition(|kind| writes_to_console(**kind));
            let (console, to_file) = if to_file.is_empty() {
                (Vec::new(), console)
            } else {
                (console, to_file)
            };
            let mut file = File::create(path)?;
            for kind in to_file {
                reporter_for(*kind).report(result, &mut file, false)?;
            }
            let color = supports_color();
            let mut stdout = io::stdout().lock();
            for kind in console {
                reporter_for(*kind).report(result, &mut stdout, color)?;
            }
        }
        None => {
            let color = supports_color();
            let stdout = io::stdout();
            let mut lock = stdout.lock();
            for kind in kinds {
                reporter_for(kind).report(result, &mut lock, color)?;
            }
        }
    }
    Ok(())
}

/// True when stdout is a tty and NO_COLOR is unset.
fn supports_color() -> bool {
    use std::io::IsTerminal;
    std::env::var_os("NO_COLOR").is_none() && io::stdout().is_terminal()
}
