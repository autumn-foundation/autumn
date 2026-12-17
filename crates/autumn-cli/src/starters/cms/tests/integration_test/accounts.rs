//! Full-flow tests (need Docker): accounts, authors and CSRF.

use crate::support::*;

/// Every POST form carries a token the layer will actually look for, and a
/// submission without one is refused.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn forms_carry_a_csrf_token_the_layer_accepts() {
    let client = csrf_client().await;

    // The registration form renders a token…
    let page = client.get("/register").send().await.assert_ok().text();
    let (field, token) = scrape_csrf(&page);
    assert_eq!(
        field, "_csrf",
        "the hidden field must use the configured `security.csrf.form_field`; \
         a form that invents its own name submits a token nothing validates"
    );

    // …a submission carrying it is accepted…
    let accepted = client
        .post("/register")
        .form(&form(&[
            ("username", "owner"),
            ("email", "owner@example.com"),
            ("password", "correct-horse-battery-staple"),
            (field.as_str(), token.as_str()),
        ]))
        .send()
        .await;
    assert_eq!(
        accepted.status,
        303,
        "a token-carrying submission must be accepted; body: {}",
        accepted.text()
    );

    // …and one without it is refused.
    let refused = client
        .post("/register")
        .form(&form(&[
            ("username", "intruder"),
            ("email", "intruder@example.com"),
            ("password", "correct-horse-battery-staple"),
        ]))
        .send()
        .await;
    assert!(
        refused.status.is_client_error(),
        "a submission with no CSRF token must be refused, got {}",
        refused.status
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_first_registered_account_owns_the_site() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // An administrator lands on the dashboard and sees every capability.
    client
        .get("/admin")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Administrator")
        .assert_body_contains("manage_options");

    // The second account is a Subscriber, and a Subscriber has no admin.
    let subscriber = register(&client, "reader").await;
    let resp = client
        .get("/admin")
        .header("cookie", &subscriber)
        .send()
        .await;
    assert_eq!(
        resp.status, 403,
        "a signed-in account without the capability gets a 403, not a redirect"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_contributor_cannot_publish_their_own_draft() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;

    // The owner creates a contributor.
    client
        .post("/admin/users")
        .header("cookie", &owner)
        .form(&form(&[
            ("username", "carla"),
            ("email", "carla@example.com"),
            ("password", "correct-horse-battery-staple"),
            ("role", "contributor"),
            ("display_name", "Carla"),
        ]))
        .send()
        .await
        .assert_status(303);

    let login = client
        .post("/login")
        .form(&form(&[
            ("username", "carla"),
            ("password", "correct-horse-battery-staple"),
        ]))
        .send()
        .await;
    assert_eq!(login.status, 303);
    let carla = session_cookie(&login);

    // A contributor submitting `status=publish` gets a draft: the editor hides
    // the option, and the server clamps it regardless of what was posted.
    let id = create_post(&client, &carla, "Contributor Draft", "Body.", "publish").await;
    sign_out(&client);
    let draft = client.get("/contributor-draft").send().await;
    assert_eq!(
        draft.status, 404,
        "a contributor's post must not be published by posting `status=publish`"
    );

    // The explicit transition route refuses too.
    let refused = client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &carla)
        .send()
        .await;
    assert_eq!(refused.status, 403);
}

/// Once an editor publishes a Contributor's draft, the Contributor can no
/// longer edit it — nor trash it, which is the more destructive of the two.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_contributor_cannot_trash_their_published_post() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;

    client
        .post("/admin/users")
        .header("cookie", &owner)
        .form(&form(&[
            ("username", "carla"),
            ("email", "carla@example.com"),
            ("password", "correct-horse-battery-staple"),
            ("role", "contributor"),
            ("display_name", "Carla"),
        ]))
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let login = client
        .post("/login")
        .form(&form(&[
            ("username", "carla"),
            ("password", "correct-horse-battery-staple"),
        ]))
        .send()
        .await;
    let carla = session_cookie(&login);
    sign_out(&client);
    let id = create_post(&client, &carla, "Carla Draft", "Body.", "draft").await;

    // The owner publishes it.
    sign_out(&client);
    client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &owner)
        .send()
        .await
        .assert_status(303);

    // Confirm it really published — a 303 alone would also be the guard's
    // redirect to /login, which is how the first draft of this test passed
    // while the transition silently never happened.
    sign_out(&client);
    let published: serde_json::Value = client.get("/api/v1/posts").send().await.json();
    assert_eq!(
        published.as_array().map(Vec::len),
        Some(1),
        "the owner's publish must have taken effect: {published}"
    );

    // Carla can no longer trash it.
    sign_out(&client);
    let refused = client
        .post(&format!("/admin/content/post/{id}/status?to=trash"))
        .header("cookie", &carla)
        .send()
        .await;
    assert_eq!(
        refused.status, 403,
        "a contributor must not be able to trash content they can no longer edit"
    );

    sign_out(&client);
    client.get("/carla-draft").send().await.assert_ok();
}

