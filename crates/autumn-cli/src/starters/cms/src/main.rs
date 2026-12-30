//! Autumn CMS — a WordPress-core-parity content management system.
//!
//! Run it:
//!
//! ```bash
//! docker compose up -d   # Postgres
//! autumn migrate
//! autumn dev             # http://localhost:3000
//! ```
//!
//! The first account to register owns the site (Administrator). Everything
//! after that is done from `/admin`.

use autumn_web::migrate::{EmbeddedMigrations, embed_migrations};
use autumn_web::prelude::*;

const MIGRATIONS: EmbeddedMigrations = embed_migrations!();

// glibc malloc takes a lock when one thread frees memory that another thread
// allocated, and async tasks move between threads. mimalloc does not.
// To use the system allocator, delete this and the `mimalloc` dependency.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[autumn_web::main]
async fn main() {
    // Registrations happen before the router is built, which is what makes a
    // custom post type appear in the admin menu, the router and the REST API
    // at once — the whole point of a registry.
    {{crate_name}}::bootstrap();

    autumn_web::app()
        .migrations(MIGRATIONS)
        // The settings read is memoized per process (see
        // `settings::cached_settings`); this is the backend it lives in. Swap
        // in the Redis backend to share it across replicas.
        .with_cache_backend(autumn_web::cache::MokaCache::new(1_000, None))
        .routes({{crate_name}}::all_routes())
        .tasks(tasks![{{crate_name}}::tasks::publish_scheduled])
        .one_off_tasks(one_off_tasks![{{crate_name}}::seed::seed_demo_content])
        .run()
        .await;
}
