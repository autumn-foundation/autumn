//! The devtools protocol at `/_autumn/devtools`: mounted only in dev, guarded,
//! and recording each request so the browser panel can join it by
//! `X-Request-Id`. The acceptance criteria of PRD R1–R6 are the server half of
//! these tests.

use std::time::Duration;

use autumn_devtools_core::protocol::{
    Discovery, Hello, PROBLEM_EVICTED, PROBLEM_FORBIDDEN, PROTOCOL, Problem, RequestRecord,
    RequestsPage, SqlParams,
};
use autumn_web::config::AutumnConfig;
use autumn_web::inspector::{QueryRecord, RequestInspector};
use autumn_web::prelude::*;
use autumn_web::test::{TestApp, TestClient, TestResponse};
use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt as _;
use tower::ServiceExt as _;

const HOST: &str = "localhost:3000";

#[get("/dt/ok")]
async fn ok() -> &'static str {
    "ok"
}

#[get("/dt/items/{id}")]
async fn item(Path(id): Path<u32>) -> String {
    format!("item {id}")
}

#[get("/dt/fail")]
async fn fail() -> AutumnResult<&'static str> {
    Err(AutumnError::internal_server_error_msg("devtools boom"))
}

#[get("/dt/n1")]
async fn n_plus_one(inspector: RequestInspector) -> &'static str {
    for id in 0..6 {
        inspector.record_query(QueryRecord {
            sql: "SELECT * FROM users WHERE id = $1".to_owned(),
            params: vec![id.to_string()],
            elapsed_ms: 2,
            location: "src/posts.rs:42".to_owned(),
        });
    }
    "listed"
}

#[get("/dt/many")]
async fn many_queries(inspector: RequestInspector) -> &'static str {
    for id in 0..502 {
        inspector.record_query(QueryRecord {
            sql: format!("SELECT {id}"),
            params: Vec::new(),
            elapsed_ms: 1,
            location: String::new(),
        });
    }
    "many"
}

fn dev_config(adjust: impl FnOnce(&mut AutumnConfig)) -> AutumnConfig {
    let mut config = AutumnConfig {
        profile: Some("dev".to_owned()),
        ..AutumnConfig::default()
    };
    config.dev.devtools = true;
    adjust(&mut config);
    config
}

fn app(config: AutumnConfig) -> TestClient {
    TestApp::new()
        .routes(routes![ok, item, fail, n_plus_one, many_queries])
        .config(config)
        .build()
}

/// A protocol request as the panel sends it.
async fn devtools(client: &TestClient, path: &str) -> TestResponse {
    client
        .get(&format!("/_autumn/devtools{path}"))
        .header("host", HOST)
        .header("x-autumn-devtools", "1")
        .send()
        .await
}

async fn page(client: &TestClient, since: u64) -> RequestsPage {
    let resp = devtools(client, &format!("/requests?since_seq={since}")).await;
    resp.assert_status(200);
    resp.json()
}

// ── R5/R6: only in dev ─────────────────────────────────────────────────────

#[tokio::test]
async fn hello_answers_in_dev() {
    let client = app(dev_config(|_| {}));
    let resp = devtools(&client, "/hello").await;
    resp.assert_status(200);
    assert_eq!(resp.header("cache-control"), Some("no-store"));
    let hello: Hello = resp.json();
    assert_eq!(hello.protocol, PROTOCOL);
    assert_eq!(hello.profile, "dev");
    assert_eq!(hello.buffer_capacity, 100);
    assert_eq!(hello.sql_params, SqlParams::Hide);
    for capability in ["requests", "events"] {
        assert!(
            hello.capabilities.iter().any(|c| c == capability),
            "{capability} missing from {:?}",
            hello.capabilities
        );
    }
}

#[tokio::test]
async fn dev_responses_carry_the_discovery_header() {
    let client = app(dev_config(|_| {}));
    let resp = client.get("/dt/ok").send().await;
    resp.assert_status(200);
    let discovery = Discovery::parse(resp.header("x-autumn-devtools").expect("discovery header"))
        .expect("parse discovery");
    assert_eq!(discovery.version, 1);
    assert_eq!(discovery.path, "/_autumn/devtools");
    let hello: Hello = devtools(&client, "/hello").await.json();
    assert_eq!(discovery.boot, hello.boot);
}

