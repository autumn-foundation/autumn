//! The INSERT of a `#[model]`'s `NewX` stays prepared.
//!
//! Diesel never caches an INSERT whose text can change with the values. By
//! default its derive makes each column defaultable, so each INSERT was
//! prepared, run and closed: two round trips. Only a plain `Option` column,
//! where `None` inserts the column's default, needs that.
//!
//! Requires Docker for the ignored test, or set `AUTUMN_TEST_PG_URL` to use an
//! existing Postgres.

use autumn_web::time::Timestamp;
use diesel_async::{AsyncConnection as _, AsyncPgConnection, RunQueryDsl as _};
use testcontainers::runners::AsyncRunner as _;
use testcontainers_modules::postgres::Postgres;

diesel::table! {
    insert_prepared_notes (id) {
        id -> Int8,
        title -> Text,
        pinned -> Bool,
        due_at -> Nullable<Timestamptz>,
    }
}

#[autumn_web::model(table = "insert_prepared_notes")]
pub struct InsertPreparedNote {
    #[id]
    pub id: i64,
    pub title: String,
    pub pinned: bool,
    pub due_at: Option<Timestamp>,
}

diesel::table! {
    insert_default_notes (id) {
        id -> Int8,
        title -> Text,
        flavor -> Nullable<Text>,
    }
}

#[autumn_web::model(table = "insert_default_notes")]
pub struct InsertDefaultNote {
    #[id]
    pub id: i64,
    pub title: String,
    pub flavor: Option<String>,
}

fn note(title: &str) -> NewInsertPreparedNote {
    NewInsertPreparedNote {
        title: title.to_owned(),
        pinned: true,
        due_at: None,
    }
}

fn flavored(flavor: Option<&str>) -> NewInsertDefaultNote {
    NewInsertDefaultNote {
        title: "t".to_owned(),
        flavor: flavor.map(str::to_owned),
    }
}

fn sql<Q>(query: &Q) -> String
where
    Q: diesel::query_builder::QueryFragment<diesel::pg::Pg>,
{
    diesel::debug_query::<diesel::pg::Pg, _>(query).to_string()
}

#[test]
fn the_insert_text_keeps_none_as_the_column_default() {
    assert_eq!(
        sql(&diesel::insert_into(insert_prepared_notes::table).values(note("a"))),
        "INSERT INTO \"insert_prepared_notes\" (\"title\", \"pinned\", \"due_at\") \
         VALUES ($1, $2, $3) -- binds: [\"a\", true, SqlNullableTimestamp(None)]"
    );
    assert_eq!(
        sql(&diesel::insert_into(insert_default_notes::table).values(flavored(None))),
        "INSERT INTO \"insert_default_notes\" (\"title\", \"flavor\") \
         VALUES ($1, DEFAULT) -- binds: [\"t\"]"
    );
}

#[derive(diesel::QueryableByName)]
struct PreparedRow {
    #[diesel(sql_type = diesel::sql_types::Text)]
    statement: String,
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn the_insert_stays_prepared_and_none_inserts_the_default() {
    let mut container = None;
    let url = if let Ok(url) = std::env::var("AUTUMN_TEST_PG_URL") {
        url
    } else {
        let pg = container.insert(Postgres::default().start().await.expect("start Postgres"));
        let host = pg.get_host().await.expect("host");
        let port = pg.get_host_port_ipv4(5432).await.expect("port");
        format!("postgres://postgres:postgres@{host}:{port}/postgres")
    };
    let mut conn = AsyncPgConnection::establish(&url).await.expect("connect");
    for table in [
        "insert_prepared_notes (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, \
         pinned BOOLEAN NOT NULL, due_at TIMESTAMPTZ)",
        "insert_default_notes (id BIGSERIAL PRIMARY KEY, title TEXT NOT NULL, \
         flavor TEXT DEFAULT 'plain')",
    ] {
        diesel::sql_query(format!("CREATE TEMPORARY TABLE {table}"))
            .execute(&mut conn)
            .await
            .expect("create table");
    }

    for title in ["a", "b"] {
        let saved: InsertPreparedNote = diesel::insert_into(insert_prepared_notes::table)
            .values(note(title))
            .returning(insert_prepared_notes::all_columns)
            .get_result(&mut conn)
            .await
            .expect("insert");
        assert_eq!((saved.title.as_str(), saved.due_at), (title, None));
    }
    for (flavor, stored) in [(None, "plain"), (Some("mint"), "mint")] {
        let saved: InsertDefaultNote = diesel::insert_into(insert_default_notes::table)
            .values(flavored(flavor))
            .returning(insert_default_notes::all_columns)
            .get_result(&mut conn)
            .await
            .expect("insert");
        assert_eq!(saved.flavor.as_deref(), Some(stored));
    }

    let prepared: Vec<PreparedRow> =
        diesel::sql_query("SELECT statement FROM pg_prepared_statements")
            .load(&mut conn)
            .await
            .expect("pg_prepared_statements");
    let inserts = prepared
        .iter()
        .filter(|row| {
            row.statement
                .starts_with("INSERT INTO \"insert_prepared_notes\"")
        })
        .count();
    assert_eq!(inserts, 1, "one prepared INSERT serves both rows");
}
