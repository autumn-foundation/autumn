//! Full-flow tests (need Docker): terms and taxonomies.

use crate::support::*;

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn tags_typed_into_the_editor_are_created_and_archived() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Tagged"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", "Rust, Web Frameworks"),
        ]))
        .send()
        .await
        .assert_status(303);

    // The tag archive lists it, at the taxonomy's *rewrite base* (`/tag`), not
    // its slug (`post_tag`).
    client
        .get("/tag/rust")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Tagged");
    client
        .get("/tag/web-frameworks")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Tagged");

    // The API agrees, and the term's published-post count was maintained.
    let terms: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=post_tag")
        .send()
        .await
        .assert_ok()
        .json();
    let rust = terms
        .as_array()
        .expect("array")
        .iter()
        .find(|t| t["slug"] == serde_json::json!("rust"))
        .expect("the rust tag exists");
    assert_eq!(rust["post_count"], serde_json::json!(1));
}

/// A term's displayed count comes from the posts, not from a stored number the
/// registry can invalidate.
///
/// `terms.post_count` is computed from `public_type_slugs()` — the registry —
/// so it is right when written and stale the moment a deployment registers a
/// type differently, or restores content whose plugin is disabled. No row
/// changes, so nothing recounts. The archive the number describes is already
/// visibility-aware, so the screens showing it disagreed with the thing they
/// were describing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_terms_displayed_count_comes_from_the_posts() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Counted", "Body.", "publish").await;

    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Tallied"),
            ("slug", ""),
            ("description", ""),
        ]))
        .send()
        .await
        .assert_status(303);
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO post_terms (post_id, term_id)
             VALUES ({id}, (SELECT id FROM terms WHERE slug = 'tallied'))"
        ),
    )
    .await
    .expect("file the post");

    // A stored counter that disagrees with the posts — which is exactly what a
    // registry change leaves behind, since it writes no rows.
    try_execute(
        TestDb::shared().await,
        "UPDATE terms SET post_count = 0 WHERE slug = 'tallied'",
    )
    .await
    .expect("stale the counter");

    // The management screen shows what the archive would.
    let screen = client
        .get("/admin/terms/category")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let row = screen
        .split("Tallied")
        .nth(1)
        .expect("the term's row")
        .to_owned();
    assert!(
        row.contains(">1<") || row.contains("> 1 <"),
        "the screen an editor decides on must agree with the archive:\n{row}"
    );

    // And so does the API.
    let api = client
        .get("/api/v1/terms?taxonomy=category")
        .send()
        .await
        .assert_ok()
        .text();
    let parsed: serde_json::Value = serde_json::from_str(&api).expect("the terms parse");
    let counted = parsed
        .as_array()
        .expect("an array")
        .iter()
        .find(|term| term["slug"] == "tallied")
        .expect("the term");
    assert_eq!(
        counted["post_count"], 1,
        "the API publishes the count the archive would produce:\n{api}"
    );
}

