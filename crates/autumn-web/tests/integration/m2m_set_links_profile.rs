//! Profile of the generated `set_{plural}` of a many-to-many association.
//!
//! Workload: 4,000 actions on a blog through the generated repository, on a
//! seeded fixture (`docs/perf/m2m-set-links/fixture.sql`) at three sizes. 60%
//! show a post with its tags, 5% list the newest 20 posts with their tags, 7%
//! publish a post with tags, 25% save the edit form of a post, 3% add one tag.
//! The edit form sends the title and all the tags again, as a form does: 80%
//! of the edits leave the tags as they were, 15% swap one, 5% choose new ones.
//! Then one `set_tags` for each of four list lengths shows what one call costs.
//!
//! It prints `pg_stat_statements`, table counters, and a hash of the end state
//! and of every page read. `docs/perf/m2m-set-links/README.md` holds the
//! results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! M2M_SET_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests m2m_set_links_profile \
//!   -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::fmt::Write as _;
use std::time::Duration;

use autumn_web::Patch;
use autumn_web::config::DatabaseConfig;
use autumn_web::reexports::diesel::{self, QueryableByName, prelude::*, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};

const FIXTURE: &str = include_str!("../../../../docs/perf/m2m-set-links/fixture.sql");
const TIERS: [i64; 3] = [50_000, 200_000, 800_000];
const ACTIONS: u64 = 4_000;
const LENGTHS: [i64; 4] = [1, 5, 25, 100];

mod schema {
    autumn_web::reexports::diesel::table! {
        mt_posts (id) {
            id -> Int8,
            title -> Text,
            body -> Text,
            published_at -> Nullable<Timestamp>,
        }
    }
    autumn_web::reexports::diesel::table! {
        mt_tags (id) {
            id -> Int8,
            name -> Text,
            slug -> Text,
        }
    }
}

use schema::{mt_posts, mt_tags};

#[autumn_web::model(table = "mt_tags")]
pub struct MtTag {
    #[id]
    pub id: i64,
    pub name: String,
    pub slug: String,
}

#[autumn_web::model(table = "mt_posts")]
#[has_many(
    MtTag,
    through = mt_post_tags,
    name = tags,
    fk = post_id,
    target_fk = tag_id,
    helper = "tag"
)]
pub struct MtPost {
    #[id]
    pub id: i64,
    pub title: String,
    pub body: String,
    pub published_at: Option<autumn_web::time::civil::DateTime>,
}

#[autumn_web::repository(MtPost, table = "mt_posts")]
pub trait MtPostRepository {}

type Pool = DeadPool<autumn_web::RuntimeConnection>;

#[derive(QueryableByName)]
struct Line {
    #[diesel(sql_type = sql_types::Text)]
    line: String,
}

/// One text line for each row of `sql`, which must select a `line` column.
async fn lines(conn: &mut AsyncPgConnection, sql: &str) -> Vec<String> {
    let rows: Vec<Line> = diesel::sql_query(sql)
        .load(conn)
        .await
        .unwrap_or_else(|e| panic!("{e}: {sql}"));
    rows.into_iter().map(|row| row.line).collect()
}

/// The statements of the workload, without the harness's own. An `INSERT` of
/// links has one text for each row count, so those are added up.
const PROFILE_SQL: &str = "\
    WITH s AS ( \
        SELECT regexp_replace(query, '\\(\\$1, \\$2\\)(, \\(\\$\\d+, \\$\\d+\\))*', '(one or more links)') AS q, \
               SUM(calls) AS calls, SUM(rows) AS rows, \
               SUM(shared_blks_hit + shared_blks_read) AS buffers, SUM(shared_blks_read) AS disk, \
               SUM(temp_blks_written) AS temp, SUM(wal_records) AS recs, SUM(wal_bytes)::bigint AS wal \
        FROM pg_stat_statements \
        WHERE toplevel AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
          AND query !~* 'pg_stat_|pg_catalog|AS line|CHECKPOINT' \
        GROUP BY 1 \
    ), t AS (SELECT SUM(buffers) AS b, SUM(calls) AS c, SUM(wal) AS w, SUM(recs) AS r, \
                    SUM(temp) AS tmp FROM s) \
    SELECT line FROM ( \
        SELECT 0 AS o, 0::numeric AS k, format('TOTAL calls=%s buffers=%s temp=%s wal_records=%s wal_bytes=%s', \
               c, b, tmp, r, w) AS line FROM t \
        UNION ALL \
        SELECT 1, -buffers, format('buffers=%s (%s%%) calls=%s (%s%%) disk=%s rows=%s wal_records=%s wal_bytes=%s (%s%%) | %s', \
               buffers, round(100.0 * buffers / GREATEST(b, 1), 1), calls, round(100.0 * calls / c, 1), disk, \
               rows, recs, wal, round(100.0 * wal / GREATEST(w, 1), 1), left(q, 300)) \
        FROM s, t \
    ) x ORDER BY o, k, line";

