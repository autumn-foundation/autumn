//! Fixtures and helpers that the test modules share.

pub use autumn_web::config::AutumnConfig;

pub use autumn_web::test::{TestApp, TestClient, TestDb, TestResponse};

/// The real migration, so the test schema can never drift from the shipped one.
pub const MIGRATION_SQL: &str =
    include_str!("../../migrations/20260908005714_create_content_schema/up.sql");

/// The application's real route table — the same one `main` mounts.
pub fn app_routes() -> Vec<autumn_web::Route> {
    {{crate_name}}::all_routes()
}

/// URL-encode form pairs.
///
/// `TestRequest::form` takes an already-encoded body, and these tests submit
/// values containing spaces, commas and `%` — encoding by hand once here is
/// safer than remembering to escape at twenty call sites.
pub fn form(pairs: &[(&str, &str)]) -> String {
    fn encode(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        for byte in value.as_bytes() {
            match byte {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                    out.push(*byte as char);
                }
                b' ' => out.push('+'),
                other => out.push_str(&format!("%{other:02X}")),
            }
        }
        out
    }
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", encode(key), encode(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Every route source, for the scans below. One list, so a new module cannot
/// be added to one gate and forgotten by the other.
pub fn route_sources() -> &'static [(&'static str, &'static str)] {
    &[
        ("routes/site.rs", include_str!("../../src/routes/site.rs")),
        ("routes/auth.rs", include_str!("../../src/routes/auth.rs")),
        ("routes/front.rs", include_str!("../../src/routes/front.rs")),
        (
            "routes/comments.rs",
            include_str!("../../src/routes/comments.rs"),
        ),
        (
            "routes/admin/mod.rs",
            include_str!("../../src/routes/admin/mod.rs"),
        ),
        (
            "routes/admin/posts.rs",
            include_str!("../../src/routes/admin/posts.rs"),
        ),
        (
            "routes/admin/terms.rs",
            include_str!("../../src/routes/admin/terms.rs"),
        ),
        (
            "routes/admin/comments.rs",
            include_str!("../../src/routes/admin/comments.rs"),
        ),
        (
            "routes/admin/media.rs",
            include_str!("../../src/routes/admin/media.rs"),
        ),
        (
            "routes/admin/users.rs",
            include_str!("../../src/routes/admin/users.rs"),
        ),
        (
            "routes/admin/settings.rs",
            include_str!("../../src/routes/admin/settings.rs"),
        ),
        (
            "routes/admin/appearance.rs",
            include_str!("../../src/routes/admin/appearance.rs"),
        ),
        (
            "routes/admin/tools.rs",
            include_str!("../../src/routes/admin/tools.rs"),
        ),
        ("theme.rs", include_str!("../../src/theme.rs")),
    ]
}

/// Split the migration into individual statements.
///
/// `TestDb::execute_sql` prepares what it is given, and Postgres refuses
/// multiple commands in one prepared statement — passing the whole file makes
/// every Docker test in the suite fail with "cannot insert multiple commands
/// into a prepared statement". `examples/teams` shipped exactly that bug for
/// months; this is the fix, applied up front.
pub fn migration_statements() -> Vec<String> {
    // Comments are stripped BEFORE splitting, not after. A prose comment in the
    // migration contains a semicolon ("…no application code; `#[searchable]`…"),
    // and splitting first turns the rest of that sentence into a statement of
    // its own — which fails with `syntax error at or near "\`#"`. This ordering
    // is the whole subtlety in this function.
    //
    // It still assumes no statement contains a semicolon inside a string
    // literal or a `$$`-quoted body; this migration has neither, and a
    // migration that grows one needs a real parser rather than a patch here.
    let without_comments: String = MIGRATION_SQL
        .lines()
        .filter(|line| !line.trim_start().starts_with("--"))
        .collect::<Vec<_>>()
        .join("\n");

    without_comments
        .split(';')
        .map(|statement| statement.trim().to_owned())
        .filter(|statement| !statement.is_empty())
        .collect()
}

