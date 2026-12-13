//! Full-flow tests (need Docker): comments, replies and moderation.

use crate::support::*;

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_guest_comment_is_held_for_moderation_until_approved() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Discuss", "Body.", "publish").await;

    // A signed-out visitor comments. Moderation is on by default, so it is held.
    sign_out(&client);
    let posted = client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[
            ("body", "First!"),
            ("author_name", "Guest"),
            ("author_email", "guest@example.com"),
        ]))
        .send()
        .await;
    assert_eq!(posted.status, 303);

    // It is not on the page yet…
    sign_out(&client);
    let page = client.get("/discuss").send().await;
    page.assert_ok();
    assert!(
        !page.text().contains("First!"),
        "an unapproved comment must not be published"
    );

    // …and the API does not serve it either. A moderation queue that the API
    // walks straight past is not a moderation queue.
    let api: serde_json::Value = client
        .get(&format!("/api/v1/posts/{post_id}/comments"))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(api.as_array().map(Vec::len), Some(0));

    // Approve it from the queue.
    let queue = client
        .get("/admin/comments?status=pending")
        .header("cookie", &cookie)
        .send()
        .await;
    queue.assert_ok().assert_body_contains("First!");

    let approved = client
        .post("/admin/comments/1/status?to=approved")
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(approved.status, 303);

    // Now it renders, and the post's approved-comment counter moved with it.
    client
        .get("/discuss")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("First!")
        .assert_body_contains("1 comment");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn approving_and_unapproving_keeps_the_comment_counter_exact() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Counted", "Body.", "publish").await;

    sign_out(&client);
    for n in 0..3 {
        let body = format!("Comment {n}");
        client
            .post(&format!("/comments/{post_id}"))
            .form(&form(&[
                ("body", &body),
                ("author_name", "Guest"),
                ("author_email", "guest@example.com"),
            ]))
            .send()
            .await;
    }
    for id in 1..=3 {
        client
            .post(&format!("/admin/comments/{id}/status?to=approved"))
            .header("cookie", &cookie)
            .send()
            .await;
    }
    client
        .get("/counted")
        .send()
        .await
        .assert_body_contains("3 comments");

    // Unapproving decrements; a repeated unapprove is a no-op rather than a
    // second decrement — the counter is derived from the before/after pair, not
    // from the action name.
    for _ in 0..2 {
        client
            .post("/admin/comments/1/status?to=spam")
            .header("cookie", &cookie)
            .send()
            .await;
    }
    client
        .get("/counted")
        .send()
        .await
        .assert_body_contains("2 comments");
}

/// Password protection has to hold on every surface, not just the page body.
///
/// The derived excerpt was the leak: with a blank excerpt, `display_excerpt()`
/// took the first 55 words straight from the body — and the blog index, the
/// REST API and the syndication feeds all call it. The comment thread was the
/// other one: the front end hides it until the session unlocks the post, but
/// the API served it to anyone.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_protected_post_withholds_its_excerpt_and_comments_everywhere() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let resp = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Sealed"),
            ("slug", ""),
            // Deliberately blank, which is what makes the excerpt derived.
            ("excerpt", ""),
            (
                "body",
                "THE-SECRET-SENTENCE should never appear in a listing.",
            ),
            ("status", "publish"),
            ("password", "letmein"),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    assert_eq!(resp.status, 303);
    let post_id: i64 = resp
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .parse()
        .expect("numeric id");

    // A comment exists and is approved, so only the protection can hide it.
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "VISIBLE-ONLY-WHEN-UNLOCKED")]))
        .send()
        .await;

    sign_out(&client);

    for (label, path) in [
        ("home", "/"),
        ("atom feed", "/feed"),
        ("rss feed", "/feed/rss"),
        ("api list", "/api/v1/posts"),
        ("single page", "/sealed"),
    ] {
        let body = client.get(path).send().await.text();
        assert!(
            !body.contains("THE-SECRET-SENTENCE"),
            "{label} leaked the protected body: {path}"
        );
        assert!(
            !body.contains("VISIBLE-ONLY-WHEN-UNLOCKED"),
            "{label} leaked a protected post's comments: {path}"
        );
    }

    // The comments endpoint refuses outright rather than returning an empty
    // list, so it does not confirm the thread exists either.
    assert_eq!(
        client
            .get(&format!("/api/v1/posts/{post_id}/comments"))
            .send()
            .await
            .status,
        404
    );
}

/// Commenting is gated by the same rules as reading.
///
/// The read side was covered; the *write* side was not, which is how a fix for
/// this was twice reported as landed while the tree was unchanged. A signed-in
/// caller's comment is approved immediately, so accepting one on locked content
/// puts visible discussion under a post whose thread the front end withholds.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_protected_post_refuses_comments_until_unlocked() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let resp = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Sealed Thread"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", "letmein"),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    assert_eq!(resp.status, 303);
    let post_id: i64 = resp
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .parse()
        .expect("numeric id");

    // Signed in, but the session has not unlocked the post. This is the sharp
    // case: a signed-in comment is stored `approved`.
    let refused = client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "SHOULD-NOT-BE-STORED")]))
        .send()
        .await;
    assert_eq!(
        refused.status, 403,
        "a comment on a locked post must be refused, not stored approved"
    );

    // Unlock, then the same submission is accepted.
    client
        .post(&format!("/unlock/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("password", "letmein")]))
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "ALLOWED-AFTER-UNLOCK")]))
        .send()
        .await
        .assert_status(303);

    // Nothing from the refused attempt reached the database.
    let comments: serde_json::Value = client
        .get(&format!("/api/v1/posts/{post_id}/comments"))
        .send()
        .await
        .json();
    let rendered = comments.to_string();
    assert!(
        !rendered.contains("SHOULD-NOT-BE-STORED"),
        "the refused comment must not have been persisted: {rendered}"
    );
}

