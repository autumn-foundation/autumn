//! Request logs, spans and trace-context headers.

use std::time::Duration;

use bytes::Bytes;
use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::budget::RetryGate;
use super::error::ClientError;
use super::redirect::is_sensitive_header;

pub(super) fn log_request(
    method: &str,
    url: &reqwest::Url,
    status: u16,
    elapsed: Duration,
    headers: &HeaderMap,
) {
    let host = url.host_str().unwrap_or("unknown");
    let path = url.path();

    let sent_headers: Vec<&str> = headers
        .keys()
        .map(HeaderName::as_str)
        .filter(|k| !is_sensitive_header(k))
        .collect();

    tracing::info!(
        http.method = method,
        http.host = host,
        http.path = path,
        http.status = status,
        http.elapsed_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX),
        http.sent_headers = ?sent_headers,
        "outbound request"
    );
}

/// Open the CLIENT span for one outbound attempt (issue #3064).
///
/// Field names follow the OpenTelemetry HTTP client conventions. The span
/// holds the URL path only, not the query: a query can hold secrets.
pub(super) fn client_attempt_span(method: &Method, url: &str, attempt: u32) -> tracing::Span {
    let span = tracing::info_span!(
        "http.client.request",
        otel.name = %method,
        otel.kind = "client",
        http.request.method = %method,
        server.address = tracing::field::Empty,
        url.path = tracing::field::Empty,
        http.request.resend_count = tracing::field::Empty,
        http.response.status_code = tracing::field::Empty,
        error.type = tracing::field::Empty,
        otel.status_code = tracing::field::Empty,
    );
    // The conventions leave `resend_count` unset on the first attempt.
    if attempt > 0 {
        span.record("http.request.resend_count", attempt);
    }
    // Parse the URL only when a subscriber listens.
    if !span.is_disabled()
        && let Ok(parsed) = reqwest::Url::parse(url)
    {
        span.record("server.address", parsed.host_str().unwrap_or_default());
        span.record("url.path", parsed.path());
    }
    span
}

/// Record the response status on an attempt span. A 4xx or 5xx status sets
/// the span status to `ERROR`, as the HTTP client conventions require.
pub(super) fn record_attempt_status(span: &tracing::Span, status: u16) {
    span.record("http.response.status_code", status);
    if status >= 400 {
        span.record("otel.status_code", "ERROR");
    }
}

/// Record a failed attempt: the error class and the `ERROR` span status.
pub(super) fn record_attempt_error(span: &tracing::Span, kind: &'static str) {
    span.record("error.type", kind);
    span.record("otel.status_code", "ERROR");
}

/// Read the response body inside the attempt `span`, so the span covers the
/// body transfer. A read failure sets `error.type = "body"`, and `gate`
/// classifies it (see [`RetryGate::body_error`]).
pub(super) async fn read_body_in_span(
    response: reqwest::Response,
    span: &tracing::Span,
    gate: &RetryGate,
) -> Result<Bytes, ClientError> {
    use tracing::Instrument as _;

    let body = response.bytes().instrument(span.clone()).await;
    if body.is_err() {
        record_attempt_error(span, "body");
    }
    body.map_err(|e| gate.body_error(e))
}

/// Send `request` inside `span`, then record the status code or the error
/// class on the span.
///
/// The caller keeps `span` open through the body read, and ends it before a
/// `Retry-After` sleep: the sleep is not part of the attempt.
pub(super) async fn send_in_span(
    request: reqwest::RequestBuilder,
    span: &tracing::Span,
) -> Result<reqwest::Response, reqwest::Error> {
    use tracing::Instrument as _;

    let sent = request.send().instrument(span.clone()).await;
    record_send_outcome(span, &sent);
    sent
}

/// Record the status code or the error class of one send on its attempt
/// `span`.
pub(super) fn record_send_outcome(
    span: &tracing::Span,
    sent: &Result<reqwest::Response, reqwest::Error>,
) {
    match sent {
        Ok(response) => record_attempt_status(span, response.status().as_u16()),
        Err(error) => {
            let kind = if error.is_timeout() {
                "timeout"
            } else if error.is_connect() {
                "connect"
            } else {
                "request"
            };
            record_attempt_error(span, kind);
        }
    }
}

/// Inject the W3C trace-context headers of the active span, except the ones
/// that [`trace_headers_to_send`] drops for `caller_headers`.
pub(super) fn inject_trace_context(
    builder: reqwest::RequestBuilder,
    caller_headers: &HeaderMap,
) -> reqwest::RequestBuilder {
    let mut builder = builder;
    for (name, value) in trace_headers_to_send(trace_context_headers(), caller_headers) {
        builder = builder.header(name, value);
    }
    builder
}

/// The injected trace headers to send. Skip a name that `caller_headers`
/// holds: `RequestBuilder::header` appends, so if not, the request sends both
/// values.
///
/// `traceparent` and `tracestate` are one W3C context. When the caller sets
/// either one, skip both, so the request never mixes two contexts.
pub(super) fn trace_headers_to_send(
    injected: Vec<(String, HeaderValue)>,
    caller_headers: &HeaderMap,
) -> Vec<(String, HeaderValue)> {
    const W3C_PAIR: [&str; 2] = ["traceparent", "tracestate"];
    let caller_has_context = W3C_PAIR
        .iter()
        .any(|name| caller_headers.contains_key(*name));
    injected
        .into_iter()
        .filter(|(name, _)| {
            let paired = caller_has_context && W3C_PAIR.contains(&name.as_str());
            !paired && !caller_headers.contains_key(name.as_str())
        })
        .collect()
}

/// Add the current request's id as `x-request-id` (issue #3064). Do nothing
/// when the caller set the header, or when there is no current request.
pub(super) fn add_current_request_id(headers: &mut HeaderMap) {
    static X_REQUEST_ID: HeaderName = HeaderName::from_static("x-request-id");
    if headers.contains_key(&X_REQUEST_ID) {
        return;
    }
    if let Some(value) =
        crate::log::context::current_request_id().and_then(|id| HeaderValue::from_str(&id).ok())
    {
        headers.insert(X_REQUEST_ID.clone(), value);
    }
}

/// The W3C trace-context headers for the active span. Empty when the
/// `telemetry-otlp` feature is disabled or no span has a valid context.
#[allow(clippy::missing_const_for_fn)]
pub(super) fn trace_context_headers() -> Vec<(String, HeaderValue)> {
    #[cfg(not(feature = "telemetry-otlp"))]
    {
        Vec::new()
    }
    #[cfg(feature = "telemetry-otlp")]
    {
        use std::collections::HashMap;
        use tracing_opentelemetry::OpenTelemetrySpanExt as _;
        let cx = tracing::Span::current().context();
        let mut map = HashMap::<String, String>::new();
        opentelemetry::global::get_text_map_propagator(|propagator| {
            propagator.inject_context(&cx, &mut TraceHeaderInjector(&mut map));
        });
        map.into_iter()
            .filter_map(|(name, value)| Some((name, HeaderValue::from_str(&value).ok()?)))
            .collect()
    }
}

#[cfg(feature = "telemetry-otlp")]
pub(super) struct TraceHeaderInjector<'a>(&'a mut std::collections::HashMap<String, String>);

#[cfg(feature = "telemetry-otlp")]
impl opentelemetry::propagation::Injector for TraceHeaderInjector<'_> {
    fn set(&mut self, key: &str, value: String) {
        self.0.insert(key.to_owned(), value);
    }
}
