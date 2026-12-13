//! Full-flow tests (need Docker): pages and their hierarchy.

use crate::support::*;

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_published_post_appears_on_the_front_page_and_a_draft_does_not() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    create_post(
        &client,
        &cookie,
        "Published Post",
        "Visible body.",
        "publish",
    )
    .await;
    create_post(&client, &cookie, "Draft Post", "Hidden body.", "draft").await;

    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok().assert_body_contains("Published Post");
    assert!(
        !home.text().contains("Draft Post"),
        "an unpublished post must not appear on the front page"
    );

    // The published post resolves at its permalink…
    client
        .get("/published-post")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Visible body.");

    // …and the draft is a 404 for an anonymous visitor, not a 403: a 403 would
    // confirm that unpublished content exists at that URL.
    sign_out(&client);
    let draft = client.get("/draft-post").send().await;
    assert_eq!(draft.status, 404);
    assert!(!draft.text().contains("Hidden body."));

    // Its author, though, can preview it.
    client
        .get("/draft-post")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Hidden body.");
}

/// A post and a page may both be slugged `about`; both mint `/about`, and only
/// one can be served there. The loser is suffixed rather than left unreachable.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_post_and_a_page_cannot_take_the_same_bare_path() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    create_post(&client, &cookie, "About", "Post body.", "publish").await;
    client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "About"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Page body."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    sign_out(&client);

    // The post keeps `/about`; the page is reachable at its de-duplicated slug.
    client
        .get("/about")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Post body.");
    client
        .get("/about-2")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Page body.");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_page_is_addressed_by_its_ancestry() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let parent = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "About"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Parent page."),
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
            ("title", "Team"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Child page."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("parent_id", parent_id.as_str()),
        ]))
        .send()
        .await
        .assert_status(303);

    client
        .get("/about/team")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Child page.");

    // The bare child slug does NOT resolve: a page is addressed by its path, so
    // two pages named "team" under different parents stay distinct.
    sign_out(&client);
    assert_eq!(client.get("/team").send().await.status, 404);
}

/// The public list endpoints are navigable, not merely bounded.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_posts_api_pages_through_the_corpus() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    for n in 1..=5 {
        create_post(
            &client,
            &cookie,
            &format!("Entry {n}"),
            &format!("Body {n} about widgets."),
            "publish",
        )
        .await;
    }

    sign_out(&client);
    let titles = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .expect("array")
            .iter()
            .map(|p| p["title"].as_str().unwrap_or_default().to_owned())
            .collect()
    };

    let page_one: serde_json::Value = client
        .get("/api/v1/posts?per_page=2")
        .send()
        .await
        .assert_ok()
        .json();
    let page_two: serde_json::Value = client
        .get("/api/v1/posts?per_page=2&page=2")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(titles(&page_one).len(), 2);
    assert_eq!(titles(&page_two).len(), 2);
    assert!(
        titles(&page_one)
            .iter()
            .all(|t| !titles(&page_two).contains(t)),
        "pages must not overlap: {:?} vs {:?}",
        titles(&page_one),
        titles(&page_two)
    );

    // The search branch takes the same offset.
    let search_two: serde_json::Value = client
        .get("/api/v1/posts?search=widgets&per_page=2&page=2")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(titles(&search_two).len(), 2);

    let authors: serde_json::Value = client
        .get("/api/v1/authors?per_page=1")
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(authors.as_array().map(Vec::len), Some(1));
}

