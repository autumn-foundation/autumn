//! `cargo xtask coverage <lane>`: the instrumented runs of one leg of the
//! `coverage` job of `ci.yml`.
//!
//! Each lane cleans the llvm-cov tree, runs its legs with `--no-report` and
//! writes `lcov.info`. The job uploads that file under the flag of its lane.
//! A run with a pass-count check fails when its filter matches no test:
//! `cargo llvm-cov` exits 0 when a filter matches nothing, so a rename would
//! leave the leg green and measure nothing. `$PG_FEATURES` and
//! `$NO_JWT_PUSH` in a run are the feature lists below.

use std::path::Path;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};

use crate::feature_lanes::{Run, exit, ran, ran_exactly, run_logged};

/// Every autumn-web feature except `sqlite`, for the `$PG_FEATURES` runs.
///
/// It is the coverage sibling of `autumn_web_semver_features` in
/// `scripts/check-semver.sh`. Both leave out `sqlite` on purpose, to avoid
/// the backend flip described on the `workspace` lane. Keep that exclusion
/// in sync. Coverage is not bound by the crates.io baseline, so this list is
/// a superset: it adds `collab`, `offline-sync`, `embed-assets`, `tls`, `acme`,
/// `managed-pg*`, `system-tests`, `test-support` and others.
pub const PG_FEATURES: &str = "ws,presence,collab,flash,cache-moka,maud,htmx,multipart,tailwind,http-client,oauth2,webauthn,openapi,mcp,webmcp,markdown,constela,db,offline-sync,test-support,telemetry-otlp,redis,i18n,embed-assets,storage,variants,reporting,mail,inbound-mail,inbound-mailgun,inbound-ses,seed,system-info,csv,pdf,system-tests,managed-pg,managed-pg-bundled,tls,acme,http3,iroh,plugin-sandbox";

/// The catch-all lane: every workspace crate except the two that own a
/// `sqlite` feature.
const WORKSPACE: &[Run] = &[
    exit("cargo llvm-cov clean --workspace"),
    // `--all-features` on a `--workspace` run is structurally unsafe here.
    // Only two workspace members own a `sqlite` feature — autumn-web and
    // autumn-cli (`sqlite = ["autumn-web/sqlite", ...]`). Under
    // `--all-features`, autumn-cli's `sqlite` forwards to `autumn-web/sqlite`
    // and — through GLOBAL cargo feature unification — flips the SHARED
    // autumn-web dependency's `db::RuntimeConnection` alias to the SQLite
    // backend for the ENTIRE graph. Every Pg-assuming crate then fails to
    // compile with E0308 (they pin diesel `postgres` and use
    // `#[model]`/`Jsonb`/`AsyncPgConnection`): autumn-web's lib itself
    // (#1614), autumn-admin-plugin, autumn-media-plugin, and the example
    // apps. Cargo has no "all-features except one crate feature" flag, and
    // excluding victim crates one-by-one is whack-a-mole. Instead exclude
    // the two crates that OWN a `sqlite` feature so NO selected package can
    // turn the flip on; each is covered by a lane of its own:
    // - autumn-web: the `autumn-web` lane, with `$PG_FEATURES`.
    // - autumn-cli: its `postgres`/`sqlite` backends are MUTUALLY
    // EXCLUSIVE ("NEVER `--all-features`", per crates/autumn-cli/Cargo.toml),
    // so it can never be part of an `--all-features` build at all; it is
    // covered by the `db-ignored` lane's `-p autumn-cli` legs.
    // With both feature-owners excluded the catch-all resolves autumn-web
    // to Postgres, so autumn-admin-plugin / autumn-media-plugin / the
    // example apps compile again and need NO exclusion.
    exit(
        "cargo llvm-cov --workspace --exclude autumn-web --exclude autumn-cli --all-features --no-report",
    ),
    exit("cargo llvm-cov report --lcov --output-path lcov.info"),
];

/// autumn-web with the Postgres feature set.
const AUTUMN_WEB: &[Run] = &[
    exit("cargo llvm-cov clean --workspace"),
    // Build `integration_tests` first and alone, as `test-build` does. Its
    // rustc peaks at about 13.2 GB, and the hosted runner has 16 GB. Built
    // beside the lib tests and the other test binaries, the host reclaims
    // the runner mid-build: exit 143, "The runner has received a shutdown
    // signal", about 20 minutes in, with no error from cargo. The filter
    // names no test, so this leg only builds; the leg below reuses the
    // binary (same package, features and target dir).
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --exact build_integration_tests_alone"#,
    ),
    // `--skip compile_fail::`, the same skip the `test` job uses, for a
    // reason specific to coverage: a trybuild case compiles its fixture
    // as a separate crate in a NESTED cargo process, which this run does
    // not instrument, so the whole module contributes no coverage signal
    // at all. It is not free, either — it was 1066s of this lane, and it
    // writes ~16 GB into `target/tests/trybuild` (measured on the
    // trybuild shards, which drop that tree afterwards for exactly this
    // reason) on top of an instrumented tree that is already the most
    // disk-hungry build in the workflow. It failed here as `31 of 31
    // tests failed` while `Trybuild pass_b` was green in the same run, so
    // the fixtures are fine and this was an artifact of the environment,
    // not a regression. `compile_fail::` still runs, and still gates
    // merge, in the four `trybuild` shards.
    //
    // `--skip sim_` for the SECOND reason the `test` job skips it, and it
    // is this lane's own doing: dropping `compile_fail::` above frees the
    // libtest thread pool exactly the way pulling trybuild into its own
    // job did, and the `sim_*` determinism tests fail under that
    // concurrency (`sim_retry_storm`, `sim_fault_plan` — see the `Run the
    // simulation suite single-threaded` step). Before that skip this lane
    // still ran trybuild, so the simulations were trickling through its
    // gaps and never saw full parallelism. Skipping trybuild without
    // skipping `sim_` would hand this lane the known-flaky execution mode
    // and let it fail otherwise-green PRs.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" -- --skip compile_fail:: --skip sim_"#,
    ),
    // The same subset, single-threaded, still instrumented — so coverage
    // keeps the `sim_*` modules rather than trading a flake for a hole.
    // No rebuild: same package, same features, same target dir, so this
    // re-runs binaries the step above already built.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" -- sim_ --test-threads=1"#,
    ),
    exit("cargo llvm-cov report --lcov --output-path lcov.info"),
];