/// An account with nothing published has no author archive.
///
/// The `Some(author)` branch returned a 200 carrying the account's public name
/// and profile, so on a site with open registration `/author/<username>`
/// answered "does this person have an account here?" for anyone who asked —
/// while `/api/v1/authors` already refused to list them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_author_archive_needs_published_content() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;
    create_post(&client, &owner, "Owner Post", "Body.", "publish").await;

    // A second account that has published nothing.
    sign_out(&client);
    register(&client, "lurker").await;
    sign_out(&client);

    assert_eq!(
        client.get("/author/lurker").send().await.status,
        404,
        "an account with no public content must not have an archive"
    );
    let unknown = client.get("/author/nobody-at-all").send().await;
    assert_eq!(
        unknown.status, 404,
        "and it must be indistinguishable from an account that does not exist"
    );

    // The author who has published still has one.
    client
        .get("/author/owner")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Owner Post");
}

/// Restoring a disabled plugin's taxonomy keeps its hierarchy.
///
/// The export now carries the terms of a plugin that was disabled when the
/// backup was taken. Restoring one while that plugin is *still* disabled read
/// "not registered" as "has no hierarchy" and dropped every parent — and
/// re-enabling the plugin afterwards found the taxonomy permanently flattened,
/// because a second import only re-parents rows it created itself.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn restoring_an_unregistered_taxonomy_keeps_its_hierarchy() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A file describing a nested taxonomy nothing registers. Slugs no other
    // test uses: the registry is process-global.
    let payload = serde_json::json!({
        "version": 5,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {
                "taxonomy": "dozing-plugin", "name": "Parent", "slug": "dozing-parent",
                "description": "", "parent": null
            },
            {
                "taxonomy": "dozing-plugin", "name": "Child", "slug": "dozing-child",
                "description": "", "parent": "dozing-parent"
            }
        ]
    })
    .to_string();

    import_export(&client, &cookie, &payload).await.assert_ok();

    let (child_parent, parent_id): (Option<i64>, i64) = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = test_db().pool().get().await.expect("conn");
        let child_parent = RunQueryDsl::first(
            {{crate_name}}::schema::terms::table
                .filter({{crate_name}}::schema::terms::slug.eq("dozing-child"))
                .select({{crate_name}}::schema::terms::parent_id),
            &mut conn,
        )
        .await
        .expect("the child");
        let parent_id = RunQueryDsl::first(
            {{crate_name}}::schema::terms::table
                .filter({{crate_name}}::schema::terms::slug.eq("dozing-parent"))
                .select({{crate_name}}::schema::terms::id),
            &mut conn,
        )
        .await
        .expect("the parent");
        (child_parent, parent_id)
    };
    assert_eq!(
        child_parent,
        Some(parent_id),
        "only the file knows the shape of a taxonomy nothing registers, so the \
         file is what to believe"
    );

    // And a registered *flat* taxonomy is still refused a parent — the rule
    // that check exists for is intact.
    let flat = serde_json::json!({
        "version": 5,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {
                "taxonomy": "post_tag", "name": "Rust", "slug": "rust",
                "description": "", "parent": null
            },
            {
                "taxonomy": "post_tag", "name": "Async", "slug": "async",
                "description": "", "parent": "rust"
            }
        ]
    })
    .to_string();
    import_export(&client, &cookie, &flat).await.assert_ok();
    let tag_parent: Option<i64> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::terms::table
                .filter({{crate_name}}::schema::terms::slug.eq("async"))
                .select({{crate_name}}::schema::terms::parent_id),
            &mut conn,
        )
        .await
        .expect("the tag")
    };
    assert_eq!(
        tag_parent, None,
        "a registered flat taxonomy still refuses a parent, whatever a file says"
    );
}

/// A term whose taxonomy is no longer registered is not linked.
///
/// A plugin that stops registering a taxonomy leaves its terms and filings in
/// place, and `permalinks::resolve` recognises a term archive only by iterating
/// the *currently registered* taxonomies — so a link built for an orphaned term
/// 404s, or resolves as unrelated page content.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_unregistered_taxonomys_terms_are_not_linked() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Filed", "Body.", "publish").await;

    // A term of a taxonomy nothing registers — the state a removed plugin
    // leaves behind. Written directly, because the admin screens are
    // registry-driven and cannot produce it.
    //
    // The slug is deliberately one no other test registers: `content_types` is
    // a process-global registry, so `shelf` — which
    // `a_registered_custom_taxonomy_is_editable` registers — is *registered* by
    // the time this runs in a full suite, and the term would be routable after
    // all. That is the same trap round 57 hit with a post type.
    // One statement per call: `try_execute` prepares, and a prepared statement
    // cannot carry several.
    try_execute(
        &test_db(),
        "INSERT INTO terms (taxonomy, name, slug, description, post_count)
         VALUES ('retired-plugin', 'Reference', 'reference', '', 1)",
    )
    .await
    .expect("seed the orphaned term");
    try_execute(
        &test_db(),
        &format!(
            "INSERT INTO post_terms (post_id, term_id)
             VALUES ({id}, (SELECT id FROM terms WHERE slug = 'reference'))"
        ),
    )
    .await
    .expect("file it under the orphaned term");

    // A category too, so the footer is not simply empty.
    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "News"),
            ("slug", ""),
            ("description", ""),
        ]))
        .send()
        .await
        .assert_status(303);
    try_execute(
        &test_db(),
        &format!(
            "INSERT INTO post_terms (post_id, term_id)
             VALUES ({id}, (SELECT id FROM terms WHERE slug = 'news'))"
        ),
    )
    .await
    .expect("file it under the category");

    sign_out(&client);
    let page = client.get("/filed").send().await.assert_ok().text();
    assert!(
        page.contains("/category/news"),
        "a registered taxonomy's term is still linked:\n{page}"
    );
    assert!(
        !page.contains("Reference") && !page.contains("/retired-plugin/reference"),
        "and one whose taxonomy nothing registers is not advertised at all"
    );
    // The link it would have minted really does go nowhere, which is the point.
    assert_eq!(
        client.get("/retired-plugin/reference").send().await.status,
        404
    );
}

