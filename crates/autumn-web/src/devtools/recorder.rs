//! The recorder: one [`RequestRecord`] per request, published to the buffer
//! and every open event stream.
//!
//! It wraps the whole application, outside the request-id layer, so the
//! response it sees carries `X-Request-Id` and the framework's error
//! metadata. While the inner service runs it scopes a [`QuerySink`] the
//! database layer writes each statement into. It adds the discovery header to
//! every response it records.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use autumn_devtools_core::protocol::{
    self, ErrorRecord, HtmxRequest, NPlusOne, QueryRecord, RequestId, RequestRecord,
    RequestSummary, Seq,
};
use autumn_devtools_core::redact::redact_query;
use axum::http::{HeaderMap, HeaderName, header};
use axum::response::Response;

use super::{Hub, QuerySink};

const HX_REQUEST: &str = "hx-request";

/// Tower layer that records every request into the devtools buffer.
#[derive(Clone)]
pub struct DevtoolsLayer {
    hub: Arc<Hub>,
}

impl DevtoolsLayer {
    pub(super) const fn new(hub: Arc<Hub>) -> Self {
        Self { hub }
    }
}

impl<S> tower::Layer<S> for DevtoolsLayer {
    type Service = DevtoolsRecorder<S>;

    fn layer(&self, inner: S) -> Self::Service {
        DevtoolsRecorder {
            inner,
            hub: Arc::clone(&self.hub),
        }
    }
}

/// Service produced by [`DevtoolsLayer`].
#[derive(Clone)]
pub struct DevtoolsRecorder<S> {
    inner: S,
    hub: Arc<Hub>,
}

/// What the recorder reads from the request before the handler runs.
struct Pending {
    method: String,
    target: String,
    route: Option<String>,
    htmx: Option<HtmxRequest>,
    sink: Arc<QuerySink>,
    start: std::time::Instant,
}

impl<S> tower::Service<axum::extract::Request> for DevtoolsRecorder<S>
where
    S: tower::Service<axum::extract::Request, Response = Response> + Clone + Send + 'static,
    S::Future: Send + 'static,
{
    type Response = Response;
    type Error = S::Error;
    type Future = Pin<Box<dyn Future<Output = Result<Response, S::Error>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: axum::extract::Request) -> Self::Future {
        if self.hub.skips(req.uri().path()) {
            return Box::pin(self.inner.call(req));
        }

        let hub = Arc::clone(&self.hub);
        let target = req
            .uri()
            .path_and_query()
            .map_or_else(|| req.uri().path().to_owned(), |pq| pq.as_str().to_owned());
        let pending = Pending {
            method: req.method().to_string(),
            target: redact_query(&target, |key| hub.is_filtered(key)),
            // `Router::layer` runs after route dispatch, so `MatchedPath` is set.
            route: req
                .extensions()
                .get::<axum::extract::MatchedPath>()
                .map(|matched| matched.as_str().to_owned()),
            htmx: htmx_request(req.headers(), &hub),
            sink: Arc::new(QuerySink::new(hub.sql_params == protocol::SqlParams::Show)),
            start: crate::time::ambient_instant(),
        };

        #[cfg(feature = "db")]
        let fut = crate::db::REQUEST_DEVTOOLS_CAPTURE
            .scope(Arc::clone(&pending.sink), self.inner.call(req));
        #[cfg(not(feature = "db"))]
        let fut = self.inner.call(req);

        Box::pin(async move {
            let mut response = fut.await?;
            record(&hub, pending, &mut response);
            Ok(response)
        })
    }
}

