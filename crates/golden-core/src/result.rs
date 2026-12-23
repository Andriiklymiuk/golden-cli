//! Structured run results consumed by the CLI reporters (Spec 1) and TUI (Spec 2).

use serde::Serialize;

#[derive(Debug, Clone, Default, Serialize)]
pub struct RunResult {
    pub collections: Vec<CollectionResult>,
    pub totals: Totals,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Totals {
    pub requests: usize,
    pub failed_requests: usize,
    pub assertions: usize,
    pub failed_assertions: usize,
    pub total_ms: u128,
}

#[derive(Debug, Clone, Serialize)]
pub struct CollectionResult {
    pub name: String,
    pub iterations: Vec<Iteration>,
    pub stats: Vec<RequestStats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Iteration {
    pub index: u32,
    pub requests: Vec<RequestResult>,
}

#[derive(Debug, Clone, Default)]
pub struct RequestResult {
    pub name: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub time_ms: u128,
    pub assertions: Vec<Assertion>,
    pub error: Option<String>,
    /// `console.*` lines the request's scripts printed, in order.
    pub logs: Vec<String>,
    pub skipped: bool,
    /// Folder names and the request name joined by `/`; unique inside one collection.
    pub id: String,
    pub path: Vec<String>,
    pub line: Option<u32>,
    pub failure: Option<FailureDetail>,
    pub snapshot: Option<crate::snapshot::SnapshotOutcome>,
    /// The send, to the microsecond; `time_ms` rounds a fast local server down to 0.
    pub elapsed: std::time::Duration,
}

/// By hand: `passed` is computed, and the fields reports already had keep their order.
impl Serialize for RequestResult {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(None)?;
        map.serialize_entry("name", &self.name)?;
        map.serialize_entry("method", &self.method)?;
        map.serialize_entry("url", &self.url)?;
        map.serialize_entry("status", &self.status)?;
        map.serialize_entry("time_ms", &self.time_ms)?;
        map.serialize_entry("assertions", &self.assertions)?;
        map.serialize_entry("error", &self.error)?;
        if !self.logs.is_empty() {
            map.serialize_entry("logs", &self.logs)?;
        }
        if self.skipped {
            map.serialize_entry("skipped", &true)?;
        }
        map.serialize_entry("passed", &self.passed())?;
        if !self.id.is_empty() {
            map.serialize_entry("id", &self.id)?;
        }
        if !self.path.is_empty() {
            map.serialize_entry("path", &self.path)?;
        }
        if let Some(line) = self.line {
            map.serialize_entry("line", &line)?;
        }
        if let Some(failure) = &self.failure {
            map.serialize_entry("failure", failure)?;
        }
        if let Some(snapshot) = self.snapshot {
            map.serialize_entry("snapshot", snapshot.as_str())?;
        }
        map.end()
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct FailureDetail {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    pub request: SentRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<ReceivedResponse>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SentRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ReceivedResponse {
    pub status: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub body_truncated: bool,
}

impl RequestResult {
    /// A request failed when it could not be sent, a script broke, or it came
    /// back >= 400 with no test to say that status was expected.
    pub fn request_failed(&self) -> bool {
        self.error.is_some()
            || match self.status {
                None => !self.skipped,
                Some(status) => status >= 400 && self.assertions.is_empty(),
            }
    }

    pub fn passed(&self) -> bool {
        !self.request_failed() && self.assertions.iter().all(|a| a.passed)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Assertion {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestStats {
    pub name: String,
    pub avg_ms: f64,
    pub min_ms: u128,
    pub max_ms: u128,
}
