//! `golden load`: many users run the collections at once; report throughput and latency.

use std::collections::{BTreeMap, HashMap};
use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use golden_core::env::{resolve, VarScopes};
use golden_core::http::HttpConfig;
use golden_core::model::{Collection, Item};
use golden_core::result::RequestResult;
use golden_core::runner::run_with_events;
use serde_json::json;

use crate::cli::{LoadArgs, LoadReporterKind};
use crate::commands::run::{apply_env_override, warn_env_not_found};
use crate::discovery::{discover, env_paths, expand_paths, report_no_collections};
use crate::exit::FATAL;
use crate::filter::{prune_collection, Filter};
use crate::load::load;

const DEFAULT_TIMEOUT_MS: u64 = 30_000;
const NAMES_IN_PLAN: usize = 6;

pub fn execute(args: &LoadArgs, collections_override: &[String]) -> i32 {
    match prepare(args, collections_override) {
        Ok(plan) => run(args, plan),
        Err(message) => {
            if !message.is_empty() {
                eprintln!("golden load: {message}");
            }
            FATAL
        }
    }
}

struct Plan {
    duration: Duration,
    ramp_up: Duration,
    passes: Vec<Pass>,
    rows: Vec<Row>,
    hosts: Vec<String>,
}

/// One collection file, run once from top to bottom.
struct Pass {
    collection: Collection,
    scopes: VarScopes,
    row_of: HashMap<String, usize>,
}

struct Row {
    id: String,
    name: String,
    method: String,
}

fn prepare(args: &LoadArgs, collections_override: &[String]) -> Result<Plan, String> {
    let duration =
        parse_duration(&args.duration).ok_or_else(|| bad_time("--duration", &args.duration))?;
    let ramp_up = match &args.ramp_up {
        Some(text) => parse_duration(text).ok_or_else(|| bad_time("--ramp-up", text))?,
        None => Duration::ZERO,
    };
    let workspace = std::env::current_dir().map_err(|e| format!("cannot read current dir: {e}"))?;
    let files = if args.paths.is_empty() {
        discover(&workspace, collections_override, env_paths())
    } else {
        expand_paths(&workspace, &args.paths)
    };
    if files.is_empty() {
        report_no_collections(&workspace, &args.paths);
        return Err(String::new());
    }
    let filter = Filter::new(args.filter.as_deref())
        .map_err(|e| format!("invalid --filter glob: {e}"))?
        .with_methods(&args.method);

    let mut passes = Vec::new();
    let mut rows = Vec::new();
    let mut hosts: Vec<String> = Vec::new();
    let mut env_missing = false;
    for file in &files {
        let mut loaded = load(file)?;
        prune_collection(&mut loaded.collection, &filter);
        let mut scopes = resolve(
            &loaded.workspace,
            &loaded.collections_root,
            &loaded.collection.variable,
        );
        if let Some(selected) = args.env.as_deref() {
            if !apply_env_override(&loaded.workspace, selected, &mut scopes) && !env_missing {
                env_missing = true;
                warn_env_not_found(&loaded.workspace, selected);
            }
        }
        let mut row_of = HashMap::new();
        for_each_request(&loaded.collection.item, &mut |item| {
            let Some(request) = &item.request else {
                return;
            };
            let id = item
                .source
                .as_ref()
                .map_or_else(|| item.name.clone(), |source| source.address.clone());
            let url = golden_core::subst::substitute(&request.url.effective(), scopes.as_map());
            if let Some(host) = host_of(&url) {
                if !hosts.contains(&host) {
                    hosts.push(host);
                }
            }
            row_of.insert(id.clone(), rows.len());
            rows.push(Row {
                id,
                name: item.name.clone(),
                method: request.method.clone(),
            });
        });
        if !row_of.is_empty() {
            passes.push(Pass {
                collection: loaded.collection,
                scopes,
                row_of,
            });
        }
    }
    if rows.is_empty() {
        return Err(
            "no request to send. Check --filter and --method, or run `golden list`.".into(),
        );
    }

    let not_allowed: Vec<&String> = hosts
        .iter()
        .filter(|host| !is_local(host) && !names_host(&args.target, host))
        .collect();
    if !not_allowed.is_empty() {
        let flags: Vec<String> = not_allowed
            .iter()
            .map(|host| format!("--target {host}"))
            .collect();
        let names: Vec<&str> = not_allowed.iter().map(|host| host.as_str()).collect();
        return Err(format!(
            "this would send load to {}, which {} not this machine or a private network. Nothing was sent. If that is what you want, say so: {}",
            names.join(", "),
            if names.len() == 1 { "is" } else { "are" },
            flags.join(" ")
        ));
    }
    Ok(Plan {
        duration,
        ramp_up,
        passes,
        rows,
        hosts,
    })
}

