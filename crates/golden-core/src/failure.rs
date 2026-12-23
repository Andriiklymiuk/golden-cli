//! What a failed request sent, what came back and what to try next; secrets masked, bodies capped.

use std::collections::HashMap;

use crate::http::HttpResponse;
use crate::model::Request;
use crate::result::{FailureDetail, ReceivedResponse, SentRequest};

const BODY_LIMIT: usize = 2000;
const MASK: &str = "***";

pub struct FailureContext<'a> {
    pub request: &'a Request,
    pub vars: &'a HashMap<String, String>,
    pub url: &'a str,
    pub sent_headers: &'a [(String, String)],
    pub response: Option<&'a HttpResponse>,
    pub error: Option<&'a str>,
}

pub fn describe(context: &FailureContext<'_>) -> FailureDetail {
    FailureDetail {
        hint: hint(context),
        request: SentRequest {
            method: context.request.method.clone(),
            url: context.url.to_string(),
            headers: masked_headers(context.sent_headers),
            body: crate::http::body_text(context.request, context.vars)
                .map(|body| capped(&masked_body(&body)).0),
        },
        response: context.response.map(|response| {
            let text = String::from_utf8_lossy(&response.body);
            let (body, body_truncated) = capped(&masked_body(&text));
            ReceivedResponse {
                status: response.status,
                status_text: crate::http::reason_phrase(response.status).to_string(),
                headers: masked_headers(&response.headers),
                body,
                body_truncated,
            }
        }),
    }
}

fn masked_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let hidden = crate::curl::is_sensitive_header(name)
                || crate::history::key_is_sensitive(name)
                || crate::curl::mask_value(value) == MASK;
            let shown = if hidden { MASK } else { value.as_str() };
            (name.clone(), shown.to_string())
        })
        .collect()
}

fn masked_body(body: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(mut parsed) if parsed.is_object() || parsed.is_array() => {
            crate::history::mask_json_value(&mut parsed);
            parsed.to_string()
        }
        _ => body.to_string(),
    }
}

fn capped(text: &str) -> (String, bool) {
    if text.len() <= BODY_LIMIT {
        return (text.to_string(), false);
    }
    let mut end = BODY_LIMIT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    (text[..end].to_string(), true)
}

fn hint(context: &FailureContext<'_>) -> Option<String> {
    let mut unresolved = crate::subst::placeholders(context.url);
    for (name, value) in context.sent_headers {
        for variable in crate::subst::placeholders(name)
            .into_iter()
            .chain(crate::subst::placeholders(value))
        {
            if !unresolved.contains(&variable) {
                unresolved.push(variable);
            }
        }
    }
    if !unresolved.is_empty() {
        let list = unresolved
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let first = &unresolved[0];
        let subject = if unresolved.len() == 1 {
            format!("Variable {list} has no value. Set it")
        } else {
            format!("Variables {list} have no value. Set them")
        };
        return Some(format!(
            "{subject} in a .env file (`{first}=...`), in the collection's variables, or in a script with pm.environment.set. `golden doctor` lists every variable that is missing."
        ));
    }

    if let Some(error) = context.error {
        let lower = error.to_ascii_lowercase();
        if lower.contains("script error") {
            return Some(
                "A script threw before all its tests ran. The message above is the JavaScript error; fix the script in the request, its folder or the collection.".to_string(),
            );
        }
        if lower.contains("refused") || lower.contains("unreachable") {
            return Some(format!(
                "Nothing answers at {}. Start the server, or fix the variable that builds this URL.",
                origin(context.url)
            ));
        }
        if lower.contains("connection timed out") {
            return Some(format!(
                "Nothing accepted the connection at {}. Check the host and port; `--connect-timeout <ms>` sets how long golden waits (10 s by default).",
                origin(context.url)
            ));
        }
        if lower.contains("timed out") || lower.contains("timeout") {
            return Some(
                "The server did not answer in time. Check that it is up; raise the limit with `--timeout <ms>` if it is just slow.".to_string(),
            );
        }
        if lower.contains("dns") || lower.contains("resolve") || lower.contains("lookup") {
            return Some(format!(
                "The host of {} does not resolve. Check the spelling and the variable that holds the host.",
                origin(context.url)
            ));
        }
        if lower.contains("certificate") || lower.contains("tls") || lower.contains("ssl") {
            return Some(
                "The TLS handshake failed. For a self-signed certificate on a test server, pass `--insecure`.".to_string(),
            );
        }
        if lower.contains("is not valid") {
            return Some(
                "The URL is not complete. It needs a scheme and a host, for example https://api.example.com/path.".to_string(),
            );
        }
        return None;
    }

    let status = context.response?.status;
    let sends_credentials = context.sent_headers.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("cookie")
    });
    match status {
        401 if sends_credentials => Some(
            "401: the server rejected the credentials that were sent. Check that the token or password variable holds a current value.".to_string(),
        ),
        401 => Some(
            "401: the request carried no credentials. Add an auth block to the request, its folder or the collection, or run the login request first.".to_string(),
        ),
        403 => Some(
            "403: the credentials are valid but may not do this. Check the account's role or the scope of the token.".to_string(),
        ),
        404 => Some(format!(
            "404: {} {} does not exist on the server. Check the path and any id variable in it.",
            context.request.method,
            path_of(context.url)
        )),
        405 => Some(format!(
            "405: the server does not accept {} on this path. Check the method.",
            context.request.method
        )),
        400 | 422 => Some(format!(
            "{status}: the server refused the request body or parameters. The response body above usually names the field."
        )),
        408 | 504 => Some(format!(
            "{status}: the server or a proxy timed out. Retry, or check the service behind it."
        )),
        429 => Some(
            "429: rate limited. Wait and retry, or lower the number of requests.".to_string(),
        ),
        500..=599 => Some(format!(
            "{status}: the server failed while handling the request. Read its logs; the request itself may be fine."
        )),
        _ => None,
    }
}

