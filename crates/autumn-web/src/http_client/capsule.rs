//! The failure-capsule seam: record and replay outbound calls (#1634).

#[cfg(feature = "reporting")]
use std::sync::Arc;

#[cfg(feature = "reporting")]
use bytes::Bytes;
#[cfg(feature = "reporting")]
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

use super::error::ClientError;
use super::request::RequestBuilder;
use super::response::Response;

// ── Failure-capsule seam (#1634) ─────────────────────────────────────────────
//
// The whole seam is behind the `reporting` feature, which is what gates the
// `capsule` module. `OutboundRecorder` has a no-op twin below so `send` reads
// the same on either build.

/// The prefix of a recorded header value that is escaped bytes.
#[cfg(feature = "reporting")]
pub(super) const OPAQUE_HEADER_PREFIX: &str = "[bytes] ";

/// The headers the *caller* set, in the order they were set.
///
/// One definition for both halves of the seam: the recorder stores this, and
/// replay compares against it. Headers the client adds later — the injected
/// W3C trace context, and any default the underlying `reqwest::Client` was
/// built with — are deliberately outside it, so a client-side default can
/// never be read as the handler changing its request. So is a Web Bot Auth
/// `Signature` and `Signature-Input`: the client makes them new for each
/// send, so they differ on every replay.
#[cfg(feature = "reporting")]
pub(super) fn caller_headers(builder: &RequestBuilder) -> Vec<(String, String)> {
    builder
        .extra_headers
        .iter()
        .filter(|(name, _)| {
            builder.web_bot_auth.is_none()
                || !matches!(name.as_str(), "signature" | "signature-input")
        })
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                // An opaque value is kept as escaped bytes, so two different
                // values never record the same text. A text value with the
                // prefix is escaped too, so it cannot look like bytes.
                match value.to_str() {
                    Ok(text) if !text.starts_with(OPAQUE_HEADER_PREFIX) => text.to_owned(),
                    _ => format!("{OPAQUE_HEADER_PREFIX}{}", value.as_bytes().escape_ascii()),
                },
            )
        })
        .collect()
}

/// Serve one outbound call from a capsule's effect tape.
///
/// Which [`HttpErrorKind`] a failure is, so replay can rebuild the variant and
/// not merely quote the text.
#[cfg(feature = "reporting")]
pub(super) const fn http_error_kind(error: &ClientError) -> crate::capsule::schema::HttpErrorKind {
    use crate::capsule::schema::HttpErrorKind as Kind;
    match error {
        ClientError::Json(_) => Kind::Json,
        ClientError::NoMock(..) => Kind::NoMock,
        ClientError::CircuitBreakerOpen => Kind::CircuitBreakerOpen,
        ClientError::ThrottledLocally { .. } => Kind::ThrottledLocally,
        ClientError::SsrfBlocked(_) => Kind::SsrfBlocked,
        ClientError::TooManyRedirects(_) => Kind::TooManyRedirects,
        ClientError::RedirectRejected(_) => Kind::RedirectRejected,
        ClientError::InvalidUrl(_) => Kind::InvalidUrl,
        ClientError::FaultInjected(_) => Kind::FaultInjected,
        // Everything else — a `reqwest` transport error, and the replay-only
        // variants a recorded run cannot have produced — keeps its text alone.
        _ => Kind::Transport,
    }
}

