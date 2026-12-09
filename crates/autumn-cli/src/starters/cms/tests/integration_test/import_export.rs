//! Full-flow tests (need Docker): export, import and backups.

use crate::support::*;

/// A backup restore must not publish content that was protected, nor flatten a
/// page tree.
/// Restoring a page whose slug an existing post already holds must not abort
/// the run part-way.
///
/// `idx_posts_bare_path_slug` made bare-path uniqueness the database's
/// invariant, which meant every insert path had to allocate through the shared
/// allocator — the importer did not, so this aborted after earlier rows had
/// already committed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn importing_a_slug_an_existing_post_holds_does_not_abort_the_run() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A hand-built export containing a page slugged `about`, plus another post
    // after it — so a mid-run abort would be visible as the second going missing.
    let payload = serde_json::json!({
        "version": 2,
        "site_title": "Imported",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {
                "post_type": "page", "title": "About", "slug": "about",
                "excerpt": "", "body": "Imported page.", "status": "publish",
                "comment_status": "closed", "password": "", "author": "owner",
                "published_at": null, "parent": null, "terms": []
            },
            {
                "post_type": "post", "title": "Second", "slug": "second",
                "excerpt": "", "body": "Imported post.", "status": "publish",
                "comment_status": "open", "password": "", "author": "owner",
                "published_at": null, "parent": null, "terms": []
            }
        ]
    })
    .to_string();

    // An existing post already holds `about`.
    create_post(&client, &cookie, "About", "Existing post.", "publish").await;

    let result = import_export(&client, &cookie, payload.as_str()).await;
    result.assert_ok().assert_body_contains("2 imported");

    sign_out(&client);
    // Everything is reachable: the original post, the re-slugged page, and the
    // row that came after the collision.
    client
        .get("/about")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Existing post.");
    client
        .get("/about-2")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Imported page.");
    client
        .get("/second")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Imported post.");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn export_preserves_password_protection_and_page_ancestry() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let parent = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Handbook"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Parent."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await;
    let parent_id = parent
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Chapter"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Child."),
            ("status", "publish"),
            ("password", "shh"),
            ("taxonomy_names[post_tag]", ""),
            ("parent_id", parent_id.as_str()),
        ]))
        .send()
        .await
        .assert_status(303);

    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();

    let parsed: serde_json::Value = serde_json::from_str(&payload).expect("export is valid JSON");
    let chapter = parsed["posts"]
        .as_array()
        .expect("posts array")
        .iter()
        .find(|p| p["slug"] == serde_json::json!("chapter"))
        .expect("the child page is exported");
    assert_eq!(
        chapter["password"],
        serde_json::json!("shh"),
        "the export must carry the password, or a restore publishes protected content"
    );
    assert_eq!(
        chapter["parent"],
        serde_json::json!("handbook"),
        "the export must carry ancestry, or a restore flattens the page tree"
    );

    // Hierarchical taxonomies are supported, so a restore that flattened the
    // category tree would quietly change every archive's shape.
    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Guides"),
            ("slug", ""),
            ("description", ""),
        ]))
        .send()
        .await
        .assert_status(303);
    let parent_term: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=category")
        .send()
        .await
        .assert_ok()
        .json();
    let parent_term_id = parent_term.as_array().expect("array")[0]["id"]
        .as_i64()
        .expect("term id")
        .to_string();
    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Deep Dives"),
            ("slug", ""),
            ("description", ""),
            ("parent_id", parent_term_id.as_str()),
        ]))
        .send()
        .await
        .assert_status(303);

    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let parsed: serde_json::Value = serde_json::from_str(&payload).expect("export is valid JSON");
    let child_term = parsed["terms"]
        .as_array()
        .expect("terms array")
        .iter()
        .find(|t| t["slug"] == serde_json::json!("deep-dives"))
        .expect("the child term is exported");
    assert_eq!(
        child_term["parent"],
        serde_json::json!("guides"),
        "the export must carry taxonomy ancestry too"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn export_and_import_round_trip_the_site_content() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Exported", "Body text.", "publish").await;

    let export = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await;
    export.assert_ok();
    let payload = export.text();
    assert!(payload.contains("Exported"), "export payload: {payload}");

    // Re-importing into the same site is a no-op: content is matched on
    // (post_type, slug), so a re-run duplicates nothing.
    let reimport = import_export(&client, &cookie, payload.as_str()).await;
    reimport.assert_ok().assert_body_contains("already present");

    let posts: serde_json::Value = client.get("/api/v1/posts").send().await.assert_ok().json();
    assert_eq!(
        posts.as_array().map(Vec::len),
        Some(1),
        "re-importing must not duplicate content"
    );
}