/// Changing and deleting accounts are authorized against the actor's current
/// row too, not only creation.
///
/// `with_administrator_guard` locked and reloaded the *target* and never the
/// actor, so an administrator demoted or deleted while their request was in
/// flight could still promote an account they control and keep privileged
/// access through it. Fixing only `create_user_as` last round left the two
/// paths that already had a guard still deciding on the session's stale copy.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn managing_accounts_is_authorized_against_the_actors_current_row() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let _owner = register(&client, "owner").await;
    let _second = register(&client, "second").await;
    let _third = register(&client, "third").await;
    try_execute(
        &test_db(),
        "UPDATE users SET role = 'administrator' WHERE username IN ('second', 'third')",
    )
    .await
    .expect("promote");

    let id_of = async |username: &'static str| -> i64 {
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq(username))
                .select({{crate_name}}::schema::users::id),
            &mut conn,
        )
        .await
        .expect("the account")
    };
    let actor_id = id_of("second").await;
    let target_id = id_of("third").await;

    // Revoked while the request was in flight.
    try_execute(
        &test_db(),
        &format!("UPDATE users SET role = 'subscriber' WHERE id = {actor_id}"),
    )
    .await
    .expect("demote the actor");

    // A role change: the promotion the finding describes.
    let updated = {
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::content::update_user(
            &mut conn,
            actor_id,
            target_id,
            {{crate_name}}::content::UserEdit {
                role: {{crate_name}}::capabilities::Role::Administrator,
                email: "third@example.com".to_owned(),
                display_name: "Third".to_owned(),
                bio: String::new(),
                website: String::new(),
            },
        )
        .await
    };
    assert_eq!(
        updated
            .expect_err("a revoked actor may not change roles")
            .status(),
        autumn_web::prelude::StatusCode::FORBIDDEN
    );

    // And a deletion, which is a demotion to no role at all.
    let deleted = {
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::content::delete_user(&mut conn, actor_id, target_id).await
    };
    assert_eq!(
        deleted
            .expect_err("a revoked actor may not delete accounts")
            .status(),
        autumn_web::prelude::StatusCode::FORBIDDEN
    );

    let (role, present): (String, i64) = {
        let mut conn = test_db().pool().get().await.expect("conn");
        let role: String = RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .find(target_id)
                .select({{crate_name}}::schema::users::role),
            &mut conn,
        )
        .await
        .expect("the target");
        let present: i64 =
            RunQueryDsl::get_result({{crate_name}}::schema::users::table.find(target_id).count(), &mut conn)
                .await
                .expect("the count");
        (role, present)
    };
    assert_eq!(role, "administrator", "the target is unchanged");
    assert_eq!(present, 1, "and still there");
}