/// The `plugin-sandbox` and `sqlite` legs, which flip features.
const SANDBOX_SQLITE: &[Run] = &[
    exit("cargo llvm-cov clean --workspace"),
    // The plugin-sandbox suites have their own merge-blocking test lane
    // in `test-features`; without a coverage leg the whole module is
    // instrumented and never executed, which reads as a large new
    // uncovered surface.
    //
    // The test-name filter goes after `--`, unlike the `cargo test` lane
    // where it is a bare positional. `cargo llvm-cov` has its own
    // subcommands (`report`, `clean`, `nextest`, …), so a bare word in
    // that position is read as one:
    // error: unrecognized subcommand plugin_sandbox
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "plugin-sandbox,test-support" --lib -- plugin_sandbox"#,
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "plugin-sandbox,test-support" --test integration_tests -- plugin_sandbox"#,
    ),
    // Explicit sqlite+mail lane (#1614). It compiles autumn-web with the
    // `sqlite` and `mail` features, so `DbSuppressionStore` keeps
    // building on SQLite. The lane uses `-p autumn-web` only. This keeps
    // the SQLite flip away from the Postgres-only workspace crates. It
    // runs one named `[[test]]` target to stay narrow. The
    // `sqlite-runtime` job runs the lib unit tests. They are not
    // measured for coverage here.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,mail" --test sqlite_boot_serve"#,
    ),
    // The sqlite URI helpers in `db.rs` (#3032) are covered by lib unit
    // tests only. Without this leg their lines are instrumented and
    // never run, so Codecov reads them as uncovered. A name filter keeps
    // the leg narrow.
    // The SQLite database fleet (ADR 0019) is sqlite-only too: its runtime
    // and per-database replication (`db::fleet`, `db::fleet_replication`)
    // and the boot wiring are measured by the same leg, so no second
    // lib-test build.
    // `db::sqlite_types::` (#2582) measures the `SQLite` wrappers' schema
    // impls and their unit tests.
    // `mail::db_suppression::` (#2697) measures the SQLite suppression store.
    // `db::tests::sim_sqlite_` and `time::tests::sim_spawn_blocking_ungated`
    // measure the ungated SQLite connection setup on a sim runtime. The
    // `sim_` prefix keeps them out of the other `sqlite_` filters.
    // `migrate::tests::sqlite_sets_` (#3536) measures the apply of more
    // than one SQLite app set, which only the CLI calls.
    // `plugin_conformance::fleet` and `replication::fence` measure the
    // generation ship checks of the fleet kit, which need `sqlite`.
    // `fleet::replication::` measures the boot-time fleet installer.
    // `typed_id::` drives the written-out Diesel impls of the string id
    // macro through a real SQLite query.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,mail" --lib -- db::tests::sqlite_ db::tests::percent_decode db::fleet fleet_layout:: app::fleet_boot_tests db::sqlite_types:: plugin_conformance::fleet replication::fence fleet::replication:: migrate::tests::sqlite_sets_ migrate::tests::every_sqlite_ migrate::tests::a_sqlite_app_migration_ migrate::tests::an_app_migration_ mail::db_suppression:: db::tests::sim_sqlite_ time::tests::sim_spawn_blocking_ungated typed_id::"#,
    ),
    // The #1907 durable job queue and lease scheduler are a large slice of
    // sqlite-only code; without this lane Codecov reports all of it
    // uncovered.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_jobs_scheduler_e2e"#,
    ),
    // Issue #3061: the database idempotency store and `IdempotencyTx`.
    // Outside this leg they run only in the `sqlite-runtime` job and the
    // Docker-gated Postgres suite inside the consolidated binary, which
    // no lane measures, so Codecov read `idempotency/db_store.rs` as
    // wholly uncovered. Same feature set as the leg above, so the
    // instrumented library build is shared.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sim_idempotency_db"#,
    ),
    // Its lib unit tests (the `SQLite` store, the copy and lock fencing,
    // `IdempotencyTx`) are measured here too, or Codecov reads the store's
    // in-file tests and the paths only they reach as uncovered. A filter
    // that matches nothing exits 0, so check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --lib -- idempotency::"#,
        "idempotency sqlite",
    ),
    // Issue #3208: the SQLite tracking store's status-contract test is a
    // lib unit test. No other lane runs it with `sqlite`. Same features,
    // so no rebuild. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --lib -- job_tracking::"#,
        "job tracking sqlite",
    ),
    // Issue #4246: the stored cursor key of `cursor_page` is sqlite-only.
    // Same features, so no rebuild.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --lib -- repository::keyset::"#,
        "keyset sqlite",
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_crud_basic"#,
    ),
    // The fleet's HTTP suite: `ShardedDb`, sharded repositories and fan-out
    // resolving to fleet databases (the fleet arms of `sharding.rs`).
    // Shares the build above (same package and features).
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_fleet"#,
    ),
    // Issue #2555: the SQLite `TestDb` and the generated UUID key default.
    // Both are sqlite-only code. Same features, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_test_db"#,
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_uuid_primary_key"#,
    ),
    // Issue #3234: the fleet sweeper end to end. Same features, so no
    // rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_fleet_sweeper"#,
    ),
    // The fleet conformance kit against the SQLite engine.
    // Same features, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_fleet_conformance"#,
    ),
    // Issue #3062: the outbox writers and the SQL webhook store
    // (`webhook_outbound/sql_store.rs`). Same features, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_outbox_writers"#,
    ),
    // Outbox delivery to another service: two apps, two databases.
    // Same features, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_outbox_remote"#,
    ),
    // Issue #2663: the SQLite split-sum aggregate and bulk decrement in
    // `counter_cache.rs` are sqlite-only. Same features, so no rebuild.
    // A filter that matches nothing exits 0, so check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --lib -- counter_cache::tests::sqlite_sum"#,
        "sqlite sum",
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_derivation_wide_sum"#,
    ),
    // Issue #3233: slot ownership driven by its renew loop in virtual
    // time. Single-threaded, like its CI step. Same features, so no
    // rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sim_fleet_ownership -- --test-threads=1"#,
    ),
    // Issue #3231: the SQLite commit-hook worker loop (stop token, claim
    // heartbeat guard). No other lane measures it, so Codecov reads those
    // lines as uncovered. Same features, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_commit_hook_worker"#,
    ),
    // Issue #2319: the ledger's chain reads, paged verify and out-of-band
    // refusals run against a real database. These two targets are the
    // Docker-free half; without them Codecov reads that code as uncovered.
    // Same package and features as the legs above, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_ledger --test sqlite_ledger_out_of_band"#,
    ),
    // Issue #2553: the retention sweeps on SQLite. No other lane runs
    // `sweep_sqlite`. Same package and features, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_framework_retention"#,
    ),
    // Issue #3267: the SQLite commit-hook worker's ack/nack retry runs
    // only inside this suite. Without this leg Codecov reads it as
    // uncovered. Same package and features as the legs above, so no rebuild.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "sqlite,test-support" --test sqlite_commit_hook_worker"#,
    ),
    // Issue #2108: the admin plugin's `backend_select!` sqlite arms and
    // the cross-backend model suite. Without this lane Codecov reads them
    // as a new uncovered surface. No Docker, ~0.01s of runtime.
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --features autumn-web/sqlite --test custom_admin_model -- --ignored",
    ),
    // Issue #4144: the billing mirror on SQLite. No Docker.
    exit(
        "cargo llvm-cov --no-report -p autumn-billing --features autumn-web/sqlite --test mirror_sqlite -- --ignored",
    ),
    // The `jwt` and `push` feature-off code: the boot checks and the
    // fail-closed jwt tenancy arm. autumn-cli builds autumn-web without
    // `jwt`, so the `db-ignored` lane instruments that code but runs none
    // of it. The features are autumn-web's `default` list without the two.
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --no-default-features --features "$NO_JWT_PUSH" --test integration_tests -- optional_jwt_and_push"#,
    ),
    exit("cargo llvm-cov report --lcov --output-path lcov.info"),
];