/// A hierarchical page's permalink in a search result must still resolve its
/// full nested path when it comes from a batched ancestor lookup rather than
/// a per-row one.
///
/// `search()` used to call `Repos::permalink` once per result, which for a
/// page walked its ancestor chain a row at a time. It now resolves every
/// result's ancestors in one batched pass (`content::posts_with_ancestors`)
/// and builds the URL from that map with `site::permalink_from` — the same
/// pure function `site::nav_for` already uses for the nav menu. This is the
/// equivalence proof for the new call sites: a three-level chain must still
/// produce its full path, two sibling leaves sharing the same parent (the
/// shape the batching actually has to get right — a single result works
/// under any implementation) must each resolve independently and correctly,
/// and a flat, non-hierarchical post must render exactly as before.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn search_resolves_hierarchical_page_permalinks_from_the_batched_lookup() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    async fn create_page(
        client: &TestClient,
        cookie: &str,
        title: &str,
        slug: &str,
        parent_id: Option<&str>,
    ) -> String {
        let mut fields = vec![
            ("title", title),
            ("slug", slug),
            ("excerpt", ""),
            (
                "body",
                "Zzflorb marks the search token this test looks for.",
            ),
            ("status", "publish"),
            ("password", ""),
        ];
        if let Some(parent) = parent_id {
            fields.push(("parent_id", parent));
        }
        let resp = client
            .post("/admin/content/page")
            .header("cookie", cookie)
            .form(&form(&fields))
            .send()
            .await;
        assert_eq!(
            resp.status,
            303,
            "create page should redirect: {}",
            resp.text()
        );
        resp.header("location")
            .expect("redirect to the editor")
            .rsplit('/')
            .next()
            .expect("id")
            .to_owned()
    }

    // docs > docs/install > docs/install/{setup-a,setup-b}: a three-level
    // chain with two sibling leaves sharing the same immediate parent, so the
    // batch has to resolve one shared ancestor path for two distinct results.
    let docs = create_page(&client, &cookie, "Docs Zzflorb", "docs", None).await;
    let install = create_page(&client, &cookie, "Install Zzflorb", "install", Some(&docs)).await;
    create_page(
        &client,
        &cookie,
        "Setup A Zzflorb",
        "setup-a",
        Some(&install),
    )
    .await;
    create_page(
        &client,
        &cookie,
        "Setup B Zzflorb",
        "setup-b",
        Some(&install),
    )
    .await;

    // A flat post: `permalink()`/`permalink_from` never walk ancestry for a
    // non-`page` type at all, batched or not.
    create_post(&client, &cookie, "Flat Zzflorb", "A flat post.", "publish").await;

    sign_out(&client);
    let html = client
        .get("/search?s=zzflorb")
        .send()
        .await
        .assert_ok()
        .text();

    assert!(
        html.contains(r#"href="/docs/install/setup-a""#),
        "the first sibling must resolve its full three-level path:\n{html}"
    );
    assert!(
        html.contains(r#"href="/docs/install/setup-b""#),
        "the second sibling, sharing the same parent, must resolve its own \
         full path too -- not be dropped or given the first sibling's URL by \
         the batched lookup:\n{html}"
    );
    assert!(
        html.contains("Flat Zzflorb"),
        "a flat post must still appear, unaffected by ancestry batching:\n{html}"
    );
}

/// An absurd page number is bounded, not an overflow.
///
/// `page` is an unbounded `usize` from the query string and the offset is
/// `(page - 1) * per_page`, so `?page=18446744073709551615` overflows: a panic
/// under overflow checks (which is what a debug build, and this test, uses) and
/// a wrapped, unrelated page in release.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_absurd_page_number_does_not_overflow() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Only Post", "Body.", "publish").await;

    sign_out(&client);
    for path in [
        "/?page=18446744073709551615",
        "/?page=9223372036854775808",
        "/search?s=body&page=18446744073709551615",
        "/api/v1/posts?page=18446744073709551615",
        "/api/v1/terms?page=18446744073709551615",
        "/api/v1/authors?page=18446744073709551615",
    ] {
        let resp = client.get(path).send().await;
        assert!(
            resp.status.is_success(),
            "`{path}` must be bounded rather than overflow, got {}",
            resp.status
        );
    }
}

/// A hierarchy edit settles every descendant's path, not just its own.
///
/// A page's path is built from its ancestors, so renaming or re-parenting one
/// rewrites the canonical URL of everything under it. `guard_page_path` checked
/// only the edited row, so a rename could hand a *child's* path to the health
/// probe while the parent's own path was fine — the probe then shadows a child
/// the listings and the sitemap keep advertising.
///
/// The paths are asserted rather than the refusal: `CONFIGURED_PROBE_PATHS` is
/// a process-global `OnceLock` that an integration test cannot set
/// deterministically, and a nested probe path is the only way to reach the
/// refusal. That the guard refuses a claimed multi-segment path is covered by
/// `a_claimed_path_is_refused_whatever_mints_it`; what was missing, and what
/// this pins, is that the descendants are in the set at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_hierarchy_edit_settles_every_descendant_path() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let page = async |title: &str, slug: &str, parent: &str| -> i64 {
        let mut fields = vec![
            ("title", title),
            ("slug", slug),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ];
        if !parent.is_empty() {
            fields.push(("parent_id", parent));
        }
        let response = client
            .post("/admin/content/page")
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
            .parse()
            .expect("a numeric id")
    };

    let old = page("Old", "old", "").await;
    let status = page("Status", "status", &old.to_string()).await;
    page("Deep", "deep", &status.to_string()).await;

    let paths = {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::page_paths_under(&mut conn, old)
            .await
            .expect("the paths")
    };
    let mut rendered: Vec<String> = paths.iter().map(|path| path.join("/")).collect();
    rendered.sort();
    assert_eq!(
        rendered,
        vec!["old/status".to_owned(), "old/status/deep".to_owned()],
        "an edit at the root settles every path beneath it \
         (the root's own path is top-level, so it has none of this shape)"
    );
}

