# Verification

This directory contains small mathematical shadows of critical runtime state.
It also contains the protocol models in `models/` (see "Protocol models").
The Verus specs are not in the Cargo workspace, because Verus uses an extended
Rust dialect. Verify the tenant arena spine with:

```sh
verus verification/tenant_arena.rs
```

The durable job claim lease (issue #3051, ADR 0016) has its own model:

```sh
verus verification/job_lease.rs
```

The runtime correspondence and boundary are recorded in ADR 0012; executable
tests remain authoritative for unmodeled allocator, HTTP, and concurrency glue.

## CI

`.github/workflows/verus.yml` runs `scripts/verify-verus.sh`, which runs Verus
on every `verification/*.rs` file. A new spec needs no workflow change. The job
runs on a change to this directory, to the script, or to the workflow. It also
runs each Monday. It is not a required check yet, so a failed proof does not
block a merge. Do not add it to branch protection until it is stable.

Run the same check on your machine:

```sh
scripts/verify-verus.sh                          # uses `verus` on PATH
VERUS_BIN=/path/to/verus scripts/verify-verus.sh
```

## Retention heap cursor

`retention_heap_cursor.rs` is a copy of `next_start` in
`crates/autumn-web/src/data_retention/heap_cursor.rs` (issue #3889). It picks
the start block of each heap-order retention batch. Change the two together.
Verify it with:

```sh
verus verification/retention_heap_cursor.rs
```

It proves that a pass ends only after a batch from block 0 deletes nothing.
In a lap the start block never goes back, and it moves only after a full
select. A short or empty batch starts a new lap at block 0, and two empty
batches in a row end the pass. Two proptests in `heap_cursor.rs` check the
runtime function on a model heap. In the model, scans can wrap, and concurrent
updates move stale rows.

## Protobuf field numbers

`proto_field_numbers.rs` models how `autumn contracts export --proto` gives
field numbers (`crates/autumn-cli/src/contracts/proto/lock.rs`). Verify it with:

```sh
verus verification/proto_field_numbers.rs
```

It proves three rules. Each new number is a valid field number. New numbers
are distinct and above every used number. A new name does not change the
number of another name.

## Lease-lock fencing

`lease_fencing.rs` models the `autumn_lease_locks` statements in
`crates/autumn-web/src/lock/lease.rs` (issue #3053, ADR 0015). Verify it with:

```sh
verus verification/lease_fencing.rs
```

It proves that tokens are unique and strictly increasing per lock name, and
that a stale write is rejected. It does not prove that holders never overlap;
the fencing token makes overlap safe.

## Choice item ids

`choice_item_id.rs` models the ids of a radio group, a checkbox group and a
segmented control (`push_choice_items` in `crates/autumn-web/src/form/native_inputs.rs`, issue #3405).
Verify it with:

```sh
verus verification/choice_item_id.rs
```

The first item has the field id. Item 1 and up has `{field}-{index}`. It
proves that two items never share an id, and that an item id is never a
hint, error, wrapper, label or nested-subfield id, or a plain field id. The
proptest `choice_item_ids_never_collide` checks the rendered markup.

## One-time code format

`otp_format.rs` models `OtpFormat` in `crates/autumn-web/src/form/form_for.rs` (issue #3412).
Verify it with:

```sh
verus verification/otp_format.rs
```

It proves that the digit count is 4 to 10, that a kept group splits the
code, and that the cell count fits and is at most 14. It also proves that the
grouped `pattern` from `autumn-widgets.js` has one group more than the
separator cells. The proptests `otp_format_stays_in_bounds` and
`otp_markup_matches_the_format` check the runtime.

## Select marks

`select_marks.rs` models which `<option>` a select marks `selected`
(`push_select_options` in `crates/autumn-web/src/form/field_render.rs`, issue #3409). Verify it
with:

```sh
verus verification/select_marks.rs
```

It proves that a single select marks at most one option, and one option
when a value matches. A match in an earlier group stops a mark in a later
group. A multiple select marks each match, and a mark is always a match.
The proptest `select_marks_follow_the_spec` checks the rendered markup.

## Fleet slot ownership

`fleet_slot_ownership.rs` models the slot-ownership table of a SQLite fleet
(`OwnershipTable` in `crates/autumn-web/src/db/fleet_ownership.rs`, issue #3233). Verify
it with:

```sh
verus verification/fleet_slot_ownership.rs
```

It proves these properties:

- Epochs are unique and strictly increase. A slot's epoch never goes down.
- A live lease blocks a claim of another owner. A live row of another shape
  blocks a claim of its own owner too.
- A claim after a fence gets an epoch above the epoch the replicator saw.
- After a new grant, the old owner cannot renew, release or write with any
  epoch it held.
- A restore never selects a generation of an older epoch, and a fenced
  replicator stops.
- Shipping is its own step. When `may_put` admits a put, `may_ship` admits
  it too. After a newer epoch marker, or a newer epoch this host saw, each
  put of the old owner is refused. After a new grant, the new owner can put.
- An open refuses a file stamped by a newer owner. After the new owner opens
  the file, the old owner cannot open it. The owner can open it again, and a
  new grant can open any file the table stamped (`may_open`).

It does not prove that two hosts never serve at once. That depends on the
clock bound in the guide. The epoch makes a late write of the old owner
harmless to the replicas. The proptest `the_table_keeps_its_invariants`
checks the same rules on the runtime table.

## Fleet sidecar scope

`fleet_sidecar_scope.rs` models the replica scope of a fleet sidecar engine
(`ScopedDestination` in `crates/autumn-web/src/replication/destination.rs` and
`sidecar_root` in `crates/autumn-web/src/db/fleet.rs`). Verify it with:

```sh
verus verification/fleet_sidecar_scope.rs
```

It proves these properties:

- A key the scope admits is under the database's replica prefix, so a purge
  of the database also removes it.
- A key the scope of engine `e` admits is not under `<prefix>/<r>/` and is
  not `<prefix>/<r>`, for any other name `r` with no `/`. So a sidecar
  cannot write the primary's `generations`, `epochs` or `tombstone`.
- A sidecar key of one tenant is not under the prefix of another tenant.

The unit tests in `destination.rs` and `db/fleet/engine_tests.rs` check the
same rules on the runtime.

## Fleet generations

`fleet_generations.rs` models generation shipping (`ShipMode::Generations`
and `ShipMode::Log` in `crates/autumn-web/src/db/fleet_engine.rs`, the shipper in
`crates/autumn-web/src/db/fleet/generations.rs`, and the fence in
`crates/autumn-web/src/replication/fence.rs`). Verify it with:

```sh
verus verification/fleet_generations.rs
```

It proves these properties:

- The fence does not depend on the ship mode. A newer epoch at the
  destination, a newer epoch this host saw, or a retired database refuses
  each put. The current owner can put. `Rebuild` puts nothing.
- A file whose hash the previous generation holds is not shipped again.
  Each file of a new generation is shipped now or held already.
- A holder is the new generation or a holder of the previous one, and it is
  never newer than the generation that names it.
- A prune keeps the newest generations and each holder that their
  manifests name. So a restore of a kept generation finds every file.
- A restore takes the greatest (epoch, time). The tombstone rules are the
  rules of `fleet_replica_tombstones.rs`: after a delete, a restore is
  refused. A purge at or after the newest generation removes every holder,
  and keeps a newer database of the same key.
- The start phase of the ship timer is below `every`. So the first ship is
  less than `every` after the open, and the later ships are `every` apart.
  The model has no timer rounding. Tokio adds up to one millisecond.
- `ShipMode::Log`: the restore walk (`log_chain`) gives a chain in which
  each record starts where the one before it ends, from the base. A replay
  of the base and such a chain holds exactly the changes through the end of
  the chain: none is lost and none applies twice. With no record at the
  base, nothing is replayed. Of two records at one position, the one kept
  reaches as far as both. The engine drops its log only through a position
  in the replica. A record is a put, so the fence holds in `Log` mode too.

The unit tests in `generations.rs`, `db/fleet/generations_tests.rs` and
`db/fleet/log_tests.rs`, the kit checks `fleet-fenced-ship`,
`fleet-unchanged-files` and `fleet-log-replay`, and the tests in
`tests/sqlite_fleet/generations.rs` and `tests/sqlite_fleet/log.rs` check
the runtime. The TLA+ spec
needs no change. A list and a put are still two steps. So the witness
`StaleGenerationLandsLate` still holds. The (epoch, time) order is still
necessary.

## Fleet replica tombstones

`fleet_replica_tombstones.rs` models the replica tombstones of a SQLite fleet
(the rules in `crates/autumn-web/src/db/fleet_tombstones.rs`, issue #3235). Verify it
with:

```sh
verus verification/fleet_replica_tombstones.rs
```

It proves these properties:

- A tombstone row blocks `restore_missing`. A marker blocks each generation
  that is not newer than the delete. A newer generation restores.
- A failed purge keeps the row, waits before the next try, and the wait is
  capped.
- Only a purge, a restore that worked, an allowed re-create that purged, a
  refused delete of its own pending row, or a confirmed row next to a live
  file (`Stale`) drops the row. A second delete of a missing file keeps the
  row. A delete of a present file resets a stale row.
- A confirm never makes a row: after a re-create or a restore took the
  key, no cutoff covers the new database.
- Two deletes at once: the one that found no file keeps the pending row of
  the one that removed the file. Without the path lock, the second delete
  can drop that row (issue #3516).
- A create on demand never drops a pending row, and never runs before the
  retention ends. Only `provision` ends the window early (issue #3516).
- A row is never due before the retention ends, and a pending row is never
  due. The cutoff is at or after both the removal and the newest generation.
- A purge never deletes a generation newer than the cutoff. With no newer
  generation, it deletes everything.

The proptest `the_rules_keep_the_model_properties` checks the same rules on
the runtime functions.

## Replica bound

`replicated_through.rs` models the bound `replicated_through` of one
replicator (`Replicator::tick_inner` and `settled_tail` in
`crates/autumn-web/src/replication/engine.rs`, and `ReplicationStatus` in
`crates/autumn-web/src/replication/status.rs`). Verify it with:

```sh
verus verification/replicated_through.rs
```

It proves these properties:

- Each commit at or before the bound is in the replica. This holds at the
  start and after every step: a commit, an upload, a tick, a new
  generation, a new epoch and a fence.
- A tick reads the clock before it measures the tail. It stamps one step
  below that reading. It drops a bound at or above the reading.
- In one generation, a tick never moves the bound back. A tick with an
  unshipped commit does not advance it.
- A fenced replica claims nothing. Only a new epoch ends the fence.
- The old order (measure, then read the clock) can cover a commit that is
  not shipped, even one step below the reading.

The property test `a_restore_holds_every_write_at_or_before_the_bound` in
`crates/autumn-web/tests/integration/sqlite_replicated_through.rs` checks the runtime.

## Move rows between fleet databases

`fleet_move.rs` models one move of one row between two fleet databases, as
"Move rows between fleet databases" in `docs/guide/sqlite-fleet.md` gives it.
It takes the claim of the replica bound as proved above. Verify it with:

```sh
verus verification/fleet_move.rs
```

It proves these properties:

- The row is in the local file or the replica of each database. This holds
  at the start and after every step: a delivery, a ship, a bound, a rewind of
  either database (also a rewind that keeps the epoch), and a delete under
  the rule.
- The rule deletes the source copy only when the bound covers the arrival
  under the same epoch, and the arrival is newer than the file.
- After a rewind of the destination, the old mark allows no delete. A new
  delivery that ships ends the move.
- A delete on acknowledgement, a check of the time alone, and a check of the
  time and the epoch can lose the row.

The model is for loss only. Versions and tombstones, which stop duplicates,
are not in it. The tests in `mod moves` of `crates/autumn-web/src/db/fleet_ownership.rs`
check the runtime.

## Db connection release

`db_release.rs` models what `Db` does with its connection when it drops
(`discard_on_release` in `crates/autumn-web/src/db.rs`, issue #3844). Verify
it with:

```sh
verus verification/db_release.rs
```

It proves three rules:

- The idle queue never gets a connection with an open app transaction.
- A clean connection always goes back to the queue.
- A transactional-test connection always goes back to the queue.

The model assumes that diesel sees every app transaction. A `BEGIN` sent as
raw SQL is out of scope. The tests in `db_cancelled_tx_release.rs` and the
`sqlite_*` release tests in `db.rs` check the runtime.

## Billing plan gate

`billing_gate.rs` models the plan gate selection in
`crates/autumn-billing/src/gate.rs` (issue #3114). Verify it with:

```sh
verus verification/billing_gate.rs
```

The spec proves the selection contract:

- When no entitled view satisfies the rule, the gate denies.
- When at least one view satisfies the rule, the gate selects a view.
- The selected view satisfies the rule and comes first in gate order. Gate
  order is the latest `last_event_at` first, then the lowest `id`.

The model does not include plan lookup, status rules or the grace period.
The integration test `gate_matches_the_any_row_oracle_for_every_pair_of_rows`
covers those parts with the default config. The test
`require_breaks_an_event_time_tie_by_row_id` covers the tie on `id`.

## Deploy bake verdict

`bake_verdict.rs` models `judge` in `crates/autumn-cli/src/deploy/bake.rs`
(issue #3069, ADR 0017). Verify it with:

```sh
verus verification/bake_verdict.rs
```

It proves five rules:

- Thin traffic never rolls back.
- A restart always rolls back.
- Fewer than `min_errors` new 5xx never give an error breach.
- More errors cannot change an error breach to a pass.
- A pass means that no limit is exceeded.

Verus checks the executable `judge` in the file against the spec, with the
same `u128` arithmetic as the runtime. The runtime `judge` is separate code.
The property test `judge_matches_the_verus_model` checks it against a Rust
copy of `spec_judge`.

## Admission partitions

`admission_partitions.rs` models the criticality thresholds in
`crates/autumn-web/src/admission.rs` and the admission check in
`crates/autumn-web/src/middleware/load_shed.rs` (issue #3068, ADR 0016). Verify it with:

```sh
verus verification/admission_partitions.rs
```

It proves that the thresholds are nested (`sheddable <= default <= critical =
limit`). Thus, if the server rejects a higher class, it also rejects every
lower class, and no class is admitted at or above the limit. It also proves
that the `u128` threshold product cannot overflow, and that the AIMD update
keeps the limit in `min..=max`. The AIMD model rounds the back-off up; the
runtime rounds it down. The clamp makes the property true for both. The model
does not include the floating-point algorithms. Unit tests and sim tests
examine them.

## Circuit breaker half-open accounting

`circuit_breaker.rs` models `CircuitBreakerInner` in
`crates/autumn-web/src/circuit_breaker.rs`. Each step is one critical section of the
runtime. It proves:

- Every step keeps the invariant: in the half-open state, the successful
  trials plus the running trials never exceed `half_open_trial_count`.
- A fresh half-open breaker admits a trial. This needs at least one trial.
  With 0 trials, the breaker refuses every call for ever, and the proof
  `zero_trials_strand_the_breaker` shows it. That found a real bug: a policy
  built in code skipped the clamp to 1. `CircuitBreakerPolicy::clamped` now
  applies it.
- A call from an older generation changes nothing, and the generation never
  goes back.

## Retry budget

`retry_budget.rs` models the token bucket in `crates/autumn-web/src/retry_budget.rs`
(issue #3058). It proves that a step never passes the capacity, that a
release undoes its acquire, and that a full bucket grants exactly
`capacity / cost` retries. Shuttle and loom check the compare-exchange loop
around each step (see below).

## Tenant bulkhead

`bulkhead.rs` models `TenantBulkhead` in `crates/autumn-web/src/bulkhead.rs`. It proves
that no tenant passes its cap, that tenants are isolated, and that a permit
that comes back leaves the map exactly as it was. Thus the map cannot leak
entries for tenant ids from requests.

## Backoff and jitter

`backoff.rs` models `ceiling_ms` and `full_jitter_ms` in
`crates/autumn-web/src/backoff.rs` (issue #3054), and the equal jitter of the outbox
relay. Its `ceiling_ms` uses the runtime's shift and saturating multiply, and
Verus proves that it equals `min(cap, base * 2^retry)`. It also proves that
the ceiling never decreases, and that no jitter overflows.

## Radio choice ids

`radio_choice_id.rs` models `selector_safe` in `crates/autumn-web/src/a11y.rs`
(issue #2666). Verify it with:

```sh
verus verification/radio_choice_id.rs
```

It proves that the first part of a choice id starts with a letter or `_`, so
`#id` is a valid CSS selector. It also proves that two different parts never
give the same result, so the rule adds no collision of its own. It does not
prove that the joined id is unique. These tests check that:
`no_two_groups_share_a_choice_id` (exhaustive) and
`groups_never_share_a_choice_id` (property test). The proptests
`every_choice_id_is_a_css_identifier`, `the_selector_safe_rule_is_injective`
and `an_escaped_part_never_meets_its_underscored_twin` check the runtime
against the same rules.

## JSON-LD script escaping

`json_ld_escape.rs` models `escape_script_json` in `crates/autumn-web/src/json_ld.rs`,
which writes schema.org JSON-LD into a `<script>` element. Verify it with:

```sh
verus verification/json_ld_escape.rs
```

It proves that the output has no `<`, `>` or `&` byte for any input, so
`</script` and `<!--` cannot occur in it, and that every other byte passes
through. The proptest `escaped_output_has_no_markup_bytes_and_round_trips`
checks the runtime on any string, and that the escaped JSON parses back to the
same value.

## Kani proofs

Kani checks the shipped functions, not a model of them. The harnesses are in
`#[cfg(kani)] mod kani_proofs` blocks next to the code:

| File | Proves |
| --- | --- |
| `crates/autumn-web/src/backoff.rs` | The ceiling is capped, exact and monotonic. Every jitter draw is in `[0, ceiling]`. A `Retry-After` wait is in its window. |
| `crates/autumn-web/src/admission.rs` | The `u128` scale is the exact floor for every `usize` limit, so with `scaled_is_monotone` above the thresholds are nested for every limit. No threshold is above the limit, and a positive share never sheds at idle. An AIMD step stays in bounds. The `f64` clamp maps NaN and both infinities into bounds. |
| `crates/autumn-web/src/range.rs` | A satisfiable range is inside the body, for every short spec and every size. The slicer never panics. |
| `crates/autumn-web/src/outbox.rs` | The relay retry delay is in `[ceiling / 2, ceiling]` and never overflows. |
| `crates/autumn-web/src/custom_domain.rs` | The certificate backoff is capped, monotonic, and starts at the base. |
| `crates/autumn-web/src/time_math.rs` | `saturating_time_delta_secs` never panics, and is exact when the count fits. |

Run them with:

```sh
cargo install --locked kani-verifier --version 0.68.0
cargo kani setup
cargo kani -p autumn-web --lib
```

`.github/workflows/kani.yml` runs them when a file with a harness changes, and
each Monday. It is not a required check yet. The workflow names each file that
holds a harness. `resilience_hygiene.rs` fails when a harness is in a file that
it does not name.

## loom and Shuttle over the real code

`crates/autumn-web/src/sync_shim.rs` gives the retry budget, the tenant bulkhead, the
circuit breaker and the adaptive limiter their locks and atomics. In a normal
build they are `std::sync`. Under `--cfg loom_models` they are loom's, and
under `--cfg shuttle_models` they are Shuttle's. Thus the `real_code` models
in `crates/autumn-web/tests/loom_models.rs` and every test in
`crates/autumn-web/tests/shuttle_models.rs` run the shipped code:

```sh
RUSTFLAGS="--cfg loom_models" LOOM_MAX_PREEMPTIONS=3 \
  cargo test -p autumn-web --release --test loom_models
RUSTFLAGS="--cfg shuttle_models" \
  cargo test -p autumn-web --release --test shuttle_models
```

loom checks every interleaving of two or three threads. Shuttle samples random
and PCT schedules, so it checks more threads and async tasks that hold a lock
or a permit across an `.await`. Its test `shuttle_finds_a_seeded_lost_update`
must find a lost update in a racy counter. If it does not, the scheduler is
not interleaving and the other tests prove nothing.

A module can use the shim only when it creates every lock and atomic at run
time. A `static` is created outside the checker, and loom and Shuttle types
panic there.

## Protocol models

`models/` is the `autumn-protocol-models` crate (issue #3071). It holds
[Stateright](https://www.stateright.rs) models of three protocols:

| Model | Production code | Properties |
| --- | --- | --- |
| `job_claim` | `crates/autumn-web/src/job/` (`docs/adr/0016-durable-job-claim-lease.md`) | A stale holder's settle is rejected. At most one execution runs at a time. |
| `tick_election` | `crates/autumn-web/src/scheduler.rs`, `execute_cron_task` (#3052) | Each tick runs at most once. |
| `lease_lock` | `crates/autumn-web/src/lock/lease.rs` (`docs/adr/0015-fencing-lease-lock.md`) | A stale holder's write is rejected. Tokens are unique per grant. At most one holder trusts its lease. |

The Verus specs above prove one step at a time. The models check every
interleaving of workers, replicas, late messages and clock steps, within small
bounds. Run them with:

```sh
cargo test -p autumn-protocol-models
```

Each model has a `Variant`. `Correct` must hold every `always` property and
reach every `sometimes` property. Each seeded bug (for example
`SettleWithoutOwnerFence`) must give a counterexample. If a seeded bug gives
no counterexample, its test fails.

The tick model found a bug: a cron task that waited in the cost gate past its
window could claim a pruned tick and run it twice. `execute_cron_task` now
checks the window after the wait. The seeded bug `NoLatenessCheck` keeps that
path.

When a protocol changes, change its model in the same PR. `cargo test
--workspace` runs the models. The `Protocol models` job in `ci.yml` also runs
them.

## TLA+ specs

`tla/` holds TLA+ specs, checked with TLC (`docs/adr/0020-tla-plus-protocol-specs.md`).
Three are second encodings of the Stateright models, written from the SQL
again. A modelling error in one encoding then shows up as a disagreement. The
fourth checks the fleet slot ownership over every interleaving:

| Spec | Production code | Properties |
| --- | --- | --- |
| `JobClaim` | `crates/autumn-web/src/job/` | A stale holder's settle is rejected. At most one execution runs at a time. |
| `TickElection` | `crates/autumn-web/src/scheduler.rs` | Each tick runs at most once. |
| `LeaseLock` | `crates/autumn-web/src/lock/lease.rs` | A stale write is rejected. Tokens are unique. At most one holder trusts its lease. |
| `FleetSlotOwnership` | `crates/autumn-web/src/db/fleet_ownership.rs`, `crates/autumn-web/src/replication/engine.rs`, `restore.rs` | At most one host serves. A serving host's epoch is current. Epochs are unique. A restore takes the newest epoch. The current owner is never fenced. |

The Verus spec `fleet_slot_ownership.rs` proves each table decision. The TLA+
spec adds what one step cannot show: host 2's clock runs ahead of host 1's, a
host serves on its local lease, and a replicator lists the epoch markers and
writes its generation in two steps. The witness `StaleGenerationLandsLate`
shows that an old replicator does write a generation after a newer marker
landed. The seeded bug `RestoreByTime` then restores it. So the (epoch, time)
order of `restore::plan` is required, not a tie-break.

`tla/checks.txt` lists every check. Each spec has a `Variant` constant, as in
the Stateright models: `Correct` must hold every invariant (`holds`) and reach
every witness (`reaches`), and each seeded bug must give a counterexample
(`violates`). Run them with:

```sh
curl -fsSLO https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar
TLA2TOOLS_JAR=$PWD/tla2tools.jar scripts/verify-tla.sh
TLA2TOOLS_JAR=$PWD/tla2tools.jar scripts/verify-tla.sh FleetSlotOwnership  # one spec
```

`.github/workflows/tla.yml` runs `scripts/verify-tla.sh` on a change to
`verification/tla/`, and each Monday. It pins the TLC release and its
SHA-256. It is not a required check yet. `cargo test -p
autumn-protocol-models` runs `tests/tla_checks.rs`, with no Java: it fails
when a Stateright seeded bug has no line in `checks.txt`, or when a spec has
no correct or seeded check. When a protocol changes, change its Stateright
model and its TLA+ spec in the same PR.

## Form decode retry

`form_decode.rs` models one step of the retry loop in
`decode_pairs_dropping_blank_optional_fields` (`crates/autumn-web/src/form/decode.rs`, issue
#3394, ADR 0022). Verify it with:

```sh
verus verification/form_decode.rs
```

It proves these properties:

- A repeated key on a single-value field always stops the loop (a 422). The
  loop never removes one copy and accepts the other.
- A field retry removes exactly one pair, and that pair is blank. The other
  pairs stay in order.
- A sequence retry removes the blank pairs of one key. Every other pair stays.
- Each retry makes the input shorter, so the loop stops.

The unit tests and the proptest in `form/tests.rs` check the runtime index choice.

## Fleet lake

`fleet_lake.rs` models the fleet lake (`crates/autumn-web/src/db/fleet_lake.rs`, issue
#3236, ADR 0032). Verify it with:

```sh
verus verification/fleet_lake.rs
```

It proves these properties:

- A tombstone row, or a marker that covers the generation, keeps a tenant
  out of the lake. A tenant with no replica stays out too.
- When the replicas are caught up, the lake row count equals the row count
  of the live databases on the volume. This is the AC test.
- The total does not depend on the order in which tenants are loaded.
- A file in a fresh scratch directory is never under the fleet root when the
  scratch parent is not under it.
- A `LakeSink` that keeps its lake between loads holds the same rows as a
  new lake, when it holds the right rows for each state and no member
  fails. The model assumes that core asks `has` only for an included
  member, and that the sink drops each member it did not get. Then a
  deleted member adds no rows.
- A replica has two formats: `snapshot.json` (WAL) and `manifest.json`
  (generations). The lake takes the newest generation of each format. The
  newer of the two is not older than any generation of either format.
- A member with a manifest is never `Unreplicated`. A target before every
  generation gives `AbsentAtTarget`. A sink that cannot read manifests
  fails a generations member. A sink that can gets it. A WAL member is read
  as before.

It does not model the restore, the schema union or the query. Tests cover
them.

## Role presets

`role_presets.rs` models `RolePreset::capabilities` and the capability
checks of `RolePreset::validate` in `crates/autumn-web/src/config.rs` (issue #3543, ADR
0035). It does not model the name, `pin` and `workers` checks.
Verify it with:

```sh
verus verification/role_presets.rs
```

It proves that a preset never runs a capability that its base does not run,
that the base decides `serves_http`, that a preset with no overrides is its
base, and that a valid preset gets each override it sets. The exhaustive
test `preset_capabilities_match_the_model` in `crates/autumn-web/src/config.rs` checks
the runtime against the same rules.


## Route groups

`route_groups.rs` models the `mount` rules of `RolePreset` and `Role`, the
route filter and the fleet drift check (issue #3544, ADR 0036). A group is an
integer. Verify it with:

```sh
verus verification/route_groups.rs
```

It proves that a role without `mount` mounts every group, that a role with no
HTTP mounts no group, that a valid `mount` list is exact, that a framework
route is served on every HTTP role, and that a group another fleet role mounts
is not drift. The test `mount_matches_the_model` in `crates/autumn-web/src/config.rs`
checks the runtime against the same rules.

## Role manifests

`role_manifests.rs` models the role set of `autumn release init` and the
`[[deploy.groups]]` checks (issue #3547, ADR 0043). A role name is an
integer. Verify it with:

```sh
verus verification/role_manifests.rs
```

It proves that each role in the default set is declared and has a unique
name, that every role gets a workload and only an HTTP role gets a Service,
that a fleet host never gets two roles, and that a fleet that passes
preflight on a local jobs backend runs only `combined`. The test
`manifest_roles_match_the_model` in `crates/autumn-cli/src/release_roles.rs` checks
the runtime against the same rules.

## Background tasks

`background_tasks.rs` models `background::place` in
`crates/autumn-web/src/background.rs`: whether a process starts a background task
(issue #3545, ADR 0039). The role facts are two booleans for the task
capability: the base runs it, and the role runs it. Verify it with:

```sh
verus verification/background_tasks.rs
```

It proves that a task with no explicit switch runs only where the base runs
its capability, that an explicit switch wins, that a task with no override
follows its capability, that a valid plugin override gets its value, and that
a task with queues runs only where the role runs job workers and its pin
admits one of the queues. The test
`place_matches_the_model` in `crates/autumn-web/src/background.rs` checks the runtime
against the same rules.

## Avro integer widths

`avro_integer_width.rs` models how `autumn contracts export --avro` maps a
Rust integer to an Avro `int` or `long`
(`crates/autumn-cli/src/contracts/avro/mod.rs`). It proves that the mapping never
narrows, gives the smallest type, and refuses only when no Avro integer holds
the range. Verify it with:

```sh
verus verification/avro_integer_width.rs
```

## Tenant resolution

`tenant_resolution.rs` models `extract_tenant_impl` in
`crates/autumn-web/src/tenancy.rs`. Verify it with:

```sh
verus verification/tenant_resolution.rs
```

It proves these rules:

- The header source with no `header_trust` selects no tenant.
- With `trusted_proxy`, a peer that is not trusted selects no tenant.
- Two or more header values select no tenant.
- A session that holds a tenant binds the request to that tenant.
- Thus a tenant-A user cannot select tenant B by header.

The model does not include the token check, the host parse or capsule replay.
The tests in `crates/autumn-web/tests/integration/tenancy_header_trust.rs` cover the
runtime.

## Fleet replication installer

`fleet_replication_install.rs` models `install_replication` in
`crates/autumn-web/src/fleet/replication.rs` and `DatabaseFleet::warn_if_unreplicated`
in `crates/autumn-web/src/db/fleet.rs`. Verify it with:

```sh
verus verification/fleet_replication_install.rs
```

It proves four rules. A fleet logs the unreplicated warning at most once.
Only ownership, no replica and an engine not in `Rebuild` mode cause it.
With `[replication]` on, an install connects the fleet or refuses. A source
holds one fleet of each name and one name per fleet root (issue #3826). The
tests in `crates/autumn-web/src/fleet/replication/` check the runtime.

## Fleet names

`fleet_names.rs` models `replica_base` and `qualify_tombstone_key` in
`crates/autumn-web/src/fleet_layout.rs` (issue #3826). Verify it with:

```sh
verus verification/fleet_names.rs
```

It proves that no replica key is under the prefixes of two fleets, the
default fleet or two named fleets, and that two fleets never write one
tombstone key. The tests in `crates/autumn-web/src/fleet_layout.rs` and
`crates/autumn-web/src/fleet/replication/` check the runtime.

## Fleet replica keys

`fleet_replica_key.rs` models `ReplicaKeyTemplate` in
`crates/autumn-web/src/fleet_layout/replica_key.rs` (issue #3831). Verify it
with:

```sh
verus verification/fleet_replica_key.rs
```

It proves four rules. Two ids never share a key. A key gives back at most
one id. One listing of the template prefix finds every key. Two fleets whose
listing prefixes do not start with one another never meet. The tests in
`crates/autumn-web/src/fleet_layout/replica_key.rs` check the runtime.

## Shared fleet ownership

`fleet_shared_ownership.rs` models the release votes of the fleets that
share one `FleetOwnership` (`ReleaseVotes` in
`crates/autumn-web/src/db/fleet_ownership.rs`, issue #3826). Verify it with:

```sh
verus verification/fleet_shared_ownership.rs
```

It proves that the ranges are released at most once, only after every fleet
voted ready, that one vote that is not ready keeps them for good, and that
one fleet alone keeps the old rule. The tests in
`crates/autumn-web/src/fleet/ownership/` check the runtime.

## Devtools protocol

Four models cover the pure core of the devtools protocol
(`crates/autumn-devtools-core`, ADR 0055). Verify them with:

```sh
verus verification/devtools_ring.rs
verus verification/devtools_redact.rs
verus verification/devtools_join.rs
verus verification/devtools_guard.rs
```

- `devtools_ring.rs` models `RingBuffer`. It proves I1: the buffer holds at
  most its capacity, each push gets the next number, and a full buffer drops
  only its oldest; the held numbers are one contiguous run. It proves I6: a
  client resuming after a cursor gets exactly the held numbers above it, and a
  gap exactly when a number above the cursor is no longer held.
- `devtools_redact.rs` models `redact_pairs`. It proves I3: same keys in the
  same order, every filtered value becomes `[FILTERED]`, every other value is
  unchanged, and redacting twice equals redacting once.
- `devtools_join.rs` models `Row::merge` and `RowTable::ingest`. It proves I4:
  rows of two keys never merge, merge is commutative on disjoint rows,
  associative and idempotent, and two facts from two sources commute.
- `devtools_guard.rs` models `guard::check`. It proves I5: the decision equals
  "local host and marker and allowed origin", the refusal names the first rule
  that failed, the suffix check decides `*.localhost` and `*.test`, and a
  rebinding name such as `localhost.evil.example` is not local.

The proptests in `autumn-devtools-core` (`i1_…` to `i7_…`) check the same
rules on the runtime code. The header parsing the guard depends on is covered
by its table tests.

## Multipart boundary search

`multipart_boundary_search.rs` models `find_bytes` in
`crates/autumn-web/src/security/multipart_scan.rs`. The CSRF and submit-token
guards find their form field with it. Verify it with:

```sh
verus verification/multipart_boundary_search.rs
```

It proves that the search gives the first match, and `None` only when there is
no match: the positions it jumps over are not matches.

## Bounded body read

`body_prefix.rs` models `collect_body_prefix` in
`crates/autumn-web/src/security/body_prefix.rs`. The CSRF, submit-token and
bot-protection layers use it. Verify it with:

```sh
verus verification/body_prefix.rs
```

It proves three rules. When the body is not larger than the limit, the read
returns all of it. When the body is larger, the prefix is the first `limit`
bytes, and the replay has the same bytes as the body and fails only when the
body fails. When the read fails before the limit, the result is an error. A
proptest in the same Rust module checks the runtime code.

## Destination listing

`destination_list.rs` models the prune rule of `FileDestination::list` in
`crates/autumn-web/src/replication/destination.rs` (issue #3918). Verify it
with:

```sh
verus verification/destination_list.rs
```

It proves that the walk goes into each directory that holds a key with the
prefix. So the walk lists the same keys as a full walk filtered by the
prefix. A proptest in
the same Rust module compares the two on the runtime code.
