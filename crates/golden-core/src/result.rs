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
}

#[derive(Debug, Clone, Serialize)]
pub struct Iteration {
    pub index: u32,
    pub requests: Vec<RequestResult>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RequestResult {
    pub name: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub time_ms: u128,
    pub assertions: Vec<Assertion>,
    pub error: Option<String>,
    /// `console.*` lines the request's scripts printed, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub logs: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub skipped: bool,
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
