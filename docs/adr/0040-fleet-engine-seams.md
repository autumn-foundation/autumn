# ADR 0040: Fleet Engine Seams

- Status: Accepted
- Date: 2026-11-05
- Deciders: Autumn maintainers
- Tags: fleet, plugins, sqlite, duckdb, rocksdb

## Context

[ADR 0019](0019-sqlite-database-fleet.md) made the SQLite fleet: one file per
tenant or per slot, opened on demand, owned by one host, and restored from
object storage. [ADR 0032](0032-fleet-lake-query.md) added the lake: a
cross-tenant query over the replicas. It rejected DuckDB as a core
dependency and deferred Parquet.

SQLite, DuckDB and RocksDB are different engines. They have one shape in
common: each is a very good engine for one host and one volume. The fleet is
the part that makes many of them act as one data tier. Most of it does not
depend on SQLite:

| Engine-agnostic today | SQLite-bound today |
|---|---|
| Slot hash and paths (`fleet_layout.rs`) | WAL frame shipping (`replication/engine.rs`) |
| `OwnershipTable`, `SlotOwnershipStore`, fencing epochs | Migrations through diesel `Sqlite` |
| 421 `NotOwner` routing and `CellRouter` | `VACUUM INTO` backups and the delete guard |
| Tombstone rules (`fleet_tombstones.rs`) | Identity and epoch rows inside each file |
| `FleetLifecycle` hooks and `ReplicaDestination` | The lake: `ATTACH` and one SQLite lake file |
| Sweeper scheduling | `Pool<RuntimeConnection>` in `FleetDatabase` |

All of `db/fleet*.rs` compiles only with `sqlite`, and `sqlite` excludes
Postgres. So a Postgres app cannot run any fleet. The DuckDB and RocksDB
plugins each open one database per app. Both list more than one database
as out of scope.

Other teams have hit the limits of single-node engines run per tenant. The
lessons that apply here:

- An engine sized before the query arrives runs out of memory. Many open
  instances on one host multiply that risk.
- A lake catalog kept in a shared SQL database becomes the bottleneck.
- A data engine behind a database wire protocol has a long tail of client
  problems.
- Patches carried in a fork of the engine cost more than they save.

## Options

1. **Core exposes seams. Plugins carry engines.** Core owns ownership,
   fencing, routing, tombstones, scheduling and the lake inclusion rule.
   Each engine, extractor and lake sink lives in its plugin.
2. **Engines in core behind features.** Add `duckdb` and `rocksdb` features
   to `autumn-web`.
3. **Each plugin builds its own fleet.** Core changes nothing.

## Decision

Option 1. **Core exposes only the seams.** An implementation of a seam for a
new engine goes in that engine's plugin, never in `autumn-web`.

This is the rule [ADR 0030](0030-widget-plugin-seam.md) set for widgets:
one contract, one conformance gate, and the implementations in packs. Not
every app needs a data table, and not every app needs `FleetDuckDb`. An app
pays the compile time and the API surface only for what it installs.

- Option 2 adds two large C++ builds to core. Cargo unifies features, so one
  app that turns them on makes the whole workspace build them. Core would
  also carry patches for engines it does not own.
- Option 3 copies the ownership, fencing and tombstone code into each
  plugin. That code has Verus proofs and a TLA+ model. Copies of it would
  not.

The SQLite engine stays in core. It is the existing fleet, and the control
database uses the same code. It becomes the first implementation of the
seams, not a special case.

```mermaid
flowchart LR
    subgraph core["autumn-web: seams"]
        R["resolve: tenant → key → owner → open → lease"]
        O["SlotOwnershipStore + fence"]
        T["tombstones, sweeper, budget"]
        L["lake inclusion rule"]
        E(["FleetEngine"])
        S(["ShipMode"])
        K(["LakeSink"])
    end
    subgraph sqlite["autumn-web: SqliteEngine"]
        SQ["WAL shipping, SQLite lake"]
    end
    subgraph duck["autumn-plugin-duckdb"]
        FD["FleetDuckDb extractor"]
        DE["DuckDbEngine"]
        PQ["Parquet LakeSink"]
    end
    subgraph rocks["autumn-plugin-rocksdb"]
        FR["FleetRocksDb extractor"]
        RE["RocksDbEngine"]
    end
    SQ -.-> E
    DE -.-> E
    RE -.-> E
    PQ -.-> K
    FD --> R
    FR --> R
    R --> O
    E --> S
    S --> O
```

