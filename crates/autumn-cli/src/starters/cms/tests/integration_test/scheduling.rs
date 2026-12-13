//! Full-flow tests (need Docker): scheduling and dates.

use crate::support::*;

/// The same redisplay, exercised on `update` against an existing post — the
/// state machine's `can_publish` guard is what `update` hits (see
/// [`create_with_a_blank_title_redisplays_the_editor_with_the_draft_intact`]),
/// and the post must still be a draft afterwards: a rejected transition must
/// not have partially applied.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn update_with_a_blank_title_redisplays_the_editor_and_leaves_the_post_a_draft() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(
        &client,
        &cookie,
        "Original Title",
        "Original body.",
        "draft",
    )
    .await;

    let resp = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "   "),
                    ("slug", ""),
                    ("excerpt", ""),
                    ("body", "An edit nobody should lose."),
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
    resp.assert_status(422);
    resp.assert_body_contains("An edit nobody should lose.")
        .assert_body_contains("must have a title");

    // Not published — the rejected transition never reached the write path.
    sign_out(&client);
    let front = client.get("/original-title").send().await;
    assert_eq!(
        front.status, 404,
        "the post must still be an unreachable draft"
    );
}

/// A scheduled post's date needs to be both present and in the future — see
/// `require_future_publish_date`. Both failures used to reach the same
/// generic error page via `?`; both now redisplay the editor.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scheduling_with_a_past_or_missing_date_redisplays_the_editor() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A past date.
    let past = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Backdated"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Scheduled body."),
            ("status", "future"),
            ("publish_at", "2000-01-01T00:00"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    past.assert_status(422)
        .assert_body_contains("Scheduled body.")
        .assert_body_contains("publish date in the future");

    // No date at all.
    let missing = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Undated"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Scheduled body."),
            ("status", "future"),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    missing
        .assert_status(422)
        .assert_body_contains("Scheduled body.")
        .assert_body_contains("Pick a publish date");
}

/// A post created *directly* as published carries a publish date.
///
/// It did not, at first: `published_at` was stamped only in `before_update`, so
/// content that never passed through a draft→publish transition had no date —
/// no byline on the page, nothing to order the index by, and no `<lastmod>` in
/// the sitemap. Every Docker test in this file passed while that was broken,
/// because none of them looked at the rendered date; it took booting the app.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_directly_published_post_has_a_publish_date() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Dated", "Body.", "publish").await;

    sign_out(&client);
    let page = client.get("/dated").send().await.assert_ok().text();
    assert!(
        page.contains("<time datetime="),
        "a published post must render its date; page:\n{page}"
    );

    // The API is the machine-readable half of the same fact.
    let posts: serde_json::Value = client.get("/api/v1/posts").send().await.assert_ok().json();
    let first = &posts.as_array().expect("array")[0];
    assert!(
        !first["published_at"].is_null(),
        "published_at must be set on a directly-published post: {first}"
    );

    // …and the sitemap carries a `<lastmod>` derived from it.
    let sitemap = client.get("/sitemap.xml").send().await.assert_ok().text();
    assert!(sitemap.contains("<loc>"), "sitemap has no URLs:\n{sitemap}");
    assert!(
        sitemap.contains("/dated"),
        "sitemap omits the published post:\n{sitemap}"
    );
    assert!(
        sitemap.contains("<lastmod>"),
        "sitemap entry has no lastmod:\n{sitemap}"
    );
}