/// The importer applies the editor's parent rules, and says when it cannot.
///
/// Importing into a partly-populated site resolves a skipped parent by slug
/// against rows already present. That row can be trashed, of another type, or
/// already nested as deeply as pages go — none of which the editor would
/// accept. Writing the link anyway produced a child whose generated ancestry
/// the resolver cannot walk, leaving the imported page unreachable at its own
/// canonical URL. Aborting the run instead is worse, so the link is declined
/// and the child lands at the top level.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn importing_under_a_trashed_parent_keeps_the_child_reachable() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // An existing page the import will name as a parent — then trashed, so it
    // is exactly the kind of row `validate_parent` refuses.
    let parent = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Archive"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Old parent."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await;
    assert_eq!(parent.status, 303);
    let parent_id = parent
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();
    client
        .post(&format!("/admin/content/page/{parent_id}/status?to=trash"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    let payload = serde_json::json!({
        "version": 2,
        "site_title": "Imported",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {
                "post_type": "page", "title": "Orphan", "slug": "orphan",
                "excerpt": "", "body": "Imported child.", "status": "publish",
                "comment_status": "closed", "password": "", "author": "owner",
                "published_at": null, "parent": "archive", "terms": []
            }
        ]
    })
    .to_string();

    let result = import_export(&client, &cookie, payload.as_str()).await;
    result
        .assert_ok()
        .assert_body_contains("1 imported")
        .assert_body_contains("could not keep its parent");

    // The child is at the top level and reachable there, rather than filed
    // under a trashed ancestor and reachable nowhere.
    sign_out(&client);
    client
        .get("/orphan")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Imported child.");
}

/// A backup carries content whose plugin is not registered right now.
///
/// A plugin that is disabled when the backup is taken leaves its posts and
/// terms in the database and its registration absent, and a file built from the
/// registry omitted both — so re-enabling the plugin after a restore could
/// recover neither the content nor the taxonomy that described it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_backup_carries_content_of_an_unregistered_type() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Ordinary", "Body.", "publish").await;

    // Rows of a type and a taxonomy nothing registers — the state a disabled
    // plugin leaves. Slugs no other test registers; the registry is
    // process-global.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO posts (post_type, title, slug, excerpt, body, status, author_id,
                            comment_status, password, sticky, published_at)
         VALUES ('dormant-plugin', 'Dormant', 'dormant', '', 'Still here.', 'publish', 1,
                 'closed', '', false, NOW())",
    )
    .await
    .expect("seed the post");
    try_execute(
        TestDb::shared().await,
        "INSERT INTO terms (taxonomy, name, slug, description, post_count)
         VALUES ('dormant-taxonomy', 'Dormant term', 'dormant-term', '', 0)",
    )
    .await
    .expect("seed the term");

    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        payload.contains("dormant-plugin") && payload.contains("Still here."),
        "the disabled plugin's content is in the backup:\n{payload}"
    );
    assert!(
        payload.contains("dormant-taxonomy") && payload.contains("dormant-term"),
        "and so is the taxonomy that described it"
    );
    // The registered content is still there too.
    assert!(payload.contains("Ordinary"));

    // And it restores. Carrying content the importer then refuses would be a
    // backup that can be produced and never used — the export half of this fix
    // is only half of it.
    let fresh = db_client().await;
    let cookie = register(&fresh, "owner").await;
    import_export(&fresh, &cookie, &payload).await.assert_ok();

    let (body, term): (String, i64) = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let body = RunQueryDsl::first(
            {{crate_name}}::schema::posts::table
                .filter({{crate_name}}::schema::posts::post_type.eq("dormant-plugin"))
                .select({{crate_name}}::schema::posts::body),
            &mut conn,
        )
        .await
        .expect("the restored post");
        let term = RunQueryDsl::get_result(
            {{crate_name}}::schema::terms::table
                .filter({{crate_name}}::schema::terms::taxonomy.eq("dormant-taxonomy"))
                .count(),
            &mut conn,
        )
        .await
        .expect("the count");
        (body, term)
    };
    assert_eq!(body, "Still here.", "the content comes back");
    assert_eq!(term, 1, "and so does the taxonomy that described it");
}

/// A backup carries custom fields.
///
/// A plugin storing per-post data through the `PostMeta` repository had every
/// field silently dropped by an export and restore, with nothing in the file or
/// the report to say so. The importer's own private keys stay out of the file,
/// and are refused on the way in whatever a file claims.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_export_carries_custom_fields() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Annotated", "Body.", "publish").await;

    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO post_meta (post_id, meta_key, meta_value) VALUES
               ({id}, 'subtitle', 'A plugin wrote this'),
               ({id}, 'reading_time', '4')"
        ),
    )
    .await
    .expect("seed the fields");

    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        payload.contains("A plugin wrote this") && payload.contains("reading_time"),
        "the fields travel:\n{payload}"
    );
    assert!(
        !payload.contains("_import_source_slug") && !payload.contains("_import_completed"),
        "and the importer's own markers do not"
    );

    let fresh = db_client().await;
    let cookie = register(&fresh, "owner").await;
    import_export(&fresh, &cookie, &payload).await.assert_ok();

    let restored: Vec<(String, String)> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::load(
            {{crate_name}}::schema::post_meta::table
                .filter({{crate_name}}::schema::post_meta::meta_key.ne_all({{crate_name}}::content::INTERNAL_META_KEYS))
                .order({{crate_name}}::schema::post_meta::meta_key.asc())
                .select((
                    {{crate_name}}::schema::post_meta::meta_key,
                    {{crate_name}}::schema::post_meta::meta_value,
                )),
            &mut conn,
        )
        .await
        .expect("the fields")
    };
    assert_eq!(
        restored,
        vec![
            ("reading_time".to_owned(), "4".to_owned()),
            ("subtitle".to_owned(), "A plugin wrote this".to_owned()),
        ],
        "both come back, and nothing else does"
    );

    // Re-running replaces rather than appends: `post_meta` has no uniqueness
    // constraint, so a second copy of every field would be a reader's coin toss.
    import_export(&fresh, &cookie, &payload).await.assert_ok();
    let total: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::get_result(
            {{crate_name}}::schema::post_meta::table
                .filter({{crate_name}}::schema::post_meta::meta_key.ne_all({{crate_name}}::content::INTERNAL_META_KEYS))
                .count(),
            &mut conn,
        )
        .await
        .expect("the count")
    };
    assert_eq!(total, 2, "a second import does not duplicate them");
}

