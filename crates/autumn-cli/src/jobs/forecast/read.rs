//! The job table, read once.

use std::collections::HashMap;
use std::time::Duration;

use tokio_postgres::Row;

use super::{COMMAND, Came, History, Lane, MAX_JOBS, SLICES, Snapshot, steady};
use crate::exit::Exit;
use crate::pg::{self, CommandError, ResultExt as _};

/// The columns of a [`Lane`]. Without a limit the key means nothing.
macro_rules! lane {
    () => {
        "queue, name, \
         CASE WHEN concurrency_limit IS NULL THEN NULL ELSE concurrency_key END AS key, \
         concurrency_limit AS job_limit"
    };
}

/// Microseconds from now until `$at`.
macro_rules! from_now {
    ($at:literal) => {
        concat!("(EXTRACT(EPOCH FROM ", $at, " - NOW()) * 1000000)::BIGINT")
    };
}

/// Waiting, delayed and running jobs. `$1` is the visibility timeout in
/// milliseconds: a claim older than that is lost. The job runs again, or has
/// failed when that was its last attempt. `$2` limits the rows. A job due after
/// seven days is past every forecast.
const JOBS_SQL: &str = concat!(
    "SELECT ",
    lane!(),
    ", status = 'running' AND claimed_at >= NOW() - $1::BIGINT * INTERVAL '1 millisecond' \
       AS running, \
     CASE WHEN status = 'running' THEN ",
    from_now!("started_at"),
    " ELSE ",
    from_now!("run_at"),
    " END AS at \
     FROM autumn_jobs \
     WHERE (status = 'running' \
            AND (attempt < max_attempts \
                 OR claimed_at >= NOW() - $1::BIGINT * INTERVAL '1 millisecond')) \
        OR (status = 'enqueued' AND run_at <= NOW() + INTERVAL '7 days') \
     ORDER BY run_at \
     LIMIT $2"
);

/// Jobs enqueued in the last `$1` seconds, by slice of `$2` seconds. A retry
/// has moved `run_at`, so only a first attempt shows the delay it was enqueued
/// with.
const ARRIVALS_SQL: &str = concat!(
    "SELECT queue, name, key, job_limit, delayed, slice, COUNT(*) AS count, \
            CASE WHEN delayed THEN SUM(delay) ELSE 0 END::BIGINT AS delay \
     FROM (SELECT ",
    lane!(),
    ", attempt = 1 AND run_at > enqueued_at + INTERVAL '1 second' AS delayed, \
       FLOOR(EXTRACT(EPOCH FROM NOW() - enqueued_at) / $2::BIGINT)::BIGINT AS slice, \
       EXTRACT(EPOCH FROM run_at - enqueued_at) * 1000000 AS delay \
       FROM autumn_jobs \
       WHERE enqueued_at > NOW() - $1::BIGINT * INTERVAL '1 second') AS came \
     GROUP BY 1, 2, 3, 4, 5, 6 \
     ORDER BY 1, 2, 3, 4, 5, 6"
);

/// The runs finished in the last `$1` seconds. The row keeps the time of the
/// last attempt only, so the others are counted as long as that one.
const HISTORY_SQL: &str = "\
    SELECT name, COUNT(*) AS runs, \
           (AVG(EXTRACT(EPOCH FROM finished_at - started_at) * attempt) * 1000000)::FLOAT8 \
             AS micros \
    FROM autumn_jobs \
    WHERE status IN ('completed', 'failed') AND started_at IS NOT NULL \
      AND finished_at > NOW() - $1::BIGINT * INTERVAL '1 second' \
    GROUP BY name";

/// The lanes seen so far, each once.
#[derive(Default)]
struct Lanes {
    index: HashMap<Lane, usize>,
    lanes: Vec<Lane>,
}

impl Lanes {
    fn of(&mut self, row: &Row) -> usize {
        let queue: &str = row.get("queue");
        let lane = Lane {
            queue: match queue.trim() {
                "" => "default".to_owned(),
                queue => queue.to_owned(),
            },
            name: row.get("name"),
            key: row.get("key"),
            limit: row
                .get::<_, Option<i32>>("job_limit")
                .map(|limit| usize::try_from(limit).unwrap_or(0)),
        };
        if let Some(at) = self.index.get(&lane) {
            return *at;
        }
        self.lanes.push(lane.clone());
        self.index.insert(lane, self.lanes.len() - 1);
        self.lanes.len() - 1
    }
}

/// Read the table in one snapshot.
///
/// # Errors
///
/// An [`Exit`] when the database cannot be read or more than [`MAX_JOBS`] wait.
pub fn snapshot(history: Duration, visibility_timeout_ms: u64) -> Result<Snapshot, Exit> {
    let db_url = crate::config::resolve_database_url()?;
    let history = i64::try_from(history.as_secs()).unwrap_or(i64::MAX);
    let visibility = i64::try_from(visibility_timeout_ms).unwrap_or(i64::MAX);
    let limit = i64::try_from(MAX_JOBS + 1).unwrap_or(i64::MAX);
    pg::block_on_or_exit(COMMAND, async {
        let mut client = pg::connect(COMMAND, &db_url).await?;
        let txn = client
            .build_transaction()
            .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .pg()?;
        let jobs = txn.query(JOBS_SQL, &[&visibility, &limit]).await.pg()?;
        if jobs.len() > MAX_JOBS {
            return Err(CommandError::Other(format!(
                "more than {MAX_JOBS} jobs wait, too many to forecast"
            )));
        }
        let arrivals = txn
            .query(ARRIVALS_SQL, &[&history, &(history / SLICES).max(1)])
            .await
            .pg()?;
        let finished = txn.query(HISTORY_SQL, &[&history]).await.pg()?;
        txn.commit().await.pg()?;
        Ok(decode(&jobs, &arrivals, &finished))
    })
}

fn decode(jobs: &[Row], arrivals: &[Row], finished: &[Row]) -> Snapshot {
    let mut lanes = Lanes::default();
    let mut snapshot = Snapshot::default();
    for row in jobs {
        let lane = lanes.of(row);
        // A running job with no `claimed_at` is lost too.
        let running = row.get::<_, Option<bool>>("running").unwrap_or(false);
        let at = row.get::<_, Option<i64>>("at").unwrap_or(0);
        if running {
            snapshot.running.push((lane, at.saturating_neg().max(0)));
        } else {
            snapshot.queued.push((lane, at));
        }
    }
    let came: Vec<Came> = arrivals
        .iter()
        .map(|row| Came {
            lane: lanes.of(row),
            delayed: row.get("delayed"),
            slice: row.get("slice"),
            count: row.get("count"),
            delay: row.get("delay"),
        })
        .collect();
    snapshot.history = finished
        .iter()
        .map(|row| {
            let job = History {
                runs: row.get("runs"),
                micros: row.get("micros"),
            };
            (row.get("name"), job)
        })
        .collect();
    snapshot.lanes = lanes.lanes;
    snapshot.arrivals = steady(&snapshot.lanes, &came);
    snapshot
}