/// A malformed date format is refused, and never reaches a rendered page.
///
/// `format()` defers everything to `Display`, a bad directive makes `Display`
/// return an error, and `to_string()` turns that into a panic — so `%` in the
/// settings form would 500 every dated listing and every single-post page.
///
/// Two defences, deliberately different. The form refuses it outright: silently
/// keeping the default would reset the site's date style from a typo, and the
/// current value is worth more than a guess. `Settings::from_rows` still
/// *ignores* it, because that funnel also reads an import and a direct write to
/// `options`, where failing would take the site down rather than save it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_malformed_date_format_is_refused_rather_than_crashing_the_site() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    create_post(&client, &cookie, "Dated", "Body.", "publish").await;

    let settings = |date_format: &str| settings_form(&[("date_format", date_format)]);

    // A working pattern first, so there is a value worth preserving.
    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings("%Y/%m/%d"))
        .send()
        .await
        .assert_status(303);
    sign_out(&client);
    let dated = client
        .get("/api/v1/posts")
        .send()
        .await
        .assert_ok()
        .json::<serde_json::Value>();
    let url = dated.as_array().expect("array")[0]["url"]
        .as_str()
        .expect("url")
        .to_owned();
    client
        .get(&url)
        .send()
        .await
        .assert_ok()
        .assert_body_contains(
            &autumn_web::time::ambient_civil_utc()
                .strftime("%Y/%m/%d")
                .to_string(),
        );

    // A pattern strftime cannot render is refused rather than accepted-and-dropped.
    let refused = client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings("%"))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "a malformed pattern must be refused, not silently reset to the default: {}",
        refused.text()
    );

    // The site is unharmed and still on the format the administrator chose.
    sign_out(&client);
    client.get("/").send().await.assert_ok();
    client
        .get(&url)
        .send()
        .await
        .assert_ok()
        .assert_body_contains(
            &autumn_web::time::ambient_civil_utc()
                .strftime("%Y/%m/%d")
                .to_string(),
        );
}

/// A post is served at its own dated permalink and no other date.
///
/// Restricting the fallback by shape was not enough: `/2025/01/hello` has a
/// valid shape and is not the post's permalink, so a single post was still
/// reachable at thousands of dates. `/YYYY/<slug>` is not a shape any structure
/// mints at all.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_dated_permalink_matches_only_the_posts_own_date() {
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
    let now = autumn_web::time::ambient_civil_utc();
    let day = now.strftime("%Y/%m/%d").to_string();
    let month = now.strftime("%Y/%m").to_string();
    let year = now.strftime("%Y").to_string();

    // Its own date, in both dated shapes — these are the aliases that exist so
    // that changing the permalink structure does not 404 shared links.
    client
        .get(&format!("/{day}/hello"))
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");
    client
        .get(&format!("/{month}/hello"))
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Body.");

    // A bare year is not a shape any structure mints.
    assert_eq!(
        client.get(&format!("/{year}/hello")).send().await.status,
        404
    );

    // Well-shaped dates that are not this post's.
    for alias in ["/2015/01/hello", "/2015/01/02/hello"] {
        assert_eq!(
            client.get(alias).send().await.status,
            404,
            "`{alias}` is not this post's permalink"
        );
    }

    // Unpadded is not what the generator writes, so it is not an alias either.
    let unpadded = format!("/{}/{}/hello", now.strftime("%Y"), now.strftime("%-m"));
    if unpadded != format!("/{month}/hello") {
        assert_eq!(client.get(&unpadded).send().await.status, 404);
    }
}