/// A top-level page resolves even when a nested namesake was created first.
///
/// `idx_pages_parent_slug` scopes a nested page's slug to its parent and
/// `idx_posts_bare_path_slug` only constrains top-level ones, so `/about/team`
/// and `/team` are both legal. `find_by_slug` has no ordering, so taking the
/// first row and *then* asking whether it was top-level 404'd the real `/team`
/// whenever the nested row came back first — which, created first, it does.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_top_level_page_resolves_past_a_nested_namesake() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let page = async |title: &str, slug: &str, parent: &str| -> String {
        let mut fields = vec![
            ("title", title),
            ("slug", slug),
            ("excerpt", ""),
            (
                "body",
                if parent.is_empty() {
                    "Top level."
                } else {
                    "Nested."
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
            .post("/admin/content/page")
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

    // The nested one first, so it is the row `find_by_slug` returns first.
    let about_id = page("About", "about", "").await;
    page("Team", "team", &about_id).await;
    page("Team", "team", "").await;

    sign_out(&client);
    // Both are reachable at their own canonical URLs.
    client
        .get("/team")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Top level.");
    client
        .get("/about/team")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Nested.");
}

/// The configured front page stays selected however old it is.
///
/// The selector listed the newest 200 pages, so a front page older than those
/// was simply absent — the browser then submitted the empty option and saving
/// any unrelated setting silently switched the site back to the posts index.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_configured_front_page_stays_selected() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // The page that will be configured, created first so it is the oldest.
    let front = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Welcome"),
            ("slug", "welcome"),
            ("excerpt", ""),
            ("body", "The front page."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ]))
        .send()
        .await;
    assert_eq!(front.status, 303);
    let front_id = front
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("front_page_id", front_id.as_str())]))
        .send()
        .await
        .assert_status(303);

    // Push it out of the newest-200 window.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO posts (post_type, title, slug, body, status, author_id, published_at) \
         SELECT 'page', 'Filler ' || n, 'filler-' || n, '', 'publish', 1, now() \
         FROM generate_series(1, 250) AS n",
    )
    .await
    .expect("insert filler pages");

    let screen = client
        .get("/admin/settings")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(
        screen.contains(&format!(r#"value="{front_id}" selected"#))
            || screen.contains(&format!(r#"selected value="{front_id}""#))
            || (screen.contains("Welcome") && screen.contains(&format!(r#"value="{front_id}""#))),
        "the configured front page must still be in the selector:\n{}",
        &screen[..screen.len().min(4000)]
    );
}

/// Trashing a page that still has live children is refused.
///
/// `page_ancestry` keeps putting a trashed parent's slug in its children's
/// permalinks while `resolve_page_path` refuses a trashed ancestor, so every
/// published child 404s at its own canonical URL and the sitemap keeps
/// advertising it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn trashing_a_page_with_live_children_is_refused() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let parent = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Docs"),
            ("slug", "docs"),
            ("excerpt", ""),
            ("body", "Parent."),
            ("status", "publish"),
            ("password", ""),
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

    let child = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Install"),
            ("slug", "install"),
            ("excerpt", ""),
            ("body", "Child."),
            ("status", "publish"),
            ("password", ""),
            ("parent_id", parent_id.as_str()),
        ]))
        .send()
        .await;
    assert_eq!(child.status, 303);
    let child_id = child
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    client
        .get("/docs/install")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Child.");

    // Trashing the parent is refused while the child is live.
    let refused = client
        .post(&format!("/admin/content/page/{parent_id}/status?to=trash"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());

    // The child is still reachable, so nothing was half-applied.
    client
        .get("/docs/install")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Child.");

    // Trash the child first, and the parent goes.
    client
        .post(&format!("/admin/content/page/{child_id}/status?to=trash"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/admin/content/page/{parent_id}/status?to=trash"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
}

/// Re-parenting is bounded by the deepest descendant, not by the moved page.
///
/// Checking only where the moved row would land let a subtree be dragged under
/// a parent deep enough to push its own children past `MAX_PAGE_DEPTH`:
/// `page_ancestry` then truncated those children's canonical paths while
/// `resolve_page_path` still walked down from a real root, so each of them
/// 404'd at the URL the site itself published.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn reparenting_is_bounded_by_the_deepest_descendant() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let page = async |title: &str, parent: Option<&str>| -> String {
        let mut fields = vec![
            ("title", title),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ];
        if let Some(parent) = parent {
            fields.push(("parent_id", parent));
        }
        let created = client
            .post("/admin/content/page")
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await;
        assert_eq!(created.status, 303, "creating {title}: {}", created.text());
        created
            .header("location")
            .expect("redirect")
            .rsplit('/')
            .next()
            .expect("id")
            .to_owned()
    };

    // A chain six deep. `P6` is the deepest legal parent for a *leaf*.
    let mut chain = Vec::new();
    for level in 1..=6 {
        let parent = chain.last().cloned();
        chain.push(page(&format!("P{level}"), parent.as_deref()).await);
    }

    // A separate subtree three levels tall: A > B > C.
    let a = page("A", None).await;
    let b = page("B", Some(&a)).await;
    let _c = page("C", Some(&b)).await;

    // Moving A under P6 puts C at nine ancestors. The old check asked only
    // where A itself would land — six — and allowed it.
    let refused = client
        .post(&format!("/admin/content/page/{a}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &a,
                &[
                    ("title", "A"),
                    ("slug", "a"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("parent_id", chain[5].as_str()),
                ],
            )
            .await,
        )
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "the subtree's own height has to count: {}",
        refused.text()
    );

    // A is still where it was, and still reachable.
    sign_out(&client);
    client
        .get("/a/b/c")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");

    // A leaf may still take that place — the bound is on the height that would
    // result, not on re-parenting.
    let leaf = page("Leaf", None).await;
    client
        .post(&format!("/admin/content/page/{leaf}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &leaf,
                &[
                    ("title", "Leaf"),
                    ("slug", "leaf"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("parent_id", chain[5].as_str()),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);
}

/// The hierarchical parent picker is bounded, and keeps the current parent.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_parent_picker_is_bounded_and_keeps_its_selection() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // 150 pages. `Page 001` is the most recently edited; `Page 150` is far
    // past the bound.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO posts (post_type, title, slug, excerpt, body, status, author_id,
                            password, comment_status, menu_order, updated_at)
         SELECT 'page',
                'Page ' || lpad(g::text, 3, '0'),
                'page-' || lpad(g::text, 3, '0'),
                '', 'Body.', 'publish', 1, '', 'closed', 0,
                NOW() - (g || ' minutes')::interval
         FROM generate_series(1, 150) AS g",
    )
    .await
    .expect("seed the pages");

    let editor = client
        .get("/admin/content/page/new")
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    let editor = editor.text();
    assert!(editor.contains("Page 001"), "recent pages are offered");
    assert!(
        !editor.contains("Page 150"),
        "the picker must not render every page of the type"
    );
    assert!(editor.contains("most recently edited"));

    // A child whose parent is older than the bound must still see it selected,
    // or saving the form unchanged moves the page to the top level and changes
    // its canonical URL.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO posts (post_type, title, slug, excerpt, body, status, author_id,
                            password, comment_status, menu_order, parent_id, updated_at)
         SELECT 'page', 'Child', 'child', '', 'Body.', 'publish', 1, '', 'closed', 0,
                (SELECT id FROM posts WHERE slug = 'page-150'), NOW()",
    )
    .await
    .expect("seed the child");

    let child_id: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("child"))
            .select({{crate_name}}::schema::posts::id)
            .first(&mut conn)
            .await
            .expect("the child page")
    };
    let editor = client
        .get(&format!("/admin/content/page/{child_id}"))
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    assert!(
        editor.text().contains("Page 150"),
        "a parent older than the bound must still be in the select"
    );
}

