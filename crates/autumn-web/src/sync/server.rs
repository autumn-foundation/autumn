//! Server side of the sync protocol: backends + mountable router.
//!
//! Mount on the remote Autumn app:
//!
//! ```rust,no_run
//! use std::sync::Arc;
//! use autumn_web::sync::{LwwResolver, PgSyncBackend, server};
//!
//! # async fn wire(database_url: String) {
//! let backend = PgSyncBackend::new(database_url);
//! backend.ensure_schema().expect("sync schema");
//! autumn_web::app()
//!     .nest("/sync", server::router(Arc::new(backend), Arc::new(LwwResolver)))
//!     .run()
//!     .await;
//! # }
//! ```

// autumn-determinism-gate: production code in this module must read time and
// mint identifiers through the framework's injected seams (ClockSource /
// Entropy), never `Instant::now()` / `Timestamp::now()` / `SystemTime::now()` /
// `Uuid::new_v4()` directly. See CONTRIBUTING.md "Determinism seam gate"
// (issue #1797). Justify exceptions with
// #[allow(clippy::disallowed_methods, reason = "…")] at the narrowest scope.
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]
// autumn-panic-gate: request-path module — production code path must be panic-free.
// See CONTRIBUTING.md "Request-path panic gate". Justify exceptions with
// #[allow(clippy::<lint>, reason = "…")] at the narrowest scope.
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented,
        clippy::indexing_slicing,
        clippy::string_slice,
        clippy::arithmetic_side_effects,
    )
)]

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{FromRequestParts, OptionalFromRequestParts, Query};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post};
#[cfg(feature = "postgres")]
use diesel::prelude::*;
#[cfg(feature = "postgres")]
use diesel::sql_query;
#[cfg(feature = "postgres")]
use diesel::sql_types::{Array, BigInt, Bool, Jsonb, Nullable, Text, Timestamptz};

use super::SyncError;
use super::protocol::{
    Change, ChangeOutcome, MAX_PULL_LIMIT, MAX_PUSH_CHANGES, Op, PullQuery, PullResponse,
    PushRequest, PushResponse, RemoteRow, Version,
};
use super::resolver::{ConflictResolver, Resolution};
#[cfg(feature = "postgres")]
use crate::db::SqlTimestamp;
use crate::time::Timestamp;

#[cfg(feature = "postgres")]
fn backend_err(err: impl std::fmt::Display) -> SyncError {
    SyncError::Backend(err.to_string())
}

/// The tenant/principal scope key partitioning synced data server-side.
///
/// Every synced row, tombstone, and push-dedup record belongs to exactly
/// one scope: pushes write into the scope derived from the request, pulls
/// return only that scope's rows, and the same `(collection, pk)` in two
/// scopes is two **distinct** rows. Without scoping, every authenticated
/// device would read and write one shared data set.
///
/// The scope is **never client-supplied** — the wire protocol
/// ([`PushRequest`], [`PullQuery`]) carries no scope field, so a client
/// cannot name another tenant's partition. It is derived server-side from
/// the authenticated request: authentication middleware inserts a
/// `SyncScope` request extension (e.g. built from the user id the bearer
/// token authenticated), and [`scoped_router`] reads it, **failing
/// closed** (`500`) when it is missing. [`router`] instead defaults
/// requests without the extension to the constant [`Self::GLOBAL`] scope —
/// the single-tenant/local deployment mode where all devices deliberately
/// share one data set.
///
/// ```rust,no_run
/// # async fn authenticate(_r: &axum::extract::Request) -> Result<String, axum::http::StatusCode> { unimplemented!() }
/// use autumn_web::sync::SyncScope;
///
/// async fn attach_sync_scope(
///     mut request: axum::extract::Request,
///     next: axum::middleware::Next,
/// ) -> Result<axum::response::Response, axum::http::StatusCode> {
///     let user_id = authenticate(&request).await?; // 401 on failure
///     request.extensions_mut().insert(SyncScope::new(user_id));
///     Ok(next.run(request).await)
/// }
/// ```
///
/// As an extractor (the [`CsrfToken`](crate::security::CsrfToken)
/// convention: extension-carried, fail-closed), `SyncScope` is also
/// available to the app's own handlers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SyncScope(String);

impl SyncScope {
    /// The constant scope [`router`] assigns when no auth middleware
    /// inserted a `SyncScope` extension: one shared, single-tenant data
    /// set.
    pub const GLOBAL: &'static str = "global";

    /// A scope keyed by `scope` — derive it from the **authenticated**
    /// principal (user id, tenant id), never from client-supplied request
    /// data.
    #[must_use]
    pub fn new(scope: impl Into<String>) -> Self {
        Self(scope.into())
    }

    /// The single-tenant [`Self::GLOBAL`] scope.
    #[must_use]
    pub fn global() -> Self {
        Self(Self::GLOBAL.to_owned())
    }

    /// The scope key string, as passed to [`SyncBackend`] methods.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for SyncScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl<S> FromRequestParts<S> for SyncScope
where
    S: Send + Sync,
{
    type Rejection = (StatusCode, &'static str);

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or(SCOPE_MISSING_REJECTION)
    }
}

impl<S> OptionalFromRequestParts<S> for SyncScope
where
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        Ok(parts.extensions.get::<Self>().cloned())
    }
}

/// Fail-closed rejection for a missing scope: a `scoped_router` deployment
/// whose auth middleware forgot to insert the extension is MISCONFIGURED —
/// falling back to a shared scope would silently merge tenants' data.
const SCOPE_MISSING_REJECTION: (StatusCode, &str) = (
    StatusCode::INTERNAL_SERVER_ERROR,
    "sync scope missing: this deployment requires authentication middleware \
     to insert a SyncScope request extension (see \
     autumn_web::sync::server::scoped_router)",
);

/// Validate a push batch before applying anything: every upsert must carry
/// `Some(payload)`, and every change must carry a batch-unique `change_id`.
///
/// An upsert with a missing payload would create a **live** server row
/// with a NULL payload — clients pulling it materialize an invisible row
/// (the store's `get`/`list` treat a `None` payload as absent) while still
/// advancing their cursor past it, so the bad state silently replicates
/// everywhere.
///
/// A `change_id` repeated WITHIN one batch is just as corrupting: the
/// first occurrence would insert the dedup record and the second would hit
/// it and take the replay path — answered like a completed ack while the
/// change was **never applied**. `SyncStore::confirm_pushed` treats that
/// outcome as the ack for its own pending entry, clears it, and records a
/// version, so the second change's data would stay local-only forever.
///
/// Both shapes are rejected up front as protocol violations; the batch is
/// atomic, so nothing is applied (no rows, no dedup records, no versions
/// burned). Shared by both backends so they stay conformant (see the
/// conformance suite), and surfaced by the router as a 4xx response.
fn validate_push(request: &PushRequest) -> Result<(), SyncError> {
    let mut seen = std::collections::HashSet::with_capacity(request.changes.len());
    for change in &request.changes {
        if change.op == Op::Upsert && change.payload.is_none() {
            return Err(SyncError::Protocol(format!(
                "upsert change {} ({}/{}) has no payload — upserts must carry \
                 a JSON payload (only deletes may omit it); nothing from this \
                 batch was applied",
                change.change_id, change.collection, change.pk
            )));
        }
        if !seen.insert(change.change_id.as_str()) {
            return Err(SyncError::Protocol(format!(
                "change_id {} appears more than once in this push batch — \
                 each change must carry a unique id (a repeat would replay \
                 the first occurrence's outcome instead of applying, while \
                 the pushing client records the ack as its own); nothing \
                 from this batch was applied",
                change.change_id
            )));
        }
    }
    Ok(())
}

/// Build the [`RemoteRow`] a cleanly applied (or client-winning) change
/// produces.
fn row_from_change(change: &Change, device_id: &str, version: Version) -> RemoteRow {
    RemoteRow {
        collection: change.collection.clone(),
        pk: change.pk.clone(),
        payload: if change.op == Op::Delete {
            None
        } else {
            change.payload.clone()
        },
        version,
        deleted: change.op == Op::Delete,
        updated_at: change.updated_at,
        device_id: device_id.to_owned(),
    }
}

/// Build the post-resolution row for a conflicting change. Every branch
/// assigns the fresh `version` so all devices (including the loser)
/// converge on the resolved state via their next pull.
fn resolved_row(
    resolution: Resolution,
    change: &Change,
    device_id: &str,
    server: &RemoteRow,
    version: Version,
) -> RemoteRow {
    match resolution {
        Resolution::KeepServer => RemoteRow {
            version,
            ..server.clone()
        },
        Resolution::TakeClient => row_from_change(change, device_id, version),
        Resolution::Merge(payload) => RemoteRow {
            collection: change.collection.clone(),
            pk: change.pk.clone(),
            payload: Some(payload),
            version,
            deleted: false,
            updated_at: change.updated_at.max(server.updated_at),
            device_id: device_id.to_owned(),
        },
    }
}

/// The tombstone written back for a change whose claimed `base_version` is,
/// provably, an edit of a deleted row: either the row is ABSENT with a
/// non-zero base STRICTLY below the scope's tombstone horizon (its
/// tombstone was physically dropped, so there is nothing to conflict
/// against), or the row is present only as a TOMBSTONE and the base
/// predates that tombstone's incarnation (see [`ServerRow`]). Without this
/// a device offline past a GC would silently resurrect the row:
/// `SyncEngine` pushes pending changes BEFORE its pull can learn it needs
/// a full resync, so the clean-apply path was reachable first.
///
/// This shape is **deterministically server-winning** — the
/// [`ConflictResolver`] is deliberately bypassed. The deleted row's payload
/// and deletion timestamp were GC'd with the tombstone, so any resolver
/// input would have to be fabricated (and a clock-based policy like the
/// default LWW would let a device with a fast clock resurrect the row).
/// Custom resolvers therefore get **no say** on GC'd-tombstone conflicts:
/// the deletion sticks, the pusher receives the tombstone as its
/// `Resolved` outcome and converges on the delete. `updated_at` is the
/// server's processing time (informational only — never compared). A
/// genuinely new insert (`base_version == 0`) never takes this path — it
/// clean-applies as before, and a client that saw the delete recreates
/// cleanly (base equal to the tombstone's version, or — after the
/// tombstone was GC'd — equal to the scope's horizon).
fn gc_tombstone_row(change: &Change, version: Version) -> RemoteRow {
    RemoteRow {
        collection: change.collection.clone(),
        pk: change.pk.clone(),
        payload: None,
        version,
        deleted: true,
        updated_at: crate::time::ambient_now(),
        device_id: String::new(),
    }
}