/// An ordinary save does not move a published post's date.
///
/// The `datetime-local` control is prefilled from the stored date and submits
/// on every save, so an unconditional write rewrote `published_at` whenever
/// anything else on the form changed — truncating the seconds off a publication
/// record each time, and reordering posts published within the same minute. A
/// deliberate change still applies; what this pins is that saving a title does
/// not silently redate the post.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn saving_a_published_post_does_not_move_its_date() {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Dated", "Body.", "publish").await;

    // A stored date with seconds on it, which is what the form cannot express.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET published_at = TIMESTAMP '2026-03-04 05:06:07' WHERE id = {id}"),
    )
    .await
    .expect("stamp a precise date");

    let stored = async || -> Option<autumn_web::time::civil::DateTime> {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let stored: autumn_web::db::SqlNullableDateTime = RunQueryDsl::first(
            {{crate_name}}::schema::posts::table
                .find(id)
                .select({{crate_name}}::schema::posts::published_at),
            &mut conn,
        )
        .await
        .expect("the post");
        stored.0
    };

    // Open the editor and save it back exactly as rendered — the browser
    // submits the prefilled field whether or not anybody touched it.
    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let prefilled = editor
        .split("name=\"publish_at\"")
        .nth(1)
        .and_then(|rest| rest.split("value=\"").nth(1))
        .and_then(|rest| rest.split('"').next())
        .expect("the prefilled date")
        .to_owned();
    assert_eq!(
        prefilled, "2026-03-04T05:06",
        "the control renders minute precision, which is the whole problem"
    );

    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Dated, retitled"),
                    ("slug", "dated"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("publish_at", &prefilled),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    assert_eq!(
        stored().await,
        Some(autumn_web::time::civil::date(2026, 3, 4).at(5, 6, 7, 0)),
        "an untouched field must leave the publication record alone, seconds included"
    );

    // A deliberate change still applies — the guard is against accidents, not
    // against editing.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Dated, retitled"),
                    ("slug", "dated"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "publish"),
                    ("password", ""),
                    ("taxonomy_names[post_tag]", ""),
                    ("publish_at", "2026-03-05T09:30"),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);
    assert_eq!(
        stored().await,
        Some(autumn_web::time::civil::date(2026, 3, 5).at(9, 30, 0, 0)),
        "a date the editor actually typed is applied"
    );
}

