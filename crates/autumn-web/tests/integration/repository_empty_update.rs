//! Issue #4301: a generated API `PUT` that sets no column returns the stored
//! row with a `200`, and a missing row is a `404`.
//!
//! Covers the plain and the policy-backed handlers on Postgres. The `SQLite`
//! tests cover the tenant-scoped and versioned repositories.
//!
//! ```text
//! cargo test -p autumn-web --test integration_tests repository_empty_update -- --ignored
//! ```

use autumn_web::authorization::{BoxFuture, Policy, PolicyContext};
use autumn_web::test::TestApp;
use diesel_async::pooled_connection::AsyncDieselConnectionManager;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{AsyncPgConnection, RunQueryDsl};
use http::StatusCode;
use testcontainers::runners::AsyncRunner;
use testcontainers_modules::postgres::Postgres;

diesel::table! {
    empty_update_notes (id) {
        id -> Int8,
        body -> Text,
    }
}

#[autumn_web::model(table = "empty_update_notes")]
pub struct EmptyUpdateNote {
    #[id]
    pub id: i64,
    pub body: String,
}

#[autumn_web::repository(
    EmptyUpdateNote,
    table = "empty_update_notes",
    api = "/api/empty-update-plain"
)]
pub trait EmptyUpdateNoteRepository {}

diesel::table! {
    empty_update_policy_notes (id) {
        id -> Int8,
        body -> Text,
    }
}

#[autumn_web::model(table = "empty_update_policy_notes")]
pub struct EmptyUpdatePolicyNote {
    #[id]
    pub id: i64,
    pub body: String,
}

#[autumn_web::repository(
    EmptyUpdatePolicyNote,
    table = "empty_update_policy_notes",
    api = "/api/empty-update-policy",
    policy = AllowUpdate
)]
pub trait EmptyUpdatePolicyNoteRepository {}

#[derive(Default, Clone)]
pub struct AllowUpdate;

impl<T: Send + Sync + 'static> Policy<T> for AllowUpdate {
    fn can_update<'a>(&'a self, _: &'a PolicyContext, _: &'a T) -> BoxFuture<'a, bool> {
        Box::pin(async { true })
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_put_that_sets_no_column_returns_the_row() {
    let container = Postgres::default().start().await.expect("start Postgres");
    let host = container.get_host().await.expect("host");
    let port = container.get_host_port_ipv4(5432).await.expect("port");
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let manager = AsyncDieselConnectionManager::<AsyncPgConnection>::new(&url);
    let pool = Pool::builder(manager).max_size(5).build().expect("pool");

    let mut conn = pool.get().await.expect("conn");
    for table in ["empty_update_notes", "empty_update_policy_notes"] {
        for sql in [
            format!("CREATE TABLE {table} (id BIGSERIAL PRIMARY KEY, body TEXT NOT NULL)"),
            format!("INSERT INTO {table} (body) VALUES ('x')"),
        ] {
            diesel::sql_query(sql)
                .execute(&mut conn)
                .await
                .expect("seed the table");
        }
    }
    drop(conn);

    let client = TestApp::new()
        .with_db(pool)
        .routes(vec![
            __autumn_route_info_empty_update_note_api_update(),
            __autumn_route_info_empty_update_policy_note_api_update(),
        ])
        .policy::<EmptyUpdatePolicyNote, _>(AllowUpdate)
        .build();

    for path in ["/api/empty-update-plain", "/api/empty-update-policy"] {
        for body in [serde_json::json!({}), serde_json::json!({"bodyy": "z"})] {
            let response = client.put(&format!("{path}/1")).json(&body).send().await;
            assert_eq!(response.status, StatusCode::OK, "{path} {body}");
            assert_eq!(
                response.json::<serde_json::Value>(),
                serde_json::json!({"id": 1, "body": "x"}),
                "{path} {body}"
            );
        }
        for body in [serde_json::json!({}), serde_json::json!({"body": "y"})] {
            let response = client.put(&format!("{path}/77")).json(&body).send().await;
            assert_eq!(response.status, StatusCode::NOT_FOUND, "{path} {body}");
        }
    }
}
