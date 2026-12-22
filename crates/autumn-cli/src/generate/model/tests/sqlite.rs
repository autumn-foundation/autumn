//! `SQLite` backend awareness.

use super::*;

// ── SQLite backend awareness (issue #1614) ─────────────────────────

/// Null the database-URL environment variables so backend detection reads
/// the temp project's `autumn.toml` deterministically (a stray real
/// `DATABASE_URL` in the dev/CI environment would otherwise win).
fn with_no_db_env<R>(f: impl FnOnce() -> R) -> R {
    temp_env::with_vars(
        [
            ("AUTUMN_DATABASE__PRIMARY_URL", None::<&str>),
            ("AUTUMN_DATABASE__URL", None::<&str>),
            ("DATABASE_URL", None::<&str>),
        ],
        f,
    )
}

fn project_with_db_url(url: &str) -> TempDir {
    let tmp = project();
    fs::write(
        tmp.path().join("autumn.toml"),
        format!("[database]\nprimary_url = \"{url}\"\n"),
    )
    .unwrap();
    tmp
}

/// A `sqlite://` app emits `SQLite`-valid `CREATE TABLE` DDL and diesel schema
/// types — no Postgres-only output that would break on `SQLite` (AC #4).
#[test]
fn sqlite_app_emits_sqlite_migration_ddl() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let plan = plan_model(
            tmp.path(),
            "Post",
            &[
                "title:String".into(),
                "views:i64".into(),
                "naive:NaiveDateTime".into(),
            ],
            "20260427000000",
        )
        .unwrap();
        plan.execute(Flags::default()).unwrap();

        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(
            up.contains("id INTEGER PRIMARY KEY AUTOINCREMENT"),
            "up.sql: {up}"
        );
        assert!(up.contains("title TEXT NOT NULL"), "up.sql: {up}");
        assert!(up.contains("views INTEGER NOT NULL"), "up.sql: {up}");
        assert!(up.contains("naive TEXT NOT NULL"), "up.sql: {up}");
        assert!(
            up.contains("created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP"),
            "up.sql: {up}"
        );
        // No Postgres-only DDL may leak into a SQLite migration.
        for leak in ["BIGSERIAL", "TIMESTAMPTZ", "NOW()", "JSONB", "BIGINT"] {
            assert!(!up.contains(leak), "SQLite up.sql leaked `{leak}`: {up}");
        }

        let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
        // `NaiveDateTime` uses the core, ungated `Timestamp` sql-type.
        assert!(schema.contains("naive -> Timestamp,"), "schema: {schema}");
        // This model declares only a `NaiveDateTime` field, so no
        // timestamptz sql-type of any spelling (the Postgres-only
        // `Timestamptz` or the SQLite `TimestamptzSqlite` that a
        // `DateTime` (`Timestamp`) field would emit, #1924) may appear here.
        assert!(
            !schema.contains("Timestamptz"),
            "SQLite schema.rs leaked a timestamptz sql-type: {schema}"
        );
        assert!(
            !schema.contains("Jsonb"),
            "SQLite schema.rs leaked `Jsonb`: {schema}"
        );
    });
}

/// One `TEXT` cell, read with `sql_query`.
#[derive(diesel::QueryableByName)]
struct TextCell {
    #[diesel(sql_type = diesel::sql_types::Text)]
    sql: String,
}

/// The `CREATE TABLE` text of `products`, as `SQLite` stores it.
fn products_sql(conn: &mut diesel::SqliteConnection) -> String {
    use diesel::RunQueryDsl as _;
    let rows: Vec<TextCell> =
        diesel::sql_query("SELECT sql FROM sqlite_master WHERE name = 'products'")
            .load(conn)
            .expect("read sqlite_master");
    rows.into_iter().next().expect("products exists").sql
}

/// Whether `products` accepts a row with the SQL literal `price`.
fn insert_price(conn: &mut diesel::SqliteConnection, price: &str) -> bool {
    use diesel::connection::SimpleConnection as _;
    conn.batch_execute(&format!(
        "INSERT INTO products (title, price) VALUES ('x', {price});"
    ))
    .is_ok()
}

/// `products` has the generator `CHECK` for `price decimal{10,2}` byte for
/// byte, and the `CHECK` rejects each value of the generator test.
fn assert_price_check_holds(conn: &mut diesel::SqliteConnection, when: &str) {
    use crate::generate::schema_edit::{SQLITE_DECIMAL_10_2_REJECTS, sqlite_decimal_check};
    assert!(
        products_sql(conn).contains(&sqlite_decimal_check("price", 10, 2)),
        "{when}: the table has no generator CHECK"
    );
    for value in SQLITE_DECIMAL_10_2_REJECTS {
        assert!(
            !insert_price(conn, &format!("'{value}'")),
            "{when}: the CHECK accepts '{value}'"
        );
    }
    assert!(
        !insert_price(conn, "x'31392e3939'"),
        "{when}: the CHECK accepts a blob"
    );
}

