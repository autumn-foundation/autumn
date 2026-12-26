//! An x402-priced `#[ws]` route hands out sockets without charging for them.
//!
//! **Attacker:** a payment client that signs one valid payment.
//! **Defender:** an app that prices its `#[ws]` feed with
//! `[[aeo.paid_routes]]`. The guide promises that "a priced route never runs
//! free" and that "one payment works once".
//! **Flag:** an open socket the facilitator was never asked to settle.
//!
//! A priced `GET` is settled after its handler answers, so that a failed or
//! redirected page is not charged. A WebSocket handshake answers
//! `101 Switching Protocols`, which is not a `2xx`, but it is the paid answer:
//! everything the client bought arrives on that socket. If it goes out
//! unsettled, the client pays nothing, and the same signed payment opens the
//! next socket too.
//!
//! These tests run the app on a real TCP port, so the upgrade completes the way
//! it does in production.

#![cfg(all(feature = "ws", feature = "http-client"))]

use std::net::SocketAddr;

use autumn_web::aeo::commerce::{PaidRoute, decode_header, encode_header};
use autumn_web::config::AutumnConfig;
use autumn_web::prelude::*;
use autumn_web::test::TestApp;
use autumn_web::ws::{Message, WebSocket, WsHandler};
use futures::StreamExt as _;
use serde_json::json;
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderMap, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as WsError, Message as TMessage};

const PAID_DATA: &str = "paid-sentinel-ws-x402";

/// The product: a feed the client pays to open.
#[ws("/feed")]
async fn feed() -> impl WsHandler {
    |mut socket: WebSocket| async move {
        socket.send(Message::Text(PAID_DATA.into())).await.ok();
    }
}

fn priced_config() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.aeo.x402 = toml::from_str(
        r#"
        facilitator_url = "https://facilitator.example"
        pay_to = "0xabc"
        network = "eip155:84532"
        asset = "0xusdc"
        "#,
    )
    .expect("x402 config");
    config
        .aeo
        .paid_routes
        .push(PaidRoute::new("GET", "/feed", "10000"));
    config
}

async fn serve(app: TestApp) -> SocketAddr {
    let router = app.build().into_router();
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind ephemeral port");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });
    addr
}

/// Open `/feed`. `Ok` holds the handshake's headers and the first text frame,
/// `Err` the status and headers of a refusal.
async fn open_feed(
    addr: SocketAddr,
    payment: Option<&str>,
) -> Result<(HeaderMap, String), (u16, HeaderMap)> {
    let mut request = format!("ws://{addr}/feed")
        .into_client_request()
        .expect("client request");
    if let Some(payment) = payment {
        request.headers_mut().insert(
            "payment-signature",
            HeaderValue::from_str(payment).expect("payment header"),
        );
    }
    match tokio_tungstenite::connect_async(request).await {
        Ok((mut socket, response)) => match socket.next().await {
            Some(Ok(TMessage::Text(text))) => Ok((response.headers().clone(), text.to_string())),
            other => panic!("expected a text frame, got {other:?}"),
        },
        Err(WsError::Http(response)) => {
            Err((response.status().as_u16(), response.headers().clone()))
        }
        Err(other) => panic!("handshake failed without a response: {other}"),
    }
}

/// A payment signed for the challenge an unpaid handshake gets.
async fn signed_payment(addr: SocketAddr) -> String {
    let (status, headers) = open_feed(addr, None)
        .await
        .expect_err("an unpaid handshake is challenged");
    assert_eq!(status, 402);
    let challenge = headers["payment-required"].to_str().expect("ascii header");
    let required = decode_header(challenge).expect("challenge");
    encode_header(&json!({
        "x402Version": 2,
        "accepted": required["accepts"][0],
        "payload": { "signature": "0xsig" },
    }))
}

#[tokio::test]
async fn a_paid_socket_is_settled_and_its_payment_works_once() {
    let mut app = TestApp::new().config(priced_config()).routes(routes![feed]);
    let _verify = app
        .http_mock("x402")
        .post("/verify")
        .respond_with(200, json!({ "isValid": true }));
    let settle = app
        .http_mock("x402")
        .post("/settle")
        .respond_with(200, json!({ "success": true, "transaction": "0xtx" }));
    let addr = serve(app).await;
    let payment = signed_payment(addr).await;

    let (headers, frame) = open_feed(addr, Some(&payment))
        .await
        .expect("a paid handshake opens the socket");
    assert_eq!(frame, PAID_DATA);

    let replay = open_feed(addr, Some(&payment)).await;
    assert!(
        matches!(&replay, Err((402, _))),
        "one payment opened a second socket: {replay:?}"
    );
    settle.expect_called(1);
    let receipt = headers
        .get("payment-response")
        .and_then(|v| decode_header(v.to_str().ok()?))
        .expect("the handshake carries the receipt");
    assert_eq!(receipt["transaction"], "0xtx");
}

#[tokio::test]
async fn a_socket_whose_settlement_fails_never_opens() {
    let mut app = TestApp::new().config(priced_config()).routes(routes![feed]);
    let _verify = app
        .http_mock("x402")
        .post("/verify")
        .respond_with(200, json!({ "isValid": true }));
    let _settle = app
        .http_mock("x402")
        .post("/settle")
        .respond_with(200, json!({ "success": false, "errorReason": "no funds" }));
    let addr = serve(app).await;
    let payment = signed_payment(addr).await;

    let opened = open_feed(addr, Some(&payment)).await;
    assert!(
        matches!(&opened, Err((402, _))),
        "a payment that did not settle opened the socket: {opened:?}"
    );
}
