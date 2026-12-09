//! ETag-based conditional GET helpers for HTML and JSON handlers.
//!
//! Autumn makes conditional `GET` a one-liner via [`fresh_when`] and the
//! [`EtagLayer`] middleware. Together they give a framework app three layers
//! of "don't do work twice":
//!
//! | Layer | Mechanism | Scope |
//! |-------|-----------|-------|
//! | Server render skip | `#[cached]` | avoid running the handler |
//! | Network skip | `fresh_when` / [`EtagLayer`] | avoid retransmitting the body |
//! | Static skip | ISR / `#[static_get]` | serve pre-rendered bytes |
//!
//! # Quick start
//!
//! ## HTML handler (Maud)
//!
//! ```rust,no_run
//! use autumn_web::etag::fresh_when;
//! use autumn_web::prelude::*;
//!
//! #[get("/posts/{id}")]
//! async fn show(id: Path<i64>, headers: http::HeaderMap, mut db: Db) -> AutumnResult<impl IntoResponse> {
//!     // post.etag() is derived from #[lock_version] — no manual hashing.
//!     // let post = Post::find(*id, &mut db).await?;
//!     // Ok(fresh_when(&headers, post.etag()).or(html! { h1 { (post.title) } }))
//!     Ok(StatusCode::OK)
//! }
//! ```
//!
//! ## JSON handler
//!
//! ```rust,no_run
//! use autumn_web::etag::fresh_when;
//! use autumn_web::prelude::*;
//!
//! #[get("/api/posts/{id}")]
//! async fn show_json(id: Path<i64>, headers: http::HeaderMap, mut db: Db) -> AutumnResult<impl IntoResponse> {
//!     // let post = Post::find(*id, &mut db).await?;
//!     // Ok(fresh_when(&headers, post.etag()).or(Json(post)))
//!     Ok(StatusCode::OK)
//! }
//! ```
//!
//! # htmx polling pattern
//!
//! ```html
//! <div hx-get="/posts/1" hx-trigger="every 5s" hx-swap="outerHTML">
//!   <!-- content -->
//! </div>
//! ```
//!
//! With `fresh_when` protecting the handler, unchanged polls return `304`
//! with zero body bytes and cost < 2 ms end-to-end.

use std::collections::hash_map::DefaultHasher;
use std::future::Future;
use std::hash::{Hash, Hasher};
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use axum::body::Body;
use axum::response::{IntoResponse, IntoResponseParts, Response as AxumResponse, ResponseParts};
use futures::stream::StreamExt as _;
use http::header::{
    CACHE_CONTROL, CONTENT_LOCATION, DATE, ETAG, EXPIRES, IF_MODIFIED_SINCE, IF_NONE_MATCH,
    LAST_MODIFIED, SET_COOKIE, VARY,
};
use http::{HeaderMap, HeaderValue, Response, StatusCode};
use http_body_util::BodyExt;
use sha2::Digest as _;
use tower::{Layer, Service};

// ── ETag type ─────────────────────────────────────────────────────────────────

/// A validated HTTP `ETag` value.
///
/// The inner string is the *opaque tag* — without surrounding quotes or the
/// `W/` weak prefix. [`ETag::header_value`] produces the correctly formatted
/// `ETag` header value (e.g. `W/"abc123"` for a weak `ETag`).
///
/// # Creating an `ETag`
///
/// Most callers should use the [`IntoETag`] blanket conversions rather than
/// constructing an `ETag` directly:
///
/// ```rust
/// use autumn_web::etag::{ETag, IntoETag};
///
/// let e1: ETag = "abc".into_etag();       // strong, from str
/// let e2: ETag = 42_i64.into_etag();      // strong, from lock_version
/// let e3: ETag = String::from("v2").into_etag();
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ETag {
    tag: String,
    weak: bool,
}

impl ETag {
    /// Construct a **strong** `ETag` from any tag string.
    ///
    /// Strong `ETag`s assert byte-for-byte equivalence. The tag must not
    /// contain `"`. If it does, the `ETag` never matches.
    #[must_use]
    pub fn strong(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            weak: false,
        }
    }

    /// Construct a **weak** `ETag` from any tag string.
    ///
    /// Weak `ETag`s (prefixed `W/`) assert semantic equivalence: same content,
    /// possibly different encoding. Use them when the response can vary by
    /// `Accept-Encoding` or when comparing bodies with minor byte differences.
    /// The tag must not contain `"`. If it does, the `ETag` never matches.
    #[must_use]
    pub fn weak(tag: impl Into<String>) -> Self {
        Self {
            tag: tag.into(),
            weak: true,
        }
    }

    /// Returns the opaque tag value (no quotes, no `W/` prefix).
    #[must_use]
    pub fn tag(&self) -> &str {
        &self.tag
    }

    /// Returns `true` if this is a weak `ETag`.
    #[must_use]
    pub const fn is_weak(&self) -> bool {
        self.weak
    }

    /// Formats this `ETag` as an HTTP header value.
    ///
    /// - Strong: `"<tag>"`
    /// - Weak: `W/"<tag>"`
    #[must_use]
    pub fn header_value(&self) -> HeaderValue {
        let formatted = if self.weak {
            format!("W/\"{}\"", self.tag)
        } else {
            format!("\"{}\"", self.tag)
        };
        // `from_bytes` keeps obs-text (bytes from 0x80) that `from_str`
        // rejects since `http` 1.6, so a non-ASCII tag still round-trips.
        HeaderValue::from_bytes(formatted.as_bytes())
            .unwrap_or_else(|_| HeaderValue::from_static(""))
    }

    /// Returns `true` if one raw `If-None-Match` field matches this `ETag`.
    #[cfg(test)]
    fn matches_if_none_match(&self, if_none_match: &str) -> bool {
        fields_match(Some(&self.tag), [Some(if_none_match)])
    }
}

/// Returns `true` if the `If-None-Match` fields match `tag`.
///
/// Uses weak comparison (RFC 9110 §8.8.3.2). It parses each field
/// separately, so a malformed field cannot hide a match in a different
/// field. `*` matches only when no field has a tag (RFC 9110 §13.1.2).
/// A `None` field is not UTF-8. A `None` tag is a current `ETag` that
/// the parser cannot read: only `*` matches it.
fn fields_match<'a>(tag: Option<&str>, fields: impl IntoIterator<Item = Option<&'a str>>) -> bool {
    let (mut star, mut tags, mut matched) = (false, false, false);
    for field in fields {
        match field.map(|f| f.trim_matches(OWS)) {
            Some("*") => star = true,
            Some("") => {}
            Some(list) => {
                tags = true;
                matched =
                    matched || tag.is_some_and(|tag| entity_tags(list).any(|t| t == Some(tag)));
            }
            None => tags = true,
        }
    }
    if star { !tags } else { matched }
}

/// Returns the tag of a response `ETag` value (RFC 9110 §8.8.3).
///
/// The value must be exactly one quoted entity-tag. This parser is strict:
/// it does not accept a list, a stray comma, or a tag without quotes.
fn single_tag(value: &str) -> Option<&str> {
    let value = value.trim_matches(OWS);
    let quoted = value.strip_prefix("W/").unwrap_or(value);
    let tag = quoted.strip_prefix('"')?.strip_suffix('"')?;
    (!tag.contains('"')).then_some(tag)
}

/// HTTP optional whitespace (RFC 9110 §5.6.3): only SP and HTAB.
const OWS: [char; 2] = [' ', '\t'];

/// Reads a header value as UTF-8. Unlike `to_str`, this keeps obs-text.
fn header_str(value: &HeaderValue) -> Option<&str> {
    std::str::from_utf8(value.as_bytes()).ok()
}

/// Splits an `If-None-Match` list into opaque tags (RFC 9110 §13.1.2).
///
/// A comma in quotes is part of the tag. A malformed member gives `None`,
/// so it never matches. The parser also accepts a tag without quotes,
/// because some clients send this form.
fn entity_tags(list: &str) -> impl Iterator<Item = Option<&str>> {
    let mut rest = list;
    std::iter::from_fn(move || {
        rest = rest.trim_start_matches(|c| OWS.contains(&c) || c == ',');
        if rest.is_empty() {
            return None;
        }
        let member = rest.strip_prefix("W/").unwrap_or(rest);
        let Some(quoted) = member.strip_prefix('"') else {
            let end = member.find(',').unwrap_or(member.len());
            let tag = member[..end].trim_end_matches(OWS);
            rest = &member[end..];
            return Some((!tag.is_empty() && !tag.contains('"')).then_some(tag));
        };
        let Some(close) = quoted.find('"') else {
            rest = "";
            return Some(None);
        };
        let after = quoted[close + 1..].trim_start_matches(OWS);
        if after.is_empty() || after.starts_with(',') {
            rest = after;
            return Some(Some(&quoted[..close]));
        }
        // Text after the closing quote makes the member malformed: skip to the next comma.
        rest = after.find(',').map_or("", |end| &after[end..]);
        Some(None)
    })
}

// ── IntoETag trait ────────────────────────────────────────────────────────────

/// Conversion trait for types that can serve as an `ETag` source.
///
/// Blanket implementations are provided for:
///
/// | Input type | `ETag` derivation |
/// |------------|-----------------|
/// | `String` / `&str` | SHA-256 of the string bytes (strong) |
/// | `i64` | SHA-256 of the integer (strong) — suitable for `#[lock_version]` |
/// | `(civil::DateTime, i64)` | SHA-256 of `updated_at` + `lock_version` (strong) |
/// | Any `impl Hash` via [`hash_etag`] | `SipHash` → hex (weak) |
/// | `ETag` | identity |
pub trait IntoETag {
    /// Convert `self` into an [`ETag`].
    fn into_etag(self) -> ETag;
}