/// A scheduled publication records the state it left, not the one it reached.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_scheduled_publication_snapshots_the_scheduled_state() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Due Now", "Body.", "draft").await;

    // Make it a scheduled post that is already due, at a date this test names
    // so the guard can be given exactly what the sweep would have observed.
    let db = TestDb::shared().await;
    let due = autumn_web::time::civil::date(2026, 1, 2).at(3, 4, 5, 0);
    try_execute(
        db,
        &format!("UPDATE posts SET status = 'future', published_at = '{due}' WHERE id = {id}"),
    )
    .await
    .expect("schedule the post");

    // A mismatched `observed_published_at` must not publish it — that guard is
    // what stops an editor's reschedule being overridden by an in-flight sweep.
    assert!(
        !{{crate_name}}::content::publish_due_post(
            &mut db.pool().get().await.expect("connection"),
            id,
            None,
            "publish",
        )
        .await
        .expect("query"),
        "the guard compares the observed publish date"
    );

    assert!(
        {{crate_name}}::content::publish_due_post(
            &mut db.pool().get().await.expect("connection"),
            id,
            Some(due),
            "publish",
        )
        .await
        .expect("publish"),
        "the due post publishes"
    );

    // The revision snapshots the state it was in *before* the transition.
    let history = client
        .get(&format!("/admin/content/post/{id}/revisions"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_ok()
        .text();
    let after = history
        .split("future → publish")
        .nth(1)
        .expect("the transition is recorded");
    assert!(
        after.starts_with(" · future"),
        "the snapshot must record the scheduled state, not the published one: {}",
        &after[..after.len().min(60)]
    );
}

/// Scheduling requires a date that is actually in the future.
///
/// A published post moved back to draft keeps its original `published_at`, and
/// the editor pre-fills it — so choosing "Scheduled" without touching the field
/// produced a row that was already due, and the next sweep republished it
/// within the minute instead of scheduling it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scheduling_requires_a_future_date() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Was Live", "Body.", "publish").await;

    // Back to draft; the row keeps its past publish date.
    client
        .post(&format!("/admin/content/post/{id}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    let save = async |publish_at: &str| {
        let mut fields = vec![
            ("title", "Was Live"),
            ("slug", "was-live"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "future"),
            ("password", ""),
            ("comment_status", "open"),
        ];
        if !publish_at.is_empty() {
            fields.push(("publish_at", publish_at));
        }
        edit_form(&id, &fields).await
    };

    // No date at all, and a date in the past, are both refused.
    for attempt in ["", "2020-01-01T09:00"] {
        let refused = client
            .post(&format!("/admin/content/post/{id}"))
            .header("cookie", &cookie)
            .form(&save(attempt).await)
            .send()
            .await;
        assert_eq!(
            refused.status,
            422,
            "`{attempt}` is not a future publish date: {}",
            refused.text()
        );
    }

    // A genuinely future one schedules.
    let future = (autumn_web::time::ambient_civil_utc()
        + autumn_web::time::SignedDuration::from_hours(7 * 24))
    .strftime("%Y-%m-%dT%H:%M")
    .to_string();
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(&save(&future).await)
        .send()
        .await
        .assert_status(303);
}

/// The one-click status control cannot schedule without a date.
///
/// It carries no date, so `to=future` produced a post that either never
/// publishes (`published_at IS NULL`, which the sweep never matches) or
/// publishes on the very next sweep (a retained past date).
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_status_endpoint_refuses_undated_scheduling() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A fresh draft has no publish date at all.
    let fresh = create_post(&client, &cookie, "Never Dated", "Body.", "draft").await;
    let refused = client
        .post(&format!("/admin/content/post/{fresh}/status?to=future"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());

    // A formerly published draft has a *past* one, which is worse: it would
    // republish on the next sweep.
    let was_live = create_post(&client, &cookie, "Was Live", "Body.", "publish").await;
    client
        .post(&format!("/admin/content/post/{was_live}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
    let refused = client
        .post(&format!("/admin/content/post/{was_live}/status?to=future"))
        .header("cookie", &cookie)
        .send()
        .await;
    assert_eq!(refused.status, 422, "body: {}", refused.text());

    // With a genuinely future date already on the row, it is allowed.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET published_at = now() + interval '7 days' WHERE id = {was_live}"),
    )
    .await
    .expect("give it a future date");
    client
        .post(&format!("/admin/content/post/{was_live}/status?to=future"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
}

/// Scheduling is validated against the row as locked.
///
/// The status endpoint carries no date — it can only move a post to `future`
/// when the row already holds a future one — so its check is a read that can go
/// stale. An editor who clears or rewinds `published_at` in between would
/// otherwise have the request schedule a post that either never publishes
/// (`NULL` never matches the sweep's `published_at <= now`) or publishes on the
/// very next sweep.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scheduling_is_validated_against_the_locked_row() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let id = create_post(&client, &cookie, "Someday", "Body.", "draft").await;

    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");

    // No date at all: the sweep would never see it, so it would sit `future`
    // forever. Called directly, because the handler's own pre-check refuses
    // first and the point is that the check inside the transaction refuses too.
    let refused = {{crate_name}}::content::transition_status(&mut conn, id, "future", None, None).await;
    assert!(
        refused.is_err(),
        "a schedule with no date must be refused under the lock"
    );

    // A date already in the past: the next sweep would publish it within the
    // minute, which is not what scheduling means.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET published_at = NOW() - interval '1 day' WHERE id = {id}"),
    )
    .await
    .expect("rewind the date");
    let refused = {{crate_name}}::content::transition_status(&mut conn, id, "future", None, None).await;
    assert!(
        refused.is_err(),
        "a schedule with a past date must be refused under the lock"
    );

    // A real future date still schedules.
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET published_at = NOW() + interval '1 day' WHERE id = {id}"),
    )
    .await
    .expect("set a future date");
    let scheduled = {{crate_name}}::content::transition_status(&mut conn, id, "future", None, None)
        .await
        .expect("a real future date schedules");
    assert_eq!(scheduled.status, "future");
}

/// A scheduled post is stored as the instant the editor's wall clock names.
///
/// `datetime-local` submits a wall-clock value with **no offset**. Storing it
/// as-is made it a UTC timestamp by accident, and the scheduler compares
/// against `Utc::now()` — so scheduling 09:00 on a site set to UTC-7 published
/// at 02:00 local.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_scheduled_date_is_read_in_the_sites_timezone() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("timezone", "America/Los_Angeles")]))
        .send()
        .await
        .assert_status(303);

    // Far enough out that it is in the future in every zone, so the test is
    // about the *offset* rather than about the guard.
    let local = (autumn_web::time::ambient_civil_utc()
        + autumn_web::time::SignedDuration::from_hours(30 * 24))
    .strftime("%Y-%m-%dT09:00")
    .to_string();
    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Later"),
            ("slug", "later"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "future"),
            ("password", ""),
            ("publish_at", local.as_str()),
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

    // 09:00 in America/Los_Angeles is 16:00 or 17:00 UTC depending on daylight
    // saving — never 09:00. Asserting the stored hour is *not* the submitted
    // one is what the old behaviour fails.
    let stored: String = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        let when: autumn_web::db::SqlNullableDateTime = {{crate_name}}::schema::posts::table
            .find(id.parse::<i64>().expect("id"))
            .select({{crate_name}}::schema::posts::published_at)
            .first(&mut conn)
            .await
            .expect("the scheduled post");
        when.0
            .expect("a scheduled post has a date")
            .strftime("%H:%M")
            .to_string()
    };
    assert!(
        stored == "16:00" || stored == "17:00",
        "09:00 Pacific must be stored as the UTC instant it names, not as 09:00 UTC: {stored}"
    );

    // And the editor reads it back in the site's zone, so the round trip is
    // stable rather than drifting by the offset on every save.
    let editor = client
        .get(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .send()
        .await;
    editor.assert_ok();
    assert!(
        editor.text().contains(&local),
        "the editor must redisplay the wall clock the author typed"
    );
}