/// A crafted `categories` value cannot file a post under an unrelated taxonomy.
///
/// The ids went straight into `set_post_terms`, which checks neither the term's
/// taxonomy nor whether that taxonomy applies to this post type — so an Author
/// could attach a post to a taxonomy registered for something else, after which
/// that taxonomy's public archive listed it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_crafted_category_id_from_another_taxonomy_is_ignored() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Ordinary", "Body.", "publish").await;

    // A term in a taxonomy that does not apply to `post`.
    let db = TestDb::shared().await;
    try_execute(
        db,
        "INSERT INTO terms (taxonomy, name, slug, description) \
         VALUES ('shelf', 'Reference', 'reference', '')",
    )
    .await
    .expect("insert the foreign term");

    // A real category, so the test proves filtering rather than refusal.
    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "News"),
            ("slug", ""),
            ("description", ""),
            ("parent_id", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    let categories: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=category")
        .send()
        .await
        .assert_ok()
        .json();
    let news_id = categories.as_array().expect("array")[0]["id"]
        .as_i64()
        .expect("id")
        .to_string();
    let foreign_id = (news_id.parse::<i64>().expect("id") + 1).to_string();

    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Ordinary"),
                    ("slug", "ordinary"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("comment_status", "open"),
                    ("taxonomies[category]", news_id.as_str()),
                    ("taxonomies[category]", foreign_id.as_str()),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    // The legitimate category stuck; the foreign one did not.
    let filed = try_execute(
        db,
        &format!(
            "SELECT 1/COUNT(*) FROM post_terms pt JOIN terms t ON t.id = pt.term_id \
             WHERE pt.post_id = {id} AND t.taxonomy = 'category'"
        ),
    )
    .await;
    assert!(filed.is_ok(), "the real category must have been applied");

    let foreign = try_execute(
        db,
        &format!(
            "SELECT 1/COUNT(*) FROM post_terms pt JOIN terms t ON t.id = pt.term_id \
             WHERE pt.post_id = {id} AND t.taxonomy = 'shelf'"
        ),
    )
    .await;
    assert!(
        foreign.is_err(),
        "a term from a taxonomy that does not apply to `post` must be ignored"
    );
}

/// Ticking a category box saves the post.
///
/// The editor's category checkboxes post the same key repeatedly, and `Form<T>`
/// decodes bodies through `serde_urlencoded`, which has no repeated-key rule —
/// so checking a single box failed the whole save with "invalid type: string,
/// expected a sequence". Category assignment did not work at all through the
/// admin UI, and none of the suite's other tests ever ticked a box.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn checking_a_category_box_saves_the_post() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Categorised", "Body.", "publish").await;

    for name in ["News", "Reviews"] {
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
    let categories: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=category")
        .send()
        .await
        .assert_ok()
        .json();
    let ids: Vec<String> = categories
        .as_array()
        .expect("array")
        .iter()
        .map(|t| t["id"].as_i64().expect("id").to_string())
        .collect();
    assert_eq!(ids.len(), 2);

    // One box…
    let mut fields = vec![
        ("title", "Categorised"),
        ("slug", "categorised"),
        ("excerpt", ""),
        ("body", "Body."),
        ("status", "publish"),
        ("password", ""),
        ("taxonomy_names[post_tag]", ""),
        ("comment_status", "open"),
        ("taxonomies[category]", ids[0].as_str()),
    ];
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&edit_form(&id, &fields).await)
        .send()
        .await
        .assert_status(303);

    // …and two, which is the shape a checkbox group actually posts.
    fields.push(("taxonomies[category]", ids[1].as_str()));
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&edit_form(&id, &fields).await)
        .send()
        .await
        .assert_status(303);

    // Both archives list it.
    sign_out(&client);
    for slug in ["news", "reviews"] {
        client
            .get(&format!("/category/{slug}"))
            .send()
            .await
            .assert_ok()
            .assert_body_contains("Categorised");
    }
}

/// Removing every category actually unfiles the post.
///
/// `set_post_terms` replaces the filings, so skipping it when the selection is
/// empty made "remove every category" quietly do nothing and the post stayed in
/// archives it had been taken out of.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn clearing_every_category_removes_the_post_from_its_archives() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Filed Then Not", "Body.", "publish").await;

    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "News"),
            ("slug", ""),
            ("description", ""),
            ("parent_id", ""),
        ]))
        .send()
        .await
        .assert_status(303);
    let categories: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=category")
        .send()
        .await
        .assert_ok()
        .json();
    let news = categories.as_array().expect("array")[0]["id"]
        .as_i64()
        .expect("id")
        .to_string();

    let post_id = &id;
    let base = async |extra: Option<&str>| {
        let mut fields = vec![
            ("title", "Filed Then Not"),
            ("slug", "filed-then-not"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", "rust"),
            ("comment_status", "open"),
        ];
        if let Some(term) = extra {
            fields.push(("taxonomies[category]", term));
        }
        edit_form(post_id, &fields).await
    };

    // File it, and confirm the archive lists it.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&base(Some(news.as_str())).await)
        .send()
        .await
        .assert_status(303);
    client
        .get("/category/news")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Filed Then Not");

    // Now clear every category and tag.
    let mut cleared = base(None).await;
    cleared = cleared.replace(
        "taxonomy_names%5Bpost_tag%5D=rust",
        "taxonomy_names%5Bpost_tag%5D=",
    );
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&cleared)
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let archive = client.get("/category/news").send().await;
    archive.assert_ok();
    assert!(
        !archive.text().contains("Filed Then Not"),
        "an emptied selection must unfile the post:\n{}",
        archive.text()
    );
}