/// Two pages under different parents may share a slug.
///
/// `/about/team` and `/company/team` are different URLs, and
/// `resolve_page_path` has always disambiguated pages by `parent_id` — but a
/// global `(post_type, slug)` uniqueness, plus a bare-path index that covered
/// every page rather than only the top-level ones, renamed the second to
/// `team-2`. WordPress makes no such rename.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn pages_under_different_parents_may_share_a_slug() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let page = async |title: &str, slug: &str, parent: Option<&str>| -> String {
        let mut fields = vec![
            ("title", title),
            ("slug", slug),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ];
        if let Some(parent) = parent {
            fields.push(("parent_id", parent));
        }
        let created = client
            .post("/admin/content/page")
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await;
        assert_eq!(created.status, 303, "creating {title}: {}", created.text());
        created
            .header("location")
            .expect("redirect")
            .rsplit('/')
            .next()
            .expect("id")
            .to_owned()
    };

    let about = page("About", "about", None).await;
    let company = page("Company", "company", None).await;
    let first = page("Team", "team", Some(&about)).await;
    let second = page("Team", "team", Some(&company)).await;

    let slug_of = async |id: &str| -> String {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id.parse::<i64>().expect("id"))
            .select({{crate_name}}::schema::posts::slug)
            .first(&mut conn)
            .await
            .expect("the page")
    };
    assert_eq!(slug_of(&first).await, "team");
    assert_eq!(
        slug_of(&second).await,
        "team",
        "a sibling of a different parent is not a collision"
    );

    // Both resolve, at their own paths.
    sign_out(&client);
    client
        .get("/about/team")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");
    client
        .get("/company/team")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");

    // Siblings still collide — the scope narrowed, it did not disappear.
    let third = page("Team", "team", Some(&about)).await;
    assert_eq!(
        slug_of(&third).await,
        "team-2",
        "two children of the same parent would mint the same URL"
    );

    // And a top-level page still competes with posts for the bare path.
    create_post(&client, &cookie, "Careers", "Body.", "publish").await;
    let bare = page("Careers", "careers", None).await;
    assert_eq!(
        slug_of(&bare).await,
        "careers-2",
        "a top-level page and a post both mint /careers"
    );
}

