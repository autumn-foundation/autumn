//! The Prometheus text endpoint and its metric writers.

use axum::extract::State;
use axum::response::IntoResponse;

use super::ProvideActuatorState;
use super::metrics_source::MetricsSourceRegistry;
use super::registry::{JobRegistry, JobStatus, QueueStatus};

// ── Prometheus ─────────────────────────────────────────────────

/// Render label set `{k="v",...}` or empty string for no labels.
///
/// Writes directly into a pre-allocated `String` to avoid per-pair heap allocations.
pub(super) fn render_labels(labels: &[(String, String)]) -> String {
    if labels.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(64);
    out.push('{');
    for (i, (k, v)) in labels.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(k);
        out.push_str("=\"");
        for c in v.chars() {
            match c {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '"' => out.push_str("\\\""),
                other => out.push(other),
            }
        }
        out.push('"');
    }
    out.push('}');
    out
}

/// The family reporting how many label sets each app metric lost to its
/// cardinality cap; emitted by `write_app_metrics` when any were dropped.
pub const SERIES_DROPPED_FAMILY: &str = "autumn_metrics_series_dropped_total";

/// Redis dead letters removed to obey `jobs.redis.dead_letter_limit`.
pub const DEAD_LETTER_TRIMMED_FAMILY: &str = "autumn_jobs_dead_letter_trimmed_total";

/// Time a `Db` checkout waits for a pool connection (issue #3064).
pub const DB_POOL_WAIT_FAMILY: &str = "autumn_db_pool_wait_seconds";

/// HTTP request latency histogram (issue #3064).
pub const HTTP_DURATION_FAMILY: &str = "autumn_http_request_duration_seconds";

/// Deprecated latency summary. It keeps the p50/p95/p99 quantile lines that
/// `autumn_http_request_duration_seconds` carried before it became a histogram.
pub const HTTP_DURATION_QUANTILES_FAMILY: &str = "autumn_http_request_duration_quantiles_seconds";

/// Slow calls per circuit breaker (issue #3060).
pub const BREAKER_SLOW_CALLS_FAMILY: &str = "autumn_circuit_breaker_slow_calls_total";

/// The slow-call ratio in each circuit breaker's window (issue #3060).
pub const BREAKER_SLOW_CALL_RATIO_FAMILY: &str = "autumn_circuit_breaker_slow_call_ratio";

/// Every metric family name the framework itself emits on `/actuator/prometheus`.
///
/// Two callers share this list: `prometheus_endpoint` seeds its
/// `emitted_families` set with it so a plugin [`MetricsSource`] cannot shadow a
/// built-in family, and [`crate::metrics`] refuses to register an app metric
/// under any of these names.
pub const BUILTIN_METRIC_FAMILY_NAMES: [&str; 47] = [
    "autumn_http_requests_total",
    "autumn_http_requests_active",
    "autumn_http_responses_total",
    // A histogram owns its `_bucket`/`_sum`/`_count` names and a summary owns `_sum`/`_count`, even
    // when only quantile lines are written. A second family under a derived name duplicates
    // `# HELP`, and Prometheus then rejects the whole scrape.
    HTTP_DURATION_FAMILY,
    "autumn_http_request_duration_seconds_bucket",
    "autumn_http_request_duration_seconds_sum",
    "autumn_http_request_duration_seconds_count",
    HTTP_DURATION_QUANTILES_FAMILY,
    "autumn_http_request_duration_quantiles_seconds_sum",
    "autumn_http_request_duration_quantiles_seconds_count",
    "autumn_shutdown_aborted_requests_total",
    "autumn_request_timeouts_total",
    "autumn_read_your_writes_pins_total",
    "autumn_db_connections_discarded_total",
    "autumn_requests_shed_total",
    "autumn_admission_limit",
    "autumn_admission_shed_total",
    "autumn_tenant_bulkhead_rejections_total",
    "autumn_http_route_requests_total",
    "autumn_metrics_source_errors_total",
    SERIES_DROPPED_FAMILY,
    "autumn_cache_read_through_hits_total",
    "autumn_cache_read_through_misses_total",
    "autumn_cache_read_through_coalesced_waits_total",
    "autumn_cache_read_through_fills_total",
    "autumn_cache_read_through_fill_failures_total",
    "autumn_cache_read_through_stale_serves_total",
    "autumn_cache_fill_lock_acquires_total",
    "autumn_cache_fill_lock_contended_total",
    "autumn_cache_read_through_stale_if_error_serves_total",
    "autumn_cache_invalidation_failures_total",
    DEAD_LETTER_TRIMMED_FAMILY,
    "autumn_jobs_queue_depth",
    "autumn_jobs_oldest_age_seconds",
    "autumn_jobs_dead_letter_total",
    "autumn_db_pool_max_size",
    "autumn_db_pool_size",
    "autumn_db_pool_available",
    "autumn_db_pool_waiting",
    DB_POOL_WAIT_FAMILY,
    "autumn_db_pool_wait_seconds_bucket",
    "autumn_db_pool_wait_seconds_sum",
    "autumn_db_pool_wait_seconds_count",
    BREAKER_SLOW_CALLS_FAMILY,
    BREAKER_SLOW_CALL_RATIO_FAMILY,
    crate::shadow::COMPARISONS_METRIC,
    crate::shadow::DIVERGENCES_METRIC,
];

