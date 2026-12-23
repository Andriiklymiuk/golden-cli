//! `golden run`: discover collections, resolve env, run via golden_core, emit
//! reports through the requested reporters, and return an exit code.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use golden_core::env::resolve;
use golden_core::http::HttpConfig;
use golden_core::result::{RequestResult, RunResult, Totals};
use golden_core::runner::{run_with_events, run_with_options, RequestEventHandler};

use crate::cli::{ReporterKind, RunArgs};
use crate::discovery::{
    discover, env_paths, expand_paths, file_label, missing_paths, report_no_collections,
};
use crate::exit::{code_for_result, FATAL};
use crate::filter::{prune_collection, retain_ids, Filter};
use crate::load::{load, Loaded};
use crate::reporter::{default_if_empty, json_stream, pretty, reporter_for};
use crate::state;

struct RunContext<'a> {
    args: &'a RunArgs,
    workspace: PathBuf,
    filter: Filter,
    cfg: HttpConfig,
    data: Vec<HashMap<String, String>>,
    only_failed: Option<HashMap<String, HashSet<String>>>,
    env_warned: std::cell::Cell<bool>,
}

/// Execute the run command. Returns the process exit code.
pub fn execute(args: &RunArgs, collections_override: &[String]) -> i32 {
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
    if let Some(failed) = &only_failed {
        files.retain(|file| failed.contains_key(&file_label(&workspace, file)));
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
        session: None,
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

    let context = RunContext {
        args,
        workspace,
        filter,
        cfg,
        data,
        only_failed,
        env_warned: std::cell::Cell::new(false),
    };

    // json-stream owns the whole output stream (NDJSON), so it cannot be
    // combined with other reporters writing to the same destination.
    let kinds = default_if_empty(&args.reporter);
    let streaming = kinds.contains(&ReporterKind::JsonStream);
    if streaming && kinds.len() > 1 {
        eprintln!("golden: --reporter json-stream cannot be combined with other reporters");
        return FATAL;
    }
    let outcome = if streaming {
        execute_stream(&context, &files)
    } else if kinds == [ReporterKind::Pretty] && args.output.is_none() {
        execute_pretty_live(&context, &files)
    } else {
        execute_collected(&context, &files)
    };
    match outcome {
        Ok(result) => {
            if result.totals.requests == 0 && context.filter.is_set() {
                warn_nothing_matched(args);
            }
            state::record_last_run(&context.workspace, &result);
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
        if !found && !context.env_warned.replace(true) {
            warn_env_not_found(&loaded.workspace, env_sel);
        }
    }

    let iterations = context.args.iterations;
    let mut result = match on_request {
        Some(cb) => run_with_events(
            &loaded.collection,
            &scopes,
            iterations,
            &context.cfg,
            None,
            &context.data,
            Some(cb),
        ),
        None => run_with_options(
            &loaded.collection,
            &scopes,
            iterations,
            &context.cfg,
            false,
            &context.data,
        ),
    };
    for collection in &mut result.collections {
        collection.file = Some(label.clone());
    }
    result
}

/// Overlay a selected .env (path or name) onto the resolved scopes.
/// A path that exists is read directly; a bare name resolves to
/// `<workspace>/.env.<name>`.
fn warn_env_not_found(workspace: &Path, selected: &str) {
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

fn apply_env_override(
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
            // File output: no color, all reporters concatenated.
            let mut file = File::create(path)?;
            for kind in kinds {
                reporter_for(kind).report(result, &mut file, false)?;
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