/// Rebuild the error a recorded call produced, as the handler observed it.
///
/// Variants whose payload survives in the recording are rebuilt exactly, so
/// code that branches on them takes the branch it took in production. The rest
/// come back as [`ClientError::ReplayedRequestFailure`], whose `Display` is the
/// recorded text verbatim — the closest an unreconstructible foreign error can
/// be brought.
#[cfg(feature = "reporting")]
pub(super) fn rebuild_client_error(
    kind: Option<crate::capsule::schema::HttpErrorKind>,
    text: String,
) -> ClientError {
    use crate::capsule::schema::HttpErrorKind as Kind;
    match kind {
        Some(Kind::CircuitBreakerOpen) => ClientError::CircuitBreakerOpen,
        Some(Kind::ThrottledLocally) => text
            .strip_prefix("outbound request to ")
            .and_then(|rest| rest.split_once(" throttled locally"))
            .map_or_else(
                || ClientError::ReplayedRequestFailure(text.clone()),
                |(host, _)| ClientError::ThrottledLocally {
                    host: host.to_owned(),
                },
            ),
        Some(Kind::SsrfBlocked) => {
            ClientError::SsrfBlocked(strip_prefix_payload(&text, "SSRF policy blocked address: "))
        }
        Some(Kind::RedirectRejected) => {
            ClientError::RedirectRejected(strip_prefix_payload(&text, "redirect rejected: "))
        }
        Some(Kind::InvalidUrl) => {
            ClientError::InvalidUrl(strip_prefix_payload(&text, "invalid or unresolvable URL: "))
        }
        Some(Kind::FaultInjected) => ClientError::FaultInjected(text),
        Some(Kind::TooManyRedirects) => text
            .trim_end_matches(')')
            .rsplit_once("(max ")
            .and_then(|(_, hops)| hops.parse().ok())
            .map_or_else(
                || ClientError::ReplayedRequestFailure(text.clone()),
                ClientError::TooManyRedirects,
            ),
        // `NoMock` is a test-harness error a recorded production run cannot produce, so it is
        // not rebuilt structurally.
        Some(Kind::Json | Kind::NoMock | Kind::Transport) | None => {
            ClientError::ReplayedRequestFailure(text)
        }
    }
}

/// The payload of a single-field error, recovered from its recorded `Display`.
///
/// The prefixes are this module's own `#[error(...)]` strings, so they cannot
/// drift without this file changing; a recording that does not carry one is
/// handed back whole rather than silently truncated.
#[cfg(feature = "reporting")]
pub(super) fn strip_prefix_payload(text: &str, prefix: &str) -> String {
    text.strip_prefix(prefix).unwrap_or(text).to_owned()
}

/// A recorded transport failure is reproduced as one, not as a status: a
/// handler whose bug is "we do not handle a connection reset" must meet the
/// reset again.
#[cfg(feature = "reporting")]
pub(super) fn replayed_response(
    tape: &crate::capsule::effects::ReplayEffects,
    request: &crate::capsule::effects::OutboundRequest<'_>,
) -> Result<Response, ClientError> {
    let Some(recorded) = tape.next_http(request) else {
        // `next_http` already logged the divergence; the call fails closed.
        return Err(ClientError::BlockedDuringReplay(
            request.method.to_owned(),
            crate::capsule::redact::hide_url_userinfo(request.url),
        ));
    };
    if let Some(error) = recorded.error {
        return Err(rebuild_client_error(recorded.error_kind, error));
    }
    let mut headers = HeaderMap::new();
    for (name, value) in &recorded.response_headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(value),
        ) {
            headers.append(name, value);
        }
    }
    Ok(Response {
        status: reqwest::StatusCode::from_u16(recorded.status)
            .unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR),
        headers,
        body: Bytes::from(crate::capsule::effects::body_bytes(&recorded.response_body)),
        // The recorded final location when redirects moved it, so a handler
        // inspecting `Response::url()` sees what it saw live.
        url: recorded
            .final_url
            .as_deref()
            .or(Some(request.url))
            .and_then(|url| url::Url::parse(url).ok()),
    })
}

/// Tees one outbound exchange into the in-flight request's capsule.
///
/// Armed before the send so the request half is captured even when the call
/// never produces a response, and disarmed to a no-op whenever no capture
/// scope is active — which is every request in an application that has not
/// turned `[failure_capture]` on, so the cost on the ordinary path is one
/// task-local probe.
#[cfg(feature = "reporting")]
pub(super) struct OutboundRecorder {
    scope: Option<Arc<crate::capsule::CaptureScope>>,
    /// Tape position, taken when the call *starts*. Two calls a handler
    /// `join!`s therefore land in initiation order rather than completion
    /// order — which is the order replay consumes them in.
    slot: Option<usize>,
    /// Cached from the scope's settings so `finish` need not re-read them.
    max_body_bytes: usize,
    method: String,
    url: String,
    request_headers: Vec<(String, String)>,
    request_body: crate::capsule::CapsuleBody,
}