impl IntoETag for ETag {
    fn into_etag(self) -> ETag {
        self
    }
}

impl IntoETag for String {
    fn into_etag(self) -> ETag {
        ETag::strong(sha256_hex(self.as_bytes()))
    }
}

impl IntoETag for &str {
    fn into_etag(self) -> ETag {
        ETag::strong(sha256_hex(self.as_bytes()))
    }
}

impl IntoETag for i64 {
    fn into_etag(self) -> ETag {
        ETag::strong(sha256_hex(&self.to_be_bytes()))
    }
}

impl IntoETag for i32 {
    fn into_etag(self) -> ETag {
        i64::from(self).into_etag()
    }
}

/// `(updated_at, lock_version)` tuple — the idiomatic combo when a model has
/// both a timestamp and an optimistic-lock version.
///
/// The hash covers the UTC Unix seconds (floored) and the nanoseconds past
/// that second, so the tag for a given row is the same on every release.
impl IntoETag for (jiff::civil::DateTime, i64) {
    fn into_etag(self) -> ETag {
        let (secs, nanos) = unix_parts(self.0);
        let mut hasher = sha2::Sha256::new();
        hasher.update(secs.to_be_bytes());
        hasher.update(nanos.to_be_bytes());
        hasher.update(self.1.to_be_bytes());
        ETag::strong(hex::encode(hasher.finalize()))
    }
}

/// `dt` read as UTC: whole seconds since the Unix epoch, rounded toward
/// negative infinity, and the nanoseconds past that second (`0..1e9`).
fn unix_parts(dt: jiff::civil::DateTime) -> (i64, u32) {
    let since = dt.duration_since(jiff::civil::DateTime::constant(1970, 1, 1, 0, 0, 0, 0));
    let (secs, nanos) = (since.as_secs(), since.subsec_nanos());
    if nanos < 0 {
        // A civil value's span from the epoch is far from `i64::MIN` seconds.
        (
            secs.saturating_sub(1),
            u32::try_from(nanos.saturating_add(1_000_000_000)).unwrap_or(0),
        )
    } else {
        (secs, u32::try_from(nanos).unwrap_or(0))
    }
}

impl IntoETag for (jiff::civil::DateTime, i32) {
    fn into_etag(self) -> ETag {
        (self.0, i64::from(self.1)).into_etag()
    }
}

/// Derive a **weak** `ETag` from any [`Hash`] value.
///
/// Uses `SipHash` so this is cheap but NOT cryptographically strong.
/// Suitable for response-body hashing in [`EtagLayer`].
///
/// # Example
///
/// ```rust
/// use autumn_web::etag::{hash_etag, IntoETag};
///
/// let etag = hash_etag(&vec![1u8, 2, 3]);
/// assert!(etag.is_weak());
/// ```
#[must_use]
pub fn hash_etag<T: Hash>(value: &T) -> ETag {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    ETag::weak(format!("{:016x}", hasher.finish()))
}

// ── Internal helpers ──────────────────────────────────────────────────────────

fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(sha2::Sha256::digest(bytes))
}

// ── FreshWhen result ──────────────────────────────────────────────────────────

/// The outcome of a conditional-GET check.
///
/// Produced by [`fresh_when`]. Call `.or(response)` to either return a `304`
/// (if the resource is fresh) or the full response with `ETag` and
/// `Last-Modified` headers applied (if the resource is stale).
///
/// ```rust
/// # use autumn_web::etag::fresh_when;
/// # use http::{HeaderMap, StatusCode};
/// # use axum::response::IntoResponse;
/// let headers = HeaderMap::new();
/// let response = fresh_when(&headers, "v1").or(StatusCode::OK);
/// ```
#[must_use = "call `.or(response)` to resolve the conditional-GET result"]
pub struct FreshWhen {
    etag: ETag,
    last_modified: Option<jiff::Timestamp>,
    is_fresh: bool,
    /// Whether the request carried an `If-None-Match` header.
    /// Per RFC 7232 §3.3, `If-Modified-Since` MUST be ignored when this is true.
    if_none_match_present: bool,
    /// Raw `If-Modified-Since` header value from the request, stored for
    /// deferred evaluation in [`FreshWhen::last_modified`].
    raw_if_modified_since: Option<String>,
}

impl FreshWhen {
    /// `true` if the conditional check matched — the resource has not changed
    /// since the client's cached copy.
    #[must_use]
    pub const fn is_fresh(&self) -> bool {
        self.is_fresh
    }

    /// Attach a `Last-Modified` timestamp to the result.
    ///
    /// When `is_fresh`, the timestamp is included in the `304` response
    /// headers. When stale, it is included in the `200` response headers.
    ///
    /// If the request contained an `If-Modified-Since` header but **no**
    /// `If-None-Match` header (RFC 7232 §3.3), this method re-evaluates
    /// freshness: the resource is considered fresh when `dt ≤ If-Modified-Since`.
    pub fn last_modified(mut self, dt: impl Into<Option<jiff::Timestamp>>) -> Self {
        self.last_modified = dt.into();
        // RFC 7232 §3.3: evaluate IMS only when INM is absent.
        if !self.if_none_match_present
            && let Some(ref ims_str) = self.raw_if_modified_since
            && let Some(lm) = self.last_modified
        {
            // HTTP dates carry whole seconds. Truncate so a sub-second `lm` does not read as
            // newer than its own round-tripped IMS value.
            let lm_secs = whole_second(lm);
            self.is_fresh = parse_http_date(ims_str).is_some_and(|parsed| lm_secs <= parsed);
        }
        self
    }

    /// Resolve to an HTTP response (eager).
    ///
    /// `response` is **always evaluated** before this method is called — Rust
    /// evaluates arguments eagerly. Use [`FreshWhen::or_else`] with a closure
    /// when building the response is expensive and should be skipped on fresh hits.
    ///
    /// - **Fresh**: returns `304 Not Modified` with `ETag` / `Last-Modified`
    ///   preserved, `Set-Cookie` stripped, and `Cache-Control` / `Vary` /
    ///   `Content-Location` / `Date` / `Expires` copied from `response`.
    /// - **Stale**: returns `response` with `ETag` and `Last-Modified` injected.
    pub fn or(self, response: impl IntoResponse) -> impl IntoResponse {
        let r = response.into_response();
        if self.is_fresh {
            let mut not_modified = not_modified_response(&self.etag, self.last_modified);
            // Headers RFC 7232 §4.1 requires a 304 to preserve.
            for name in [CACHE_CONTROL, VARY, CONTENT_LOCATION, DATE, EXPIRES] {
                for v in r.headers().get_all(&name) {
                    not_modified.headers_mut().append(name.clone(), v.clone());
                }
            }
            // Only when `.last_modified()` did not set one, to avoid duplicate values.
            if self.last_modified.is_none() {
                for v in r.headers().get_all(LAST_MODIFIED) {
                    not_modified.headers_mut().append(LAST_MODIFIED, v.clone());
                }
            }
            not_modified
        } else {
            let mut r = r;
            r.headers_mut().insert(ETAG, self.etag.header_value());
            if let Some(lm) = self.last_modified
                && let Ok(v) = HeaderValue::from_str(&http_date(lm))
            {
                r.headers_mut().insert(LAST_MODIFIED, v);
            }
            r
        }
    }

    /// Resolve to an HTTP response (lazy).
    ///
    /// `f` is called **only when the resource is stale**, so expensive rendering
    /// or serialization is skipped entirely on fresh hits. The `304` response
    /// is returned directly without evaluating the closure.
    ///
    /// Cache headers (`Cache-Control`, `Vary`, etc.) are **not** copied to the
    /// `304` because the response is never built for fresh hits. If you need
    /// those headers preserved on revalidations, either use [`FreshWhen::or`]
    /// or set them via a middleware layer.
    pub fn or_else<R: IntoResponse, F: FnOnce() -> R>(self, f: F) -> impl IntoResponse {
        if self.is_fresh {
            not_modified_response(&self.etag, self.last_modified)
        } else {
            let mut r = f().into_response();
            r.headers_mut().insert(ETAG, self.etag.header_value());
            if let Some(lm) = self.last_modified
                && let Ok(v) = HeaderValue::from_str(&http_date(lm))
            {
                r.headers_mut().insert(LAST_MODIFIED, v);
            }
            r
        }
    }
}

// ── fresh_when ────────────────────────────────────────────────────────────────

