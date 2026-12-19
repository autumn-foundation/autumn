//! Talking to an Autumn app: URLs, cookies, requests.
//!
//! Everything but [`send`] is pure, so the tests check the exact requests the
//! client makes without a server.
//!
//! Autumn's CSRF check is a double submit: the server sets the `autumn-csrf`
//! cookie, and a mutating request echoes its value in `X-CSRF-Token` and
//! sends the cookie back. The client keeps every cookie the server sets, so a
//! session cookie travels the same way.

use std::fmt;
use std::time::Duration;

use autumn_view::ActionRef;
use autumn_view::wire::{self, Limits};

/// The cookie that carries Autumn's CSRF token.
pub const CSRF_COOKIE: &str = "autumn-csrf";

/// The header a mutating request echoes the token in.
pub const CSRF_HEADER: &str = "X-CSRF-Token";

/// The path the app answers actions on.
pub const ACTION_PATH: &str = "/_view/action";

/// The most cookies the client keeps. A server that sets more is ignored
/// past this, so a bad peer cannot grow the jar without bound.
pub const MAX_COOKIES: usize = 32;

/// Why a URL or a request could not be built or sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetError {
    /// The base URL is not `http://host[:port][/path]`.
    BadUrl(String),
    /// A path the server sent is not a path on the same app.
    NotLocal(String),
    /// The request did not complete: no connection, a timeout, a body over
    /// the limit.
    Transport(String),
    /// The server answered with a status other than 2xx.
    Status {
        /// The status code.
        code: u16,
        /// The start of the body, for the error panel.
        body: String,
    },
    /// The server answered 2xx, but not with JSON.
    NotJson(String),
    /// The JSON did not decode to what was asked for.
    Decode(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadUrl(url) => write!(
                f,
                "{url:?} is not an http:// URL (this client is built without TLS)"
            ),
            Self::NotLocal(path) => write!(f, "{path:?} is not a path on this app"),
            Self::Transport(err) => write!(f, "request failed: {err}"),
            Self::Status { code, body } if body.is_empty() => write!(f, "HTTP {code}"),
            Self::Status { code, body } => write!(f, "HTTP {code}: {body}"),
            Self::NotJson(content_type) => {
                write!(f, "expected application/json, got {content_type:?}")
            }
            Self::Decode(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for NetError {}

/// The scheme and authority of the app: `http://host:port`. Every path the
/// client requests is joined to it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin(String);

impl Origin {
    /// Split `url` into its origin and its path, query included. A URL with
    /// no path gets `/`.
    ///
    /// # Errors
    ///
    /// [`NetError::BadUrl`] for anything but `http://` with a non-empty host,
    /// and for a host part that holds a space, a control byte, `@` or `\`.
    pub fn split(url: &str) -> Result<(Self, String), NetError> {
        let bad = || NetError::BadUrl(url.to_owned());
        let rest = url.strip_prefix("http://").ok_or_else(bad)?;
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        if authority.is_empty()
            || authority
                .bytes()
                .any(|b| b.is_ascii_control() || matches!(b, b' ' | b'@' | b'\\'))
        {
            return Err(bad());
        }
        // A fragment never reaches the server.
        let tail = tail.split('#').next().unwrap_or_default();
        let path = if tail.starts_with('/') {
            tail.to_owned()
        } else {
            format!("/{tail}")
        };
        Ok((Self(format!("http://{authority}")), path))
    }

    /// The URL of `path` on this origin.
    ///
    /// # Errors
    ///
    /// [`NetError::NotLocal`] when `path` is not a path on the same app: it
    /// must start with one `/` and hold no `\` and no control byte, the rule
    /// `autumn_view` applies to links.
    pub fn join(&self, path: &str) -> Result<String, NetError> {
        if is_local_path(path) {
            Ok(format!("{}{path}", self.0))
        } else {
            Err(NetError::NotLocal(path.to_owned()))
        }
    }

    /// The origin as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A path on the same app: one leading `/`, no `\`, no control byte.
#[must_use]
pub fn is_local_path(path: &str) -> bool {
    path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path.bytes().any(|b| b.is_ascii_control())
}

/// One `Set-Cookie` header, reduced to what the client uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetCookie {
    /// The cookie's name.
    pub name: String,
    /// Its value, without surrounding quotes.
    pub value: String,
    /// Whether the header deletes the cookie: an empty value, or
    /// `Max-Age` of zero or less.
    pub removes: bool,
}

/// Read one `Set-Cookie` header value. Attributes other than `Max-Age` are
/// ignored: the client talks to one origin, and does not track expiry dates.
///
/// Returns `None` for a header with no `=`, an empty or invalid name, or a
/// value with a byte that cannot go back into a `Cookie` header.
#[must_use]
pub fn parse_set_cookie(header: &str) -> Option<SetCookie> {
    let mut parts = header.split(';');
    let (name, value) = parts.next()?.split_once('=')?;
    let name = name.trim();
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .unwrap_or(value);
    let token = |b: u8| b.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?={}".contains(&b);
    if name.is_empty() || !name.bytes().all(token) {
        return None;
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b',' | b';' | b'\\'))
    {
        return None;
    }
    let expired = parts.any(|attr| {
        attr.split_once('=').is_some_and(|(key, age)| {
            key.trim().eq_ignore_ascii_case("max-age")
                && age.trim().parse::<i64>().is_ok_and(|age| age <= 0)
        })
    });
    Some(SetCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        removes: expired || value.is_empty(),
    })
}

