//! Profile of `save_many_skip_invalid`, the write of a generated CSV import.
//!
//! Workload: 400 actions on a contact table through the generated repository,
//! on a seeded fixture (`docs/perf/import-bad-rows/fixture.sql`) at three
//! sizes. 60% add a contact, 30% edit one, and 10% import a file of 50 to
//! 10,000 rows. A third of the files are clean. The others have rows that the
//! database rejects: a taken or repeated e-mail address, an unknown account, a
//! score below zero. Then one call for each of nine numbers of rejected rows
//! shows how one 1,000-row chunk scales, on a plain table, on one with a
//! counter cache and on one with commit hooks.
//!
//! It prints `pg_stat_statements`, buffer, WAL and transaction counters, and a
//! hash of what each call returned and of the end state. A statement that
//! fails is not in `pg_stat_statements`, so the buffers come from
//! `pg_statio_user_tables` and the failed batches from `xact_rollback`.
//! `docs/perf/import-bad-rows/README.md` holds the results.
//!
//! It needs a Postgres 16 with `shared_preload_libraries = pg_stat_statements`,
//! and does nothing without its URL:
//!
//! ```text
//! IMPORT_PROFILE_DATABASE_URL=postgres://… cargo test -p autumn-web \
//!   --features test-support --test integration_tests import_bad_rows_profile \
//!   -- --ignored --nocapture
//! ```

#![cfg(all(feature = "db", feature = "test-support", not(feature = "sqlite")))]

use std::fmt::Write as _;
use std::time::Duration;

use autumn_web::config::DatabaseConfig;
use autumn_web::hooks::MutationHooks;
use autumn_web::reexports::diesel::{self, QueryableByName, sql_types};
use autumn_web::reexports::diesel_async::pooled_connection::deadpool::Pool as DeadPool;
use autumn_web::reexports::diesel_async::{
    AsyncConnection as _, AsyncPgConnection, RunQueryDsl, SimpleAsyncConnection,
};
use autumn_web::{AutumnError, Patch};

const FIXTURE: &str = include_str!("../../../../docs/perf/import-bad-rows/fixture.sql");
const HOOK_QUEUE: [&str; 2] = [
    include_str!(
        "../../repository_commit_hook_migrations/20260515000000_create_repository_commit_hook_queue/up.sql"
    ),
    include_str!(
        "../../repository_commit_hook_migrations/20261019120000_commit_hook_sweep_index/up.sql"
    ),
];
const TIERS: [i64; 3] = [100_000, 500_000, 2_000_000];
const ACTIONS: u64 = 400;
/// Rejected rows in one 1,000-row call.
const REJECTED: [u64; 9] = [0, 1, 3, 10, 30, 100, 200, 500, 1_000];

