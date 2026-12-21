//! A stored upload's `Content-Type` that Autumn reads as one type and a
//! browser reads as `text/html`.
//!
//! **Attacker:** any user the app lets upload a file, for example a signed-up
//! member attaching a cover image to their own post.
//! **Defender:** an app that stores uploads the way `storage.md` shows:
//! a `Multipart` handler that calls `save_to_blob_store` on the local backend,
//! then hands out the blob's signed URL. Either with no MIME policy and a
//! check of the stored type before it links the file (what
//! `autumn generate scaffold … cover:Attachment` emits), or with
//! `security.upload.allowed_mime_types`, which `storage.md` says to set
//! "whenever uploads come from untrusted users".
//! **Flag:** a URL on the app's own origin that the browser renders as HTML.
//!
//! The local backend serves a blob from the app's origin with the content type
//! it was stored under. `save_to_blob_store` stored the client's part header
//! verbatim. Autumn reads a media type's essence by cutting at the first `;`,
//! but a browser splits the header on commas outside quoted strings, honours
//! `\` escapes inside them, and takes the last value that parses
//! (Fetch, "extract a MIME type"). The `mime` crate that parsed the part header
//! does not honour `\` escapes. So
//! `image/png; x="\"; y="a,text/html;z="` is `image/png` to Autumn and
//! `text/html` to Chromium, and a page on the app's origin can load the app's
//! own scripts, which the default `script-src 'self'` allows.
//!
//! The fix stores and serves the essence alone when a type carries anything a
//! browser could read differently, so every reader sees one type.

#![cfg(all(feature = "multipart", feature = "storage"))]

use std::time::Duration;

use autumn_web::config::AutumnConfig;
use autumn_web::extract::Multipart;
use autumn_web::storage::{BlobStore, LocalBlobStore, local::SigningKey};
use autumn_web::test::{TestApp, TestClient};

/// The header Autumn reads as `image/png` and Chromium as `text/html`.
const SPLIT_PNG: &str = r#"image/png; x="\"; y="a,text/html;z=""#;

/// The same trick on a type an allow-list admits without a magic-byte match.
const SPLIT_TEXT: &str = r#"text/plain; x="\"; y="a,text/html;z=""#;

/// Does not start with `<`, so it is not refused as markup, and a browser
/// still parses the rest as HTML.
const PAYLOAD: &[u8] = b"x<html><body><b id=flag>attacker-sentinel-upload-ct</b></body></html>";

const BOUNDARY: &str = "WARDEN-BOUNDARY";

/// The media type essence a browser uses for a `Content-Type` value: split on
/// commas outside quoted strings (with `\` escapes inside them), and take the
/// last value whose essence is `token/token`. Checked against Chromium for the
/// two headers above.
fn browser_essence(header: &str) -> Option<String> {
    let mut values = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    let mut escaped = false;
    for c in header.chars() {
        if quoted {
            current.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = false;
            }
        } else if c == ',' {
            values.push(std::mem::take(&mut current));
        } else {
            if c == '"' {
                quoted = true;
            }
            current.push(c);
        }
    }
    values.push(current);

    let is_token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
    };
    values.iter().rev().find_map(|value| {
        let essence = value.split(';').next().unwrap_or("").trim();
        let (ty, sub) = essence.split_once('/')?;
        (is_token(ty) && is_token(sub)).then(|| essence.to_ascii_lowercase())
    })
}