/// A pathless child naming its parent by the legacy, bare `parent` field
/// must still nest correctly even when that parent itself carries an
/// explicit `path`.
///
/// `path: "a/b"` and a bare `parent: "b"` both mean the page slugged `b` —
/// but the file's own identity for `B` is `"a/b"`, not `"b"`. A lookup keyed
/// only on full identity misses it entirely.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_bare_parent_reference_resolves_a_path_carrying_entry() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 5,
        "site_title": "repro",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {"post_type": "page", "title": "A", "slug": "a", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": ""},
            {"post_type": "page", "title": "B", "slug": "b", "status": "publish",
             "author": "owner", "parent": "a", "comment_status": "open", "password": "",
             "path": "a/b"},
            {"post_type": "page", "title": "C", "slug": "c", "status": "publish",
             "author": "owner", "parent": "b", "comment_status": "open", "password": ""}
        ]
    })
    .to_string();

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("3 imported, 0 already present");

    sign_out(&client);
    client.get("/a/b/c").send().await.assert_ok();
    assert_eq!(
        client.get("/c").send().await.status,
        404,
        "C must nest under B's real path, not land at the top level"
    );
}

/// A new, genuinely top-level page must not be paired with an *unfinished*,
/// nested pre-upgrade row that happens to share its bare marker.
///
/// `pick_marker_candidate`'s "trust an unfinished candidate" fallback only
/// makes sense for a post that is itself nested: an unfinished row is
/// trusted because its own ancestry has not settled yet. A genuinely
/// top-level post can never need that excuse, so it must not be paired with
/// somebody else's unsettled nested row.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_new_top_level_page_is_not_paired_with_an_unfinished_nested_marker() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let first = serde_json::json!({
        "version": 2,
        "site_title": "repro",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {"post_type": "page", "title": "A", "slug": "a", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": ""},
            {"post_type": "page", "title": "Team", "slug": "team", "status": "publish",
             "author": "owner", "parent": "a", "comment_status": "open", "password": ""}
        ]
    })
    .to_string();

    import_export(&client, &cookie, first.as_str())
        .await
        .assert_ok()
        .assert_body_contains("2 imported, 0 already present");
    client.get("/a/team").send().await.assert_ok();

    // Downgrade the nested `Team` row to the old, pre-upgrade bare marker,
    // and strip its completion marker — as if that import had been
    // interrupted right after creating it.
    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        diesel::update(
            {{crate_name}}::schema::post_meta::table
                .filter(
                    {{crate_name}}::schema::post_meta::post_id.eq_any(
                        {{crate_name}}::schema::posts::table
                            .filter({{crate_name}}::schema::posts::slug.eq("team"))
                            .select({{crate_name}}::schema::posts::id),
                    ),
                )
                .filter({{crate_name}}::schema::post_meta::meta_key.eq({{crate_name}}::content::IMPORT_SOURCE_SLUG_KEY)),
        )
        .set({{crate_name}}::schema::post_meta::meta_value.eq("team"))
        .execute(&mut conn)
        .await
        .expect("rewrite the marker");
        diesel::delete(
            {{crate_name}}::schema::post_meta::table
                .filter(
                    {{crate_name}}::schema::post_meta::post_id.eq_any(
                        {{crate_name}}::schema::posts::table
                            .filter({{crate_name}}::schema::posts::slug.eq("team"))
                            .select({{crate_name}}::schema::posts::id),
                    ),
                )
                .filter({{crate_name}}::schema::post_meta::meta_key.eq({{crate_name}}::content::IMPORT_COMPLETED_KEY)),
        )
        .execute(&mut conn)
        .await
        .expect("strip the completion marker");
    }

    // A distinct, genuinely top-level page that only happens to share the
    // nested row's bare slug.
    let second = serde_json::json!({
        "version": 2,
        "site_title": "repro",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {"post_type": "page", "title": "Team", "slug": "team", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": ""}
        ]
    })
    .to_string();

    import_export(&client, &cookie, second.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported, 0 already present");

    sign_out(&client);
    client.get("/team").send().await.assert_ok();
    client.get("/a/team").send().await.assert_ok();
}

