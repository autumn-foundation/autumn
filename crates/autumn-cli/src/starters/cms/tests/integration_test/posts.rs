//! Full-flow tests (need Docker): posts, the editor and settings.

use crate::support::*;

/// A blank/whitespace-only title on a status that requires one (`publish`,
/// `private`, `future`) used to reach `AutumnError::unprocessable_msg` three
/// layers into the create transaction — the state machine's `can_publish`
/// guard for private/future, `normalize_post`'s direct-create check for
/// publish — producing the generic `application/problem+json`/error-page
/// response and discarding whatever body, excerpt and taxonomy picks the
/// author had already entered. It is now caught pre-flight and redisplays the
/// editor at 422 with the draft intact and a message next to Title.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn create_with_a_blank_title_redisplays_the_editor_with_the_draft_intact() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for status in ["publish", "private", "future"] {
        let mut fields = vec![
            ("title", "   "),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "A body nobody should lose."),
            ("status", status),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ];
        if status == "future" {
            fields.push(("publish_at", "2999-01-01T00:00"));
        }
        let resp = client
            .post("/admin/content/post")
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await;
        resp.assert_status(422);
        assert!(
            resp.header("location").is_none(),
            "a rejected {status} submission must not redirect"
        );
        resp.assert_body_contains("A body nobody should lose.")
            .assert_body_contains("must have a title");
    }
}

/// The redisplay must not silently repair a stale edit.
///
/// `EditorContext`/`editor` are shared between the GET routes (which always
/// want the row's *current* `lock_version`) and the validation-error 422
/// branch (which must echo back exactly what was submitted, stale or not) —
/// see `EditorValues::lock_version`. Getting this backwards would make a
/// rejected-then-corrected submission pass optimistic locking against an
/// edit it never actually saw, silently overwriting it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_rejected_submission_does_not_launder_a_stale_lock_version() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Concurrent Post", "v1", "draft").await;
    let stale_version = lock_version_of(id).await;

    // A concurrent edit lands and succeeds, bumping `lock_version`.
    let bump = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Concurrent Post"),
                    ("slug", ""),
                    ("excerpt", ""),
                    ("body", "v2, from someone else"),
                    ("status", "draft"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("comment_status", "open"),
                ],
            )
            .await,
        )
        .send()
        .await;
    assert_eq!(bump.status, 303, "the concurrent edit should succeed");
    assert_ne!(
        lock_version_of(id).await,
        stale_version,
        "the concurrent edit must have advanced the lock version"
    );

    // The original editor, unaware of the concurrent edit, submits the stale
    // `lock_version` it loaded with — but also a blank title while trying to
    // publish, which the pre-flight check rejects. The redisplay must carry
    // the *stale* version back, not the row's now-current one.
    let stale_form = form(&[
        ("title", "   "),
        ("slug", ""),
        ("excerpt", ""),
        ("body", "v1, edited but never saved"),
        ("status", "publish"),
        ("password", ""),
        ("taxonomy_names[post_tag]", ""),
        ("comment_status", "open"),
        ("lock_version", &stale_version.to_string()),
    ]);
    let rejected = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&stale_form)
        .send()
        .await;
    rejected
        .assert_status(422)
        .assert_body_contains(&format!(r#"value="{stale_version}""#));

    // Correcting just the title and resubmitting the same (still-stale) form
    // must now be caught by optimistic locking — not silently accepted.
    let resubmitted = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&stale_form.replacen("title=+++", "title=Fixed", 1))
        .send()
        .await;
    resubmitted.assert_status(409);
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_status_state_machine_refuses_an_undeclared_edge() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Lifecycle", "Body.", "draft").await;

    // draft -> publish is declared.
    let ok = client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(ok.status, 303);

    // publish -> future is NOT: scheduling a post that is already live is not a
    // move the graph has, and the transition must be refused rather than
    // silently applied.
    let refused = client
        .post(&format!("/admin/content/post/{id}/status?to=future"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert!(
        refused.status.is_client_error() || refused.status.is_server_error(),
        "publish -> future is not a declared edge; got {}",
        refused.status
    );

    // The post is still published.
    client
        .get("/lifecycle")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Lifecycle");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_password_protected_post_withholds_its_body_until_unlocked() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let resp = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Secret"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "The hidden text."),
            ("status", "publish"),
            ("password", "letmein"),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await;
    assert_eq!(resp.status, 303);

    sign_out(&client);
    let locked = client.get("/secret").send().await;
    locked
        .assert_ok()
        .assert_body_contains("password protected");
    assert!(
        !locked.text().contains("The hidden text."),
        "a protected post must not render its body"
    );

    // The REST API withholds it too — otherwise the password is decorative.
    let api: serde_json::Value = client.get("/api/v1/posts").send().await.assert_ok().json();
    let first = &api.as_array().expect("array")[0];
    assert_eq!(first["password_protected"], serde_json::json!(true));
    assert!(
        first.get("body").is_none(),
        "the API must omit a protected post's body: {first}"
    );
}

/// Two editors on one post: the second save is refused rather than silently
/// overwriting the first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_stale_editor_submission_is_refused() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Contested", "Original.", "publish").await;

    // Both editors loaded the form at version 0.
    let stale_version = "0";

    let first = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Contested"),
            ("slug", "contested"),
            ("excerpt", ""),
            ("body", "First editor's text."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
            ("lock_version", stale_version),
        ]))
        .send()
        .await;
    assert_eq!(first.status, 303, "the first save should succeed");

    let second = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Contested"),
            ("slug", "contested"),
            ("excerpt", ""),
            ("body", "Second editor's text."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
            ("lock_version", stale_version),
        ]))
        .send()
        .await;
    assert_eq!(
        second.status, 409,
        "a save built on a stale version must be refused, not applied"
    );

    // The first editor's text survived.
    sign_out(&client);
    client
        .get("/contested")
        .send()
        .await
        .assert_body_contains("First editor's text.");
}

