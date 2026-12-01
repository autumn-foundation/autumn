//! The protocol's endpoints and the guard in front of them.

use std::sync::Arc;

use autumn_devtools_core::guard::{self, GuardRequest};
use autumn_devtools_core::protocol::{
    self, Hello, PROBLEM_BAD_REQUEST, PROBLEM_EVICTED, PROBLEM_FORBIDDEN, Problem, RequestRecord,
    RequestsPage, Seq, capability, messages,
};
use axum::Extension;
use axum::extract::{Path, Query, Request};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde::Deserialize;

use super::{DEVTOOLS_PATH, Hub};

/// The guarded protocol router.
pub(super) fn router<S>(hub: Arc<Hub>) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    axum::Router::new()
        .route(&format!("{DEVTOOLS_PATH}/hello"), get(hello))
        .route(&format!("{DEVTOOLS_PATH}/requests"), get(requests))
        .route(
            &format!("{DEVTOOLS_PATH}/requests/{{request_id}}"),
            get(request),
        )
        .route(
            &format!("{DEVTOOLS_PATH}/events"),
            get(super::events::events),
        )
        .route(&format!("{DEVTOOLS_PATH}/route"), get(route))
        .layer(axum::middleware::from_fn(guard))
        .layer(Extension(hub))
}

/// A Problem Details response.
pub(super) fn problem(status: StatusCode, kind: &str, title: &str, detail: String) -> Response {
    let body = Problem {
        kind: kind.to_owned(),
        title: title.to_owned(),
        status: status.as_u16(),
        detail,
    };
    let mut response = (status, axum::Json(body)).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    response
}

/// The guard (invariant I5): a local `Host`, the marker header, and an
/// `Origin` that is absent, this server, or a browser extension. A refusal is
/// a 403 with no CORS headers, which is also every preflight's answer.
async fn guard(Extension(hub): Extension<Arc<Hub>>, req: Request, next: Next) -> Response {
    let headers = req.headers();
    let text = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok());
    let host = text(header::HOST).or_else(|| {
        req.uri()
            .authority()
            .map(axum::http::uri::Authority::as_str)
    });
    let verdict = guard::check(
        &hub.policy,
        &GuardRequest {
            host,
            marker: headers.get(protocol::HEADER).and_then(|v| v.to_str().ok()),
            origin: text(header::ORIGIN),
            scheme: if hub.https { "https" } else { "http" },
        },
    );
    let mut response = match verdict {
        Ok(()) => next.run(req).await,
        Err(denial) => problem(
            StatusCode::FORBIDDEN,
            PROBLEM_FORBIDDEN,
            "Forbidden",
            denial.detail().to_owned(),
        ),
    };
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn hello(Extension(hub): Extension<Arc<Hub>>) -> axum::Json<Hello> {
    let mut capabilities = vec![
        capability::REQUESTS.to_owned(),
        capability::EVENTS.to_owned(),
    ];
    if cfg!(feature = "db") {
        capabilities.push(capability::SQL.to_owned());
    }
    if hub.build_state_path.is_some() {
        capabilities.push(capability::BUILD.to_owned());
    }
    if hub.serves_routes() {
        capabilities.push(capability::ROUTE.to_owned());
    }
    axum::Json(Hello {
        protocol: protocol::PROTOCOL.to_owned(),
        autumn_version: env!("CARGO_PKG_VERSION").to_owned(),
        app: hub.app_name.clone(),
        profile: "dev".to_owned(),
        boot: hub.boot.clone(),
        capabilities,
        buffer_capacity: hub.ring().capacity(),
        sql_params: hub.sql_params,
    })
}

#[derive(Deserialize)]
struct RequestsQuery {
    #[serde(default)]
    since_seq: Option<u64>,
}