/// #2598 round trip. The generator writes a `decimal{10,2}` table on
/// `SQLite`. The baseline comes from the real database, as `--dev-url` and
/// `schema pull` read it, so `price` is plain `TEXT`. The declarative lane
/// finds no diff. A rebuild for a different change, and its rollback, keep
/// the generator `CHECK`. The rebuilt table rejects the values that the
/// `CHECK` rejects.
#[test]
fn sqlite_decimal_check_survives_a_declarative_rebuild() {
    use crate::schema::diff::{
        DiffOptions, SchemaChange, SchemaContext, diff_schema, emit_down_sql_with_context,
        emit_up_sql_with_context, guard_plan,
    };
    use crate::schema::introspect::introspect_sqlite_conn;
    use crate::schema::parse::parse_models_path;
    use autumn_schema_core::Backend;
    use diesel::connection::SimpleConnection as _;
    use diesel::prelude::*;

    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        plan_model(
            tmp.path(),
            "Product",
            &["title:String".into(), "price:decimal{10,2}".into()],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .expect("execute");

        let generated_up = fs::read_dir(tmp.path().join("migrations"))
            .expect("migrations dir")
            .map(|entry| entry.expect("entry").path().join("up.sql"))
            .find(|path| path.exists())
            .expect("the generator wrote an up.sql");
        let mut conn = SqliteConnection::establish(":memory:").expect("in-memory sqlite");
        conn.batch_execute(&fs::read_to_string(generated_up).expect("read up.sql"))
            .expect("apply the generated migration");
        conn.batch_execute("INSERT INTO products (title, price) VALUES ('a', '19.99');")
            .expect("seed a row");
        assert_price_check_holds(&mut conn, "after the generator");

        // Mark the model `managed`, so that the declarative lane reads it.
        let models = tmp.path().join("src/models");
        let model_path = models.join("product.rs");
        let model = fs::read_to_string(&model_path).expect("read model");
        assert!(model.contains("#[autumn_web::model]\n"), "{model}");
        let model = model.replace("#[autumn_web::model]\n", "#[autumn_web::model(managed)]\n");
        fs::write(&model_path, &model).expect("mark the model managed");
        let desired = parse_models_path(&models, Backend::Sqlite).expect("parse models");
        assert!(desired.diagnostics.is_empty(), "{:?}", desired.diagnostics);
        let baseline = introspect_sqlite_conn(&mut conn).expect("introspect");
        let clean = diff_schema(&baseline, &desired, DiffOptions::default());
        assert!(
            clean.changes.is_empty(),
            "the generator table and the model have a diff: {:?}",
            clean.changes
        );

        // A different change. SQLite applies it only with a rebuild.
        assert!(model.contains("pub title: String,"), "{model}");
        fs::write(
            &model_path,
            model.replace("pub title: String,", "pub title: Option<String>,"),
        )
        .expect("edit model");
        let desired = parse_models_path(&models, Backend::Sqlite).expect("parse models");
        let plan = diff_schema(&baseline, &desired, DiffOptions::default());
        assert!(
            matches!(
                plan.changes.as_slice(),
                [SchemaChange::DropNotNull { column, .. }] if column == "title"
            ),
            "{:?}",
            plan.changes
        );
        guard_plan(&plan, DiffOptions::default()).expect("guard");
        let ctx = SchemaContext::from_tables(&desired.tables, &baseline);
        let up = emit_up_sql_with_context(&plan, &ctx).expect("emit up");
        assert!(
            up.contains("writes a new decimal CHECK for column(s) price."),
            "the up SQL has no advisory: {up}"
        );
        conn.batch_execute(&up).expect("apply the rebuild");
        assert_price_check_holds(&mut conn, "after the rebuild");
        assert!(insert_price(&mut conn, "'0.5'"), "the CHECK rejects '0.5'");

        let down = emit_down_sql_with_context(&plan, &ctx).expect("emit down");
        conn.batch_execute(&down).expect("apply the rollback");
        assert_price_check_holds(&mut conn, "after the rollback");
        let titles: Vec<TextCell> =
            diesel::sql_query("SELECT title AS sql FROM products ORDER BY id")
                .load(&mut conn)
                .expect("read rows");
        let titles: Vec<&str> = titles.iter().map(|row| row.sql.as_str()).collect();
        assert_eq!(
            titles,
            ["a", "x"],
            "the rebuild and the rollback keep the rows"
        );
    });
}