/// A stored server row plus its **incarnation marker** — server-side
/// bookkeeping only, never part of the wire protocol ([`RemoteRow`] is
/// what pulls and `Resolved` outcomes carry).
///
/// `created_version` is the version at which this INCARNATION of the pk
/// began: set on first insert, and re-set whenever the row is REVIVED —
/// a change turning a tombstone (or nothing) back into a live row, via a
/// clean recreate or a resolver decision. It never moves on updates,
/// deletes, or conflict resolutions of a live row, so `base_version <
/// created_version` is exact evidence that a pushed base referred to a
/// PREVIOUS incarnation (a delete + recreate happened in between —
/// whether or not the delete's tombstone was ever GC'd), while
/// `base_version >= created_version` proves the base belongs to the
/// current lineage and the resolver has real inputs to work with.
#[derive(Debug, Clone)]
struct ServerRow {
    row: RemoteRow,
    created_version: Version,
}

/// Decide what one (non-duplicate) change writes, given the CURRENT server
/// row and the freshly allocated `version`. Returns the row to persist
/// (with its incarnation marker — see [`ServerRow`]) and whether this was
/// a clean apply (`Applied`) rather than a conflict (`Resolved`). This is
/// the single authoritative copy of the conflict-arm policy — both
/// backends call it, so they cannot diverge:
///
/// - **Previous-incarnation base against a LIVE row** (`base_version > 0`
///   and below the row's `created_version`): the pk was deleted and
///   recreated since the pusher last saw it (or the base is a version no
///   incarnation of this pk ever had — equally unverifiable).
///   Deterministically server-winning: the live row is kept, re-versioned
///   so the pusher converges via its next pull (the standard `KeepServer`
///   shape). A resolver decision here would compare across incarnations —
///   a fast client clock (LWW) could clobber or even delete the new
///   incarnation. No horizon is consulted: the incarnation marker is
///   exact, so an unrelated same-scope GC can never force this arm onto
///   an ordinary stale edit.
/// - **Previous-incarnation base against a TOMBSTONE**: the deletion
///   sticks — a fresh [`gc_tombstone_row`], the resolver bypassed
///   (covers tombstones materialized by earlier stale pushes and plain
///   delete→recreate→delete lineages alike).
/// - **Same-incarnation stale base** (`base_version >= created_version`,
///   `!= version` — or a base-0 create racing an existing row): an
///   ordinary conflict, the resolver decides — regardless of any GC
///   horizon. A revival this produces (tombstone → live) starts a new
///   incarnation.
/// - **Absent row with a STRICTLY pre-horizon base** (`base_version > 0`,
///   below the REQUESTING SCOPE's tombstone horizon): tombstones the
///   pusher never saw may have been dropped in `(base, horizon]` — no
///   incarnation evidence survives, so the per-scope horizon is the
///   proof, and the deletion sticks via a fresh [`gc_tombstone_row`].
///   The comparison is deliberately STRICT, mirroring the pull path's
///   `session_start < horizon` staleness check: the horizon is the
///   newest DROPPED tombstone version, so a base EQUAL to it means the
///   pusher pulled that very delete before going offline — its
///   intentional recreate over its own local tombstone must proceed, not
///   be answered with another tombstone.
/// - **Everything else** (base matches the current version, a base-0
///   create against no row, or an at-horizon base against an absent
///   row): a clean apply. The incarnation marker only ever advances on a
///   **transition to live**: a recreate over a seen tombstone, a fresh
///   live insert, or an at-horizon recreate starts a new incarnation,
///   while an update or delete of the live row — and a no-op delete over
///   an existing tombstone — keeps the current marker (bumping it on a
///   redundant delete would misroute another device's legitimate
///   recreate from the original tombstone's version into the
///   server-winning arm). `base_version == 0` never takes a
///   server-winning arm.
fn apply_change_row(
    change: &Change,
    device_id: &str,
    current: Option<&ServerRow>,
    horizon: Version,
    resolver: &dyn ConflictResolver,
    version: Version,
) -> (ServerRow, bool) {
    let previous_incarnation =
        change.base_version > 0 && current.is_some_and(|c| change.base_version < c.created_version);
    match current {
        Some(cur) if previous_incarnation && !cur.row.deleted => (
            ServerRow {
                row: resolved_row(Resolution::KeepServer, change, device_id, &cur.row, version),
                created_version: cur.created_version,
            },
            false,
        ),
        Some(cur) if previous_incarnation => (
            ServerRow {
                row: gc_tombstone_row(change, version),
                created_version: cur.created_version,
            },
            false,
        ),
        Some(cur) if cur.row.version != change.base_version => {
            let resolution = resolver.resolve(device_id, change, &cur.row);
            let row = resolved_row(resolution, change, device_id, &cur.row, version);
            let created_version = if cur.row.deleted && !row.deleted {
                // Revival from a tombstone: a new incarnation begins.
                version
            } else {
                cur.created_version
            };
            (
                ServerRow {
                    row,
                    created_version,
                },
                false,
            )
        }
        None if change.base_version > 0 && change.base_version < horizon => (
            ServerRow {
                row: gc_tombstone_row(change, version),
                created_version: version,
            },
            false,
        ),
        _ => {
            let row = row_from_change(change, device_id, version);
            let created_version = match current {
                // Updating/deleting the live row: the incarnation continues.
                Some(cur) if !cur.row.deleted => cur.created_version,
                // A delete over an existing tombstone starts no incarnation, so the marker must
                // not move: a device that pulled the original tombstone recreates from its
                // version, and a bumped marker would route that recreate into the
                // previous-incarnation arm. The marker only advances on a transition to live.
                Some(cur) if row.deleted => cur.created_version,
                // A recreate over a seen tombstone, a fresh insert, or a base-0 delete of a pk
                // that never existed: a new incarnation.
                _ => version,
            };
            (
                ServerRow {
                    row,
                    created_version,
                },
                true,
            )
        }
    }
}

/// Storage backend for the server sync endpoints.
///
/// Implementations must apply each push batch atomically (all-or-nothing)
/// and dedup on `(scope, device_id, change_id)` so retries are idempotent.
/// Methods are synchronous; the router runs them on the blocking pool.
///
/// # Scoping
///
/// `apply_push` and `pull_since` take a `scope` key (see [`SyncScope`] for
/// where it comes from) that partitions ALL synced state: rows, tombstones,
/// and dedup records. The same `(collection, pk)` under two scopes is two
/// independent rows, and a push can never read or modify another scope's
/// row. Versions still come from ONE global sequence shared by every scope
/// — that is per-scope-safe (each scope's feed is a filtered subsequence,
/// so "version > cursor" with a scope predicate never skips that scope's
/// rows) and keeps the cursor semantics unchanged. The GC methods
/// ([`Self::gc_tombstones`], [`Self::gc_applied`]) are maintenance
/// operations SWEEPING all scopes, but tombstone horizons are tracked
/// **per scope**: a scope's horizon only advances when its own tombstones
/// are dropped. That matters beyond politeness — with a shared horizon,
/// one tenant's GC would both force other tenants' full resyncs and,
/// worse, push their perfectly ordinary stale-base conflicts into the
/// pre-horizon server-winning arms, silently discarding edits their
/// configured resolver should have settled.
pub trait SyncBackend: Send + Sync + 'static {
    /// Apply one push batch atomically **within `scope`**, returning one outcome per change
    /// (request order). Conflicts are settled via `resolver` and assigned a
    /// new version. Retries of an already-applied change REPLAY the
    /// original outcome: clean applies answer `AlreadyApplied` with the
    /// originally assigned version, and `Resolved` outcomes answer the same
    /// `Resolved { row }` the lost response carried (snapshotted in the
    /// dedup record, so later writes or tombstone GC cannot alter the
    /// replay — see [`AppliedRecord`]).
    ///
    /// Conflict routing keys on **incarnation evidence**: every stored row
    /// remembers the version its current incarnation began at (set on
    /// insert and on every revival — see `ServerRow`). A non-zero
    /// `base_version` BELOW that marker referred to a previous incarnation
    /// (a delete + recreate happened in between, whether or not the
    /// tombstone was GC'd) and is **deterministically server-winning** —
    /// the live row answers re-versioned (`KeepServer`) and a tombstone
    /// answers a fresh tombstone (see [`gc_tombstone_row`]) — while a base
    /// at or above the marker is a same-incarnation conflict the resolver
    /// settles normally, **regardless of any GC horizon** (an unrelated
    /// same-scope GC can never suppress ordinary conflict resolution).
    /// Only an ABSENT row still needs the per-scope tombstone horizon: a
    /// non-zero base STRICTLY below it means tombstones the pusher never
    /// saw may have been dropped, and the deletion sticks — while a base
    /// EQUAL to the horizon (the newest dropped tombstone's version,
    /// mirroring the pull path's strict `session_start < horizon` check)
    /// means the pusher pulled that very delete, so its intentional
    /// recreate proceeds as a fresh-incarnation apply. `base_version == 0`
    /// creates/recreates always clean-apply or conflict normally.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Protocol`] when the batch violates the protocol
    /// — an [`Op::Upsert`] change without `Some(payload)`, or a `change_id`
    /// repeated within the batch (see [`validate_push`]) — with nothing
    /// applied (the router surfaces this as a 4xx response), or
    /// [`SyncError::Backend`] on storage failure (the whole batch rolls
    /// back).
    fn apply_push(
        &self,
        scope: &str,
        request: &PushRequest,
        resolver: &dyn ConflictResolver,
    ) -> Result<PushResponse, SyncError>;

    /// Return `scope`'s rows with version greater than `cursor` (ascending,
    /// at most `limit`), or `FullResyncRequired` when a non-zero
    /// `session_start` predates the tombstone GC horizon.
    ///
    /// `session_start` is the cursor the client's sync session started
    /// from (all pages of one paginated catch-up pass the same value). The
    /// staleness check keys on it — not on the per-page `cursor` — so a
    /// multi-page catch-up from `0` is never mistaken for a stale client
    /// just because an intermediate page cursor is still below the
    /// horizon. Single-shot callers pass `session_start == cursor`.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Backend`] on storage failure.
    fn pull_since(
        &self,
        scope: &str,
        cursor: Version,
        limit: i64,
        session_start: Version,
    ) -> Result<PullResponse, SyncError>;

    /// Physically drop tombstone rows (across ALL scopes) with version at
    /// or below `up_to` and advance each affected scope's tombstone
    /// horizon. Returns the number of rows removed. Clients whose session
    /// then trails their scope's horizon get a full resync. Never runs
    /// implicitly — call it deliberately (e.g. from a scheduled task) once
    /// all active devices are expected to have synced past `up_to`
    /// (`i64::MAX` means "everything so far").
    ///
    /// Each scope's persisted horizon becomes the **highest tombstone
    /// version actually dropped in that scope** — never `up_to` itself.
    /// That value is tight and safe by construction: it is a committed
    /// version (clients setting their cursor to `max(next_cursor,
    /// tombstone_horizon)` after a completed pull can never jump past
    /// unseen rows), a session at or above it has provably seen every
    /// dropped tombstone of its scope, and scopes whose tombstones were
    /// untouched keep their horizon — no forced resyncs and no suppressed
    /// conflict resolution in other tenants. On Postgres the sweep takes
    /// the push advisory lock so no push is in flight mid-sweep (an
    /// allocated-but-uncommitted version below a dropped tombstone could
    /// otherwise be skipped by a concurrent pull's cursor jump).
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Backend`] on storage failure.
    fn gc_tombstones(&self, up_to: Version) -> Result<u64, SyncError>;

    /// Drop push-dedup records older than `older_than` so the dedup store
    /// (`autumn_sync_applied` on Postgres) does not grow forever. Returns
    /// the number of records removed. Never runs implicitly — pair it with
    /// your [`Self::gc_tombstones`] schedule, and keep the retention window
    /// **longer than any client's plausible offline retry horizon**: a
    /// device retrying a change whose dedup record was GC'd will re-apply
    /// it (content-idempotent for upserts/deletes, but it bumps the row
    /// version and, under a custom resolver, may re-run resolution). The
    /// dedup records also carry the resolved-row snapshots that let retries
    /// replay `Resolved` outcomes, so this retention window is the only
    /// bound on that replay — row-table writes and tombstone GC never
    /// invalidate it.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Backend`] on storage failure.
    fn gc_applied(&self, older_than: Timestamp) -> Result<u64, SyncError>;

    /// `scope`'s current tombstone GC horizon (`0` if no tombstone of that
    /// scope was ever dropped).
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Backend`] on storage failure.
    fn tombstone_horizon(&self, scope: &str) -> Result<Version, SyncError>;

    /// The most recently assigned version (`0` if nothing was ever pushed).
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Backend`] on storage failure.
    fn latest_version(&self) -> Result<Version, SyncError>;
}