/// A backup carries the discussion, with its nesting and moderation states.
///
/// The envelope had posts, terms and attachments and no comments, so a restore
/// brought a site back with every thread gone and every count at zero — the
/// approved discussion, the moderation queue and the spam decisions a moderator
/// had already made, none of them recoverable from the file.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_export_carries_comments_and_an_import_restores_them() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Discussed", "Body.", "publish").await;

    // A registered root, a guest reply under it, and one of each held state.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             VALUES ({post_id}, NULL, 1, 'Owner', 'owner@example.com', '', '',
                     'The root', 'approved', NOW() - interval '3 hours')"
        ),
    )
    .await
    .expect("seed the root");
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             VALUES
               ({post_id}, (SELECT id FROM comments WHERE body = 'The root'), NULL,
                'Guest', 'guest@example.com', '', '', 'A nested reply', 'approved',
                NOW() - interval '2 hours'),
               ({post_id}, NULL, NULL, 'Waiting', 'waiting@example.com', '', '',
                'Held for moderation', 'pending', NOW() - interval '1 hours'),
               ({post_id}, NULL, NULL, 'Spammer', 'spam@example.com', '', '',
                'Buy things', 'spam', NOW())"
        ),
    )
    .await
    .expect("seed the rest");

    let payload = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let parsed: serde_json::Value = serde_json::from_str(&payload).expect("the export parses");
    let comments = &parsed["posts"][0]["comments"];
    assert_eq!(
        comments.as_array().map(Vec::len),
        Some(3),
        "three roots, with the reply nested under one of them:\n{payload}"
    );
    assert!(
        payload.contains("A nested reply") && payload.contains("Buy things"),
        "every state travels, not only the approved ones"
    );

    // Restore into an empty site.
    let fresh = db_client().await;
    let cookie = register(&fresh, "owner").await;
    let result = import_export(&fresh, &cookie, &payload).await;
    result
        .assert_ok()
        .assert_body_contains("restored, moderation states and all");

    let (approved, pending, spam, nested): (i64, i64, i64, i64) = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let count = async |conn: &mut _, status: &'static str| -> i64 {
            RunQueryDsl::get_result(
                {{crate_name}}::schema::comments::table
                    .filter({{crate_name}}::schema::comments::status.eq(status))
                    .count(),
                conn,
            )
            .await
            .expect("the count")
        };
        let approved = count(&mut conn, "approved").await;
        let pending = count(&mut conn, "pending").await;
        let spam = count(&mut conn, "spam").await;
        let nested: i64 = RunQueryDsl::get_result(
            {{crate_name}}::schema::comments::table
                .filter({{crate_name}}::schema::comments::parent_id.is_not_null())
                .count(),
            &mut conn,
        )
        .await
        .expect("the count");
        (approved, pending, spam, nested)
    };
    assert_eq!(
        (approved, pending, spam, nested),
        (2, 1, 1, 1),
        "every state and the nesting come back"
    );

    // And the post's counter agrees, so the thread renders.
    let count: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::first(
            {{crate_name}}::schema::posts::table
                .filter({{crate_name}}::schema::posts::slug.eq("discussed"))
                .select({{crate_name}}::schema::posts::comment_count),
            &mut conn,
        )
        .await
        .expect("the post")
    };
    assert_eq!(count, 2, "the counter is rebuilt from the approved rows");

    // Re-running does not append a second copy of the thread.
    import_export(&fresh, &cookie, &payload).await.assert_ok();
    let total: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::get_result({{crate_name}}::schema::comments::table.count(), &mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(total, 4, "a second import is a no-op for comments");
}

