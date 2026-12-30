//! Tower middleware that caches HTTP GET responses.
//!
//! Only caches `GET` requests that produce `200 OK` responses.
//! Non-GET methods and non-200 responses pass through untouched.
//!
//! # Usage
//!
//! Mount the layer on a group of routes with
//! [`AppBuilder::scoped`](crate::app::AppBuilder::scoped):
//!
//! ```rust,no_run
//! use std::time::Duration;
//!
//! use autumn_web::cache::{CacheResponseLayer, MokaCache};
//! use autumn_web::prelude::*;
//!
//! #[get("/{id}")]
//! async fn product(Path(id): Path<i64>) -> String {
//!     format!("product {id}")
//! }
//!
//! #[autumn_web::main]
//! async fn main() {
//!     let pages = MokaCache::builder()
//!         .max_capacity(1_000)
//!         .ttl(Duration::from_secs(300))
//!         .build();
//!
//!     autumn_web::app()
//!         .scoped("/products", CacheResponseLayer::from_cache(pages), routes![product])
//!         .run()
//!         .await;
//! }
//! ```
//!
//! Do not build the layer inside `#[intercept(...)]`. That attribute takes a
//! path. It drops a call without an error, and the route runs uncached.

use std::borrow::Cow;
use std::convert::Infallible;
use std::fmt;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::{Body, Bytes};
use axum::extract::{NestedPath, OriginalUri};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri};
use http::Request;
use http_body_util::BodyExt;
use tower::{Layer, Service};

use super::Cache;

/// A cached HTTP response: status, headers, and body bytes.
///
/// An in-process store keeps this value and clones it for each hit, so the
/// body and the header values are shared, not copied. A store that keeps bytes
/// (Redis) keeps it as JSON, in the shape of [`StoredResponse`].
#[derive(Clone)]
struct CachedResponse {
    status: StatusCode,
    headers: HeaderMap,
    body: Bytes,
}

/// The JSON shape of a [`CachedResponse`].
///
/// Each byte string is a JSON string when it is UTF-8, else an array of
/// numbers ([`text_or_bytes`]). A reader takes both forms: an entry written by
/// an older release has only arrays, and it stays valid.
#[derive(serde::Deserialize, serde::Serialize)]
struct StoredResponse<'a> {
    status: u16,
    headers: Vec<StoredHeader<'a>>,
    #[serde(with = "text_or_bytes")]
    body: Cow<'a, [u8]>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct StoredHeader<'a> {
    name: Cow<'a, str>,
    #[serde(with = "text_or_bytes")]
    value: Cow<'a, [u8]>,
}

/// Bytes as a JSON string when they are UTF-8, else as an array of numbers.
///
/// An array takes three to four times the size of the text, and a reader
/// parses each number, so a page is worth the check.
mod text_or_bytes {
    use std::borrow::Cow;
    use std::fmt;

    use serde::de::{Deserializer, SeqAccess, Visitor};
    use serde::ser::Serializer;

    pub(super) fn serialize<S: Serializer>(
        bytes: &impl AsRef<[u8]>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        let bytes = bytes.as_ref();
        match std::str::from_utf8(bytes) {
            Ok(text) => serializer.serialize_str(text),
            Err(_) => serializer.collect_seq(bytes),
        }
    }

    pub(super) fn deserialize<'de, 'a, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Cow<'a, [u8]>, D::Error> {
        deserializer.deserialize_any(TextOrBytes).map(Cow::Owned)
    }

    struct TextOrBytes;

    impl<'de> Visitor<'de> for TextOrBytes {
        type Value = Vec<u8>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a string or an array of bytes")
        }

        fn visit_str<E>(self, text: &str) -> Result<Self::Value, E> {
            Ok(text.as_bytes().to_vec())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut bytes = Vec::new();
            while let Some(byte) = seq.next_element()? {
                bytes.push(byte);
            }
            Ok(bytes)
        }
    }
}

impl serde::Serialize for CachedResponse {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        StoredResponse {
            status: self.status.as_u16(),
            headers: self
                .headers
                .iter()
                .map(|(name, value)| StoredHeader {
                    name: Cow::Borrowed(name.as_str()),
                    value: Cow::Borrowed(value.as_bytes()),
                })
                .collect(),
            body: Cow::Borrowed(&self.body),
        }
        .serialize(serializer)
    }
}

impl<'de> serde::Deserialize<'de> for CachedResponse {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error as _;

