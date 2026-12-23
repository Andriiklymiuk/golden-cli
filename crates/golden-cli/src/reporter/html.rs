//! One self-contained HTML file: totals, a row per request, failure detail folded under the row.

use std::io::{self, Write};

use golden_core::result::{CollectionResult, RequestResult, RunResult};

use super::Reporter;
use crate::cli::ReporterKind;

const BODY_CAP: usize = 4_000;

const STYLE: &str = "\
:root{color-scheme:light dark;--line:#8884;--bad:#c62828;--good:#2e7d32}\
body{font:14px/1.5 system-ui,sans-serif;margin:2rem auto;max-width:64rem;padding:0 1rem}\
h1{font-size:1.4rem;margin-bottom:.2rem}h2{font-size:1.1rem;margin-top:2rem}\
table{border-collapse:collapse;width:100%}\
td,th{border-bottom:1px solid var(--line);padding:.35rem .5rem;text-align:left;vertical-align:top}\
td.num,th.num{text-align:right;white-space:nowrap}\
.pass td:first-child{color:var(--good)}.fail td:first-child{color:var(--bad);font-weight:600}\
.url{opacity:.7;word-break:break-all}\
pre{background:#8881;margin:.4rem 0;overflow:auto;padding:.6rem;white-space:pre-wrap}\
ul{margin:.3rem 0;padding-left:1.2rem}.hint{font-style:italic}";

pub struct HtmlReporter;

impl Reporter for HtmlReporter {
    fn kind(&self) -> ReporterKind {
        ReporterKind::Html
    }

    fn report(&self, result: &RunResult, out: &mut dyn Write, _color: bool) -> io::Result<()> {
        let requests = result.totals.requests;
        let failed = result
            .collections
            .iter()
            .flat_map(|c| c.iterations.iter())
            .flat_map(|i| i.requests.iter())
            .filter(|r| !r.passed())
            .count();
        let headline = if failed == 0 {
            format!("{} passed", counted(requests, "request"))
        } else {
            format!("{failed} of {} failed", counted(requests, "request"))
        };
        write!(
            out,
            "<!doctype html>\n<html lang=\"en\"><head><meta charset=\"utf-8\">\
             <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
             <title>golden: {headline}</title><style>{STYLE}</style></head><body>\n\
             <h1>{headline}</h1>\n<p>{}, {} failed, {:.1} s</p>\n",
            counted(result.totals.assertions, "test"),
            result.totals.failed_assertions,
            result.totals.total_ms as f64 / 1000.0
        )?;
        for collection in &result.collections {
            collection_table(out, collection)?;
        }
        writeln!(out, "</body></html>")
    }
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn collection_table(out: &mut dyn Write, collection: &CollectionResult) -> io::Result<()> {
    writeln!(
        out,
        "<h2>{}</h2>\n<table><thead><tr><th></th><th>Request</th><th class=\"num\">Status</th>\
         <th class=\"num\">Tests</th><th class=\"num\">Time</th></tr></thead><tbody>",
        escape(&collection.name)
    )?;
    let many_iterations = collection.iterations.len() > 1;
    for iteration in &collection.iterations {
        for request in &iteration.requests {
            let label = if many_iterations {
                format!("{} (iteration {})", display_id(request), iteration.index)
            } else {
                display_id(request).to_string()
            };
            request_row(out, collection, request, &label)?;
        }
    }
    writeln!(out, "</tbody></table>")
}

fn display_id(request: &RequestResult) -> &str {
    if request.id.is_empty() {
        &request.name
    } else {
        &request.id
    }
}

fn request_row(
    out: &mut dyn Write,
    collection: &CollectionResult,
    request: &RequestResult,
    label: &str,
) -> io::Result<()> {
    let passed = request.passed();
    let tests = request.assertions.len();
    let failed_tests = request
        .assertions
        .iter()
        .filter(|a| !a.passed && !a.skipped)
        .count();
    write!(
        out,
        "<tr class=\"{}\"><td>{}</td><td><strong>{} {}</strong><div class=\"url\">{}</div>",
        if passed { "pass" } else { "fail" },
        if passed { "pass" } else { "FAIL" },
        escape(&request.method),
        escape(label),
        escape(&request.url)
    )?;
    if !passed {
        failure_detail(out, collection, request)?;
    }
    writeln!(
        out,
        "</td><td class=\"num\">{}</td><td class=\"num\">{}/{tests}</td><td class=\"num\">{} ms</td></tr>",
        request
            .status
            .map_or_else(|| "none".to_string(), |status| status.to_string()),
        tests - failed_tests,
        request.time_ms
    )
}

fn failure_detail(
    out: &mut dyn Write,
    collection: &CollectionResult,
    request: &RequestResult,
) -> io::Result<()> {
    write!(out, "<ul>")?;
    if let Some(error) = &request.error {
        write!(out, "<li><strong>error</strong>: {}</li>", escape(error))?;
    }
    for assertion in request
        .assertions
        .iter()
        .filter(|a| !a.passed && !a.skipped)
    {
        write!(
            out,
            "<li><strong>{}</strong>: {}</li>",
            escape(&assertion.name),
            escape(assertion.error.as_deref().unwrap_or("failed"))
        )?;
    }
    if request.error.is_none() && request.assertions.iter().all(|a| a.passed || a.skipped) {
        write!(
            out,
            "<li><strong>status</strong>: a status of 400 or more fails a request that has no test</li>"
        )?;
    }
    if let (Some(file), Some(line)) = (&collection.file, request.line) {
        write!(out, "<li>{}:{line}</li>", escape(file))?;
    }
    let failure = request.failure.as_ref();
    if let Some(hint) = failure.and_then(|f| f.hint.as_deref()) {
        write!(out, "<li class=\"hint\">{}</li>", escape(hint))?;
    }
    write!(out, "</ul>")?;
    if let Some(response) = failure.and_then(|f| f.response.as_ref()) {
        let body: String = response.body.chars().take(BODY_CAP).collect();
        write!(
            out,
            "<details><summary>Response {} {}</summary><pre>{}</pre></details>",
            response.status,
            escape(&response.status_text),
            escape(&body)
        )?;
    }
    Ok(())
}
