//! `/events`: the live feed, as Server-Sent Events (invariant I6).
//!
//! A stream opens with a `boot` event, replays the held records after the
//! client's cursor (with a `gap` for any it lost), sends the current `build`
//! state when `autumn dev` runs the app, and then follows live records and
//! builds. A `request` event's SSE id is its sequence number, so a client
//! resumes with `Last-Event-ID` (or `?since_seq=`). A cursor from another
//! server run, recognised by `?boot=` or by being ahead of this run, starts
//! over from the first held record.
//!
//! The panel reads the stream with `fetch`, not `EventSource`, because
//! `EventSource` cannot send the guard's marker header.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use autumn_devtools_core::protocol::{BootEvent, ErrorEvent, Event, PROTOCOL, RequestRecord, Seq};
use axum::Extension;
use axum::extract::Query;
use axum::http::HeaderMap;
use axum::response::sse::{self, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use tokio::sync::broadcast::{self, error::RecvError};

use super::{Hub, build};

/// How often the build relay re-reads `autumn dev`'s reload state.
const BUILD_POLL: Duration = Duration::from_millis(500);

/// How often an idle stream sends an SSE comment, so proxies and the panel
/// can tell a quiet stream from a dead one.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

#[derive(Deserialize, Default)]
pub(super) struct EventsQuery {
    #[serde(default)]
    since_seq: Option<u64>,
    #[serde(default)]
    boot: Option<String>,
}

pub(super) async fn events(
    Extension(hub): Extension<Arc<Hub>>,
    headers: HeaderMap,
    query: Result<Query<EventsQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let query = query.map(|Query(q)| q).unwrap_or_default();
    let last_event_id = headers
        .get("last-event-id")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    let cursor = start_cursor(
        &hub,
        query.since_seq.or(last_event_id),
        query.boot.as_deref(),
    );
    let stream = futures::stream::unfold(Stream::open(hub, cursor), Stream::next);
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response()
}

/// Where a new stream starts: after the client's cursor, or from the first
/// held record when the client names another server run.
fn start_cursor(hub: &Hub, after: Option<u64>, boot: Option<&str>) -> Seq {
    if boot.is_some_and(|boot| boot != hub.boot.as_str()) {
        Seq::ZERO
    } else {
        Seq(after.unwrap_or(0))
    }
}

/// Queue the events of every held record after `cursor`, and a gap for the
/// evicted ones. Returns the new cursor.
fn replay(hub: &Hub, cursor: Seq, pending: &mut VecDeque<Event>) -> Seq {
    let ring = hub.ring();
    let cursor = if ring.knows(cursor) {
        cursor
    } else {
        Seq::ZERO
    };
    let resume = ring.since(cursor);
    let gap = resume.gap;
    let records: Vec<Arc<RequestRecord>> = resume
        .items
        .into_iter()
        .map(|(_, record)| Arc::clone(record))
        .collect();
    drop(ring);
    if let Some(gap) = gap {
        pending.push_back(Event::Gap(gap));
    }
    for record in &records {
        push_record(record, pending);
    }
    records.last().map_or(cursor, |record| record.summary.seq)
}

/// A record's events: its error first, then the record. Only the `request`
/// event carries an id, so a client cut off between the two is sent both
/// again.
fn push_record(record: &RequestRecord, pending: &mut VecDeque<Event>) {
    if let Some(error) = &record.error {
        pending.push_back(Event::Error(ErrorEvent {
            id: record.summary.id.clone(),
            seq: record.summary.seq,
            status: error.status,
            message: error.message.clone(),
        }));
    }
    pending.push_back(Event::Request(record.summary.clone()));
}

fn to_sse(event: &Event) -> Option<sse::Event> {
    let data = serde_json::to_string(event).ok()?;
    let mut out = sse::Event::default().event(event.name()).data(data);
    if let Some(id) = event.id() {
        out = out.id(id.to_string());
    }
    Some(out)
}

struct Stream {
    hub: Arc<Hub>,
    rx: broadcast::Receiver<Arc<RequestRecord>>,
    pending: VecDeque<Event>,
    cursor: Seq,
    build_tick: Option<tokio::time::Interval>,
    build_version: Option<u64>,
}

impl Stream {
    /// A stream that opens with `boot`, replays what is held after `cursor`,
    /// and then follows live records and, under `autumn dev`, builds.
    fn open(hub: Arc<Hub>, cursor: Seq) -> Self {
        // Subscribe before reading the buffer, so a record published in between
        // arrives on the channel; the cursor drops the copy the replay already sent.
        let rx = hub.tx.subscribe();
        let mut pending = VecDeque::new();
        pending.push_back(Event::Boot(BootEvent {
            boot: hub.boot.clone(),
            protocol: PROTOCOL.to_owned(),
        }));
        let cursor = replay(&hub, cursor, &mut pending);
        let build_tick = hub.build_state_path.as_ref().map(|_| {
            let mut interval = tokio::time::interval(BUILD_POLL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval
        });
        Self {
            hub,
            rx,
            pending,
            cursor,
            build_tick,
            build_version: None,
        }
    }

    /// The next SSE frame, for `futures::stream::unfold`. An event that
    /// fails to serialize is skipped.
    async fn next(mut self) -> Option<(Result<sse::Event, Infallible>, Self)> {
        loop {
            let event = self.next_event().await?;
            if let Some(out) = to_sse(&event) {
                return Some((Ok(out), self));
            }
        }
    }

    /// The next protocol event: a queued one, or the next live record or
    /// build. `None` once the hub is gone.
    async fn next_event(&mut self) -> Option<Event> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                return Some(event);
            }
            let tick = async {
                match self.build_tick.as_mut() {
                    Some(interval) => {
                        interval.tick().await;
                    }
                    None => std::future::pending::<()>().await,
                }
            };
            tokio::select! {
                received = self.rx.recv() => match received {
                    Ok(record) => {
                        let seq = record.summary.seq;
                        if self.cursor.next() == Some(seq) {
                            self.cursor = seq;
                            push_record(&record, &mut self.pending);
                        } else if seq > self.cursor {
                            // A record between the cursor and this one never
                            // reached this stream. Take it from the buffer,
                            // or report it as a gap, rather than skip it.
                            self.cursor = replay(&self.hub, self.cursor, &mut self.pending);
                        }
                    }
                    Err(RecvError::Lagged(_)) => {
                        // The channel dropped records this client never saw.
                        // The buffer may still hold them; what it does not is
                        // reported as a gap.
                        self.cursor = replay(&self.hub, self.cursor, &mut self.pending);
                    }
                    Err(RecvError::Closed) => return None,
                },
                () = tick => {
                    if let Some(path) = self.hub.build_state_path.as_deref()
                        && let Some(event) = build::read(path).await
                        && self.build_version != Some(event.version)
                    {
                        self.build_version = Some(event.version);
                        self.pending.push_back(Event::Build(event));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AutumnConfig;
    use crate::state::AppState;
    use autumn_devtools_core::protocol::{RequestId, RequestSummary};

    fn hub(capacity: usize) -> Hub {
        let mut config = AutumnConfig {
            profile: Some("dev".to_owned()),
            ..AutumnConfig::default()
        };
        config.dev.devtools = true;
        config.dev.inspector_capacity = capacity;
        Hub::new(&config, &AppState::for_test())
    }

    fn publish(hub: &Hub) {
        hub.publish(|seq| RequestRecord {
            summary: RequestSummary {
                id: RequestId(format!("r{seq}")),
                boot: hub.boot.clone(),
                seq,
                method: "GET".to_owned(),
                path: "/".to_owned(),
                route: None,
                handler: None,
                status: 200,
                total_ms: 0.0,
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
        });
    }

    /// The next event the stream yields, within five seconds.
    async fn next_event(stream: &mut Stream) -> Event {
        tokio::time::timeout(Duration::from_secs(5), stream.next_event())
            .await
            .expect("an event in time")
            .expect("stream open")
    }

    #[test]
    fn another_boot_or_no_cursor_starts_from_the_beginning() {
        let hub = hub(10);
        let own = hub.boot.as_str().to_owned();
        assert_eq!(start_cursor(&hub, Some(7), Some("someone-else")), Seq::ZERO);
        assert_eq!(start_cursor(&hub, Some(7), Some(&own)), Seq(7));
        assert_eq!(start_cursor(&hub, Some(7), None), Seq(7));
        assert_eq!(start_cursor(&hub, None, None), Seq::ZERO);
    }

    /// A subscriber that falls more than the channel's capacity behind is
    /// resumed from the buffer, with a gap for what the buffer no longer has
    /// (I6), and then never sees a record twice.
    #[tokio::test]
    async fn a_lagging_stream_resumes_from_the_buffer_with_a_gap() {
        let hub = Arc::new(hub(100));
        let mut stream = Stream::open(Arc::clone(&hub), Seq::ZERO);
        for _ in 0..(super::super::BROADCAST_CAPACITY + 50) {
            publish(&hub);
        }
        assert!(matches!(next_event(&mut stream).await, Event::Boot(_)));
        let gap = next_event(&mut stream).await;
        let newest = (super::super::BROADCAST_CAPACITY + 50) as u64;
        assert_eq!(
            gap,
            Event::Gap(autumn_devtools_core::protocol::Gap {
                from: Seq(1),
                to: Seq(newest - 100),
            })
        );
        let mut seen = Vec::new();
        while seen.len() < 100 {
            if let Event::Request(summary) = next_event(&mut stream).await {
                seen.push(summary.seq.0);
            }
        }
        assert_eq!(seen, ((newest - 99)..=newest).collect::<Vec<u64>>());
    }

    /// Under `autumn dev`, a stream sends the current build state, then a new
    /// one only when `autumn dev` writes a new version.
    #[tokio::test]
    async fn the_build_relay_sends_each_new_build_version_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("live-reload.json");
        std::fs::write(
            &path,
            r#"{"version":4,"kind":"full","build_error":{"stale":true,"diagnostics":[{"message":"boom"}]}}"#,
        )
        .expect("write state");
        let mut hub = hub(10);
        hub.build_state_path = Some(path.clone());
        let mut stream = Stream::open(Arc::new(hub), Seq::ZERO);

        assert!(matches!(next_event(&mut stream).await, Event::Boot(_)));
        let failed = next_event(&mut stream).await;
        let Event::Build(failed) = failed else {
            panic!("expected a build event, got {failed:?}");
        };
        assert_eq!((failed.version, failed.ok, failed.stale), (4, false, true));
        assert_eq!(failed.diagnostics[0].message, "boom");

        std::fs::write(&path, r#"{"version":5,"kind":"full"}"#).expect("write state");
        let passed = next_event(&mut stream).await;
        let Event::Build(passed) = passed else {
            panic!("expected a build event, got {passed:?}");
        };
        assert_eq!((passed.version, passed.ok), (5, true));
        assert!(passed.diagnostics.is_empty());
    }
}
