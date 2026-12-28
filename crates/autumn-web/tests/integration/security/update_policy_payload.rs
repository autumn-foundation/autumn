//! A policy must be able to refuse the new values of an update.
//!
//! A policy can check the values of a new record with `can_create_payload`.
//! `can_update` gets the stored row only, so a user could create a record of
//! their own and then put it under another user's name.
//!
//! - **Attacker:** a member with an account of their own.
//! - **Defender:** the app's `Policy`, through `can_update_payload`.
//! - **Flag:** a record that the attacker wrote, owned by the victim.
//!
//! Requires Docker (testcontainers): each test has a database of its own.

use autumn_web::authorization::{BoxFuture, Policy, PolicyContext};
use autumn_web::migrate::EmbeddedMigrations;
use autumn_web::prelude::*;
use autumn_web::reexports::diesel_async::AsyncPgConnection;
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool;
use autumn_web::test::{TestApp, TestClient, TestDb, TestResponse};
use serde_json::{Value, json};

const VICTIM: i64 = 1;
const ATTACKER: i64 = 2;

mod schema {
    autumn_web::reexports::diesel::table! {
        update_payload_notes (id) {
            id -> Int8,
            author_id -> Int8,
            #[max_length = 20]
            body -> Varchar,
        }
    }
}
use schema::update_payload_notes;

#[autumn_web::model(table = "update_payload_notes")]
pub struct UpdatePayloadNote {
    #[id]
    pub id: i64,
    pub author_id: i64,
    #[validate(length(max = 20))]
    pub body: String,
}

type Note = UpdatePayloadNote;

fn is_owner(ctx: &PolicyContext, note: &Note) -> bool {
    ctx.user_id_i64() == Some(note.author_id)
}

/// Only the owner edits a note, and nobody gives a note to another user.
#[derive(Default)]
pub struct KeepOwner;

impl Policy<Note> for KeepOwner {
    fn can_create_payload<'a>(
        &'a self,
        ctx: &'a PolicyContext,
        payload: &'a Value,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            ctx.is_authenticated() && ctx.user_id_i64() == payload["author_id"].as_i64()
        })
    }

    fn can_update<'a>(&'a self, ctx: &'a PolicyContext, note: &'a Note) -> BoxFuture<'a, bool> {
        Box::pin(async move { is_owner(ctx, note) })
    }

    fn can_update_payload<'a>(
        &'a self,
        _ctx: &'a PolicyContext,
        note: &'a Note,
        payload: &'a Value,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            payload
                .get("author_id")
                .is_none_or(|owner| owner.as_i64() == Some(note.author_id))
        })
    }
}

/// A policy from before `can_update_payload`: an owner can hand a note over.
#[derive(Default)]
pub struct MayHandOver;

impl Policy<Note> for MayHandOver {
    fn can_update<'a>(&'a self, ctx: &'a PolicyContext, note: &'a Note) -> BoxFuture<'a, bool> {
        Box::pin(async move { is_owner(ctx, note) })
    }
}

#[autumn_web::repository(
    UpdatePayloadNote,
    table = "update_payload_notes",
    api = "/api/notes",
    policy = KeepOwner
)]
pub trait UpdatePayloadNoteRepository {}

type DbPool = Pool<AsyncPgConnection>;

/// An app with one note of the attacker (id 1), signed in as `user`.
async fn app(policy: impl Policy<Note>, user: i64) -> (TestClient, DbPool) {
    let no_migrations: [&EmbeddedMigrations; 0] = [];
    let db = TestDb::isolated(&no_migrations).await;
    db.execute_sql(
        "CREATE TABLE update_payload_notes (
            id BIGSERIAL PRIMARY KEY,
            author_id BIGINT NOT NULL,
            body VARCHAR(20) NOT NULL
        )",
    )
    .await;
    db.execute_sql(&format!(
        "INSERT INTO update_payload_notes (author_id, body) VALUES ({ATTACKER}, 'mine')"
    ))
    .await;
    let pool = db.pool();
    let client = TestApp::new()
        .with_isolated_db(db)
        .routes(routes![
            update_payload_note_api_create,
            update_payload_note_api_update
        ])
        .policy::<Note, _>(policy)
        .build();
    client.acting_as(user).await;
    (client, pool)
}

async fn put(client: &TestClient, body: Value) -> TestResponse {
    client.put("/api/notes/1").json(&body).send().await
}

/// The stored note, as (`author_id`, `body`).
async fn stored(pool: &DbPool) -> (i64, String) {
    use autumn_web::reexports::diesel::prelude::*;
    use autumn_web::reexports::diesel_async::RunQueryDsl;

    let mut conn = pool.get().await.expect("conn");
    update_payload_notes::table
        .find(1_i64)
        .select((update_payload_notes::author_id, update_payload_notes::body))
        .first(&mut conn)
        .await
        .expect("note 1")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_policy_can_refuse_to_give_a_record_to_another_user() {
    let (client, pool) = app(KeepOwner, ATTACKER).await;

    // The create rule refuses a note in the victim's name.
    client
        .post("/api/notes")
        .json(&json!({"author_id": VICTIM, "body": "forged"}))
        .send()
        .await
        .assert_status(404);

    // So does the update rule, and the row does not change.
    put(&client, json!({"author_id": VICTIM, "body": "forged"}))
        .await
        .assert_status(404);
    assert_eq!(stored(&pool).await, (ATTACKER, "mine".to_owned()));

    // The last value of a repeated key is the one that is checked and written.
    client
        .put("/api/notes/1")
        .header("content-type", "application/json")
        .body(format!(
            r#"{{"author_id":{ATTACKER},"author_id":{VICTIM},"body":"forged"}}"#
        ))
        .send()
        .await
        .assert_status(404);
    assert_eq!(stored(&pool).await, (ATTACKER, "mine".to_owned()));

    // An edit that keeps the owner is fine.
    put(&client, json!({"body": "edited"})).await.assert_ok();
    put(&client, json!({"author_id": ATTACKER, "body": "again"}))
        .await
        .assert_ok();
    assert_eq!(stored(&pool).await, (ATTACKER, "again".to_owned()));
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_body_without_field_names_is_refused() {
    // serde can read a struct from an array. The policy looks the owner up by
    // name, so it finds none in an array and has nothing to refuse.
    let (client, pool) = app(KeepOwner, ATTACKER).await;
    put(&client, json!([VICTIM, "forged"]))
        .await
        .assert_status(422);
    client
        .post("/api/notes")
        .json(&json!([VICTIM, "forged"]))
        .send()
        .await
        .assert_status(422);
    assert_eq!(stored(&pool).await, (ATTACKER, "mine".to_owned()));
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_payload_rule_does_not_replace_can_update() {
    // `can_update_payload` allows this change. `can_update` does not, because
    // the note belongs to someone else.
    let (client, pool) = app(KeepOwner, VICTIM).await;
    put(&client, json!({"body": "defaced"}))
        .await
        .assert_status(404);
    assert_eq!(stored(&pool).await, (ATTACKER, "mine".to_owned()));
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_policy_without_the_payload_rule_works_as_before() {
    let (client, pool) = app(MayHandOver, ATTACKER).await;

    // Bad input is still a 422.
    put(&client, json!({"body": 7})).await.assert_status(422);
    put(&client, json!({"body": "longer than twenty characters"}))
        .await
        .assert_status(422);
    assert_eq!(stored(&pool).await, (ATTACKER, "mine".to_owned()));

    put(&client, json!({"author_id": VICTIM, "body": "yours"}))
        .await
        .assert_ok();
    assert_eq!(stored(&pool).await, (VICTIM, "yours".to_owned()));
}
