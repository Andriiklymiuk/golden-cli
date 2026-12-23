//! Response snapshots: the first run saves each response, later runs compare against it.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value};

use crate::result::Assertion;

const FORMAT_VERSION: u64 = 1;
const MAX_DIFFERENCES: usize = 12;
const VALUE_PREVIEW_CHARS: usize = 80;
const TIMESTAMP_WINDOW_SECS: f64 = 2.0 * 24.0 * 60.0 * 60.0;
/// Past this size a JSON body keeps only the first items of each long list, so a person can still review the file.
const WHOLE_JSON_LIMIT: usize = 8 * 1024;
const LIST_SAMPLE: usize = 3;
/// A larger body is saved as a size and a digest, so one response cannot bloat the repository.
const FULL_BODY_LIMIT: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotMode {
    /// Compare, and save what has no snapshot yet.
    Record,
    /// Compare only; a request without a snapshot fails.
    Verify,
    /// Save every response as the new expectation.
    Update,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotOutcome {
    Matched,
    Written,
    Updated,
    Mismatch,
    Missing,
}

impl SnapshotOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            SnapshotOutcome::Matched => "matched",
            SnapshotOutcome::Written => "written",
            SnapshotOutcome::Updated => "updated",
            SnapshotOutcome::Mismatch => "mismatch",
            SnapshotOutcome::Missing => "missing",
        }
    }
}

pub struct Received<'a> {
    pub status: u16,
    pub content_type: Option<&'a str>,
    pub body: &'a [u8],
}

#[derive(Debug)]
pub struct SnapshotStore {
    path: PathBuf,
    label: String,
    mode: SnapshotMode,
    ignored: Vec<FieldPattern>,
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    requests: Map<String, Value>,
    seen: HashSet<String>,
    changed: bool,
}

