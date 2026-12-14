//! The migration `lock_timeout` Docker tests must stay named in CI (#3057).
//!
//! They are `--lib` tests in `crates/autumn-web/src/migrate.rs`, so the consolidated
//! `integration_tests` sweep does not reach them. The Docker sweep names each one by
//! full path. A renamed test would compile, pass locally, and never run in CI.

use std::path::{Path, PathBuf};

/// Full test paths that the Docker sweep (`xtask/src/docker_sweep.rs`) passes as libtest filters.
const CI_FILTERS: [&str; 9] = [
    "migrate::tests::migration_blocked_by_a_held_lock_fails_fast_after_retries",
    "migrate::tests::migration_retry_applies_after_the_lock_is_released",
    "migrate::tests::non_transactional_migration_waits_without_lock_timeout",
    "migrate::tests::superuser_may_set_lc_messages",
    "migrate::tests::a_held_lock_on_the_migrations_table_fails_fast",
    "migrate::tests::server_lock_timeout_is_off_reads_the_database_default",
    "migrate::tests::the_pending_read_fails_fast_on_a_held_migrations_table_lock",
    "migrate::tests::a_held_lock_fails_the_checksum_check_fast",
    "migrate::tests::the_cli_checksum_check_fails_fast_on_a_held_lock",
];

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(std::path::Path::parent)
        .expect("workspace root")
        .to_path_buf()
}

#[test]
fn migration_lock_timeout_tests_are_named_in_ci() {
    let root = workspace_root();
    let source = std::fs::read_to_string(root.join("crates/autumn-web/src/migrate.rs"))
        .expect("read migrate.rs")
        .replace("\r\n", "\n");
    let ci = std::fs::read_to_string(root.join("xtask/src/docker_sweep.rs"))
        .expect("read the Docker sweep")
        .replace("\r\n", "\n");
    let tests_start = source
        .find("\nmod tests {\n")
        .expect("migrate.rs has a `mod tests` block");
    let tests = &source[tests_start..];

    for filter in CI_FILTERS {
        let name = filter.rsplit("::").next().expect("filter has a test name");
        assert!(
            tests.contains(&format!("async fn {name}(")),
            "migrate.rs `mod tests` has no test `{name}`. Update CI_FILTERS and the Docker sweep"
        );
        assert!(
            ci.contains(filter),
            "xtask/src/docker_sweep.rs no longer passes the `{filter}` libtest filter"
        );
    }
}
