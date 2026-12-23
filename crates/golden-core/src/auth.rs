//! Postman `auth` blocks (bearer / basic / apikey / oauth2 access token),
//! inherited request -> folder -> collection, turned into headers or query params.

use std::collections::HashMap;

use base64::Engine;
use serde_json::Value;

use crate::model::{Header, Request, Url};
use crate::subst::substitute;

fn kind(auth: &Value) -> &str {
    auth.get("type").and_then(Value::as_str).unwrap_or("")
}

/// The auth a node really uses: its own block unless it is absent or `inherit`,
/// in which case the parent's. `noauth` stops the inheritance.
pub fn resolve<'a>(own: Option<&'a Value>, inherited: Option<&'a Value>) -> Option<&'a Value> {
    match own {
        Some(a) if !a.is_null() => match kind(a) {
            "" | "inherit" => inherited,
            "noauth" => None,
            _ => Some(a),
        },
        _ => inherited,
    }
}

/// Read one parameter of an auth block. Postman v2.1 stores `[{ key, value }]`,
/// v2.0 stores `{ key: value }`.
fn param(auth: &Value, name: &str) -> Option<String> {
    let block = auth.get(kind(auth))?;
    let raw = match block {
        Value::Array(list) => list
            .iter()
            .find(|p| p.get("key").and_then(Value::as_str) == Some(name))
            .and_then(|p| p.get("value")),
        Value::Object(map) => map.get(name),
        _ => None,
    }?;
    match raw {
        Value::String(s) => Some(s.clone()),
        Value::Null => None,
        other => Some(other.to_string()),
    }
}

fn has_header(req: &Request, name: &str, vars: &HashMap<String, String>) -> bool {
    req.header
        .iter()
        .any(|h| !h.disabled && substitute(&h.key, vars).eq_ignore_ascii_case(name))
}

fn add_header(req: &mut Request, name: &str, value: String, vars: &HashMap<String, String>) {
    if has_header(req, name, vars) {
        return;
    }
    req.header.push(Header {
        key: name.to_string(),
        value,
        disabled: false,
        extra: serde_json::Map::new(),
    });
}

fn add_query(req: &mut Request, name: &str, value: &str) {
    let raw = req.url.effective().to_string();
    let (base, fragment) = match raw.split_once('#') {
        Some((b, f)) => (b.to_string(), Some(f.to_string())),
        None => (raw, None),
    };
    let sep = if base.contains('?') { '&' } else { '?' };
    let mut out = format!("{base}{sep}{name}={value}");
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(&f);
    }
    req.url = Url::Raw(out);
}