impl SnapshotStore {
    /// `label` is the path shown to the user; `ignored` are field patterns saved by type only.
    pub fn open(
        path: PathBuf,
        label: String,
        mode: SnapshotMode,
        ignored: &[String],
    ) -> Result<Self, String> {
        let requests = match std::fs::read_to_string(&path) {
            Ok(text) => {
                let parsed: Value = serde_json::from_str(&text).map_err(|e| {
                    format!(
                        "snapshot file {label} is not valid JSON ({e}). Fix it, or delete it and run `golden run --snapshot` again."
                    )
                })?;
                match parsed.get("requests") {
                    Some(Value::Object(saved)) => saved.clone(),
                    _ => Map::new(),
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Map::new(),
            Err(e) => return Err(format!("cannot read snapshot file {label}: {e}")),
        };
        Ok(SnapshotStore {
            path,
            label,
            mode,
            ignored: ignored
                .iter()
                .filter(|p| !p.trim().is_empty())
                .map(|p| FieldPattern::parse(p))
                .collect(),
            state: Mutex::new(State {
                requests,
                ..State::default()
            }),
        })
    }

    pub fn check(&self, key: &str, received: &Received<'_>) -> (Assertion, SnapshotOutcome) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.seen.insert(key.to_string());
        let saved = state.requests.get(key).cloned();

        let outcome = match (self.mode, &saved) {
            (SnapshotMode::Update, _) => {
                let entry = self.capture(received, saved.as_ref());
                if saved.as_ref() == Some(&entry) {
                    SnapshotOutcome::Matched
                } else {
                    state.requests.insert(key.to_string(), entry);
                    state.changed = true;
                    match saved {
                        Some(_) => SnapshotOutcome::Updated,
                        None => SnapshotOutcome::Written,
                    }
                }
            }
            (SnapshotMode::Record, None) => {
                let entry = self.capture(received, None);
                state.requests.insert(key.to_string(), entry);
                state.changed = true;
                SnapshotOutcome::Written
            }
            (SnapshotMode::Verify, None) => SnapshotOutcome::Missing,
            (_, Some(expected)) => {
                let differences = compare_entry(expected, received);
                if differences.is_empty() {
                    SnapshotOutcome::Matched
                } else {
                    return (
                        failed(describe_differences(&differences)),
                        SnapshotOutcome::Mismatch,
                    );
                }
            }
        };

        let assertion = match outcome {
            SnapshotOutcome::Missing => failed(format!(
                "no snapshot is saved for this request, and a CI run never writes one. Run `golden run --snapshot` on your machine and commit {}.",
                self.label
            )),
            SnapshotOutcome::Written => passed("snapshot written"),
            SnapshotOutcome::Updated => passed("snapshot updated"),
            _ => passed("snapshot"),
        };
        (assertion, outcome)
    }

    /// Writes the file when something changed. `drop_unseen` forgets requests this run did not send.
    pub fn save(&self, drop_unseen: bool) -> Result<(), String> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if drop_unseen && self.mode == SnapshotMode::Update {
            let before = state.requests.len();
            let seen = std::mem::take(&mut state.seen);
            state.requests.retain(|key, _| seen.contains(key));
            state.changed |= state.requests.len() != before;
        }
        if !state.changed {
            return Ok(());
        }
        let mut document = Map::new();
        document.insert("golden_snapshots".into(), Value::from(FORMAT_VERSION));
        document.insert("requests".into(), Value::Object(state.requests.clone()));
        let text = serde_json::to_string_pretty(&Value::Object(document))
            .map_err(|e| format!("cannot write snapshot file {}: {e}", self.label))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("cannot create the folder for {}: {e}", self.label))?;
        }
        std::fs::write(&self.path, text + "\n")
            .map_err(|e| format!("cannot write snapshot file {}: {e}", self.label))?;
        state.changed = false;
        Ok(())
    }

    fn capture(&self, received: &Received<'_>, previous: Option<&Value>) -> Value {
        let mut entry = Map::new();
        entry.insert("status".into(), Value::from(received.status));
        if let Some(media_type) = received.content_type.and_then(media_type) {
            entry.insert("content_type".into(), Value::from(media_type));
        }
        match Body::read(received.body) {
            Body::Empty => {}
            Body::Json(value) => {
                let now = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0);
                let mut path = Vec::new();
                let saved_json = previous.and_then(|p| p.get("json"));
                let captured = self.capture_value(&value, saved_json, &mut path, now);
                let captured = if captured.to_string().len() > WHOLE_JSON_LIMIT {
                    shorten_lists(captured)
                } else {
                    captured
                };
                entry.insert("json".into(), captured);
            }
            Body::Text(text) => {
                entry.insert("text".into(), Value::from(text));
            }
            Body::Opaque { bytes, digest } => {
                entry.insert("bytes".into(), Value::from(bytes));
                entry.insert("digest".into(), Value::from(digest));
            }
        }
        Value::Object(entry)
    }

    /// A marker somebody put in the saved snapshot stays, as long as the new value still fits it.
    fn capture_value(
        &self,
        value: &Value,
        previous: Option<&Value>,
        path: &mut Vec<PathSegment>,
        now: f64,
    ) -> Value {
        if let Some(kept) = previous.filter(|p| Marker::parse(p).is_some_and(|m| m.accepts(value)))
        {
            return kept.clone();
        }
        if !path.is_empty() && self.ignored.iter().any(|pattern| pattern.matches(path)) {
            return Value::from(Marker::for_type_of(value).text());
        }
        match value {
            Value::Object(fields) => Value::Object(
                fields
                    .iter()
                    .map(|(key, field)| {
                        path.push(PathSegment::key(key));
                        let saved =
                            self.capture_value(field, previous.and_then(|p| p.get(key)), path, now);
                        path.pop();
                        (key.clone(), saved)
                    })
                    .collect(),
            ),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .enumerate()
                    .map(|(index, item)| {
                        path.push(PathSegment::index(index));
                        let saved = self.capture_value(
                            item,
                            previous.and_then(|p| p.get(index)),
                            path,
                            now,
                        );
                        path.pop();
                        saved
                    })
                    .collect(),
            ),
            other => match Marker::for_changing_value(other, now) {
                Some(marker) => Value::from(marker.text()),
                None => other.clone(),
            },
        }
    }
}

fn shorten_lists(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, field)| (key, shorten_lists(field)))
                .collect(),
        ),
        Value::Array(items) => {
            let rest = items.len().saturating_sub(LIST_SAMPLE);
            let mut kept: Vec<Value> = items
                .into_iter()
                .take(LIST_SAMPLE)
                .map(shorten_lists)
                .collect();
            if rest > 0 {
                kept.push(Value::from(format!("<and {rest} more items>")));
            }
            Value::Array(kept)
        }
        other => other,
    }
}

