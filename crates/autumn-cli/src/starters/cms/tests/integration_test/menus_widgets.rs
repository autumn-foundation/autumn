//! Full-flow tests (need Docker): menus, widgets and appearance.

use crate::support::*;

/// Multi-level menus are reachable from the admin UI.
///
/// The item form forced `parent_id: None` and carried no parent field, so the
/// two-level menu the schema stores and the theme renders could not be built.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn menu_items_can_be_nested_and_only_within_their_own_menu() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for (name, location) in [("Main", "primary"), ("Footer", "")] {
        client
            .post("/admin/appearance/menus")
            .header("cookie", &cookie)
            .form(&form(&[("name", name), ("location", location)]))
            .send()
            .await
            .assert_status(303);
    }

    // A root item in menu 1, and one in menu 2.
    client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[("label", "Products"), ("url", "/products")]))
        .send()
        .await
        .assert_status(303);
    client
        .post("/admin/appearance/menus/2/items")
        .header("cookie", &cookie)
        .form(&form(&[("label", "Legal"), ("url", "/legal")]))
        .send()
        .await
        .assert_status(303);

    // The admin screen offers the parent selector.
    let screen = client
        .get("/admin/appearance")
        .header("cookie", &cookie)
        .send()
        .await;
    screen
        .assert_ok()
        .assert_body_contains(r#"name="parent_id""#)
        .assert_body_contains("Under Products");

    // Nesting under a root item of the same menu works.
    client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[
            ("label", "Widgets"),
            ("url", "/products/widgets"),
            ("parent_id", "1"),
        ]))
        .send()
        .await
        .assert_status(303);

    // Nesting under an item of a *different* menu is refused: the renderer
    // walks one menu's roots, so a foreign parent renders nowhere.
    let foreign = client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[
            ("label", "Smuggled"),
            ("url", "/x"),
            ("parent_id", "2"),
        ]))
        .send()
        .await;
    assert_eq!(foreign.status, 422, "body: {}", foreign.text());

    // And so is nesting under an item that is itself nested — the renderer
    // draws two levels.
    let too_deep = client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[
            ("label", "Deeper"),
            ("url", "/y"),
            ("parent_id", "3"),
        ]))
        .send()
        .await;
    assert_eq!(too_deep.status, 422, "body: {}", too_deep.text());
}

/// The seed leaves an occupied primary location alone.
///
/// The check asked for a menu whose *slug* was `primary`, but
/// `idx_menus_location` constrains the *location* — so a site whose primary
/// menu is named anything else read as having none, and the insert violated the
/// index. The settings, terms and posts are already committed by then, so the
/// task reported failure over a half-seeded site and failed the same way on
/// every retry.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_seed_leaves_an_occupied_menu_location_alone() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A menu at `primary` whose slug is anything but `primary`.
    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Main"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);

    {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::seed::seed_site(&mut conn)
            .await
            .expect("the seed must not fail over a menu that is already there");
    }

    let at_primary: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        RunQueryDsl::get_result(
            {{crate_name}}::schema::menus::table
                .filter({{crate_name}}::schema::menus::location.eq("primary"))
                .count(),
            &mut conn,
        )
        .await
        .expect("the count")
    };
    assert_eq!(at_primary, 1, "and does not add a second one");
}

/// A menu cannot accept an item it will never show.
///
/// The management screen and the navigation both read the first
/// `MENU_ITEMS_SHOWN` items, so an unbounded insert behind that bounded read
/// produced an item that appears nowhere and has no delete control — reachable
/// only by removing a visible one first.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_menu_refuses_an_item_it_cannot_show() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Main"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);

    // Fill the menu to the bound, directly — a hundred form posts is the test's
    // runtime, not its subject.
    try_execute(
        TestDb::shared().await,
        "INSERT INTO menu_items (menu_id, parent_id, label, url, position)
         SELECT 1, NULL, 'Item ' || g, '/', 0 FROM generate_series(1, 100) AS g",
    )
    .await
    .expect("fill the menu");

    let refused = client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[
            ("label", "One too many"),
            ("url", "/late"),
            ("parent_id", ""),
            ("post_id", ""),
            ("term_id", ""),
            ("position", "0"),
        ]))
        .send()
        .await;
    assert_ne!(
        refused.status, 303,
        "an item past the bound must be refused, not silently hidden"
    );
    assert!(
        refused.text().contains("Remove one"),
        "and must say how to make room:\n{}",
        refused.text()
    );
}

