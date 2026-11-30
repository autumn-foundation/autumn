//! Cross-site WebSocket hijacking against a session-authenticated `#[ws]` route.
//!
//! **Attacker:** a page on another site, visited by a signed-in user.
//! **Defender:** an app that mounts `#[ws]` and checks the session at upgrade
//! time (the pattern the `#[ws]` guard error message and `websockets.md`
//! describe), runs with CSRF on, and sets `session.same_site = "None"` because
//! it serves a cross-context client (the thin-client guide's advice).
//! **Flag:** a live socket that speaks as the victim.
//!
//! With `SameSite=None` the browser attaches the session cookie to the
//! attacker page's WebSocket handshake, and the guide says the CSRF middleware
//! is then "your only line of defence". The CSRF layer treats an upgrade as a
//! safe request, because a browser cannot add a token header to it. A browser
//! does always send `Origin` on a WebSocket handshake, so that is the check
//! that stands in for the token: a handshake whose `Origin` is neither this
//! host nor a configured `[cors] allowed_origins` entry is refused.
//!
//! These tests run the app on a real TCP port and drive the handshake with
//! `tokio-tungstenite`, so the request goes through the same layer stack a
//! browser's would.

#![cfg(feature = "ws")]

use std::net::SocketAddr;
use std::time::Duration;

use autumn_web::config::AutumnConfig;
use autumn_web::prelude::*;
use autumn_web::session::Session;
use autumn_web::test::TestApp;
use autumn_web::ws::{Message, WebSocket, WsHandler};
use futures::StreamExt as _;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{Error as WsError, Message as TMessage};

const VICTIM: &str = "victim-sentinel-ws-hijack";
const ATTACKER_ORIGIN: &str = "https://attacker.example";
const PARTNER_ORIGIN: &str = "https://partner.example";

/// The signed-in user, read from the session at upgrade time. A request with
/// no signed-in user is refused before the socket opens.
struct Viewer(String);

impl axum::extract::FromRequestParts<AppState> for Viewer {
    type Rejection = AutumnError;

    async fn from_request_parts(
        parts: &mut http::request::Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let session = parts
            .extensions
            .get::<Session>()
            .cloned()
            .ok_or_else(|| AutumnError::unauthorized_msg("no session"))?;
        session
            .get(state.auth_session_key())
            .await
            .map(Self)
            .ok_or_else(|| AutumnError::unauthorized_msg("authentication required"))
    }
}

/// The account feed: sends the signed-in user's private data on open.
#[ws("/account/feed")]
async fn account_feed(viewer: Viewer) -> impl WsHandler {
    let user = viewer.0;
    move |mut socket: WebSocket| async move {
        socket
            .send(Message::Text(format!("private data of {user}").into()))
            .await
            .ok();
    }
}

/// Test fixture standing in for the app's login form: puts the victim's id in
/// the session the way a login handler does.
#[get("/fixture/login")]
async fn fixture_login(
    session: Session,
    axum::extract::State(state): axum::extract::State<AppState>,
) -> &'static str {
    session.rotate_id().await;
    session.insert(state.auth_session_key(), VICTIM).await;
    "signed in"
}

fn defender_config(allowed_origins: &[&str]) -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = true;
    "None".clone_into(&mut config.session.same_site);
    config.cors.allowed_origins = allowed_origins.iter().map(|o| (*o).to_owned()).collect();
    config
}

async fn serve(config: AutumnConfig) -> SocketAddr {
    let router = TestApp::new()
        .config(config)
        .routes(routes![account_feed, fixture_login])
        .build()
        .into_router();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    addr
}

