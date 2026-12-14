//! `golden import --from thunder`: a Thunder Client collection file
//! (`thunder-tests/collections/tc_col_*.json`) to a Postman v2.1 collection.

use serde_json::{json, Map, Value};

use crate::model::Collection;

const SCHEMA: &str = "https://schema.getpostman.com/json/collection/v2.1.0/collection.json";
const TOKEN_VAR: &str = "thunderAccessToken";

/// True when the JSON looks like a Thunder Client collection export.
pub fn is_thunder(value: &Value) -> bool {
    value.get("colName").is_some() && value.get("requests").is_some_and(Value::is_array)
}

fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn js(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

fn script(listen: &str, exec: Vec<String>) -> Value {
    json!({ "listen": listen, "script": { "type": "text/javascript", "exec": exec } })
}

/// Thunder system variables (`{{#guid}}`, `{{#number, 1, 9}}`) to Postman ones.
/// Ranged numbers have no Postman twin, so each becomes a pre-request variable.
fn convert_vars(input: &str, pre: &mut Vec<String>, counter: &mut usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{#") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 3..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let inner = &after[..end];
        let mut parts = inner.split(',').map(str::trim);
        let name = parts.next().unwrap_or("");
        let args: Vec<&str> = parts.collect();
        let replacement = match name {
            "guid" => "{{$guid}}".to_string(),
            "email" => "{{$randomEmail}}".to_string(),
            "string" => "{{$randomAlphaNumeric}}".to_string(),
            "bool" => "{{$randomBoolean}}".to_string(),
            "date" => "{{$timestamp}}".to_string(),
            "dateISO" => "{{$isoTimestamp}}".to_string(),
            "number" => {
                let lo: i64 = args.first().and_then(|a| a.parse().ok()).unwrap_or(1);
                let hi: i64 = args
                    .get(1)
                    .and_then(|a| a.parse().ok())
                    .unwrap_or(1_000_000);
                *counter += 1;
                let var = format!("randomNumber{counter}");
                pre.push(format!(
                    "pm.variables.set('{var}', Math.floor(Math.random() * {}) + {lo});",
                    (hi - lo + 1).max(1)
                ));
                format!("{{{{{var}}}}}")
            }
            _ => format!("{{{{#{inner}}}}}"),
        };
        out.push_str(&replacement);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// A Thunder test value as a JS literal: JSON when it parses as JSON, else a string.
fn literal(value: &str) -> String {
    match serde_json::from_str::<Value>(value) {
        Ok(v) if !value.trim().is_empty() => v.to_string(),
        _ => js(value),
    }
}

/// `{{name}}` -> `name`, when the whole value is one variable reference.
fn var_name(value: &str) -> Option<&str> {
    let v = value.trim();
    let inner = v.strip_prefix("{{")?.strip_suffix("}}")?;
    (!inner.is_empty() && !inner.contains(['{', '}'])).then_some(inner.trim())
}

fn compare(action: &str, actual: &str, expected: &str) -> Option<String> {
    Some(match action {
        "equal" => format!("pm.expect({actual}).to.eql({expected});"),
        "notequal" => format!("pm.expect({actual}).to.not.eql({expected});"),
        "contains" => format!("pm.expect({actual}).to.include({expected});"),
        "notcontains" => format!("pm.expect({actual}).to.not.include({expected});"),
        "<" => format!("pm.expect({actual}).to.be.below({expected});"),
        "<=" => format!("pm.expect({actual}).to.be.at.most({expected});"),
        ">" => format!("pm.expect({actual}).to.be.above({expected});"),
        ">=" => format!("pm.expect({actual}).to.be.at.least({expected});"),
        "count" => format!("pm.expect({actual}).to.have.lengthOf({expected});"),
        "type" | "istype" => format!("pm.expect({actual}).to.be.a({expected});"),
        "regex" => format!("pm.expect(String({actual})).to.match(new RegExp({expected}));"),
        _ => return None,
    })
}

fn wrap(name: &str, body: String) -> Vec<String> {
    vec![
        format!("pm.test({}, function () {{", js(name)),
        format!("  {body}"),
        "});".to_string(),
    ]
}

/// One Thunder test row to test-script lines. A row golden cannot express
/// becomes a comment, so nothing passes silently.
fn test_lines(test: &Value) -> Vec<String> {
    let kind = text(test, "type");
    let action = text(test, "action");
    let value = text(test, "value");
    let custom = text(test, "custom");
    let unsupported = || {
        vec![format!(
            "// golden import: Thunder test not converted: {kind} {custom} {action} {value}"
        )]
    };
    match kind {
        "res-code" => {
            if action == "equal" {
                if let Ok(code) = value.trim().parse::<u16>() {
                    return wrap(
                        &format!("Status code is {code}"),
                        format!("pm.response.to.have.status({code});"),
                    );
                }
            }
            compare(action, "pm.response.code", &literal(value))
                .map(|b| wrap(&format!("Status code {action} {value}"), b))
                .unwrap_or_else(unsupported)
        }
        "res-time" => compare(action, "pm.response.responseTime", &literal(value))
            .map(|b| wrap(&format!("Response time {action} {value}"), b))
            .unwrap_or_else(unsupported),
        "res-body" => match action {
            "schema" => {
                let schema = match var_name(value) {
                    Some(name) => format!("JSON.parse(pm.variables.get({}))", js(name)),
                    None => literal(value),
                };
                wrap(
                    "Body matches schema",
                    format!("pm.response.to.have.jsonSchema({schema});"),
                )
            }
            "isjson" => wrap(
                "Body is JSON",
                "pm.response.to.have.jsonBody();".to_string(),
            ),
            _ => compare(action, "pm.response.text()", &js(value))
                .map(|b| wrap(&format!("Body {action} {value}"), b))
                .unwrap_or_else(unsupported),
        },
        "Content-Type" | "res-header" | "header" => {
            let header = if kind == "Content-Type" {
                "Content-Type"
            } else {
                custom
            };
            compare(
                action,
                &format!("pm.response.headers.get({})", js(header)),
                &js(value),
            )
            .map(|b| wrap(&format!("Header {header} {action} {value}"), b))
            .unwrap_or_else(unsupported)
        }
        "json-query" => match custom.strip_prefix("json") {
            Some(path) if path.is_empty() || path.starts_with(['.', '[']) => compare(
                action,
                &format!("pm.response.json(){path}"),
                &literal(value),
            )
            .map(|b| wrap(&format!("{custom} {action} {value}"), b))
            .unwrap_or_else(unsupported),
            _ => unsupported(),
        },
        "set-env-var" => {
            let Some(name) = var_name(value) else {
                return unsupported();
            };
            let name = js(name);
            if let Some(path) = custom.strip_prefix("json") {
                if path.is_empty() || path.starts_with(['.', '[']) {
                    return vec![format!(
                        "pm.environment.set({name}, pm.response.json(){path});"
                    )];
                }
            }
            if let Some(header) = custom.strip_prefix("header.") {
                return vec![format!(
                    "pm.environment.set({name}, pm.response.headers.get({}));",
                    js(header)
                )];
            }
            match custom {
                "text" => vec![format!("pm.environment.set({name}, pm.response.text());")],
                "null" | "" => vec![format!("pm.environment.unset({name});")],
                other => vec![format!("pm.environment.set({name}, {});", js(other))],
            }
        }
        _ => unsupported(),
    }
}

fn param<'a>(block: &'a Value, key: &str) -> &'a str {
    block.get(key).and_then(Value::as_str).unwrap_or("")
}

/// A Thunder auth block to a Postman one. OAuth2 client-credentials has no
/// static Postman form, so it also returns the pre-request script that fetches
/// the token once per run.
fn convert_auth(auth: &Value) -> (Option<Value>, Option<Vec<String>>) {
    match text(auth, "type") {
        "bearer" => (
            Some(json!({ "type": "bearer", "bearer": [
                { "key": "token", "value": text(auth, "bearer"), "type": "string" }] })),
            None,
        ),
        "basic" => {
            let b = auth.get("basic").cloned().unwrap_or(Value::Null);
            (
                Some(json!({ "type": "basic", "basic": [
                    { "key": "username", "value": param(&b, "username"), "type": "string" },
                    { "key": "password", "value": param(&b, "password"), "type": "string" }] })),
                None,
            )
        }
        "apikey" => {
            let a = auth.get("apikey").cloned().unwrap_or(Value::Null);
            let place = if param(&a, "addTo") == "queryparams" {
                "query"
            } else {
                "header"
            };
            (
                Some(json!({ "type": "apikey", "apikey": [
                    { "key": "key", "value": param(&a, "key"), "type": "string" },
                    { "key": "value", "value": param(&a, "value"), "type": "string" },
                    { "key": "in", "value": place, "type": "string" }] })),
                None,
            )
        }
        "oauth2" => {
            let o = auth.get("oauth2").cloned().unwrap_or(Value::Null);
            let bearer = json!({ "type": "bearer", "bearer": [
                { "key": "token", "value": format!("{{{{{TOKEN_VAR}}}}}"), "type": "string" }] });
            if param(&o, "grantType") != "client_credentials" {
                return (Some(bearer), None);
            }
            let mut fields = vec!["{ key: 'grant_type', value: 'client_credentials' }".to_string()];
            for (name, key) in [
                ("audience", "audience"),
                ("scope", "scope"),
                ("resource", "resource"),
            ] {
                let v = param(&o, key);
                if !v.is_empty() {
                    fields.push(format!("{{ key: '{name}', value: v({}) }}", js(v)));
                }
            }
            let in_header = param(&o, "clientAuth") != "in-body";
            if !in_header {
                fields.push(format!(
                    "{{ key: 'client_id', value: v({}) }}",
                    js(param(&o, "clientId"))
                ));
                fields.push(format!(
                    "{{ key: 'client_secret', value: v({}) }}",
                    js(param(&o, "clientSecret"))
                ));
            }
            let mut exec = vec![
                format!("if (!pm.environment.get('{TOKEN_VAR}')) {{"),
                "  var v = function (s) { return pm.variables.replaceIn(s); };".to_string(),
                "  pm.sendRequest({".to_string(),
                format!("    url: v({}),", js(param(&o, "tokenUrl"))),
                "    method: 'POST',".to_string(),
            ];
            if in_header {
                exec.push(format!(
                    "    header: {{ Authorization: 'Basic ' + btoa(v({}) + ':' + v({})) }},",
                    js(param(&o, "clientId")),
                    js(param(&o, "clientSecret"))
                ));
            }
            exec.push("    body: { mode: 'urlencoded', urlencoded: [".to_string());
            for (i, f) in fields.iter().enumerate() {
                let comma = if i + 1 < fields.len() { "," } else { "" };
                exec.push(format!("      {f}{comma}"));
            }
            exec.extend([
                "    ] }".to_string(),
                "  }, function (err, res) {".to_string(),
                "    if (err) { throw err; }".to_string(),
                "    if (res.code >= 400) { throw new Error('token request failed: ' + res.code + ' ' + res.text()); }".to_string(),
                format!("    pm.environment.set('{TOKEN_VAR}', res.json().access_token);"),
                "  });".to_string(),
                "}".to_string(),
            ]);
            (Some(bearer), Some(exec))
        }
        "none" => (Some(json!({ "type": "noauth" })), None),
        _ => (None, None),
    }
}

fn convert_body(
    body: &Value,
    pre: &mut Vec<String>,
    counter: &mut usize,
) -> Option<(Value, Option<&'static str>)> {
    let fields = |pre: &mut Vec<String>, counter: &mut usize| -> Vec<Value> {
        body.get("form")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter(|f| !text(f, "name").is_empty())
                    .map(|f| {
                        let mut field = json!({
                            "key": text(f, "name"),
                            "value": convert_vars(text(f, "value"), pre, counter),
                        });
                        if f.get("isDisabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(false)
                        {
                            field["disabled"] = Value::Bool(true);
                        }
                        field
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let raw = convert_vars(text(body, "raw"), pre, counter);
    match text(body, "type") {
        "json" => Some((
            json!({ "mode": "raw", "raw": raw, "options": { "raw": { "language": "json" } } }),
            Some("application/json"),
        )),
        "xml" => Some((
            json!({ "mode": "raw", "raw": raw, "options": { "raw": { "language": "xml" } } }),
            Some("application/xml"),
        )),
        "text" => Some((json!({ "mode": "raw", "raw": raw }), Some("text/plain"))),
        "formencoded" => Some((
            json!({ "mode": "urlencoded", "urlencoded": fields(pre, counter) }),
            None,
        )),
        "formdata" => {
            let mut form: Vec<Value> = fields(pre, counter)
                .into_iter()
                .map(|mut f| {
                    f["type"] = Value::String("text".into());
                    f
                })
                .collect();
            if let Some(files) = body.get("files").and_then(Value::as_array) {
                for f in files.iter().filter(|f| !text(f, "name").is_empty()) {
                    form.push(
                        json!({ "key": text(f, "name"), "type": "file", "src": text(f, "value") }),
                    );
                }
            }
            Some((json!({ "mode": "formdata", "formdata": form }), None))
        }
        "graphql" => {
            let g = body.get("graphql").cloned().unwrap_or(Value::Null);
            let mut graphql = json!({ "query": convert_vars(text(&g, "query"), pre, counter) });
            let variables = text(&g, "variables");
            if !variables.trim().is_empty() {
                graphql["variables"] = serde_json::from_str(variables)
                    .unwrap_or_else(|_| Value::String(variables.to_string()));
            }
            Some((
                json!({ "mode": "graphql", "graphql": graphql }),
                Some("application/json"),
            ))
        }
        _ => None,
    }
}

fn convert_request(req: &Value, base_url: &str) -> Value {
    let mut pre: Vec<String> = Vec::new();
    let mut counter = 0usize;
    let raw_url = convert_vars(text(req, "url"), &mut pre, &mut counter);
    let absolute = raw_url.starts_with("http://")
        || raw_url.starts_with("https://")
        || raw_url.starts_with("{{");
    let url = if absolute {
        raw_url
    } else {
        format!("{base_url}{raw_url}")
    };

    let mut headers: Vec<Value> = req
        .get("headers")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter(|h| !text(h, "name").is_empty())
                .map(|h| {
                    let mut header = json!({
                        "key": text(h, "name"),
                        "value": convert_vars(text(h, "value"), &mut pre, &mut counter),
                    });
                    if h.get("isDisabled")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                    {
                        header["disabled"] = Value::Bool(true);
                    }
                    header
                })
                .collect()
        })
        .unwrap_or_default();

    let mut request = Map::new();
    request.insert("method".into(), json!(text(req, "method").to_uppercase()));
    if let Some(body) = req.get("body").filter(|b| b.is_object()) {
        if let Some((converted, content_type)) = convert_body(body, &mut pre, &mut counter) {
            let has_content_type = headers
                .iter()
                .any(|h| text(h, "key").eq_ignore_ascii_case("content-type"));
            if let (Some(ct), false) = (content_type, has_content_type) {
                headers.push(json!({ "key": "Content-Type", "value": ct }));
            }
            request.insert("body".into(), converted);
        }
    }
    request.insert("header".into(), Value::Array(headers));
    request.insert("url".into(), json!({ "raw": url }));
    if let Some(auth) = req.get("auth").filter(|a| a.is_object()) {
        if let (Some(converted), _) = convert_auth(auth) {
            request.insert("auth".into(), converted);
        }
    }

    let mut events = Vec::new();
    if !pre.is_empty() {
        events.push(script("prerequest", pre));
    }
    let tests: Vec<String> = req
        .get("tests")
        .and_then(Value::as_array)
        .map(|list| list.iter().flat_map(test_lines).collect())
        .unwrap_or_default();
    if !tests.is_empty() {
        events.push(script("test", tests));
    }

    let mut item = Map::new();
    item.insert("name".into(), json!(text(req, "name")));
    item.insert("request".into(), Value::Object(request));
    if !events.is_empty() {
        item.insert("event".into(), Value::Array(events));
    }
    Value::Object(item)
}

fn sort_key(v: &Value) -> f64 {
    v.get("sortNum").and_then(Value::as_f64).unwrap_or(0.0)
}

fn children(root: &Value, container: &str, base_url: &str, depth: usize) -> Vec<Value> {
    let empty = Vec::new();
    let in_container = |v: &&Value| text(v, "containerId") == container;
    let folders = root
        .get("folders")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let requests = root
        .get("requests")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let mut nodes: Vec<(f64, bool, &Value)> = folders
        .iter()
        .filter(in_container)
        .map(|f| (sort_key(f), true, f))
        .chain(
            requests
                .iter()
                .filter(in_container)
                .map(|r| (sort_key(r), false, r)),
        )
        .collect();
    nodes.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    nodes
        .into_iter()
        .map(|(_, is_folder, node)| {
            if !is_folder {
                return convert_request(node, base_url);
            }
            let id = text(node, "_id");
            let items = if depth < 32 && !id.is_empty() {
                children(root, id, base_url, depth + 1)
            } else {
                Vec::new()
            };
            let mut folder = Map::new();
            folder.insert("name".into(), json!(text(node, "name")));
            folder.insert("item".into(), Value::Array(items));
            if let Some(auth) = node.pointer("/settings/auth").filter(|a| a.is_object()) {
                if let (Some(converted), _) = convert_auth(auth) {
                    folder.insert("auth".into(), converted);
                }
            }
            Value::Object(folder)
        })
        .collect()
}

/// Convert a Thunder Client collection export. `name` overrides `colName`.
pub fn thunder_to_collection(json_text: &str, name: Option<&str>) -> Result<Collection, String> {
    let root: Value = serde_json::from_str(json_text).map_err(|e| format!("invalid JSON: {e}"))?;
    if !is_thunder(&root) {
        return Err("not a Thunder Client collection (expected colName + requests)".to_string());
    }
    let base_url = root
        .pointer("/settings/options/baseUrl")
        .and_then(Value::as_str)
        .unwrap_or("");
    let mut out = Map::new();
    out.insert(
        "info".into(),
        json!({ "name": name.unwrap_or_else(|| text(&root, "colName")), "schema": SCHEMA }),
    );
    out.insert(
        "item".into(),
        Value::Array(children(&root, "", base_url, 0)),
    );
    if let Some(auth) = root.pointer("/settings/auth").filter(|a| a.is_object()) {
        let (converted, pre) = convert_auth(auth);
        if let Some(a) = converted {
            out.insert("auth".into(), a);
        }
        if let Some(exec) = pre {
            out.insert("event".into(), json!([script("prerequest", exec)]));
        }
    }
    serde_json::from_value(Value::Object(out)).map_err(|e| format!("invalid collection: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{
      "colName": "shop",
      "folders": [
        { "_id": "f1", "name": "orders", "containerId": "", "sortNum": 20000 },
        { "_id": "f2", "name": "nested", "containerId": "f1", "sortNum": 5 }
      ],
      "settings": {
        "auth": { "type": "oauth2", "oauth2": {
          "grantType": "client_credentials", "tokenUrl": "{{ISSUER}}oauth/token",
          "clientId": "{{ID}}", "clientSecret": "{{SECRET}}",
          "clientAuth": "in-header", "audience": "{{AUD}}" } },
        "options": { "baseUrl": "{{BASE}}" }
      },
      "requests": [
        { "_id": "r2", "containerId": "f1", "name": "create", "url": "/orders", "method": "post",
          "sortNum": 10, "headers": [{ "name": "X-Trace", "value": "1" }],
          "body": { "type": "json", "raw": "{\"n\": {{#number, 5, 9}}}" },
          "tests": [
            { "type": "res-code", "action": "equal", "value": "201" },
            { "type": "res-body", "action": "schema", "value": "{{orderSchema}}" },
            { "type": "json-query", "custom": "json.items", "action": "count", "value": "2" },
            { "type": "set-env-var", "custom": "json.id", "action": "setto", "value": "{{orderId}}" },
            { "type": "mystery", "action": "x", "value": "y" }
          ] },
        { "_id": "r1", "containerId": "", "name": "status", "url": "/status", "method": "GET",
          "sortNum": 10000, "headers": [],
          "tests": [{ "type": "res-body", "action": "equal", "value": "Success" }] },
        { "_id": "r3", "containerId": "f2", "name": "abs", "url": "https://x.test/a?b=1",
          "method": "GET", "sortNum": 1, "headers": [], "tests": [],
          "auth": { "type": "bearer", "bearer": "{{tok}}" } }
      ]
    }"#;

    fn convert() -> Value {
        serde_json::to_value(thunder_to_collection(SAMPLE, None).unwrap()).unwrap()
    }

    fn exec(item: &Value, listen: &str) -> String {
        item["event"]
            .as_array()
            .and_then(|e| e.iter().find(|e| e["listen"] == listen))
            .map(|e| {
                e["script"]["exec"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|l| l.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default()
    }

    #[test]
    fn keeps_tree_order_and_prefixes_base_url() {
        let c = convert();
        assert_eq!(c["info"]["name"], "shop");
        assert_eq!(c["item"][0]["name"], "status");
        assert_eq!(c["item"][0]["request"]["url"]["raw"], "{{BASE}}/status");
        assert_eq!(c["item"][1]["name"], "orders");
        assert_eq!(c["item"][1]["item"][0]["name"], "nested");
        assert_eq!(c["item"][1]["item"][1]["name"], "create");
        let abs = &c["item"][1]["item"][0]["item"][0];
        assert_eq!(abs["request"]["url"]["raw"], "https://x.test/a?b=1");
        assert_eq!(abs["request"]["auth"]["type"], "bearer");
    }

    #[test]
    fn converts_body_random_number_and_tests() {
        let c = convert();
        let create = &c["item"][1]["item"][1];
        assert_eq!(create["request"]["method"], "POST");
        assert_eq!(
            create["request"]["body"]["raw"],
            "{\"n\": {{randomNumber1}}}"
        );
        let headers = create["request"]["header"].as_array().unwrap();
        assert!(headers.iter().any(|h| h["key"] == "Content-Type"));
        assert!(exec(create, "prerequest").contains("Math.random() * 5) + 5"));
        let tests = exec(create, "test");
        assert!(
            tests.contains("pm.response.to.have.status(201);"),
            "{tests}"
        );
        assert!(
            tests.contains("jsonSchema(JSON.parse(pm.variables.get(\"orderSchema\")))"),
            "{tests}"
        );
        assert!(
            tests.contains("pm.expect(pm.response.json().items).to.have.lengthOf(2);"),
            "{tests}"
        );
        assert!(
            tests.contains("pm.environment.set(\"orderId\", pm.response.json().id);"),
            "{tests}"
        );
        assert!(
            tests.contains("// golden import: Thunder test not converted: mystery"),
            "{tests}"
        );
        let status = exec(&c["item"][0], "test");
        assert!(
            status.contains("pm.expect(pm.response.text()).to.eql(\"Success\");"),
            "{status}"
        );
    }

    #[test]
    fn oauth2_client_credentials_becomes_bearer_plus_token_script() {
        let c = convert();
        assert_eq!(c["auth"]["type"], "bearer");
        assert_eq!(c["auth"]["bearer"][0]["value"], "{{thunderAccessToken}}");
        let pre = exec(&c, "prerequest");
        assert!(pre.contains("url: v(\"{{ISSUER}}oauth/token\")"), "{pre}");
        assert!(
            pre.contains("btoa(v(\"{{ID}}\") + ':' + v(\"{{SECRET}}\"))"),
            "{pre}"
        );
        assert!(
            pre.contains("{ key: 'audience', value: v(\"{{AUD}}\") }"),
            "{pre}"
        );
    }

    #[test]
    fn rejects_non_thunder_json() {
        assert!(thunder_to_collection(r#"{"info":{"name":"x"},"item":[]}"#, None).is_err());
    }
}