/// A sidebar cannot accept a widget it will never show.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_sidebar_refuses_a_widget_it_cannot_show() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    try_execute(
        TestDb::shared().await,
        "INSERT INTO widgets (sidebar, kind, title, settings, position)
         SELECT 'primary', 'text', 'Widget ' || g, '{\"text\":\"x\"}'::jsonb, 0
         FROM generate_series(1, 30) AS g",
    )
    .await
    .expect("fill the sidebar");

    let refused = client
        .post("/admin/appearance/widgets")
        .header("cookie", &cookie)
        .form(&form(&[
            ("kind", "text"),
            ("title", "One too many"),
            ("text", "Invisible."),
            ("count", "5"),
            ("taxonomy", "category"),
            ("position", "0"),
        ]))
        .send()
        .await;
    assert_ne!(
        refused.status, 303,
        "a widget past the bound must be refused, not silently hidden"
    );
    assert!(
        refused.text().contains("Remove one"),
        "and must say how to make room:\n{}",
        refused.text()
    );
}

/// A menu-slug race allocates the next suffix rather than reporting a conflict.
///
/// Allocation is a read followed by a write, so two administrators creating
/// same-named menus at once can both read the same taken set and pick the same
/// suffix. The unique index catches the loser — and reporting that told them
/// the *name* was unavailable, which is wrong (duplicate names are supported)
/// and unactionable, since only the invisible slug collided.
///
/// Held deterministically: a competing row is inserted and left uncommitted, so
/// the allocator cannot see it but the index still blocks the insert; committing
/// the competitor then turns that block into the collision.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_menu_slug_race_takes_the_next_suffix() {
    use diesel_async::RunQueryDsl;

    let client = db_client().await;
    let _cookie = register(&client, "owner").await;

    // The competitor: `main` is taken, but not yet visible to anyone else.
    let mut competitor = TestDb::shared().await.pool().get().await.expect("conn");
    diesel::sql_query("BEGIN")
        .execute(&mut competitor)
        .await
        .expect("begin");
    diesel::sql_query("INSERT INTO menus (name, slug, location) VALUES ('Main', 'main', '')")
        .execute(&mut competitor)
        .await
        .expect("the competing insert");

    // This one reads a taken set without `main` in it, picks `main`, and blocks
    // on the index behind the uncommitted row.
    let creating = tokio::spawn(async move {
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::content::replace_menu_at_location(&mut conn, "Main", "").await
    });

    wait_for_a_blocked_backend().await;
    diesel::sql_query("COMMIT")
        .execute(&mut competitor)
        .await
        .expect("commit");

    creating
        .await
        .expect("the task")
        .expect("a lost slug race is not a conflict to report");

    let slugs: Vec<String> = {
        use diesel::QueryDsl as _;
        use diesel::prelude::ExpressionMethods as _;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        diesel_async::RunQueryDsl::load(
            {{crate_name}}::schema::menus::table
                .order({{crate_name}}::schema::menus::id.asc())
                .select({{crate_name}}::schema::menus::slug),
            &mut conn,
        )
        .await
        .expect("the menus")
    };
    assert_eq!(
        slugs,
        vec!["main".to_owned(), "main-2".to_owned()],
        "the loser takes the next suffix"
    );
}

/// Two menus may share a name.
///
/// `menus.slug` is `NOT NULL UNIQUE` and `slugify(name)` was the whole
/// allocator, so a second menu called "Main" was refused — and refused with the
/// location-race message, which told an administrator who had simply reused a
/// name that somebody else was editing at the same moment. A message that is
/// confidently wrong sends them looking for a conflict that is not there.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn two_menus_may_share_a_name() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for location in ["primary", "footer"] {
        client
            .post("/admin/appearance/menus")
            .header("cookie", &cookie)
            .form(&form(&[("name", "Main"), ("location", location)]))
            .send()
            .await
            .assert_status(303);
    }

    let slugs: Vec<String> = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::menus::table
            .order({{crate_name}}::schema::menus::id.asc())
            .select({{crate_name}}::schema::menus::slug)
            .load(&mut conn)
            .await
            .expect("the menus")
    };
    assert_eq!(
        slugs,
        vec!["main".to_owned(), "main-2".to_owned()],
        "the second menu takes a suffix rather than being refused"
    );

    // And the location index still says what it means when it is the one that
    // fires: assigning a third menu to a location an existing one holds detaches
    // the incumbent rather than erroring.
    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Main"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);
}