/// Creating a post with `status=future` and no publish date redisplays the
/// editor with the author's draft intact, instead of bouncing to the generic
/// error page `require_future_publish_date`'s `?` used to produce.
///
/// See [`{{crate_name}}::routes::admin::posts`]'s `PostForm::validate_fields`: the same
/// anti-pattern already fixed for `examples/wiki`'s page forms (#2773),
/// `examples/blog`'s post editor (#2687) and `reddit-clone`'s
/// create-community form (#2665).
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scheduling_a_post_with_no_publish_date_redisplays_the_editor() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let resp = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "A future post"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "A body worth keeping."),
            ("status", "future"),
            ("password", ""),
            ("publish_at", ""),
        ]))
        .send()
        .await;
    resp.assert_status(422);
    let body = resp.text();
    assert!(
        body.contains("Pick a publish date for a scheduled post"),
        "the field-specific message must be shown: {body}"
    );
    assert!(
        body.contains("A future post") && body.contains("A body worth keeping."),
        "the author's title and body must round-trip rather than be lost: {body}"
    );
    assert!(
        body.contains(r#"aria-describedby="publish_at-error""#),
        "the publish-date field must be wired to its error for assistive tech: {body}"
    );

    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
    let count: i64 = {{crate_name}}::schema::posts::table
        .count()
        .get_result(&mut conn)
        .await
        .expect("count");
    assert_eq!(count, 0, "a rejected submission must not create a row");
}

/// Same rejection, for a publish date that has already passed.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn scheduling_a_post_with_a_past_publish_date_redisplays_the_editor() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let past = (autumn_web::time::ambient_civil_utc()
        - autumn_web::time::SignedDuration::from_hours(24))
    .strftime("%Y-%m-%dT%H:%M")
    .to_string();
    let resp = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Already due"),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Still a draft."),
            ("status", "future"),
            ("password", ""),
            ("publish_at", past.as_str()),
        ]))
        .send()
        .await;
    resp.assert_status(422);
    let body = resp.text();
    assert!(
        body.contains("A scheduled post needs a publish date in the future"),
        "the field-specific message must be shown: {body}"
    );
    assert!(
        body.contains(&past),
        "the exact wall clock the author typed must round-trip, not a reformatted or blanked \
         value: {body}"
    );
}