/// Creating an account is authorized against the actor's current row.
///
/// The handler's capability check runs at the start of a request that then
/// spends hundreds of milliseconds hashing a password — the cost is the point
/// of bcrypt, and it is a wide window. The account being created can carry any
/// role, so an administrator demoted or deleted while their request was hashing
/// could otherwise still mint a fresh administrator and keep privileged access
/// through it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn creating_an_account_is_authorized_against_the_actors_current_row() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let _owner = register(&client, "owner").await;
    let demoted = register(&client, "second").await;
    try_execute(
        &test_db(),
        "UPDATE users SET role = 'administrator' WHERE username = 'second'",
    )
    .await
    .expect("promote the second account");
    let actor_id: i64 = {
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq("second"))
                .select({{crate_name}}::schema::users::id),
            &mut conn,
        )
        .await
        .expect("the actor")
    };

    // Demoted after the session was established — which is exactly the state a
    // request that started before the demotion is holding.
    try_execute(
        &test_db(),
        &format!("UPDATE users SET role = 'subscriber' WHERE id = {actor_id}"),
    )
    .await
    .expect("demote the actor");

    // The content layer is the subject: the handler would refuse this on its
    // own check, and what has to hold is that the *write* refuses too, however
    // stale the caller's authority turns out to be.
    let outcome = {
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::content::create_user_as(
            &mut conn,
            actor_id,
            {{crate_name}}::models::NewUser {
                username: "planted".to_owned(),
                email: "planted@example.com".to_owned(),
                password_hash: "x".repeat(60).into(),
                display_name: "Planted".to_owned(),
                role: "administrator".to_owned(),
                bio: String::new(),
                website: String::new(),
            },
        )
        .await
    };
    let error = outcome.expect_err("a demoted account may not mint an administrator");
    assert_eq!(
        error.status(),
        autumn_web::prelude::StatusCode::FORBIDDEN,
        "and is told so: {error}"
    );

    let planted: i64 = {
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::get_result(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq("planted"))
                .count(),
            &mut conn,
        )
        .await
        .expect("the count")
    };
    assert_eq!(planted, 0, "and no account was created");

    // A deleted actor has no authority either — a missing row is a refusal, not
    // a fall-through.
    try_execute(
        &test_db(),
        &format!("UPDATE users SET role = 'administrator' WHERE id = {actor_id}"),
    )
    .await
    .expect("restore the role");
    let ok = {
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::content::create_user_as(
            &mut conn,
            actor_id,
            {{crate_name}}::models::NewUser {
                username: "legitimate".to_owned(),
                email: "legitimate@example.com".to_owned(),
                password_hash: "x".repeat(60).into(),
                display_name: "Legitimate".to_owned(),
                role: "editor".to_owned(),
                bio: String::new(),
                website: String::new(),
            },
        )
        .await
    };
    ok.expect("an administrator may still create accounts");
    let _ = demoted;
}

/// The edit path authorizes against the row as locked, not against what a
/// caller checked earlier.
///
/// The handler's `can_edit_post` runs on a connection released before the
/// save's transaction opens, and `lock_version` cannot stand in for it: it is
/// form data, so a crafted request names the version the row will have *after*
/// the transition it is racing. This asserts the guarantee at the function that
/// does the write, because that is where it has to hold — see the review thread
/// for why the end-to-end request is refused a step earlier today, and why
/// depending on that is the shape this PR keeps finding.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_edit_path_refuses_an_actor_the_locked_row_forbids() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let owner = register(&client, "owner").await;

    // Published, and authored by the administrator — so a Contributor may edit
    // it on neither count. Created before the second account registers, because
    // registering rotates the session the first cookie names.
    let id = create_post(&client, &owner, "Theirs", "Not yours.", "publish").await;

    let _contributor = register(&client, "scribe").await;
    try_execute(
        &test_db(),
        "UPDATE users SET role = 'contributor' WHERE username = 'scribe'",
    )
    .await
    .expect("demote to contributor");

    let contributor: {{crate_name}}::models::User = {
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq("scribe"))
                .select({{crate_name}}::models::User::as_select()),
            &mut conn,
        )
        .await
        .expect("the contributor")
    };

    let outcome = {
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::content::update_post_with_revision(
            &mut conn,
            id,
            {{crate_name}}::content::EditContext {
                editor_id: contributor.id,
                summary: "Edited".to_owned(),
                // `None`, so nothing but the authorization check can refuse
                // this — a mismatched version would be a different answer.
                expected_lock_version: None,
                record_revision: false,
                may_touch_hierarchy: false,
                actor: Some(contributor.clone()),
            },
            |post| post.body = "Overwritten.".to_owned(),
        )
        .await
    };
    let error = outcome.expect_err("a Contributor may not edit somebody else's published post");
    assert_eq!(
        error.status(),
        autumn_web::prelude::StatusCode::FORBIDDEN,
        "and is told so rather than getting a generic failure: {error}"
    );

    let body: String = {
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::posts::table
                .find(id)
                .select({{crate_name}}::schema::posts::body),
            &mut conn,
        )
        .await
        .expect("the post")
    };
    assert_eq!(body, "Not yours.", "and nothing was written");

    // The same call by an actor who *is* allowed goes through, so the check is
    // a real predicate rather than a blanket refusal.
    let owner_user: {{crate_name}}::models::User = {
        let mut conn = test_db().pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::users::table
                .filter({{crate_name}}::schema::users::username.eq("owner"))
                .select({{crate_name}}::models::User::as_select()),
            &mut conn,
        )
        .await
        .expect("the owner")
    };
    {
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::content::update_post_with_revision(
            &mut conn,
            id,
            {{crate_name}}::content::EditContext {
                editor_id: owner_user.id,
                summary: "Edited".to_owned(),
                expected_lock_version: None,
                record_revision: false,
                may_touch_hierarchy: false,
                actor: Some(owner_user.clone()),
            },
            |post| post.body = "Theirs to write.".to_owned(),
        )
        .await
        .expect("an administrator may edit it");
    }
}