fn items_left_out(last_item: &Value) -> Option<usize> {
    last_item
        .as_str()?
        .strip_prefix("<and ")?
        .strip_suffix(" more items>")?
        .parse()
        .ok()
}

fn passed(name: &str) -> Assertion {
    Assertion {
        name: name.to_string(),
        passed: true,
        error: None,
        skipped: false,
    }
}

fn failed(error: String) -> Assertion {
    Assertion {
        name: "snapshot".to_string(),
        passed: false,
        error: Some(error),
        skipped: false,
    }
}

fn describe_differences(differences: &[String]) -> String {
    let mut lines: Vec<String> = differences.iter().take(MAX_DIFFERENCES).cloned().collect();
    if differences.len() > MAX_DIFFERENCES {
        lines.push(format!(
            "and {} more differences",
            differences.len() - MAX_DIFFERENCES
        ));
    }
    lines.join("\n")
}

fn media_type(content_type: &str) -> Option<String> {
    let media_type = content_type.split(';').next()?.trim().to_ascii_lowercase();
    (!media_type.is_empty()).then_some(media_type)
}

enum Body {
    Empty,
    Json(Value),
    Text(String),
    Opaque { bytes: usize, digest: String },
}

impl Body {
    fn read(body: &[u8]) -> Body {
        if body.is_empty() {
            return Body::Empty;
        }
        let text = match std::str::from_utf8(body) {
            Ok(text) if body.len() <= FULL_BODY_LIMIT => text,
            _ => {
                return Body::Opaque {
                    bytes: body.len(),
                    digest: digest(body),
                }
            }
        };
        match serde_json::from_str::<Value>(text) {
            Ok(value) => Body::Json(value),
            Err(_) => Body::Text(text.to_string()),
        }
    }
}

/// FNV-1a, 64 bit: enough to tell that a body changed, with no extra dependency.
fn digest(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("fnv1a64:{hash:016x}")
}

fn compare_entry(expected: &Value, received: &Received<'_>) -> Vec<String> {
    let mut differences = Vec::new();
    if let Some(status) = expected.get("status").and_then(Value::as_u64) {
        if status != u64::from(received.status) {
            differences.push(format!(
                "status: expected {status}, got {}",
                received.status
            ));
        }
    }
    let saved_type = expected.get("content_type").and_then(Value::as_str);
    let actual_type = received.content_type.and_then(media_type);
    if let (Some(saved_type), Some(actual_type)) = (saved_type, &actual_type) {
        if saved_type != actual_type {
            differences.push(format!(
                "content type: expected {saved_type}, got {actual_type}"
            ));
        }
    }

    let actual = Body::read(received.body);
    if let Some(saved_json) = expected.get("json") {
        match &actual {
            Body::Json(value) => compare_value(saved_json, value, "body", &mut differences),
            other => differences.push(format!("body: expected JSON, got {}", other.describe())),
        }
    } else if let Some(saved_text) = expected.get("text").and_then(Value::as_str) {
        match &actual {
            Body::Text(text) => compare_text(saved_text, text, &mut differences),
            other => differences.push(format!("body: expected text, got {}", other.describe())),
        }
    } else if let Some(saved_digest) = expected.get("digest").and_then(Value::as_str) {
        let saved_bytes = expected.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        if digest(received.body) != saved_digest {
            differences.push(format!(
                "body: the content changed (expected {saved_bytes} bytes, got {})",
                received.body.len()
            ));
        }
    } else if !matches!(actual, Body::Empty) {
        differences.push(format!("body: expected no body, got {}", actual.describe()));
    }
    differences
}

impl Body {
    fn describe(&self) -> String {
        match self {
            Body::Empty => "no body".to_string(),
            Body::Json(_) => "JSON".to_string(),
            Body::Text(text) => format!("text ({})", preview_text(text)),
            Body::Opaque { bytes, .. } => format!("{bytes} bytes"),
        }
    }
}

