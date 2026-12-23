//! `autumn-search` mounted on `wiki::models::Page` (`lib.rs::search_plugin`,
//! docs/guide/search.md) — proves the wiring end to end through the real app:
//!
//! 1. `POST /api/v1/pages` creates a page. `PageRepository`'s
//!    `commit_hooks = true` (src/repositories.rs) durably stages `PageHooks`'s
//!    `after_create_commit` (src/hooks.rs), which calls
//!    `autumn_search::enqueue_reindex_for` — composed alongside the existing
//!    slug/state-machine hooks, not replacing them.
//! 2. Running the enqueued job is what actually writes the plugin's index —
//!    proving the durable-queue path, not just a direct client call.
//! 3. `GET /api/v1/search` (routes/pages.rs) — the plugin-backed sibling of
//!    the hand-rolled `/search` route — finds the page, hydrated back into a
//!    real `Page` row.
//! 4. Deleting the page removes it from the index too
//!    (`after_delete_commit` → `enqueue_unindex_for`).
//!
//! Issue #2320's T3 Gap 6 asked for exactly this pairing: mount `autumn-search`
//! on `wiki`, the example that already carries `#[searchable]` FTS.
//!
//! **Requires Docker.** Run manually with:
//!
//! ```text
//! cargo test -p wiki --test search_plugin_integration -- --ignored --test-threads=1
//! ```

use std::future::Future;
use std::time::Duration;

use autumn_web::migrate::{EmbeddedMigrations, embed_migrations};
use autumn_web::test::{TestApp, TestClient, TestDb, drain_ready_repository_commit_hooks};
use diesel_async::AsyncPgConnection;
use diesel_async::pooled_connection::deadpool::Pool;

/// Bound every async step so a stuck one fails in seconds, not in the CI
/// job's 75-minute wall-clock timeout — a prior run of this test hung
/// indefinitely with no further output past "running 1 test" and had to be
/// killed by that outer timeout, which burned the whole job's budget without
/// saying where it was stuck. Each call site below names the step, so a
/// repeat failure pinpoints it directly from the panic message instead of
/// requiring another full CI round trip to bisect.
async fn with_timeout<F: Future>(secs: u64, what: &str, fut: F) -> F::Output {
    tokio::time::timeout(Duration::from_secs(secs), fut)
        .await
        .unwrap_or_else(|_| panic!("timed out after {secs}s waiting for: {what}"))
}

/// The wiki's own migrations.
const MIGRATIONS: EmbeddedMigrations = embed_migrations!();

/// The durable queue that `commit_hooks = true` (src/repositories.rs) stages
/// `PageHooks`'s `after_*_commit` intents into. An app that boots with
/// `.run()` gets it automatically. `TestApp` does not run it.
const COMMIT_HOOK_MIGRATIONS: EmbeddedMigrations =
    embed_migrations!("../../crates/autumn-web/repository_commit_hook_migrations");

/// Boot the real `wiki` app (`wiki::all_routes()`) with `autumn-search`
/// mounted (`wiki::search_plugin()`) on a new migrated database.
///
/// Returns the pool with the client: `run_commit_hooks` below drives
/// `drain_ready_repository_commit_hooks` with it. The client keeps the
/// database.
async fn boot() -> (TestClient, Pool<AsyncPgConnection>) {
    let db = TestDb::isolated(&[&MIGRATIONS, &COMMIT_HOOK_MIGRATIONS]).await;
    let pool = db.pool();

    let client = TestApp::new()
        .routes(wiki::all_routes())
        .with_isolated_db(db)
        .plugin(wiki::search_plugin())
        .build();

    (client, pool)
}