/// Check whether the client's cached copy of a resource is still fresh.
///
/// Returns a [`FreshWhen`] that you resolve with `.or(response)`.
///
/// # Conditional check logic
///
/// The resource is considered **fresh** (→ `304`) when:
///
/// 1. The request carries an `If-None-Match` header **and** the `ETag` matches
///    (weak comparison per RFC 7232 §3.2), **or**
/// 2. The request carries an `If-Modified-Since` header and
///    `last_modified` ≤ that timestamp (when no `If-None-Match` is present).
///
/// If neither conditional header is present, the resource is always stale.
///
/// # `ETag` determinism
///
/// `ETag` derivation never touches process-local state, RNGs, or the wall
/// clock — same inputs always produce the same `ETag` on every replica.
///
/// # Example
///
/// ```rust
/// use autumn_web::etag::fresh_when;
/// use http::{HeaderMap, HeaderValue, StatusCode};
/// use axum::response::IntoResponse;
///
/// // Simulate a client that already has the "v1" ETag cached.
/// let mut headers = HeaderMap::new();
/// headers.insert("if-none-match", HeaderValue::from_static("\"v1\""));
///
/// // "v1".into_etag() produces a SHA-256 of "v1".
/// // The fresh_when call hashes "v1" to match the header exactly — so we
/// // need the pre-computed hash for the test below. In real code you'd
/// // store and re-derive the ETag from stable model state.
/// let _r = fresh_when(&headers, 42_i64);
/// ```
pub fn fresh_when<E: IntoETag>(request_headers: &HeaderMap, etag: E) -> FreshWhen {
    let etag = etag.into_etag();
    let if_none_match_present = request_headers.contains_key(IF_NONE_MATCH);
    // RFC 7232 §3.3: IMS is ignored when INM is present. Otherwise `last_modified()` evaluates it.
    let is_fresh = if_none_match_present && check_if_none_match(request_headers, &etag);
    let raw_if_modified_since = if if_none_match_present {
        None
    } else {
        request_headers
            .get(IF_MODIFIED_SINCE)
            .and_then(|v| v.to_str().ok())
            .map(ToOwned::to_owned)
    };
    FreshWhen {
        etag,
        last_modified: None,
        is_fresh,
        if_none_match_present,
        raw_if_modified_since,
    }
}

fn check_if_none_match(headers: &HeaderMap, etag: &ETag) -> bool {
    fields_match(
        Some(&etag.tag),
        headers.get_all(IF_NONE_MATCH).iter().map(header_str),
    )
}

fn not_modified_response(etag: &ETag, last_modified: Option<jiff::Timestamp>) -> Response<Body> {
    let mut builder = Response::builder().status(StatusCode::NOT_MODIFIED);
    let headers = builder.headers_mut().expect("builder not consumed");
    headers.insert(ETAG, etag.header_value());
    if let Some(lm) = last_modified
        && let Ok(v) = HeaderValue::from_str(&http_date(lm))
    {
        headers.insert(LAST_MODIFIED, v);
    }
    builder
        .body(Body::empty())
        .expect("304 body is always valid")
}

/// `dt` as an RFC 9110 IMF-fixdate: `Tue, 15 Nov 1994 08:12:31 GMT`.
fn http_date(dt: jiff::Timestamp) -> String {
    crate::time::compat::http_date(dt)
}

/// `ts` with its fraction of a second dropped (toward the earlier second).
fn whole_second(ts: jiff::Timestamp) -> jiff::Timestamp {
    let secs = if ts.subsec_nanosecond() < 0 {
        ts.as_second().saturating_sub(1)
    } else {
        ts.as_second()
    };
    jiff::Timestamp::from_second(secs).unwrap_or(ts)
}

/// HTTP date parser shared by every conditional-request check.
static HTTP_DATE_PARSER: jiff::fmt::rfc2822::DateTimeParser =
    jiff::fmt::rfc2822::DateTimeParser::new().relaxed_weekday(true);

fn parse_http_date(s: &str) -> Option<jiff::Timestamp> {
    // RFC 9110 / RFC 2822: "Tue, 15 Nov 1994 08:12:31 GMT". The weekday is
    // not checked against the date.
    HTTP_DATE_PARSER.parse_timestamp(s).ok().or_else(|| {
        jiff::civil::DateTime::strptime("%a, %d %b %Y %H:%M:%S", s.trim_end_matches(" GMT"))
            .ok()
            .and_then(|dt| jiff::tz::Offset::UTC.to_timestamp(dt).ok())
    })
}

// ── Cache-Control freshness ─────────────────────────────────────────────────

/// Cache visibility scope for a [`CacheControl`] directive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Visibility {
    /// `public` — any cache (browser **and** shared/CDN) may store the response.
    Public,
    /// `private` — only the end-client's browser cache may store it.
    Private,
}

/// A declarative builder for the `Cache-Control` response header.
///
/// `CacheControl` is the freshness companion to [`fresh_when`]: where
/// `fresh_when` decides whether a cached copy is still *valid* (revalidation),
/// `Cache-Control` tells caches how long a copy stays *fresh* before they need
/// to revalidate at all. Build one with [`cache_for`] and attach it to any
/// response.
///
/// # Two ways to attach it
///
/// It implements [`IntoResponseParts`], so it composes as a tuple with any
/// [`IntoResponse`] body — the idiomatic axum form:
///
/// ```rust
/// use autumn_web::etag::cache_for;
/// use axum::response::IntoResponse;
/// use std::time::Duration;
///
/// # fn markup() -> &'static str { "<h1>hi</h1>" }
/// # fn handler() -> impl IntoResponse {
/// (cache_for(Duration::from_secs(60)).public(), markup())
/// # }
/// ```
///
/// Or call [`CacheControl::wrap`] for a single expression:
///
/// ```rust
/// use autumn_web::etag::cache_for;
/// use std::time::Duration;
///
/// # fn markup() -> &'static str { "<h1>hi</h1>" }
/// let response = cache_for(Duration::from_secs(60)).public().wrap(markup());
/// ```
///
/// Either way the `Cache-Control` header is **inserted** (replacing any prior
/// value), so a response never ends up with two conflicting `Cache-Control`
/// values.
///
/// # `max-age` vs `s-maxage`
///
/// - [`max_age`](CacheControl::max_age) (`max-age=N`) is the freshness lifetime
///   for **every** cache, including the end-user's browser.
/// - [`s_maxage`](CacheControl::s_maxage) (`s-maxage=N`) overrides `max-age`
///   **only for shared caches** (CDNs, reverse proxies). Use it to let a CDN
///   hold a page longer than the browser does — e.g. `max-age=60, s-maxage=600`
///   keeps the browser copy fresh for a minute but lets the CDN serve it for ten.
///
/// # `Vary` and personalized responses
///
/// A `public` response may be served by a **shared** cache to *any* client, so
/// never mark a page that embeds per-user state (a signed-in username, a
/// cart, CSRF-bound markup) `public` without also emitting a matching `Vary`
/// header (e.g. `Vary: Cookie`) so the shared cache keys separate variants per
/// user. When in doubt keep the response [`private`](CacheControl::private) or
/// [`no_store`](CacheControl::no_store) — a shared cache must never hand one
/// user's personalized page to another.
///
/// # Default-private safety
///
/// [`cache_for`] defaults to **`private`**. `public` is an explicit opt-in via
/// [`CacheControl::public`]. This means dropping `cache_for(..)` onto a
/// secured / authenticated handler can never *silently* publish that page to a
/// shared cache — you have to ask for `public` on purpose.
#[derive(Debug, Clone)]
#[must_use = "attach the CacheControl to a response via a tuple or `.wrap(..)`"]
#[allow(clippy::struct_excessive_bools)] // independent, orthogonal Cache-Control directive toggles
pub struct CacheControl {
    visibility: Option<Visibility>,
    max_age: Option<Duration>,
    s_maxage: Option<Duration>,
    stale_while_revalidate: Option<Duration>,
    no_store: bool,
    no_cache: bool,
    must_revalidate: bool,
    immutable: bool,
}

/// Start a `Cache-Control` freshness directive with a `max-age` lifetime.
///
/// The returned [`CacheControl`] defaults to **`private`** (browser-only) — see
/// [`CacheControl`] for the default-private safety rule, the `max-age` vs
/// `s-maxage` distinction, and the `Vary` interaction. Call
/// [`public`](CacheControl::public) to opt in to shared/CDN caching.
///
/// ```rust
/// use autumn_web::etag::cache_for;
/// use std::time::Duration;
///
/// // "private, max-age=60"
/// let cc = cache_for(Duration::from_secs(60));
/// assert_eq!(cc.header_value(), "private, max-age=60");
/// ```
pub const fn cache_for(ttl: Duration) -> CacheControl {
    CacheControl {
        visibility: Some(Visibility::Private),
        max_age: Some(ttl),
        s_maxage: None,
        stale_while_revalidate: None,
        no_store: false,
        no_cache: false,
        must_revalidate: false,
        immutable: false,
    }
}

impl CacheControl {
    /// Mark the response cacheable by **shared** caches (CDNs, proxies) as well
    /// as the browser (`public`). Explicit opt-in — see the default-private
    /// safety rule on [`CacheControl`]. Only mark a personalized page `public`
    /// alongside a matching `Vary` header.
    pub const fn public(mut self) -> Self {
        self.visibility = Some(Visibility::Public);
        self
    }

    /// Restrict the response to the end-client's browser cache (`private`).
    /// This is the default for [`cache_for`].
    pub const fn private(mut self) -> Self {
        self.visibility = Some(Visibility::Private);
        self
    }

    /// Set the `max-age=N` freshness lifetime (applies to every cache,
    /// including the browser). Rendered as whole seconds.
    pub const fn max_age(mut self, d: Duration) -> Self {
        self.max_age = Some(d);
        self
    }

    /// Set the `s-maxage=N` freshness lifetime for **shared** caches only
    /// (CDNs, reverse proxies); overrides `max-age` there. Rendered as whole
    /// seconds.
    pub const fn s_maxage(mut self, d: Duration) -> Self {
        self.s_maxage = Some(d);
        self
    }

    /// Set `stale-while-revalidate=N` — a shared cache may serve the stale
    /// copy for up to `N` seconds while it revalidates in the background.
    /// Rendered as whole seconds.
    pub const fn stale_while_revalidate(mut self, d: Duration) -> Self {
        self.stale_while_revalidate = Some(d);
        self
    }