/// A plugin that registers a hook from inside a hook does not hang the request.
///
/// `do_action` held the registry's read lock while running listeners, so a
/// listener calling `add_action` waited on the write lock — `RwLock` is not
/// reentrant, so the thread waited on itself, forever. Registering from inside
/// a hook is an ordinary thing for a plugin to do.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_hook_that_registers_a_hook_does_not_deadlock() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    {{crate_name}}::plugins::add_action(
        {{crate_name}}::plugins::Action::PostSaved,
        {{crate_name}}::plugins::DEFAULT_PRIORITY,
        |_| {
            // The re-entrant call. Before the fix this never returned.
            {{crate_name}}::plugins::add_filter(
                {{crate_name}}::plugins::Filter::TheTitle,
                {{crate_name}}::plugins::DEFAULT_PRIORITY,
                |title| title,
            );
        },
    );

    // Saving fires `PostSaved`; the request has to come back.
    let created = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        create_post(&client, &cookie, "Re-entrant", "Body.", "publish"),
    )
    .await
    .expect("saving must not hang while a listener registers another hook");
    assert!(created > 0);
}

/// A username has to be usable as the author archive's URL segment.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_username_that_is_not_a_url_segment_is_refused() {
    let client = db_client().await;

    // `Alice` is deliberately absent: `normalize_new_user` lowercases before it
    // validates, so it is accepted and stored as `alice`, which is a perfectly
    // good segment. Only values that cannot be normalized *into* one are
    // refused.
    for bad in [
        "alice/news",
        "alice bloggs",
        "alice?x",
        "alice.news",
        "alice%2f",
    ] {
        let resp = client
            .post("/register")
            .form(&form(&[
                ("username", bad),
                ("email", "someone@example.com"),
                ("password", "correct-horse-battery-staple"),
            ]))
            .send()
            .await;
        assert_ne!(
            resp.status, 303,
            "`{bad}` cannot be an author URL segment and must be refused"
        );
    }

    // A well-formed one still registers, and its byline resolves.
    let cookie = register(&client, "alice-bloggs").await;
    create_post(&client, &cookie, "By Alice", "Body.", "publish").await;
    sign_out(&client);
    client
        .get("/author/alice-bloggs")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("By Alice");
}

/// A shortcode handler that registers a shortcode does not hang the page.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_shortcode_that_registers_a_shortcode_does_not_deadlock() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    {{crate_name}}::shortcodes::add_shortcode("reentrant", |_| {
        // The re-entrant call. Before the fix this never returned.
        {{crate_name}}::shortcodes::add_shortcode("added-from-inside", |_| String::new());
        "<span>expanded</span>".to_owned()
    });

    create_post(
        &client,
        &cookie,
        "Shortcoded",
        "Before [reentrant] after.",
        "publish",
    )
    .await;

    sign_out(&client);
    let page = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        client.get("/shortcoded").send(),
    )
    .await
    .expect("rendering must not hang while a handler registers another shortcode");
    page.assert_ok().assert_body_contains("expanded");
}

