//! Benchmark: signed-in users download and play files that the app keeps in
//! its local blob store (`docs/guide/downloads.md`, "Serving a private stored
//! file behind auth").
//!
//! # Workload
//!
//! A media library behind the full router, on a real loopback connection that
//! is kept alive. One round is four requests:
//!
//! - `GET /files/{key}`: a 12 KB thumbnail, a 180 KB PDF and a 2.5 MB photo,
//!   through `Download::from_blob`;
//! - `GET /watch/{key}` with `Range: bytes=...`: the 1 MB slice a `<video>`
//!   element asks for when the user seeks in a 16 MB recording, through
//!   `Download::into_response_ranged`. Each round seeks to another place.
//!
//! The client is a plain socket on the same thread, so it adds only reads.
//! Each answer must have the right status, length, and bytes at both ends;
//! anything else panics.
//!
//! ```sh
//! scripts/bolt-profile.sh autumn-web/file_download
//!
//! # Syscalls per round: subtract the two counts.
//! strace -f -c "$BIN" --rounds 0
//! strace -f -c "$BIN" --rounds 100
//! ```
//!
//! `--rounds N` runs N rounds after one warm-up round.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use autumn_web::download::Download;
use autumn_web::prelude::*;
use autumn_web::reexports::axum::response::Response;
use autumn_web::reexports::http::HeaderMap;
use autumn_web::storage::{LocalBlobStore, SharedBlobStore, local::SigningKey};
use autumn_web::test::TestApp;
use bytes::Bytes;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const FILES: [(&str, &str, usize); 3] = [
    ("thumb.webp", "image/webp", 12 * 1024),
    ("report.pdf", "application/pdf", 180 * 1024),
    ("photo.jpg", "image/jpeg", 2_500 * 1024),
];
const VIDEO: (&str, usize) = ("talk.mp4", 16 * 1024 * 1024);
const SLICE: usize = 1024 * 1024;

static STORE: OnceLock<SharedBlobStore> = OnceLock::new();

fn blobs() -> &'static SharedBlobStore {
    STORE
        .get()
        .expect("the store is set before the first request")
}

#[get("/files/{key}")]
async fn file(key: Path<String>) -> AutumnResult<Download> {
    let name = key.0.clone();
    Ok(Download::from_blob(blobs(), key.0).await?.filename(name))
}

#[get("/watch/{key}")]
async fn watch(key: Path<String>, headers: HeaderMap) -> AutumnResult<Response> {
    Ok(Download::from_blob(blobs(), key.0)
        .await?
        .content_type("video/mp4")
        .inline()
        .into_response_ranged(&headers)
        .await)
}

/// The byte at `at` in every stored file. No period fits a power of two, so a
/// chunk that is lost or repeated moves the bytes after it.
fn byte_at(at: usize) -> u8 {
    u8::try_from(at % 251).expect("below 251")
}

struct Client {
    socket: TcpStream,
    buffer: Vec<u8>,
}

impl Client {
    /// Send one GET and read the whole answer. `from` is the offset in the
    /// file of the first body byte.
    async fn get(&mut self, path: &str, range: &str, status: &str, from: usize, len: usize) {
        let request =
            format!("GET {path} HTTP/1.1\r\nhost: localhost\r\naccept: */*\r\n{range}\r\n");
        self.socket
            .write_all(request.as_bytes())
            .await
            .expect("send");

        let mut filled = 0;
        let head_end = loop {
            let read = self
                .socket
                .read(&mut self.buffer[filled..])
                .await
                .expect("read");
            assert!(read > 0, "{path}: closed before the headers ended");
            filled += read;
            if let Some(at) = self.buffer[..filled]
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
            {
                break at + 4;
            }
        };
        let head = std::str::from_utf8(&self.buffer[..head_end]).expect("ASCII headers");
        assert!(head.starts_with(&format!("HTTP/1.1 {status}")), "{head}");
        assert!(
            head.contains(&format!("content-length: {len}\r\n")),
            "{head}"
        );

        let mut body = filled - head_end;
        if body > 0 {
            assert_eq!(self.buffer[head_end], byte_at(from), "{path}: first byte");
        }
        let mut last = self.buffer[filled - 1];
        while body < len {
            let read = self.socket.read(&mut self.buffer).await.expect("read");
            assert!(read > 0, "{path}: closed at byte {body} of {len}");
            assert_eq!(self.buffer[0], byte_at(from + body), "{path}: byte {body}");
            body += read;
            last = self.buffer[read - 1];
        }
        assert_eq!(body, len, "{path}: length");
        assert_eq!(last, byte_at(from + len - 1), "{path}: last byte");
    }

    async fn round(&mut self, round: usize) {
        for (key, _, size) in FILES {
            self.get(&format!("/files/{key}"), "", "200", 0, size).await;
        }
        let (key, size) = VIDEO;
        // Seek positions a player asks for: anywhere, not on a page boundary.
        let from = (round * 5_300_417) % (size - SLICE);
        let range = format!("range: bytes={from}-{}\r\n", from + SLICE - 1);
        self.get(&format!("/watch/{key}"), &range, "206", from, SLICE)
            .await;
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
            let store: SharedBlobStore = Arc::new(
                LocalBlobStore::new(
                    "default",
                    dir.path().to_path_buf(),
                    "/_blobs",
                    Duration::from_secs(300),
                    SigningKey::new(b"file-download-bench-key".to_vec()),
                    vec![],
                )
                .expect("a store"),
            );
            for (key, kind, size) in FILES.into_iter().chain([(VIDEO.0, "video/mp4", VIDEO.1)]) {
                let bytes: Vec<u8> = (0..size).map(byte_at).collect();
                store
                    .put(key, kind, Bytes::from(bytes))
                    .await
                    .expect("store a file");
            }
            assert!(STORE.set(store).is_ok(), "the store is set once");

            let router = TestApp::new()
                .routes(routes![file, watch])
                .build()
                .into_router();
            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let address = listener.local_addr().expect("an address");
            tokio::spawn(async move { axum::serve(listener, router).await.expect("serve") });

            let mut client = Client {
                socket: TcpStream::connect(address).await.expect("connect"),
                buffer: vec![0; 256 * 1024],
            };
            // The first round holds every one-time cost, so `--rounds 0` is
            // the baseline of the rest.
            client.round(0).await;
            for round in 1..=rounds {
                client.round(round).await;
            }
        });

    println!("downloaded {rounds} rounds");
}