/// Push-dedup record: the version a change was assigned when first
/// applied, when — and, for `Resolved` outcomes, a snapshot of the resolved
/// row so a retry after a lost response REPLAYS the original outcome.
/// Without the snapshot a retry answered `AlreadyApplied` would look like a
/// clean ack to the client: it would record the resolved version without
/// ever seeing the resolved row, keep its losing payload visible, and its
/// next edit (based on that version) would clean-apply over the resolution
/// — e.g. resurrecting a server-winning delete. Snapshotting in the dedup
/// record (rather than reloading from the rows table) keeps the replay
/// independent of later writes and tombstone GC; the only window remains
/// `gc_applied` retention, which already documents that post-GC retries
/// re-apply. Mirrors a row of `autumn_sync_applied` on Postgres.
#[derive(Debug, Clone)]
struct AppliedRecord {
    version: Version,
    applied_at: Timestamp,
    /// `Some` when the original outcome was `Resolved { row }`.
    resolved_row: Option<RemoteRow>,
}

#[derive(Debug, Default)]
struct MemoryState {
    /// Rows keyed by `(scope, collection, pk)` — the scope prefix is the
    /// partition, mirroring the Postgres primary key. Values carry the
    /// incarnation marker alongside the wire row (see [`ServerRow`]).
    rows: BTreeMap<(String, String, String), ServerRow>,
    /// Dedup records keyed by `(scope, device_id, change_id)`: `device_id`
    /// and `change_id` are client-supplied, so without the scope prefix a
    /// client in another scope could replay a foreign record's outcome (and
    /// read its resolved-row snapshot).
    applied: HashMap<(String, String, String), AppliedRecord>,
    next_version: Version,
    /// PER-SCOPE tombstone horizons: the highest tombstone version ever
    /// dropped in each scope (absent = 0). Per scope so one tenant's GC
    /// neither forces other tenants' full resyncs nor routes their
    /// ordinary conflicts into the pre-horizon server-winning arms.
    horizons: HashMap<String, Version>,
}

impl MemoryState {
    const fn allocate_version(&mut self) -> Version {
        self.next_version = self.next_version.saturating_add(1);
        self.next_version
    }
}

/// In-memory [`SyncBackend`] for tests, demos, and single-process setups.
/// Semantically identical to [`PgSyncBackend`] (both pass the same
/// conformance suite) but nothing survives a restart.
#[derive(Debug, Default)]
pub struct MemorySyncBackend {
    state: Mutex<MemoryState>,
}

impl MemorySyncBackend {
    /// An empty in-memory backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, MemoryState>, SyncError> {
        self.state
            .lock()
            .map_err(|_| SyncError::Backend("memory backend mutex poisoned".into()))
    }
}

impl SyncBackend for MemorySyncBackend {
    fn apply_push(
        &self,
        scope: &str,
        request: &PushRequest,
        resolver: &dyn ConflictResolver,
    ) -> Result<PushResponse, SyncError> {
        validate_push(request)?;
        // One lock scope is one atomic batch, like the Postgres transaction.
        let mut state = self.lock()?;
        let horizon = state.horizons.get(scope).copied().unwrap_or(0);
        let mut outcomes = Vec::with_capacity(request.changes.len());
        for change in &request.changes {
            let dedup_key = (
                scope.to_owned(),
                request.device_id.clone(),
                change.change_id.clone(),
            );
            if let Some(record) = state.applied.get(&dedup_key) {
                // Replay the original outcome: a Resolved result comes back as the same Resolved
                // row, not as an AlreadyApplied ack.
                outcomes.push(record.resolved_row.as_ref().map_or(
                    ChangeOutcome::AlreadyApplied {
                        version: record.version,
                    },
                    |row| ChangeOutcome::Resolved { row: row.clone() },
                ));
                continue;
            }
            let row_key = (
                scope.to_owned(),
                change.collection.clone(),
                change.pk.clone(),
            );
            let current = state.rows.get(&row_key).cloned();
            let version = state.allocate_version();
            let (stored, clean) = apply_change_row(
                change,
                &request.device_id,
                current.as_ref(),
                horizon,
                resolver,
                version,
            );
            let outcome = if clean {
                state.rows.insert(row_key, stored);
                ChangeOutcome::Applied { version }
            } else {
                let row = stored.row.clone();
                state.rows.insert(row_key, stored);
                ChangeOutcome::Resolved { row }
            };
            let resolved_row = match &outcome {
                ChangeOutcome::Resolved { row } => Some(row.clone()),
                _ => None,
            };
            state.applied.insert(
                dedup_key,
                AppliedRecord {
                    version,
                    applied_at: crate::time::ambient_now(),
                    resolved_row,
                },
            );
            outcomes.push(outcome);
        }
        drop(state);
        Ok(PushResponse { outcomes })
    }

    fn pull_since(
        &self,
        scope: &str,
        cursor: Version,
        limit: i64,
        session_start: Version,
    ) -> Result<PullResponse, SyncError> {
        // One guard covers both the horizon read and the row scan, like the Postgres pull's
        // REPEATABLE READ snapshot: a GC cannot run between the two reads.
        let state = self.lock()?;
        let horizon = state.horizons.get(scope).copied().unwrap_or(0);
        if session_start > 0 && session_start < horizon {
            return Ok(PullResponse::FullResyncRequired {
                tombstone_horizon: horizon,
            });
        }
        let mut rows: Vec<RemoteRow> = state
            .rows
            .iter()
            .filter(|((row_scope, _, _), stored)| row_scope == scope && stored.row.version > cursor)
            .map(|(_, stored)| stored.row.clone())
            .collect();
        drop(state);
        rows.sort_by_key(|row| row.version);
        rows.truncate(usize::try_from(limit.max(0)).unwrap_or(usize::MAX));
        let next_cursor = rows.last().map_or(cursor, |row| row.version);
        Ok(PullResponse::Ok {
            rows,
            next_cursor,
            tombstone_horizon: horizon,
        })
    }

    fn gc_tombstones(&self, up_to: Version) -> Result<u64, SyncError> {
        let mut state = self.lock()?;
        // Global sweep, per-scope horizons: each scope's horizon advances to the highest
        // tombstone version dropped in that scope. Untouched scopes keep their horizon.
        let mut per_scope: HashMap<String, Version> = HashMap::new();
        let mut removed = 0u64;
        state.rows.retain(|(row_scope, _, _), stored| {
            if stored.row.deleted && stored.row.version <= up_to {
                let max = per_scope.entry(row_scope.clone()).or_insert(0);
                *max = (*max).max(stored.row.version);
                removed = removed.saturating_add(1);
                false
            } else {
                true
            }
        });
        for (gc_scope, dropped_max) in per_scope {
            let horizon = state.horizons.entry(gc_scope).or_insert(0);
            *horizon = (*horizon).max(dropped_max);
        }
        drop(state);
        Ok(removed)
    }

    fn gc_applied(&self, older_than: Timestamp) -> Result<u64, SyncError> {
        let mut state = self.lock()?;
        let before = state.applied.len();
        state
            .applied
            .retain(|_, record| record.applied_at >= older_than);
        // `retain` only removes, so this cannot underflow; saturate anyway so a broken
        // invariant cannot report ~1.8e19 removed rows in release.
        debug_assert!(
            before >= state.applied.len(),
            "retain must not grow the applied set"
        );
        let removed = before.saturating_sub(state.applied.len());
        drop(state);
        Ok(removed as u64)
    }

    fn tombstone_horizon(&self, scope: &str) -> Result<Version, SyncError> {
        Ok(self.lock()?.horizons.get(scope).copied().unwrap_or(0))
    }

    fn latest_version(&self) -> Result<Version, SyncError> {
        Ok(self.lock()?.next_version)
    }
}

// ── Postgres backend ─────────────────────────────────────────────────────