/// The admin menu lists every registered taxonomy, not two hardcoded slugs.
///
/// A plugin's taxonomy already had a working screen at `/admin/terms/<slug>`
/// and no way to reach it: the post editor renders a checkbox list that is
/// empty until the taxonomy has a term, and the only place to create that first
/// term was a URL an administrator had to guess. A registry-driven workflow
/// that is undiscoverable is not one.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_admin_menu_lists_every_registered_taxonomy() {
    // For `page` rather than `post`, and with its own slug: the registry is
    // process-global, so this must not change what any other test's post
    // editor renders.
    {{crate_name}}::content_types::register_taxonomy({{crate_name}}::content_types::Taxonomy {
        slug: "aisle",
        singular: "Aisle",
        plural: "Aisles",
        hierarchical: true,
        post_types: &["page"],
        rewrite_base: "aisle",
    })
    .expect("aisle registers cleanly");

    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let dashboard = client.get("/admin").header("cookie", &cookie).send().await;
    dashboard.assert_ok();
    let dashboard = dashboard.text();
    assert!(
        dashboard.contains("/admin/terms/aisle"),
        "a registered taxonomy must be reachable from the menu"
    );
    assert!(dashboard.contains("Aisles"), "under its own plural name");
    // The built-ins still come from the same loop rather than a second list.
    assert!(dashboard.contains("/admin/terms/category"));
    assert!(dashboard.contains("/admin/terms/post_tag"));
}

/// The Appearance screen's category selector is bounded.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_appearance_category_selector_is_bounded() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    // A menu, so the screen renders the item builder at all.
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
         SELECT 'category',
                'cat-' || lpad(g::text, 3, '0'),
                'cat-' || lpad(g::text, 3, '0'),
                '', 0
         FROM generate_series(1, 250) AS g",
    )
    .await
    .expect("seed the terms");

    let screen = client
        .get("/admin/appearance")
        .header("cookie", &cookie)
        .send()
        .await;
    screen.assert_ok();
    let screen = screen.text();
    assert!(
        screen.contains("cat-001"),
        "the first categories are offered"
    );
    assert!(
        !screen.contains("cat-250"),
        "the selector must not render every category"
    );
    assert!(screen.contains("First 200 by name"));
}

/// A batched menu resolves to the same URLs it did item by item.
///
/// The resolution moved from a query per item — plus one per ancestor for a
/// page — to two set queries and one more per level of hierarchy. That is a
/// cost change, not a behaviour change, and the cost is not observable through
/// the endpoint: this is a correctness guard on the rewrite rather than a test
/// that fails without it. What a single batched pass can quietly lose is the
/// per-item detail, so it pins all three link kinds and a nested page's full
/// ancestry.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_batched_menu_resolves_every_link_kind() {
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

    // Three levels, so the ancestry walk has to cross more than one map lookup.
    let about = page("About", "about", None).await;
    let team = page("Team", "team", Some(&about)).await;
    let nested = page("Alice", "alice", Some(&team)).await;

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
    let term: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::terms::table
            .filter({{crate_name}}::schema::terms::slug.eq("news"))
            .select({{crate_name}}::schema::terms::id)
            .first(&mut conn)
            .await
            .expect("the term")
    };

    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Primary"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);
    let menu: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::menus::table
            .select({{crate_name}}::schema::menus::id)
            .first(&mut conn)
            .await
            .expect("the menu")
    };

    // One item of each kind the editor offers.
    for fields in [
        vec![("label", "Deep page"), ("post_id", nested.as_str())],
        vec![("label", "News"), ("term_id", &term.to_string())],
        vec![("label", "Elsewhere"), ("url", "https://example.com/x")],
    ] {
        let mut all = fields.clone();
        all.push(("parent_id", ""));
        client
            .post(&format!("/admin/appearance/menus/{menu}/items"))
            .header("cookie", &cookie)
            .form(&form(&all))
            .send()
            .await
            .assert_status(303);
    }

    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok();
    let home = home.text();
    assert!(
        home.contains("/about/team/alice"),
        "a page target keeps its full ancestry through the batched walk:\n{home}"
    );
    assert!(home.contains("/category/news"), "a term target resolves");
    assert!(
        home.contains("https://example.com/x"),
        "a raw URL passes through"
    );
}

