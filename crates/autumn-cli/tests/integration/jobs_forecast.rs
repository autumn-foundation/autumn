//! `autumn jobs forecast` against a real job table.

use std::path::Path;
use std::process::Command;

/// The framework's own job migrations, in order.
const SCHEMA: [&str; 4] = [
    include_str!("../../../autumn-web/migrations/20260513000000_create_job_queue/up.sql"),
    include_str!(
        "../../../autumn-web/migrations/20260610000000_add_job_uniqueness_concurrency/up.sql"
    ),
    include_str!(
        "../../../autumn-web/migrations/20260611000000_add_pending_unique_key_to_jobs/up.sql"
    ),
    include_str!("../../../autumn-web/migrations/20260628000000_add_queue_to_jobs/up.sql"),
];

/// `send` takes 10 s and half of its jobs needed a second attempt, so a job
/// costs 15 s of worker time. They came one a minute. 40 jobs of it wait. One
/// more is claimed, and two claims are lost, one of them on the last attempt,
/// so that job has failed. `sync` may run once at a time. A job of last month
/// and one due in ten days must not count.
const ROWS: &str = "
    INSERT INTO autumn_jobs (id, name, queue, status, attempt, enqueued_at, run_at,
                             started_at, finished_at)
      SELECT 'done-' || i, 'send', 'bulk', 'completed', 1 + i % 2, NOW() - i * INTERVAL '1 minute',
             NOW() - i * INTERVAL '1 minute', NOW() - INTERVAL '70 seconds',
             NOW() - INTERVAL '60 seconds'
      FROM generate_series(1, 60) i;
    INSERT INTO autumn_jobs (id, name, queue, status, enqueued_at, run_at, started_at, finished_at)
      VALUES ('old', 'send', 'bulk', 'completed', NOW() - INTERVAL '30 days',
              NOW() - INTERVAL '30 days', NOW() - INTERVAL '30 days', NOW() - INTERVAL '29 days'),
             ('sync-done', 'sync', 'default', 'failed', NOW() - INTERVAL '3 days',
              NOW() - INTERVAL '3 days', NOW() - INTERVAL '50 seconds',
              NOW() - INTERVAL '30 seconds');
    INSERT INTO autumn_jobs (id, name, queue, enqueued_at, run_at)
      SELECT 'wait-' || i, 'send', 'bulk', NOW() - INTERVAL '2 days', NOW() - INTERVAL '5 minutes'
      FROM generate_series(1, 40) i;
    INSERT INTO autumn_jobs (id, name, queue, enqueued_at, run_at)
      VALUES ('later', 'send', 'bulk', NOW() - INTERVAL '2 days', NOW() + INTERVAL '10 days');
    INSERT INTO autumn_jobs (id, name, queue, status, enqueued_at, run_at, started_at, claimed_at)
      VALUES ('run', 'send', 'bulk', 'running', NOW() - INTERVAL '2 days', NOW(), NOW(), NOW()),
             ('lost', 'send', 'bulk', 'running', NOW() - INTERVAL '2 days', NOW(), NOW(),
              NOW() - INTERVAL '1 hour');
    INSERT INTO autumn_jobs (id, name, queue, status, attempt, max_attempts, enqueued_at, run_at,
                             started_at, claimed_at)
      VALUES ('failed', 'send', 'bulk', 'running', 5, 5, NOW() - INTERVAL '2 days', NOW(), NOW(),
              NOW() - INTERVAL '1 hour');
    INSERT INTO autumn_jobs (id, name, queue, enqueued_at, run_at, concurrency_limit)
      SELECT 'sync-' || i, 'sync', 'default', NOW() - INTERVAL '2 days', NOW(), 1
      FROM generate_series(1, 3) i;";

fn forecast(dir: &Path, url: &str, args: &[&str]) -> (String, String, Option<i32>) {
    let output = Command::new(env!("CARGO_BIN_EXE_autumn"))
        .args(["jobs", "forecast"])
        .args(args)
        .current_dir(dir)
        .env("AUTUMN_DATABASE__URL", url)
        .env_remove("AUTUMN_ENV")
        .output()
        .expect("autumn runs");
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.code(),
    )
}

/// The report's row of `queue`, its columns joined with one space.
fn row(report: &str, queue: &str) -> String {
    let line = report
        .lines()
        .find(|line| line.trim_start().starts_with(queue))
        .unwrap_or_else(|| panic!("no row for {queue}:\n{report}"));
    line.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers)"]
async fn forecast_reads_the_backlog_the_history_and_the_lost_claims() {
    use testcontainers::runners::AsyncRunner as _;
    use testcontainers_modules::postgres::Postgres;

    let container = Postgres::default().start().await.expect("Postgres starts");
    let host = container.get_host().await.unwrap();
    let port = container.get_host_port_ipv4(5432).await.unwrap();
    let url = format!("postgres://postgres:postgres@{host}:{port}/postgres");
    let (client, connection) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
        .await
        .expect("connects");
    tokio::spawn(connection);
    for sql in SCHEMA.iter().chain([&ROWS]) {
        client.batch_execute(sql).await.expect("fixture applies");
    }

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("autumn.toml"),
        "[jobs]\nbackend = \"postgres\"\nworkers = 4\n",
    )
    .unwrap();

    let (report, stderr, code) = forecast(dir.path(), &url, &["--history", "1h"]);
    assert_eq!(code, Some(0), "{report}{stderr}");
    assert!(report.contains("1 process with 4 workers each"), "{report}");
    // 40 waiting and the lost claim.
    let bulk = row(&report, "bulk");
    assert!(bulk.starts_with("bulk 41 5m"), "{report}");
    assert!(bulk.contains(" 1 1.0 in "), "{report}");
    // `sync` takes 20 s and runs one at a time: the third starts at 40 s.
    assert!(
        row(&report, "default").starts_with("default 3 "),
        "{report}"
    );

    // 42 jobs of 15 s and 3 of 20 s on 4 workers take longer than two minutes.
    let (report, stderr, code) = forecast(dir.path(), &url, &["--within", "2m"]);
    assert_eq!(code, Some(3), "{report}{stderr}");
    assert!(
        report.contains("workers in each process would be enough (now 4)."),
        "{report}"
    );

    std::fs::write(dir.path().join("autumn.toml"), "").unwrap();
    let (report, stderr, code) = forecast(dir.path(), &url, &[]);
    assert_eq!(code, Some(1), "{report}{stderr}");
    assert!(stderr.contains("jobs.backend is \"local\""), "{stderr}");
}
