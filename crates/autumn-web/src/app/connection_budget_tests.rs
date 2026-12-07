#![allow(
    unused_imports,
    reason = "these imports stand in for the `use super::*` glob of one file; a feature set that compiles a test out leaves its import unused"
)]

#[cfg(feature = "db")]
use super::database::{connection_budget, connection_budget_warnings};

use super::*;

#[test]
fn a_large_postgres_pool_gets_the_postgres_warning() {
    let topology = crate::db::create_topology(&crate::config::DatabaseConfig {
        primary_url: Some("postgres://127.0.0.1:1/budget".to_owned()),
        pool_size: 120,
        ..Default::default()
    })
    .expect("a lazy topology builds")
    .expect("a URL is set");
    let budget = connection_budget(Some(&topology), None);
    assert_eq!(budget.total, 120);
    assert_eq!(budget.backend, crate::config::ConnectionBackend::Postgres);
    let warnings = connection_budget_warnings(&budget, 100, Some(256));
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("Postgres"), "{warnings:?}");
    assert!(connection_budget_warnings(&budget, 0, Some(256)).is_empty());
}
