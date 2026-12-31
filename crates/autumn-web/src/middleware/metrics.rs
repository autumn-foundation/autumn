//! Metrics middleware -- records request count, latency, and status code distribution.
//!
//! The [`MetricsLayer`] is applied automatically by the framework when building
//! the router. It instruments every request and records metrics into a shared
//! [`MetricsCollector`] stored in `AppState`.
//!
//! Metrics are exposed via the `/actuator/metrics` endpoint.

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::extract::MatchedPath;
use axum::http::{Request, Response};
use pin_project_lite::pin_project;
use serde::Serialize;
use tower::{Layer, Service};

/// Shared metrics collector that aggregates request statistics.
#[derive(Debug, Clone)]
pub struct MetricsCollector {
    inner: Arc<MetricsInner>,
}

/// A map of series by key. A request probes one with its route, and each
/// query with its statement, under the shard's write lock. The hasher is the
/// one the app-metrics registry uses: it hashes a short key several times
/// faster than the standard one, and each process seeds it at random.
type SeriesMap = HashMap<String, RouteMetrics, foldhash::fast::RandomState>;

#[derive(Debug, Default)]
struct Shard {
    by_route: SeriesMap,
    by_query: SeriesMap,
    /// Connection hold time per route: checkout to release of one `Db`.
    holds: SeriesMap,
}

/// The longest series key built on the stack.
const STACK_KEY_LEN: usize = 256;

/// Write `"{method} {route}"` into `buf` and return its length, or `0` when
/// it is longer than the buffer. Two copies and a space: the formatting
/// machinery is not needed to join two strings, and this runs once for each
/// request.
fn compose_route_key(buf: &mut [u8; STACK_KEY_LEN], method: &str, route: &str) -> usize {
    let len = method.len().saturating_add(1).saturating_add(route.len());
    let Some(key) = buf.get_mut(..len) else {
        return 0;
    };
    let Some((method_part, rest)) = key.split_at_mut_checked(method.len()) else {
        return 0;
    };
    let Some((space, route_part)) = rest.split_first_mut() else {
        return 0;
    };
    method_part.copy_from_slice(method.as_bytes());
    *space = b' ';
    route_part.copy_from_slice(route.as_bytes());
    len
}

/// The database series a sample goes in.
#[derive(Debug, Clone, Copy)]
enum DbSeries {
    /// One statement.
    Query,
    /// One connection hold.
    Hold,
}

#[derive(Debug)]
struct MetricsInner {
    /// Total number of requests received.
    requests_total: AtomicU64,
    /// Currently active (in-flight) requests.
    requests_active: AtomicU64,
    /// Per-route metrics sharded to reduce lock contention: key is "METHOD /path".
    shards: Vec<RwLock<Shard>>,
    /// Status code buckets: 2xx, 3xx, 4xx, 5xx.
    by_status: StatusBuckets,
    /// Global latency samples: the last [`MAX_LATENCY_SAMPLES`] requests.
    latencies_ms: LatencyRing,
    /// Idempotency-key cache hits (replayed responses).
    idempotency_hits: AtomicU64,
    /// Idempotency-key cache misses (new requests).
    idempotency_misses: AtomicU64,
    /// Idempotency-key conflicts (concurrent duplicate requests returned 409).
    idempotency_conflicts: AtomicU64,
    /// Requests still in-flight when the drain deadline expired and were
    /// forcibly dropped. Exposed as `autumn_shutdown_aborted_requests_total`.
    shutdown_aborted_requests: AtomicU64,
    /// Requests that exceeded the configured per-request timeout.
    /// Exposed as `autumn_request_timeouts_total`.
    request_timeouts_total: AtomicU64,
    /// Replica reads redirected to the primary by the RYWW pin.
    /// Exposed as `autumn_read_your_writes_pins_total`.
    read_your_writes_pins_total: AtomicU64,
    /// `Db` connections closed inside a transaction (#3844).
    /// Exposed as `autumn_db_connections_discarded_total`.
    db_connections_discarded: AtomicU64,
    /// Requests rejected by the admission-control (load-shedding) layer
    /// because `server.max_concurrent_requests` was at its ceiling.
    /// Exposed as `autumn_requests_shed_total`.
    requests_shed_total: AtomicU64,
    /// Time spent waiting for a database pool connection.
    /// Exposed as `autumn_db_pool_wait_seconds`.
    db_pool_wait: AtomicHistogram,
    /// The current admission limit, or 0 without a limiter.
    /// Exposed as `autumn_admission_limit`.
    admission_limit: AtomicU64,
    /// Shed requests per criticality.
    /// Exposed as `autumn_admission_shed_total{criticality=...}`.
    shed_critical: AtomicU64,
    shed_default: AtomicU64,
    shed_sheddable: AtomicU64,
    /// Requests over `tenancy.max_concurrent_requests` (#3072).
    /// Exposed as `autumn_tenant_bulkhead_rejections_total{kind="request"}`.
    tenant_request_rejections: AtomicU64,
    /// Checkouts over `tenancy.max_db_connections` (#3072).
    /// Exposed as `autumn_tenant_bulkhead_rejections_total{kind="db"}`.
    tenant_db_rejections: AtomicU64,
}

/// The latencies of the last [`MAX_LATENCY_SAMPLES`] requests, without a lock.
///
/// Every request of the process writes here, so a lock would put all worker
/// threads in one queue. The number of the request picks the slot.
struct LatencyRing {
    /// The latency plus one. `0` is a slot that no request has written.
    slots: Box<[AtomicU64]>,
}

impl Default for LatencyRing {
    fn default() -> Self {
        Self {
            slots: std::iter::repeat_with(AtomicU64::default)
                .take(MAX_LATENCY_SAMPLES)
                .collect(),
        }
    }
}

impl std::fmt::Debug for LatencyRing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatencyRing").finish_non_exhaustive()
    }
}

impl LatencyRing {
    /// Keep the latency of request number `nth`, in place of the one from
    /// [`MAX_LATENCY_SAMPLES`] requests before.
    fn store(&self, nth: u64, latency_ms: u64) {
        let slot = nth
            .checked_rem(MAX_LATENCY_SAMPLES as u64)
            .and_then(|slot| usize::try_from(slot).ok())
            .and_then(|slot| self.slots.get(slot));
        if let Some(slot) = slot {
            slot.store(latency_ms.saturating_add(1), Ordering::Relaxed);
        }
    }

    /// The samples kept now, in no particular order.
    fn samples(&self) -> VecDeque<u64> {
        self.slots
            .iter()
            .filter_map(|slot| slot.load(Ordering::Relaxed).checked_sub(1))
            .collect()
    }
}

#[derive(Debug, Default)]
#[allow(clippy::struct_field_names)]
struct StatusBuckets {
    status_2xx: AtomicU64,
    status_3xx: AtomicU64,
    status_4xx: AtomicU64,
    status_5xx: AtomicU64,
}

#[derive(Debug, Clone)]
struct RouteMetrics {
    count: u64,
    latencies_ms: VecDeque<u64>,
    /// One latency histogram per status class (see [`STATUS_CLASSES`]).
    durations: [Histogram; STATUS_CLASSES.len()],
}

impl Default for RouteMetrics {
    fn default() -> Self {
        Self {
            count: 0,
            latencies_ms: VecDeque::with_capacity(MAX_LATENCY_SAMPLES),
            durations: Default::default(),
        }
    }
}

impl RouteMetrics {
    fn observe(&mut self, latency_ms: u64, status_class: usize, elapsed: Duration) {
        self.count = self.count.saturating_add(1);
        if self.latencies_ms.len() >= MAX_LATENCY_SAMPLES {
            self.latencies_ms.pop_front();
        }
        self.latencies_ms.push_back(latency_ms);
        if let Some(histogram) = self.durations.get_mut(status_class) {
            histogram.observe(elapsed);
        }
    }

    /// Count one database query and keep its latency sample. A query series
    /// records no per-status-class histogram, so `durations` is untouched.
    fn observe_query(&mut self, latency_ms: u64) {
        self.count = self.count.saturating_add(1);
        if self.latencies_ms.len() >= MAX_LATENCY_SAMPLES {
            self.latencies_ms.pop_front();
        }
        self.latencies_ms.push_back(latency_ms);
    }
}

