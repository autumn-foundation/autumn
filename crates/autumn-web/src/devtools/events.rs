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
    let other_boot = query
        .boot
        .as_deref()
        .is_some_and(|boot| boot != hub.boot.as_str());
    let cursor = if other_boot {
        Seq::ZERO
    } else {
        Seq(query.since_seq.or(last_event_id).unwrap_or(0))
    };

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

    let stream = futures::stream::unfold(
        Stream {
            hub,
            rx,
            pending,
            cursor,
            build_tick,
            build_version: None,
        },
        Stream::next,
    );
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(KEEP_ALIVE))
        .into_response()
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
    async fn next(mut self) -> Option<(Result<sse::Event, Infallible>, Self)> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                if let Some(out) = to_sse(&event) {
                    return Some((Ok(out), self));
                }
                continue;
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