        let stored = StoredResponse::deserialize(deserializer)?;
        let mut headers = HeaderMap::with_capacity(stored.headers.len());
        for header in stored.headers {
            headers.append(
                HeaderName::from_bytes(header.name.as_bytes()).map_err(D::Error::custom)?,
                HeaderValue::from_bytes(&header.value).map_err(D::Error::custom)?,
            );
        }
        Ok(Self {
            status: StatusCode::from_u16(stored.status).map_err(D::Error::custom)?,
            headers,
            body: Bytes::from(stored.body.into_owned()),
        })
    }
}

/// Build the entry for a response. The bytes are copied: the originals can be
/// a small slice of a large read buffer, which the entry would keep alive.
fn cached_response_from_parts(parts: &http::response::Parts, body: &Bytes) -> CachedResponse {
    let mut headers = HeaderMap::with_capacity(parts.headers.len());
    for (name, value) in &parts.headers {
        if let Ok(value) = HeaderValue::from_bytes(value.as_bytes()) {
            headers.append(name.clone(), value);
        }
    }

    CachedResponse {
        status: parts.status,
        headers,
        body: Bytes::copy_from_slice(body),
    }
}

fn cached_response_into_response(cached: CachedResponse) -> axum::response::Response {
    let mut response = axum::response::Response::new(Body::from(cached.body));
    *response.status_mut() = cached.status;
    *response.headers_mut() = cached.headers;
    response
}

/// The store key of a page. `Display` writes it.
struct PageKey<'a> {
    /// The URI as the app received it.
    original: &'a Uri,
    /// The URI at this layer, when it is not `original` without a group prefix.
    rewritten: Option<&'a Uri>,
}

impl<'a> PageKey<'a> {
    /// A nested router removes its prefix from the URI. `OriginalUri` keeps the
    /// full path, so `/products/1` and `/posts/1` do not share a page.
    ///
    /// An app can also rewrite the URI in front of this layer, for example to
    /// keep one page per variant. That URI stays in the key.
    fn of(req: &'a Request<Body>) -> Self {
        let uri = req.uri();
        let Some(OriginalUri(original)) = req.extensions().get::<OriginalUri>() else {
            return Self {
                original: uri,
                rewritten: None,
            };
        };
        let nested = req.extensions().get::<NestedPath>();
        let expected = path_in_group(original.path(), nested.map_or("", NestedPath::as_str));
        let is_rewritten = original.query() != uri.query() || expected != uri.path();
        Self {
            original,
            rewritten: is_rewritten.then_some(uri),
        }
    }
}

/// The path that a router nested at `prefix` sees for `path`.
///
/// A segment of `prefix` can be a parameter, so this counts segments and does
/// not compare them.
fn path_in_group<'a>(path: &'a str, prefix: &str) -> &'a str {
    let mut rest = path;
    for _ in prefix.split('/').skip(1).filter(|part| !part.is_empty()) {
        let segment = rest.strip_prefix('/').unwrap_or(rest);
        rest = segment.find('/').map_or("", |end| &segment[end..]);
    }
    // A request for the prefix itself has the path `/` in the group.
    if rest.is_empty() { "/" } else { rest }
}

impl fmt::Display for PageKey<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "http:{}", self.original)?;
        // A URI has no space, so the two parts cannot run together.
        self.rewritten.map_or(Ok(()), |uri| write!(f, " {uri}"))
    }
}

/// Tower layer that caches HTTP GET responses.
///
/// Mount it on a group of routes with
/// [`AppBuilder::scoped`](crate::app::AppBuilder::scoped).
///
/// Caching rules:
/// - Only `GET` requests are cached.
/// - Only `200 OK` responses are cached.
/// - The cache key is `http:` and the request URI: path + query string. In a
///   `scoped` group the path includes the group's prefix, so groups can share
///   one store. `invalidate("http:/products/1")` removes one page.
/// - If a layer in front of this one rewrites the URI, the key is `http:`, the
///   request URI, a space and the rewritten URI.
/// - The layer sets no time to live. Entries expire only if the store does it.
///
/// # Only wrap responses that are the same for every visitor
///
/// That last rule is the whole contract: the key is the URI and *nothing
/// else*. This layer does not read `Vary`, does not read `Cache-Control`,
/// and does not look at cookies — so whatever the first visitor's request
/// produced for a URI is replayed verbatim to everyone else who asks for it
/// until the entry expires. Wrapping a handler whose body depends on who is
/// asking — a session, a signed-in user, a
/// [`Consent`](crate::consent::Consent) decision, a per-visitor CSRF token —
/// leaks one visitor's page to the next.
///
/// Stamping `Vary: Cookie` or `Cache-Control: private, no-store` on such a
/// response does not make it safe to wrap. Those headers instruct *HTTP*
/// caches — the browser, a CDN, a reverse proxy — and this layer is not one
/// of those; it sits inside the application, above the handler, and hits
/// before any of them are consulted.
///
/// So either keep per-visitor routes out of this layer entirely, or give the
/// cache a key that includes what the response varies on.
#[derive(Clone)]
pub struct CacheResponseLayer {
    store: Arc<dyn Cache>,
}