/// GET or POST.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    /// Read a screen.
    Get,
    /// Run an action.
    Post,
}

/// A request the client is about to send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The method.
    pub method: Method,
    /// The full URL.
    pub url: String,
    /// The headers, in order.
    pub headers: Vec<(&'static str, String)>,
    /// The body of a POST.
    pub body: Option<String>,
}

#[cfg(test)]
impl Request {
    /// The value of the first header named `name`, ignoring case.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// What came back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The status code.
    pub status: u16,
    /// The `Content-Type`, or empty.
    pub content_type: String,
    /// Every `Set-Cookie` header value.
    pub set_cookies: Vec<String>,
    /// The body.
    pub body: String,
}

impl Reply {
    /// The body, once the status is 2xx and the type is JSON.
    ///
    /// # Errors
    ///
    /// [`NetError::Status`] for a status other than 2xx, with the first 200
    /// characters of the body. [`NetError::NotJson`] for another content
    /// type.
    pub fn json(&self) -> Result<&str, NetError> {
        if !(200..300).contains(&self.status) {
            let body: String = self.body.trim().chars().take(200).collect();
            return Err(NetError::Status {
                code: self.status,
                body,
            });
        }
        let essence = self
            .content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        if !(essence.eq_ignore_ascii_case("application/json") || essence.ends_with("+json")) {
            return Err(NetError::NotJson(self.content_type.clone()));
        }
        Ok(&self.body)
    }
}

/// The client's side of a conversation with one app: its origin and the
/// cookies it set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    origin: Origin,
    cookies: Vec<(String, String)>,
}

impl Session {
    /// A session with no cookies yet.
    #[must_use]
    pub const fn new(origin: Origin) -> Self {
        Self {
            origin,
            cookies: Vec::new(),
        }
    }

    /// The app's origin.
    #[must_use]
    pub const fn origin(&self) -> &Origin {
        &self.origin
    }

    /// The CSRF token, once the server has set it.
    #[must_use]
    pub fn csrf_token(&self) -> Option<&str> {
        self.cookie(CSRF_COOKIE)
    }

    /// The value of cookie `name`.
    #[must_use]
    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.cookies
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The `Cookie` header that sends every cookie back, or `None` when
    /// there is none.
    #[must_use]
    pub fn cookie_header(&self) -> Option<String> {
        (!self.cookies.is_empty()).then(|| {
            self.cookies
                .iter()
                .map(|(n, v)| format!("{n}={v}"))
                .collect::<Vec<_>>()
                .join("; ")
        })
    }