/// The last three kinds #1924 un-rejects — `Uuid`, `Decimal`, and `Enum` —
/// now plan cleanly on a `SQLite` app and render types that compile there.
///
/// `uuid::Uuid` and `rust_decimal::Decimal` are foreign to `autumn-web`, so
/// it can implement no diesel conversion for them; the model renders the
/// `TEXT`-backed newtypes `autumn-web` owns instead. A generated `enum` is
/// local to the app, so it gets `Sqlite` `ToSql`/`FromSql` impls directly.
#[test]
fn sqlite_app_accepts_uuid_decimal_and_enum_after_1924() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let plan = plan_model(
            tmp.path(),
            "Post",
            &[
                "title:String".into(),
                "token:Uuid".into(),
                "owner:Option<Uuid>".into(),
                "price:decimal{10,2}".into(),
                "status:enum{draft,published}".into(),
            ],
            "20260427000000",
        )
        .expect("Uuid/Decimal/enum fields are accepted on SQLite (#1924)");
        plan.execute(Flags::default()).unwrap();

        let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
        assert!(
            model.contains("pub token: autumn_web::db::sqlite_types::SqliteUuid,"),
            "Uuid renders as the SQLite newtype: {model}"
        );
        assert!(
            model.contains("pub owner: Option<autumn_web::db::sqlite_types::SqliteUuid>,"),
            "Option<Uuid> renders as the SQLite newtype: {model}"
        );
        assert!(
            model.contains("pub price: autumn_web::db::sqlite_types::SqliteDecimal,"),
            "Decimal renders as the SQLite newtype: {model}"
        );
        for leak in ["uuid::Uuid", "rust_decimal::Decimal"] {
            assert!(
                !model.contains(leak),
                "SQLite model leaked the unconvertible `{leak}`: {model}"
            );
        }

        // The generated enum carries `Sqlite` conversions, not `Pg` ones.
        assert!(
            model.contains("diesel::sqlite::Sqlite"),
            "enum must emit Sqlite ToSql/FromSql: {model}"
        );
        assert!(
            !model.contains("diesel::pg::Pg"),
            "SQLite model must not emit Pg enum conversions: {model}"
        );

        // All three store TEXT, on both the DDL and the diesel schema.
        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(up.contains("token TEXT NOT NULL"), "up.sql: {up}");
        assert!(up.contains("price TEXT NOT NULL"), "up.sql: {up}");
        assert!(up.contains("status TEXT NOT NULL"), "up.sql: {up}");
        assert!(
            !up.contains("NUMERIC"),
            "SQLite up.sql leaked NUMERIC: {up}"
        );

        let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
        for line in [
            "token -> Text,",
            "owner -> Nullable<Text>,",
            "price -> Text,",
            "status -> Text,",
        ] {
            assert!(schema.contains(line), "schema missing `{line}`: {schema}");
        }
    });
}

/// `autumn destroy` must not take the `sqlite` feature back out of a `SQLite`
/// app. It is a whole-app backend flip, not a per-resource capability: no
/// generated code names it, `autumn new` never writes it, and without it the
/// app's `sqlite://` URL is refused at boot with `UnsupportedBackend`.
/// The generic `owner_dir` rule would strip it once `src/models` empties.
#[test]
fn destroying_the_last_model_keeps_the_sqlite_feature() {
    with_no_db_env(|| {
        // A project that actually declares `autumn-web`, so the feature-wiring
        // pass has a dependency line to edit.
        let tmp = project_with_autumn_web_dep();
        fs::write(
            tmp.path().join("autumn.toml"),
            "[database]\nprimary_url = \"sqlite://app.db\"\n",
        )
        .unwrap();
        plan_model(
            tmp.path(),
            "Post",
            &["title:String".into()],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .unwrap();
        let after_generate = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(
            after_generate.contains("features = [\"sqlite\"]"),
            "generate must add the feature first: {after_generate}"
        );

        plan_model(
            tmp.path(),
            "Post",
            &["title:String".into()],
            "20260427000001",
        )
        .expect("re-plan for revert")
        .revert(Flags::default())
        .unwrap();

        let after_destroy = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(
            after_destroy.contains("features = [\"sqlite\"]"),
            "destroy stripped the backend flip, so the app no longer boots: {after_destroy}"
        );
    });
}

/// A `decimal{p,s}` column is `TEXT` on `SQLite`, so the declared precision
/// and scale bind nothing unless the migration says so. Without the `CHECK`
/// a repository write persists `123456.789` into a `decimal{5,2}` — the
/// invariant Postgres gets free from `NUMERIC(5,2)` (Codex #2561, #1924).
#[test]
fn sqlite_decimal_column_carries_a_precision_and_scale_check() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        plan_model(
            tmp.path(),
            "Post",
            &["price:decimal{10,2}".into()],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .unwrap();

        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(up.contains("price TEXT NOT NULL CHECK ("), "up.sql: {up}");
        // The two digit budgets: 2 fractional, 10 - 2 = 8 integer.
        assert!(up.contains("<= 2"), "scale bound missing: {up}");
        assert!(up.contains("<= 8"), "precision bound missing: {up}");
    });
}