/// What Autumn's own checks read: the text before the first `;`.
fn autumn_essence(header: &str) -> String {
    header
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn multipart_body(declared: &str) -> Vec<u8> {
    let mut body = Vec::new();
    body.extend_from_slice(format!("--{BOUNDARY}\r\n").as_bytes());
    body.extend_from_slice(
        b"Content-Disposition: form-data; name=\"cover\"; filename=\"cover.png\"\r\n",
    );
    body.extend_from_slice(format!("Content-Type: {declared}\r\n\r\n").as_bytes());
    body.extend_from_slice(PAYLOAD);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

fn store(root: &std::path::Path) -> LocalBlobStore {
    LocalBlobStore::new(
        "default",
        root.to_path_buf(),
        "/_blobs",
        Duration::from_secs(300),
        SigningKey::new(b"warden-upload-ct-key".to_vec()),
        vec![],
    )
    .expect("local blob store")
}

/// The app: one upload route that stores the file as `storage.md` shows, plus
/// the local backend's serving route. Answers with the blob's signed URL and
/// the content type the store recorded.
fn app(store: &LocalBlobStore, config: AutumnConfig) -> TestClient {
    let upload_store = store.clone();
    let upload = axum::Router::new().route(
        "/upload",
        axum::routing::post(move |mut form: Multipart| {
            let store = upload_store.clone();
            async move {
                let field = form
                    .next_field()
                    .await?
                    .ok_or_else(|| autumn_web::AutumnError::bad_request_msg("no file"))?;
                let blob = field.save_to_blob_store(&store, "covers/1").await?;
                let url = store
                    .presigned_url(&blob.key, Duration::from_secs(300))
                    .await
                    .map_err(|e| {
                        autumn_web::AutumnError::internal_server_error_msg(e.to_string())
                    })?;
                Ok::<_, autumn_web::AutumnError>(format!("{url}\n{}", blob.content_type))
            }
        }),
    );
    TestApp::new()
        .config(config)
        .merge(upload)
        .merge(autumn_web::storage::local::serve_router(store))
        .build()
}

/// Upload with `declared` as the part's type, then fetch the signed URL the
/// way a browser navigating to it would. Returns (recorded type, served type).
async fn upload_and_fetch(config: AutumnConfig, declared: &str) -> (String, String) {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path());
    let client = app(&store, config);

    let uploaded = client
        .post("/upload")
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(multipart_body(declared))
        .send()
        .await;
    uploaded.assert_status(200);
    let text = uploaded.text();
    let (url, recorded) = text.split_once('\n').expect("url and type");

    let served = client.get(url).send().await;
    served.assert_status(200);
    let served_type = served
        .header("content-type")
        .expect("served content type")
        .to_owned();
    (recorded.to_owned(), served_type)
}

/// The scaffold's shape: no MIME policy, and the app links a stored file only
/// when Autumn reads its type as inert. The type it checks must be the type
/// the browser renders.
#[tokio::test]
async fn a_linkable_upload_is_not_served_as_html() {
    let (recorded, served) = upload_and_fetch(AutumnConfig::default(), SPLIT_PNG).await;

    assert_eq!(
        autumn_essence(&recorded),
        "image/png",
        "the recorded type passes an essence check such as the scaffold's"
    );
    assert_eq!(
        browser_essence(&served).as_deref(),
        Some(autumn_essence(&recorded).as_str()),
        "served Content-Type {served:?} must mean to a browser what the recorded \
         type {recorded:?} means to Autumn"
    );
}

/// `storage.md`'s advice for untrusted uploads: an allow-list. A type it
/// admits must be the type the browser renders.
#[tokio::test]
async fn an_allow_listed_text_upload_is_not_served_as_html() {
    let mut config = AutumnConfig::default();
    config.security.upload.allowed_mime_types = vec!["text/plain".to_owned()];

    let (recorded, served) = upload_and_fetch(config, SPLIT_TEXT).await;

    assert_eq!(autumn_essence(&recorded), "text/plain");
    assert_eq!(
        browser_essence(&served).as_deref(),
        Some("text/plain"),
        "served Content-Type {served:?} must be text/plain to a browser"
    );
}

/// A blob stored with the split type before this fix, or by an app that
/// passes a part's raw header to `BlobStore::put` itself (as a `FormFile`
/// handler can), is cut on the way out.
#[tokio::test]
async fn a_blob_already_stored_with_a_split_type_is_not_served_as_html() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path());
    store
        .put("covers/old", SPLIT_PNG, bytes::Bytes::from_static(PAYLOAD))
        .await
        .expect("put");
    let url = store
        .presigned_url("covers/old", Duration::from_secs(300))
        .await
        .expect("url");
    let client = app(&store, AutumnConfig::default());

    let served = client.get(&url).send().await;
    served.assert_status(200);
    let served = served.header("content-type").expect("content type");
    assert_eq!(
        browser_essence(served).as_deref(),
        Some("image/png"),
        "{served:?}"
    );
}

/// `Download::from_blob` answers from the app's own routes with the blob's
/// stored type when the handler names none, so it takes the same cut.
#[tokio::test]
async fn a_download_of_a_split_type_blob_is_not_served_as_html() {
    let dir = tempfile::tempdir().expect("tempdir");
    let store = store(dir.path());
    store
        .put("covers/old", SPLIT_PNG, bytes::Bytes::from_static(PAYLOAD))
        .await
        .expect("put");
    let shared: autumn_web::storage::SharedBlobStore = std::sync::Arc::new(store);
    let route = axum::Router::new().route(
        "/cover",
        axum::routing::get(move || {
            let shared = shared.clone();
            async move {
                autumn_web::download::Download::from_blob(&shared, "covers/old")
                    .await
                    .map(autumn_web::download::Download::inline)
                    .map_err(|e| autumn_web::AutumnError::internal_server_error_msg(e.to_string()))
            }
        }),
    );
    let client = TestApp::new().merge(route).build();

    let served = client.get("/cover").send().await;
    served.assert_status(200);
    let served = served.header("content-type").expect("content type");
    assert_eq!(
        browser_essence(served).as_deref(),
        Some("image/png"),
        "{served:?}"
    );
}

/// Plain types and their simple parameters still round-trip unchanged.
#[tokio::test]
async fn a_plain_declared_type_is_served_as_declared() {
    let (recorded, served) =
        upload_and_fetch(AutumnConfig::default(), "text/plain; charset=utf-8").await;
    assert_eq!(recorded, "text/plain; charset=utf-8");
    assert_eq!(served, "text/plain; charset=utf-8");
}

/// The test's model of the browser agrees with the Chromium run recorded in
/// the ledger entry.
#[test]
fn browser_essence_matches_chromium() {
    assert_eq!(browser_essence(SPLIT_PNG).as_deref(), Some("text/html"));
    assert_eq!(browser_essence(SPLIT_TEXT).as_deref(), Some("text/html"));
    assert_eq!(
        browser_essence(r#"image/png; x="a,text/html""#).as_deref(),
        Some("image/png")
    );
    assert_eq!(browser_essence("text/plain").as_deref(), Some("text/plain"));
}