### The seams

Each seam is a trait or a function in `autumn-web`. The sketches show the
shape, not final names.

#### 1. `FleetEngine`

```rust
pub trait FleetEngine: Send + Sync + 'static {
    /// What a handler gets: a SQLite pool, a `DuckDb`, a `RocksDb`.
    type Handle: Clone + Send + Sync + 'static;

    /// Opens or creates the database at `path`. Stamps the key and epoch
    /// on a new database. Refuses a database that names another key
    /// (`Misplaced`) or a newer epoch (`NewerEpoch`).
    fn open(&self, key: &FleetDbKey, path: &Path, epoch: Option<FencingToken>)
        -> impl Future<Output = Result<Self::Handle, FleetError>> + Send;

    /// Closes the handle. New use fails. Runs on a blocking thread.
    fn close(&self, handle: &Self::Handle);

    /// Whether a user still holds part of the handle. Core does not evict
    /// a database in use, and waits for this after `close`.
    fn in_use(&self, handle: &Self::Handle) -> bool;

    /// Writes a consistent copy of the database at `path` into `dir`, as
    /// `dir/<file name of path>`.
    fn snapshot(&self, handle: &Self::Handle, path: &Path, dir: &Path)
        -> impl Future<Output = Result<Vec<PathBuf>, FleetError>> + Send;

    /// Deletes the database at `path`. Refuses when another process has it
    /// open. Runs on a blocking thread, under the path lock.
    fn remove(&self, key: &FleetDbKey, path: &Path) -> Result<bool, FleetError>;

    /// The memory the open database holds, for the fleet budget.
    fn resident_bytes(&self, handle: &Self::Handle) -> u64;

    /// How the database gets to object storage.
    fn ship_mode(&self) -> ShipMode;

    /// Files beside the database (a `-wal`). Default: none.
    fn sidecars(&self, path: &Path) -> Vec<PathBuf> { Vec::new() }

    /// Migrations applied since boot, for `FleetStats`. Default: 0.
    fn migrations_applied(&self) -> u64 { 0 }
}
```

- **Modes do not change.** A fleet of any engine is `mode = "tenant"` (one
  database per tenant) or `mode = "slot"` (one database per slot), as in
  ADR 0019. The app picks the mode. An engine adds no mode of its own.
  `{bucket}` stays a directory of 64 slots in the path template, so every
  engine gets the same one-directory cell handoff.
- `DatabaseFleet` becomes `DatabaseFleet<E: FleetEngine>`.
  `DatabaseFleet<SqliteEngine>` keeps the current API. With `sqlite`, a
  default type parameter keeps the name `DatabaseFleet` for existing apps.
- The opener, the path lock, single-flight opens, eviction and leases stay
  in core. They work on `E::Handle`.
- **Memory budget.** Core adds `max_resident_bytes`. Eviction counts
  `resident_bytes`, not only `max_open`. An engine with its own buffer pool
  cannot then push a host out of memory one tenant at a time.

##### Notes from the first implementation

Issue #3642 changed the sketch in these ways:

- `open` and `snapshot` are `async`. The `SQLite` open checks the key on
  the first pooled connection, which also sets WAL. A blocking check on its
  own connection would checkpoint at close, before the replicator starts.
  A blocking engine runs its work with `spawn_blocking`.
- The errors are `FleetError`. A new variant, `NewerEpoch` (`421`), is the
  epoch refusal. A separate `EngineError` would only map back to it.
- `in_use`, `remove`, `exists`, `sidecars` and `migrations_applied` were
  added. Core needs them for eviction, drains and deletes. `exists` keeps
  the `SQLite` rule that a database is a file.