/// Apply one statement, returning the error instead of panicking.
///
/// `TestDb::execute_sql` panics on failure, which is the right default but
/// makes the version probe below impossible.
pub async fn try_execute(db: &TestDb, sql: &str) -> Result<(), String> {
    use diesel_async::RunQueryDsl;
    let mut conn = db.pool().get().await.expect("pool connection");
    diesel::sql_query(sql)
        .execute(&mut conn)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// Apply the migration exactly once per test process.
///
/// `TestDb::shared()` hands every test the *same* container, so running the
/// DDL per test fails the second one with `relation "users" already exists`.
/// Rewriting the migration to say `IF NOT EXISTS` would be the other fix and is
/// worse: it would make the committed migration lie about being idempotent when
/// it is not, to serve a test-only need.
pub static SCHEMA: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

/// Recreate the `search_vector` column with a trigger, for servers older than
/// PostgreSQL 12. See the call site for why this lives in the test harness.
pub async fn apply_search_vector_fallback(db: &TestDb) {
    db.execute_sql("ALTER TABLE posts ADD COLUMN search_vector tsvector")
        .await;
    db.execute_sql(
        "CREATE FUNCTION posts_search_vector_refresh() RETURNS trigger AS $$
         BEGIN
             NEW.search_vector :=
                 setweight(to_tsvector('english'::regconfig, coalesce(NEW.title, '')), 'A') ||
                 setweight(to_tsvector('english'::regconfig, coalesce(NEW.excerpt, '')), 'B') ||
                 setweight(to_tsvector('english'::regconfig, coalesce(NEW.body, '')), 'C');
             RETURN NEW;
         END
         $$ LANGUAGE plpgsql",
    )
    .await;
    db.execute_sql(
        "CREATE TRIGGER posts_search_vector_trigger BEFORE INSERT OR UPDATE ON posts
         FOR EACH ROW EXECUTE PROCEDURE posts_search_vector_refresh()",
    )
    .await;
}

/// A migrated, truncated, CSRF-disabled client.
pub async fn db_client() -> TestClient {
    let db = TestDb::shared().await;
    SCHEMA
        .get_or_init(|| async {
            for statement in migration_statements() {
                // `GENERATED ALWAYS AS (…) STORED` needs PostgreSQL 12, and
                // `TestDb` pins `postgres:11-alpine` (testcontainers-modules'
                // default tag). The migration is NOT wrong — `docker-compose.yml`
                // runs Postgres 16, and the framework's own `#[searchable]`
                // generator emits this exact construct (see
                // `examples/wiki/migrations/…_add_search_to_pages`). So the
                // fallback belongs here, in the harness, rather than degrading
                // the shipped migration to suit an EOL server.
                //
                // The fallback produces the *same column with the same
                // contents* via a trigger, so `search()` is genuinely exercised
                // rather than skipped — the FTS test would otherwise be the one
                // test that never ran.
                if let Err(error) = try_execute(db, &statement).await {
                    let is_generated_column = statement.contains("GENERATED ALWAYS AS");
                    assert!(
                        is_generated_column,
                        "migration statement failed: {error}\nSQL: {statement}"
                    );
                    apply_search_vector_fallback(db).await;
                }
            }
        })
        .await;
    db.execute_sql(
        "TRUNCATE users, options, attachments, posts, post_meta, terms, post_terms, \
         revisions, comments, menus, menu_items, widgets RESTART IDENTITY CASCADE",
    )
    .await;

    // The settings read is memoized per *process*, so truncating `options`
    // alone does not reset it: a test that changes a setting keeps changing it
    // for every test that runs afterwards. That surfaced as an unrelated
    // failure — a test configuring a front page left `/` rendering that single
    // post for everything after it — and the same shape once disabled guest
    // comments suite-wide. Invalidating through the app's own mechanism is what
    // makes each test start from the shipped defaults.
    assert!(
        {{crate_name}}::repositories::PgSiteOptionRepository::invalidate_declared_caches(),
        "the test cache backend cannot invalidate by namespace, so settings would leak \
         between tests"
    );

    // Registrations are process-global; the real `main` calls this too, so the
    // test app and the shipped app see the same post types and shortcodes.
    {{crate_name}}::bootstrap();

    // The forms post normally; disabling CSRF keeps the tests from having to
    // scrape a hidden token out of every rendered page.
    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = false;
    // `SubmitTokenLayer` is the same story: the registration form carries a
    // one-time token that the tests would otherwise have to round-trip.
    config.security.submit_token.enabled = false;
    // A `TestClient` request has no TCP peer, and `__check_throttle` bypasses a
    // caller it cannot identify — so a `#[throttle(key = "ip")]` route is
    // unreachable from a test unless the address arrives in a header. This
    // makes `X-Forwarded-For` that address. It changes nothing for a request
    // that sends no such header (still no peer, still bypassed), so only the
    // test that deliberately sets one is throttled; the global limiter stays
    // off.
    config.security.rate_limit.trust_forwarded_headers = true;

    TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .build()
}

/// A client with CSRF **enabled**, unlike [`db_client`].
///
/// `TestApp::new()` disables CSRF by default, so the rest of this suite never
/// exercises it — which is exactly how every form in this application once came
/// to carry a hidden field named `_csrf_token` while `CsrfLayer` scans for the
/// configured `security.csrf.form_field` (default `_csrf`). Every POST would
/// have 403'd in production and no test would have noticed.
pub async fn csrf_client() -> TestClient {
    let db = TestDb::shared().await;
    SCHEMA
        .get_or_init(|| async {
            for statement in migration_statements() {
                if try_execute(db, &statement).await.is_err() {
                    apply_search_vector_fallback(db).await;
                }
            }
        })
        .await;
    db.execute_sql(
        "TRUNCATE users, options, attachments, posts, post_meta, terms, post_terms, \
         revisions, comments, menus, menu_items, widgets RESTART IDENTITY CASCADE",
    )
    .await;

    // The settings read is memoized per *process*, so truncating `options`
    // alone does not reset it: a test that changes a setting keeps changing it
    // for every test that runs afterwards. That surfaced as an unrelated
    // failure — a test configuring a front page left `/` rendering that single
    // post for everything after it — and the same shape once disabled guest
    // comments suite-wide. Invalidating through the app's own mechanism is what
    // makes each test start from the shipped defaults.
    assert!(
        {{crate_name}}::repositories::PgSiteOptionRepository::invalidate_declared_caches(),
        "the test cache backend cannot invalidate by namespace, so settings would leak \
         between tests"
    );
    {{crate_name}}::bootstrap();

    let mut config = AutumnConfig::default();
    config.security.csrf.enabled = true;
    TestApp::new()
        .routes(app_routes())
        .config(config)
        .with_db(db.pool())
        .build()
}

/// Pull the value of the hidden CSRF input out of a rendered form.
///
/// Deliberately reads the **name** from the markup rather than assuming
/// `_csrf`: that assumption is the bug this test exists to catch.
pub fn scrape_csrf(html: &str) -> (String, String) {
    let marker = r#"<input type="hidden" name=""#;
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("no hidden CSRF input in the rendered form:\n{html}"))
        + marker.len();
    let rest = &html[start..];
    let name_end = rest.find('"').expect("field name is quoted");
    let name = rest[..name_end].to_owned();

    let value_marker = r#" value=""#;
    let value_start =
        rest.find(value_marker).expect("hidden input has a value") + value_marker.len();
    let value_rest = &rest[value_start..];
    let value_end = value_rest.find('"').expect("value is quoted");
    (name, value_rest[..value_end].to_owned())
}