/// Returns true if `s` is a valid Prometheus metric name (`[a-zA-Z_:][a-zA-Z0-9_:]*`).
///
/// Read by byte: the grammar is ASCII, and every byte of a character outside
/// ASCII is `0x80` or more, which the grammar does not hold.
pub fn is_valid_metric_name(s: &str) -> bool {
    let mut it = s.bytes();
    matches!(it.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_' || b == b':')
        && it.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b':')
}

/// Returns true if `s` is a valid Prometheus label name (`[a-zA-Z_][a-zA-Z0-9_]*`).
///
/// Read by byte, as [`is_valid_metric_name`] is. An app metric checks each
/// label name on each `with_label`.
pub fn is_valid_label_name(s: &str) -> bool {
    let mut it = s.bytes();
    matches!(it.next(), Some(b) if b.is_ascii_alphabetic() || b == b'_')
        && it.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Escape a Prometheus label value (backslash, newline, and double-quote).
pub(super) fn escape_prometheus_label_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '"' => out.push_str("\\\""),
            other => out.push(other),
        }
    }
    out
}

/// Escape a Prometheus HELP string (backslash and newline only).
pub(super) fn escape_help_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            other => out.push(other),
        }
    }
    out
}

/// Format a sample value per Prometheus text format (handles ±Inf and NaN).
pub(super) fn format_sample_value(v: f64) -> String {
    if v == f64::INFINITY {
        "+Inf".to_string()
    } else if v == f64::NEG_INFINITY {
        "-Inf".to_string()
    } else if v.is_nan() {
        "NaN".to_string()
    } else {
        v.to_string()
    }
}

/// Append all plugin-contributed metric families (and their error counters) to `out`.
///
/// `emitted_families` must be pre-seeded with the names of every built-in
/// metric family already written to `out`; families whose names collide are
/// skipped with a warning so no duplicate `# HELP`/`# TYPE` blocks are emitted.
pub(super) fn render_plugin_sources(
    registry: &MetricsSourceRegistry,
    out: &mut String,
    emitted_families: &mut std::collections::HashSet<String>,
) {
    use std::fmt::Write;

    let all_sources = registry.collect_all();
    for (_source_name, families) in &all_sources {
        for family in families {
            if !is_valid_metric_name(&family.name) {
                tracing::warn!(name = %family.name, "MetricsSource returned invalid metric name; skipping family");
                continue;
            }
            if !emitted_families.insert(family.name.clone()) {
                tracing::warn!(name = %family.name, "MetricsSource returned duplicate metric family name; skipping family");
                continue;
            }
            let _ = writeln!(
                out,
                "# HELP {} {}",
                family.name,
                escape_help_text(&family.help)
            );
            let _ = writeln!(out, "# TYPE {} {}", family.name, family.kind.as_str());
            let mut emitted_series: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            for sample in &family.samples {
                let mut bad_key = false;
                let mut seen_keys = std::collections::HashSet::new();
                let mut valid_labels: Vec<(String, String)> = Vec::new();
                for (k, v) in &sample.labels {
                    if !is_valid_label_name(k) {
                        tracing::warn!(
                            label_name = %k,
                            metric = %family.name,
                            "MetricsSource returned invalid label name; skipping sample"
                        );
                        bad_key = true;
                        break;
                    }
                    if !seen_keys.insert(k.as_str()) {
                        tracing::warn!(label_name = %k, "MetricsSource returned duplicate label name; dropping duplicate");
                        continue;
                    }
                    valid_labels.push((k.clone(), v.clone()));
                }
                if bad_key {
                    continue;
                }
                // Sort by key so {a="1",b="2"} and {b="2",a="1"} produce the
                // same canonical string and are treated as one series.
                valid_labels.sort_by(|(a, _), (b, _)| a.cmp(b));
                let labels = render_labels(&valid_labels);
                if !emitted_series.insert(labels.clone()) {
                    tracing::warn!(
                        metric = %family.name,
                        labels = %labels,
                        "MetricsSource returned duplicate series; skipping sample"
                    );
                    continue;
                }
                let _ = writeln!(
                    out,
                    "{}{} {}",
                    family.name,
                    labels,
                    format_sample_value(sample.value)
                );
            }
        }
    }

    let error_counts = registry.error_counts();
    if !error_counts.is_empty() {
        out.push_str(
            "# HELP autumn_metrics_source_errors_total \
             Number of scrape errors (panics) per plugin metrics source\n",
        );
        out.push_str("# TYPE autumn_metrics_source_errors_total counter\n");
        let mut names: Vec<&String> = error_counts.keys().collect();
        names.sort();
        for name in names {
            let label = render_labels(&[("source".to_string(), name.clone())]);
            let _ = writeln!(
                out,
                "autumn_metrics_source_errors_total{} {}",
                label, error_counts[name]
            );
        }
    }
}