// ── Latency histograms ──────────────────────────────────────────

/// Upper bounds of the latency histogram buckets, in microseconds.
/// The last (`+Inf`) bucket is implicit.
const BUCKET_BOUNDS_MICROS: [u64; 12] = [
    1_000, 5_000, 10_000, 25_000, 50_000, 100_000, 250_000, 500_000, 1_000_000, 2_500_000,
    5_000_000, 10_000_000,
];

/// Prometheus `le` label values for [`BUCKET_BOUNDS_MICROS`], then `+Inf`.
pub const BUCKET_LABELS: [&str; 13] = [
    "0.001", "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "10", "+Inf",
];

/// `status_class` label values. Index 5 holds codes outside 100..=599.
pub const STATUS_CLASSES: [&str; 6] = ["1xx", "2xx", "3xx", "4xx", "5xx", "other"];

/// `method` label values. All other methods use [`OTHER_METHOD`].
const KNOWN_METHODS: [&str; 9] = [
    "GET", "HEAD", "POST", "PUT", "DELETE", "PATCH", "OPTIONS", "CONNECT", "TRACE",
];

/// `method` label for an extension method. This keeps the label set bounded.
pub const OTHER_METHOD: &str = "_other";

/// Map a method to a bounded label value.
fn method_label(method: &str) -> &'static str {
    KNOWN_METHODS
        .iter()
        .find(|known| **known == method)
        .copied()
        .unwrap_or(OTHER_METHOD)
}

/// Map a status code to an index in [`STATUS_CLASSES`].
const fn status_class_index(status: u16) -> usize {
    match status / 100 {
        1 => 0,
        2 => 1,
        3 => 2,
        4 => 3,
        5 => 4,
        _ => 5,
    }
}

/// Index of the first bucket that holds `micros`.
fn bucket_index(micros: u64) -> usize {
    BUCKET_BOUNDS_MICROS
        .iter()
        .position(|bound| micros <= *bound)
        .unwrap_or(BUCKET_BOUNDS_MICROS.len())
}

fn duration_micros(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX)
}

/// Non-cumulative bucket counts. The caller holds a lock.
#[derive(Debug, Clone, Copy, Default)]
struct Histogram {
    counts: [u64; BUCKET_LABELS.len()],
    sum_micros: u64,
}

impl Histogram {
    fn observe(&mut self, elapsed: Duration) {
        let micros = duration_micros(elapsed);
        if let Some(count) = self.counts.get_mut(bucket_index(micros)) {
            *count = count.saturating_add(1);
        }
        self.sum_micros = self.sum_micros.saturating_add(micros);
    }

    fn snapshot(&self) -> HistogramSnapshot {
        HistogramSnapshot::from_counts(self.counts, self.sum_micros)
    }
}

/// Lock-free histogram for a path that runs on each request and has no lock.
#[derive(Debug, Default)]
struct AtomicHistogram {
    counts: [AtomicU64; BUCKET_LABELS.len()],
    sum_micros: AtomicU64,
}

impl AtomicHistogram {
    fn observe(&self, elapsed: Duration) {
        let micros = duration_micros(elapsed);
        if let Some(count) = self.counts.get(bucket_index(micros)) {
            count.fetch_add(1, Ordering::Relaxed);
        }
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
    }

    fn snapshot(&self) -> HistogramSnapshot {
        let counts = std::array::from_fn(|i| {
            self.counts
                .get(i)
                .map_or(0, |count| count.load(Ordering::Relaxed))
        });
        HistogramSnapshot::from_counts(counts, self.sum_micros.load(Ordering::Relaxed))
    }
}

/// A point-in-time histogram, ready for Prometheus.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HistogramSnapshot {
    /// Cumulative count per bucket, in [`BUCKET_LABELS`] order.
    pub cumulative: [u64; BUCKET_LABELS.len()],
    /// Sum of all observations, in seconds.
    pub sum_seconds: f64,
}

impl HistogramSnapshot {
    fn from_counts(counts: [u64; BUCKET_LABELS.len()], sum_micros: u64) -> Self {
        let mut running = 0u64;
        let cumulative = counts.map(|count| {
            running = running.saturating_add(count);
            running
        });
        #[allow(clippy::cast_precision_loss, reason = "Prometheus samples are f64")]
        let sum_seconds = sum_micros as f64 / 1_000_000.0;
        Self {
            cumulative,
            sum_seconds,
        }
    }

    /// Total number of observations (the `+Inf` bucket).
    pub fn count(&self) -> u64 {
        self.cumulative.last().copied().unwrap_or_default()
    }
}

/// One histogram series of `autumn_http_request_duration_seconds`.
#[derive(Debug, Clone)]
pub struct DurationSeries {
    pub method: String,
    pub route: String,
    pub status_class: &'static str,
    pub histogram: HistogramSnapshot,
}

/// Maximum number of latency samples to keep per route.
const MAX_LATENCY_SAMPLES: usize = 10_000;
const SHARD_COUNT: usize = 16;

/// Map `key` onto one of the [`SHARD_COUNT`] metric shards.
///
/// ⚡ Bolt Optimization: FNV-1a is faster than `DefaultHasher` (`SipHash`) for
/// short strings like routes and query keys. Neither cryptographic strength
/// nor `HashDoS` resistance is needed — this shard map is purely internal.
///
/// `SHARD_COUNT` is a non-zero constant so the reduction is always defined;
/// `checked_rem` says so in the code instead of leaving it to the reader.
fn shard_index(key: &str) -> usize {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in key.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    usize::try_from(hash.checked_rem(SHARD_COUNT as u64).unwrap_or_default()).unwrap_or_default()
}

impl MetricsCollector {
    /// Create a new empty metrics collector.
    #[must_use]
    pub fn new() -> Self {
        let mut shards = Vec::with_capacity(SHARD_COUNT);
        for _ in 0..SHARD_COUNT {
            shards.push(RwLock::new(Shard::default()));
        }
        Self {
            inner: Arc::new(MetricsInner {
                requests_total: AtomicU64::new(0),
                requests_active: AtomicU64::new(0),
                shards,
                by_status: StatusBuckets::default(),
                latencies_ms: LatencyRing::default(),
                idempotency_hits: AtomicU64::new(0),
                idempotency_misses: AtomicU64::new(0),
                idempotency_conflicts: AtomicU64::new(0),
                shutdown_aborted_requests: AtomicU64::new(0),
                request_timeouts_total: AtomicU64::new(0),
                db_connections_discarded: AtomicU64::new(0),
                read_your_writes_pins_total: AtomicU64::new(0),
                requests_shed_total: AtomicU64::new(0),
                db_pool_wait: AtomicHistogram::default(),
                admission_limit: AtomicU64::new(0),
                shed_critical: AtomicU64::new(0),
                shed_default: AtomicU64::new(0),
                shed_sheddable: AtomicU64::new(0),
                tenant_request_rejections: AtomicU64::new(0),
                tenant_db_rejections: AtomicU64::new(0),
            }),
        }
    }

    /// Record `count` requests that were forcibly aborted because the drain
    /// deadline expired. Increments `autumn_shutdown_aborted_requests_total`.
    pub fn record_shutdown_aborted(&self, count: u64) {
        if count > 0 {
            self.inner
                .shutdown_aborted_requests
                .fetch_add(count, Ordering::Relaxed);
        }
    }