/// The unlock endpoint must not answer for content the caller cannot reach.
///
/// It takes a bare post id from an unauthenticated request and its response
/// carries the row's canonical permalink. Without the reachability gate,
/// iterating ids confirmed the existence of drafts, private and trashed rows
/// and disclosed their slugs and page ancestry — with a wrong password, and
/// with no session at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn unlocking_a_hidden_post_discloses_nothing() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let draft = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Unannounced Acquisition"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Not for publication."),
            ("status", "draft"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await;
    assert_eq!(draft.status, 303);
    let draft_id = draft
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    sign_out(&client);
    let probe = client
        .post(&format!("/unlock/{draft_id}"))
        .form(&form(&[("password", "guess")]))
        .send()
        .await;
    assert_eq!(
        probe.status, 404,
        "an anonymous unlock of a draft must 404, not redirect"
    );
    assert!(
        probe.header("location").is_none(),
        "no Location header may carry a hidden post's permalink"
    );
    assert!(
        !probe.text().contains("unannounced-acquisition"),
        "the draft's slug must not appear in the response: {}",
        probe.text()
    );
}

/// Password guesses against protected content are bounded per address.
///
/// The route is unauthenticated, each request is one guess, and the redirect
/// target starts serving the body on success — a free oracle telling a client
/// when to stop.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn protected_post_password_attempts_are_throttled() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Members Only"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "The protected text."),
            ("status", "publish"),
            ("password", "correcthorse"),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await;
    assert_eq!(created.status, 303);
    let post_id = created
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    sign_out(&client);
    let mut throttled = false;
    for i in 0..25 {
        let resp = client
            .post(&format!("/unlock/{post_id}"))
            .header("X-Forwarded-For", "198.51.100.77")
            .form(&form(&[("password", &format!("guess{i}"))]))
            .send()
            .await;
        if resp.status == 429 {
            throttled = true;
            break;
        }
    }
    assert!(
        throttled,
        "unlimited password guesses must not be available to one address"
    );
}

/// A published post cannot be edited into an untitled one.
///
/// The editor's save path applies the form to a locked row and writes the
/// fields with plain Diesel — which is what makes the edit and its revision one
/// transaction, and is also what bypasses `PostHooks::before_update`. The
/// state-machine preflight only fires on a status *change*, so a crafted form
/// keeping `status=publish` while clearing the title went live untitled.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_published_post_cannot_be_saved_without_a_title() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Has A Title", "Body.", "publish").await;

    let refused = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", ""),
                    ("slug", "has-a-title"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("comment_status", "open"),
                ],
            )
            .await,
        )
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "an untitled live post must be refused: {}",
        refused.text()
    );

    // And the row is untouched.
    let post: serde_json::Value = client
        .get(&format!("/api/v1/posts/{id}"))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(post["title"], serde_json::json!("Has A Title"));
}

/// A refused deferred transition on the admin path persists nothing.
///
/// `private` and `future` are reached by transitioning the draft the editor
/// creates, so a rejection after the insert left the draft, its initial
/// revision and its term assignments committed — with each retry consuming
/// another suffixed slug.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_refused_admin_creation_persists_nothing() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for _ in 0..3 {
        let refused = client
            .post("/admin/content/post")
            .header("cookie", &cookie)
            .form(&form(&[
                ("title", ""),
                ("slug", "sneaky"),
                ("excerpt", ""),
                ("body", "Should not persist."),
                ("status", "private"),
                ("password", ""),
                ("taxonomy_names[post_tag]", ""),
                ("comment_status", "open"),
            ]))
            .send()
            .await;
        assert_eq!(refused.status, 422, "body: {}", refused.text());
    }

    let listing = client
        .get("/admin/content/post")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        !listing.contains("Should not persist."),
        "a refused creation must write nothing:\n{listing}"
    );
    sign_out(&client);
    assert_eq!(client.get("/sneaky").send().await.status, 404);
}

/// A status transition is credited to whoever performed it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_transition_is_attributed_to_the_acting_editor() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;
    let id = create_post(&client, &owner, "Awaiting Review", "Body.", "draft").await;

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

    // The Editor publishes somebody else's draft.
    client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &editor)
        .send()
        .await
        .assert_status(303);

    let history = client
        .get(&format!("/admin/content/post/{id}/revisions"))
        .header("cookie", &owner)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        history.contains("draft → publish"),
        "the transition must be in the history:\n{history}"
    );
    let transition_line = history
        .split("draft → publish")
        .nth(1)
        .expect("text after the transition summary");
    // The snapshot records the state *before* the transition, so its status is
    // the one being left — `draft` — and its author is whoever acted.
    assert!(
        transition_line.starts_with(" · draft · by Editor"),
        "the transition must be credited to the acting editor: {}",
        &transition_line[..transition_line.len().min(80)]
    );
}

