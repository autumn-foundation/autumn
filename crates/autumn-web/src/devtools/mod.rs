//! The Autumn devtools protocol.
//!
//! A dev-only JSON and SSE feed of each request's server side, for the Chrome
//! devtools extension. With `[dev] devtools = true`, the `dev` profile of a debug build mounts
//! five read-only endpoints under `/_autumn/devtools` and records every
//! request: its route, handler, status, timing, SQL (with the N+1 template),
//! htmx headers and error. The extension joins each record to the browser's
//! own request by `X-Request-Id`. The wire types, the ring buffer, redaction
//! and the localhost guard live in [`autumn_devtools_core`], which the
//! extension shares.
//!
//! | Endpoint | Answers |
//! | --- | --- |
//! | `GET /_autumn/devtools/hello` | who the server is and what it serves |
//! | `GET /_autumn/devtools/requests?since_seq=N` | records after `N` |
//! | `GET /_autumn/devtools/requests/{request_id}` | one full record, with stack frames |
//! | `GET /_autumn/devtools/events` | Server-Sent Events: `boot`, `request`, `error`, `build`, `gap` |
//! | `GET /_autumn/devtools/route?method=GET&pattern=/r/{slug}` | the route's auth and tables, from the architecture graph |
//!
//! # Never outside dev
//!
//! The router and the recorder exist only behind a `DevProof`, and only
//! `DevProof::mint` makes one: it needs the `dev` profile, a build with
//! `debug_assertions`, and `[dev] devtools = true`. A production or release
//! build has no route under `/_autumn/devtools` and no recorder layer.
//!
//! # Who may read
//!
//! Every endpoint runs the guard of [`autumn_devtools_core::guard`]: a local
//! `Host`, the `X-Autumn-Devtools: 1` header, and an `Origin` that is absent,
//! this server, or a browser extension. Anything else gets 403 with no CORS
//! headers, so another website cannot read the feed, and DNS rebinding does
//! not help it.
//!
//! See `docs/guide/devtools.md` and `docs/adr/0055-devtools-protocol.md`.

mod build;
mod events;
mod recorder;
#[cfg(feature = "graph")]
mod route_context;
mod routes;

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use autumn_devtools_core::guard::GuardPolicy;
use autumn_devtools_core::protocol::{
    BootId, Discovery, PROTOCOL_MAJOR, QueryRecord, RequestRecord,
};
use autumn_devtools_core::ring::RingBuffer;
use axum::http::HeaderValue;
use tokio::sync::broadcast;

use crate::config::AutumnConfig;
use crate::state::AppState;

/// The wire types of the protocol, shared with the browser panel.
pub use autumn_devtools_core::protocol;
pub use autumn_devtools_core::protocol::SqlParams;

pub(crate) use recorder::DevtoolsLayer;

/// Where the protocol is mounted.
pub const DEVTOOLS_PATH: &str = protocol::BASE_PATH;

/// How many records a slow stream subscriber may fall behind before it is
/// sent a `gap` and resumed from the buffer.
const BROADCAST_CAPACITY: usize = 256;

/// Every path the protocol mounts, for the route reservation and the route
/// listing.
#[must_use]
pub fn endpoint_paths() -> [String; 5] {
    [
        format!("{DEVTOOLS_PATH}/hello"),
        format!("{DEVTOOLS_PATH}/requests"),
        format!("{DEVTOOLS_PATH}/requests/{{request_id}}"),
        format!("{DEVTOOLS_PATH}/events"),
        format!("{DEVTOOLS_PATH}/route"),
    ]
}

/// The handler names [`endpoint_paths`] list under, in the same order.
pub(crate) const ENDPOINT_HANDLERS: [&str; 5] = [
    "devtools_hello",
    "devtools_requests",
    "devtools_request",
    "devtools_events",
    "devtools_route",
];

/// Whether `config` mounts the protocol. The route reservation and the
/// listing use it, so they agree with [`DevProof::mint`].
#[must_use]
pub(crate) fn is_mounted(config: &AutumnConfig) -> bool {
    cfg!(debug_assertions)
        && config.dev.devtools
        && crate::config::profile_is_dev(config.profile.as_deref())
}