/// The `name=value` pair from a response's session cookie.
pub fn session_cookie(resp: &TestResponse) -> String {
    resp.header("set-cookie")
        .expect("an authenticating response sets a session cookie")
        .split(';')
        .next()
        .expect("cookie has a name=value pair")
        .to_owned()
}

/// Make the client anonymous.
///
/// `TestClient` carries a cookie jar and replays it automatically, so a plain
/// `client.get(...)` after a registration is still signed in. Every assertion
/// about what a *visitor* can see has to clear it first — without this, the
/// draft-visibility and password-protection tests pass for the wrong reason.
pub fn sign_out(client: &TestClient) {
    client.log_out();
}

/// Register an account. The first one created owns the site.
/// Sign an existing account in, returning its fresh session cookie.
///
/// `register` rotates the session, so a cookie captured before a second account
/// registers is stale — the request lands signed out and the admin screens
/// redirect to the login form. Tests that need two accounts and then act as the
/// first one come back through here.
pub async fn sign_in(client: &TestClient, username: &str) -> String {
    let resp = client
        .post("/login")
        .form(&form(&[
            ("username", username),
            ("password", "correct-horse-battery-staple"),
        ]))
        .send()
        .await;
    assert_eq!(
        resp.status,
        303,
        "sign-in should redirect; body was: {}",
        resp.text()
    );
    session_cookie(&resp)
}

