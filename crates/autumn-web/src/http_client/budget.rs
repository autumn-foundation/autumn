//! Internal helpers, the deadline and the retry budget (#3058).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reqwest::Method;
use reqwest::header::{HeaderMap, HeaderValue};

use crate::config::RetryBudgetConfig;
use crate::deadline::{DEADLINE_HEADER, Deadline};
use crate::retry_budget::{RetryBudget, RetryBudgets, RetryKind};

use super::error::ClientError;
use super::response::Response;

// ── Internal helpers ─────────────────────────────────────────────────────────

pub(super) const fn is_idempotent_method(method: &Method) -> bool {
    matches!(
        *method,
        Method::GET | Method::HEAD | Method::PUT | Method::DELETE | Method::OPTIONS | Method::TRACE
    )
}

pub(super) const fn is_retryable_status(status: u16) -> bool {
    matches!(status, 502..=504)
}

/// Time left until `deadline`, or the deadline error if it has already
/// passed before this hop's next phase (DNS lookup or connect) even began.
/// Used by [`RequestBuilder::send_ssrf_safe`] to shrink the budget handed to
/// each successive phase rather than resetting it every hop.
pub(super) fn deadline_remaining_or_timeout(
    deadline: std::time::Instant,
    current: &str,
) -> Result<Duration, ClientError> {
    let now = crate::time::ambient_instant();
    if now >= deadline {
        return Err(ssrf_safe_deadline_error(current));
    }
    Ok(deadline - now)
}

/// The error [`RequestBuilder::send_ssrf_safe`] returns when its overall
/// deadline is exhausted — reusing [`ClientError::InvalidUrl`] rather than a
/// new variant (see that call site's doc comment for why), consistent with
/// the adjacent DNS-lookup-failure case in [`resolve_and_validate`] already
/// using the same variant for the same phase.
pub(super) fn ssrf_safe_deadline_error(current: &str) -> ClientError {
    ClientError::InvalidUrl(format!(
        "SSRF-safe resolve/redirect operation exceeded its deadline resolving {current}"
    ))
}

/// Count a breaker-guarded call: a response under 500 is a success, any
/// other outcome a failure. A caller deadline (#3058) or a local throttle
/// reject (#3068) says nothing about the host: dropping the guard counts the
/// call only past the slow-call threshold and frees a half-open slot.
pub(super) fn settle_breaker(
    guard: crate::circuit_breaker::CircuitBreakerGuard,
    res: &Result<Response, ClientError>,
) {
    match res {
        Ok(resp) if resp.status().as_u16() < 500 => guard.success(),
        Err(ClientError::DeadlineExceeded | ClientError::ThrottledLocally { .. }) => drop(guard),
        _ => guard.failure(),
    }
}

/// Whether `url` is an `iroh://` URL.
pub(super) fn is_iroh_url(url: &str) -> bool {
    url.get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("iroh://"))
}

/// Resolve (or create) the circuit breaker for `url`'s host, honouring a
/// per-client `resilience_config` override exactly as [`RequestBuilder::send_recorded`]'s
/// own breaker path does. Shared by both the plain-path breaker block and
/// [`RequestBuilder::send_custom_breaker_guarded`] so the two cannot drift on
/// how a host name is derived from the URL.
pub(super) fn breaker_for_url(
    resilience_config: Option<&Arc<crate::config::ResilienceConfig>>,
    url: &str,
) -> crate::circuit_breaker::CircuitBreaker {
    let host = url::Url::parse(url).ok().map_or_else(
        || "unknown".to_owned(),
        |u| {
            let h = u.host_str().unwrap_or("unknown");
            u.port()
                .map_or_else(|| h.to_owned(), |port| format!("{h}:{port}"))
        },
    );

    resilience_config.map_or_else(
        || {
            crate::circuit_breaker::global_registry().get_or_create(
                &host,
                crate::circuit_breaker::CircuitBreakerPolicy::default(),
            )
        },
        |rc| {
            let policy = crate::circuit_breaker::CircuitBreakerPolicy::from_config(rc, &host);
            crate::circuit_breaker::global_registry().get_or_create_with_config(&host, policy)
        },
    )
}