fn compare_value(expected: &Value, actual: &Value, path: &str, differences: &mut Vec<String>) {
    if let Some(marker) = Marker::parse(expected) {
        if !marker.accepts(actual) {
            differences.push(format!(
                "{path}: expected {}, got {}",
                marker.describe(),
                preview(actual)
            ));
        }
        return;
    }
    match (expected, actual) {
        (Value::Object(saved), Value::Object(got)) => {
            for (key, saved_field) in saved {
                match got.get(key) {
                    Some(field) => {
                        compare_value(saved_field, field, &format!("{path}.{key}"), differences)
                    }
                    None => differences.push(format!("{path}.{key}: missing")),
                }
            }
            for key in got.keys().filter(|key| !saved.contains_key(*key)) {
                differences.push(format!("{path}.{key}: not in the snapshot"));
            }
        }
        (Value::Array(saved), Value::Array(got)) => {
            let (saved, expected_len) = match saved.last().and_then(items_left_out) {
                Some(left_out) => (&saved[..saved.len() - 1], saved.len() - 1 + left_out),
                None => (&saved[..], saved.len()),
            };
            if expected_len != got.len() {
                differences.push(format!(
                    "{path}: expected {expected_len} items, got {}",
                    got.len()
                ));
            }
            for (index, (saved_item, item)) in saved.iter().zip(got).enumerate() {
                compare_value(saved_item, item, &format!("{path}[{index}]"), differences);
            }
        }
        _ if expected == actual => {}
        _ => differences.push(format!(
            "{path}: expected {}, got {}",
            preview(expected),
            preview(actual)
        )),
    }
}

fn compare_text(expected: &str, actual: &str, differences: &mut Vec<String>) {
    if expected == actual {
        return;
    }
    let mut saved_lines = expected.lines();
    let mut lines = actual.lines();
    let mut number = 0usize;
    loop {
        number += 1;
        match (saved_lines.next(), lines.next()) {
            (Some(saved_line), Some(line)) if saved_line == line => {}
            (Some(saved_line), Some(line)) => {
                differences.push(format!(
                    "body line {number}: expected {}, got {}",
                    preview_text(saved_line),
                    preview_text(line)
                ));
                return;
            }
            (Some(_), None) | (None, Some(_)) => {
                differences.push(format!(
                    "body: expected {} lines, got {}",
                    expected.lines().count(),
                    actual.lines().count()
                ));
                return;
            }
            (None, None) => {
                differences.push("body: the line endings or trailing spaces changed".to_string());
                return;
            }
        }
    }
}

fn preview(value: &Value) -> String {
    match value {
        Value::String(text) => preview_text(text),
        Value::Array(items) => format!("an array of {} items", items.len()),
        Value::Object(fields) => format!("an object with {} fields", fields.len()),
        other => other.to_string(),
    }
}

fn preview_text(text: &str) -> String {
    let shown: String = text.chars().take(VALUE_PREVIEW_CHARS).collect();
    if shown.len() < text.len() {
        format!("{:?}...", shown)
    } else {
        format!("{:?}", shown)
    }
}

/// A saved value written as `<name>` stands for "any value of this kind".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Marker {
    Any,
    String,
    Number,
    Boolean,
    Array,
    Object,
    Uuid,
    DateTime,
    Timestamp,
    Jwt,
}

impl Marker {
    const ALL: [Marker; 10] = [
        Marker::Any,
        Marker::String,
        Marker::Number,
        Marker::Boolean,
        Marker::Array,
        Marker::Object,
        Marker::Uuid,
        Marker::DateTime,
        Marker::Timestamp,
        Marker::Jwt,
    ];

