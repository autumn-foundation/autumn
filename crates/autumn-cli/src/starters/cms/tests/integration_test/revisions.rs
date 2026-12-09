//! Full-flow tests (need Docker): revisions.

use crate::support::*;

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn editing_a_post_records_a_restorable_revision() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Versioned", "First draft.", "publish").await;

    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Versioned"),
                    ("slug", "versioned"),
                    ("excerpt", ""),
                    ("body", "Second draft."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    client
        .get("/versioned")
        .send()
        .await
        .assert_body_contains("Second draft.");

    // The history holds the pre-edit snapshot.
    let history = client
        .get(&format!("/admin/content/post/{id}/revisions"))
        .header("cookie", &cookie)
        .send()
        .await;
    history.assert_ok().assert_body_contains("First draft.");

    // Restoring the first revision brings the old text back. Revision 1 is the
    // "Created" snapshot the create path records.
    client
        .post(&format!("/admin/content/post/{id}/revisions/1/restore"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    client
        .get("/versioned")
        .send()
        .await
        .assert_body_contains("First draft.");
}

/// A revision records who made the edit, not who owns the post.
///
/// `revisions.author_id` stored the post's owner, so every collaborative edit
/// was credited to the wrong account — and nothing rendered the field, which is
/// why it could stay wrong unnoticed. The history shows it now.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_revision_is_attributed_to_the_editor_who_made_it() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;
    let id = create_post(&client, &owner, "Collaborative", "First draft.", "draft").await;

    // A second account, promoted to Editor so it may edit somebody else's post.
    sign_out(&client);
    let editor = register(&client, "editor").await;
    client
        .post("/admin/users/2")
        .header("cookie", &owner)
        .form(&form(&[
            ("role", "editor"),
            ("email", "editor@example.com"),
            ("display_name", "Editor"),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &editor)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Collaborative"),
                    ("slug", "collaborative"),
                    ("excerpt", ""),
                    ("body", "Edited by somebody else."),
                    ("status", "draft"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("comment_status", "open"),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    let history = client
        .get(&format!("/admin/content/post/{id}/revisions"))
        .header("cookie", &owner)
        .send()
        .await;
    let html = history.assert_ok().text();
    assert!(
        html.contains("by Editor"),
        "the revision must be credited to the account that made the edit:\n{html}"
    );
    assert!(
        !html.contains("by Owner"),
        "and not to the post's owner:\n{html}"
    );
}

/// Restoring an untitled revision onto a live post is refused.
///
/// A revision captured while the post was an untitled draft is legitimate;
/// restoring it keeps the live status, so it would write the empty title past
/// the invariant every other edit path enforces.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn restoring_an_untitled_revision_onto_a_live_post_is_refused() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // An untitled draft. Legal: the title invariant applies to live content.
    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", ""),
            ("slug", "work-in-progress"),
            ("excerpt", ""),
            ("body", "First body."),
            ("status", "draft"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    assert_eq!(created.status, 303, "body: {}", created.text());
    let id: i64 = created
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .parse()
        .expect("numeric id");

    // Its initial revision therefore carries an empty title. Now give it one
    // and publish.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Final Title"),
                    ("slug", "work-in-progress"),
                    ("excerpt", ""),
                    ("body", "Second body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("comment_status", "open"),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    // The oldest revision is the untitled snapshot.
    let history = client
        .get(&format!("/admin/content/post/{id}/revisions"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let untitled_revision = history
        .match_indices("/revisions/")
        .filter_map(|(at, _)| {
            history[at + "/revisions/".len()..]
                .split('/')
                .next()
                .and_then(|id| id.parse::<i64>().ok())
        })
        .min()
        .expect("at least one revision");

    let refused = client
        .post(&format!(
            "/admin/content/post/{id}/revisions/{untitled_revision}/restore"
        ))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "restoring an untitled revision onto a live post must be refused: {}",
        refused.text()
    );

    // The live post is untouched.
    let post: serde_json::Value = client
        .get(&format!("/api/v1/posts/{id}"))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(post["title"], serde_json::json!("Final Title"));
}

/// A post created through the API gets the same history as one created in the
/// admin.
///
/// The admin's create transaction records an initial revision and the API's did
/// not, so "restore this revision" meant something different depending on which
/// supported write surface made the content — and the first edit would snapshot
/// a body whose predecessor was nowhere.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_api_created_post_gets_an_initial_revision() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let created = client
        .post("/api/v1/posts")
        .header("cookie", &cookie)
        .json(&serde_json::json!({
            "title": "Through the API",
            "body": "Body.",
            "status": "draft"
        }))
        .send()
        .await;
    assert!(
        created.status.is_success(),
        "create: {} {}",
        created.status,
        created.text()
    );

    let revisions: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::get_result({{crate_name}}::schema::revisions::table.count(), &mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(
        revisions, 1,
        "a post created through the API starts with the same history as one \
         created in the admin"
    );
}

/// A backup carries the revision history.
///
/// Revisions are a supported feature, and a restore that drops them takes away
/// the ability to roll content back — silently, since nothing on the restored
/// post says its history used to exist.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_export_carries_revision_history() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Revised", "First draft.", "publish").await;

    // Two edits, so there is a history worth keeping.
    for body in ["Second draft.", "Third draft."] {
        client
            .post(&format!("/admin/content/post/{id}"))
            .header("cookie", &cookie)
            .form(
                &edit_form(
                    &id,
                    &[
                        ("title", "Revised"),
                        ("slug", "revised"),
                        ("excerpt", ""),
                        ("body", body),
                        ("status", "publish"),
                        ("password", ""),
                        ("taxonomy_names[post_tag]", ""),
                    ],
                )
                .await,
            )
            .send()
            .await
            .assert_status(303);
    }

    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        payload.contains("First draft.") && payload.contains("Second draft."),
        "the snapshots travel, not just the current body:\n{payload}"
    );

    let fresh = db_client().await;
    let cookie = register(&fresh, "owner").await;
    import_export(&fresh, &cookie, &payload).await.assert_ok();

    let bodies: Vec<String> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::load(
            {{crate_name}}::schema::revisions::table
                .order({{crate_name}}::schema::revisions::created_at.asc())
                .select({{crate_name}}::schema::revisions::body),
            &mut conn,
        )
        .await
        .expect("the revisions")
    };
    assert!(
        bodies.contains(&"First draft.".to_owned()) && bodies.contains(&"Second draft.".to_owned()),
        "the history comes back: {bodies:?}"
    );
    // And it is the file's history, not the restore's own bookkeeping: the
    // import creates every post as a draft and transitions it, and both record
    // snapshots of their own.
    assert!(
        !bodies.iter().any(|body| body == "Third draft."),
        "the restore's own snapshots do not survive beside it: {bodies:?}"
    );

    // The author travels too.
    let authors: Vec<Option<i64>> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::load(
            {{crate_name}}::schema::revisions::table.select({{crate_name}}::schema::revisions::author_id),
            &mut conn,
        )
        .await
        .expect("the authors")
    };
    assert!(
        authors.iter().any(Option::is_some),
        "a snapshot's editor is resolved back to an account: {authors:?}"
    );
}

/// Restoring a revision is authorized against the row as locked.
///
/// A Contributor may edit their own draft but not a published post. If an
/// Editor publishes it between the handler's check and the transaction, the
/// stale `draft` would keep the request authorized and the restore would
/// rewrite the body of live content the Contributor can no longer touch. The
/// re-check lives inside the transaction, so the call is made directly here —
/// through the route the handler's own pre-check would refuse first, and the
/// test would pass with the inner check deleted.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn restoring_a_revision_is_authorized_against_the_locked_row() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let owner = register(&client, "owner").await;

    sign_out(&client);
    let contributor = register(&client, "contributor").await;
    client
        .post("/admin/users/2")
        .header("cookie", &owner)
        .form(&form(&[
            ("role", "contributor"),
            ("email", "contributor@example.com"),
            ("display_name", "Contributor"),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    let id = create_post(&client, &contributor, "Their Draft", "Original.", "draft").await;

    // The owner publishes it. The Contributor's capability over it is gone.
    client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &owner)
        .send()
        .await
        .assert_status(303);

    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
    let actor: {{crate_name}}::models::User = {{crate_name}}::schema::users::table
        .filter({{crate_name}}::schema::users::username.eq("contributor"))
        .select({{crate_name}}::models::User::as_select())
        .first(&mut conn)
        .await
        .expect("the contributor account");
    let revision_id: i64 = {{crate_name}}::schema::revisions::table
        .filter({{crate_name}}::schema::revisions::post_id.eq(id))
        .select({{crate_name}}::schema::revisions::id)
        .order({{crate_name}}::schema::revisions::id.asc())
        .first(&mut conn)
        .await
        .expect("the initial revision");

    let refused =
        {{crate_name}}::content::restore_revision(&mut conn, id, revision_id, Some(actor.id), Some(&actor))
            .await;
    assert!(
        refused.is_err(),
        "the restore must re-check the capability against the locked row"
    );

    // The process's own paths — the importer, the seeder — still have no actor
    // and are still allowed.
    {{crate_name}}::content::restore_revision(&mut conn, id, revision_id, None, None)
        .await
        .expect("an actorless restore is the scheduler's, not a user's");
}