/// Public read endpoints are bounded by the request, not by the corpus.
///
/// `/api/v1/terms` returned every row of a taxonomy and the comment endpoint
/// returned a post's whole thread, both unauthenticated and both with a cost
/// that grew without limit as the site did.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_public_api_paginates_terms_and_comments() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for name in ["Alpha", "Bravo", "Charlie", "Delta", "Echo"] {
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

    sign_out(&client);
    let page_one: serde_json::Value = client
        .get("/api/v1/terms?per_page=2")
        .send()
        .await
        .assert_ok()
        .json();
    let page_one = page_one.as_array().expect("array");
    assert_eq!(page_one.len(), 2, "per_page must be applied in SQL");

    let page_two: serde_json::Value = client
        .get("/api/v1/terms?per_page=2&page=2")
        .send()
        .await
        .assert_ok()
        .json();
    let page_two = page_two.as_array().expect("array");
    assert_eq!(page_two.len(), 2);
    assert_ne!(
        page_one[0]["id"], page_two[0]["id"],
        "the second page must not repeat the first"
    );

    // An absurd page size is clamped rather than honoured.
    let clamped: serde_json::Value = client
        .get("/api/v1/terms?per_page=100000")
        .send()
        .await
        .assert_ok()
        .json();
    assert!(clamped.as_array().expect("array").len() <= 100);
}

/// `supports_comments: false` on a registered type is a refusal, not a hint.
///
/// The gate asked the row's `comment_status` and the type's `public` flag but
/// never the type's `supports_comments`. A `page` registers it false and the
/// editor offers no checkbox — but a direct request that sets the column, or an
/// import carrying it, produced a page that accepted comments. A signed-in
/// submission is approved immediately, so the thread then rendered on a type
/// that had explicitly disabled it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_type_that_disables_comments_refuses_them_however_the_row_is_set() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let created = client
        .post("/admin/content/page")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Contact"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Reach us here."),
            ("status", "publish"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    assert_eq!(created.status, 303);
    let page_id = created
        .header("location")
        .expect("redirect")
        .rsplit('/')
        .next()
        .expect("id")
        .to_owned();

    // Whatever the editor did with the checkbox, force the column open — this
    // is the import/crafted-request shape the gate has to survive.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET comment_status = 'open' WHERE id = {page_id}"),
    )
    .await
    .expect("force comment_status");

    // Signed in, so the submission would be approved on the spot if accepted.
    let refused = client
        .post(&format!("/comments/{page_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "COMMENT-ON-A-PAGE")]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        403,
        "a page must refuse comments: {}",
        refused.text()
    );

    let page = client.get("/contact").send().await;
    page.assert_ok();
    assert!(
        !page.text().contains("COMMENT-ON-A-PAGE"),
        "nothing may have been stored"
    );
    assert!(
        !page.text().contains("Post comment"),
        "and the form must not be offered: {}",
        page.text()
    );
}

/// Deleting a comment takes its replies with it, and the counter has to know.
///
/// `comments.parent_id` cascades, so deleting an approved parent removes every
/// approved descendant — while the handler decremented by one. The post then
/// advertised comments that no longer existed, permanently.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn deleting_a_comment_recounts_the_replies_it_cascades_away() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Threaded", "Body.", "publish").await;

    // Signed in, so all three land approved immediately.
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Parent comment")]))
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Reply one"), ("reply_to", "1")]))
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Unrelated comment")]))
        .send()
        .await
        .assert_status(303);

    client
        .get("/threaded")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("3 comments");

    // Delete the parent; the reply goes with it through the cascade.
    client
        .post("/admin/comments/1/delete")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    let page = client.get("/threaded").send().await;
    page.assert_ok().assert_body_contains("1 comment");
    assert!(
        !page.text().contains("Reply one"),
        "the cascaded reply must be gone"
    );
    assert!(
        page.text().contains("Unrelated comment"),
        "and the untouched comment must remain"
    );
}

/// The public comment endpoint is bounded per address.
///
/// Unauthenticated, guest comments on by default, a reusable CSRF token and no
/// global limiter: without a per-route bound, a request loop writes a database
/// row per request and buries the moderation queue.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn guest_comment_submissions_are_throttled() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Flooded", "Body.", "publish").await;

    sign_out(&client);
    let mut throttled = false;
    for i in 0..25 {
        let resp = client
            .post(&format!("/comments/{post_id}"))
            .header("X-Forwarded-For", "198.51.100.23")
            .form(&form(&[
                ("body", &format!("flood {i}")),
                ("author_name", "Guest"),
                ("author_email", "guest@example.com"),
            ]))
            .send()
            .await;
        if resp.status == 429 {
            throttled = true;
            break;
        }
    }
    assert!(
        throttled,
        "the comment endpoint must stop accepting after its per-minute bound"
    );
}