mod schema {
    autumn_web::reexports::diesel::table! {
        imp_accounts (id) {
            id -> Int8,
            name -> Text,
            imp_member_count -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        imp_contacts (id) {
            id -> Int8,
            account_id -> Int8,
            email -> Text,
            name -> Text,
            phone -> Nullable<Text>,
            score -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        imp_members (id) {
            id -> Int8,
            account_id -> Int8,
            email -> Text,
            name -> Text,
            phone -> Nullable<Text>,
            score -> Int8,
        }
    }
    autumn_web::reexports::diesel::table! {
        imp_leads (id) {
            id -> Int8,
            account_id -> Int8,
            email -> Text,
            name -> Text,
            phone -> Nullable<Text>,
            score -> Int8,
        }
    }
}

use schema::{imp_accounts, imp_contacts, imp_leads, imp_members};

#[autumn_web::model(table = "imp_accounts")]
pub struct ImpAccount {
    #[id]
    pub id: i64,
    pub name: String,
    pub imp_member_count: i64,
}

#[autumn_web::model(table = "imp_contacts")]
pub struct ImpContact {
    #[id]
    pub id: i64,
    pub account_id: i64,
    pub email: String,
    pub name: String,
    pub phone: Option<String>,
    pub score: i64,
}

#[autumn_web::repository(ImpContact, table = "imp_contacts")]
pub trait ImpContactRepository {}

#[autumn_web::model(table = "imp_members")]
#[belongs_to(ImpAccount, fk = account_id, counter_cache)]
pub struct ImpMember {
    #[id]
    pub id: i64,
    pub account_id: i64,
    pub email: String,
    pub name: String,
    pub phone: Option<String>,
    pub score: i64,
}

#[autumn_web::repository(ImpMember, table = "imp_members")]
pub trait ImpMemberRepository {}

#[autumn_web::model(table = "imp_leads")]
pub struct ImpLead {
    #[id]
    pub id: i64,
    pub account_id: i64,
    pub email: String,
    pub name: String,
    pub phone: Option<String>,
    pub score: i64,
}

#[derive(Clone, Default)]
pub struct ImpLeadHooks;

impl MutationHooks for ImpLeadHooks {
    type Model = ImpLead;
    type NewModel = NewImpLead;
    type UpdateModel = UpdateImpLead;
}

#[autumn_web::repository(
    ImpLead,
    table = "imp_leads",
    hooks = ImpLeadHooks,
    commit_hooks = true
)]
pub trait ImpLeadRepository {}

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

/// The text of a batch `INSERT` depends on its number of rows, so its forms
/// are put together.
const PROFILE_SQL: &str = "\
    WITH s AS ( \
        SELECT CASE WHEN query ~ 'INSERT.*\\), \\(' THEN 'batch: ' || split_part(query, ' VALUES ', 1) \
                    ELSE regexp_replace(query, '\\s+', ' ', 'g') END AS q, \
               SUM(calls) AS calls, SUM(rows) AS rows, SUM(shared_blks_hit + shared_blks_read) AS buffers, \
               SUM(temp_blks_written) AS temp, SUM(wal_records) AS recs, SUM(wal_bytes)::bigint AS wal \
        FROM pg_stat_statements \
        WHERE toplevel AND dbid = (SELECT oid FROM pg_database WHERE datname = current_database()) \
          AND query !~* 'pg_stat|pg_catalog|pg_current|pg_terminate|AS line|AS ready|SKIP LOCKED|status = .completed.' \
        GROUP BY 1 \
    ), t AS (SELECT SUM(calls) AS c, SUM(buffers) AS b, SUM(wal) AS w, SUM(recs) AS r, SUM(temp) AS tmp FROM s) \
    SELECT line FROM ( \
        SELECT 0 AS o, 0::numeric AS k, format('statements=%s buffers=%s temp=%s wal_records=%s wal_bytes=%s', \
               c, b, tmp, r, w) AS line FROM t \
        UNION ALL \
        SELECT 1, -calls, format('calls=%s (%s%%) buffers=%s (%s%%) rows=%s wal_records=%s wal_bytes=%s | %s', \
               calls, round(100.0 * calls / c, 1), buffers, round(100.0 * buffers / GREATEST(b, 1), 1), \
               rows, recs, wal, left(q, 150)) \
        FROM s, t \
    ) x ORDER BY o, k, line LIMIT 14";

const COUNTERS: [&str; 7] = [
    "commits",
    "rollbacks",
    "table_buffers",
    "tuples_written",
    "wal_records",
    "wal_bytes",
    "wal_syncs",
];

/// Counters that also see failed statements, in the order of [`COUNTERS`].
const COUNTERS_SQL: &str = "\
    SELECT unnest(ARRAY[ \
        (SELECT xact_commit FROM pg_stat_database WHERE datname = current_database()), \
        (SELECT xact_rollback FROM pg_stat_database WHERE datname = current_database()), \
        (SELECT SUM(heap_blks_hit + heap_blks_read + COALESCE(idx_blks_hit, 0) + COALESCE(idx_blks_read, 0)) \
           FROM pg_statio_user_tables)::bigint, \
        (SELECT SUM(n_tup_ins + n_tup_upd) FROM pg_stat_user_tables)::bigint, \
        (SELECT wal_records FROM pg_stat_wal), \
        (SELECT wal_bytes FROM pg_stat_wal)::bigint, \
        (SELECT wal_sync FROM pg_stat_wal)])::text AS line";

