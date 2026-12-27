//! Integration tests for `autumn experiments` (issue #1243).
//!
//! These prove the command works end-to-end against real Postgres **without**
//! the `psql` binary on `PATH` — the exact failure mode reported on Windows,
//! reproduced here on Linux by pointing `PATH` at an empty directory.
//!
//! Require Docker (via testcontainers); marked `#[ignore]` so they only run
//! when explicitly requested.
//!
//! Run with:
//!   cargo test -p autumn-cli --test experiments -- --ignored --nocapture

mod common;

use common::{apply_sql, execute_params, run_autumn_fail, run_autumn_ok, start_postgres};

const EXPERIMENTS_DDL: &str =
    include_str!("../../autumn-web/migrations/20260530300000_create_experiments/up.sql");

async fn start_experiments_db() -> (
    testcontainers::ContainerAsync<testcontainers_modules::postgres::Postgres>,
    String,
) {
    let (container, host, port) = start_postgres().await;
    let admin_url = format!(
        "postgres://postgres:{}@{host}:{port}/postgres",
        common::SECRET_PW
    );
    apply_sql(&admin_url, &["CREATE DATABASE experiments_app;"]).await;
    let url = format!(
        "postgres://postgres:{}@{host}:{port}/experiments_app",
        common::SECRET_PW
    );
    apply_sql(&url, &[EXPERIMENTS_DDL]).await;
    (container, url)
}