/// Un-approving a comment takes its approved replies with it.
///
/// `assemble_thread` builds from the roots down, so a reply whose parent is no
/// longer approved can never be rendered — while it stayed `approved` and
/// stayed in `comment_count`. The post advertised comments no reader could see.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn unapproving_a_parent_hides_and_uncounts_its_replies() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Moderated", "Body.", "publish").await;

    for (body, reply_to) in [
        ("Parent comment", ""),
        ("Reply under parent", "1"),
        ("Unrelated comment", ""),
    ] {
        let mut fields = vec![("body", body)];
        if !reply_to.is_empty() {
            fields.push(("reply_to", reply_to));
        }
        client
            .post(&format!("/comments/{post_id}"))
            .header("cookie", &cookie)
            .form(&form(&fields))
            .send()
            .await
            .assert_status(303);
    }

    client
        .get("/moderated")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("3 comments");

    // Spam the parent.
    client
        .post("/admin/comments/1/status?to=spam")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    let page = client.get("/moderated").send().await;
    page.assert_ok().assert_body_contains("1 comment");
    assert!(
        !page.text().contains("Reply under parent"),
        "the orphaned reply must not render"
    );
    assert!(
        page.text().contains("Unrelated comment"),
        "an unrelated comment is untouched"
    );

    // The API agrees — it is the same approved-status query.
    let api: serde_json::Value = client
        .get(&format!("/api/v1/posts/{post_id}/comments"))
        .send()
        .await
        .assert_ok()
        .json();
    assert_eq!(api.as_array().map(Vec::len), Some(1));
}

/// A reader can actually reply, without a hand-written POST.
///
/// The thread rendered no per-comment control and the single top-level form
/// never supplied `reply_to`, so the threading the schema, the depth cap and
/// the renderer all support was unreachable from a browser.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_thread_offers_a_reply_control_that_works() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Conversation", "Body.", "publish").await;

    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "The first comment")]))
        .send()
        .await
        .assert_status(303);

    let page = client
        .get("/conversation")
        .header("cookie", &cookie)
        .send()
        .await;
    let html = page.assert_ok().text();
    assert!(
        html.contains(r#"name="reply_to""#),
        "the thread must render a control that supplies reply_to:\n{html}"
    );
    assert!(
        html.contains(r#"value="1""#),
        "and it must name the comment it replies to"
    );

    // The control posts to the same endpoint, and the reply nests.
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "A threaded reply"), ("reply_to", "1")]))
        .send()
        .await
        .assert_status(303);
    client
        .get("/conversation")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("A threaded reply")
        .assert_body_contains("aria-level=\"2\"");
}

/// A reply to a comment that is no longer approved is refused.
///
/// A form rendered before the parent was moderated still posts. A signed-in
/// reply then lands `approved` and bumps `comment_count`, but the thread query
/// omits its parent — so it can never render and the count drifts up by a
/// comment nobody can see.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_reply_to_a_hidden_parent_is_refused() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Stale Form", "Body.", "publish").await;

    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Parent comment")]))
        .send()
        .await
        .assert_status(303);

    client
        .post("/admin/comments/1/status?to=spam")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    let refused = client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Late reply"), ("reply_to", "1")]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "a reply to a hidden parent must be refused: {}",
        refused.text()
    );

    let page = client.get("/stale-form").send().await;
    page.assert_ok();
    assert!(
        !page.text().contains("Late reply"),
        "and nothing may have been stored"
    );
    assert!(
        page.text().contains("No comments yet"),
        "the count must not have drifted: {}",
        page.text()
    );
}

/// Re-approving an already-approved comment fires nothing a second time.
///
/// `moderate_comment` returns the unchanged row for an idempotent request, but
/// the handler checked only the resulting status — so a retry or double-click
/// dispatched `CommentApproved` again and plugins enqueued duplicate work.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn re_approving_a_comment_is_idempotent() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Discussed", "Body.", "publish").await;

    sign_out(&client);
    client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[
            ("body", "Held for review"),
            ("author_name", "Guest"),
            ("author_email", "guest@example.com"),
        ]))
        .send()
        .await
        .assert_status(303);

    // Approve it three times; the counter must not drift.
    for _ in 0..3 {
        client
            .post("/admin/comments/1/status?to=approved")
            .header("cookie", &cookie)
            .send()
            .await
            .assert_status(303);
    }

    sign_out(&client);
    client
        .get("/discussed")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("1 comment")
        .assert_body_contains("Held for review");
}

/// The moderation queue is bounded and paginated.
///
/// It loaded every row of the selected status, sorted in memory, and looked the
/// post up once per comment — so the screen needed to clear a spam flood was
/// the first one to stop working under it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_moderation_queue_paginates() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Busy", "Body.", "publish").await;

    // Sixty pending guest comments, written directly — the point is the queue's
    // shape, not the submission path, and the throttle would bound the rate.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, author_name, body, status, created_at) \
             SELECT {post_id}, 'Guest', 'pending ' || n, 'pending', now() - (n || ' minutes')::interval \
             FROM generate_series(1, 60) AS n"
        ),
    )
    .await
    .expect("seed the queue");

    let first = client
        .get("/admin/comments?status=pending")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    // Newest first, bounded at 50: `pending 1` is the newest, `pending 60` the
    // oldest and off this page.
    assert!(
        first.contains("pending 1<"),
        "the newest comment is on page one"
    );
    assert!(
        !first.contains("pending 60<"),
        "the oldest must not be on page one — the queue is unbounded:\n{}",
        &first[..first.len().min(2000)]
    );

    let second = client
        .get("/admin/comments?status=pending&page=2")
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    assert!(second.contains("pending 60<"), "the rest is on page two");
    assert!(!second.contains("pending 1<"), "pages must not overlap");

    // The post title still shows, so the batched lookup replaced the per-row
    // one rather than dropping it.
    assert!(
        first.contains("Busy"),
        "the queue names the post being discussed"
    );
}

