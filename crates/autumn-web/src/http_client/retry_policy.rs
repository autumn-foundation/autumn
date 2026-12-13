//! The retry policy of a request.

use std::time::Duration;

use reqwest::header::HeaderMap;

use super::budget::is_retryable_status;
use super::redirect::parse_retry_after;

// ── RetryPolicy ──────────────────────────────────────────────────────────────

/// Retry configuration for a [`RequestBuilder`].
///
/// The wait before retry `n` (0 = first retry) is full jitter:
/// `random(0, min(max_backoff, 100 ms * 2^n))`. See [`crate::backoff`].
///
/// [`RequestBuilder`]: super::request::RequestBuilder
#[derive(Clone, Debug)]
pub struct RetryPolicy {
    /// Maximum number of additional attempts after the first failure.  Zero
    /// means no retries (one attempt total).
    pub max_retries: u32,
    /// When `true` (the default), only GET / HEAD / PUT / DELETE / OPTIONS /
    /// TRACE are retried; POST and PATCH are not. Clear it with
    /// [`RequestBuilder::retry_non_idempotent`].
    ///
    /// [`RequestBuilder::retry_non_idempotent`]: super::request::RequestBuilder::retry_non_idempotent
    pub retry_idempotent_only: bool,
    /// Cap on a `Retry-After` hint. The wait is also at most the backoff
    /// plus 5 s, so a value above 5 s has no effect.
    pub max_retry_after: Duration,
    /// Per-request timeout.
    pub request_timeout: Option<Duration>,
    /// Cap on the jittered backoff between attempts. Default: 20 s.
    pub max_backoff: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            retry_idempotent_only: true,
            max_retry_after: Duration::from_secs(10),
            request_timeout: Some(Duration::from_secs(30)),
            max_backoff: Duration::from_millis(crate::backoff::DEFAULT_HTTP_MAX_BACKOFF_MS),
        }
    }
}

/// Base of the exponential retry backoff.
pub(super) const BASE_BACKOFF: Duration = Duration::from_millis(100);

/// The header that [`RequestBuilder::retry_non_idempotent`] adds.
pub(super) const IDEMPOTENCY_KEY: &str = "idempotency-key";

impl RetryPolicy {
    /// The wait before the retry that follows failed attempt `attempt`
    /// (0-indexed).
    ///
    /// Without a hint, this is the jittered backoff. With a `Retry-After`
    /// hint, the hint is capped by `max_retry_after` and `request_timeout`.
    /// The wait is then `backoff + min(hint, 5 s)`. See
    /// [`crate::backoff::retry_after_wait`].
    pub(super) fn retry_delay(
        &self,
        entropy: &dyn crate::entropy::Entropy,
        attempt: u32,
        hint: Option<Duration>,
    ) -> Duration {
        let backoff = crate::backoff::full_jitter(entropy, BASE_BACKOFF, self.max_backoff, attempt);
        let Some(mut hint) = hint else {
            return backoff;
        };
        hint = hint.min(self.max_retry_after);
        if let Some(timeout) = self.request_timeout {
            hint = hint.min(timeout);
        }
        crate::backoff::retry_after_wait(hint, backoff)
    }
}

/// `true` for a status the client retries: `429` and `502`-`504`.
pub(super) const fn is_retryable_response(status: u16) -> bool {
    status == 429 || is_retryable_status(status)
}

/// The server's wait hint for a retryable status: `Retry-After` on `429`
/// (1 s when absent) and on `503`.
pub(super) fn retry_hint(status: u16, headers: &HeaderMap) -> Option<Duration> {
    match status {
        429 => Some(parse_retry_after(headers).unwrap_or(Duration::from_secs(1))),
        503 => parse_retry_after(headers),
        _ => None,
    }
}