async fn seed_experiment(url: &str, name: &str, variants_json: &str) {
    let variants_value: serde_json::Value =
        serde_json::from_str(variants_json).expect("invalid fixture JSON");
    execute_params(
        url,
        "INSERT INTO autumn_experiments (name, state, variants) VALUES ($1, 'running', $2::jsonb);",
        &[&name, &variants_value],
    )
    .await;
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_list_and_status_work_without_psql_on_path() {
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    let (stdout, _) = run_autumn_ok(tmp.path(), &["experiments", "list"], &envs);
    assert!(stdout.contains("checkout_flow"), "stdout: {stdout}");

    let (stdout, _) = run_autumn_ok(
        tmp.path(),
        &["experiments", "status", "checkout_flow"],
        &envs,
    );
    assert!(stdout.contains("running"), "stdout: {stdout}");
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_set_weights_without_psql() {
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    run_autumn_ok(
        tmp.path(),
        &[
            "experiments",
            "set-weights",
            "checkout_flow",
            "control=30,treatment=70",
        ],
        &envs,
    );

    let variants: Option<String> = common::query_one_text(
        &url,
        "SELECT variants::text FROM autumn_experiments WHERE name = $1",
        &[&"checkout_flow"],
    )
    .await;
    let variants = variants.unwrap_or_default();
    assert!(
        variants.contains("30") && variants.contains("70"),
        "variants: {variants}"
    );

    // The audit-log insert must actually have run alongside the mutation —
    // this is what a future refactor accidentally dropping the audit
    // statement from `pg::execute_with_audit`'s caller would break.
    let mutation: Option<String> = common::query_one_text(
        &url,
        "SELECT mutation FROM autumn_experiment_changes WHERE experiment = $1 ORDER BY id DESC LIMIT 1",
        &[&"checkout_flow"],
    )
    .await;
    assert!(
        mutation
            .as_deref()
            .unwrap_or_default()
            .starts_with("set_weights="),
        "mutation: {mutation:?}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_set_weights_rejects_concluded_experiment_without_a_race_window() {
    // Regression test for the guard now being folded into SET_WEIGHTS_SQL's
    // own WHERE clause: a concluded experiment must reject set-weights
    // atomically with the write, not via a separate pre-transaction check.
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    run_autumn_ok(
        tmp.path(),
        &["experiments", "conclude", "checkout_flow", "treatment"],
        &envs,
    );

    run_autumn_fail(
        tmp.path(),
        &[
            "experiments",
            "set-weights",
            "checkout_flow",
            "control=10,treatment=90",
        ],
        &envs,
    );

    let variants: Option<String> = common::query_one_text(
        &url,
        "SELECT variants::text FROM autumn_experiments WHERE name = $1",
        &[&"checkout_flow"],
    )
    .await;
    assert!(
        variants
            .as_deref()
            .unwrap_or_default()
            .contains("\"weight\": 50"),
        "set-weights on a concluded experiment must not change variants: {variants:?}"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_conclude_and_override_without_psql() {
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    run_autumn_ok(
        tmp.path(),
        &[
            "experiments",
            "override",
            "checkout_flow",
            "user:1",
            "treatment",
        ],
        &envs,
    );
    let variant: Option<String> = common::query_one_text(
        &url,
        "SELECT variant FROM autumn_experiment_overrides WHERE experiment = $1 AND actor = $2",
        &[&"checkout_flow", &"user:1"],
    )
    .await;
    assert_eq!(variant.as_deref(), Some("treatment"));

    let override_mutation: Option<String> = common::query_one_text(
        &url,
        "SELECT mutation FROM autumn_experiment_changes WHERE experiment = $1 ORDER BY id DESC LIMIT 1",
        &[&"checkout_flow"],
    )
    .await;
    assert_eq!(
        override_mutation.as_deref(),
        Some("override=user:1:treatment")
    );

    run_autumn_ok(
        tmp.path(),
        &["experiments", "conclude", "checkout_flow", "treatment"],
        &envs,
    );
    let state: Option<String> = common::query_one_text(
        &url,
        "SELECT state::text FROM autumn_experiments WHERE name = $1",
        &[&"checkout_flow"],
    )
    .await;
    assert_eq!(state.as_deref(), Some("concluded"));

    let conclude_mutation: Option<String> = common::query_one_text(
        &url,
        "SELECT mutation FROM autumn_experiment_changes WHERE experiment = $1 ORDER BY id DESC LIMIT 1",
        &[&"checkout_flow"],
    )
    .await;
    assert_eq!(conclude_mutation.as_deref(), Some("concluded=treatment"));
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_override_rejects_unknown_variant_without_a_race_window() {
    // Regression test for the guard now being folded into
    // OVERRIDE_UPSERT_SQL's own WHERE/EXISTS clause.
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    run_autumn_fail(
        tmp.path(),
        &[
            "experiments",
            "override",
            "checkout_flow",
            "user:1",
            "nonexistent_variant",
        ],
        &envs,
    );

    let variant: Option<String> = common::query_one_text(
        &url,
        "SELECT variant FROM autumn_experiment_overrides WHERE experiment = $1 AND actor = $2",
        &[&"checkout_flow", &"user:1"],
    )
    .await;
    assert_eq!(
        variant, None,
        "override with an invalid variant must not write a row"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_conclude_rejects_unknown_winner_without_psql() {
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    run_autumn_fail(
        tmp.path(),
        &[
            "experiments",
            "conclude",
            "checkout_flow",
            "nonexistent_variant",
        ],
        &envs,
    );

    let state: Option<String> = common::query_one_text(
        &url,
        "SELECT state::text FROM autumn_experiments WHERE name = $1",
        &[&"checkout_flow"],
    )
    .await;
    assert_eq!(
        state.as_deref(),
        Some("running"),
        "must not conclude on invalid winner"
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_never_leak_credentials_on_failure() {
    let tmp = tempfile::tempdir().unwrap();
    let bad_url = format!("postgres://postgres:{}@127.0.0.1:1/nope", common::SECRET_PW);
    let envs = [("AUTUMN_DATABASE__URL", bad_url.as_str())];

    let (stdout, stderr) = run_autumn_fail(tmp.path(), &["experiments", "list"], &envs);
    assert!(
        !stdout.contains(common::SECRET_PW) && !stderr.contains(common::SECRET_PW),
        "credentials leaked!\nstdout: {stdout}\nstderr: {stderr}",
    );
}

/// Insert `n` bucketed assignments to `variant`, with actors `<prefix>:<i>`.
async fn seed_assignments(url: &str, experiment: &str, variant: &str, prefix: &str, n: i32) {
    apply_sql(
        url,
        &[&format!(
            "INSERT INTO autumn_experiment_assignments (experiment, actor, variant) \
             SELECT '{experiment}', '{prefix}:' || g, '{variant}' FROM generate_series(1, {n}) g;"
        )],
    )
    .await;
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_srm_flags_a_lopsided_split_and_reopens_the_window_on_new_weights() {
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    // 600/400 under 50/50: chi-square 40, p ≈ 2.5e-10.
    seed_assignments(&url, "checkout_flow", "control", "c", 600).await;
    seed_assignments(&url, "checkout_flow", "treatment", "t", 400).await;
    // Overrides are hand-pinned and must not count.
    apply_sql(
        &url,
        &[
            "INSERT INTO autumn_experiment_assignments (experiment, actor, variant, is_override) \
           SELECT 'checkout_flow', 'qa:' || g, 'treatment', TRUE FROM generate_series(1, 200) g;",
        ],
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];

    let (stdout, stderr, code) =
        common::run_autumn(tmp.path(), &["experiments", "srm", "checkout_flow"], &envs);
    assert_eq!(code, Some(3), "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("Sample ratio mismatch"), "stdout: {stdout}");
    assert!(stdout.contains("all assignments"), "stdout: {stdout}");

    let (stdout, _, code) = common::run_autumn(
        tmp.path(),
        &["experiments", "srm", "checkout_flow", "--json"],
        &envs,
    );
    assert_eq!(code, Some(3));
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("srm --json is JSON");
    assert_eq!(report["verdict"], "mismatch");
    assert_eq!(report["total"], 1_000, "overrides excluded: {report}");

    // New weights open a new window: the old assignments no longer count.
    run_autumn_ok(
        tmp.path(),
        &[
            "experiments",
            "set-weights",
            "checkout_flow",
            "control=60,treatment=40",
        ],
        &envs,
    );
    let (stdout, _) = run_autumn_ok(
        tmp.path(),
        &["experiments", "srm", "checkout_flow", "--json"],
        &envs,
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["verdict"], "inconclusive", "{report}");
    assert_eq!(report["total"], 0);
    assert!(report["since"].is_string(), "{report}");

    // 600/400 under the new 60/40 weights.
    seed_assignments(&url, "checkout_flow", "control", "c2", 600).await;
    seed_assignments(&url, "checkout_flow", "treatment", "t2", 400).await;
    // Inside the default settle time they do not count yet: a replica may
    // still have been bucketing with the old weights.
    let (stdout, _) = run_autumn_ok(
        tmp.path(),
        &["experiments", "srm", "checkout_flow", "--json"],
        &envs,
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["total"], 0, "{report}");
    // With no settle time they count, and the split is healthy.
    let (stdout, _) = run_autumn_ok(
        tmp.path(),
        &["experiments", "srm", "checkout_flow", "--settle", "0"],
        &envs,
    );
    assert!(
        stdout.contains("No sample ratio mismatch"),
        "stdout: {stdout}"
    );

    run_autumn_fail(
        tmp.path(),
        &["experiments", "srm", "no_such_experiment"],
        &envs,
    );
}

#[tokio::test]
#[ignore = "requires Docker (testcontainers); run with -- --ignored"]
async fn experiments_plan_reads_enrolment_and_pace() {
    let (_container, url) = start_experiments_db().await;
    seed_experiment(
        &url,
        "checkout_flow",
        r#"[{"name":"control","weight":50},{"name":"treatment","weight":50}]"#,
    )
    .await;
    let tmp = tempfile::tempdir().unwrap();
    let envs = [("AUTUMN_DATABASE__URL", url.as_str())];
    let plan = |extra: &[&str]| {
        let mut args = vec!["experiments", "plan", "checkout_flow", "--baseline", "4%"];
        args.extend_from_slice(extra);
        args.push("--json");
        let (stdout, _) = run_autumn_ok(tmp.path(), &args, &envs);
        serde_json::from_str::<serde_json::Value>(&stdout).expect("plan --json is JSON")
    };

    let empty = plan(&["--detect", "10%"]);
    assert!(empty["actors_per_day"].is_null(), "{empty}");
    assert_eq!(empty["variants"][0]["needed"], 39_475, "{empty}");

    // One actor a minute for ten days, alternating: 1,440 a day, 7,200 a variant.
    apply_sql(
        &url,
        &[
            "INSERT INTO autumn_experiment_assignments (experiment, actor, variant, assigned_at) \
             SELECT 'checkout_flow', 'u:' || g, CASE WHEN g % 2 = 0 THEN 'control' ELSE 'treatment' END, \
             NOW() - g * interval '1 minute' FROM generate_series(1, 14400) g;",
            "INSERT INTO autumn_experiment_assignments (experiment, actor, variant, is_override) \
             SELECT 'checkout_flow', 'qa:' || g, 'treatment', TRUE FROM generate_series(1, 500) g;",
        ],
    )
    .await;
    let report = plan(&["--detect", "10%"]);
    let per_day = report["actors_per_day"].as_f64().unwrap();
    assert!((per_day - 1_440.0).abs() < 2.0, "{report}");
    for variant in [0, 1] {
        assert_eq!(report["variants"][variant]["enrolled"], 7_200, "{report}");
    }
    let days = report["days_left"].as_f64().unwrap();
    assert!((days - 44.83).abs() < 0.1, "{report}");
    assert!(
        report["detectable_now"].as_f64().unwrap() > 0.10,
        "{report}"
    );

    // Weights nobody has enrolled under yet, at the measured pace.
    let what_if = plan(&["--weights", "control=90,treatment=10"]);
    assert_eq!(what_if["variants"][0]["enrolled"], 0, "{what_if}");
    assert!(what_if["actors_per_day"].is_f64(), "{what_if}");

    run_autumn_ok(
        tmp.path(),
        &["experiments", "conclude", "checkout_flow", "treatment"],
        &envs,
    );
    let (stdout, _) = run_autumn_ok(
        tmp.path(),
        &["experiments", "plan", "checkout_flow", "--baseline", "4%"],
        &envs,
    );
    assert!(stdout.contains("the experiment is concluded"), "{stdout}");

    run_autumn_fail(
        tmp.path(),
        &["experiments", "plan", "no_such", "--baseline", "4%"],
        &envs,
    );
}