/// The Docker and testcontainer `--ignored` legs, and the `autumn` bin unit
/// tests that no other lane instruments.
const DB_IGNORED: &[Run] = &[
    exit("cargo llvm-cov clean --workspace"),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test db_hooks_lifecycle -- --ignored"#,
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test repository_shard_replica_routing -- --ignored"#,
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test feature_flags_pg_integration -- --ignored"#,
    ),
    exit(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test scoped_tokens_db -- --ignored"#,
    ),
    // Issue #3072: the shard-local job runtime and the tenant DB
    // bulkhead run only in these Docker tests of the consolidated
    // binary; so does the ledger's Postgres fork (#2319). The Postgres
    // data-capsule round trip (`data_capsule_pg`, the only test of
    // `gdpr/portability/pg.rs` import) joins them: the `Test (Docker)`
    // sweep runs it without coverage, so the patch gate saw none of that
    // file. The Postgres tick coordinator of `scheduler.rs`
    // (`scheduled_coordination_pg`) runs only there too, and so does the
    // `DirectoryShardRouter` lookup (`directory_shard_router`). So does the
    // Postgres commit-hook queue's claim, ack and prepared-statement check
    // (`commit_hook_drain`), and the counter cache's Postgres statements
    // (`model_counter_cache`, `model_derivation`), and `PgSuppressionStore`
    // (`mail_suppression::pg_store_`). A filter that matches nothing exits 0,
    // so check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored shard_local_jobs:: tenant_db_bulkhead:: ledger_postgres:: data_capsule_pg:: scheduled_coordination_pg:: directory_shard_router:: commit_hook_drain:: model_counter_cache:: model_derivation:: mail_suppression::pg_store_"#,
        "isolation",
    ),
    // The timeout `SET`s that nothing waits for, and the pool's check of an
    // idle connection, run only in these Docker tests of the consolidated
    // binary. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored checkout_session_timeout:: role_statement_timeout:: tx_local_timeouts::"#,
        "session timeouts",
    ),
    // Issue #2555: the Postgres `TestDb::reset_table` runs only in this
    // Docker test of the consolidated binary. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored test_db_reset_table::"#,
        "test db reset",
    ),
    // The Postgres `TestDb::isolated` and `IsolatedDb` run only in these
    // Docker tests of the consolidated binary. The timing test only prints,
    // so it is skipped. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored test_db_isolated:: --skip setup_time_isolated_vs_new"#,
        "test db isolated",
    ),
    // The retry of a generated position move runs only in these Docker tests
    // of the consolidated binary. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored --test-threads=1 position_repository_integration::"#,
        "position moves pg",
    ),
    // Ledger (outbox claim index): the existing-tables branch of
    // `outbox::ensure_schema` runs only in this Docker test, so the
    // `Test (Docker)` sweep alone leaves it out of the patch gate. The
    // filter stops at `docker::`: `docker_webhook_store` is a different
    // suite that does not pass in this lane.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored --test-threads=1 outbox_pg::docker::"#,
        "outbox pg",
    ),
    // The Postgres topic match of `SqlOutboundWebhookStore::get_subscriptions`
    // runs only in this Docker test. The rest of `docker_webhook_store` stays
    // out (see the leg above), so the test is named and counted.
    ran_exactly(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored --exact integration::outbox_pg::docker_webhook_store::pg_sql_webhook_store_reads_only_the_topics_subscriptions"#,
        "webhook dispatch topic pg",
        1,
    ),
    // The Postgres batch log read of `SqlOutboundWebhookStore` (one
    // `= ANY($1)` per relayed message) runs only in this Docker test.
    ran_exactly(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored --exact integration::outbox_pg::docker_webhook_store::pg_sql_webhook_store_reads_a_relays_logs_in_one_statement"#,
        "webhook relay log read pg",
        1,
    ),
    // Issue #3061: the Postgres side of the database idempotency store
    // runs only in these Docker tests, the `--lib` pg_tests and the
    // consolidated binary's idempotency suites. Both filters are checked
    // for a non-zero count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --lib -- --ignored idempotency::db_store::pg_tests::"#,
        "idempotency pg lib",
    ),
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored idempotency_"#,
        "idempotency pg",
    ),
    // The Postgres fleet ownership store (`PgSlotOwnership`) runs only in
    // these Docker tests of the consolidated binary. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored fleet_ownership_pg::"#,
        "fleet ownership pg",
    ),
    // Issue #3262: the Postgres experiment store's snapshot, refresh and
    // write paths run only in these Docker tests of the consolidated
    // binary. A filter that matches nothing exits 0, so check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored experiments_pg_integration::"#,
        "experiments pg",
    ),
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored framework_retention_pg::"#,
        "retention pg",
    ),
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored pg_job_statement_cache::"#,
        "pg job statement cache",
    ),
    // The Postgres arm of the batch commit-hook enqueue runs only in these
    // Docker tests. Check the count: a filter that matches nothing exits 0.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored repository_bulk_delete_commit_hooks::"#,
        "bulk delete commit hooks",
    ),
    // `PgSyncBackend` (offline sync's Postgres store, incl. the tombstone
    // index build in `ensure_schema`) runs only in these Docker tests.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored offline_sync_pg::"#,
        "offline sync pg",
    ),
    ran_exactly(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --lib -- --ignored --test-threads=1 job::tests::pg::pg_cached_statements_cover_every_claim_and_settle_path job::tests::pg::pg_enqueue_claim_ack_roundtrip job::tests::pg::pg_enqueue_generic_plan_probes_each_windows_index"#,
        "pg job cached lib",
        3,
    ),
    // Issue #3325: the paged comment read, its page lookup and the
    // router's page paths run only in these Docker tests of the
    // consolidated binary. A filter that matches nothing exits 0, so
    // check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored integration::commentable::"#,
        "commentable pg",
    ),
    // Issue #2583: the tracked-status settle after the queue ack on the
    // Postgres and Redis backends runs only in these Docker tests. Check
    // the count: a filter that matches nothing exits 0.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored job_tracking_settle_ack::"#,
        "settle ack",
    ),
    // Issue #2875: the Postgres tracking store's database-clock expiry
    // runs only in these Docker tests. Check the count: a filter that
    // matches nothing exits 0.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored pg_clock_skew::"#,
        "tracking clock",
    ),
    // Issue #2581: the Redis tracking store's write counter and
    // compare-and-swap run only in this Docker test. Check the count.
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored redis_retry_reset_"#,
        "tracking redis",
    ),
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --lib -- --ignored pg_tracking_cleanup_deletes_expired_rows"#,
        "tracking cleanup",
    ),
    // The Postgres admin-retry key restore (#2576) and the job dashboard's
    // totals run only in these `--lib` Docker tests. Check the count: a
    // filter that matches nothing exits 0.
    ran_exactly(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --lib -- --ignored --test-threads=1 job::tests::pg::pg_admin_retry_restores_pending_window_unique_key job::tests::pg::pg_admin_retry_leaves_pending_key_when_a_live_twin_holds_it job::tests::pg::pg_admin_counts_equal_the_snapshot_totals_and_read_no_job"#,
        "pg job admin",
        3,
    ),
    // Issue #3995: how the `job_queue` breaker counts a row that Postgres
    // refuses runs only in this `--lib` Docker test. Check the count: a
    // filter that matches nothing exits 0.
    ran_exactly(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --lib -- --ignored --test-threads=1 job::tests::pg::pg_refused_rows_do_not_open_the_job_queue_breaker"#,
        "pg refused-row breaker",
        1,
    ),
    // Ledger (job claim, #1720 and #3182): these `--lib` Docker tests
    // cover the deferred and multi-queue claims. The `Test (Docker)`
    // sweep does not run them, so this step names each test and checks
    // the count.
    ran_exactly(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --lib -- --ignored --test-threads=1 job::tests::pg::pg_deferred_claim_skips_parked_names_and_keeps_run_at_order job::tests::pg::pg_claim_drains_higher_priority_queue_first job::tests::pg::pg_multi_queue_claim_does_not_lock_lower_queue_heads job::tests::pg::pg_multi_queue_claim_cost_stays_flat_as_the_backlog_grows job::tests::pg::pg_blocked_survey_counts_full_groups_and_reads_running_jobs_once"#,
        "pg claim",
        5,
    ),
    exit("cargo llvm-cov --no-report -p autumn-admin-plugin --test token_admin_db -- --ignored"),
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --test experiment_admin_db -- --ignored",
    ),
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --test feature_flag_admin_db -- --ignored",
    ),
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --test custom_admin_model -- --ignored",
    ),
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --test token_admin_bulk_delete_batch_profile -- --ignored",
    ),
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --test feature_flag_admin_bulk_delete_batch_profile -- --ignored",
    ),
    exit(
        "cargo llvm-cov --no-report -p autumn-admin-plugin --test experiment_admin_bulk_delete_batch_profile -- --ignored",
    ),
    exit("cargo llvm-cov --no-report -p autumn-cache-redis -- --ignored"),
    // The DB room store runs only in these Docker tests (#1974).
    exit("cargo llvm-cov --no-report -p autumn-media-plugin --test room_store_db -- --ignored"),
    exit(
        "cargo llvm-cov --no-report -p autumn-media-plugin --test room_reaper_batch_profile -- --ignored",
    ),
    exit("cargo llvm-cov --no-report -p autumn-search -- --ignored"),
    exit("cargo llvm-cov --no-report -p autumn-billing --test mirror_db -- --ignored"),
    exit(
        "cargo llvm-cov --no-report -p autumn-billing --test dunning_close_scan_profile -- --ignored",
    ),
    exit(
        "cargo llvm-cov --no-report -p autumn-billing --test dunning_rearm_pending_profile -- --ignored",
    ),
    exit("cargo llvm-cov --no-report -p autumn-cli --test flags -- --ignored"),
    exit("cargo llvm-cov --no-report -p autumn-cli --test config -- --ignored"),
    exit("cargo llvm-cov --no-report -p autumn-cli --test experiments -- --ignored"),
    // The `autumn` bin target's unit tests are instrumented by no other
    // lane, so without this line a change under crates/autumn-cli/src reads as 0%
    // patch coverage however well its unit tests cover it. Two modules so
    // far: the declarative-schema engine (issue #1975) and `autumn upgrade`
    // (issue #2342). Add a filter here for the next one. A filter that
    // matches nothing exits 0, so check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- schema:: upgrade::",
        "cli schema",
    ),
    // Issue #2344: same gap for `upgrade::` and `git_root::`. Issue #2386:
    // same gap for `sbom::`. Issue #2442: same gap for the `serve::`
    // shutdown-budget tests. No other lane instruments the `autumn` bin
    // unit tests, so their patch coverage reads as 0%. Check the count: a
    // filter that matches nothing exits 0.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- upgrade:: git_root:: sbom:: serve::tests::shutdown_budget",
        "cli upgrade",
    ),
    // Issue #2366: same gap for `db::scrub::`. Its classifier is unit
    // tested, and no other lane instruments it. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- db::scrub::",
        "cli scrub",
    ),
    // Issue #2418: same gap for `routes::`. Binary resolution is unit
    // tested, and no other lane instruments it. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- routes::tests::",
        "cli routes",
    ),
    // Same gap for the typed command errors: `exit::`, the commands that
    // return them (`task::`, `graph::`, `openapi::`, `build::`,
    // `routes_audit::`, `db backup`, `canary`, `maintenance`, `schema-org
    // audit`, `webhook sim`) and `main`'s
    // exit point. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- exit:: task::tests:: graph::tests:: openapi::tests:: build::tests:: routes_audit::tests:: db::backup::tests::a_backup_error_ db::backup::tests::a_dotenv_error_ tests::routes_with_an_unknown_format canary::tests:: maintenance::tests:: schema_org::audit::tests::run_ webhook::tests::",
        "cli exit",
    ),
    // Same gap for `autumn maintenance plan` (`maintenance::plan::`, plus its
    // clap parse test): the counting, the ranking, the report and the exit
    // codes. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- maintenance::plan:: parse_maintenance_plan",
        "cli maintenance plan",
    ),
    // Same gap for `autumn load-shed replay` (`load_shed::`, plus its clap
    // parse test). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- load_shed:: parse_load_shed",
        "cli load-shed replay",
    ),
    // Same gap for `autumn drain replay` (`drain::`, plus its clap parse
    // test). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- drain:: parse_drain",
        "cli drain replay",
    ),
    // Same gap for `autumn schedule forecast` (`schedule::`, plus its clap
    // parse test). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- schedule::tests:: parse_schedule_forecast",
        "cli schedule forecast",
    ),
    // The `exit_contract_` tests run the real binary for each failure a
    // converted command returns to `main`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- exit_contract_",
        "cli exit e2e",
    ),
    // Same gap for `autumn iroh` and the `monitor`/`export` iroh URLs.
    // They compile only with the CLI's `iroh` feature. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --features iroh --bin autumn -- iroh:: export:: parse_iroh parse_monitor parse_export",
        "cli iroh",
    ),
    // Issue #2572: same gap for `deps::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- deps::",
        "cli deps",
    ),
    // Same gap for `srm::` and its `experiments::` caller (the
    // sample ratio mismatch check and the sample size plan). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- srm:: experiments:: parse_experiments_plan",
        "cli srm",
    ),
    // Issue #2374: same gap for `built_artifact::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- built_artifact::",
        "cli built artifact",
    ),
    // Issue #2448: same gap for `new::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- new::",
        "cli new",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- test_cmd::",
        "cli test cmd",
    ),
    // Issue #2458: same gap for the `serve` ready-file parser tests. Check
    // the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- serve::tests::ready_payload",
        "cli ready payload",
    ),
    // Issue #2476: same gap for `plugin::remove::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- plugin::remove::",
        "cli plugin remove",
    ),
    // Issue #2828: same gap for `plugin_check::`, `plugin::curate::` and
    // `plugin_sandbox::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- plugin_check:: plugin::curate:: plugin_sandbox::",
        "cli plugin check",
    ),
    // Issue #2795: same gap for `dev_loop_bench::`, the budget and report
    // half of the latency gates, and for `capacity::` and the argument tests of
    // `autumn calibrate`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- dev_loop_bench:: dev_loop_fixture:: capacity:: parse_calibrate",
        "cli dev loop bench",
    ),
    // Same gap for `dev_loop_scaling::` (the macro-scaling report), `pg::`
    // (conninfo and `.pgpass` parsing) and `credentials::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- dev_loop_scaling:: pg:: credentials::",
        "cli scaling pg credentials",
    ),
    // Issues #2468 and #2497: same gap for `posture::` and
    // `routes_audit::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- posture:: routes_audit::",
        "cli posture",
    ),
    // Issue #2570: same gap for `deps::` (the policy search). Check the
    // count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- deps::",
        "cli deps",
    ),
    // Issue #3549: same gap for `boundaries::` and the doctor
    // `table_boundaries_tests`. The `cli_tests` filter runs the real
    // binary, so `autumn graph check-boundaries` is instrumented too.
    // Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- boundaries:: table_boundaries_tests::",
        "cli boundaries",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- table_boundaries_cli",
        "cli boundaries e2e",
    ),
    // Same gap for `contracts::` and `autumn contracts`. The `cli_tests`
    // filters run the real binary over the golden bundles, for `check`
    // and for `export --proto` and `--avro`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- contracts:: tests::parse_contracts",
        "cli contracts",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- contracts_check contracts_proto contracts_avro",
        "cli contracts e2e",
    ),
    // No other coverage lane runs the grants and database-role tests.
    // `grep` fails the step when a filter matches no test.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- db::grants:: database_roles_tests:: tests::parse_db_grants",
        "cli grants",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- --include-ignored --test-threads=1 boundary_grants_cli::",
        "cli grants e2e",
    ),
    ran(
        r#"cargo llvm-cov --no-report -p autumn-web --features "$PG_FEATURES" --test integration_tests -- --ignored boundary_roles_pg::"#,
        "boundary roles pg",
    ),
    // Issue #3232: same gap for `autumn fleet` (its clap shape and the
    // Postgres-build stub) and the `db::replica` config loader it shares.
    // Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- fleet::imp::tests fleet::tests:: tests::fleet_subcommands db::replica::",
        "cli fleet",
    ),
    // Issue #3536: same gap for `autumn migrate` (the scope directories,
    // the topology read and the Postgres refusal) and its typed errors.
    // Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- migrate::tests:: migrate::error::",
        "cli migrate",
    ),
    // Issue #2555: same gap for the generators. The SQLite uuid key and the
    // SQLite scaffold smoke test change `generate::model`, `generate::dsl`,
    // `generate::scaffold` and `generate::admin`, and their unit tests are
    // instrumented by no other lane. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- generate::",
        "cli scaffold sqlite",
    ),
    // Issue #2396: same gap for `db::retention::` (the force env and the
    // purge pre-flight). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- db::retention::",
        "cli retention",
    ),
    // Issue #3736: same gap for `data_capsule::`, `replay::`, the
    // top-level `retention::` (`autumn retention --dry-run`, distinct
    // from `db::retention` above), and `search::`. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- data_capsule:: replay:: retention:: search::",
        "cli one shot env",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- schema_org:: tests::parse_schema_org_commands tests::parse_scaffold_schema_org_flags",
        "cli schema org",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- schema_org_cli::",
        "cli schema org bin",
    ),
    // Issue #2531 (independently, also #2753/PR #3358: three
    // near-identical Cargo-feature-injector functions were merged into
    // one shared `ensure_autumn_web_feature` here): same gap for
    // `generate::auth::` (the generated auth routes, and the
    // Cargo-feature-injector unit tests, backed by unit tests on the
    // `autumn` bin target that no other lane instruments). Check the
    // count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- generate::auth::",
        "cli generate auth",
    ),
    // Issue #2557: same gap for the `destroy` orphan sweep and the
    // provenance manifest it reads and writes. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- generate::sweep:: generate::provenance:: generate::emit::",
        "cli generate sweep",
    ),
    // Issue #2580: same gap for the migration safety classifier
    // (`migrate::safety::`). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- migrate::safety::",
        "cli migrate safety",
    ),
    // Issue #2553: the SQLite scrub runs through the `cli_tests` binary,
    // which no other lane instruments. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- db_scrub_sqlite::",
        "cli scrub sqlite",
    ),
    // PR #3407: same gap for `generate::tests::` (the Echo linked-copies
    // drift guard comparing tauri's and tauri_mobile's placeholder icon
    // assets, plus the module's other unit tests). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- generate::tests::",
        "cli generate tests",
    ),
    // ADR-0024: same gap for `autumn edge bundle` (`edge_bundle::`), the
    // header parser it shares with `edge serve` (`edge::tests`), and the
    // `edge` subcommand shapes (`tests::parse_edge`). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- edge_bundle:: edge::tests tests::parse_edge",
        "cli edge",
    ),
    // Issue #2666: same gap for `autumn a11y verify` (`a11y::`), the cfg
    // and feature reader it shares (`edge_scan::`), and its flags
    // (`tests::parse_a11y`). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- a11y:: edge_scan:: tests::parse_a11y",
        "cli a11y",
    ),
    // Issue #4079: same gap for `dev::ui::` (the UI preview of `autumn dev`)
    // and the script writer its tests use. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- dev::ui:: test_script::",
        "cli dev ui",
    ),
    // Issue #2589: same gap for `deploy::` (the SQLite data-file ops and
    // `deploy plan`) and `db::sqlite_snapshot::` (backup and restore).
    // Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- deploy:: db::sqlite_snapshot::",
        "cli deploy snapshot",
    ),
    // Same gap for `autumn release init` (`release::`, the role set in
    // `release_roles::`, its flags in `tests::parse_release`) and the
    // download retry of `autumn setup` (`http::`). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- release:: release_roles:: http:: tests::parse_release",
        "cli release",
    ),
    // Same gap for the `autumn fleet` argument parsing in `main.rs`.
    // Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- tests::fleet_subcommands_parse_into_fleet_commands tests::fleet_restore_from_a_file_parses",
        "cli fleet parse",
    ),
    // Same gap for `autumn assets` (`assets::`): the manifest path checks
    // and the contained writer. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- assets::",
        "cli assets",
    ),
    // Same gap for `autumn canary verdict` and `autumn canary watch`
    // (`canary_verdict::`, plus their clap parse tests, and `log_line::`,
    // which reads their lines): the log parser, the verdict, the
    // sequential tests and the exit codes. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- canary_verdict:: log_line:: parse_canary_verdict parse_canary_watch",
        "cli canary verdict",
    ),
    // Same gap for `autumn slo check`, `autumn slo replay` and `autumn slo
    // suggest` (`slo::check::`, `slo::replay::`, `slo::suggest::`, plus two
    // clap parse tests): the log grader, the alert replay, the suggestions,
    // the reports and the exit codes.
    // Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- slo::check:: slo::replay:: slo::suggest:: parse_slo_replay parse_slo_suggest",
        "cli slo check",
    ),
    // Same gap for `autumn logs triage` (`logs_triage::`, plus its clap
    // parse test in main.rs): the parser, the grouping, the baseline
    // match and the exit codes. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- logs_triage:: parse_logs_triage",
        "cli logs triage",
    ),
    // PR #3774: same gap for `routes::run_dump_mode`, which runs through
    // the `cli_tests` binary (it spawns the real `autumn` binary, which no
    // other lane instruments). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- dump_mode_spawn_exit_status::",
        "cli dump mode",
    ),
    // Same gap for doctor's `config_values` check: the grading runs in the
    // `autumn` binary's tests, and the child load runs through `cli_tests`,
    // which spawns the real binary. Check both counts.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- doctor::config_values::",
        "cli doctor config values",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- doctor_config_values::",
        "cli doctor config load",
    ),
    // Same gap for the `host_config` row of `autumn deploy check`: it loads
    // the config in a child of the real binary. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- integration::deploy::deploy_check",
        "cli deploy check",
    ),
    // Same gap for `autumn check patch` (`patch_check::`, plus its clap
    // parse tests). Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- patch_check:: parse_check_patch",
        "cli check patch",
    ),
    // The database URL and flag checks of `autumn seed`. Same package and
    // features, so no rebuild. Check the count.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- seed::tests::",
        "cli seed",
    ),
    // Same gap for `autumn routes usage` (`routes::usage::`, plus its clap
    // parse test, and its run through the real binary). Check both counts.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- routes::usage:: parse_routes_usage",
        "cli routes usage",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- routes_usage::",
        "cli routes usage run",
    ),
    // Same gap for `autumn jobs forecast` (`jobs::forecast::`, plus its clap
    // parse test, and its run against Postgres). Check both counts.
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --bin autumn -- jobs::forecast:: parse_jobs_forecast",
        "cli jobs forecast",
    ),
    ran(
        "cargo llvm-cov --no-report -p autumn-cli --test cli_tests -- --ignored jobs_forecast::",
        "cli jobs forecast run",
    ),
    exit("cargo llvm-cov report --lcov --output-path lcov.info"),
];

