//! Pretty (default) reporter: colored tree:
//! collection → iteration → request → assertions, with timing and a summary line.
//! Colors are applied only when `color` is true (the dispatcher passes the
//! tty/NO_COLOR-aware decision via owo-colors' if_supports_color upstream).

use std::io::{self, Write};

use owo_colors::OwoColorize;

use golden_core::result::{Assertion, CollectionResult, FailureDetail, RequestResult, RunResult};

use super::Reporter;
use crate::cli::ReporterKind;

pub struct PrettyReporter;

impl Reporter for PrettyReporter {
    fn kind(&self) -> ReporterKind {
        ReporterKind::Pretty
    }

    fn report(&self, result: &RunResult, out: &mut dyn Write, color: bool) -> io::Result<()> {
        for collection in &result.collections {
            write_collection_header(out, &collection.name, color)?;
            let multi = collection.iterations.len() > 1;
            for iteration in &collection.iterations {
                if multi {
                    write_iteration_header(out, iteration.index)?;
                }
                for req in &iteration.requests {
                    write_request(out, req, collection.file.as_deref(), color, multi)?;
                }
            }
            write_collection_footer(out, collection)?;
        }
        write_summary(out, result, color)
    }
}

pub(crate) fn write_collection_header(
    out: &mut dyn Write,
    name: &str,
    color: bool,
) -> io::Result<()> {
    writeln!(out, "{}", paint_bold(name, color))
}

pub(crate) fn write_iteration_header(out: &mut dyn Write, index: u32) -> io::Result<()> {
    writeln!(out, "  iteration {index}")
}

pub(crate) fn write_collection_footer(
    out: &mut dyn Write,
    collection: &CollectionResult,
) -> io::Result<()> {
    if !collection.stats.is_empty() {
        writeln!(out, "  stats:")?;
        for s in &collection.stats {
            writeln!(
                out,
                "    {} - avg {:.2}ms min {}ms max {}ms",
                s.name, s.avg_ms, s.min_ms, s.max_ms
            )?;
        }
    }
    writeln!(out)
}

pub(crate) fn write_request(
    out: &mut dyn Write,
    req: &RequestResult,
    file: Option<&str>,
    color: bool,
    nested: bool,
) -> io::Result<()> {
    let indent = if nested { "    " } else { "  " };
    let req_ok = !req.request_failed() && req.assertions.iter().all(|a| a.passed);
    let marker = if req.skipped {
        paint_dim("-", color)
    } else if req_ok {
        paint_green("\u{2713}", color)
    } else {
        paint_red("\u{2717}", color)
    };
    let status = match req.status {
        Some(s) => s.to_string(),
        None if req.skipped => "SKIP".to_string(),
        None => "ERR".to_string(),
    };
    writeln!(
        out,
        "{indent}{marker} {} {} [{}] {}ms",
        req.method, req.name, status, req.time_ms
    )?;
    if let Some(err) = &req.error {
        writeln!(out, "{indent}    {}", paint_red(err, color))?;
    }
    for line in &req.logs {
        writeln!(
            out,
            "{indent}    {}",
            paint_dim(&format!("| {line}"), color)
        )?;
    }
    for a in &req.assertions {
        write_assertion(out, a, color, indent)?;
    }
    if let Some(failure) = &req.failure {
        write_failure(out, req, failure, file, color, indent)?;
    }
    Ok(())
}

const RESPONSE_PREVIEW_CHARS: usize = 300;

fn write_failure(
    out: &mut dyn Write,
    req: &RequestResult,
    failure: &FailureDetail,
    file: Option<&str>,
    color: bool,
    indent: &str,
) -> io::Result<()> {
    let place = match (file, req.line) {
        (Some(file), Some(line)) => format!("{file}:{line}"),
        (Some(file), None) => file.to_string(),
        (None, _) => String::new(),
    };
    let at = [place.as_str(), req.id.as_str()]
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join("  ");
    if !at.is_empty() {
        writeln!(out, "{indent}    {}", paint_dim(&format!("at {at}"), color))?;
    }
    if let Some(response) = &failure.response {
        let one_line = response
            .body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut preview: String = one_line.chars().take(RESPONSE_PREVIEW_CHARS).collect();
        if preview.len() < one_line.len() || response.body_truncated {
            preview.push_str(" ...");
        }
        let line = format!(
            "response {} {}: {}",
            response.status, response.status_text, preview
        );
        writeln!(
            out,
            "{indent}    {}",
            paint_dim(line.trim_end_matches([':', ' ']), color)
        )?;
    }
    if let Some(hint) = &failure.hint {
        writeln!(out, "{indent}    hint: {hint}")?;
    }
    Ok(())
}

fn write_assertion(
    out: &mut dyn Write,
    a: &Assertion,
    color: bool,
    indent: &str,
) -> io::Result<()> {
    if a.skipped {
        writeln!(
            out,
            "{indent}    {}",
            paint_dim(&format!("- {} (skipped)", a.name), color)
        )?;
    } else if a.passed {
        writeln!(
            out,
            "{indent}    {} {}",
            paint_green("\u{2713}", color),
            a.name
        )?;
    } else {
        writeln!(
            out,
            "{indent}    {} {}",
            paint_red("\u{2717}", color),
            a.name
        )?;
        for line in a.error.iter().flat_map(|err| err.lines()) {
            writeln!(out, "{indent}      {}", paint_red(line, color))?;
        }
    }
    Ok(())
}