/// Idempotent DDL for the server-side shadow tables. Deliberately not part
/// of the framework migrations, so apps that never mount the sync router
/// see zero schema churn.
#[cfg(feature = "postgres")]
const PG_SCHEMA_DDL: &str = "
CREATE SEQUENCE IF NOT EXISTS autumn_sync_version_seq;
CREATE TABLE IF NOT EXISTS autumn_sync_rows (
    -- Tenant/principal partition key, derived server-side from the
    -- authenticated request (see SyncScope) — never client-supplied.
    scope TEXT NOT NULL,
    collection TEXT NOT NULL,
    pk TEXT NOT NULL,
    payload JSONB,
    version BIGINT NOT NULL,
    deleted BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at TIMESTAMPTZ NOT NULL,
    device_id TEXT NOT NULL DEFAULT '',
    -- The version this INCARNATION of the row began at: set on insert and
    -- on every revival from a tombstone/absent state. A pushed base below
    -- it referred to a previous (deleted + recreated) incarnation and is
    -- settled server-winning without consulting the resolver.
    created_version BIGINT NOT NULL,
    PRIMARY KEY (scope, collection, pk)
);
CREATE TABLE IF NOT EXISTS autumn_sync_applied (
    -- Scope prefix on the dedup key too: device_id/change_id are
    -- client-supplied, so without it a client in another scope could
    -- replay a foreign record's outcome (and read its resolved_row).
    scope TEXT NOT NULL,
    device_id TEXT NOT NULL,
    change_id TEXT NOT NULL,
    version BIGINT NOT NULL DEFAULT 0,
    applied_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    -- Snapshot of the resolved row when the original outcome was Resolved,
    -- so retries replay the resolution instead of a clean-looking
    -- AlreadyApplied ack (NULL for clean applies).
    resolved_row JSONB,
    PRIMARY KEY (scope, device_id, change_id)
);
CREATE TABLE IF NOT EXISTS autumn_sync_horizons (
    -- Per-scope tombstone GC horizon: the highest tombstone version ever
    -- physically dropped in that scope. Tracked PER SCOPE so one tenant's
    -- GC neither forces other tenants' full resyncs nor routes their
    -- ordinary conflicts into the pre-horizon server-winning arms.
    scope TEXT PRIMARY KEY,
    horizon BIGINT NOT NULL
);
";

/// The pull index. Apart from [`PG_SCHEMA_DDL`] because `CREATE INDEX IF
/// NOT EXISTS` takes a `SHARE` lock on the table before it checks the name.
/// On a table that has the index, that lock would queue behind another
/// replica's tombstone index build and block pushes behind it, so
/// [`PgSyncBackend::ensure_schema`] sends it only when the index is missing.
#[cfg(feature = "postgres")]
const PG_SCOPE_VERSION_INDEX_SQL: &str = "CREATE INDEX IF NOT EXISTS \
     autumn_sync_rows_scope_version_idx ON autumn_sync_rows (scope, version)";

/// Index for the `gc_tombstones` sweep. The sweep runs under the push
/// advisory lock and selects `deleted AND version <= $1` across every scope;
/// the `(scope, version)` index cannot serve that, so without this one each
/// sweep reads the whole table while every push waits. The index holds only
/// tombstones, so a push that writes a live row adds nothing to it.
#[cfg(feature = "postgres")]
const PG_TOMBSTONE_INDEX: &str = "autumn_sync_rows_tombstone_version_idx";

/// The tombstone index, for a table [`PG_SCHEMA_DDL`] has just created: the
/// table is empty, so the build is instant.
#[cfg(feature = "postgres")]
const PG_TOMBSTONE_INDEX_SQL: &str = "CREATE INDEX IF NOT EXISTS \
     autumn_sync_rows_tombstone_version_idx ON autumn_sync_rows (version) WHERE deleted";

/// The tombstone index, for a table made before it existed. `CONCURRENTLY`
/// blocks no writes, but it waits for every older transaction, so
/// [`PgSyncBackend::ensure_schema`] runs it on a background thread. A failed
/// build leaves an invalid index that `IF NOT EXISTS` then skips, and the
/// sweep falls back to a full scan: drop the index and restart.
#[cfg(feature = "postgres")]
const PG_TOMBSTONE_INDEX_CONCURRENTLY_SQL: &str = "CREATE INDEX CONCURRENTLY IF NOT EXISTS \
     autumn_sync_rows_tombstone_version_idx ON autumn_sync_rows (version) WHERE deleted";

/// `true` when a relation named `name` exists. Same text as the outbox's
/// probe, so both share one Ledger profile.
#[cfg(feature = "postgres")]
fn pg_relation_exists<C>(conn: &mut C, name: &str) -> diesel::QueryResult<bool>
where
    C: diesel::connection::LoadConnection<Backend = diesel::pg::Pg>,
{
    #[derive(QueryableByName)]
    struct Present {
        #[diesel(sql_type = Bool)]
        present: bool,
    }
    sql_query("SELECT to_regclass($1) IS NOT NULL AS present")
        .bind::<Text, _>(name)
        .get_result::<Present>(conn)
        .map(|row| row.present)
}

/// Well-known key for the transaction-scoped Postgres advisory lock
/// ([`pg_advisory_xact_lock`]) taken at the top of every
/// [`PgSyncBackend::apply_push`] transaction. The value is the ASCII bytes
/// `"ATMNSYNC"` as a big-endian `i64` — stable, documented, and unlikely to
/// collide with application locks.
///
/// The lock serializes push batches, which is **load-bearing** for two
/// correctness guarantees that Postgres READ COMMITTED semantics alone do
/// not give:
///
/// 1. **No skipped versions on pull.** Versions come from a sequence, and
///    sequences are non-transactional: without the lock, a push holding
///    version 5 can commit *after* a push holding version 6, and a pull in
///    between sees only 6, persists `cursor = 6`, and never receives row 5.
///    With the lock, pushes commit in version order, so any READ COMMITTED
///    pull observes a clean version prefix and `max(version seen)` is a
///    safe cursor.
/// 2. **Concurrent first-inserts of one pk engage the resolver.** `SELECT
///    … FOR UPDATE` locks nothing for a row that does not exist yet, so two
///    concurrent transactions both creating pk X would each take the clean
///    `Applied` path and the later `ON CONFLICT … DO UPDATE` would silently
///    overwrite the earlier write without running the [`ConflictResolver`].
///    Serialized pushes make the second transaction see the first's
///    committed row and route through the conflict path.
///
/// [`pg_advisory_xact_lock`]:
///     https://www.postgresql.org/docs/current/functions-admin.html#FUNCTIONS-ADVISORY-LOCKS
#[cfg(feature = "postgres")]
const PG_PUSH_ADVISORY_LOCK_KEY: i64 = 0x4154_4D4E_5359_4E43; // "ATMNSYNC"

#[cfg(feature = "postgres")]
#[derive(QueryableByName)]
struct PgRowRecord {
    #[diesel(sql_type = Text)]
    collection: String,
    #[diesel(sql_type = Text)]
    pk: String,
    #[diesel(sql_type = Nullable<Jsonb>)]
    payload: Option<serde_json::Value>,
    #[diesel(sql_type = BigInt)]
    version: i64,
    #[diesel(sql_type = Bool)]
    deleted: bool,
    #[diesel(sql_type = Timestamptz)]
    updated_at: SqlTimestamp,
    #[diesel(sql_type = Text)]
    device_id: String,
    #[diesel(sql_type = BigInt)]
    created_version: i64,
}

#[cfg(feature = "postgres")]
impl PgRowRecord {
    fn into_server_row(self) -> ServerRow {
        ServerRow {
            row: RemoteRow {
                collection: self.collection,
                pk: self.pk,
                payload: self.payload,
                version: self.version,
                deleted: self.deleted,
                updated_at: self.updated_at.into(),
                device_id: self.device_id,
            },
            created_version: self.created_version,
        }
    }
}

#[cfg(feature = "postgres")]
#[derive(QueryableByName)]
struct PgVersionRecord {
    #[diesel(sql_type = BigInt)]
    version: i64,
}

/// Dedup-record row: the `change_id` it answers for (batched lookups return
/// one row per matched `change_id`, so the caller needs it to key the result
/// back to the change), plus the originally assigned version and the
/// resolved-row snapshot for `Resolved` outcomes (see [`AppliedRecord`]).
#[cfg(feature = "postgres")]
#[derive(QueryableByName)]
struct PgAppliedRecord {
    #[diesel(sql_type = Text)]
    change_id: String,
    #[diesel(sql_type = BigInt)]
    version: i64,
    #[diesel(sql_type = Nullable<Jsonb>)]
    resolved_row: Option<serde_json::Value>,
}

/// One dropped tombstone from the GC sweep's `DELETE … RETURNING`: enough
/// to advance the dropped row's scope's horizon.
#[cfg(feature = "postgres")]
#[derive(QueryableByName)]
struct PgDroppedRecord {
    #[diesel(sql_type = Text)]
    scope: String,
    #[diesel(sql_type = BigInt)]
    version: i64,
}

#[cfg(feature = "postgres")]
#[derive(QueryableByName)]
struct PgSequenceRecord {
    #[diesel(sql_type = BigInt)]
    last_value: i64,
    #[diesel(sql_type = Bool)]
    is_called: bool,
}

/// Upsert every row in `stored` in ONE round trip via `UNNEST`-driven
/// multi-row `INSERT … ON CONFLICT`, instead of one `INSERT` per row.
///
/// Callers must pass at most one entry per `(collection, pk)` — a single
/// `INSERT … ON CONFLICT` statement cannot affect the same conflict target
/// twice (Postgres raises "ON CONFLICT DO UPDATE command cannot affect row a
/// second time"). [`SyncBackend::apply_push`] satisfies this by keeping only
/// the LAST decided state per key in its `current` map before calling here.
#[cfg(feature = "postgres")]
fn pg_upsert_rows<'a, C>(
    conn: &mut C,
    scope: &str,
    stored: impl Iterator<Item = &'a ServerRow>,
) -> Result<(), diesel::result::Error>
where
    C: diesel::connection::LoadConnection<Backend = diesel::pg::Pg>,
{
    let stored: Vec<&ServerRow> = stored.collect();
    if stored.is_empty() {
        return Ok(());
    }
    let collections: Vec<&str> = stored.iter().map(|s| s.row.collection.as_str()).collect();
    let pks: Vec<&str> = stored.iter().map(|s| s.row.pk.as_str()).collect();
    let payloads: Vec<Option<serde_json::Value>> =
        stored.iter().map(|s| s.row.payload.clone()).collect();
    let versions: Vec<i64> = stored.iter().map(|s| s.row.version).collect();
    let deleteds: Vec<bool> = stored.iter().map(|s| s.row.deleted).collect();
    let updated_ats: Vec<SqlTimestamp> = stored
        .iter()
        .map(|s| SqlTimestamp::from(s.row.updated_at))
        .collect();
    let device_ids: Vec<&str> = stored.iter().map(|s| s.row.device_id.as_str()).collect();
    let created_versions: Vec<i64> = stored.iter().map(|s| s.created_version).collect();

    sql_query(
        "INSERT INTO autumn_sync_rows \
         (scope, collection, pk, payload, version, deleted, updated_at, device_id, \
          created_version) \
         SELECT $1, t.* FROM UNNEST( \
           $2::text[], $3::text[], $4::jsonb[], $5::bigint[], $6::bool[], $7::timestamptz[], \
           $8::text[], $9::bigint[] \
         ) AS t(collection, pk, payload, version, deleted, updated_at, device_id, created_version) \
         ON CONFLICT (scope, collection, pk) DO UPDATE SET \
         payload = excluded.payload, version = excluded.version, \
         deleted = excluded.deleted, updated_at = excluded.updated_at, \
         device_id = excluded.device_id, \
         created_version = excluded.created_version",
    )
    .bind::<Text, _>(scope)
    .bind::<Array<Text>, _>(collections)
    .bind::<Array<Text>, _>(pks)
    .bind::<Array<Nullable<Jsonb>>, _>(payloads)
    .bind::<Array<BigInt>, _>(versions)
    .bind::<Array<Bool>, _>(deleteds)
    .bind::<Array<Timestamptz>, _>(updated_ats)
    .bind::<Array<Text>, _>(device_ids)
    .bind::<Array<BigInt>, _>(created_versions)
    .execute(conn)
    .map(|_| ())
}