/// A single-segment parent reference derived from an explicit `path` prefix
/// names one specific post — not any post that happens to share that slug.
///
/// `path: "b/c"` gives a one-segment parent identity `b`, indistinguishable
/// by content alone from the legacy `parent: "b"` field. `FileGraph::find`
/// used to route every single-segment reference through the ambiguous,
/// slug-keyed index regardless of which field produced it, so a payload
/// naming both a top-level `b` and a nested `a/b` could resolve `c`'s parent
/// to whichever `b` was inserted first — not necessarily the one `path`
/// actually named.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_path_derived_single_segment_parent_resolves_by_full_identity() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let payload = serde_json::json!({
        "version": 5,
        "site_title": "repro",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {"post_type": "page", "title": "A", "slug": "a", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": "",
             "path": "a"},
            // Nested `b`, listed before the top-level one, so a slug-keyed
            // lookup that ignores which post actually declared `path: "b"`
            // would find this row first.
            {"post_type": "page", "title": "Nested B", "slug": "b", "status": "publish",
             "author": "owner", "parent": "a", "comment_status": "open", "password": "",
             "path": "a/b"},
            // Already occupies slug `c` under the nested `b`, so a
            // misresolved parent forces the real `C` below into a suffix.
            {"post_type": "page", "title": "Decoy C", "slug": "c", "status": "publish",
             "author": "owner", "parent": "b", "comment_status": "open", "password": "",
             "path": "a/b/c"},
            {"post_type": "page", "title": "Top B", "slug": "b", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": "",
             "path": "b"},
            {"post_type": "page", "title": "C", "slug": "c", "status": "publish",
             "author": "owner", "parent": "b", "comment_status": "open", "password": "",
             "path": "b/c"}
        ]
    })
    .to_string();

    import_export(&client, &cookie, payload.as_str())
        .await
        .assert_ok()
        .assert_body_contains("5 imported, 0 already present");

    sign_out(&client);
    client.get("/a/b/c").send().await.assert_ok();
    client.get("/b/c").send().await.assert_ok();
}

