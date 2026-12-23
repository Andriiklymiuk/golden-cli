//! Orchestration: depth-first item traversal x iterations.

use std::collections::HashMap;

use crate::env::VarScopes;
use crate::http::{send, HttpConfig};
use crate::model::{Collection, Item, Request};
use crate::result::*;
use crate::sandbox::{JsEngine, RequestView, ResponseView, RquickJsEngine};

/// Join a script's `exec` lines for an event listener, if present.
fn script_for(item: &Item, listen: &str) -> Option<String> {
    item.event
        .iter()
        .find(|e| e.listen == listen)
        .map(|e| e.script.exec.join("\n"))
}

/// One runnable request plus the ordered script chains that wrap it: `pre` runs
/// collection → folders(outer→inner) → request before the send; `post` runs
/// request → folders(inner→outer) → collection after (Newman bubbling order).
struct RunUnit<'a> {
    item: &'a Item,
    request: &'a Request,
    pre: Vec<String>,
    post: Vec<String>,
    path: Vec<usize>,
    folders: Vec<String>,
    auth: Option<&'a serde_json::Value>,
}

/// `typed` holds the JSON of objects and arrays a script stored, so `get` returns them whole.
#[derive(Default)]
struct LiveVars {
    text: HashMap<String, String>,
    typed: HashMap<String, String>,
}

struct Step<'a> {
    unit: &'a RunUnit<'a>,
    collection_name: &'a str,
    pre: &'a [String],
    post: &'a [String],
    iteration: u32,
    iteration_count: u32,
    data_row: &'a HashMap<String, String>,
}

impl Step<'_> {
    fn script_view(&self, request: &Request, live: &LiveVars, cfg: &HttpConfig) -> RequestView {
        let mut view = RequestView::from_request(request, &live.text);
        view.name = self.unit.item.name.clone();
        view.iteration = self.iteration;
        view.iteration_count = self.iteration_count;
        view.data = self.data_row.clone();
        view.typed_vars = live.typed.clone();
        view.cookies = cfg.cookies_for(&view.url);
        view.location = std::iter::once(self.collection_name.to_string())
            .chain(self.unit.folders.iter().cloned())
            .chain(std::iter::once(view.name.clone()))
            .collect();
        view
    }

    fn finish(
        &self,
        mut result: RequestResult,
        request: &Request,
        vars: &HashMap<String, String>,
        sent_headers: &[(String, String)],
        response: Option<&crate::http::HttpResponse>,
        cfg: &HttpConfig,
    ) -> RequestResult {
        let item = self.unit.item;
        result.path = self.unit.folders.clone();
        result.line = item.source.as_ref().and_then(|source| source.line);
        result.id = match &item.source {
            Some(source) => source.address.clone(),
            None => self
                .unit
                .folders
                .iter()
                .chain(std::iter::once(&item.name))
                .cloned()
                .collect::<Vec<_>>()
                .join("/"),
        };
        if let (Some(snapshots), Some(response)) = (&cfg.snapshots, response) {
            // Rows of a data file get different responses, so each row has its own snapshot.
            let key = if self.iteration > 1 && !self.data_row.is_empty() {
                format!("{} [row {}]", result.id, self.iteration)
            } else {
                result.id.clone()
            };
            let content_type = response
                .headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
                .map(|(_, value)| value.as_str());
            let (assertion, outcome) = snapshots.check(
                &key,
                &crate::snapshot::Received {
                    status: response.status,
                    content_type,
                    body: &response.body,
                },
            );
            result.assertions.push(assertion);
            result.snapshot = Some(outcome);
        }
        if !result.passed() {
            result.failure = Some(crate::failure::describe(&crate::failure::FailureContext {
                request,
                vars,
                url: &result.url,
                sent_headers,
                response,
                error: result.error.as_deref(),
            }));
        }
        result
    }
}

/// Read a collection-level script. Postman stores the top-level `event` array in
/// the flattened `extra`, so parse it from there (no model/serialization change).
fn collection_script(coll: &Collection, listen: &str) -> Option<String> {
    let events: Vec<crate::model::Event> =
        serde_json::from_value(coll.extra.get("event")?.clone()).ok()?;
    events
        .iter()
        .find(|e| e.listen == listen)
        .map(|e| e.script.exec.join("\n"))
}

/// Depth-first: build a `RunUnit` per leaf request, threading folder prerequest/
/// test scripts down the tree. `folder_pre`/`folder_test` accumulate outer→inner;
/// folder tests are reversed at the leaf so they bubble inner→outer.
fn collect_units<'a>(
    items: &'a [Item],
    folder_pre: &[String],
    folder_test: &[String],
    prefix: &[usize],
    folders: &[String],
    inherited_auth: Option<&'a serde_json::Value>,
    out: &mut Vec<RunUnit<'a>>,
) {
    for (idx, item) in items.iter().enumerate() {
        let mut path = prefix.to_vec();
        path.push(idx);
        if let Some(children) = &item.item {
            let mut fp = folder_pre.to_vec();
            if let Some(s) = script_for(item, "prerequest") {
                fp.push(s);
            }
            let mut ft = folder_test.to_vec();
            if let Some(s) = script_for(item, "test") {
                ft.push(s);
            }
            let auth = crate::auth::resolve(item.extra.get("auth"), inherited_auth);
            let mut inner_folders = folders.to_vec();
            inner_folders.push(item.name.clone());
            collect_units(children, &fp, &ft, &path, &inner_folders, auth, out);
        } else if let Some(request) = &item.request {
            let mut pre = folder_pre.to_vec();
            if let Some(s) = script_for(item, "prerequest") {
                pre.push(s);
            }
            let mut post = Vec::new();
            if let Some(s) = script_for(item, "test") {
                post.push(s);
            }
            post.extend(folder_test.iter().rev().cloned());
            out.push(RunUnit {
                item,
                request,
                pre,
                post,
                path,
                folders: folders.to_vec(),
                auth: crate::auth::resolve(request.auth.as_ref(), inherited_auth),
            });
        }
    }
}