/// Insert every applied-change dedup record in ONE round trip via
/// `UNNEST`-driven multi-row `INSERT`, instead of one `INSERT` per change.
/// `change_id` is batch-unique (`validate_push` rejects repeats), so this
/// insert can never collide with itself.
#[cfg(feature = "postgres")]
fn pg_insert_applied<C>(
    conn: &mut C,
    scope: &str,
    device_id: &str,
    records: &[(String, Version, Option<serde_json::Value>)],
) -> Result<(), diesel::result::Error>
where
    C: diesel::connection::LoadConnection<Backend = diesel::pg::Pg>,
{
    if records.is_empty() {
        return Ok(());
    }
    let change_ids: Vec<&str> = records.iter().map(|(id, _, _)| id.as_str()).collect();
    let versions: Vec<i64> = records.iter().map(|(_, version, _)| *version).collect();
    let resolved_rows: Vec<Option<serde_json::Value>> =
        records.iter().map(|(_, _, row)| row.clone()).collect();
    sql_query(
        "INSERT INTO autumn_sync_applied (scope, device_id, change_id, version, resolved_row) \
         SELECT $1, $2, t.change_id, t.version, t.resolved_row \
         FROM UNNEST($3::text[], $4::bigint[], $5::jsonb[]) \
           AS t(change_id, version, resolved_row)",
    )
    .bind::<Text, _>(scope)
    .bind::<Text, _>(device_id)
    .bind::<Array<Text>, _>(change_ids)
    .bind::<Array<BigInt>, _>(versions)
    .bind::<Array<Nullable<Jsonb>>, _>(resolved_rows)
    .execute(conn)
    .map(|_| ())
}

/// Allocate `n` fresh, unique, monotonically increasing versions in ONE
/// round trip, instead of one `nextval()` call per change. Ordering across
/// calls to `next()` on the returned iterator matches the order `nextval()`
/// would have assigned them one at a time (ascending), so a caller that
/// consumes them in request order reproduces the old per-change assignment.
///
/// The `ORDER BY gs.ord` is load-bearing, not cosmetic: a plain `SELECT`
/// over a `FROM` clause has no guaranteed row order without it, so nothing
/// would otherwise pin "first row back" to "first `nextval()` call" — and a
/// caller that assumes that pairing (as this one does) needs it to be exact
/// (`nextval()` is `PARALLEL UNSAFE`, so this can't actually be parallelized
/// today, but the explicit ordinal makes that a documented guarantee rather
/// than an accident of the current planner).
#[cfg(feature = "postgres")]
fn pg_next_versions<C>(conn: &mut C, n: usize) -> Result<Vec<Version>, diesel::result::Error>
where
    C: diesel::connection::LoadConnection<Backend = diesel::pg::Pg>,
{
    if n == 0 {
        return Ok(Vec::new());
    }
    sql_query(
        "SELECT nextval('autumn_sync_version_seq') AS version \
         FROM generate_series(1, $1) WITH ORDINALITY AS gs(n, ord) \
         ORDER BY gs.ord",
    )
    .bind::<BigInt, _>(i64::try_from(n).unwrap_or(i64::MAX))
    .load::<PgVersionRecord>(conn)
    .map(|records| records.into_iter().map(|record| record.version).collect())
}

/// The scope's tombstone GC horizon — `0` when no tombstone of that scope
/// was ever dropped.
#[cfg(feature = "postgres")]
fn pg_horizon<C>(conn: &mut C, scope: &str) -> Result<Version, diesel::result::Error>
where
    C: diesel::connection::LoadConnection<Backend = diesel::pg::Pg>,
{
    let record = sql_query("SELECT horizon AS version FROM autumn_sync_horizons WHERE scope = $1")
        .bind::<Text, _>(scope)
        .get_result::<PgVersionRecord>(conn)
        .optional()?;
    Ok(record.map_or(0, |r| r.version))
}

/// The most recently assigned version — the sequence's `last_value` once it
/// has been called, `0` on a fresh backend.
#[cfg(feature = "postgres")]
fn pg_latest_version<C>(conn: &mut C) -> Result<Version, diesel::result::Error>
where
    C: diesel::connection::LoadConnection<Backend = diesel::pg::Pg>,
{
    let record = sql_query("SELECT last_value, is_called FROM autumn_sync_version_seq")
        .get_result::<PgSequenceRecord>(conn)?;
    Ok(if record.is_called {
        record.last_value
    } else {
        0
    })
}

/// Postgres-backed [`SyncBackend`] persisting into shadow tables.
///
/// State lives in `autumn_sync_rows` / `autumn_sync_applied` /
/// `autumn_sync_horizons`. Each push batch applies in one transaction;
/// versions come from the `autumn_sync_version_seq` sequence, making the
/// row table itself the change feed.
///
/// Connections honor the URL's `sslmode` through the crate's shared
/// TLS-aware path (see `with_sync_pg_connection!`): `sslmode=require` /
/// `verify-full` URLs — the production posture — connect through the same
/// rustls connector as the app's pool, because the workspace bundles
/// libpq WITHOUT SSL support and a raw [`PgConnection`] cannot reach
/// TLS-only servers at all.
///
/// A push or pull reuses a connection an earlier call left idle, so it does
/// not pay for a new session (TCP connect, authentication) each time. The
/// backend keeps at most [`SYNC_IDLE_CONNECTIONS`] idle; clones share them.
#[cfg(feature = "postgres")]
#[derive(Debug, Clone)]
pub struct PgSyncBackend {
    database_url: String,
    idle: Arc<SyncIdleConnections>,
}

/// Most connections a [`PgSyncBackend`] keeps open between calls. Each is an
/// idle Postgres backend on this replica. Pushes run one at a time under
/// the push advisory lock, so a few cover a replica's steady sync traffic;
/// a burst past them opens new connections and closes the extras after.
#[cfg(feature = "postgres")]
const SYNC_IDLE_CONNECTIONS: usize = 4;

/// The idle connections of a [`PgSyncBackend`].
///
/// A call takes one and gives it back only after it succeeds; after any
/// error the connection is closed. Every take, use and close happens on the
/// call's own fresh thread (see `with_pooled_sync_pg_connection!`), never
/// inside a runtime.
#[cfg(feature = "postgres")]
#[derive(Default)]
struct SyncIdleConnections {
    conns: std::sync::Mutex<Vec<crate::db::MigrationConnection>>,
}

#[cfg(feature = "postgres")]
impl std::fmt::Debug for SyncIdleConnections {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncIdleConnections")
            .field("idle", &self.lock().len())
            .finish()
    }
}

#[cfg(feature = "postgres")]
impl SyncIdleConnections {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<crate::db::MigrationConnection>> {
        self.conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Run `op` on an idle connection, or on a new one to `database_url`
    /// when none is idle.
    ///
    /// A kept connection can have died while idle (server restart,
    /// `idle_session_timeout`). When `op` fails on one because the
    /// connection is gone, it runs once more on a new connection. Each
    /// caller is a read, an idempotent sweep, or a push, which the dedup
    /// records make safe to apply twice.
    ///
    /// Call this only from a thread that has never entered a runtime: the
    /// rustls arm of a connection runs its own `block_on`.
    fn run<T>(
        &self,
        database_url: &str,
        mut op: impl FnMut(&mut crate::db::MigrationConnection) -> diesel::QueryResult<T>,
    ) -> Result<T, SyncError> {
        let kept = self.lock().pop();
        if let Some(mut conn) = kept {
            match op(&mut conn) {
                Ok(value) => {
                    self.give_back(conn);
                    return Ok(value);
                }
                Err(e) if connection_lost(&e) => close_migration_connection(conn),
                Err(e) => {
                    close_migration_connection(conn);
                    return Err(backend_err(e));
                }
            }
        }
        let mut conn =
            crate::db::establish_migration_connection(database_url).map_err(backend_err)?;
        match op(&mut conn) {
            Ok(value) => {
                self.give_back(conn);
                Ok(value)
            }
            Err(e) => {
                close_migration_connection(conn);
                Err(backend_err(e))
            }
        }
    }

