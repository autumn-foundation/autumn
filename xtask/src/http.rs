//! A small HTTP/1.1 client for the CI journeys that probe a local server.
//!
//! It sends one request on a new connection with `Connection: close`, and
//! reads the response to the end. It follows no redirect and has no TLS:
//! every server it talks to listens on a loopback address.

use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use anyhow::{Context, Result, bail};

/// One request.
#[derive(Debug, Clone)]
pub struct Request<'a> {
    /// `GET`, `POST`, and so on.
    pub method: &'a str,
    /// The path and query, starting with `/`.
    pub path: &'a str,
    /// The `Host` header. `None` sends the endpoint.
    pub host: Option<&'a str>,
    /// Extra headers.
    pub headers: Vec<(&'a str, String)>,
    /// The body. A non-empty body gets a `Content-Length`.
    pub body: &'a [u8],
}

impl<'a> Request<'a> {
    /// A `GET` of `path` with no extra header.
    #[must_use]
    pub const fn get(path: &'a str) -> Self {
        Self {
            method: "GET",
            path,
            host: None,
            headers: Vec::new(),
            body: &[],
        }
    }
}

/// A response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    /// The status code.
    pub status: u16,
    /// The status line and the header lines, as sent.
    pub head: String,
    /// The body, with any chunked encoding removed.
    pub body: Vec<u8>,
}

impl Response {
    /// The value of the first header named `name`, in any case.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim().eq_ignore_ascii_case(name).then(|| value.trim())
        })
    }

    /// The body as text, with each invalid byte replaced.
    #[must_use]
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Send `request` to `endpoint` (`host:port`).
///
/// # Errors
///
/// Returns an error when the connection fails, or the reply is not HTTP.
pub fn send(endpoint: &str, request: &Request<'_>, timeout: Duration) -> Result<Response> {
    let addr = endpoint
        .to_socket_addrs()
        .with_context(|| format!("resolving {endpoint}"))?
        .next()
        .with_context(|| format!("{endpoint} has no address"))?;
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .with_context(|| format!("connecting to {endpoint}"))?;
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
        request.method,
        request.path,
        request.host.unwrap_or(endpoint)
    );
    for (name, value) in &request.headers {
        let _ = write!(head, "{name}: {value}\r\n");
    }
    if !request.body.is_empty() {
        let _ = write!(head, "Content-Length: {}\r\n", request.body.len());
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(request.body)?;
    let mut reply = Vec::new();
    stream
        .read_to_end(&mut reply)
        .with_context(|| format!("reading the reply of {endpoint}"))?;
    parse(&reply)
}

/// Parse a whole HTTP/1.1 response.
///
/// # Errors
///
/// Returns an error when the reply has no head or no status code.
pub fn parse(reply: &[u8]) -> Result<Response> {
    let Some(split) = reply.windows(4).position(|w| w == b"\r\n\r\n") else {
        bail!("the reply has no end of head");
    };
    let head = String::from_utf8_lossy(&reply[..split]).into_owned();
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .with_context(|| format!("no status code in {head:?}"))?;
    let raw = &reply[split + 4..];
    let mut response = Response {
        status,
        head,
        body: Vec::new(),
    };
    response.body = if response
        .header("transfer-encoding")
        .is_some_and(|value| value.eq_ignore_ascii_case("chunked"))
    {
        dechunk(raw)?
    } else {
        raw.to_vec()
    };
    Ok(response)
}

/// Remove the chunked transfer encoding from `raw`.
fn dechunk(mut raw: &[u8]) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    loop {
        let Some(end) = raw.windows(2).position(|w| w == b"\r\n") else {
            bail!("a chunk has no size line");
        };
        let line = String::from_utf8_lossy(&raw[..end]);
        let size = line.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16)
            .with_context(|| format!("a bad chunk size {size:?}"))?;
        raw = &raw[end + 2..];
        if size == 0 {
            return Ok(body);
        }
        if raw.len() < size {
            bail!("a chunk is shorter than its size");
        }
        body.extend_from_slice(&raw[..size]);
        raw = raw.get(size + 2..).unwrap_or_default();
    }
}

#[cfg(test)]
pub mod test_server {
    //! A server that answers each connection with a function of the request.

    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// Serve on a free loopback port. `answer` gets the whole request and
    /// returns the whole reply. Returns the endpoint.
    pub fn serve(answer: impl Fn(&str) -> String + Send + 'static) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = listener.local_addr().expect("addr").to_string();
        std::thread::spawn(move || {
            for mut socket in listener.incoming().flatten() {
                let mut request = Vec::new();
                let mut buf = [0_u8; 4096];
                while let Ok(n) = socket.read(&mut buf) {
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("Content-Length: "))
                            .and_then(|n| n.parse::<usize>().ok())
                            .unwrap_or(0);
                        if body.len() >= length {
                            break;
                        }
                    }
                    if n == 0 {
                        break;
                    }
                }
                let reply = answer(&String::from_utf8_lossy(&request));
                let _ = socket.write_all(reply.as_bytes());
            }
        });
        endpoint
    }

    /// A reply with `status`, the extra header lines and `body`.
    #[must_use]
    pub fn reply(status: u16, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status} X\r\n{headers}content-length: {}\r\n\r\n{body}",
            body.len()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_reads_the_status_the_headers_and_a_chunked_body() {
        let plain = parse(b"HTTP/1.1 404 Not Found\r\nX-A: 1\r\n\r\nnope").expect("plain");
        assert_eq!(plain.status, 404);
        assert_eq!(plain.header("x-a"), Some("1"));
        assert_eq!(plain.header("x-b"), None);
        assert_eq!(plain.text(), "nope");
        let chunked = parse(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5;x=y\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        )
        .expect("chunked");
        assert_eq!(chunked.text(), "hello world");
        for bad in [
            &b"HTTP/1.1 200 OK"[..],
            b"garbage\r\n\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\nzz\r\n",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n9\r\nshort",
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
        ] {
            assert!(parse(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn send_writes_the_method_host_headers_and_body() {
        let endpoint =
            test_server::serve(|request| test_server::reply(201, "x-echo: yes\r\n", request));
        let mut request = Request::get("/p?q=1");
        request.method = "POST";
        request.host = Some("acme.localhost:1");
        request.headers.push(("x-sig", "v1=ab".to_owned()));
        request.body = b"msg=hi";
        let reply = send(&endpoint, &request, Duration::from_secs(5)).expect("a reply");
        assert_eq!(reply.status, 201);
        assert_eq!(reply.header("X-Echo"), Some("yes"));
        let echoed = reply.text();
        for needle in [
            "POST /p?q=1 HTTP/1.1",
            "Host: acme.localhost:1",
            "x-sig: v1=ab",
            "Content-Length: 6",
            "msg=hi",
        ] {
            assert!(echoed.contains(needle), "{needle}: {echoed}");
        }
        let plain = send(&endpoint, &Request::get("/"), Duration::from_secs(5)).expect("get");
        assert!(plain.text().contains(&format!("Host: {endpoint}")));
    }

    #[test]
    fn send_reports_a_refused_connection() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        let endpoint = listener.local_addr().expect("addr").to_string();
        drop(listener);
        assert!(send(&endpoint, &Request::get("/"), Duration::from_secs(2)).is_err());
        assert!(send("no-port", &Request::get("/"), Duration::from_secs(2)).is_err());
    }
}