/// A featured image survives an export round trip.
///
/// The export carried no attachment reference, so a restore silently dropped
/// every featured image — and without the metadata rows, body links to
/// `/media/{slug}` had nothing to resolve against either.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_export_round_trip_keeps_featured_media() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // An attachment and a post that features it. Written directly because a
    // multipart upload is not what this test is about.
    let db = TestDb::shared().await;
    try_execute(
        db,
        "INSERT INTO attachments (title, slug, file, mime_type, byte_size, alt_text, caption) \
         VALUES ('Cover', 'cover-image', \
                 '{\"provider_id\":\"default\",\"key\":\"media/cover-image\",\
                   \"content_type\":\"image/png\",\"byte_size\":1234}'::jsonb, \
                 'image/png', 1234, 'A cover', '')",
    )
    .await
    .expect("insert attachment");
    let id = create_post(&client, &cookie, "Illustrated", "Body.", "publish").await;
    try_execute(
        db,
        &format!(
            "UPDATE posts SET featured_media_id = (SELECT id FROM attachments \
             WHERE slug = 'cover-image') WHERE id = {id}"
        ),
    )
    .await
    .expect("attach the image");

    // The export carries both halves.
    let exported = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let payload: serde_json::Value = serde_json::from_str(&exported).expect("valid export JSON");
    assert_eq!(payload["version"], serde_json::json!(5));
    assert_eq!(
        payload["attachments"][0]["slug"],
        serde_json::json!("cover-image")
    );
    // The handle, not just the display metadata: without the provider and key
    // a restored row cannot name its bytes, so restoring the separately
    // backed-up blob store would fix nothing and `/media/{slug}` would 500.
    assert_eq!(
        payload["attachments"][0]["file"]["key"],
        serde_json::json!("media/cover-image"),
        "the export must carry the blob handle: {}",
        payload["attachments"][0]
    );
    let post = payload["posts"]
        .as_array()
        .expect("posts")
        .iter()
        .find(|p| p["slug"] == serde_json::json!("illustrated"))
        .expect("the post is in the export");
    assert_eq!(post["featured_media"], serde_json::json!("cover-image"));

    // Importing it into a site that has neither restores both and re-attaches.
    let fresh = db_client().await;
    let cookie = register(&fresh, "owner").await;
    import_export(&fresh, &cookie, exported.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");

    let editor = fresh
        .get("/admin/content/post/1")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        editor.contains("cover-image") || editor.contains("Cover"),
        "the restored post must still name its featured image:\n{editor}"
    );

    // And the restored row points at the same bytes it always did.
    let restored = fresh
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let restored: serde_json::Value = serde_json::from_str(&restored).expect("valid JSON");
    assert_eq!(
        restored["attachments"][0]["file"]["key"],
        serde_json::json!("media/cover-image"),
        "the import must restore the handle, not only the metadata: {}",
        restored["attachments"][0]
    );
}

/// A sticky post comes back sticky.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_export_round_trip_keeps_the_sticky_flag() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Pinned", "Body.", "publish").await;
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET sticky = true WHERE id = {id}"),
    )
    .await
    .expect("pin the post");

    let exported = client
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let payload: serde_json::Value = serde_json::from_str(&exported).expect("valid JSON");
    assert_eq!(
        payload["posts"][0]["sticky"],
        serde_json::json!(true),
        "the export must carry the flag: {}",
        payload["posts"][0]
    );

    let fresh = db_client().await;
    let cookie = register(&fresh, "owner").await;
    import_export(&fresh, &cookie, exported.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");

    let restored = fresh
        .get("/admin/tools/export")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let restored: serde_json::Value = serde_json::from_str(&restored).expect("valid JSON");
    assert_eq!(
        restored["posts"][0]["sticky"],
        serde_json::json!(true),
        "and the import must apply it: {}",
        restored["posts"][0]
    );
}

/// An import leaves a same-slug local post completely alone.
///
/// A retry fix in the previous round offered every already-present row to the
/// ancestry pass, including ones matched only by slug — so an import advertised
/// as skipping existing items could re-parent a local page and change its
/// canonical URL. Only rows this importer created are its to move.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_import_does_not_reparent_a_local_post_that_shares_a_slug() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // Two local pages: `guides` at the top level, and `install` under it.
    for (title, slug, parent) in [
        ("Guides", "guides", None),
        ("Install", "install", Some("1")),
    ] {
        let mut fields = vec![
            ("title", title),
            ("slug", slug),
            ("excerpt", ""),
            ("body", "Local content."),
            ("status", "publish"),
            ("password", ""),
        ];
        if let Some(parent) = parent {
            fields.push(("parent_id", parent));
        }
        client
            .post("/admin/content/page")
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await
            .assert_status(303);
    }
    client
        .get("/guides/install")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Local content.");

    // A backup that happens to contain a page with the same slug, filed under a
    // different parent.
    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "attachments": [],
        "posts": [
            {
                "post_type": "page", "title": "Manuals", "slug": "manuals",
                "excerpt": "", "body": "Imported parent.", "status": "publish",
                "comment_status": "closed", "password": "", "author": "owner",
                "published_at": null, "parent": null, "terms": [],
                "sticky": false, "menu_order": 0
            },
            {
                "post_type": "page", "title": "Install", "slug": "install",
                "excerpt": "", "body": "Imported child.", "status": "publish",
                "comment_status": "closed", "password": "", "author": "owner",
                "published_at": null, "parent": "manuals", "terms": [],
                "sticky": false, "menu_order": 0
            }
        ]
    })
    .to_string();

    // Both pages in the file are restored. The file's `install` sits under
    // `manuals` and the local one under `guides`: different paths, so they are
    // different pages, and skipping the second would drop a page out of the
    // backup. (This assertion read "1 imported" while a nested page's slug was
    // globally unique — the file's page was silently discarded then, which is
    // the defect the identity change fixes.)
    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("2 imported");

    // The local page is where it was, with its own content and URL — which is
    // what this test is actually about.
    sign_out(&client);
    client
        .get("/guides/install")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Local content.");

    // And the imported one is at its own path, carrying the file's content
    // rather than having displaced anything.
    client
        .get("/manuals/install")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Imported child.");
}