/// Write `autumn_requests_shed_total`, `autumn_admission_limit` and
/// `autumn_admission_shed_total` (#3068).
pub(super) fn write_admission_metrics(
    out: &mut String,
    labels: &str,
    http: &crate::middleware::metrics::HttpMetrics,
) {
    use std::fmt::Write as _;

    out.push_str(
        "# HELP autumn_requests_shed_total \
         HTTP requests rejected by admission control because the in-flight count was at its limit\n",
    );
    out.push_str("# TYPE autumn_requests_shed_total counter\n");
    let _ = writeln!(
        out,
        "autumn_requests_shed_total{{{labels}}} {}",
        http.requests_shed_total
    );

    let admission = &http.admission;
    out.push_str(
        "# HELP autumn_admission_limit Current admission-control concurrency limit (0 = no limit)\n",
    );
    out.push_str("# TYPE autumn_admission_limit gauge\n");
    let _ = writeln!(
        out,
        "autumn_admission_limit{{{labels}}} {}",
        admission.limit
    );
    out.push_str(
        "# HELP autumn_admission_shed_total HTTP requests rejected by admission control, by criticality\n",
    );
    out.push_str("# TYPE autumn_admission_shed_total counter\n");
    for (criticality, count) in [
        ("critical", admission.shed_critical),
        ("default", admission.shed_default),
        ("sheddable", admission.shed_sheddable),
    ] {
        let _ = writeln!(
            out,
            "autumn_admission_shed_total{{{labels},criticality=\"{criticality}\"}} {count}"
        );
    }
    out.push_str(
        "# HELP autumn_tenant_bulkhead_rejections_total \
         Work rejected by a per-tenant bulkhead, by kind\n",
    );
    out.push_str("# TYPE autumn_tenant_bulkhead_rejections_total counter\n");
    for (kind, count) in [
        ("request", admission.tenant_request_rejections),
        ("db", admission.tenant_db_rejections),
    ] {
        let _ = writeln!(
            out,
            "autumn_tenant_bulkhead_rejections_total{{{labels},kind=\"{kind}\"}} {count}"
        );
    }
}

/// Render the built-in `autumn_http_*` metric families into `out`, tagged with
/// the replica's deploy `version` label so canary and stable cohorts can be
/// compared by a controller scraping both.
pub(super) fn write_builtin_http_metrics(
    out: &mut String,
    labels: &str,
    snapshot: &crate::middleware::metrics::MetricsSnapshot,
    duration_series: &[crate::middleware::metrics::DurationSeries],
) {
    use std::fmt::Write;

    out.push_str("# HELP autumn_http_requests_total Total number of HTTP requests\n");
    out.push_str("# TYPE autumn_http_requests_total counter\n");
    let _ = writeln!(
        out,
        "autumn_http_requests_total{{{labels}}} {}",
        snapshot.http.requests_total
    );

    out.push_str("# HELP autumn_http_requests_active Currently active HTTP requests\n");
    out.push_str("# TYPE autumn_http_requests_active gauge\n");
    let _ = writeln!(
        out,
        "autumn_http_requests_active{{{labels}}} {}",
        snapshot.http.requests_active
    );

    out.push_str("# HELP autumn_http_responses_total HTTP responses by status code\n");
    out.push_str("# TYPE autumn_http_responses_total counter\n");
    for (status, count) in [
        ("2xx", snapshot.http.by_status.s2xx),
        ("3xx", snapshot.http.by_status.s3xx),
        ("4xx", snapshot.http.by_status.s4xx),
        ("5xx", snapshot.http.by_status.s5xx),
    ] {
        let _ = writeln!(
            out,
            "autumn_http_responses_total{{{labels},status=\"{status}\"}} {count}"
        );
    }

    write_http_duration_histogram(out, labels, duration_series);

    write_http_duration_quantiles(out, labels, snapshot);

    out.push_str(
        "# HELP autumn_shutdown_aborted_requests_total \
         HTTP requests forcibly dropped when the graceful-shutdown drain deadline expired\n",
    );
    out.push_str("# TYPE autumn_shutdown_aborted_requests_total counter\n");
    let _ = writeln!(
        out,
        "autumn_shutdown_aborted_requests_total{{{labels}}} {}",
        snapshot.http.shutdown_aborted_requests_total
    );

    out.push_str(
        "# HELP autumn_request_timeouts_total \
         HTTP requests that exceeded the configured per-request timeout\n",
    );
    out.push_str("# TYPE autumn_request_timeouts_total counter\n");
    let _ = writeln!(
        out,
        "autumn_request_timeouts_total{{{labels}}} {}",
        snapshot.http.request_timeouts_total
    );

    out.push_str(
        "# HELP autumn_read_your_writes_pins_total \
         Replica reads redirected to the primary by the read-your-own-writes pin\n",
    );
    out.push_str("# TYPE autumn_read_your_writes_pins_total counter\n");
    let _ = writeln!(
        out,
        "autumn_read_your_writes_pins_total{{{labels}}} {}",
        snapshot.read_your_writes_pins_total
    );

    out.push_str(
        "# HELP autumn_db_connections_discarded_total \
         Database connections closed, not returned to the pool, because they dropped inside a transaction\n",
    );
    out.push_str("# TYPE autumn_db_connections_discarded_total counter\n");
    let _ = writeln!(
        out,
        "autumn_db_connections_discarded_total{{{labels}}} {}",
        snapshot.db_connections_discarded_total
    );

    write_admission_metrics(out, labels, &snapshot.http);
    if !snapshot.http.by_route.is_empty() {
        out.push_str("# HELP autumn_http_route_requests_total HTTP requests by route and method\n");
        out.push_str("# TYPE autumn_http_route_requests_total counter\n");
        let mut route_keys: Vec<&String> = snapshot.http.by_route.keys().collect();
        route_keys.sort();
        for route_key in route_keys {
            let metrics = &snapshot.http.by_route[route_key];
            // route_key is formatted as "METHOD /path"
            if let Some((method, path)) = route_key.split_once(' ') {
                let _ = writeln!(
                    out,
                    "autumn_http_route_requests_total{{{labels},method=\"{method}\",route=\"{path}\"}} {}",
                    metrics.count
                );
            }
        }
    }
}

