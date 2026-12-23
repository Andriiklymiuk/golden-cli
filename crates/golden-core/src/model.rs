//! Postman v2.1 collection structs. Unknown fields are preserved for round-trip safety.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Collection {
    pub info: Info,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variable: Vec<Variable>,
    #[serde(default)]
    pub item: Vec<Item>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Info {
    pub name: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Variable {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// A tree node: a folder if `item` is set, a request if `request` is set.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Item {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<Vec<Item>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<Request>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event: Vec<Event>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
    #[serde(skip)]
    pub source: Option<ItemSource>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ItemSource {
    /// Folder names and the item name joined by `/`, with `#n` on a repeated sibling name.
    pub address: String,
    pub line: Option<u32>,
}

impl Item {
    pub fn is_folder(&self) -> bool {
        self.item.is_some()
    }
    pub fn is_request(&self) -> bool {
        self.request.is_some()
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Request {
    pub method: String,
    #[serde(default)]
    pub header: Vec<Header>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<Body>,
    pub url: Url,
    /// Postman auth block, kept as-is so it round-trips; see `crate::auth`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub enum Url {
    Raw(String),
    Parsed {
        raw: String,
        #[serde(flatten)]
        extra: serde_json::Map<String, serde_json::Value>,
    },
}

impl Url {
    pub fn raw(&self) -> &str {
        match self {
            Url::Raw(s) => s,
            Url::Parsed { raw, .. } => raw,
        }
    }

    /// The URL as sent: `:name` path variables filled in, disabled query parameters dropped.
    pub fn effective(&self) -> std::borrow::Cow<'_, str> {
        let Url::Parsed { raw, extra } = self else {
            return std::borrow::Cow::Borrowed(self.raw());
        };
        let mut out = std::borrow::Cow::Borrowed(raw.as_str());
        if let Some(variables) = extra.get("variable").and_then(|v| v.as_array()) {
            for variable in variables {
                let Some(key) = variable.get("key").and_then(|k| k.as_str()) else {
                    continue;
                };
                let value = match variable.get("value") {
                    Some(serde_json::Value::String(text)) => text.clone(),
                    Some(serde_json::Value::Null) | None => String::new(),
                    Some(other) => other.to_string(),
                };
                if let Some(filled) = fill_path_variable(&out, key, &value) {
                    out = std::borrow::Cow::Owned(filled);
                }
            }
        }
        if let Some(query) = extra.get("query").and_then(|q| q.as_array()) {
            for parameter in query {
                let disabled = parameter
                    .get("disabled")
                    .and_then(|d| d.as_bool())
                    .unwrap_or(false);
                let Some(key) = parameter.get("key").and_then(|k| k.as_str()) else {
                    continue;
                };
                if !disabled {
                    continue;
                }
                let value = parameter.get("value").and_then(|v| v.as_str());
                if let Some(pruned) = drop_query_parameter(&out, key, value) {
                    out = std::borrow::Cow::Owned(pruned);
                }
            }
        }
        out
    }
}

fn split_at_query(url: &str) -> (&str, &str) {
    match url.find(['?', '#']) {
        Some(position) => url.split_at(position),
        None => (url, ""),
    }
}

fn fill_path_variable(url: &str, key: &str, value: &str) -> Option<String> {
    let (path, rest) = split_at_query(url);
    let placeholder = format!(":{key}");
    if !path.split('/').any(|segment| segment == placeholder) {
        return None;
    }
    let filled: Vec<&str> = path
        .split('/')
        .map(|segment| {
            if segment == placeholder {
                value
            } else {
                segment
            }
        })
        .collect();
    Some(format!("{}{rest}", filled.join("/")))
}

fn drop_query_parameter(url: &str, key: &str, value: Option<&str>) -> Option<String> {
    let (path, rest) = split_at_query(url);
    let query_and_fragment = rest.strip_prefix('?')?;
    let (query, fragment) = match query_and_fragment.find('#') {
        Some(position) => query_and_fragment.split_at(position),
        None => (query_and_fragment, ""),
    };
    let mut pairs: Vec<&str> = query.split('&').collect();
    let position = pairs.iter().position(|pair| {
        let (pair_key, pair_value) = pair.split_once('=').unwrap_or((pair, ""));
        pair_key == key && value.is_none_or(|expected| expected == pair_value)
    })?;
    pairs.remove(position);
    let separator = if pairs.is_empty() { "" } else { "?" };
    Some(format!("{path}{separator}{}{fragment}", pairs.join("&")))
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Header {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Body {
    /// Postman body mode ("raw" | "graphql" | "formdata" | ...). Optional: real
    /// extension exports frequently emit an empty `"body": {}` with no mode;
    /// default "" round-trips back to `{}` and `build_body` sends no body.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    /// Can be a JSON string (typical) or a JSON object (some editors serialize the parsed body).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub graphql: Option<Graphql>,
    /// Multipart form-data fields (Postman body.mode = "formdata").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub formdata: Vec<FormField>,
    /// Form fields (Postman body.mode = "urlencoded").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urlencoded: Vec<UrlencodedField>,
    /// Kept as-is so it round-trips; `options.raw.language` picks the content type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<serde_json::Value>,
}

impl Body {
    pub fn raw_language(&self) -> Option<&str> {
        self.options.as_ref()?.get("raw")?.get("language")?.as_str()
    }
}

/// An application/x-www-form-urlencoded field.
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct UrlencodedField {
    pub key: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// A multipart/form-data field. `kind` is "text" (use `value`) or "file" (use `src`).
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FormField {
    pub key: String,
    #[serde(rename = "type", default = "default_field_type")]
    pub kind: String,
    #[serde(default)]
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub src: Option<String>,
    #[serde(default)]
    pub disabled: bool,
}

fn default_field_type() -> String {
    "text".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Graphql {
    #[serde(default)]
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variables: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Event {
    pub listen: String, // "prerequest" | "test"
    pub script: Script,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct Script {
    #[serde(rename = "type", default, skip_serializing_if = "Option::is_none")]
    pub script_type: Option<String>,
    #[serde(default)]
    pub exec: Vec<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed_url(json: &str) -> Url {
        serde_json::from_str(json).unwrap()
    }

    #[test]
    fn effective_url_fills_path_variables() {
        let url = parsed_url(
            r#"{ "raw": "{{base}}/users/:id/posts/:postId?expand=:id",
                 "variable": [{ "key": "id", "value": "42" }, { "key": "postId", "value": "{{post}}" }] }"#,
        );
        assert_eq!(
            url.effective(),
            "{{base}}/users/42/posts/{{post}}?expand=:id"
        );
    }

    #[test]
    fn effective_url_leaves_ports_and_unknown_placeholders_alone() {
        let url = parsed_url(
            r#"{ "raw": "http://host:8080/a/:missing", "variable": [{ "key": "id", "value": "1" }] }"#,
        );
        assert_eq!(url.effective(), "http://host:8080/a/:missing");
    }

    #[test]
    fn effective_url_drops_disabled_query_parameters() {
        let url = parsed_url(
            r#"{ "raw": "https://x/y?a=1&b=2&c=3#top",
                 "query": [{ "key": "a", "value": "1" }, { "key": "b", "value": "2", "disabled": true }] }"#,
        );
        assert_eq!(url.effective(), "https://x/y?a=1&c=3#top");
        let only = parsed_url(
            r#"{ "raw": "https://x/y?b=2", "query": [{ "key": "b", "value": "2", "disabled": true }] }"#,
        );
        assert_eq!(only.effective(), "https://x/y");
    }

    #[test]
    fn body_options_round_trip_and_expose_the_raw_language() {
        let json = r#"{"mode":"raw","raw":"{}","options":{"raw":{"language":"json"}}}"#;
        let body: Body = serde_json::from_str(json).unwrap();
        assert_eq!(body.raw_language(), Some("json"));
        assert_eq!(serde_json::to_string(&body).unwrap(), json);
    }

    #[test]
    fn round_trip_preserves_script_type_variable_type_and_absent_graphql_vars() {
        let json = r#"{
          "info": { "name": "RT", "_postman_id": "abc", "schema": "s" },
          "variable": [{ "key": "k", "value": "v", "type": "string" }],
          "item": [
            { "name": "r", "request": {
                "method": "POST",
                "url": { "raw": "https://x/g", "host": ["x"], "path": ["g"] },
                "header": [{ "key": "H", "value": "1", "type": "text" }],
                "body": { "mode": "graphql", "graphql": { "query": "{a}" } }
              },
              "event": [{ "listen": "test", "script": { "exec": ["x"], "type": "text/javascript" } }],
              "response": []
            }
          ]
        }"#;
        let v_in: serde_json::Value = serde_json::from_str(json).unwrap();
        let c: Collection = serde_json::from_str(json).unwrap();
        let out = serde_json::to_string(&c).unwrap();
        let v_out: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v_in, v_out,
            "re-serialized JSON must be value-equal to input"
        );
    }

    #[test]
    fn parses_minimal_collection_with_folder_and_request() {
        let json = r#"{
          "info": { "name": "Sample" },
          "variable": [{ "key": "base", "value": "https://api.test" }],
          "item": [
            { "name": "auth", "item": [
              { "name": "login", "request": {
                  "method": "POST",
                  "url": "{{base}}/login",
                  "header": [{ "key": "Content-Type", "value": "application/json" }],
                  "body": { "mode": "raw", "raw": "{\"u\":\"x\"}" }
              }}
            ]}
          ]
        }"#;
        let c: Collection = serde_json::from_str(json).unwrap();
        assert_eq!(c.info.name, "Sample");
        assert_eq!(c.variable[0].key, "base");
        let folder = &c.item[0];
        assert_eq!(folder.name, "auth");
        assert!(folder.is_folder());
        let req_item = &folder.item.as_ref().unwrap()[0];
        assert!(req_item.is_request());
        let req = req_item.request.as_ref().unwrap();
        assert_eq!(req.method, "POST");
        assert_eq!(req.url.raw(), "{{base}}/login");
        assert_eq!(req.header[0].key, "Content-Type");
    }

    #[test]
    fn url_can_be_object() {
        let json = r#"{"method":"GET","url":{"raw":"https://x/y","host":["x"],"path":["y"]}}"#;
        let r: Request = serde_json::from_str(json).unwrap();
        assert_eq!(r.url.raw(), "https://x/y");
    }

    #[test]
    fn parses_repo_sample_collection() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../collections/sample-collection.json"
        );
        let raw = std::fs::read_to_string(path).expect("sample collection present");
        let c: Collection = serde_json::from_str(&raw).expect("parses");
        assert!(!c.item.is_empty());
        // round-trip serializes without panicking
        let _ = serde_json::to_string(&c).unwrap();
    }

    #[test]
    fn parses_empty_body_object_and_round_trips_to_empty() {
        // Real extension exports frequently emit `"body": {}` with no `mode`.
        // The model must accept it (mode defaults to "") and round-trip back to `{}`.
        let req: Request =
            serde_json::from_str(r#"{"method":"GET","url":"https://x/y","body":{}}"#)
                .expect("body without mode must parse");
        let body = req.body.expect("body present");
        assert_eq!(body.mode, "");
        let out = serde_json::to_value(&body).unwrap();
        assert_eq!(
            out,
            serde_json::json!({}),
            "empty body must re-serialize as {{}}"
        );
    }
}