    fn text(self) -> &'static str {
        match self {
            Marker::Any => "<any>",
            Marker::String => "<string>",
            Marker::Number => "<number>",
            Marker::Boolean => "<boolean>",
            Marker::Array => "<array>",
            Marker::Object => "<object>",
            Marker::Uuid => "<uuid>",
            Marker::DateTime => "<date-time>",
            Marker::Timestamp => "<timestamp>",
            Marker::Jwt => "<jwt>",
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Marker::Any => "any value",
            Marker::String => "a string",
            Marker::Number => "a number",
            Marker::Boolean => "a boolean",
            Marker::Array => "an array",
            Marker::Object => "an object",
            Marker::Uuid => "a UUID",
            Marker::DateTime => "a date-time",
            Marker::Timestamp => "a timestamp",
            Marker::Jwt => "a JWT",
        }
    }

    fn parse(saved: &Value) -> Option<Marker> {
        let text = saved.as_str()?;
        Marker::ALL.into_iter().find(|marker| marker.text() == text)
    }

    fn accepts(self, value: &Value) -> bool {
        match self {
            Marker::Any => true,
            Marker::String => value.is_string(),
            Marker::Number | Marker::Timestamp => value.is_number(),
            Marker::Boolean => value.is_boolean(),
            Marker::Array => value.is_array(),
            Marker::Object => value.is_object(),
            Marker::Uuid => value.as_str().is_some_and(is_uuid),
            Marker::DateTime => value.as_str().is_some_and(is_date_time),
            Marker::Jwt => value.as_str().is_some_and(is_jwt),
        }
    }

    fn for_type_of(value: &Value) -> Marker {
        match value {
            Value::Null => Marker::Any,
            Value::Bool(_) => Marker::Boolean,
            Value::Number(_) => Marker::Number,
            Value::String(_) => Marker::String,
            Value::Array(_) => Marker::Array,
            Value::Object(_) => Marker::Object,
        }
    }

    /// Values that differ on every call even when nothing is wrong.
    fn for_changing_value(value: &Value, now: f64) -> Option<Marker> {
        match value {
            Value::String(text) if is_uuid(text) => Some(Marker::Uuid),
            Value::String(text) if is_date_time(text) => Some(Marker::DateTime),
            Value::String(text) if is_jwt(text) => Some(Marker::Jwt),
            Value::Number(number) => {
                let number = number.as_f64()?;
                let near_now = |seconds: f64| (seconds - now).abs() <= TIMESTAMP_WINDOW_SECS;
                (near_now(number) || near_now(number / 1000.0)).then_some(Marker::Timestamp)
            }
            _ => None,
        }
    }
}

fn is_uuid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 36
        && bytes.iter().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => *byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `2026-12-23T10:15:30`, with an optional fraction and zone; a space may stand for the `T`.
fn is_date_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    if bytes.len() < 19 || bytes.len() > 35 {
        return false;
    }
    let shape = b"dddd-dd-ddTdd:dd:dd";
    let head_fits = shape.iter().zip(bytes).all(|(want, byte)| match want {
        b'd' => byte.is_ascii_digit(),
        b'T' => *byte == b'T' || *byte == b' ',
        other => byte == other,
    });
    head_fits
        && bytes[19..]
            .iter()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'.' | b'Z' | b'+' | b'-' | b':'))
}

fn is_jwt(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    text.starts_with("eyJ")
        && parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        })
}

#[derive(Debug)]
struct PathSegment {
    text: String,
    is_index: bool,
}

impl PathSegment {
    fn key(key: &str) -> PathSegment {
        PathSegment {
            text: key.to_string(),
            is_index: false,
        }
    }

    fn index(index: usize) -> PathSegment {
        PathSegment {
            text: index.to_string(),
            is_index: true,
        }
    }
}

/// `name` is that field at any depth; `a.b`, `a.*.b` and `a.**.b` are paths from the top of the body.
#[derive(Debug)]
struct FieldPattern {
    segments: Vec<String>,
    at_any_depth: bool,
}

impl FieldPattern {
    fn parse(pattern: &str) -> FieldPattern {
        let segments: Vec<String> = pattern.trim().split('.').map(str::to_string).collect();
        let at_any_depth = segments.len() == 1 && segments[0] != "*" && segments[0] != "**";
        FieldPattern {
            segments,
            at_any_depth,
        }
    }

    fn matches(&self, path: &[PathSegment]) -> bool {
        if self.at_any_depth {
            return path
                .last()
                .is_some_and(|last| !last.is_index && last.text == self.segments[0]);
        }
        path_fits(&self.segments, path)
    }
}