/// A copy of `req` with `auth` applied. A header the request sets itself wins
/// over the one the auth block would add.
pub fn apply(req: &Request, auth: Option<&Value>, vars: &HashMap<String, String>) -> Request {
    let mut out = req.clone();
    let Some(auth) = auth else {
        return out;
    };
    let get = |name: &str| param(auth, name).map(|v| substitute(&v, vars));
    match kind(auth) {
        "bearer" => {
            if let Some(token) = get("token").filter(|t| !t.is_empty()) {
                add_header(&mut out, "Authorization", format!("Bearer {token}"), vars);
            }
        }
        "basic" => {
            let user = get("username").unwrap_or_default();
            let pass = get("password").unwrap_or_default();
            let encoded =
                base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
            add_header(&mut out, "Authorization", format!("Basic {encoded}"), vars);
        }
        "apikey" => {
            let key = get("key").unwrap_or_default();
            let value = get("value").unwrap_or_default();
            if !key.is_empty() {
                if get("in").as_deref() == Some("query") {
                    add_query(&mut out, &key, &value);
                } else {
                    add_header(&mut out, &key, value, vars);
                }
            }
        }
        "oauth2" => {
            if let Some(token) = get("accessToken").filter(|t| !t.is_empty()) {
                if get("addTokenTo").as_deref() == Some("queryParams") {
                    add_query(&mut out, "access_token", &token);
                } else {
                    let prefix = get("headerPrefix").unwrap_or_else(|| "Bearer".to_string());
                    let value = format!("{} {token}", prefix.trim()).trim().to_string();
                    add_header(&mut out, "Authorization", value, vars);
                }
            }
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn req(url: &str) -> Request {
        Request {
            method: "GET".into(),
            url: Url::Raw(url.into()),
            header: vec![],
            body: None,
            auth: None,
        }
    }

    fn vars() -> HashMap<String, String> {
        HashMap::from([("tok".to_string(), "abc".to_string())])
    }

    fn header<'a>(r: &'a Request, name: &str) -> Option<&'a str> {
        r.header
            .iter()
            .find(|h| h.key.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }

    #[test]
    fn bearer_adds_authorization_with_substituted_token() {
        let auth = json!({"type":"bearer","bearer":[{"key":"token","value":"{{tok}}"}]});
        let out = apply(&req("https://a.test"), Some(&auth), &vars());
        assert_eq!(header(&out, "authorization"), Some("Bearer abc"));
    }

    #[test]
    fn bearer_accepts_v2_0_object_form() {
        let auth = json!({"type":"bearer","bearer":{"token":"xyz"}});
        let out = apply(&req("https://a.test"), Some(&auth), &vars());
        assert_eq!(header(&out, "authorization"), Some("Bearer xyz"));
    }

    #[test]
    fn basic_encodes_after_substitution() {
        let auth = json!({"type":"basic","basic":[
            {"key":"username","value":"user"},{"key":"password","value":"{{tok}}"}]});
        let out = apply(&req("https://a.test"), Some(&auth), &vars());
        assert_eq!(header(&out, "authorization"), Some("Basic dXNlcjphYmM="));
    }

    #[test]
    fn apikey_goes_to_header_or_query() {
        let h = json!({"type":"apikey","apikey":[
            {"key":"key","value":"X-Api-Key"},{"key":"value","value":"{{tok}}"}]});
        let out = apply(&req("https://a.test"), Some(&h), &vars());
        assert_eq!(header(&out, "x-api-key"), Some("abc"));

        let q = json!({"type":"apikey","apikey":[
            {"key":"key","value":"api_key"},{"key":"value","value":"abc"},{"key":"in","value":"query"}]});
        let out = apply(&req("https://a.test/x?a=1#top"), Some(&q), &vars());
        assert_eq!(out.url.raw(), "https://a.test/x?a=1&api_key=abc#top");
    }

    #[test]
    fn oauth2_uses_access_token_and_prefix() {
        let auth = json!({"type":"oauth2","oauth2":[
            {"key":"accessToken","value":"t1"},{"key":"headerPrefix","value":"Token"}]});
        let out = apply(&req("https://a.test"), Some(&auth), &vars());
        assert_eq!(header(&out, "authorization"), Some("Token t1"));
    }

    #[test]
    fn explicit_header_wins() {
        let auth = json!({"type":"bearer","bearer":[{"key":"token","value":"abc"}]});
        let mut r = req("https://a.test");
        r.header.push(Header {
            key: "authorization".into(),
            value: "Bearer mine".into(),
            disabled: false,
            extra: serde_json::Map::new(),
        });
        let out = apply(&r, Some(&auth), &vars());
        assert_eq!(out.header.len(), 1);
        assert_eq!(header(&out, "authorization"), Some("Bearer mine"));
    }

    #[test]
    fn resolve_inherits_and_noauth_stops() {
        let parent = json!({"type":"bearer","bearer":[{"key":"token","value":"p"}]});
        let inherit = json!({"type":"inherit"});
        let none = json!({"type":"noauth"});
        let own = json!({"type":"basic","basic":[]});
        assert_eq!(resolve(None, Some(&parent)), Some(&parent));
        assert_eq!(resolve(Some(&inherit), Some(&parent)), Some(&parent));
        assert_eq!(resolve(Some(&none), Some(&parent)), None);
        assert_eq!(resolve(Some(&own), Some(&parent)), Some(&own));
    }
}