/// A new, genuinely top-level page must not be dropped merely because a
/// pre-upgrade site already has a completed, *nested* page whose old, bare
/// marker happens to equal that same slug.
///
/// `stable_identity` gives a top-level post's marker a leading slash
/// (`/team`), so it cannot be confused with an old, unprefixed marker
/// (`team`) left by a pathless post that was actually nested elsewhere.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_new_top_level_page_is_not_confused_with_a_pre_upgrade_nested_marker() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let first = serde_json::json!({
        "version": 2,
        "site_title": "repro",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {"post_type": "page", "title": "A", "slug": "a", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": ""},
            {"post_type": "page", "title": "Team", "slug": "team", "status": "publish",
             "author": "owner", "parent": "a", "comment_status": "open", "password": ""}
        ]
    })
    .to_string();
    import_export(&client, &cookie, first.as_str())
        .await
        .assert_ok()
        .assert_body_contains("2 imported, 0 already present");
    client.get("/a/team").send().await.assert_ok();

    // Rewrite `Team`'s marker to the old, pre-upgrade bare shape.
    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let team_id: i64 = {{crate_name}}::schema::posts::table
            .filter({{crate_name}}::schema::posts::slug.eq("team"))
            .select({{crate_name}}::schema::posts::id)
            .first(&mut conn)
            .await
            .expect("team");
        diesel::update(
            {{crate_name}}::schema::post_meta::table
                .filter({{crate_name}}::schema::post_meta::post_id.eq(team_id))
                .filter({{crate_name}}::schema::post_meta::meta_key.eq({{crate_name}}::content::IMPORT_SOURCE_SLUG_KEY)),
        )
        .set({{crate_name}}::schema::post_meta::meta_value.eq("team"))
        .execute(&mut conn)
        .await
        .expect("rewrite the marker");
    }

    // A separate, later import: a *different*, genuinely top-level `Team`.
    let second = serde_json::json!({
        "version": 2,
        "site_title": "repro",
        "exported_at": "2026-01-01T00:00:00Z",
        "terms": [],
        "posts": [
            {"post_type": "page", "title": "Team", "slug": "team", "status": "publish",
             "author": "owner", "parent": null, "comment_status": "open", "password": ""}
        ]
    })
    .to_string();
    import_export(&client, &cookie, second.as_str())
        .await
        .assert_ok()
        .assert_body_contains("1 imported, 0 already present");

    sign_out(&client);
    client.get("/a/team").send().await.assert_ok();
    client.get("/team").send().await.assert_ok();
}

/// A page's ancestry is either complete or absent, never truncated.
///
/// `.ok()` on an ancestor lookup turned a pool or database failure into "no
/// parent", so `/about/team` would be published as `/team` — a URL that 404s,
/// into listings, feeds and caches. That is now propagated, at this and seven
/// other call sites with the same shape.
///
/// The error path itself is not covered here, and I would rather say so than
/// imply it is: a failing `SELECT` cannot be induced through the HTTP surface,
/// and the change is `.ok().flatten()` becoming `?`. What this pins is the
/// distinction the fix has to preserve — a nested page keeps its full path, and
/// a page with genuinely no parent still resolves to `Ok(None)` and keeps its
/// bare one, rather than the two collapsing into each other.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_failed_ancestor_lookup_does_not_truncate_a_permalink() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let about = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "About"),
            ("slug", "about"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await;
    assert_eq!(about.status, 303, "body: {}", about.text());
    let about_id = about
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
            ("title", "Team"),
            ("slug", "team"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
            ("parent_id", about_id.as_str()),
        ]))
        .send()
        .await
        .assert_status(303);

    // The healthy path, so the failure below is the only variable.
    sign_out(&client);
    let listed: serde_json::Value = client
        .get("/api/v1/posts?post_type=page")
        .send()
        .await
        .assert_ok()
        .json();
    let urls: Vec<&str> = listed
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|post| post["url"].as_str())
        .collect();
    assert!(
        urls.contains(&"/about/team"),
        "the nested page is published at its full path: {urls:?}"
    );

    // A page with genuinely no parent is the `Ok(None)` case, which has to keep
    // behaving exactly as it did — the fix must not turn "no parent" into an
    // error any more than it left an error looking like "no parent".
    try_execute(
        TestDb::shared().await,
        "UPDATE posts SET parent_id = NULL WHERE slug = 'team'",
    )
    .await
    .expect("detach");
    let listed: serde_json::Value = client
        .get("/api/v1/posts?post_type=page")
        .send()
        .await
        .assert_ok()
        .json();
    let urls: Vec<&str> = listed
        .as_array()
        .expect("array")
        .iter()
        .filter_map(|post| post["url"].as_str())
        .collect();
    assert!(
        urls.contains(&"/team"),
        "a page with genuinely no parent is `Ok(None)` and keeps its bare path: {urls:?}"
    );
}