/// Render the deprecated global p50/p95/p99 summary (issue #3064). You cannot
/// add summaries from different replicas. Use the histogram instead.
pub(super) fn write_http_duration_quantiles(
    out: &mut String,
    labels: &str,
    snapshot: &crate::middleware::metrics::MetricsSnapshot,
) {
    use std::fmt::Write;

    let name = HTTP_DURATION_QUANTILES_FAMILY;
    let _ = writeln!(
        out,
        "# HELP {name} Deprecated: HTTP request latency quantiles in seconds. \
         Use autumn_http_request_duration_seconds"
    );
    let _ = writeln!(out, "# TYPE {name} summary");
    for (quantile, millis) in [
        ("0.5", snapshot.http.latency_ms.p50),
        ("0.95", snapshot.http.latency_ms.p95),
        ("0.99", snapshot.http.latency_ms.p99),
    ] {
        #[allow(clippy::cast_precision_loss)]
        let seconds = millis as f64 / 1000.0;
        let _ = writeln!(out, "{name}{{{labels},quantile=\"{quantile}\"}} {seconds}");
    }
}

/// Render `autumn_http_request_duration_seconds` as a histogram (issue #3064).
///
/// Labels: `version`, `method`, `route`, `status_class`. Every label has a
/// bounded value set. `route` is the matched route pattern, or `_unmatched`.
/// `method` is a standard method, or `_other`.
pub(super) fn write_http_duration_histogram(
    out: &mut String,
    labels: &str,
    series: &[crate::middleware::metrics::DurationSeries],
) {
    use std::fmt::Write;

    let name = HTTP_DURATION_FAMILY;
    let _ = writeln!(out, "# HELP {name} HTTP request latency in seconds");
    let _ = writeln!(out, "# TYPE {name} histogram");
    for entry in series {
        let labels = format!(
            "{labels},method=\"{}\",route=\"{}\",status_class=\"{}\"",
            escape_prometheus_label_value(&entry.method),
            escape_prometheus_label_value(&entry.route),
            entry.status_class,
        );
        write_histogram_samples(out, name, &labels, &entry.histogram);
    }
}

/// Write the `_bucket`, `_sum` and `_count` lines of one histogram series.
/// `labels` is the rendered label list without braces.
pub(super) fn write_histogram_samples(
    out: &mut String,
    name: &str,
    labels: &str,
    histogram: &crate::middleware::metrics::HistogramSnapshot,
) {
    use std::fmt::Write;

    let separator = if labels.is_empty() { "" } else { "," };
    for (le, count) in crate::middleware::metrics::BUCKET_LABELS
        .iter()
        .zip(histogram.cumulative)
    {
        let _ = writeln!(
            out,
            "{name}_bucket{{{labels}{separator}le=\"{le}\"}} {count}"
        );
    }
    let _ = writeln!(
        out,
        "{name}_sum{{{labels}}} {}",
        format_sample_value(histogram.sum_seconds)
    );
    let _ = writeln!(out, "{name}_count{{{labels}}} {}", histogram.count());
}