- The memory budget keeps one database open, and closes only a database
  that holds memory.
- An open checks and writes the epoch stamp in one transaction.
- `ShipMode` has `Continuous` and `Rebuild`. Step 3 adds `Generations`.
  `Log` came later (see "Notes on log shipping"). The enum is
  `#[non_exhaustive]`.
- The name `DatabaseFleet` stays through a default type parameter, not a
  type alias. An alias cannot have the name of the generic type in the same
  module. With `sqlite`, `DatabaseFleet` is `DatabaseFleet<SqliteEngine>`.
- The SQL stores of the control database (`SqlSlotOwnership`,
  `FleetTombstones`) keep `cfg(feature = "sqlite")`. Their statements are
  `SQLite`. The rules, the store trait and `FleetOwnership` moved to `db`.
  Step 2 adds the Postgres store.
- WAL shipping, the lake and the sweeper stay with `SqliteEngine`. They work
  inside `SQLite` files. The core reaches replication through a small set of
  replica steps, which do nothing without `sqlite`.

#### 2. Resolution for extractors

Core gives one function that does the request path. A plugin writes its own
extractor on top of it.

```rust
pub async fn resolve<E: FleetEngine>(
    parts: &http::request::Parts,
    state: &AppState,
) -> Result<FleetLease<E>, FleetError>;
```

It runs `resolve_shard_key`, then `key_for_shard_key`, then the owner check
(421 when this host does not own the slot), then `open`. It returns the
handle with a `ShardLease`. Core gives no generic extractor type. Each engine
has its own error mapping and its own name, so the plugin owns its
extractor:

```rust
// In autumn-plugin-duckdb, not in core.
pub struct FleetDuckDb(FleetLease<DuckDbEngine>);

impl FromRequestParts<AppState> for FleetDuckDb {
    type Rejection = AutumnError;
    async fn from_request_parts(parts: &mut Parts, state: &AppState)
        -> Result<Self, AutumnError> {
        autumn_web::fleet::resolve::<DuckDbEngine>(parts, state)
            .await
            .map(Self)
            .map_err(DuckDbError::from_fleet)
    }
}
```

So another database that wants a fleet writes a `FleetEngine` and one
extractor. Jobs and tasks use `resolve_key::<E>(state, key)`, the same path
without the request.

#### 3. Sidecar engines through `FleetLifecycle`

An engine can follow another fleet's keys instead of running its own fleet.
A DuckDB file next to each tenant's SQLite file is the main case. The plugin
installs a `FleetLifecycle`, opens its file in `on_open`, and drops it in
`release` and `on_delete`. The sidecar has the same key, so it has the same
slot and the same owner.

Core adds these to the hook context:

- The epoch the database opened under.
- A `ReplicaDestination` scoped to `<key prefix>/<engine name>/`, so a
  sidecar can ship its own generations next to the primary's.

#### 4. `SlotOwnershipStore` at boot

`AppBuilder::fleet_ownership_store(store)` replaces the store. Boot now
picks `SqlSlotOwnership` on the SQLite control database whenever
`[database.fleet.ownership]` is set (`app.rs`, `start_fleet_ownership`).

The fleet core moves out of `cfg(feature = "sqlite")` to `cfg(feature =
"db")`. A Postgres app then keeps the ownership table in Postgres and runs a
DuckDB or RocksDB fleet. The Postgres store is part of core because Postgres
is part of core. It is a store, not an engine.

#### 5. `ShipMode`

```rust
pub enum ShipMode {
    /// The engine streams changes. SQLite WAL shipping.
    Continuous(Arc<dyn ContinuousShipper>),
    /// Core calls `snapshot` every `every` and ships the files that changed.
    Generations { every: Duration },
    /// No replica. The engine rebuilds the database from its source.
    Rebuild,
}
```

- Core owns the generation markers, the `epoch-<n>` marker, the tombstone
  markers and restores. An engine never writes a key in the replica
  namespace directly. It gives files to core.
- **Core checks the fence before each `put`.** No engine can skip the check,
  so `fenced_replicator_stops` holds for every engine, not only SQLite.
