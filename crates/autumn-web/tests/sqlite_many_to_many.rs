//! `#[has_many(Target, through = join_table)]` on the `SQLite` backend
//! (issue #4249).
//!
//! The model did not compile: diesel has no multi-row
//! `INSERT … ON CONFLICT DO NOTHING` for `SQLite`. These tests compile the
//! model, then run `add_`, `remove_`, `set_` and the preload on a file
//! database. No Docker.
//!
//! `cargo test -p autumn-web --features sqlite --test sqlite_many_to_many`
#![cfg(feature = "sqlite")]

use autumn_web::config::DatabaseConfig;
use autumn_web::db::{RuntimeConnection, create_pool};
use autumn_web::reexports::{diesel, diesel_async};
use diesel_async::RunQueryDsl as _;
use diesel_async::pooled_connection::deadpool::Pool;

mod schema {
    autumn_web::reexports::diesel::table! {
        labels (id) {
            id -> Int8,
            name -> Text,
        }
    }
    autumn_web::reexports::diesel::table! {
        notes (id) {
            id -> Int8,
            title -> Text,
        }
    }
}

use schema::{labels, notes};

#[autumn_web::model(table = "labels")]
pub struct Label {
    #[id]
    pub id: i64,
    pub name: String,
}

#[autumn_web::model(table = "notes")]
#[has_many(Label, through = note_labels)]
pub struct Note {
    #[id]
    pub id: i64,
    pub title: String,
}

#[autumn_web::repository(Note, table = "notes")]
pub trait NoteRepository {}

/// Two notes and labels 1 to 4. `added_by` tells an old link row from a new
/// one: a new row takes the default.
const SCHEMA: [&str; 5] = [
    "CREATE TABLE labels (id INTEGER PRIMARY KEY, name TEXT NOT NULL)",
    "CREATE TABLE notes (id INTEGER PRIMARY KEY, title TEXT NOT NULL)",
    "CREATE TABLE note_labels (\
         note_id BIGINT NOT NULL REFERENCES notes(id), \
         label_id BIGINT NOT NULL REFERENCES labels(id), \
         added_by TEXT NOT NULL DEFAULT 'helper', \
         PRIMARY KEY (note_id, label_id))",
    "INSERT INTO labels (id, name) VALUES (1, 'a'), (2, 'b'), (3, 'c'), (4, 'd')",
    "INSERT INTO notes (id, title) VALUES (1, 'first'), (2, 'second')",
];

struct Fixture {
    repo: PgNoteRepository,
    pool: Pool<RuntimeConnection>,
    _dir: tempfile::TempDir,
}

#[derive(diesel::QueryableByName)]
struct Link {
    #[diesel(sql_type = diesel::sql_types::BigInt)]
    label_id: i64,
    #[diesel(sql_type = diesel::sql_types::Text)]
    added_by: String,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let pool = create_pool(&DatabaseConfig {
            url: Some(format!("sqlite://{}", dir.path().join("m2m.db").display())),
            primary_pool_size: Some(4),
            ..Default::default()
        })
        .expect("sqlite pool builds")
        .expect("a url is configured");
        let fixture = Self {
            repo: PgNoteRepository::with_pool_untracked(pool.clone()),
            pool,
            _dir: dir,
        };
        for sql in SCHEMA {
            fixture.execute(sql).await;
        }
        fixture
    }

    async fn execute(&self, sql: &str) {
        let mut conn = self.pool.get().await.expect("checkout");
        diesel::sql_query(sql)
            .execute(&mut *conn)
            .await
            .unwrap_or_else(|e| panic!("{e}: {sql}"));
    }

    async fn links(&self, note_id: i64) -> Vec<(i64, String)> {
        let mut conn = self.pool.get().await.expect("checkout");
        diesel::sql_query(format!(
            "SELECT label_id, added_by FROM note_labels WHERE note_id = {note_id} ORDER BY label_id"
        ))
        .load::<Link>(&mut *conn)
        .await
        .expect("read links")
        .into_iter()
        .map(|link| (link.label_id, link.added_by))
        .collect()
    }

    async fn label_ids(&self, note_id: i64) -> Vec<i64> {
        self.links(note_id)
            .await
            .into_iter()
            .map(|(label_id, _)| label_id)
            .collect()
    }
}