/// The rows left, without the ids: a failed insert also takes one.
const STATE_SQL: &str = "\
    SELECT format('contacts=%s %s members=%s %s leads=%s %s counters=%s wrong_counters=%s hooks=%s', \
        (SELECT COUNT(*) FROM imp_contacts), \
        (SELECT md5(string_agg(concat_ws('|', account_id, email, name, phone, score), ',' ORDER BY id)) FROM imp_contacts), \
        (SELECT COUNT(*) FROM imp_members), \
        (SELECT md5(string_agg(concat_ws('|', account_id, email, name, phone, score), ',' ORDER BY id)) FROM imp_members), \
        (SELECT COUNT(*) FROM imp_leads), \
        (SELECT md5(string_agg(concat_ws('|', account_id, email, name, phone, score), ',' ORDER BY id)) FROM imp_leads), \
        (SELECT md5(string_agg(imp_member_count::text, ',' ORDER BY id)) FROM imp_accounts), \
        (SELECT COUNT(*) FROM imp_accounts a WHERE imp_member_count <> \
            (SELECT COUNT(*) FROM imp_members m WHERE m.account_id = a.id)), \
        (SELECT COUNT(*) FROM autumn_repository_commit_hooks)) AS line";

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
}

fn id(n: u64) -> i64 {
    i64::try_from(n).expect("fits")
}

fn contact(rng: &mut Rng, accounts: u64, name: String) -> NewImpContact {
    let tag = rng.below(u64::MAX);
    NewImpContact {
        account_id: id(1 + rng.below(accounts)),
        email: format!("{tag:016x}@example.com"),
        name,
        phone: (tag % 5 < 2).then(|| format!("+1555{:07}", tag % 10_000_000)),
        score: id(tag % 1_000),
    }
}

/// Make `row` one that the database rejects.
fn spoil(rng: &mut Rng, row: &mut NewImpContact, taken: &[String]) {
    match rng.below(10) {
        // Most rejected rows are people that the table already has.
        0..=6 => row
            .email
            .clone_from(&taken[usize::try_from(rng.below(taken.len() as u64)).expect("fits")]),
        7..=8 => row.account_id = i64::MAX,
        _ => row.score = -1,
    }
}

/// A file of `size` rows. About `per_mille` of 1,000 are rejected.
fn file(
    rng: &mut Rng,
    accounts: u64,
    name: &str,
    size: u64,
    per_mille: u64,
    taken: &[String],
) -> Vec<NewImpContact> {
    (0..size)
        .map(|line| {
            let mut row = contact(rng, accounts, format!("{name} line {line}"));
            if rng.below(1_000) < per_mille {
                spoil(rng, &mut row, taken);
            }
            row
        })
        .collect()
}

/// What a call returned: the saved rows in order, and each failure.
fn note(log: &mut String, saved: impl Iterator<Item = String>, failures: &[(usize, AutumnError)]) {
    for email in saved {
        writeln!(log, "+{email}").expect("string");
    }
    for (index, error) in failures {
        writeln!(log, "-{index}:{error}").expect("string");
    }
}