/// A comment cannot land on a post whose comments were just closed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn create_comment_rechecks_the_post_under_its_lock() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Closing", "Body.", "publish").await;

    // Close comments behind the handler's back, the way a concurrent edit
    // would — then the insert must refuse regardless of what a caller checked.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET comment_status = 'closed' WHERE id = {post_id}"),
    )
    .await
    .expect("close comments");

    let refused = {{crate_name}}::content::create_comment(
        &mut TestDb::shared().await.pool().get().await.expect("conn"),
        {{crate_name}}::models::NewComment {
            post_id,
            parent_id: None,
            author_id: None,
            author_name: "Guest".to_owned(),
            author_email: "guest@example.com".to_owned(),
            author_url: String::new(),
            author_ip: String::new(),
            body: "Late comment".to_owned(),
            status: "approved".to_owned(),
        },
        "",
    )
    .await;
    assert!(
        refused.is_err(),
        "the insert must re-read the post rather than trusting the caller"
    );

    let page = client.get("/closing").send().await;
    page.assert_ok();
    assert!(!page.text().contains("Late comment"));
}

/// A crafted comment submission is validated on the server.
///
/// The form declares `required` and `maxlength`; a POST that never went through
/// a browser declares nothing. `create_comment` inserts through direct Diesel —
/// it has to, so the row and the counter move together — which means it never
/// runs `CommentHooks::before_create`, and for a while it did not run
/// `validate_comment` either. A signed-in commenter's empty body would have
/// been stored *approved*.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_crafted_comment_submission_is_validated_server_side() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Rules", "Body.", "publish").await;

    // Signed in, so the comment would land `approved` and be immediately
    // public — the case where skipping validation costs the most.
    let empty = client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "   ")]))
        .send()
        .await;
    assert_ne!(
        empty.status,
        303,
        "an empty comment body must be refused: {}",
        empty.text()
    );

    // A guest with no name is unattributable.
    sign_out(&client);
    let nameless = client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[("body", "Anonymous"), ("author_name", "  ")]))
        .send()
        .await;
    assert_ne!(
        nameless.status,
        303,
        "a guest comment with no name must be refused: {}",
        nameless.text()
    );

    // And the declared 10,000-byte cap is the cap, not the global request-body
    // limit.
    let huge = "x".repeat(10_001);
    let oversized = client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[
            ("body", huge.as_str()),
            ("author_name", "Guest"),
            ("author_email", "guest@example.com"),
        ]))
        .send()
        .await;
    assert_ne!(
        oversized.status, 303,
        "a body past the declared cap must be refused"
    );

    // None of the three reached the queue.
    let queue = client
        .get("/admin/comments?status=approved")
        .header("cookie", &cookie)
        .send()
        .await;
    queue.assert_ok();
    assert!(
        !queue.text().contains("Anonymous"),
        "no rejected submission may have been stored"
    );
}