/// Run a collection (collection-run precedence: all pm.* scopes fold into one
/// active variable map; later writes win, Postman-runtime style).
pub fn run(coll: &Collection, scopes: &VarScopes, iterations: u32, cfg: &HttpConfig) -> RunResult {
    run_with_bail(coll, scopes, iterations, cfg, false)
}

/// As `run`, but `bail` stops the run after the first failed assertion.
pub fn run_with_bail(
    coll: &Collection,
    scopes: &VarScopes,
    iterations: u32,
    cfg: &HttpConfig,
    bail: bool,
) -> RunResult {
    run_with_options(coll, scopes, iterations, cfg, bail, &[])
}

/// As `run_with_bail`, plus a data set for data-driven runs. When `data` is
/// non-empty it drives the iteration count (one row per iteration) and each row
/// overlays the variable set (data wins over env/collection) and feeds
/// `pm.iterationData` for that iteration.
pub fn run_with_options(
    coll: &Collection,
    scopes: &VarScopes,
    iterations: u32,
    cfg: &HttpConfig,
    bail: bool,
    data: &[HashMap<String, String>],
) -> RunResult {
    run_inner(coll, scopes, iterations, cfg, bail, data, None, None)
}

/// As `run`, but a cooperative `cancel` flag (checked between requests) stops the run.
pub fn run_with_cancel(
    coll: &Collection,
    scopes: &VarScopes,
    iterations: u32,
    cfg: &HttpConfig,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
) -> RunResult {
    run_inner(
        coll,
        scopes,
        iterations,
        cfg,
        false,
        &[],
        cancel.as_deref(),
        None,
    )
}

/// As `run_with_cancel`, plus a streaming `progress` callback invoked with the
/// cumulative completed-request count after EACH request finishes, letting a
/// long collection run report per-request progress as it goes.
pub fn run_with_progress(
    coll: &Collection,
    scopes: &VarScopes,
    iterations: u32,
    cfg: &HttpConfig,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    progress: Option<&mut dyn FnMut(usize)>,
) -> RunResult {
    match progress {
        Some(p) => {
            let mut on_request =
                |_rr: &RequestResult, _iteration: u32, completed: usize| p(completed);
            run_inner(
                coll,
                scopes,
                iterations,
                cfg,
                false,
                &[],
                cancel.as_deref(),
                Some(&mut on_request),
            )
        }
        None => run_inner(
            coll,
            scopes,
            iterations,
            cfg,
            false,
            &[],
            cancel.as_deref(),
            None,
        ),
    }
}

/// Per-request event callback: receives the finished `RequestResult`, the
/// 1-based iteration index, and the cumulative completed-request count.
pub type RequestEventHandler<'a> = &'a mut dyn FnMut(&RequestResult, u32, usize);

/// As `run_with_cancel`, plus a per-request event callback invoked with the
/// full `RequestResult`, the 1-based iteration index, and the cumulative
/// completed-request count right after EACH request finishes, letting a
/// consumer stream live results as the run progresses. `data`, as in
/// `run_with_options`, drives data-driven runs.
pub fn run_with_events(
    coll: &Collection,
    scopes: &VarScopes,
    iterations: u32,
    cfg: &HttpConfig,
    cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    data: &[HashMap<String, String>],
    on_request: Option<RequestEventHandler<'_>>,
) -> RunResult {
    run_inner(
        coll,
        scopes,
        iterations,
        cfg,
        false,
        data,
        cancel.as_deref(),
        on_request,
    )
}

/// The shared run loop behind `run`/`run_with_bail`/`run_with_options`/
/// `run_with_cancel`/`run_with_progress`/`run_with_events`. `cancel`, when
/// present, is checked between requests so an in-flight run can stop
/// cooperatively. `on_request`, when present, is called with the finished
/// `RequestResult`, the 1-based iteration index, and the cumulative
/// completed-request count after each request finishes.
#[allow(clippy::too_many_arguments)]
fn run_inner(
    coll: &Collection,
    scopes: &VarScopes,
    iterations: u32,
    cfg: &HttpConfig,
    bail: bool,
    data: &[HashMap<String, String>],
    cancel: Option<&std::sync::atomic::AtomicBool>,
    mut on_request: Option<RequestEventHandler<'_>>,
) -> RunResult {
    let cfg = &cfg.in_session();
    let engine = RquickJsEngine::new();
    let mut collection_result = CollectionResult {
        file: None,
        name: coll.info.name.clone(),
        iterations: Vec::new(),
        stats: Vec::new(),
    };
    let mut totals = Totals::default();
    // request name -> list of times across iterations (for stats)
    let mut times: Vec<(String, Vec<u128>)> = Vec::new();

    // Collection-level scripts + the per-request pre/post chains are stable across
    // iterations, so resolve them once.
    let coll_pre = collection_script(coll, "prerequest");
    let coll_test = collection_script(coll, "test");
    let mut units: Vec<RunUnit> = Vec::new();
    collect_units(
        &coll.item,
        &[],
        &[],
        &[],
        &[],
        crate::auth::resolve(coll.extra.get("auth"), None),
        &mut units,
    );

    // Data rows drive the iteration count when present (Postman behaviour).
    let iters = if data.is_empty() {
        iterations.max(1)
    } else {
        data.len() as u32
    };

    for i in 0..iters {
        let mut iter = Iteration {
            index: i + 1,
            requests: Vec::new(),
        };
        let mut live = LiveVars {
            text: scopes.as_map().clone(),
            typed: HashMap::new(),
        };
        let empty_row = HashMap::new();
        let data_row = data.get(i as usize).unwrap_or(&empty_row);
        for (k, v) in data_row {
            live.text.insert(k.clone(), v.clone());
        }

        // Cursor (not a plain for-loop) so setNextRequest can jump/stop. The step
        // cap is a runaway guard against a script that loops setNextRequest forever.
        let mut idx = 0usize;
        let mut steps = 0usize;
        let max_steps = units.len().saturating_mul(4) + 8;
        while idx < units.len() {
            if let Some(c) = cancel {
                if c.load(std::sync::atomic::Ordering::SeqCst) {
                    break;
                }
            }
            steps += 1;
            if steps > max_steps {
                break;
            }
            let unit = &units[idx];
            let mut pre = Vec::new();
            if let Some(s) = &coll_pre {
                pre.push(s.clone());
            }
            pre.extend(unit.pre.iter().cloned());
            let mut post = unit.post.clone();
            if let Some(s) = &coll_test {
                post.push(s.clone());
            }
            let step = Step {
                unit,
                collection_name: &coll.info.name,
                pre: &pre,
                post: &post,
                iteration: i,
                iteration_count: iters,
                data_row,
            };
            let (rr, next, _resp, _sent) = run_one(&engine, &step, &mut live, cfg);
            totals.requests += 1;
            if let Some(cb) = on_request.as_deref_mut() {
                cb(&rr, iter.index, totals.requests);
            }
            if rr.request_failed() {
                totals.failed_requests += 1;
            }
            totals.assertions += rr.assertions.len();
            totals.failed_assertions += rr.assertions.iter().filter(|a| !a.passed).count();
            totals.total_ms += rr.time_ms;
            push_time(&mut times, &unit.item.name, rr.time_ms);
            let bailed = bail && rr.assertions.iter().any(|a| !a.passed);
            iter.requests.push(rr);
            if bailed {
                collection_result.iterations.push(iter);
                return RunResult {
                    collections: vec![collection_result],
                    totals,
                };
            }
            match next {
                Some(None) => break,
                Some(Some(target)) => {
                    idx = units
                        .iter()
                        .position(|u| u.item.name == target)
                        .unwrap_or(idx + 1);
                }
                None => idx += 1,
            }
        }
        collection_result.iterations.push(iter);
    }

    if iters > 1 {
        collection_result.stats = times
            .into_iter()
            .map(|(name, ts)| {
                let sum: u128 = ts.iter().sum();
                let avg = sum as f64 / ts.len() as f64;
                RequestStats {
                    name,
                    avg_ms: avg,
                    min_ms: *ts.iter().min().unwrap_or(&0),
                    max_ms: *ts.iter().max().unwrap_or(&0),
                }
            })
            .collect();
    }

    RunResult {
        collections: vec![collection_result],
        totals,
    }
}