    /// Emit exactly `no-store` — forbid any cache from storing the response.
    /// Overrides every freshness directive (`max-age`, `s-maxage`,
    /// `stale-while-revalidate`, visibility) in [`header_value`](Self::header_value).
    pub const fn no_store(mut self) -> Self {
        self.no_store = true;
        self
    }

    /// Add `no-cache` — a cache may store the response but must revalidate with
    /// the origin before reusing it.
    pub const fn no_cache(mut self) -> Self {
        self.no_cache = true;
        self
    }

    /// Add `must-revalidate` — once stale, a cache MUST revalidate and MUST NOT
    /// serve the stale copy on origin failure.
    pub const fn must_revalidate(mut self) -> Self {
        self.must_revalidate = true;
        self
    }

    /// Add `immutable` — the response body will not change over its freshness
    /// lifetime, so clients skip revalidation even on reload.
    pub const fn immutable(mut self) -> Self {
        self.immutable = true;
        self
    }

    /// Render the byte-for-byte `Cache-Control` header value.
    ///
    /// If [`no_store`](Self::no_store) is set the value is exactly `"no-store"`
    /// and every freshness directive is ignored. Otherwise directives are
    /// joined, comma+space separated, in this fixed deterministic order:
    /// visibility (`public`/`private`), `no-cache`, `max-age=N`, `s-maxage=N`,
    /// `stale-while-revalidate=N`, `must-revalidate`, `immutable`. Durations
    /// render as whole seconds.
    ///
    /// ```rust
    /// use autumn_web::etag::cache_for;
    /// use std::time::Duration;
    ///
    /// let v = cache_for(Duration::from_secs(60))
    ///     .public()
    ///     .s_maxage(Duration::from_secs(120))
    ///     .stale_while_revalidate(Duration::from_secs(30))
    ///     .header_value();
    /// assert_eq!(v, "public, max-age=60, s-maxage=120, stale-while-revalidate=30");
    /// ```
    #[must_use]
    pub fn header_value(&self) -> String {
        if self.no_store {
            return "no-store".to_string();
        }
        // One preallocated buffer: only the numeric directives allocate.
        let mut out = String::with_capacity(64);
        let mut push = |directive: &str| {
            if !out.is_empty() {
                out.push_str(", ");
            }
            out.push_str(directive);
        };
        match self.visibility {
            Some(Visibility::Public) => push("public"),
            Some(Visibility::Private) => push("private"),
            None => {}
        }
        if self.no_cache {
            push("no-cache");
        }
        if let Some(d) = self.max_age {
            push(&format!("max-age={}", d.as_secs()));
        }
        if let Some(d) = self.s_maxage {
            push(&format!("s-maxage={}", d.as_secs()));
        }
        if let Some(d) = self.stale_while_revalidate {
            push(&format!("stale-while-revalidate={}", d.as_secs()));
        }
        if self.must_revalidate {
            push("must-revalidate");
        }
        if self.immutable {
            push("immutable");
        }
        out
    }

    /// Insert the rendered `Cache-Control` header into `headers`, replacing any
    /// pre-existing value so exactly one `Cache-Control` remains.
    fn apply_to(&self, headers: &mut HeaderMap) {
        if let Ok(v) = HeaderValue::try_from(self.header_value()) {
            headers.insert(CACHE_CONTROL, v);
        }
    }

    /// Attach the `Cache-Control` header to `response` and return it.
    ///
    /// The header is **inserted** (any pre-existing `Cache-Control` is
    /// replaced), so the response carries exactly one `Cache-Control` value.
    /// Prefer the tuple form `(cache_for(..).public(), body)` when you can; use
    /// `wrap` when a single expression is more convenient.
    #[must_use]
    pub fn wrap(self, response: impl IntoResponse) -> AxumResponse {
        let mut r = response.into_response();
        self.apply_to(r.headers_mut());
        r
    }
}

impl IntoResponseParts for CacheControl {
    type Error = std::convert::Infallible;

    fn into_response_parts(self, mut res: ResponseParts) -> Result<ResponseParts, Self::Error> {
        self.apply_to(res.headers_mut());
        Ok(res)
    }
}

// ── EtagLayer ─────────────────────────────────────────────────────────────────

/// Tower middleware that auto-derives a **weak** `ETag` from the response body.
///
/// Off by default. Add it to a route or router when you want transparent
/// `ETag` support without modifying the handler:
///
/// ```rust,no_run
/// use autumn_web::etag::EtagLayer;
/// use axum::Router;
/// use tower::ServiceBuilder;
///
/// let app: Router = Router::new()
///     // ... routes ...
///     .layer(EtagLayer::new());
/// ```
///
/// # Behaviour
///
/// For every `GET` request that produces a `200 OK` response:
///
/// 1. The response body is buffered (up to [`EtagLayer::MAX_BODY_BYTES`]).
/// 2. A weak `ETag` is derived from the body bytes via `SipHash`.
/// 3. If the request carried a matching `If-None-Match`, a `304` is returned.
/// 4. Otherwise, the `ETag` header is injected and the original response is
///    returned unchanged.
///
/// Responses that already carry an `ETag` header are passed through without
/// modification (handler-set `ETag`s take priority).
#[derive(Clone, Debug, Default)]
pub struct EtagLayer;

impl EtagLayer {
    /// Maximum body size (bytes) that will be buffered for `ETag` computation.
    /// Responses larger than this are passed through unchanged (no `ETag`).
    pub const MAX_BODY_BYTES: usize = 4 * 1024 * 1024; // 4 MiB

    /// Create a new `EtagLayer`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl<S> Layer<S> for EtagLayer {
    type Service = EtagService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        EtagService { inner }
    }
}

/// The [`Service`] produced by [`EtagLayer`].
#[derive(Clone)]
pub struct EtagService<S> {
    inner: S,
}

impl<S, ReqBody> Service<http::Request<ReqBody>> for EtagService<S>
where
    S: Service<http::Request<ReqBody>, Response = Response<Body>> + Clone + Send + 'static,
    S::Future: Send + 'static,
    S::Error: Send + 'static,
    ReqBody: Send + 'static,
{
    type Response = Response<Body>;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Self::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: http::Request<ReqBody>) -> Self::Future {
        let is_get = req.method() == http::Method::GET;
        // Do not join the If-None-Match fields. A malformed field must not
        // hide a match in a different field.
        let if_none_match: Vec<HeaderValue> = if is_get {
            req.headers()
                .get_all(IF_NONE_MATCH)
                .iter()
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let fut = self.inner.call(req);

        Box::pin(async move {
            let response = fut.await?;
            if !is_get || response.status() != StatusCode::OK {
                return Ok(response);
            }
            Ok(apply_etag(response, &if_none_match).await)
        })
    }
}

/// Copy RFC 7232 §4.1 preservation headers from `src` to a 304 `dst`.
fn copy_304_headers(src: &http::HeaderMap, dst: &mut Response<Body>) {
    for name in [
        CACHE_CONTROL,
        VARY,
        CONTENT_LOCATION,
        DATE,
        EXPIRES,
        LAST_MODIFIED,
    ] {
        for v in src.get_all(&name) {
            dst.headers_mut().append(name.clone(), v.clone());
        }
    }
}

/// Core `ETag` logic applied to a confirmed `GET 200` response.
async fn apply_etag(response: Response<Body>, if_none_match: &[HeaderValue]) -> Response<Body> {
    // A handler-set ETag is checked without buffering the body.
    if let Some(existing_etag) = response.headers().get(ETAG).cloned() {
        // An unreadable or malformed handler ETag matches only `*`.
        let tag = header_str(&existing_etag).and_then(single_tag);
        if fields_match(tag, if_none_match.iter().map(header_str)) {
            let candidate_etag = ETag::strong(tag.unwrap_or_default().to_owned());
            let (parts, _body) = response.into_parts();
            let mut not_modified = not_modified_response(&candidate_etag, None);
            copy_304_headers(&parts.headers, &mut not_modified);
            not_modified.headers_mut().remove(SET_COOKIE);
            not_modified.headers_mut().insert(ETAG, existing_etag);
            return not_modified;
        }
        return response;
    }

    let (mut parts, mut body) = response.into_parts();

    // Skip bodies already known to be too large.
    if parts
        .headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .is_some_and(|len| len > EtagLayer::MAX_BODY_BYTES)
    {
        return Response::from_parts(parts, body);
    }

    // Buffer up to MAX_BODY_BYTES. Past that, the body is rebuilt from what was read plus the
    // rest of the stream.
    let mut buf = bytes::BytesMut::new();
    let mut overflow_frame: Option<http_body::Frame<bytes::Bytes>> = None;
    let mut stream_errored = false;

    loop {
        match BodyExt::frame(&mut body).await {
            None => break,
            Some(Err(_)) => {
                stream_errored = true;
                break;
            }
            Some(Ok(frame)) => match frame.into_data() {
                Ok(data) => {
                    if buf.len() + data.len() > EtagLayer::MAX_BODY_BYTES {
                        overflow_frame = Some(http_body::Frame::data(data));
                        break;
                    }
                    buf.extend_from_slice(&data);
                }
                Err(non_data) => {
                    // A trailer or unknown frame: stop and forward it rather than drop it.
                    overflow_frame = Some(non_data);
                    break;
                }
            },
        }
    }

    if stream_errored {
        // Send the buffered bytes, then an error frame, so clients and caches see a truncated
        // response rather than one that looks complete.
        let frozen = buf.freeze();
        let err = axum::Error::new(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "upstream body error during ETag buffering",
        ));
        let frames: Vec<Result<bytes::Bytes, axum::Error>> = if frozen.is_empty() {
            vec![Err(err)]
        } else {
            vec![Ok(frozen), Err(err)]
        };
        return Response::from_parts(parts, Body::from_stream(futures::stream::iter(frames)));
    }
    if let Some(overflow) = overflow_frame {
        return Response::from_parts(parts, rebuild_oversized_body(buf.freeze(), overflow, body));
    }

    let bytes = buf.freeze();
    let etag = {
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        ETag::weak(format!("{:016x}", hasher.finish()))
    };

    if fields_match(Some(&etag.tag), if_none_match.iter().map(header_str)) {
        let mut not_modified = not_modified_response(&etag, None);
        copy_304_headers(&parts.headers, &mut not_modified);
        not_modified.headers_mut().remove(SET_COOKIE);
        return not_modified;
    }

    parts.headers.insert(ETAG, etag.header_value());
    Response::from_parts(parts, Body::from(bytes))
}