/// An ordinary save does not unfile a post from taxonomies the editor hides.
///
/// `set_post_terms` replaces a post's filings wholesale, and the editor renders
/// only `category` and `post_tag` — so a save silently deleted every custom
/// taxonomy assignment, including the ones the importer had just restored. The
/// form is not evidence about taxonomies it never showed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn saving_a_post_keeps_assignments_the_editor_does_not_render() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Filed", "Body.", "publish").await;

    // A term in a taxonomy the editor has no field for, filed against the post.
    // Written directly because registering one would leak into every later
    // test through the process-global registry — and `post_terms` does not
    // care whether the taxonomy is registered, which is exactly the state an
    // import leaves behind.
    let db = TestDb::shared().await;
    try_execute(
        db,
        "INSERT INTO terms (taxonomy, name, slug, description) \
         VALUES ('genre', 'Longform', 'longform', '')",
    )
    .await
    .expect("insert custom term");
    try_execute(
        db,
        &format!(
            "INSERT INTO post_terms (post_id, term_id) \
             SELECT {id}, id FROM terms WHERE slug = 'longform'"
        ),
    )
    .await
    .expect("file the post under it");

    // An ordinary edit that names only a tag.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Filed"),
                    ("slug", "filed"),
                    ("excerpt", ""),
                    ("body", "Edited body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", "rust"),
                    ("comment_status", "open"),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    // The tag was applied, and the custom-taxonomy filing survived.
    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(editor.contains("rust"), "the tag should have been applied");

    // Read the filing back. `1/COUNT(*)` divides by zero — and so errors —
    // exactly when the row is gone, which is the assertion this needs from a
    // helper that reports success or failure rather than rows.
    let still_filed = try_execute(
        db,
        &format!(
            "SELECT 1/COUNT(*) FROM post_terms pt JOIN terms t ON t.id = pt.term_id \
             WHERE pt.post_id = {id} AND t.taxonomy = 'genre'"
        ),
    )
    .await;
    assert!(
        still_filed.is_ok(),
        "the custom-taxonomy filing was deleted by an ordinary save: {still_filed:?}"
    );
}

/// A seeded composite is all there or not there at all.
///
/// The menu and the sidebar are each a composite whose existence check reads
/// only the first row. Committed statement by statement, a run interrupted
/// after the menu row but before its items left a menu the next run reads as
/// already seeded — so the missing items were never restored, and the
/// idempotent retry this seeder advertises could not repair it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_seeded_composite_is_all_or_nothing() {
    let client = db_client().await;
    let _cookie = register(&client, "owner").await;

    // A trigger that refuses the *second* menu item, which is what an
    // interruption part-way through the composite looks like.
    try_execute(
        TestDb::shared().await,
        "CREATE FUNCTION refuse_second_item() RETURNS trigger AS $$
         BEGIN
           IF (SELECT count(*) FROM menu_items) >= 1 THEN
             RAISE EXCEPTION 'interrupted';
           END IF;
           RETURN NEW;
         END;
         $$ LANGUAGE plpgsql",
    )
    .await
    .expect("install the function");
    try_execute(
        TestDb::shared().await,
        "CREATE TRIGGER refuse_second_item BEFORE INSERT ON menu_items
         FOR EACH ROW EXECUTE PROCEDURE refuse_second_item()",
    )
    .await
    .expect("install the trigger");

    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::seed::seed_site(&mut conn)
            .await
            .expect_err("the seed fails while the trigger refuses");
    }

    // Nothing half-written: the menu row did not survive its items' failure.
    let menus: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::get_result({{crate_name}}::schema::menus::table.count(), &mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(
        menus, 0,
        "a menu with no items must not be left for the next run to read as done"
    );

    // With the fault removed, a retry seeds it completely.
    try_execute(
        TestDb::shared().await,
        "DROP TRIGGER refuse_second_item ON menu_items",
    )
    .await
    .expect("remove the trigger");
    try_execute(TestDb::shared().await, "DROP FUNCTION refuse_second_item()")
        .await
        .expect("remove the function");
    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::seed::seed_site(&mut conn)
            .await
            .expect("the retry repairs it");
    }
    let items: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::get_result({{crate_name}}::schema::menu_items::table.count(), &mut conn)
            .await
            .expect("the count")
    };
    assert!(items >= 2, "the whole menu is there, got {items} items");
}

