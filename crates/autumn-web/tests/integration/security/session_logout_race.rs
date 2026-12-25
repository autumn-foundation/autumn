//! A logged-out session comes back through a request that was in flight.
//!
//! **Attacker:** a holder of a captured session cookie.
//! **Defender:** an app that logs users out as the authentication guide shows:
//! `session.destroy()`, or `session.clear()` + `session.rotate_id()`. The
//! guide promises that "a captured cookie cannot be replayed afterwards".
//! **Flag:** a `#[secured]` page, read with the captured cookie after logout.
//!
//! The session layer loads the session when the request headers arrive and
//! saves it when the handler ends. The attacker sends the headers of a `POST`
//! to any route that writes the session (a flash message is enough) and holds
//! back the last body bytes. The user logs out, and the store deletes the
//! record. The attacker then sends the last bytes. The save must not write
//! the authenticated data that the request loaded earlier back to the store.

use std::collections::HashMap;

use autumn_web::prelude::*;
use autumn_web::reexports::axum::Router;
use autumn_web::reexports::axum::body::{Body, Bytes, to_bytes};
use autumn_web::reexports::axum::http::{
    Request, StatusCode,
    header::{COOKIE, SET_COOKIE},
};
use autumn_web::reexports::axum::response::Response;
use autumn_web::session::{
    MemoryStore, Session, SessionConfig, SessionId, SessionLayer, SessionStore, SessionStoreError,
};
use autumn_web::test::TestApp;
use tower::ServiceExt;

const SESSION_COOKIE: &str = "autumn.sid";

#[post("/login")]
async fn login(session: Session) -> &'static str {
    session.rotate_id().await;
    session.insert("user_id", "victim").await;
    "signed in"
}

#[post("/logout")]
async fn logout(session: Session) -> &'static str {
    session.destroy().await;
    "signed out"
}

/// The guide's other logout form.
#[post("/logout-rotate")]
async fn logout_rotate(session: Session) -> &'static str {
    session.clear().await;
    session.rotate_id().await;
    "signed out"
}

/// A password change: the session stays, under a new id.
#[post("/password")]
#[secured]
async fn change_password(session: Session) -> &'static str {
    session.rotate_id().await;
    "changed"
}

/// An ordinary route that writes the session after it reads the body.
#[post("/comment")]
#[secured]
async fn comment(flash: Flash, _body: String) -> &'static str {
    flash.success("Comment posted").await;
    "posted"
}

#[get("/private")]
#[secured]
async fn private() -> &'static str {
    "sentinel-private-page"
}

fn test_app() -> TestApp {
    TestApp::new().routes(routes![
        login,
        logout,
        logout_rotate,
        change_password,
        comment,
        private
    ])
}

fn app() -> Router {
    test_app().build().into_router()
}

fn request(method: &str, uri: &str, cookie: Option<&str>, body: Body) -> Request<Body> {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "text/plain");
    if let Some(cookie) = cookie {
        request = request.header(COOKIE, cookie);
    }
    request.body(body).expect("request")
}

async fn send(app: &Router, method: &str, uri: &str, cookie: Option<&str>) -> Response {
    app.clone()
        .oneshot(request(method, uri, cookie, Body::empty()))
        .await
        .expect("infallible")
}

/// The `name=value` of the session cookie that `response` sets.
fn session_cookie(response: &Response) -> Option<String> {
    response
        .headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .find(|value| value.starts_with(SESSION_COOKIE))
        .and_then(|value| value.split(';').next())
        .map(str::to_owned)
}

async fn sign_in(app: &Router) -> String {
    session_cookie(&send(app, "POST", "/login", None).await).expect("login sets the cookie")
}

/// Hold a `POST /comment` with `cookie` open while `end_session` runs, then
/// let it finish. Returns its response and the response of `end_session`.
async fn comment_across(app: &Router, cookie: &str, end_session: &str) -> (Response, Response) {
    let (chunks, body) = tokio::sync::mpsc::channel::<Bytes>(1);
    let (read, first_chunk_read) = tokio::sync::oneshot::channel::<()>();
    // The body asks for its second chunk only after the handler side read the
    // first one, which is after the session was loaded.
    let body = futures::stream::unfold(
        (body, Some(read), 0_u8),
        |(mut body, mut read, polled)| async move {
            if polled == 1
                && let Some(read) = read.take()
            {
                let _ = read.send(());
            }
            let chunk = body.recv().await?;
            Some((
                Ok::<_, std::convert::Infallible>(chunk),
                (body, read, polled + 1),
            ))
        },
    );
    chunks
        .send(Bytes::from_static(b"first "))
        .await
        .expect("open");

    let in_flight = tokio::spawn(app.clone().oneshot(request(
        "POST",
        "/comment",
        Some(cookie),
        Body::from_stream(body),
    )));
    first_chunk_read.await.expect("the handler reads the body");

    let ended = send(app, "POST", end_session, Some(cookie)).await;
    assert_eq!(ended.status(), StatusCode::OK);
    assert_eq!(
        send(app, "GET", "/private", Some(cookie)).await.status(),
        StatusCode::UNAUTHORIZED,
        "sanity: {end_session} revokes the cookie"
    );

    chunks
        .send(Bytes::from_static(b"last"))
        .await
        .expect("open");
    drop(chunks);
    let late = in_flight.await.expect("join").expect("infallible");
    (late, ended)
}