// ── Deadline and retry budget (issue #3058) ──────────────────────────────────

/// Why a retry of a response with `status` is necessary.
pub(super) const fn retry_kind(status: u16) -> RetryKind {
    if status == 429 {
        RetryKind::Throttling
    } else {
        RetryKind::Transient
    }
}

/// The retry budget key of `url`: its host and its effective port. `None` for
/// a relative URL.
pub(super) fn url_host(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Some(
        parsed
            .port_or_known_default()
            .map_or_else(|| host.to_owned(), |port| format!("{host}:{port}")),
    )
}

/// Retry budgets and deadline header settings of a [`Client`].
#[derive(Clone)]
pub(super) struct RetrySettings {
    /// Retry budgets, one for each host. `None` when the budget is off.
    pub(super) budgets: Option<Arc<RetryBudgets>>,
    /// Send [`DEADLINE_HEADER`] when a request deadline is set.
    pub(super) send_deadline_header: bool,
}

impl RetrySettings {
    /// Settings for a client made outside an app: its own default budgets.
    pub(super) fn standalone() -> Self {
        Self {
            budgets: Some(Arc::new(RetryBudgets::new(&RetryBudgetConfig::default()))),
            send_deadline_header: true,
        }
    }
}

/// The shortest time left for which a retry starts. A shorter attempt cannot
/// get an answer, and tokio timers round up to whole milliseconds.
pub(super) const MIN_ATTEMPT: Duration = Duration::from_millis(10);

/// The app's retry budgets, stored in `AppState`. `config` is the setting
/// they were built from.
#[derive(Clone)]
pub struct SharedRetryBudgets {
    budgets: Arc<RetryBudgets>,
    config: RetryBudgetConfig,
}

/// Serializes the replacement of the shared retry budgets.
pub(super) static BUDGETS_REPLACE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The app-wide retry budgets for the effective `config`, or `None` when
/// they are off. A `state_initializer` may replace the config after boot, so
/// budgets built from other settings are replaced, as the shared throttle is.
pub(super) fn shared_retry_budgets(
    state: &crate::AppState,
    config: &RetryBudgetConfig,
) -> Option<Arc<RetryBudgets>> {
    if !config.enabled {
        return None;
    }
    let current = || {
        state
            .extension::<SharedRetryBudgets>()
            .filter(|shared| shared.config == *config)
            .map(|shared| Arc::clone(&shared.budgets))
    };
    if let Some(budgets) = current() {
        return Some(budgets);
    }
    // Replace under a lock and check again, so that concurrent first calls
    // after a config change share one set. Only this slow path locks.
    let _guard = BUDGETS_REPLACE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(budgets) = current() {
        return Some(budgets);
    }
    let budgets = Arc::new(RetryBudgets::new(config));
    state.insert_extension(SharedRetryBudgets {
        budgets: Arc::clone(&budgets),
        config: config.clone(),
    });
    Some(budgets)
}

/// The request deadline and the retry budget for one send.
///
/// All three retry loops (plain, sim, custom) ask it the same questions.
pub(super) struct RetryGate {
    pub(super) deadline: Option<Deadline>,
    /// All budgets of the client, to pick the budget of a redirect hop.
    pub(super) budgets: Option<Arc<RetryBudgets>>,
    /// The budget of the current host.
    pub(super) budget: Option<Arc<RetryBudget>>,
    /// The key of the current host's budget.
    pub(super) host: Option<String>,
    pub(super) send_header: bool,
    /// The first-attempt refill of `budget`, done by the first
    /// [`check`](Self::check) that finds time left, so a request that never
    /// starts an attempt refills nothing.
    pub(super) refill_pending: AtomicBool,
    /// The tokens [`allow`](Self::allow) took for a retry that has not
    /// started. The next [`check`](Self::check) that lets the retry run keeps
    /// them; a send cancelled in the backoff gives them back on drop.
    pub(super) pending_retry: std::sync::Mutex<Option<(Arc<RetryBudget>, RetryKind)>>,
    /// The caller's own [`DEADLINE_HEADER`] value as a deadline, fixed at the
    /// first attempt. The value is relative, so a retry or a later hop sends
    /// what is left of it, not the whole value again.
    pub(super) caller_deadline: std::sync::OnceLock<Option<Deadline>>,
    /// Signs each attempt again (Web Bot Auth), see [`with_caller_headers`].
    pub(super) signer: Option<Arc<crate::aeo::web_bot_auth::WebBotAuthSigner>>,
}