async fn requests(
    Extension(hub): Extension<Arc<Hub>>,
    query: Result<Query<RequestsQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return problem(
            StatusCode::BAD_REQUEST,
            PROBLEM_BAD_REQUEST,
            "Bad request",
            "since_seq must be a non-negative integer.".to_owned(),
        );
    };
    let ring = hub.ring();
    let mut after = Seq(query.since_seq.unwrap_or(0));
    // A cursor from an earlier server run starts over.
    if !ring.knows(after) {
        after = Seq::ZERO;
    }
    let resume = ring.since(after);
    let page = RequestsPage {
        boot: hub.boot.clone(),
        oldest_seq: ring.oldest_seq(),
        newest_seq: ring.newest_seq(),
        records: resume
            .items
            .iter()
            .map(|(_, record)| record.summary.clone())
            .collect(),
        gap: resume.gap,
    };
    drop(ring);
    axum::Json(page).into_response()
}

async fn request(Extension(hub): Extension<Arc<Hub>>, Path(request_id): Path<String>) -> Response {
    let found = hub
        .ring()
        .find_newest(|record| record.summary.id.as_str() == request_id)
        .map(|(_, record)| RequestRecord::clone(record));
    let Some(mut record) = found else {
        let capacity = hub.ring().capacity();
        return problem(
            StatusCode::NOT_FOUND,
            PROBLEM_EVICTED,
            "Not held",
            messages::evicted(capacity),
        );
    };
    if let Some(error) = record.error.as_mut()
        && let Some(backtrace) = error.backtrace.clone()
    {
        error.frames = frames(backtrace).await;
    }
    axum::Json(record).into_response()
}

/// Parse a backtrace into frames with source context, as the dev error
/// overlay does. Reads source files, so it runs off the async workers.
#[cfg(feature = "maud")]
async fn frames(backtrace: String) -> Vec<protocol::Frame> {
    const MAX_FRAMES: usize = 30;
    crate::time::spawn_blocking(move || {
        crate::error_pages::source::parse_backtrace_string(&backtrace, MAX_FRAMES)
            .into_iter()
            .map(|frame| protocol::Frame {
                function: frame.function,
                file: frame.file,
                line: frame.line,
                in_workspace: frame.is_in_workspace,
                source: frame
                    .source_context
                    .into_iter()
                    .map(|line| protocol::SourceLine {
                        line: line.line_no,
                        text: line.content,
                        highlighted: line.is_highlighted,
                    })
                    .collect(),
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

/// Without `maud` there is no backtrace parser; the raw backtrace is still
/// in the record.
#[cfg(not(feature = "maud"))]
async fn frames(_backtrace: String) -> Vec<protocol::Frame> {
    Vec::new()
}

#[derive(Deserialize)]
struct RouteQuery {
    method: String,
    pattern: String,
}

async fn route(
    Extension(hub): Extension<Arc<Hub>>,
    query: Result<Query<RouteQuery>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Ok(Query(query)) = query else {
        return problem(
            StatusCode::BAD_REQUEST,
            PROBLEM_BAD_REQUEST,
            "Bad request",
            "route needs method and pattern, e.g. ?method=GET&pattern=/posts/{id}.".to_owned(),
        );
    };
    route_answer(&hub, &query.method, &query.pattern)
}

#[cfg(feature = "graph")]
fn route_answer(hub: &Hub, method: &str, pattern: &str) -> Response {
    let Some(graph) = crate::graph::served(&hub.state) else {
        return unavailable();
    };
    super::route_context::route_context(&graph, method, pattern, &hub.graph_path).map_or_else(
        || {
            problem(
                StatusCode::NOT_FOUND,
                protocol::PROBLEM_UNKNOWN_ROUTE,
                "Unknown route",
                format!("The architecture graph has no route {method} {pattern}."),
            )
        },
        |context| axum::Json(context).into_response(),
    )
}

#[cfg(not(feature = "graph"))]
fn route_answer(_hub: &Hub, _method: &str, _pattern: &str) -> Response {
    unavailable()
}

fn unavailable() -> Response {
    problem(
        StatusCode::SERVICE_UNAVAILABLE,
        protocol::PROBLEM_UNAVAILABLE,
        "Route context unavailable",
        "This app serves no architecture graph (the `graph` feature is off, or the graph \
         is not installed yet)."
            .to_owned(),
    )
}