/// Evidence that the protocol may be mounted. Only [`Self::mint`] makes one,
/// and every function that mounts a devtools route or layer takes one.
#[derive(Debug)]
pub(crate) struct DevProof {
    _sealed: (),
}

impl DevProof {
    /// A proof when the profile is `dev`, the build has `debug_assertions`,
    /// and `[dev] devtools = true`. `None` otherwise.
    pub(crate) fn mint(config: &AutumnConfig) -> Option<Self> {
        if !config.dev.devtools || !crate::config::profile_is_dev(config.profile.as_deref()) {
            return None;
        }
        if !cfg!(debug_assertions) {
            tracing::warn!(
                "[dev] devtools = true is ignored in a release build; the devtools protocol \
                 is only served by a debug build in the dev profile"
            );
            return None;
        }
        Some(Self { _sealed: () })
    }
}

/// The router and the recorder layer for one application.
pub(crate) struct Mounted<S> {
    /// The protocol's routes, guarded.
    pub(crate) router: axum::Router<S>,
    /// The recorder, to wrap the whole application.
    pub(crate) layer: DevtoolsLayer,
}

/// Build the protocol for `state`'s application.
pub(crate) fn mount<S>(_proof: DevProof, config: &AutumnConfig, state: &AppState) -> Mounted<S>
where
    S: Clone + Send + Sync + 'static,
{
    let hub = Arc::new(Hub::new(config, state));
    tracing::info!(
        protocol = protocol::PROTOCOL,
        path = DEVTOOLS_PATH,
        boot = %hub.boot,
        "Serving the devtools protocol: open Chrome DevTools → Autumn"
    );
    Mounted {
        router: routes::router(Arc::clone(&hub)),
        layer: DevtoolsLayer::new(hub),
    }
}

/// The SQL statements one request issued, collected by the database layer
/// while the recorder's scope is active.
#[derive(Debug)]
pub(crate) struct QuerySink {
    keep_binds: bool,
    inner: Mutex<SinkInner>,
}

#[derive(Debug, Default)]
struct SinkInner {
    queries: Vec<QueryRecord>,
    dropped: usize,
    total: Duration,
}

impl QuerySink {
    fn new(keep_binds: bool) -> Self {
        Self {
            keep_binds,
            inner: Mutex::new(SinkInner::default()),
        }
    }

    /// Record one statement. Past
    /// [`protocol::MAX_QUERIES_PER_RECORD`] it is counted and timed but not
    /// kept.
    #[cfg_attr(not(feature = "db"), allow(dead_code))]
    pub(crate) fn record(&self, statement: &str, binds: Option<&str>, elapsed: Duration) {
        let mut inner = lock(&self.inner);
        inner.total = inner.total.saturating_add(elapsed);
        if inner.queries.len() >= protocol::MAX_QUERIES_PER_RECORD {
            inner.dropped = inner.dropped.saturating_add(1);
            return;
        }
        inner.queries.push(QueryRecord {
            sql: statement.to_owned(),
            binds: binds
                .filter(|b| self.keep_binds && !b.is_empty())
                .map(str::to_owned),
            duration_ms: elapsed.as_secs_f64() * 1000.0,
            location: None,
        });
    }

    /// A sink for the database layer's tests.
    #[cfg(test)]
    pub(crate) fn for_test(keep_binds: bool) -> Self {
        Self::new(keep_binds)
    }

    /// [`Self::take`] for the database layer's tests.
    #[cfg(test)]
    pub(crate) fn take_for_test(&self) -> (Vec<QueryRecord>, usize, Duration) {
        self.take()
    }

    /// Everything recorded: the kept statements, how many were dropped, and
    /// the time all of them took.
    fn take(&self) -> (Vec<QueryRecord>, usize, Duration) {
        let mut inner = lock(&self.inner);
        (
            std::mem::take(&mut inner.queries),
            inner.dropped,
            inner.total,
        )
    }
}