/// A plugin's taxonomy is editable through the post editor.
///
/// The editor recognised only `category` and `post_tag`, so an administrator
/// could create custom terms through the generic term screens and then had no
/// way to attach one to anything — the registry-driven workflow the starter
/// advertises stopped halfway.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_registered_custom_taxonomy_is_editable() {
    // Registered before the client is built, and deliberately for `page` rather
    // than `post`: the registry is process-global, so adding a taxonomy to
    // `post` would change every other test's editor. `page` has no taxonomies
    // of its own, which also makes this a clean check that the controls come
    // from the registry rather than from the two built-in slugs.
    {{crate_name}}::content_types::register_taxonomy({{crate_name}}::content_types::Taxonomy {
        slug: "shelf",
        singular: "Shelf",
        plural: "Shelves",
        hierarchical: true,
        post_types: &["page"],
        rewrite_base: "shelf",
    })
    .expect("shelf registers cleanly");

    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/terms/shelf")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Reference"),
            ("slug", ""),
            ("description", ""),
            ("parent_id", ""),
        ]))
        .send()
        .await
        .assert_status(303);
    let terms: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=shelf")
        .send()
        .await
        .assert_ok()
        .json();
    let shelf_id = terms.as_array().expect("array")[0]["id"]
        .as_i64()
        .expect("id")
        .to_string();

    let created = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Handbook"),
            ("slug", "handbook"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await;
    assert_eq!(created.status, 303);
    let id = created
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    // The editor renders a control for it…
    let editor = client
        .get(&format!("/admin/content/page/{id}"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        editor.contains("Shelves") && editor.contains("taxonomies[shelf]"),
        "the editor must render a control for a registered taxonomy:\n{editor}"
    );

    // …and submitting it attaches the term.
    client
        .post(&format!("/admin/content/page/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Handbook"),
                    ("slug", "handbook"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomies[shelf]", shelf_id.as_str()),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    let filed = try_execute(
        &test_db(),
        &format!(
            "SELECT 1/COUNT(*) FROM post_terms pt JOIN terms t ON t.id = pt.term_id \
             WHERE pt.post_id = {id} AND t.taxonomy = 'shelf'"
        ),
    )
    .await;
    assert!(
        filed.is_ok(),
        "the custom taxonomy term must be attached: {filed:?}"
    );

    // And clearing it detaches again.
    client
        .post(&format!("/admin/content/page/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Handbook"),
                    ("slug", "handbook"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);
    let still = try_execute(
        &test_db(),
        &format!(
            "SELECT 1/COUNT(*) FROM post_terms pt JOIN terms t ON t.id = pt.term_id \
             WHERE pt.post_id = {id} AND t.taxonomy = 'shelf'"
        ),
    )
    .await;
    assert!(still.is_err(), "clearing the control must detach the term");
}

/// An administrator-created account is held to the same username rule.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_admin_created_username_must_be_a_url_segment() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let refused = client
        .post("/admin/users")
        .header("cookie", &cookie)
        .form(&form(&[
            ("username", "alice/news"),
            ("email", "alice@example.com"),
            ("password", "correct-horse-battery-staple"),
            ("role", "author"),
            ("display_name", "Alice"),
        ]))
        .send()
        .await;
    assert_ne!(
        refused.status,
        303,
        "the admin screen must apply the same rule as registration: {}",
        refused.text()
    );

    client
        .post("/admin/users")
        .header("cookie", &cookie)
        .form(&form(&[
            ("username", "alice-news"),
            ("email", "alice@example.com"),
            ("password", "correct-horse-battery-staple"),
            ("role", "author"),
            ("display_name", "Alice"),
        ]))
        .send()
        .await
        .assert_status(303);
}

/// A transition is authorized against the row as it is, not as it was read.
///
/// A Contributor may edit their own draft but not a published post. If an
/// Editor publishes it between the handler's check and the write, the stale
/// `draft` kept the request authorized — so the Contributor could trash content
/// they no longer had the capability to touch.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_transition_is_authorized_against_the_locked_row() {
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

    // The Contributor's own draft.
    let id = create_post(&client, &contributor, "Their Draft", "Body.", "draft").await;

    // The owner publishes it — the Contributor no longer has any capability
    // over it.
    client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &owner)
        .send()
        .await
        .assert_status(303);

    // Trashing is refused, and would have been refused even if the handler's
    // pre-check had been made on a stale read.
    let refused = client
        .post(&format!("/admin/content/post/{id}/status?to=trash"))
        .header("cookie", &contributor)
        .send()
        .await;
    assert_eq!(refused.status, 403, "body: {}", refused.text());

    sign_out(&client);
    client
        .get("/their-draft")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");
}

/// The users screen is paginated in SQL.
///
/// Open registration is the shipped default and the per-IP throttle bounds the
/// rate rather than the total, so the screen an administrator would use to
/// clear a signup flood is the one the flood breaks first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_users_admin_list_is_paginated() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // 60 accounts, ordered by username: `user-01` … `user-60`. `owner` sorts
    // before all of them, so page one is `owner` plus `user-01` … `user-49`.
    try_execute(
        &test_db(),
        "INSERT INTO users (username, email, password_hash, display_name, role, bio, website)
         SELECT 'user-' || lpad(g::text, 2, '0'),
                'user-' || lpad(g::text, 2, '0') || '@example.com',
                'x', '', 'subscriber', '', ''
         FROM generate_series(1, 60) AS g",
    )
    .await
    .expect("seed the accounts");

    let first = client
        .get("/admin/users")
        .header("cookie", &cookie)
        .send()
        .await;
    first.assert_ok();
    let first = first.text();
    assert!(
        first.contains("user-01"),
        "the first account leads page one"
    );
    assert!(first.contains("user-49"), "page one holds a full page");
    assert!(
        !first.contains("user-50"),
        "page one must stop at the page size rather than render every account"
    );
    assert!(first.contains("Page 1 of 2"));

    let second = client
        .get("/admin/users?page=2")
        .header("cookie", &cookie)
        .send()
        .await;
    second.assert_ok();
    let second = second.text();
    assert!(
        second.contains("user-50") && second.contains("user-60"),
        "the tail is reachable"
    );
    assert!(
        !second.contains("user-01"),
        "page two must not repeat page one"
    );
}