- `Generations` ships only files whose content hash is not in the last
  generation. RocksDB SST files never change after they are written, so a
  RocksDB checkpoint ships only new SSTs. An engine that writes one file,
  such as DuckDB, ships the whole file.
- RPO for `Generations` is `every`. `Rebuild` has no RPO: the data is
  derived. Health reports both.

##### Notes from step 3

Step 3 changed this section in these ways:

- `ContinuousShipper` is sealed. Core has one continuous shipper, `SQLite`
  WAL shipping, and drives it. A plugin engine uses `Generations`, or `Log`
  for continuous replication of its own log.
- `install_replication` is on `DatabaseFleet<E>`. The ship mode decides
  what it starts. `Rebuild` starts nothing, and the tombstones still apply.
- The fence is `ShipFence` in `replication/fence.rs`. Before each `put` it
  reads `<key prefix>/epochs/`: one list for each put. It also refuses a
  newer epoch this host saw, and a retired database. The WAL replicators,
  the generation shipper and the sidecar scopes write through it. A newer
  marker drops this host's range.
- A generation is `generations/<id>/files/<sha256>` for each new file, and
  `generations/<id>/manifest.json`, written last. The manifest names the
  generation that holds each file. A snapshot with no change ships nothing.
  A prune keeps the two newest generations and each holder they name.
- The ids, the epoch markers and the restore order are the ones of WAL
  shipping. So `purge_replica`, the tombstone markers and the epoch check
  at an open also work on generations. They did not change.
- New `FleetEngine` methods with defaults: `epoch_stamp` (for the
  fail-back check of an open) and `rebuild` (for `Rebuild`). In
  `Generations`, a stamp of `None` counts as 0. A rebuild replaces a
  database on disk. It never brings back a deleted one.
- A new owner writes its epoch marker when it opens the database. The last
  generation of a close ships in `on_close`, after every use ended. A
  retired database ships nothing, and its close waits for an upload in
  flight. Each ship runs in an owned task, one at a time per database.
- New `DatabaseFleet` methods: `ship_now` and `restore_latest`, for every
  mode. `FleetStats` has `ship_mode` and `rpo_secs`. New errors:
  `FleetError::Fenced` (`421`) and `DestinationError::Fenced`.
- `verification/fleet_generations.rs` models the fence for each mode, the
  unchanged files, the prune and the restore. `fleet_slot_ownership.rs`
  has the ship step `may_put`.

##### Notes after step 3

- A close-time generation can fail to ship (a failed put, or a passed
  shutdown cutoff). Then `FleetReplication` keeps its key, path and epoch.
  A close after a lapse of the lease keeps it too. The replication loop
  and the shutdown flush try the ship again. A retry skips a key that is
  open or draining. The next pass tries it again. During the snapshot of
  a retry, opens, deletes and restores wait. A ship that works drops the
  record. A newer epoch drops it. A delete or a restore
  (`FleetLifecycle::release`) stops it, and drops it when the files are
  gone or replaced. A failed one keeps it. Then nothing ships for it. A
  lapsed lease with no newer epoch keeps it. `DatabaseFleet::release_ownership` counts
  it as unshipped, so the ranges lapse. `verification/fleet_generations.rs`
  models the record and `may_release`.
- Core installed replication at boot only for the fleet of
  `[database.fleet]`. A fleet from `DatabaseFleet::with_engine` had a
  replica only when its plugin built one. Now core keeps what
  `[replication]` built in the app state, and
  `autumn_web::fleet::install_replication` connects any fleet to it. Core
  calls it for the `SQLite` fleet too. One replica root holds one fleet.
  A fleet with ownership and no replica logs one warning, at boot or at its
  first open. `verification/fleet_replication_install.rs` models the
  installer and the warning.

##### Notes on log shipping

`ContinuousShipper` stays sealed: it streams SQLite WAL frames, and core
drives it. A plugin engine gets continuous replication through a new mode,
`ShipMode::Log { every, base_every }`, built on the generation layout:

- A base is a generation. Its manifest records the log position its files
  hold (`log`). Core ships one at the first ship of each open, every
  `base_every`, and when the engine reports a gap in its log
  (`LogRead::Gap`).
- Between bases, core calls `read_log(from)` every `every` and ships what
  is new as one object, `generations/<id>/log/<from>-<through>-<ms>-<sha256>`,
  through the fence. Then it calls `log_shipped(through)`, so the engine may
  drop its log. No change ships nothing.
- A restore takes the newest base (the same epoch and time order), then the
  records that follow its position without a gap and at or before the
  target, checks each hash, and calls `replay_log` on the staged copy before
  it publishes it. Of two records at one position, the longer one wins.
- The prune, the tombstones, the epoch markers and `purge_replica` need no
  change: records sit under their base's prefix.
- The close ships the last record. A failed close is kept as unshipped
  work, and its retry ships a whole base.
- The lake gives a base's records to the sink (`LakeMember::log`). Core has
  no engine there, so a sink for the engine replays them.
- `plugin_conformance::fleet` adds `fleet-log-replay`.
  `verification/fleet_generations.rs` proves that the restore walk gives a
  contiguous chain and that a replay of it holds exactly the log through its
  end.

The engine methods (`log_base`, `read_log`, `log_shipped`, `replay_log`)
have defaults that refuse with `NotReplicated`, so engines in other modes
do not change.

#### 6. `LakeSink`

Core keeps the inclusion rule: tombstones, markers, `as_of`, and one listing
of the replica root. The proofs in `verification/fleet_lake.rs` are about
this rule. A sink gets the included members and builds the lake.

```rust
pub trait LakeSink: Send + Sync + 'static {
    type Lake;
    /// One included member: its key, generation and restored files.
    fn add(&mut self, member: LakeMember<'_>) -> Result<(), LakeError>;
    fn finish(self) -> Result<Self::Lake, LakeError>;
    /// Skips a member whose generation the sink already holds.
    fn has(&self, key: &FleetDbKey, generation: &Generation) -> bool { false }
}
```

- The SQLite lake from ADR 0032 becomes the first `LakeSink`. Its behaviour
  does not change.
- `has` lets a sink keep a lake between loads and add only changed tenants.
  Each load now restores every tenant.
- A sink that adds a `_autumn_tenant` column can take slot fleets. The
  SQLite lake still refuses them.
- **The catalog stays in files.** A sink keeps its state in a manifest per
  generation under its own prefix. Core never adds a lake catalog table to
  the control database.

##### Notes from step 4

Step 4 changed this section in these ways:

- The trait is `LakeSink: Send + 'static`, not `Sync`, and `type Lake`
  is `Send + 'static`. The `SQLite` sink holds one connection, and core
  calls the sink on one thread.
- `Generation` is `LakeGeneration`: the generation id, the last WAL segment
  and the effective time. In WAL shipping a generation grows. The id alone
  does not show a new commit.
- The trait has a new method, `keep(key, generation)`. Core calls it when
  `has` is `true`. A sink that keeps its lake drops, at `finish`, each
  member that it got from neither `add` nor `keep`. So a deleted tenant
  leaves the lake.
- Core calls `has` and `keep` for all members first. Then it restores the
  other members and calls `add`.
- A sink sets `TAKES_SLOTS = true` to get slot databases. The default is
  `false`.
- Core checks the identity row of each restored file before `add`. So
  each sink gets this check. (The notes on generations replicas change
  this.)
- `FleetLake::load(sink)` runs any sink. `materialize()` runs the `SQLite`
  sink. `verification/fleet_lake.rs` proves that a load that skips held
  members gives the same rows as a load that restores all of them, when
  the sink holds the right rows for each state.

##### Notes on generations replicas

The first lake input read only WAL replicas. It skipped each member of a
`Generations` fleet as `Unreplicated`, with no error. These rules replace
that:

- A `manifest.json` commits a generation, as `snapshot.json` does. Core
  takes the newest generation of each format at or before `as_of`. Then
  it takes the newer one, by epoch and then by time. A manifest wins a
  tie.