/// The same rejection on the *update* path: editing an already-published
/// post's title/body while switching its status to "Scheduled" without
/// picking a publish date must redisplay the editor with the edit intact
/// rather than discard it. `require_future_publish_date`'s own doc comment
/// names this general shape as an easy, ordinary editing mistake — not a
/// crafted request — since the field is not required and nothing prompts an
/// editor to fill it in before switching to "Scheduled".
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn rescheduling_an_edit_with_no_publish_date_redisplays_the_editor() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Once live"),
            ("slug", "once-live"),
            ("excerpt", ""),
            ("body", "Original body."),
            ("status", "publish"),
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

    let resp = client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Once live, edited"),
                    ("slug", "once-live"),
                    ("excerpt", ""),
                    ("body", "Edited body worth keeping."),
                    ("status", "future"),
                    ("password", ""),
                ],
            )
            .await,
        )
        .send()
        .await;
    resp.assert_status(422);
    let body = resp.text();
    assert!(
        body.contains("Pick a publish date for a scheduled post"),
        "the field-specific message must be shown: {body}"
    );
    assert!(
        body.contains("Once live, edited") && body.contains("Edited body worth keeping."),
        "the just-typed edit must round-trip, not the previously-saved content: {body}"
    );

    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
    let stored_title: String = {{crate_name}}::schema::posts::table
        .find(id.parse::<i64>().expect("id"))
        .select({{crate_name}}::schema::posts::title)
        .first(&mut conn)
        .await
        .expect("the post");
    assert_eq!(
        stored_title, "Once live",
        "a rejected submission must not write the edit"
    );
}

/// A dated permalink names the day the site says the post was published.
///
/// `published_at` is stored in UTC; a dated URL names a *calendar day*, which
/// is a local question. Formatting the stored value directly gave a post
/// published at 23:30 on the 9th in Los Angeles a `/2026/09/10/` URL while
/// every rendered date on the page said the 9th — and the archive route, whose
/// bounds were raw UTC midnights, filed it under the 10th to match the URL
/// rather than the content.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_dated_permalink_and_its_archive_use_the_site_timezone() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[
            ("timezone", "America/Los_Angeles"),
            ("permalink_structure", "day_and_name"),
        ]))
        .send()
        .await
        .assert_status(303);

    create_post(&client, &cookie, "Late", "Body.", "publish").await;

    // 06:30 UTC on 2026-09-10 is 23:30 on the 9th in Los Angeles: the two zones
    // disagree about which day this is, which is the whole point.
    try_execute(
        TestDb::shared().await,
        "UPDATE posts SET published_at = '2026-09-10 06:30:00' WHERE slug = 'late'",
    )
    .await
    .expect("straddle the date boundary");

    sign_out(&client);
    let listed = client
        .get("/api/v1/posts")
        .send()
        .await
        .assert_ok()
        .json::<serde_json::Value>();
    let url = listed.as_array().expect("array")[0]["url"]
        .as_str()
        .expect("url")
        .to_owned();
    assert!(
        url.starts_with("/2026/09/09/"),
        "the URL must name the local day, not the UTC one: {url}"
    );
    client.get(&url).send().await.assert_ok();

    // And the archive agrees with the URL rather than with the stored value.
    client
        .get("/2026/09/09")
        .send()
        .await
        .assert_ok()
        .assert_body_contains("Late");
    let wrong_day = client.get("/2026/09/10").send().await;
    wrong_day.assert_ok();
    assert!(
        !wrong_day.text().contains("Late"),
        "the post must not also appear in the following day's archive"
    );
}

