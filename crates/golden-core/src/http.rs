//! HTTP execution via reqwest (blocking). Substitutes variables, maps errors.

use std::collections::HashMap;
use std::error::Error;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use reqwest::blocking::Client;
use reqwest::cookie::Jar;

use crate::model::{Body, Request};
use crate::subst::substitute;

#[derive(Debug, Clone, Default)]
pub struct HttpConfig {
    /// Disable TLS verification for ALL hosts (CLI --insecure).
    pub insecure: bool,
    /// Per-request timeout in milliseconds.
    pub timeout_ms: Option<u64>,
    pub no_cookies: bool,
    pub session: Option<Session>,
    pub snapshots: Option<Arc<crate::snapshot::SnapshotStore>>,
    pub retries: u32,
    /// Shared by every clone of this config, so a whole run counts its repeated sends in one place.
    pub retried: Arc<AtomicU32>,
    /// `None` is the default of 10 s; `Some(0)` waits as long as the system does.
    pub connect_timeout_ms: Option<u64>,
}

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const RETRY_PAUSE: Duration = Duration::from_millis(200);

impl HttpConfig {
    pub fn in_session(&self) -> HttpConfig {
        let mut bound = self.clone();
        if bound.session.is_none() {
            bound.session = Some(Session::new(!self.no_cookies, self.connect_timeout()));
        }
        bound
    }

    fn connect_timeout(&self) -> Option<Duration> {
        match self.connect_timeout_ms {
            None => Some(DEFAULT_CONNECT_TIMEOUT),
            Some(0) => None,
            Some(ms) => Some(Duration::from_millis(ms)),
        }
    }

    pub fn cookies_for(&self, url: &str) -> Vec<(String, String)> {
        use reqwest::cookie::CookieStore;
        let Some(jar) = self.session.as_ref().and_then(|s| s.0.cookies.as_ref()) else {
            return Vec::new();
        };
        let Ok(url) = reqwest::Url::parse(url) else {
            return Vec::new();
        };
        let Some(header) = jar.cookies(&url) else {
            return Vec::new();
        };
        header
            .to_str()
            .unwrap_or("")
            .split("; ")
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }
}

/// Sent unless the request sets its own; some servers refuse a request without one.
const DEFAULT_USER_AGENT: &str = "golden";

pub fn reason_phrase(status: u16) -> &'static str {
    reqwest::StatusCode::from_u16(status)
        .ok()
        .and_then(|code| code.canonical_reason())
        .unwrap_or("")
}

#[derive(Clone)]
pub struct Session(Arc<SessionState>);

struct SessionState {
    verified: OnceLock<Client>,
    unverified: OnceLock<Client>,
    cookies: Option<Arc<Jar>>,
    connect_timeout: Option<Duration>,
}

impl Session {
    fn new(keep_cookies: bool, connect_timeout: Option<Duration>) -> Self {
        Session(Arc::new(SessionState {
            verified: OnceLock::new(),
            unverified: OnceLock::new(),
            cookies: keep_cookies.then(|| Arc::new(Jar::default())),
            connect_timeout,
        }))
    }

    fn client(&self, insecure: bool) -> Result<Client, String> {
        let slot = if insecure {
            &self.0.unverified
        } else {
            &self.0.verified
        };
        if let Some(client) = slot.get() {
            return Ok(client.clone());
        }
        let built = build_client(insecure, self.0.cookies.clone(), self.0.connect_timeout)?;
        Ok(slot.get_or_init(|| built).clone())
    }
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("cookies", &self.0.cookies.is_some())
            .finish()
    }
}

fn build_client(
    insecure: bool,
    cookies: Option<Arc<Jar>>,
    connect_timeout: Option<Duration>,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .redirect(reqwest::redirect::Policy::limited(5))
        .danger_accept_invalid_certs(insecure);
    if let Some(limit) = connect_timeout {
        builder = builder.connect_timeout(limit);
    }
    if let Some(jar) = cookies {
        builder = builder.cookie_provider(jar);
    }
    builder.build().map_err(|e| e.to_string())
}

