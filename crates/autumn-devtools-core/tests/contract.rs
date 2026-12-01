//! The `autumn-devtools/1` wire contract.
//!
//! `tests/fixtures/protocol-v1.json` holds one example of every message. This
//! test fails when the serialized form changes, so a change to the wire format
//! is a deliberate edit of the fixture, reviewed as such. Within major 1 a
//! change may only add fields; a rename or removal needs `PROTOCOL_MAJOR` to
//! go up. The browser panel's tests read the same file.
//!
//! Regenerate the fixture after an intended additive change with:
//!
//! ```sh
//! UPDATE_DEVTOOLS_FIXTURES=1 cargo test -p autumn-devtools-core --test contract
//! ```

use autumn_devtools_core::protocol::{
    AuthPosture, BASE_PATH, BootEvent, BootId, BuildDiagnostic, BuildEvent, Discovery, ErrorEvent,
    ErrorRecord, Event, Frame, Gap, Hello, HtmxRequest, NPlusOne, PROTOCOL, PROTOCOL_MAJOR,
    Problem, QueryRecord, RequestId, RequestRecord, RequestSummary, RequestsPage, RouteContext,
    Seq, SourceLine, SqlParams,
};
use serde_json::{Value, json};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/protocol-v1.json"
);

fn boot() -> BootId {
    BootId::from_parts(1_764_547_200_000, 0x00ab_cdef_0123_4567_89ab)
}

fn summary() -> RequestSummary {
    RequestSummary {
        id: RequestId::from("0f8c2a4e-5b1d-4c3e-9a7f-1d2e3f4a5b6c"),
        boot: boot(),
        seq: Seq(42),
        method: "POST".to_owned(),
        path: "/posts/42/upvote?token=[FILTERED]".to_owned(),
        route: Some("/posts/{post_id}/upvote".to_owned()),
        handler: Some("reddit_clone::posts::upvote".to_owned()),
        status: 500,
        total_ms: 42.5,
        db_ms: 21.5,
        query_count: 14,
        n_plus_one: Some(NPlusOne {
            template: "select * from users where id = $1".to_owned(),
            count: 12,
        }),
        is_htmx: true,
        error_message: Some("vote store unavailable".to_owned()),
        recorded_at_ms: 1_764_547_201_234,
    }
}

fn record() -> RequestRecord {
    RequestRecord {
        summary: summary(),
        queries: vec![QueryRecord {
            sql: "SELECT * FROM users WHERE id = $1".to_owned(),
            binds: None,
            duration_ms: 1.25,
            location: Some("src/posts.rs:42".to_owned()),
        }],
        queries_dropped: 0,
        htmx: Some(HtmxRequest {
            trigger: Some("upvote-42".to_owned()),
            trigger_name: None,
            target: Some("post-42-votes".to_owned()),
            current_url: Some("http://localhost:3000/r/rust".to_owned()),
            boosted: false,
            history_restore: false,
            response_trigger: Some("voted".to_owned()),
            reswap: None,
            retarget: None,
            redirect: None,
        }),
        error: Some(ErrorRecord {
            status: 500,
            message: "vote store unavailable".to_owned(),
            problem_type: None,
            backtrace: Some(
                "   0: reddit_clone::posts::upvote\n             at src/posts.rs:42:9".to_owned(),
            ),
            frames: vec![Frame {
                function: "reddit_clone::posts::upvote".to_owned(),
                file: "src/posts.rs".to_owned(),
                line: 42,
                in_workspace: true,
                source: vec![SourceLine {
                    line: 42,
                    text: "    votes.cast(post_id).await?;".to_owned(),
                    highlighted: true,
                }],
            }],
        }),
        content_type: Some("application/problem+json".to_owned()),
    }
}

/// One example of every message, keyed by name.
fn examples() -> Value {
    let hello = Hello {
        protocol: PROTOCOL.to_owned(),
        autumn_version: "0.12.0".to_owned(),
        app: "reddit-clone".to_owned(),
        profile: "dev".to_owned(),
        boot: boot(),
        capabilities: vec!["requests".into(), "events".into(), "sql".into()],
        buffer_capacity: 100,
        sql_params: SqlParams::Hide,
    };
    let page = RequestsPage {
        boot: boot(),
        oldest_seq: Some(Seq(3)),
        newest_seq: Some(Seq(42)),
        records: vec![summary()],
        gap: Some(Gap {
            from: Seq(1),
            to: Seq(2),
        }),
    };
    let events = vec![
        Event::Boot(BootEvent {
            boot: boot(),
            protocol: PROTOCOL.to_owned(),
        }),
        Event::Error(ErrorEvent {
            id: summary().id,
            seq: Seq(42),
            status: 500,
            message: "vote store unavailable".to_owned(),
        }),
        Event::Request(summary()),
        Event::Build(BuildEvent {
            version: 7,
            ok: false,
            stale: true,
            diagnostics: vec![BuildDiagnostic {
                code: Some("E0425".to_owned()),
                message: "cannot find value `vote` in this scope".to_owned(),
                file: "src/posts.rs".to_owned(),
                line: 40,
                column: 5,
                rendered: "error[E0425]: cannot find value `vote` in this scope".to_owned(),
            }],
        }),
        Event::Gap(Gap {
            from: Seq(1),
            to: Seq(2),
        }),
    ];
    let route = RouteContext {
        method: "GET".to_owned(),
        pattern: "/r/{slug}".to_owned(),
        handler: Some("reddit_clone::subreddits::show".to_owned()),
        location: Some("src/subreddits.rs:18".to_owned()),
        auth: Some(AuthPosture {
            secured: true,
            roles: vec![],
            scopes: vec![],
            policy: false,
        }),
        reads: vec!["posts".to_owned(), "subreddits".to_owned()],
        writes: vec![],
        impact_link: "/actuator/graph".to_owned(),
    };
    let problem = Problem {
        kind: "https://autumn.dev/problems/devtools/evicted".to_owned(),
        title: "Not held".to_owned(),
        status: 404,
        detail: "Server record no longer held: the dev buffer keeps the last 100 requests \
                 ([dev] inspector_capacity)."
            .to_owned(),
    };
    json!({
        "protocol_major": PROTOCOL_MAJOR,
        "discovery": Discovery {
            version: PROTOCOL_MAJOR,
            path: BASE_PATH.to_owned(),
            boot: boot(),
        }
        .render(),
        "hello": hello,
        "requests_page": page,
        "request_record": record(),
        "events": events,
        "route_context": route,
        "problem": problem,
    })
}