/// A nested item of a hierarchical custom type stays reachable.
///
/// A custom type is addressed as `/{archive_base}/{slug}` with no ancestry
/// walk, and `idx_posts_type_slug` makes `(post_type, slug)` unique for it
/// whatever its parent — so there is no ambiguity to resolve. Excluding its
/// nested items from resolution instead 404'd them at the only URL the site
/// ever advertises for them. That exclusion was mine, one round earlier: the
/// rule is about being addressed by a *path*, which is pages, not about having
/// a parent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_nested_custom_type_item_is_still_reachable() {
    // Registered before the client is built; the registry is process-global.
    // The slug and archive base are deliberately unusual: the registry is
    // process-global, so a type registered here is registered for every test
    // that runs after it, and a base that collides with a slug another test
    // uses changes that test's outcome. `manuals` did exactly that to
    // `an_import_does_not_reparent_a_local_post_that_shares_a_slug`.
    {{crate_name}}::content_types::register_post_type({{crate_name}}::content_types::PostType {
        hierarchical: true,
        archive_base: "runbooks",
        ..{{crate_name}}::content_types::PostType::new("runbook", "Runbook", "Runbooks")
    })
    .expect("runbook registers cleanly");

    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let item = async |title: &str, slug: &str, parent: &str| -> String {
        let mut fields = vec![
            ("title", title),
            ("slug", slug),
            ("excerpt", ""),
            (
                "body",
                if parent.is_empty() {
                    "The parent."
                } else {
                    "The child."
                },
            ),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ];
        if !parent.is_empty() {
            fields.push(("parent_id", parent));
        }
        let response = client
            .post("/admin/content/runbook")
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await;
        assert_eq!(response.status, 303, "create {title}: {}", response.text());
        response
            .header("location")
            .expect("redirect")
            .rsplit('/')
            .next()
            .expect("id")
            .to_owned()
    };

    let parent = item("Setup", "setup", "").await;
    item("Wiring", "wiring", &parent).await;

    sign_out(&client);
    // Both at the two-segment shape the permalink builder mints for this type.
    client
        .get("/runbook/setup")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("The parent.");
    client
        .get("/runbook/wiring")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("The child.");
}

/// A capacity check serializes on something that exists even when the
/// container is empty.
///
/// `FOR UPDATE` over a container's existing children locks nothing while there
/// are none, so concurrent transactions each lock zero rows, each count zero,
/// and each insert — carrying an empty menu or sidebar straight past its bound,
/// which is the one case the check exists for. The menu row and an advisory
/// lock on the sidebar's name are the stable things to serialize on.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_capacity_check_serializes_on_an_empty_container() {
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Main"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);

    // The menu is empty and the sidebar is empty — the state in which locking
    // the children locks nothing at all.
    let mut holder = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("BEGIN")
        .execute(&mut holder)
        .await
        .expect("begin");
    // `FOR NO KEY UPDATE`, not `FOR UPDATE`. The insert's foreign key takes
    // `FOR KEY SHARE` on the menu row, which conflicts with `FOR UPDATE` — so
    // holding that would block the insert whether or not it takes the row lock
    // deliberately, and the test would pass against the bug. `NO KEY UPDATE` is
    // compatible with key share and conflicts only with the explicit
    // `FOR UPDATE` the capacity check now takes.
    diesel::sql_query("SELECT id FROM menus WHERE id = 1 FOR NO KEY UPDATE")
        .execute(&mut holder)
        .await
        .expect("hold the menu row");

    let blocked = tokio::time::timeout(std::time::Duration::from_millis(750), async {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::insert_menu_item(
            &mut conn,
            {{crate_name}}::models::NewMenuItem {
                menu_id: 1,
                parent_id: None,
                label: "Home".to_owned(),
                url: "/".to_owned(),
                post_id: None,
                term_id: None,
                position: 0,
            },
            100,
        )
        .await
    })
    .await;
    assert!(
        blocked.is_err(),
        "the insert must wait on the menu row, not race past an empty menu"
    );
    diesel::sql_query("COMMIT")
        .execute(&mut holder)
        .await
        .expect("release the menu row");

    // The sidebar's advisory lock, held from a session so an `xact` lock waits
    // on it — the same trick the hierarchy-lock test uses.
    let mut holder = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("SELECT pg_advisory_lock(7717260, hashtext('primary'))")
        .execute(&mut holder)
        .await
        .expect("hold the sidebar");
    let blocked = tokio::time::timeout(std::time::Duration::from_millis(750), async {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::insert_widget(
            &mut conn,
            {{crate_name}}::models::NewWidget {
                sidebar: "primary".to_owned(),
                kind: "search".to_owned(),
                title: "Search".to_owned(),
                settings: serde_json::json!({}),
                position: 0,
            },
            30,
        )
        .await
    })
    .await;
    assert!(
        blocked.is_err(),
        "the insert must wait on the sidebar's lock, not race past an empty sidebar"
    );
    diesel::sql_query("SELECT pg_advisory_unlock(7717260, hashtext('primary'))")
        .execute(&mut holder)
        .await
        .expect("release the sidebar");

    // Released, both go through.
    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::insert_widget(
            &mut conn,
            {{crate_name}}::models::NewWidget {
                sidebar: "primary".to_owned(),
                kind: "search".to_owned(),
                title: "Search".to_owned(),
                settings: serde_json::json!({}),
                position: 0,
            },
            30,
        )
        .await
        .expect("the insert proceeds once the lock is free");
    }
}