/// A reply cannot be approved while an ancestor is hidden.
///
/// Hiding a parent cascades over its *approved* descendants, but a reply that
/// was already pending when its parent was spammed stays pending — and this is
/// where a moderator would then approve it. `assemble_thread` builds from the
/// roots down, so that reply can never be attached, while
/// `recount_post_comments` counts it: the post advertises a comment no reader
/// can reach.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_reply_cannot_be_approved_under_a_hidden_ancestor() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Thread", "Body.", "publish").await;

    // A signed-in comment lands approved; a guest reply is held for moderation.
    client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Root comment.")]))
        .send()
        .await
        .assert_status(303);
    let root_id: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::comments::table
            .filter({{crate_name}}::schema::comments::body.eq("Root comment."))
            .select({{crate_name}}::schema::comments::id)
            .first(&mut conn)
            .await
            .expect("the root comment")
    };

    sign_out(&client);
    client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[
            ("body", "Pending reply."),
            ("author_name", "Guest"),
            ("author_email", "guest@example.com"),
            ("reply_to", root_id.to_string().as_str()),
        ]))
        .send()
        .await
        .assert_status(303);
    let reply_id: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::comments::table
            .filter({{crate_name}}::schema::comments::body.eq("Pending reply."))
            .select({{crate_name}}::schema::comments::id)
            .first(&mut conn)
            .await
            .expect("the reply")
    };

    // Spam the root. The reply was already pending, so the cascade leaves it.
    client
        .post(&format!("/admin/comments/{root_id}/status?to=spam"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    let refused = client
        .post(&format!("/admin/comments/{reply_id}/status?to=approved"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "approving under a hidden ancestor must be refused: {}",
        refused.text()
    );

    // Nothing was counted, and nothing is claimed on the page.
    let count: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(post_id)
            .select({{crate_name}}::schema::posts::comment_count)
            .first(&mut conn)
            .await
            .expect("the post")
    };
    assert_eq!(count, 0, "a comment nobody can see must not be counted");

    // Restore the root, and the reply can be approved — the rule is an
    // ordering constraint, not a dead end.
    client
        .post(&format!("/admin/comments/{root_id}/status?to=approved"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/admin/comments/{reply_id}/status?to=approved"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
    sign_out(&client);
    client
        .get("/thread")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Pending reply.");
}

/// A locked post shows no thread, and does no work building one.
///
/// The thread used to be rendered and then discarded for a password-protected
/// post, so a deliberately locked public URL handed every anonymous request the
/// most expensive path on the page — a count, up to two hundred comment rows,
/// their authors and the whole tree.
///
/// The saved work is not observable here: the markup was discarded, so the
/// response was already correct and this test passes with the gate removed. It
/// is a correctness guard on the *output* half — that a locked page leaks
/// neither the comments nor their scaffolding, and that unlocking restores
/// both. The cost half is visible only in the diff.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_locked_post_renders_no_comment_thread() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Secret"),
            ("slug", "secret"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", "hunter2"),
            ("comment_status", "open"),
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

    // A comment already on it, so there is a thread to leak. The comment
    // endpoint requires the password too, so unlock first — which is also what
    // makes the sign-out below a real transition back to locked.
    client
        .post(&format!("/unlock/{id}"))
        .header("cookie", &cookie)
        .form(&form(&[("password", "hunter2")]))
        .send()
        .await
        .assert_status(303);
    client
        .post(&format!("/comments/{id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "Insider knowledge.")]))
        .send()
        .await
        .assert_status(303);

    // Locked: the page asks for the password and says nothing about comments.
    sign_out(&client);
    let locked = client.get("/secret").send().await;
    locked.assert_ok();
    let locked = locked.text();
    assert!(
        !locked.contains("Insider knowledge."),
        "a locked post must not render its thread"
    );
    assert!(
        !locked.contains("comments-heading"),
        "and must not render the thread scaffolding either — the work is what \
         this is about, not just the text:\n{locked}"
    );

    // Unlocked, it is all there.
    client
        .post(&format!("/unlock/{id}"))
        .form(&form(&[("password", "hunter2")]))
        .send()
        .await
        .assert_status(303);
    client
        .get("/secret")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Insider knowledge.");
}

/// A thread by many distinct accounts still renders every name.
///
/// The commenter lookup moved from one query per distinct account to a single
/// `WHERE id IN (…)`. That is a cost change rather than a behaviour change and
/// the cost is not observable through the endpoint, so this is a correctness
/// guard: what a batched fetch can quietly lose is a name, or the distinction
/// between a registered commenter's current public name and the name a guest
/// gave at the time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_thread_by_many_accounts_renders_every_name() {
    let client = db_client().await;
    let owner = register(&client, "owner").await;
    let post_id = create_post(&client, &owner, "Busy", "Body.", "publish").await;

    // Three registered commenters, each with a display name that differs from
    // their username — so a lookup that silently missed would show the wrong
    // thing rather than nothing.
    for n in 1..=3 {
        sign_out(&client);
        let cookie = register(&client, &format!("commenter{n}")).await;
        client
            .post(&format!("/admin/users/{}", n + 1))
            .header("cookie", &owner)
            .form(&form(&[
                ("role", "subscriber"),
                ("email", &format!("commenter{n}@example.com")),
                ("display_name", &format!("Person {n}")),
                ("bio", ""),
                ("website", ""),
            ]))
            .send()
            .await
            .assert_status(303);
        client
            .post(&format!("/comments/{post_id}"))
            .header("cookie", &cookie)
            .form(&form(&[("body", &format!("Comment {n}."))]))
            .send()
            .await
            .assert_status(303);
    }

    // And one guest, who renders under the name they gave rather than an
    // account's.
    sign_out(&client);
    client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[
            ("body", "Passing through."),
            ("author_name", "Visitor"),
            ("author_email", "visitor@example.com"),
        ]))
        .send()
        .await
        .assert_status(303);
    client
        .post("/admin/comments/4/status?to=approved")
        .header("cookie", &owner)
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let page = client.get("/busy").send().await;
    page.assert_ok();
    let page = page.text();
    for n in 1..=3 {
        assert!(
            page.contains(&format!("Person {n}")),
            "every registered commenter renders under their current public name:\n{page}"
        );
    }
    assert!(
        page.contains("Visitor"),
        "and a guest under the name they gave"
    );
}

/// A comment is refused when the post's password moved under the lock.
///
/// The locked re-read checked status, type and `comment_status` — everything
/// about "may this person see it" except the password. An editor protecting a
/// post between the handler's unlock check and this transaction would otherwise
/// have a signed-in submission land approved on content the commenter never
/// unlocked.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_comment_is_refused_when_the_password_moved_under_the_lock() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Open Then Shut", "Body.", "publish").await;

    // Protect it behind the handler's back, the way a concurrent edit would.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET password = 'hunter2' WHERE id = {post_id}"),
    )
    .await
    .expect("protect the post");

    // The handler observed no password; the locked read sees one.
    let refused = {{crate_name}}::content::create_comment(
        &mut TestDb::shared().await.pool().get().await.expect("conn"),
        {{crate_name}}::models::NewComment {
            post_id,
            parent_id: None,
            author_id: None,
            author_name: "Guest".to_owned(),
            author_email: "guest@example.com".to_owned(),
            author_url: String::new(),
            author_ip: String::new(),
            body: "Slipped through".to_owned(),
            status: "approved".to_owned(),
        },
        "",
    )
    .await;
    assert!(
        refused.is_err(),
        "the insert must re-check the password, not only the status"
    );

    // With the password the handler actually observed, it is accepted — the
    // check is on the gate having *moved*, not on protection as such.
    {{crate_name}}::content::create_comment(
        &mut TestDb::shared().await.pool().get().await.expect("conn"),
        {{crate_name}}::models::NewComment {
            post_id,
            parent_id: None,
            author_id: None,
            author_name: "Guest".to_owned(),
            author_email: "guest@example.com".to_owned(),
            author_url: String::new(),
            author_ip: String::new(),
            body: "Unlocked properly".to_owned(),
            status: "approved".to_owned(),
        },
        "hunter2",
    )
    .await
    .expect("an unlocked commenter may still comment");
}

