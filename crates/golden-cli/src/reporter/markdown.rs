//! Markdown report: totals, one table row per collection, one section per failed request.

use std::io::{self, Write};

use golden_core::result::{CollectionResult, RequestResult, RunResult};

use super::Reporter;
use crate::cli::ReporterKind;

const BODY_CAP: usize = 2_000;

pub struct MarkdownReporter;

impl Reporter for MarkdownReporter {
    fn kind(&self) -> ReporterKind {
        ReporterKind::Markdown
    }

    fn report(&self, result: &RunResult, out: &mut dyn Write, _color: bool) -> io::Result<()> {
        let requests = result.totals.requests;
        let failed = requests_in(result).filter(|(_, r)| !r.passed()).count();
        if failed == 0 {
            writeln!(out, "### {} passed", counted(requests, "request"))?;
        } else {
            writeln!(
                out,
                "### {failed} of {} failed",
                counted(requests, "request")
            )?;
        }
        writeln!(
            out,
            "\n{}, {} failed, {:.1} s\n",
            counted(result.totals.assertions, "test"),
            result.totals.failed_assertions,
            result.totals.total_ms as f64 / 1000.0
        )?;
        writeln!(
            out,
            "| Collection | Requests | Failed | Tests | Failed tests |"
        )?;
        writeln!(out, "| --- | ---: | ---: | ---: | ---: |")?;
        for collection in &result.collections {
            let rows = || collection.iterations.iter().flat_map(|i| i.requests.iter());
            writeln!(
                out,
                "| {} | {} | {} | {} | {} |",
                cell(&collection.name),
                rows().count(),
                rows().filter(|r| !r.passed()).count(),
                rows().map(|r| r.assertions.len()).sum::<usize>(),
                rows()
                    .flat_map(|r| r.assertions.iter())
                    .filter(|a| !a.passed && !a.skipped)
                    .count()
            )?;
        }
        for (collection, request) in requests_in(result).filter(|(_, r)| !r.passed()) {
            failure_section(out, collection, request)?;
        }
        Ok(())
    }
}

fn requests_in(result: &RunResult) -> impl Iterator<Item = (&CollectionResult, &RequestResult)> {
    result.collections.iter().flat_map(|collection| {
        collection
            .iterations
            .iter()
            .flat_map(move |iteration| iteration.requests.iter().map(move |r| (collection, r)))
    })
}

fn counted(count: usize, noun: &str) -> String {
    format!("{count} {noun}{}", if count == 1 { "" } else { "s" })
}

fn cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

fn failure_section(
    out: &mut dyn Write,
    collection: &CollectionResult,
    request: &RequestResult,
) -> io::Result<()> {
    let id = if request.id.is_empty() {
        &request.name
    } else {
        &request.id
    };
    let status = request
        .status
        .map_or_else(|| "no answer".to_string(), |status| status.to_string());
    writeln!(
        out,
        "\n#### `{id}` {} {} → {status}\n",
        request.method, request.url
    )?;
    if let (Some(file), Some(line)) = (&collection.file, request.line) {
        writeln!(out, "`{file}:{line}`\n")?;
    }
    if let Some(error) = &request.error {
        writeln!(out, "- **error**: {}", one_line(error))?;
    }
    for assertion in request
        .assertions
        .iter()
        .filter(|a| !a.passed && !a.skipped)
    {
        writeln!(
            out,
            "- **{}**: {}",
            assertion.name,
            one_line(assertion.error.as_deref().unwrap_or("failed"))
        )?;
    }
    if request.error.is_none() && request.assertions.iter().all(|a| a.passed || a.skipped) {
        writeln!(
            out,
            "- **status**: a status of 400 or more fails a request that has no test"
        )?;
    }
    let Some(failure) = &request.failure else {
        return Ok(());
    };
    if let Some(hint) = &failure.hint {
        writeln!(out, "- hint: {hint}")?;
    }
    if let Some(response) = &failure.response {
        let body: String = response.body.chars().take(BODY_CAP).collect();
        writeln!(
            out,
            "\n<details><summary>Response {}</summary>\n\n```\n{}\n```\n\n</details>",
            response.status,
            body.replace("```", "` ` `")
        )?;
    }
    Ok(())
}

fn one_line(text: &str) -> String {
    text.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}