impl Drop for RetryGate {
    fn drop(&mut self) {
        let pending = self
            .pending_retry
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((budget, kind)) = pending {
            budget.release(kind);
        }
    }
}

impl RetryGate {
    /// Read the current deadline. The first attempt is recorded in the
    /// budget of `host` when it starts.
    pub(super) fn start(
        budgets: Option<Arc<RetryBudgets>>,
        host: Option<&str>,
        send_header: bool,
    ) -> Self {
        Self::with_deadline(Deadline::current(), budgets, host, send_header)
    }

    pub(super) fn with_deadline(
        deadline: Option<Deadline>,
        budgets: Option<Arc<RetryBudgets>>,
        host: Option<&str>,
        send_header: bool,
    ) -> Self {
        let budget = budgets
            .as_deref()
            .zip(host)
            .map(|(budgets, host)| budgets.for_host(host));
        Self {
            deadline,
            budgets,
            budget,
            host: host.map(str::to_owned),
            send_header,
            refill_pending: AtomicBool::new(true),
            pending_retry: std::sync::Mutex::new(None),
            caller_deadline: std::sync::OnceLock::new(),
            signer: None,
        }
    }

    /// Move to the budget of `url`'s host when it is not the current host,
    /// for example after the HTTP stack followed a redirect.
    ///
    /// The plain path refills a redirect host with
    /// [`record_destinations`](Self::record_destinations), so this does not.
    pub(super) fn rekey(&mut self, url: &str) {
        let host = url_host(url);
        if host.is_some() && host != self.host {
            self.budget = self
                .budgets
                .as_deref()
                .zip(host.as_deref())
                .map(|(budgets, host)| budgets.for_host(host));
            self.host = host;
        }
    }

    /// Record a first attempt in the budget of `url`'s host when it is not
    /// the current host: the HTTP stack followed a redirect and the answer is
    /// final. The gate keeps its budget, so a refund still goes to the budget
    /// that paid for the retry.
    pub(super) fn record_destination(&self, url: &str) {
        let host = url_host(url);
        // No deadline check: the HTTP stack only lists a host it sent to.
        if host.is_none() || host == self.host {
            return;
        }
        if let Some((budgets, host)) = self.budgets.as_deref().zip(host) {
            budgets.for_host(&host).record_request();
        }
    }

    /// [`record_destination`](Self::record_destination) for each host of a
    /// redirect chain that is not in `seen`, then add it to `seen`.
    pub(super) fn record_destinations(
        &self,
        urls: &[String],
        seen: &mut std::collections::HashSet<String>,
    ) {
        for url in urls {
            if url_host(url).is_some_and(|host| seen.insert(host)) {
                self.record_destination(url);
            }
        }
    }

    /// The gate of a redirect hop to `url`: the same deadline, and the
    /// budget of the hop's host.
    ///
    /// The hop's host gets its first-attempt refill only when it is not in
    /// `refilled`, so a host that a chain visits again is credited once.
    pub(super) fn for_hop(
        &self,
        url: &str,
        refilled: &mut std::collections::HashSet<String>,
    ) -> Self {
        let mut hop = Self {
            deadline: self.deadline,
            budgets: self.budgets.clone(),
            budget: self.budget.clone(),
            host: self.host.clone(),
            send_header: self.send_header,
            refill_pending: AtomicBool::new(false),
            pending_retry: std::sync::Mutex::new(None),
            caller_deadline: self.caller_deadline.clone(),
            signer: self.signer.clone(),
        };
        hop.rekey(url);
        if url_host(url).is_some_and(|host| refilled.insert(host)) {
            hop.refill_pending = AtomicBool::new(true);
        }
        hop
    }