/// Postgres keeps the real `NUMERIC(p,s)`, which enforces this natively —
/// no `CHECK` may appear there.
#[test]
fn decimal_field_emits_decimal_shape_attr_for_model_macro() {
    // The declared shape reaches `#[model]` as `#[decimal_shape]`, so the factory's `.fake()`
    // draws values that fit the column (#2597).
    let fields = parse_fields(&["price:decimal{10,2}".to_owned()]).expect("parse");
    let model = render_model_file_for_test("Invoice", "invoices", &fields);
    assert!(
        model.contains("#[decimal_shape(precision = 10, scale = 2)]"),
        "decimal field must carry its shape into #[model]: {model}"
    );
    assert!(
        model.contains("pub price: rust_decimal::Decimal,"),
        "decimal field still renders as rust_decimal::Decimal: {model}"
    );

    // Non-decimal fields get no attribute.
    let plain = parse_fields(&["title:String".to_owned()]).expect("parse");
    let plain_model = render_model_file_for_test("Post", "posts", &plain);
    assert!(
        !plain_model.contains("decimal_shape"),
        "non-decimal fields must not gain the attribute: {plain_model}"
    );
}

#[test]
fn postgres_decimal_column_has_no_check_constraint() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("postgres://localhost/app");
        plan_model(
            tmp.path(),
            "Post",
            &["price:decimal{10,2}".into()],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .unwrap();

        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(up.contains("price NUMERIC(10,2) NOT NULL"), "up.sql: {up}");
        assert!(
            !up.contains("CHECK ("),
            "Postgres must not gain a CHECK: {up}"
        );
    });
}

/// A `decimal` default must reach `SQLite` as a quoted, NORMALIZED text
/// literal. Unquoted,
/// `SQLite` evaluates `DEFAULT 0.10` numerically and TEXT affinity stores
/// `0.1`; a wide value becomes scientific notation, which `Decimal::from_str`
/// cannot read back at all (Codex #2561, #1924).
#[test]
fn sqlite_decimal_default_is_a_quoted_text_literal() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        plan_model(
            tmp.path(),
            "Post",
            &["price:decimal{10,2}".into()],
            "20260427000000",
        )
        .map(|_| ())
        .expect("plan without default");

        let options = ModelOptions {
            defaults: vec!["price=0.10".to_owned()],
            ..Default::default()
        };
        let fields = parse_fields(&["price:decimal{10,2}".into()]).unwrap();

        let sqlite = parse_model_metadata_for(DatabaseBackend::Sqlite, &fields, &options)
            .expect("sqlite metadata");
        assert_eq!(
            sqlite.defaults().get("price").map(String::as_str),
            Some("'0.1'"),
            "a SQLite decimal default must be quoted AND normalized — the same \
                 text `SqliteDecimal` writes, or a row holding its own default \
                 would not match a `find_by_…` for that value"
        );

        let postgres = parse_model_metadata_for(DatabaseBackend::Postgres, &fields, &options)
            .expect("postgres metadata");
        assert_eq!(
            postgres.defaults().get("price").map(String::as_str),
            Some("0.10"),
            "Postgres decimal defaults stay unquoted numeric literals"
        );
    });
}

/// A `SQLite` app's `Cargo.toml` must describe the `SQLite` backend: diesel
/// on its `sqlite` feature with the bundled `libsqlite3-sys`, no `pq-sys`,
/// and `autumn-web`'s `sqlite` feature — otherwise nothing the generator
/// emits can compile, whatever the field kinds (issue #1924).
#[test]
fn sqlite_app_cargo_deps_target_the_sqlite_backend() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        plan_model(
            tmp.path(),
            "Post",
            &["title:String".into(), "price:decimal{10,2}".into()],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .unwrap();

        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(
            cargo.contains("features = [\"sqlite\"]") || cargo.contains("\"sqlite\""),
            "autumn-web must carry the sqlite feature: {cargo}"
        );
        assert!(
            cargo.contains("libsqlite3-sys"),
            "the bundled SQLite amalgamation must be a dependency: {cargo}"
        );
        assert!(
            !cargo.contains("pq-sys"),
            "a SQLite app must not name libpq as a direct dependency: {cargo}"
        );
        assert!(
            !cargo.contains("db-diesel2-postgres"),
            "rust_decimal's Postgres diesel feature is wrong here: {cargo}"
        );
    });
}

/// A Postgres app's `Cargo.toml` keeps the historical Postgres dependency
/// set — the backend-aware split must not leak `SQLite` into it.
#[test]
fn postgres_app_cargo_deps_are_unchanged() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("postgres://localhost/app");
        plan_model(
            tmp.path(),
            "Post",
            &["title:String".into(), "price:decimal{10,2}".into()],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .unwrap();

        let cargo = fs::read_to_string(tmp.path().join("Cargo.toml")).unwrap();
        assert!(cargo.contains("pq-sys"), "Cargo.toml: {cargo}");
        assert!(cargo.contains("db-diesel2-postgres"), "Cargo.toml: {cargo}");
        assert!(
            !cargo.contains("libsqlite3-sys"),
            "a Postgres app must not link SQLite: {cargo}"
        );
    });
}