- Core restores a generations member as `fleet::generations` does at open:
  it checks the manifest, downloads each file and checks its hash. The
  entry keeps the file name that it had on the volume.
- `LakeMember::format` gives the format (`LakeFormat::Wal` or
  `LakeFormat::Generations`). Core checks the identity row of a WAL member.
  It calls `LakeSink::check_identity` for a generations member. The
  default refuses the member with `LakeError::Ingest`, so a sink that
  cannot read the engine (the `SQLite` sink, for example) fails the member
  with a reason. It does not skip it as `Unreplicated`.
- `has` and `keep` get the manifest's generation id, no WAL position, and
  the generation time.
- A manifest of another layout version is a `LakeError::Restore`.
- A prune can remove a planned generation before its download. Core then
  plans the member again from a new listing, once.
- `verification/fleet_lake.rs` part 4 proves the format choice and that a
  manifest is never `Unreplicated`.

#### 7. Conformance kit

`plugin_conformance::fleet` runs one suite against any `FleetEngine`. It
sits next to `plugin_conformance::widgets`, the gate for widget packs. It
checks:

- identity and epoch refusals,
- open after close,
- snapshot then restore round trip,
- a fenced ship refused,
- a delete followed by a refused restore,
- eviction under the memory budget.

Each plugin runs the kit in its own CI. The proofs cover core. The kit
covers the engine side of the contract.

An engine crate gives a `FleetFixture`: its fleet, a write and a read
through a handle, and an optional restore. A fixture with no restore skips
the restore check. Step 3 adds `fleet-fenced-ship`,
`fleet-unchanged-files` and `fleet-epoch-stamp`. The first two need a
fixture that installs replication. `fleet-unchanged-files` runs only in
`Generations` mode.

##### Notes from step 2

Step 2 changed sections 2 to 4 in these ways:

- `resolve` takes `&mut Parts`, because the tenant extraction needs it.
  It finds the fleet in the app state (`DatabaseFleet<E>`). With `sqlite`,
  it also finds the fleet of `[database.fleet]`. New errors:
  `NoRoutingKey` (`400`) and `NoFleet` (`503`).
- `FleetLease<E>` holds the `FleetDatabase<E>`. That is the lease. It
  dereferences to the engine handle.
- The hook signatures do not change. `FleetDatabase::epoch` already gave
  `on_open` and `on_close` the epoch. `FleetDatabase::sidecar_replica`
  gives the scoped destination. The names `generations`, `epochs` and
  `tombstone` are reserved. The scope refuses writes after a close or a
  fence. A purge dates sidecar objects by `generations/<id>/` in the scope.
  The fence check before each `put` across hosts comes with step 3. `verification/fleet_sidecar_scope.rs` proves
  that a sidecar key stays out of the primary's names and other tenants.
- `SlotOwnershipStore::ensure_schema` has a default, so boot can prepare
  any store. `PgSlotOwnership` (feature `postgres`) takes an `EXCLUSIVE`
  lock on the table in each transaction.
- Boot still runs ownership only for the `SQLite` fleet. A plugin fleet gets
  the store from `fleet::ownership_store` and starts ownership itself.

### What does not go in core

| Item | Home |
|---|---|
| `DuckDbEngine`, `FleetDuckDb`, DuckDB sidecar | `autumn-plugin-duckdb` |
| Parquet `LakeSink` and DuckDB lake queries | `autumn-plugin-duckdb` |
| `RocksDbEngine`, `FleetRocksDb` | `autumn-plugin-rocksdb` |
| Incremental SST shipping logic | `autumn-plugin-rocksdb` |
| Any database wire protocol | Nowhere. Handlers use the extractor. |

Notes for the plugins. These are not part of this decision:

- **DuckDB per tenant** works best as a sidecar with `ShipMode::Rebuild`. It
  holds analytics derived from the tenant's SQLite data. Keep `threads` low
  and let the memory budget evict.
- **RocksDB** shares one block cache and one `WriteBufferManager` across
  its open databases. The epoch goes in a reserved `autumn_fleet` column
  family.