pub(crate) fn write_summary(
    out: &mut dyn Write,
    result: &RunResult,
    color: bool,
) -> io::Result<()> {
    let t = &result.totals;
    let line = format!(
        "{} requests, {} failed | {} assertions, {} failed | {}ms",
        t.requests, t.failed_requests, t.assertions, t.failed_assertions, t.total_ms
    );
    if t.failed_assertions == 0 && t.failed_requests == 0 {
        writeln!(out, "{}", paint_green(&line, color))
    } else {
        writeln!(out, "{}", paint_red(&line, color))
    }
}

fn paint_bold(s: &str, color: bool) -> String {
    if color {
        s.bold().to_string()
    } else {
        s.to_string()
    }
}

fn paint_dim(s: &str, color: bool) -> String {
    if color {
        s.dimmed().to_string()
    } else {
        s.to_string()
    }
}

fn paint_green(s: &str, color: bool) -> String {
    if color {
        s.green().to_string()
    } else {
        s.to_string()
    }
}

fn paint_red(s: &str, color: bool) -> String {
    if color {
        s.red().to_string()
    } else {
        s.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use golden_core::result::{
        Assertion, CollectionResult, Iteration, RequestResult, RequestStats, RunResult, Totals,
    };

    fn sample() -> RunResult {
        RunResult {
            collections: vec![CollectionResult {
                file: None,
                name: "Sample".into(),
                iterations: vec![Iteration {
                    index: 1,
                    requests: vec![
                        RequestResult {
                            logs: Vec::new(),
                            name: "login".into(),
                            method: "POST".into(),
                            url: "https://api.test/login".into(),
                            status: Some(200),
                            time_ms: 12,
                            assertions: vec![Assertion {
                                skipped: false,
                                name: "status is 200".into(),
                                passed: true,
                                error: None,
                            }],
                            error: None,
                            ..Default::default()
                        },
                        RequestResult {
                            logs: Vec::new(),
                            name: "me".into(),
                            method: "GET".into(),
                            url: "https://api.test/me".into(),
                            status: Some(500),
                            time_ms: 8,
                            assertions: vec![Assertion {
                                skipped: false,
                                name: "status is 200".into(),
                                passed: false,
                                error: Some("expected 200 got 500".into()),
                            }],
                            error: None,
                            ..Default::default()
                        },
                    ],
                }],
                stats: vec![],
            }],
            totals: Totals {
                requests: 2,
                failed_requests: 1,
                assertions: 2,
                failed_assertions: 1,
                total_ms: 20,
            },
        }
    }

    fn render(result: &RunResult) -> String {
        let mut buf: Vec<u8> = Vec::new();
        PrettyReporter.report(result, &mut buf, false).unwrap();
        String::from_utf8(buf).unwrap()
    }

    #[test]
    fn renders_tree_with_collection_requests_and_assertions() {
        let out = render(&sample());
        assert!(out.contains("Sample"), "collection name missing:\n{out}");
        assert!(out.contains("POST"), "method missing:\n{out}");
        assert!(out.contains("login"), "request name missing:\n{out}");
        assert!(out.contains("200"), "status missing:\n{out}");
        assert!(
            out.contains("status is 200"),
            "assertion name missing:\n{out}"
        );
    }

    #[test]
    fn shows_pass_and_fail_markers_and_assertion_error() {
        let out = render(&sample());
        assert!(out.contains("\u{2713}"), "no check mark (pass):\n{out}"); // ✓
        assert!(out.contains("\u{2717}"), "no cross (fail):\n{out}"); // ✗
        assert!(
            out.contains("expected 200 got 500"),
            "assertion error missing:\n{out}"
        );
    }

    #[test]
    fn summary_line_reports_totals() {
        let out = render(&sample());
        assert!(out.contains("2 requests"), "request total missing:\n{out}");
        assert!(out.contains("1 failed"), "failed total missing:\n{out}");
        assert!(
            out.contains("assertions"),
            "assertion total missing:\n{out}"
        );
    }

    #[test]
    fn prints_transport_error_for_failed_request() {
        let mut r = sample();
        r.collections[0].iterations[0].requests[1].status = None;
        r.collections[0].iterations[0].requests[1].error =
            Some("Connection refused: Server not running or unreachable".into());
        let out = render(&r);
        assert!(
            out.contains("Connection refused"),
            "transport error missing:\n{out}"
        );
    }

    #[test]
    fn marks_a_skipped_test_and_a_skipped_request() {
        let mut r = sample();
        r.collections[0].iterations[0].requests[0].assertions[0].skipped = true;
        let skipped_request = &mut r.collections[0].iterations[0].requests[1];
        skipped_request.status = None;
        skipped_request.skipped = true;
        skipped_request.assertions.clear();
        let out = render(&r);
        assert!(
            out.contains("- status is 200 (skipped)"),
            "skipped test not marked:\n{out}"
        );
        assert!(out.contains("[SKIP]"), "skipped request not marked:\n{out}");
        assert!(
            !out.contains("[ERR]"),
            "skipped request shown as error:\n{out}"
        );
    }

    #[test]
    fn prints_stats_block_when_present() {
        let mut r = sample();
        r.collections[0].stats = vec![RequestStats {
            name: "login".into(),
            avg_ms: 11.5,
            min_ms: 8,
            max_ms: 15,
        }];
        let out = render(&r);
        assert!(out.contains("avg"), "stats avg missing:\n{out}");
        assert!(
            out.contains("11.5") || out.contains("11.50"),
            "avg value missing:\n{out}"
        );
        assert!(out.contains("login"), "stats request name missing:\n{out}");
    }
}