/// Response + result for a single request executed through the script pipeline.
#[derive(Debug)]
pub struct SingleOutcome {
    pub response: Option<crate::http::HttpResponse>,
    pub result: RequestResult,
    /// Headers as sent: after the scripts ran and the auth block was applied.
    pub sent_headers: Vec<(String, String)>,
}

/// The request at `target_path` with its inherited auth applied (no scripts run).
pub fn authed_request(
    coll: &Collection,
    target_path: &[usize],
    vars: &HashMap<String, String>,
) -> Option<Request> {
    let mut units: Vec<RunUnit> = Vec::new();
    collect_units(
        &coll.item,
        &[],
        &[],
        &[],
        &[],
        crate::auth::resolve(coll.extra.get("auth"), None),
        &mut units,
    );
    let unit = units.iter().find(|u| u.path == target_path)?;
    Some(crate::auth::apply(unit.request, unit.auth, vars))
}

/// Run exactly one leaf request, located by its index `target_path` within the
/// collection's item tree, including the collection + ancestor folder prerequest/
/// test scripts. Mirrors a batch run for that single request.
pub fn run_single(
    coll: &Collection,
    target_path: &[usize],
    scopes: &VarScopes,
    cfg: &HttpConfig,
) -> SingleOutcome {
    let cfg = &cfg.in_session();
    let engine = RquickJsEngine::new();
    let coll_pre = collection_script(coll, "prerequest");
    let coll_test = collection_script(coll, "test");
    let mut units: Vec<RunUnit> = Vec::new();
    collect_units(
        &coll.item,
        &[],
        &[],
        &[],
        &[],
        crate::auth::resolve(coll.extra.get("auth"), None),
        &mut units,
    );

    let Some(unit) = units.iter().find(|u| u.path == target_path) else {
        return SingleOutcome {
            response: None,
            result: RequestResult {
                skipped: false,
                logs: Vec::new(),
                name: String::new(),
                method: String::new(),
                url: String::new(),
                status: None,
                time_ms: 0,
                assertions: Vec::new(),
                error: Some("request not found".into()),
                ..Default::default()
            },
            sent_headers: Vec::new(),
        };
    };

    let mut live = LiveVars {
        text: scopes.as_map().clone(),
        typed: HashMap::new(),
    };
    let mut pre = Vec::new();
    if let Some(s) = &coll_pre {
        pre.push(s.clone());
    }
    pre.extend(unit.pre.iter().cloned());
    let mut post = unit.post.clone();
    if let Some(s) = &coll_test {
        post.push(s.clone());
    }

    let empty_row = HashMap::new();
    let step = Step {
        unit,
        collection_name: &coll.info.name,
        pre: &pre,
        post: &post,
        iteration: 0,
        iteration_count: 1,
        data_row: &empty_row,
    };
    let (result, _next, response, sent_headers) = run_one(&engine, &step, &mut live, cfg);
    SingleOutcome {
        response,
        result,
        sent_headers,
    }
}

type StepOutcome = (
    RequestResult,
    Option<Option<String>>,
    Option<crate::http::HttpResponse>,
    Vec<(String, String)>,
);