/// A page of authors keeps its distinct, its order and its bound.
///
/// `/api/v1/authors` is unauthenticated, and loading every distinct author id
/// before bounding the users query made even `?per_page=1` cost one row per
/// author on the wire and in memory. That cost is not observable through the
/// endpoint, so this is a correctness guard on the rewrite rather than a test
/// that fails without it: the `EXISTS` form has to keep excluding accounts with
/// no published content, keep the username ordering, and keep paging — three
/// things the two-query version got for free and a single query can quietly
/// lose.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_authors_endpoint_pages_in_sql() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Owned", "Body.", "publish").await;

    // 60 more accounts, each with a published post, plus 20 with none.
    try_execute(
        &test_db(),
        "INSERT INTO users (username, email, password_hash, display_name, role, bio, website)
         SELECT 'writer-' || lpad(g::text, 2, '0'),
                'writer-' || lpad(g::text, 2, '0') || '@example.com',
                'x', '', 'author', '', ''
         FROM generate_series(1, 80) AS g",
    )
    .await
    .expect("seed the accounts");
    try_execute(
        &test_db(),
        "INSERT INTO posts (post_type, title, slug, excerpt, body, status, author_id,
                            password, comment_status, menu_order)
         SELECT 'post',
                'By ' || u.username,
                'by-' || u.username,
                '', 'Body.', 'publish', u.id, '', 'open', 0
         FROM users u
         WHERE u.username LIKE 'writer-%'
           AND substring(u.username from 8)::int <= 60",
    )
    .await
    .expect("seed the posts");

    sign_out(&client);
    let page: serde_json::Value = client
        .get("/api/v1/authors?per_page=5")
        .send()
        .await
        .assert_ok()
        .json();
    let rows = page.as_array().expect("array");
    assert_eq!(rows.len(), 5, "the bound is the request's, not the site's");

    // Only accounts with published content, and ordered by username — the
    // twenty writers with no posts must not appear at all.
    let names: Vec<&str> = rows
        .iter()
        .map(|row| row["username"].as_str().expect("username"))
        .collect();
    assert_eq!(
        names,
        vec!["owner", "writer-01", "writer-02", "writer-03", "writer-04"],
        "the distinct, the order and the bound all have to survive the rewrite"
    );

    let later: serde_json::Value = client
        .get("/api/v1/authors?per_page=5&page=2")
        .send()
        .await
        .assert_ok()
        .json();
    let names: Vec<&str> = later
        .as_array()
        .expect("array")
        .iter()
        .map(|row| row["username"].as_str().expect("username"))
        .collect();
    assert_eq!(
        names,
        vec![
            "writer-05",
            "writer-06",
            "writer-07",
            "writer-08",
            "writer-09"
        ]
    );
}

