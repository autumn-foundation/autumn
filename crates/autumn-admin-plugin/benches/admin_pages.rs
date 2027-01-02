//! Benchmark: a staff member works through a model in the admin panel, with
//! the records in Postgres.
//!
//! # Workload
//!
//! A shop's `orders` table with 1,200 rows and eight columns, behind the
//! `AdminModel` that `autumn generate admin` writes: a count and a page of 25
//! rows through diesel, each row serialized to JSON. The panel has five
//! registered models and `require_role("admin")`, and every request goes
//! through the app's full router with a signed-in session.
//!
//! One round is five page views: the order list, its third page sorted by
//! total, a search, one order, and that order's edit form.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! its own table, `bolt_admin_orders`, so point it at a scratch database.
//!
//! ```sh
//! BOLT_PG_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres \
//!     scripts/bolt-profile.sh autumn-admin-plugin/admin_pages
//! ```
//!
//! `--rounds N` runs N rounds after a fixed warm-up of five rounds.
//! `--print` writes the pages of two rounds to stdout and stops: compare the
//! output of two builds to see that a change keeps every byte.

use std::hint::black_box;

use autumn_admin_plugin::AdminPlugin;
use autumn_admin_plugin::prelude::*;
use autumn_web::config::DatabaseConfig;
use autumn_web::prelude::*;
use autumn_web::test::{TestApp, TestClient};
use autumn_web::time::civil;
use diesel::OptionalExtension as _;
use diesel::prelude::*;
use diesel_async::pooled_connection::deadpool::Pool;
use diesel_async::{RunQueryDsl, SimpleAsyncConnection as _};
use serde_json::Value;

const WARMUP: u64 = 5;

type AdminPool = Pool<autumn_web::RuntimeConnection>;

diesel::table! {
    bolt_admin_orders (id) {
        id -> Int8,
        customer -> Text,
        email -> Text,
        status -> Text,
        total_cents -> Int8,
        paid -> Bool,
        note -> Nullable<Text>,
        placed_at -> Timestamp,
    }
}

#[autumn_web::model(table = "bolt_admin_orders")]
pub struct BoltAdminOrder {
    #[id]
    pub id: i64,
    pub customer: String,
    pub email: String,
    pub status: String,
    pub total_cents: i64,
    pub paid: bool,
    pub note: Option<String>,
    pub placed_at: civil::DateTime,
}

const SETUP: &str = "\
    DROP TABLE IF EXISTS bolt_admin_orders; \
    CREATE TABLE bolt_admin_orders ( \
        id BIGSERIAL PRIMARY KEY, \
        customer TEXT NOT NULL, \
        email TEXT NOT NULL, \
        status TEXT NOT NULL, \
        total_cents BIGINT NOT NULL, \
        paid BOOLEAN NOT NULL, \
        note TEXT, \
        placed_at TIMESTAMP NOT NULL \
    ); \
    INSERT INTO bolt_admin_orders \
            (customer, email, status, total_cents, paid, note, placed_at) \
        SELECT (ARRAY['Inês Duarte', 'Smith & Sons', 'Noor Haddad', 'Jo O''Neill', \
                      'Café Müller'])[1 + g % 5] || ' ' || g, \
               'customer' || g || '@example.com', \
               (ARRAY['new', 'packed', 'shipped', 'returned'])[1 + g % 4], \
               500 + (g * 7919) % 90000, \
               g % 3 <> 0, \
               CASE g % 4 \
                   WHEN 0 THEN 'Leave it with the neighbour at number ' || g % 60 || \
                               ' if nobody answers, and ring the bell twice please.' \
                   WHEN 1 THEN 'Gift' \
               END, \
               TIMESTAMP '2026-01-01 08:00:00' + g * INTERVAL '37 minutes' \
          FROM generate_series(1, 1200) AS g; \
    ANALYZE bolt_admin_orders;";

fn db_error(e: impl std::fmt::Display) -> AdminError {
    AdminError::Database(e.to_string())
}

fn serialize(row: BoltAdminOrder) -> Result<Value, AdminError> {
    serde_json::to_value(row).map_err(|e| AdminError::Other(e.to_string()))
}

/// One registered model. All five read the same table.
struct OrdersAdmin {
    slug: &'static str,
    plural: &'static str,
}

type Orders<'a> = bolt_admin_orders::BoxedQuery<'a, autumn_web::RuntimeBackend>;

fn searched<'a>(params: &ListParams) -> Orders<'a> {
    let query = bolt_admin_orders::table.into_boxed();
    match &params.search {
        Some(search) => {
            let pattern = format!("%{search}%");
            // The workload is for Postgres. The other arm only lets the bench
            // compile when the workspace is built for SQLite.
            autumn_web::backend_select! {
                pg => {
                    query.filter(
                        bolt_admin_orders::customer
                            .ilike(pattern.clone())
                            .or(bolt_admin_orders::email.ilike(pattern)),
                    )
                },
                sqlite => {
                    query.filter(
                        bolt_admin_orders::customer
                            .like(pattern.clone())
                            .or(bolt_admin_orders::email.like(pattern)),
                    )
                },
            }
        }
        None => query,
    }
}