const TABLES_SQL: &str = "\
    SELECT format('%s seq_scan=%s idx_scan=%s n_tup_ins=%s n_tup_upd=%s n_tup_del=%s n_dead_tup=%s', \
                  relname, seq_scan, idx_scan, n_tup_ins, n_tup_upd, n_tup_del, n_dead_tup) AS line \
    FROM pg_stat_user_tables WHERE relname LIKE 'mt\\_%' ORDER BY relname";

const STATE_SQL: &str = "\
    SELECT format('posts=%s md5=%s links=%s md5=%s', \
        (SELECT COUNT(*) FROM mt_posts), \
        (SELECT md5(string_agg(md5(p::text), '' ORDER BY id)) FROM mt_posts p), \
        (SELECT COUNT(*) FROM mt_post_tags), \
        (SELECT md5(string_agg(post_id || ':' || tag_id, ',' ORDER BY post_id, tag_id)) \
         FROM mt_post_tags)) AS line";

/// Deterministic stream (splitmix64), so both arms run the same actions.
struct Rng(u64);

impl Rng {
    const fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }

    fn id(&mut self, n: i64) -> i64 {
        1 + i64::try_from(self.below(u64::try_from(n).expect("fits"))).expect("fits")
    }

    /// A tag id, skewed to the low ids as the fixture is.
    fn tag(&mut self, tags: i64) -> i64 {
        let bound = self.id(tags);
        let bound = self.id(bound);
        self.id(bound)
    }

    fn tags(&mut self, tags: i64) -> Vec<i64> {
        let count = match self.below(10) {
            0 => 0,
            1..=8 => 1 + self.below(8),
            _ => 9 + self.below(17),
        };
        (0..count).map(|_| self.tag(tags)).collect()
    }
}

/// The tag ids of a post in id order, as its page shows them.
async fn show(repo: &PgMtPostRepository, posts: Vec<MtPost>, pages: &mut String) -> Vec<i64> {
    let posts = repo
        .preload(posts, MtPost::preload().tags())
        .await
        .expect("preload");
    let mut last = Vec::new();
    for post in &posts {
        last = post.tags().expect("loaded").iter().map(|t| t.id).collect();
        last.sort_unstable();
        write!(pages, "{}:{}:{last:?};", post.id, post.title).expect("string");
    }
    last
}

async fn newest(pool: &Pool) -> Vec<MtPost> {
    let mut conn = pool.get().await.expect("checkout");
    mt_posts::table
        .filter(mt_posts::published_at.is_not_null())
        .order((mt_posts::published_at.desc(), mt_posts::id.desc()))
        .limit(20)
        .select(MtPost::as_select())
        .load(&mut conn)
        .await
        .expect("newest")
}

async fn run_actions(repo: &PgMtPostRepository, pool: &Pool, posts: i64) -> String {
    let tags = (posts / 100).max(500);
    let mut rng = Rng(42);
    let mut pages = String::new();
    for n in 0..ACTIONS {
        match rng.below(100) {
            0..=59 => {
                let id = rng.id(posts);
                let post = repo.find_by_id(id).await.expect("find").expect("exists");
                show(repo, vec![post], &mut pages).await;
            }
            60..=64 => {
                let page = newest(pool).await;
                show(repo, page, &mut pages).await;
            }
            65..=71 => {
                let new = NewMtPost {
                    title: format!("Published in action {n}"),
                    body: "A new post. ".repeat(20 + usize::try_from(n % 90).expect("fits")),
                    published_at: None,
                };
                let post = repo.save(&new).await.expect("save");
                let chosen = rng.tags(tags);
                repo.set_tags(post.id, &chosen).await.expect("set");
            }
            72..=96 => {
                // The form: load the post and its tags, then send all of them.
                let id = rng.id(posts);
                let post = repo.find_by_id(id).await.expect("find").expect("exists");
                let mut chosen = show(repo, vec![post], &mut pages).await;
                match rng.below(100) {
                    0..=79 => {}
                    80..=94 => {
                        chosen.pop();
                        chosen.push(rng.tag(tags));
                    }
                    _ => chosen = rng.tags(tags),
                }
                let changes = UpdateMtPost {
                    title: Patch::Set(format!("Edited in action {n}")),
                    ..Default::default()
                };
                repo.update(id, &changes).await.expect("update");
                repo.set_tags(id, &chosen).await.expect("set");
            }
            _ => {
                let (post, tag) = (rng.id(posts), rng.tag(tags));
                repo.add_tag(post, tag).await.expect("add");
            }
        }
    }
    pages
}