/// A save cannot create an unbounded number of terms.
///
/// Find-or-create means one lookup and possibly one insert per name, and the
/// field is free text — a crafted save could carry millions of names inside the
/// framework's request limit, holding the request open and leaving a permanent
/// term set behind.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_save_cannot_create_unbounded_terms() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Tagged", "Body.", "publish").await;

    let save = async |tags: &str| {
        edit_form(
            &id,
            &[
                ("title", "Tagged"),
                ("slug", "tagged"),
                ("excerpt", ""),
                ("body", "Body."),
                ("status", "publish"),
                ("password", ""),
                ("comment_status", "open"),
                ("taxonomy_names[post_tag]", tags),
            ],
        )
        .await
    };

    // Far more than any editor types.
    let many: Vec<String> = (0..500).map(|n| format!("tag{n}")).collect();
    let refused = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&save(&many.join(",")).await)
        .send()
        .await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());

    // A single absurdly long name is refused too.
    let refused = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&save(&"a".repeat(500)).await)
        .send()
        .await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());

    // Nothing was created by either attempt.
    let terms: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=post_tag")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(terms.as_array().map(Vec::len), Some(0));

    // An ordinary handful still works.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&save("rust, web, async").await)
        .send()
        .await
        .assert_status(303);
    let terms: serde_json::Value = client
        .get("/api/v1/terms?taxonomy=post_tag")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(terms.as_array().map(Vec::len), Some(3));
}

/// A term's parent has to be in the term's own taxonomy.
///
/// The `<select>` offers only this taxonomy's terms, but the id is a number in
/// a form body: the foreign key accepts any term, and `TermHooks` has no
/// database to resolve the candidate in. A category filed under a tag renders
/// nowhere and the exporter drops it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_terms_parent_must_belong_to_the_same_taxonomy() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/terms/post_tag")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Rust"),
            ("slug", ""),
            ("description", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    let tags = client
        .get("/admin/terms/post_tag")
        .header("cookie", &cookie)
        .send()
        .await;
    tags.assert_ok();
    assert!(tags.text().contains("Rust"));

    // The tag is the only term, so it is id 1. Offer it as a category's parent.
    let refused = client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Grafted"),
            ("slug", ""),
            ("description", ""),
            ("parent_id", "1"),
        ]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "a cross-taxonomy parent must be refused: {}",
        refused.text()
    );

    let categories = client
        .get("/admin/terms/category")
        .header("cookie", &cookie)
        .send()
        .await;
    categories.assert_ok();
    assert!(
        !categories.text().contains("Grafted"),
        "the refused term must not have been stored"
    );

    // A parent from the same taxonomy still works — the check bounds the input,
    // it does not remove hierarchy.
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
    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Beginner"),
            ("slug", ""),
            ("description", ""),
            ("parent_id", "2"),
        ]))
        .send()
        .await
        .assert_status(303);
    client
        .get("/admin/terms/category")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Guides — ");
}

/// The taxonomy screen is paginated, and its parent selector is bounded.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_taxonomy_admin_screen_is_paginated() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // 120 categories, `cat-001` … `cat-120`, ordered by name.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO terms (taxonomy, name, slug, description, post_count)
         SELECT 'category',
                'cat-' || lpad(g::text, 3, '0'),
                'cat-' || lpad(g::text, 3, '0'),
                '', 0
         FROM generate_series(1, 120) AS g",
    )
    .await
    .expect("seed the terms");

    let first = client
        .get("/admin/terms/category")
        .header("cookie", &cookie)
        .send()
        .await;
    first.assert_ok();
    let first = first.text();
    assert!(first.contains("cat-001"), "the first term leads page one");
    assert!(first.contains("cat-050"), "page one holds a full page");
    // Counted on the per-row delete form rather than on a term name: the
    // parent selector below the table renders its own (differently bounded)
    // set of terms, so a name appearing on the page does not mean the *list*
    // grew.
    assert_eq!(
        first.matches("/delete\"").count(),
        50,
        "the list must stop at the page size rather than render the taxonomy"
    );
    assert!(first.contains("Page 1 of 3"));
    // The parent selector is bounded independently of the list: it may reach
    // past the page, but not to the whole taxonomy.
    assert!(
        !first.contains("cat-101"),
        "the parent selector must not render every term either"
    );
    assert!(first.contains("Showing the first"));

    let third = client
        .get("/admin/terms/category?page=3")
        .header("cookie", &cookie)
        .send()
        .await;
    third.assert_ok();
    let third = third.text();
    assert!(third.contains("cat-120"), "the tail is reachable");
    assert_eq!(
        third.matches("/delete\"").count(),
        20,
        "the last page holds the remainder, not a repeat of the first"
    );
}