/// Search for "marmot" until the result page holds `expected` hits, and
/// return them. The index is written by a job, and `TestApp`'s in-process
/// worker runs jobs in the background, so one read can land before it.
async fn search_until(client: &TestClient, expected: usize) -> Vec<serde_json::Value> {
    loop {
        let body: serde_json::Value = client
            .get("/api/v1/search?q=marmot")
            .send()
            .await
            .assert_ok()
            .json();
        let content = body["content"].as_array().expect("content array").clone();
        if content.len() == expected {
            return content;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Run every ready durable commit hook to completion.
///
/// `commit_hooks = true` stages `PageHooks::after_*_commit`'s intent into
/// `autumn_repository_commit_hooks` inside the mutation's own transaction; a
/// served app drains that queue on a timer, which `TestApp` deliberately does
/// not start (see `drain_ready_repository_commit_hooks`'s own rustdoc). This
/// runs the actual hook body — the call to `autumn_search::enqueue_reindex_for`
/// / `enqueue_unindex_for` — which is itself just an enqueue: the reindex job
/// still needs `TestClient::perform_enqueued_jobs` to actually run.
async fn run_commit_hooks(pool: &Pool<AsyncPgConnection>) {
    drain_ready_repository_commit_hooks(pool, 16).await;
}

// `flavor = "multi_thread"`, not the default current-thread runtime:
// `TestApp::build()` runs a plugin's startup hook (here, `SearchPlugin`'s
// `ensure_indexes()`, real Postgres I/O via `.with_db(pool)`) by spawning an
// OS thread and synchronously `.join()`-ing it while that thread calls
// `Handle::block_on(hook)`. Under a current-thread runtime that join starves
// the runtime's own reactor — the one thread able to drive the pool's I/O is
// blocked waiting on the spawned thread, which is waiting on I/O nobody is
// polling — a permanent deadlock `tokio::time::timeout` cannot preempt,
// because it never gets a chance to run either. Two prior runs of this test
// hung for the full 75-minute CI job timeout with no output past "running 1
// test" before this was found. A multi-thread runtime keeps a worker free to
// drive the reactor while another thread blocks, which resolves it.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker (testcontainers)"]
async fn creating_a_page_makes_it_searchable_through_the_plugin() {
    let (client, pool) = with_timeout(
        60,
        "boot (container start + migrate + TestApp build)",
        boot(),
    )
    .await;

    // The index starts empty: no page exists yet.
    with_timeout(15, "GET /api/v1/search (before create)", async {
        client
            .get("/api/v1/search?q=marmot")
            .send()
            .await
            .assert_ok()
            .assert_json::<serde_json::Value, _>(|body| {
                assert_eq!(body["content"].as_array().expect("content array").len(), 0);
            });
    })
    .await;

    // Create a page through the real JSON API. `slug` is required by
    // `NewPage`'s shape but `PageHooks::before_create` (src/hooks.rs)
    // overwrites it from the title regardless of what is sent here.
    let created = with_timeout(15, "POST /api/v1/pages", async {
        client
            .post("/api/v1/pages")
            .json(&serde_json::json!({
                "title": "Marmot Husbandry",
                "slug": "placeholder",
                "body": "A field guide to keeping marmots happy and well fed.",
                "status": "published",
            }))
            .send()
            .await
    })
    .await;
    created.assert_status(201);
    let page_id = created.json::<serde_json::Value>()["id"]
        .as_i64()
        .expect("created page has an id");

    // No "still empty before the drain" check here: `TestApp` runs an
    // in-process job worker, and it performs the reindex job the hook enqueues
    // in the background, so the page can be indexed at any point from here on.

    with_timeout(
        30,
        "run_commit_hooks after create (drain_ready_repository_commit_hooks)",
        run_commit_hooks(&pool),
    )
    .await;
    let performed = with_timeout(
        15,
        "perform_enqueued_jobs after create",
        client.perform_enqueued_jobs(),
    )
    .await;
    performed.assert_all_succeeded();

    // Now the plugin-backed `/api/v1/search` finds it, hydrated into a real
    // `Page` row — not just a bare `{index, id, score}` hit.
    // The background worker may still be running its copy of the job, so wait
    // for the hit rather than read the index once.
    let content = with_timeout(
        15,
        "GET /api/v1/search (after reindex)",
        search_until(&client, 1),
    )
    .await;
    assert_eq!(content[0]["id"].as_i64(), Some(page_id));
    assert_eq!(content[0]["title"], "Marmot Husbandry");

    // Deleting the page removes it from the index too, once its own
    // durably-enqueued `after_delete_commit` job runs.
    with_timeout(15, "DELETE /api/v1/pages/{id}", async {
        client
            .delete(&format!("/api/v1/pages/{page_id}"))
            .send()
            .await
            .assert_status(204);
    })
    .await;
    with_timeout(
        30,
        "run_commit_hooks after delete (drain_ready_repository_commit_hooks)",
        run_commit_hooks(&pool),
    )
    .await;
    with_timeout(
        15,
        "perform_enqueued_jobs after delete",
        client.perform_enqueued_jobs(),
    )
    .await
    .assert_all_succeeded();

    // A deleted page must be removed from the index.
    with_timeout(
        15,
        "GET /api/v1/search (after delete)",
        search_until(&client, 0),
    )
    .await;
}