fn run_one(
    engine: &RquickJsEngine,
    step: &Step<'_>,
    live: &mut LiveVars,
    cfg: &HttpConfig,
) -> StepOutcome {
    let name = step.unit.item.name.clone();
    let mut next_request = None;
    let mut reshaped: Option<Request> = None;
    let mut skipped = false;

    let mut assertions = Vec::new();
    let mut logs: Vec<String> = Vec::new();
    for src in step.pre {
        let current = reshaped.as_ref().unwrap_or(step.unit.request);
        let view = step.script_view(current, live, cfg);
        let outcome = engine.run_script(src, &live.text, &view, None, cfg);
        apply_mutations(live, &outcome.mutations);
        logs.extend(outcome.logs.iter().cloned());
        assertions.extend(outcome.assertions);
        if outcome.next_request.is_some() {
            next_request = outcome.next_request;
        }
        skipped |= outcome.skip_request;
        if let Some(err) = &outcome.error {
            let rr = RequestResult {
                skipped: false,
                logs: logs.clone(),
                name,
                method: current.method.clone(),
                url: crate::subst::substitute(&current.url.effective(), &live.text),
                status: None,
                time_ms: 0,
                assertions,
                error: Some(format!("pre-request script error: {err}")),
                ..Default::default()
            };
            let rr = step.finish(rr, current, &live.text, &[], None, cfg);
            return (rr, next_request, None, Vec::new());
        }
        if let Some(patch) = &outcome.request_patch {
            let mut changed = current.clone();
            patch.apply(&mut changed);
            reshaped = Some(changed);
        }
    }

    let prepared = reshaped.as_ref().unwrap_or(step.unit.request);
    let authed = crate::auth::apply(prepared, step.unit.auth, &live.text);
    let request = &authed;
    let url = crate::subst::substitute(&request.url.effective(), &live.text);
    if skipped {
        let rr = RequestResult {
            skipped: true,
            logs,
            name,
            method: request.method.clone(),
            url,
            status: None,
            time_ms: 0,
            assertions,
            error: None,
            ..Default::default()
        };
        let rr = step.finish(rr, request, &live.text, &[], None, cfg);
        return (rr, next_request, None, Vec::new());
    }
    let sent_headers: Vec<(String, String)> = request
        .header
        .iter()
        .filter(|h| !h.disabled)
        .map(|h| {
            (
                crate::subst::substitute(&h.key, &live.text),
                crate::subst::substitute(&h.value, &live.text),
            )
        })
        .collect();
    let sending = std::time::Instant::now();
    let sent = send(request, &live.text, cfg);
    let elapsed = sending.elapsed();
    let resp = match sent {
        Ok(r) => r,
        Err(e) => {
            let rr = RequestResult {
                skipped: false,
                logs: logs.clone(),
                name,
                method: request.method.clone(),
                url,
                status: None,
                time_ms: 0,
                assertions: Vec::new(),
                error: Some(e),
                ..Default::default()
            };
            let rr = step.finish(rr, request, &live.text, &sent_headers, None, cfg);
            return (rr, next_request, None, sent_headers);
        }
    };

    let mut script_error = None;
    for src in step.post {
        let view = step.script_view(request, live, cfg);
        let response = ResponseView {
            code: resp.status,
            status_text: crate::http::reason_phrase(resp.status).to_string(),
            headers: resp.headers.clone(),
            body: String::from_utf8_lossy(&resp.body).to_string(),
            time_ms: resp.time_ms,
        };
        let outcome = engine.run_script(src, &live.text, &view, Some(&response), cfg);
        apply_mutations(live, &outcome.mutations);
        logs.extend(outcome.logs.iter().cloned());
        assertions.extend(outcome.assertions);
        if outcome.next_request.is_some() {
            next_request = outcome.next_request;
        }
        if script_error.is_none() {
            script_error = outcome.error.map(|e| format!("test script error: {e}"));
        }
    }

    let rr = RequestResult {
        skipped: false,
        logs,
        name,
        method: request.method.clone(),
        url,
        status: Some(resp.status),
        time_ms: resp.time_ms,
        assertions,
        error: script_error,
        elapsed,
        ..Default::default()
    };
    let rr = step.finish(rr, request, &live.text, &sent_headers, Some(&resp), cfg);
    (rr, next_request, Some(resp), sent_headers)
}

/// Apply scope mutations to the live variable set (chaining). All scopes fold
/// into the same active map for substitution; see precedence note (Task 11).
fn apply_mutations(live: &mut LiveVars, ops: &[crate::sandbox::ScopeOp]) {
    use crate::sandbox::ScopeOp;
    for op in ops {
        match op {
            ScopeOp::Set {
                key, value, json, ..
            } => {
                live.text.insert(key.clone(), value.clone());
                match json {
                    Some(json) => live.typed.insert(key.clone(), json.clone()),
                    None => live.typed.remove(key),
                };
            }
            ScopeOp::Unset { key, .. } => {
                live.text.remove(key);
                live.typed.remove(key);
            }
        }
    }
}