/// The shared state of one application's protocol.
pub(crate) struct Hub {
    boot: BootId,
    discovery: HeaderValue,
    ring: Mutex<RingBuffer<Arc<RequestRecord>>>,
    tx: broadcast::Sender<Arc<RequestRecord>>,
    policy: GuardPolicy,
    https: bool,
    sql_params: SqlParams,
    filter: crate::log::filter::ParameterFilter,
    n_plus_one_threshold: usize,
    app_name: String,
    /// Paths the recorder does not record: the protocol itself, the inspector,
    /// and the `/__autumn` dev endpoints that live reload polls.
    skip_prefixes: Vec<String>,
    build_state_path: Option<PathBuf>,
    /// Where `/actuator/graph` is served, for the route context's impact link.
    #[cfg_attr(not(feature = "graph"), allow(dead_code))]
    graph_path: String,
    state: AppState,
    /// `(METHOD, pattern)` → handler, built from the architecture graph the
    /// first time a record needs it.
    handlers: OnceLock<HashMap<(String, String), String>>,
}

impl Hub {
    fn new(config: &AutumnConfig, state: &AppState) -> Self {
        let unix_ms = u64::try_from(crate::time::clock_unix_duration(state.clock()).as_millis())
            .unwrap_or(u64::MAX);
        let entropy = state.entropy();
        let random = (u128::from(entropy.next_u64()) << 64) | u128::from(entropy.next_u64());
        let boot = BootId::from_parts(unix_ms, random);
        let discovery = Discovery {
            version: PROTOCOL_MAJOR,
            path: DEVTOOLS_PATH.to_owned(),
            boot: boot.clone(),
        }
        .render();
        // The boot id is Crockford base32 and the path is a constant, so the
        // value is always a valid header.
        let discovery =
            HeaderValue::from_str(&discovery).unwrap_or_else(|_| HeaderValue::from_static("v=1"));
        // The inspector's capacity setting governs both views. A capacity of
        // zero turns the inspector's recording off; devtools still keeps one
        // record so the panel can show the latest request.
        let capacity =
            NonZeroUsize::new(config.dev.inspector_capacity).unwrap_or(NonZeroUsize::MIN);
        let (tx, _) = broadcast::channel(BROADCAST_CAPACITY);
        let mut filter_parameters = config.log.filter_parameters.clone();
        filter_parameters.extend(crate::encryption::registered_encrypted_column_names());
        filter_parameters.extend(crate::confidential::registered_confidential_column_names());
        let build_state_path = crate::middleware::dev::reload_state_path(&crate::config::OsEnv);
        Self {
            boot,
            discovery,
            ring: Mutex::new(RingBuffer::new(capacity)),
            tx,
            policy: GuardPolicy {
                extra_hosts: config.dev.devtools_allowed_hosts.clone(),
                extension_ids: config.dev.devtools_extension_ids.clone(),
            },
            https: config.server.tls.is_some(),
            sql_params: config.dev.devtools_sql_params,
            filter: crate::log::filter::ParameterFilter::new(
                &filter_parameters,
                &config.log.unfilter_parameters,
            ),
            n_plus_one_threshold: config.dev.inspector_n_plus_one_threshold,
            app_name: crate::build_info::app_name(),
            skip_prefixes: vec![
                DEVTOOLS_PATH.to_owned(),
                config.dev.inspector_path.clone(),
                "/__autumn".to_owned(),
            ],
            build_state_path,
            graph_path: format!("{}/graph", config.actuator.prefix.trim_end_matches('/')),
            state: state.clone(),
            handlers: OnceLock::new(),
        }
    }