- **The DuckDB lake sink** writes Parquet partitioned by tenant and date. It
  should not use DuckLake. The core inclusion rule and file manifests are
  the catalog.

## Consequences

- Core gets no new heavy dependency. Plugins pin their engines.
- The fleet core is behind `db`, not `sqlite`. A Postgres app can run a
  fleet.
- `DatabaseFleet` gets a type parameter. A `sqlite`-gated alias keeps
  existing app code the same. Code that names fleet internals may need
  changes. The migration guide records them.
- Plugins move to the first `autumn-web` release with the seams. Both now
  pin `>=0.9, <0.10`.
- A Postgres `SlotOwnershipStore` issues new statements. Each needs a Ledger
  profile.
- The proofs stay on core types. `fenced_replicator_stops` and the tombstone
  proofs now cover every engine, because core does the ship and the restore.

### Order of work

1. Move the fleet core out of `cfg(sqlite)` behind `FleetEngine`.
   `SqliteEngine` keeps today's behaviour. Add the conformance kit.
   Done in issue #3642.
2. Add `resolve`, `resolve_key`, the hook context and
   `fleet_ownership_store`. Then the DuckDB plugin adds `FleetDuckDb` as a
   sidecar.
3. Add `ShipMode::Generations` and `Rebuild`. Then the RocksDB plugin adds
   its engine. The core part is done.
4. Add `LakeSink` and port the SQLite lake to it. Then the DuckDB plugin adds
   the Parquet sink.

### Notes from issue #3826: more than one fleet

An app could run only one fleet. Every place a fleet shares with another
was keyed by the tenant or the slot alone: the replica keys, the tombstone
rows, the ownership rows and the health names. So the second
`install_replication` refused with `RootInUse`, and the rest would have
collided. Issue #3826 changed this:

- **A fleet has a name.** `FleetName` (`fleet_layout`), set with
  `DatabaseFleet::named`. The fleet with no name is the default fleet. It
  keeps every key it had, so an app with one fleet sees no change.
- **Replica keys.** A named fleet ships under `<root>/fleets/<name>/fleet/`.
  The source refuses a second fleet of one name (`RootInUse`) and two
  fleets on one fleet root (`FleetRootShared`).
  `verification/fleet_names.rs` proves that the prefixes of two fleets never
  meet, and `fleet_replication_install.rs` the install rule.
- **Tombstones.** The rows get a `fleet` column, and the key of a named
  fleet is `<name>/<key name>`. A store reads and lists only its own rows.
  An old table gets the column at first use. `fleet_names.rs` proves that
  two fleets never write one key.
- **Ownership.** All fleets of an app share one `FleetOwnership`
  (`fleet::join_ownership`). A slot has one owner and one epoch for every
  engine, so a tenant's databases move together and the fence matches. At
  shutdown each fleet votes once in `release_ownership`. The last vote
  releases, and only when every vote was ready; a ready vote holds its
  exclusive volume lock until the release ends. Concurrent refreshes from
  the loops of the fleets run one at a time.
  `verification/fleet_shared_ownership.rs` proves the vote. Ownership
  rows with a fleet column, for fleets that move apart, are not in scope.
- **Lookup.** `insert_fleet`, `fleet_named`, `resolve_named` and
  `resolve_key_named` tell two fleets of one engine apart.
- **Health.** `replication:fleet:<name>` for a named fleet.
  `fleet:ownership` stays one indicator: there is one ownership.

## Open questions

- Should `SqliteEngine` leave core later, as a plugin like the others? The
  control database needs some SQLite code in core either way. WAL shipping
  and the SQLite lake sink are the main candidates to move.
- Can one fleet hold two engines for one key, or is that always a sidecar?
  This ADR allows only the sidecar. Issue #3826 lets two fleets of two
  engines run side by side instead: each has its own keys, budget and
  replica, and they share the owner of each slot.
- Does the memory budget belong to each fleet or to the process? It is
  still per fleet. Two fleets on one host share its memory: size their
  budgets together. A process-wide budget is not built yet.
