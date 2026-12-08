use super::sqlite_sharding_unsupported_guard;

#[test]
fn sqlite_control_target_with_sharding_fails_fast() {
    for url in [
        "sqlite:///var/lib/app.db",
        "sqlite://./relative.db",
        "sqlite::memory:",
    ] {
        let err = sqlite_sharding_unsupported_guard(Some(url), true, &[])
            .expect_err("sqlite control target + sharding must be rejected");
        assert!(
            err.contains("do not support sharding"),
            "message must name the sharding situation clearly: {err}"
        );
        assert!(
            err.contains("#1614"),
            "message must point at the tracking issue: {err}"
        );
    }
}

#[test]
fn sqlite_control_target_without_sharding_boots() {
    // Its migrations are applied by `auto_migrate_sqlite`.
    for url in [
        "sqlite:///var/lib/app.db",
        "sqlite://./relative.db",
        "sqlite::memory:",
    ] {
        assert!(
            sqlite_sharding_unsupported_guard(Some(url), false, &[]).is_ok(),
            "sqlite target without sharding must boot (migrations now applied): {url}"
        );
    }
}

#[test]
fn postgres_target_is_unchanged() {
    for url in [
        "postgres://u@h/db",
        "postgresql://user:pass@db:5432/app",
        "host=db user=app sslmode=require",
    ] {
        assert!(
            sqlite_sharding_unsupported_guard(Some(url), true, &[]).is_ok(),
            "postgres target must never be gated: {url}"
        );
        assert!(
            sqlite_sharding_unsupported_guard(Some(url), false, &[]).is_ok(),
            "postgres target must never be gated: {url}"
        );
    }
}

#[test]
fn absent_control_url_boots() {
    // No control URL: a no-database or opted-out provider.
    assert!(sqlite_sharding_unsupported_guard(None, true, &[]).is_ok());
    assert!(sqlite_sharding_unsupported_guard(None, false, &[]).is_ok());
}

#[test]
fn sqlite_shard_target_fails_fast() {
    // Rejected whatever the control backend: the shard loop is Postgres-only.
    for shards in [
        &["sqlite:///var/lib/shard0.db"][..],
        &["sqlite:///var/lib/shard0.db", "postgres://u@h/shard1"][..],
    ] {
        let err = sqlite_sharding_unsupported_guard(None, false, shards)
            .expect_err("a sqlite shard target must be rejected");
        assert!(
            err.contains("do not support sharding") && err.contains("shard"),
            "message must name the SQLite shard situation clearly: {err}"
        );
        assert!(
            err.contains("#1614"),
            "message must point at the tracking issue: {err}"
        );
    }
}

#[test]
fn postgres_shard_targets_are_unchanged() {
    assert!(
        sqlite_sharding_unsupported_guard(
            Some("postgres://u@h/control"),
            true,
            &["postgres://u@h/shard0", "postgres://u@h/shard1"],
        )
        .is_ok(),
        "all-postgres shard targets must never be gated"
    );
}

#[test]
fn migrate_only_mode_reuses_the_boot_guard_for_sqlite_targets() {
    // `run_migrate_only_mode` (`AUTUMN_MIGRATE=1`) runs the same guard as boot before its
    // migration loop, so the two paths cannot drift.

    let err = sqlite_sharding_unsupported_guard(Some("sqlite:///var/lib/app.db"), true, &[])
        .expect_err("sqlite migrate control target with sharding must be rejected");
    assert!(
        err.contains("do not support sharding") && err.contains("#1614"),
        "migrate-only sqlite control error must be the actionable sharding message: {err}"
    );

    let shard_err = sqlite_sharding_unsupported_guard(
        Some("postgres://u@h/control"),
        true,
        &["sqlite:///var/lib/shard0.db"],
    )
    .expect_err("sqlite migrate shard target must be rejected");
    assert!(
        shard_err.contains("do not support sharding") && shard_err.contains("shard"),
        "migrate-only sqlite shard error must be the actionable sharding message: {shard_err}"
    );

    assert!(
        sqlite_sharding_unsupported_guard(
            Some("postgres://u@h/control"),
            true,
            &["postgres://u@h/shard0"],
        )
        .is_ok(),
        "an all-postgres migrate configuration must proceed unchanged"
    );

    assert!(
        sqlite_sharding_unsupported_guard(Some("sqlite:///var/lib/app.db"), false, &[]).is_ok(),
        "sqlite control target without sharding must never be gated"
    );
}
