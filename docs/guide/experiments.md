# A/B Experiments

Autumn ships a first-party A/B experiment system that handles the hard parts: **deterministic bucketing, sticky assignments, and structured exposure telemetry**.  You declare experiments, start them, and assign actors — the framework emits exposure events that your analytics pipeline can join to outcome data.

---

## Quick start

### 1. Register the experiment store

```rust
use autumn_web::experiments::InMemoryExperimentStore;

autumn_web::app()
    .with_experiment_store(InMemoryExperimentStore::new())
    .routes(routes![checkout])
    .run()
    .await;
```

In production, the Postgres-backed store persists assignments across restarts. Replicas that run `PgExperimentStore::spawn_poll_listener` refresh their experiment snapshot on each interval:

```sh
autumn migrate          # creates autumn_experiments, autumn_experiment_assignments, etc.
```

### 2. Declare and start an experiment

Declare experiments at startup (or via the admin UI / CLI):

```rust
use autumn_web::experiments::{ExperimentConfig, ExperimentService, VariantConfig};
use std::sync::Arc;

let svc: ExperimentService = /* from AppState */;

svc.create(ExperimentConfig::new("checkout_v2", vec![
    VariantConfig::new("control",   50),
    VariantConfig::new("treatment", 50),
])).unwrap();

svc.start("checkout_v2").unwrap();
```

### 3. Assign an actor in a handler

The `Experiments` extractor resolves the actor from the session and the request ID from the `x-request-id` header:

```rust
use autumn_web::prelude::*;
use autumn_web::experiments::Experiments;

#[get("/checkout")]
async fn checkout(exps: Experiments) -> AutumnResult<Markup> {
    let variant = exps.assign_async("checkout_v2").await?;
    Ok(html! {
        @match variant.as_str() {
            "treatment" => (render_new_checkout()),
            _           => (render_classic_checkout()),
        }
    })
}
```

Or use the service directly with an explicit actor:

```rust
let variant = experiments.assign_async("checkout_v2", "user:42", None).await?;
```

`assign_async` runs the lookup on Tokio's blocking pool. Use it in async
handlers. `assign` is the same call without the pool. With a Postgres store it
can block the worker on a database connect, so use it only in sync code, tests
and tools.

---

## Assignment algorithm

Assignment is **deterministic per `(experiment_name, actor_id)`**:

1. Compute `bucket = FNV-1a_64("<experiment>:<actor>") mod 10 000`.
2. Map bucket to a variant proportionally by weight.

The same actor always gets the same bucket — across requests, restarts, and replicas.  Changing the hash function (never done without a migration) would re-bucket every actor in every running experiment.

### Weights

Weights are **relative**: `[("control", 30), ("treatment", 70)]` gives a 30/70 split.  They do not need to sum to 100.

```rust
VariantConfig::new("control",   30)   // 30%
VariantConfig::new("treatment", 70)   // 70%
```

Use weight `0` to disable a variant without removing it:

```rust
VariantConfig::new("dead_end", 0)     // never assigned
```

---

## Sticky assignments

Once an actor is assigned, the assignment is **recorded and returned on all subsequent calls** (`InMemoryExperimentStore` keeps it in memory; the Postgres store persists across restarts).

Changing weights **does not re-bucket** already-assigned actors — only new actors see the updated distribution.

---

## Exposure telemetry

Every `assign()` call on a `Running` experiment emits one [`ExposureRecord`]:

```json
{
  "experiment": "checkout_v2",
  "variant":    "treatment",
  "actor":      "user:42",
  "request_id": "req-abc123",
  "is_override": false,
  "timestamp_secs": 1748000000
}
```

The default sink logs at `INFO` via `tracing`.  Supply a custom [`ExposureSink`] to forward events to Segment, PostHog, or your data warehouse:

```rust
use autumn_web::experiments::{ExposureSink, ExposureRecord};
use std::sync::Arc;

struct SegmentSink { write_key: String }

impl ExposureSink for SegmentSink {
    fn record(&self, e: ExposureRecord) {
        // POST to Segment Track API
    }
}

autumn_web::app()
    .with_experiment_store_and_sink(
        InMemoryExperimentStore::new(),
        Arc::new(SegmentSink { write_key: "...".into() }),
    )
    .run()
    .await;
```

---

## Experiment lifecycle

```
draft ──► running ──► concluded
   │                  │
   └──────── archived ┘   (from any state)
```

| State       | `assign()` behaviour                                       |
|-------------|-------------------------------------------------------------|
| `Draft`     | Returns `Err(NotRunning)`                                  |
| `Running`   | Normal assignment + exposure emission                       |
| `Concluded` | Returns winner for all actors; **no** new exposures        |
| `Archived`  | Returns `Err(Archived)`                                    |