#[tokio::test]
async fn production_profile_has_no_devtools_routes() {
    let client = app(dev_config(|c| {
        c.profile = Some("prod".to_owned());
        // Production checks the host first; trust it so the probe reaches
        // routing, where no devtools route exists.
        c.security.trusted_hosts.hosts = vec!["localhost".to_owned()];
    }));
    for path in ["/hello", "/requests", "/events", "/requests/x", "/route"] {
        devtools(&client, path).await.assert_status(404);
    }
    let resp = client.get("/dt/ok").header("host", HOST).send().await;
    resp.assert_status(200);
    assert_eq!(resp.header("x-autumn-devtools"), None);
}

#[tokio::test]
async fn devtools_is_off_by_default_in_dev() {
    let client = app(dev_config(|c| c.dev.devtools = false));
    devtools(&client, "/hello").await.assert_status(404);
    assert_eq!(
        client
            .get("/dt/ok")
            .send()
            .await
            .header("x-autumn-devtools"),
        None
    );
}

// ── R5/I5: the guard ───────────────────────────────────────────────────────

fn assert_forbidden(resp: &TestResponse) {
    resp.assert_status(403);
    assert_eq!(resp.header("access-control-allow-origin"), None);
    assert_eq!(resp.header("access-control-allow-credentials"), None);
    let problem: Problem = resp.json();
    assert_eq!(problem.kind, PROBLEM_FORBIDDEN);
}

#[tokio::test]
async fn a_foreign_host_is_refused() {
    let client = app(dev_config(|_| {}));
    let resp = client
        .get("/_autumn/devtools/requests")
        .header("host", "evil.example")
        .header("x-autumn-devtools", "1")
        .send()
        .await;
    assert_forbidden(&resp);
}

#[tokio::test]
async fn a_request_without_the_marker_is_refused() {
    let client = app(dev_config(|_| {}));
    let resp = client
        .get("/_autumn/devtools/requests")
        .header("host", HOST)
        .send()
        .await;
    assert_forbidden(&resp);
}

#[tokio::test]
async fn a_web_origin_is_refused_and_its_preflight_gets_no_cors() {
    let client = app(dev_config(|_| {}));
    let resp = client
        .get("/_autumn/devtools/requests")
        .header("host", HOST)
        .header("x-autumn-devtools", "1")
        .header("origin", "https://evil.example")
        .send()
        .await;
    assert_forbidden(&resp);

    let router = app(dev_config(|_| {})).into_router();
    let preflight = router
        .oneshot(
            Request::options("/_autumn/devtools/requests")
                .header("host", HOST)
                .header("origin", "https://evil.example")
                .header("access-control-request-method", "GET")
                .header("access-control-request-headers", "x-autumn-devtools")
                .body(Body::empty())
                .expect("request"),
        )
        .await
        .expect("response");
    assert_eq!(preflight.status(), 403);
    assert!(
        preflight
            .headers()
            .keys()
            .all(|name| !name.as_str().starts_with("access-control-")),
        "a refused preflight must carry no CORS headers: {:?}",
        preflight.headers()
    );
}

#[tokio::test]
async fn an_extension_origin_and_the_same_origin_are_admitted() {
    let client = app(dev_config(|_| {}));
    for origin in [
        "chrome-extension://abcdefghijklmnop",
        "http://localhost:3000",
    ] {
        let resp = client
            .get("/_autumn/devtools/hello")
            .header("host", HOST)
            .header("x-autumn-devtools", "1")
            .header("origin", origin)
            .send()
            .await;
        resp.assert_status(200);
    }
}

#[tokio::test]
async fn pinned_extension_ids_and_extra_hosts_are_honoured() {
    let client = app(dev_config(|c| {
        c.dev.devtools_extension_ids = vec!["good".to_owned()];
        c.dev.devtools_allowed_hosts = vec!["myapp.internal".to_owned()];
    }));
    let send = |host: &'static str, origin: &'static str| {
        client
            .get("/_autumn/devtools/hello")
            .header("host", host)
            .header("x-autumn-devtools", "1")
            .header("origin", origin)
            .send()
    };
    send("myapp.internal:3000", "chrome-extension://good")
        .await
        .assert_status(200);
    assert_forbidden(&send(HOST, "chrome-extension://other").await);
}