/// Each lane, by its `matrix.lane` value in `ci.yml`.
pub const LANES: &[(&str, &[Run])] = &[
    ("workspace", WORKSPACE),
    ("autumn-web", AUTUMN_WEB),
    ("sandbox-sqlite", SANDBOX_SQLITE),
    ("db-ignored", DB_IGNORED),
];

/// autumn-web's `default` features without `jwt` and `push`.
///
/// # Errors
///
/// Returns an error when the manifest has no one-line `default = [...]`.
pub fn no_jwt_push(manifest: &str) -> Result<String> {
    let list = manifest
        .lines()
        .find_map(|line| line.strip_prefix("default = ["))
        .and_then(|rest| rest.strip_suffix(']'))
        .context("autumn-web's Cargo.toml has no one-line `default = [...]`")?;
    let features: Vec<_> = list
        .split(',')
        .map(|feature| feature.trim().trim_matches('"'))
        .filter(|feature| !feature.is_empty() && !matches!(*feature, "jwt" | "push"))
        .collect();
    Ok(features.join(","))
}

/// Run one lane of the `coverage` job.
///
/// # Errors
///
/// Returns an error for an unknown lane, or when a run fails or a check does
/// not hold.
pub fn coverage(name: &str) -> Result<ExitCode> {
    run_lane_of(LANES, name, crate::repo_root())
}

