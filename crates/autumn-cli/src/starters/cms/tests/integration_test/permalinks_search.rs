//! Full-flow tests (need Docker): permalinks, search and archives.

use crate::support::*;

/// `robots.txt` refuses crawlers outside a production profile.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn robots_disallows_everything_outside_production() {
    let client = db_client().await;
    let body = client.get("/robots.txt").send().await.assert_ok().text();
    assert!(
        body.contains("Disallow: /"),
        "a non-production profile must not invite indexing; body: {body}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn changing_the_permalink_structure_does_not_break_existing_urls() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Durable", "Body.", "publish").await;

    // The default structure.
    client.get("/durable").send().await.assert_ok();

    // Switch to the dated structure.
    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[
            ("site_title", "Autumn CMS"),
            ("permalink_structure", "day_and_name"),
            ("front_page_id", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    // The new URL works…
    let year = autumn_web::time::ambient_civil_utc()
        .strftime("%Y/%m/%d")
        .to_string();
    client
        .get(&format!("/{year}/durable"))
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Durable");

    // …and so does the old one. This is the property that makes the setting
    // safe to change on a site with links already in the wild.
    client
        .get("/durable")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Durable");
}

/// Search paginates the *visible* set, not the whole match set.
///
/// Filtering after `search_page` returned meant drafts could occupy the first
/// page — leaving it blank while public results sat on page two — and the total
/// disclosed how many hidden matches existed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn search_counts_and_paginates_only_visible_matches() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // Three drafts and one published post, all matching the same term.
    for n in 0..3 {
        create_post(
            &client,
            &cookie,
            &format!("Hidden {n}"),
            "kumquat marmalade recipe",
            "draft",
        )
        .await;
    }
    create_post(
        &client,
        &cookie,
        "Visible",
        "kumquat marmalade recipe",
        "publish",
    )
    .await;

    sign_out(&client);
    let body = client
        .get("/search?s=kumquat")
        .send()
        .await
        .assert_ok()
        .text();

    assert!(body.contains("Visible"), "the published match must appear");
    assert!(
        !body.contains("Hidden"),
        "a draft must not appear in public search results"
    );
    assert!(
        body.contains("1 result"),
        "the total must count only visible matches, not disclose hidden ones; body: {}",
        &body[..body.len().min(2000)]
    );
}

/// A slug shaped like a year would otherwise be swallowed by the date archive.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_year_shaped_slug_stays_reachable() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let resp = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "2026"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "A year in review."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    assert_eq!(resp.status, 303);

    sign_out(&client);
    // `/2026` is still the date archive. It legitimately *lists* the post
    // (published in 2026), so assert on the archive's own heading rather than
    // on the absence of the post — the listing showing it is correct.
    let archive = client.get("/2026").send().await;
    archive.assert_ok().assert_body_contains("Archive: 2026");

    // The post itself is reachable at the slug it was given, which is what the
    // reservation is for: without it the slug would be `2026`, whose canonical
    // URL the archive owns, leaving the post unreachable.
    let single = client.get("/2026-2").send().await;
    single.assert_ok().assert_body_contains("A year in review.");
    assert!(
        !single.text().contains("Archive: 2026"),
        "/2026-2 must be the post, not the archive"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn full_text_search_finds_a_post_by_its_body() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(
        &client,
        &cookie,
        "Nothing Obvious",
        "The quick brown fox jumps over the lazy dog.",
        "publish",
    )
    .await;
    create_post(
        &client,
        &cookie,
        "Unrelated",
        "Something else entirely.",
        "publish",
    )
    .await;

    let results = client.get("/search?s=brown+fox").send().await;
    results.assert_ok().assert_body_contains("Nothing Obvious");
    assert!(
        !results.text().contains("Unrelated"),
        "search must not match every post"
    );
}

/// API creation allocates a slug the same way the editor does.
///
/// It saved through the repository directly, so a second item with the same
/// title reached `idx_posts_bare_path_slug` and came back as a constraint
/// error, where the admin editor and the importer both get the usual suffix.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn api_creation_suffixes_a_duplicate_slug_instead_of_failing() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let body = serde_json::json!({
        "title": "Release Notes",
        "body": "First.",
        "status": "publish",
    });
    let first: serde_json::Value = client
        .post("/api/v1/posts")
        .header("cookie", &cookie)
        .json(&body)
        .send()
        .await
        .assert_status(201)
        .json();
    assert_eq!(first["slug"], serde_json::json!("release-notes"));

    let second: serde_json::Value = client
        .post("/api/v1/posts")
        .header("cookie", &cookie)
        .json(&body)
        .send()
        .await
        .assert_status(201)
        .json();
    assert_eq!(
        second["slug"],
        serde_json::json!("release-notes-2"),
        "the second creation must take a suffix, not a 500: {second}"
    );
}