// ── R1: records joined by request id ───────────────────────────────────────

#[tokio::test]
async fn a_record_carries_the_request_id_route_and_status() {
    let client = app(dev_config(|_| {}));
    let resp = client.get("/dt/items/7").send().await;
    resp.assert_status(200);
    let request_id = resp
        .header("x-request-id")
        .expect("x-request-id")
        .to_owned();

    let page = page(&client, 0).await;
    let summary = page
        .records
        .iter()
        .find(|r| r.id.as_str() == request_id)
        .expect("a record for the request");
    assert_eq!(summary.method, "GET");
    assert_eq!(summary.path, "/dt/items/7");
    assert_eq!(summary.route.as_deref(), Some("/dt/items/{id}"));
    assert_eq!(summary.status, 200);
    assert!(summary.total_ms >= 0.0);
    assert!(!summary.is_htmx);
    assert_eq!(summary.boot, page.boot);

    // The protocol's own requests are not recorded.
    assert!(
        page.records
            .iter()
            .all(|r| !r.path.starts_with("/_autumn/devtools"))
    );
}

#[tokio::test]
async fn an_htmx_request_records_its_htmx_context() {
    let client = app(dev_config(|_| {}));
    let resp = client
        .get("/dt/ok")
        .header("hx-request", "true")
        .header("hx-trigger", "upvote-42")
        .header("hx-target", "post-42-votes")
        .header(
            "hx-current-url",
            "http://localhost:3000/posts?token=abc&page=2",
        )
        .send()
        .await;
    let request_id = resp.header("x-request-id").expect("id").to_owned();
    let record: RequestRecord = devtools(&client, &format!("/requests/{request_id}"))
        .await
        .json();
    assert!(record.summary.is_htmx);
    let htmx = record.htmx.expect("htmx context");
    assert_eq!(htmx.trigger.as_deref(), Some("upvote-42"));
    assert_eq!(htmx.target.as_deref(), Some("post-42-votes"));
    assert_eq!(
        htmx.current_url.as_deref(),
        Some("http://localhost:3000/posts?token=[FILTERED]&page=2"),
        "filtered query values are scrubbed (I3)"
    );
}

#[tokio::test]
async fn filtered_query_values_never_leave_the_server() {
    let client = app(dev_config(|_| {}));
    client
        .get("/dt/ok?password=hunter2&user=ann")
        .send()
        .await
        .assert_status(200);
    let page = page(&client, 0).await;
    let summary = page.records.last().expect("record");
    assert_eq!(summary.path, "/dt/ok?password=[FILTERED]&user=ann");
    let all = devtools(&client, "/requests").await.text();
    assert!(!all.contains("hunter2"));
}

// ── R2: SQL and N+1 ────────────────────────────────────────────────────────

#[tokio::test]
async fn repeated_statements_raise_the_n_plus_one_banner_without_binds() {
    let client = app(dev_config(|_| {}));
    let resp = client.get("/dt/n1").send().await;
    let request_id = resp.header("x-request-id").expect("id").to_owned();
    let record: RequestRecord = devtools(&client, &format!("/requests/{request_id}"))
        .await
        .json();
    assert_eq!(record.summary.query_count, 6);
    let warning = record.summary.n_plus_one.expect("n+1 warning");
    assert_eq!(warning.template, "select * from users where id = $1");
    assert_eq!(warning.count, 6);
    assert_eq!(record.queries.len(), 6);
    assert_eq!(
        record.queries[0].location.as_deref(),
        Some("src/posts.rs:42")
    );
    assert!(
        record.queries.iter().all(|q| q.binds.is_none()),
        "bind values are hidden by default"
    );
    assert!(record.summary.db_ms >= 12.0);
}

#[tokio::test]
async fn hand_recorded_statements_share_the_per_record_cap() {
    let client = app(dev_config(|_| {}));
    let resp = client.get("/dt/many").send().await;
    let request_id = resp.header("x-request-id").expect("id").to_owned();
    let record: RequestRecord = devtools(&client, &format!("/requests/{request_id}"))
        .await
        .json();
    assert_eq!(record.queries.len(), 500);
    assert_eq!(record.queries_dropped, 2);
    assert_eq!(record.summary.query_count, 502);
    assert!(
        record.summary.db_ms >= 502.0,
        "dropped statements are still timed: {}",
        record.summary.db_ms
    );
}