/// Byte-parity guard for the un-rejection: the same model on a Postgres app
/// still renders `uuid::Uuid` / `rust_decimal::Decimal` and Postgres-only
/// enum conversions (issue #1614 AC #10).
#[test]
fn postgres_app_model_output_for_uuid_decimal_enum_is_unchanged() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("postgres://localhost/app");
        plan_model(
            tmp.path(),
            "Post",
            &[
                "token:Uuid".into(),
                "price:decimal{10,2}".into(),
                "status:enum{draft,published}".into(),
            ],
            "20260427000000",
        )
        .expect("plan")
        .execute(Flags::default())
        .unwrap();

        let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
        assert!(model.contains("pub token: uuid::Uuid,"), "model: {model}");
        assert!(
            model.contains("pub price: rust_decimal::Decimal,"),
            "model: {model}"
        );
        assert!(
            model.contains("diesel::pg::Pg"),
            "Postgres enum conversions must be unchanged: {model}"
        );
        assert!(
            !model.contains("sqlite_types"),
            "Postgres model must not name the SQLite newtypes: {model}"
        );
    });
}

/// A `SQLite` app now ACCEPTS `DateTime` (`Timestamp`) and `Attachment` fields at
/// generate time (issue #1924): `DateTime` maps to diesel's
/// `TimestamptzSqlite` sql-type and `Attachment` (`Blob`) rides
/// `autumn-web`'s local `Text`/`Sqlite` conversion. This is the un-rejection
/// half of the contract — these tokens must plan cleanly (no `Config`
/// error), and the emitted `SQLite` schema/DDL must use the right types.
#[test]
fn sqlite_app_accepts_datetime_and_attachment_after_1924() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let plan = plan_model(
            tmp.path(),
            "Post",
            &[
                "title:String".into(),
                "at:DateTime".into(),
                "cover:Attachment".into(),
            ],
            "20260427000000",
        )
        .expect("DateTime + Attachment fields are accepted on SQLite (#1924)");
        plan.execute(Flags::default()).unwrap();

        // SQLite DDL: DateTime and Attachment both store as TEXT.
        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(up.contains("at TEXT NOT NULL"), "up.sql: {up}");
        // `Attachment` is nullable-by-default (Option<Blob>).
        assert!(up.contains("cover TEXT"), "up.sql: {up}");
        for leak in ["TIMESTAMPTZ", "JSONB", "NUMERIC"] {
            assert!(!up.contains(leak), "SQLite up.sql leaked `{leak}`: {up}");
        }

        // schema.rs: DateTime -> TimestamptzSqlite, Attachment -> Nullable<Text>.
        let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
        assert!(
            schema.contains("at -> TimestamptzSqlite,"),
            "schema: {schema}"
        );
        assert!(
            schema.contains("cover -> Nullable<Text>,"),
            "schema: {schema}"
        );
        assert!(
            !schema.contains("Jsonb"),
            "SQLite schema.rs leaked `Jsonb`: {schema}"
        );
    });
}

/// Regression guard: those same field kinds are unchanged on a Postgres app
/// — the diesel-conversion gate is `SQLite`-only.
#[test]
fn postgres_app_field_kinds_without_sqlite_conversion_are_unchanged() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("postgres://localhost/app");
        plan_model(
            tmp.path(),
            "Post",
            &[
                "title:String".into(),
                "token:Uuid".into(),
                "cover:Attachment".into(),
                "price:decimal{10,2}".into(),
                "at:DateTime".into(),
                "status:enum{draft,published}".into(),
            ],
            "20260427000000",
        )
        .expect("Uuid/Attachment/Decimal/DateTime/enum fields must still generate on Postgres");
    });
}

/// `generate model --id uuid` on a `SQLite` app generates a key the database
/// fills in (issue #2555). `SQLite` has no `gen_random_uuid()`, so the column
/// default is a `randomblob` expression. `NOT NULL` closes the hole a bare
/// `TEXT PRIMARY KEY` leaves: `SQLite` lets such a key be `NULL`.
#[test]
fn sqlite_app_uuid_primary_key_generates() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let plan = plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into()],
            "20260427000000",
            &ModelOptions {
                id_type: IdType::Uuid,
                ..Default::default()
            },
        )
        .expect("--id uuid must generate on SQLite");
        plan.execute(Flags::default()).unwrap();

        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(
            up.contains("id TEXT PRIMARY KEY NOT NULL DEFAULT (lower(hex(randomblob(4)))"),
            "up.sql: {up}"
        );
        assert!(!up.contains("gen_random_uuid"), "up.sql: {up}");
        assert!(!up.contains("UUID PRIMARY KEY"), "up.sql: {up}");

        let model = fs::read_to_string(tmp.path().join("src/models/post.rs")).unwrap();
        assert!(
            model.contains("pub id: autumn_web::db::sqlite_types::SqliteUuid,"),
            "model: {model}"
        );
        assert!(!model.contains("uuid::Uuid"), "model: {model}");

        let schema = fs::read_to_string(tmp.path().join("src/schema.rs")).unwrap();
        assert!(schema.contains("id -> Text,"), "schema: {schema}");
    });
}

