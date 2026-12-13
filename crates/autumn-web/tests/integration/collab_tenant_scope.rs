//! Live collaborative documents never cross tenants.
//!
//! Attacker: a signed-in member of tenant B, on an app that enables
//! `[tenancy]`, keeps each tenant's rows on its own shard or database file
//! (`docs/guide/sharding.md`, `docs/guide/sqlite-fleet.md`: ids are
//! shard-local, so tenant A's note 1 and tenant B's note 1 both exist), and
//! serves a `#[collaborative]` field exactly as `docs/guide/collaboration.md`
//! shows: authorize the record, then `hub.open_with(&doc_key("notes", id,
//! "body"), seed)`.
//!
//! Defender: the collaboration hub. Its siblings that fan data out by key
//! already carry the tenant: `Notifications::topic` is
//! `notifications:{tenant}:{recipient}` inside a tenant scope, and a
//! `tenant_scoped` repository broadcasts on `tenant:{id}:{table}`.
//!
//! Flag: tenant B, opening its own note 1, must be shown tenant B's text and
//! must not edit tenant A's live document.

#![cfg(all(feature = "collab", feature = "presence"))]

use std::net::SocketAddr;
use std::time::Duration;

use autumn_web::collab::hub::{doc_key, serve_socket};
use autumn_web::collab::{CollabClientMessage, CollabHub, CollabServerMessage, CollabText};
use autumn_web::config::AutumnConfig;
use autumn_web::extract::Path;
use autumn_web::prelude::*;
use autumn_web::tenancy::Tenant;
use autumn_web::test::TestApp;
use autumn_web::ws::{WebSocket, WsHandler};
use futures::{SinkExt, StreamExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message as TMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const TENANT_A_SENTINEL: &str = "tenant-a-sentinel-collab";
const TENANT_B_TEXT: &str = "tenant b own note";

/// Each tenant's notes, as a per-tenant shard would hold them: ids start at
/// 1 in every tenant. Returns `None` for a note the tenant does not own.
fn load_note_for(tenant: &str, id: i64) -> Option<&'static str> {
    match (tenant, id) {
        ("tenant-a", 1) => Some(TENANT_A_SENTINEL),
        ("tenant-b", 1) => Some(TENANT_B_TEXT),
        _ => None,
    }
}

/// The handler from `docs/guide/collaboration.md`, "Serve a live session":
/// authorize the record, load it, then open the document.
#[ws("/notes/{id}/collab")]
#[public]
async fn collaborate(hub: CollabHub, tenant: Tenant, id: Path<i64>) -> impl WsHandler {
    let note_id = *id;
    let doc = load_note_for(tenant.0.as_str(), note_id).and_then(|body| {
        hub.open_with(&doc_key("notes", note_id, "body"), || {
            CollabText::from_text("seed", body).expect("seed text")
        })
        .ok()
    });
    move |socket: WebSocket| async move {
        let Some(doc) = doc else { return };
        serve_socket(&doc, "editor".to_owned(), "Editor", socket).await;
    }
}

fn tenancy_config() -> AutumnConfig {
    let mut config = AutumnConfig::default();
    config.tenancy.enabled = true;
    "subdomain".clone_into(&mut config.tenancy.source);
    config.tenancy.base_domain = Some("example.test".to_owned());
    config.security.trusted_hosts.hosts = vec![
        "tenant-a.example.test".to_owned(),
        "tenant-b.example.test".to_owned(),
    ];
    config
}

async fn serve() -> SocketAddr {
    let router = TestApp::new()
        .config(tenancy_config())
        .routes(routes![collaborate])
        .build()
        .into_router();
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });
    tokio::time::sleep(Duration::from_millis(20)).await;
    addr
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn connect_as(addr: SocketAddr, tenant: &str, note: i64) -> Socket {
    let mut request = format!("ws://{addr}/notes/{note}/collab")
        .into_client_request()
        .expect("client request");
    request.headers_mut().insert(
        "host",
        format!("{tenant}.example.test")
            .parse()
            .expect("host header"),
    );
    let (stream, response) = tokio_tungstenite::connect_async(request)
        .await
        .expect("ws connect");
    assert_eq!(response.status().as_u16(), 101);
    stream
}

async fn snapshot_text(socket: &mut Socket) -> String {
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(5), socket.next())
            .await
            .expect("a snapshot arrives")
            .expect("stream open")
            .expect("no error");
        if let TMessage::Text(text) = frame
            && let Ok(CollabServerMessage::Snapshot { elems, .. }) =
                serde_json::from_str::<CollabServerMessage>(&text)
        {
            return elems.iter().map(|e| e.ch).collect();
        }
    }
}

/// Tenant B opens its own note 1 while tenant A is editing tenant A's note 1.
#[tokio::test(flavor = "multi_thread")]
async fn a_tenant_never_joins_another_tenants_live_document() {
    let addr = serve().await;

    let mut alice = connect_as(addr, "tenant-a", 1).await;
    assert_eq!(snapshot_text(&mut alice).await, TENANT_A_SENTINEL);

    let mut bob = connect_as(addr, "tenant-b", 1).await;
    let bob_sees = snapshot_text(&mut bob).await;
    assert!(
        !bob_sees.contains(TENANT_A_SENTINEL),
        "tenant B was served tenant A's live document: {bob_sees:?}"
    );
    assert_eq!(bob_sees, TENANT_B_TEXT, "tenant B sees its own note");

    // Tenant B's edit must not reach tenant A's editor.
    bob.send(TMessage::Text(
        serde_json::to_string(&CollabClientMessage::Insert {
            after: None,
            text: "X".to_owned(),
        })
        .expect("encode")
        .into(),
    ))
    .await
    .expect("bob sends");
    let leaked = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            match alice.next().await {
                Some(Ok(TMessage::Text(text)))
                    if matches!(
                        serde_json::from_str::<CollabServerMessage>(&text),
                        Ok(CollabServerMessage::Ops { .. })
                    ) =>
                {
                    return text.to_string();
                }
                Some(Ok(_)) => {}
                _ => std::future::pending::<()>().await,
            }
        }
    })
    .await;
    assert!(
        leaked.is_err(),
        "tenant B's edit reached tenant A's document: {leaked:?}"
    );

    alice.close(None).await.ok();
    bob.close(None).await.ok();
}