/// The `the_excerpt` filter reaches actual output.
///
/// The hook is documented and was applied nowhere outside its own unit test, so
/// a plugin registering it silently did nothing for visitors.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_excerpt_filter_reaches_rendered_output() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(
        &client,
        &cookie,
        "Filtered",
        "The body that becomes an excerpt.",
        "publish",
    )
    .await;

    // `bootstrap` registers a `TheContent` filter turning ` -- ` into an em
    // dash; the excerpt hook needs its own evidence, so register one here. The
    // registry is process-global, so this deliberately uses a marker no other
    // test asserts the absence of.
    {{crate_name}}::plugins::add_filter(
        {{crate_name}}::plugins::Filter::TheExcerpt,
        {{crate_name}}::plugins::DEFAULT_PRIORITY,
        |excerpt| format!("{excerpt} [EXCERPT-FILTER-RAN]"),
    );

    sign_out(&client);
    // The listing card…
    client
        .get("/")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("[EXCERPT-FILTER-RAN]");
    // …the feed…
    client
        .get("/feed")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("[EXCERPT-FILTER-RAN]");
    // …and the REST projection.
    let api: serde_json::Value = client.get("/api/v1/posts").send().await.assert_ok().json();
    assert!(
        api.as_array().expect("array")[0]["excerpt"]
            .as_str()
            .unwrap_or_default()
            .contains("[EXCERPT-FILTER-RAN]"),
        "the API projection must apply the filter too: {api}"
    );
}