    /// Keep `conn` for the next call, or close it when
    /// [`SYNC_IDLE_CONNECTIONS`] are already kept.
    fn give_back(&self, conn: crate::db::MigrationConnection) {
        let mut conns = self.lock();
        if conns.len() < SYNC_IDLE_CONNECTIONS {
            conns.push(conn);
            return;
        }
        // Close outside the lock: a close can wait on the network.
        drop(conns);
        close_migration_connection(conn);
    }
}

#[cfg(feature = "postgres")]
impl Drop for SyncIdleConnections {
    /// The last clone of a backend can drop inside a runtime, where the
    /// runtime a rustls connection owns must not be dropped. The idle
    /// connections close on a thread of their own instead.
    fn drop(&mut self) {
        let conns = std::mem::take(&mut *self.lock());
        if conns.is_empty() {
            return;
        }
        let (send, receive) = std::sync::mpsc::channel::<Vec<crate::db::MigrationConnection>>();
        let spawned = std::thread::Builder::new()
            .name("autumn-sync-close".into())
            .spawn(move || {
                for conn in receive.recv().unwrap_or_default() {
                    close_migration_connection(conn);
                }
            });
        match spawned {
            Ok(_) => {
                if let Err(std::sync::mpsc::SendError(conns)) = send.send(conns) {
                    std::mem::forget(conns);
                }
            }
            // Without a thread the connections cannot close safely here, so
            // they are left to the process exit.
            Err(_) => std::mem::forget(conns),
        }
    }
}

/// `true` when `error` says the connection itself is gone, so the statement
/// never ran on a live session.
#[cfg(feature = "postgres")]
const fn connection_lost(error: &diesel::result::Error) -> bool {
    matches!(
        error,
        diesel::result::Error::DatabaseError(
            diesel::result::DatabaseErrorKind::ClosedConnection
                | diesel::result::DatabaseErrorKind::UnableToSendCommand,
            _,
        )
    )
}

/// Close `conn`. A rustls connection closes before the runtime that drives
/// it. Call only off any runtime.
#[cfg(feature = "postgres")]
fn close_migration_connection(conn: crate::db::MigrationConnection) {
    match conn {
        crate::db::MigrationConnection::Native(native) => drop(native),
        crate::db::MigrationConnection::Rustls { runtime, conn } => {
            drop(conn);
            drop(runtime);
        }
    }
}

std::thread_local! {
    /// The request's `SET LOCAL` timeout batch (#3057), for a blocking sync
    /// call. The route handler reads it from the request scope before
    /// `spawn_blocking`, which does not carry task-locals.
    static SYNC_TX_SET_LOCAL: std::cell::RefCell<Option<String>> =
        const { std::cell::RefCell::new(None) };
}

/// Run `f` on this (blocking) thread with `set_local` as the sync backend's
/// transaction timeouts, then clear them.
fn with_sync_tx_set_local<T>(set_local: Option<String>, f: impl FnOnce() -> T) -> T {
    SYNC_TX_SET_LOCAL.with(|cell| *cell.borrow_mut() = set_local);
    let result = f();
    SYNC_TX_SET_LOCAL.with(|cell| cell.borrow_mut().take());
    result
}

/// The `SET LOCAL` timeout batch for this blocking sync call, if the route
/// handler passed one.
#[cfg(feature = "postgres")]
fn sync_tx_set_local() -> Option<String> {
    SYNC_TX_SET_LOCAL.with(|cell| cell.borrow().clone())
}

/// The request's `SET LOCAL` timeout batch, read in the route handler's task.
/// A route's `StatementTimeout` replaces the statement value, as it does for
/// `Db` and generated repositories.
fn request_tx_set_local(
    route_timeout: Option<axum::Extension<crate::db::StatementTimeout>>,
) -> Option<String> {
    if let Some(axum::Extension(timeout)) = route_timeout {
        crate::db::note_statement_timeout(timeout);
    }
    crate::db::TxTimeouts::current().and_then(crate::db::TxTimeouts::set_local_sql)
}

/// Run `$body` with a `&mut` sync diesel connection to `$url` that honors
/// the connection string's `sslmode` — the SAME TLS-aware path the app
/// pool and the migration/wait checks use (see
/// [`crate::db::establish_migration_connection`], issue #1585 review):
/// TLS-off URLs keep the historical native [`PgConnection`], while
/// `sslmode=require` / `verify-full` URLs connect through the pool's
/// rustls connector wrapped in diesel-async's sync
/// `AsyncConnectionWrapper` — the workspace bundles libpq without SSL
/// (`pq-sys` `bundled_without_openssl`), so the native path cannot reach
/// TLS-only servers even though the async pool connects fine.
///
/// The body is expanded once per concrete connection type, so it may only
/// use the sync diesel APIs both provide: queries, `transaction()`, and
/// `SimpleConnection::batch_execute` — which covers everything this
/// backend needs. Advisory locks are plain SQL, and the pull path's READ
/// ONLY REPEATABLE READ posture is set via `SET TRANSACTION` as the first
/// statement inside `transaction()` (semantically identical to
/// `build_transaction()`, which is an inherent `PgConnection` method the
/// wrapper does not expose).
///
/// The connect AND `$body` both run on a freshly spawned
/// [`std::thread::scope`] thread, never the calling one — load-bearing, not
/// an optimization: the rustls arm's connection bridges every sync diesel
/// call through its own internal `block_on`
/// (see [`crate::db::establish_migration_connection`]'s doc comment), which
/// panics if run from a thread already inside some ambient runtime's
/// context — e.g. `PgSyncBackend::ensure_schema` (or any other method here)
/// called directly from an async body rather than from `spawn_blocking`. A
/// freshly spawned thread has never entered any runtime, so it is always
/// safe. `scope` (rather than a plain `'static` `std::thread::spawn`) lets
/// `$body` borrow from the enclosing method (e.g. `&self`, request data)
/// without needing to be `'static`.
#[cfg(feature = "postgres")]
macro_rules! with_sync_pg_connection {
    ($url:expr, |$conn:ident| $body:expr) => {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    match crate::db::establish_migration_connection($url).map_err(backend_err)? {
                        crate::db::MigrationConnection::Native(mut native) => {
                            let $conn = &mut native;
                            $body
                        }
                        crate::db::MigrationConnection::Rustls { mut conn, runtime } => {
                            let result = {
                                let $conn = &mut conn;
                                $body
                            };
                            // The runtime drives the connection's driver task, so it must
                            // outlive every use of `conn`.
                            drop(conn);
                            drop(runtime);
                            result
                        }
                    }
                })
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    };
}

/// Run `$body` on one of `$backend`'s idle connections, or on a new one,
/// with `$conn` bound to a `&mut` sync diesel connection. `$body` returns a
/// [`diesel::QueryResult`]: [`SyncIdleConnections::run`] reads its error to
/// tell a dead kept connection from a failed statement.
///
/// Like `with_sync_pg_connection!`, the whole call runs on a freshly
/// spawned [`std::thread::scope`] thread, so a rustls connection's own
/// `block_on` never runs inside an ambient runtime. `$body` is expanded once
/// per connection type and may run twice (see [`SyncIdleConnections::run`]).
#[cfg(feature = "postgres")]
macro_rules! with_pooled_sync_pg_connection {
    ($backend:expr, |$conn:ident| $body:expr) => {{
        let backend: &PgSyncBackend = $backend;
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    backend
                        .idle
                        .run(&backend.database_url, |connection| match connection {
                            crate::db::MigrationConnection::Native(native) => {
                                let $conn = native;
                                $body
                            }
                            crate::db::MigrationConnection::Rustls { conn, .. } => {
                                let $conn = conn;
                                $body
                            }
                        })
                })
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        })
    }};
}

#[cfg(feature = "postgres")]
impl PgSyncBackend {
    /// A backend connecting to `database_url`. Call [`Self::ensure_schema`]
    /// once at startup before serving.
    #[must_use]
    pub fn new(database_url: impl Into<String>) -> Self {
        Self {
            database_url: database_url.into(),
            idle: Arc::default(),
        }
    }

    /// Create the shadow tables and the version sequence if they do not
    /// exist. Idempotent (`CREATE ... IF NOT EXISTS` throughout);
    /// deliberately not part of the framework migrations so non-sync apps
    /// see zero schema churn. Blocking — run at startup (or inside
    /// `spawn_blocking`).
    ///
    /// It also creates the index [`SyncBackend::gc_tombstones`] reads. A
    /// new table gets it at once. A table made by an earlier release gets it
    /// from a `CREATE INDEX CONCURRENTLY` on a background thread, and this
    /// call returns without waiting: that build blocks no writes but waits
    /// for every older transaction. A failed build is logged as a warning:
    /// sync keeps working and the sweep scans the whole table.
    ///
    /// # Errors
    ///
    /// Returns [`SyncError::Backend`] if the connection fails or the DDL
    /// cannot be applied.
    pub fn ensure_schema(&self) -> Result<(), SyncError> {
        use diesel::connection::SimpleConnection;
        let build_in_background = with_sync_pg_connection!(&self.database_url, |conn| {
            let table_existed =
                pg_relation_exists(conn, "autumn_sync_rows").map_err(backend_err)?;
            conn.batch_execute(PG_SCHEMA_DDL).map_err(backend_err)?;
            if !table_existed {
                conn.batch_execute(PG_SCOPE_VERSION_INDEX_SQL)
                    .map_err(backend_err)?;
                conn.batch_execute(PG_TOMBSTONE_INDEX_SQL)
                    .map_err(backend_err)?;
                return Ok(false);
            }
            if !pg_relation_exists(conn, "autumn_sync_rows_scope_version_idx")
                .map_err(backend_err)?
            {
                conn.batch_execute(PG_SCOPE_VERSION_INDEX_SQL)
                    .map_err(backend_err)?;
            }
            pg_relation_exists(conn, PG_TOMBSTONE_INDEX)
                .map(|present| !present)
                .map_err(backend_err)
        })?;
        if build_in_background {
            let database_url = self.database_url.clone();
            let spawned = std::thread::Builder::new()
                .name("autumn-sync-tombstone-index".into())
                .spawn(move || {
                    let built: Result<(), SyncError> =
                        with_sync_pg_connection!(&database_url, |conn| {
                            conn.batch_execute(PG_TOMBSTONE_INDEX_CONCURRENTLY_SQL)
                                .map_err(backend_err)
                        });
                    if let Err(error) = built {
                        tracing::warn!(
                            %error,
                            "could not build {PG_TOMBSTONE_INDEX}; gc_tombstones scans the \
                             whole table. Drop the index if it is left invalid, then restart"
                        );
                    }
                });
            if let Err(error) = spawned {
                tracing::warn!(%error, "could not start the build of {PG_TOMBSTONE_INDEX}");
            }
        }
        Ok(())
    }
}