/// A password-protected post's body must not be searchable.
///
/// `search_vector` covers title, excerpt and body, so a query matching only
/// protected body text still returned the post — turning `/search` and
/// `/api/v1/posts?search=` into an oracle for probing content the password
/// exists to withhold. The title stays searchable because it is already public.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn search_does_not_reach_into_a_protected_body() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Quarterly Briefing"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "The acquisition of Zephyrine closes in March."),
            ("status", "publish"),
            ("password", "letmein"),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    sign_out(&client);

    // A word that occurs only in the protected body finds nothing.
    let hidden: serde_json::Value = client
        .get("/api/v1/posts?search=Zephyrine")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(
        hidden.as_array().map(Vec::len),
        Some(0),
        "body text of a protected post must not be searchable: {hidden}"
    );
    let page = client.get("/search?q=Zephyrine").send().await;
    page.assert_ok();
    assert!(
        !page.text().contains("Quarterly Briefing"),
        "the front-end search must not surface it either"
    );

    // The title still is — it renders publicly on the index either way.
    let visible: serde_json::Value = client
        .get("/api/v1/posts?search=Quarterly")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(visible.as_array().map(Vec::len), Some(1));
}

/// Plain permalinks belong in the sitemap.
///
/// With that structure every post's canonical URL is `/?p=<id>`, which
/// `front_page` serves — so skipping query-string paths dropped the entire post
/// corpus from `sitemap.xml` on a site that chose it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_sitemap_carries_plain_permalinks() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Findable", "Body.", "publish").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("permalink_structure", "plain")]))
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let sitemap = client.get("/sitemap.xml").send().await;
    let body = sitemap.assert_ok().text();
    assert!(
        body.contains(&format!("/?p={post_id}")),
        "the plain permalink must be listed:\n{body}"
    );
}

/// A post is reachable at its permalink, and only at its permalink.
///
/// The dated fallback took the last segment of *any* multi-segment path, so
/// `/hello` was also served at `/anything/hello` and `/2026/13/hello` — an
/// unbounded set of duplicate-content aliases, and a 200 where a 404 belongs.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_post_is_not_served_from_arbitrary_paths() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Hello", "Body.", "publish").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("permalink_structure", "day_and_name")]))
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let dated = autumn_web::time::ambient_civil_utc()
        .strftime("%Y/%m/%d")
        .to_string();
    client
        .get(&format!("/{dated}/hello"))
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");

    for alias in [
        "/anything/hello",
        "/2026/13/hello",
        "/2026/00/hello",
        "/2026/01/32/hello",
        "/a/b/c/d/hello",
        "/99/hello",
    ] {
        assert_eq!(
            client.get(alias).send().await.status,
            404,
            "`{alias}` is not a permalink and must not serve the post"
        );
    }
}

/// Search results past the first page are reachable from the UI.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn search_results_render_pagination() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("posts_per_page", "2")]))
        .send()
        .await
        .assert_status(303);

    for n in 1..=5 {
        create_post(
            &client,
            &cookie,
            &format!("Widget Report {n}"),
            "All about widgets.",
            "publish",
        )
        .await;
    }

    sign_out(&client);
    let first = client.get("/search?s=widgets").send().await;
    let html = first.assert_ok().text();
    assert!(
        html.contains("Older →"),
        "the first page of results must link to the next:\n{html}"
    );
    assert!(
        html.contains("s=widgets&amp;page=2"),
        "and that link must carry the search term:\n{html}"
    );

    let second = client.get("/search?s=widgets&page=2").send().await;
    let html = second.assert_ok().text();
    assert!(html.contains("← Newer"), "the second page must link back");
    assert!(html.contains("Page 2 of 3"), "and say where it is:\n{html}");
}

/// A stale plain permalink answers 404, not the front page.
///
/// `?p=` naming a deleted row, or one whose type was since registered
/// `public: false`, fell out of its condition and rendered the front page with
/// a 200 — so a canonical URL that no longer resolves became a soft redirect
/// home, and a search engine told "200, and here is the homepage" keeps the
/// dead URL indexed under the homepage's content. `/archives/123` and every
/// slug permalink answer the same case with the themed 404.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_stale_plain_permalink_is_a_404() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Briefly", "Body.", "publish").await;

    sign_out(&client);
    client
        .get(&format!("/?p={id}"))
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");

    // Gone.
    try_execute(
        TestDb::shared().await,
        &format!("DELETE FROM posts WHERE id = {id}"),
    )
    .await
    .expect("delete the post");

    let stale = client.get(&format!("/?p={id}")).send().await;
    assert_eq!(
        stale.status,
        404,
        "a permalink that no longer resolves must say so: {}",
        stale.text()
    );
    // And the same answer `/archives/<id>` already gave.
    assert_eq!(
        client.get(&format!("/archives/{id}")).send().await.status,
        404
    );

    // The front page itself is untouched.
    client.get("/").send().await.assert_ok();
}