fn origin(url: &str) -> &str {
    let after_scheme = url.find("://").map(|at| at + 3).unwrap_or(0);
    match url[after_scheme..].find(['/', '?', '#']) {
        Some(end) => &url[..after_scheme + end],
        None => url,
    }
}

fn path_of(url: &str) -> &str {
    let rest = &url[origin(url).len()..];
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    if end == 0 {
        "/"
    } else {
        &rest[..end]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Url;

    fn request(method: &str) -> Request {
        serde_json::from_value(serde_json::json!({ "method": method, "url": "https://x" })).unwrap()
    }

    fn hint_for(
        url: &str,
        headers: &[(&str, &str)],
        status: Option<u16>,
        error: Option<&str>,
    ) -> Option<String> {
        let mut request = request("GET");
        request.url = Url::Raw(url.to_string());
        let sent: Vec<(String, String)> = headers
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        let response = status.map(|status| HttpResponse {
            status,
            headers: Vec::new(),
            body: Vec::new(),
            time_ms: 1,
        });
        hint(&FailureContext {
            request: &request,
            vars: &HashMap::new(),
            url,
            sent_headers: &sent,
            response: response.as_ref(),
            error,
        })
    }

    #[test]
    fn an_unset_variable_is_named_before_anything_else() {
        let hint = hint_for(
            "{{apiHost}}/users/{{ userId }}",
            &[],
            None,
            Some("builder error: relative URL without a base"),
        )
        .unwrap();
        assert!(
            hint.contains("Variables `apiHost`, `userId` have no value"),
            "{hint}"
        );
        let single = hint_for("{{apiHost}}/users", &[], None, None).unwrap();
        assert!(
            single.contains("Variable `apiHost` has no value"),
            "{single}"
        );
        assert!(hint.contains("apiHost=..."), "{hint}");
    }

    #[test]
    fn transport_errors_say_what_to_try() {
        let refused = hint_for(
            "http://127.0.0.1:9/a/b",
            &[],
            None,
            Some("Connection refused: Server not running or unreachable"),
        )
        .unwrap();
        assert!(refused.contains("http://127.0.0.1:9."), "{refused}");
        let slow = hint_for("http://h/a", &[], None, Some("operation timed out")).unwrap();
        assert!(slow.contains("--timeout"), "{slow}");
        let no_connection = hint_for(
            "http://10.9.9.9:81/a",
            &[],
            None,
            Some("Connection timed out: the host did not accept the connection"),
        )
        .unwrap();
        assert!(
            no_connection.contains("http://10.9.9.9:81")
                && no_connection.contains("--connect-timeout"),
            "{no_connection}"
        );
        let tls = hint_for("https://h/a", &[], None, Some("invalid peer certificate")).unwrap();
        assert!(tls.contains("--insecure"), "{tls}");
    }

    #[test]
    fn a_401_hint_depends_on_whether_credentials_went_out() {
        let with = hint_for(
            "http://h/a",
            &[("Authorization", "Bearer x")],
            Some(401),
            None,
        );
        assert!(with.unwrap().contains("rejected the credentials"));
        let without = hint_for("http://h/a", &[], Some(401), None);
        assert!(without.unwrap().contains("carried no credentials"));
    }

    #[test]
    fn a_404_hint_names_the_method_and_path() {
        let hint = hint_for("http://h:8080/users/7?x=1", &[], Some(404), None).unwrap();
        assert!(hint.contains("GET /users/7 does not exist"), "{hint}");
    }

    #[test]
    fn a_plain_assertion_failure_has_no_hint() {
        assert_eq!(hint_for("http://h/a", &[], Some(200), None), None);
    }

    #[test]
    fn long_bodies_are_cut_on_a_character_boundary() {
        let text = "é".repeat(BODY_LIMIT);
        let (cut, truncated) = capped(&text);
        assert!(truncated);
        assert!(cut.len() <= BODY_LIMIT);
        assert!(cut.chars().all(|c| c == 'é'));
    }

    #[test]
    fn secrets_are_masked_in_headers_and_json_bodies() {
        let headers = masked_headers(&[
            ("Authorization".into(), "Bearer abc".into()),
            ("X-Api-Key".into(), "k".into()),
            ("Accept".into(), "*/*".into()),
        ]);
        assert_eq!(headers[0].1, MASK);
        assert_eq!(headers[1].1, MASK);
        assert_eq!(headers[2].1, "*/*");
        let body = masked_body(r#"{"user":"a","password":"p","nested":{"access_token":"t"}}"#);
        assert!(!body.contains("\"p\"") && !body.contains("\"t\""), "{body}");
        assert!(body.contains("\"a\""), "{body}");
    }
}