    /// The error of a failed body read: [`ClientError::DeadlineExceeded`] for
    /// a timeout the request deadline caused, else [`ClientError::Request`].
    pub(super) fn body_error(&self, error: reqwest::Error) -> ClientError {
        if error.is_timeout() && self.expired() {
            ClientError::DeadlineExceeded
        } else {
            ClientError::Request(error.without_url())
        }
    }

    /// `error`, or [`ClientError::DeadlineExceeded`] when the request deadline
    /// has passed and so is the cause.
    pub(super) fn classify(&self, error: ClientError) -> ClientError {
        if self.expired() {
            ClientError::DeadlineExceeded
        } else {
            error
        }
    }

    /// An error when no time is left to start an attempt.
    ///
    /// The first check with time left does the first-attempt refill.
    pub(super) fn check(&self) -> Result<(), ClientError> {
        if self.expired() {
            return Err(ClientError::DeadlineExceeded);
        }
        // The retry starts, so it keeps its tokens.
        self.pending_retry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if self.refill_pending.swap(false, Ordering::Relaxed)
            && let Some(budget) = &self.budget
        {
            budget.record_request();
        }
        Ok(())
    }

    /// The timeout of the next attempt: `per_try`, or the time left if that is
    /// shorter.
    pub(super) fn attempt_timeout(&self, per_try: Option<Duration>) -> Option<Duration> {
        match (per_try, self.deadline) {
            (Some(limit), Some(deadline)) => Some(deadline.clamp(limit)),
            (None, Some(deadline)) => Some(deadline.remaining()),
            (limit, None) => limit,
        }
    }

    /// `true` when the request deadline has passed.
    pub(super) fn expired(&self) -> bool {
        self.deadline.is_some_and(Deadline::is_expired)
    }

    /// `true` when a retry of `kind` can start after `wait`. It must have at
    /// least [`MIN_ATTEMPT`] left after the wait, and it takes tokens from the
    /// budget. The tokens come back if the retry never starts.
    pub(super) fn allow(&self, kind: RetryKind, wait: Duration) -> bool {
        if self
            .deadline
            .is_some_and(|deadline| deadline.remaining() <= wait + MIN_ATTEMPT)
        {
            return false;
        }
        let Some(budget) = &self.budget else {
            return true;
        };
        if !budget.try_acquire(kind) {
            return false;
        }
        *self
            .pending_retry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((Arc::clone(budget), kind));
        true
    }

    /// Give back the tokens of the last retry when the final `status` is a
    /// success (below 400).
    pub(super) fn finish(&self, last_retry: Option<RetryKind>, status: u16) {
        if let (Some(budget), Some(kind)) = (&self.budget, last_retry)
            && status < 400
        {
            budget.release(kind);
        }
    }

    /// The [`DEADLINE_HEADER`] value for an attempt with `timeout`. `None`
    /// with no deadline and no caller value the client can read.
    ///
    /// A value the caller set is kept when it is shorter, so the header never
    /// says more than the time left. When this returns a value, the caller's
    /// own copy of the header is not sent.
    pub(super) fn header(
        &self,
        timeout: Option<Duration>,
        caller: &HeaderMap,
    ) -> Option<HeaderValue> {
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        // The time left of the request deadline, when one is set.
        let left = self.deadline.and(timeout).map(millis);
        let Some(value) = caller.get(DEADLINE_HEADER) else {
            return left.filter(|_| self.send_header).map(HeaderValue::from);
        };
        // The first attempt sends the caller's value as set; later ones send
        // what is left of it, with or without a request deadline.
        let mut first = None;
        let caller_deadline = self.caller_deadline.get_or_init(|| {
            first = crate::deadline::parse_header(value);
            first.map(Deadline::after)
        });
        let theirs = first.map(millis).or_else(|| {
            caller_deadline
                .as_ref()
                .map(|deadline| millis(deadline.remaining()))
        });
        match (left, theirs) {
            (Some(left), Some(theirs)) => Some(HeaderValue::from(left.min(theirs))),
            (Some(value), None) | (None, Some(value)) => Some(HeaderValue::from(value)),
            // No deadline, and a value the client cannot read: sent as set.
            (None, None) => None,
        }
    }
}