    /// Keep what each `Set-Cookie` header value sets, and drop what it
    /// deletes. A header that does not parse is ignored.
    pub fn absorb<'a>(&mut self, headers: impl IntoIterator<Item = &'a str>) {
        for cookie in headers.into_iter().filter_map(parse_set_cookie) {
            let slot = self.cookies.iter().position(|(n, _)| *n == cookie.name);
            match (slot, cookie.removes) {
                (Some(i), true) => {
                    self.cookies.remove(i);
                }
                (Some(i), false) => self.cookies[i].1 = cookie.value,
                (None, false) if self.cookies.len() < MAX_COOKIES => {
                    self.cookies.push((cookie.name, cookie.value));
                }
                (None, _) => {}
            }
        }
    }

    /// A GET for the screen at `path`, asking for JSON.
    ///
    /// # Errors
    ///
    /// [`NetError::NotLocal`] when `path` is not a path on this app.
    pub fn screen(&self, path: &str) -> Result<Request, NetError> {
        let mut headers = vec![("Accept", "application/json".to_owned())];
        if let Some(cookies) = self.cookie_header() {
            headers.push(("Cookie", cookies));
        }
        Ok(Request {
            method: Method::Get,
            url: self.origin.join(path)?,
            headers,
            body: None,
        })
    }

    /// A POST of `action` to [`ACTION_PATH`], with the CSRF token and the
    /// cookies.
    ///
    /// # Errors
    ///
    /// [`NetError::Decode`] if the action does not encode, which serde does
    /// not do for an [`ActionRef`].
    pub fn action(&self, action: &ActionRef) -> Result<Request, NetError> {
        let body = wire::encode(action).map_err(|err| NetError::Decode(err.to_string()))?;
        let mut headers = vec![
            ("Accept", "application/json".to_owned()),
            ("Content-Type", "application/json".to_owned()),
        ];
        if let Some(cookies) = self.cookie_header() {
            headers.push(("Cookie", cookies));
        }
        if let Some(token) = self.csrf_token() {
            headers.push((CSRF_HEADER, token.to_owned()));
        }
        Ok(Request {
            method: Method::Post,
            url: self.origin.join(ACTION_PATH)?,
            headers,
            body: Some(body),
        })
    }
}

/// An HTTP agent with the client's settings: statuses as values, not
/// errors, a 15 second limit on each call, and no redirects. A redirect could
/// lead to another host, which would get the CSRF header and could answer
/// with a screen and a cookie of its own; a 3xx is shown as an error instead.
#[must_use]
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .max_redirects_will_error(false)
        .timeout_global(Some(Duration::from_secs(15)))
        .build()
        .into()
}