#[cfg(feature = "postgres")]
impl SyncBackend for PgSyncBackend {
    /// Batches the per-change round trips into a fixed number of statements
    /// for the whole push, independent of `request.changes.len()`: one dedup
    /// lookup, one `FOR UPDATE` row fetch, one version-sequence draw, one
    /// row upsert, one dedup-record insert — instead of five per change (see
    /// `docs/perf/sync-push-batching/` for the profile). `apply_change_row`
    /// (the conflict-arm policy) is untouched and still runs once per
    /// change, in request order, against the SAME inputs it always got —
    /// only how those inputs are fetched changed.
    ///
    /// A pk touched more than once in one batch (two queued local edits, or
    /// a create immediately followed by an edit, before either was ever
    /// synced) still needs SEQUENTIAL semantics: the second change must see
    /// the first's outcome as its `current` row, exactly as the old
    /// same-transaction re-`SELECT … FOR UPDATE` would (Postgres read-your-
    /// own-writes). Here that carry-forward is an in-memory map, seeded once
    /// from a single batched fetch and updated after each change is decided
    /// — so the loop below still runs sequentially in request order, it just
    /// never talks to Postgres inside the loop.
    #[allow(clippy::too_many_lines)] // one linear batching algorithm, clearest unsplit
    fn apply_push(
        &self,
        scope: &str,
        request: &PushRequest,
        resolver: &dyn ConflictResolver,
    ) -> Result<PushResponse, SyncError> {
        validate_push(request)?;
        let set_local = sync_tx_set_local();
        with_pooled_sync_pg_connection!(self, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                // The app's statement and idle-in-transaction timeouts (#3057).
                if let Some(sql) = &set_local {
                    diesel::connection::SimpleConnection::batch_execute(conn, sql)?;
                }
                // Serialize push batches until commit; see PG_PUSH_ADVISORY_LOCK_KEY.
                sql_query("SELECT pg_advisory_xact_lock($1)")
                    .bind::<BigInt, _>(PG_PUSH_ADVISORY_LOCK_KEY)
                    .execute(conn)?;
                // Stable for the whole batch: GC takes the same advisory lock.
                let horizon = pg_horizon(conn, scope)?;

                // 1. Dedup check against earlier pushes in one round trip. `validate_push`
                // already rejected repeats within this batch.
                let change_ids: Vec<&str> = request
                    .changes
                    .iter()
                    .map(|c| c.change_id.as_str())
                    .collect();
                let applied: HashMap<String, PgAppliedRecord> = if change_ids.is_empty() {
                    HashMap::new()
                } else {
                    sql_query(
                        "SELECT change_id, version, resolved_row FROM autumn_sync_applied \
                         WHERE scope = $1 AND device_id = $2 AND change_id = ANY($3)",
                    )
                    .bind::<Text, _>(scope)
                    .bind::<Text, _>(&request.device_id)
                    .bind::<Array<Text>, _>(&change_ids)
                    .load::<PgAppliedRecord>(conn)?
                    .into_iter()
                    .map(|record| (record.change_id.clone(), record))
                    .collect()
                };

                // 2. Fetch current rows FOR UPDATE in one round trip, for every distinct
                // (collection, pk) that will apply. Dedup hits are skipped.
                let mut to_apply_keys: Vec<(&str, &str)> = Vec::new();
                let mut seen_keys = std::collections::HashSet::new();
                for change in &request.changes {
                    if applied.contains_key(&change.change_id) {
                        continue;
                    }
                    if seen_keys.insert((change.collection.as_str(), change.pk.as_str())) {
                        to_apply_keys.push((change.collection.as_str(), change.pk.as_str()));
                    }
                }
                let mut current: HashMap<(String, String), ServerRow> = if to_apply_keys.is_empty()
                {
                    HashMap::new()
                } else {
                    let collections: Vec<&str> = to_apply_keys.iter().map(|(c, _)| *c).collect();
                    let pks: Vec<&str> = to_apply_keys.iter().map(|(_, p)| *p).collect();
                    sql_query(
                        "SELECT collection, pk, payload, version, deleted, updated_at, device_id, \
                         created_version \
                         FROM autumn_sync_rows \
                         WHERE scope = $1 AND (collection, pk) IN ( \
                           SELECT * FROM UNNEST($2::text[], $3::text[]) \
                         ) FOR UPDATE",
                    )
                    .bind::<Text, _>(scope)
                    .bind::<Array<Text>, _>(&collections)
                    .bind::<Array<Text>, _>(&pks)
                    .load::<PgRowRecord>(conn)?
                    .into_iter()
                    .map(|record| {
                        (
                            (record.collection.clone(), record.pk.clone()),
                            record.into_server_row(),
                        )
                    })
                    .collect()
                };

                // 3. Allocate one version per change that will apply; a dedup hit burns none.
                let to_apply_count = request.changes.len().saturating_sub(applied.len());
                let mut versions = pg_next_versions(conn, to_apply_count)?.into_iter();

                // 4. Decide every outcome in memory, in request order.
                let mut outcomes = Vec::with_capacity(request.changes.len());
                let mut to_record: Vec<(String, Version, Option<serde_json::Value>)> =
                    Vec::with_capacity(to_apply_count);
                for change in &request.changes {
                    if let Some(record) = applied.get(&change.change_id) {
                        // Replay the original outcome: a Resolved result comes back as the
                        // same Resolved row, not as an AlreadyApplied ack.
                        outcomes.push(match &record.resolved_row {
                            Some(value) => ChangeOutcome::Resolved {
                                row: serde_json::from_value(value.clone()).map_err(|e| {
                                    diesel::result::Error::DeserializationError(e.into())
                                })?,
                            },
                            None => ChangeOutcome::AlreadyApplied {
                                version: record.version,
                            },
                        });
                        continue;
                    }

                    let Some(version) = versions.next() else {
                        return Err(diesel::result::Error::QueryBuilderError(Box::new(
                            std::io::Error::other(
                                "apply_push: version pool exhausted (internal invariant \
                                 violated — to_apply_count must equal the number of \
                                 non-duplicate changes)",
                            ),
                        )));
                    };
                    let key = (change.collection.clone(), change.pk.clone());
                    // `current` already holds any earlier change to this key in the same batch.
                    let (stored, clean) = apply_change_row(
                        change,
                        &request.device_id,
                        current.get(&key),
                        horizon,
                        resolver,
                        version,
                    );
                    let outcome = if clean {
                        ChangeOutcome::Applied { version }
                    } else {
                        ChangeOutcome::Resolved {
                            row: stored.row.clone(),
                        }
                    };
                    let resolved_row = match &outcome {
                        ChangeOutcome::Resolved { row } => Some(
                            serde_json::to_value(row)
                                .map_err(|e| diesel::result::Error::SerializationError(e.into()))?,
                        ),
                        _ => None,
                    };
                    to_record.push((change.change_id.clone(), version, resolved_row));
                    // A pk written twice in this batch keeps only its last value.
                    current.insert(key, stored);
                    outcomes.push(outcome);
                }

                // 5. One UPSERT for the final state of every touched row, one INSERT for the
                // dedup records.
                pg_upsert_rows(conn, scope, current.values())?;
                pg_insert_applied(conn, scope, &request.device_id, &to_record)?;

                Ok(PushResponse { outcomes })
            })
        })
    }

    fn pull_since(
        &self,
        scope: &str,
        cursor: Version,
        limit: i64,
        session_start: Version,
    ) -> Result<PullResponse, SyncError> {
        // REPEATABLE READ: the horizon read and the row scan must see one snapshot. Under READ
        // COMMITTED a GC committing between them would pass the staleness check against the old
        // horizon while the scan misses the GC'd tombstones, so the client would skip deletions
        // without being told to resync. A READ ONLY transaction at this level cannot fail with
        // a serialization error, so no retry loop is needed, and unlike the push advisory lock
        // it serializes nothing.
        //
        // `SET TRANSACTION` as the first statement is equivalent to `BEGIN ... REPEATABLE READ`
        // and, unlike `build_transaction()`, works on both connection types the macro yields.
        let set_local = sync_tx_set_local();
        with_pooled_sync_pg_connection!(self, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                sql_query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .execute(conn)?;
                // The app's statement and idle-in-transaction timeouts (#3057),
                // after `SET TRANSACTION`, which must come first.
                if let Some(sql) = &set_local {
                    diesel::connection::SimpleConnection::batch_execute(conn, sql)?;
                }
                let horizon = pg_horizon(conn, scope)?;
                if session_start > 0 && session_start < horizon {
                    return Ok(PullResponse::FullResyncRequired {
                        tombstone_horizon: horizon,
                    });
                }
                let rows: Vec<RemoteRow> = sql_query(
                    "SELECT collection, pk, payload, version, deleted, updated_at, device_id, \
                     created_version \
                     FROM autumn_sync_rows \
                     WHERE scope = $1 AND version > $2 ORDER BY version LIMIT $3",
                )
                .bind::<Text, _>(scope)
                .bind::<BigInt, _>(cursor)
                .bind::<BigInt, _>(limit.max(0))
                .get_results::<PgRowRecord>(conn)?
                .into_iter()
                .map(|record| record.into_server_row().row)
                .collect();
                let next_cursor = rows.last().map_or(cursor, |row| row.version);
                Ok(PullResponse::Ok {
                    rows,
                    next_cursor,
                    tombstone_horizon: horizon,
                })
            })
        })
    }

    fn gc_tombstones(&self, up_to: Version) -> Result<u64, SyncError> {
        with_pooled_sync_pg_connection!(self, |conn| {
            conn.transaction::<_, diesel::result::Error, _>(|conn| {
                // Take the push lock: an in-flight push may hold an uncommitted version below a
                // tombstone this sweep drops, and a horizon covering it would let a client
                // advance its cursor past that row before it is visible. Under the lock every
                // dropped version is committed, so the horizon needs no clamp.
                sql_query("SELECT pg_advisory_xact_lock($1)")
                    .bind::<BigInt, _>(PG_PUSH_ADVISORY_LOCK_KEY)
                    .execute(conn)?;
                // Global sweep, per-scope horizons: each scope's horizon advances to the highest
                // tombstone version dropped in that scope. Untouched scopes keep their horizon.
                let dropped = sql_query(
                    "DELETE FROM autumn_sync_rows WHERE deleted AND version <= $1 \
                 RETURNING scope, version",
                )
                .bind::<BigInt, _>(up_to)
                .get_results::<PgDroppedRecord>(conn)?;
                let removed = dropped.len();
                let mut per_scope: HashMap<String, Version> = HashMap::new();
                for record in dropped {
                    let max = per_scope.entry(record.scope).or_insert(0);
                    *max = (*max).max(record.version);
                }
                // One statement for all touched scopes: a multi-tenant sweep can touch thousands,
                // and this runs under the push lock.
                if !per_scope.is_empty() {
                    let (scopes, horizons): (Vec<String>, Vec<Version>) =
                        per_scope.into_iter().unzip();
                    sql_query(
                        "INSERT INTO autumn_sync_horizons (scope, horizon) \
                     SELECT * FROM UNNEST($1::TEXT[], $2::BIGINT[]) AS t(scope, horizon) \
                     ON CONFLICT (scope) DO UPDATE SET \
                     horizon = GREATEST(autumn_sync_horizons.horizon, excluded.horizon)",
                    )
                    .bind::<Array<Text>, _>(scopes)
                    .bind::<Array<BigInt>, _>(horizons)
                    .execute(conn)?;
                }
                Ok(removed as u64)
            })
        })
    }

    fn gc_applied(&self, older_than: Timestamp) -> Result<u64, SyncError> {
        with_pooled_sync_pg_connection!(self, |conn| {
            let removed = sql_query("DELETE FROM autumn_sync_applied WHERE applied_at < $1")
                .bind::<Timestamptz, _>(SqlTimestamp::from(older_than))
                .execute(conn)?;
            Ok(removed as u64)
        })
    }

    fn tombstone_horizon(&self, scope: &str) -> Result<Version, SyncError> {
        with_pooled_sync_pg_connection!(self, |conn| pg_horizon(conn, scope))
    }

    fn latest_version(&self) -> Result<Version, SyncError> {
        with_pooled_sync_pg_connection!(self, |conn| pg_latest_version(conn))
    }
}