/// The editor offers only statuses the state machine can actually reach.
///
/// The dropdown listed every status, but the graph declares no `publish ->
/// pending` or `publish -> future` edge — so choosing either was rejected after
/// the UI had explicitly offered it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_editor_offers_only_reachable_statuses() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Live", "Body.", "publish").await;

    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();

    // From `publish` the graph declares draft, private and trash. The dropdown
    // shows the reachable ones plus "stay put".
    assert!(
        editor.contains(r#"value="publish""#),
        "staying put is an option"
    );
    assert!(
        editor.contains(r#"value="draft""#),
        "publish -> draft is declared"
    );
    assert!(
        editor.contains(r#"value="private""#),
        "publish -> private is declared"
    );
    // …and hides the two the graph does not declare.
    assert!(
        !editor.contains(r#"value="pending""#),
        "publish -> pending is not a declared edge:\n{editor}"
    );
    assert!(
        !editor.contains(r#"value="future""#),
        "publish -> future is not a declared edge:\n{editor}"
    );

    // A draft still offers the full publisher set.
    let draft = create_post(&client, &cookie, "Unpublished", "Body.", "draft").await;
    let editor = client
        .get(&format!("/admin/content/post/{draft}"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    for value in ["draft", "pending", "publish", "private", "future"] {
        assert!(
            editor.contains(&format!(r#"value="{value}""#)),
            "a draft can reach `{value}`"
        );
    }
}

/// A settings save is all-or-nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn saving_settings_applies_every_option() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[
            ("site_title", "Renamed Site"),
            ("tagline", "A new tagline"),
            ("posts_per_page", "7"),
        ]))
        .send()
        .await
        .assert_status(303);

    let screen = client
        .get("/admin/settings")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(screen.contains("Renamed Site"));
    assert!(screen.contains("A new tagline"));
    assert!(
        screen.contains(r#"value="7""#),
        "the page size stuck:\n{screen}"
    );

    // And the public site reflects all of it, so the cache was invalidated
    // after the commit rather than before it.
    sign_out(&client);
    client
        .get("/")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Renamed Site");
}

/// A guest's identity fields are capped, not just their comment body.
///
/// `/comments/{post_id}` is unauthenticated with the shipped defaults and the
/// form's `maxlength` attributes are a browser convenience; `author_url` has no
/// input on the form at all. Uncapped, a handful of accepted comments carry
/// request-sized values that the moderation queue then renders fifty at a time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_guests_identity_fields_are_capped() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Caps", "Body.", "publish").await;

    sign_out(&client);
    let long_name = "n".repeat(81);
    let long_email = format!("{}@example.com", "e".repeat(250));
    let long_url = format!("https://example.com/{}", "u".repeat(200));

    for (label, fields) in [
        (
            "name",
            vec![
                ("body", "Hello"),
                ("author_name", long_name.as_str()),
                ("author_email", "guest@example.com"),
            ],
        ),
        (
            "email",
            vec![
                ("body", "Hello"),
                ("author_name", "Guest"),
                ("author_email", long_email.as_str()),
            ],
        ),
        (
            "url",
            vec![
                ("body", "Hello"),
                ("author_name", "Guest"),
                ("author_email", "guest@example.com"),
                ("author_url", long_url.as_str()),
            ],
        ),
    ] {
        let refused = client
            .post(&format!("/comments/{post_id}"))
            .form(&form(&fields))
            .send()
            .await;
        assert_ne!(
            refused.status,
            303,
            "an oversized {label} must be refused: {}",
            refused.text()
        );
    }

    // A signed-in commenter's name and email come from their account rather
    // than the request, so they are not capped here — enforcing an account
    // rule at the comment door would refuse a legitimate long display name.
    sign_out(&client);
    let reader = register(&client, "reader").await;
    let long_display = "D".repeat(120);
    client
        .post("/admin/users/2")
        .header("cookie", &cookie)
        .form(&form(&[
            ("role", "subscriber"),
            ("email", "reader@example.com"),
            ("display_name", long_display.as_str()),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &reader)
        .form(&form(&[("body", "From the account.")]))
        .send()
        .await
        .assert_status(303);
}

/// The content-administration list is paginated in SQL.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_content_admin_list_is_paginated() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // 60 posts, newest first by `updated_at`: `Item 01` is the most recent.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO posts (post_type, title, slug, excerpt, body, status, author_id,
                            password, comment_status, menu_order, updated_at)
         SELECT 'post',
                'Item ' || lpad(g::text, 2, '0'),
                'item-' || lpad(g::text, 2, '0'),
                '', 'Body.', 'publish', 1, '', 'open', 0,
                NOW() - (g || ' minutes')::interval
         FROM generate_series(1, 60) AS g",
    )
    .await
    .expect("seed the content list");

    let first = client
        .get("/admin/content/post")
        .header("cookie", &cookie)
        .send()
        .await;
    first.assert_ok();
    let first = first.text();
    assert!(first.contains("Item 01"), "the newest row leads page one");
    assert!(first.contains("Item 50"), "page one holds a full page");
    assert!(
        !first.contains("Item 51"),
        "page one must stop at the page size rather than render the whole table"
    );
    assert!(first.contains("Page 1 of 2"));

    let second = client
        .get("/admin/content/post?page=2")
        .header("cookie", &cookie)
        .send()
        .await;
    second.assert_ok();
    let second = second.text();
    assert!(second.contains("Item 60"), "the tail is reachable");
    assert!(
        !second.contains("Item 01"),
        "page two must not repeat page one"
    );

    // The status filter and the search still apply, and are applied in SQL
    // alongside the bound rather than to rows already loaded.
    let drafts = client
        .get("/admin/content/post?status=draft")
        .header("cookie", &cookie)
        .send()
        .await;
    drafts.assert_ok();
    assert!(!drafts.text().contains("Item 01"));

    let searched = client
        .get("/admin/content/post?s=Item")
        .header("cookie", &cookie)
        .send()
        .await;
    searched.assert_ok();
    let searched = searched.text();
    assert!(searched.contains("Item 01"));
    assert!(
        !searched.contains("Item 51"),
        "a search is bounded too, not just the unfiltered list"
    );

    // A Contributor's restriction is a predicate, not a filter applied after
    // the page was already chosen — otherwise their page one would be mostly
    // empty rows they cannot open.
    sign_out(&client);
    let contributor = register(&client, "contributor").await;
    client
        .post("/admin/users/2")
        .header("cookie", &cookie)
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
    let theirs = client
        .get("/admin/content/post")
        .header("cookie", &contributor)
        .send()
        .await;
    theirs.assert_ok();
    assert!(
        !theirs.text().contains("Item 01"),
        "a Contributor must not see another account's content"
    );
}

/// A validation-rejected redisplay must carry the *submitted* `lock_version`
/// forward, not the row's current one — otherwise a stale edit's retry
/// silently stops being stale.
///
/// Concretely: editor A loads the form at version 1. Editor B saves first,
/// advancing the row to version 2. A submits their (now-stale) version-1 form
/// with a scheduling mistake (`status=future`, no date); `validate_fields`
/// rejects it and redisplays the editor. If that redisplay's hidden
/// `lock_version` field were stamped from the freshly-reloaded row (version 2)
/// instead of from A's own stale submission (version 1), fixing the date and
/// resubmitting would pass the stale-edit check it should fail, silently
/// overwriting B's edit — exactly the loss `expected_lock_version` exists to
/// prevent. This must still return 409, not 303.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn validation_redisplay_keeps_the_submitted_stale_lock_version() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Editor A's starting point"),
            ("slug", "race"),
            ("excerpt", ""),
            ("body", "Original body."),
            ("status", "draft"),
            ("password", ""),
        ]))
        .send()
        .await;
    created.assert_status(303);
    let id = created
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;
    let stale_version: i32 = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id.parse::<i64>().expect("id"))
            .select({{crate_name}}::schema::posts::lock_version)
            .first(&mut conn)
            .await
            .expect("the post")
    };

    // Editor B saves first, advancing the row past the version A's form was
    // rendered from.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Editor B's save"),
                    ("slug", "race"),
                    ("excerpt", ""),
                    ("body", "Editor B's body."),
                    ("status", "draft"),
                    ("password", ""),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    // Editor A submits their stale version-1 form with a scheduling mistake.
    let resp = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Editor A's edit"),
            ("slug", "race"),
            ("excerpt", ""),
            ("body", "Editor A's body."),
            ("status", "future"),
            ("password", ""),
            ("lock_version", &stale_version.to_string()),
        ]))
        .send()
        .await;
    resp.assert_status(422);
    let body = resp.text();
    assert!(
        body.contains(&format!(r#"name="lock_version" value="{stale_version}""#)),
        "the redisplay must stamp back the version A actually submitted, not the row's current \
         (already-advanced) version: {body}"
    );

    // A fixes the date and resubmits the same (still-stale) lock_version, as
    // the redisplayed form's hidden field instructs them to.
    let future = (autumn_web::time::ambient_civil_utc()
        + autumn_web::time::SignedDuration::from_hours(24))
    .strftime("%Y-%m-%dT%H:%M")
    .to_string();
    let retry = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Editor A's edit"),
            ("slug", "race"),
            ("excerpt", ""),
            ("body", "Editor A's body."),
            ("status", "future"),
            ("password", ""),
            ("lock_version", &stale_version.to_string()),
            ("publish_at", future.as_str()),
        ]))
        .send()
        .await;
    retry.assert_status(409);

    let stored_title: String = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id.parse::<i64>().expect("id"))
            .select({{crate_name}}::schema::posts::title)
            .first(&mut conn)
            .await
            .expect("the post")
    };
    assert_eq!(
        stored_title, "Editor B's save",
        "editor A's stale retry must not overwrite editor B's save"
    );
}