async fn assert_cookie_stays_dead(app: &Router, end_session: &str) {
    let captured = sign_in(app).await;
    let (late, _) = comment_across(app, &captured, end_session).await;
    let revived = session_cookie(&late);

    let replay = send(app, "GET", "/private", Some(&captured)).await;
    let status = replay.status();
    let body = to_bytes(replay.into_body(), 4096).await.expect("body");
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "the captured cookie works again after POST {end_session}: {}",
        String::from_utf8_lossy(&body)
    );
    assert_eq!(
        revived, None,
        "the late response must not put a session cookie back in the browser"
    );
}

#[tokio::test]
async fn an_in_flight_request_does_not_revive_a_destroyed_session() {
    assert_cookie_stays_dead(&app(), "/logout").await;
}

#[tokio::test]
async fn an_in_flight_request_does_not_revive_a_cleared_and_rotated_session() {
    assert_cookie_stays_dead(&app(), "/logout-rotate").await;
}

#[tokio::test]
async fn an_in_flight_request_does_not_revive_the_id_a_password_change_retired() {
    let app = app();
    let captured = sign_in(&app).await;
    let (late, changed) = comment_across(&app, &captured, "/password").await;

    assert_eq!(
        send(&app, "GET", "/private", Some(&captured))
            .await
            .status(),
        StatusCode::UNAUTHORIZED,
        "the captured cookie works again after the password change"
    );
    assert_eq!(session_cookie(&late), None);
    // The session the user holds now is not touched.
    let current = session_cookie(&changed).expect("the rotation sets the new cookie");
    assert_eq!(
        send(&app, "GET", "/private", Some(&current)).await.status(),
        StatusCode::OK
    );
}

/// The normal case: a session that is still in the store takes the write and
/// has its cookie renewed.
#[tokio::test]
async fn a_live_session_still_saves_and_renews_its_cookie() {
    let app = app();
    let cookie = sign_in(&app).await;
    let response = send(&app, "POST", "/comment", Some(&cookie)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(session_cookie(&response), Some(cookie.clone()));
    assert_eq!(
        send(&app, "GET", "/private", Some(&cookie)).await.status(),
        StatusCode::OK
    );
}

/// A store that an app wrote before `SessionStore::update` existed: it has
/// only the three required methods.
#[derive(Clone, Default)]
struct ThreeMethodStore(MemoryStore);

impl SessionStore for ThreeMethodStore {
    async fn load(
        &self,
        id: &SessionId,
    ) -> Result<Option<HashMap<String, String>>, SessionStoreError> {
        self.0.load(id).await
    }

    async fn save(
        &self,
        id: &SessionId,
        data: HashMap<String, String>,
    ) -> Result<(), SessionStoreError> {
        self.0.save(id, data).await
    }

    async fn destroy(&self, id: &SessionId) -> Result<(), SessionStoreError> {
        self.0.destroy(id).await
    }
}

#[tokio::test]
async fn a_custom_store_with_the_default_update_does_not_revive_a_session() {
    use autumn_web::reexports::axum::routing;

    let app = Router::new()
        .route("/login", routing::post(login))
        .route("/logout", routing::post(logout))
        .route("/logout-rotate", routing::post(logout_rotate))
        .route("/comment", routing::post(comment))
        .route("/private", routing::get(private))
        .layer(SessionLayer::new(
            ThreeMethodStore::default(),
            SessionConfig::default(),
        ))
        .with_state(autumn_web::AppState::for_test());
    assert_cookie_stays_dead(&app, "/logout").await;
    assert_cookie_stays_dead(&app, "/logout-rotate").await;
}

/// The same attack on the store that a multi-replica deployment uses.
#[cfg(feature = "redis")]
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_in_flight_request_does_not_revive_a_session_in_redis() {
    use autumn_web::config::AutumnConfig;
    use autumn_web::session::SessionBackend;
    use testcontainers::runners::AsyncRunner;

    let container = testcontainers_modules::redis::Redis::default()
        .start()
        .await
        .expect("start Redis container");
    let port = container
        .get_host_port_ipv4(6379)
        .await
        .expect("redis port");
    let url = format!("redis://127.0.0.1:{port}");
    let mut config = AutumnConfig::default();
    config.session.backend = SessionBackend::Redis;
    config.session.redis.url = Some(url.clone());
    let app = test_app().config(config).build().into_router();

    assert_cookie_stays_dead(&app, "/logout").await;
    assert_cookie_stays_dead(&app, "/logout-rotate").await;

    // A live session still saves, and the write keeps a TTL on the key.
    let cookie = sign_in(&app).await;
    let response = send(&app, "POST", "/comment", Some(&cookie)).await;
    assert_eq!(session_cookie(&response), Some(cookie.clone()));
    assert_eq!(
        send(&app, "GET", "/private", Some(&cookie)).await.status(),
        StatusCode::OK
    );
    let mut redis = redis::Client::open(url)
        .expect("client")
        .get_multiplexed_async_connection()
        .await
        .expect("connect");
    let keys: Vec<String> = redis::cmd("KEYS")
        .arg("*")
        .query_async(&mut redis)
        .await
        .expect("keys");
    assert!(!keys.is_empty(), "the live session is stored");
    for key in keys {
        let ttl: i64 = redis::cmd("TTL")
            .arg(&key)
            .query_async(&mut redis)
            .await
            .expect("ttl");
        assert!(ttl > 0, "the session key {key} has no TTL: {ttl}");
    }
}