fn client_for(cfg: &HttpConfig, insecure: bool) -> Result<Client, String> {
    match &cfg.session {
        Some(session) => session.client(insecure),
        None => build_client(insecure, None, cfg.connect_timeout()),
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub time_ms: u128,
}

/// Send a request, substituting {{var}} in URL, headers and body.
/// Returns Err(message) on transport failure (ECONNREFUSED mapped to a friendly string).
pub fn send(
    req: &Request,
    vars: &HashMap<String, String>,
    cfg: &HttpConfig,
) -> Result<HttpResponse, String> {
    let mut repeats = 0;
    loop {
        match send_once(req, vars, cfg) {
            Ok(response) => return Ok(response),
            Err(failed) if failed.no_answer && repeats < cfg.retries => {
                repeats += 1;
                cfg.retried.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(RETRY_PAUSE * repeats);
            }
            Err(failed) => return Err(failed.message),
        }
    }
}

struct SendFailure {
    message: String,
    /// The server gave no answer, so sending again cannot repeat a side effect it reported.
    no_answer: bool,
}

impl From<String> for SendFailure {
    fn from(message: String) -> Self {
        SendFailure {
            message,
            no_answer: false,
        }
    }
}

fn no_answer(error: reqwest::Error) -> SendFailure {
    SendFailure {
        message: map_err(error),
        no_answer: true,
    }
}

fn send_once(
    req: &Request,
    vars: &HashMap<String, String>,
    cfg: &HttpConfig,
) -> Result<HttpResponse, SendFailure> {
    let url = substitute(&req.url.effective(), vars);
    check_url(&url)?;
    let insecure = cfg.insecure || is_localhost(&url);

    let client = client_for(cfg, insecure)?;

    let method = reqwest::Method::from_bytes(req.method.to_uppercase().as_bytes())
        .map_err(|e| e.to_string())?;
    let mut rb = client.request(method, &url);
    if let Some(ms) = cfg.timeout_ms {
        rb = rb.timeout(Duration::from_millis(ms));
    }

    for h in &req.header {
        if h.disabled {
            continue;
        }
        rb = rb.header(substitute(&h.key, vars), substitute(&h.value, vars));
    }

    if let Some(b) = &req.body {
        if !has_content_type(req, vars) {
            if let Some(content_type) = implied_content_type(b) {
                rb = rb.header("Content-Type", content_type);
            }
        }
        if b.mode == "formdata" {
            let plan = crate::multipart::plan_form(b, vars)?;
            let form = crate::multipart::build_reqwest_form(&plan)?;
            rb = rb.multipart(form);
        } else if let Some(payload) = build_body(b, vars) {
            rb = rb.body(payload);
        }
    }

    let start = Instant::now();
    let resp = rb.send().map_err(no_answer)?;
    let status = resp.status().as_u16();
    let headers = resp
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_string()))
        .collect();
    let body = resp.bytes().map_err(no_answer)?.to_vec();
    Ok(HttpResponse {
        status,
        headers,
        body,
        time_ms: start.elapsed().as_millis(),
    })
}

/// Build the request body, substituting variables.
/// `raw` is a serde_json::Value: a JSON string (typical) is taken as-is; an object/array
/// (some collections store the parsed body) is serialized to JSON text first. In both
/// cases `substitute` then does the single-pass walk + re-stringify (discrepancy #3).
fn build_body(b: &Body, vars: &HashMap<String, String>) -> Option<String> {
    match b.mode.as_str() {
        "graphql" => {
            let g = b.graphql.as_ref()?;
            let query = substitute(&g.query, vars);
            let variables = match &g.variables {
                Some(v) => {
                    let text = match v {
                        serde_json::Value::String(written_as_text) => written_as_text.clone(),
                        other => other.to_string(),
                    };
                    serde_json::from_str(&substitute(&text, vars))
                        .unwrap_or(serde_json::Value::Null)
                }
                None => serde_json::Value::Null,
            };
            Some(serde_json::json!({ "query": query, "variables": variables }).to_string())
        }
        "urlencoded" => Some(
            b.urlencoded
                .iter()
                .filter(|f| !f.disabled && !f.key.is_empty())
                .map(|f| {
                    format!(
                        "{}={}",
                        form_encode(&substitute(&f.key, vars)),
                        form_encode(&substitute(&f.value, vars))
                    )
                })
                .collect::<Vec<_>>()
                .join("&"),
        ),
        _ => b.raw.as_ref().map(|r| {
            let text = match r {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            substitute(&text, vars)
        }),
    }
}

fn implied_content_type(body: &Body) -> Option<&'static str> {
    match body.mode.as_str() {
        "urlencoded" => Some("application/x-www-form-urlencoded"),
        "graphql" => Some("application/json"),
        "raw" => match body.raw_language()? {
            "json" => Some("application/json"),
            "xml" => Some("application/xml"),
            "html" => Some("text/html"),
            "javascript" => Some("application/javascript"),
            "text" => Some("text/plain"),
            _ => None,
        },
        _ => None,
    }
}