/// An edit without a version stamp is refused, not silently unguarded.
///
/// `update_post_with_revision` takes an `Option` because the importer and the
/// API legitimately have no form behind them. For the editor a missing, empty
/// or unparseable value is not "no form" — it is a form whose guard has been
/// removed, and falling through to `None` disabled the stale-edit check
/// entirely, so a crafted save could overwrite an edit committed after the form
/// was loaded.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_edit_without_a_version_stamp_is_refused() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Contested", "First.", "publish").await;

    let fields = |version: Option<&str>| {
        let mut fields = vec![
            ("title", "Contested"),
            ("slug", "contested"),
            ("excerpt", ""),
            ("body", "Overwritten."),
            ("status", "publish"),
            ("password", ""),
            ("comment_status", "open"),
        ];
        if let Some(version) = version {
            fields.push(("lock_version", version));
        }
        form(&fields)
    };

    for (label, version) in [
        ("missing", None),
        ("empty", Some("")),
        ("malformed", Some("not-a-number")),
    ] {
        let refused = client
            .post(&format!("/admin/content/post/{id}"))
            .header("cookie", &cookie)
            .form(&fields(version))
            .send()
            .await;
        assert_eq!(
            refused.status,
            422,
            "a {label} version stamp must be refused rather than skipping the check: {}",
            refused.text()
        );
    }

    // The body is untouched by any of them.
    sign_out(&client);
    client
        .get("/contested")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("First.");

    // A stale-but-well-formed version is still refused by the existing check,
    // and the current one still saves — the requirement is on the stamp being
    // present, not on the guard changing.
    let current: i32 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id)
            .select({{crate_name}}::schema::posts::lock_version)
            .first(&mut conn)
            .await
            .expect("the post")
    };
    let stale = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&fields(Some(&(current - 1).to_string())))
        .send()
        .await;
    assert_ne!(stale.status, 303, "a stale save must still be refused");

    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&fields(Some(&current.to_string())))
        .send()
        .await
        .assert_status(303);
    sign_out(&client);
    client
        .get("/contested")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Overwritten.");
}

/// The publish sweep works in bounded batches.
///
/// Loading every due post held each one's whole body in memory before
/// publishing any of them, so a backlog — downtime, or many authors scheduling
/// the same slot — could exhaust the task or run past its next tick.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_publish_sweep_drains_a_backlog_in_batches() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Anchor", "Body.", "draft").await;

    // 150 posts all due, more than one batch. Seeded directly: scheduling them
    // through the editor is not what this is about.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO posts (post_type, title, slug, excerpt, body, status, author_id,
                            password, comment_status, menu_order, published_at)
         SELECT 'post',
                'Due ' || lpad(g::text, 3, '0'),
                'due-' || lpad(g::text, 3, '0'),
                '', 'Body.', 'future', 1, '', 'open', 0,
                NOW() - (g || ' minutes')::interval
         FROM generate_series(1, 150) AS g",
    )
    .await
    .expect("seed the backlog");

    let due_count = async || -> i64 {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::status.eq("future"))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the backlog")
    };
    assert_eq!(due_count().await, 150);

    // One sweep claims a bounded batch, not the lot.
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
    let batch = {{crate_name}}::content::due_scheduled_posts(&mut conn, {{crate_name}}::tasks::PUBLISH_BATCH)
        .await
        .expect("a batch");
    assert_eq!(
        batch.len(),
        100,
        "a sweep must claim a bounded batch, not the whole backlog"
    );

    // Oldest first, so a backlog drains in the order the schedules were meant
    // to fire rather than starving the earliest posts. `due-150` is the one
    // seeded furthest in the past.
    assert_eq!(batch[0].slug, "due-150");
    assert_eq!(batch[99].slug, "due-051");

    // Publishing that batch leaves exactly the remainder for the next tick.
    for post in &batch {
        let status = post
            .transition_status_to("publish")
            .expect("a due post publishes");
        {{crate_name}}::content::publish_due_post(&mut conn, post.id, post.published_at, &status)
            .await
            .expect("publish");
    }
    assert_eq!(due_count().await, 50, "the rest wait for the next tick");
    let batch = {{crate_name}}::content::due_scheduled_posts(&mut conn, {{crate_name}}::tasks::PUBLISH_BATCH)
        .await
        .expect("a batch");
    assert_eq!(batch.len(), 50, "and the next tick drains them");
}