Lifecycle transitions via service:

```rust
svc.start("checkout_v2").unwrap();
svc.conclude("checkout_v2", "treatment").unwrap();
svc.archive("checkout_v2").unwrap();
```

---

## Staff / QA overrides

Pin a specific actor to a variant, bypassing the bucket calculation:

```rust
svc.set_override("checkout_v2", "qa:alice", "treatment").unwrap();
```

Overrides are tagged with `is_override = true` in exposure events so analytics pipelines can exclude them from significance calculations.

---

## Mutual exclusion groups

Prevent actors from being enrolled in multiple overlapping experiments (to avoid interaction effects):

```rust
svc.create(
    ExperimentConfig::new("exp_a", variants_a)
        .exclusion_group("checkout"),
).unwrap();
svc.create(
    ExperimentConfig::new("exp_b", variants_b)
        .exclusion_group("checkout"),
).unwrap();
```

Once an actor is assigned to `exp_a`, `assign("exp_b", actor)` returns `Err(ExcludedByGroup)`.

---

## CLI

```sh
# List all experiments
autumn experiments list

# Show details for one experiment
autumn experiments status checkout_v2

# Update weights (existing assignments unchanged)
autumn experiments set-weights checkout_v2 control=30,treatment=70

# Conclude and pin a winner
autumn experiments conclude checkout_v2 treatment

# Pin a QA actor to a specific variant
autumn experiments override checkout_v2 qa@example.com treatment

# Check that assignment follows the weights
autumn experiments srm checkout_v2

# How many actors does it need, and how long will that take?
autumn experiments plan checkout_v2 --baseline 4% --detect 10%
```

### Plan the sample size

Decide how many actors an experiment needs before you look at its results. A
test that ends too early usually misses a real change. A test that ends on the
first good-looking day reports changes that are not real.

`autumn experiments plan` takes the share of control actors who meet your
metric today (`--baseline`) and the change you want to be able to detect
(`--detect`). The change is relative: 10% on a baseline of 4% means 4.4%.

```text
Experiment plan: checkout_v2

  4% of the actors in "control" are expected to meet the metric.
  To detect a change of 10% (to 4.4%, or down to 3.6%):

  variant     share    enrolled      needed     to come
  control       50%       12000       39475       27475
  treatment     50%       12000       39475       27475

  2000 new actors a day (measured over the last 7 days).
  Enough actors in about 28 days.

  Smallest change you could detect:
    now         18.5%
    in 1 week   14.6%
    in 2 weeks  12.4%
    in 4 weeks  9.93%
    in 8 weeks  7.58%
```

If the wait is too long, the last table shows what you can have sooner. Leave
out `--detect` to see only that.

Autumn does not know your baseline, because it does not record outcomes. Read
it from your own data: the share of actors who convert today, over about as
many days as the experiment will run.

You can plan before the experiment exists. Without a name, the command needs no
database:

```sh
autumn experiments plan --weights control=50,treatment=50 \
  --baseline 4% --detect 10% --per-day 2000
```

With a name, `--weights` answers what another split would cost. A 90/10 split
needs 2.7 times as many actors as 50/50 for the example above. Nobody counts
as enrolled in that answer, because new weights start a new sample.

- **The metric is yes or no per actor**: signed up, checked out. The plan does
  not cover averages, such as revenue per actor.
- **The test planned for** is the two-sided two-proportion z-test of each
  treatment against the control, at 5% significance (`--alpha`) and 80% power
  (`--power`). With several treatments, the significance level is split evenly
  over them. Use the same settings in your analysis tool.
- **The control** is the variant named `control`, else the first one. Choose
  another with `--control`.
- **Enrolment counts the same assignments as `srm`**: since the weights were
  last set, overrides excluded.
- **The pace is an average of up to the last 7 days**, and needs at least one
  full day. Enrolment usually slows down, because regular visitors enrol first,
  so read the days as the least it will take. Give your own pace with
  `--per-day`.

### Sample ratio mismatch

Check the split before you read an experiment's results. If the weights say
50/50 and the assignments table says 52/48 over 100,000 actors, chance does
not explain it: something is losing or duplicating actors on one side. A
redirect that drops the cookie, a crash in one variant's handler, or a bot
filter that sees only one branch all do this. Every metric the experiment
reports is then biased, in a direction you cannot know.

`autumn experiments srm` counts the actors bucketed into each variant and runs
a chi-square goodness-of-fit test against the split the weights predict:

```text
Sample ratio check: checkout_v2 (all assignments, overrides excluded)

  variant    weight      expected    observed  deviation
  control        50       50000.0       52000     +4.00%
  treatment      50       50000.0       48000     -4.00%

  chi-square 160.000 on 1 df, p = 1.131e-36
  ✗ Sample ratio mismatch: do not trust this experiment's results until you find why: ...
```

- **Overrides are left out.** They are pinned by hand, not bucketed.
- **Only assignments since the weights were last set count.** Sticky
  assignments made under older weights were bucketed against a split the
  experiment no longer has. The window opens at the last `created`, `updated`
  or `set_weights` entry in the change log, plus a settle time (`--settle`,
  default 300 seconds). Replicas serve their cached weights while they reload,
  so an assignment made just after a change can still follow the old split.
  One of those landing in a variant the new weights turned off would otherwise
  read as a mismatch forever.
- **Expected counts come from the bucketer, not the weight ratio.** Actors
  hash into 10,000 buckets, and each variant's share is the buckets the
  framework actually gives it. Weights that do not divide 10,000 evenly (say
  `1` and `99999`) get a share that differs from the ratio, and the check uses
  the real one.
- **An assignment to a variant with no bucket, or to an unknown variant, is
  always a mismatch.** Bucketing cannot produce one. A zero weight has no
  bucket, and neither does a weight too small for one bucket's width.
- **Too few assignments is inconclusive, not healthy.** The test needs an
  expected count of at least 5 in every variant.

The default significance level is `0.0005`, strict on purpose: you run the
check often, and a real mismatch is usually many orders of magnitude below it.
Change it with `--alpha`. `--json` prints the report for a dashboard or a CI
step. The command exits 0 when healthy or inconclusive, and 3 on a mismatch
(1 and 2 are command and connection errors).

---

## Admin UI

Register the `ExperimentAdminModel` in the admin plugin to get a management page at `/admin/experiments/`:

```rust
use autumn_admin_plugin::{AdminPlugin, prelude::*};
use autumn_admin_plugin::experiments::ExperimentAdminModel;

autumn_web::app()
    .plugin(
        AdminPlugin::new()
            .register(ExperimentAdminModel::default()),
    )
    .run()
    .await;
```

The page includes:
- **List view**: name, state, winner
- **Edit view**: state transitions, variant weight editing
- **History tab**: per-experiment audit trail

---

## Testing

Use `InMemoryExperimentStore` and `RecordingExposureSink` in unit tests:

```rust
use autumn_web::experiments::{
    ExperimentConfig, ExperimentService, InMemoryExperimentStore,
    RecordingExposureSink, VariantConfig,
};
use std::sync::Arc;

let (sink, records) = RecordingExposureSink::new();
let store = Arc::new(InMemoryExperimentStore::new());
let svc = ExperimentService::new(store)
    .with_exposure_sink(Arc::new(sink));

svc.create(ExperimentConfig::new("checkout_v2", vec![
    VariantConfig::new("control",   50),
    VariantConfig::new("treatment", 50),
])).unwrap();
svc.start("checkout_v2").unwrap();

let variant = svc.assign("checkout_v2", "user:1").unwrap();
assert_eq!(records.lock().unwrap().len(), 1);

// Verify sticky assignment
let again = svc.assign("checkout_v2", "user:1").unwrap();
assert_eq!(variant, again);
```

---

## Out of scope

- **Analytics / significance**: autumn emits exposures; downstream tools join them to outcomes. `autumn experiments plan` works out the sample size, not the result.
- **Client-side delivery**: server-rendered assignment only.
- **Multi-armed bandits**: fixed-weight experiments only.
- **Cross-experiment causal inference**: use mutual exclusion groups for isolation.

---

## Store failures

`PgExperimentStore` keeps all experiment configs in memory. A config read does
not connect to the database on the request thread. When the snapshot is older
than the TTL (default 1 second), the store refreshes it on Tokio's blocking
pool and returns the last-known value without waiting. `AppBuilder::with_experiment_store`
loads the snapshot at startup.

When the database fails, the last-known configs stay in use. The store logs a
warning and counts the error (`PgExperimentStore::refresh_errors`). Before the
first load, a read returns an error.

Per-actor lookups (override, sticky assignment) are not in the snapshot. They
query the database, so call `assign_async` in async handlers. The store keeps
up to four connections open between lookups, so a lookup reuses a session
instead of logging in again. Each replica holds those four idle backends on
top of its pool. A kept connection that died while idle (a database restart,
`idle_session_timeout`) is replaced on the next lookup, which runs once more
on a new connection.

The store holds at most eight connections for these lookups, idle or in use.
A lookup past that waits up to five seconds for one to come back, then
fails, and `assign` returns the store error. So a burst of visitors on a page
with an experiment queues for the store's connections instead of opening one
Postgres backend each.