    /// Whether the recorder leaves `path` out.
    fn skips(&self, path: &str) -> bool {
        self.skip_prefixes.iter().any(|prefix| {
            path.strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    /// Whether the parameter filter scrubs `key`.
    fn is_filtered(&self, key: &str) -> bool {
        self.filter.matches_key(key)
    }

    fn ring(&self) -> MutexGuard<'_, RingBuffer<Arc<RequestRecord>>> {
        lock(&self.ring)
    }

    /// Store a record under the next sequence number and tell every stream.
    ///
    /// The send happens under the ring's lock, so the channel carries records
    /// in sequence order even when requests finish on several threads at
    /// once. A stream drops a record numbered at or below its cursor, so an
    /// out-of-order send would lose one silently (I6). `send` never waits.
    fn publish(&self, build: impl FnOnce(protocol::Seq) -> RequestRecord) {
        let mut ring = self.ring();
        let pushed = ring
            .push_with(|seq| Arc::new(build(seq)))
            .ok()
            .and_then(|seq| ring.get(seq).cloned());
        if let Some(record) = pushed {
            // No subscriber is not an error: the panel may be closed.
            let _ = self.tx.send(record);
            drop(ring);
        } else {
            drop(ring);
            tracing::warn!("devtools sequence numbers are exhausted; request not recorded");
        }
    }

    /// The handler for a route, when the architecture graph names it.
    fn handler_for(&self, method: &str, pattern: &str) -> Option<String> {
        #[cfg(feature = "graph")]
        {
            let index = if let Some(index) = self.handlers.get() {
                index
            } else {
                // Built only once a graph is installed, so a request served
                // before the install does not freeze an empty index.
                let graph = crate::graph::served(&self.state)?;
                self.handlers
                    .get_or_init(|| route_context::handler_index(&graph))
            };
            index
                .get(&(method.to_ascii_uppercase(), pattern.to_owned()))
                .cloned()
        }
        #[cfg(not(feature = "graph"))]
        {
            let _ = (method, pattern, &self.handlers, &self.state);
            None
        }
    }

    /// Whether `/route` can answer.
    fn serves_routes(&self) -> bool {
        #[cfg(feature = "graph")]
        {
            crate::graph::served(&self.state).is_some()
        }
        #[cfg(not(feature = "graph"))]
        {
            false
        }
    }
}

/// Lock a mutex, recovering the data if a panicking thread poisoned it. The
/// data here is a buffer of finished records, which a panic cannot leave
/// half-written.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(profile: &str, devtools: bool) -> AutumnConfig {
        let mut config = AutumnConfig {
            profile: Some(profile.to_owned()),
            ..AutumnConfig::default()
        };
        config.dev.devtools = devtools;
        config
    }

    #[test]
    fn a_proof_needs_the_dev_profile_and_the_setting() {
        assert!(DevProof::mint(&config("dev", true)).is_some());
        assert!(DevProof::mint(&config("development", true)).is_some());
        assert!(DevProof::mint(&config("dev", false)).is_none());
        assert!(DevProof::mint(&config("prod", true)).is_none());
        assert!(DevProof::mint(&config("test", true)).is_none());
        let mut unset = config("dev", true);
        unset.profile = None;
        assert!(DevProof::mint(&unset).is_none());
        assert!(is_mounted(&config("dev", true)));
        assert!(!is_mounted(&config("prod", true)));
    }

    #[test]
    fn the_route_listing_and_reservation_follow_the_mount() {
        let listed = |config: &AutumnConfig| {
            let mut infos = Vec::new();
            crate::route_listing::append_framework_routes(&mut infos, config);
            infos
                .into_iter()
                .filter(|info| info.path.starts_with(DEVTOOLS_PATH))
                .map(|info| (info.path, info.handler))
                .collect::<Vec<_>>()
        };
        let mounted = listed(&config("dev", true));
        assert_eq!(mounted.len(), 5);
        assert!(mounted.contains(&(
            format!("{DEVTOOLS_PATH}/requests/{{request_id}}"),
            "devtools_request".to_owned()
        )));
        assert!(listed(&config("prod", true)).is_empty());
        assert!(listed(&config("dev", false)).is_empty());
    }

    #[test]
    fn the_recorder_skips_the_protocol_the_inspector_and_live_reload() {
        let hub = Hub::new(&config("dev", true), &AppState::for_test());
        for path in [
            "/_autumn/devtools",
            "/_autumn/devtools/events",
            "/_autumn/inspect",
            "/_autumn/inspect/requests/3",
            "/__autumn/live-reload",
        ] {
            assert!(hub.skips(path), "{path}");
        }
        for path in ["/", "/_autumn/devtoolsx", "/_autumn/inspector", "/posts"] {
            assert!(!hub.skips(path), "{path}");
        }
    }