pub fn body_text(req: &Request, vars: &HashMap<String, String>) -> Option<String> {
    let body = req.body.as_ref()?;
    if body.mode == "formdata" {
        let fields: Vec<String> = body
            .formdata
            .iter()
            .filter(|field| !field.disabled)
            .map(|field| substitute(&field.key, vars))
            .collect();
        return Some(format!("multipart fields: {}", fields.join(", ")));
    }
    build_body(body, vars)
}

fn has_content_type(req: &Request, vars: &HashMap<String, String>) -> bool {
    req.header
        .iter()
        .any(|h| !h.disabled && substitute(&h.key, vars).eq_ignore_ascii_case("content-type"))
}

fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Result of a file download.
#[derive(Debug, Clone)]
pub struct DownloadInfo {
    pub status: u16,
    pub bytes_written: u64,
    pub suggested_filename: Option<String>,
}

/// Stream a response body to `target`. Enforces `size_cap` (bytes) if set. On
/// overflow the partial file is removed and an Err is returned. Returns the
/// server-suggested filename (from Content-Disposition) for the caller to honor.
/// The existing `send` function is NOT changed; this is a separate path.
pub fn download_to_file(
    req: &Request,
    vars: &HashMap<String, String>,
    cfg: &HttpConfig,
    target: &Path,
    size_cap: Option<u64>,
) -> Result<DownloadInfo, String> {
    let url = substitute(&req.url.effective(), vars);
    let insecure = cfg.insecure || is_localhost(&url);
    let client = client_for(cfg, insecure)?;
    let method = reqwest::Method::from_bytes(req.method.to_uppercase().as_bytes())
        .map_err(|e| e.to_string())?;
    let mut rb = client.request(method, &url);
    if let Some(ms) = cfg.timeout_ms {
        rb = rb.timeout(Duration::from_millis(ms));
    }
    for h in &req.header {
        if h.disabled {
            continue;
        }
        rb = rb.header(substitute(&h.key, vars), substitute(&h.value, vars));
    }
    let mut resp = rb.send().map_err(map_err)?;
    let status = resp.status().as_u16();
    let suggested = resp
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .and_then(crate::download::filename_from_disposition);

    let mut file = std::fs::File::create(target).map_err(|e| e.to_string())?;
    let mut buf = [0u8; 8192];
    let mut total: u64 = 0;
    loop {
        let n = resp.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if let Some(cap) = size_cap {
            if total > cap {
                drop(file);
                let _ = std::fs::remove_file(target);
                return Err(format!("download exceeds size cap of {cap} bytes"));
            }
        }
        use std::io::Write;
        file.write_all(&buf[..n]).map_err(|e| e.to_string())?;
    }
    Ok(DownloadInfo {
        status,
        bytes_written: total,
        suggested_filename: suggested,
    })
}