/// The Appearance screen bounds the menus it loads.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_appearance_menu_list_is_bounded() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    try_execute(
        TestDb::shared().await,
        "INSERT INTO menus (name, slug, location)
         SELECT 'Menu ' || lpad(g::text, 3, '0'),
                'menu-' || lpad(g::text, 3, '0'),
                ''
         FROM generate_series(1, 45) AS g",
    )
    .await
    .expect("seed the menus");

    let first = client
        .get("/admin/appearance")
        .header("cookie", &cookie)
        .send()
        .await;
    first.assert_ok();
    let first = first.text();
    assert!(first.contains("Menu 001"), "the first menus are shown");
    assert!(
        !first.contains("Menu 021"),
        "the screen must not render every menu"
    );
    assert!(first.contains("Page 1 of 3"));

    let last = client
        .get("/admin/appearance?page=3")
        .header("cookie", &cookie)
        .send()
        .await;
    last.assert_ok();
    let last = last.text();
    assert!(last.contains("Menu 045"), "the tail is reachable");
    assert!(!last.contains("Menu 001"), "page three is not page one");
}

/// A menu assigned to the footer location is rendered there.
///
/// The Appearance screen has always offered `Footer` beside `Primary
/// navigation`, and nothing resolved it: an administrator could build a menu,
/// assign it, save successfully, and have visitors never see it.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_menu_assigned_to_the_footer_is_rendered() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Legal"), ("location", "footer")]))
        .send()
        .await
        .assert_status(303);
    let menu: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::menus::table
            .filter({{crate_name}}::schema::menus::location.eq("footer"))
            .select({{crate_name}}::schema::menus::id)
            .first(&mut conn)
            .await
            .expect("the menu")
    };
    client
        .post(&format!("/admin/appearance/menus/{menu}/items"))
        .header("cookie", &cookie)
        .form(&form(&[
            ("label", "Privacy"),
            ("url", "/privacy"),
            ("parent_id", ""),
        ]))
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok();
    let home = home.text();
    assert!(
        home.contains("Privacy") && home.contains("/privacy"),
        "a footer menu must reach the page it was assigned to:\n{home}"
    );
    assert!(
        home.contains(r#"aria-label="Footer""#),
        "and be labelled as navigation rather than loose links"
    );
}

/// `Menu::name` declares `#[validate(length(min = 1, max = 200))]`, but
/// `replace_menu_at_location` writes the row through a raw
/// `diesel::insert_into` that never runs the model's generated
/// `validator::Validate` — so `create_menu` was the only place left to
/// enforce it, and it did not. A blank (including whitespace-only, which the
/// browser's `required` attribute does not reject) or overlong name is now
/// refused at 422, with the "New menu" card's location choice preserved,
/// instead of being silently persisted — an empty name previously fell back
/// to a hashed slug and inserted a menu with a blank display name.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn an_invalid_menu_name_is_refused_and_redisplayed() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for name in ["   ", &"x".repeat(201)] {
        let resp = client
            .post("/admin/appearance/menus")
            .header("cookie", &cookie)
            .form(&form(&[("name", name), ("location", "primary")]))
            .send()
            .await;
        resp.assert_status(422);
        assert!(
            resp.header("location").is_none(),
            "a rejected submission must not redirect"
        );
        resp.assert_body_contains("must be between 1 and 200 characters")
            .assert_body_contains(r#"value="primary" selected"#);
    }

    let count: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::menus::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(count, 0, "neither invalid name may be persisted");
}