/// A comment the page cannot render is refused rather than anchored.
///
/// A page is capped at `MAX_THREAD_COMMENTS`, so on a thread past the cap a new
/// reply can belong to a page with no room left for it. Redirecting to
/// `#comment-<id>` for a comment that is not on the page it lands on is a
/// broken promise, and accepting it counts a comment no reader can reach; the
/// write path refuses it with a 422.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_comment_the_page_cannot_render_is_not_anchored() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Overfull", "Body.", "publish").await;

    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             VALUES ({post_id}, NULL, 1, 'Owner', 'owner@example.com', '', '',
                     'The root', 'approved', NOW())"
        ),
    )
    .await
    .expect("seed the root");
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             SELECT {post_id}, (SELECT id FROM comments WHERE body = 'The root'),
                    1, 'Owner', 'owner@example.com', '', '',
                    'Reply ' || lpad(g::text, 5, '0'), 'approved',
                    NOW() - ((2000 - g) || ' seconds')::interval
             FROM generate_series(1, 1500) AS g"
        ),
    )
    .await
    .expect("seed the replies");

    // A signed-in reply is approved immediately, and it is the newest comment
    // on a page that is already full — so it is exactly what truncation drops,
    // which takes the oldest rows first.
    let root_id: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::comments::table
            .filter({{crate_name}}::schema::comments::body.eq("The root"))
            .select({{crate_name}}::schema::comments::id)
            .first(&mut conn)
            .await
            .expect("the root")
    };
    let posted = client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("body", "One reply too many"),
            ("reply_to", &root_id.to_string()),
        ]))
        .send()
        .await;
    // Accepting it would count a comment no reader can reach, and redirect to
    // an anchor the page does not render. The write path refuses instead, so
    // there is no such comment to promise an anchor for.
    posted
        .assert_status(422)
        .assert_body_contains("This conversation has reached its display limit");
}

/// A comment URL survives the one permalink structure that is already a query.
///
/// `Plain` renders `/?p=123`, so appending `?comments=2` produced
/// `/?p=123?comments=2` — one parameter named `p` whose value is
/// `123?comments=2`, which does not parse as the `i64` the handler declares. On
/// that structure every pager link and the post-a-comment redirect landed on a
/// page that could not find the post.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn comment_urls_survive_the_plain_permalink_structure() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Plain Thread", "Body.", "publish").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("permalink_structure", "plain")]))
        .send()
        .await
        .assert_status(303);

    // More than one page of roots, so a pager renders at all.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             SELECT {post_id}, NULL, 1, 'Owner', 'owner@example.com', '', '',
                    'Plain ' || lpad(g::text, 3, '0'), 'approved',
                    NOW() - ((100 - g) || ' minutes')::interval
             FROM generate_series(1, 60) AS g"
        ),
    )
    .await
    .expect("seed the roots");

    let first = client.get(&format!("/?p={post_id}")).send().await;
    let html = first.assert_ok().text();
    // maud escapes the ampersand for HTML; the browser sends `&`.
    assert!(
        html.contains(&format!("/?p={post_id}&amp;comments=2")),
        "the pager must extend the existing query, not start a second one:\n{html}"
    );

    // And the URL it minted actually resolves to page two of this post.
    let second = client
        .get(&format!("/?p={post_id}&comments=2"))
        .send()
        .await;
    second
        .assert_ok()
        .assert_body_contains("Plain 060")
        .assert_body_contains("Page 2 of 2");

    // The redirect the comment form issues is built the same way, and the held
    // banner it promises is rendered on arrival.
    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[
            ("permalink_structure", "plain"),
            ("comment_moderation", "on"),
        ]))
        .send()
        .await
        .assert_status(303);
    sign_out(&client);
    let posted = client
        .post(&format!("/comments/{post_id}"))
        .form(&form(&[
            ("body", "A guest comment"),
            ("author_name", "Guest"),
            ("author_email", "guest@example.com"),
        ]))
        .send()
        .await;
    let location = posted
        .assert_status(303)
        .header("location")
        .expect("a redirect");
    assert_eq!(
        location,
        format!("/?p={post_id}&moderated=1"),
        "the marker must be a second parameter, not part of `p`"
    );
    client
        .get(location)
        .send()
        .await
        .assert_ok()
        .assert_body_contains("awaiting moderation");
}

