//! The complete guest of `docs/guide/sandboxed-plugins.md`, unchanged.

use std::io::{BufRead as _, Write as _};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Request {
    method: String,
    route: String,
    path_params: Vec<(String, String)>,
}

#[derive(Serialize)]
struct Response<'a> {
    op: &'a str,
    status: u16,
    headers: Vec<(&'a str, &'a str)>,
    body_b64: String,
}

fn main() {
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line).is_err() {
        return;
    }
    let request: Request = match serde_json::from_str(&line) {
        Ok(request) => request,
        Err(_) => return,
    };

    let name = request
        .path_params
        .iter()
        .find(|(key, _)| key == "name")
        .map_or("world", |(_, value)| value.as_str());
    let status = if request.method == "GET" && request.route == "/hello/{name}" {
        200
    } else {
        404
    };

    let response = Response {
        op: "response",
        status,
        headers: vec![("content-type", "text/plain; charset=utf-8")],
        body_b64: base64::engine::general_purpose::STANDARD.encode(format!("hi {name}\n")),
    };
    let mut stdout = std::io::stdout().lock();
    let _ = writeln!(stdout, "{}", serde_json::to_string(&response).unwrap_or_default());
    let _ = stdout.flush();
}