/// Sign the victim in over plain HTTP and return the `name=value` session
/// cookie the browser would hold.
async fn victim_session_cookie(addr: SocketAddr) -> String {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    stream
        .write_all(
            format!("GET /fixture/login HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .expect("write login request");
    let mut raw = String::new();
    stream
        .read_to_string(&mut raw)
        .await
        .expect("read login response");
    assert!(
        raw.starts_with("HTTP/1.1 200"),
        "login fixture failed:\n{raw}"
    );
    raw.lines()
        .filter_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("set-cookie").then(|| {
                value
                    .trim()
                    .split(';')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
        })
        .find(|cookie| cookie.starts_with("autumn.sid="))
        .unwrap_or_else(|| panic!("no session cookie in the login response:\n{raw}"))
}

/// Open `/account/feed` with the victim's cookie and the given `Origin`.
/// `Ok(first text frame)` when the socket opened, `Err(status)` when the
/// handshake was refused.
async fn open_feed(addr: SocketAddr, cookie: &str, origin: Option<&str>) -> Result<String, u16> {
    let mut request = format!("ws://{addr}/account/feed")
        .into_client_request()
        .expect("client request");
    request.headers_mut().insert(
        "cookie",
        HeaderValue::from_str(cookie).expect("cookie header"),
    );
    if let Some(origin) = origin {
        request.headers_mut().insert(
            "origin",
            HeaderValue::from_str(origin).expect("origin header"),
        );
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((mut socket, response)) => {
            assert_eq!(response.status().as_u16(), 101);
            match tokio::time::timeout(Duration::from_secs(5), socket.next()).await {
                Ok(Some(Ok(TMessage::Text(text)))) => Ok(text.to_string()),
                other => panic!("socket opened but sent no text frame: {other:?}"),
            }
        }
        Err(WsError::Http(response)) => Err(response.status().as_u16()),
        Err(other) => panic!("unexpected handshake error: {other}"),
    }
}

/// The exploit. The attacker page runs `new WebSocket("wss://app/account/feed")`;
/// the browser adds the victim's `SameSite=None` cookie and
/// `Origin: https://attacker.example`. The handshake must be refused.
#[tokio::test(flavor = "multi_thread")]
async fn a_cross_site_page_cannot_open_the_victims_socket() {
    let addr = serve(defender_config(&[])).await;
    let cookie = victim_session_cookie(addr).await;

    let outcome = open_feed(addr, &cookie, Some(ATTACKER_ORIGIN)).await;

    assert_eq!(
        outcome,
        Err(403),
        "FLAG CAPTURED: a page on {ATTACKER_ORIGIN} opened a socket as {VICTIM} \
         with CSRF on. A WebSocket handshake from a foreign Origin must be refused."
    );
}

/// The app's own pages open the socket: the `Origin` names this host.
#[tokio::test(flavor = "multi_thread")]
async fn the_apps_own_page_still_opens_the_socket() {
    let addr = serve(defender_config(&[])).await;
    let cookie = victim_session_cookie(addr).await;

    let outcome = open_feed(addr, &cookie, Some(&format!("http://{addr}"))).await;

    assert_eq!(outcome, Ok(format!("private data of {VICTIM}")));
}

/// A client that is not a browser sends no `Origin`. No browser can make that
/// request for a cross-site page, so it keeps working.
#[tokio::test(flavor = "multi_thread")]
async fn a_non_browser_client_without_origin_still_opens_the_socket() {
    let addr = serve(defender_config(&[])).await;
    let cookie = victim_session_cookie(addr).await;

    let outcome = open_feed(addr, &cookie, None).await;

    assert_eq!(outcome, Ok(format!("private data of {VICTIM}")));
}

/// An origin the app trusts with credentials in `[cors] allowed_origins` may
/// open the socket. Another origin still may not.
#[tokio::test(flavor = "multi_thread")]
async fn a_cors_allowed_origin_opens_the_socket_and_others_do_not() {
    let addr = serve(defender_config(&[PARTNER_ORIGIN])).await;
    let cookie = victim_session_cookie(addr).await;

    assert_eq!(
        open_feed(addr, &cookie, Some(PARTNER_ORIGIN)).await,
        Ok(format!("private data of {VICTIM}"))
    );
    assert_eq!(
        open_feed(addr, &cookie, Some(ATTACKER_ORIGIN)).await,
        Err(403)
    );
}

/// With CSRF off the app has chosen to accept cross-site requests, and the
/// handshake is not checked either.
#[tokio::test(flavor = "multi_thread")]
async fn with_csrf_off_the_handshake_is_not_checked() {
    let mut config = defender_config(&[]);
    config.security.csrf.enabled = false;
    let addr = serve(config).await;
    let cookie = victim_session_cookie(addr).await;

    let outcome = open_feed(addr, &cookie, Some(ATTACKER_ORIGIN)).await;

    assert_eq!(outcome, Ok(format!("private data of {VICTIM}")));
}