async fn run_actions(
    repo: &PgImpContactRepository,
    contacts: u64,
    taken: &[String],
    log: &mut String,
) {
    let mut rng = Rng(42);
    let accounts = contacts / 50;
    for n in 0..ACTIONS {
        match rng.below(100) {
            0..=59 => {
                let row = contact(&mut rng, accounts, format!("Action {n}"));
                repo.save(&row).await.expect("add");
            }
            60..=89 => {
                let changes = UpdateImpContact {
                    name: Patch::Set(format!("Edited in action {n}")),
                    ..Default::default()
                };
                repo.update(id(1 + rng.below(contacts)), &changes)
                    .await
                    .expect("edit");
            }
            _ => {
                let size = match rng.below(100) {
                    0..=69 => 50 + rng.below(451),
                    70..=94 => 1_000 + rng.below(2_001),
                    _ => 10_000,
                };
                let per_mille = match rng.below(100) {
                    0..=34 => 0,
                    35..=69 => 5,
                    70..=89 => 30,
                    // An old file with some new rows.
                    _ => 600,
                };
                let rows = file(
                    &mut rng,
                    accounts,
                    &format!("Import {n}"),
                    size,
                    per_mille,
                    taken,
                );
                let (saved, failures) = repo.save_many_skip_invalid(&rows).await.expect("import");
                assert!(saved.is_sorted_by_key(|row| row.id));
                note(log, saved.into_iter().map(|row| row.email), &failures);
            }
        }
    }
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

async fn fixture(conn: &mut AsyncPgConnection, contacts: i64) {
    // `VACUUM` cannot run in the implicit transaction of a multi-statement
    // string, so send the fixture one statement at a time.
    for statement in split_statements(&FIXTURE.replace("{CONTACTS}", &contacts.to_string())) {
        conn.batch_execute(&statement)
            .await
            .unwrap_or_else(|e| panic!("{e}: {statement}"));
    }
    for up in HOOK_QUEUE {
        conn.batch_execute(up).await.expect("hook queue migration");
    }
}

fn open_pool(url: &str) -> Pool {
    // The pool a production app uses, with its own way to check a connection.
    autumn_web::db::create_pool(&DatabaseConfig {
        url: Some(url.to_owned()),
        pool_size: 2,
        ..Default::default()
    })
    .expect("pool")
    .expect("a database URL is set")
}

async fn counters(conn: &mut AsyncPgConnection) -> Vec<i64> {
    lines(conn, COUNTERS_SQL)
        .await
        .iter()
        .map(|value| value.parse().expect("number"))
        .collect()
}

/// Close every other connection. A backend reports its last counters when it
/// exits, and the hook dispatcher keeps the pool of an earlier call open.
async fn close_others(conn: &mut AsyncPgConnection) {
    lines(
        conn,
        "SELECT pg_terminate_backend(pid, 5000)::text AS line FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid()",
    )
    .await;
}

/// The profile of `work`, on its own connections.
async fn measure<F: Future<Output = ()>>(
    conn: &mut AsyncPgConnection,
    url: &str,
    work: impl FnOnce(Pool) -> F,
) -> (String, Vec<String>) {
    conn.batch_execute("CHECKPOINT").await.expect("checkpoint");
    close_others(conn).await;
    // This connection reports its own counters at most once a second.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    lines(conn, "SELECT pg_stat_statements_reset()::text AS line").await;
    let before = counters(conn).await;
    work(open_pool(url)).await;
    close_others(conn).await;
    let after = counters(conn).await;
    let profile = lines(conn, PROFILE_SQL).await;
    let delta: Vec<String> = COUNTERS
        .iter()
        .zip(after.iter().zip(&before))
        .map(|(name, (after, before))| format!("{name}={}", after - before))
        .collect();
    (delta.join(" "), profile)
}

async fn hash(conn: &mut AsyncPgConnection, log: &str) -> String {
    lines(conn, &format!("SELECT md5($x${log}$x$) AS line"))
        .await
        .remove(0)
}

#[derive(Clone, Copy)]
enum Table {
    Contacts,
    Members,
    Leads,
}

/// One call with 1,000 rows, `rejected` of them bad.
async fn one_call(pool: Pool, table: Table, rows: Vec<NewImpContact>, log: &mut String) {
    match table {
        Table::Contacts => {
            let repo = PgImpContactRepository::with_pool_untracked(pool);
            let (saved, failures) = repo.save_many_skip_invalid(&rows).await.expect("import");
            note(log, saved.into_iter().map(|row| row.email), &failures);
        }
        Table::Members => {
            let rows: Vec<NewImpMember> = rows
                .into_iter()
                .map(|row| NewImpMember {
                    account_id: row.account_id,
                    email: row.email,
                    name: row.name,
                    phone: row.phone,
                    score: row.score,
                })
                .collect();
            let repo = PgImpMemberRepository::with_pool_untracked(pool);
            let (saved, failures) = repo.save_many_skip_invalid(&rows).await.expect("import");
            note(log, saved.into_iter().map(|row| row.email), &failures);
        }
        Table::Leads => {
            let rows: Vec<NewImpLead> = rows
                .into_iter()
                .map(|row| NewImpLead {
                    account_id: row.account_id,
                    email: row.email,
                    name: row.name,
                    phone: row.phone,
                    score: row.score,
                })
                .collect();
            let repo = PgImpLeadRepository::with_pool_untracked(pool);
            let (saved, failures) = repo.save_many_skip_invalid(&rows).await.expect("import");
            note(log, saved.into_iter().map(|row| row.email), &failures);
        }
    }
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers) or IMPORT_PROFILE_DATABASE_URL"]
async fn import_bad_rows_profile() {
    let Ok(url) = std::env::var("IMPORT_PROFILE_DATABASE_URL") else {
        println!("IMPORT_PROFILE_DATABASE_URL is not set: nothing to profile");
        return;
    };
    let mut conn = AsyncPgConnection::establish(&url)
        .await
        .expect("side connection");
    conn.batch_execute("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .await
        .expect("extension");

    for contacts in TIERS {
        fixture(&mut conn, contacts).await;
        // Addresses that all three tables have.
        let taken = lines(
            &mut conn,
            "SELECT email AS line FROM imp_contacts WHERE id <= 50000 ORDER BY id",
        )
        .await;
        let mut log = String::new();
        let (delta, profile) = measure(&mut conn, &url, async |pool| {
            let repo = PgImpContactRepository::with_pool_untracked(pool);
            let contacts = u64::try_from(contacts).expect("fits");
            run_actions(&repo, contacts, &taken, &mut log).await;
        })
        .await;
        println!("\n=== {ACTIONS} actions, CONTACTS={contacts} ===\n{delta}");
        for line in profile {
            println!("{line}");
        }
        println!("returned md5={}", hash(&mut conn, &log).await);

        let mut log = String::new();
        for (name, table) in [
            ("plain", Table::Contacts),
            ("counter cache", Table::Members),
            ("commit hooks", Table::Leads),
        ] {
            println!("--- one call with 1,000 rows, {name} ---");
            for rejected in REJECTED {
                let mut rng = Rng(rejected + 7);
                let accounts = u64::try_from(contacts).expect("fits") / 50;
                let mut rows = file(&mut rng, accounts, "call", 1_000, 0, &taken);
                // `rejected` lines, spread by a full-cycle step.
                let start = rng.below(1_000);
                for k in 0..rejected {
                    let line = usize::try_from((start + k * 387) % 1_000).expect("fits");
                    spoil(&mut rng, &mut rows[line], &taken);
                }
                let (delta, profile) = measure(&mut conn, &url, async |pool| {
                    one_call(pool, table, rows, &mut log).await;
                })
                .await;
                // The hook dispatcher runs beside the call and adds to the
                // counters. Its statements are left out of the profile.
                if matches!(table, Table::Leads) {
                    println!("rejected={rejected} {}", profile[0]);
                } else {
                    println!("rejected={rejected} {} | {delta}", profile[0]);
                }
            }
        }
        println!("returned md5={}", hash(&mut conn, &log).await);
        println!("{}", lines(&mut conn, STATE_SQL).await[0]);
    }
}