/// The editor's taxonomy checkboxes are bounded, and keep the post's own terms.
///
/// Saving *replaces* a post's filings, so a selected term missing from the form
/// would be silently unfiled — which makes retaining them part of the bound
/// rather than a nicety.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_editor_taxonomy_control_is_bounded_and_keeps_its_selection() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Filed", "Body.", "draft").await;

    // 150 categories, `cat-001` … `cat-150` by name.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO terms (taxonomy, name, slug, description, post_count)
         SELECT 'category',
                'cat-' || lpad(g::text, 3, '0'),
                'cat-' || lpad(g::text, 3, '0'),
                '', 0
         FROM generate_series(1, 150) AS g",
    )
    .await
    .expect("seed the terms");

    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    let editor = editor.text();
    assert!(editor.contains("cat-001"), "the first terms are offered");
    assert!(
        !editor.contains("cat-150"),
        "the control must not render the whole taxonomy"
    );
    assert!(editor.contains("Showing the first"));

    // File the post under a term past the bound, behind the editor's back —
    // the same state an import or a bulk edit would leave.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO post_terms (post_id, term_id)
             SELECT {id}, id FROM terms WHERE slug = 'cat-150'"
        ),
    )
    .await
    .expect("file the post");

    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    assert!(
        editor.text().contains("cat-150"),
        "a term the post carries must be in the form, or saving unfiles it"
    );
}

/// A save can only apply so many terms, whichever control they came from.
///
/// The cap was on the flat taxonomy's free-text box and not on the hierarchical
/// id list, so a crafted submission could enumerate every term in a large
/// taxonomy: one database lookup per id on the way in, and a permanent set of
/// filings big enough to make that post's editor unbounded again, since the
/// picker adds every selected term back.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_save_cannot_apply_an_unbounded_number_of_terms() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Filed", "Body.", "draft").await;

    try_execute(
        TestDb::shared().await,
        "INSERT INTO terms (taxonomy, name, slug, description, post_count)
         SELECT 'category',
                'cat-' || lpad(g::text, 3, '0'),
                'cat-' || lpad(g::text, 3, '0'),
                '', 0
         FROM generate_series(1, 80) AS g",
    )
    .await
    .expect("seed the terms");

    let ids: Vec<i64> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::taxonomy.eq("category"))
            .order({{crate_name}}::schema::terms::slug.asc())
            .select({{crate_name}}::schema::terms::id)
            .load(&mut conn)
            .await
            .expect("the seeded terms")
    };

    let save = async |count: usize| {
        let strings: Vec<String> = ids.iter().take(count).map(i64::to_string).collect();
        let mut fields = vec![
            ("title", "Filed"),
            ("slug", "filed"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "draft"),
            ("password", ""),
        ];
        for value in &strings {
            fields.push(("taxonomies[category]", value.as_str()));
        }
        client
            .post(&format!("/admin/content/post/{id}"))
            .header("cookie", &cookie)
            .form(&edit_form(&id, &fields).await)
            .send()
            .await
    };

    let refused = save(80).await;
    assert_eq!(
        refused.status,
        422,
        "a submission past the cap must be refused: {}",
        refused.text()
    );

    // Nothing was filed — the cap is checked before any database work.
    let filed: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::post_terms::table
            .filter({{crate_name}}::schema::post_terms::post_id.eq(id))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the filings")
    };
    assert_eq!(filed, 0, "a refused save must file nothing");

    // A save within the cap still works, and still files exactly what it named.
    assert_eq!(save(50).await.status, 303);
    let filed: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::post_terms::table
            .filter({{crate_name}}::schema::post_terms::post_id.eq(id))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the filings")
    };
    assert_eq!(filed, 50, "the cap bounds the save, it does not break it");
}

