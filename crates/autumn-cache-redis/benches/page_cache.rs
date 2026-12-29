//! Benchmark: a public page answered from the whole-page cache
//! ([`CacheResponseLayer`]) of `docs/guide/fragment-caching.md`.
//!
//! The app is a small shop behind the layer: a listing of 48 products, a
//! detail page per product, and a JSON feed. The pages carry text outside
//! ASCII, as a shop's prices and names do.
//!
//! # Workload
//!
//! One request at a time, with a browser's headers: ten listings and nine
//! detail pages or feeds that are in the cache, then one URL that is not (a
//! new `utm_source`), so the handler runs and the page is stored. Each answer
//! is compared with the page the handler rendered; a wrong one panics.
//!
//! `--backend redis` (the default) keeps the pages in Redis, as an app with
//! more than one replica does. `--backend moka` keeps them in the process.
//!
//! Needs a Redis at `REDIS_URL` (default `redis://127.0.0.1:6379`). The bench
//! drops the keys under the prefix `bolt_page_cache` there.
//!
//! ```sh
//! redis-server --daemonize yes --save ''
//! scripts/bolt-profile.sh autumn-cache-redis/page_cache
//! ```

use std::fmt::Write as _;
use std::hint::black_box;
use std::sync::Arc;

use autumn_cache_redis::RedisCache;
use autumn_web::cache::{Cache, CacheResponseLayer, MokaCache};
use autumn_web::reexports::axum::Router;
use autumn_web::reexports::axum::body::{Body, to_bytes};
use autumn_web::reexports::axum::extract::Path;
use autumn_web::reexports::axum::http::{Request, StatusCode, header};
use autumn_web::reexports::axum::response::{Html, IntoResponse};
use autumn_web::reexports::axum::routing::get;
use tower::ServiceExt as _;

const PRODUCTS: usize = 48;

const HEADERS: &[(&str, &str)] = &[
    ("host", "shop.example.com"),
    (
        "accept",
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
    ),
    ("accept-language", "en-GB,en;q=0.7"),
    ("accept-encoding", "gzip, deflate, br, zstd"),
    (
        "user-agent",
        "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
    ),
];

fn page(title: &str, body: &str) -> Html<String> {
    Html(format!(
        r#"<!DOCTYPE html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>{title} · Café Müller</title><link rel="stylesheet" href="/static/css/autumn.css"></head><body class="bg-stone-50 text-stone-900"><nav class="flex gap-4 p-4 border-b"><a href="/">Shop</a><a href="/about">About</a><a href="/contact">Contact</a></nav><main class="mx-auto max-w-5xl p-6">{body}</main><footer class="p-6 text-sm">© Café Müller. Prices include VAT.</footer></body></html>"#
    ))
}

fn card(id: usize) -> String {
    let pounds = 5 + id % 17;
    format!(
        r#"<article id="product-{id}" class="rounded border bg-white p-4 shadow-sm"><img src="/static/products/{id}.webp" alt="Bag of roast {id}" width="320" height="240"><h2 class="mt-2 text-lg font-semibold"><a href="/products/{id}">House roast № {id}</a></h2><p class="text-sm text-stone-600">Washed &amp; sun-dried beans with notes of cherry, cacao and &quot;burnt&quot; sugar.</p><p class="mt-2 font-mono">£{pounds}.50</p></article>"#
    )
}

const PUBLIC: [(header::HeaderName, &str); 1] = [(header::CACHE_CONTROL, "public, max-age=60")];

async fn listing() -> impl IntoResponse {
    let cards: String = (0..PRODUCTS).map(card).collect();
    let body = format!(
        r#"<h1 class="text-2xl font-bold">Fresh this week</h1><div class="grid grid-cols-3 gap-4">{cards}</div>"#
    );
    (PUBLIC, page("Fresh this week", &body))
}

async fn detail(Path(id): Path<usize>) -> impl IntoResponse {
    let mut body = card(id);
    for lot in 1..=12 {
        let _ = write!(
            body,
            r#"<p class="mt-4 leading-relaxed">Lot {lot} was picked by hand at 1,900 m, fermented for 36 hours and dried on raised beds. Brew it at 94 °C with 16 g of water to each gram of coffee.</p>"#
        );
    }
    (PUBLIC, page("House roast", &body))
}

async fn feed() -> impl IntoResponse {
    let items: Vec<_> = (0..PRODUCTS)
        .map(|id| {
            serde_json::json!({
                "id": id,
                "name": format!("House roast № {id}"),
                "price": { "amount": 550 + id * 100, "currency": "GBP" },
                "url": format!("https://shop.example.com/products/{id}"),
            })
        })
        .collect();
    autumn_web::Json(serde_json::json!({ "items": items }))
}

fn arg(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    args.find(|arg| arg == name).and_then(|_| args.next())
}

fn routes() -> Router {
    Router::new()
        .route("/products", get(listing))
        .route("/products/{id}", get(detail))
        .route("/feed.json", get(feed))
}

async fn answer(app: &Router, uri: &str) -> autumn_web::reexports::axum::body::Bytes {
    let mut request = Request::get(uri);
    for (name, value) in HEADERS {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::empty()).expect("a valid request");
    let response = app.clone().oneshot(request).await.expect("infallible");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(response.headers().contains_key(header::CONTENT_TYPE));
    to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("a whole body")
}

/// The path of request `n`, and whether its URL is new to the cache.
fn path(n: usize) -> (String, bool) {
    match n % 20 {
        19 => ("/products".to_owned(), true),
        step if step % 2 == 0 => ("/products".to_owned(), false),
        9 => ("/feed.json".to_owned(), false),
        step => (format!("/products/{step}"), false),
    }
}

async fn run(requests: usize, backend: String) {
    let store: Arc<dyn Cache> = match backend.as_str() {
        "moka" => Arc::new(MokaCache::new(10_000, None)),
        "redis" => {
            let url =
                std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_owned());
            let cache = RedisCache::connect(&url, "bolt_page_cache")
                .await
                .expect("REDIS_URL must point at a scratch Redis");
            Arc::new(cache)
        }
        other => panic!("--backend is redis or moka, not {other}"),
    };
    store.clear();
    let origin = routes();
    let app = routes().layer(CacheResponseLayer::from_shared(Arc::clone(&store)));

    // The first 20 requests fill the cache and hold every one-time cost, so
    // `--requests 0` is the baseline of the rest.
    let mut expected = std::collections::HashMap::new();
    for n in 0..20 {
        let (path, _) = path(n);
        if !expected.contains_key(&path) {
            expected.insert(path.clone(), answer(&origin, &path).await);
        }
        assert_eq!(answer(&app, &path).await, expected[&path]);
    }
    for n in 0..requests {
        let (path, new) = path(n);
        let uri = if new {
            format!("{path}?utm_source=mail-{n}")
        } else {
            path.clone()
        };
        let body = answer(&app, &uri).await;
        assert!(body == expected[&path], "{uri}: a wrong page");
        black_box(body);
    }
    store.clear();
}

fn main() {
    let requests = arg("--requests").map_or(200, |n| n.parse().expect("--requests needs a number"));
    let backend = arg("--backend").unwrap_or_else(|| "redis".to_owned());
    // The Redis cache blocks in place, which needs the multi-thread runtime.
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(async move {
            // On a worker thread, as a request is.
            tokio::spawn(run(requests, backend))
                .await
                .expect("the workload finishes");
        });
}