fn bad_time(flag: &str, given: &str) -> String {
    format!("{flag} '{given}' is not a time. Write it like 30s, 2m or 500ms.")
}

fn for_each_request(items: &[Item], visit: &mut dyn FnMut(&Item)) {
    for item in items {
        match &item.item {
            Some(children) => for_each_request(children, visit),
            None => visit(item),
        }
    }
}

fn parse_duration(text: &str) -> Option<Duration> {
    let text = text.trim();
    let (number, unit) = match text.find(|c: char| !c.is_ascii_digit() && c != '.') {
        Some(split) => text.split_at(split),
        None => (text, "s"),
    };
    let amount: f64 = number.parse().ok()?;
    let seconds = match unit.trim() {
        "ms" => amount / 1000.0,
        "s" => amount,
        "m" => amount * 60.0,
        "h" => amount * 3600.0,
        _ => return None,
    };
    (seconds > 0.0 && seconds.is_finite()).then(|| Duration::from_secs_f64(seconds))
}

fn show_duration(duration: Duration) -> String {
    let millis = duration.as_millis();
    if millis < 1000 || !millis.is_multiple_of(1000) {
        format!("{millis}ms")
    } else if millis.is_multiple_of(60_000) {
        format!("{}m", millis / 60_000)
    } else {
        format!("{}s", millis / 1000)
    }
}

/// `None` for a URL whose host is still a `{{variable}}`: it cannot be sent anywhere.
fn host_of(url: &str) -> Option<String> {
    if url.contains("{{") {
        return None;
    }
    let with_scheme = if url.contains("://") {
        url.to_string()
    } else {
        format!("http://{url}")
    };
    let parsed = reqwest::Url::parse(&with_scheme).ok()?;
    let host = parsed.host_str()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase(),
    )
}

/// This machine, a private or link-local address, or a name that only resolves inside a network.
fn is_local(host: &str) -> bool {
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return match address {
            std::net::IpAddr::V4(v4) => {
                v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
            }
            std::net::IpAddr::V6(v6) => {
                let first = v6.segments()[0];
                v6.is_loopback()
                    || v6.is_unspecified()
                    || first & 0xfe00 == 0xfc00
                    || first & 0xffc0 == 0xfe80
            }
        };
    }
    host == "localhost"
        || !host.contains('.')
        || [".localhost", ".local", ".test", ".internal"]
            .iter()
            .any(|suffix| host.ends_with(suffix))
}

fn names_host(targets: &[String], host: &str) -> bool {
    targets
        .iter()
        .any(|target| host_of(target).as_deref() == Some(host))
}

/// What one user saw for one request.
#[derive(Default, Clone)]
struct Tally {
    latencies_us: Vec<u32>,
    count: u64,
    failed: u64,
    failed_checks: u64,
    statuses: BTreeMap<u16, u64>,
}

impl Tally {
    fn record(&mut self, result: &RequestResult) {
        self.count += 1;
        if !result.passed() {
            self.failed += 1;
        }
        self.failed_checks += result
            .assertions
            .iter()
            .filter(|a| !a.passed && !a.skipped)
            .count() as u64;
        if let Some(status) = result.status {
            *self.statuses.entry(status).or_insert(0) += 1;
            self.latencies_us
                .push(u32::try_from(result.elapsed.as_micros()).unwrap_or(u32::MAX));
        }
    }