/// Deleting an account cannot silently re-root somebody else's pages.
///
/// `posts.author_id ... ON DELETE CASCADE` removes the account's content and
/// `posts.parent_id ... ON DELETE SET NULL` then moves a surviving child to the
/// top level — its canonical URL changes from `/parent/child` to `/child` and
/// every inbound link and sitemap entry for it breaks. The explicit trash path
/// already refuses for this reason; deleting the author was the way around it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn deleting_an_account_will_not_orphan_another_authors_pages() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;

    sign_out(&client);
    let author = register(&client, "author").await;
    client
        .post("/admin/users/2")
        .header("cookie", &owner)
        .form(&form(&[
            ("role", "author"),
            ("email", "author@example.com"),
            ("display_name", "Author"),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    // The author owns a parent page; the owner owns a child under it.
    let parent = client
        .post("/admin/content/page")
        .header("cookie", &author)
        .form(&form(&[
            ("title", "Guides"),
            ("slug", "guides"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await;
    assert_eq!(parent.status, 303, "body: {}", parent.text());
    let parent_id = parent
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    client
        .post("/admin/content/page")
        .header("cookie", &owner)
        .form(&form(&[
            ("title", "Install"),
            ("slug", "install"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
            ("parent_id", parent_id.as_str()),
        ]))
        .send()
        .await
        .assert_status(303);
    sign_out(&client);
    client.get("/guides/install").send().await.assert_ok();

    // Deleting the author would take the parent with it.
    let refused = client
        .post("/admin/users/2/delete")
        .header("cookie", &owner)
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "the deletion must be refused rather than re-rooting the child: {}",
        refused.text()
    );

    // The account and the hierarchy are both intact.
    sign_out(&client);
    client
        .get("/guides/install")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");

    // Trashing the child first makes the deletion allowed — the rule is a
    // precondition, not a permanent block.
    let child: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("install"))
            .select({{crate_name}}::schema::posts::id)
            .first(&mut conn)
            .await
            .expect("the child page")
    };
    client
        .post(&format!("/admin/content/page/{child}/status?to=trash"))
        .header("cookie", &owner)
        .send()
        .await
        .assert_status(303);
    client
        .post("/admin/users/2/delete")
        .header("cookie", &owner)
        .send()
        .await
        .assert_status(303);
}

/// Deleting an author is serialized with re-parenting.
///
/// The orphan check reads rows the deletion does not lock, so being in one
/// transaction is not enough on its own: an editor filing their live page under
/// this author's page in between would commit first, and the deletion would
/// then re-root it having asked the question before the answer changed. Both
/// paths take `PAGE_HIERARCHY_LOCK_KEY`, so one waits for the other.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn deleting_an_author_takes_the_hierarchy_lock() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;

    sign_out(&client);
    let author = register(&client, "author").await;
    client
        .post("/admin/users/2")
        .header("cookie", &owner)
        .form(&form(&[
            ("role", "author"),
            ("email", "author@example.com"),
            ("display_name", "Author"),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    client
        .post("/admin/content/page")
        .header("cookie", &author)
        .form(&form(&[
            ("title", "Guides"),
            ("slug", "guides"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    // The lock is held for the whole deletion, so a re-parent racing it waits
    // rather than slipping between the check and the delete. Held here from
    // another session — a session-level advisory lock conflicts with the
    // transaction-level one `lock_page_hierarchy` takes, they share one lock
    // space — so the deletion cannot start while it is held. If it did not take
    // the lock at all it would return immediately, which is what makes this
    // test discriminating rather than a description.
    {
        use diesel_async::RunQueryDsl;
        let mut holder = test_db().pool().get().await.expect("conn");
        diesel::sql_query(format!(
            "SELECT pg_advisory_lock({})",
            {{crate_name}}::content::PAGE_HIERARCHY_LOCK_KEY
        ))
        .execute(&mut holder)
        .await
        .expect("take the lock");

        let mut worker = test_db().pool().get().await.expect("conn");
        let blocked = tokio::time::timeout(
            std::time::Duration::from_millis(750),
            {{crate_name}}::content::delete_user(&mut worker, 1, 2),
        )
        .await;
        assert!(
            blocked.is_err(),
            "the deletion must wait on the hierarchy lock, not race it"
        );

        diesel::sql_query(format!(
            "SELECT pg_advisory_unlock({})",
            {{crate_name}}::content::PAGE_HIERARCHY_LOCK_KEY
        ))
        .execute(&mut holder)
        .await
        .expect("release the lock");

        // The timeout dropped the deletion inside its transaction, with its
        // lock request already sent. With the lock free, that request is
        // granted to `worker`'s still-open transaction. End the transaction
        // here: a pooled connection idle in a transaction keeps the lock, and
        // the deletion below would wait on it forever.
        use diesel_async::SimpleAsyncConnection as _;
        worker
            .batch_execute("ROLLBACK")
            .await
            .expect("end the abandoned deletion's transaction");
    }

    // With the lock released it completes.
    let mut conn = test_db().pool().get().await.expect("conn");
    {{crate_name}}::content::delete_user(&mut conn, 1, 2)
        .await
        .expect("the deletion proceeds once the lock is free");
}

/// A malformed email is refused at registration.
///
/// `register_user` inserts through direct Diesel, so the model's
/// `#[validate(email)]` never runs — and the form approximated it with
/// `contains('@')`, which accepts `user@`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_malformed_email_cannot_register() {
    let client = db_client().await;

    for address in ["user@", "@example.com", "no-at-sign", "a@b@c.com"] {
        let refused = client
            .post("/register")
            .form(&form(&[
                ("username", "someone"),
                ("email", address),
                ("password", "correct horse battery staple"),
            ]))
            .send()
            .await;
        assert_ne!(
            refused.status,
            303,
            "`{address}` is not a valid address: {}",
            refused.text()
        );
    }

    let accounts: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::schema::users::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(accounts, 0, "no malformed address may have been stored");

    // A real one still registers.
    client
        .post("/register")
        .form(&form(&[
            ("username", "someone"),
            ("email", "someone@example.com"),
            ("password", "correct horse battery staple"),
        ]))
        .send()
        .await
        .assert_status(303);
}

/// A malformed email cannot be stored on an existing account either.
///
/// The registration path applies the model's declared validator; the admin edit
/// is a direct Diesel update, so fixing only the create path left `user@`
/// storable on an account that already existed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_malformed_email_cannot_be_saved_on_an_existing_account() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;
    sign_out(&client);
    register(&client, "editor").await;

    let refused = client
        .post("/admin/users/2")
        .header("cookie", &owner)
        .form(&form(&[
            ("role", "editor"),
            ("email", "editor@"),
            ("display_name", "Editor"),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "the edit path applies the same rule the create path does: {}",
        refused.text()
    );

    let stored: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = test_db().pool().get().await.expect("conn");
        {{crate_name}}::schema::users::table
            .find(2_i64)
            .select({{crate_name}}::schema::users::email)
            .first(&mut conn)
            .await
            .expect("the account")
    };
    assert_eq!(stored, "editor@example.com", "the address is unchanged");

    // A valid one still saves.
    client
        .post("/admin/users/2")
        .header("cookie", &owner)
        .form(&form(&[
            ("role", "editor"),
            ("email", "editor@elsewhere.test"),
            ("display_name", "Editor"),
            ("bio", ""),
            ("website", ""),
        ]))
        .send()
        .await
        .assert_status(303);
}

/// Each client gets its own new database. A second client does not empty the
/// database of the first, and it starts with no rows.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn each_client_gets_its_own_database() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    async fn users_in(db: &IsolatedDb) -> i64 {
        let mut conn = db.pool().get().await.expect("conn");
        {{crate_name}}::schema::users::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("count users")
    }

    let client = db_client().await;
    register(&client, "owner").await;
    let first = test_db();
    assert_eq!(users_in(&first).await, 1);

    let _fresh = db_client().await;
    let second = test_db();
    assert_ne!(first.name(), second.name());
    assert_eq!(users_in(&second).await, 0, "a new client starts empty");
    assert_eq!(
        users_in(&first).await,
        1,
        "the first database keeps its rows"
    );
}