// ── body helpers ──────────────────────────────────────────────────────────────

/// Reconstruct a streaming `Body` from bytes already consumed from it plus its
/// remaining frames, used by `EtagLayer` when the body exceeds `MAX_BODY_BYTES`.
///
/// Avoids silently replacing large streamed responses with an empty body by
/// chaining: `prefix` (frames collected before the limit was hit) +
/// `overflow` (the frame that tripped the limit) + `remaining` (the rest of
/// the original stream).
///
/// Uses [`http_body_util::StreamBody`] so that trailer frames are forwarded
/// rather than discarded (unlike [`Body::from_stream`]), and stream errors are
/// propagated rather than silently terminating the stream.
fn rebuild_oversized_body(
    prefix: bytes::Bytes,
    overflow: http_body::Frame<bytes::Bytes>,
    remaining: Body,
) -> Body {
    use http_body_util::StreamBody;

    let preamble = futures::stream::iter([
        Ok::<http_body::Frame<bytes::Bytes>, axum::Error>(http_body::Frame::data(prefix)),
        Ok(overflow),
    ]);
    let tail = futures::stream::unfold(remaining, |mut b| async move {
        BodyExt::frame(&mut b).await.map(|result| (result, b))
    });
    Body::new(StreamBody::new(preamble.chain(tail)))
}

// ── not_modified helpers ───────────────────────────────────────────────────────

/// `true` when a `GET` or `HEAD` with these validators is not modified
/// against a response with `response` headers (RFC 9110 §13.2.2):
/// `If-None-Match` when present (weak comparison), else
/// `If-Modified-Since` against `Last-Modified`.
pub(crate) fn validators_match(
    if_none_match: &[HeaderValue],
    if_modified_since: Option<&HeaderValue>,
    response: &HeaderMap,
) -> bool {
    if !if_none_match.is_empty() {
        let tag = response.get(ETAG).and_then(header_str).and_then(single_tag);
        return fields_match(tag, if_none_match.iter().map(header_str));
    }
    let date = |v: &HeaderValue| v.to_str().ok().and_then(parse_http_date);
    match (
        if_modified_since.and_then(date),
        response.get(LAST_MODIFIED).and_then(date),
    ) {
        (Some(since), Some(modified)) => modified <= since,
        _ => false,
    }
}

/// A `304` for a response with `headers`: the `ETag` and the headers RFC
/// 9110 §15.4.5 keeps, no body.
pub(crate) fn not_modified_from(headers: &HeaderMap) -> Response<Body> {
    let mut response = Response::builder()
        .status(StatusCode::NOT_MODIFIED)
        .body(Body::empty())
        .expect("304 body is always valid");
    if let Some(etag) = headers.get(ETAG) {
        response.headers_mut().insert(ETAG, etag.clone());
    }
    copy_304_headers(headers, &mut response);
    response
}