    /// Increment the per-request timeout counter (`autumn_request_timeouts_total`).
    pub fn record_request_timeout(&self) {
        self.inner
            .request_timeouts_total
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the load-shedding counter (`autumn_requests_shed_total`) —
    /// a request rejected because `server.max_concurrent_requests` was at
    /// its ceiling.
    pub fn record_request_shed(&self) {
        self.inner
            .requests_shed_total
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Count one shed request of class `criticality`. Also increments
    /// `autumn_requests_shed_total`.
    pub(crate) fn record_request_shed_for(&self, criticality: crate::admission::Criticality) {
        self.record_request_shed();
        let counter = match criticality {
            crate::admission::Criticality::Critical => &self.inner.shed_critical,
            crate::admission::Criticality::Default => &self.inner.shed_default,
            crate::admission::Criticality::Sheddable => &self.inner.shed_sheddable,
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Count a request over its tenant's request cap (#3072).
    pub(crate) fn record_tenant_request_rejection(&self) {
        self.inner
            .tenant_request_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Count a `Db` connection closed inside a transaction
    /// (`autumn_db_connections_discarded_total`, #3844).
    pub(crate) fn record_db_connection_discarded(&self) {
        self.inner
            .db_connections_discarded
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Count a checkout over its tenant's connection cap (#3072).
    pub(crate) fn record_tenant_db_rejection(&self) {
        self.inner
            .tenant_db_rejections
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Set the current admission limit (`autumn_admission_limit`).
    pub(crate) fn set_admission_limit(&self, limit: usize) {
        self.inner
            .admission_limit
            .store(u64::try_from(limit).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// Increment the read-your-own-writes pin redirect counter.
    pub fn record_read_your_writes_pin(&self) {
        self.inner
            .read_your_writes_pins_total
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the idempotency cache hit counter.
    pub fn record_idempotency_hit(&self) {
        self.inner.idempotency_hits.fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the idempotency cache miss counter.
    pub fn record_idempotency_miss(&self) {
        self.inner
            .idempotency_misses
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Increment the idempotency conflict counter (concurrent duplicate request).
    pub fn record_idempotency_conflict(&self) {
        self.inner
            .idempotency_conflicts
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Record a completed request.
    ///
    /// `method` is mapped to a bounded label: an extension method is
    /// recorded as `_other`.
    pub fn record(&self, method: &str, route: &str, status: u16, latency_ms: u64) {
        self.record_duration(method, route, status, Duration::from_millis(latency_ms));
    }

    /// Record a completed request with its exact duration.
    pub(crate) fn record_duration(
        &self,
        method: &str,
        route: &str,
        status: u16,
        elapsed: Duration,
    ) {
        let latency_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let nth = self.inner.requests_total.fetch_add(1, Ordering::Relaxed);
        self.record_status(status);
        self.inner.latencies_ms.store(nth, latency_ms);
        self.record_route(method_label(method), route, status, elapsed);
    }

    /// Record the time one database checkout waited for a pool connection.
    /// Exposed as the `autumn_db_pool_wait_seconds` histogram.
    pub fn record_db_pool_wait(&self, elapsed: Duration) {
        self.inner.db_pool_wait.observe(elapsed);
    }

    /// Histogram of database pool wait time.
    pub(crate) fn db_pool_wait(&self) -> HistogramSnapshot {
        self.inner.db_pool_wait.snapshot()
    }

    /// One histogram series per (route, method, status class) seen so far,
    /// sorted by route, then method, then status class.
    pub(crate) fn duration_series(&self) -> Vec<DurationSeries> {
        let mut series = Vec::new();
        for shard_lock in &self.inner.shards {
            let Ok(shard) = shard_lock.read() else {
                continue;
            };
            for (key, metrics) in &shard.by_route {
                let Some((method, route)) = key.split_once(' ') else {
                    continue;
                };
                for (status_class, histogram) in STATUS_CLASSES.iter().zip(&metrics.durations) {
                    let histogram = histogram.snapshot();
                    if histogram.count() > 0 {
                        series.push(DurationSeries {
                            method: method.to_owned(),
                            route: route.to_owned(),
                            status_class,
                            histogram,
                        });
                    }
                }
            }
        }
        series.sort_by(|a, b| {
            (&a.route, &a.method, a.status_class).cmp(&(&b.route, &b.method, b.status_class))
        });
        series
    }

    fn record_status(&self, status: u16) {
        match status / 100 {
            2 => self
                .inner
                .by_status
                .status_2xx
                .fetch_add(1, Ordering::Relaxed),
            3 => self
                .inner
                .by_status
                .status_3xx
                .fetch_add(1, Ordering::Relaxed),
            4 => self
                .inner
                .by_status
                .status_4xx
                .fetch_add(1, Ordering::Relaxed),
            5 => self
                .inner
                .by_status
                .status_5xx
                .fetch_add(1, Ordering::Relaxed),
            _ => 0,
        };
    }

    fn record_route(&self, method: &str, route: &str, status: u16, elapsed: Duration) {
        let shard_idx = shard_index(route);
        let latency_ms = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let status_class = status_class_index(status);

        // Compose the key on the stack so a route already in the map costs no allocation. A key
        // over 256 bytes leaves `written == 0` and takes the owned path below.
        let mut buf = [0u8; STACK_KEY_LEN];
        let written = compose_route_key(&mut buf, method, route);
        let key_str = buf
            .get(..written)
            .and_then(|filled| std::str::from_utf8(filled).ok())
            .unwrap_or_default();

        let mut is_new = false;
        if let Some(lock) = self.inner.shards.get(shard_idx)
            && let Ok(mut shard) = lock.write()
        {
            if let Some(entry) = shard.by_route.get_mut(key_str) {
                entry.observe(latency_ms, status_class, elapsed);
            } else {
                is_new = true;
            }
        }

        if is_new {
            let key = if key_str.is_empty() {
                format!("{method} {route}")
            } else {
                key_str.to_owned()
            };
            if let Some(lock) = self.inner.shards.get(shard_idx)
                && let Ok(mut shard) = lock.write()
            {
                shard
                    .by_route
                    .entry(key)
                    .or_default()
                    .observe(latency_ms, status_class, elapsed);
            }
        }
    }

    /// Record a database query's duration.
    pub fn record_db_query(&self, key: &str, latency_ms: u64) {
        self.record_db_series(DbSeries::Query, key, latency_ms);
    }

    /// Record how long one `Db` held its database connection.
    ///
    /// The key is the route, for example `"POST /census"`. The time is from
    /// checkout to release. It includes all statements and all other work in
    /// the hold. It is not a query time. It goes in
    /// `db_connection_holds` in the `/actuator/metrics` JSON, not in
    /// `db_queries`.
    pub fn record_db_connection_hold(&self, route: &str, held_ms: u64) {
        self.record_db_series(DbSeries::Hold, route, held_ms);
    }

    fn record_db_series(&self, series: DbSeries, key: &str, latency_ms: u64) {
        let shard_idx = shard_index(key);

        if let Some(lock) = self.inner.shards.get(shard_idx)
            && let Ok(mut shard) = lock.write()
        {
            let map = match series {
                DbSeries::Query => &mut shard.by_query,
                DbSeries::Hold => &mut shard.holds,
            };
            // Probe by borrow so only a key's first sample allocates.
            if let Some(entry) = map.get_mut(key) {
                entry.observe_query(latency_ms);
            } else {
                map.entry(key.to_owned())
                    .or_default()
                    .observe_query(latency_ms);
            }
        }
    }

    /// [`record_db_query`](Self::record_db_query) under the key `key` formats
    /// to, composed into a stack buffer rather than a fresh `String` per query
    /// (the `Db` extractor records one per request). A key longer than the
    /// buffer falls back to an owned `String`; the recorded key is
    /// byte-identical either way.
    #[cfg(feature = "db")]
    pub(crate) fn record_db_query_fmt(&self, key: std::fmt::Arguments<'_>, latency_ms: u64) {
        self.record_db_series_fmt(DbSeries::Query, key, latency_ms);
    }

    /// Record a hold, as
    /// [`record_db_connection_hold`](Self::record_db_connection_hold) does,
    /// under the formatted `route`. A route of 256 bytes or less is built on
    /// the stack.
    #[cfg(feature = "db")]
    pub(crate) fn record_db_connection_hold_fmt(
        &self,
        route: std::fmt::Arguments<'_>,
        held_ms: u64,
    ) {
        self.record_db_series_fmt(DbSeries::Hold, route, held_ms);
    }

    /// Record the release of one `Db`: a hold under `"{method} {route}"`, and
    /// the same sample under the deprecated query key `"{method} {route} SELECT"`.
    #[cfg(feature = "db")]
    pub(crate) fn record_db_release(&self, method: &str, route: &str, held_ms: u64) {
        const VERB: &[u8] = b" SELECT";

        let mut buf = [0u8; STACK_KEY_LEN];
        let hold_len = compose_route_key(&mut buf, method, route);
        let query_len = hold_len.saturating_add(VERB.len());
        let verb_fits = hold_len > 0
            && buf
                .get_mut(hold_len..query_len)
                .map(|tail| tail.copy_from_slice(VERB))
                .is_some();
        if verb_fits
            && let Some(query_key) = buf
                .get(..query_len)
                .and_then(|filled| std::str::from_utf8(filled).ok())
            && let Some(hold_key) = query_key.get(..hold_len)
        {
            self.record_db_series(DbSeries::Hold, hold_key, held_ms);
            self.record_db_series(DbSeries::Query, query_key, held_ms);
        } else {
            self.record_db_connection_hold_fmt(format_args!("{method} {route}"), held_ms);
            self.record_db_query_fmt(format_args!("{method} {route} SELECT"), held_ms);
        }
    }

    #[cfg(feature = "db")]
    fn record_db_series_fmt(
        &self,
        series: DbSeries,
        key: std::fmt::Arguments<'_>,
        latency_ms: u64,
    ) {
        let mut buf = [0u8; STACK_KEY_LEN];
        let written = {
            let mut cursor = std::io::Cursor::new(buf.as_mut_slice());
            if std::io::Write::write_fmt(&mut cursor, key).is_ok() {
                usize::try_from(cursor.position()).unwrap_or_default()
            } else {
                0
            }
        };
        // A write that overflowed the buffer leaves `written == 0`. An empty
        // prefix therefore takes the owned path, which records the same text.
        let composed = buf
            .get(..written)
            .and_then(|filled| std::str::from_utf8(filled).ok())
            .filter(|composed| !composed.is_empty());
        if let Some(composed) = composed {
            self.record_db_series(series, composed, latency_ms);
            return;
        }
        self.record_db_series(series, &std::fmt::format(key), latency_ms);
    }

    fn increment_active(&self) {
        self.inner.requests_active.fetch_add(1, Ordering::Relaxed);
    }

    fn decrement_active(&self) {
        self.inner.requests_active.fetch_sub(1, Ordering::Relaxed);
    }

    /// Produce a snapshot of current metrics for the `/actuator/metrics` endpoint.
    #[must_use]
    pub fn snapshot(&self) -> MetricsSnapshot {
        let global_latency = compute_percentiles(&self.inner.latencies_ms.samples());

        let mut by_route = HashMap::new();
        let mut db_queries = HashMap::new();
        let mut db_connection_holds = HashMap::new();
        for shard_lock in &self.inner.shards {
            if let Ok(shard) = shard_lock.read() {
                for (k, v) in &shard.by_route {
                    let pcts = compute_percentiles(&v.latencies_ms);
                    by_route.insert(
                        k.clone(),
                        RouteSnapshot {
                            count: v.count,
                            p50_ms: pcts.p50,
                            p95_ms: pcts.p95,
                            p99_ms: pcts.p99,
                        },
                    );
                }
                for (k, v) in &shard.by_query {
                    db_queries.insert(k.clone(), DbQueryMetric::of(v));
                }
                for (k, v) in &shard.holds {
                    db_connection_holds.insert(k.clone(), DbQueryMetric::of(v));
                }
            }
        }

        MetricsSnapshot {
            http: HttpMetrics {
                requests_total: self.inner.requests_total.load(Ordering::Relaxed),
                requests_active: self.inner.requests_active.load(Ordering::Relaxed),
                latency_ms: LatencySnapshot {
                    p50: global_latency.p50,
                    p95: global_latency.p95,
                    p99: global_latency.p99,
                },
                by_route,
                by_status: StatusSnapshot {
                    s2xx: self.inner.by_status.status_2xx.load(Ordering::Relaxed),
                    s3xx: self.inner.by_status.status_3xx.load(Ordering::Relaxed),
                    s4xx: self.inner.by_status.status_4xx.load(Ordering::Relaxed),
                    s5xx: self.inner.by_status.status_5xx.load(Ordering::Relaxed),
                },
                shutdown_aborted_requests_total: self
                    .inner
                    .shutdown_aborted_requests
                    .load(Ordering::Relaxed),
                request_timeouts_total: self.inner.request_timeouts_total.load(Ordering::Relaxed),
                requests_shed_total: self.inner.requests_shed_total.load(Ordering::Relaxed),
                admission: AdmissionSnapshot {
                    limit: self.inner.admission_limit.load(Ordering::Relaxed),
                    shed_critical: self.inner.shed_critical.load(Ordering::Relaxed),
                    shed_default: self.inner.shed_default.load(Ordering::Relaxed),
                    shed_sheddable: self.inner.shed_sheddable.load(Ordering::Relaxed),
                    tenant_request_rejections: self
                        .inner
                        .tenant_request_rejections
                        .load(Ordering::Relaxed),
                    tenant_db_rejections: self.inner.tenant_db_rejections.load(Ordering::Relaxed),
                },
            },
            idempotency: IdempotencyMetricsSnapshot {
                hits: self.inner.idempotency_hits.load(Ordering::Relaxed),
                misses: self.inner.idempotency_misses.load(Ordering::Relaxed),
                conflicts: self.inner.idempotency_conflicts.load(Ordering::Relaxed),
            },
            db_queries,
            db_connection_holds,
            read_your_writes_pins_total: self
                .inner
                .read_your_writes_pins_total
                .load(Ordering::Relaxed),
            db_connections_discarded_total: self
                .inner
                .db_connections_discarded
                .load(Ordering::Relaxed),
        }
    }
}

impl Default for MetricsCollector {
    fn default() -> Self {
        Self::new()
    }
}

/// Count and latency percentiles of one database series.
///
/// The `/actuator/metrics` JSON uses this shape under `db_queries` and under
/// `db_connection_holds`.
#[derive(Serialize, Clone, Debug)]
pub struct DbQueryMetric {
    /// All samples since the process started.
    pub count: u64,
    /// Median, in milliseconds, of the most recent 10 000 samples.
    pub p50_ms: u64,
    /// 95th percentile, in milliseconds, of the most recent 10 000 samples.
    pub p95_ms: u64,
    /// 99th percentile, in milliseconds, of the most recent 10 000 samples.
    pub p99_ms: u64,
}

impl DbQueryMetric {
    fn of(series: &RouteMetrics) -> Self {
        let pcts = compute_percentiles(&series.latencies_ms);
        Self {
            count: series.count,
            p50_ms: pcts.p50,
            p95_ms: pcts.p95,
            p99_ms: pcts.p99,
        }
    }
}

/// Serializable metrics snapshot returned by `/actuator/metrics`.
///
/// Get one from [`MetricsCollector::snapshot`].
#[derive(Serialize)]
#[non_exhaustive]
pub struct MetricsSnapshot {
    /// HTTP-specific metrics including latency and status codes.
    pub http: HttpMetrics,
    /// Idempotency-key middleware counters (zero when middleware is not enabled).
    pub idempotency: IdempotencyMetricsSnapshot,
    /// Database queries tracked.
    ///
    /// Each sample is one statement that the app times with
    /// [`run_instrumented`](crate::db::run_instrumented).
    ///
    /// Deprecated: the `Db` extractor also writes its connection hold time
    /// under `"<route> SELECT"`. Read
    /// [`db_connection_holds`](Self::db_connection_holds) for the hold. The
    /// next release stops the `Db` extractor writing it.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub db_queries: HashMap<String, DbQueryMetric>,
    /// Connection hold time per route.
    ///
    /// The key is the route, for example `"POST /census"`. A `Db` from a
    /// shard adds the shard, for example `"GET /notes shard=shard0"`.
    ///
    /// One sample for each `Db` that a request on the route held: the time
    /// from checkout to release. It includes all statements and all other work in the hold.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub db_connection_holds: HashMap<String, DbQueryMetric>,
    /// Read-your-own-writes: number of replica reads redirected to the primary
    /// due to an active RYWW pin. Zero when `read_your_writes = "off"`.
    pub read_your_writes_pins_total: u64,
    /// `Db` connections closed, not returned to the pool, because they
    /// dropped inside a transaction (`autumn_db_connections_discarded_total`,
    /// #3844).
    pub db_connections_discarded_total: u64,
}

/// Idempotency-key middleware counters.
#[derive(Serialize, Default)]
pub struct IdempotencyMetricsSnapshot {
    /// Number of requests served from the idempotency cache (replayed responses).
    pub hits: u64,
    /// Number of new requests processed through to the handler.
    pub misses: u64,
    /// Number of 409 Conflict responses issued for concurrent duplicate keys.
    pub conflicts: u64,
}

/// A snapshot of HTTP metrics across the entire application.
#[derive(Serialize)]
pub struct HttpMetrics {
    /// Total number of requests processed.
    pub requests_total: u64,
    /// Number of currently active (in-flight) requests.
    pub requests_active: u64,
    /// Global latency percentiles (in milliseconds).
    pub latency_ms: LatencySnapshot,
    /// Metrics broken down by route ("METHOD /path").
    pub by_route: HashMap<String, RouteSnapshot>,
    /// Global distribution of HTTP status codes.
    pub by_status: StatusSnapshot,
    /// Requests forcibly dropped when the graceful-shutdown drain deadline
    /// expired (`autumn_shutdown_aborted_requests_total`).
    pub shutdown_aborted_requests_total: u64,
    /// Requests that exceeded the configured per-request timeout
    /// (`autumn_request_timeouts_total`).
    pub request_timeouts_total: u64,
    /// Requests rejected by the admission-control (load-shedding) layer
    /// because `server.max_concurrent_requests` was at its ceiling
    /// (`autumn_requests_shed_total`).
    pub requests_shed_total: u64,
    /// Admission limit and shed counts per criticality (issue #3068).
    pub admission: AdmissionSnapshot,
}

/// Admission-control metrics (issue #3068).
#[derive(Serialize, Default, Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdmissionSnapshot {
    /// The current admission limit, or 0 without a limiter
    /// (`autumn_admission_limit`).
    pub limit: u64,
    /// Shed `critical` requests.
    pub shed_critical: u64,
    /// Shed `default` requests.
    pub shed_default: u64,
    /// Shed `sheddable` requests.
    pub shed_sheddable: u64,
    /// Requests over their tenant's request cap (#3072).
    pub tenant_request_rejections: u64,
    /// Checkouts over their tenant's connection cap (#3072).
    pub tenant_db_rejections: u64,
}

/// Percentiles for latency measurements.
#[derive(Serialize, Default)]
pub struct LatencySnapshot {
    /// 50th percentile (median) latency in milliseconds.
    pub p50: u64,
    /// 95th percentile latency in milliseconds.
    pub p95: u64,
    /// 99th percentile latency in milliseconds.
    pub p99: u64,
}

/// Metrics for a specific route.
#[derive(Serialize)]
pub struct RouteSnapshot {
    /// Total number of requests to this route.
    pub count: u64,
    /// 50th percentile (median) latency for this route in milliseconds.
    pub p50_ms: u64,
    /// 95th percentile latency for this route in milliseconds.
    pub p95_ms: u64,
    /// 99th percentile latency for this route in milliseconds.
    pub p99_ms: u64,
}

/// Global distribution of HTTP status codes.
#[derive(Serialize)]
pub struct StatusSnapshot {
    /// Number of 2xx success responses.
    #[serde(rename = "2xx")]
    pub s2xx: u64,
    /// Number of 3xx redirection responses.
    #[serde(rename = "3xx")]
    pub s3xx: u64,
    /// Number of 4xx client error responses.
    #[serde(rename = "4xx")]
    pub s4xx: u64,
    /// Number of 5xx server error responses.
    #[serde(rename = "5xx")]
    pub s5xx: u64,
}

#[derive(Default)]
struct Percentiles {
    p50: u64,
    p95: u64,
    p99: u64,
}

#[allow(
    clippy::indexing_slicing,
    reason = "p95_idx <= p99_idx <= len - 1, so the inclusive ranges stay within data's bounds"
)]
fn compute_percentiles(latencies: &VecDeque<u64>) -> Percentiles {
    let len = latencies.len();
    if len == 0 {
        return Percentiles::default();
    }

    let mut data = Vec::with_capacity(len);
    let (slice1, slice2) = latencies.as_slices();
    data.extend_from_slice(slice1);
    data.extend_from_slice(slice2);

    // `len` is capped at MAX_LATENCY_SAMPLES, so the products are exact;
    // `saturating_mul` keeps the index math total for pathological inputs.
    let p50_idx = len.saturating_mul(50) / 100;
    let p95_idx = len.saturating_sub(1).min(len.saturating_mul(95) / 100);
    let p99_idx = len.saturating_sub(1).min(len.saturating_mul(99) / 100);

    // `select_nth_unstable` is O(N), against O(N log N) for a sort.
    let (_, &mut p99, _) = data.select_nth_unstable(p99_idx);

    // p95_idx <= p99_idx, so only the left partition is searched.
    let p95 = if p95_idx == p99_idx {
        p99
    } else {
        let (_, &mut p95_val, _) = data[..=p99_idx].select_nth_unstable(p95_idx);
        p95_val
    };

    // p50_idx <= p95_idx, so only the left partition is searched.
    let p50 = if p50_idx == p95_idx {
        p95
    } else {
        let (_, &mut p50_val, _) = data[..=p95_idx].select_nth_unstable(p50_idx);
        p50_val
    };

    Percentiles { p50, p95, p99 }
}

// ── Tower Layer / Service ───────────────────────────────────────

/// Tower [`Layer`] that wraps a service with `MetricsService`.
///
/// Records request count, latency, active connections, and status code
/// distribution into a shared [`MetricsCollector`].
#[derive(Clone)]
pub struct MetricsLayer {
    collector: MetricsCollector,
}

impl MetricsLayer {
    /// Create a new metrics layer backed by the given collector.
    #[must_use]
    pub const fn new(collector: MetricsCollector) -> Self {
        Self { collector }
    }
}

impl<S> Layer<S> for MetricsLayer {
    type Service = MetricsService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        MetricsService {
            inner,
            collector: self.collector.clone(),
        }
    }
}

/// Tower [`Service`] produced by [`MetricsLayer`].
#[derive(Clone)]
pub struct MetricsService<S> {
    inner: S,
    collector: MetricsCollector,
}

impl<S, ReqBody, ResBody> Service<Request<ReqBody>> for MetricsService<S>
where
    S: Service<Request<ReqBody>, Response = Response<ResBody>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = MetricsFuture<S::Future>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, req: Request<ReqBody>) -> Self::Future {
        let method = req.method().clone();
        let route = req.extensions().get::<MatchedPath>().cloned();

        self.collector.increment_active();

        MetricsFuture {
            inner: self.inner.call(req),
            collector: Some(self.collector.clone()),
            method,
            route,
            start: crate::time::ambient_instant(),
        }
    }
}

pin_project! {
    #[project = MetricsFutureProj]
    /// Future that records metrics after the inner service completes.
    ///
    /// **Known limitation:** `requests_active` tracks the tower service future
    /// lifecycle, not the response-body lifecycle. For SSE / streaming handlers
    /// the service future completes when the handler returns the `Response`
    /// (with a streaming body), so `requests_active` is decremented before the
    /// body is fully sent to the client. This means the
    /// `autumn_shutdown_aborted_requests_total` watchdog counter may read `0`
    /// even when streaming connections are still open during graceful shutdown.
    /// Fixing this requires connection-level tracking at the Hyper layer.
    pub struct MetricsFuture<F> {
        #[pin]
        inner: F,
        collector: Option<MetricsCollector>,
        method: axum::http::Method,
        route: Option<MatchedPath>,
        start: Instant,
    }
    impl<F> PinnedDrop for MetricsFuture<F> {
        fn drop(this: Pin<&mut Self>) {
            let this = this.project();
            if let Some(collector) = this.collector.take() {
                collector.decrement_active();
            }
        }
    }
}

impl<F, ResBody, E> Future for MetricsFuture<F>
where
    F: Future<Output = Result<Response<ResBody>, E>>,
{
    type Output = Result<Response<ResBody>, E>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.project();
        match this.inner.poll(cx) {
            Poll::Ready(Ok(response)) => {
                if let Some(collector) = this.collector.take() {
                    let elapsed =
                        crate::time::ambient_instant().saturating_duration_since(*this.start);
                    let method_str = this.method.as_str();
                    let route_str = this.route.as_ref().map_or_else(
                        || {
                            response
                                .extensions()
                                .get::<super::access_log::ResponseRoute>()
                                .map_or(super::access_log::UNMATCHED_ROUTE, |route| {
                                    route.0.as_str()
                                })
                        },
                        axum::extract::MatchedPath::as_str,
                    );
                    let status = response.status().as_u16();
                    collector.record_duration(method_str, route_str, status, elapsed);
                    collector.decrement_active();
                }
                Poll::Ready(Ok(response))
            }
            Poll::Ready(Err(e)) => {
                if let Some(collector) = this.collector.take() {
                    collector.decrement_active();
                }
                Poll::Ready(Err(e))
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_label_is_bounded() {
        assert_eq!(method_label("GET"), "GET");
        assert_eq!(method_label("PATCH"), "PATCH");
        assert_eq!(method_label("PROPFIND"), OTHER_METHOD);
        assert_eq!(method_label("get"), OTHER_METHOD);
    }

    #[test]
    fn status_class_covers_every_code() {
        assert_eq!(STATUS_CLASSES[status_class_index(101)], "1xx");
        assert_eq!(STATUS_CLASSES[status_class_index(204)], "2xx");
        assert_eq!(STATUS_CLASSES[status_class_index(308)], "3xx");
        assert_eq!(STATUS_CLASSES[status_class_index(404)], "4xx");
        assert_eq!(STATUS_CLASSES[status_class_index(503)], "5xx");
        assert_eq!(STATUS_CLASSES[status_class_index(999)], "other");
    }

    #[test]
    fn bucket_bounds_are_inclusive() {
        assert_eq!(bucket_index(0), 0);
        assert_eq!(bucket_index(1_000), 0);
        assert_eq!(bucket_index(1_001), 1);
        assert_eq!(bucket_index(10_000_000), 11);
        assert_eq!(bucket_index(10_000_001), 12, "+Inf bucket");
        assert_eq!(BUCKET_LABELS.len(), BUCKET_BOUNDS_MICROS.len() + 1);
    }

    #[test]
    fn histogram_snapshot_is_cumulative() {
        let mut histogram = Histogram::default();
        histogram.observe(Duration::from_micros(500));
        histogram.observe(Duration::from_millis(30));
        histogram.observe(Duration::from_secs(60));
        let snap = histogram.snapshot();
        assert_eq!(snap.cumulative[0], 1);
        assert_eq!(snap.cumulative[4], 2, "le=0.05 holds 30ms");
        assert_eq!(snap.cumulative[11], 2, "le=10 excludes 60s");
        assert_eq!(snap.count(), 3);
        assert!((snap.sum_seconds - 60.0305).abs() < 1e-9);
    }

    #[test]
    fn duration_series_split_by_method_route_and_status_class() {
        let collector = MetricsCollector::new();
        collector.record("GET", "/a", 200, 3);
        collector.record("GET", "/a", 500, 3);
        collector.record("FOO", "/a", 405, 3);
        collector.record("GET", "/b", 200, 3);
        let series = collector.duration_series();
        let keys: Vec<(&str, &str, &str, u64)> = series
            .iter()
            .map(|s| {
                (
                    s.route.as_str(),
                    s.method.as_str(),
                    s.status_class,
                    s.histogram.count(),
                )
            })
            .collect();
        assert_eq!(
            keys,
            vec![
                ("/a", "GET", "2xx", 1),
                ("/a", "GET", "5xx", 1),
                ("/a", "_other", "4xx", 1),
                ("/b", "GET", "2xx", 1),
            ]
        );
    }

    #[test]
    fn db_pool_wait_is_a_histogram() {
        let collector = MetricsCollector::new();
        collector.record_db_pool_wait(Duration::from_micros(200));
        collector.record_db_pool_wait(Duration::from_millis(400));
        let snap = collector.db_pool_wait();
        assert_eq!(snap.cumulative[0], 1);
        assert_eq!(snap.count(), 2);
    }

    #[test]
    fn collector_records_request() {
        let collector = MetricsCollector::new();
        collector.record("GET", "/test", 200, 10);
        collector.record("GET", "/test", 200, 20);
        collector.record("POST", "/test", 500, 50);

        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_total, 3);
        assert_eq!(snap.http.by_status.s2xx, 2);
        assert_eq!(snap.http.by_status.s5xx, 1);
        assert!(snap.http.by_route.contains_key("GET /test"));
        assert_eq!(snap.http.by_route["GET /test"].count, 2);
    }

    /// Pin an existing per-route/per-query counter at `u64::MAX` so the next
    /// recorded observation exercises the overflow boundary.
    fn pin_counter_at_ceiling(collector: &MetricsCollector, shard_key: &str, entry_key: &str) {
        let lock = collector
            .inner
            .shards
            .get(shard_index(shard_key))
            .expect("shard_index always yields an in-bounds shard");
        let mut shard = lock.write().expect("shard lock is not poisoned");
        let entry = if shard.by_route.contains_key(entry_key) {
            shard.by_route.get_mut(entry_key)
        } else {
            shard.by_query.get_mut(entry_key)
        };
        entry.expect("the counter was just recorded").count = u64::MAX;
    }

    #[test]
    fn route_counter_saturates_at_the_ceiling() {
        // At `u64::MAX` the bump must saturate, not overflow-panic the request path in debug.
        let collector = MetricsCollector::new();
        collector.record_route("GET", "/saturating", 200, Duration::from_millis(5));
        pin_counter_at_ceiling(&collector, "/saturating", "GET /saturating");

        collector.record_route("GET", "/saturating", 200, Duration::from_millis(5));

        let snap = collector.snapshot();
        assert_eq!(snap.http.by_route["GET /saturating"].count, u64::MAX);
    }

    #[test]
    fn db_query_counter_saturates_at_the_ceiling() {
        let collector = MetricsCollector::new();
        collector.record_db_query("SELECT 1", 5);
        pin_counter_at_ceiling(&collector, "SELECT 1", "SELECT 1");

        collector.record_db_query("SELECT 1", 5);

        let snap = collector.snapshot();
        assert_eq!(snap.db_queries["SELECT 1"].count, u64::MAX);
    }

    /// A key seen before is found by borrow and updated in place: one entry,
    /// every sample counted, the latency ring still capped, and no duration
    /// histogram touched (a query series has no status class).
    #[test]
    #[allow(
        clippy::significant_drop_tightening,
        reason = "the assertions read the shard under the one lock they inspect"
    )]
    fn db_query_with_a_seen_key_updates_its_one_entry() {
        let collector = MetricsCollector::new();
        let key = "GET /users/{id} SELECT";
        let total = MAX_LATENCY_SAMPLES + 5;
        for latency_ms in 0..u64::try_from(total).expect("fits in u64") {
            collector.record_db_query(key, latency_ms);
        }

        let snap = collector.snapshot();
        assert_eq!(snap.db_queries.len(), 1, "one key, one series");
        assert_eq!(
            snap.db_queries[key].count,
            u64::try_from(total).expect("fits in u64")
        );

        let lock = collector
            .inner
            .shards
            .get(shard_index(key))
            .expect("shard_index always yields an in-bounds shard");
        let (samples, oldest, durations_untouched) = {
            let shard = lock.read().expect("shard lock is not poisoned");
            let entry = &shard.by_query[key];
            (
                entry.latencies_ms.len(),
                entry.latencies_ms.front().copied(),
                entry.durations.iter().all(|h| h.snapshot().count() == 0),
            )
        };
        assert_eq!(samples, MAX_LATENCY_SAMPLES);
        assert_eq!(oldest, Some(5), "the oldest samples are evicted first");
        assert!(
            durations_untouched,
            "a query series records no per-status-class histogram"
        );
    }

    /// The global percentiles cover the last `MAX_LATENCY_SAMPLES` requests.
    #[test]
    fn the_global_latency_window_drops_the_oldest_request() {
        let collector = MetricsCollector::new();
        assert!(collector.inner.latencies_ms.samples().is_empty());
        collector.record("GET", "/", 200, 0);
        assert_eq!(collector.inner.latencies_ms.samples(), [0]);

        let total = u64::try_from(MAX_LATENCY_SAMPLES).expect("fits in u64") + 5;
        for latency_ms in 1..total {
            collector.record("GET", "/", 200, latency_ms);
        }
        let mut kept = Vec::from(collector.inner.latencies_ms.samples());
        kept.sort_unstable();
        assert_eq!(kept, (5..total).collect::<Vec<_>>());
    }

    #[test]
    fn requests_on_many_threads_keep_every_latency_sample() {
        const THREADS: u64 = 4;
        const EACH: u64 = 1_000;
        let collector = MetricsCollector::new();
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let collector = &collector;
                scope.spawn(move || {
                    for i in 0..EACH {
                        collector.record("GET", "/", 200, thread * EACH + i);
                    }
                });
            }
        });
        let mut kept = Vec::from(collector.inner.latencies_ms.samples());
        kept.sort_unstable();
        assert_eq!(kept, (0..THREADS * EACH).collect::<Vec<_>>());
        assert_eq!(collector.snapshot().http.requests_total, THREADS * EACH);
    }

    /// `record_db_query_fmt` records under exactly the text its arguments
    /// format to, whether the key fits the stack buffer or not, and lands in
    /// the same entry as a plain `record_db_query` of that text.
    #[cfg(feature = "db")]
    #[test]
    fn db_query_fmt_records_under_the_formatted_key() {
        let collector = MetricsCollector::new();
        let route = "GET /users/{id}";
        collector.record_db_query_fmt(format_args!("{route} SELECT"), 5);
        collector.record_db_query("GET /users/{id} SELECT", 7);
        // Past the stack buffer: the owned fallback, same key text.
        let long_route = format!("GET /{}", "a".repeat(300));
        collector.record_db_query_fmt(format_args!("{long_route} INSERT"), 9);
        let snap = collector.snapshot();
        assert_eq!(snap.db_queries.len(), 2);
        assert_eq!(snap.db_queries["GET /users/{id} SELECT"].count, 2);
        assert_eq!(
            snap.db_queries[format!("{long_route} INSERT").as_str()].count,
            1
        );
    }

    /// A release writes the two keys that `core::fmt` writes, also where one or
    /// both of them are longer than the stack buffer.
    #[cfg(feature = "db")]
    #[test]
    fn db_release_records_a_hold_and_the_deprecated_query_key() {
        for len in [0, 1, 20, 243, 244, 245, 250, 251, 252, 253, 300] {
            let collector = MetricsCollector::new();
            let route = format!("/{}", "é".repeat(len / 2) + &"b".repeat(len % 2));
            collector.record_db_release("GET", &route, 3);
            collector.record_db_release("GET", &route, 5);
            let snap = collector.snapshot();
            assert_eq!(snap.db_connection_holds.len(), 1, "{len}");
            assert_eq!(snap.db_queries.len(), 1, "{len}");
            assert_eq!(snap.db_connection_holds[&format!("GET {route}")].count, 2);
            assert_eq!(snap.db_queries[&format!("GET {route} SELECT")].count, 2);
        }
    }

    /// The buffer boundary: a key of exactly 256 bytes fits, and a key whose
    /// last character straddles the boundary is never truncated mid-way.
    #[cfg(feature = "db")]
    #[test]
    fn db_query_fmt_keeps_keys_at_the_buffer_boundary_whole() {
        let collector = MetricsCollector::new();
        // "GET /" + 244 + " SELECT" = 256 bytes.
        let exact = format!("/{}", "b".repeat(244));
        let exact_key = format!("GET {exact} SELECT");
        assert_eq!(exact_key.len(), 256);
        collector.record_db_query_fmt(format_args!("GET {exact} SELECT"), 1);
        // 255 ASCII bytes then a 2-byte `é`: the write overflows inside it.
        let straddle = format!("{}é", "c".repeat(255));
        assert_eq!(straddle.len(), 257);
        collector.record_db_query_fmt(format_args!("{straddle}"), 2);

        let snap = collector.snapshot();
        assert_eq!(snap.db_queries.len(), 2);
        assert_eq!(snap.db_queries[exact_key.as_str()].count, 1);
        assert_eq!(snap.db_queries[straddle.as_str()].count, 1);
    }

    /// A connection hold goes in `db_connection_holds` under the route alone.
    /// It is not a query, so `db_queries` stays empty.
    #[test]
    fn db_connection_hold_is_its_own_series() {
        let collector = MetricsCollector::new();
        collector.record_db_connection_hold("POST /census", 6_653);
        collector.record_db_connection_hold("POST /census", 10);

        let snap = collector.snapshot();
        assert!(snap.db_queries.is_empty(), "{:?}", snap.db_queries);
        assert_eq!(snap.db_connection_holds.len(), 1);
        let hold = &snap.db_connection_holds["POST /census"];
        assert_eq!(hold.count, 2);
        assert_eq!(hold.p99_ms, 6_653);
    }

    /// A query and a hold with the same key text stay in their own series.
    #[test]
    fn db_query_and_db_connection_hold_do_not_share_an_entry() {
        let collector = MetricsCollector::new();
        collector.record_db_query("GET /users", 3);
        collector.record_db_connection_hold("GET /users", 40);

        let snap = collector.snapshot();
        assert_eq!(snap.db_queries["GET /users"].count, 1);
        assert_eq!(snap.db_queries["GET /users"].p50_ms, 3);
        assert_eq!(snap.db_connection_holds["GET /users"].count, 1);
        assert_eq!(snap.db_connection_holds["GET /users"].p50_ms, 40);
    }

    /// The hold counter stops at `u64::MAX`. It does not overflow.
    #[test]
    fn db_connection_hold_counter_saturates_at_the_ceiling() {
        let collector = MetricsCollector::new();
        collector.record_db_connection_hold("GET /held", 5);
        {
            let lock = collector
                .inner
                .shards
                .get(shard_index("GET /held"))
                .expect("shard_index always yields an in-bounds shard");
            let mut shard = lock.write().expect("shard lock is not poisoned");
            shard
                .holds
                .get_mut("GET /held")
                .expect("the hold was just recorded")
                .count = u64::MAX;
        }
        collector.record_db_connection_hold("GET /held", 5);
        assert_eq!(
            collector.snapshot().db_connection_holds["GET /held"].count,
            u64::MAX
        );
    }

    /// The `_fmt` form records under the formatted text, short or long.
    #[cfg(feature = "db")]
    #[test]
    fn db_connection_hold_fmt_records_under_the_formatted_key() {
        let collector = MetricsCollector::new();
        let route = "GET /users/{id}";
        collector.record_db_connection_hold_fmt(format_args!("{route}"), 5);
        collector.record_db_connection_hold("GET /users/{id}", 7);
        let long_route = format!("GET /{}", "a".repeat(300));
        collector.record_db_connection_hold_fmt(format_args!("{long_route}"), 9);

        let snap = collector.snapshot();
        assert!(snap.db_queries.is_empty());
        assert_eq!(snap.db_connection_holds.len(), 2);
        assert_eq!(snap.db_connection_holds["GET /users/{id}"].count, 2);
        assert_eq!(snap.db_connection_holds[long_route.as_str()].count, 1);
    }

    /// The JSON key is `db_connection_holds`. It is absent when no hold is
    /// recorded, the same as `db_queries`.
    #[test]
    fn db_connection_holds_json_key() {
        let collector = MetricsCollector::new();
        let empty = serde_json::to_value(collector.snapshot()).expect("serializes");
        assert!(empty.get("db_connection_holds").is_none(), "{empty}");

        collector.record_db_connection_hold("POST /census", 6_653);
        let json = serde_json::to_value(collector.snapshot()).expect("serializes");
        assert_eq!(json["db_connection_holds"]["POST /census"]["count"], 1);
        assert_eq!(json["db_connection_holds"]["POST /census"]["p50_ms"], 6_653);
        assert!(json.get("db_queries").is_none(), "{json}");
    }

    #[test]
    fn empty_collector_snapshot() {
        let collector = MetricsCollector::new();
        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_total, 0);
        assert_eq!(snap.http.requests_active, 0);
        assert_eq!(snap.http.latency_ms.p50, 0);
    }

    #[test]
    fn percentiles_computed_correctly() {
        let latencies: VecDeque<u64> = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10].into();
        let pcts = compute_percentiles(&latencies);
        assert_eq!(pcts.p50, 6); // sorted[10*50/100] = sorted[5] = 6
        assert_eq!(pcts.p99, 10); // sorted[min(9, 10*99/100)] = sorted[9] = 10
    }

    #[test]
    fn active_connection_tracking() {
        let collector = MetricsCollector::new();
        collector.increment_active();
        collector.increment_active();
        assert_eq!(collector.inner.requests_active.load(Ordering::Relaxed), 2);
        collector.decrement_active();
        assert_eq!(collector.inner.requests_active.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn metrics_layer_records_requests() {
        use axum::Router;
        use axum::body::Body;
        use axum::routing::get;
        use tower::ServiceExt;

        let collector = MetricsCollector::new();
        let app = Router::new()
            .route("/test", get(|| async { "ok" }))
            .layer(MetricsLayer::new(collector.clone()));

        let request = Request::builder()
            .method("GET")
            .uri("/test")
            .body(Body::empty())
            .unwrap();

        let response = app.oneshot(request).await.unwrap();
        assert_eq!(response.status(), axum::http::StatusCode::OK);

        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_total, 1);
        assert_eq!(snap.http.requests_active, 0);
        assert_eq!(snap.http.by_status.s2xx, 1);

        let route_key = "GET /test";
        assert!(snap.http.by_route.contains_key(route_key));
        assert_eq!(snap.http.by_route[route_key].count, 1);
    }

    #[tokio::test]
    async fn metrics_layer_handles_errors() {
        use axum::body::Body;
        use std::task::{Context, Poll};
        use tower::{Service, ServiceExt};

        #[derive(Clone)]
        struct FailingService;

        impl Service<Request<Body>> for FailingService {
            type Response = Response<Body>;
            type Error = std::io::Error;
            type Future = std::future::Ready<Result<Self::Response, Self::Error>>;

            fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
                Poll::Ready(Ok(()))
            }

            fn call(&mut self, _req: Request<Body>) -> Self::Future {
                std::future::ready(Err(std::io::Error::other("boom")))
            }
        }

        let collector = MetricsCollector::new();
        let mut svc = MetricsLayer::new(collector.clone()).layer(FailingService);

        assert_eq!(collector.inner.requests_active.load(Ordering::Relaxed), 0);

        let request = Request::builder()
            .method("GET")
            .uri("/fail")
            .body(Body::empty())
            .unwrap();

        let result = svc.ready().await.unwrap().call(request).await;
        assert!(result.is_err());

        // The error path decrements the active count too.
        assert_eq!(collector.inner.requests_active.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn the_stack_key_is_the_formatted_key() {
        let long = "a".repeat(300);
        let fits_exactly = format!("/{}", "b".repeat(STACK_KEY_LEN - 5));
        let one_over = format!("/{}", "c".repeat(STACK_KEY_LEN - 4));
        let non_ascii = "/caf\u{e9}/\u{4e2d}".repeat(3);
        for (method, route) in [
            ("GET", "/"),
            ("GET", "/users/{id}"),
            ("", ""),
            ("", "/only-route"),
            ("DELETE", ""),
            ("GET", non_ascii.as_str()),
            ("GET", fits_exactly.as_str()),
            ("GET", one_over.as_str()),
            ("GET", long.as_str()),
            (long.as_str(), "/"),
            (long.as_str(), long.as_str()),
        ] {
            let formatted = format!("{method} {route}");
            let mut buf = [0u8; STACK_KEY_LEN];
            let written = compose_route_key(&mut buf, method, route);
            if formatted.len() <= STACK_KEY_LEN {
                assert_eq!(
                    &buf[..written],
                    formatted.as_bytes(),
                    "{method:?} {route:?}"
                );
            } else {
                assert_eq!(written, 0, "a key over the buffer takes the owned path");
            }
        }
        assert_eq!(format!("GET {fits_exactly}").len(), STACK_KEY_LEN);
        assert_eq!(format!("GET {one_over}").len(), STACK_KEY_LEN + 1);
    }

    #[test]
    fn collector_records_request_very_long_route() {
        let collector = MetricsCollector::new();
        let long_route = "a".repeat(1000);

        collector.record("GET", &long_route, 200, 15);

        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_total, 1);

        let key = format!("GET {long_route}");
        let route_snap = snap.http.by_route.get(&key).unwrap();
        assert_eq!(route_snap.count, 1);

        // The second sample takes the existing-entry path.
        collector.record("GET", &long_route, 200, 20);
        let snap2 = collector.snapshot();
        let route_snap2 = snap2.http.by_route.get(&key).unwrap();
        assert_eq!(route_snap2.count, 2);
    }

    // ── request_timeouts_total ─────────────────────────────────────────────

    #[test]
    fn collector_request_timeouts_starts_at_zero() {
        let collector = MetricsCollector::new();
        let snap = collector.snapshot();
        assert_eq!(snap.http.request_timeouts_total, 0);
    }

    #[test]
    fn collector_records_request_timeout() {
        let collector = MetricsCollector::new();
        collector.record_request_timeout();
        collector.record_request_timeout();
        let snap = collector.snapshot();
        assert_eq!(snap.http.request_timeouts_total, 2);
    }

    #[test]
    fn request_timeouts_total_independent_of_regular_requests() {
        let collector = MetricsCollector::new();
        collector.record("GET", "/api", 200, 5);
        collector.record_request_timeout();
        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_total, 1);
        assert_eq!(snap.http.request_timeouts_total, 1);
    }

    // ── db_connections_discarded_total (#3844) ───────────────────────────────

    #[test]
    fn collector_counts_discarded_db_connections() {
        let collector = MetricsCollector::new();
        assert_eq!(collector.snapshot().db_connections_discarded_total, 0);
        collector.record_db_connection_discarded();
        collector.record_db_connection_discarded();
        assert_eq!(collector.snapshot().db_connections_discarded_total, 2);
    }

    // ── requests_shed_total (#1006) ─────────────────────────────────────────

    #[test]
    fn collector_requests_shed_starts_at_zero() {
        let collector = MetricsCollector::new();
        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_shed_total, 0);
    }