    #[test]
    fn the_sink_keeps_500_statements_and_counts_the_rest() {
        let sink = QuerySink::new(false);
        for _ in 0..protocol::MAX_QUERIES_PER_RECORD + 3 {
            sink.record("SELECT 1", Some("[1]"), Duration::from_millis(1));
        }
        let (queries, dropped, total) = sink.take();
        assert_eq!(queries.len(), protocol::MAX_QUERIES_PER_RECORD);
        assert_eq!(dropped, 3);
        assert_eq!(total, Duration::from_millis(503));
        assert!(queries.iter().all(|q| q.binds.is_none()), "binds hidden");

        let showing = QuerySink::new(true);
        showing.record("SELECT $1", Some("[7]"), Duration::ZERO);
        showing.record("BEGIN", Some(""), Duration::ZERO);
        let (queries, _, _) = showing.take();
        assert_eq!(queries[0].binds.as_deref(), Some("[7]"));
        assert_eq!(queries[1].binds, None, "an empty bind list is not shown");
    }

    #[test]
    fn publish_numbers_records_and_reaches_subscribers() {
        let hub = Hub::new(&config("dev", true), &AppState::for_test());
        let mut rx = hub.tx.subscribe();
        hub.publish(|seq| record(&hub, seq));
        hub.publish(|seq| record(&hub, seq));
        assert_eq!(hub.ring().newest_seq(), Some(protocol::Seq(2)));
        let first = rx.try_recv().expect("first");
        assert_eq!(first.summary.seq, protocol::Seq(1));
    }

    /// Concurrent publishers still put records on the channel in sequence
    /// order, because each sends under the ring's lock.
    #[test]
    fn concurrent_publishers_broadcast_in_sequence_order() {
        let hub = Arc::new(Hub::new(&config("dev", true), &AppState::for_test()));
        let mut rx = hub.tx.subscribe();
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let hub = Arc::clone(&hub);
                std::thread::spawn(move || {
                    for _ in 0..20 {
                        hub.publish(|seq| record(&hub, seq));
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().expect("publisher");
        }
        let mut seen = Vec::new();
        while let Ok(record) = rx.try_recv() {
            seen.push(record.summary.seq.0);
        }
        assert_eq!(seen, (1..=160).collect::<Vec<u64>>());
    }

    /// A bind value that contains diesel's marker text stays out of the
    /// statement, so hidden bind values are not published through `sql`.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn a_bind_value_holding_the_marker_does_not_leak_when_hidden() {
        let sink = Arc::new(QuerySink::new(false));
        crate::db::REQUEST_DEVTOOLS_CAPTURE
            .scope(Arc::clone(&sink), async {
                crate::db::record_request_db_query(
                    Duration::from_millis(1),
                    Some(r#"SELECT $1 -- binds: ["my-secret -- binds: x"]"#),
                );
            })
            .await;
        let (queries, _, _) = sink.take();
        assert_eq!(queries[0].sql, "SELECT $1");
        assert_eq!(queries[0].binds, None);
        assert!(!format!("{queries:?}").contains("my-secret"));
    }

    fn record(hub: &Hub, seq: protocol::Seq) -> RequestRecord {
        RequestRecord {
            summary: protocol::RequestSummary {
                id: protocol::RequestId(format!("r{seq}")),
                boot: hub.boot.clone(),
                seq,
                method: "GET".to_owned(),
                path: "/".to_owned(),
                route: None,
                handler: None,
                status: 200,
                total_ms: 1.0,
                db_ms: 0.0,
                query_count: 0,
                n_plus_one: None,
                is_htmx: false,
                error_message: None,
                recorded_at_ms: 0,
            },
            queries: Vec::new(),
            queries_dropped: 0,
            htmx: None,
            error: None,
            content_type: None,
        }
    }

    /// The database layer's fourth lane writes into the recorder's sink and
    /// splits diesel's bind annotation off the statement.
    #[cfg(feature = "db")]
    #[tokio::test]
    async fn the_db_lane_feeds_the_sink() {
        let sink = Arc::new(QuerySink::new(true));
        crate::db::REQUEST_DEVTOOLS_CAPTURE
            .scope(Arc::clone(&sink), async {
                crate::db::record_request_db_query(
                    Duration::from_millis(4),
                    Some("SELECT * FROM users WHERE id = $1 -- binds: [7]"),
                );
            })
            .await;
        let (queries, dropped, total) = sink.take();
        assert_eq!(dropped, 0);
        assert_eq!(total, Duration::from_millis(4));
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].sql, "SELECT * FROM users WHERE id = $1");
        assert_eq!(queries[0].binds.as_deref(), Some("[7]"));
    }
}