/// An array index in the path may be skipped, so `items.stock` reaches `items[3].stock`.
fn path_fits(pattern: &[String], path: &[PathSegment]) -> bool {
    match (pattern.first(), path.first()) {
        (None, None) => true,
        (Some(any_depth), _) if any_depth == "**" => {
            path_fits(&pattern[1..], path) || (!path.is_empty() && path_fits(pattern, &path[1..]))
        }
        (Some(wanted), Some(segment)) => {
            let direct =
                (wanted == "*" || *wanted == segment.text) && path_fits(&pattern[1..], &path[1..]);
            direct || (segment.is_index && path_fits(pattern, &path[1..]))
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn store(mode: SnapshotMode, ignored: &[&str]) -> (tempfile::TempDir, SnapshotStore) {
        let dir = tempfile::tempdir().unwrap();
        let ignored: Vec<String> = ignored.iter().map(|s| s.to_string()).collect();
        let store = SnapshotStore::open(
            dir.path().join("__snapshots__/api.snap.json"),
            "__snapshots__/api.snap.json".to_string(),
            mode,
            &ignored,
        )
        .unwrap();
        (dir, store)
    }

    fn json_body(body: &str) -> Received<'_> {
        Received {
            status: 200,
            content_type: Some("application/json"),
            body: body.as_bytes(),
        }
    }

    #[test]
    fn a_saved_marker_accepts_any_value_of_its_kind() {
        let mut differences = Vec::new();
        compare_value(
            &json!({"id": "<number>", "note": "<any>", "tags": "<array>"}),
            &json!({"id": 7, "note": null, "tags": [1, 2]}),
            "body",
            &mut differences,
        );
        assert!(differences.is_empty(), "{differences:?}");

        compare_value(
            &json!({"id": "<number>"}),
            &json!({"id": "7"}),
            "body",
            &mut differences,
        );
        assert_eq!(differences, [r#"body.id: expected a number, got "7""#]);
    }

    #[test]
    fn a_field_pattern_reaches_through_arrays_and_wildcards() {
        let path = [
            PathSegment::key("items"),
            PathSegment::index(3),
            PathSegment::key("stock"),
        ];
        for fits in [
            "stock",
            "items.stock",
            "items.*.stock",
            "**.stock",
            "items.**",
        ] {
            assert!(FieldPattern::parse(fits).matches(&path), "{fits}");
        }
        for misses in ["items", "stock.items", "items.price", "price"] {
            assert!(!FieldPattern::parse(misses).matches(&path), "{misses}");
        }
    }

    #[test]
    fn many_differences_are_cut_short_with_a_count() {
        let (_dir, store) = store(SnapshotMode::Record, &[]);
        let before: Map<String, Value> = (0..20).map(|n| (format!("f{n}"), json!(n))).collect();
        let after: Map<String, Value> = (0..20).map(|n| (format!("f{n}"), json!(n + 1))).collect();
        store.check("r", &json_body(&Value::Object(before).to_string()));
        let (assertion, outcome) = store.check("r", &json_body(&Value::Object(after).to_string()));
        assert_eq!(outcome, SnapshotOutcome::Mismatch);
        let error = assertion.error.unwrap();
        assert_eq!(error.lines().count(), MAX_DIFFERENCES + 1);
        assert!(error.ends_with("and 8 more differences"), "{error}");
    }

    #[test]
    fn nothing_is_written_until_something_changes() {
        let (dir, store) = store(SnapshotMode::Record, &[]);
        store.save(false).unwrap();
        assert!(!dir.path().join("__snapshots__").exists());

        store.check("r", &json_body(r#"{"a":1}"#));
        store.save(false).unwrap();
        let text = std::fs::read_to_string(dir.path().join("__snapshots__/api.snap.json")).unwrap();
        assert!(text.ends_with("}\n"));
        assert!(text.contains("\"golden_snapshots\": 1"));
    }

    #[test]
    fn an_update_of_the_whole_collection_forgets_requests_that_are_gone() {
        let (dir, recorder) = store(SnapshotMode::Record, &[]);
        recorder.check("kept", &json_body("1"));
        recorder.check("removed", &json_body("2"));
        recorder.save(false).unwrap();

        let path = dir.path().join("__snapshots__/api.snap.json");
        let updater =
            SnapshotStore::open(path.clone(), "api".into(), SnapshotMode::Update, &[]).unwrap();
        updater.check("kept", &json_body("1"));
        updater.save(true).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(saved["requests"].as_object().unwrap().len(), 1);
        assert!(saved["requests"].get("kept").is_some());
    }

    #[test]
    fn a_large_or_binary_body_is_saved_as_a_digest() {
        let (_dir, store) = store(SnapshotMode::Record, &[]);
        let binary = [0xffu8, 0xfe, 0x00, 0x01];
        let received = |body| Received {
            status: 200,
            content_type: Some("application/octet-stream"),
            body,
        };
        assert_eq!(
            store.check("file", &received(&binary)).1,
            SnapshotOutcome::Written
        );
        assert_eq!(
            store.check("file", &received(&binary)).1,
            SnapshotOutcome::Matched
        );
        let (assertion, outcome) = store.check("file", &received(&[0xff, 0x00]));
        assert_eq!(outcome, SnapshotOutcome::Mismatch);
        assert_eq!(
            assertion.error.unwrap(),
            "body: the content changed (expected 4 bytes, got 2)"
        );
    }

    #[test]
    fn a_long_list_in_a_big_body_is_saved_as_its_first_items_and_a_count() {
        let (dir, store) = store(SnapshotMode::Record, &[]);
        let item = |n: usize| json!({"sku": format!("sku-{n}"), "note": "x".repeat(400)});
        let list = |count: usize| json!({"items": (0..count).map(item).collect::<Vec<_>>()});
        store.check("list", &json_body(&list(100).to_string()));
        store.save(false).unwrap();

        let text = std::fs::read_to_string(dir.path().join("__snapshots__/api.snap.json")).unwrap();
        assert!(text.len() < 4_000, "{} bytes", text.len());
        assert!(text.contains("<and 97 more items>"), "{text}");

        assert_eq!(
            store.check("list", &json_body(&list(100).to_string())).1,
            SnapshotOutcome::Matched
        );
        let (shorter, _) = store.check("list", &json_body(&list(99).to_string()));
        assert_eq!(
            shorter.error.unwrap(),
            "body.items: expected 100 items, got 99"
        );
        let mut changed = list(100);
        changed["items"][1]["sku"] = json!("other");
        let (first_items, _) = store.check("list", &json_body(&changed.to_string()));
        assert_eq!(
            first_items.error.unwrap(),
            r#"body.items[1].sku: expected "sku-1", got "other""#
        );
    }

    #[test]
    fn a_long_list_in_a_small_body_is_saved_whole() {
        let (_dir, store) = store(SnapshotMode::Record, &[]);
        let before = json!({"ids": (0..50).collect::<Vec<_>>()});
        let mut after = before.clone();
        after["ids"][40] = json!(-1);
        store.check("ids", &json_body(&before.to_string()));
        let (assertion, _) = store.check("ids", &json_body(&after.to_string()));
        assert_eq!(
            assertion.error.unwrap(),
            "body.ids[40]: expected 40, got -1"
        );
    }

    #[test]
    fn a_broken_snapshot_file_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("api.snap.json");
        std::fs::write(&path, "{ not json").unwrap();
        let error = SnapshotStore::open(path, "api.snap.json".into(), SnapshotMode::Record, &[])
            .unwrap_err();
        assert!(error.contains("api.snap.json is not valid JSON"), "{error}");
        assert!(error.contains("golden run --snapshot"), "{error}");
    }

    #[test]
    fn recognises_the_values_that_change_on_every_call() {
        assert!(is_uuid("3f2b8c1e-9a4d-4e21-b6f0-1c2d3e4f5a6b"));
        assert!(!is_uuid("3f2b8c1e9a4d4e21b6f01c2d3e4f5a6b"));
        assert!(is_date_time("2026-12-23T10:15:30Z"));
        assert!(is_date_time("2026-12-23 10:15:30.123+02:00"));
        assert!(!is_date_time("2026-12-23"));
        assert!(!is_date_time("2026-12-23T10:15:30 or so"));
        assert!(is_jwt("eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl"));
        assert!(!is_jwt("eyJhbGciOiJIUzI1NiJ9.only-two"));
        let now = 1_800_000_000.0;
        assert_eq!(
            Marker::for_changing_value(&json!(1_800_000_050_000u64), now),
            Some(Marker::Timestamp)
        );
        assert_eq!(Marker::for_changing_value(&json!(1_500_000_000), now), None);
        assert_eq!(Marker::for_changing_value(&json!(42), now), None);
    }
}