/// Run lane `name` of `lanes`, with `$NO_JWT_PUSH` read from the
/// autumn-web manifest under `root`.
fn run_lane_of(lanes: &[(&str, &[Run])], name: &str, root: &Path) -> Result<ExitCode> {
    let Some((_, runs)) = lanes.iter().find(|(lane, _)| *lane == name) else {
        let names: Vec<_> = lanes.iter().map(|(lane, _)| *lane).collect();
        bail!(
            "no coverage lane `{name}`; the lanes are {}",
            names.join(", ")
        );
    };
    let manifest = std::fs::read_to_string(root.join("crates/autumn-web/Cargo.toml"))
        .context("reading crates/autumn-web/Cargo.toml")?;
    let no_jwt_push = no_jwt_push(&manifest)?;
    let vars = [
        ("PG_FEATURES", PG_FEATURES),
        ("NO_JWT_PUSH", no_jwt_push.as_str()),
    ];
    run_logged(&format!("coverage-{name}"), runs, &vars)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feature_lanes::{Check, expand};

    #[test]
    fn each_lane_cleans_runs_llvm_cov_and_writes_the_report() {
        for (name, runs) in LANES {
            let first = runs.first().expect("a run");
            let last = runs.last().expect("a run");
            assert_eq!(first.line, "cargo llvm-cov clean --workspace", "{name}");
            assert_eq!(
                last.line, "cargo llvm-cov report --lcov --output-path lcov.info",
                "{name}"
            );
            for run in &runs[1..runs.len() - 1] {
                let words = expand(
                    run.line,
                    &[("PG_FEATURES", PG_FEATURES), ("NO_JWT_PUSH", "x")],
                )
                .expect("a valid command");
                assert_eq!(words[..2], ["cargo", "llvm-cov"], "{name}: {}", run.line);
                assert!(
                    words.iter().any(|word| word == "--no-report"),
                    "{name}: a leg writes no report of its own: {}",
                    run.line
                );
                if run.check != Check::Exit {
                    assert!(!run.label.is_empty(), "{name}: a checked run needs a label");
                }
            }
        }
    }

    #[test]
    fn ci_runs_every_lane_of_the_matrix() {
        let ci = std::fs::read_to_string(crate::repo_root().join(".github/workflows/ci.yml"))
            .expect("read ci.yml");
        assert!(ci.contains("lane: [workspace, autumn-web, sandbox-sqlite, db-ignored]"));
        assert!(ci.contains("run: cargo xtask coverage ${{ matrix.lane }}"));
        let names: Vec<_> = LANES.iter().map(|(lane, _)| *lane).collect();
        assert_eq!(
            names,
            ["workspace", "autumn-web", "sandbox-sqlite", "db-ignored"]
        );
    }

    #[test]
    fn the_postgres_feature_set_never_turns_on_sqlite() {
        assert!(!PG_FEATURES.split(',').any(|feature| feature == "sqlite"));
        assert!(PG_FEATURES.split(',').any(|feature| feature == "db"));
    }

    #[test]
    fn no_jwt_push_drops_only_the_two_features() {
        let manifest = "[features]\ndefault = [\"maud\", \"jwt\", \"db\", \"push\"]\njwt = []\n";
        assert_eq!(no_jwt_push(manifest).expect("a list"), "maud,db");
        assert!(no_jwt_push("[features]\n").is_err());
        let real = std::fs::read_to_string(crate::repo_root().join("crates/autumn-web/Cargo.toml"))
            .expect("read autumn-web's Cargo.toml");
        let list = no_jwt_push(&real).expect("a default list");
        assert!(list.split(',').any(|feature| feature == "db"));
        assert!(
            !list
                .split(',')
                .any(|feature| matches!(feature, "jwt" | "push"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_lane_runs_with_both_feature_lists_expanded() {
        let root = smop::fs::temp_dir().expect("temp dir");
        let manifest = root.path().join("crates/autumn-web/Cargo.toml");
        std::fs::create_dir_all(manifest.parent().expect("a parent")).expect("mkdir");
        std::fs::write(&manifest, "[features]\ndefault = [\"db\", \"jwt\"]\n").expect("write");
        let probe: &[Run] = &[
            exit("test db = $NO_JWT_PUSH"),
            exit(r#"sh -c "echo ,$PG_FEATURES, | grep -q ,db,""#),
        ];
        let lanes: &[(&str, &[Run])] = &[("probe", probe)];
        assert!(run_lane_of(lanes, "probe", root.path()).is_ok());
        let failing: &[Run] = &[exit("test jwt = $NO_JWT_PUSH")];
        assert!(run_lane_of(&[("probe", failing)], "probe", root.path()).is_err());
        assert!(run_lane_of(lanes, "probe", &root.path().join("missing")).is_err());
    }

    #[test]
    fn an_unknown_lane_names_the_lanes() {
        let error = coverage("nope").expect_err("no such lane");
        assert!(
            error.to_string().contains("workspace, autumn-web"),
            "{error}"
        );
    }
}