/// A new comment lands on the page of the thread that actually holds it.
///
/// The redirect always targeted the unpaginated permalink, so once a post had
/// more than one page of roots the commenter was dropped on page one with an
/// `#comment-<id>` anchor for a comment that is not there — indistinguishable
/// from a comment that was silently thrown away.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_new_comment_redirects_to_the_page_that_holds_it() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Deep Thread", "Body.", "publish").await;

    // Exactly one full page of roots, so the next root starts page two.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             SELECT {post_id}, NULL, 1, 'Owner', 'owner@example.com', '', '',
                    'Seed ' || lpad(g::text, 3, '0'), 'approved',
                    NOW() - ((100 - g) || ' minutes')::interval
             FROM generate_series(1, 50) AS g"
        ),
    )
    .await
    .expect("seed a full page of roots");

    // A signed-in comment is approved immediately, so it is the 51st root.
    let posted = client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[("body", "The fifty-first root")]))
        .send()
        .await;
    let location = posted
        .assert_status(303)
        .header("location")
        .expect("a redirect");
    assert!(
        location.contains("comments=2"),
        "a root past the first page belongs on page two: {location}"
    );
    let anchor = location
        .rsplit_once('#')
        .expect("an anchor to the new comment")
        .1
        .to_owned();
    // The promise the anchor makes has to hold on the page it points at.
    let landed = client.get(location).send().await;
    let html = landed.assert_ok().text();
    assert!(
        html.contains(&format!("id=\"{anchor}\"")),
        "the anchor must exist on the page the redirect chose:\n{html}"
    );

    // A reply travels with its root, so it belongs on the root's page too —
    // even though the reply itself is the newest comment on the post.
    let reply = client
        .post(&format!("/comments/{post_id}"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("body", "A reply to the first root"),
            ("reply_to", "1"),
        ]))
        .send()
        .await;
    let reply_location = reply
        .assert_status(303)
        .header("location")
        .expect("a redirect");
    assert!(
        !reply_location.contains("comments="),
        "a reply to a root on page one belongs on page one: {reply_location}"
    );
}

/// One popular root cannot make a public page view unbounded.
///
/// Pagination bounds the roots and the write path bounds the nesting, but
/// neither bounds breadth: every approved descendant of the fifty roots on a
/// page was loaded with no row limit, so a single root with a hundred thousand
/// replies made an ordinary post request transfer, resolve authors for and
/// render all of them.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn one_popular_root_cannot_unbound_a_comment_page() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Popular", "Body.", "publish").await;

    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             VALUES ({post_id}, NULL, 1, 'Owner', 'owner@example.com', '', '',
                     'The root', 'approved', NOW())"
        ),
    )
    .await
    .expect("seed the root");
    // Comfortably past `MAX_THREAD_COMMENTS`, all one level down so the depth
    // cap has nothing to say about them.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             SELECT {post_id}, (SELECT id FROM comments WHERE body = 'The root'),
                    1, 'Owner', 'owner@example.com', '', '',
                    'Reply ' || lpad(g::text, 5, '0'), 'approved',
                    NOW() + (g || ' seconds')::interval
             FROM generate_series(1, 2500) AS g"
        ),
    )
    .await
    .expect("seed the replies");

    sign_out(&client);
    let page = client.get("/popular").send().await;
    let html = page.assert_ok().text();
    let rendered = html.matches("id=\"comment-").count();
    assert!(
        rendered <= 1000,
        "a page must stay bounded whatever one root collects, rendered {rendered}"
    );
    assert!(
        html.contains("some replies are not shown"),
        "and must say so rather than pretending the thread is complete:\n{}",
        &html[..html.len().min(4000)]
    );
    // The tree still assembles: what is dropped is the tail, never a parent.
    assert!(
        html.contains("The root") && html.contains("Reply 00001"),
        "the oldest replies are the ones kept"
    );
}

/// Every approved comment is reachable, however long the thread gets.
///
/// The thread loaded a flat window of the oldest 200, so once a post passed
/// that, every later comment was permanently invisible: no page to turn to, and
/// a signed-in commenter redirected to an anchor that was not on the page they
/// landed on. Taking the newest 200 instead would have detached replies whose
/// roots fell off the front, so the window is a page of *roots* and every reply
/// travels with the root it belongs to.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn every_approved_comment_stays_reachable() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Busy Thread", "Body.", "publish").await;

    // 60 roots, more than one page, plus a reply on the last one — which is the
    // comment a flat oldest-first window loses first.
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             SELECT {post_id}, NULL, 1, 'Owner', 'owner@example.com', '', '',
                    'Root ' || lpad(g::text, 3, '0'), 'approved',
                    NOW() - ((100 - g) || ' minutes')::interval
             FROM generate_series(1, 60) AS g"
        ),
    )
    .await
    .expect("seed the roots");
    try_execute(
        TestDb::shared().await,
        &format!(
            "INSERT INTO comments (post_id, parent_id, author_id, author_name, author_email,
                                   author_url, author_ip, body, status, created_at)
             SELECT {post_id},
                    (SELECT id FROM comments WHERE body = 'Root 060'),
                    1, 'Owner', 'owner@example.com', '', '',
                    'A late reply', 'approved', NOW()"
        ),
    )
    .await
    .expect("seed the reply");

    sign_out(&client);
    let first = client.get("/busy-thread").send().await;
    first.assert_ok();
    let first = first.text();
    assert!(
        first.contains("Root 001"),
        "the first page starts at the top"
    );
    assert!(
        !first.contains("Root 060"),
        "and stops at the page size rather than the whole thread"
    );
    assert!(first.contains("Page 1 of 2"), "with a pager:\n{first}");

    // The later roots are reachable, and the reply came with its root rather
    // than being stranded.
    let second = client.get("/busy-thread?comments=2").send().await;
    second.assert_ok();
    let second = second.text();
    assert!(second.contains("Root 060"), "the tail is reachable");
    assert!(
        second.contains("A late reply"),
        "and a reply renders on the page its root is on:\n{second}"
    );
    assert!(!second.contains("Root 001"), "page two is not page one");
}