/// A widget or sitemap archive is derived from posts, not from a cached count.
///
/// `terms.post_count` is maintained by `recount_term`, which applies the
/// *current* `public_type_slugs()` — right whenever it runs, and stale the
/// moment the answer to "is this type public?" changes without a write to
/// touch it. `register_post_type` supports replacing a registration, so a
/// deployment can flip a type's visibility between restarts and nothing
/// recomputes the counters. A stale positive count then advertises an archive
/// whose own listing is empty.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_stale_term_count_does_not_advertise_an_empty_archive() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[
            ("name", "Ghosts"),
            ("slug", ""),
            ("description", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    // The state a visibility flip leaves behind: a positive count with nothing
    // published behind it. Written directly, because the supported way to
    // produce it — re-registering a post type as non-public — is
    // process-global and would change every other test's registry.
    try_execute(
        TestDb::shared().await,
        "UPDATE terms SET post_count = 7 WHERE slug = 'ghosts'",
    )
    .await
    .expect("stale the counter");

    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok();
    assert!(
        !home.text().contains("Ghosts"),
        "the widget must not advertise an archive with nothing in it"
    );
    let sitemap = client.get("/sitemap.xml").send().await;
    sitemap.assert_ok();
    assert!(
        !sitemap.text().contains("/category/ghosts"),
        "the sitemap must not list an archive with nothing in it"
    );

    // And a term that really does have a published post is still listed, so
    // the derivation replaced the counter rather than emptying the widget.
    let id = create_post(&client, &cookie, "Real", "Body.", "publish").await;
    let term: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::slug.eq("ghosts"))
            .select({{crate_name}}::schema::terms::id)
            .first(&mut conn)
            .await
            .expect("the term")
    };
    try_execute(
        TestDb::shared().await,
        &format!("INSERT INTO post_terms (post_id, term_id) VALUES ({id}, {term})"),
    )
    .await
    .expect("file the post");

    sign_out(&client);
    client
        .get("/sitemap.xml")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("/category/ghosts");
}

/// Filing a post under a term takes the term's lock before writing the join
/// rows, not after.
///
/// Inserting a `post_terms` row makes PostgreSQL take `FOR KEY SHARE` on the
/// referenced term to enforce the foreign key, and `recount_term` then asks the
/// same row for `FOR UPDATE`. Two editors filing different posts under one term
/// both hold a key-share lock and both try to upgrade: PostgreSQL breaks the
/// cycle by aborting one editor's save as a deadlock.
///
/// The race itself is timing-dependent, so this asserts the property that makes
/// it impossible instead: while the save is blocked on the term, it must hold
/// no lock on `post_terms` — i.e. it stopped at the term before writing
/// anything. That is observable from a third connection, and it is exactly the
/// ordering a deadlock needs violated.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_term_is_locked_before_its_relationships_are_written() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Filed", "Body.", "publish").await;

    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Contended"), ("slug", "contended")]))
        .send()
        .await
        .assert_status(303);
    let term_id: i64 = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::slug.eq("contended"))
            .select({{crate_name}}::schema::terms::id)
            .first(&mut conn)
            .await
            .expect("the term")
    };

    // A held `FOR UPDATE` on the term, from a session that keeps its
    // transaction open. Anything the save does to that term now blocks.
    let mut holder = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("BEGIN")
        .execute(&mut holder)
        .await
        .expect("begin");
    diesel::sql_query(format!(
        "SELECT id FROM terms WHERE id = {term_id} FOR UPDATE"
    ))
    .execute(&mut holder)
    .await
    .expect("hold the term");

    let save = tokio::spawn(async move {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::set_post_terms(&mut conn, post_id, vec![term_id]).await
    });

    let blocked_pid = wait_for_a_blocked_backend().await;

    // The discriminating question: has the blocked transaction already written
    // to `post_terms`? A write there takes a `RowExclusiveLock` on the table,
    // which is granted and visible for as long as the transaction lives.
    let held = granted_locks(blocked_pid, "post_terms", "RowExclusiveLock").await;
    assert_eq!(
        held, 0,
        "the save must take the term's lock before writing any post_terms row; \
         holding one while waiting to upgrade is the deadlock"
    );

    // Releasing the holder lets the save finish, and it finishes correctly.
    diesel::sql_query("COMMIT")
        .execute(&mut holder)
        .await
        .expect("commit");
    save.await.expect("the task").expect("the save succeeds");

    let filed: i64 = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::post_terms::table
            .filter({{crate_name}}::schema::post_terms::post_id.eq(post_id))
            .filter({{crate_name}}::schema::post_terms::term_id.eq(term_id))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(filed, 1, "the post is filed under the term");
}

