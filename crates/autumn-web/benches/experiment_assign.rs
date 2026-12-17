//! Runs A/B experiment assignments through [`PgExperimentStore`], the
//! Postgres store an app installs for experiments, so the per-call framework
//! cost of `ExperimentService::assign_async` can be profiled.
//!
//! `assign_async` is what the `Experiments` extractor runs on each
//! experiment-gated request. The experiment configuration comes from the
//! store's in-memory snapshot (one-hour TTL here, loaded before the run). The
//! per-actor lookups (`get_override`, `get_assignment`,
//! `has_assignment_in_group`, `record_assignment`) go to Postgres.
//!
//! Fixture: eight running experiments, three of them in the `checkout`
//! exclusion group, 2,000 returning actors with a sticky assignment in each
//! of the five ungrouped experiments and one grouped one, and 40 QA
//! overrides. Each block of 20 calls is the traffic mix of a site that runs
//! experiments: 16 returning actors, 3 first-time actors (one of them in the
//! exclusion group) and 1 QA override actor.
//!
//! Needs a TLS-free Postgres in `DATABASE_URL`. The bench drops and recreates
//! the experiment tables in the `public` schema of that database, so point it
//! at a scratch database. Use a URL with a password over TCP: that is what a
//! deployed app connects with, and connection set-up is part of the cost.
//!
//! Like the other benches in this crate it is `harness = false` and asserts
//! nothing beyond a sanity check that every call returned a variant: it is a
//! workload to point a profiler at.
//!
//! ```sh
//! cargo build --release -p autumn-web --bench experiment_assign
//! BIN=$(find target/release/deps -maxdepth 1 -name "experiment_assign-*" -type f ! -name "*.d")
//! export DATABASE_URL=postgres://postgres:postgres@127.0.0.1:5432/postgres
//!
//! # Instruction profile, marginal per call (two runs, subtracted).
//! valgrind --tool=callgrind --callgrind-out-file=cg0.out "$BIN" --assigns 0
//! valgrind --tool=callgrind --callgrind-out-file=cg.out  "$BIN" --assigns 200
//!
//! # Allocation profile (valgrind's built-in dhat tool).
//! valgrind --tool=dhat --dhat-out-file=dhat-base.json "$BIN" --assigns 0
//! valgrind --tool=dhat --dhat-out-file=dhat-run.json  "$BIN" --assigns 100
//! ```
//!
//! `--assigns N` runs N calls after a fixed 20-call warm-up with the same mix.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use autumn_web::experiments::ExperimentService;
use autumn_web::experiments::pg::PgExperimentStore;
use diesel::connection::SimpleConnection as _;
use diesel::{Connection as _, PgConnection};

const WARMUP: u64 = 20;

const MIGRATION_SQL: &str = include_str!("../migrations/20260530300000_create_experiments/up.sql");

/// Eight running experiments; `exp_6`..`exp_8` share the `checkout` group.
/// Returning actors `user:1`..`user:2000` hold a sticky row in `exp_1`..`exp_5`
/// and in one grouped experiment. `qa:1`..`qa:40` hold overrides.
const FIXTURE_SQL: &str = r#"
INSERT INTO autumn_experiments (name, state, variants, exclusion_group)
SELECT 'exp_' || i, 'running',
       CASE WHEN i % 3 = 0
            THEN '[{"name":"control","weight":34},{"name":"a","weight":33},{"name":"b","weight":33}]'::jsonb
            ELSE '[{"name":"control","weight":50},{"name":"treatment","weight":50}]'::jsonb END,
       CASE WHEN i >= 6 THEN 'checkout' END
FROM generate_series(1, 8) AS i;

INSERT INTO autumn_experiment_assignments (experiment, actor, variant)
SELECT 'exp_' || e, 'user:' || a, 'control'
FROM generate_series(1, 5) AS e, generate_series(1, 2000) AS a;

INSERT INTO autumn_experiment_assignments (experiment, actor, variant)
SELECT 'exp_' || (6 + a % 3), 'user:' || a, 'control'
FROM generate_series(1, 2000) AS a;

INSERT INTO autumn_experiment_overrides (experiment, actor, variant)
SELECT 'exp_' || (1 + i % 8), 'qa:' || i, 'control'
FROM generate_series(1, 40) AS i;

ANALYZE autumn_experiments;
ANALYZE autumn_experiment_assignments;
ANALYZE autumn_experiment_overrides;
"#;

/// The experiment and actor of call `i`, `from` offsetting first-time actors
/// so the warm-up and the run never share one.
fn call(i: u64, from: u64) -> (String, String) {
    match i % 20 {
        // A first-time actor in an ungrouped experiment.
        16 | 17 => (format!("exp_{}", 1 + i % 5), format!("new:{}", from + i)),
        // A first-time actor in the exclusion group: probes its siblings.
        18 => (format!("exp_{}", 6 + i % 3), format!("new:{}", from + i)),
        // A QA actor with an override on this experiment.
        19 => {
            let qa = 1 + (i / 20) % 40;
            (format!("exp_{}", 1 + qa % 8), format!("qa:{qa}"))
        }
        // A returning actor with a sticky assignment.
        _ => (
            format!("exp_{}", 1 + i % 5),
            format!("user:{}", 1 + (i * 7) % 2000),
        ),
    }
}

async fn run(service: &ExperimentService, from: u64, count: u64) {
    for i in 0..count {
        let (experiment, actor) = call(i, from);
        let variant = service
            .assign_async(&experiment, &actor, None)
            .await
            .expect("assign must return a variant");
        black_box(variant);
    }
}

fn main() {
    let assigns: u64 = std::env::args()
        .position(|a| a == "--assigns")
        .and_then(|i| std::env::args().nth(i + 1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(200);
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must point at a scratch Postgres");

    {
        let mut admin = PgConnection::establish(&url).expect("connect to Postgres");
        admin
            .batch_execute(
                "DROP TABLE IF EXISTS autumn_experiment_changes, autumn_experiment_overrides, \
                   autumn_experiment_assignments, autumn_experiments CASCADE; \
                 DROP TYPE IF EXISTS autumn_experiment_state CASCADE;",
            )
            .expect("drop experiment schema");
        admin
            .batch_execute(MIGRATION_SQL)
            .expect("experiment schema must apply");
        admin.batch_execute(FIXTURE_SQL).expect("fixture must load");
    }

    let store = Arc::new(PgExperimentStore::with_cache_ttl(
        url,
        Duration::from_secs(3600),
    ));
    let service = ExperimentService::new(store);
    service.preload().expect("experiments must load");

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("failed to build tokio runtime");
    rt.block_on(async {
        run(&service, 0, WARMUP).await;
        run(&service, 1_000_000, assigns).await;
    });
    println!("completed {} assigns", assigns + WARMUP);
}