impl CacheResponseLayer {
    /// Create a layer backed by the given cache store.
    pub fn from_cache(store: impl Cache + 'static) -> Self {
        Self {
            store: Arc::new(store),
        }
    }

    /// Create from an existing `Arc<dyn Cache>`.
    pub fn from_shared(store: Arc<dyn Cache>) -> Self {
        Self { store }
    }

    /// Create from the global cache registered in `AppState`.
    ///
    /// Returns `None` when no global cache has been registered (i.e. the app
    /// is running with the default per-function Moka caches only).
    #[must_use]
    pub fn from_app(state: &crate::state::AppState) -> Option<Self> {
        state.cache().map(Self::from_shared)
    }
}

impl<S> Layer<S> for CacheResponseLayer {
    type Service = CacheResponseService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        CacheResponseService {
            inner,
            store: self.store.clone(),
        }
    }
}

/// The [`Service`] produced by [`CacheResponseLayer`].
#[derive(Clone)]
pub struct CacheResponseService<S> {
    inner: S,
    store: Arc<dyn Cache>,
}

impl<S> Service<Request<Body>> for CacheResponseService<S>
where
    S: Service<Request<Body>, Response = axum::response::Response, Error = Infallible>
        + Clone
        + Send
        + 'static,
    S::Future: Send,
{
    type Response = axum::response::Response;
    type Error = Infallible;
    type Future = std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<Self::Response, Self::Error>> + Send>,
    >;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<Body>) -> Self::Future {
        if req.method() != Method::GET {
            return Box::pin(self.inner.call(req));
        }

        let key = PageKey::of(&req);

        // Format the key into a stack buffer to skip a heap allocation per request. An empty key
        // means the key did not fit, and the code below falls back to an allocated String.
        let mut buf = [0u8; 512];
        let cache_key_str = {
            let mut cursor = &mut buf[..];
            if std::io::Write::write_fmt(&mut cursor, format_args!("{key}")).is_ok() {
                let len = 512 - cursor.len();
                std::str::from_utf8(&buf[..len]).unwrap_or_default()
            } else {
                ""
            }
        };

        let store = self.store.clone();

        let cache_hit = if cache_key_str.is_empty() {
            super::get_cached::<CachedResponse>(store.as_ref(), &key.to_string())
        } else {
            super::get_cached::<CachedResponse>(store.as_ref(), cache_key_str)
        };

        if let Some(cached) = cache_hit {
            let resp = cached_response_into_response(cached);
            return Box::pin(async move { Ok(resp) });
        }

        let mut inner = self.inner.clone();
        let cache_key = if cache_key_str.is_empty() {
            key.to_string()
        } else {
            cache_key_str.to_owned()
        };

        Box::pin(async move {
            let response = inner.call(req).await?;

            if response.status() != StatusCode::OK {
                return Ok(response);
            }

            let (parts, body) = response.into_parts();

            let Ok(collected) = body.collect().await else {
                let resp = axum::response::Response::builder()
                    .status(StatusCode::INTERNAL_SERVER_ERROR)
                    .body(Body::empty())
                    .expect("infallible response builder");
                return Ok(resp);
            };
            let body_bytes = collected.to_bytes();

            let cached = cached_response_from_parts(&parts, &body_bytes);
            super::insert_cached(store.as_ref(), &cache_key, cached, None);

            let response = axum::response::Response::from_parts(parts, Body::from(body_bytes));
            Ok(response)
        })
    }
}

#[cfg(all(test, feature = "cache-moka"))]
mod tests {
    use super::*;
    use crate::cache::RawCacheBytes;
    use proptest::strategy::Strategy as _;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tower::{ServiceBuilder, ServiceExt};