/// The post is locked before its terms, so the lock order is the same
/// everywhere.
///
/// `transition_status` and the scheduled-publish sweep both update the post row
/// and then recount its terms. A taxonomy save that took a term lock first and
/// then blocked on the post — the relationship insert key-shares it through the
/// foreign key — closes the cycle, and PostgreSQL aborts one of them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_post_is_locked_before_its_terms() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Ordered", "Body.", "publish").await;

    client
        .post("/admin/terms/category")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Ordered"), ("slug", "ordered")]))
        .send()
        .await
        .assert_status(303);
    let term_id: i64 = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::slug.eq("ordered"))
            .select({{crate_name}}::schema::terms::id)
            .first(&mut conn)
            .await
            .expect("the term")
    };

    // The *post* held this time, not the term.
    let mut holder = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("BEGIN")
        .execute(&mut holder)
        .await
        .expect("begin");
    diesel::sql_query(format!(
        "SELECT id FROM posts WHERE id = {post_id} FOR UPDATE"
    ))
    .execute(&mut holder)
    .await
    .expect("hold the post");

    let save = tokio::spawn(async move {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::set_post_terms(&mut conn, post_id, vec![term_id]).await
    });

    let blocked_pid = wait_for_a_blocked_backend().await;

    // A `SELECT ... FOR UPDATE` on `terms` takes a `RowShareLock` on the table
    // and keeps it for the transaction. Holding one while blocked on the post
    // is the inverted order.
    let held = granted_locks(blocked_pid, "terms", "RowShareLock").await;
    assert_eq!(
        held, 0,
        "the save must reach the post's lock before it takes any lock on terms"
    );

    diesel::sql_query("COMMIT")
        .execute(&mut holder)
        .await
        .expect("commit");
    save.await.expect("the task").expect("the save succeeds");
}

/// A term id can go stale between when a caller resolved it and when
/// `set_post_terms` actually runs — an editor's form round trip, or (the
/// case that motivated this) an import that batch-resolves every post's
/// term references up front and then assigns them one post at a time, so a
/// term deleted midway through a long-running import is still in a later
/// post's `wanted` list. `lock_terms` already tolerates a missing row for
/// locking and recounting; `set_post_terms` must not then try to insert a
/// `post_terms` row for it, which would violate the foreign key and abort
/// the whole save (and, in the batched-import case, every post still to
/// come) instead of just silently omitting that one stale reference —
/// exactly what the old unbatched per-post lookup did by finding nothing.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_term_deleted_after_resolution_is_dropped_not_a_hard_failure() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Tagged", "Body.", "publish").await;

    for slug in ["kept", "vanishes"] {
        client
            .post("/admin/terms/category")
            .header("cookie", &cookie)
            .form(&form(&[("name", slug), ("slug", slug)]))
            .send()
            .await
            .assert_status(303);
    }
    let (kept_id, vanishing_id): (i64, i64) = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let kept = {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::slug.eq("kept"))
            .select({{crate_name}}::schema::terms::id)
            .first(&mut conn)
            .await
            .expect("the kept term");
        let vanishing = {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::slug.eq("vanishes"))
            .select({{crate_name}}::schema::terms::id)
            .first(&mut conn)
            .await
            .expect("the vanishing term");
        (kept, vanishing)
    };

    // Stands in for another admin deleting the term between when a caller
    // resolved `vanishing_id` and when this save runs.
    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        diesel::delete({{crate_name}}::schema::terms::table.filter({{crate_name}}::schema::terms::id.eq(vanishing_id)))
            .execute(&mut conn)
            .await
            .expect("delete the term out from under the save");
    }

    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
    {{crate_name}}::content::set_post_terms(&mut conn, post_id, vec![kept_id, vanishing_id])
        .await
        .expect(
            "the save succeeds despite the stale reference, instead of failing its foreign key",
        );

    let filed: Vec<i64> = {{crate_name}}::schema::post_terms::table
        .filter({{crate_name}}::schema::post_terms::post_id.eq(post_id))
        .select({{crate_name}}::schema::post_terms::term_id)
        .load(&mut conn)
        .await
        .expect("the post's filed terms");
    assert_eq!(
        filed,
        vec![kept_id],
        "the deleted term must be silently dropped, and the still-live one still filed"
    );
}
