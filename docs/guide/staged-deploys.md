# Staged and Zero-Downtime Deploys

This guide covers the deploy strategies that Autumn supports out of the box and
explains how the framework's probe contracts, drain lifecycle, and maintenance
mode fit together to give you a safe rollout in each case.

**Strategies covered:**

| Strategy | When to use | Framework support |
|---|---|---|
| Rolling | Standard incremental rollout | Full — probes + drain handle it automatically |
| Blue/green | Instant cutover with easy rollback | Full — probe drain + LB switch |
| Canary | Gradual traffic shift with automated promotion | Framework primitives — version-labelled metrics, a canary-route extractor, and a controller-driven rollback signal (see [Canary deploys](#canary-deploys)) |
| Shadow / differential | Proving the candidate answers identically before cutover | Full — in-process traffic mirroring, response differ, and `/actuator/shadow` (see [Shadow deploys](#shadow-differential-deploys)) |
| Rolling across your own VPS fleet | Several app servers you own, behind your own load balancer, with no orchestrator | Full — `autumn deploy up` with `[deploy] hosts` rolls the hosts one at a time (per-host blue/green, migrations exactly once, halt-and-roll-back on failure); see the [fleet deploys guide](fleet-deploys.md) |

---

## Rolling deploys

A rolling deploy replaces replicas one at a time. The orchestrator (Fly.io,
Kubernetes, Docker Swarm) starts a new replica, waits for it to pass its
readiness check, then terminates an old one. Traffic flows through the healthy
mix of old and new at all times — no downtime window, no manual intervention.

Autumn's probe and drain contracts are designed around this pattern.

### How it works

```
Old replica A  [live] ──────────────────── SIGTERM ─→ drain ─→ exit
Old replica B  [live] ──────────────────────────────────── SIGTERM ─→ drain ─→ exit
New replica C          [starting] ─→ [ready] ─→ [live, serving traffic]
New replica D                             [starting] ─→ [ready] ─→ [live, serving traffic]
```

The key invariant: **`/ready` flips to 503 before the listener closes.** This
gives the load balancer time to deregister the old replica before it stops
accepting connections. No request hits a closing socket.

Concretely, on SIGTERM:

1. `/ready` → 503 immediately (load balancer stops routing new requests here).
2. `prestop_grace_secs` (default 5 s) — time for the load balancer to drain its
   connection pool to this replica.
3. The TCP listener closes.
4. In-flight requests complete (up to `shutdown_timeout_secs`: default 30 s,
   35 s in the `prod` profile).
5. App hooks, telemetry flush, DB pool close, process exits.

A new replica is only promoted to live after `/ready` returns 200 — which
Autumn gates until the DB connection pool is established and any startup probes
have passed.

### Config knobs

```toml
# autumn.toml
[server]
prestop_grace_secs   = 5    # wait for LB to drain before closing listener
shutdown_timeout_secs = 35  # request timeout (30 s) + 5 s; see timeouts-and-budgets.md
```

For Fly.io, `kill_timeout` in `fly.toml` must be at least
`prestop_grace_secs + shutdown_timeout_secs + buffer`:

```toml
# fly.toml
[deploy]
  kill_timeout = 50   # 5 + 35 + 10 s buffer
```

### Migration safety

Schema migrations must run **before** new replicas start. An incompatible
schema during the rollout causes errors on old replicas. The safe sequence:

```bash
# 1. Run migrations (schema changes land before any replica restarts)
autumn migrate

# 2. Deploy new replicas (rolling, one at a time)
fly deploy
```

For destructive schema changes (column drops, renames), use the
expand/contract pattern: add the new column in one deploy, migrate data,
drop the old column in a later deploy when no live code references it anymore.
`autumn migrate check` classifies SQL statements by rolling-deploy risk before
you run them — see [deployment.md](deployment.md).

### Runnable repro

```bash
# Watch /ready flip during a local graceful shutdown
curl -s http://localhost:3000/ready   # → 200
kill -TERM $(pgrep myapp)
curl -s http://localhost:3000/ready   # → 503 (within prestop_grace_secs window)
# In-flight requests complete; process exits after shutdown_timeout_secs
```

---

## Blue/green deploys

A blue/green deploy keeps two complete environments alive simultaneously — the
current live environment (blue) and the new environment (green). Traffic is
switched atomically at the load balancer. Rollback is a second switch back to
blue, with no re-deploy.

This is the right choice when:

- You want instant rollback without re-deploying the old image.
- Your migration is not backward-compatible and you need to keep the old schema
  live until you are confident the new version is healthy.
- You are switching a major dependency (Postgres version, Redis version) and
  want the old stack available for comparison.

### Architecture

```
                         ┌─────────────────────────────┐
Internet ──→ LB ──────→  │  Blue  (current, 100% traffic)│
                         └─────────────────────────────┘
                         ┌─────────────────────────────┐
                         │  Green (new, 0% traffic)     │  ← warming up
                         └─────────────────────────────┘
```

After the switch:

```
                         ┌─────────────────────────────┐
                         │  Blue  (old, 0% traffic)     │  ← idle, available for rollback
                         └─────────────────────────────┘
                         ┌─────────────────────────────┐
Internet ──→ LB ──────→  │  Green (new, 100% traffic)   │
                         └─────────────────────────────┘
```

### Procedure

**Step 1 — Stand up the green environment**

Deploy the new image to a separate set of replicas. Do not send traffic yet.

```bash
# Fly example: deploy to a separate app
fly deploy --app myapp-green

# Kubernetes example: apply to a second Deployment
kubectl apply -f deploy/green.yaml
```

**Step 2 — Warm up and verify green**

Green replicas must pass all three probes before you switch traffic:

```bash
# Startup probe — passes once once the binary is listening
curl -f https://myapp-green.internal/startup

# Liveness probe — passes when the process is healthy
curl -f https://myapp-green.internal/live

# Readiness probe — passes when DB pool is up and ready to serve
curl -f https://myapp-green.internal/ready
```

Run your smoke suite against the green environment directly (before any traffic
switch). Autumn's `/actuator/health` returns the DB pool status and replica lag
so you can confirm the green environment has a working database connection:

```bash
curl -s https://myapp-green.internal/actuator/health | jq .
```

**Step 3 — Run migrations (if any)**

Migrations must target the same database as both environments. Run them before
switching traffic so green replicas start with the new schema already in place:

```bash
autumn migrate
```

If the migration is destructive and the old blue code cannot run against the new
schema, put blue into maintenance mode while migrating:

```bash
autumn maintenance on --message "Upgrading — back in a few minutes."
autumn migrate
```

See [maintenance-mode.md](maintenance-mode.md) for the full runbook.

**Step 4 — Switch traffic**

Redirect 100% of traffic from blue to green at the load balancer:

```bash
# Fly example: update the DNS / Fly anycast IP to point at green
fly ips assign --app myapp-green $(fly ips list --app myapp --json | jq -r '.[0].Address')

# Kubernetes example: flip the Service selector
kubectl patch service myapp -p '{"spec":{"selector":{"version":"green"}}}'
```

**Step 5 — Drain blue**

Blue replicas are still running but no longer receiving traffic. Leave them
running for a rollback window (typically 10–30 minutes), then shut them down:

```bash
# Fly example
fly scale count 0 --app myapp-blue

# Kubernetes example
kubectl scale deployment myapp-blue --replicas=0
```

Because blue's `/ready` endpoint has already been deregistered from the LB,
you can stop the blue processes immediately with no drain needed — no traffic is
flowing to them.

**Rollback**

If green is unhealthy, switch the LB back to blue before stopping it. Blue
never lost its database connection and its code was never changed — it is live
immediately:

```bash
kubectl patch service myapp -p '{"spec":{"selector":{"version":"blue"}}}'
```

Then tear down green, diagnose the issue, and re-deploy when ready.

### Key points

- Autumn's probe contracts give you a deterministic signal for when green is
  ready (`/ready` → 200) and when blue has finished draining (process exits
  cleanly after SIGTERM).
- **Autumn never distributes traffic between hosts.** How much traffic each
  machine receives is a load-balancer concern — Autumn gives you the health
  signals and you (or your platform) decide when to pull the lever. What Autumn
  *does* manage is the blue/green switch **within** a single deploy-managed host:
  `autumn deploy up` stands the candidate up on that host's idle slot,
  health-gates it, and flips the host's own kamal-proxy atomically. Across
  several hosts (`[deploy] hosts`) it repeats that host by host — still without
  touching your load balancer's membership. See the
  [fleet deploys guide](fleet-deploys.md).
- Use `autumn doctor` on the green environment before switching traffic to catch
  misconfigured secrets, missing database URLs, or active maintenance flags:

  ```bash
  autumn doctor
  ```

---

## Canary deploys

A canary deploy routes a small percentage of traffic to a new version while the
rest continues to hit the old version. Automated metrics (error rate, latency
p99) gate promotion — if the canary looks healthy, traffic weight shifts
gradually to 100%; if it degrades, the canary is rolled back automatically.

**The load-balancer traffic split itself stays a platform concern** (Fly.io
machine weights, Kubernetes `TrafficPolicy`, Nginx upstream `weight`). What
Autumn provides is the set of framework primitives a canary controller drives:

| Primitive | What it gives the controller |
|---|---|
| **Deploy-version labelling** | Each replica resolves a `version` label from the environment so its metrics are attributable to the canary or stable cohort. |
| **Version-labelled metrics** | `autumn_http_requests_total`, `autumn_http_responses_total`, and `autumn_http_request_duration_seconds` carry a `version` label so a controller can compare cohorts. |
| **Canary-route identification** | A typed extractor exposes the load balancer's `X-Canary` routing decision to application code. |
| **Rollback signal** | A file-flag (or `autumn canary rollback`) tells a bad canary replica to drain `/ready → 503` and exit cleanly — no manual `SIGTERM`. |

### 1. Label the replica

Set one of these on the canary replica (no application code change required):

```bash
# Explicit label — wins over everything else. Use any string you like.
AUTUMN_DEPLOY_VERSION=canary

# …or the shorthand boolean (resolves to version="canary"):
AUTUMN_CANARY=true
```

Stable replicas leave both unset and report `version="stable"`. Autumn resolves
the label once at startup and logs it when the replica is the canary.

A replica is in the canary cohort when its label is `canary` or
`AUTUMN_CANARY` is true. Only these replicas obey the
[rollback flag](#5-roll-back-cleanly). To use your own label on a canary, such
as `AUTUMN_DEPLOY_VERSION=v2`, also set `AUTUMN_CANARY=true`. The metrics keep
your label.

### 2. Compare cohorts via metrics

Every metric family on the `/actuator/prometheus` endpoint is tagged with the
replica's `version` label, so a controller scraping both cohorts can diff them:

```
autumn_http_requests_total{version="canary"} 412
autumn_http_responses_total{version="canary",status="5xx"} 3
autumn_http_responses_total{version="stable",status="5xx"} 0
autumn_http_request_duration_seconds_bucket{version="canary",method="GET",route="/items/{id}",status_class="2xx",le="0.25"} 380
autumn_http_request_duration_seconds_count{version="canary",method="GET",route="/items/{id}",status_class="2xx"} 409
```

`autumn_http_request_duration_seconds` is a histogram. To compare p99
latency per cohort:

```promql
histogram_quantile(0.99,
  sum by (le, version) (rate(autumn_http_request_duration_seconds_bucket[5m])))
```

See [Overload signals](observability/overload-signals.md) for every label.

A controller polls these between traffic-weight steps and decides whether to
keep shifting weight up or to roll back.

### 3. (Optional) React to canary routing in app code

If you opt specific users into the canary at the edge (the LB stamps
`X-Canary: true` on canary-bound requests), the `CanaryRoute` extractor lets a
handler see that decision without parsing headers by hand:

```rust
use autumn_web::canary::CanaryRoute;

async fn handler(canary: CanaryRoute) -> String {
    if canary.routed_to_canary {
        "served by the canary cohort".into()
    } else {
        "served by stable".into()
    }
}
```

The extractor never fails — a missing or non-truthy header means
`routed_to_canary == false`.

### 4. Decide from the latency distribution

One percentile hides a lot: a canary can keep stable's p99 while its median
doubles, or grow a second hump of slow requests under p99.
`autumn canary verdict` compares the whole latency distribution of two request
logs and tells you whether the canary is slower:

```bash
autumn canary verdict --baseline stable.log --candidate canary.log
```

```text
🍂 Canary verdict
                requests        p50        p90        p99
   stable          20000     53.0ms     90.9ms     98.5ms
   canary           1000     61.0ms     90.9ms     98.5ms

   Slowdown 0.159  (chance allows 0.049 at significance 0.01)
   Speedup  0.019

   ❌ SLOWER: at some latency, 15.9% fewer of the canary's requests had finished than stable's. Roll back.
```

Each log line is a number of milliseconds, a JSON access-log line with a
`duration_ms` field (top level or under `fields`), or a text access-log line
with `duration_ms: ` (the pretty format) or `duration_ms=`. Point it at the access logs of the two cohorts, or at a
file of latencies you exported from anywhere else. Each log is streamed into a
fixed-memory `DdSketch` from `autumn-sketch`, and
the two are compared with a one-sided Kolmogorov-Smirnov test
(`autumn_sketch::drift`). A canary that got *faster* never fails it.

The command exits `0` when the canary is not slower, `2` when it is, and `1`
when a log cannot be read, so a pipeline step can gate on it. `--significance`
sets the false-alarm rate (default `0.01`). `--rollback` also writes the
rollback flag below when the canary is slower.

#### Which route got slower?

The whole-log test can miss a slow route that carries little traffic. Here
`/search` is 2% of requests and ten times slower on the canary, and the
whole log is still within chance. `--by-route` keeps one sketch per
`METHOD route` (the `method` and `route` fields of the access log) and tests
each one on its own:

```bash
autumn canary verdict --baseline stable.log --candidate canary.log --by-route
```

```text
🍂 Canary verdict by route
      route             stable   canary p50 stable→canary p99 stable→canary  slowdown   allowed
   ❌ GET /search           40       40    10.1ms→100.5ms    19.9ms→198.4ms     0.900     0.378
   ✅ (all routes)        2045     2045     10.9ms→10.9ms    19.9ms→100.5ms     0.018     0.053
   ✅ GET /items/{id}     2000     2000     10.1ms→10.1ms     19.9ms→19.9ms     0.000     0.053
   ·  POST /login            5        5     30.0ms→30.0ms     30.0ms→30.0ms   too few         -

   3 key(s) tested at significance 3.33e-3 each (0.01 overall, Bonferroni); keys with fewer than 30 requests on either side are not tested.

   ❌ SLOWER: GET /search. Roll back.
```

Testing many routes at one significance would call some route slower by
chance alone, so the significance is split evenly over the keys tested
(the Bonferroni correction): the chance that any key is called slower when
none is stays at `--significance`. A route needs `--min-requests` (default
`30`) in each log to be tested. Past `--max-routes` (default `256`) keys, the
rest share one `(other routes)` sketch, so a log of raw paths still runs in
bounded memory. The canary log keeps the routes the stable log kept, so
`(other routes)` holds the same routes on both sides. Lines without a route, such as bare numbers, are grouped
under `(no route)`. The exit codes and `--rollback` work as above, and the
rollback reason names the slower routes.

#### Did the canary fail more requests?

A canary that answers `500` at once is not slower. Its failed requests finish
*sooner* than stable's, so the latency test passes it. `--errors` also counts
the `status` field of every access-log line and fails the canary when it
answers `5xx` more often than stable:

```bash
autumn canary verdict --baseline stable.log --candidate canary.log --errors
```

```text
🍂 Canary verdict
                requests        p50        p90        p99
   stable          19961     33.5ms     55.2ms     83.9ms
   canary            982     33.5ms     56.3ms     83.9ms

   Slowdown 0.015  (chance allows 0.053 at significance 0.005)
   Speedup  0.028
   (latencies of answered requests only: 39 5xx left out of stable's, 18 of the canary's; the 5xx test judges them)
   5xx      stable 39/20000 (0.19%)  canary 18/1000 (1.80%)
            p = 7.3e-11  (more errors when p < 0.005)
   (each test at significance 0.005, 0.01 overall)

   ❌ MORE ERRORS: 1.80% of the canary's requests were 5xx, against 0.19% of stable's. Roll back.
   ✅ NOT SLOWER: the canary's latencies are within chance of stable's.
```

With `--errors`, the latency test compares *answered* requests only: a `5xx`
is judged by the error test, so how long it took to fail is not read as a
slowdown as well. This matters in a debug build, which captures a backtrace
for every error: there a `500` can take 17 ms where a `200` takes 0.2 ms, and a
latency test over every request calls a failing canary *slower*. If a log has
no answered request at all, the latency test compares every request.

Without `--errors`, the latency test compares every request. These logs exit
`0` then, because the canary fails fast. When a canary is slower and also
answers `5xx` more often, the report adds a note that its failures may be the
slow requests, and that `--errors` judges them apart. The error test is a one-sided
Fisher exact test: the chance, if both versions failed at one shared rate,
that the canary would hold this many of the errors. It is exact at every
size, so one `500` among a thousand canary requests is within chance and
eighteen are not, and a canary that fails *less* never fails it. Each test runs at half of
`--significance`, so the chance of a false alarm from either stays at
`--significance`. Both logs need a `status` field on their lines; bare
numbers have none, and the command exits `1`. The exit codes are as above
(`2` when either test fails), and `--rollback` names every test that failed.

#### Which route fails more?

A burst of `5xx` on one quiet route is diluted by every other route in the
whole-log error test. Here both versions fail 1% of `GET /items/{id}`, and the
canary also fails 15 of its 40 checkouts, fast. `--errors` alone sees 20 against
35 errors in 2,045 requests (`p = 0.028`) and exits `0`. With `--by-route` as
well, every route gets its own error test:

```bash
autumn canary verdict --baseline stable.log --candidate canary.log --by-route --errors
```

```text
🍂 Canary verdict by route
      route             stable   canary p50 stable→canary p99 stable→canary  slowdown   allowed   5xx stable→canary     5xx p
   ❌ POST /checkout        40       25     30.3ms→30.3ms     40.0ms→40.0ms   too few         -          0/40→15/40    6.1e-6
   ✅ (all routes)        2025     2010     10.9ms→10.9ms     30.3ms→30.3ms     0.000     0.056     20/2045→35/2045     0.028
   ✅ GET /items/{id}     1980     1980     10.1ms→10.1ms     19.9ms→19.9ms     0.000     0.057     20/2000→20/2000     0.563
   ·  POST /login            5        5     30.0ms→30.0ms     30.0ms→30.0ms   too few         -                   -   too few

   5 test(s) (2 latency, 3 5xx) at significance 2.00e-3 each (0.01 overall, Bonferroni); keys with fewer than 30 requests (or statuses) on either side are not tested.
   (latencies of answered requests only; each 5xx test judges its key's failures)

   ❌ MORE ERRORS: POST /checkout. Roll back.
   ✅ NOT SLOWER: no route's latencies moved further than chance allows.
```

A route gets an error test when it has `--min-requests` lines with a `status`
in each log. Its latency test compares answered requests only, as above, so a
route whose failures are slow is called failing, not slower. Here the
checkout answered 25 of its 40 canary requests, fewer than `--min-requests`,
so only its error test runs. The significance is split over every latency test and every error
test, so the chance of a false alarm from any of them stays at
`--significance`. The exit codes and `--rollback` work as above, and the
rollback reason names each route and what it failed on.

#### Stop a bad canary while it bakes

`verdict` judges two finished logs. Rerunning it on the canary's growing log
every minute is a new test at each look, and each look is another chance of a
false alarm: given enough looks, a healthy canary is rolled back by chance.
`autumn canary watch` reads the canary's log as it is written and stops at
the line where the canary is shown worse:

```bash
kubectl logs -f -l app=shop,track=canary --tail=-1 --max-log-requests=20 | \
    autumn canary watch --baseline stable.log --candidate -
if [ "${PIPESTATUS[1]}" -eq 2 ]; then
    kubectl exec deploy/shop-canary -- \
        autumn canary rollback --reason "canary watch alarm" --by ci-controller
fi
```

On Kubernetes, select the pods by label. `kubectl logs` on a Deployment reads
one pod, so a canary that fails on another pod passes. See
[Read the log of every replica](kubernetes.md#read-the-log-of-every-replica).

The stable log does not have to be on disk. It is read once, so it can come
from a command too, with process substitution, a named pipe, or standard
input when the canary is a file:

```bash
kubectl logs -f -l app=shop,track=canary --tail=-1 --max-log-requests=20 | \
    autumn canary watch --baseline <(kubectl logs -l app=shop,track=stable --tail=-1 --since=1h) \
        --candidate -
zcat stable.log.gz | autumn canary watch --baseline - --candidate canary.log
```

Only one of `--baseline` and `--candidate` can be `-`. The stable log is held
in memory while it is read (8 bytes per request, 80 MB for ten million), and
the canary is streamed.

The rollback runs inside the canary, because the replica watches its own
`tmp/autumn-canary-rollback.json`. `--rollback` writes that file in the
directory the command runs in, so use it only when the watch itself runs in
the canary's working directory.

```text
🍂 Canary watch
   stable   3000 requests, p95 0.3ms, 5xx 0/3000
   canary   28 requests read
   slow     canary 5/28 (17.86%)  stable allows 8.36%  evidence 1.7
   5xx      canary 3/28 (10.71%)  stable allows 0.20%  evidence 1734.2
   (alarm at evidence 400, chance of a false alarm at most 0.01 over the whole stream, 2 test(s))
   (28 canary line(s) held no latency)

   ❌ MORE ERRORS after 28 canary requests: 3/28 (10.71%) answered 5xx, stable allows 0.20%. Roll back.
```

That is `examples/hello` with one route changed to answer `500` for one name
in ten, its JSON log piped into the command while traffic ran. It stopped 28
requests in. The unchanged stable build, watched for 2,000 requests, raised
no alarm. (The lines with no latency are the app's other log events; they are
skipped.)

Each canary request is *slow* when it takes longer than stable's
`--slow-quantile` latency (p95 by default) and *failed* when it answers
`5xx` (tested only when stable's log has `status`). For each, the command
keeps a likelihood ratio of "the canary's rate is higher" against stable's
rate, mixed over a grid of higher rates, and raises the alarm when it reaches
`1 / alpha`. For a canary no worse than stable that ratio is a nonnegative
supermartingale, so it ever reaches `1 / alpha` with probability at most
`alpha` (Ville's inequality), however long the stream and however often it
is read. Stable's rates are estimates, so the tests use an upper confidence
bound on each (the one-sided DKW bound for the slow rate, the Chernoff bound
for the error rate); a longer stable log gives a tighter bound and a faster
alarm. `--significance` (default `0.01`) is split evenly over the tests, half
to the bound and half to the stream.

The tests treat the canary's requests as independent draws. Its first
requests are not: they are often slow while caches and pools fill, and a
burst of them can raise the slow alarm. `--warmup N` reads the first `N`
canary requests without testing them.

The command exits `2` at the line that raised the alarm (`--rollback` also
writes the local flag with the reason), `0` when the stream ends or `--max-requests` is
reached without an alarm, and `1` when a log cannot be read. An exit `0` means the canary was not
shown worse in what was read, not that it was shown as good: give it a
`--max-requests` that matches the bake, then run `verdict` on the whole log
for the distribution-wide answer.

#### Which errors are new?

A canary can be as fast as stable and still fail requests stable never
failed. `autumn logs triage` groups the warnings and errors of a log into
families and, with `--baseline`, marks the families the baseline lacks:

```bash
autumn logs triage --log canary.log --baseline stable.log
```

```text
canary.log: 4 families in 430 WARN or ERROR events (4032 lines read)

  1. ERROR  shop::users  x193  (44.9%)  baseline 210
     user <*> not found
     e.g. user 58272 not found
     first 2026-12-09T10:16:54Z (line 15), last 2026-12-09T10:58:55Z (line 4030)

  ...

  4. ERROR  shop::checkout  x32  (7.4%)  NEW
     template render failed: missing field `tax_total` on Order <*>
     e.g. template render failed: missing field `tax_total` on Order 881
     first 2026-12-09T10:08:57Z (line 169), last 2026-12-09T10:31:40Z (line 3834)

Verdict: 1 new family not in the baseline.
```

It reads Autumn's JSON or text log (colours and span prefixes are skipped)
and keeps `WARN` and `ERROR` events (`--level error` keeps `ERROR` only).
Every word that holds a digit becomes `<*>`, so ids, UUIDs, durations and
addresses fold into one template. Templates of the same level and target
whose word sets overlap by at least `--similarity` (default `0.7`) are one
family, so a message with an optional suffix such as ` (retrying)` is not
counted twice. A family is `NEW` when no baseline family of the same level
and target overlaps it that much.

Panics are grouped by where they happened. With `RUST_BACKTRACE=1`, Autumn's
panic event carries a `backtrace` field. Its frames are not words of the
template, because every panic shares most of them. The first frame past the
panic machinery is the family's panic site, printed under the template:

```text
  2. ERROR  autumn_web::reporting  x12  (2.8%)  NEW
     handler panic captured: index out of bounds: the len is <*> but the index is <*>
     at shop::orders::show::{closure#0}
```

Two panics at different sites are two families, even with the same message.
A baseline family matches only when its site is the same. A baseline written
without `RUST_BACKTRACE` names no site, so its panics are matched by their
words, and the canary can turn backtraces on without every panic reading as
new.

The command exits `2` when a baseline is given and the log has a new family,
`0` otherwise, and `1` when a log cannot be read. Each log keeps at most
`--max-templates` (default `10000`) distinct templates; past that, events are
counted but not grouped, a family may be missing on either side, and a
baseline comparison reports itself incomplete and exits `1`. Without `--baseline` it is a
quick read of any log:
`kubectl logs -l app=shop --tail=-1 | autumn logs triage --log -`.
`--top` (default `20`) bounds the families printed.

#### Does the canary log errors stable does not?

`logs triage` names a new family but cannot say whether it is chance: one
stray warning in a quiet canary is not a regression. `canary verdict
--log-families` tests it. Point both logs at the full application log (the
access-log lines and the warnings and errors together). Only access-log
records count as requests: a line needs a `status` and a latency, and a line
that names a target must name `autumn::access`, so a slow-query warning with a
`duration_ms` field is a log event, not a request. Here the canary is as
fast as stable and answers `200` every time, but it swallows a failed payment
webhook on some orders. `--errors` alone exits `0`:

```bash
autumn canary verdict --baseline stable.log --candidate canary.log --errors --log-families
```

```text
🍂 Canary verdict
                requests        p50        p90        p99
   stable           1500      0.1ms      0.2ms      0.3ms
   canary           1500      0.1ms      0.2ms      0.4ms
   (32 line(s) without a latency skipped in the stable log)
   (79 line(s) without a latency skipped in the canary log)

   Slowdown 0.039  (chance allows 0.062 at significance 0.00333)
   Speedup  0.039
   5xx      stable 0/1500 (0.00%)  canary 0/1500 (0.00%)
            p = 1.000  (more errors when p < 0.00333)
   logs     stable 0 WARN/ERROR events  canary 47  (1 family across both logs)
            1 frequent enough to test, each at p < 0.00333
   (each test at significance 0.00333, 0.01 overall)

   ✅ NOT SLOWER: the canary's latencies are within chance of stable's.
   ✅ NO MORE ERRORS: the canary's 5xx rate is within chance of stable's.
   ❌ LOUDER LOGS: the canary logs these more often than stable (per request, or per minute outside requests). Roll back.
      ERROR hello  canary 47, stable never  (p = 4.9e-15)
        payment webhook signature mismatch, order kept pending order=<*>
```

The `WARN` and `ERROR` events of both logs are grouped into one set of
families, as `logs triage` groups them, so a family has the same boundaries on
both sides. The unit is the request, not the line: a request that retries a
query ten times and warns each time counts once, matched by its `request_id`
(on the request span in the JSON format, or a `request_id=` span field in the
compact and full text formats). Each family then gets the one-sided Fisher
exact test of `--errors` on the access-logged requests that logged it, out of
each log's access-logged requests.

Requests the access log recorded are tested against requests, because only
those have a request count to compare against. A warning from a request the
access log skips (an `/actuator` scrape) or with no request id at all (a
background job) is tested against time instead: background work runs per
replica, not per request, so one build logs it in as many minutes on a canary
taking a tenth of the traffic as on stable. The wall-clock minutes both logs cover,
from the later first timestamp to the earlier last one, are counted, and each
family gets the same one-sided Fisher test on the minutes in which it was
logged outside the access log, out of those minutes. A job that logs thirty
lines in one run is one minute. So the same background warning on both
replicas never fails a canary, and a new error only the canary's background
work logs, once a minute for half an hour, does:

```text
   logs     stable 0 WARN/ERROR events  canary 30  (1 family across both logs)
            1 frequent enough to test, each at p < 0.005
            stable 0 canary 30 outside access-logged requests (background work, excluded routes), tested per minute over the 31 minutes both logs cover

   ❌ LOUDER LOGS: the canary logs these more often than stable (per request, or per minute outside requests). Roll back.
      ERROR shop::jobs  canary outside requests in 30 of 31 minutes, stable never  (p = 6.9e-17)
        invoice export failed
```

The minute test needs a `timestamp` on both logs (Autumn's JSON format writes
one); an event with no timestamp inside the shared minutes is reported on a
`not tested:` line. It assumes the canary log holds no more replicas than the
stable log: a canary log merged from three replicas logs per-replica work three
times as often as one stable replica. A fleet-coordinated `#[scheduled]` task
runs on one replica at a time, so if it warns every minute and its lease lands
on the canary, the canary fails.

The request test needs a `request_id` on the access-log records: Autumn's JSON
log format, the production default, writes one, and a log whose records carry
none exits `1`. The pretty format writes spans on lines of their own, so its
warnings are never tied to a request; use the JSON format for
`--log-families`. A family stable never logged is the extreme case, and a
known warning the canary logs in five times as many requests fails too. One
request that logged a new family never fails a canary on its own.

Every family seen in either log is a test, and so is every family logged
outside the access log in the shared minutes, so the significance is split over
them. A family with too few events, in both logs together, to ever reach
significance cannot raise a false alarm and is not counted in the split (Tarone's refinement of Bonferroni), so
a log with a hundred one-off warnings does not hide the one family that
matters. The latency, `--errors` and family tests each get an equal share of
`--significance`. The exit codes are as above (`2` when any test fails), and
`--rollback` names each louder family. Each log is read once, so
`--candidate <(kubectl logs -l app=shop,track=canary --tail=-1)` works. A log
with more than `10000` distinct warning and error templates cannot be matched and exits `1`.
`--log-families` judges the whole log, so it does not combine with
`--by-route`.

### 5. Roll back cleanly

When the controller decides the canary is unhealthy, it triggers a rollback. The
running replica notices within ~500 ms and runs the **same graceful-shutdown
sequence as `SIGTERM`**: `/ready → 503`, prestop grace, listener close,
in-flight drain, clean exit. The load balancer deregisters the replica as soon
as `/ready` flips, so no request hits a closing socket.

```bash
# From inside the canary replica (or a controller that can exec into it):
autumn canary rollback --reason "p99 latency exceeded" --by ci-controller

# Inspect / clear the signal:
autumn canary status
autumn canary promote   # clears the rollback flag (promotion of traffic is a platform step)
```

`autumn canary rollback` writes `tmp/autumn-canary-rollback.json`; the file-flag
protocol mirrors [maintenance mode](#how-it-works) so a controller that cannot
run the CLI can write the JSON directly. Because the flag lives in the replica's
working directory, target the specific canary container. A replica outside the
[canary cohort](#1-label-the-replica) ignores the flag, so a stable replica in
the same directory keeps serving.

The flag is **sticky across restarts**: if a supervisor restarts the replica
while the flag is still present, it flips `/ready` to draining at startup and
drains again instead of rejoining the canary cohort. Clear it with
`autumn canary promote` (or scale the replica to zero) once traffic has moved.

> **Promotion** is a platform action: once metrics look good, shift the LB
> weight to 100% (or relabel the canary as the new stable) using your platform's
> mechanism, then `autumn canary promote` to clear any stale rollback flag.

### Worked example — Fly.io

Fly machines support per-machine traffic weight. Run a canary as an extra
machine in the same app with the canary label set:

```bash
# 1. Deploy the new image to a single extra machine, weighted at 5%.
fly deploy --image registry.fly.io/myapp:new \
  --strategy canary

# 2. Mark that machine as the canary cohort (env var, no code change).
fly machine update <canary-machine-id> --env AUTUMN_CANARY=true

# 3. Scrape both cohorts. Fly's metrics endpoint is wired to
#    /actuator/prometheus by the generated fly.toml [metrics] block.
#    A controller compares autumn_http_responses_total{version=...}.

# 4a. Healthy → raise weight, then promote (make new image the default).
fly machine update <canary-machine-id> --metadata fly_proxy_weight=50

# 4b. Unhealthy → roll the canary out cleanly, no SIGTERM:
fly ssh console --machine <canary-machine-id> -C "autumn canary rollback --reason 'p99 regression'"
# The machine drains (/ready → 503) and exits; Fly stops routing to it.
```

### Worked example — Kubernetes

Run the canary as a second Deployment behind the same Service, distinguished by
a `track` label, and let the controller (Argo Rollouts, Flagger, or a CI step)
drive the weight.

```yaml
# canary-deployment.yaml — the new version as a small replica set.
apiVersion: apps/v1
kind: Deployment
metadata:
  name: myapp-canary
spec:
  replicas: 1
  selector:
    matchLabels: { app: myapp, track: canary }
  template:
    metadata:
      labels: { app: myapp, track: canary }
    spec:
      containers:
        - name: myapp
          image: myapp:new
          env:
            - name: AUTUMN_CANARY
              value: "true"          # → version="canary" on this pod's metrics
          readinessProbe:
            httpGet: { path: /ready, port: 3000 }
          # Autumn flips /ready → 503 on rollback, so the Service endpoint
          # controller removes the pod before the listener closes.
```

```bash
# Controller loop (pseudo-steps):
# 1. Scrape canary vs stable:
#      autumn_http_responses_total{version="canary",status="5xx"}
#      histogram_quantile(0.99, sum by (le) (rate(
#        autumn_http_request_duration_seconds_bucket{version="canary"}[5m])))
# 2. Healthy → scale myapp-canary up / myapp (stable) down, then relabel.
# 3. Unhealthy → roll back cleanly without deleting the pod abruptly:
kubectl exec deploy/myapp-canary -- autumn canary rollback --reason "error budget burn"
#    The pod drains (/ready → 503) and exits 0; the ReplicaSet will not
#    receive traffic during the drain because the readiness gate is already
#    failing. Then `kubectl scale deploy/myapp-canary --replicas=0`.
```

`autumn release init --target kubernetes` writes a Helm chart that can render
an Argo Rollouts `Rollout` or a Flagger `Canary`. `autumn slo generate` writes
the analysis templates that gate it on your SLO burn rate. See
[Kubernetes](kubernetes.md#canary-deploys) and [SLOs as Code](slo.md).

In both examples Autumn never moves the traffic weight itself — it supplies the
version-labelled signals the controller gates on and the clean-drain rollback
the controller triggers.

---

## Shadow (differential) deploys

Every strategy above decides go/no-go from **aggregate cohort metrics** — error
rate, p99 — after routing **real** traffic to the new build. That catches a
build that falls over. It does not catch the build that returns `200 OK` with a
dropped JSON field, a reordered list, or an off-by-one total, because nothing
ever compares two responses to the same request.

Shadow mirroring does exactly that. Autumn samples live `GET`/`HEAD` traffic,
replays each sampled request against a candidate build you run alongside
production, and diffs the two responses. The candidate's output is consumed by
the differ and nothing else.

```text
                       ┌──────────────────┐
  client ──request──▶  │  live build      │ ──response──▶ client
                       └────────┬─────────┘        │
                                │ (copy)           │ (tee)
                       ┌────────▼─────────┐   ┌────▼─────┐
                       │ candidate build  │──▶│  differ  │──▶ /actuator/shadow
                       └──────────────────┘   └──────────┘        + metrics
```

### How it differs from canary

|  | Canary | Shadow |
|---|---|---|
| Does the new build serve real users? | **Yes** — a slice of live traffic | **No** — not one byte reaches a client |
| What is the signal? | Cohort metrics (error rate, p99) over a population | A per-request diff: *did these two builds answer the same?* |
| Catches a subtly-wrong `200`? | No — it is a `200` in both cohorts | **Yes** — that is the whole point |
| Blast radius of a bad candidate | Real users see it | None on the response path; the candidate's own side effects are yours to contain (see the warning below) |
| Needs a traffic split? | Yes, at the load balancer | No — the mirror is in-process |

The two compose. Run a shadow to prove behaviour equivalence, *then* canary to
prove the build holds up under real load.

### Turning it on

```toml
# autumn.toml
[shadow]
enabled          = true
target           = "http://127.0.0.1:9091"  # the candidate build you started
sample_rate      = 0.05    # fraction of ELIGIBLE traffic. Default: 1.0 — i.e.
                           # every eligible request. Start low.
routes           = ["/api/*"]  # empty (default) = every eligible route
timeout_ms       = 2000    # deadline per shadow request, and per mirrored
                           # primary response
max_in_flight    = 8       # concurrent mirrors; excess is dropped, never queued
max_body_bytes   = 262144  # larger responses are not compared, on either side
max_records      = 50      # divergences kept for the actuator
max_sample_bytes = 2048    # per recorded JSON sample, before truncation
```

Mirroring requires the `http-client` cargo feature (on by default). A build
without it logs a warning at startup and mirrors nothing; `/actuator/shadow`
then reports the configured target with `enabled: false`, so the state is
visible rather than silent.

Every key has an environment override (`AUTUMN_SHADOW__ENABLED`,
`AUTUMN_SHADOW__TARGET`, `AUTUMN_SHADOW__SAMPLE_RATE`, …), so a shadow run can
be switched on for one replica without redeploying the config.

Autumn does not build, start, or orchestrate the candidate — you run it (another
container, another port, another machine) and point `target` at it.

### What is guaranteed

- **The live request never waits on the mirror.** The shadow request is
  dispatched on a detached task before the primary handler finishes, and the
  primary response body is *teed* — frames reach the client as they are
  produced, with a copy accumulating on the side. A slow, erroring, or
  unreachable candidate resolves to a counter and nothing else.
- **Only idempotent methods are mirrored.** `GET` and `HEAD`, and the set is not
  configurable. Mirroring a `POST` would let the candidate's writes land for
  real; that needs effect virtualization, which is a follow-up.
- **A `GET`/`HEAD` carrying a request body is not mirrored.** The mirror
  replays method, target, and headers but no body, so mirroring one would ask
  the candidate a different request than the live build answered and record
  the manufactured difference as a divergence. Both declared bodies (a
  non-zero `Content-Length`, any `Transfer-Encoding`) and undeclared ones
  (body frames with no declaring headers, reachable on HTTP/2) sit out
  quietly (skip reason `has_request_body`) until the mutating-traffic
  follow-up brings real request-body replay — see
  [#2332](https://github.com/autumn-foundation/autumn/issues/2332).

- **Mirrored requests never touch primary state.** The mirror path performs no
  database, cache, mail, or job work of its own — it copies request bytes and
  compares response bytes.
- **The candidate's response never reaches a user.** It is read into a plain
  struct inside the detached task and dropped there; it is never a `Response`.
- **Mirroring cannot recurse.** Every mirrored request carries
  `X-Autumn-Shadow: 1`, and a request carrying that header is never mirrored
  again — so pointing a shadow target at the app itself costs one extra request,
  not an exponential storm. Your candidate build can read the same header to
  refuse writes.
- **Actuator and probe paths are never mirrored**, so load-balancer health
  checks do not drown the candidate. The exemption is derived from the actuator's
  own mounted paths, so it holds for any `[actuator] prefix` — including `"/"`,
  where the endpoints sit at the root.
- **Requests the live build refuses are not mirrored.** A response of `429` or
  `503` — the statuses maintenance mode, load shedding, the request deadline,
  and the rate limiter produce — skips the mirror entirely (counted as
  `refused`). The candidate is under none of those pressures, so it would answer
  normally and every request through a planned maintenance window would look
  like a status-class divergence. The trade is that a genuine handler-produced
  `429`/`503` divergence is not reported either.
- **Conditional requests are not mirrored.** A `GET`/`HEAD` carrying
  `If-None-Match`, `If-Modified-Since`, or `If-Range` (or `If-Match` /
  `If-Unmodified-Since`) is a cache revalidation, and a validator is scoped to
  the build that issued it: the primary answers `304` while the candidate —
  whose validator legitimately differs — answers `200`, so replaying the
  primary's validator to the candidate records a `status_class` divergence on
  ordinary cache traffic. Worse, when both builds *do* revalidate, the differ
  compares two empty `304` bodies and records a `match` while comparing
  nothing, hiding a genuine body regression on exactly the traffic that
  revalidates. These requests are skipped and counted as `skipped_conditional`.
  The trade is that on a cache-heavy route the revalidating share of traffic
  gets no coverage — the counter shows how much.
- **A mirror cannot hold a slot past its deadline.** One deadline, set at
  dispatch, covers the shadow request, the wait for the primary response, and
  the comparison (decode, parse, digest, record). `max_in_flight` bounds
  outstanding mirrors, end to end. A shadow request that is too slow is counted
  as `timeout`. A primary response that does not finish is counted as
  `incomplete`. A comparison that does not finish is counted as `abandoned`.
  It is not a match or a divergence, and it records nothing.
  The comparison runs on the blocking pool. An abandoned comparison stops after
  the step it is running, and keeps its blocking thread until then. A second
  cap, twice `max_in_flight`, limits these threads. Set `timeout_ms` and
  `max_body_bytes` with this in mind.
- **Credentials never reach a proxy.** The mirroring client disables proxy
  autodetection, so `HTTP_PROXY`/`HTTPS_PROXY` in the environment cannot divert
  a mirrored request (carrying the end user's cookie) to a third party.
- **`Accept-Encoding` travels, and both bodies are decoded.** A handler can
  legitimately vary its body on that header, so stripping it would have the two
  stacks answering different logical requests. A handler can also serve a
  *precompressed* representation, in which case the live build's captured bytes
  are encoded too — so `gzip`/`deflate`/`br` decoding is applied to **both**
  sides before comparison, under the same size budget as the wire read. A
  stacked `Content-Encoding` (`gzip, br`) unwinds in reverse; an unrecognised
  coding anywhere leaves the body untouched rather than guessing. A
  decompression bomb is refused rather than buffered, and an encoding difference
  between the two builds is a header difference, which the contract does not
  compare.
- **Forwarding headers are not replayed.** `X-Forwarded-*`, `Forwarded`, and
  `X-Real-IP` are stripped: this layer runs before the primary's trusted-proxy
  policy, so forwarding them would hand the candidate a client-spoofed value
  arriving from an address it *does* trust. What is sent instead is the
  **validated** identity — see the configuration note below.
- **`Host` is preserved.** The candidate is *dialed* at `target`, but it sees
  the authority the live build accepted. Those are separate things, and only the
  address comes from `target`: a candidate that clones your
  `[security.trusted_hosts]` would otherwise reject every mirror with a `400`,
  and a subdomain-keyed multi-tenant app would resolve the wrong tenant. Behind
  a trusted proxy it is the **resolved** authority that travels — the one your
  `[security.trusted_proxies]` policy accepted — not the internal address in the
  raw `Host` header, and not the unvalidated `X-Forwarded-Host` itself.
- **Pages served from the static cache are mirrored too.** In an SSG/ISG build
  the static-first middleware answers matching `GET`/`HEAD` requests before the
  dynamic router runs; the mirror sits outside it, so a pre-rendered page the
  candidate generates differently is still compared.

### One thing you must configure on the candidate

Autumn sends the candidate the client identity its own trusted-proxy policy
resolved — `X-Forwarded-For` and `X-Forwarded-Proto` synthesised from the
validated values, never the client's raw claims. **The candidate only honours
them if it trusts the mirroring process as a proxy.**

`ProxyResolver` reads forwarding headers only when the *immediate peer* is
trusted, so a candidate that clones production's `[security.trusted_proxies]` —
which lists your load balancer, not the app host — will ignore them and resolve
the mirror itself as the client. Handlers then see a loopback address over
`http`, and per-IP rate limiting buckets every mirrored request together, which
answers `429` and shows up as a divergence on every route.

Add the mirroring replica's address to the **candidate's** trusted proxies:

```toml
# autumn.toml on the CANDIDATE build
[security.trusted_proxies]
# ...your production ranges, plus the host the mirror dials from:
ranges = ["10.0.0.0/8", "127.0.0.1/32"]
```

If you would rather not widen that trust, leave it — the mirror still works,
and the candidate simply resolves the mirroring process as the client. Routes
that read `ClientAddr`/`ClientScheme`, and candidate-side per-IP rate limits,
are the ones that will then disagree.

### What is compared

Two things, and deliberately only two:

1. **Status class.** `2xx` vs `5xx` diverges. `200` vs `201` does not.
2. **Normalized body.** JSON is parsed and object keys sorted, so two builds
   serialising the same map in a different order agree. **Array order is
   preserved** — a reordered list *is* a divergence, because that is exactly the
   class of regression this exists to catch. Any other UTF-8 body has `\r\n`
   folded to `\n` and outer whitespace trimmed; anything that is not valid UTF-8
   is compared byte-for-byte.

   Which of those applies is decided by the **bytes**, never by `Content-Type`.
   Headers are outside the contract, so two builds returning an identical body
   must not diverge merely because one of them labelled it and the other did
   not.

Headers, latency, and fuzzy JSON tolerance are **not** compared. A response
whose body is larger than `max_body_bytes` is not compared at all (counted as
`skipped_oversize`) rather than partially buffered.

### Reading the results

```console
$ curl -s localhost:3000/actuator/shadow | jq
{
  "enabled": true,
  "target": "http://127.0.0.1:9091",
  "stats": {
    "mirrored": 4120, "compared": 4118, "matched": 4109, "diverged": 9,
    "shadow_errors": 2, "shadow_timeouts": 0,
    "dropped_at_capacity": 0, "skipped_oversize": 0
  },
  "divergences": [
    {
      "method": "GET",
      "target": "/api/orders?page=2",
      "route": "/api/orders",
      "occurrences": 9,
      "first_observed_at_ms": 1756300000000,
      "last_observed_at_ms": 1756300310000,
      "kind": "body",
      "primary_status": 200,
      "shadow_status": 200,
      "primary_body_kind": "json", "shadow_body_kind": "json",
      "primary_body_bytes": 118, "shadow_body_bytes": 104,
      "primary_digest": "9f2c…", "shadow_digest": "41ab…",
      "primary_sample": { "id": 7, "total": 42 },
      "shadow_sample": { "id": 7 },
      "fingerprint": "3d91a2f0c4e7b158"
    }
  ],
  "comparisons_by_route": [
    { "route": "/api/orders", "label": "diverged", "count": 9 },
    { "route": "/api/orders", "label": "match", "count": 4109 }
  ],
  "divergences_by_route": [
    { "route": "/api/orders", "label": "body", "count": 9 }
  ]
}
```

`stats` also carries `skipped_refused`, `skipped_conditional`,
`primary_incomplete` and `comparisons_abandoned` (see the outcomes below).

`/actuator/shadow` is a **sensitive** endpoint (`[actuator] sensitive = true`),
like `/actuator/tasks` — the samples are excerpts of real production responses.
A replica with mirroring off answers `{"enabled": false, …}` rather than `404`,
so you can tell "off here" from "not in this build".

Identical divergences collapse onto one record by `fingerprint`, a
content-addressed id derived only from the two responses. The same captured pair
always produces the same fingerprint, so a divergence is reproducible and
quotable in a bug report, and one loud regression cannot evict every other
record from the ring.

Two labelled metrics carry the same signal into your dashboards:

- `autumn_shadow_comparisons_total{version, route, outcome}` — `outcome` is
  `match`, `diverged`, `error` (the candidate could not be reached, or its
  response could not be decoded), `timeout`, `skipped` (a body over the capture
  budget), `dropped` (the in-flight ceiling was full), `refused` (the live build
  answered `429`/`503`), `incomplete` (the client never finished reading the
  primary response), `abandoned` (the comparison did not finish by the deadline),
  or `primary_error` (the **live** build's own response could
  not be decoded — counted apart, so a malformed response of your own never
  reads as a candidate connectivity problem).
- `autumn_shadow_divergences_total{version, route, kind}` — the series to alert
  on; it stays at zero on a clean run.

Both are **built-in families**, rendered by `/actuator/prometheus` alongside
`autumn_http_*`; they carry the same `version` label the canary cohort metrics
do, so a shadow run and a canary can be read on one dashboard.

The `route` label is axum's **matched route template** (`"/api/orders/{id}"`),
falling back to the configured pattern and then to `"*"`. Never the raw URL: an
unbounded URL space must not become unbounded metric cardinality. Past 200
distinct routes, further ones fold into `__other__`.

### PII in recorded samples

Recorded samples pass through the same `[log] filter_parameters` /
`[log] unfilter_parameters` redaction the access log, error pages, and failure
capsules use, and encrypted column names are always filtered. The recorded
request target is redacted the same way, matching on the percent-decoded
parameter name and on each of its structural segments — so `?token=`,
`?%74oken=`, `?auth[access_token]=` and `?filter.password=` are all caught.

An excerpt is recorded only when **every scalar in the body has an object key
above it** — because the filter replaces a matched key's whole value, so that
is exactly when naming a key could reach it. `{"tags": ["x"]}` qualifies:
listing `tags` redacts the array entire. What does not qualify is a value with
no key anywhere above it — an HTML or binary body, a bare scalar (a
`text/plain` one-time code parses as a JSON number), or a top-level array of
strings. Those record the digest, the byte length, and how the body was
normalized — enough to prove the builds disagree, without an excerpt no
redaction rule could vet.

**Know what that redaction is and is not.** It is a *key-name allowlist*: a JSON
field is replaced only when its name matches `[log] filter_parameters` (whose
defaults are `password`, `token`, `secret`, `api_key`, `ssn`, `credit_card`, and
a handful more). Every other field of the response body is recorded verbatim —
`email`, `phone`, `address`, `balance`, `csrf_token`, a top-level JSON string.
This is a category of data no other Autumn surface writes down, so before
enabling `[shadow]` on a route that returns personal data:

- scope `routes` to endpoints whose bodies you are willing to see in
  `/actuator/shadow`,
- extend `[log] filter_parameters` with the field names those endpoints return,
- and keep `[actuator] sensitive = false` anywhere the endpoint could be reached
  by someone who should not read production responses.

The recorded request target and the samples are published **only** on the
sensitive actuator endpoint. The `WARN` log line for a divergence deliberately
carries just the route, the kind, and the fingerprint — never the target or a
sample — and is emitted once per distinct divergence rather than once per
occurrence.

### ⚠️ Before you turn this on

- **The candidate receives live credentials.** Cookies and `Authorization`
  headers are forwarded, because a candidate that cannot authenticate answers
  every protected route with a `401` and the diff degenerates into noise. Treat
  the shadow target as exactly as trusted as production.
- **The candidate's own side effects are real.** Autumn guarantees the mirror
  does not touch *primary* state. It cannot stop the candidate from writing to a
  database you pointed it at. Contain it by **environment** — a scratch
  database, a read-only replica, a build with writes disabled.
- **`X-Autumn-Shadow` is a convenience signal, not a security boundary.** It is
  an ordinary request header, so anything that can reach your app can set it.
  Using it inside the candidate to skip writes is fine *as a second line*; using
  it as the only thing standing between mirrored traffic and your production
  database is not, and on the primary it would be a client-controlled kill
  switch for whatever you gated on it. (A client that sets it on production
  traffic also opts that request out of being mirrored, which is the header's
  loop guard doing its job.)
- **Mirroring is extra load** on the candidate and on this process's outbound
  connections. Start at a low `sample_rate` and a narrow `routes` allowlist.
- **Expect benign divergences.** Timestamps, generated ids, and CSRF tokens in a
  response body differ between two builds by construction. This slice has no
  fuzzy-tolerance knob (deliberately); scope `routes` to the endpoints whose
  bodies are deterministic.

---

## Choosing a strategy

| Situation | Recommended strategy |
|---|---|
| Routine feature release, backward-compatible schema | Rolling |
| Destructive schema change (column drop, rename) | Rolling + expand/contract migration pattern |
| High-risk release requiring fast rollback | Blue/green |
| Incident response — stop traffic immediately | [Maintenance mode](maintenance-mode.md) |
| Gradual rollout with automated promotion | [Canary](#canary-deploys) — platform traffic weights gated on Autumn's version-labelled metrics, with `autumn canary rollback` for a clean drain |
| Prove a build is behaviour-equivalent before it serves anyone | [Shadow](#shadow-differential-deploys) — mirror real `GET`/`HEAD` traffic to a candidate and diff responses request-for-request |
| Several VPS hosts you own, no orchestrator | [`autumn deploy up` with `[deploy] hosts`](fleet-deploys.md) — serial rolling deploy driven by the CLI, per-host blue/green, one migration per fleet |
| A whole fleet must pause writes at once | [`autumn deploy maintenance on`](fleet-deploys.md#runbook-a-fleet-wide-maintenance-window) — note it gates traffic, it does not drain hosts from the load balancer |

---

## Next steps

- **Verify before you ship**: `autumn migrate check` classifies SQL by
  rolling-deploy risk. Wire it into CI before `autumn migrate` runs.
- **Harden startup**: `autumn doctor --strict` in CI catches misconfigured
  secrets and missing environment variables before the image is built.
- **Monitor drains**: the `autumn_shutdown_aborted_requests_total` metric
  increments when a request is abandoned during shutdown. Alert on it to catch
  an undersized `shutdown_timeout_secs`.
- **Prove equivalence, not just health**: a [shadow run](#shadow-differential-deploys)
  answers "does the candidate return the same bytes?" — the question cohort
  metrics structurally cannot.
- **Full cloud-native setup**: Kubernetes readiness probes, OTLP tracing, and
  structured logging are covered in the [Cloud-Native Guide](cloud-native.md).