/// The model's title cap is enforced on the direct-Diesel edit path.
///
/// `update_post_with_revision` writes the fields back with plain Diesel — which
/// is what makes the edit and its revision one transaction, and what bypasses
/// the derived validator. The form's `maxlength` is a browser convenience: an
/// author could park a request-sized title on a draft and publish it
/// afterwards, at which point every listing, feed and API response carries it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_oversized_title_is_refused_on_the_edit_path() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Modest", "Body.", "draft").await;

    let huge = "t".repeat(301);
    let refused = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", huge.as_str()),
                    ("slug", "modest"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "draft"),
                    ("password", ""),
                ],
            )
            .await,
        )
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "a title past the model's cap must be refused even on a draft: {}",
        refused.text()
    );

    // A title at the cap still saves — the bound is the model's, not tighter.
    let ok = "t".repeat(300);
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", ok.as_str()),
                    ("slug", "modest"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "draft"),
                    ("password", ""),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);
}

/// A slug cannot collide with the framework's own probe routes.
///
/// `health.enabled` is on by default, so `GET /health`, `/live`, `/ready` and
/// `/startup` are mounted by the framework — not by `all_routes()`, which is
/// why the reservation list built from what the app declares had no reason to
/// include them. A literal route beats the front controller's wildcard, so a
/// post that took the bare slug `health` advertised a permalink it could never
/// be served at.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_slug_cannot_shadow_a_framework_probe_route() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for probe in ["health", "live", "ready", "startup"] {
        let created = client
            .post("/admin/content/post")
            .header("cookie", &cookie)
            .form(&form(&[
                ("title", probe),
                ("slug", probe),
                ("excerpt", ""),
                ("body", "Body."),
                ("status", "publish"),
                ("password", ""),
            ]))
            .send()
            .await;
        assert_eq!(created.status, 303, "body: {}", created.text());

        let slug: String = {
            use diesel::prelude::*;
            use diesel_async::RunQueryDsl;
            let id: i64 = created
                .header("location")
                .expect("redirect")
                .rsplit('/')
                .next()
                .expect("id")
                .parse()
                .expect("id");
            let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
            {{crate_name}}::schema::posts::table
                .find(id)
                .select({{crate_name}}::schema::posts::slug)
                .first(&mut conn)
                .await
                .expect("the post")
        };
        assert_ne!(
            slug, probe,
            "`{probe}` is mounted by the framework, so a post taking it bare is unreachable"
        );
        assert!(
            slug.starts_with(probe),
            "the allocator should suffix rather than rename: {slug}"
        );
    }
}

/// The seeder skips content whose bare path is already taken by another type.
///
/// `post` and top-level `page` share the bare URL namespace, and
/// `idx_posts_bare_path_slug` enforces it — so a same-type existence check
/// reported "not present" for a *page* named `about`, and the seeder's direct
/// insert then failed on the constraint, taking the rest of the seed with it
/// after the settings and terms had already committed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn seeding_skips_a_slug_the_other_bare_type_already_holds() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // Deliberately the *opposite* types to the ones the seed wants: it seeds a
    // post at `/hello-world` and a page at `/about`, so a page at
    // `/hello-world` and a post at `/about` are invisible to a same-type check
    // and fatal to the insert that follows it. (My first version of this test
    // used the matching types, which the old check already caught — it passed
    // with the fix reverted and proved nothing.)
    for (post_type, title, slug) in [("page", "Hello", "hello-world"), ("post", "About", "about")] {
        let created = client
            .post(&format!("/admin/content/{post_type}"))
            .header("cookie", &cookie)
            .form(&form(&[
                ("title", title),
                ("slug", slug),
                ("excerpt", ""),
                ("body", "Mine, not the seed's."),
                ("status", "publish"),
                ("password", ""),
            ]))
            .send()
            .await;
        assert_eq!(created.status, 303, "body: {}", created.text());
    }

    let author: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::users::table
            .select({{crate_name}}::schema::users::id)
            .first(&mut conn)
            .await
            .expect("the owner")
    };

    // The seed must complete rather than abort on the constraint.
    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::seed::seed_posts(&mut conn, author, autumn_web::time::ambient_civil_utc())
            .await
            .expect("the seed skips what is already there rather than failing");
    }

    // The existing content is untouched, and nothing was duplicated.
    sign_out(&client);
    client
        .get("/hello-world")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Mine, not the seed's.");
    let taken: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("hello-world"))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(taken, 1, "the seed must not duplicate a taken bare path");
}