    fn absorb(&mut self, other: &Tally) {
        self.latencies_us.extend_from_slice(&other.latencies_us);
        self.count += other.count;
        self.failed += other.failed;
        self.failed_checks += other.failed_checks;
        for (status, count) in &other.statuses {
            *self.statuses.entry(*status).or_insert(0) += count;
        }
    }
}

struct Live {
    requests: AtomicU64,
    failed: AtomicU64,
}

fn run(args: &LoadArgs, plan: Plan) -> i32 {
    let users = args.users as usize;
    announce(args, &plan);

    let cfg = HttpConfig {
        insecure: args.insecure,
        timeout_ms: Some(args.timeout.unwrap_or(DEFAULT_TIMEOUT_MS)),
        no_cookies: args.no_cookies,
        retries: args.retry,
        connect_timeout_ms: args.connect_timeout,
        ..HttpConfig::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    let interrupted = Arc::new(AtomicBool::new(false));
    stop_on_interrupt(&interrupted);
    let live = Live {
        requests: AtomicU64::new(0),
        failed: AtomicU64::new(0),
    };
    let started = Instant::now();

    let (per_user, completed_passes): (Vec<Vec<Tally>>, u64) = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..users)
            .map(|user| {
                let (plan, cfg, stop, live) = (&plan, &cfg, &stop, &live);
                let start_after = plan.ramp_up.mul_f64(user as f64 / users as f64);
                scope.spawn(move || one_user(plan, cfg, stop, live, started + start_after))
            })
            .collect();

        let show_progress = std::io::stderr().is_terminal();
        let mut next_progress = Duration::from_secs(1);
        while started.elapsed() < plan.duration && !interrupted.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(20));
            if show_progress && started.elapsed() >= next_progress {
                next_progress += Duration::from_secs(1);
                let sent = live.requests.load(Ordering::Relaxed);
                eprint!(
                    "\r  {:>4.0}s  {sent} requests  {:.0} req/s  {} failed   ",
                    started.elapsed().as_secs_f64(),
                    sent as f64 / started.elapsed().as_secs_f64(),
                    live.failed.load(Ordering::Relaxed)
                );
            }
        }
        if show_progress {
            eprintln!();
        }
        stop.store(true, Ordering::SeqCst);

        let mut tallies = Vec::new();
        let mut passes = 0;
        for handle in handles {
            if let Ok((tally, done)) = handle.join() {
                tallies.push(tally);
                passes += done;
            }
        }
        (tallies, passes)
    });
    let elapsed = started.elapsed();

    let mut rows = vec![Tally::default(); plan.rows.len()];
    for user in &per_user {
        for (row, tally) in rows.iter_mut().zip(user) {
            row.absorb(tally);
        }
    }
    let report = Report::build(args, &plan, rows, elapsed, completed_passes);
    report.print(args);
    for limit in report.limits.iter().filter(|limit| !limit.passed) {
        eprintln!("golden load: {}", limit.describe());
    }
    report.exit_code(args)
}

fn announce(args: &LoadArgs, plan: &Plan) {
    let mut names: Vec<&str> = plan
        .rows
        .iter()
        .take(NAMES_IN_PLAN)
        .map(|row| row.name.as_str())
        .collect();
    if plan.rows.len() > NAMES_IN_PLAN {
        names.push("...");
    }
    let ramp = if plan.ramp_up.is_zero() {
        String::new()
    } else {
        format!(", starting them over {}", show_duration(plan.ramp_up))
    };
    eprintln!(
        "golden load: {} user{} for {}{ramp} against {}. {} request{} per pass: {}.",
        args.users,
        if args.users == 1 { "" } else { "s" },
        show_duration(plan.duration),
        if plan.hosts.is_empty() {
            "no resolved host".to_string()
        } else {
            plan.hosts.join(", ")
        },
        plan.rows.len(),
        if plan.rows.len() == 1 { "" } else { "s" },
        names.join(", ")
    );
}

/// A second Ctrl-C ends the process at once; the first one ends the load and still prints the report.
fn stop_on_interrupt(interrupted: &Arc<AtomicBool>) {
    #[cfg(unix)]
    {
        use signal_hook::consts::SIGINT;
        let _ = signal_hook::flag::register_conditional_default(SIGINT, interrupted.clone());
        let _ = signal_hook::flag::register(SIGINT, interrupted.clone());
    }
    #[cfg(not(unix))]
    let _ = interrupted;
}