/// A mistyped timezone is refused, not stored as UTC.
///
/// `Settings::from_rows` ignores a value it cannot parse and keeps the default,
/// which is right for reading the options table and wrong for a form: the
/// default is UTC, so a typo would silently move a non-UTC site to UTC —
/// shifting every displayed date and the meaning of every scheduled time.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_mistyped_timezone_is_refused_rather_than_resetting_the_site() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("timezone", "America/Los_Angeles")]))
        .send()
        .await
        .assert_status(303);

    let refused = client
        .post("/admin/settings")
        .header("cookie", &cookie)
        .form(&settings_form(&[("timezone", "Amerca/Los_Angeles")]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "a name the site cannot resolve must be refused: {}",
        refused.text()
    );

    // The setting the administrator chose is still in place.
    let screen = client
        .get("/admin/settings")
        .header("cookie", &cookie)
        .send()
        .await;
    screen.assert_ok();
    assert!(
        screen.text().contains("America/Los_Angeles"),
        "a refused submission must leave the previous zone alone"
    );
}

/// Clearing the publish date on an unscheduled post clears the timestamp.
///
/// Leaving the old due time behind made "move this back to draft" keep a date
/// the post was never published at: publishing it later dated and ordered it at
/// that obsolete moment, and with a future date gave it a dated permalink and
/// an archive slot in the future.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn unscheduling_a_post_clears_its_publish_date() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let when = (autumn_web::time::ambient_civil_utc()
        + autumn_web::time::SignedDuration::from_hours(30 * 24))
    .strftime("%Y-%m-%dT09:00")
    .to_string();
    let created = client
        .post("/admin/content/post")
        .header("cookie", &cookie)
        .form(&form(&[
            ("title", "Later"),
            ("slug", "later"),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "future"),
            ("password", ""),
            ("publish_at", when.as_str()),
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

    // Back to draft with the date field cleared — the editor unscheduling it.
    client
        .post(&format!("/admin/content/post/{id}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &id,
                &[
                    ("title", "Later"),
                    ("slug", "later"),
                    ("excerpt", ""),
                    ("body", "Body."),
                    ("status", "draft"),
                    ("password", ""),
                    ("publish_at", ""),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);

    let stored: Option<autumn_web::time::civil::DateTime> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id.parse::<i64>().expect("id"))
            .select({{crate_name}}::schema::posts::published_at)
            .first::<autumn_web::db::SqlNullableDateTime>(&mut conn)
            .await
            .expect("the post")
            .0
    };
    assert!(
        stored.is_none(),
        "an unscheduled post must not keep the due time it never reached: {stored:?}"
    );

    // Publishing it now dates it now, not at the abandoned schedule.
    client
        .post(&format!("/admin/content/post/{id}/status?to=publish"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);
    let stored: autumn_web::time::civil::DateTime = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(id.parse::<i64>().expect("id"))
            .select({{crate_name}}::schema::posts::published_at)
            .first::<autumn_web::db::SqlNullableDateTime>(&mut conn)
            .await
            .expect("the post")
            .0
            .expect("a published post is dated")
    };
    assert!(
        stored <= autumn_web::time::ambient_civil_utc(),
        "a post published now must not be dated in the future: {stored}"
    );

    // A post that really was published keeps its date across an edit.
    let live = create_post(&client, &cookie, "Live", "Body.", "publish").await;
    try_execute(
        TestDb::shared().await,
        &format!("UPDATE posts SET published_at = '2020-01-01 00:00:00' WHERE id = {live}"),
    )
    .await
    .expect("backdate");
    client
        .post(&format!("/admin/content/post/{live}"))
        .header("cookie", &cookie)
        .form(
            &edit_form(
                &live,
                &[
                    ("title", "Live"),
                    ("slug", "live"),
                    ("excerpt", ""),
                    ("body", "Edited."),
                    ("status", "publish"),
                    ("password", ""),
                    ("publish_at", ""),
                ],
            )
            .await,
        )
        .send()
        .await
        .assert_status(303);
    let kept: Option<autumn_web::time::civil::DateTime> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::posts::table
            .find(live)
            .select({{crate_name}}::schema::posts::published_at)
            .first::<autumn_web::db::SqlNullableDateTime>(&mut conn)
            .await
            .expect("the post")
            .0
    };
    assert!(
        kept.is_some_and(|when| when.year() == 2020),
        "editing a published post must never reorder the blog index: {kept:?}"
    );
}