/// Build a minimal `304 Not Modified` response.
///
/// Preserves the headers RFC 7232 §4.1 requires intermediaries to pass through:
/// `Cache-Control`, `Content-Location`, `Date`, `ETag`, `Expires`,
/// `Last-Modified`, `Vary`.
///
/// `Set-Cookie` is **stripped by default** to prevent stale auth tokens from
/// being replayed by shared caches.
#[must_use]
pub fn build_not_modified(
    original_headers: &HeaderMap,
    etag: &ETag,
    last_modified: Option<jiff::Timestamp>,
) -> Response<Body> {
    let mut response = not_modified_response(etag, last_modified);
    for name in [CACHE_CONTROL, VARY, CONTENT_LOCATION, DATE, EXPIRES] {
        for v in original_headers.get_all(&name) {
            response.headers_mut().append(name.clone(), v.clone());
        }
    }
    // Only when the `last_modified` argument did not set one, to avoid conflicting values.
    if last_modified.is_none() {
        for v in original_headers.get_all(LAST_MODIFIED) {
            response.headers_mut().append(LAST_MODIFIED, v.clone());
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
    use tower::ServiceExt;

    // ── ETag type ────────────────────────────────────────────────────────

    #[test]
    fn strong_etag_header_value_has_quotes() {
        let etag = ETag::strong("abc123");
        assert_eq!(etag.header_value().to_str().unwrap(), r#""abc123""#);
    }

    #[test]
    fn weak_etag_header_value_has_w_prefix() {
        let etag = ETag::weak("abc123");
        assert_eq!(etag.header_value().to_str().unwrap(), r#"W/"abc123""#);
    }

    #[test]
    fn etag_is_not_weak_by_default_strong_constructor() {
        let etag = ETag::strong("x");
        assert!(!etag.is_weak());
    }

    #[test]
    fn weak_etag_is_weak() {
        let etag = ETag::weak("x");
        assert!(etag.is_weak());
    }

    // ── IntoETag conversions ─────────────────────────────────────────────

    #[test]
    fn str_into_etag_produces_deterministic_strong_etag() {
        let e1: ETag = "hello".into_etag();
        let e2: ETag = "hello".into_etag();
        assert_eq!(e1, e2);
        assert!(!e1.is_weak());
    }

    #[test]
    fn different_strings_produce_different_etags() {
        let e1: ETag = "hello".into_etag();
        let e2: ETag = "world".into_etag();
        assert_ne!(e1, e2);
    }

    #[test]
    fn string_into_etag_same_as_str() {
        let e1: ETag = "hello".into_etag();
        let e2: ETag = String::from("hello").into_etag();
        assert_eq!(e1, e2);
    }

    #[test]
    fn i64_into_etag_is_deterministic() {
        let e1: ETag = 42_i64.into_etag();
        let e2: ETag = 42_i64.into_etag();
        assert_eq!(e1, e2);
        assert!(!e1.is_weak());
    }

    #[test]
    fn different_i64_values_produce_different_etags() {
        let e1: ETag = 1_i64.into_etag();
        let e2: ETag = 2_i64.into_etag();
        assert_ne!(e1, e2);
    }

    #[test]
    fn i32_into_etag_matches_equivalent_i64() {
        let e1: ETag = 7_i32.into_etag();
        let e2: ETag = 7_i64.into_etag();
        assert_eq!(e1, e2);
    }

    #[test]
    fn tuple_into_etag_is_deterministic() {
        let dt = jiff::civil::date(1970, 1, 12).at(13, 46, 40, 0);
        let e1: ETag = (dt, 3_i64).into_etag();
        let e2: ETag = (dt, 3_i64).into_etag();
        assert_eq!(e1, e2);
        assert!(!e1.is_weak());
    }

    #[test]
    fn tuple_etag_differs_when_lock_version_differs() {
        let dt = jiff::civil::date(1970, 1, 12).at(13, 46, 40, 0);
        let e1: ETag = (dt, 1_i64).into_etag();
        let e2: ETag = (dt, 2_i64).into_etag();
        assert_ne!(e1, e2);
    }

    #[test]
    fn tuple_etag_differs_when_timestamp_differs() {
        let dt1 = jiff::civil::date(1970, 1, 12).at(13, 46, 40, 0);
        let dt2 = jiff::civil::date(1970, 1, 12).at(13, 46, 41, 0);
        let e1: ETag = (dt1, 1_i64).into_etag();
        let e2: ETag = (dt2, 1_i64).into_etag();
        assert_ne!(e1, e2);
    }

    #[test]
    fn tuple_etag_hashes_floored_unix_seconds_and_nanos() {
        assert_eq!(
            unix_parts(jiff::civil::date(1970, 1, 12).at(13, 46, 40, 5)),
            (1_000_000, 5)
        );
        assert_eq!(
            unix_parts(jiff::civil::date(1969, 12, 31).at(23, 59, 59, 500_000_000)),
            (-1, 500_000_000)
        );
        assert_eq!(
            unix_parts(jiff::civil::date(1969, 12, 31).at(23, 59, 59, 0)),
            (-1, 0)
        );

        let dt = jiff::civil::date(2024, 1, 2).at(3, 4, 5, 120_000_000);
        let mut hasher = sha2::Sha256::new();
        hasher.update(1_704_164_645_i64.to_be_bytes());
        hasher.update(120_000_000_u32.to_be_bytes());
        hasher.update(7_i64.to_be_bytes());
        let expected = ETag::strong(hex::encode(hasher.finalize()));
        assert_eq!((dt, 7_i64).into_etag(), expected);
        assert_eq!((dt, 7_i32).into_etag(), expected);
    }

    #[test]
    fn http_date_round_trips_and_parses_relaxed_input() {
        let ts = jiff::Timestamp::from_second(784_111_777).unwrap();
        assert_eq!(http_date(ts), "Sun, 06 Nov 1994 08:49:37 GMT");
        assert_eq!(parse_http_date(&http_date(ts)), Some(ts));
        // A wrong weekday is ignored, as before.
        assert_eq!(parse_http_date("Mon, 06 Nov 1994 08:49:37 GMT"), Some(ts));
        assert_eq!(parse_http_date("Sun, 06 Nov 1994 09:49:37 +0100"), Some(ts));
        assert_eq!(parse_http_date("not a date"), None);
    }

    #[test]
    fn whole_second_drops_the_fraction_toward_the_past() {
        let ts = |s: i64, n: i32| jiff::Timestamp::new(s, n).unwrap();
        assert_eq!(whole_second(ts(10, 900_000_000)), ts(10, 0));
        assert_eq!(whole_second(ts(-1, -500_000_000)), ts(-2, 0));
        assert_eq!(whole_second(ts(-1, 0)), ts(-1, 0));
    }

    #[test]
    fn hash_etag_is_weak() {
        let etag = hash_etag(&vec![1u8, 2, 3]);
        assert!(etag.is_weak());
    }

    #[test]
    fn hash_etag_is_deterministic_for_same_input() {
        let etag1 = hash_etag(&"stable_value");
        let etag2 = hash_etag(&"stable_value");
        assert_eq!(etag1, etag2);
    }

    // ── ETag matching ────────────────────────────────────────────────────

    #[test]
    fn etag_matches_exact_quoted_value() {
        let etag = ETag::strong("abc");
        assert!(etag.matches_if_none_match(r#""abc""#));
    }

    #[test]
    fn etag_matches_weak_variant_by_tag() {
        let etag = ETag::strong("abc");
        assert!(etag.matches_if_none_match(r#"W/"abc""#));
    }

    #[test]
    fn etag_matches_star_wildcard() {
        let etag = ETag::strong("anything");
        assert!(etag.matches_if_none_match("*"));
    }

    #[test]
    fn etag_does_not_match_different_value() {
        let etag = ETag::strong("abc");
        assert!(!etag.matches_if_none_match(r#""xyz""#));
    }

    #[test]
    fn etag_matches_one_of_many_in_list() {
        let etag = ETag::strong("abc");
        assert!(etag.matches_if_none_match(r#""xyz", "abc", "foo""#));
    }

    // ── fresh_when core behaviour ───────────────────────────────────────

    #[test]
    fn fresh_when_returns_stale_with_no_headers() {
        let headers = HeaderMap::new();
        let result = fresh_when(&headers, 1_i64);
        assert!(!result.is_fresh());
    }

    #[test]
    fn fresh_when_returns_fresh_on_matching_if_none_match() {
        let etag: ETag = 42_i64.into_etag();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());

        let result = fresh_when(&headers, 42_i64);
        assert!(result.is_fresh());
    }

    #[test]
    fn fresh_when_returns_stale_on_different_etag() {
        let etag: ETag = 1_i64.into_etag();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());

        // Resource changed — lock_version is now 2.
        let result = fresh_when(&headers, 2_i64);
        assert!(!result.is_fresh());
    }

    #[test]
    fn fresh_when_or_returns_304_when_fresh() {
        let etag: ETag = 7_i64.into_etag();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());

        let response = fresh_when(&headers, 7_i64)
            .or(StatusCode::OK)
            .into_response();

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn fresh_when_or_returns_200_and_sets_etag_when_stale() {
        let headers = HeaderMap::new(); // no If-None-Match
        let response = fresh_when(&headers, 1_i64)
            .or(StatusCode::OK)
            .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        let etag_header = response.headers().get(ETAG);
        assert!(
            etag_header.is_some(),
            "ETag header must be set on stale response"
        );
    }

    #[test]
    fn fresh_when_304_has_empty_body() {
        use http_body_util::BodyExt;

        let etag: ETag = 5_i64.into_etag();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());

        let response = fresh_when(&headers, 5_i64)
            .or(StatusCode::OK)
            .into_response();

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);

        let rt = tokio::runtime::Runtime::new().unwrap();
        let bytes = rt.block_on(async { response.into_body().collect().await.unwrap().to_bytes() });
        assert!(bytes.is_empty(), "304 body must be empty, got {bytes:?}");
    }

    #[test]
    fn fresh_when_or_includes_etag_in_304_headers() {
        let etag: ETag = 3_i64.into_etag();
        let etag_val = etag.header_value();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag_val.clone());

        let response = fresh_when(&headers, 3_i64)
            .or(StatusCode::OK)
            .into_response();

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(response.headers().get(ETAG), Some(&etag_val));
    }

    #[test]
    fn fresh_when_wildcard_if_none_match_returns_fresh() {
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, HeaderValue::from_static("*"));

        let result = fresh_when(&headers, "anything");
        assert!(result.is_fresh());
    }

    // ── last_modified support ────────────────────────────────────────────

    #[test]
    fn fresh_when_last_modified_sets_header_on_stale_response() {
        let headers = HeaderMap::new();
        let last_modified = jiff::Timestamp::from_second(1_700_000_000).unwrap();

        let response = fresh_when(&headers, 1_i64)
            .last_modified(last_modified)
            .or(StatusCode::OK)
            .into_response();

        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key(LAST_MODIFIED));
    }

    #[test]
    fn fresh_when_last_modified_sets_header_on_304() {
        let etag: ETag = 9_i64.into_etag();
        let last_modified = jiff::Timestamp::from_second(1_700_000_000).unwrap();

        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());

        let response = fresh_when(&headers, 9_i64)
            .last_modified(last_modified)
            .or(StatusCode::OK)
            .into_response();

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert!(response.headers().contains_key(LAST_MODIFIED));
    }

    // ── If-Modified-Since fallback ───────────────────────────────────────

    #[test]
    fn fresh_when_if_modified_since_fresh_when_last_modified_not_newer() {
        let last_modified = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let ims_time = jiff::Timestamp::from_second(1_700_000_001).unwrap();
        let ims_str = http_date(ims_time);

        let mut headers = HeaderMap::new();
        headers.insert(IF_MODIFIED_SINCE, HeaderValue::from_str(&ims_str).unwrap());

        let result = fresh_when(&headers, 1_i64).last_modified(last_modified);
        assert!(result.is_fresh(), "IMS >= last_modified → fresh (304)");
    }

    #[test]
    fn fresh_when_if_modified_since_stale_when_resource_newer_than_ims() {
        let last_modified = jiff::Timestamp::from_second(1_700_000_002).unwrap();
        let ims_time = jiff::Timestamp::from_second(1_700_000_001).unwrap();
        let ims_str = http_date(ims_time);

        let mut headers = HeaderMap::new();
        headers.insert(IF_MODIFIED_SINCE, HeaderValue::from_str(&ims_str).unwrap());

        let result = fresh_when(&headers, 1_i64).last_modified(last_modified);
        assert!(!result.is_fresh(), "last_modified > IMS → stale (200)");
    }

    #[test]
    fn fresh_when_ignores_ims_when_inm_present_rfc7232_s3_3() {
        let last_modified = jiff::Timestamp::from_second(1_700_000_000).unwrap();
        let ims_time = jiff::Timestamp::from_second(1_700_000_001).unwrap();
        let ims_str = http_date(ims_time);

        let wrong_etag: ETag = 99_i64.into_etag();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, wrong_etag.header_value());
        headers.insert(IF_MODIFIED_SINCE, HeaderValue::from_str(&ims_str).unwrap());

        let result = fresh_when(&headers, 1_i64).last_modified(last_modified);
        assert!(
            !result.is_fresh(),
            "IMS must be ignored when INM is present per RFC 7232 §3.3"
        );
    }

    // ── EtagLayer ────────────────────────────────────────────────────────

    #[tokio::test]
    async fn etag_layer_adds_etag_to_get_200() {
        use tower::ServiceExt;

        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from("hello world"))
                    .unwrap(),
            )
        }));

        let req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .body(Body::empty())
            .unwrap();

        let response = svc.oneshot(req).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers().contains_key(ETAG),
            "EtagLayer must inject ETag header"
        );
    }

    #[tokio::test]
    async fn etag_layer_returns_304_on_matching_if_none_match() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from("hello world"))
                    .unwrap(),
            )
        }));

        let first_req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let first_response = svc.clone().oneshot(first_req).await.unwrap();
        let etag = first_response.headers().get(ETAG).unwrap().clone();

        let second_req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .header(IF_NONE_MATCH, etag)
            .body(Body::empty())
            .unwrap();
        let second_response = svc.oneshot(second_req).await.unwrap();
        assert_eq!(second_response.status(), StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn etag_layer_does_not_add_etag_to_post() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from("ok"))
                    .unwrap(),
            )
        }));

        let req = Request::builder()
            .method(Method::POST)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = svc.oneshot(req).await.unwrap();
        assert!(!response.headers().contains_key(ETAG));
    }

    #[tokio::test]
    async fn etag_layer_does_not_override_existing_etag() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header(ETAG, r#""handler-set""#)
                    .body(Body::from("body"))
                    .unwrap(),
            )
        }));

        let req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let response = svc.oneshot(req).await.unwrap();
        assert_eq!(
            response.headers().get(ETAG).unwrap().to_str().unwrap(),
            r#""handler-set""#
        );
    }

    #[tokio::test]
    async fn etag_layer_preserves_cache_control_on_304() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header(CACHE_CONTROL, "max-age=60")
                    .body(Body::from("stable content"))
                    .unwrap(),
            )
        }));

        let first_req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .body(Body::empty())
            .unwrap();
        let first = svc.clone().oneshot(first_req).await.unwrap();
        let etag = first.headers().get(ETAG).unwrap().clone();

        let second_req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .header(IF_NONE_MATCH, etag)
            .body(Body::empty())
            .unwrap();
        let second = svc.oneshot(second_req).await.unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            second
                .headers()
                .get(CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "max-age=60"
        );
    }

    #[tokio::test]
    async fn etag_layer_strips_set_cookie_from_304() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header(SET_COOKIE, "session=abc; HttpOnly")
                    .body(Body::from("content"))
                    .unwrap(),
            )
        }));

        let first = svc
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let etag = first.headers().get(ETAG).unwrap().clone();

        let second = svc
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/")
                    .header(IF_NONE_MATCH, etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        assert!(
            !second.headers().contains_key(SET_COOKIE),
            "Set-Cookie must be stripped from 304"
        );
    }

    // ── determinism across replicas ──────────────────────────────────────

    #[test]
    fn etag_derivation_is_deterministic_no_rng_or_clock() {
        let e1: ETag = (42_i64).into_etag();
        let e2: ETag = (42_i64).into_etag();
        let e3: ETag = (42_i64).into_etag();
        assert_eq!(e1, e2);
        assert_eq!(e2, e3);
    }

    // ── build_not_modified helper ────────────────────────────────────────

    #[test]
    fn build_not_modified_preserves_cache_control_and_vary() {
        let mut orig = HeaderMap::new();
        orig.insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
        orig.insert(VARY, HeaderValue::from_static("Accept"));
        orig.insert(SET_COOKIE, HeaderValue::from_static("tok=x"));

        let etag = ETag::strong("tag");
        let response = build_not_modified(&orig, &etag, None);

        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(
            response
                .headers()
                .get(CACHE_CONTROL)
                .unwrap()
                .to_str()
                .unwrap(),
            "no-cache"
        );
        assert_eq!(
            response.headers().get(VARY).unwrap().to_str().unwrap(),
            "Accept"
        );
        assert!(!response.headers().contains_key(SET_COOKIE));
    }

    // ── Integration: first GET → 200 + ETag, second → 304 ────────────────────

    #[tokio::test]
    async fn integration_first_get_200_second_get_304() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicI64, Ordering};

        let lock_version = Arc::new(AtomicI64::new(1));
        let lv = Arc::clone(&lock_version);

        let svc = EtagLayer::new().layer(tower::service_fn(move |_req: Request<Body>| {
            let v = lv.load(Ordering::SeqCst);
            async move {
                let etag: ETag = v.into_etag();
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(ETAG, etag.header_value())
                        .body(Body::from(format!("version={v}")))
                        .unwrap(),
                )
            }
        }));

        let first = svc
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/resource")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(first.status(), StatusCode::OK);
        let etag = first.headers().get(ETAG).cloned().unwrap();

        let second = svc
            .clone()
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/resource")
                    .header(IF_NONE_MATCH, etag.clone())
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(second.status(), StatusCode::NOT_MODIFIED);
        let body_bytes = second.into_body().collect().await.unwrap().to_bytes();
        assert!(body_bytes.is_empty(), "304 body must be empty");

        lock_version.store(2, Ordering::SeqCst);

        let third = svc
            .oneshot(
                Request::builder()
                    .method(Method::GET)
                    .uri("/resource")
                    .header(IF_NONE_MATCH, etag)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(third.status(), StatusCode::OK);
        let new_etag = third.headers().get(ETAG).unwrap();
        let old_etag: ETag = 1_i64.into_etag();
        assert_ne!(new_etag, &old_etag.header_value());
    }

    // ── CacheControl freshness (issue #1344) ─────────────────────────────

    #[test]
    fn cache_for_default_is_private_max_age() {
        assert_eq!(
            cache_for(Duration::from_secs(60)).header_value(),
            "private, max-age=60"
        );
    }

    #[test]
    fn cache_for_public_with_s_maxage_and_swr_orders_deterministically() {
        let v = cache_for(Duration::from_secs(60))
            .public()
            .s_maxage(Duration::from_secs(120))
            .stale_while_revalidate(Duration::from_secs(30))
            .header_value();
        assert_eq!(
            v,
            "public, max-age=60, s-maxage=120, stale-while-revalidate=30"
        );
    }

    #[test]
    fn cache_for_no_store_emits_only_no_store() {
        let v = cache_for(Duration::from_secs(60))
            .public()
            .s_maxage(Duration::from_secs(120))
            .stale_while_revalidate(Duration::from_secs(30))
            .no_store()
            .header_value();
        assert_eq!(v, "no-store");
    }

    #[test]
    fn cache_control_full_ordering() {
        let v = cache_for(Duration::from_secs(1))
            .public()
            .no_cache()
            .max_age(Duration::from_secs(10))
            .s_maxage(Duration::from_secs(20))
            .stale_while_revalidate(Duration::from_secs(30))
            .must_revalidate()
            .immutable()
            .header_value();
        assert_eq!(
            v,
            "public, no-cache, max-age=10, s-maxage=20, stale-while-revalidate=30, must-revalidate, immutable"
        );
    }

    #[test]
    fn cache_control_durations_render_as_whole_seconds() {
        let v = cache_for(Duration::from_millis(1500)).header_value();
        assert_eq!(v, "private, max-age=1");
    }

    #[test]
    fn cache_for_never_public_by_default() {
        let v = cache_for(Duration::from_secs(300)).header_value();
        assert!(!v.contains("public"), "default must not be public: {v}");
        assert!(v.contains("private"), "default must be private: {v}");
    }

    #[test]
    fn cache_for_private_stays_private_after_explicit_call() {
        let v = cache_for(Duration::from_secs(300)).private().header_value();
        assert_eq!(v, "private, max-age=300");
    }

    #[test]
    fn cache_for_public_is_explicit_opt_in() {
        let v = cache_for(Duration::from_secs(300)).public().header_value();
        assert!(v.starts_with("public"), "{v}");
    }

    #[tokio::test]
    async fn cache_control_wrap_sets_single_cache_control_header() {
        let response = cache_for(Duration::from_secs(60))
            .public()
            .wrap("hello".into_response());
        let values: Vec<_> = response.headers().get_all(CACHE_CONTROL).iter().collect();
        assert_eq!(values.len(), 1, "exactly one Cache-Control header");
        assert_eq!(values[0].to_str().unwrap(), "public, max-age=60");
    }

    #[tokio::test]
    async fn cache_control_wrap_replaces_existing_cache_control() {
        let base = Response::builder()
            .status(StatusCode::OK)
            .header(CACHE_CONTROL, "max-age=1")
            .body(Body::from("hi"))
            .unwrap();
        let response = cache_for(Duration::from_secs(60)).wrap(base);
        let values: Vec<_> = response.headers().get_all(CACHE_CONTROL).iter().collect();
        assert_eq!(values.len(), 1, "insert replaces, does not append");
        assert_eq!(values[0].to_str().unwrap(), "private, max-age=60");
    }

    #[tokio::test]
    async fn cache_control_tuple_sets_header() {
        let response = (cache_for(Duration::from_secs(90)).public(), "body").into_response();
        let values: Vec<_> = response.headers().get_all(CACHE_CONTROL).iter().collect();
        assert_eq!(values.len(), 1);
        assert_eq!(values[0].to_str().unwrap(), "public, max-age=90");
    }

    #[tokio::test]
    async fn fresh_when_or_with_cache_control_emits_single_header_on_200() {
        let headers = HeaderMap::new();
        let markup = "<h1>hi</h1>";
        let response = fresh_when(&headers, "v1")
            .or(cache_for(Duration::from_secs(60)).public().wrap(markup))
            .into_response();
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().contains_key(ETAG));
        let values: Vec<_> = response.headers().get_all(CACHE_CONTROL).iter().collect();
        assert_eq!(values.len(), 1, "exactly one Cache-Control on 200");
        assert_eq!(values[0].to_str().unwrap(), "public, max-age=60");
    }

    #[tokio::test]
    async fn fresh_when_or_preserves_cache_control_on_304() {
        let etag: ETag = "v1".into_etag();
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());

        let markup = "<h1>hi</h1>";
        let response = fresh_when(&headers, "v1")
            .or(cache_for(Duration::from_secs(60)).public().wrap(markup))
            .into_response();
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
        let values: Vec<_> = response.headers().get_all(CACHE_CONTROL).iter().collect();
        assert_eq!(values.len(), 1, "exactly one Cache-Control on 304");
        assert_eq!(values[0].to_str().unwrap(), "public, max-age=60");
    }

    // ── commas inside quoted tags (issue #3080) ─────────────────────────

    /// Sends one `GET` through `EtagLayer` and returns the status. The
    /// handler sets the `ETag` header to `etag`.
    async fn layer_status(etag: &'static str, if_none_match: &[&'static str]) -> StatusCode {
        let svc =
            EtagLayer::new().layer(tower::service_fn(move |_req: Request<Body>| async move {
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(ETAG, etag)
                        .body(Body::from("body"))
                        .unwrap(),
                )
            }));
        let mut req = Request::builder().method(Method::GET).uri("/");
        for value in if_none_match {
            req = req.header(IF_NONE_MATCH, *value);
        }
        svc.oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap()
            .status()
    }

    #[test]
    fn etag_with_comma_matches_its_own_header_value() {
        let etag = ETag::strong("a,b");
        let echo = etag.header_value();
        assert!(etag.matches_if_none_match(echo.to_str().unwrap()));
    }

    #[test]
    fn comma_inside_quotes_is_not_a_list_separator() {
        assert!(!ETag::strong("a").matches_if_none_match(r#""a,b""#));
        assert!(!ETag::strong("b").matches_if_none_match(r#""a,b""#));
    }

    #[test]
    fn etag_with_comma_matches_inside_a_list() {
        let etag = ETag::strong("a,b");
        assert!(etag.matches_if_none_match(r#""x", W/"a,b", "y""#));
    }

    #[test]
    fn unterminated_quote_never_matches() {
        assert!(!ETag::strong("abc").matches_if_none_match(r#""abc"#));
    }

    #[test]
    fn text_after_closing_quote_never_matches() {
        assert!(!ETag::strong("a").matches_if_none_match(r#""a"b"#));
        // The tag is `a, `. The text `b"` makes the member malformed.
        assert!(!ETag::strong("b").matches_if_none_match(r#""a, "b""#));
        assert!(ETag::strong("c").matches_if_none_match(r#""a"b, "c""#));
    }

    #[test]
    fn empty_members_do_not_match_empty_tag() {
        assert!(!ETag::strong("").matches_if_none_match(" , ,"));
        assert!(ETag::strong("abc").matches_if_none_match(r#", ,"abc","#));
    }

    #[test]
    fn unquoted_tag_still_matches() {
        assert!(ETag::strong("abc").matches_if_none_match("abc"));
        assert!(ETag::strong("def").matches_if_none_match(r#"abc, "def""#));
        assert!(ETag::strong("abc").matches_if_none_match("W/abc"));
    }

    #[test]
    fn fresh_when_with_comma_tag_is_fresh_on_echo() {
        let etag = ETag::strong("v1,2");
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());
        assert!(fresh_when(&headers, etag).is_fresh());
    }

    #[test]
    fn fresh_when_is_stale_when_tag_is_prefix_of_comma_tag() {
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, HeaderValue::from_static(r#""a,b""#));
        assert!(!fresh_when(&headers, ETag::strong("a")).is_fresh());
    }

    #[tokio::test]
    async fn etag_layer_304s_for_handler_etag_with_comma() {
        let status = layer_status(r#""a,b""#, &[r#""a,b""#]).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn etag_layer_200s_when_handler_etag_is_prefix_of_comma_tag() {
        let status = layer_status(r#""a""#, &[r#""a,b""#]).await;
        assert_eq!(status, StatusCode::OK);
    }

    /// A fix that joins the fields fails this test.
    #[tokio::test]
    async fn etag_layer_bad_field_does_not_hide_next_field() {
        let status = layer_status(r#""def""#, &[r#""abc"#, r#""def""#]).await;
        assert_eq!(status, StatusCode::NOT_MODIFIED);
    }

    #[test]
    fn tab_is_list_whitespace() {
        assert!(ETag::strong("b").matches_if_none_match("\"a\",\t\"b\""));
    }

    #[test]
    fn star_with_tag_field_is_not_a_wildcard() {
        let mut headers = HeaderMap::new();
        headers.append(IF_NONE_MATCH, HeaderValue::from_static(r#""a""#));
        headers.append(IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(!fresh_when(&headers, ETag::strong("zzz")).is_fresh());
    }

    #[test]
    fn star_in_each_field_is_a_wildcard() {
        let mut headers = HeaderMap::new();
        headers.append(IF_NONE_MATCH, HeaderValue::from_static("*"));
        headers.append(IF_NONE_MATCH, HeaderValue::from_static(" * "));
        assert!(fresh_when(&headers, ETag::strong("zzz")).is_fresh());
    }

    #[test]
    fn star_with_non_http_whitespace_is_not_a_wildcard() {
        let mut headers = HeaderMap::new();
        let value = HeaderValue::from_bytes("\u{a0}*\u{a0}".as_bytes()).unwrap();
        headers.insert(IF_NONE_MATCH, value);
        assert!(!fresh_when(&headers, ETag::strong("zzz")).is_fresh());
    }

    #[tokio::test]
    async fn etag_layer_star_with_tag_field_is_not_a_wildcard() {
        let status = layer_status(r#""zzz""#, &[r#""a""#, "*"]).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[test]
    fn obs_text_tag_does_not_hide_other_tags() {
        let mut headers = HeaderMap::new();
        let value = HeaderValue::from_bytes("\"caf\u{e9}\", \"abc\"".as_bytes()).unwrap();
        headers.insert(IF_NONE_MATCH, value);
        assert!(fresh_when(&headers, ETag::strong("abc")).is_fresh());
    }

    #[test]
    fn obs_text_tag_matches_its_echo() {
        let etag = ETag::strong("caf\u{e9}");
        let mut headers = HeaderMap::new();
        headers.insert(IF_NONE_MATCH, etag.header_value());
        assert!(fresh_when(&headers, etag).is_fresh());
    }

    /// Characterization for the Echo clone class: `sha256_hex` renders its
    /// digest through this file's own `hex_lower`, one of six byte-identical
    /// copies across the crate. Pinned against the well-known SHA-256("hello")
    /// test vector when `hex_lower` was replaced by the `hex` crate (already
    /// a dependency) at its call site.
    #[test]
    fn sha256_hex_is_pinned_hex() {
        assert_eq!(
            sha256_hex(b"hello"),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[tokio::test]
    async fn etag_layer_multi_value_handler_etag_never_304s() {
        let status = layer_status(r#""a", "b""#, &[r#""a""#]).await;
        assert_eq!(status, StatusCode::OK);
    }

    #[tokio::test]
    async fn etag_layer_handler_etag_with_stray_comma_never_304s() {
        for etag in [r#""a","#, r#","a""#] {
            assert_eq!(layer_status(etag, &[r#""a""#]).await, StatusCode::OK);
        }
    }

    #[tokio::test]
    async fn etag_layer_star_matches_unreadable_handler_etag() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header(ETAG, HeaderValue::from_bytes(b"\"\xff\"").unwrap())
                    .body(Body::from("body"))
                    .unwrap(),
            )
        }));
        let req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .header(IF_NONE_MATCH, "*")
            .body(Body::empty())
            .unwrap();
        let status = svc.oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::NOT_MODIFIED);
    }

    #[tokio::test]
    async fn etag_layer_unreadable_handler_etag_never_304s() {
        let svc = EtagLayer::new().layer(tower::service_fn(|_req: Request<Body>| async {
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(StatusCode::OK)
                    .header(ETAG, HeaderValue::from_bytes(b"\"\xff\"").unwrap())
                    .body(Body::from("body"))
                    .unwrap(),
            )
        }));
        let req = Request::builder()
            .method(Method::GET)
            .uri("/")
            .header(IF_NONE_MATCH, r#""""#)
            .body(Body::empty())
            .unwrap();
        let status = svc.oneshot(req).await.unwrap().status();
        assert_eq!(status, StatusCode::OK);
    }
}

#[cfg(test)]
mod proptests {
    //! Property tests for `If-None-Match` list parsing (issue #3080).
    use super::*;
    use proptest::prelude::*;

    /// An RFC 9110 `etagc` string. It contains visible ASCII characters other
    /// than `"`. It can contain `,`.
    const ETAGC: &str = "[\\x21\\x23-\\x7E]{0,12}";

    /// Formats a list of tags as an `If-None-Match` value.
    fn list(members: &[(String, bool)]) -> String {
        members
            .iter()
            .map(|(tag, weak)| {
                let etag = if *weak {
                    ETag::weak(tag.clone())
                } else {
                    ETag::strong(tag.clone())
                };
                etag.header_value().to_str().unwrap().to_owned()
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        /// A tag always matches its own header value, at all positions in a list.
        #[test]
        fn tag_matches_its_echo(
            tag in ETAGC,
            weak: bool,
            others in proptest::collection::vec((ETAGC, any::<bool>()), 0..4),
            at in any::<prop::sample::Index>(),
        ) {
            let etag = if weak { ETag::weak(tag.clone()) } else { ETag::strong(tag.clone()) };
            let mut members = others;
            members.insert(at.index(members.len() + 1), (tag, weak));
            prop_assert!(etag.matches_if_none_match(&list(&members)));
        }

        /// A tag never matches a list that does not contain it.
        #[test]
        fn tag_does_not_match_other_tags(
            tag in ETAGC,
            others in proptest::collection::vec((ETAGC, any::<bool>()), 0..4),
        ) {
            prop_assume!(others.iter().all(|(other, _)| *other != tag));
            prop_assert!(!ETag::strong(tag).matches_if_none_match(&list(&others)));
        }

        /// A tag never matches a longer tag that contains it before or after a comma.
        #[test]
        fn tag_does_not_match_a_longer_tag_with_comma(tag in ETAGC, other in ETAGC, tag_first: bool) {
            let joined = if tag_first { format!("{tag},{other}") } else { format!("{other},{tag}") };
            let value = ETag::strong(joined).header_value();
            prop_assert!(!ETag::strong(tag).matches_if_none_match(value.to_str().unwrap()));
        }

        /// The parser never panics.
        #[test]
        fn parser_never_panics(value in "[ -~\\t\\x{e9}]{0,40}") {
            let _ = ETag::strong("a").matches_if_none_match(&value);
        }
    }
}