/// A refused menu item or widget is redisplayed in its own card, not replaced
/// by the generic error page.
///
/// `create_menu_item` and `create_widget` reported every refusal — a blank
/// label (which `required` does not reject when it is whitespace), a parent
/// that vanished since the form was rendered, a full sidebar — by returning
/// the error, so the administrator lost the whole Appearance screen and
/// everything typed into the card. Each is now a 422 that keeps the values and
/// puts the reason (`role="alert"`) inside the card it belongs to.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_refused_menu_item_or_widget_is_redisplayed_with_its_input() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Main"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);

    // Blank label: the URL the administrator typed survives.
    let blank = client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[("label", "   "), ("url", "/keep-me")]))
        .send()
        .await;
    blank.assert_status(422);
    assert!(blank.header("location").is_none());
    blank
        .assert_body_contains("A menu item needs a label")
        .assert_body_contains(r#"role="alert""#)
        .assert_body_contains(r#"value="/keep-me""#)
        .assert_body_contains("autofocus");

    // A parent that does not exist (deleted in another tab) is refused with the
    // label and URL intact.
    let stale = client
        .post("/admin/appearance/menus/1/items")
        .header("cookie", &cookie)
        .form(&form(&[
            ("label", "Products"),
            ("url", "/products"),
            ("parent_id", "999"),
        ]))
        .send()
        .await;
    stale.assert_status(422);
    stale
        .assert_body_contains("can only nest under a top-level item")
        .assert_body_contains(r#"value="Products""#)
        .assert_body_contains(r#"value="/products""#);

    // An oversized widget title: kind, text and position survive.
    let long_title = client
        .post("/admin/appearance/widgets")
        .header("cookie", &cookie)
        .form(&form(&[
            ("kind", "text"),
            ("title", &"t".repeat(201)),
            ("text", "Keep this blurb."),
            ("position", "7"),
        ]))
        .send()
        .await;
    long_title.assert_status(422);
    long_title
        .assert_body_contains("A widget title must be at most 200 characters")
        .assert_body_contains(r#"role="alert""#)
        .assert_body_contains("Keep this blurb.")
        .assert_body_contains(r#"value="7""#)
        .assert_body_contains(r#"value="text" selected"#);

    // A full sidebar: the refusal is the store's own message, shown in the card.
    for _ in 0..30 {
        client
            .post("/admin/appearance/widgets")
            .header("cookie", &cookie)
            .form(&form(&[("kind", "text"), ("text", "x"), ("position", "0")]))
            .send()
            .await
            .assert_status(303);
    }
    let full = client
        .post("/admin/appearance/widgets")
        .header("cookie", &cookie)
        .form(&form(&[("kind", "text"), ("text", "One too many.")]))
        .send()
        .await;
    full.assert_status(422);
    full.assert_body_contains("Remove one before adding another")
        .assert_body_contains("One too many.");

    let (items, widgets): (i64, i64) = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        (
            {{crate_name}}::schema::menu_items::table
                .count()
                .get_result(&mut conn)
                .await
                .expect("item count"),
            {{crate_name}}::schema::widgets::table
                .count()
                .get_result(&mut conn)
                .await
                .expect("widget count"),
        )
    };
    assert_eq!(items, 0, "no refused item may be stored");
    assert_eq!(widgets, 30, "only the widgets that fit were stored");
}

/// A refused item is redisplayed beside its own menu even when that menu is
/// not on the first page of the Appearance screen — the page is resolved from
/// the menu, not from the (possibly stale) page the form was rendered on.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_refused_item_on_a_later_menu_page_still_shows_its_message() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for n in 1..=21 {
        client
            .post("/admin/appearance/menus")
            .header("cookie", &cookie)
            .form(&form(&[
                ("name", &format!("Menu {n:02}")),
                ("location", ""),
            ]))
            .send()
            .await
            .assert_status(303);
    }

    // Menu 21 is id 21 and sorts last: page 2 at 20 menus per page.
    let refused = client
        .post("/admin/appearance/menus/21/items")
        .header("cookie", &cookie)
        .form(&form(&[("label", " "), ("url", "/kept")]))
        .send()
        .await;
    refused.assert_status(422);
    refused
        .assert_body_contains("A menu item needs a label")
        .assert_body_contains("Menu 21")
        .assert_body_contains(r#"value="/kept""#);
}

/// Only one menu can hold a theme location, under concurrency.
///
/// The replacement cleared the incumbent and inserted, with nothing
/// serializing the two — so two administrators assigning `primary` at once
/// each cleared what they saw and both committed, after which the renderer
/// picked one of two with no defined ordering.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn only_one_menu_can_hold_a_location() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    for name in ["First", "Second", "Third"] {
        client
            .post("/admin/appearance/menus")
            .header("cookie", &cookie)
            .form(&form(&[("name", name), ("location", "primary")]))
            .send()
            .await
            .assert_status(303);
    }

    let holders: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::menus::table
            .filter({{crate_name}}::schema::menus::location.eq("primary"))
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(holders, 1, "the location has exactly one holder");

    // The database enforces it, not only the application: a direct write that
    // skips `replace_menu_at_location` is refused.
    let refused = try_execute(
        TestDb::shared().await,
        "UPDATE menus SET location = 'primary' WHERE name = 'First'",
    )
    .await;
    assert!(
        refused.is_err(),
        "a second holder must be impossible to store at all"
    );
}

/// A menu item whose target stops being public disappears from the nav.
///
/// A menu names a post by id, and that post can be drafted, scheduled, made
/// private or trashed afterwards — the menu has no idea. Every page of the site
/// carried a link to a 404 until somebody noticed and edited the menu by hand.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_menu_item_pointing_at_hidden_content_is_not_rendered() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;
    let post_id = create_post(&client, &cookie, "Announcement", "Body.", "publish").await;

    client
        .post("/admin/appearance/menus")
        .header("cookie", &cookie)
        .form(&form(&[("name", "Primary"), ("location", "primary")]))
        .send()
        .await
        .assert_status(303);
    let menu: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::menus::table
            .select({{crate_name}}::schema::menus::id)
            .first(&mut conn)
            .await
            .expect("the menu")
    };
    for fields in [
        vec![("label", "News"), ("post_id", &post_id.to_string()[..])],
        vec![("label", "Elsewhere"), ("url", "https://example.com/x")],
    ] {
        let mut all = fields.clone();
        all.push(("parent_id", ""));
        client
            .post(&format!("/admin/appearance/menus/{menu}/items"))
            .header("cookie", &cookie)
            .form(&form(&all))
            .send()
            .await
            .assert_status(303);
    }

    // While it is published, it is in the nav.
    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok();
    assert!(home.text().contains("News"), "a live target is linked");

    // Unpublish it. The link must go, and the rest of the menu must stay.
    client
        .post(&format!("/admin/content/post/{post_id}/status?to=draft"))
        .header("cookie", &cookie)
        .send()
        .await
        .assert_status(303);

    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok();
    let home = home.text();
    assert!(
        !home.contains(">News<"),
        "a menu item pointing at hidden content must not render a dead link:\n{home}"
    );
    assert!(
        home.contains("Elsewhere"),
        "and the rest of the menu is untouched"
    );
}