/// An import does not restructure a locally-managed taxonomy.
///
/// The first pass deliberately leaves an existing term alone, but the ancestry
/// pass still assigned the backup's parent — so importing into a populated site
/// could silently reparent a local category, or close a cycle with it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_import_does_not_reparent_a_local_term() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // Two local categories, both at the top level.
    for name in ["Guides", "Reference"] {
        client
            .post("/admin/terms/category")
            .header("cookie", &cookie)
            .form(&form(&[
                ("name", name),
                ("slug", ""),
                ("description", ""),
                ("parent_id", ""),
            ]))
            .send()
            .await
            .assert_status(303);
    }

    // A backup that files `reference` under `guides`.
    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {"taxonomy": "category", "name": "Guides", "slug": "guides",
             "description": "", "parent": null},
            {"taxonomy": "category", "name": "Reference", "slug": "reference",
             "description": "", "parent": "guides"}
        ]
    })
    .to_string();

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok();

    // The local hierarchy is untouched: `reference` is still top-level.
    let orphaned = try_execute(
        TestDb::shared().await,
        "SELECT 1/COUNT(*) FROM terms WHERE slug = 'reference' AND parent_id IS NOT NULL",
    )
    .await;
    assert!(
        orphaned.is_err(),
        "the import must not have reparented the local term"
    );
}

/// An imported attachment cannot smuggle an inline-rendered media type.
///
/// The upload path enforces `ALLOWED_MIME`; an import did not, so a tampered
/// export could label bytes already in the store `text/html` and `/media/{slug}`
/// would serve them inline — stored script execution on the site's own origin.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_import_cannot_introduce_an_inline_html_attachment() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Tampered",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [],
        "attachments": [{
            "slug": "payload", "title": "Payload", "mime_type": "text/html",
            "byte_size": 10, "width": null, "height": null,
            "alt_text": "", "caption": "",
            "file": {"provider_id": "default", "key": "media/payload",
                     "content_type": "text/html", "byte_size": 10}
        }]
    })
    .to_string();

    let refused = import_export(&client, &cookie, payload.as_str()).await;
    assert_eq!(
        refused.status,
        422,
        "an unsupported media type must stop the restore: {}",
        refused.text()
    );

    // And the serving policy is allowlist-shaped, so a row written by any other
    // route is still not rendered inline.
    assert!(!{{crate_name}}::routes::admin::media::may_render_inline("text/html"));
    assert!(!{{crate_name}}::routes::admin::media::may_render_inline(
        "image/svg+xml"
    ));
    assert!({{crate_name}}::routes::admin::media::may_render_inline("image/png"));
}

/// An import's term pass is all-or-nothing.
///
/// The creations and the ancestry links are two passes — a child term can
/// appear in the file before its parent — but they are one transaction. Split
/// across statements, a failure during the linking half left the creations
/// committed, and a retry then read every one of those rows as pre-existing
/// local content it must not restructure, so the unfinished links were skipped
/// permanently while the retry reported success.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_failed_import_leaves_no_half_created_taxonomy() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // The failure has to land *after* a row has been written, which is the only
    // shape the atomicity is about: a malformed payload is rejected before the
    // pass starts and proves nothing. A trigger that refuses one particular
    // name is the smallest way to fail the pass mid-flight, standing in for the
    // constraint violation or dropped connection that would do it in practice.
    let db = TestDb::shared().await;
    try_execute(
        db,
        "CREATE OR REPLACE FUNCTION refuse_boom() RETURNS trigger AS $$
         BEGIN
             IF NEW.name = 'Boom' THEN RAISE EXCEPTION 'boom'; END IF;
             RETURN NEW;
         END; $$ LANGUAGE plpgsql",
    )
    .await
    .expect("create the trigger function");
    try_execute(db, "DROP TRIGGER IF EXISTS refuse_boom ON terms")
        .await
        .expect("clear any previous trigger");
    try_execute(
        db,
        "CREATE TRIGGER refuse_boom BEFORE INSERT ON terms
         FOR EACH ROW EXECUTE FUNCTION refuse_boom()",
    )
    .await
    .expect("install the trigger");

    // The first term is perfectly valid and is written; the second is refused,
    // failing the pass with the first already inserted.
    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {"taxonomy": "category", "name": "Guides", "slug": "guides", "description": ""},
            {"taxonomy": "category", "name": "Boom", "slug": "boom", "description": ""}
        ]
    })
    .to_string();

    let failed = import_export(&client, &cookie, payload.as_str()).await;
    assert_ne!(failed.status, 303, "the import must not report success");

    let categories = client
        .get("/admin/terms/category")
        .header("cookie", &cookie)
        .send()
        .await;
    categories.assert_ok();
    assert!(
        !categories.text().contains("Guides"),
        "a failed term pass must roll its creations back, or a retry reads \
         them as local content and never finishes the ancestry"
    );

    try_execute(db, "DROP TRIGGER refuse_boom ON terms")
        .await
        .expect("remove the trigger");

    // And a well-formed file still restores the hierarchy it describes.
    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {"taxonomy": "category", "name": "Beginner", "slug": "beginner",
             "description": "", "parent": "guides"},
            {"taxonomy": "category", "name": "Guides", "slug": "guides", "description": ""}
        ]
    })
    .to_string();
    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok();
    client
        .get("/admin/terms/category")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Guides — ");
}