/// Split at each `;` that ends a line.
fn split_statements(sql: &str) -> Vec<String> {
    let mut statements = Vec::new();
    let mut current = String::new();
    for line in sql.lines().filter(|line| !line.starts_with("--")) {
        current.push_str(line);
        current.push('\n');
        if line.trim_end().ends_with(';') {
            statements.push(std::mem::take(&mut current));
        }
    }
    statements
}

async fn fixture(conn: &mut AsyncPgConnection, posts: i64) {
    // `VACUUM` cannot run in the implicit transaction of a multi-statement
    // string, so send the fixture one statement at a time.
    for statement in split_statements(&FIXTURE.replace("{POSTS}", &posts.to_string())) {
        conn.batch_execute(&statement)
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
}

async fn reset(conn: &mut AsyncPgConnection) {
    lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
    lines(conn, "SELECT pg_stat_reset()::text AS line").await;
}

/// One `set_tags` on a post with `length` tags, after one that is not counted,
/// so that no first touch of a page after a checkpoint is in the numbers.
async fn single_calls(repo: &PgMtPostRepository, conn: &mut AsyncPgConnection, tags: i64) {
    for (post, length) in (1..).zip(LENGTHS) {
        let base: Vec<i64> = (0..length).map(|i| 1 + i * (tags / 250)).collect();
        let other: Vec<i64> = base.iter().map(|id| id + 1).collect();
        let mut swapped = base.clone();
        swapped[0] = 2;
        for (name, wanted) in [
            ("unchanged", &base),
            ("one swapped", &swapped),
            ("all new", &other),
        ] {
            repo.set_tags(post, &other).await.expect("warm");
            repo.set_tags(post, &base).await.expect("before");
            reset(conn).await;
            repo.set_tags(post, wanted).await.expect("set");
            let profile = lines(conn, PROFILE_SQL).await;
            println!("tags={length} {name}: {}", profile[0]);
            if length == 25 {
                for line in &profile[1..] {
                    println!("    {line}");
                }
            }
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or M2M_SET_PROFILE_DATABASE_URL"]
async fn m2m_set_links_profile() {
    let Ok(url) = std::env::var("M2M_SET_PROFILE_DATABASE_URL") else {
        println!("M2M_SET_PROFILE_DATABASE_URL is not set: nothing to profile");
        return;
    };
    let mut conn = AsyncPgConnection::establish(&url)
        .await
        .expect("side connection");
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .expect("extension");

    for posts in TIERS {
        fixture(&mut conn, posts).await;
        // A new pool for each size: the last one's plans are for other tables.
        let pool: Pool = autumn_web::db::create_pool(&DatabaseConfig {
            url: Some(url.clone()),
            pool_size: 4,
            ..Default::default()
        })
        .expect("pool")
        .expect("a database URL is set");
        let repo = PgMtPostRepository::with_pool_untracked(pool.clone());
        conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
        reset(&mut conn).await;
        let pages = run_actions(&repo, &pool, posts).await;
        println!("\n=== {ACTIONS} actions, POSTS={posts} ===");
        for line in lines(&mut conn, PROFILE_SQL).await {
            println!("{line}");
        }
        // An idle backend sends its last table counters after 10 s.
        tokio::time::sleep(Duration::from_secs(11)).await;
        for sql in [TABLES_SQL, STATE_SQL] {
            for line in lines(&mut conn, sql).await {
                println!("{line}");
            }
        }
        let hash = lines(&mut conn, &format!("SELECT md5($x${pages}$x$) AS line")).await;
        println!("pages bytes={} md5={}", pages.len(), hash[0]);
        println!("--- one set_tags ---");
        single_calls(&repo, &mut conn, (posts / 100).max(500)).await;
        println!("{}", lines(&mut conn, STATE_SQL).await[0]);
    }
}