/// A creation that fails part-way leaves no post behind.
///
/// The insert used to commit on its own, with the revision, the filings and any
/// deferred transition following as separate transactions behind an unwind. An
/// unwind covers a failed statement; it does not cover a cancelled request or a
/// process that stops existing, either of which left an immediately-public post
/// with no taxonomy or revision history, or a requested private post stuck as a
/// draft, with no marker a retry could resume from.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_interrupted_creation_leaves_no_post() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // Fail the run after the row is written but before the work that completes
    // it, which is the window the transaction closes. A trigger on `revisions`
    // stands in for the process death that would do it in practice.
    let db = TestDb::shared().await;
    try_execute(
        db,
        "CREATE OR REPLACE FUNCTION refuse_revision() RETURNS trigger AS $$
         BEGIN
             IF NEW.summary = 'Created' THEN RAISE EXCEPTION 'boom'; END IF;
             RETURN NEW;
         END; $$ LANGUAGE plpgsql",
    )
    .await
    .expect("create the trigger function");
    try_execute(db, "DROP TRIGGER IF EXISTS refuse_revision ON revisions")
        .await
        .expect("clear any previous trigger");
    try_execute(
        db,
        "CREATE TRIGGER refuse_revision BEFORE INSERT ON revisions
         FOR EACH ROW EXECUTE FUNCTION refuse_revision()",
    )
    .await
    .expect("install the trigger");

    let failed = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Half Made"),
            ("slug", "half-made"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await;
    assert_ne!(failed.status, 303, "the creation must not report success");

    let rows: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("half-made"))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(
        rows, 0,
        "the insert has to roll back with the work that completes it"
    );

    try_execute(db, "DROP TRIGGER refuse_revision ON revisions")
        .await
        .expect("remove the trigger");

    // And the same submission succeeds once the failure is gone, with its
    // revision in place.
    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Half Made"),
            ("slug", "half-made"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await;
    assert_eq!(created.status, 303, "body: {}", created.text());
    let id = created
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();
    client
        .get(&format!("/admin/content/post/{id}/revisions"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Created");
}

/// A refused item keeps its category target even when the bounded category
/// list no longer includes it — otherwise the browser would select "No
/// category" and the resubmitted item would silently lose its target.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_refused_item_keeps_a_target_outside_the_bounded_lists() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Primary"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);
    try_execute(
        TestDb::shared().await,
        "INSERT INTO terms (taxonomy, name, slug, description, post_count)
         SELECT 'category', 'cat-' || lpad(g::text, 3, '0'),
                'cat-' || lpad(g::text, 3, '0'), '', 0
         FROM generate_series(1, 250) AS g",
    )
    .await
    .expect("seed the terms");

    // cat-250 (id 250) is beyond the first 200 offered.
    let refused = client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[("label", " "), ("term_id", "250")]))
        .send()
        .await;
    refused.assert_status(422);
    refused.assert_body_contains(r#"<option value="250" selected>cat-250"#);
}

/// A dashboard count that cannot be read is an error, not a zero.
///
/// `unwrap_or(0)` rendered a transient database failure as "you have no
/// published posts" — a screen that lies plausibly, with nothing to suggest
/// looking at the logs.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_dashboard_count_failure_is_not_reported_as_zero() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Live", "Body.", "publish").await;

    // The healthy reading first, so the failure below is the only variable.
    client
        .get("/admin")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Posts");

    // A count that cannot be answered. The dashboard must fail rather than
    // report an inaccurate figure.
    let db = TestDb::shared().await;
    try_execute(db, "ALTER TABLE posts RENAME TO posts_hidden")
        .await
        .expect("hide the table");
    let broken = client.get("/admin").header("cookie", &cookie).send().await;
    let status = broken.status;
    try_execute(db, "ALTER TABLE posts_hidden RENAME TO posts")
        .await
        .expect("restore the table");
    assert_ne!(
        status, 200,
        "a dashboard that cannot count must say so rather than render zeros"
    );

    // And it recovers once the fault is gone.
    client
        .get("/admin")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok();
}

/// A refused timezone or date format redisplays the form with every other
/// field intact, and the reason beside the field that caused it (#3098).
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_refused_setting_is_redisplayed_with_its_input() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let bad_zone = client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[
            ("site_title", "Keep Me"),
            ("tagline", "Keep Tagline"),
            ("timezone", "Mars/Olympus"),
        ]))
        .send()
        .await;
    bad_zone.assert_status(422);
    assert!(bad_zone.header("location").is_none());
    bad_zone
        .assert_body_contains("Mars/Olympus")
        .assert_body_contains("not a timezone")
        .assert_body_contains(r#"role="alert""#)
        .assert_body_contains(r#"aria-describedby="timezone-error""#)
        .assert_body_contains(r#"aria-invalid="true""#)
        .assert_body_contains(r#"value="Keep Me""#)
        .assert_body_contains(r#"value="Keep Tagline""#)
        .assert_body_contains("autofocus");

    let bad_format = client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[
            ("site_title", "Keep Me"),
            ("date_format", "%"),
        ]))
        .send()
        .await;
    bad_format.assert_status(422);
    bad_format
        .assert_body_contains("cannot be rendered")
        .assert_body_contains(r#"aria-describedby="date_format-error""#)
        .assert_body_contains(r#"value="%""#)
        .assert_body_contains(r#"value="Keep Me""#);

    // Nothing was saved by either refusal.
    client
        .get("/admin/settings")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains(r#"value="Autumn CMS""#);
}