pub async fn register(client: &TestClient, username: &str) -> String {
    let email = format!("{username}@example.com");
    let resp = client
        .post("/register")
        .form(&form(&[
            ("username", username),
            ("email", &email),
            ("password", "correct-horse-battery-staple"),
        ]))
        .send()
        .await;
    assert_eq!(
        resp.status,
        303,
        "registration should redirect; body was: {}",
        resp.text()
    );
    session_cookie(&resp)
}

/// The settings form, filled with the shipped defaults, with `overrides` applied.
///
/// Posting a partial settings form is a trap: `comment_moderation` and
/// `allow_guest_comments` are `Option<String>`, so a browser omits them when
/// unchecked and the handler reads *absent* as *off*. A test that names only
/// the field it cares about therefore silently disables guest comments — and
/// because the settings read is memoized per process, it does so for every test
/// that runs after it, in a way that looks like an unrelated failure. Building
/// from the defaults here means a test can only change what it names.
pub fn settings_form(overrides: &[(&str, &str)]) -> String {
    let mut fields: Vec<(&str, &str)> = vec![
        ("site_title", "Test Site"),
        ("tagline", ""),
        ("permalink_structure", "day_and_name"),
        ("posts_per_page", "10"),
        ("default_comment_status", "open"),
        ("comment_moderation", "on"),
        ("allow_guest_comments", "on"),
        ("active_theme", "default"),
        ("date_format", "%B %-d, %Y"),
        ("timezone", "UTC"),
    ];
    for (key, value) in overrides {
        match fields.iter_mut().find(|(k, _)| k == key) {
            Some(slot) => slot.1 = value,
            None => fields.push((key, value)),
        }
    }
    form(&fields)
}

/// Upload an export file to the importer.
///
/// The endpoint takes a multipart file rather than a URL-encoded field: form
/// encoding turned every quote and brace into a three-byte escape, so a backup
/// roughly a third of the request limit already exceeded it and the CMS could
/// not restore its own export.
pub async fn import_export(client: &TestClient, cookie: &str, payload: &str) -> TestResponse {
    const BOUNDARY: &str = "----cmsimport";
    let body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"payload\"; \
         filename=\"export.json\"\r\nContent-Type: application/json\r\n\r\n\
         {payload}\r\n--{BOUNDARY}--\r\n"
    );
    client
        .post("/admin/tools/import")
        .header("cookie", cookie)
        .header(
            "content-type",
            &format!("multipart/form-data; boundary={BOUNDARY}"),
        )
        .body(body)
        .send()
        .await
}

/// The post's current `lock_version`, read directly from the database.
///
/// Split out from [`edit_form`] so a staleness test can capture a version
/// stamp *before* a later request changes it — `edit_form` always reads the
/// current value, which is right for every ordinary test but cannot express
/// "the form this stale request carries."
pub async fn lock_version_of(id: i64) -> i32 {
    use diesel::prelude::*;
    use diesel_async::RunQueryDsl;
    let mut conn = TestDb::shared().await.pool().get().await.expect("conn");
    {{crate_name}}::schema::posts::table
        .find(id)
        .select({{crate_name}}::schema::posts::lock_version)
        .first::<i32>(&mut conn)
        .await
        .expect("the post")
}

