//! One `::error file=..,line=..,title=..::message` line per failed test: the form a CI job
//! reads from stdout to mark the line of the collection file in a pull request.

use std::io::{self, Write};

use golden_core::result::{CollectionResult, RequestResult, RunResult};

use super::Reporter;
use crate::cli::ReporterKind;

pub struct AnnotationsReporter;

impl Reporter for AnnotationsReporter {
    fn kind(&self) -> ReporterKind {
        ReporterKind::Annotations
    }

    fn report(&self, result: &RunResult, out: &mut dyn Write, _color: bool) -> io::Result<()> {
        for collection in &result.collections {
            for iteration in &collection.iterations {
                for request in iteration.requests.iter().filter(|r| !r.passed()) {
                    annotate(out, collection, request)?;
                }
            }
        }
        Ok(())
    }
}

fn annotate(
    out: &mut dyn Write,
    collection: &CollectionResult,
    request: &RequestResult,
) -> io::Result<()> {
    let id = if request.id.is_empty() {
        &request.name
    } else {
        &request.id
    };
    let place = match (&collection.file, request.line) {
        (Some(file), Some(line)) => format!("file={},line={line},", property(file)),
        _ => String::new(),
    };
    let answer = match request.status {
        Some(status) => format!("{} {} answered {status}", request.method, request.url),
        None => format!("{} {} got no answer", request.method, request.url),
    };
    let hint = request
        .failure
        .as_ref()
        .and_then(|failure| failure.hint.as_deref())
        .map(|hint| format!("\n{hint}"))
        .unwrap_or_default();
    let mut problems: Vec<(String, String)> = request
        .assertions
        .iter()
        .filter(|a| !a.passed && !a.skipped)
        .map(|a| {
            (
                a.name.clone(),
                a.error.clone().unwrap_or_else(|| "failed".to_string()),
            )
        })
        .collect();
    if let Some(error) = &request.error {
        problems.push(("error".to_string(), error.clone()));
    }
    if problems.is_empty() {
        problems.push((
            "status".to_string(),
            "a status of 400 or more fails a request that has no test".to_string(),
        ));
    }
    for (name, problem) in problems {
        writeln!(
            out,
            "::error {place}title={}::{}",
            property(&format!("{id}: {name}")),
            message(&format!("{problem}\n{answer}{hint}"))
        )?;
    }
    Ok(())
}

fn message(text: &str) -> String {
    text.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn property(text: &str) -> String {
    message(text).replace(':', "%3A").replace(',', "%2C")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_keeps_its_lines_and_a_property_keeps_its_separators() {
        assert_eq!(message("50% off\nnext"), "50%25 off%0Anext");
        assert_eq!(property("a,b: c"), "a%2Cb%3A c");
    }
}