impl AdminModel for OrdersAdmin {
    fn slug(&self) -> &'static str {
        self.slug
    }
    fn display_name(&self) -> &'static str {
        "Order"
    }
    fn display_name_plural(&self) -> &'static str {
        self.plural
    }

    fn fields(&self) -> Vec<AdminField> {
        vec![
            AdminField::new("id", AdminFieldKind::Hidden)
                .readonly()
                .hide_from_list(),
            AdminField::new("customer", AdminFieldKind::Text).searchable(),
            AdminField::new("email", AdminFieldKind::Text).searchable(),
            AdminField::new("status", AdminFieldKind::Text),
            AdminField::new("total_cents", AdminFieldKind::Integer),
            AdminField::new("paid", AdminFieldKind::Boolean),
            AdminField::new("note", AdminFieldKind::TextArea).optional(),
            AdminField::new("placed_at", AdminFieldKind::DateTime),
        ]
    }

    fn list(&self, pool: &AdminPool, params: ListParams) -> AdminFuture<'_, ListResult> {
        let pool = pool.clone();
        Box::pin(async move {
            let mut conn = pool.get().await.map_err(db_error)?;
            let total: i64 = searched(&params)
                .count()
                .get_result(&mut conn)
                .await
                .map_err(db_error)?;
            let query = match (params.sort_by.as_deref(), params.sort_dir) {
                (Some("total_cents"), SortDirection::Desc) => {
                    searched(&params).order(bolt_admin_orders::total_cents.desc())
                }
                _ => searched(&params).order(bolt_admin_orders::id.desc()),
            };
            let (offset, limit) = params.sql_offset_limit();
            let records = query
                .limit(limit)
                .offset(offset)
                .select(BoltAdminOrder::as_select())
                .load::<BoltAdminOrder>(&mut conn)
                .await
                .map_err(db_error)?
                .into_iter()
                .map(serialize)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(ListResult {
                records,
                total: u64::try_from(total).unwrap_or(0),
                page: params.page,
                per_page: params.per_page,
            })
        })
    }

    fn get(&self, pool: &AdminPool, id: i64) -> AdminFuture<'_, Option<Value>> {
        let pool = pool.clone();
        Box::pin(async move {
            let mut conn = pool.get().await.map_err(db_error)?;
            bolt_admin_orders::table
                .find(id)
                .select(BoltAdminOrder::as_select())
                .first::<BoltAdminOrder>(&mut conn)
                .await
                .optional()
                .map_err(db_error)?
                .map(serialize)
                .transpose()
        })
    }

    fn create(&self, _: &AdminPool, _: Value) -> AdminFuture<'_, Value> {
        Box::pin(async { Err(AdminError::Other("the bench only reads".into())) })
    }
    fn update(&self, _: &AdminPool, _: i64, _: Value) -> AdminFuture<'_, Value> {
        Box::pin(async { Err(AdminError::Other("the bench only reads".into())) })
    }
    fn delete(&self, _: &AdminPool, _: i64) -> AdminFuture<'_, ()> {
        Box::pin(async { Err(AdminError::Other("the bench only reads".into())) })
    }
}

#[post("/login")]
async fn login(session: Session) -> &'static str {
    session.insert("user_id", "admin-1").await;
    session.insert("role", "admin").await;
    "ok"
}

async fn page(client: &TestClient, path: &str, must_show: &str) -> String {
    let response = client.get(path).send().await;
    response.assert_ok();
    let html = response.text();
    assert!(html.contains(must_show), "{path} does not show {must_show}");
    html
}

/// One round: five page views. Returns the pages.
async fn round(client: &TestClient, n: u64) -> [String; 5] {
    let order = 1 + n * 31 % 1200;
    let shown = format!("customer{order}@example.com");
    [
        page(client, "/admin/orders", "customer1200@example.com").await,
        page(
            client,
            "/admin/orders?sort=total_cents&dir=desc&page=3",
            "Showing",
        )
        .await,
        page(client, "/admin/orders?q=m%C3%BCller", "Café Müller").await,
        page(client, &format!("/admin/orders/{order}"), &shown).await,
        page(client, &format!("/admin/orders/{order}/edit"), &shown).await,
    ]
}

async fn run(url: String, rounds: u64, print: bool) -> usize {
    let config = DatabaseConfig {
        url: Some(url),
        ..DatabaseConfig::default()
    };
    let pool = autumn_web::db::create_pool(&config)
        .expect("the pool must build")
        .expect("a database URL is configured");
    pool.get()
        .await
        .expect("connect to Postgres")
        .batch_execute(SETUP)
        .await
        .expect("create the bench table");

    let mut admin = AdminPlugin::new().require_role("admin".to_owned());
    for (slug, plural) in [
        ("orders", "Orders"),
        ("customers", "Customers"),
        ("invoices", "Invoices"),
        ("products", "Products"),
        ("returns", "Returns"),
    ] {
        admin = admin.register(OrdersAdmin { slug, plural });
    }
    let client = TestApp::new()
        .routes(routes![login])
        .plugin(admin)
        .with_db(pool)
        .build();
    client.post("/login").send().await.assert_ok();

    if print {
        for n in 0..2 {
            for html in round(&client, n).await {
                println!("{html}");
            }
        }
        return 0;
    }
    for n in 0..WARMUP {
        black_box(round(&client, n).await);
    }
    let mut bytes = 0;
    for n in 0..rounds {
        bytes += black_box(round(&client, n).await)
            .iter()
            .map(String::len)
            .sum::<usize>();
    }
    bytes
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let rounds = args
        .iter()
        .position(|arg| arg == "--rounds")
        .and_then(|at| args.get(at + 1))
        .map_or(100, |n| n.parse().expect("--rounds needs a number"));
    let print = args.iter().any(|arg| arg == "--print");
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    let bytes = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime")
        .block_on(Box::pin(run(url, rounds, print)));
    if !print {
        println!("{rounds} rounds, {bytes} bytes of HTML");
    }
}