/// Send `request` and read the reply. It blocks; call it off the UI thread.
/// The body is read up to [`Limits::default`]'s byte bound, which the
/// decoders apply anyway.
///
/// # Errors
///
/// [`NetError::Transport`] when the request does not complete.
pub fn send(agent: &ureq::Agent, request: &Request) -> Result<Reply, NetError> {
    let transport = |err: ureq::Error| NetError::Transport(err.to_string());
    let mut response = match request.method {
        Method::Get => {
            let mut builder = agent.get(&request.url);
            for (name, value) in &request.headers {
                builder = builder.header(*name, value);
            }
            builder.call().map_err(transport)?
        }
        Method::Post => {
            let mut builder = agent.post(&request.url);
            for (name, value) in &request.headers {
                builder = builder.header(*name, value);
            }
            builder
                .send(request.body.as_deref().unwrap_or_default())
                .map_err(transport)?
        }
    };
    let headers = response.headers();
    let content_type = headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let set_cookies = headers
        .get_all("set-cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(str::to_owned)
        .collect();
    let limit = u64::try_from(Limits::default().max_bytes).unwrap_or(u64::MAX);
    let body = response
        .body_mut()
        .with_config()
        .limit(limit)
        .read_to_string()
        .map_err(transport)?;
    Ok(Reply {
        status: response.status().as_u16(),
        content_type,
        set_cookies,
        body,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session() -> Session {
        let (origin, _) = Origin::split("http://127.0.0.1:3000/").expect("valid url");
        Session::new(origin)
    }

    #[test]
    fn a_url_splits_into_origin_and_path() {
        let cases = [
            ("http://127.0.0.1:3000/", "http://127.0.0.1:3000", "/"),
            ("http://127.0.0.1:3000", "http://127.0.0.1:3000", "/"),
            (
                "http://localhost/tasks?done=1",
                "http://localhost",
                "/tasks?done=1",
            ),
            ("http://localhost?x=1", "http://localhost", "/?x=1"),
            ("http://localhost/a#frag", "http://localhost", "/a"),
        ];
        for (url, origin, path) in cases {
            let (o, p) = Origin::split(url).expect(url);
            assert_eq!((o.as_str(), p.as_str()), (origin, path), "{url}");
        }
    }

    #[test]
    fn urls_other_than_plain_http_are_refused() {
        for url in [
            "",
            "https://example.com/",
            "ftp://x/",
            "127.0.0.1:3000",
            "http://",
            "http:///path",
            "http://user@evil.test/",
            "http://a b/",
            "http://a\\b/",
        ] {
            assert!(
                matches!(Origin::split(url), Err(NetError::BadUrl(_))),
                "{url:?}"
            );
        }
    }

    #[test]
    fn paths_join_to_the_origin_and_foreign_ones_are_refused() {
        let s = session();
        assert_eq!(
            s.origin().join(ACTION_PATH).as_deref(),
            Ok("http://127.0.0.1:3000/_view/action")
        );
        assert_eq!(
            s.origin().join("/tasks?filter=open").as_deref(),
            Ok("http://127.0.0.1:3000/tasks?filter=open")
        );
        for path in [
            "",
            "tasks",
            "//evil.test/x",
            "http://evil.test/",
            "/a\\b",
            "/a\nb",
        ] {
            assert_eq!(
                s.origin().join(path),
                Err(NetError::NotLocal(path.to_owned())),
                "{path:?}"
            );
        }
    }

    #[test]
    fn set_cookie_reads_name_value_and_deletion() {
        assert_eq!(
            parse_set_cookie("autumn-csrf=abc123; Path=/; SameSite=Strict; HttpOnly"),
            Some(SetCookie {
                name: "autumn-csrf".into(),
                value: "abc123".into(),
                removes: false
            })
        );
        assert_eq!(
            parse_set_cookie("autumn-csrf=\"q-u.o_t~e\""),
            Some(SetCookie {
                name: "autumn-csrf".into(),
                value: "q-u.o_t~e".into(),
                removes: false
            })
        );
        let gone = parse_set_cookie("autumn-csrf=x; Max-Age=0; Path=/").expect("parses");
        assert!(gone.removes);
        let negative = parse_set_cookie("s=x; max-age=-1").expect("parses");
        assert!(negative.removes);
        let empty = parse_set_cookie("s=; Path=/").expect("parses");
        assert!(empty.removes);
        let kept = parse_set_cookie("s=x; Max-Age=3600").expect("parses");
        assert!(!kept.removes);
    }

    #[test]
    fn malformed_set_cookie_headers_are_ignored() {
        for header in [
            "",
            "novalue",
            "=x",
            "bad name=x",
            "a=b c",
            "a=b\r\nInjected: 1",
            "a=\u{e9}",
            "a;b=c",
        ] {
            assert_eq!(parse_set_cookie(header), None, "{header:?}");
        }
    }

    #[test]
    fn the_session_keeps_replaces_and_deletes_cookies() {
        let mut s = session();
        assert_eq!(s.csrf_token(), None);
        assert_eq!(s.cookie_header(), None);
        s.absorb(["autumn-csrf=t1; Path=/", "session=s1; HttpOnly", "junk"]);
        assert_eq!(s.csrf_token(), Some("t1"));
        assert_eq!(
            s.cookie_header().as_deref(),
            Some("autumn-csrf=t1; session=s1")
        );
        s.absorb(["autumn-csrf=t2"]);
        assert_eq!(s.csrf_token(), Some("t2"));
        s.absorb(["session=; Max-Age=0"]);
        assert_eq!(s.cookie_header().as_deref(), Some("autumn-csrf=t2"));
        // Deleting a cookie the client does not hold changes nothing.
        s.absorb(["other=x; Max-Age=0"]);
        assert_eq!(s.cookie_header().as_deref(), Some("autumn-csrf=t2"));
    }

    #[test]
    fn the_cookie_jar_is_bounded() {
        let mut s = session();
        let headers: Vec<String> = (0..MAX_COOKIES + 5).map(|i| format!("c{i}=v")).collect();
        s.absorb(headers.iter().map(String::as_str));
        assert_eq!(s.cookies.len(), MAX_COOKIES);
        // A cookie already held still updates once the jar is full.
        s.absorb(["c0=new"]);
        assert_eq!(s.cookie("c0"), Some("new"));
    }

    #[test]
    fn a_screen_request_asks_for_json_and_sends_cookies() {
        let mut s = session();
        let first = s.screen("/").expect("local");
        assert_eq!(first.method, Method::Get);
        assert_eq!(first.url, "http://127.0.0.1:3000/");
        assert_eq!(first.header("accept"), Some("application/json"));
        assert_eq!(first.header("cookie"), None);
        assert_eq!(first.body, None);

        s.absorb(["autumn-csrf=tok"]);
        let second = s.screen("/done").expect("local");
        assert_eq!(second.header("Cookie"), Some("autumn-csrf=tok"));
        // A GET is safe, so it carries no CSRF header.
        assert_eq!(second.header(CSRF_HEADER), None);
        assert!(s.screen("//evil.test").is_err());
    }

    #[test]
    fn an_action_request_posts_json_with_the_csrf_token() {
        let mut s = session();
        s.absorb(["autumn-csrf=tok; Path=/; SameSite=Strict"]);
        let action = ActionRef::new("task.toggle")
            .and_then(|a| a.with("id", "2"))
            .expect("valid action");
        let request = s.action(&action).expect("encodes");
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.url, "http://127.0.0.1:3000/_view/action");
        assert_eq!(request.header("Accept"), Some("application/json"));
        assert_eq!(request.header("Content-Type"), Some("application/json"));
        assert_eq!(request.header("Cookie"), Some("autumn-csrf=tok"));
        assert_eq!(request.header("x-csrf-token"), Some("tok"));
        assert_eq!(
            request.body.as_deref(),
            Some(r#"{"name":"task.toggle","fields":[["id","2"]]}"#)
        );
    }

    #[test]
    fn an_action_before_any_cookie_has_no_csrf_header() {
        let request = session()
            .action(&ActionRef::new("noop").expect("valid"))
            .expect("encodes");
        assert_eq!(request.header(CSRF_HEADER), None);
        assert_eq!(request.header("Cookie"), None);
    }

    #[test]
    fn a_reply_is_json_only_with_2xx_and_a_json_type() {
        let reply = |status, content_type: &str, body: &str| Reply {
            status,
            content_type: content_type.into(),
            set_cookies: Vec::new(),
            body: body.into(),
        };
        assert_eq!(reply(200, "application/json", "{}").json(), Ok("{}"));
        assert_eq!(
            reply(200, "application/json; charset=utf-8", "{}").json(),
            Ok("{}")
        );
        assert_eq!(
            reply(200, "application/problem+json", "{}").json(),
            Ok("{}")
        );
        assert_eq!(
            reply(200, "text/html", "<p>").json(),
            Err(NetError::NotJson("text/html".into()))
        );
        assert_eq!(
            reply(403, "text/plain", "CSRF token missing\n").json(),
            Err(NetError::Status {
                code: 403,
                body: "CSRF token missing".into()
            })
        );
        let long = "x".repeat(500);
        match reply(500, "text/plain", &long).json() {
            Err(NetError::Status { body, .. }) => assert_eq!(body.len(), 200),
            other => panic!("expected a status error, got {other:?}"),
        }
    }
}