/// A completed import is not reconciled again.
///
/// The source marker says "an import created this row" and is written before
/// the row's terms, status and ancestry are — so on its own it cannot also mean
/// "and it is done". Without a separate completion record, importing the same
/// backup twice re-applied the file's terms and status over an editor's later
/// changes, on a screen that promises existing items are left alone.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_completed_import_is_left_alone_on_a_re_import() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "attachments": [],
        "posts": [
            {
                "post_type": "post", "title": "Restored", "slug": "restored",
                "excerpt": "", "body": "Imported body.", "status": "publish",
                "password": "", "comment_status": "open",
                "author": "owner", "terms": [], "comments": [],
                "published_at": null, "parent": null, "sticky": false, "menu_order": 0
            }
        ]
    })
    .to_string();

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");

    // An editor then unpublishes it — a perfectly ordinary thing to do to
    // restored content.
    let id: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("restored"))
            .select({{crate_name}}::schema::posts::id)
            .first(&mut conn)
            .await
            .expect("the imported post")
    };
    client
        .post(&format!("/admin/content/post/{id}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    // The same backup again. It must report the post as already present and
    // change nothing.
    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("already present");

    let status: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id)
            .select({{crate_name}}::schema::posts::status)
            .first(&mut conn)
            .await
            .expect("the imported post")
    };
    assert_eq!(
        status, "draft",
        "a finished import must not republish content an editor unpublished"
    );
}

/// A backup restores after its schedules have elapsed.
///
/// `transition_status` refuses `future` with a past date — correctly, since
/// such a schedule either never fires or fires on the next sweep. But a backup
/// restored after downtime routinely carries exactly that, and the importer
/// unwound the post and aborted, so a valid backup could not be restored
/// without hand-editing its JSON.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_import_publishes_a_schedule_that_has_already_passed() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "attachments": [],
        "posts": [
            {
                "post_type": "post", "title": "Was Scheduled", "slug": "was-scheduled",
                "excerpt": "", "body": "Imported body.", "status": "future",
                "password": "", "comment_status": "open",
                "author": "owner", "terms": [], "comments": [],
                "published_at": "2020-01-01T00:00:00", "parent": null,
                "sticky": false, "menu_order": 0
            }
        ]
    })
    .to_string();

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");

    // Published rather than stuck `future`, which the sweep would never claim
    // for a date already in the past.
    let status: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("was-scheduled"))
            .select({{crate_name}}::schema::posts::status)
            .first(&mut conn)
            .await
            .expect("the imported post")
    };
    assert_eq!(status, "publish");

    sign_out(&client);
    let listed: serde_json::Value = client.get("/api/v1/posts").send().await.assert_ok().json();
    assert!(
        listed
            .as_array()
            .expect("array")
            .iter()
            .any(|p| p["slug"] == "was-scheduled"),
        "the restored post has to be readable, not stranded"
    );

    // A schedule still in the future is restored as a schedule.
    let future = (autumn_web::time::ambient_civil_utc()
        + autumn_web::time::SignedDuration::from_hours(30 * 24))
    .strftime("%Y-%m-%dT%H:%M:%S")
    .to_string();
    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "attachments": [],
        "posts": [
            {
                "post_type": "post", "title": "Still Scheduled", "slug": "still-scheduled",
                "excerpt": "", "body": "Imported body.", "status": "future",
                "password": "", "comment_status": "open",
                "author": "owner", "terms": [], "comments": [],
                "published_at": future, "parent": null,
                "sticky": false, "menu_order": 0
            }
        ]
    })
    .to_string();
    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");
    let status: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("still-scheduled"))
            .select({{crate_name}}::schema::posts::status)
            .first(&mut conn)
            .await
            .expect("the imported post")
    };
    assert_eq!(
        status, "future",
        "a schedule that has not elapsed must stay a schedule"
    );
}

/// The importer accepts an export the exporter can actually produce.
///
/// The old form posted the JSON as a URL-encoded field, where every quote and
/// brace becomes a three-byte escape — so a backup roughly a third of the
/// request limit already exceeded it, and the CMS could not restore its own
/// export under the shipped configuration.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_importer_accepts_an_export_too_large_to_url_encode() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A body big enough that URL-encoding the JSON would have pushed the
    // request past the 32 MiB limit, while the raw bytes stay inside the
    // importer's own cap. Built from characters form encoding has to escape
    // and JSON does not, so the encoded length is close to three times the
    // raw one — which is exactly the inflation that made a real backup
    // unrestorable.
    let body = "{}&%<>,;".repeat(1_500_000);
    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "attachments": [],
        "posts": [
            {
                "post_type": "post", "title": "Bulky", "slug": "bulky",
                "excerpt": "", "body": body, "status": "publish",
                "password": "", "comment_status": "open",
                "author": "owner", "terms": [], "comments": [],
                "published_at": null, "parent": null, "sticky": false, "menu_order": 0
            }
        ]
    })
    .to_string();
    assert!(
        payload.len() < 24 * 1024 * 1024,
        "the fixture has to fit the importer's own cap: {}",
        payload.len()
    );
    // The premise, asserted rather than assumed: this payload could not have
    // reached the old handler at all. `form()` percent-encodes every byte that
    // is not unreserved, so the JSON's quotes, braces and spaces each become
    // three bytes — and the encoded body exceeds the framework's 32 MiB request
    // limit, which the extractor applies before any handler runs.
    assert!(
        form(&[("payload", payload.as_str())]).len() > 32 * 1024 * 1024,
        "if this does not exceed the limit, the test is not testing the fix"
    );

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");

    let stored: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("bulky"))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the imported post")
    };
    assert_eq!(stored, 1);
}