/// A page cannot come back out of the trash while an ancestor is still in it.
///
/// The trash guard was one-directional: trashing a parent is refused while it
/// has a live child, but restoring a child under a trashed parent was not. So
/// trash the child, trash the parent, restore the child — and the child is a
/// live draft whose canonical URL contains a trashed ancestor, which
/// `resolve_page_path` refuses. Listings and the sitemap then advertise a URL
/// that always 404s: the same orphaned permalink, reached from the other side.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_page_cannot_leave_the_trash_under_a_trashed_ancestor() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let page = async |title: &str, parent: &str| -> String {
        let mut fields = vec![
            ("title", title),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
        ];
        if !parent.is_empty() {
            fields.push(("parent_id", parent));
        }
        let response = client
            .post("/admin/content/page")
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await;
        assert_eq!(response.status, 303, "create: {}", response.text());
        response
            .header("location")
            .expect("redirect")
            .rsplit('/')
            .next()
            .expect("id")
            .to_owned()
    };
    let parent_id = page("Company", "").await;
    let child_id = page("Team", &parent_id).await;

    let trash = async |id: &str| {
        client
            .post(&format!("/admin/content/page/{id}/status?to=trash"))
            .header("cookie", &cookie)
            .send()
            .await
    };
    // The child first — trashing the parent while the child is live is already
    // refused, which is the guard this one is the inverse of.
    trash(&child_id).await.assert_status(303);
    trash(&parent_id).await.assert_status(303);

    // Bringing the child back now would leave it live under a trashed ancestor.
    let restored = client
        .post(&format!("/admin/content/page/{child_id}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_ne!(
        restored.status, 303,
        "restoring under a trashed ancestor must be refused, not redirected"
    );
    assert!(
        restored.text().contains("Company"),
        "and must name the ancestor to restore first:\n{}",
        restored.text()
    );

    // The order that works: the ancestor first, then the child.
    client
        .post(&format!("/admin/content/page/{parent_id}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/admin/content/page/{child_id}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
}

/// The page-hierarchy lock is taken before any post row lock.
///
/// Every create and re-parent takes the hierarchy lock and then key-shares the
/// parent row through the foreign key. Trashing did the reverse — the post row
/// `FOR UPDATE` first, the hierarchy lock only once the guard was reached — so
/// a create beneath a parent that another request was trashing left each
/// holding what the other waited for, and PostgreSQL aborted one of them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_hierarchy_lock_comes_before_any_post_row_lock() {
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Doomed", "Body.", "publish").await;

    // Another session holding the hierarchy lock, which is what a concurrent
    // create beneath a parent holds while it waits for that parent's row.
    let mut holder = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("BEGIN")
        .execute(&mut holder)
        .await
        .expect("begin");
    diesel::sql_query(format!(
        "SELECT pg_advisory_xact_lock({})",
        {{crate_name}}::content::PAGE_HIERARCHY_LOCK_KEY
    ))
    .execute(&mut holder)
    .await
    .expect("hold the hierarchy");

    let trash = tokio::spawn(async move {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::transition_status(&mut conn, post_id, "trash", None, None).await
    });

    let blocked_pid = wait_for_a_blocked_backend().await;

    // `SELECT ... FOR UPDATE` on `posts` takes a `RowShareLock` on the table and
    // keeps it for the transaction. Holding one while waiting for the hierarchy
    // lock is the inverted order — the half of the cycle a create closes.
    let held = granted_locks(blocked_pid, "posts", "RowShareLock").await;
    assert_eq!(
        held, 0,
        "the trash must reach the hierarchy lock before it locks the post row"
    );

    diesel::sql_query("COMMIT")
        .execute(&mut holder)
        .await
        .expect("commit");
    trash.await.expect("the task").expect("the trash succeeds");
}

/// A refused parent is a skipped link; a failed check is a failed import.
///
/// `set_post_parent` used to treat *any* `validate_parent` error as an
/// expected refusal and return `Ok(false)` — so an operational failure (a
/// query error, a timeout) read as a deliberate orphaning, and the import
/// marked the page complete at the top level instead of failing and staying
/// resumable. Refusals still return `Ok(false)`; the failure half of the
/// distinction is pinned without a database by
/// `content::parent_check_tests`.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn set_post_parent_distinguishes_refusal_from_failure() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let parent = create_page(&client, &cookie, "Parent").await;
    let child = create_page(&client, &cookie, "Child").await;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");

    // A good link applies.
    assert!(
        {{crate_name}}::content::set_post_parent(&mut conn, child, parent)
            .await
            .expect("a valid link applies"),
        "the link must be applied"
    );

    // A cycle is an expected refusal: Ok(false), not an error.
    assert!(
        !{{crate_name}}::content::set_post_parent(&mut conn, parent, child)
            .await
            .expect("a refusal is not an error"),
        "a cycle must decline the link, not fail the import"
    );

    // A parent that does not exist is an expected refusal too.
    assert!(
        !{{crate_name}}::content::set_post_parent(&mut conn, child, 999_999_999)
            .await
            .expect("a refusal is not an error"),
        "a missing parent must decline the link, not fail the import"
    );
}