/// A `SqliteUuid` key counts as a UUID key. Without this, `references` to a
/// UUID-keyed model and `generate admin` pass on `SQLite` and write code that
/// does not compile.
#[test]
fn type_is_uuid_accepts_the_sqlite_spelling() {
    for ty in [
        "uuid::Uuid",
        "Uuid",
        "SqliteUuid",
        "sqlite_types::SqliteUuid",
        "autumn_web::db::sqlite_types::SqliteUuid",
    ] {
        let parsed: syn::Type = syn::parse_str(ty).unwrap();
        assert!(type_is_uuid(&parsed), "{ty}");
    }
    for ty in ["i64", "String", "other::Thing"] {
        let parsed: syn::Type = syn::parse_str(ty).unwrap();
        assert!(!type_is_uuid(&parsed), "{ty}");
    }
}

/// `references` to a model with a `SQLite` UUID key is refused, as on Postgres.
#[test]
fn sqlite_references_to_a_uuid_keyed_model_is_refused() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        plan_model_with_options(
            tmp.path(),
            "Category",
            &["name:String".into()],
            "20260427000000",
            &ModelOptions {
                id_type: IdType::Uuid,
                ..Default::default()
            },
        )
        .unwrap()
        .execute(Flags::default())
        .unwrap();
        let err = plan_model_with_options(
            tmp.path(),
            "Item",
            &["category:references".into()],
            "20260427000001",
            &ModelOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("UUID primary key"), "{err}");
    });
}

/// The default INTEGER primary key still works on a `SQLite` app.
#[test]
fn sqlite_app_integer_primary_key_still_works() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let plan = plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into()],
            "20260427000000",
            &ModelOptions::default(),
        )
        .expect("default INTEGER primary key must still generate on SQLite");
        plan.execute(Flags::default()).unwrap();
        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(
            up.contains("id INTEGER PRIMARY KEY AUTOINCREMENT"),
            "up.sql: {up}"
        );
    });
}

/// A `--sharded` model on a `SQLite` app is rejected at generate time as
/// Postgres-only (issue #1614 AC #4): a sharded resource needs a
/// `[[database.shards]]` topology, which config validation rejects for a
/// `SQLite` primary, so no valid `SQLite` config could use it. Unlike FTS /
/// UUID / unsupported field kinds this is a PERMANENT constraint, so the
/// message must NOT cite a "coming soon" issue.
#[test]
fn sharded_on_sqlite_app_is_rejected_as_postgres_only() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let err = plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into(), "tenant_id:i64".into()],
            "20260427000000",
            &ModelOptions {
                sharded: true,
                shard_key: Some("tenant_id".into()),
                ..Default::default()
            },
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(
            matches!(err, GenerateError::Config(_)),
            "expected Config error, got: {err:?}"
        );
        assert!(
            msg.contains("Postgres") && msg.contains("--sharded"),
            "message must point at the Postgres backend requirement: {msg}"
        );
        assert!(
            msg.contains("single-writer"),
            "message must convey the permanent single-host/single-writer constraint: {msg}"
        );
        assert!(
            !msg.contains("issues/"),
            "sharding is permanent, not deferred — must not cite a coming-soon issue: {msg}"
        );
    });
}

/// The default (non-sharded) `generate model` path is unaffected on a
/// `SQLite` app — only `--sharded` is gated.
#[test]
fn non_sharded_sqlite_model_still_works() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into()],
            "20260427000000",
            &ModelOptions::default(),
        )
        .expect("non-sharded SQLite model must still generate");
    });
}

/// Regression guard: a `--sharded` model on a Postgres app is unchanged —
/// the sharded gate is `SQLite`-only.
#[test]
fn postgres_app_sharded_model_is_unchanged() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("postgres://localhost/app");
        plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into(), "tenant_id:i64".into()],
            "20260427000000",
            &ModelOptions {
                sharded: true,
                shard_key: Some("tenant_id".into()),
                ..Default::default()
            },
        )
        .expect("sharded model must still generate on Postgres");
    });
}

/// Regression guard: `generate model --id uuid` on a Postgres app is
/// unchanged — the uuid gate is `SQLite`-only.
#[test]
fn postgres_app_uuid_primary_key_is_unchanged() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("postgres://localhost/app");
        let plan = plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into()],
            "20260427000000",
            &ModelOptions {
                id_type: IdType::Uuid,
                ..Default::default()
            },
        )
        .expect("uuid primary key must still generate on Postgres");
        plan.execute(Flags::default()).unwrap();
        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        assert!(
            up.contains("id UUID PRIMARY KEY DEFAULT gen_random_uuid()"),
            "up.sql: {up}"
        );
    });
}

