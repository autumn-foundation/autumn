//! Full-flow tests (need Docker): the JSON API.

use crate::support::*;

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_api_never_serves_a_password_hash() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Bylined", "Body.", "publish").await;

    let authors = client.get("/api/v1/authors").send().await;
    let body = authors.assert_ok().text();
    assert!(
        !body.contains("password_hash") && !body.contains("$2b$"),
        "the authors endpoint leaked credential material: {body}"
    );
}

/// A failed private creation leaves nothing behind.
///
/// `private` is reached by transitioning a draft, and that edge carries the
/// `can_publish` guard — so an empty title committed the draft, then failed,
/// leaving a row the client never asked for and each retry allocating another
/// suffixed slug.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_refused_private_api_creation_persists_nothing() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for _ in 0..3 {
        let refused = client
            .post("/api/v1/posts")
            .header("cookie", &cookie)
            .json(&serde_json::json!({
                "title": "",
                "body": "No title here.",
                "status": "private",
            }))
            .send()
            .await;
        assert_eq!(refused.status, 422, "body: {}", refused.text());
    }

    // Nothing was written by any of the three attempts.
    let listing = client
        .get("/admin/content/post")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        !listing.contains("No title here."),
        "a refused creation must persist nothing:\n{listing}"
    );
}

/// An API creation that fails part-way leaves no post behind.
///
/// `private` is reached by transitioning a draft, and the insert used to commit
/// on its own with the transition following behind an unwind — which covers a
/// failed statement, not a cancelled request or a process that stops existing.
/// The caller then received no post while a draft stayed behind, and each retry
/// consumed another suffixed slug.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_interrupted_api_creation_leaves_no_post() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let db = TestDb::shared().await;
    try_execute(
        db,
        "CREATE OR REPLACE FUNCTION refuse_private() RETURNS trigger AS $$
         BEGIN
             IF NEW.status = 'private' THEN RAISE EXCEPTION 'boom'; END IF;
             RETURN NEW;
         END; $$ LANGUAGE plpgsql",
    )
    .await
    .expect("create the trigger function");
    try_execute(db, "DROP TRIGGER IF EXISTS refuse_private ON posts")
        .await
        .expect("clear any previous trigger");
    try_execute(
        db,
        "CREATE TRIGGER refuse_private BEFORE UPDATE ON posts
         FOR EACH ROW EXECUTE FUNCTION refuse_private()",
    )
    .await
    .expect("install the trigger");

    let refused = client
        .post("/api/v1/posts")
        .header("cookie", &cookie)
        .json(&serde_json::json!({
            "title": "Behind Closed Doors",
            "body": "Body.",
            "status": "private"
        }))
        .send()
        .await;
    assert_ne!(
        refused.status,
        201,
        "the creation must not report success: {}",
        refused.text()
    );

    let rows: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(
        rows, 0,
        "the insert has to roll back with the transition that completes it"
    );

    try_execute(db, "DROP TRIGGER refuse_private ON posts")
        .await
        .expect("remove the trigger");

    // The same request succeeds once the failure is gone.
    let created = client
        .post("/api/v1/posts")
        .header("cookie", &cookie)
        .json(&serde_json::json!({
            "title": "Behind Closed Doors",
            "body": "Body.",
            "status": "private"
        }))
        .send()
        .await;
    assert_eq!(created.status, 201, "body: {}", created.text());
    assert_eq!(
        created.json::<serde_json::Value>()["slug"],
        "behind-closed-doors"
    );
}