#[test]
fn the_wire_format_matches_the_committed_fixture() {
    let actual = serde_json::to_string_pretty(&examples()).expect("serialize") + "\n";
    if std::env::var_os("UPDATE_DEVTOOLS_FIXTURES").is_some() {
        std::fs::write(FIXTURE, &actual).expect("write fixture");
        return;
    }
    // Compared on LF endings: `.gitattributes` keeps the fixture LF, and a
    // checkout made before that rule (or with `core.autocrlf`) must not fail
    // on line endings alone.
    let expected = std::fs::read_to_string(FIXTURE)
        .expect(
            "missing fixture; run UPDATE_DEVTOOLS_FIXTURES=1 cargo test -p autumn-devtools-core --test contract",
        )
        .replace("\r\n", "\n");
    assert_eq!(
        actual, expected,
        "the autumn-devtools/1 wire format changed. Additive changes: regenerate the fixture \
         (see this file's header). A rename or removal needs PROTOCOL_MAJOR to go up."
    );
}

#[test]
fn the_fixture_parses_back_into_the_types() {
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(FIXTURE).expect("fixture")).expect("json");
    let _: Hello = serde_json::from_value(fixture["hello"].clone()).expect("hello");
    let _: RequestsPage = serde_json::from_value(fixture["requests_page"].clone()).expect("page");
    let record: RequestRecord =
        serde_json::from_value(fixture["request_record"].clone()).expect("record");
    assert_eq!(record, self::record());
    let events: Vec<Event> = serde_json::from_value(fixture["events"].clone()).expect("events");
    assert_eq!(events.len(), 5);
    let _: RouteContext = serde_json::from_value(fixture["route_context"].clone()).expect("route");
    let _: Problem = serde_json::from_value(fixture["problem"].clone()).expect("problem");
}

#[test]
fn the_discovery_example_parses() {
    let fixture: Value =
        serde_json::from_str(&std::fs::read_to_string(FIXTURE).expect("fixture")).expect("json");
    let value = fixture["discovery"].as_str().expect("discovery string");
    let discovery = Discovery::parse(value).expect("parse discovery");
    assert_eq!(discovery.version, PROTOCOL_MAJOR);
    assert_eq!(discovery.boot, boot());
}

/// A later minor release adds fields; an older reader must ignore them.
#[test]
fn unknown_fields_and_capabilities_are_ignored() {
    let mut hello = examples()["hello"].clone();
    hello["added_in_a_later_minor"] = json!({"anything": [1, 2, 3]});
    hello["capabilities"] = json!(["requests", "teleport"]);
    let parsed: Hello = serde_json::from_value(hello).expect("forward-compatible hello");
    assert!(parsed.capabilities.iter().any(|c| c == "teleport"));

    let mut summary = serde_json::to_value(summary()).expect("summary");
    summary["new_field"] = json!(true);
    let _: RequestSummary = serde_json::from_value(summary).expect("forward-compatible summary");

    let mut event = serde_json::to_value(Event::Gap(Gap {
        from: Seq(1),
        to: Seq(1),
    }))
    .expect("event");
    event["reason"] = json!("lagged");
    let _: Event = serde_json::from_value(event).expect("forward-compatible event");
}

/// Optional fields may be absent: a minimal record from an older server still
/// parses.
#[test]
fn optional_fields_may_be_absent() {
    let minimal = json!({
        "id": "r1", "boot": "b", "seq": 1, "method": "GET", "path": "/",
        "status": 200, "total_ms": 1.0, "db_ms": 0.0, "query_count": 0,
        "is_htmx": false, "recorded_at_ms": 0, "queries": []
    });
    let record: RequestRecord = serde_json::from_value(minimal).expect("minimal record");
    assert_eq!(record.summary.route, None);
    assert_eq!(record.queries_dropped, 0);
    assert!(record.htmx.is_none());
}