#[tokio::test]
async fn sql_params_show_is_an_explicit_opt_in() {
    let client = app(dev_config(|c| c.dev.devtools_sql_params = SqlParams::Show));
    let resp = client.get("/dt/n1").send().await;
    let request_id = resp.header("x-request-id").expect("id").to_owned();
    let record: RequestRecord = devtools(&client, &format!("/requests/{request_id}"))
        .await
        .json();
    assert_eq!(record.queries[1].binds.as_deref(), Some("[\"1\"]"));
}

// ── R3/R4: errors ──────────────────────────────────────────────────────────

#[tokio::test]
async fn an_error_is_recorded_with_its_message() {
    let client = app(dev_config(|_| {}));
    let resp = client.get("/dt/fail").send().await;
    resp.assert_status(500);
    let request_id = resp.header("x-request-id").expect("id").to_owned();
    let record: RequestRecord = devtools(&client, &format!("/requests/{request_id}"))
        .await
        .json();
    assert_eq!(record.summary.status, 500);
    assert_eq!(
        record.summary.error_message.as_deref(),
        Some("devtools boom")
    );
    let error = record.error.expect("error record");
    assert_eq!(error.status, 500);
    assert_eq!(error.message, "devtools boom");
}

#[tokio::test]
async fn an_evicted_record_answers_404_with_the_buffer_size() {
    let client = app(dev_config(|_| {}));
    let resp = devtools(&client, "/requests/never-seen").await;
    resp.assert_status(404);
    let problem: Problem = resp.json();
    assert_eq!(problem.kind, PROBLEM_EVICTED);
    assert!(
        problem.detail.contains("last 100 requests"),
        "{}",
        problem.detail
    );
}

// ── I1/I6: the buffer and resume ───────────────────────────────────────────

#[tokio::test]
async fn requests_since_a_cursor_report_the_evicted_gap() {
    let client = app(dev_config(|c| c.dev.inspector_capacity = 2));
    for _ in 0..4 {
        client.get("/dt/ok").send().await.assert_status(200);
    }
    let page = page(&client, 0).await;
    assert_eq!(page.oldest_seq.map(|s| s.0), Some(3));
    assert_eq!(page.newest_seq.map(|s| s.0), Some(4));
    let gap = page.gap.expect("gap");
    assert_eq!((gap.from.0, gap.to.0), (1, 2));
    assert_eq!(
        page.records.iter().map(|r| r.seq.0).collect::<Vec<_>>(),
        [3, 4]
    );

    let later = self::page(&client, 3).await;
    assert_eq!(later.gap, None);
    assert_eq!(
        later.records.iter().map(|r| r.seq.0).collect::<Vec<_>>(),
        [4]
    );

    // A cursor from another run (ahead of this one) starts over.
    let reset = self::page(&client, 99).await;
    assert_eq!(reset.records.len(), 2);
}

#[tokio::test]
async fn a_malformed_cursor_is_a_problem() {
    let client = app(dev_config(|_| {}));
    let resp = devtools(&client, "/requests?since_seq=-1").await;
    resp.assert_status(400);
    assert_eq!(
        resp.header("content-type"),
        Some("application/problem+json")
    );
}

// ── R9: route context ──────────────────────────────────────────────────────

#[tokio::test]
async fn route_context_without_a_graph_is_unavailable() {
    // `TestApp` installs no architecture graph, so the route strip is hidden
    // with a reason rather than guessed.
    let client = app(dev_config(|_| {}));
    let resp = devtools(&client, "/route?method=GET&pattern=/dt/ok").await;
    resp.assert_status(503);
    let missing = devtools(&client, "/route?method=GET").await;
    missing.assert_status(400);
}

// ── /events ────────────────────────────────────────────────────────────────

/// One parsed Server-Sent Event.
#[derive(Debug)]
struct Sse {
    event: String,
    id: Option<String>,
    data: serde_json::Value,
}