fn push_time(times: &mut Vec<(String, Vec<u128>)>, name: &str, ms: u128) {
    if let Some(entry) = times.iter_mut().find(|(n, _)| n == name) {
        entry.1.push(ms);
    } else {
        times.push((name.to_string(), vec![ms]));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::env::VarScopes;
    use crate::http::HttpConfig;
    use crate::model::Collection;
    use httpmock::prelude::*;

    fn login_then_profile(base: &str) -> Collection {
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "item": [
                {{ "name": "login", "request": {{ "method": "POST", "url": "{base}/login" }} }},
                {{ "name": "profile", "request": {{ "method": "GET", "url": "{base}/me" }} }}
              ]
            }}"#
        );
        serde_json::from_str(&json).unwrap()
    }

    fn session_server() -> (MockServer, usize) {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(POST).path("/login");
            then.status(200).header("set-cookie", "sid=abc123; Path=/");
        });
        let with_cookie = server.mock(|when, then| {
            when.method(GET).path("/me").header("cookie", "sid=abc123");
            then.status(200);
        });
        server.mock(|when, then| {
            when.method(GET).path("/me");
            then.status(401);
        });
        let id = with_cookie.id;
        (server, id)
    }

    #[test]
    fn cookie_from_one_request_reaches_the_next() {
        let (server, _) = session_server();
        let coll = login_then_profile(&server.base_url());
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        let requests = &result.collections[0].iterations[0].requests;
        assert_eq!(requests[1].status, Some(200), "session cookie was not sent");
    }

    #[test]
    fn cookies_stay_out_of_later_requests_when_switched_off() {
        let (server, _) = session_server();
        let coll = login_then_profile(&server.base_url());
        let cfg = HttpConfig {
            no_cookies: true,
            ..Default::default()
        };
        let result = run(&coll, &VarScopes::default(), 1, &cfg);
        let requests = &result.collections[0].iterations[0].requests;
        assert_eq!(requests[1].status, Some(401));
    }

    #[test]
    fn a_run_reuses_one_connection() {
        use std::io::{Read, Write};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let accepted = Arc::new(AtomicUsize::new(0));
        let counter = accepted.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                counter.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    let mut pending = Vec::new();
                    let mut chunk = [0u8; 1024];
                    loop {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => pending.extend_from_slice(&chunk[..n]),
                        }
                        while let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
                            pending.drain(..end + 4);
                            let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                            if stream.write_all(reply).is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });

        let items: Vec<String> = (0..6)
            .map(|i| {
                format!(
                    r#"{{ "name": "r{i}", "request": {{ "method": "GET", "url": "http://127.0.0.1:{port}/x" }} }}"#
                )
            })
            .collect();
        let json = format!(
            r#"{{ "info": {{ "name": "C" }}, "item": [{}] }}"#,
            items.join(",")
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        assert_eq!(result.totals.requests, 6);
        assert_eq!(result.totals.failed_requests, 0);
        assert_eq!(accepted.load(Ordering::SeqCst), 1, "connections opened");
    }

    #[test]
    fn runs_scripts_and_populates_assertions() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/users");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"[{"id":1}]"#);
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "item": [{{
                "name": "list",
                "request": {{ "method": "GET", "url": "{base}/users" }},
                "event": [{{
                  "listen": "test",
                  "script": {{ "exec": [
                    "pm.test('status 200', function () {{ pm.response.to.have.status(200); }});",
                    "pm.test('is array', function () {{ pm.expect(pm.response.json()).to.be.an('array'); }});",
                    "pm.test('FAILS', function () {{ pm.expect(1).to.equal(2); }});"
                  ] }}
                }}]
              }}]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());

        let rr = &result.collections[0].iterations[0].requests[0];
        assert_eq!(rr.assertions.len(), 3);
        assert_eq!(rr.assertions[0].name, "status 200");
        assert!(rr.assertions[0].passed);
        assert!(!rr.assertions[2].passed);
        assert_eq!(result.totals.assertions, 3);
        assert_eq!(result.totals.failed_assertions, 1);
    }

    #[test]
    fn auth_is_inherited_overridden_and_switched_off() {
        let server = MockServer::start();
        let bearer = server.mock(|when, then| {
            when.path("/bearer").header("authorization", "Bearer tok-1");
            then.status(200);
        });
        let basic = server.mock(|when, then| {
            when.path("/basic")
                .header("authorization", "Basic dXNlcjpwYXNz");
            then.status(200);
        });
        let open = server.mock(|when, then| {
            when.path("/open").matches(|req| {
                !req.headers
                    .clone()
                    .unwrap_or_default()
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            });
            then.status(200);
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "variable": [{{ "key": "tok", "value": "tok-1" }}],
              "auth": {{ "type": "bearer", "bearer": [{{ "key": "token", "value": "{{{{tok}}}}" }}] }},
              "item": [
                {{ "name": "inherits", "request": {{ "method": "GET", "url": "{base}/bearer",
                   "auth": {{ "type": "inherit" }} }} }},
                {{ "name": "folder",
                   "auth": {{ "type": "basic", "basic": [
                     {{ "key": "username", "value": "user" }}, {{ "key": "password", "value": "pass" }}] }},
                   "item": [
                     {{ "name": "basic", "request": {{ "method": "GET", "url": "{base}/basic" }} }},
                     {{ "name": "open", "request": {{ "method": "GET", "url": "{base}/open",
                        "auth": {{ "type": "noauth" }} }} }}
                   ] }}
              ]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let mut scopes = VarScopes::default();
        scopes.set("tok".into(), "tok-1".into());
        let result = run(&coll, &scopes, 1, &HttpConfig::default());
        assert_eq!(result.totals.failed_requests, 0, "{result:?}");
        bearer.assert();
        basic.assert();
        open.assert();
    }

    #[test]
    fn expected_error_status_with_passing_test_is_not_a_failed_request() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/missing");
            then.status(404);
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "item": [
                {{ "name": "tested", "request": {{ "method": "GET", "url": "{base}/missing" }},
                   "event": [{{ "listen": "test", "script": {{ "exec": [
                     "pm.test('is 404', function () {{ pm.response.to.have.status(404); }});" ] }} }}] }},
                {{ "name": "untested", "request": {{ "method": "GET", "url": "{base}/missing" }} }}
              ]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        assert_eq!(result.totals.failed_assertions, 0);
        assert_eq!(result.totals.failed_requests, 1);
        let requests = &result.collections[0].iterations[0].requests;
        assert!(!requests[0].request_failed());
        assert!(requests[1].request_failed());
    }

    #[test]
    fn sends_urlencoded_body_with_content_type() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(POST)
                .path("/token")
                .header("content-type", "application/x-www-form-urlencoded")
                .body("grant_type=client_credentials&scope=a+b%26c");
            then.status(200);
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "item": [{{ "name": "token", "request": {{ "method": "POST", "url": "{base}/token",
                "body": {{ "mode": "urlencoded", "urlencoded": [
                  {{ "key": "grant_type", "value": "client_credentials" }},
                  {{ "key": "scope", "value": "a b&c" }},
                  {{ "key": "off", "value": "x", "disabled": true }}
                ] }} }} }}]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        assert_eq!(result.totals.failed_requests, 0, "{result:?}");
        m.assert();
    }

    #[test]
    fn runs_collection_and_folder_scripts_around_request() {
        // collection-prereq sets a var, folder-prereq sets another, folder-test
        // asserts BOTH are visible (proving pre order ran), collection-test runs
        // too. The request itself has no scripts; before ancestor support these
        // assertions never ran (collect_items skipped folder/collection items).
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/echo");
            then.status(200).body("ok");
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "event": [{{ "listen": "prerequest", "script": {{ "exec": [
                "pm.environment.set('fromColl','C');" ] }} }},
              {{ "listen": "test", "script": {{ "exec": [
                "pm.test('collection test ran', function () {{ pm.expect(true).to.be.true; }});" ] }} }}],
              "item": [{{
                "name": "Folder",
                "event": [{{ "listen": "prerequest", "script": {{ "exec": [
                  "pm.environment.set('fromFolder','F');" ] }} }},
                {{ "listen": "test", "script": {{ "exec": [
                  "pm.test('folder saw coll+folder vars', function () {{ pm.expect(pm.environment.get('fromColl')).to.equal('C'); pm.expect(pm.environment.get('fromFolder')).to.equal('F'); }});" ] }} }}],
                "item": [{{
                  "name": "req",
                  "request": {{ "method": "GET", "url": "{base}/echo" }}
                }}]
              }}]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        let rr = &result.collections[0].iterations[0].requests[0];
        let names: Vec<&str> = rr.assertions.iter().map(|a| a.name.as_str()).collect();
        assert!(
            names.contains(&"folder saw coll+folder vars"),
            "folder test did not run: {names:?}"
        );
        assert!(
            names.contains(&"collection test ran"),
            "collection test did not run: {names:?}"
        );
        assert!(
            rr.assertions.iter().all(|a| a.passed),
            "an ancestor assertion failed"
        );
    }

    #[test]
    fn a_number_set_by_a_script_reads_back_as_text_and_an_object_stays_whole() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/a");
            then.status(200);
        });
        let coll: Collection = serde_json::from_str(&format!(
            r#"{{"info":{{"name":"C"}},"item":[
                {{"name":"store","request":{{"method":"GET","url":"{base}/a"}},
                  "event":[{{"listen":"test","script":{{"exec":[
                    "pm.collectionVariables.set('userId', 1);",
                    "pm.collectionVariables.set('user', {{ id: 1, tags: ['a'] }});",
                    "pm.test('same script', function () {{ pm.expect(pm.collectionVariables.get('userId')).to.equal('1'); }});"
                  ]}}}}]}},
                {{"name":"read","request":{{"method":"GET","url":"{base}/a"}},
                  "event":[{{"listen":"test","script":{{"exec":[
                    "pm.test('text', function () {{ pm.expect(pm.collectionVariables.get('userId')).to.equal('1'); }});",
                    "pm.test('whole', function () {{ pm.expect(pm.collectionVariables.get('user').tags).to.eql(['a']); }});"
                  ]}}}}]}}
            ]}}"#,
            base = server.base_url()
        ))
        .unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        assert_eq!(result.totals.assertions, 3);
        assert_eq!(result.totals.failed_assertions, 0, "{result:?}");
    }

    #[test]
    fn set_next_request_jumps_skipping_intermediate() {
        let server = MockServer::start();
        for p in ["/a", "/b", "/c"] {
            server.mock(|when, then| {
                when.path(p);
                then.status(200);
            });
        }
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"A","request":{{"method":"GET","url":"{b}/a"}},
               "event":[{{"listen":"test","script":{{"exec":["pm.execution.setNextRequest('C');"]}}}}]}},
              {{"name":"B","request":{{"method":"GET","url":"{b}/b"}}}},
              {{"name":"C","request":{{"method":"GET","url":"{b}/c"}}}}
            ]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        let names: Vec<&str> = result.collections[0].iterations[0]
            .requests
            .iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(names, vec!["A", "C"], "setNextRequest('C') should skip B");
    }

    #[test]
    fn data_drives_iterations_and_overlays_vars() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/e");
            then.status(200);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"variable":[{{"key":"x","value":"base"}}],"item":[
              {{"name":"R","request":{{"method":"GET","url":"{b}/e"}},
               "event":[{{"listen":"test","script":{{"exec":[
                 "pm.test('data feeds iterationData + overlays vars', function () {{ pm.expect(pm.variables.get('x')).to.equal(pm.iterationData.get('x')); pm.expect(pm.iterationData.get('x')).to.not.equal('base'); }});"
               ]}}}}]}}
            ]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let data = vec![
            std::collections::HashMap::from([("x".to_string(), "row0".to_string())]),
            std::collections::HashMap::from([("x".to_string(), "row1".to_string())]),
        ];
        let result = run_with_options(
            &coll,
            &VarScopes::default(),
            1,
            &HttpConfig::default(),
            false,
            &data,
        );
        assert_eq!(
            result.collections[0].iterations.len(),
            2,
            "data rows drive iteration count"
        );
        assert_eq!(result.totals.requests, 2);
        assert_eq!(
            result.totals.failed_assertions, 0,
            "data should overlay vars + feed iterationData"
        );
    }

    #[test]
    fn set_next_request_null_stops_run() {
        let server = MockServer::start();
        for p in ["/a", "/b"] {
            server.mock(|when, then| {
                when.path(p);
                then.status(200);
            });
        }
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"A","request":{{"method":"GET","url":"{b}/a"}},
               "event":[{{"listen":"test","script":{{"exec":["postman.setNextRequest(null);"]}}}}]}},
              {{"name":"B","request":{{"method":"GET","url":"{b}/b"}}}}
            ]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        assert_eq!(
            result.totals.requests, 1,
            "setNextRequest(null) should stop the run after A"
        );
    }

    #[test]
    fn bail_stops_after_first_failed_assertion() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/a");
            then.status(200);
        });
        let b = server.mock(|when, then| {
            when.path("/b");
            then.status(200);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"a","request":{{"method":"GET","url":"{base}/a"}},
               "event":[{{"listen":"test","script":{{"exec":[
                 "pm.test('FAIL', function () {{ pm.expect(1).to.equal(2); }});"]}}}}]}},
              {{"name":"b","request":{{"method":"GET","url":"{base}/b"}}}}
            ]}}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run_with_bail(
            &coll,
            &VarScopes::default(),
            1,
            &HttpConfig::default(),
            true,
        );
        // request "a" ran (and failed an assertion); "b" was NOT sent due to bail
        b.assert_hits(0);
        assert_eq!(result.totals.requests, 1);
        assert_eq!(result.totals.failed_assertions, 1);
    }

    #[test]
    fn no_bail_runs_all_requests() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/a");
            then.status(200);
        });
        let b = server.mock(|when, then| {
            when.path("/b");
            then.status(200);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"a","request":{{"method":"GET","url":"{base}/a"}},
               "event":[{{"listen":"test","script":{{"exec":[
                 "pm.test('FAIL', function () {{ pm.expect(1).to.equal(2); }});"]}}}}]}},
              {{"name":"b","request":{{"method":"GET","url":"{base}/b"}}}}
            ]}}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        b.assert_hits(1);
        assert_eq!(result.totals.requests, 2);
    }

    #[test]
    fn collection_run_later_writes_win_over_initial_scope() {
        let server = MockServer::start();
        let hit = server.mock(|when, then| {
            when.path("/v/override");
            then.status(200);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"setter","request":{{"method":"GET","url":"{base}/v/override"}},
               "event":[{{"listen":"prerequest","script":{{"exec":[
                 "pm.collectionVariables.set('slot', 'override');"]}}}}]}}
            ]}}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let mut scopes = VarScopes::default();
        scopes.set("slot".into(), "initial".into()); // initial value...
                                                     // URL uses {{slot}}; pre-request override must win (collection-run precedence)
        let coll = patch_url(coll, &format!("{}/v/{{{{slot}}}}", server.base_url()));
        let _ = run(&coll, &scopes, 1, &HttpConfig::default());
        hit.assert(); // hit /v/override, proving the pre-request write won
    }

    // small helper to set the first request's URL
    fn patch_url(mut coll: Collection, url: &str) -> Collection {
        if let Some(req) = coll.item[0].request.as_mut() {
            req.url = crate::model::Url::Raw(url.to_string());
        }
        coll
    }

    #[test]
    fn chains_variable_across_requests() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/first");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"id":42}"#);
        });
        let hit = server.mock(|when, then| {
            when.method(GET).path("/second/42");
            then.status(200);
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "Chain" }},
              "item": [
                {{
                  "name": "first",
                  "request": {{ "method": "GET", "url": "{base}/first" }},
                  "event": [{{ "listen": "test", "script": {{ "exec": [
                    "pm.collectionVariables.set('uid', pm.response.json().id.toString());"
                  ] }} }}]
                }},
                {{
                  "name": "second",
                  "request": {{ "method": "GET", "url": "{base}/second/{{{{uid}}}}" }},
                  "event": [{{ "listen": "test", "script": {{ "exec": [
                    "pm.test('chained', function () {{ pm.expect(pm.request.url).to.include('/second/42'); }});"
                  ] }} }}]
                }}
              ]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 1, &HttpConfig::default());
        hit.assert(); // /second/42 was actually hit -> {{uid}} resolved from request 1
        let second = &result.collections[0].iterations[0].requests[1];
        assert!(
            second.assertions.iter().all(|a| a.passed),
            "{:?}",
            second.assertions
        );
    }

    #[test]
    fn each_iteration_restarts_from_base_scopes() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/x");
            then.status(200).body(r#"{"n":1}"#);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[{{
                "name":"x","request":{{"method":"GET","url":"{base}/x"}},
                "event":[{{"listen":"test","script":{{"exec":[
                  "pm.test('base intact', function () {{ pm.expect(pm.collectionVariables.get('seed')).to.equal('s'); }});",
                  "pm.collectionVariables.set('seed', 'mutated');"
                ]}}}}]
            }}]}}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let mut scopes = VarScopes::default();
        scopes.set("seed".into(), "s".into());
        let result = run(&coll, &scopes, 2, &HttpConfig::default());
        // both iterations must see seed='s' at start (write-back does not leak across iterations)
        for it in &result.collections[0].iterations {
            assert!(
                it.requests[0].assertions[0].passed,
                "iter {} leaked",
                it.index
            );
        }
    }

    #[test]
    fn runs_collection_depth_first_and_counts() {
        let server = MockServer::start();
        let a = server.mock(|when, then| {
            when.path("/a");
            then.status(200);
        });
        let b = server.mock(|when, then| {
            when.path("/b");
            then.status(500);
        });

        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "item": [
                {{ "name": "first", "request": {{ "method": "GET", "url": "{base}/a" }} }},
                {{ "name": "grp", "item": [
                  {{ "name": "second", "request": {{ "method": "GET", "url": "{base}/b" }} }}
                ]}}
              ]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let scopes = VarScopes::default();

        let result = run(&coll, &scopes, 1, &HttpConfig::default());
        a.assert();
        b.assert();
        assert_eq!(result.totals.requests, 2);
        assert_eq!(result.totals.failed_requests, 1); // /b returned 500
        let reqs = &result.collections[0].iterations[0].requests;
        assert_eq!(reqs[0].name, "first");
        assert_eq!(reqs[0].status, Some(200));
        assert_eq!(reqs[1].name, "second");
        assert_eq!(reqs[1].status, Some(500));
    }

    #[test]
    fn computes_stats_when_iterations_gt_1() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/x");
            then.status(200);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[{{"name":"x","request":{{"method":"GET","url":"{}/x"}}}}]}}"#,
            server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let result = run(&coll, &VarScopes::default(), 3, &HttpConfig::default());
        assert_eq!(result.collections[0].iterations.len(), 3);
        assert_eq!(result.collections[0].stats.len(), 1);
        assert_eq!(result.collections[0].stats[0].name, "x");
    }

    #[test]
    fn run_single_returns_response_and_assertions() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/u");
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"ok":true}"#);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"a","request":{{"method":"GET","url":"{b}/u"}},
               "event":[{{"listen":"test","script":{{"exec":[
                 "pm.test('status 200', function () {{ pm.response.to.have.status(200); }});",
                 "pm.test('FAILS', function () {{ pm.expect(1).to.equal(2); }});"]}}}}]}}
            ]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let out = run_single(&coll, &[0], &VarScopes::default(), &HttpConfig::default());
        assert_eq!(out.response.as_ref().unwrap().status, 200);
        assert_eq!(out.result.assertions.len(), 2);
        assert!(out.result.assertions[0].passed);
        assert!(!out.result.assertions[1].passed);
    }

    #[test]
    fn run_single_wraps_nested_leaf_with_ancestor_scripts() {
        // collection-level prerequest+test, a folder with folder-level
        // prerequest+test, and a request nested under that folder. Targeting the
        // nested leaf by path &[0,0] must wrap it in BOTH the folder and collection
        // test scripts (proving ancestor chains apply), and actually hit the leaf.
        let server = MockServer::start();
        let hit = server.mock(|when, then| {
            when.method(GET).path("/nested");
            then.status(200).body("ok");
        });
        let json = format!(
            r#"{{
              "info": {{ "name": "C" }},
              "event": [
                {{ "listen": "prerequest", "script": {{ "exec": [
                  "pm.environment.set('fromColl','C');" ] }} }},
                {{ "listen": "test", "script": {{ "exec": [
                  "pm.test('collection test ran', function () {{ pm.expect(true).to.be.true; }});" ] }} }}],
              "item": [{{
                "name": "Folder",
                "event": [
                  {{ "listen": "prerequest", "script": {{ "exec": [
                    "pm.environment.set('fromFolder','F');" ] }} }},
                  {{ "listen": "test", "script": {{ "exec": [
                    "pm.test('folder saw coll+folder vars', function () {{ pm.expect(pm.environment.get('fromColl')).to.equal('C'); pm.expect(pm.environment.get('fromFolder')).to.equal('F'); }});" ] }} }}],
                "item": [{{
                  "name": "req",
                  "request": {{ "method": "GET", "url": "{base}/nested" }}
                }}]
              }}]
            }}"#,
            base = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        // Nested leaf path: collection item 0 (Folder) -> child 0 (req).
        let out = run_single(
            &coll,
            &[0, 0],
            &VarScopes::default(),
            &HttpConfig::default(),
        );
        hit.assert(); // the leaf endpoint was actually hit
        assert_eq!(out.response.as_ref().unwrap().status, 200);
        let names: Vec<&str> = out
            .result
            .assertions
            .iter()
            .map(|a| a.name.as_str())
            .collect();
        assert!(
            names.contains(&"folder saw coll+folder vars"),
            "folder test did not wrap the nested leaf: {names:?}"
        );
        assert!(
            names.contains(&"collection test ran"),
            "collection test did not wrap the nested leaf: {names:?}"
        );
        assert!(
            out.result.assertions.iter().all(|a| a.passed),
            "an ancestor assertion failed: {:?}",
            out.result.assertions
        );
    }

    #[test]
    fn run_single_reports_connection_error_with_no_response() {
        let coll: Collection = serde_json::from_str(
            r#"{"info":{"name":"C"},"item":[
               {"name":"a","request":{"method":"GET","url":"http://127.0.0.1:1/x"}}]}"#,
        )
        .unwrap();
        let out = run_single(&coll, &[0], &VarScopes::default(), &HttpConfig::default());
        assert!(out.response.is_none());
        assert!(out.result.error.is_some());
    }

    #[test]
    fn run_with_cancel_stops_when_flag_preset() {
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        let server = MockServer::start();
        server.mock(|when, then| {
            when.path("/a");
            then.status(200);
        });
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"a","request":{{"method":"GET","url":"{b}/a"}}}},
              {{"name":"b","request":{{"method":"GET","url":"{b}/a"}}}}]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let cancel = Arc::new(AtomicBool::new(true)); // already cancelled
        let result = run_with_cancel(
            &coll,
            &VarScopes::default(),
            1,
            &HttpConfig::default(),
            Some(cancel),
        );
        assert_eq!(
            result.totals.requests, 0,
            "cancelled before first request runs"
        );
    }

    #[test]
    fn run_with_progress_invokes_callback_once_per_request() {
        let server = MockServer::start();
        for p in ["/a", "/b", "/c"] {
            server.mock(|when, then| {
                when.path(p);
                then.status(200);
            });
        }
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"a","request":{{"method":"GET","url":"{b}/a"}}}},
              {{"name":"b","request":{{"method":"GET","url":"{b}/b"}}}},
              {{"name":"c","request":{{"method":"GET","url":"{b}/c"}}}}]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let mut counts: Vec<usize> = Vec::new();
        let mut cb = |done: usize| counts.push(done);
        let result = run_with_progress(
            &coll,
            &VarScopes::default(),
            1,
            &HttpConfig::default(),
            None,
            Some(&mut cb),
        );
        // one callback per request, with strictly increasing cumulative counts.
        assert_eq!(result.totals.requests, 3);
        assert_eq!(counts, vec![1, 2, 3]);
    }

    #[test]
    fn run_with_events_reports_result_iteration_and_count_per_request() {
        let server = MockServer::start();
        for p in ["/a", "/b"] {
            server.mock(|when, then| {
                when.path(p);
                then.status(200);
            });
        }
        let json = format!(
            r#"{{"info":{{"name":"C"}},"item":[
              {{"name":"a","request":{{"method":"GET","url":"{b}/a"}}}},
              {{"name":"b","request":{{"method":"GET","url":"{b}/b"}}}}]}}"#,
            b = server.base_url()
        );
        let coll: Collection = serde_json::from_str(&json).unwrap();
        let mut events: Vec<(String, Option<u16>, u32, usize)> = Vec::new();
        let mut cb = |rr: &RequestResult, iteration: u32, completed: usize| {
            events.push((rr.name.clone(), rr.status, iteration, completed));
        };
        let result = run_with_events(
            &coll,
            &VarScopes::default(),
            2,
            &HttpConfig::default(),
            None,
            &[],
            Some(&mut cb),
        );
        // one event per request, carrying the full result, the 1-based
        // iteration index, and the cumulative completed count.
        assert_eq!(result.totals.requests, 4);
        assert_eq!(
            events,
            vec![
                ("a".to_string(), Some(200), 1, 1),
                ("b".to_string(), Some(200), 1, 2),
                ("a".to_string(), Some(200), 2, 3),
                ("b".to_string(), Some(200), 2, 4),
            ]
        );
    }
}