// ── Router ───────────────────────────────────────────────────────────────

/// Build the **single-tenant** sync router (`POST /push`, `GET /pull`).
///
/// Generic over the host router's state so it mounts both on an Autumn app
/// (`AppBuilder::nest("/sync", router(...))` shares [`crate::AppState`] and
/// the app's global middleware) and on a bare `axum::Router` in tests.
/// **Mount it behind authentication** — the endpoints trust `device_id` as
/// sent, and anyone who can reach them can read and write every synced row
/// in scope.
///
/// # Scoping: this constructor is single-tenant
///
/// Requests without a [`SyncScope`] request extension read and write the
/// one shared [`SyncScope::GLOBAL`] scope — appropriate for single-user or
/// local deployments where every authenticated device deliberately sees
/// the same data set. When auth middleware DOES insert a `SyncScope`
/// extension, it is honored. **Multi-user deployments must use
/// [`scoped_router`]** (which fails closed when the extension is missing)
/// and derive the scope from the authenticated principal, or every user
/// silently shares the global partition.
///
/// Request bounds and validation: push batches larger than
/// [`MAX_PUSH_CHANGES`](crate::sync::protocol::MAX_PUSH_CHANGES) changes
/// are rejected with `413` (request bodies are additionally capped by
/// axum's default body limit), batches containing an upsert without a
/// payload — or a `change_id` repeated within the batch — are rejected
/// with `422` (nothing applied — see
/// [`SyncBackend::apply_push`]), and the pull `limit` is clamped to at most
/// [`MAX_PULL_LIMIT`](crate::sync::protocol::MAX_PULL_LIMIT) (minimum 1).
pub fn router<S>(
    backend: Arc<dyn SyncBackend>,
    resolver: Arc<dyn ConflictResolver>,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    build_router(backend, resolver, false)
}

/// Build the **multi-tenant** sync router.
///
/// Like [`router`], but every request must carry a [`SyncScope`] request
/// extension inserted by the deployment's authentication middleware
/// (derived from the authenticated principal — e.g. the user id the
/// bearer token proved). Requests without one are rejected with `500` and
/// nothing is read or written: a missing scope here is a server
/// misconfiguration, and falling back to a shared scope would silently
/// merge tenants' data (same fail-closed posture as the auth middleware
/// itself).
///
/// See [`SyncScope`] for a middleware example, and [`router`] for the
/// request bounds shared by both constructors.
pub fn scoped_router<S>(
    backend: Arc<dyn SyncBackend>,
    resolver: Arc<dyn ConflictResolver>,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    build_router(backend, resolver, true)
}

/// Constant-time string equality for bearer-token checks in the auth
/// middleware mounted in front of [`router`] / [`scoped_router`].
///
/// A plain `==` short-circuits on the first differing byte, so response
/// timing leaks how much of a guessed token matched — this compares every
/// byte unconditionally (via `subtle`, the same primitive autumn's webhook
/// signature and CSRF checks use). Only the *length* of the expected token
/// is observable, which is not secret-dependent per guess.
///
/// This is pure equality: callers must still fail closed on an
/// unset/empty expected token *before* comparing (an empty expected value
/// would otherwise equal an empty presented one).
#[must_use]
pub fn constant_time_token_eq(presented: &str, expected: &str) -> bool {
    use subtle::ConstantTimeEq;
    presented.as_bytes().ct_eq(expected.as_bytes()).into()
}

/// Resolve the request's scope: the extension when present, else the
/// GLOBAL default ([`router`]) or a fail-closed rejection
/// ([`scoped_router`]).
fn request_scope(extension: Option<SyncScope>, require_scope: bool) -> Result<SyncScope, ()> {
    match extension {
        Some(scope) => Ok(scope),
        None if require_scope => Err(()),
        None => Ok(SyncScope::global()),
    }
}

fn scope_missing_response() -> axum::response::Response {
    tracing::error!(
        "sync request reached scoped_router without a SyncScope request \
         extension — the deployment's auth middleware must insert one \
         (rejecting, fail-closed)"
    );
    SCOPE_MISSING_REJECTION.into_response()
}

fn build_router<S>(
    backend: Arc<dyn SyncBackend>,
    resolver: Arc<dyn ConflictResolver>,
    require_scope: bool,
) -> axum::Router<S>
where
    S: Clone + Send + Sync + 'static,
{
    let push_backend = Arc::clone(&backend);
    axum::Router::new()
        .route(
            "/push",
            post(
                move |route_timeout: Option<axum::Extension<crate::db::StatementTimeout>>,
                      scope: Option<SyncScope>,
                      Json(request): Json<PushRequest>| {
                    let backend = Arc::clone(&push_backend);
                    let resolver = Arc::clone(&resolver);
                    async move {
                        let Ok(scope) = request_scope(scope, require_scope) else {
                            return scope_missing_response();
                        };
                        if request.changes.len() > MAX_PUSH_CHANGES {
                            return (
                                StatusCode::PAYLOAD_TOO_LARGE,
                                format!(
                                    "push batch of {} changes exceeds the limit of \
                                     {MAX_PUSH_CHANGES}",
                                    request.changes.len()
                                ),
                            )
                                .into_response();
                        }
                        let set_local = request_tx_set_local(route_timeout);
                        let result = crate::time::spawn_blocking(move || {
                            with_sync_tx_set_local(set_local, || {
                                backend.apply_push(scope.as_str(), &request, resolver.as_ref())
                            })
                        })
                        .await;
                        respond(result)
                    }
                },
            ),
        )
        .route(
            "/pull",
            get(
                move |route_timeout: Option<axum::Extension<crate::db::StatementTimeout>>,
                      scope: Option<SyncScope>,
                      Query(query): Query<PullQuery>| {
                    let backend = Arc::clone(&backend);
                    async move {
                        let Ok(scope) = request_scope(scope, require_scope) else {
                            return scope_missing_response();
                        };
                        let limit = query.limit.clamp(1, MAX_PULL_LIMIT);
                        let session_start = query.session_start();
                        let set_local = request_tx_set_local(route_timeout);
                        let result = crate::time::spawn_blocking(move || {
                            with_sync_tx_set_local(set_local, || {
                                backend.pull_since(
                                    scope.as_str(),
                                    query.cursor,
                                    limit,
                                    session_start,
                                )
                            })
                        })
                        .await;
                        respond(result)
                    }
                },
            ),
        )
}

fn respond<T: serde::Serialize>(
    result: Result<Result<T, SyncError>, tokio::task::JoinError>,
) -> axum::response::Response {
    match result {
        Ok(Ok(response)) => Json(response).into_response(),
        // A protocol violation is a client bug: 422 so the device surfaces it instead of
        // retrying a batch the server will never accept.
        Ok(Err(err @ SyncError::Protocol(_))) => {
            tracing::warn!(error = %err, "sync request rejected");
            (StatusCode::UNPROCESSABLE_ENTITY, err.to_string()).into_response()
        }
        Ok(Err(err)) => {
            tracing::error!(error = %err, "sync request failed");
            (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        }
        Err(err) => {
            tracing::error!(error = %err, "sync request panicked");
            (StatusCode::INTERNAL_SERVER_ERROR, err.to_string()).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    /// The route handler reads the request's timeouts and hands them to the
    /// blocking backend call, which `spawn_blocking` would otherwise drop.
    #[tokio::test]
    async fn sync_calls_get_the_request_tx_timeouts() {
        let timeouts = crate::db::TxTimeouts::new(Some(std::time::Duration::from_secs(30)), None);
        let set_local = timeouts
            .scope(async { super::request_tx_set_local(None) })
            .await;
        assert_eq!(set_local, timeouts.set_local_sql());

        let seen = crate::time::spawn_blocking(move || {
            super::with_sync_tx_set_local(set_local, super::sync_tx_set_local)
        })
        .await
        .expect("blocking call");
        assert_eq!(seen, timeouts.set_local_sql());
        assert_eq!(super::sync_tx_set_local(), None, "cleared after the call");
        assert_eq!(
            super::request_tx_set_local(None),
            None,
            "nothing outside a scope"
        );
    }

    /// A route's `StatementTimeout` replaces the request default, as it does
    /// for `Db` and generated repositories.
    #[tokio::test]
    async fn a_route_statement_timeout_reaches_sync_calls() {
        let defaults = crate::db::TxTimeouts::new(Some(std::time::Duration::from_secs(30)), None);
        let route = crate::db::StatementTimeout(std::time::Duration::from_secs(90));
        let set_local = tower::ServiceExt::oneshot(
            tower::Layer::layer(
                &crate::db::TxTimeoutsLayer::new(defaults),
                tower::service_fn(move |_req: axum::extract::Request| async move {
                    Ok::<_, std::convert::Infallible>(super::request_tx_set_local(Some(
                        axum::Extension(route),
                    )))
                }),
            ),
            axum::extract::Request::new(axum::body::Body::empty()),
        )
        .await
        .expect("infallible");
        assert_eq!(
            set_local,
            crate::db::TxTimeouts::new(Some(std::time::Duration::from_secs(90)), None)
                .set_local_sql()
        );
    }

    #[test]
    fn constant_time_token_eq_is_plain_equality() {
        assert!(super::constant_time_token_eq("sync-secret", "sync-secret"));
        assert!(!super::constant_time_token_eq("sync-secret", "sync-secreT"));
        assert!(!super::constant_time_token_eq("sync", "sync-secret"));
        assert!(!super::constant_time_token_eq("", "sync-secret"));
        // Empty equals empty: callers must reject an empty expected token before comparing.
        assert!(super::constant_time_token_eq("", ""));
    }
}