/// Render the built-in `autumn_cache_*` read-through stampede-protection
/// counters into `out`, tagged with the replica's deploy `version` label.
/// These counters are process-wide (the read-through API works standalone
/// without app state), unlike the HTTP metrics which come from per-app state.
pub(super) fn write_builtin_cache_metrics(
    out: &mut String,
    labels: &str,
    snapshot: &crate::cache::ReadThroughMetricsSnapshot,
) {
    use std::fmt::Write;

    for (name, help, value) in [
        (
            "autumn_cache_read_through_hits_total",
            "Read-through cache reads served from a fresh cached value",
            snapshot.hits,
        ),
        (
            "autumn_cache_read_through_misses_total",
            "Read-through cache reads that found no fresh cached value",
            snapshot.misses,
        ),
        (
            "autumn_cache_read_through_coalesced_waits_total",
            "Read-through callers that awaited a concurrent in-process fill instead of \
             computing their own (single-flight coalescing)",
            snapshot.coalesced_waits,
        ),
        (
            "autumn_cache_read_through_fills_total",
            "Read-through fill closures that completed successfully",
            snapshot.fills,
        ),
        (
            "autumn_cache_read_through_fill_failures_total",
            "Read-through fill closures that returned an error",
            snapshot.fill_failures,
        ),
        (
            "autumn_cache_read_through_stale_serves_total",
            "Stale-while-revalidate reads that served a stale value while a background \
             refresh ran",
            snapshot.stale_serves,
        ),
        (
            "autumn_cache_fill_lock_acquires_total",
            "Distributed cache fill locks acquired by this process",
            snapshot.fill_lock_acquires,
        ),
        (
            "autumn_cache_fill_lock_contended_total",
            "Distributed cache fill lock attempts that found the lock held by another replica",
            snapshot.fill_lock_contended,
        ),
        (
            "autumn_cache_read_through_stale_if_error_serves_total",
            "Read-through fills that failed and served the last value instead (stale-if-error)",
            crate::cache::read_through_metrics().stale_if_error_serves(),
        ),
        (
            "autumn_cache_invalidation_failures_total",
            "Cache invalidations that failed after all retries; stale data can be served",
            crate::cache::invalidation_failures_total(),
        ),
    ] {
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} counter");
        let _ = writeln!(out, "{name}{{{labels}}} {value}");
    }
}