#[cfg(feature = "reporting")]
impl OutboundRecorder {
    /// Snapshot the request half, if a capsule is being recorded.
    ///
    /// Records the headers the *caller* set. Headers the client adds later —
    /// the injected W3C trace context, and any default the underlying
    /// `reqwest::Client` was built with — are not on the tape. They change from
    /// run to run, and replay compares the method, the URL, the caller-set
    /// headers and the body.
    pub(super) fn arm(builder: &RequestBuilder) -> Self {
        let scope = crate::capsule::current_scope();
        let Some(scope) = scope else {
            return Self {
                scope: None,
                slot: None,
                max_body_bytes: 0,
                method: String::new(),
                url: String::new(),
                request_headers: Vec::new(),
                request_body: crate::capsule::CapsuleBody::Absent,
            };
        };
        let max_body_bytes = scope.settings().max_body_bytes;
        let slot = scope.reserve_http();
        let request_headers = caller_headers(builder);
        Self {
            scope: Some(scope),
            slot,
            max_body_bytes,
            method: builder.method.to_string(),
            url: builder.url.clone(),
            request_headers,
            request_body: builder
                .body
                .as_ref()
                .map_or(crate::capsule::CapsuleBody::Absent, |body| {
                    encode_body(body, max_body_bytes)
                }),
        }
    }

    /// Complete the reserved slot with the finished exchange.
    pub(super) fn finish(self, result: &Result<Response, ClientError>) {
        let (Some(scope), Some(slot)) = (self.scope, self.slot) else {
            return;
        };
        let (status, response_headers, response_body, error, final_url) = match result {
            Ok(response) => (
                response.status.as_u16(),
                response
                    .headers
                    .iter()
                    .map(|(name, value)| {
                        // A non-UTF-8 value is kept lossily rather than emptied, so replay
                        // still sees a header of the same shape the peer sent.
                        (
                            name.as_str().to_owned(),
                            value.to_str().map_or_else(
                                |_| String::from_utf8_lossy(value.as_bytes()).into_owned(),
                                ToOwned::to_owned,
                            ),
                        )
                    })
                    .collect(),
                encode_body(&response.body, self.max_body_bytes),
                None,
                response
                    .url()
                    .map(reqwest::Url::as_str)
                    .filter(|final_url| *final_url != self.url)
                    .map(ToOwned::to_owned),
            ),
            Err(error) => (
                0,
                Vec::new(),
                crate::capsule::CapsuleBody::Absent,
                Some((error.to_string(), http_error_kind(error))),
                None,
            ),
        };
        let (error, error_kind) = match error {
            Some((text, kind)) => (Some(text), Some(kind)),
            None => (None, None),
        };
        scope.fill_http(
            slot,
            crate::capsule::HttpEffect {
                method: self.method,
                url: self.url,
                request_headers: self.request_headers,
                request_body: self.request_body,
                status,
                response_headers,
                final_url,
                response_body,
                error,
                error_kind,
            },
        );
    }
}

/// Record a body as capsule text when it is UTF-8, base64 otherwise.
///
/// Text is what makes a capsule diffable and what lets redaction parse a JSON
/// payload by key; base64 is the honest fallback for a protobuf or an image.
#[cfg(feature = "reporting")]
pub(super) fn encode_body(bytes: &Bytes, max_body_bytes: usize) -> crate::capsule::CapsuleBody {
    if bytes.is_empty() {
        return crate::capsule::CapsuleBody::Absent;
    }
    // Checked *before* the copy, not after: a 50 MB download must not be
    // duplicated into a `String` (or grown by a third into base64) only to be
    // thrown away by the capsule's body cap a moment later.
    if bytes.len() > max_body_bytes {
        return crate::capsule::CapsuleBody::Skipped {
            declared_len: Some(bytes.len()),
        };
    }
    std::str::from_utf8(bytes).map_or_else(
        |_| {
            use base64::Engine as _;
            crate::capsule::CapsuleBody::Base64(
                base64::engine::general_purpose::STANDARD.encode(bytes),
            )
        },
        |text| crate::capsule::CapsuleBody::Text(text.to_owned()),
    )
}

/// No capsule support compiled in: the recorder is an empty value the
/// optimizer removes.
#[cfg(not(feature = "reporting"))]
pub(super) struct OutboundRecorder;

#[cfg(not(feature = "reporting"))]
impl OutboundRecorder {
    pub(super) const fn arm(_builder: &RequestBuilder) -> Self {
        Self
    }

    pub(super) const fn finish(self, _result: &Result<Response, ClientError>) {}
}