/// Build the record for a finished request and publish it.
fn record(hub: &Hub, pending: Pending, response: &mut Response) {
    let total_ms = crate::time::ambient_instant()
        .saturating_duration_since(pending.start)
        .as_secs_f64()
        * 1000.0;
    let status = response.status().as_u16();
    let request_id = response
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .map(RequestId::from);

    let (mut queries, mut dropped, db_time) = pending.sink.take();
    // Statements a handler recorded by hand through `RequestInspector`. They
    // share the record's cap: past it they are counted and timed, not kept.
    let mut manual_ms = 0.0;
    if let Some(manual) = response
        .extensions()
        .get::<crate::inspector::RequestQueryList>()
    {
        let keep_binds = hub.sql_params == protocol::SqlParams::Show;
        for q in manual.snapshot() {
            let duration_ms = f64::from(u32::try_from(q.elapsed_ms).unwrap_or(u32::MAX));
            manual_ms += duration_ms;
            if queries.len() >= protocol::MAX_QUERIES_PER_RECORD {
                dropped = dropped.saturating_add(1);
                continue;
            }
            queries.push(QueryRecord {
                binds: (keep_binds && !q.params.is_empty()).then(|| format!("{:?}", q.params)),
                duration_ms,
                location: (!q.location.is_empty()).then_some(q.location),
                sql: q.sql,
            });
        }
    }
    let db_ms = db_time.as_secs_f64().mul_add(1000.0, manual_ms);
    let n_plus_one = crate::inspector::detect_n_plus_one_in(
        queries.iter().map(|q| q.sql.as_str()),
        hub.n_plus_one_threshold,
    )
    .map(|warning| NPlusOne {
        template: warning.sql_template,
        count: warning.count,
    });

    let error = response
        .extensions()
        .get::<crate::middleware::AutumnErrorInfo>()
        .map(|info| ErrorRecord {
            status: info.status.as_u16(),
            message: info.message.clone(),
            problem_type: info.problem_type.map(str::to_owned),
            backtrace: info.backtrace_string.clone(),
            frames: Vec::new(),
        });

    let htmx = pending.htmx.map(|mut htmx| {
        add_htmx_response(&mut htmx, response.headers());
        htmx
    });
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let handler = pending
        .route
        .as_deref()
        .and_then(|route| hub.handler_for(&pending.method, route));
    let recorded_at_ms =
        u64::try_from(crate::time::clock_unix_duration(&crate::time::AmbientClock).as_millis())
            .unwrap_or(u64::MAX);
    let query_count = queries.len().saturating_add(dropped);

    hub.publish(|seq: Seq| RequestRecord {
        summary: RequestSummary {
            // A response without `X-Request-Id` cannot be joined in the
            // browser; it is still listed, under an id no browser holds.
            id: request_id.unwrap_or_else(|| RequestId(format!("unidentified-{seq}"))),
            boot: hub.boot.clone(),
            seq,
            method: pending.method,
            path: pending.target,
            route: pending.route,
            handler,
            status,
            total_ms,
            db_ms,
            query_count,
            n_plus_one,
            is_htmx: htmx.is_some(),
            error_message: error.as_ref().map(|e| e.message.clone()),
            recorded_at_ms,
        },
        queries,
        queries_dropped: dropped,
        htmx,
        error,
        content_type,
    });

    response.headers_mut().insert(
        HeaderName::from_static(protocol::HEADER),
        hub.discovery.clone(),
    );
}

fn header_text(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn header_is_true(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(name)
        .is_some_and(|value| value.as_bytes().eq_ignore_ascii_case(b"true"))
}

/// The htmx request headers, when htmx sent the request.
fn htmx_request(headers: &HeaderMap, hub: &Hub) -> Option<HtmxRequest> {
    if !header_is_true(headers, HX_REQUEST) {
        return None;
    }
    Some(HtmxRequest {
        trigger: header_text(headers, "hx-trigger"),
        trigger_name: header_text(headers, "hx-trigger-name"),
        target: header_text(headers, "hx-target"),
        current_url: header_text(headers, "hx-current-url")
            .map(|url| redact_query(&url, |key| hub.is_filtered(key))),
        boosted: header_is_true(headers, "hx-boosted"),
        history_restore: header_is_true(headers, "hx-history-restore-request"),
        ..HtmxRequest::default()
    })
}

/// The response headers that steer htmx's swap.
fn add_htmx_response(htmx: &mut HtmxRequest, headers: &HeaderMap) {
    htmx.response_trigger = header_text(headers, "hx-trigger");
    htmx.reswap = header_text(headers, "hx-reswap");
    htmx.retarget = header_text(headers, "hx-retarget");
    htmx.redirect =
        header_text(headers, "hx-redirect").or_else(|| header_text(headers, "hx-location"));
}