#[tokio::test]
async fn add_and_remove_are_idempotent() {
    let fixture = Fixture::new().await;
    let repo = &fixture.repo;

    repo.add_label(1, 2).await.expect("add");
    repo.add_label(1, 2).await.expect("add again");
    repo.add_label(2, 2).await.expect("add to the other note");
    assert_eq!(fixture.label_ids(1).await, [2]);

    repo.remove_label(1, 2).await.expect("remove");
    repo.remove_label(1, 2).await.expect("remove again");
    assert!(fixture.label_ids(1).await.is_empty());
    assert_eq!(fixture.label_ids(2).await, [2]);
}

#[tokio::test]
async fn set_writes_only_the_links_that_differ() {
    let fixture = Fixture::new().await;
    let repo = &fixture.repo;
    fixture
        .execute(
            "INSERT INTO note_labels (note_id, label_id, added_by) \
             VALUES (1, 1, 'seed'), (1, 2, 'seed'), (2, 1, 'seed')",
        )
        .await;

    // Drops 1, keeps the row of 2, adds 3 and 4. The repeated id is one link.
    repo.set_labels(1, &[4, 2, 3, 4]).await.expect("set");
    let owned = |id: i64, by: &str| (id, by.to_owned());
    assert_eq!(
        fixture.links(1).await,
        [owned(2, "seed"), owned(3, "helper"), owned(4, "helper")]
    );
    assert_eq!(fixture.links(2).await, [owned(1, "seed")]);

    repo.set_labels(1, &[]).await.expect("set to nothing");
    assert!(fixture.label_ids(1).await.is_empty());
    assert_eq!(fixture.label_ids(2).await, [1]);
}

#[tokio::test]
async fn a_failed_set_changes_no_link() {
    let fixture = Fixture::new().await;
    fixture.repo.set_labels(1, &[1, 2]).await.expect("set");

    // 3 is inserted before the unknown label 99 fails its foreign key.
    fixture
        .repo
        .set_labels(1, &[2, 3, 99])
        .await
        .expect_err("label 99 does not exist");
    assert_eq!(fixture.label_ids(1).await, [1, 2]);
}

#[tokio::test]
async fn concurrent_sets_leave_one_whole_set() {
    let fixture = Fixture::new().await;
    for _ in 0..10 {
        let (left, right) = tokio::join!(
            fixture.repo.set_labels(1, &[1, 2]),
            fixture.repo.set_labels(1, &[3, 4]),
        );
        left.expect("left set");
        right.expect("right set");
        let ids = fixture.label_ids(1).await;
        assert!(ids == [1, 2] || ids == [3, 4], "mixed sets: {ids:?}");
    }
}

#[tokio::test]
async fn preload_groups_the_targets_by_parent() {
    let fixture = Fixture::new().await;
    let repo = &fixture.repo;
    repo.set_labels(1, &[1, 2]).await.expect("set");

    let load = || async {
        let mut rows = repo.find_all().await.expect("find notes");
        rows.sort_by_key(|note| note.id);
        repo.preload(rows, Note::preload().labels())
            .await
            .expect("preload")
            .iter()
            .map(|note| {
                let mut names: Vec<String> = note
                    .labels()
                    .expect("labels are loaded")
                    .iter()
                    .map(|label| label.name.clone())
                    .collect();
                names.sort();
                names
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(load().await, [vec!["a", "b"], vec![]]);

    // Both notes share label 2.
    repo.add_label(2, 2).await.expect("add");
    assert_eq!(load().await, [vec!["a", "b"], vec!["b"]]);
}