/// Regression guard: a `postgres://` app and an app with no `autumn.toml`
/// (backend defaults to Postgres) must both produce the historical,
/// byte-for-byte-identical Postgres output.
#[test]
fn postgres_app_generation_is_unchanged_regression_guard() {
    with_no_db_env(|| {
        let fields = &[
            "title:String".into(),
            "views:i64".into(),
            "at:DateTime".into(),
        ];

        let pg = project_with_db_url("postgres://localhost/app");
        plan_model(pg.path(), "Post", fields, "20260427000000")
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        let pg_up = fs::read_to_string(
            pg.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();

        let none = project();
        plan_model(none.path(), "Post", fields, "20260427000000")
            .unwrap()
            .execute(Flags::default())
            .unwrap();
        let none_up = fs::read_to_string(
            none.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();

        assert_eq!(
            pg_up, none_up,
            "explicit postgres:// and default (no autumn.toml) must be byte-identical"
        );
        assert!(
            pg_up.contains("id BIGSERIAL PRIMARY KEY"),
            "up.sql: {pg_up}"
        );
        assert!(pg_up.contains("views BIGINT NOT NULL"), "up.sql: {pg_up}");
        assert!(pg_up.contains("at TIMESTAMPTZ NOT NULL"), "up.sql: {pg_up}");
        assert!(
            pg_up.contains("created_at TIMESTAMP NOT NULL DEFAULT NOW()"),
            "up.sql: {pg_up}"
        );
    });
}

/// FTS on a `SQLite` app now emits an FTS5 external-content virtual table +
/// maintenance triggers (issue #1910) instead of being rejected — and no
/// Postgres-only `tsvector`/GIN DDL leaks into the `SQLite` migration.
#[test]
fn searchable_on_sqlite_app_emits_fts5() {
    with_no_db_env(|| {
        let tmp = project_with_db_url("sqlite://app.db");
        let plan = plan_model_with_options(
            tmp.path(),
            "Post",
            &["title:String".into(), "body:Text".into()],
            "20260427000000",
            &ModelOptions {
                searchable: vec!["title".into(), "body".into()],
                ..Default::default()
            },
        )
        .expect("searchable SQLite model plans without rejection");
        plan.execute(Flags::default()).unwrap();

        let up = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/up.sql"),
        )
        .unwrap();
        let down = fs::read_to_string(
            tmp.path()
                .join("migrations/20260427000000_create_posts/down.sql"),
        )
        .unwrap();

        // External-content FTS5 virtual table over the searchable columns.
        assert!(
            up.contains(
                "CREATE VIRTUAL TABLE \"posts__fts\" USING fts5(\"title\", \"body\", \
                     content='posts', content_rowid='id', tokenize='unicode61');"
            ),
            "up.sql must create the FTS5 vtable: {up}"
        );
        // Maintenance triggers keep the index in sync.
        for trig in ["posts__fts_ai", "posts__fts_ad", "posts__fts_au"] {
            assert!(up.contains(trig), "up.sql must create trigger {trig}: {up}");
        }
        assert!(
            up.contains("INSERT INTO \"posts__fts\"(\"posts__fts\") VALUES('rebuild');"),
            "up.sql must backfill via 'rebuild': {up}"
        );
        // down.sql drops the triggers and the FTS table.
        assert!(
            down.contains("DROP TABLE IF EXISTS \"posts__fts\";"),
            "down.sql must drop the FTS table: {down}"
        );
        for trig in ["posts__fts_ai", "posts__fts_ad", "posts__fts_au"] {
            assert!(
                down.contains(&format!("DROP TRIGGER IF EXISTS \"{trig}\";")),
                "down.sql must drop trigger {trig}: {down}"
            );
        }
        // No Postgres-only FTS DDL may leak into the SQLite migration.
        for leak in ["tsvector", "to_tsvector", "USING gin", "search_vector"] {
            assert!(!up.contains(leak), "SQLite up.sql leaked `{leak}`: {up}");
        }
    });
}

/// Issue #1319: the repository macro's `search_page` is hardcoded to an
/// `i64`/`BigInt` primary key (`SearchId { id: i64 }`, `Vec<i64>`,
/// `id.eq_any(&ids)`, `HashMap<i64, _>`), so pairing `--searchable` with a
/// non-i64 (uuid) key would emit a repository that fails to compile.
/// `parse_model_metadata` rejects the combination directly, independent of
/// the scaffold command's broader uuid gate.
#[test]
fn searchable_with_uuid_primary_key_is_rejected() {
    let fields = parse_fields(&["title:String".into(), "body:Text".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            searchable: vec!["title".into(), "body".into()],
            id_type: IdType::Uuid,
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, GenerateError::Config(_)),
        "expected Config error, got: {err:?}"
    );
    assert!(
        msg.contains("--searchable")
            && (msg.contains("i64") || msg.contains("bigint"))
            && msg.contains("uuid::Uuid"),
        "error must explain the i64-primary-key requirement and name the uuid type: {msg}"
    );
}

/// Issue #1319: a model field named `search_vector` collides with the
/// generated `tsvector` column the FTS migration adds, so pairing it with
/// `--searchable` is rejected up front. (Field names parse as lowercase
/// `snake_case`, so the guard's `eq_ignore_ascii_case` is defensive; the
/// reachable case is a lowercase `search_vector` field.)
#[test]
fn searchable_with_search_vector_field_is_rejected() {
    let fields = parse_fields(&["title:String".into(), "search_vector:String".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            searchable: vec!["title".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    let msg = err.to_string();
    assert!(
        matches!(err, GenerateError::Config(_)),
        "expected Config error, got: {err:?}"
    );
    assert!(
        msg.contains("search_vector") && msg.contains("reserved"),
        "error must flag `search_vector` as reserved: {msg}"
    );
}

/// A `search_vector` field WITHOUT `--searchable` is harmless and accepted
/// (the name is only reserved for full-text-search models).
#[test]
fn search_vector_field_without_searchable_is_accepted() {
    let fields = parse_fields(&["title:String".into(), "search_vector:String".into()]).unwrap();
    let metadata = parse_model_metadata(&fields, &ModelOptions::default())
        .expect("search_vector without --searchable must be accepted");
    assert!(metadata.searchable().is_empty());
}

/// A uuid primary key WITHOUT `--searchable` stays valid (the guard only
/// fires when full-text search is requested).
#[test]
fn uuid_primary_key_without_searchable_is_accepted() {
    let fields = parse_fields(&["title:String".into()]).unwrap();
    let metadata = parse_model_metadata(
        &fields,
        &ModelOptions {
            id_type: IdType::Uuid,
            ..Default::default()
        },
    )
    .expect("uuid without --searchable must be accepted");
    assert!(metadata.searchable().is_empty());
}

#[test]
fn decimal_default_tolerates_leading_zeros_in_integer_part() {
    let fields = parse_fields(&["amount:decimal{2,2}".into()]).unwrap();
    let metadata = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["amount=0.5".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        metadata.defaults().get("amount").map(String::as_str),
        Some("0.5")
    );
}

#[test]
fn decimal_default_accepts_negative_value_within_range() {
    let fields = parse_fields(&["amount:decimal{2,2}".into()]).unwrap();
    let metadata = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["amount=-0.75".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        metadata.defaults().get("amount").map(String::as_str),
        Some("-0.75")
    );
}

#[test]
fn decimal_default_rejects_non_numeric_value() {
    let fields = parse_fields(&["price:decimal".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["price=abc".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("valid numbers"));
}

#[test]
fn decimal_default_rejects_scientific_notation() {
    let fields = parse_fields(&["price:decimal".into()]).unwrap();
    let err = parse_model_metadata(
        &fields,
        &ModelOptions {
            defaults: vec!["price=1e2".into()],
            ..Default::default()
        },
    )
    .unwrap_err();
    assert!(err.to_string().contains("scientific notation"));
}

#[test]
fn decimal_default_rejects_nan_and_infinity() {
    let fields = parse_fields(&["price:decimal".into()]).unwrap();
    for bad in ["nan", "inf", "infinity"] {
        let err = parse_model_metadata(
            &fields,
            &ModelOptions {
                defaults: vec![format!("price={bad}")],
                ..Default::default()
            },
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("finite"),
            "'{bad}' should be rejected as non-finite: {err}"
        );
    }
}

#[test]
fn decimal_field_warns_when_existing_rust_decimal_dep_lacks_diesel_feature() {
    // `ensure_cargo_dependencies` skips a crate already declared, whatever its features, so a
    // feature-less `rust_decimal = "1"` would leave the `decimal` field without its Diesel
    // `ToSql`/`FromSql` impls (#1038).
    let tmp = project();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\nrust_decimal = \"1\"\n",
    )
    .unwrap();
    let plan = plan_model(
        tmp.path(),
        "Product",
        &["price:decimal".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("rust_decimal"));
    assert!(plan.warnings[0].contains("db-diesel2-postgres"));
}

#[test]
fn decimal_field_no_warning_when_existing_rust_decimal_dep_already_has_feature() {
    let tmp = project();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\n\
             rust_decimal = { version = \"1\", features = [\"db-diesel2-postgres\", \"serde\"] }\n",
    )
    .unwrap();
    let plan = plan_model(
        tmp.path(),
        "Product",
        &["price:decimal".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(plan.warnings.is_empty(), "warnings: {:?}", plan.warnings);
}

#[test]
fn decimal_field_warns_naming_only_the_missing_feature() {
    // The generated struct also derives Serialize/Deserialize, so `serde` is required as well
    // as `db-diesel2-postgres` (#1038).
    let tmp = project();
    fs::write(
        tmp.path().join("Cargo.toml"),
        "[package]\nname=\"x\"\n\n[dependencies]\n\
             rust_decimal = { version = \"1\", features = [\"db-diesel2-postgres\"] }\n",
    )
    .unwrap();
    let plan = plan_model(
        tmp.path(),
        "Product",
        &["price:decimal".into()],
        "20260427000000",
    )
    .unwrap();
    assert_eq!(plan.warnings.len(), 1, "warnings: {:?}", plan.warnings);
    assert!(plan.warnings[0].contains("serde"));
}

#[test]
fn decimal_field_no_warning_when_rust_decimal_not_already_declared() {
    let tmp = project();
    let plan = plan_model(
        tmp.path(),
        "Product",
        &["price:decimal".into()],
        "20260427000000",
    )
    .unwrap();
    assert!(plan.warnings.is_empty(), "warnings: {:?}", plan.warnings);
}