/// Read events from `body` until `done` holds or five seconds pass.
async fn read_events(body: Body, done: impl Fn(&[Sse]) -> bool) -> Vec<Sse> {
    let mut body = body;
    let mut buffer = String::new();
    let mut events = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !done(&events) {
        let frame = tokio::time::timeout_at(deadline, body.frame())
            .await
            .expect("events arrive in time")
            .expect("stream open")
            .expect("frame");
        if let Ok(chunk) = frame.into_data() {
            buffer.push_str(std::str::from_utf8(&chunk).expect("utf-8"));
        }
        while let Some(end) = buffer.find("\n\n") {
            let block: String = buffer.drain(..end + 2).collect();
            let mut event = None;
            let mut id = None;
            let mut data = String::new();
            for line in block.lines() {
                if let Some(v) = line.strip_prefix("event:") {
                    event = Some(v.trim().to_owned());
                } else if let Some(v) = line.strip_prefix("id:") {
                    id = Some(v.trim().to_owned());
                } else if let Some(v) = line.strip_prefix("data:") {
                    data.push_str(v.trim_start());
                }
            }
            if let Some(event) = event {
                events.push(Sse {
                    event,
                    id,
                    data: serde_json::from_str(&data).expect("json data"),
                });
            }
        }
    }
    events
}

fn events_request(last_event_id: Option<&str>) -> Request<Body> {
    let mut builder = Request::get("/_autumn/devtools/events")
        .header("host", HOST)
        .header("x-autumn-devtools", "1");
    if let Some(id) = last_event_id {
        builder = builder.header("last-event-id", id);
    }
    builder.body(Body::empty()).expect("request")
}

async fn hit(router: &axum::Router, uri: &str) {
    let resp = router
        .clone()
        .oneshot(Request::get(uri).body(Body::empty()).expect("request"))
        .await
        .expect("response");
    // Drain the body so the request finishes.
    let _ = resp.into_body().collect().await;
}

#[tokio::test]
async fn the_stream_replays_then_follows_live_records() {
    let router = app(dev_config(|_| {})).into_router();
    hit(&router, "/dt/ok").await;
    hit(&router, "/dt/fail").await;

    let resp = router
        .clone()
        .oneshot(events_request(None))
        .await
        .expect("response");
    assert_eq!(resp.status(), 200);
    assert!(
        resp.headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.starts_with("text/event-stream"))
    );
    let body = resp.into_body();

    let live = router.clone();
    let follower = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        hit(&live, "/dt/items/3").await;
    });
    let events = read_events(body, |events| {
        events.iter().filter(|e| e.event == "request").count() >= 3
    })
    .await;
    follower.await.expect("follower");

    let names: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
    assert_eq!(names, ["boot", "request", "error", "request", "request"]);
    assert_eq!(events[0].data["protocol"], PROTOCOL);
    assert_eq!(events[1].id.as_deref(), Some("1"));
    assert_eq!(events[2].id, None, "an error event carries no id");
    assert_eq!(events[2].data["message"], "devtools boom");
    assert_eq!(events[3].id.as_deref(), Some("2"));
    assert_eq!(events[4].data["route"], "/dt/items/{id}");
    assert_eq!(events[4].id.as_deref(), Some("3"));
}

#[tokio::test]
async fn last_event_id_resumes_after_the_cursor() {
    let router = app(dev_config(|_| {})).into_router();
    for _ in 0..3 {
        hit(&router, "/dt/ok").await;
    }
    let resp = router
        .clone()
        .oneshot(events_request(Some("1")))
        .await
        .expect("response");
    let events = read_events(resp.into_body(), |events| {
        events.iter().filter(|e| e.event == "request").count() >= 2
    })
    .await;
    let ids: Vec<Option<&str>> = events.iter().map(|e| e.id.as_deref()).collect();
    assert_eq!(ids, [None, Some("2"), Some("3")]);
}

#[tokio::test]
async fn resuming_past_evicted_records_sends_a_gap() {
    let router = app(dev_config(|c| c.dev.inspector_capacity = 2)).into_router();
    for _ in 0..5 {
        hit(&router, "/dt/ok").await;
    }
    let resp = router
        .clone()
        .oneshot(events_request(Some("1")))
        .await
        .expect("response");
    let events = read_events(resp.into_body(), |events| {
        events.iter().filter(|e| e.event == "request").count() >= 2
    })
    .await;
    let names: Vec<&str> = events.iter().map(|e| e.event.as_str()).collect();
    assert_eq!(names, ["boot", "gap", "request", "request"]);
    assert_eq!(events[1].data["from"], 2);
    assert_eq!(events[1].data["to"], 3);
}