/// Encode an editor form, stamping the post's current `lock_version`.
///
/// The editor renders that hidden field on every edit and the update handler
/// requires it, so a test that omits it is exercising a request the UI cannot
/// make — and, before the check existed, one that silently skipped the
/// stale-edit guard.
pub async fn edit_form(id: &impl std::fmt::Display, fields: &[(&str, &str)]) -> String {
    let id: i64 = id.to_string().parse().expect("a post id");
    let version = lock_version_of(id).await.to_string();
    let mut all: Vec<(&str, &str)> = fields.to_vec();
    all.push(("lock_version", version.as_str()));
    form(&all)
}

/// Create a post through the admin editor and return its id.
pub async fn create_post(
    client: &TestClient,
    cookie: &str,
    title: &str,
    body: &str,
    status: &str,
) -> i64 {
    let resp = client
        .post("/admin/content/post")
        .header("cookie", cookie)
        .form(&form(&[
            ("title", title),
            ("slug", ""),
            ("excerpt", ""),
            ("body", body),
            ("status", status),
            ("password", ""),
            ("taxonomy_names[post_tag]", ""),
            // Browsers omit an unchecked checkbox entirely, so the handler
            // reads an absent `comment_status` as "closed". The real editor
            // renders this box checked; the fixture has to say so too.
            ("comment_status", "open"),
        ]))
        .send()
        .await;
    assert_eq!(resp.status, 303, "create should redirect: {}", resp.text());
    resp.header("location")
        .expect("redirect to the editor")
        .rsplit('/')
        .next()
        .expect("id is the last path segment")
        .parse()
        .expect("id is numeric")
}

/// Every file under `root`, recursively.
pub fn count_files(root: &std::path::Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| {
            let path = entry.path();
            if path.is_dir() { count_files(&path) } else { 1 }
        })
        .sum()
}

/// Poll until some backend is waiting on a lock, and return its pid.
///
/// A row-level wait shows up as an ungranted lock on the *transaction* holding
/// the row, not on the relation — filtering to relation locks finds nothing
/// however long you poll.
pub async fn wait_for_a_blocked_backend() -> i32 {
    use diesel_async::RunQueryDsl;

    #[derive(diesel::QueryableByName)]
    struct Pid {
        #[diesel(sql_type = diesel::sql_types::Integer)]
        pid: i32,
    }
    for _ in 0..100 {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut probe = TestDb::shared().await.pool().get().await.expect("conn");
        let waiting: Vec<Pid> = diesel::sql_query(
            "SELECT pid FROM pg_locks WHERE NOT granted AND pid <> pg_backend_pid()",
        )
        .load(&mut probe)
        .await
        .expect("pg_locks");
        if let Some(found) = waiting.into_iter().next() {
            return found.pid;
        }
    }
    panic!("nothing blocked on a lock");
}

/// How many granted locks of `mode` a backend holds on `relation`.
pub async fn granted_locks(pid: i32, relation: &str, mode: &str) -> i64 {
    use diesel_async::RunQueryDsl;

    #[derive(diesel::QueryableByName)]
    struct Count {
        #[diesel(sql_type = diesel::sql_types::BigInt)]
        n: i64,
    }
    let mut probe = TestDb::shared().await.pool().get().await.expect("conn");
    let rows: Vec<Count> = diesel::sql_query(format!(
        "SELECT count(*) AS n
         FROM pg_locks l JOIN pg_class c ON c.oid = l.relation
         WHERE l.pid = {pid} AND l.granted
           AND c.relname = '{relation}' AND l.mode = '{mode}'"
    ))
    .load(&mut probe)
    .await
    .expect("pg_locks");
    rows.into_iter().next().map_or(0, |row| row.n)
}

/// Create a page through the admin editor and return its id.
pub async fn create_page(client: &TestClient, cookie: &str, title: &str) -> i64 {
    let resp = client
        .post("/admin/content/page")
        .header("cookie", cookie)
        .form(&form(&[
            ("title", title),
            ("slug", ""),
            ("excerpt", ""),
            ("body", "Body."),
            ("status", "publish"),
            ("password", ""),
        ]))
        .send()
        .await;
    assert_eq!(resp.status, 303, "create should redirect: {}", resp.text());
    resp.header("location")
        .expect("redirect to the editor")
        .rsplit('/')
        .next()
        .expect("id is the last path segment")
        .parse()
        .expect("id is numeric")
}
