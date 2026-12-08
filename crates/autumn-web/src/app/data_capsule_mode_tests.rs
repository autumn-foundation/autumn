#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

#[cfg(feature = "db")]
#[cfg(feature = "gdpr")]
use super::modes_env::verify_database_parts;
#[cfg(feature = "gdpr")]
use super::modes_env::{
    DATA_CAPSULE_JSON_PREFIX, DataCapsuleMode, data_capsule_report_line, parse_data_capsule_mode,
};

use super::*;

#[cfg(all(feature = "db", not(feature = "sqlite")))]
#[tokio::test]
async fn verify_gives_initializers_lazy_pools_and_shards() {
    // A state initializer can build a routed store from `shards()`, so
    // verify keeps the shape of the state. The pools must not connect:
    // nothing listens on port 9.
    let mut config = AutumnConfig::default();
    config.database.url = Some("postgres://u:p@127.0.0.1:9/none".to_owned());
    config.database.shards = vec![crate::config::ShardConfig {
        name: "s1".to_owned(),
        primary_url: crate::test_urls::primary("s1"),
        slots: None,
        replica_url: None,
        primary_pool_size: None,
        replica_pool_size: None,
        replica_fallback: None,
    }];
    let (topology, shards) = verify_database_parts(&config, None, None, None, false).await;
    assert!(topology.is_some(), "a lazy control pool");
    assert_eq!(shards.map(|s| s.len()), Some(1), "the configured shard");
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn verify_gives_sqlite_initializers_a_lazy_pool_without_a_file() {
    // An initializer can build its `CapsuleService` from `pool()`. The
    // pool must not open the database: SQLite would create the file.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("app.db");
    let mut config = AutumnConfig::default();
    config.database.url = Some(format!("sqlite://{}", path.display()));
    let (topology, _) = verify_database_parts(&config, None, None, None, false).await;
    assert!(topology.is_some(), "a lazy pool");
    assert!(!path.exists(), "verify creates no database file");
}

#[cfg(feature = "db")]
#[tokio::test]
async fn verify_uses_the_pool_provider_of_the_app() {
    // The app has no database URL: only its `with_pool_provider` knows
    // the pool, as on export and import. Verify must ask it too.
    let dir = tempfile::tempdir().unwrap();
    let url = if cfg!(feature = "sqlite") {
        format!("sqlite://{}", dir.path().join("app.db").display())
    } else {
        "postgres://u:p@127.0.0.1:9/none".to_owned()
    };
    let provider: PoolProviderFactory = Box::new(move |mut database| {
        Box::pin(async move {
            database.url = Some(url);
            crate::db::create_topology(&database)
        })
    });
    let config = AutumnConfig::default();
    let (topology, _) = verify_database_parts(&config, Some(provider), None, None, false).await;
    assert!(topology.is_some(), "the topology of the provider");
}

#[test]
fn mode_parses_the_three_values_and_ignores_others() {
    assert_eq!(
        parse_data_capsule_mode("export"),
        Some(DataCapsuleMode::Export)
    );
    assert_eq!(
        parse_data_capsule_mode(" import "),
        Some(DataCapsuleMode::Import)
    );
    assert_eq!(
        parse_data_capsule_mode("verify"),
        Some(DataCapsuleMode::Verify)
    );
    assert_eq!(parse_data_capsule_mode(""), None);
    assert_eq!(parse_data_capsule_mode("purge"), None);
}

#[test]
fn report_line_carries_the_prefix_and_the_outcome() {
    let ok = data_capsule_report_line(
        DataCapsuleMode::Export,
        &Ok(serde_json::json!({"records": 3})),
    );
    let json: serde_json::Value =
        serde_json::from_str(ok.strip_prefix(DATA_CAPSULE_JSON_PREFIX).unwrap()).unwrap();
    assert_eq!(json["ok"], true);
    assert_eq!(json["mode"], "export");
    assert_eq!(json["report"]["records"], 3);

    let err = data_capsule_report_line(
        DataCapsuleMode::Verify,
        &Err(crate::gdpr::portability::DataCapsuleError::MissingSigningSecret),
    );
    let json: serde_json::Value =
        serde_json::from_str(err.strip_prefix(DATA_CAPSULE_JSON_PREFIX).unwrap()).unwrap();
    assert_eq!(json["ok"], false);
    assert!(json["error"].as_str().unwrap().contains("signing secret"));
}
