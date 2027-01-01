//! Benchmark: signed-in users send files with a browser form, and the app
//! keeps them in its local blob store (`docs/guide/storage.md`).
//!
//! # Workload
//!
//! The upload form of `examples/reddit-clone` and `examples/cms`: a
//! hand-written `<form enctype="multipart/form-data">` with the hidden `_csrf`
//! field first, then a caption and the file. One round posts three files, a
//! 12 KB thumbnail, a 180 KB PDF and a 2.5 MB photo, and the handler saves
//! each with `MultipartField::save_to_blob_store`. The requests go through the
//! full router, CSRF check on, over a loopback connection that is kept alive.
//!
//! The client is a plain socket on the same thread. It sends 16 KB at a time
//! and lets the server run in between, because that is how a body arrives
//! over TLS (one record) or from a reverse proxy (one buffer).
//! Each answer must hold the SHA-256 of the file that was sent; anything else
//! panics.
//!
//! SHA-256 is the largest row of the profile. Valgrind hides the CPU's SHA
//! instructions, so the hash runs in software there and costs several times
//! what it costs in production.
//!
//! ```sh
//! scripts/bolt-profile.sh autumn-web/file_upload
//! ```
//!
//! `--rounds N` runs N rounds after one warm-up round.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use autumn_web::config::AutumnConfig;
use autumn_web::extract::Multipart;
use autumn_web::prelude::*;
use autumn_web::storage::{LocalBlobStore, SharedBlobStore, local::SigningKey};
use autumn_web::test::TestApp;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const FILES: [(&str, &str, usize); 3] = [
    ("thumb.webp", "image/webp", 12 * 1024),
    ("report.pdf", "application/pdf", 180 * 1024),
    ("photo.jpg", "image/jpeg", 2_500 * 1024),
];
const PIECE: usize = 16 * 1024;
const BOUNDARY: &str = "----WebKitFormBoundaryBolt7MA4YWxkTrZu0gW";
const TOKEN: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

static STORE: OnceLock<SharedBlobStore> = OnceLock::new();

#[post("/files/{key}")]
async fn save(key: Path<String>, mut form: Multipart) -> AutumnResult<String> {
    let store = STORE
        .get()
        .expect("the store is set before the first request");
    while let Some(field) = form.next_field().await? {
        if field.name() == Some("file") {
            let blob = field.save_to_blob_store(store.as_ref(), key.0).await?;
            return Ok(blob.etag.unwrap_or_default());
        }
    }
    Err(AutumnError::bad_request_msg("no file"))
}

/// The bytes of a file. Photos and PDFs are compressed, so every byte value is
/// about as frequent as the others (xorshift64, a fixed seed).
fn content(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state.to_le_bytes()[3]
        })
        .collect()
}

/// A request ready to send, and the answer it must get.
struct Upload {
    request: Vec<u8>,
    answer: String,
}

impl Upload {
    fn new(key: &str, kind: &str, len: usize) -> Self {
        let file = content(len);
        let mut body = format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"_csrf\"\r\n\r\n\
             {TOKEN}\r\n--{BOUNDARY}\r\nContent-Disposition: form-data; \
             name=\"caption\"\r\n\r\nFrom the offsite\r\n--{BOUNDARY}\r\n\
             Content-Disposition: form-data; name=\"file\"; filename=\"{key}\"\r\n\
             Content-Type: {kind}\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(&file);
        body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
        let mut request = format!(
            "POST /files/{key} HTTP/1.1\r\nhost: localhost\r\ncookie: autumn-csrf={TOKEN}\r\n\
             content-type: multipart/form-data; boundary={BOUNDARY}\r\ncontent-length: {}\r\n\r\n",
            body.len()
        )
        .into_bytes();
        request.append(&mut body);
        Self {
            request,
            answer: hex::encode(Sha256::digest(&file)),
        }
    }

    async fn send(&self, socket: &mut TcpStream) {
        for piece in self.request.chunks(PIECE) {
            socket.write_all(piece).await.expect("send");
            tokio::task::yield_now().await;
        }
        let mut answer = Vec::with_capacity(4096);
        loop {
            let read = socket.read_buf(&mut answer).await.expect("read");
            assert!(read > 0, "closed before the answer ended");
            let text = std::str::from_utf8(&answer).expect("a text answer");
            let Some((head, body)) = text.split_once("\r\n\r\n") else {
                continue;
            };
            assert!(head.starts_with("HTTP/1.1 200"), "{text}");
            if body.len() >= self.answer.len() {
                assert_eq!(body, self.answer, "the stored file");
                return;
            }
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rounds = args
        .iter()
        .position(|arg| arg == "--rounds")
        .and_then(|at| args.get(at + 1))
        .map_or(100, |n| n.parse().expect("--rounds needs a number"));
    let dir = tempfile::tempdir().expect("a temporary directory");

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async {
            let store = LocalBlobStore::new(
                "default",
                dir.path().to_path_buf(),
                "/_blobs",
                Duration::from_secs(300),
                SigningKey::new(b"file-upload-bench-key".to_vec()),
                vec![],
            )
            .expect("a store");
            assert!(STORE.set(Arc::new(store)).is_ok(), "the store is set once");

            let mut config = AutumnConfig {
                profile: Some("test".into()),
                ..AutumnConfig::default()
            };
            config.security.csrf.enabled = true;
            let router = TestApp::new()
                .config(config)
                .routes(routes![save])
                .build()
                .into_router();
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let address = listener.local_addr().expect("an address");
            tokio::spawn(async move { axum::serve(listener, router).await.expect("serve") });

            let uploads = FILES.map(|(key, kind, len)| Upload::new(key, kind, len));
            let mut socket = TcpStream::connect(address).await.expect("connect");
            // The first round holds every one-time cost, so `--rounds 0` is
            // the baseline of the rest.
            for _ in 0..=rounds {
                for upload in &uploads {
                    upload.send(&mut socket).await;
                }
            }
        });

    println!("uploaded {rounds} rounds");
}