    #[derive(Default)]
    struct RawOnlyCache {
        entries: Mutex<HashMap<String, Vec<u8>>>,
    }

    impl Cache for RawOnlyCache {
        fn get_value(&self, key: &str) -> Option<Arc<dyn std::any::Any + Send + Sync>> {
            self.entries
                .lock()
                .expect("raw cache lock poisoned")
                .get(key)
                .cloned()
                .map(|bytes| Arc::new(RawCacheBytes(bytes)) as Arc<dyn std::any::Any + Send + Sync>)
        }

        fn insert_value(&self, _key: &str, _value: Arc<dyn std::any::Any + Send + Sync>) {}

        fn insert_raw_bytes(&self, key: &str, bytes: Vec<u8>, _ttl: Option<std::time::Duration>) {
            self.entries
                .lock()
                .expect("raw cache lock poisoned")
                .insert(key.to_owned(), bytes);
        }

        fn invalidate(&self, key: &str) {
            self.entries
                .lock()
                .expect("raw cache lock poisoned")
                .remove(key);
        }

        fn clear(&self) {
            self.entries
                .lock()
                .expect("raw cache lock poisoned")
                .clear();
        }
    }

    /// Build a test service that returns a fixed body and counts calls.
    fn counting_service(
        counter: Arc<AtomicUsize>,
        body: &'static str,
    ) -> impl Service<
        Request<Body>,
        Response = axum::response::Response,
        Error = Infallible,
        Future = impl std::future::Future<Output = Result<axum::response::Response, Infallible>> + Send,
    > + Clone
    + Send
    + 'static {
        let body = body.to_owned();
        tower::service_fn(move |_req: Request<Body>| {
            let counter = counter.clone();
            let body = body.clone();
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from(body))
                    .expect("infallible response builder"))
            }
        })
    }

    #[tokio::test]
    async fn caches_get_responses() {
        let store = super::super::MokaCache::new(100, None);
        let counter = Arc::new(AtomicUsize::new(0));

        let mut svc = ServiceBuilder::new()
            .layer(CacheResponseLayer::from_cache(store))
            .service(counting_service(counter.clone(), "hello"));

        // First request — cache miss
        let req = Request::get("/test")
            .body(Body::empty())
            .expect("infallible response builder");
        let resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = http_body_util::BodyExt::collect(resp.into_body())
            .await
            .expect("infallible response builder")
            .to_bytes();
        assert_eq!(body.as_ref(), b"hello");
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        // Second request — cache hit, inner service NOT called
        let req = Request::get("/test")
            .body(Body::empty())
            .expect("infallible response builder");
        let resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(resp.status(), StatusCode::OK);
        let body = http_body_util::BodyExt::collect(resp.into_body())
            .await
            .expect("infallible response builder")
            .to_bytes();
        assert_eq!(body.as_ref(), b"hello");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "inner should not be called again"
        );
    }

    #[tokio::test]
    async fn caches_get_responses_with_raw_byte_backends() {
        let store = Arc::new(RawOnlyCache::default());
        let counter = Arc::new(AtomicUsize::new(0));

        let inner = {
            let counter = counter.clone();
            tower::service_fn(move |_req: Request<Body>| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(
                        axum::response::Response::builder()
                            .status(StatusCode::OK)
                            .header("x-cache-test", "persisted")
                            .body(Body::from("redis-like"))
                            .expect("infallible response builder"),
                    )
                }
            })
        };

        let mut svc = ServiceBuilder::new()
            .layer(CacheResponseLayer::from_shared(store))
            .service(inner);

        let req = Request::get("/redis-backed")
            .body(Body::empty())
            .expect("infallible response builder");
        let resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(resp.status(), StatusCode::OK);

        let req = Request::get("/redis-backed")
            .body(Body::empty())
            .expect("infallible response builder");
        let resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get("x-cache-test")
                .and_then(|v| v.to_str().ok()),
            Some("persisted")
        );
        let body = http_body_util::BodyExt::collect(resp.into_body())
            .await
            .expect("infallible response builder")
            .to_bytes();
        assert_eq!(body.as_ref(), b"redis-like");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "raw-byte backends should cache HTTP responses"
        );
    }

    async fn get_page<S>(svc: &mut S, uri: &str) -> (http::HeaderMap, Bytes)
    where
        S: Service<Request<Body>, Response = axum::response::Response, Error = Infallible>,
    {
        let req = Request::get(uri).body(Body::empty()).expect("a request");
        let resp = svc.ready().await.expect("ready").call(req).await;
        let (parts, body) = resp.expect("infallible").into_parts();
        assert_eq!(parts.status, StatusCode::OK);
        let body = body.collect().await.expect("a whole body").to_bytes();
        (parts.headers, body)
    }

    fn never_called() -> impl Service<
        Request<Body>,
        Response = axum::response::Response,
        Error = Infallible,
        Future = impl std::future::Future<Output = Result<axum::response::Response, Infallible>> + Send,
    > + Clone
    + Send
    + 'static {
        tower::service_fn(|_req: Request<Body>| async { panic!("the page is in the cache") })
    }

    #[tokio::test]
    async fn an_entry_of_an_older_release_is_still_served() {
        let store = Arc::new(RawOnlyCache::default());
        store.insert_raw_bytes(
            "http:/old",
            br#"{"status":200,"headers":[{"name":"x-old","value":[121,101,115]}],"body":[104,105,255]}"#
                .to_vec(),
            None,
        );
        let mut svc = CacheResponseLayer::from_shared(store).layer(never_called());

        let (headers, body) = get_page(&mut svc, "/old").await;
        assert_eq!(headers["x-old"], "yes");
        assert_eq!(body.as_ref(), b"hi\xff");
    }

    #[tokio::test]
    async fn a_text_page_is_stored_as_text() {
        const PAGE: &str = "<p class=\"x\">caf\u{e9}\n\u{0}</p>";
        let store = Arc::new(RawOnlyCache::default());
        let mut svc = CacheResponseLayer::from_shared(store.clone()).layer(tower::service_fn(
            |_req: Request<Body>| async {
                Ok::<_, Infallible>(
                    axum::response::Response::builder()
                        .header("set-cookie", "a=1")
                        .header("set-cookie", "b=2")
                        .header(
                            "x-latin-1",
                            HeaderValue::from_bytes(b"\xe9").expect("a value"),
                        )
                        .body(Body::from(PAGE))
                        .expect("a response"),
                )
            },
        ));
        let miss = get_page(&mut svc, "/text").await;

        let stored: serde_json::Value =
            serde_json::from_slice(&store.entries.lock().expect("lock")["http:/text"])
                .expect("the entry is JSON");
        assert_eq!(
            stored,
            serde_json::json!({
                "status": 200,
                "headers": [
                    { "name": "set-cookie", "value": "a=1" },
                    { "name": "set-cookie", "value": "b=2" },
                    { "name": "x-latin-1", "value": [0xe9] },
                ],
                "body": PAGE,
            })
        );

        let mut cached = CacheResponseLayer::from_shared(store).layer(never_called());
        assert_eq!(get_page(&mut cached, "/text").await, miss);
    }

    /// A store entry that is JSON but not a response is a miss, not an error.
    #[tokio::test]
    async fn an_unreadable_entry_is_a_miss() {
        for entry in [
            r#"{"status":99,"headers":[],"body":"x"}"#,
            r#"{"status":200,"headers":[{"name":"a b","value":"x"}],"body":"x"}"#,
            r#"{"status":200,"headers":[{"name":"a","value":"x\ny"}],"body":"x"}"#,
            r#"{"status":200,"headers":[],"body":7}"#,
            r#"{"status":200,"headers":[],"body":[256]}"#,
        ] {
            let store = Arc::new(RawOnlyCache::default());
            store.insert_raw_bytes("http:/bad", entry.as_bytes().to_vec(), None);
            let counter = Arc::new(AtomicUsize::new(0));
            let mut svc = CacheResponseLayer::from_shared(store)
                .layer(counting_service(counter.clone(), "fresh"));
            let (_, body) = get_page(&mut svc, "/bad").await;
            assert_eq!(body.as_ref(), b"fresh", "{entry}");
            assert_eq!(counter.load(Ordering::SeqCst), 1, "{entry}");
        }
    }

    #[tokio::test]
    async fn in_process_hits_share_one_body() {
        let store = super::super::MokaCache::new(100, None);
        let mut svc = CacheResponseLayer::from_cache(store)
            .layer(counting_service(Arc::new(AtomicUsize::new(0)), "hello"));
        get_page(&mut svc, "/shared").await;
        let (_, first) = get_page(&mut svc, "/shared").await;
        let (_, second) = get_page(&mut svc, "/shared").await;
        assert_eq!(first.as_ref(), b"hello");
        assert_eq!(first.as_ptr(), second.as_ptr(), "a hit copied the body");
    }

    proptest::proptest! {
        #[test]
        fn any_body_survives_a_byte_store(
            body in proptest::prop_oneof![
                proptest::collection::vec(proptest::prelude::any::<u8>(), 0..200),
                proptest::prelude::any::<String>().prop_map(String::into_bytes),
            ],
        ) {
            let entry = CachedResponse {
                status: StatusCode::OK,
                headers: HeaderMap::new(),
                body: Bytes::from(body.clone()),
            };
            let json = serde_json::to_vec(&entry).expect("the entry encodes");
            let read: CachedResponse = serde_json::from_slice(&json).expect("the entry decodes");
            proptest::prop_assert_eq!(read.body.as_ref(), body.as_slice());
        }
    }

    #[tokio::test]
    async fn does_not_cache_post_requests() {
        let store = super::super::MokaCache::new(100, None);
        let counter = Arc::new(AtomicUsize::new(0));

        let mut svc = ServiceBuilder::new()
            .layer(CacheResponseLayer::from_cache(store))
            .service(counting_service(counter.clone(), "created"));

        let req = Request::post("/items")
            .body(Body::empty())
            .expect("infallible response builder");
        let _resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        let req = Request::post("/items")
            .body(Body::empty())
            .expect("infallible response builder");
        let _resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            2,
            "POST should not be cached"
        );
    }

    #[tokio::test]
    async fn does_not_cache_non_200_responses() {
        let store = super::super::MokaCache::new(100, None);
        let counter = Arc::new(AtomicUsize::new(0));

        let svc_inner = {
            let counter = counter.clone();
            tower::service_fn(move |_req: Request<Body>| {
                let counter = counter.clone();
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, Infallible>(
                        axum::response::Response::builder()
                            .status(StatusCode::NOT_FOUND)
                            .body(Body::from("not found"))
                            .expect("infallible response builder"),
                    )
                }
            })
        };

        let mut svc = ServiceBuilder::new()
            .layer(CacheResponseLayer::from_cache(store))
            .service(svc_inner);

        let req = Request::get("/missing")
            .body(Body::empty())
            .expect("infallible response builder");
        let resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);

        let req = Request::get("/missing")
            .body(Body::empty())
            .expect("infallible response builder");
        let resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(resp.status(), StatusCode::NOT_FOUND);
        assert_eq!(
            counter.load(Ordering::SeqCst),
            2,
            "404 should not be cached"
        );
    }

    #[tokio::test]
    async fn different_uris_cached_separately() {
        let store = super::super::MokaCache::new(100, None);
        let counter = Arc::new(AtomicUsize::new(0));

        let mut svc = ServiceBuilder::new()
            .layer(CacheResponseLayer::from_cache(store))
            .service(counting_service(counter.clone(), "ok"));

        let req = Request::get("/a")
            .body(Body::empty())
            .expect("infallible response builder");
        let _resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        let req = Request::get("/b")
            .body(Body::empty())
            .expect("infallible response builder");
        let _resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(
            counter.load(Ordering::SeqCst),
            2,
            "different URIs should miss"
        );

        let req = Request::get("/a")
            .body(Body::empty())
            .expect("infallible response builder");
        let _resp = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req)
            .await
            .expect("infallible response builder");
        assert_eq!(counter.load(Ordering::SeqCst), 2, "/a should be cached");
    }

    /// Answers with the URI that the handler sees, so a page names its route.
    async fn seen_uri(OriginalUri(uri): OriginalUri) -> String {
        uri.to_string()
    }

    #[tokio::test]
    async fn nested_groups_on_one_store_keep_their_own_pages() {
        let store = Arc::new(RawOnlyCache::default());
        let group = || {
            axum::Router::new()
                .route("/", axum::routing::get(seen_uri))
                .route("/{id}", axum::routing::get(seen_uri))
                .layer(CacheResponseLayer::from_shared(store.clone()))
        };
        let mut app = axum::Router::new()
            .nest("/products", group())
            .nest("/posts", group())
            .nest("/shops/{shop}", group())
            .nest("/v1", axum::Router::new().nest("/deep", group()))
            .into_service();

        let pages = [
            "/posts",
            "/posts/1",
            "/posts/1?x=1",
            "/products",
            "/products/1",
            "/shops/a/1",
            "/shops/b/1",
            "/v1/deep/1",
        ];
        for _ in 0..2 {
            for page in pages {
                assert_eq!(get_page(&mut app, page).await.1, page);
            }
        }

        let mut keys: Vec<_> = store
            .entries
            .lock()
            .expect("lock")
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(keys, pages.map(|page| format!("http:{page}")));
    }

    /// A rewrite can give a path that looks like one a nested router makes.
    #[test]
    fn a_rewrite_to_the_end_of_the_path_stays_in_the_key() {
        let mut keys = Vec::new();
        for rewritten in ["/shop/page", "/page", "/"] {
            let mut req = Request::get(rewritten)
                .body(Body::empty())
                .expect("a request");
            req.extensions_mut()
                .insert(OriginalUri(Uri::from_static("/shop/page")));
            keys.push(PageKey::of(&req).to_string());
        }
        assert_eq!(
            keys,
            [
                "http:/shop/page",
                "http:/shop/page /page",
                "http:/shop/page /",
            ]
        );
    }

    #[test]
    fn path_in_group_removes_the_prefix_segments() {
        for (path, prefix, expected) in [
            ("/a/b", "", "/a/b"),
            ("/a/b", "/a", "/b"),
            ("/a", "/a", "/"),
            ("/a/", "/a", "/"),
            ("/a/b", "/a/", "/b"),
            ("/a//b", "/a", "//b"),
            ("/shops/x/1", "/shops/{shop}", "/1"),
        ] {
            assert_eq!(path_in_group(path, prefix), expected, "{path} in {prefix}");
        }
    }

    /// An app can vary the key by a rewrite of the URI in front of the layer.
    #[tokio::test]
    async fn a_rewritten_uri_stays_in_the_key() {
        let store = Arc::new(RawOnlyCache::default());
        let counter = Arc::new(AtomicUsize::new(0));
        let cached = CacheResponseLayer::from_shared(store.clone())
            .layer(counting_service(counter.clone(), "page"));
        let mut svc = ServiceBuilder::new()
            .map_request(|mut req: Request<Body>| {
                let original = req.uri().clone();
                let plan = req.headers()["x-plan"].to_str().expect("text").to_owned();
                *req.uri_mut() = format!("/page?plan={plan}").parse().expect("a URI");
                req.extensions_mut().insert(OriginalUri(original));
                req
            })
            .service(cached);

        for plan in ["free", "paid", "free", "paid"] {
            let req = Request::get("/page")
                .header("x-plan", plan)
                .body(Body::empty())
                .expect("a request");
            svc.ready()
                .await
                .expect("ready")
                .call(req)
                .await
                .expect("infallible");
        }
        assert_eq!(counter.load(Ordering::SeqCst), 2, "one page per plan");
        assert!(
            store
                .entries
                .lock()
                .expect("lock")
                .contains_key("http:/page /page?plan=free")
        );
    }

    #[test]
    fn from_shared_accepts_arc() {
        let store = Arc::new(super::super::MokaCache::new(100, None));
        let _layer = CacheResponseLayer::from_shared(store);
    }

    #[tokio::test]
    async fn caches_get_responses_very_long_uri() {
        let store = super::super::MokaCache::new(100, None);
        let counter = Arc::new(AtomicUsize::new(0));

        let mut svc = ServiceBuilder::new()
            .layer(CacheResponseLayer::from_cache(store))
            .service(counting_service(counter.clone(), "hello"));

        let long_uri = format!("/test/{}", "a".repeat(1000));

        let req1 = Request::get(&long_uri)
            .body(Body::empty())
            .expect("infallible response builder");

        let resp1 = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req1)
            .await
            .expect("infallible response builder");

        assert_eq!(resp1.status(), StatusCode::OK);
        assert_eq!(counter.load(Ordering::SeqCst), 1);

        let req2 = Request::get(&long_uri)
            .body(Body::empty())
            .expect("infallible response builder");

        let resp2 = svc
            .ready()
            .await
            .expect("infallible response builder")
            .call(req2)
            .await
            .expect("infallible response builder");

        assert_eq!(resp2.status(), StatusCode::OK);
        assert_eq!(
            counter.load(Ordering::SeqCst),
            1,
            "Should be cached despite long URI"
        );
    }
}