fn check_url(url: &str) -> Result<(), String> {
    let Err(problem) = reqwest::Url::parse(url) else {
        return Ok(());
    };
    let unset = crate::subst::placeholders(url);
    if unset.is_empty() {
        return Err(format!(
            "URL `{url}` is not valid ({problem}). It needs a scheme and a host, like https://api.example.com/path"
        ));
    }
    let names = unset
        .iter()
        .map(|name| format!("`{name}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let verb = if unset.len() == 1 { "has" } else { "have" };
    Err(format!("URL `{url}` is not valid: {names} {verb} no value"))
}

fn is_localhost(url: &str) -> bool {
    let u = url.to_ascii_lowercase();
    u.starts_with("https://localhost") || u.starts_with("https://127.0.0.1")
}

fn map_err(e: reqwest::Error) -> String {
    if e.is_connect() && e.is_timeout() {
        return "Connection timed out: the host did not accept the connection".to_string();
    }
    // Build a full error string including all sources in the chain.
    let mut full = e.to_string();
    let mut src: Option<&dyn std::error::Error> = e.source();
    while let Some(s) = src {
        full.push_str(": ");
        full.push_str(&s.to_string());
        src = s.source();
    }

    if full.contains("Connection refused")
        || full.contains("connection refused")
        || full.contains("os error 61")
        || full.contains("tcp connect error")
    {
        return "Connection refused: Server not running or unreachable".to_string();
    }
    full
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Header, Request, Url};
    use httpmock::prelude::*;
    use std::collections::HashMap;
    use tempfile::tempdir;

    fn req(method: &str, url: &str) -> Request {
        Request {
            auth: None,
            method: method.into(),
            url: Url::Raw(url.into()),
            header: vec![],
            body: None,
        }
    }

    #[test]
    fn sends_get_and_captures_status_and_body() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(GET).path("/ping");
            then.status(200)
                .header("content-type", "application/json")
                .body("{\"ok\":true}");
        });
        let r = req("GET", &format!("{}/ping", server.base_url()));
        let resp = send(&r, &HashMap::new(), &HttpConfig::default()).unwrap();
        m.assert();
        assert_eq!(resp.status, 200);
        assert_eq!(String::from_utf8_lossy(&resp.body), "{\"ok\":true}");
    }

    #[test]
    fn substitutes_variables_in_url_and_headers() {
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(GET).path("/u/42").header("x-token", "secret");
            then.status(204);
        });
        let mut r = req("GET", &format!("{}/u/{{{{id}}}}", server.base_url()));
        r.header.push(Header {
            key: "X-Token".into(),
            value: "{{tok}}".into(),
            disabled: false,
            extra: serde_json::Map::new(),
        });
        let vars = HashMap::from([
            ("id".to_string(), "42".to_string()),
            ("tok".to_string(), "secret".to_string()),
        ]);
        let resp = send(&r, &vars, &HttpConfig::default()).unwrap();
        m.assert();
        assert_eq!(resp.status, 204);
    }

    #[test]
    fn maps_connection_refused() {
        // port 1 is reserved/unused; connection refused expected
        let r = req("GET", "http://127.0.0.1:1/nope");
        let err = send(&r, &HashMap::new(), &HttpConfig::default()).unwrap_err();
        assert!(err.contains("Connection refused"), "got: {err}");
    }

    #[test]
    fn downloads_body_to_file() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/file");
            then.status(200)
                .header("content-disposition", "attachment; filename=\"out.bin\"")
                .body("BINARYDATA");
        });
        let dir = tempdir().unwrap();
        let target = dir.path().join("out.bin");
        let r = req("GET", &format!("{}/file", server.base_url()));
        let info =
            download_to_file(&r, &HashMap::new(), &HttpConfig::default(), &target, None).unwrap();
        assert_eq!(info.status, 200);
        assert_eq!(info.bytes_written, 10);
        assert_eq!(std::fs::read(&target).unwrap(), b"BINARYDATA");
        assert_eq!(info.suggested_filename.as_deref(), Some("out.bin"));
    }

    #[test]
    fn download_respects_size_cap() {
        let server = MockServer::start();
        server.mock(|when, then| {
            when.method(GET).path("/big");
            then.status(200).body("0123456789");
        });
        let dir = tempdir().unwrap();
        let target = dir.path().join("big.bin");
        let r = req("GET", &format!("{}/big", server.base_url()));
        let err = download_to_file(
            &r,
            &HashMap::new(),
            &HttpConfig::default(),
            &target,
            Some(5),
        )
        .unwrap_err();
        assert!(err.contains("size cap"), "got: {err}");
        assert!(!target.exists(), "partial file should not remain");
    }

    #[test]
    fn sends_multipart_formdata_upload() {
        use crate::model::{Body, FormField};
        let server = MockServer::start();
        let m = server.mock(|when, then| {
            when.method(POST)
                .path("/upload")
                .header_exists("content-type"); // multipart boundary present
            then.status(201);
        });
        let dir = tempdir().unwrap();
        let fpath = dir.path().join("u.txt");
        std::fs::write(&fpath, b"file-bytes").unwrap();

        let mut r = req("POST", &format!("{}/upload", server.base_url()));
        r.body = Some(Body {
            options: None,
            mode: "formdata".into(),
            raw: None,
            graphql: None,
            urlencoded: Vec::new(),
            formdata: vec![
                FormField {
                    key: "name".into(),
                    kind: "text".into(),
                    value: "n".into(),
                    src: None,
                    disabled: false,
                },
                FormField {
                    key: "file".into(),
                    kind: "file".into(),
                    value: String::new(),
                    src: Some(fpath.to_str().unwrap().into()),
                    disabled: false,
                },
            ],
        });
        let resp = send(&r, &HashMap::new(), &HttpConfig::default()).unwrap();
        m.assert();
        assert_eq!(resp.status, 201);
    }
}
