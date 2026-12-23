//! A loopback HTTP server the offline fixtures run against, so the gate does
//! not depend on public hosts.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

use serde_json::{json, Map, Value};

pub struct LocalServer {
    pub base_url: String,
}

pub fn start() -> std::io::Result<LocalServer> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let base_url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || serve(stream));
        }
    });
    Ok(LocalServer { base_url })
}

struct Incoming {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn serve(mut stream: TcpStream) {
    let mut pending: Vec<u8> = Vec::new();
    while let Some(request) = read_request(&mut stream, &mut pending) {
        let reply = respond(&request);
        if stream.write_all(&reply).is_err() {
            return;
        }
    }
}

fn read_request(stream: &mut TcpStream, pending: &mut Vec<u8>) -> Option<Incoming> {
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
            break position;
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
        }
    };
    let head = String::from_utf8_lossy(&pending[..head_end]).to_string();
    pending.drain(..head_end + 4);

    let mut lines = head.split("\r\n");
    let mut request_line = lines.next()?.split(' ');
    let method = request_line.next()?.to_string();
    let target = request_line.next()?.to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let length = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    while pending.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return None,
            Ok(n) => pending.extend_from_slice(&chunk[..n]),
        }
    }
    let body = pending.drain(..length).collect();
    Some(Incoming {
        method,
        target,
        headers,
        body,
    })
}

fn respond(request: &Incoming) -> Vec<u8> {
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((request.target.as_str(), ""));
    match path {
        "/cookie/set" => reply(
            200,
            "application/json",
            &[("Set-Cookie", "sid=abc123; Path=/")],
            br#"{"ok":true}"#,
        ),
        "/redirect" => reply(302, "text/plain", &[("Location", "/echo")], b""),
        "/xml" => reply(
            200,
            "application/xml",
            &[],
            br#"<root><a>1</a><b x="2">t</b></root>"#,
        ),
        "/html" => reply(
            200,
            "text/html",
            &[],
            br#"<html><body><h1 class="t">Hi</h1></body></html>"#,
        ),
        "/created" => reply(201, "application/json", &[], br#"{"id":9}"#),
        "/missing" => reply(404, "application/json", &[], br#"{"error":"not found"}"#),
        _ if path.starts_with("/users/") => {
            let id: Value = path["/users/".len()..]
                .parse::<u64>()
                .map(Value::from)
                .unwrap_or_else(|_| Value::from(&path["/users/".len()..]));
            let body = json!({ "id": id, "name": "u" }).to_string();
            reply(200, "application/json", &[], body.as_bytes())
        }
        _ => {
            let mut headers = Map::new();
            for (name, value) in &request.headers {
                headers.insert(name.clone(), Value::from(value.clone()));
            }
            let body = json!({
                "method": request.method,
                "path": path,
                "query": parse_query(query),
                "headers": headers,
                "body": String::from_utf8_lossy(&request.body),
            })
            .to_string();
            reply(200, "application/json", &[], body.as_bytes())
        }
    }
}

fn parse_query(query: &str) -> Value {
    let mut out = Map::new();
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(key), Value::from(percent_decode(value)));
    }
    Value::Object(out)
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match u8::from_str_radix(&text[i + 1..i + 3], 16) {
                Ok(byte) => {
                    out.push(byte);
                    i += 3;
                }
                Err(_) => {
                    out.push(b'%');
                    i += 1;
                }
            },
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            other => {
                out.push(other);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

fn reply(status: u16, content_type: &str, extra: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        302 => "Found",
        404 => "Not Found",
        _ => "Unknown",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in extra {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    let mut out = head.into_bytes();
    out.extend_from_slice(body);
    out
}