/// The public sidebar renders a bounded number of widgets.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_sidebar_renders_a_bounded_number_of_widgets() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    try_execute(
        TestDb::shared().await,
        "INSERT INTO widgets (sidebar, kind, title, settings, position)
         SELECT 'primary', 'text', 'Widget ' || lpad(g::text, 3, '0'),
                '{\"text\": \"Body.\"}'::jsonb, g
         FROM generate_series(1, 50) AS g",
    )
    .await
    .expect("seed the widgets");

    sign_out(&client);
    let home = client.get("/").send().await;
    home.assert_ok();
    let home = home.text();
    assert!(home.contains("Widget 001"), "the first widgets render");
    assert!(
        !home.contains("Widget 031"),
        "the sidebar must not render every widget somebody has placed"
    );

    // The Appearance screen shows the same set, so what an administrator
    // manages is what visitors see.
    let screen = client
        .get("/admin/appearance")
        .header("cookie", &cookie)
        .send()
        .await;
    screen.assert_ok();
    let screen = screen.text();
    assert!(screen.contains("Widget 001"));
    assert!(!screen.contains("Widget 031"));
}

/// A widget's title and body are capped.
///
/// A sidebar widget renders on *every* public page, so its size is paid
/// site-wide rather than on the one page that carries it — and the model
/// declares no length rule, so the form's `maxlength` was the whole defence
/// against a body bounded only by the request limit.
#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn a_widget_cannot_carry_an_unbounded_title_or_body() {
    let client = db_client().await;
    let cookie = register(&client, "owner").await;

    let refused = client
        .post("/admin/appearance/widgets")
        .header("cookie", &cookie)
        .form(&form(&[
            ("kind", "text"),
            ("title", &"t".repeat(201)),
            ("text", "Body."),
            ("position", "0"),
        ]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "an oversized title must be refused: {}",
        refused.text()
    );

    let refused = client
        .post("/admin/appearance/widgets")
        .header("cookie", &cookie)
        .form(&form(&[
            ("kind", "text"),
            ("title", "About"),
            ("text", &"x".repeat(10_001)),
            ("position", "0"),
        ]))
        .send()
        .await;
    assert_eq!(
        refused.status,
        422,
        "an oversized body must be refused: {}",
        refused.text()
    );

    let placed: i64 = {
        use diesel::prelude::*;
        use diesel_async::RunQueryDsl;
        let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
        {{crate_name}}::schema::widgets::table
            .count()
            .get_result(&mut conn)
            .await
            .expect("the count")
    };
    assert_eq!(placed, 0, "neither refused submission may have been stored");

    // At the cap, both still save — the bound is the stated one.
    client
        .post("/admin/appearance/widgets")
        .header("cookie", &cookie)
        .form(&form(&[
            ("kind", "text"),
            ("title", &"t".repeat(200)),
            ("text", &"x".repeat(10_000)),
            ("position", "0"),
        ]))
        .send()
        .await
        .assert_status(303);
}