/// Render the built-in job families into `out` (issues #3055, #3064).
///
/// Every family is always present, so an alert on `increase()` sees a `0`
/// sample before the first event. The `queue` and `job` label values come from
/// registered jobs and surveyed queues, so the label set is bounded.
pub(super) fn write_builtin_job_metrics(out: &mut String, labels: &str, registry: &JobRegistry) {
    use std::fmt::Write;

    let name = DEAD_LETTER_TRIMMED_FAMILY;
    let _ = writeln!(
        out,
        "# HELP {name} Redis dead letters removed to obey jobs.redis.dead_letter_limit"
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    let _ = writeln!(
        out,
        "{name}{{{labels}}} {}",
        registry.dead_letter_trimmed_total()
    );

    let mut queues: Vec<(String, QueueStatus)> = registry.queue_snapshot().into_iter().collect();
    queues.sort_by(|a, b| a.0.cmp(&b.0));
    let _ = writeln!(
        out,
        "# HELP autumn_jobs_queue_depth Jobs ready to run and waiting on each queue"
    );
    let _ = writeln!(out, "# TYPE autumn_jobs_queue_depth gauge");
    for (queue, status) in &queues {
        let queue = escape_prometheus_label_value(queue);
        let _ = writeln!(
            out,
            "autumn_jobs_queue_depth{{{labels},queue=\"{queue}\"}} {}",
            status.depth
        );
    }
    let _ = writeln!(
        out,
        "# HELP autumn_jobs_oldest_age_seconds Age of the oldest ready job on each queue"
    );
    let _ = writeln!(out, "# TYPE autumn_jobs_oldest_age_seconds gauge");
    for (queue, status) in &queues {
        let queue = escape_prometheus_label_value(queue);
        #[allow(clippy::cast_precision_loss, reason = "Prometheus samples are f64")]
        let seconds = status.oldest_waiting_age_ms as f64 / 1000.0;
        let _ = writeln!(
            out,
            "autumn_jobs_oldest_age_seconds{{{labels},queue=\"{queue}\"}} {}",
            format_sample_value(seconds)
        );
    }

    let mut jobs: Vec<(String, JobStatus)> = registry.snapshot().into_iter().collect();
    jobs.sort_by(|a, b| a.0.cmp(&b.0));
    let _ = writeln!(
        out,
        "# HELP autumn_jobs_dead_letter_total Job executions moved to the dead-letter queue"
    );
    let _ = writeln!(out, "# TYPE autumn_jobs_dead_letter_total counter");
    for (job, status) in &jobs {
        let job = escape_prometheus_label_value(job);
        let _ = writeln!(
            out,
            "autumn_jobs_dead_letter_total{{{labels},job=\"{job}\"}} {}",
            status.dead_letters
        );
    }
}

/// A pool gauge: metric name, help text, and the `Status` field it reads.
#[cfg(feature = "db")]
pub(super) type PoolGauge = (&'static str, &'static str, fn(&deadpool::Status) -> usize);

/// Render the database pool families into `out` (issue #3064).
///
/// The wait histogram is always present. The gauges are present when the app
/// has a pool. The `pool` label is `primary` or `replica`, or
/// `shard:<name>:primary` and `shard:<name>:replica` for a sharded app.
pub(super) fn write_builtin_db_pool_metrics<S: ProvideActuatorState>(
    out: &mut String,
    labels: &str,
    state: &S,
) {
    use std::fmt::Write;

    let name = DB_POOL_WAIT_FAMILY;
    let _ = writeln!(
        out,
        "# HELP {name} Time a Db checkout took to get a pool connection, connect time included"
    );
    let _ = writeln!(out, "# TYPE {name} histogram");
    write_histogram_samples(out, name, labels, &state.metrics().db_pool_wait());

    #[cfg(feature = "db")]
    {
        let mut pools: Vec<(String, deadpool::Status)> = Vec::new();
        if let Some(pool) = state.pool() {
            pools.push(("primary".to_owned(), pool.status()));
        }
        if let Some(pool) = state.replica_pool() {
            pools.push(("replica".to_owned(), pool.status()));
        }
        if let Some(shards) = state.shards() {
            for shard in shards.iter() {
                pools.push((
                    format!("shard:{}:primary", shard.name()),
                    shard.primary_pool().status(),
                ));
                if let Some(replica) = shard.replica_pool() {
                    pools.push((format!("shard:{}:replica", shard.name()), replica.status()));
                }
            }
        }
        if pools.is_empty() {
            return;
        }
        let gauges: [PoolGauge; 4] = [
            (
                "autumn_db_pool_max_size",
                "Maximum connections in the pool",
                |s| s.max_size,
            ),
            ("autumn_db_pool_size", "Open connections in the pool", |s| {
                s.size
            }),
            (
                "autumn_db_pool_available",
                "Idle connections in the pool",
                |s| s.available,
            ),
            (
                "autumn_db_pool_waiting",
                "Tasks waiting for a pool connection",
                |s| s.waiting,
            ),
        ];
        for (gauge, help, read) in gauges {
            let _ = writeln!(out, "# HELP {gauge} {help}");
            let _ = writeln!(out, "# TYPE {gauge} gauge");
            for (label, status) in &pools {
                let label = escape_prometheus_label_value(label);
                let _ = writeln!(out, "{gauge}{{{labels},pool=\"{label}\"}} {}", read(status));
            }
        }
    }
}

/// Render the per-breaker slow-call families (issue #3060) into `out`.
///
/// The families are absent while there is no breaker. One series for each
/// breaker, sorted by name. Names are escaped: a host name is a breaker name.
pub(super) fn write_builtin_circuit_breaker_metrics(
    out: &mut String,
    labels: &str,
    breakers: &[crate::circuit_breaker::CircuitBreaker],
) {
    use std::fmt::Write;

    if breakers.is_empty() {
        return;
    }
    let mut breakers: Vec<_> = breakers.iter().collect();
    breakers.sort_by(|a, b| a.name().cmp(b.name()));

    let name = BREAKER_SLOW_CALLS_FAMILY;
    let _ = writeln!(
        out,
        "# HELP {name} Calls each circuit breaker counted as slow, cancelled slow calls included"
    );
    let _ = writeln!(out, "# TYPE {name} counter");
    for breaker in &breakers {
        let label = escape_prometheus_label_value(breaker.name());
        let _ = writeln!(
            out,
            "{name}{{{labels},name=\"{label}\"}} {}",
            breaker.slow_calls_total()
        );
    }

    let name = BREAKER_SLOW_CALL_RATIO_FAMILY;
    let _ = writeln!(
        out,
        "# HELP {name} Share of slow calls in each circuit breaker sample window"
    );
    let _ = writeln!(out, "# TYPE {name} gauge");
    for breaker in &breakers {
        let label = escape_prometheus_label_value(breaker.name());
        let _ = writeln!(
            out,
            "{name}{{{labels},name=\"{label}\"}} {}",
            breaker.slow_call_ratio()
        );
    }
}

/// Render the shadow-mirroring families (issue #1653) into `out`.
///
/// Written as built-in families rather than through the [`crate::metrics`]
/// facade because that facade reserves the `autumn_` namespace for exactly
/// these — a framework family registered through it would be silently inert.
///
/// A replica with no mirror writes nothing at all, so the families stay absent
/// from the scrape until an operator turns mirroring on. Route labels are
/// bounded by the registry (see its `MAX_ROUTE_SERIES`), and both label values
/// are escaped defensively: the route can come from an app's own route
/// template.
pub(super) fn write_builtin_shadow_metrics(
    out: &mut String,
    labels: &str,
    snapshot: &crate::shadow::ShadowSnapshot,
) {
    use std::fmt::Write;

    for (name, help, label_name, series) in [
        (
            crate::shadow::COMPARISONS_METRIC,
            "Mirrored requests by route and comparison outcome",
            "outcome",
            &snapshot.comparisons_by_route,
        ),
        (
            crate::shadow::DIVERGENCES_METRIC,
            "Primary/shadow response divergences by route and kind",
            "kind",
            &snapshot.divergences_by_route,
        ),
    ] {
        if series.is_empty() {
            continue;
        }
        let _ = writeln!(out, "# HELP {name} {help}");
        let _ = writeln!(out, "# TYPE {name} counter");
        for entry in series {
            let route = escape_prometheus_label_value(&entry.route);
            let label = escape_prometheus_label_value(&entry.label);
            let _ = writeln!(
                out,
                "{name}{{{labels},route=\"{route}\",{label_name}=\"{label}\"}} {}",
                entry.count
            );
        }
    }
}

/// Render the app-defined [`crate::metrics`] facade instruments into `out`.
///
/// Every family name written here is inserted into `emitted_families` —
/// including a histogram's derived `_bucket`/`_sum`/`_count` families — so a
/// plugin [`MetricsSource`] cannot later shadow one of them.
///
/// Deliberately unlike the built-in families, app metrics carry **no implicit
/// `version` label**: the label set belongs entirely to the call site, so the
/// framework cannot collide with a `version` label an app chose itself.
///
/// An empty snapshot writes zero bytes, keeping the facade invisible in the
/// scrape output until an app actually records something.
pub(super) fn write_app_metrics(
    out: &mut String,
    snapshot: &[crate::metrics::InstrumentSnapshot],
    emitted_families: &mut std::collections::HashSet<String>,
) {
    // Instruments that dropped samples at the cardinality cap, in the
    // snapshot's (name-sorted) order.
    let mut dropped: Vec<(&str, u64)> = Vec::new();

    for instrument in snapshot {
        if !claim_app_family_names(instrument, emitted_families) {
            continue;
        }
        if instrument.dropped_series > 0 {
            dropped.push((&instrument.name, instrument.dropped_series));
        }
        write_app_instrument(out, instrument);
    }

    write_app_dropped_family(out, &dropped);
}

/// Claim every family name `instrument` occupies, returning whether it may be
/// rendered.
///
/// Both rejections are already enforced at registration; they are re-checked
/// here so a scrape can never emit a malformed or duplicated family.
pub(super) fn claim_app_family_names(
    instrument: &crate::metrics::InstrumentSnapshot,
    emitted_families: &mut std::collections::HashSet<String>,
) -> bool {
    if !is_valid_metric_name(&instrument.name) {
        tracing::warn!(name = %instrument.name, "app metric has an invalid metric name; skipping family");
        return false;
    }
    if !emitted_families.insert(instrument.name.clone()) {
        tracing::warn!(name = %instrument.name, "app metric collides with an already-emitted family; skipping family");
        return false;
    }
    if matches!(instrument.kind, crate::metrics::InstrumentKind::Histogram) {
        for suffix in crate::metrics::HISTOGRAM_SUFFIXES {
            emitted_families.insert(format!("{}{suffix}", instrument.name));
        }
    }
    true
}

/// Write one app instrument's `# HELP`/`# TYPE` header and every sample line.
pub(super) fn write_app_instrument(
    out: &mut String,
    instrument: &crate::metrics::InstrumentSnapshot,
) {
    use std::fmt::Write;

    use crate::metrics::InstrumentKind;

    if !instrument.help.is_empty() {
        let _ = writeln!(
            out,
            "# HELP {} {}",
            instrument.name,
            escape_help_text(&instrument.help)
        );
    }
    let kind = match instrument.kind {
        InstrumentKind::Counter => "counter",
        InstrumentKind::Gauge => "gauge",
        InstrumentKind::Histogram => "histogram",
    };
    let _ = writeln!(out, "# TYPE {} {kind}", instrument.name);

    for series in &instrument.series {
        write_app_series(out, &instrument.name, series);
    }
}

/// Write the sample line(s) for a single series of the app metric `name`.
pub(super) fn write_app_series(
    out: &mut String,
    name: &str,
    series: &crate::metrics::SeriesSnapshot,
) {
    use std::fmt::Write;

    use crate::metrics::SeriesValue;

    // `series.labels` is a `BTreeMap`, so this is already sorted by key. The
    // rendered label set is built once per series, not once per output line.
    let labels: Vec<(String, String)> = series
        .labels
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let rendered = render_labels(&labels);

    match series.value {
        SeriesValue::Counter { value } => {
            let _ = writeln!(out, "{name}{rendered} {value}");
        }
        SeriesValue::Gauge { value } => {
            let _ = writeln!(out, "{name}{rendered} {}", format_sample_value(value));
        }
        SeriesValue::Histogram {
            count,
            sum,
            ref buckets,
        } => {
            // Bucket lines share the user labels with `le` appended last, so the prefix (everything
            // before the closing `}`) is rendered once. `rendered` is empty or ends in ASCII `}`,
            // so the slice is on a char boundary. Facade-generated `le` values need no escaping.
            let prefix = rendered
                .strip_suffix('}')
                .map_or_else(|| "{le=\"".to_string(), |inner| format!("{inner},le=\""));
            for (le, cumulative) in buckets {
                let _ = writeln!(out, "{name}_bucket{prefix}{le}\"}} {cumulative}");
            }
            let _ = writeln!(out, "{name}_sum{rendered} {}", format_sample_value(sum));
            let _ = writeln!(out, "{name}_count{rendered} {count}");
        }
    }
}

/// Write the cardinality-cap drop counter, one series per instrument that
/// dropped samples. Writes nothing when `dropped` is empty.
pub(super) fn write_app_dropped_family(out: &mut String, dropped: &[(&str, u64)]) {
    use std::fmt::Write;

    if dropped.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "# HELP {SERIES_DROPPED_FAMILY} \
         App metric samples dropped because the metric had already hit its series cardinality cap"
    );
    let _ = writeln!(out, "# TYPE {SERIES_DROPPED_FAMILY} counter");
    for (name, count) in dropped {
        let labels = render_labels(&[("metric".to_string(), (*name).to_string())]);
        let _ = writeln!(out, "{SERIES_DROPPED_FAMILY}{labels} {count}");
    }
}