/// The importer's ceiling is the deployment's configuration, not a constant.
///
/// A hard-coded cap made `security.upload.max_request_size_bytes` ineffective:
/// the exporter is unbounded, so a fixed number is a size of backup the CMS can
/// create and cannot restore, with no way out. The screen states the number the
/// handler enforces, and both come from the same place.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_import_ceiling_follows_the_configured_request_limit() {
    // For the schema, the truncation and the cache reset — this test then
    // builds its own client, because the limit under test is configuration the
    // shared harness does not vary.
    drop(db_client().await);
    let db = TestDb::shared().await;

    // A deployment that has raised the limit well past the old constant.
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = false;
    config.security.submit_token.enabled = false;
    config.security.upload.max_request_size_bytes = 96 * 1024 * 1024;
    let client = TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .build();
    let cookie = register(&client, "owner").await;

    let screen = client
        .get("/admin/tools")
        .header("cookie", &cookie)
        .send()
        .await;
    screen.assert_ok();
    let screen = screen.text();
    assert!(
        screen.contains("Up to 95 MB"),
        "the screen must state the configured ceiling, not a constant:\n{screen}"
    );
    assert!(
        screen.contains("max_request_size_bytes"),
        "and name the knob that changes it"
    );
}

/// An import that dies between the insert and its marker leaves nothing behind.
///
/// The insert used to sit outside the transaction, because the `Repos`
/// allocator takes a connection of its own. A failure between it and
/// `record_import_source` left an unmarked post, which the next run reads as
/// unrelated local content holding that slug and skips forever — its terms,
/// status and ancestry never restored. The handler's unwind covered a failed
/// statement; nothing covered a process that stops existing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_interrupted_import_leaves_no_unmarked_post() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // Fail the run *after* the post row is written, which is the window the
    // transaction now closes. A trigger on `post_meta` fires between the insert
    // and the marker's commit, standing in for the process death that would do
    // it in practice.
    let db = TestDb::shared().await;
    try_execute(
        db,
        "CREATE OR REPLACE FUNCTION refuse_marker() RETURNS trigger AS $$
         BEGIN
             IF NEW.meta_key = '_import_source_slug' THEN RAISE EXCEPTION 'boom'; END IF;
             RETURN NEW;
         END; $$ LANGUAGE plpgsql",
    )
    .await
    .expect("create the trigger function");
    try_execute(db, "DROP TRIGGER IF EXISTS refuse_marker ON post_meta")
        .await
        .expect("clear any previous trigger");
    try_execute(
        db,
        "CREATE TRIGGER refuse_marker BEFORE INSERT ON post_meta
         FOR EACH ROW EXECUTE FUNCTION refuse_marker()",
    )
    .await
    .expect("install the trigger");

    let payload = serde_json::json!({
        "version": 3,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "attachments": [],
        "posts": [
            {
                "post_type": "post", "title": "Restored", "slug": "restored",
                "excerpt": "", "body": "Imported body.", "status": "publish",
                "password": "", "comment_status": "open",
                "author": "owner", "terms": [], "comments": [],
                "published_at": null, "parent": null, "sticky": false, "menu_order": 0
            }
        ]
    })
    .to_string();

    let failed = import_export(&client, &cookie, payload.as_str()).await;
    assert_ne!(failed.status, 200, "the import must not report success");

    let rows: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("restored"))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(
        rows, 0,
        "an unmarked post is the one state a retry cannot recognise, so the \
         insert has to roll back with the marker"
    );

    try_execute(db, "DROP TRIGGER refuse_marker ON post_meta")
        .await
        .expect("remove the trigger");

    // And the same file imports cleanly once the failure is gone.
    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");
}

/// An import cannot store a term name past the model's cap.
///
/// Found by sweeping for the shape rather than by a review: `import_terms`
/// inserts through direct Diesel so the rows and their ancestry commit
/// together, which means the model's `#[validate(length(max = 200))]` never
/// runs — and the cap the editor's own box has enforced since round twenty-seven
/// lived as a local constant there rather than in the shared normalizer.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_import_cannot_store_an_oversized_term_name() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 4,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {"taxonomy": "category", "name": "x".repeat(201), "slug": "huge", "description": ""}
        ]
    })
    .to_string();

    let refused = import_export(&client, &cookie, payload.as_str()).await;
    assert_ne!(refused.status, 200, "the import must not report success");

    let terms: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(terms, 0, "and must store nothing");

    // A name at the cap still imports — the bound is the model's, not tighter.
    let payload = serde_json::json!({
        "version": 4,
        "site_title": "Elsewhere",
        "exported_at": "2026-01-01T00:00:00Z",
        "attachments": [],
        "posts": [],
        "terms": [
            {"taxonomy": "category", "name": "x".repeat(200), "slug": "big", "description": ""}
        ]
    })
    .to_string();
    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok();
    let terms: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(terms, 1);
}