/// A reply past the thread's display budget is refused, not silently dropped.
///
/// `approved_thread_page` caps a page at `MAX_THREAD_COMMENTS`, keeping the
/// oldest rows where the budget runs out — so an accepted reply past the cap
/// was counted in `comment_count` but appeared on no page. The write path now
/// refuses it, and moderation refuses to approve one, under the post's lock.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_reply_past_the_display_budget_is_refused() {
    use {{crate_name}}::schema::comments;
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Crowded", "Body.", "publish").await;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");

    // One root, then enough approved children to fill the page's budget: the
    // root takes one slot of `MAX_THREAD_COMMENTS`, so 999 children fill it
    // and the thousandth reply has no renderable window.
    let root_id: i64 = diesel::insert_into(comments::table)
        .values((
            comments::post_id.eq(post_id),
            comments::parent_id.eq(None::<i64>),
            comments::author_id.eq(None::<i64>),
            comments::author_name.eq("Crowd"),
            comments::author_email.eq("crowd@example.com"),
            comments::author_url.eq(""),
            comments::author_ip.eq(""),
            comments::body.eq("Root"),
            comments::status.eq("approved"),
        ))
        .returning(comments::id)
        .get_result(&mut conn)
        .await
        .expect("seed root");
    let children: Vec<_> = (0..999)
        .map(|i| {
            (
                comments::post_id.eq(post_id),
                comments::parent_id.eq(Some(root_id)),
                comments::author_id.eq(None::<i64>),
                comments::author_name.eq("Crowd"),
                comments::author_email.eq("crowd@example.com"),
                comments::author_url.eq(""),
                comments::author_ip.eq(""),
                comments::body.eq(format!("Child {i}")),
                comments::status.eq("approved"),
            )
        })
        .collect();
    diesel::insert_into(comments::table)
        .values(&children)
        .execute(&mut conn)
        .await
        .expect("seed children");

    let refused = {{crate_name}}::content::create_comment(
        &mut conn,
        {{crate_name}}::models::NewComment {
            post_id,
            parent_id: Some(root_id),
            author_id: None,
            author_name: "Latecomer".to_owned(),
            author_email: "late@example.com".to_owned(),
            author_url: String::new(),
            author_ip: String::new(),
            body: "One too many".to_owned(),
            status: "approved".to_owned(),
        },
        "",
    )
    .await;
    assert!(
        refused.is_err(),
        "a reply past the display budget must be refused, not accepted and left unreadable"
    );

    // Approving a pending reply onto the same full thread is refused too.
    let pending_id: i64 = diesel::insert_into(comments::table)
        .values((
            comments::post_id.eq(post_id),
            comments::parent_id.eq(Some(root_id)),
            comments::author_id.eq(None::<i64>),
            comments::author_name.eq("Waiting"),
            comments::author_email.eq("waiting@example.com"),
            comments::author_url.eq(""),
            comments::author_ip.eq(""),
            comments::body.eq("Pending past the budget"),
            comments::status.eq("pending"),
        ))
        .returning(comments::id)
        .get_result(&mut conn)
        .await
        .expect("seed pending");
    let approval = {{crate_name}}::content::moderate_comment(&mut conn, pending_id, "approved").await;
    assert!(
        approval.is_err(),
        "approving a reply with no renderable window must be refused"
    );
}

/// The moderation queue pages, and the pager keeps the selected queue.
///
/// 51 pending comments spill onto a second page. The first page links to the
/// second with the status preserved; a stale far-future page clamps to the
/// last page instead of rendering an empty one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn moderation_queue_renders_a_pager() {
    use {{crate_name}}::schema::comments;
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Flood", "Body.", "publish").await;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");

    let pending: Vec<_> = (0..51)
        .map(|i| {
            (
                comments::post_id.eq(post_id),
                comments::parent_id.eq(None::<i64>),
                comments::author_id.eq(None::<i64>),
                comments::author_name.eq("Spammer"),
                comments::author_email.eq("spam@example.com"),
                comments::author_url.eq(""),
                comments::author_ip.eq(""),
                comments::body.eq(format!("Spam {i}")),
                comments::status.eq("pending"),
            )
        })
        .collect();
    diesel::insert_into(comments::table)
        .values(&pending)
        .execute(&mut conn)
        .await
        .expect("seed queue");

    let first = client
        .get("/admin/comments?status=pending")
        .header("cookie", &cookie)
        .send()
        .await;
    first
        .assert_ok()
        .assert_body_contains("Page 1 of 2")
        .assert_body_contains("/admin/comments?status=pending&amp;page=2");

    // A stale bookmark past the end clamps to the last page.
    let stale = client
        .get("/admin/comments?status=pending&page=99")
        .header("cookie", &cookie)
        .send()
        .await;
    stale
        .assert_ok()
        .assert_body_contains("Page 2 of 2")
        .assert_body_contains("/admin/comments?status=pending&amp;page=1");
}