fn one_user(
    plan: &Plan,
    cfg: &HttpConfig,
    stop: &Arc<AtomicBool>,
    live: &Live,
    start_at: Instant,
) -> (Vec<Tally>, u64) {
    let mut tallies = vec![Tally::default(); plan.rows.len()];
    let mut passes = 0u64;
    while Instant::now() < start_at {
        if stop.load(Ordering::SeqCst) {
            return (tallies, passes);
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    // One session for the whole run: the user keeps its connection and its cookies between passes.
    let cfg = cfg.in_session();
    while !stop.load(Ordering::SeqCst) {
        let mut sent_any = false;
        for pass in &plan.passes {
            let mut record = |result: &RequestResult, _iteration: u32, _completed: usize| {
                sent_any = true;
                live.requests.fetch_add(1, Ordering::Relaxed);
                if !result.passed() {
                    live.failed.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(row) = pass.row_of.get(&result.id) {
                    tallies[*row].record(result);
                }
            };
            run_with_events(
                &pass.collection,
                &pass.scopes,
                1,
                &cfg,
                Some(stop.clone()),
                &[],
                Some(&mut record),
            );
        }
        if !stop.load(Ordering::SeqCst) {
            passes += 1;
        }
        if !sent_any {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    (tallies, passes)
}

#[derive(Default)]
struct Latency {
    min: f64,
    mean: f64,
    p50: f64,
    p90: f64,
    p95: f64,
    p99: f64,
    max: f64,
}

impl Latency {
    fn of(latencies_us: &mut [u32]) -> Latency {
        if latencies_us.is_empty() {
            return Latency::default();
        }
        latencies_us.sort_unstable();
        let ms = |micros: u32| f64::from(micros) / 1000.0;
        let at = |percent: f64| ms(percentile(latencies_us, percent));
        let total: u64 = latencies_us.iter().map(|us| u64::from(*us)).sum();
        Latency {
            min: ms(latencies_us[0]),
            mean: total as f64 / latencies_us.len() as f64 / 1000.0,
            p50: at(50.0),
            p90: at(90.0),
            p95: at(95.0),
            p99: at(99.0),
            max: ms(latencies_us[latencies_us.len() - 1]),
        }
    }

    fn json(&self) -> serde_json::Value {
        let round = |value: f64| (value * 100.0).round() / 100.0;
        json!({
            "min": round(self.min), "mean": round(self.mean), "p50": round(self.p50),
            "p90": round(self.p90), "p95": round(self.p95), "p99": round(self.p99), "max": round(self.max),
        })
    }
}

/// Nearest rank: the smallest value that at least `percent` of the samples do not exceed.
fn percentile(sorted: &[u32], percent: f64) -> u32 {
    let rank = (percent / 100.0 * sorted.len() as f64).ceil() as usize;
    sorted[rank.clamp(1, sorted.len()) - 1]
}

struct Line {
    label: String,
    id: Option<String>,
    name: Option<String>,
    method: Option<String>,
    tally: Tally,
    latency: Latency,
    per_second: f64,
}

struct Limit {
    name: &'static str,
    what: &'static str,
    unit: &'static str,
    allowed: f64,
    actual: f64,
    passed: bool,
}

impl Limit {
    fn describe(&self) -> String {
        format!(
            "{} is {} {}, above the limit of {} {}",
            self.what,
            plain(self.actual),
            self.unit,
            plain(self.allowed),
            self.unit
        )
    }
}

fn plain(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

struct Report {
    users: u32,
    elapsed: Duration,
    passes: u64,
    lines: Vec<Line>,
    total: Line,
    limits: Vec<Limit>,
}

impl Report {
    fn build(
        args: &LoadArgs,
        plan: &Plan,
        rows: Vec<Tally>,
        elapsed: Duration,
        passes: u64,
    ) -> Report {
        let seconds = elapsed.as_secs_f64().max(0.001);
        let mut all = Tally::default();
        let lines: Vec<Line> = plan
            .rows
            .iter()
            .zip(rows)
            .map(|(row, mut tally)| {
                all.absorb(&tally);
                Line {
                    label: row.id.clone(),
                    id: Some(row.id.clone()),
                    name: Some(row.name.clone()),
                    method: Some(row.method.clone()),
                    latency: Latency::of(&mut tally.latencies_us),
                    per_second: tally.count as f64 / seconds,
                    tally,
                }
            })
            .collect();
        let total = Line {
            label: "all requests".to_string(),
            id: None,
            name: None,
            method: None,
            latency: Latency::of(&mut all.latencies_us),
            per_second: all.count as f64 / seconds,
            tally: all,
        };

        let mut limits = Vec::new();
        if let Some(allowed) = args.max_p95 {
            limits.push(Limit {
                name: "max-p95",
                what: "p95",
                unit: "ms",
                allowed,
                actual: total.latency.p95,
                passed: total.latency.p95 <= allowed,
            });
        }
        if let Some(allowed) = args.max_error_rate {
            let actual = if total.tally.count == 0 {
                0.0
            } else {
                total.tally.failed as f64 / total.tally.count as f64 * 100.0
            };
            limits.push(Limit {
                name: "max-error-rate",
                what: "the share of failed requests",
                unit: "%",
                allowed,
                actual,
                passed: actual <= allowed,
            });
        }
        Report {
            users: args.users,
            elapsed,
            passes,
            lines,
            total,
            limits,
        }
    }

    /// With `--max-error-rate` the limit decides; without it one failed request fails the load.
    fn exit_code(&self, args: &LoadArgs) -> i32 {
        let failed_requests = args.max_error_rate.is_none() && self.total.tally.failed > 0;
        let nothing_sent = self.total.tally.count == 0;
        i32::from(failed_requests || nothing_sent || self.limits.iter().any(|l| !l.passed))
    }

    fn print(&self, args: &LoadArgs) {
        match args.reporter {
            LoadReporterKind::Json => println!("{}", self.json()),
            LoadReporterKind::Pretty => self.print_table(),
        }
    }

    fn json(&self) -> serde_json::Value {
        let line = |line: &Line| {
            let statuses: serde_json::Map<String, serde_json::Value> = line
                .tally
                .statuses
                .iter()
                .map(|(status, count)| (status.to_string(), json!(count)))
                .collect();
            let mut object = serde_json::Map::new();
            if let (Some(id), Some(name)) = (&line.id, &line.name) {
                object.insert("id".into(), json!(id));
                object.insert("name".into(), json!(name));
            }
            if let Some(method) = &line.method {
                object.insert("method".into(), json!(method));
            }
            object.insert("requests".into(), json!(line.tally.count));
            object.insert("errors".into(), json!(line.tally.failed));
            object.insert("failed_checks".into(), json!(line.tally.failed_checks));
            object.insert(
                "throughput_rps".into(),
                json!((line.per_second * 100.0).round() / 100.0),
            );
            object.insert("latency_ms".into(), line.latency.json());
            object.insert("statuses".into(), serde_json::Value::Object(statuses));
            serde_json::Value::Object(object)
        };
        let limits: Vec<serde_json::Value> = self
            .limits
            .iter()
            .map(|limit| {
                json!({
                    "limit": limit.name,
                    "allowed": limit.allowed,
                    "actual": (limit.actual * 100.0).round() / 100.0,
                    "passed": limit.passed,
                })
            })
            .collect();
        json!({
            "users": self.users,
            "duration_ms": self.elapsed.as_millis() as u64,
            "passes": self.passes,
            "totals": line(&self.total),
            "requests": self.lines.iter().map(line).collect::<Vec<_>>(),
            "limits": limits,
        })
    }

    fn print_table(&self) {
        let widest = self
            .lines
            .iter()
            .chain(std::iter::once(&self.total))
            .map(|line| line.label.chars().count())
            .max()
            .unwrap_or(0)
            .max("request".len());
        println!(
            "{:<widest$}  {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8} {:>7}",
            "request", "count", "req/s", "p50", "p90", "p95", "p99", "max", "errors"
        );
        for line in self.lines.iter().chain(std::iter::once(&self.total)) {
            println!(
                "{:<widest$}  {:>8} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>8.1} {:>7}",
                line.label,
                line.tally.count,
                line.per_second,
                line.latency.p50,
                line.latency.p90,
                line.latency.p95,
                line.latency.p99,
                line.latency.max,
                line.tally.failed
            );
        }
        println!(
            "\n{} user{}, {:.1}s, {} passes of the collection, {} failed checks. Latency in ms.",
            self.users,
            if self.users == 1 { "" } else { "s" },
            self.elapsed.as_secs_f64(),
            self.passes,
            self.total.tally.failed_checks
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_is_read_with_or_without_a_unit() {
        assert_eq!(parse_duration("30s"), Some(Duration::from_secs(30)));
        assert_eq!(parse_duration("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("1.5s"), Some(Duration::from_millis(1500)));
        assert_eq!(parse_duration("45"), Some(Duration::from_secs(45)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        for bad in ["soon", "", "0", "-5s", "10 parsecs", "s"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_time_is_shown_the_way_it_was_given() {
        assert_eq!(show_duration(Duration::from_millis(500)), "500ms");
        assert_eq!(show_duration(Duration::from_secs(30)), "30s");
        assert_eq!(show_duration(Duration::from_secs(120)), "2m");
        assert_eq!(show_duration(Duration::from_millis(1500)), "1500ms");
    }

    #[test]
    fn only_this_machine_and_private_networks_count_as_local() {
        for local in [
            "localhost",
            "127.0.0.1",
            "10.1.2.3",
            "192.168.0.9",
            "172.20.0.2",
            "169.254.1.1",
            "::1",
            "fd00::1",
            "fe80::1",
            "api",
            "api.localhost",
            "shop.test",
            "printer.local",
            "db.internal",
        ] {
            assert!(is_local(local), "{local}");
        }
        for remote in [
            "example.com",
            "192.0.2.1",
            "8.8.8.8",
            "172.32.0.1",
            "2001:db8::1",
            "api.staging.example.com",
        ] {
            assert!(!is_local(remote), "{remote}");
        }
    }

    #[test]
    fn the_host_is_read_from_any_url_form() {
        assert_eq!(
            host_of("https://API.example.com:8443/v1?x=1").as_deref(),
            Some("api.example.com")
        );
        assert_eq!(
            host_of("localhost:3000/health").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            host_of("http://user:pw@10.0.0.5/x").as_deref(),
            Some("10.0.0.5")
        );
        assert_eq!(host_of("http://[::1]:8080/").as_deref(), Some("::1"));
        assert_eq!(host_of("{{baseUrl}}/users"), None);
    }

    #[test]
    fn a_target_may_be_given_as_a_host_or_a_url() {
        let targets = vec![
            "https://Staging.example.com/".to_string(),
            "10.9.9.9:8080".to_string(),
        ];
        assert!(names_host(&targets, "staging.example.com"));
        assert!(names_host(&targets, "10.9.9.9"));
        assert!(!names_host(&targets, "example.com"));
    }

    #[test]
    fn percentiles_use_the_nearest_rank() {
        let sorted: Vec<u32> = (1..=100).collect();
        assert_eq!(percentile(&sorted, 50.0), 50);
        assert_eq!(percentile(&sorted, 95.0), 95);
        assert_eq!(percentile(&sorted, 99.0), 99);
        assert_eq!(percentile(&sorted, 100.0), 100);
        assert_eq!(percentile(&[7], 99.0), 7);
        assert_eq!(percentile(&[1, 2, 3], 50.0), 2);
    }

    #[test]
    fn latency_is_reported_in_milliseconds() {
        let mut samples = vec![3_000, 1_000, 2_000, 10_000];
        let latency = Latency::of(&mut samples);
        assert_eq!(latency.min, 1.0);
        assert_eq!(latency.max, 10.0);
        assert_eq!(latency.mean, 4.0);
        assert_eq!(latency.p50, 2.0);
        assert_eq!(Latency::of(&mut []).p95, 0.0);
    }
}
