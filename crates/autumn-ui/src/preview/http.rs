//! Just enough HTTP/1.1 for a local preview: one request per connection.

use std::fmt::Write as _;
use std::io::{self, BufRead, Read, Write};

/// The most header bytes the preview reads before it refuses a request.
const MAX_HEAD_BYTES: usize = 64 * 1024;
/// The most body bytes the preview reads. A mock form post is small.
const MAX_BODY_BYTES: usize = 1024 * 1024;

/// One HTTP request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Request {
    /// The method, such as `GET`.
    pub method: String,
    /// The request target: the path and the query string.
    pub target: String,
    /// Each header, name in lower case.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Request {
    /// A request with no headers and no body.
    #[must_use]
    pub fn new(method: &str, target: &str) -> Self {
        Self {
            method: method.to_owned(),
            target: target.to_owned(),
            ..Self::default()
        }
    }

    /// Add a header.
    #[must_use]
    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .push((name.to_ascii_lowercase(), value.to_owned()));
        self
    }

    /// Set the body.
    #[must_use]
    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = body.into();
        self
    }

    /// The first value of the header `name`, any case.
    #[must_use]
    pub fn header_value(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The path, with no query string.
    #[must_use]
    pub fn path(&self) -> &str {
        self.target.split_once('?').map_or(&self.target, |(p, _)| p)
    }

    /// The query string, with no `?`.
    #[must_use]
    pub fn query(&self) -> &str {
        self.target.split_once('?').map_or("", |(_, q)| q)
    }
}

/// One HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// Each header, in the order it is sent.
    pub headers: Vec<(&'static str, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl Response {
    /// A response with one `Content-Type` header.
    #[must_use]
    pub fn new(status: u16, content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: vec![("Content-Type", content_type.to_owned())],
            body: body.into(),
        }
    }

    /// The first value of the header `name`, any case.
    #[must_use]
    pub fn header_value(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// The body as text, with bad UTF-8 replaced.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn bad(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

/// Read one request. A request with no `Content-Length` has no body.
///
/// # Errors
///
/// Returns an error on a read failure, a malformed request line or header,
/// or a head or body over the size limits.
pub fn read_request(stream: &mut impl BufRead) -> io::Result<Request> {
    let mut head = 0;
    let mut line = String::new();
    let mut next_line = |stream: &mut dyn BufRead, line: &mut String| -> io::Result<()> {
        line.clear();
        let n = Read::take(&mut *stream, MAX_HEAD_BYTES as u64).read_line(line)?;
        head += n;
        if n == 0 || head > MAX_HEAD_BYTES {
            return Err(bad("request head is missing or too large"));
        }
        Ok(())
    };
    next_line(stream, &mut line)?;
    let mut parts = line.split_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("malformed request line"));
    };
    if !version.starts_with("HTTP/1.") || !target.starts_with('/') {
        return Err(bad("unsupported request line"));
    }
    let mut request = Request::new(method, target);
    loop {
        next_line(stream, &mut line)?;
        let header = line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').ok_or_else(|| bad("bad header"))?;
        request = request.header(name.trim(), value.trim());
    }
    let length = match request.header_value("content-length") {
        Some(value) => value
            .parse::<usize>()
            .map_err(|_| bad("bad Content-Length"))?,
        None => 0,
    };
    if length > MAX_BODY_BYTES {
        return Err(bad("body too large"));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    request.body = body;
    Ok(request)
}

/// The reason phrase for the codes the preview sends.
const fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    }
}

/// Write `response` and close the exchange. `head_only` leaves out the body.
///
/// # Errors
///
/// Returns an error when the write fails.
pub fn write_response(
    stream: &mut impl Write,
    response: &Response,
    head_only: bool,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        reason(response.status)
    );
    for (name, value) in &response.headers {
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    let _ = write!(
        head,
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !head_only {
        stream.write_all(&response.body)?;
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(raw: &str) -> io::Result<Request> {
        read_request(&mut io::Cursor::new(raw.as_bytes().to_vec()))
    }

    #[test]
    fn reads_the_line_headers_and_body() {
        let request = parse(
            "POST /todos?x=1 HTTP/1.1\r\nHost: a\r\nHX-Target: #list\r\nContent-Length: 5\r\n\r\ntitle",
        )
        .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path(), "/todos");
        assert_eq!(request.query(), "x=1");
        assert_eq!(request.header_value("hx-target"), Some("#list"));
        assert_eq!(request.body, b"title");
    }

    #[test]
    fn refuses_malformed_and_oversized_requests() {
        assert!(parse("").is_err());
        assert!(parse("GET\r\n\r\n").is_err());
        assert!(parse("GET http://a/ HTTP/1.1\r\n\r\n").is_err());
        assert!(parse("GET / SPDY/3\r\n\r\n").is_err());
        assert!(parse("GET / HTTP/1.1\r\nno colon\r\n\r\n").is_err());
        assert!(parse("GET / HTTP/1.1\r\nContent-Length: x\r\n\r\n").is_err());
        assert!(parse("GET / HTTP/1.1\r\nContent-Length: 99999999\r\n\r\n").is_err());
        assert!(parse("GET / HTTP/1.1\r\nContent-Length: 4\r\n\r\nab").is_err());
        let long = format!(
            "GET / HTTP/1.1\r\nX: {}\r\n\r\n",
            "a".repeat(MAX_HEAD_BYTES)
        );
        assert!(parse(&long).is_err());
    }

    #[test]
    fn writes_status_headers_length_and_body() {
        let mut out = Vec::new();
        let response = Response::new(404, "text/plain", "gone");
        write_response(&mut out, &response, false).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.starts_with("HTTP/1.1 404 Not Found\r\n"), "{text}");
        assert!(text.contains("Content-Type: text/plain\r\n"));
        assert!(text.contains("Content-Length: 4\r\n"));
        assert!(text.ends_with("\r\n\r\ngone"));

        let mut out = Vec::new();
        write_response(&mut out, &response, true).unwrap();
        assert!(String::from_utf8(out).unwrap().ends_with("\r\n\r\n"));
    }

    #[test]
    fn every_sent_status_has_its_reason() {
        for (code, word) in [
            (200, "OK"),
            (400, "Bad Request"),
            (404, "Not Found"),
            (405, "Method Not Allowed"),
            (500, "Internal Server Error"),
        ] {
            assert_eq!(reason(code), word);
        }
    }
}