    #[test]
    fn collector_records_request_shed() {
        let collector = MetricsCollector::new();
        collector.record_request_shed();
        collector.record_request_shed();
        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_shed_total, 2);
    }

    #[test]
    fn collector_records_tenant_bulkhead_rejections_by_kind() {
        let collector = MetricsCollector::new();
        collector.record_tenant_request_rejection();
        collector.record_tenant_db_rejection();
        collector.record_tenant_db_rejection();
        let admission = collector.snapshot().http.admission;
        assert_eq!(admission.tenant_request_rejections, 1);
        assert_eq!(admission.tenant_db_rejections, 2);
        assert_eq!(
            collector.snapshot().http.requests_shed_total,
            0,
            "a tenant cap is not an admission shed"
        );
    }

    #[test]
    fn requests_shed_total_independent_of_regular_requests() {
        let collector = MetricsCollector::new();
        collector.record("GET", "/api", 200, 5);
        collector.record_request_shed();
        let snap = collector.snapshot();
        assert_eq!(snap.http.requests_total, 1);
        assert_eq!(snap.http.requests_shed_total, 1);
    }

    #[tokio::test]
    async fn a_response_route_names_the_series_when_the_request_had_none() {
        use tower::ServiceExt as _;

        let collector = MetricsCollector::new();
        let service = MetricsLayer::new(collector.clone()).layer(tower::service_fn(
            |_request: http::Request<axum::body::Body>| async {
                let mut response = http::Response::new(axum::body::Body::empty());
                response
                    .extensions_mut()
                    .insert(super::super::access_log::ResponseRoute("/p/x".to_owned()));
                Ok::<_, std::convert::Infallible>(response)
            },
        ));
        let request = http::Request::builder()
            .uri("/p/x")
            .body(axum::body::Body::empty())
            .expect("request");
        service.oneshot(request).await.expect("infallible");
        let routes: Vec<String> = collector
            .duration_series()
            .iter()
            .map(|series| series.route.clone())
            .collect();
        assert_eq!(routes, ["/p/x"]);
    }
}