/// The export reads every table from one snapshot.
///
/// The reads were separate repository calls, each on its own pooled connection
/// and therefore its own snapshot, so a rename landing between two of them
/// could write a page into the file under its old slug and name it as a child's
/// ancestor under the new one. A restore then cannot resolve the parent and
/// files the child at the top level.
///
/// Held here deterministically: the export is blocked part-way through by an
/// exclusive lock on `posts`, a row is committed to a table it has not read
/// yet, and the finished file must not contain it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_export_reads_one_snapshot() {
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Exported", "Body.", "publish").await;

    // `posts` is read after `terms` and before `attachments`, so locking it
    // stops the export with its snapshot already fixed.
    let mut holder = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("BEGIN")
        .execute(&mut holder)
        .await
        .expect("begin");
    diesel::sql_query("LOCK TABLE posts IN ACCESS EXCLUSIVE MODE")
        .execute(&mut holder)
        .await
        .expect("lock posts");

    let export = tokio::spawn(async move {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::export_snapshot(&mut conn).await
    });

    wait_for_a_blocked_backend().await;

    // Committed after the export began, into a table it has not reached.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO attachments (title, slug, mime_type, byte_size, alt_text, caption)
         VALUES ('Late', 'after-the-export-began', 'image/png', 1, '', '')",
    )
    .await
    .expect("insert the late attachment");

    diesel::sql_query("COMMIT")
        .execute(&mut holder)
        .await
        .expect("commit");
    let rows = export.await.expect("the task").expect("the export");

    assert!(
        rows.attachments
            .iter()
            .all(|attachment| attachment.slug != "after-the-export-began"),
        "a row committed after the export began must not be in the file"
    );
}

/// A file that names the trash restores a draft, not a deletion.
///
/// The exporter excludes trash, so a file carrying it was hand-edited or came
/// from another tool. Restoring straight into the trash is meaningless — a
/// backup restores content, not deletions — and `trash` is the one status whose
/// transition reaches for the page-hierarchy lock, which on the import path
/// would be taken behind the post row lock `set_post_terms` already holds.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_import_never_restores_into_the_trash() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 2,
        "site_title": "Imported",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {
                "post_type": "post", "title": "Deleted Elsewhere", "slug": "deleted-elsewhere",
                "excerpt": "", "body": "Body.", "status": "trash",
                "comment_status": "open", "password": "", "author": "owner",
                "published_at": null, "parent": null, "terms": []
            }
        ]
    })
    .to_string();

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported");

    let status: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("deleted-elsewhere"))
            .select({{crate_name}}::schema::posts::status)
            .first(&mut conn)
            .await
            .expect("the imported row")
    };
    assert_eq!(
        status, "draft",
        "a trashed row in a file must land as a visible draft"
    );
}

/// A visitor's comment must not read as a finished import.
///
/// `import_comments` used to skip the whole backup thread when the post
/// already had *any* comment — so a crash (or a concurrent visitor) between
/// the status transition committing and the comment import running made the
/// retry drop the backup's discussion and mark the post complete. Completion
/// is now a dedicated marker written in the same transaction as the rows, and
/// only the marker skips the import.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn import_comments_ignores_unrelated_existing_comments() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Thread", "Body.", "publish").await;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");

    // A visitor comment that has nothing to do with the backup.
    {{crate_name}}::content::create_comment(
        &mut conn,
        {{crate_name}}::models::NewComment {
            post_id,
            parent_id: None,
            author_id: None,
            author_name: "Visitor".to_owned(),
            author_email: "visitor@example.com".to_owned(),
            author_url: String::new(),
            author_ip: String::new(),
            body: "Unrelated visitor comment".to_owned(),
            status: "approved".to_owned(),
        },
        "",
    )
    .await
    .expect("visitor comment");

    let incoming = vec![{{crate_name}}::content::ImportedComment {
        author_username: None,
        author_name: "Archivist".to_owned(),
        author_email: "archivist@example.com".to_owned(),
        author_url: String::new(),
        body: "From the backup".to_owned(),
        status: "approved".to_owned(),
        created_at: autumn_web::time::civil::date(2024, 1, 15).at(12, 0, 0, 0),
        replies: vec![],
    }];

    // The backup's discussion still imports — one row, not zero.
    let created = {{crate_name}}::content::import_comments(&mut conn, post_id, &incoming)
        .await
        .expect("import");
    assert_eq!(created, 1, "the backup's thread must not be dropped");

    // And the retry is still safe: the marker — not the count — skips it, so
    // no second copy is appended.
    let again = {{crate_name}}::content::import_comments(&mut conn, post_id, &incoming)
        .await
        .expect("retry");
    assert_eq!(again, 0, "a re-run must not append a second copy");
}