/// The labels every framework metric sample carries, without braces:
/// `version="…"`, then `role="…"` for a `[roles.<name>]` preset (#3543). A
/// built-in role adds no label, so its series stay as they were.
pub(super) fn framework_metric_labels(version: &str, role: Option<&crate::config::Role>) -> String {
    let version = escape_prometheus_label_value(version);
    role.filter(|role| role.is_preset()).map_or_else(
        || format!("version=\"{version}\""),
        |role| {
            format!(
                "version=\"{version}\",role=\"{}\"",
                escape_prometheus_label_value(role.name())
            )
        },
    )
}

/// `GET <actuator-prefix>/prometheus` -- export metrics in Prometheus format.
pub async fn prometheus_endpoint<S: ProvideActuatorState + Send + Sync + 'static>(
    State(state): State<S>,
) -> impl IntoResponse {
    let snapshot = state.metrics().snapshot();
    // The deploy-version label lets a canary controller compare cohorts; a preset adds its role
    // label. Escaped in case AUTUMN_DEPLOY_VERSION holds an exotic value.
    let labels = framework_metric_labels(&state.deploy_version(), state.process_role().as_ref());
    let mut out = String::with_capacity(2048);

    write_builtin_http_metrics(
        &mut out,
        &labels,
        &snapshot,
        &state.metrics().duration_series(),
    );
    write_builtin_cache_metrics(
        &mut out,
        &labels,
        &crate::cache::read_through_metrics().snapshot(),
    );
    write_builtin_job_metrics(&mut out, &labels, state.job_registry());
    write_builtin_db_pool_metrics(&mut out, &labels, &state);
    write_builtin_circuit_breaker_metrics(
        &mut out,
        &labels,
        &crate::circuit_breaker::global_registry().all_breakers(),
    );
    if let Some(handle) = state.shadow() {
        write_builtin_shadow_metrics(&mut out, &labels, &handle.snapshot());
    }

    // Name ownership, in precedence order: built-in families first, then the
    // app-metrics facade, then plugin-contributed sources — so neither the
    // facade nor a plugin can shadow or duplicate a name already emitted.
    let mut emitted_families: std::collections::HashSet<String> = BUILTIN_METRIC_FAMILY_NAMES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    write_app_metrics(&mut out, &crate::metrics::snapshot(), &mut emitted_families);
    if let Some(registry) = state.metrics_source_registry() {
        render_plugin_sources(registry, &mut out, &mut emitted_families);
    }

    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        out,
    )
}
